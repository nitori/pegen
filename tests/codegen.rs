//! The Rust backend.
//!
//! The generated parsers in `tests/generated/` are checked in and `include!`d here, so
//! rustc compiles them and the tests actually *run* them — a golden-file comparison alone
//! would only prove the generator is consistent, not that its output works.
//!
//! `regenerating_is_byte_identical` keeps the checked-in files honest: change the
//! emitter without regenerating and it fails.

use pegen::backend::rust::Options;

mod json {
    include!("generated/json_parser.rs");
}

mod expr {
    include!("generated/expr_parser.rs");
}

mod calc {
    include!("generated/calc_parser.rs");
}

/// The same grammar with `--trace`, so both emitter paths are compiled and run.
mod calc_traced {
    include!("generated/calc_traced_parser.rs");
}

// ---- generated parsers actually parse ---------------------------------------

fn json_sexp(src: &str) -> String {
    match json::Parser::parse(src) {
        Ok(node) => node.sexp(),
        Err(e) => panic!("failed to parse {src:?}: {e}"),
    }
}

#[test]
fn json_parses_scalars() {
    // Node names are *rule* names: actions are ignored at this milestone, so the tree
    // says `value`, not the `Num`/`Str` the grammar's actions name.
    assert_eq!(json_sexp("42"), "(start (value 42) <EndMarker>)");
    assert_eq!(json_sexp("\"hi\""), "(start (value \"hi\") <EndMarker>)");
    assert_eq!(json_sexp("true"), "(start (value true) <EndMarker>)");
    assert_eq!(json_sexp("null"), "(start (value null) <EndMarker>)");
}

#[test]
fn json_parses_a_nested_document() {
    let sexp = json_sexp(r#"{"a": [1, 2, {"b": null}], "c": true}"#);
    // Both members of the outer object, and all three array elements, must appear.
    assert!(sexp.contains("\"a\""), "{sexp}");
    assert!(sexp.contains("\"c\""), "{sexp}");
    assert!(sexp.contains("\"b\""), "{sexp}");
}

#[test]
fn gather_produces_a_flat_list_without_separators() {
    // `','.value+` desugars to `_gather_N: value _loop0_M`; the generated code splices
    // the loop's children, so three elements give one flat list and the commas are gone.
    let sexp = json_sexp("[1, 2, 3]");
    assert_eq!(sexp.matches(',').count(), 0, "separators leaked into the tree: {sexp}");
    assert!(
        sexp.contains("(_gather_4 (value 1) (value 2) (value 3))"),
        "expected a flat three-element list, got: {sexp}"
    );
}

#[test]
fn json_empty_containers_use_the_first_alternative() {
    assert!(json::Parser::parse("{}").is_ok());
    assert!(json::Parser::parse("[]").is_ok());
}

#[test]
fn json_rejects_malformed_input() {
    for bad in ["{", "[1,", "{\"a\" 1}", "tru", ""] {
        assert!(json::Parser::parse(bad).is_err(), "should have rejected {bad:?}");
    }
}

// ---- declared tokens ----------------------------------------------------------

#[test]
fn json_lexes_negative_numbers_as_one_token() {
    // The milestone 3 case. `NUMBER` owns its leading `-` in json.peg, so this is one
    // token; the hand-written tokeniser it replaced always made `-` an operator.
    assert_eq!(json_sexp("-1.5"), "(start (value -1.5) <EndMarker>)");
    assert_eq!(json_sexp("[-1, 2e10, -3.5e-2]").matches('-').count(), 3);
}

#[test]
fn the_same_lexeme_splits_differently_per_grammar() {
    // Nothing in the generator decides this — expr.peg leaves `-` to the grammar, so
    // `1 - 2` is three tokens there and `-1` is one in JSON.
    assert!(expr::Parser::parse("1 - 2").is_ok());
    assert_eq!(calc_sexp("1 - 2").matches('-').count(), 1);
    assert!(json::Parser::parse("1 - 2").is_err(), "JSON has no `-` operator");
}

#[test]
fn declaration_order_decides_the_match() {
    // First match wins, so a prefix pattern declared first shadows a longer one.
    let ordered = "tokens { FLOAT = /[0-9]+\\.[0-9]+/ INT = /[0-9]+/ skip = /[ ]+/ }\n\
                   start: FLOAT ENDMARKER\n";
    let shadowed = "tokens { INT = /[0-9]+/ FLOAT = /[0-9]+\\.[0-9]+/ skip = /[ ]+/ }\n\
                    start: FLOAT ENDMARKER\n";

    let a = pegen::compile(ordered).unwrap();
    let b = pegen::compile(shadowed).unwrap();
    assert_eq!(a.tokens[0].name, "FLOAT");
    assert_eq!(b.tokens[0].name, "INT");
}

#[test]
fn a_grammar_without_a_tokens_block_gets_the_built_in_set() {
    let out = pegen::generate_rust("start: NAME ENDMARKER\n", &Options::default()).unwrap();
    assert!(out.contains(r#"const TOKEN_NAMES: &[&str] = &["NAME", "NUMBER", "STRING"]"#));
}

#[test]
fn an_undeclared_token_is_refused() {
    let src = "tokens { NAME = /[a-z]+/ }\nstart: NUMBER ENDMARKER\n";
    let err = pegen::generate_rust(src, &Options::default()).unwrap_err();
    assert!(err.msg.contains("unknown token type `NUMBER`"), "{}", err.msg);
    assert!(err.notes.iter().any(|n| n.contains("declared token types: NAME")));
}

#[test]
fn token_names_must_be_upper_case() {
    let err = pegen::compile("tokens { num = /[0-9]+/ }\nstart: NAME\n").unwrap_err();
    assert!(err.msg.contains("must be upper case"), "{}", err.msg);
}

#[test]
fn a_duplicate_token_is_refused() {
    let src = "tokens { NAME = /[a-z]+/ NAME = /[A-Z]+/ }\nstart: NAME\n";
    let err = pegen::compile(src).unwrap_err();
    assert!(err.msg.contains("declared more than once"), "{}", err.msg);
}

// ---- left recursion ----------------------------------------------------------

fn calc_sexp(src: &str) -> String {
    match calc::Parser::parse(src) {
        Ok(node) => node.sexp(),
        Err(e) => panic!("failed to parse {src:?}: {e}"),
    }
}

#[test]
fn left_recursion_produces_a_left_leaning_tree() {
    // The whole point: `1 - 2 - 3` must group as `(1 - 2) - 3`, so the nested `expr`
    // sits on the left. A repetition rewrite cannot express this.
    let sexp = calc_sexp("1 - 2 - 3");
    assert!(sexp.starts_with("(start (expr (expr (expr (term"), "{sexp}");
    assert!(sexp.ends_with("3)))) <EndMarker>)"), "{sexp}");
}

#[test]
fn precedence_survives_left_recursion() {
    // `*` binds tighter, so the multiplication must be nested under the addition.
    let sexp = calc_sexp("1 + 2 * 3");
    let add = sexp.find('+').expect("no +");
    let mul = sexp.find('*').expect("no *");
    assert!(add < mul, "`*` should be deeper than `+`: {sexp}");
}

#[test]
fn calc_parses_the_shapes_the_grammar_declares() {
    for src in ["1", "a", "-1", "1 + 2", "(1 + 2) * 3", "1 - -2", "a / b / c"] {
        assert!(calc::Parser::parse(src).is_ok(), "should have parsed {src:?}");
    }
}

#[test]
fn calc_rejects_malformed_input() {
    for bad in ["1 +", "(1", "* 2", "1 2", ""] {
        assert!(calc::Parser::parse(bad).is_err(), "should have rejected {bad:?}");
    }
}

#[test]
fn seed_and_grow_terminates_on_deep_input() {
    // A naive left-recursive parser overflows the stack here.
    let src = (0..500).map(|i| i.to_string()).collect::<Vec<_>>().join(" + ");
    assert!(calc::Parser::parse(&src).is_ok());
}

#[test]
fn the_traced_variant_parses_identically() {
    // Tracing must be observation only. It also proves the `--trace` emitter compiles.
    for src in ["1 - 2 - 3", "1 + 2 * 3", "(1 + 2) * 3", "-x"] {
        let plain = calc::Parser::parse(src).unwrap().sexp();
        let traced = calc_traced::Parser::parse(src).unwrap().sexp();
        assert_eq!(plain, traced, "{src}");
    }
}

#[test]
fn the_memo_flag_emits_a_cache_layer_and_nothing_else_does() {
    let out = pegen::generate_rust("start: e ENDMARKER\ne (memo): NAME\n", &Options::default())
        .unwrap();
    assert!(out.contains("rt::memo(self, 1, Self::r_e_body)"), "{out}");
    // Opt-in: an unflagged rule is a single function, with no body split at all.
    assert!(!out.contains("r_start_body"), "{out}");

    // The third traced shape. `calc_traced` compiles the other two; no checked-in
    // grammar combines `--trace` with a plain `(memo)` rule, so assert it here.
    let opts = Options { trace: true, ..Default::default() };
    let traced = pegen::generate_rust("start: e ENDMARKER\ne (memo): NAME\n", &opts).unwrap();
    assert!(
        traced.contains("rt::traced(\"e\", self, |_p| rt::memo(_p, 1, Self::r_e_body))"),
        "{traced}"
    );
}

#[test]
fn indirect_left_recursion_is_still_refused() {
    let err = pegen::generate_rust("start: a\na: b '+'\nb: a\n", &Options::default())
        .unwrap_err();
    assert!(err.msg.contains("indirectly left-recursive"), "{}", err.msg);
}

// ---- forced items (`&&`) -----------------------------------------------------

fn json_error(src: &str) -> pegen::runtime::ParseError {
    json::Parser::parse(src).expect_err("should have been rejected")
}

#[test]
fn an_unclosed_container_names_the_delimiter_it_wanted() {
    let e = json_error("{\"a\": 1");
    assert_eq!(e.msg, "expected '}', found end of input");
    assert_eq!(e.pos, 7, "should point at the end of the input, not the start");

    assert_eq!(json_error("[1, 2").msg, "expected ']', found end of input");
}

#[test]
fn a_forced_item_reports_the_token_that_was_actually_there() {
    let e = json_error("{\"a\": 1 \"b\"");
    assert_eq!(e.msg, "expected '}', found `\"b\"`");
    assert_eq!(e.pos, 8);
}

#[test]
fn forcing_a_delimiter_does_not_break_the_valid_parses() {
    // The commit must land only after the members matched: `{}` still needs the first alt.
    for good in ["{}", "[]", "{\"a\": 1}", "[[1], {\"b\": []}]"] {
        assert!(json::Parser::parse(good).is_ok(), "should still parse {good:?}");
    }
}

#[test]
fn an_unforced_failure_still_backtracks_to_a_generic_error() {
    // A bare `{` never reaches the forced item; both alternatives fail softly first.
    assert_eq!(json_error("{").msg, "syntax error");
}

#[test]
fn expr_parses_arithmetic() {
    for src in ["1", "1 + 2", "a * (b - 3)", "-x", "2 ** 3 ** 4", "f(1, 2, 3)", "g()"] {
        assert!(expr::Parser::parse(src).is_ok(), "should have parsed {src:?}");
    }
}

#[test]
fn expr_rejects_malformed_input() {
    for bad in ["1 +", "(1", "f(1,", "* 2"] {
        assert!(expr::Parser::parse(bad).is_err(), "should have rejected {bad:?}");
    }
}

#[test]
fn optional_items_are_absent_from_the_tree_when_unmatched() {
    // `power: atom ['**' factor]` — the optional contributes children only when present.
    let with = expr::Parser::parse("2 ** 3").unwrap().sexp();
    let without = expr::Parser::parse("2").unwrap().sexp();
    assert!(with.contains("**"), "{with}");
    assert!(!without.contains("**"), "{without}");
    assert!(with.len() > without.len());
}

// ---- the checked-in output stays current ------------------------------------

#[test]
fn regenerating_is_byte_identical() {
    let plain = Options::default();
    let traced = Options { trace: true, ..Default::default() };

    for (grammar, generated, opts, path) in [
        (
            include_str!("../grammar/json.peg"),
            include_str!("generated/json_parser.rs"),
            &plain,
            "tests/generated/json_parser.rs",
        ),
        (
            include_str!("../grammar/expr.peg"),
            include_str!("generated/expr_parser.rs"),
            &plain,
            "tests/generated/expr_parser.rs",
        ),
        (
            include_str!("../grammar/calc.peg"),
            include_str!("generated/calc_parser.rs"),
            &plain,
            "tests/generated/calc_parser.rs",
        ),
        (
            include_str!("../grammar/calc.peg"),
            include_str!("generated/calc_traced_parser.rs"),
            &traced,
            "tests/generated/calc_traced_parser.rs",
        ),
    ] {
        let fresh = pegen::generate_rust(grammar, opts).expect("grammar should generate");
        assert_eq!(fresh, generated, "{path} is stale — see tests/generated/README.md");
    }
}

// ---- what the backend refuses -----------------------------------------------

#[test]
fn direct_left_recursion_is_marked_but_not_refused() {
    let ir = pegen::compile(include_str!("../grammar/calc.peg")).unwrap();
    for name in ["expr", "term"] {
        let r = ir.rules.iter().find(|r| r.name == name).unwrap();
        assert!(r.left_recursive && !r.left_recursive_indirect, "{name}");
    }
}

#[test]
fn left_recursion_through_a_nullable_prefix_is_detected() {
    // `a: b? a` really is left-recursive, because `b?` may consume nothing.
    let ir = pegen::compile("start: a\na: b? a 'x'\nb: 'y'\n").unwrap();
    assert!(ir.rules.iter().find(|r| r.name == "a").unwrap().left_recursive);
}

#[test]
fn a_non_left_recursive_grammar_is_not_flagged() {
    let ir = pegen::compile(include_str!("../grammar/expr.peg")).unwrap();
    assert!(ir.rules.iter().all(|r| !r.left_recursive), "{}", ir.dump());
}

#[test]
fn unsupported_constructs_fail_at_codegen_not_at_parse() {
    // Milestone 1 parses the full surface; the backend is what draws the line.
    for (src, expected) in [
        ("start: 'a' ~ 'b'\n", "cut operator"),
        ("start: INDENT 'a'\n", "unknown token type"),
        // Ungated, this would run in the normal pass and reject valid input.
        ("start: NAME | bad\nbad (error): NUMBER\n", "error-recovery rule"),
    ] {
        assert!(pegen::compile(src).is_ok(), "{src:?} should still parse");
        let err = pegen::generate_rust(src, &Options::default()).unwrap_err();
        assert!(err.msg.contains(expected), "expected {expected:?}, got: {}", err.msg);
    }
}

// ---- a real document ---------------------------------------------------------

/// A file rather than a string literal, because the inline cases above are all one line
/// and a page of them still would not cover what a document does: newlines and tabs
/// between tokens, multi-byte text, escapes, and nesting.
#[test]
fn the_json_parser_reads_a_whole_file() {
    let src = include_str!("fixtures/sample.json");
    let sexp = match json::Parser::parse(src) {
        Ok(node) => node.sexp(),
        Err(e) => panic!("failed to parse sample.json: {e}"),
    };

    // Multi-byte text survives the byte-oriented tokeniser intact.
    assert!(sexp.contains("héllo wörld ☃ 😀 日本語"), "unicode was mangled");
    // A `\"` inside a string must not end it.
    assert!(sexp.contains(r#"quote:\" backslash:\\"#), "escapes were mangled");
    // Every member of the top-level object is present.
    for key in ["name", "version", "released", "homepage", "tags", "numbers", "deep"] {
        assert!(sexp.contains(&format!("\"{key}\"")), "lost member `{key}`");
    }
}

#[test]
fn a_raw_control_character_in_a_string_is_rejected() {
    // RFC 8259 requires these escaped. The token pattern excludes `\x00-\x1f`.
    assert!(json::Parser::parse("\"a\nb\"").is_err(), "raw newline");
    assert!(json::Parser::parse("\"a\tb\"").is_err(), "raw tab");
    assert!(json::Parser::parse(r#""a\nb""#).is_ok(), "the escape is still fine");
}

#[test]
fn json_handles_depth_and_bulk() {
    let deep = format!("{}1{}", "[".repeat(64), "]".repeat(64));
    assert!(json::Parser::parse(&deep).is_ok(), "64 levels of nesting");

    let wide: String = (0..5000).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    assert!(json::Parser::parse(&format!("[{wide}]")).is_ok(), "5000 elements");

    let objects: String =
        (0..1000).map(|i| format!("{{\"k\":{i}}}")).collect::<Vec<_>>().join(",");
    assert!(json::Parser::parse(&format!("[{objects}]")).is_ok(), "1000 objects");
}
