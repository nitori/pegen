//! One grammar, two backends, the same trees.
//!
//! `PLAN.md` §7 calls this the highest-value infrastructure in the project, and §8 makes
//! Rust the oracle: every other backend is diffed against it, so a divergence is not
//! "a bug somewhere" but "a bug in that backend".
//!
//! The typed grammars are diffed on the canonical dump of their AST, whose format is
//! fixed in `src/backend/dump.rs` so that neither backend can invent its own — a harness
//! reporting a formatting difference as a parsing one would be worse than none.
//!
//! | Grammar | Path | Reaches |
//! |---|---|---|
//! | `expr.peg` | generic `Node` | the untyped tree, left recursion, precedence |
//! | `calc.peg` | typed | left recursion into an arena, an enumeration field |
//! | `json.peg` | typed | nested lists, a product type, `&&`, string escapes |
//! | `actions.peg` | typed | `??`, `flatten`, `~`, the empty list, token fields |
//! | `blocks.peg` | typed | `layout` and `brackets` — the hand-written half of Axis B |
//!
//! The Python parsers are generated fresh each run rather than checked in: nothing here
//! reads them, so they are not the reviewable artifact the Rust ones are.

use std::path::{Path, PathBuf};
use std::process::Command;

use pegen::backend::python;
use pegen::runtime::Node;

mod expr {
    include!("generated/expr_parser.rs");
}
mod calc {
    include!("generated/calc_parser.rs");
}
mod json {
    include!("generated/json_parser.rs");
}
mod actions {
    include!("generated/actions_parser.rs");
}
mod errors {
    include!("generated/errors_parser.rs");
}
mod blocks {
    include!("generated/blocks_parser.rs");
}

/// Inputs both parsers must agree on, including ones that must be rejected: an error
/// message is as much a part of the contract as a tree.
const EXPR_CORPUS: &[&str] = &[
    "1",
    "a",
    "1 + 2",
    "1 + 2 * 3",
    "a * (b - 3)",
    "-x",
    "- - x",
    "2 ** 3 ** 4",
    "f(1, 2, 3)",
    "g()",
    "f(g(1), h())",
    "a + b + c + d",
    "((((1))))",
    // Rejected, and the messages have to match too.
    "1 +",
    "(1",
    "f(1,",
    "* 2",
    "",
    "1 @ 2",
];

/// The same shapes again, but through the typed path: every tree here is built by an
/// action into an arena, and `op` is an enumeration rather than a node.
const CALC_CORPUS: &[&str] = &[
    "1",
    "x",
    "1 + 2",
    "1 - 2 - 3",
    "1 + 2 * 3",
    "(1 + 2) * 3",
    "-x",
    "- -x",
    "1.5 / 2",
    "a * b + c * d",
    "1 +",
    "(1",
    "",
    "1 $ 2",
];

/// Nesting, a product type (`Member`), forced items, and the escapes that make the
/// dump's own string rendering worth diffing.
const JSON_CORPUS: &[&str] = &[
    "1",
    "-1.5e10",
    "true",
    "false",
    "null",
    "\"\"",
    "\"a\\tb\"",
    "\"quote:\\\" backslash:\\\\\"",
    "\"café\"",
    "[]",
    "{}",
    "[1, 2, 3]",
    "[[], [[]]]",
    "{\"a\": 1}",
    "{\"a\": [1, {\"b\": null}], \"c\": true}",
    // `strings = json` resolves these, so the two runtimes have to agree on the decoded
    // value and not merely on where the token ended.
    "\"\\u0041\\u00e9\\u65e5\"",
    "\"\\ud83d\\ude00\"",
    "\"\\b\\f\\n\\r\\t\\/\"",
    "{\"\\u00e9\": \"\\u00e9\"}",
    // A whole document rather than a snippet, so the corpus is not only shapes someone
    // thought to write down.
    include_str!("fixtures/sample.json"),
    // Rejected. `&&` makes the missing bracket a hard error rather than a backtrack, so
    // the reported position is part of what has to agree.
    "[1, 2",
    "{\"a\": 1",
    "{1: 2}",
    "[1,]",
    "",
    "nul",
    // Rejected while cooking rather than while matching, so the position is the escape's
    // and not the token's.
    "\"\\q\"",
    "\"\\u00\"",
    "\"\\ud83d\"",
    "\"\\udc00x\"",
];

/// The corners of the action DSL that no real grammar here reaches.
const ACTIONS_CORPUS: &[&str] = &[
    "",
    "let x = 1",
    // `??` — the optional did not match, so the default is built instead.
    "let x =",
    "let x = y",
    "let x = call f(1, 2)",
    // `?? []` — an absent argument list becomes the empty one.
    "let x = call f()",
    "let a = 1 let b = 2",
    // `flatten` — a list of lists of items becomes one list.
    "group { let a = 1 let b = 2 }",
    "group { }",
    // `None()` — an optional field left deliberately absent, against the same field
    // supplied. Both targets must render the absence the same way.
    "maybe 1",
    "maybe",
    // `raw()` — the source the alternative matched, which both targets have to slice out
    // of their own copy of it rather than rebuild from tokens.
    "let x = quote(a->b)",
    "let x = quote(a  +   b)",
    "let x = quote(a.b.c)",
    // Multi-byte text ahead of the capture, so a byte offset used as a character index
    // would land in the wrong place in Python and nowhere in Rust.
    "let héllo = quote(a->b)",
    // `~` commits: once `call` is seen, a malformed call is an error rather than a
    // backtrack into `atom`.
    "let x = call",
    "let x = call f(",
    "let",
];

/// The stateful tokeniser (Axis B), which is the one part of the pipeline written by
/// hand twice rather than generated — so it is the part most able to drift.
const BLOCKS_CORPUS: &[&str] = &[
    "1\n",
    // No trailing newline: the final logical line still has to close.
    "1",
    "f(1, 2)\n",
    "if x:\n    1\n    2\n",
    // Nesting, and a dedent of two levels at once.
    "while y:\n    if z:\n        1\n2\n",
    // Blank and comment-only lines must not touch the indent stack.
    "if x:\n\n    # comment\n    1\n\n\n2\n",
    "# leading comment\n1\n",
    // `brackets` suppresses layout, so these span lines.
    "f(1,\n  2,\n      3)\n",
    "[1, [2, [3]], 4]\n",
    "if x:\n    f(1,\n      2)\n",
    // A tab is worth eight columns, so these two suites are the same depth.
    "if x:\n\t1\n        2\n",
    // Rejected, and the messages have to match too.
    "if x:\n    1\n  2\n",
    "f(1\n",
    "if x:\n1\n",
    "  1\n",
    "",
    "\n\n",
];

/// Generate a Python parser for `grammar` and write it where python3 can import or run
/// it. `None` when there is no python3 to ask, so the suite still runs without one.
fn python_module(name: &str, grammar: &str) -> Option<PathBuf> {
    if Command::new("python3").arg("--version").output().is_err() {
        return None;
    }
    let opts = python::Options::default();
    let code = pegen::generate_python(grammar, &opts).expect("grammar should generate");

    let dir: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR")).join("differential");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let module = dir.join(format!("{name}_parser.py"));
    std::fs::write(&module, &code).expect("write generated parser");
    Some(module)
}

/// Run the generated Python parser over `inputs`, returning one line each.
///
/// `None` when there is no python3 to ask, so the suite still runs without one.
/// Inputs cross the process boundary hex-encoded, so no argument-quoting convention has
/// to agree between the two languages; results come back as text, in UTF-8 (see
/// `PYTHONIOENCODING` below).
fn python_trees(grammar: &str, name: &str, inputs: &[&str]) -> Option<Vec<String>> {
    // A typed parse answers `dump()`; an untyped one is a generic `Node`, which the
    // runtime renders. Asking the result rather than the grammar keeps this driver the
    // same for every case.
    const DRIVER: &str = "\
import importlib.util, sys
spec = importlib.util.spec_from_file_location('generated', sys.argv[1])
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
from pegen_runtime import sexp
for hexed in sys.argv[2:]:
    src = bytes.fromhex(hexed).decode()
    try:
        tree = m.Parser.parse(src)
        print(tree.dump() if hasattr(tree, 'dump') else sexp(tree))
    except Exception as e:
        print('!' + str(e))
";
    let module = python_module(name, grammar)?;

    let hex = |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let out = Command::new("python3")
        .arg("-c")
        .arg(DRIVER)
        .arg(&module)
        .args(inputs.iter().map(|s| hex(s)))
        .env("PYTHONPATH", "runtime/python")
        // Drop the working directory from `sys.path`, so only PYTHONPATH answers. A
        // `pegen_runtime.py` written into the repository root — which `pegen runtime -t
        // python` with no argument does — otherwise shadows the one under test, and the
        // harness silently compares against a copy nobody is editing.
        .env("PYTHONSAFEPATH", "1")
        // No `__pycache__`. Its validation is mtime-and-size, which is not reliable on a
        // Windows-backed mount — a stale cache once made this harness compare against a
        // runtime that was no longer on disk, and a test that can lie is worse than none.
        .env("PYTHONDONTWRITEBYTECODE", "1")
        // Without this, `sys.stdout` uses the platform's default encoding — the console
        // code page on Windows, not UTF-8. `sample.json` contains `☃` and `日本語`, so a
        // cp1252 stdout raises `UnicodeEncodeError` inside the driver and the harness
        // reports an encoding accident as a backend divergence. The inputs were already
        // safe, being hex; this makes the results safe too.
        .env("PYTHONIOENCODING", "utf-8")
        .output()
        .ok()?;

    assert!(
        out.status.success(),
        "the generated Python parser failed to run:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // `lines` already drops the `\r` that Windows adds in text mode.
    Some(
        String::from_utf8(out.stdout)
            .expect("utf-8, which PYTHONIOENCODING guarantees")
            .lines()
            .map(str::to_string)
            .collect(),
    )
}

/// The Rust side of one corpus, in the same one-line-per-input form.
///
/// A macro rather than a function because each generated parser is its own module with
/// its own `Parser` and its own result type; there is no trait tying them together, and
/// inventing one for a test would be inventing an interface the generator does not have.
macro_rules! rust_trees {
    ($m:ident, $corpus:expr, $render:expr) => {
        $corpus
            .iter()
            .map(|src| match $m::Parser::parse(src) {
                Ok(tree) => $render(&tree),
                Err(e) => format!("!{e}"),
            })
            .collect::<Vec<String>>()
    };
}

/// Compare one grammar's two parsers over one corpus.
fn agree(grammar: &str, name: &str, corpus: &[&str], ours: Vec<String>) {
    let Some(theirs) = python_trees(grammar, name, corpus) else {
        eprintln!("skipped: no python3");
        return;
    };

    assert_eq!(ours.len(), theirs.len(), "one line per input");
    for ((src, a), b) in corpus.iter().zip(&ours).zip(&theirs) {
        assert_eq!(a, b, "backends disagree on {src:?}");
    }
}

#[test]
fn the_two_backends_build_the_same_generic_tree() {
    let ours = rust_trees!(expr, EXPR_CORPUS, |n: &Node| n.sexp());
    agree(
        include_str!("../grammar/expr.peg"),
        "expr",
        EXPR_CORPUS,
        ours,
    );
}

#[test]
fn the_two_backends_build_the_same_typed_tree() {
    let ours = rust_trees!(calc, CALC_CORPUS, |p: &calc::Parsed| p.dump());
    agree(
        include_str!("../grammar/calc.peg"),
        "calc",
        CALC_CORPUS,
        ours,
    );
}

#[test]
fn the_two_backends_agree_on_nested_nodes_and_string_escapes() {
    let ours = rust_trees!(json, JSON_CORPUS, |p: &json::Parsed| p.dump());
    agree(
        include_str!("../grammar/json.peg"),
        "json",
        JSON_CORPUS,
        ours,
    );
}

/// `(error)` rules and the two-pass driver. The *messages* have to agree, not only the
/// trees — an error rule whose diagnosis differed between targets would be a grammar
/// meaning two things.
const ERRORS_CORPUS: &[&str] = &[
    // Parses, and must: the first alternative is an `(error)` rule matching the same
    // input, so a target that failed to gate it would reject these.
    "hi",
    "(hi)",
    // Diagnosed by an `(error)` rule, message and position both.
    "42",
    "(hi",
    // Nothing to diagnose, so the first pass's report stands.
    "",
    ")",
    "(42)",
];

#[test]
fn the_two_backends_agree_on_error_recovery() {
    let ours = rust_trees!(errors, ERRORS_CORPUS, |p: &errors::Parsed| p.dump());
    agree(
        include_str!("fixtures/errors.peg"),
        "errors",
        ERRORS_CORPUS,
        ours,
    );
}

#[test]
fn the_two_backends_agree_on_every_corner_of_the_action_dsl() {
    let ours = rust_trees!(actions, ACTIONS_CORPUS, |p: &actions::Parsed| p.dump());
    agree(
        include_str!("fixtures/actions.peg"),
        "actions",
        ACTIONS_CORPUS,
        ours,
    );
}

#[test]
fn the_two_backends_agree_on_layout_and_brackets() {
    let ours = rust_trees!(blocks, BLOCKS_CORPUS, |p: &blocks::Parsed| p.dump());
    agree(
        include_str!("../grammar/blocks.peg"),
        "blocks",
        BLOCKS_CORPUS,
        ours,
    );
}

#[test]
fn the_corpora_cover_both_outcomes() {
    // A harness that only ever saw successes would not be checking the error path, and
    // a stray `!` prefix on every line would still pass.
    let corpora = [
        ("expr", rust_trees!(expr, EXPR_CORPUS, |n: &Node| n.sexp())),
        (
            "calc",
            rust_trees!(calc, CALC_CORPUS, |p: &calc::Parsed| p.dump()),
        ),
        (
            "json",
            rust_trees!(json, JSON_CORPUS, |p: &json::Parsed| p.dump()),
        ),
        (
            "actions",
            rust_trees!(actions, ACTIONS_CORPUS, |p: &actions::Parsed| p.dump()),
        ),
        (
            "blocks",
            rust_trees!(blocks, BLOCKS_CORPUS, |p: &blocks::Parsed| p.dump()),
        ),
    ];
    for (name, trees) in &corpora {
        assert!(
            trees.iter().any(|t| t.starts_with('!')),
            "no rejected input in the {name} corpus"
        );
        assert!(
            trees.iter().any(|t| !t.starts_with('!')),
            "no accepted input in the {name} corpus"
        );
    }
}

/// A generated Python module is also a runnable script.
///
/// Nothing else exercises the `__main__` block — the harness above imports the module, so
/// the block is inert there, which is the point but also means it would rot unnoticed.
#[test]
fn a_generated_python_parser_runs_as_a_script() {
    let Some(dir) = python_module("json", include_str!("../grammar/json.peg")) else {
        return; // no python3 to ask
    };

    let run = |args: &[&str]| {
        let out = Command::new("python3")
            .arg(&dir)
            .args(args)
            .env("PYTHONPATH", "runtime/python")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .output()
            .expect("python3 runs");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        )
    };

    // The argument is a path, as it is for every other parser anyone runs from a shell.
    let doc = dir.with_file_name("script_input.json");
    std::fs::write(&doc, "{\"a\": [1, true], \"é\": \"ü\"}").expect("write input");

    // Laid out, which is the whole reason to run a parser from a shell — and so also the
    // one place a Rust/Python disagreement about layout would reach a person.
    let (ok, stdout, stderr) = run(&[doc.to_str().expect("utf-8 path")]);
    assert!(ok, "a valid document should exit zero: {stderr}");
    assert_eq!(
        stdout,
        r#"(Object members=[
  (Member key="a" value=(Array items=[
    (Num value="1")
    (Bool value=true)
  ]))
  (Member key="é" value=(Str value="ü"))
])"#
    );

    let src = std::fs::read_to_string(&doc).expect("read the document back");
    let ours = json::Parser::parse(&src).expect("valid").dump_pretty(2);
    assert_eq!(stdout, ours, "the two runtimes indent differently");

    // A parse error is a message and a non-zero exit, not a traceback.
    std::fs::write(&doc, "[1,").expect("write input");
    let (ok, _, stderr) = run(&[doc.to_str().expect("utf-8 path")]);
    assert!(!ok, "a malformed document should exit non-zero");
    assert!(stderr.starts_with("error: "), "got: {stderr}");
    assert!(!stderr.contains("Traceback"), "got: {stderr}");

    // A path that is not there is a message too, not a traceback.
    let (ok, _, stderr) = run(&["no-such-file.json"]);
    assert!(!ok, "a missing file should exit non-zero");
    assert!(stderr.starts_with("error: "), "got: {stderr}");
    assert!(!stderr.contains("Traceback"), "got: {stderr}");
}

/// The two runtimes describe themselves with one number, so a parser generated for either
/// target rejects a stale runtime on the same terms.
///
/// Declared twice because neither file may import the other; this is what stops the pair
/// drifting.
#[test]
fn the_runtimes_agree_on_their_version() {
    let declared = format!("RUNTIME_VERSION = {}\n", pegen::runtime::RUNTIME_VERSION);
    assert!(
        python::RUNTIME.contains(&declared),
        "the Python runtime does not declare {declared:?}"
    );
}

/// A runtime an upgrade left behind must say so at the import, not later at whatever it
/// turns out not to have — which is how a missing `ParseError.render` surfaced as an
/// `AttributeError` inside the handler that was reporting a different error entirely.
#[test]
fn a_stale_python_runtime_is_refused_at_the_import() {
    if Command::new("python3").arg("--version").output().is_err() {
        return; // no python3 to ask
    }

    let dir: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR")).join("stale");
    std::fs::create_dir_all(&dir).expect("temp dir");

    let older = python::RUNTIME.replacen(
        &format!("RUNTIME_VERSION = {}", pegen::runtime::RUNTIME_VERSION),
        "RUNTIME_VERSION = 0",
        1,
    );
    assert_ne!(older, python::RUNTIME, "the version line was not found");
    std::fs::write(dir.join(python::RUNTIME_FILE), &older).expect("write runtime");

    let code = pegen::generate_python(include_str!("../grammar/json.peg"), &Default::default())
        .expect("grammar should generate");
    std::fs::write(dir.join("stale_parser.py"), &code).expect("write parser");

    let out = Command::new("python3")
        .arg("stale_parser.py")
        .current_dir(&dir)
        .env_remove("PYTHONPATH")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .expect("python3 runs");

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "a stale runtime should not load");
    assert!(stderr.contains("ImportError"), "got: {stderr}");
    assert!(stderr.contains("is version 0"), "got: {stderr}");
    assert!(stderr.contains("pegen runtime -t python"), "no way out: {stderr}");
}

/// `pegen runtime -t python` has to emit everything the import needs, with the source
/// tree nowhere in sight.
///
/// The embedding itself cannot rot — `include_str!` fails to compile if the path moves.
/// What can rot is the *shape*: split the runtime across two files and this command would
/// go on emitting one of them, silently, and nothing else here would notice.
#[test]
fn the_emitted_python_runtime_is_all_a_parser_needs() {
    if Command::new("python3").arg("--version").output().is_err() {
        return; // no python3 to ask
    }

    let dir: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR")).join("vendored");
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(dir.join(python::RUNTIME_FILE), python::RUNTIME).expect("write runtime");

    let code = pegen::generate_python(include_str!("../grammar/json.peg"), &Default::default())
        .expect("grammar should generate");
    std::fs::write(dir.join("vendored_parser.py"), &code).expect("write parser");
    std::fs::write(dir.join("doc.json"), "{\"a\": [1, null]}").expect("write input");

    // Beside the parser and nowhere else: no PYTHONPATH, and the working directory is the
    // one holding both files rather than the repository.
    let out = Command::new("python3")
        .arg("vendored_parser.py")
        .arg("doc.json")
        .current_dir(&dir)
        .env_remove("PYTHONPATH")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .output()
        .expect("python3 runs");

    assert!(
        out.status.success(),
        "a vendored runtime should be enough:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "(Object members=[\n  (Member key=\"a\" value=(Array items=[\n    (Num value=\"1\")\n    (Null)\n  ]))\n])"
    );
}

/// `pretty` is a pass over the canonical text, so the two runtimes owe each other the
/// same agreement on it that they owe on the text itself — over a whole corpus, and not
/// only the one document a reader would think to look at.
#[test]
fn the_two_backends_indent_the_same_way() {
    // Results come back hex-encoded: a pretty dump spans lines, so the one-line-per-input
    // framing the other drivers rely on would not survive.
    const DRIVER: &str = "\
import importlib.util, sys
spec = importlib.util.spec_from_file_location('generated', sys.argv[1])
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
for hexed in sys.argv[3:]:
    try:
        out = m.Parser.parse(bytes.fromhex(hexed).decode()).dump_pretty(int(sys.argv[2]))
    except Exception as e:
        out = '!' + str(e)
    print(out.encode().hex())
";
    let Some(module) = python_module("json", include_str!("../grammar/json.peg")) else {
        return; // no python3 to ask
    };

    // Zero is not "off": it is every break with no indentation, which is what catches a
    // runtime that decides for itself when a tree is small enough to leave alone.
    for indent in [0, 2, 4] {
        let hex = |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>();
        let out = Command::new("python3")
            .arg("-c")
            .arg(DRIVER)
            .arg(&module)
            .arg(indent.to_string())
            .args(JSON_CORPUS.iter().map(|s| hex(s)))
            .env("PYTHONPATH", "runtime/python")
            .env("PYTHONSAFEPATH", "1")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .output()
            .expect("python3 runs");
        assert!(
            out.status.success(),
            "the generated Python parser failed to run:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let theirs: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|line| {
                let bytes: Vec<u8> = (0..line.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&line[i..i + 2], 16).expect("hex"))
                    .collect();
                String::from_utf8(bytes).expect("utf-8")
            })
            .collect();

        let ours = rust_trees!(json, JSON_CORPUS, |p: &json::Parsed| p.dump_pretty(indent));
        assert_eq!(ours.len(), theirs.len(), "one result per input");
        for ((src, a), b) in JSON_CORPUS.iter().zip(&ours).zip(&theirs) {
            assert_eq!(a, b, "backends indent {src:?} differently at {indent}");
        }
    }
}

/// Inputs whose rejection is what is being compared, chosen so the error is not on line
/// one and not in column one — a line index and a column that were both wrong the same
/// way would agree on anything simpler.
///
/// The multi-byte cases are the point: Python indexes strings by character and Rust by
/// byte, so a column counted in the wrong unit passes every ASCII test here and fails
/// only on these.
const POSITION_CORPUS: &[&str] = &[
    "[1,\n 2,\n 3",
    "{\n  \"a\": 1,\n  \"b\": }\n}",
    "[\n\t\t1,\n]",
    "{\"é\": \"ü\", \"x\": }",
    "[\n  \"日本語\", ]\n",
    "[1, \"😀\" 2]",
    "\"\\q\"",
    "{\n\n\n",
];

/// Where an error happened, and the block that quotes it, have to agree between the two
/// runtimes as exactly as the trees do — otherwise `line:col` is two conventions wearing
/// one name.
#[test]
fn the_two_backends_report_the_same_position() {
    // Hex, because a rendered error spans lines and carries tabs.
    const DRIVER: &str = "\
import importlib.util, sys
spec = importlib.util.spec_from_file_location('generated', sys.argv[1])
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
for hexed in sys.argv[2:]:
    try:
        m.Parser.parse(bytes.fromhex(hexed).decode())
        out = 'parsed'
    except Exception as e:
        out = e.render()
    print(out.encode().hex())
";
    let Some(module) = python_module("json", include_str!("../grammar/json.peg")) else {
        return; // no python3 to ask
    };

    let hex = |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let out = Command::new("python3")
        .arg("-c")
        .arg(DRIVER)
        .arg(&module)
        .args(POSITION_CORPUS.iter().map(|s| hex(s)))
        .env("PYTHONPATH", "runtime/python")
        .env("PYTHONSAFEPATH", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .output()
        .expect("python3 runs");
    assert!(
        out.status.success(),
        "the generated Python parser failed to run:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let theirs: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|line| {
            let bytes: Vec<u8> = (0..line.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&line[i..i + 2], 16).expect("hex"))
                .collect();
            String::from_utf8(bytes).expect("utf-8")
        })
        .collect();

    let ours = rust_trees!(json, POSITION_CORPUS, |_p: &json::Parsed| "parsed".to_string());
    assert_eq!(ours.len(), theirs.len(), "one result per input");
    for ((src, a), b) in POSITION_CORPUS.iter().zip(&ours).zip(&theirs) {
        // `rust_trees!` renders a failure as `!{e}`, which is the one-line form.
        let a = match a.strip_prefix('!') {
            Some(_) => json::Parser::parse(src).expect_err("it just failed").render(),
            None => a.clone(),
        };
        assert_eq!(&a, b, "backends report {src:?} differently");
    }
    assert!(
        ours.iter().filter(|r| r.starts_with('!')).count() >= 7,
        "the corpus is meant to be rejections: {ours:?}"
    );
}
