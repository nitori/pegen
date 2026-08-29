//! One grammar, two backends, the same trees.
//!
//! `PLAN.md` §7 calls this the highest-value infrastructure in the project, and §8 makes
//! Rust the oracle: every other backend is diffed against it, so a divergence is not
//! "a bug somewhere" but "a bug in that backend".
//!
//! The Python parser is generated fresh each run rather than checked in. It is not the
//! reviewable artifact the Rust one is — nothing here reads it — and regenerating costs
//! milliseconds.

use std::path::{Path, PathBuf};
use std::process::Command;

use pegen::backend::python;

mod expr {
    include!("generated/expr_parser.rs");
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

/// Run the generated Python parser over `inputs`, returning one line each.
///
/// `None` when there is no python3 to ask, so the suite still runs without one.
/// Everything crosses the process boundary hex-encoded, so no escaping convention has
/// to agree between the two languages.
fn python_trees(grammar: &str, name: &str, inputs: &[&str]) -> Option<Vec<String>> {
    const DRIVER: &str = "\
import importlib.util, sys
spec = importlib.util.spec_from_file_location('generated', sys.argv[1])
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
from pegen_runtime import sexp
for hexed in sys.argv[2:]:
    src = bytes.fromhex(hexed).decode()
    try:
        print(sexp(m.Parser.parse(src)))
    except Exception as e:
        print('!' + str(e))
";
    let opts = python::Options::default();
    let code = pegen::generate_python(grammar, &opts).expect("grammar should generate");

    let dir: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR")).join("differential");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let module = dir.join(format!("{name}_parser.py"));
    std::fs::write(&module, &code).expect("write generated parser");

    let hex = |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let out = Command::new("python3")
        .arg("-c")
        .arg(DRIVER)
        .arg(&module)
        .args(inputs.iter().map(|s| hex(s)))
        .env("PYTHONPATH", "runtime/python")
        // No `__pycache__`. Its validation is mtime-and-size, which is not reliable on a
        // Windows-backed mount — a stale cache once made this harness compare against a
        // runtime that was no longer on disk, and a test that can lie is worse than none.
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .ok()?;

    assert!(
        out.status.success(),
        "the generated Python parser failed to run:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(
        String::from_utf8(out.stdout)
            .expect("utf-8")
            .lines()
            .map(str::to_string)
            .collect(),
    )
}

/// The Rust side of the same corpus, in the same one-line-per-input form.
fn rust_trees(inputs: &[&str]) -> Vec<String> {
    inputs
        .iter()
        .map(|src| match expr::Parser::parse(src) {
            Ok(node) => node.sexp(),
            Err(e) => format!("!{e}"),
        })
        .collect()
}

#[test]
fn the_two_backends_build_the_same_generic_tree() {
    let grammar = include_str!("../grammar/expr.peg");
    let Some(theirs) = python_trees(grammar, "expr", EXPR_CORPUS) else {
        eprintln!("skipped: no python3");
        return;
    };
    let ours = rust_trees(EXPR_CORPUS);

    assert_eq!(ours.len(), theirs.len(), "one line per input");
    for ((src, a), b) in EXPR_CORPUS.iter().zip(&ours).zip(&theirs) {
        assert_eq!(a, b, "backends disagree on {src:?}");
    }
}

#[test]
fn the_corpus_covers_both_outcomes() {
    // A harness that only ever saw successes would not be checking the error path, and
    // a stray `!` prefix on every line would still pass.
    let ours = rust_trees(EXPR_CORPUS);
    assert!(
        ours.iter().any(|t| t.starts_with('!')),
        "no rejected input in the corpus"
    );
    assert!(
        ours.iter().any(|t| !t.starts_with('!')),
        "no accepted input in the corpus"
    );
}
