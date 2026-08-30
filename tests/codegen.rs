//! The Rust backend.
//!
//! The generated parsers in `tests/generated/` are checked in and `include!`d here, so
//! rustc compiles them and the tests actually *run* them — a golden-file comparison alone
//! would only prove the generator is consistent, not that its output works.
//!
//! `regenerating_is_byte_identical` keeps the checked-in files honest: change the
//! emitter without regenerating and it fails.

use pegen::backend::rust::Options;

mod oracle;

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

/// The action-DSL coverage grammar. `tests/actions.rs` checks that it type-checks; this
/// is where the *emitter* for `++`, `::`, `??`, `flatten` and projection gets compiled,
/// since no real grammar here uses them.
mod actions {
    include!("generated/actions_parser.rs");
}

mod blocks {
    include!("generated/blocks_parser.rs");
}

/// `(error)` rules and the two-pass driver — milestone 9.
mod errors {
    include!("generated/errors_parser.rs");
}

/// The grammar of grammar files, parsed by a parser pegen generated from it — milestone
/// 8. The bootstrap in `src/meta` stays as the oracle it is checked against.
mod meta_gen {
    include!("generated/meta_parser.rs");
}

// ---- generated parsers actually parse ---------------------------------------

/// Render a parsed document back to compact JSON.
///
/// `json.peg` declares an AST, so the parser hands back the nodes its actions built —
/// `Object`, `Member`, `Str` — not a generic tree of rule names. Rendering exercises
/// every variant and every field, which makes a round-trip a stronger assertion than
/// any single-shape comparison: a `Str` whose value went missing cannot survive it.
fn json_render(ast: &json::Ast, r: json::ValueRef) -> String {
    match &ast[r].kind {
        json::ValueKind::Object { members } => {
            let inner: Vec<String> = members
                .iter()
                .map(|m| {
                    let m = &ast[*m];
                    format!("{}:{}", json_quote(&m.key), json_render(ast, m.value))
                })
                .collect();
            format!("{{{}}}", inner.join(","))
        }
        json::ValueKind::Array { items } => {
            let inner: Vec<String> = items.iter().map(|i| json_render(ast, *i)).collect();
            format!("[{}]", inner.join(","))
        }
        json::ValueKind::Str { value } => json_quote(value),
        json::ValueKind::Num { value } => value.clone(),
        json::ValueKind::Bool { value } => value.to_string(),
        json::ValueKind::Null => "null".to_string(),
    }
}

/// Re-encode a cooked string. `strings = json` resolves the escapes, so a round-trip
/// through this proves they were resolved *correctly* and not merely consistently.
fn json_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_text(src: &str) -> String {
    match json::Parser::parse(src) {
        Ok(p) => json_render(&p.ast, p.root),
        Err(e) => panic!("failed to parse {src:?}: {e}"),
    }
}

#[test]
fn json_parses_scalars() {
    // Each of these is a different `Value` variant, built by a different action.
    assert_eq!(json_text("42"), "42");
    assert_eq!(json_text("\"hi\""), "\"hi\"");
    assert_eq!(json_text("true"), "true");
    assert_eq!(json_text("null"), "null");
}

/// The value of the one string in a document that is a single string.
fn json_str(src: &str) -> String {
    let p = json::Parser::parse(src).unwrap_or_else(|e| panic!("failed on {src:?}: {e}"));
    match &p.ast[p.root].kind {
        json::ValueKind::Str { value } => value.clone(),
        other => panic!("expected a string, got {other:?}"),
    }
}

#[test]
fn a_string_dialect_resolves_the_escapes() {
    // Expectations from json.org rather than from either runtime — a harness that only
    // compared the two would pass on a shared mistake.
    assert_eq!(json_str(r#""plain""#), "plain");
    assert_eq!(json_str(r#""a\nb""#), "a\nb");
    assert_eq!(json_str(r#""\b\f\n\r\t""#), "\u{8}\u{c}\n\r\t");
    assert_eq!(json_str(r#""\"\\\/""#), "\"\\/");
    assert_eq!(json_str("\"\\u0041\""), "A");
    assert_eq!(json_str("\"\\u00e9\""), "é");
    // A surrogate pair is one scalar, not two.
    assert_eq!(json_str("\"\\ud83d\\ude00\""), "😀");
    assert_eq!(json_str("\"\\ud83d\\ude00\"").chars().count(), 1);
    // Only the escapes are resolved: text outside them is carried through as written.
    assert_eq!(json_str("\"日本語\""), "日本語");
}

// ---- where an error happened -------------------------------------------------

/// A column is a count of characters, so a multi-byte character above the error moves it
/// by one and not by its encoded length.
///
/// The byte offset stays what it was: the parser knows offsets, and line and column are a
/// view of them.
#[test]
fn a_column_counts_characters_and_not_bytes() {
    // `,` is the 10th character and the 12th byte: `é` and `ü` cost two each.
    let err = json::Parser::parse(r#"{"é": "ü", "x": }"#).expect_err("`}` is not a value");
    let at = err.at.as_ref().expect("the parser located it");
    assert_eq!((at.line, at.col), (1, 10));
    assert_eq!(err.pos, 11, "the byte offset is still the byte offset");
}

#[test]
fn a_tab_is_one_column() {
    // Two tabs then `1,`, so the `,` is the 4th character of its line. Any other tab
    // policy would put it at 10.
    let err = json::Parser::parse("[\n\t\t1,\n]").expect_err("a trailing comma is not valid");
    let at = err.at.as_ref().expect("the parser located it");
    assert_eq!((at.line, at.col), (2, 4));
    assert_eq!(err.pos, 5, "the byte offset is still the byte offset");
}

/// The caret has to land under what the column names, which holds only if the padding
/// expands a tab exactly as the quoted line above it does.
#[test]
fn the_caret_lines_up_under_a_tab_indented_line() {
    let err = json::Parser::parse("[\n\t1 2\n]").expect_err("`2` is not a separator");
    assert_eq!(
        err.render(),
        "expected ']', found `2` at 2:4\n  |\n2 |     1 2\n  |       ^"
    );
}

#[test]
fn an_error_that_was_never_located_still_says_where_it_was() {
    let bare = pegen::runtime::ParseError::new("nothing located this", 42);
    assert_eq!(bare.to_string(), "nothing located this at byte 42");
    assert_eq!(bare.render(), bare.to_string(), "no line to quote, so no block");
}

#[test]
fn a_bad_escape_is_refused_where_it_stands() {
    for (src, expected) in [
        (r#""\q""#, "unknown escape `\\q`"),
        (r#""\u00""#, "four hexadecimal digits"),
        (r#""\ud83d""#, "unpaired surrogate escape"),
        (r#""\udc00x""#, "unpaired surrogate escape"),
    ] {
        let err = json::Parser::parse(src).expect_err(src);
        assert!(err.msg.contains(expected), "for {src}: {}", err.msg);
        // The escape's position, not the token's — the backslash is at index 1.
        assert_eq!(err.pos, 1, "for {src}");
    }
}

#[test]
fn a_dialect_owns_the_token_it_supplies() {
    let src = "lexer { strings = json tokens { STRING = /x/ } }\nstart: STRING\n";
    let err = pegen::compile(src).unwrap_err();
    assert!(err.msg.contains("supplied by `strings`"), "{}", err.msg);
}

#[test]
fn json_parses_a_nested_document() {
    // A full round-trip: every member, element and scalar has to come back in order.
    assert_eq!(
        json_text(r#"{"a": [1, 2, {"b": null}], "c": true}"#),
        r#"{"a":[1,2,{"b":null}],"c":true}"#
    );
}

#[test]
fn gather_produces_a_flat_list_without_separators() {
    // `','.value+` desugars to `_gather_N: value _loop0_M`. The separator is dropped and
    // the two halves are spliced, so the field holds three elements and not a pair.
    let p = json::Parser::parse("[1, 2, 3]").unwrap();
    let json::ValueKind::Array { items } = &p.ast[p.root].kind else {
        panic!("expected an array");
    };
    assert_eq!(items.len(), 3, "expected a flat three-element list");
    assert_eq!(json_render(&p.ast, p.root), "[1,2,3]");
}

#[test]
fn nodes_carry_the_span_of_what_they_matched() {
    // Spans are attached by the generator, never written in the grammar.
    let src = r#"{"a": [1, 22]}"#;
    let p = json::Parser::parse(src).unwrap();

    let root = &p.ast[p.root];
    assert_eq!((root.span.start, root.span.end), (0, src.len()));

    let json::ValueKind::Object { members } = &root.kind else { panic!("expected an object") };
    let json::ValueKind::Array { items } = &p.ast[p.ast[members[0]].value].kind else {
        panic!("expected an array")
    };
    let second = &p.ast[items[1]];
    assert_eq!(&src[second.span.start..second.span.end], "22");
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
    // `NUMBER` owns its leading `-` in json.peg, so this is one token rather than an
    // operator and a number.
    assert_eq!(json_text("-1.5"), "-1.5");
    assert_eq!(json_text("[-1, 2e10, -3.5e-2]"), "[-1,2e10,-3.5e-2]");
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
    let ordered = "lexer { tokens { FLOAT = /[0-9]+\\.[0-9]+/ INT = /[0-9]+/ skip = /[ ]+/ } }\n\
                   start: FLOAT ENDMARKER\n";
    let shadowed = "lexer { tokens { INT = /[0-9]+/ FLOAT = /[0-9]+\\.[0-9]+/ skip = /[ ]+/ } }\n\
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
    let src = "lexer { tokens { NAME = /[a-z]+/ } }\nstart: NUMBER ENDMARKER\n";
    let err = pegen::generate_rust(src, &Options::default()).unwrap_err();
    assert!(err.msg.contains("unknown token type `NUMBER`"), "{}", err.msg);
    assert!(err.notes.iter().any(|n| n.contains("declared token types: NAME")));
}

#[test]
fn token_names_must_be_upper_case() {
    let err = pegen::compile("lexer { tokens { num = /[0-9]+/ } }\nstart: NAME\n").unwrap_err();
    assert!(err.msg.contains("must be upper case"), "{}", err.msg);
}

#[test]
fn a_duplicate_token_is_refused() {
    let src = "lexer { tokens { NAME = /[a-z]+/ NAME = /[A-Z]+/ } }\nstart: NAME\n";
    let err = pegen::compile(src).unwrap_err();
    assert!(err.msg.contains("declared more than once"), "{}", err.msg);
}

// ---- left recursion ----------------------------------------------------------

/// `1 - 2 - 3` as `(- (- 1 2) 3)`. Written over the declared AST, so the shape it
/// reports is the shape the actions built rather than the shape of the rules.
fn calc_render(ast: &calc::Ast, r: calc::ExprRef) -> String {
    match &ast[r].kind {
        calc::ExprKind::BinOp { left, op, right } => {
            let op = match op {
                calc::Operator::Add => "+",
                calc::Operator::Sub => "-",
                calc::Operator::Mul => "*",
                calc::Operator::Div => "/",
            };
            format!("({op} {} {})", calc_render(ast, *left), calc_render(ast, *right))
        }
        calc::ExprKind::UnaryOp { op, operand } => {
            let calc::Unaryop::Neg = op;
            format!("(neg {})", calc_render(ast, *operand))
        }
        calc::ExprKind::Num { value } => value.clone(),
        calc::ExprKind::Name { id } => id.clone(),
    }
}

fn calc_sexp(src: &str) -> String {
    match calc::Parser::parse(src) {
        Ok(p) => calc_render(&p.ast, p.root),
        Err(e) => panic!("failed to parse {src:?}: {e}"),
    }
}

#[test]
fn left_recursion_produces_a_left_leaning_tree() {
    // The whole point: `1 - 2 - 3` must group as `(1 - 2) - 3`, so the nested `expr`
    // sits on the left. A repetition rewrite cannot express this.
    assert_eq!(calc_sexp("1 - 2 - 3"), "(- (- 1 2) 3)");
}

#[test]
fn precedence_survives_left_recursion() {
    // `*` binds tighter, so the multiplication must be nested under the addition.
    assert_eq!(calc_sexp("1 + 2 * 3"), "(+ 1 (* 2 3))");
    assert_eq!(calc_sexp("(1 + 2) * 3"), "(* (+ 1 2) 3)");
    assert_eq!(calc_sexp("-a / b"), "(/ (neg a) b)");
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
    // The two modules declare distinct types, so the arenas are compared by their debug
    // rendering — which names the same variants and fields in both.
    for src in ["1 - 2 - 3", "1 + 2 * 3", "(1 + 2) * 3", "-x"] {
        let plain = calc::Parser::parse(src).unwrap();
        let traced = calc_traced::Parser::parse(src).unwrap();
        assert_eq!(format!("{:?}", plain.ast), format!("{:?}", traced.ast), "{src}");
        assert_eq!(plain.root.0, traced.root.0, "{src}");
    }
}

#[test]
fn the_memo_flag_emits_a_cache_layer_and_nothing_else_does() {
    let out = pegen::generate_rust("start: e ENDMARKER\ne (memo): NAME\n", &Options::default())
        .unwrap();
    assert!(out.contains("rt::memo(self, Self::m_r_e, Self::r_e_body)"), "{out}");
    // Opt-in: an unflagged rule is a single function, with no body split at all, and
    // there is no cache field for it either.
    assert!(!out.contains("r_start_body"), "{out}");
    assert!(!out.contains("m_r_start"), "{out}");

    // The third traced shape. `calc_traced` compiles the other two; no checked-in
    // grammar combines `--trace` with a plain `(memo)` rule, so assert it here.
    let opts = Options { trace: true, ..Default::default() };
    let traced = pegen::generate_rust("start: e ENDMARKER\ne (memo): NAME\n", &opts).unwrap();
    assert!(
        traced.contains("rt::traced(\"e\", self, |_p| rt::memo(_p, Self::m_r_e, Self::r_e_body))"),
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

// ---- the action DSL, compiled and run ---------------------------------------

/// `raw()` yields the source an alternative matched, spacing included.
///
/// The point is what a reconstruction from tokens would get wrong. `OPERATOR` matches one
/// character, so `->` is two tokens and joining them with spaces gives `- >`, which is no
/// longer the arrow the author wrote. An action body carried through to a target language
/// is exactly this problem, which is why `meta.peg` needs it.
#[test]
fn raw_captures_the_source_and_not_a_reconstruction() {
    let text_of = |src: &str| -> String {
        let p = actions::Parser::parse(src).unwrap_or_else(|e| panic!("{src:?}: {e}"));
        let items = &p.ast[p.root].items;
        let actions::ItemKind::Let { value, .. } = p.ast[items[0]].kind else {
            panic!("expected a let")
        };
        match &p.ast[value].kind {
            actions::ExprKind::Verbatim { text } => text.clone(),
            other => panic!("expected a verbatim, got {other:?}"),
        }
    };

    // Adjacency a token join would lose: each of these is two or three `OPERATOR`s.
    assert_eq!(text_of("let x = quote(a->b)"), "a->b");
    assert_eq!(text_of("let x = quote(x<-1)"), "x<-1");
    // `=` is punctuation the grammar also quotes as `'='`. It still arrives as an
    // `OPERATOR`, because a declared type that matches it in full leaves it out of the
    // literal set — otherwise quoting it elsewhere would remove it from its own type.
    assert_eq!(text_of("let x = quote(x!=1)"), "x!=1");
    assert_eq!(text_of("let x = quote(a<*>b)"), "a<*>b");
    // Spacing the author chose, kept exactly — neither collapsed nor inserted.
    assert_eq!(text_of("let x = quote(a  +   b)"), "a  +   b");
    assert_eq!(text_of("let x = quote(a.b.c)"), "a.b.c");
}

#[test]
fn a_default_supplies_a_value_when_the_optional_did_not_match() {
    // `v=[expr] { Let(name: …, value: v ?? Num(value: "0")) }`
    let present = actions::Parser::parse("let x = 7").unwrap();
    let absent = actions::Parser::parse("let x =").unwrap();

    let value_of = |p: &actions::Parsed| -> String {
        // `module` is a product type, so its fields sit on the struct itself.
        let items = &p.ast[p.root].items;
        let actions::ItemKind::Let { value, .. } = p.ast[items[0]].kind else {
            panic!("expected a let")
        };
        match &p.ast[value].kind {
            actions::ExprKind::Num { value } => value.clone(),
            other => panic!("expected a number, got {other:?}"),
        }
    };

    assert_eq!(value_of(&present), "7");
    assert_eq!(value_of(&absent), "0", "the default should have been built");
}

#[test]
fn flatten_collapses_a_list_of_lists() {
    // `group_items: a=item_run+ { flatten(a) }`, where each run is itself a list.
    let p = actions::Parser::parse("group { let a = 1 let b = 2 let c = 3 }").unwrap();
    let top = &p.ast[p.root].items;
    let actions::ItemKind::Group { items } = &p.ast[top[0]].kind else {
        panic!("expected a group")
    };
    assert_eq!(items.len(), 3, "flatten should have produced one flat list");
}

#[test]
fn an_empty_list_literal_satisfies_a_list_field() {
    // `Call(name: …, args: a ?? [])` with no arguments present.
    let p = actions::Parser::parse("let f = call g()").unwrap();
    let items = &p.ast[p.root].items;
    let actions::ItemKind::Let { value, .. } = p.ast[items[0]].kind else {
        panic!("expected a let")
    };
    let actions::ExprKind::Call { name, args } = &p.ast[value].kind else {
        panic!("expected a call")
    };
    assert_eq!(name, "g");
    assert!(args.is_empty());
}

// ---- the cut operator --------------------------------------------------------

#[test]
fn a_cut_commits_to_its_alternative() {
    // `expr: 'call' ~ NAME '(' [args] ')' | atom`. Once `call` matched, the cut says
    // this alternative is the only reading; a malformed call must not quietly fall
    // through to `atom` and come back as a variable named `call`.
    assert!(actions::Parser::parse("let x = call f()").is_ok());
    assert!(
        actions::Parser::parse("let x = call").is_err(),
        "the cut should have stopped `atom` from matching `call` as a name"
    );

    // Without the cut the same input parses, which is what makes the test meaningful.
    let uncut = include_str!("fixtures/actions.peg").replace("'call' ~ n=NAME", "'call' n=NAME");
    assert!(pegen::generate_rust(&uncut, &Options::default()).is_ok());
}

#[test]
fn the_cut_flag_is_emitted_only_where_the_grammar_asks_for_one() {
    let with = pegen::generate_rust("start: 'a' ~ 'b' | 'c'\n", &Options::default()).unwrap();
    assert!(with.contains("let mut _cut = false;"), "{with}");
    assert!(with.contains("_cut = true;"), "{with}");

    // One guard, after the one alternative that can set the flag. After any other it
    // would be dead: a cut alternative returns at its own guard, so control never
    // reaches the next one with the flag set.
    assert_eq!(with.matches("if _cut").count(), 1, "{with}");

    // A rule without `~` gets no flag, so no `unused_mut` in the generated file.
    let without = pegen::generate_rust("start: 'a' 'b' | 'c'\n", &Options::default()).unwrap();
    assert!(!without.contains("_cut"), "{without}");
}

// ---- generated code is readable ----------------------------------------------

#[test]
fn an_alternative_is_commented_with_the_notation_it_came_from() {
    // The comment exists so a reader can line generated code up against the grammar.
    // Naming a synthetic rule defeats that: `factor _loop0_4` sends them looking for a
    // rule the grammar never mentions.
    //
    // Declared alternatives are quoted from the grammar file, so every one of these is
    // the source line verbatim — including `[args]`, which no reconstruction could
    // recover, because a one-item optional group and `args?` desugar to the same thing.
    let grammar = include_str!("../grammar/expr.peg");
    let out = pegen::generate_rust(grammar, &Options::default()).unwrap();

    for expected in [
        "// term (add_op term)*",     // `e*` over a group
        "// factor (mul_op factor)*",
        "// atom ['**' factor]",
        "// NAME '(' [args] ')'",     // the brackets are in the source, so they survive
        "// ','.expression+",
    ] {
        assert!(out.contains(expected), "missing comment `{expected}`");
    }

    // Every declared alternative appears verbatim somewhere in the grammar.
    for line in out.lines().filter(|l| l.starts_with("        // ")) {
        let text = line.trim_start().trim_start_matches("// ");
        if grammar.contains(text) {
            continue;
        }
        // The rest are synthetic rules, which have no source of their own.
        assert!(
            text.starts_with('(') || text.contains('*') || text.contains('+'),
            "unquoted comment that is not a rebuilt synthetic rule: {text}"
        );
    }

    // No synthetic rule name appears in one. Alternative comments are the indented
    // ones; the file's own prose sits at column zero and may name them freely.
    let comments = out
        .lines()
        .filter(|l| l.starts_with("    ") && l.trim_start().starts_with("// "));
    for line in comments {
        for synthetic in ["_loop0_", "_loop1_", "_gather_", "_tmp_"] {
            assert!(!line.contains(synthetic), "synthetic rule leaked into: {line}");
        }
    }
}

#[test]
fn a_forced_item_comment_matches_the_grammar_line() {
    let out = pegen::generate_rust(include_str!("../grammar/json.peg"), &Options::default())
        .unwrap();
    assert!(out.contains("// '{' a=','.member+ &&'}'"), "{out}");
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
        (
            include_str!("fixtures/actions.peg"),
            include_str!("generated/actions_parser.rs"),
            &plain,
            "tests/generated/actions_parser.rs",
        ),
        (
            include_str!("../grammar/blocks.peg"),
            include_str!("generated/blocks_parser.rs"),
            &plain,
            "tests/generated/blocks_parser.rs",
        ),
        (
            include_str!("../grammar/meta.peg"),
            include_str!("generated/meta_parser.rs"),
            &plain,
            "tests/generated/meta_parser.rs",
        ),
        (
            include_str!("fixtures/errors.peg"),
            include_str!("generated/errors_parser.rs"),
            &plain,
            "tests/generated/errors_parser.rs",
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
    // The front end parses the full surface; the backend is what draws the line.
    let src = "start: INDENT 'a'\n";
    assert!(pegen::compile(src).is_ok(), "{src:?} should still parse");
    let err = pegen::generate_rust(src, &Options::default()).unwrap_err();
    assert!(err.msg.contains("unknown token type"), "got: {}", err.msg);
}

// ---- error recovery -----------------------------------------------------------

/// The message a grammar's `(error)` rules produce, or the tree if it parsed.
fn errors_result(src: &str) -> Result<String, String> {
    match errors::Parser::parse(src) {
        Ok(p) => Ok(p.dump()),
        Err(e) => Err(e.to_string()),
    }
}

/// An `(error)` rule must not be able to reject input the grammar accepts.
///
/// `shadowing` is `start`'s *first* alternative and matches the same `NAME` the last one
/// does. Ungated it would win every time, so this passing is the gate working rather than
/// an accident of ordering.
#[test]
fn error_rules_are_inert_during_a_parse_that_succeeds() {
    assert_eq!(errors_result("hi").unwrap(), r#"(Named name="hi")"#);
    assert_eq!(
        errors_result("(hi)").unwrap(),
        r#"(Wrapped inner=(Named name="hi"))"#
    );
}

#[test]
fn an_error_rule_diagnoses_what_the_first_pass_could_not() {
    assert_eq!(
        errors_result("42").unwrap_err(),
        "expected a name, found the number `42` at 1:1"
    );
    assert_eq!(errors_result("(hi").unwrap_err(), "`(` is never closed at 1:1");
}

/// With nothing to say, the first pass's own report stands — a bad `(error)` rule must
/// not be able to make a message worse (`PLAN.md` §6.2).
#[test]
fn an_undiagnosed_failure_falls_back_to_the_first_pass() {
    assert_eq!(errors_result(")").unwrap_err(), "syntax error at 1:1");
    // Column 2, not 1: the fallback is where the first pass ran out, not where it started.
    assert_eq!(errors_result("(42)").unwrap_err(), "syntax error at 1:2");
}

/// A grammar with no `(error)` rule gets the plain one-pass driver, so nothing pays for
/// a feature it does not use.
#[test]
fn the_second_pass_is_emitted_only_where_it_is_used() {
    let with = pegen::generate_rust(
        include_str!("fixtures/errors.peg"),
        &Options::default(),
    )
    .unwrap();
    let without =
        pegen::generate_rust(include_str!("../grammar/json.peg"), &Options::default()).unwrap();

    assert!(with.contains("error_rules_enabled = true"));
    assert!(!without.contains("error_rules_enabled"));
}

// ---- layout and brackets ------------------------------------------------------

#[test]
fn layout_reserves_the_tokens_it_synthesises() {
    let src = "lexer { indents = python3 tokens { NAME = /[a-z]+/\n NEWLINE = /;/ } }\n\
               start: NAME\n";
    let err = pegen::compile(src).unwrap_err();
    assert!(err.msg.contains("`NEWLINE` is emitted by `indents`"), "{}", err.msg);
}

#[test]
fn a_skip_pattern_may_not_swallow_the_line_structure() {
    // The newline is hidden inside a range rather than written as `\n`, so catching it
    // takes a walk over the pattern rather than a look at its source.
    for pattern in [r"[ \t\r\n]+", r"\s+", r"[\x00-\x20]+"] {
        let src = format!(
            "lexer {{ indents = python3 tokens {{ NAME = /[a-z]+/\n skip = /{pattern}/ }} }}\n\
             start: NAME\n"
        );
        let err = pegen::compile(&src).unwrap_err();
        assert!(
            err.msg.contains("cannot match a newline"),
            "for {pattern:?}: {}",
            err.msg
        );
    }
}

#[test]
fn without_layout_a_skip_pattern_may_still_take_newlines() {
    // Every grammar that declares no `indents` relies on exactly this.
    let src = "lexer { tokens { NAME = /[a-z]+/\n skip = /[ \\t\\r\\n]+/ } }\nstart: NAME\n";
    assert!(pegen::compile(src).is_ok());
}

#[test]
fn layout_token_types_are_appended_after_the_declared_ones() {
    // Appending is what keeps a grammar's existing indices stable when `layout` is added.
    let ir = pegen::compile(include_str!("../grammar/blocks.peg")).unwrap();
    let out = pegen::generate_rust(include_str!("../grammar/blocks.peg"), &Options::default())
        .unwrap();
    assert!(ir.lexer.layout.is_some());
    assert!(
        out.contains(r#"const TOKEN_NAMES: &[&str] = &["NAME", "NUMBER", "NEWLINE", "INDENT", "DEDENT"]"#),
        "{out}"
    );
    // Synthesised, so they carry no pattern of their own.
    assert!(out.contains("const TOKEN_PATTERNS: &[(u32, rt::Dfa)] = &[(0, "), "{out}");
}

#[test]
fn blocks_parses_nested_suites() {
    let p = blocks::Parser::parse("if x:\n    while y:\n        1\n    2\n3\n").unwrap();
    assert_eq!(
        p.dump(),
        "[(If test=(Name id=\"x\") body=[(While test=(Name id=\"y\") \
         body=[(Expr value=(Num value=\"1\"))]) (Expr value=(Num value=\"2\"))]) \
         (Expr value=(Num value=\"3\"))]"
    );
}

#[test]
fn brackets_let_a_construct_span_lines() {
    // The NEWLINEs inside the argument list must not reach the parser at all.
    let p = blocks::Parser::parse("f(1,\n  2,\n  3)\n").unwrap();
    assert!(p.dump().contains("args=[(Num value=\"1\") (Num value=\"2\") (Num value=\"3\")]"));
}

#[test]
fn blank_and_comment_lines_do_not_disturb_the_indent_stack() {
    let dense = blocks::Parser::parse("if x:\n    1\n    2\n").unwrap();
    let sparse =
        blocks::Parser::parse("if x:\n\n    # one\n    1\n\n    # two\n    2\n\n").unwrap();
    assert_eq!(dense.dump(), sparse.dump());
}

#[test]
fn a_tab_advances_to_the_declared_width() {
    // `blocks.peg` says `tab = 8`, so a tab and eight spaces are the same depth.
    let tabbed = blocks::Parser::parse("if x:\n\t1\n").unwrap();
    let spaced = blocks::Parser::parse("if x:\n        1\n").unwrap();
    assert_eq!(tabbed.dump(), spaced.dump());
}

#[test]
fn layout_and_bracket_failures_are_reported_where_they_happen() {
    for (src, expected) in [
        ("if x:\n    1\n  2\n", "unindent does not match any outer indentation level"),
        ("f(1\n", "unclosed `(`"),
        ("[1, [2]\n", "unclosed `[`"),
    ] {
        let err = blocks::Parser::parse(src).unwrap_err();
        assert!(err.msg.contains(expected), "for {src:?}: {}", err.msg);
    }
}

/// What the bootstrap lexer calls each token, for comparison with a generated stream.
///
/// A NEWLINE's text is dropped on both sides: the bootstrap gives it `"\n"` and the
/// runtime leaves it empty, which no rule can observe — NEWLINE is matched and
/// discarded, never read — and an error message quoting a literal newline would be worse
/// than one quoting nothing.
fn bootstrap_labels(src: &str) -> Vec<(String, String)> {
    use pegen::meta::token::TokKind;
    pegen::meta::lexer::lex(src)
        .expect("the bootstrap lexer accepts these")
        .iter()
        .map(|t| {
            if t.kind == TokKind::Newline {
                return ("NEWLINE".to_string(), String::new());
            }
            let label = match t.kind {
                TokKind::Name => "NAME",
                TokKind::Number => "NUMBER",
                TokKind::String => "STRING",
                TokKind::Regex => "REGEX",
                TokKind::Op => "OP",
                TokKind::Newline => "NEWLINE",
                TokKind::Indent => "INDENT",
                TokKind::Dedent => "DEDENT",
                TokKind::EndMarker => "END",
            };
            (label.to_string(), t.text.clone())
        })
        .collect()
}

/// The same, from the parser pegen generated out of `meta.peg`. Punctuation the grammar
/// mentions arrives as a literal rather than as `OP`, which is a difference in how the
/// two tokenisers *label* a character, not in where they cut the input.
fn generated_labels(src: &str) -> Vec<(String, String)> {
    use pegen::runtime::{TokenKind, tokenize};
    tokenize(src, &meta_gen::TABLE)
        .expect("the generated tokeniser accepts these")
        .iter()
        .map(|t| {
            let label = match t.kind {
                TokenKind::Type(k) => meta_gen::TABLE.names[k as usize],
                TokenKind::Literal => "OP",
                TokenKind::EndMarker => "END",
            };
            (label.to_string(), t.text.clone())
        })
        .collect()
}

/// Two trees, compared where they first diverge. A whole `meta.peg` dump is 60KB, and
/// printing both of them says nothing a reader can act on.
fn assert_same_tree(what: &str, theirs: &str, ours: &str) {
    if theirs == ours {
        return;
    }
    let at = theirs
        .char_indices()
        .zip(ours.char_indices())
        .find(|((_, a), (_, b))| a != b)
        .map(|((i, _), _)| i)
        .unwrap_or_else(|| theirs.len().min(ours.len()));

    let from = theirs[..at].char_indices().rev().nth(90).map_or(0, |(i, _)| i);
    let win = |s: &str| {
        let end = s[at.min(s.len())..].char_indices().nth(90).map_or(s.len(), |(i, _)| at + i);
        s[from..end].to_string()
    };
    panic!(
        "{what}: trees differ at byte {at}\n  bootstrap: …{}…\n  generated: …{}…",
        win(theirs),
        win(ours)
    );
}

/// Every grammar in the tree, plus the file that describes them all.
const GRAMMARS: [(&str, &str); 6] = [
    ("meta.peg", include_str!("../grammar/meta.peg")),
    ("json.peg", include_str!("../grammar/json.peg")),
    ("calc.peg", include_str!("../grammar/calc.peg")),
    ("expr.peg", include_str!("../grammar/expr.peg")),
    ("blocks.peg", include_str!("../grammar/blocks.peg")),
    ("actions.peg", include_str!("fixtures/actions.peg")),
];

/// **Milestone 8's gate.** The parser pegen generated from `grammar/meta.peg` builds the
/// same tree as the hand-written bootstrap, for every grammar in the tree — including
/// `meta.peg` itself, which is the parser reading its own source.
///
/// Compared as dumps rather than as values, because the two are different Rust types by
/// construction: one is an arena of generated nodes, the other the hand-written CST. The
/// format is `backend::dump`'s, which neither side chooses, so a difference here is a
/// parsing difference and never a formatting one.
#[test]
fn the_generated_meta_parser_matches_the_bootstrap() {
    for (name, src) in GRAMMARS {
        let theirs = oracle::dump::dump(&oracle::parser::parse(src).expect("the bootstrap accepts these"));
        let ours = meta_gen::Parser::parse(src)
            .unwrap_or_else(|e| panic!("{name}: the generated parser rejected it: {e}"))
            .dump();
        assert_same_tree(name, &theirs, &ours);
    }
}

/// The same, over the shapes no `.peg` in the tree happens to contain — so the gate above
/// is not merely a check that six files avoid the awkward corners.
#[test]
fn the_generated_meta_parser_agrees_on_awkward_grammars() {
    for src in [
        // Every item form, including the ones only `python.gram` uses.
        "f: a? b* c+ ','.d+ &e !g ~ &&h [i j] (k | l)\n",
        "f: a\n    | b\n    | c\n",
        "f[t*] (memo, error): x=a y[u]=b { A(x: x, y: y) }\n",
        "f: a $ { x }\n",
        "f: a $\n",
        // Metas in all three forms, including a triple-quoted one.
        "@simple\n@named value\n@quoted \"text\"\nf: a\n",
        "@subheader \"\"\"\nline one\n\"\"\"\nf: a\n",
        // An `ast` block with a product, a sum and an enumeration.
        "ast { P = (string k, V* vs)\n V = A(string s) | B\n }\nf: a\n",
        // A lexer block with every entry, and a guarded token type.
        "lexer { indents = python3 brackets = \"()\" strings = json\n\
         tokens { A = /a/ | /b/i B = @c@ after '=' | '|' skip = /[ ]+/ } }\nf: A\n",
        // A regex whose delimiter is escaped — the literal keeps the backslash, and only
        // desugaring takes it off.
        "lexer { tokens { A = /a\\/b/ } }\nf: A\n",
        // Actions whose spacing a token join would lose, and nested brackets inside one.
        "f: a { x->y }\n",
        "f: a { self.ast.alloc(x) }\n",
        "f: a { x if op == \"}\" else \"{\" }\n",
        "f: a {}\n",
        "f: a\ng: f\n",
    ] {
        let theirs = oracle::dump::dump(&oracle::parser::parse(src).expect("the bootstrap accepts these"));
        let ours = meta_gen::Parser::parse(src)
            .unwrap_or_else(|e| panic!("the generated parser rejected {src:?}: {e}"))
            .dump();
        assert_same_tree(&format!("{src:?}"), &theirs, &ours);
    }
}

/// A diagnostic the bootstrap produces by hand, reproduced by a rule in the grammar.
///
/// This is what `(error)` rules are for, and what a replacement for `src/meta/parser.rs`
/// would otherwise silently drop: a message no grammar rule accounts for.
#[test]
fn the_generated_meta_parser_diagnoses_a_misplaced_tokens_block() {
    let src = "tokens { A = /a/ }\nstart: A\n";
    let expected = "`tokens` must be declared inside a `lexer { … }` block";

    let theirs = oracle::parser::parse(src).expect_err("the bootstrap rejects this");
    assert!(theirs.msg.contains(expected), "bootstrap said: {}", theirs.msg);

    let ours = meta_gen::Parser::parse(src).expect_err("the generated parser rejects it too");
    assert!(ours.msg.contains(expected), "generated said: {}", ours.msg);
}

/// Milestone 8's gate: the tokeniser generated from `grammar/meta.peg` cuts a grammar
/// file exactly where the hand-written bootstrap does.
///
/// This is the check the `after` guard exists for. `/` is division and `@` introduces a
/// meta everywhere except directly after `=` or `|`, and getting that wrong shows up
/// here as a whole file lexing differently.
#[test]
fn the_generated_meta_tokeniser_matches_the_bootstrap() {
    let files = [
        ("meta.peg", include_str!("../grammar/meta.peg")),
        ("json.peg", include_str!("../grammar/json.peg")),
        ("calc.peg", include_str!("../grammar/calc.peg")),
        ("expr.peg", include_str!("../grammar/expr.peg")),
        ("blocks.peg", include_str!("../grammar/blocks.peg")),
        ("actions.peg", include_str!("fixtures/actions.peg")),
    ];

    for (name, src) in files {
        let (theirs, ours) = (bootstrap_labels(src), generated_labels(src));
        assert_eq!(theirs.len(), ours.len(), "{name}: token count differs");
        for (i, (t, o)) in theirs.iter().zip(&ours).enumerate() {
            assert_eq!(t, o, "{name}: token {i} differs");
        }
    }
}

/// The lexical corners no `.peg` in the tree happens to contain.
#[test]
fn the_generated_meta_tokeniser_agrees_on_the_awkward_cases() {
    for src in [
        // `@…@` is a regex only after `=`; elsewhere `@` introduces a meta. Getting this
        // wrong is invisible in every grammar here, since none uses the `@` form.
        "lexer { tokens { A = @https?://x@ } }\nstart: A\n",
        "lexer { tokens { A = @foo|bar@i } }\nstart: A\n",
        "@header \"x\"\nstart: NAME\n",
        // `/` after a name is division inside an action, not the start of a pattern.
        "start: a=NAME { a / 2 }\n",
        "start: a=NAME { a @ b }\n",
        // Alternation between patterns: the second is guarded by `|`, not by `=`.
        "lexer { tokens { A = /a/ | /b/ } }\nstart: A\n",
        "lexer { tokens { A = /[0-9]+/ skip = /[ ]+/ } }\nstart: A\n",
        // Numbers: a dot is a fraction only when a digit follows, so `sep.item+` splits.
        "start: ','.item+\n",
        "start: a=NUMBER { 1.5 }\n",
    ] {
        let (theirs, ours) = (bootstrap_labels(src), generated_labels(src));
        assert_eq!(theirs, ours, "for {src:?}");
    }
}

/// The generated layout tokeniser against the hand-written one it was generalised from.
///
/// The differential harness proves the Rust and Python runtimes agree with *each other*,
/// which they would even if both were wrong the same way — the Python one was ported from
/// the Rust one, so correlated error is the likely failure, not divergence. `meta::lexer`
/// is an independent implementation that predates both and is covered by its own tests,
/// so agreeing with it is the check that actually rules that out.
#[test]
fn the_generated_layout_matches_the_bootstrap_lexer() {
    use pegen::meta::token::TokKind;
    use pegen::runtime::{TokenKind, tokenize};

    // Shapes valid in both lexical languages: names, numbers and punctuation, so the
    // only thing that can differ is the layout structure itself.
    let inputs = [
        "a\n",
        "a\n    b\n",
        "a\n    b\n    c\nd\n",
        "a\n    b\n        c\n    d\ne\n",
        "a\n\n    # comment\n    b\n\n",
        "a (\n    b\n) c\n",
        "a [\n  b,\n  c\n]\n",
        "a\n\tb\n        c\n",
        "# leading\na\n",
        "a",
    ];

    let layout = blocks::TABLE.layout.as_ref().expect("blocks declares layout");
    for src in inputs {
        let theirs: Vec<&str> = pegen::meta::lexer::lex(src)
            .expect("the bootstrap lexer accepts these")
            .iter()
            .filter_map(|t| match t.kind {
                TokKind::Newline => Some("NEWLINE"),
                TokKind::Indent => Some("INDENT"),
                TokKind::Dedent => Some("DEDENT"),
                _ => None,
            })
            .collect();

        let ours: Vec<&str> = tokenize(src, &blocks::TABLE)
            .expect("the generated tokeniser accepts these")
            .iter()
            .filter_map(|t| match t.kind {
                TokenKind::Type(k) if k == layout.newline => Some("NEWLINE"),
                TokenKind::Type(k) if k == layout.indent => Some("INDENT"),
                TokenKind::Type(k) if k == layout.dedent => Some("DEDENT"),
                _ => None,
            })
            .collect();

        assert_eq!(ours, theirs, "layout differs on {src:?}");
    }
}

// ---- a real document ---------------------------------------------------------

/// A file rather than a string literal, because the inline cases above are all one line
/// and a page of them still would not cover what a document does: newlines and tabs
/// between tokens, multi-byte text, escapes, and nesting.
#[test]
fn the_json_parser_reads_a_whole_file() {
    let src = include_str!("fixtures/sample.json");
    let text = json_text(src);

    // Multi-byte text survives the byte-oriented tokeniser intact.
    assert!(text.contains("héllo wörld ☃ 😀 日本語"), "unicode was mangled");
    // A `\"` inside a string must not end it.
    assert!(text.contains(r#"quote:\" backslash:\\"#), "escapes were mangled");
    // Every member of the top-level object is present.
    for key in ["name", "version", "released", "homepage", "tags", "numbers", "deep"] {
        assert!(text.contains(&format!("\"{key}\":")), "lost member `{key}`");
    }
    // Re-parsing the render must give the same document back.
    assert_eq!(json_text(&text), text, "the render is not valid JSON");
}

// ---- pretty ------------------------------------------------------------------

#[test]
fn pretty_breaks_only_inside_non_empty_lists() {
    use pegen::runtime::pretty;

    assert_eq!(
        pretty(r#"(Object members=[(Member key="a" value=(Null))])"#, 4),
        "(Object members=[\n    (Member key=\"a\" value=(Null))\n])"
    );
    // An empty list is not worth three lines.
    assert_eq!(pretty("(Object members=[])", 4), "(Object members=[])");
    // A node with no list of its own stays on one line however deep it nests.
    assert_eq!(pretty("(A b=(C d=(E)))", 4), "(A b=(C d=(E)))");
    // Depth comes from the lists, not from the parentheses between them.
    assert_eq!(
        pretty("(A xs=[(B ys=[(C)])])", 2),
        "(A xs=[\n  (B ys=[\n    (C)\n  ])\n])"
    );
    // Zero indents nothing but still breaks, which is what makes it different from
    // asking for the canonical form.
    assert_eq!(pretty("(A xs=[(B) (C)])", 0), "(A xs=[\n(B)\n(C)\n])");
}

/// The dump escapes `"` and `\` and nothing else, so a bracket or a space inside a string
/// arrives as itself. Reading one as structure is the mistake this format invites.
#[test]
fn pretty_does_not_read_string_contents_as_structure() {
    let doc = json::Parser::parse(r#"{"a": "[1, 2] (x) \" ]"}"#).expect("valid");
    assert_eq!(
        doc.dump_pretty(4),
        "(Object members=[\n    (Member key=\"a\" value=(Str value=\"[1, 2] (x) \\\" ]\"))\n])"
    );
}

/// `pegen runtime -t rust` writes one file into someone else's project, so the runtime
/// has to be reachable without the crate around it.
///
/// A `crate::` path or a dependency would compile fine here and only fail there, which is
/// exactly the kind of breakage nobody finds until a user reports it.
#[test]
fn the_rust_runtime_stands_alone() {
    let rt = pegen::backend::rust::RUNTIME;
    assert!(!rt.contains("crate::"), "the runtime reaches back into pegen");

    for line in rt.lines().filter(|l| l.starts_with("use ")) {
        assert!(
            line.starts_with("use std::"),
            "the runtime needs something a bare file would not have: {line}"
        );
    }
}

/// The layout of a whole document, against a file a human wrote out by hand.
///
/// The unit cases above each check one rule; only a real tree shows what the rules
/// compose into, and only a reader deciding it looks right settles whether that is worth
/// having. Regenerating this fixture from the code it checks would prove nothing.
#[test]
fn pretty_lays_out_a_whole_document() {
    let doc = json::Parser::parse(include_str!("fixtures/sample.json")).expect("valid");
    assert_eq!(
        doc.dump_pretty(4),
        include_str!("fixtures/sample.dump").trim_end_matches('\n')
    );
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
