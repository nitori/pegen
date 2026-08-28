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

// ---- forced items (`&&`) -----------------------------------------------------

fn json_error(src: &str) -> pegen::runtime::ParseError {
    json::Parser::parse(src).expect_err("should have been rejected")
}

#[test]
fn an_unclosed_container_names_the_delimiter_it_wanted() {
    // `'{' a=','.member+ &&'}'` — the forced item commits, so the failure is reported
    // where the `}` was due rather than as a generic failure of `start`.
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
    // The commit must happen only after the members have matched: an empty object still
    // has to reach the first alternative, and nesting must not trip the outer `&&`.
    for good in ["{}", "[]", "{\"a\": 1}", "[[1], {\"b\": []}]"] {
        assert!(json::Parser::parse(good).is_ok(), "should still parse {good:?}");
    }
}

#[test]
fn an_unforced_failure_still_backtracks_to_a_generic_error() {
    // The boundary of what `&&` buys here. A bare `{` never reaches the forced item: the
    // first alternative fails on `}`, the second fails inside `member+`, and both are
    // ordinary soft failures. Catching this needs either a third alternative written
    // solely to fail (`'{' &&'}'`) or milestone 9's `invalid_*` pass.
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
    for (grammar, generated, path) in [
        (
            include_str!("../grammar/json.peg"),
            include_str!("generated/json_parser.rs"),
            "tests/generated/json_parser.rs",
        ),
        (
            include_str!("../grammar/expr.peg"),
            include_str!("generated/expr_parser.rs"),
            "tests/generated/expr_parser.rs",
        ),
    ] {
        let fresh = pegen::generate_rust(grammar, &Options::default())
            .expect("grammar should generate");
        assert_eq!(
            fresh, generated,
            "{path} is stale — regenerate it with `cargo run -- gen-rust`"
        );
    }
}

// ---- what the backend refuses -----------------------------------------------

#[test]
fn left_recursion_is_refused_rather_than_emitted() {
    // A generated parser for a left-recursive rule would recurse at the same input
    // position and overflow the stack, so refusing is the only safe answer until
    // milestone 5 implements seed-and-grow.
    let src = include_str!("../grammar/calc.peg");
    let err = pegen::generate_rust(src, &Options::default()).unwrap_err();
    assert!(err.msg.contains("left-recursive"), "got: {}", err.msg);
    assert!(err.notes.iter().any(|n| n.contains("milestone 5")));
}

#[test]
fn indirect_left_recursion_is_detected() {
    let src = "start: a\na: b '+'\nb: a\n";
    let err = pegen::generate_rust(src, &Options::default()).unwrap_err();
    assert!(err.msg.contains("left-recursive"), "got: {}", err.msg);
}

#[test]
fn left_recursion_through_a_nullable_prefix_is_detected() {
    // `a: b? a` really is left-recursive, because `b?` may consume nothing.
    let src = "start: a\na: b? a 'x'\nb: 'y'\n";
    let err = pegen::generate_rust(src, &Options::default()).unwrap_err();
    assert!(err.msg.contains("left-recursive"), "got: {}", err.msg);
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
    ] {
        assert!(pegen::compile(src).is_ok(), "{src:?} should still parse");
        let err = pegen::generate_rust(src, &Options::default()).unwrap_err();
        assert!(err.msg.contains(expected), "expected {expected:?}, got: {}", err.msg);
    }
}
