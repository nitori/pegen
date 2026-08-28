//! Surface-syntax coverage for the grammar-file front end.
//!
//! Milestone 1 accepts the **full** PEP 617 surface, including constructs whose semantics
//! land in later milestones. These tests pin that down, so that "not implemented yet"
//! never leaks back into "does not parse".

use pegen::meta::cst::{Atom, AtomKind, Item};
use pegen::meta::{self, lexer};
use pegen::meta::token::TokKind;

fn parse_ok(src: &str) -> pegen::meta::cst::Grammar {
    match meta::parse(src) {
        Ok(g) => g,
        Err(e) => panic!("expected parse to succeed, got: {}\n{}", e, e.render("<test>", src)),
    }
}

fn kinds(src: &str) -> Vec<TokKind> {
    lexer::lex(src).expect("lex failed").into_iter().map(|t| t.kind).collect()
}

// ---- lexer ------------------------------------------------------------------

#[test]
fn blank_and_comment_lines_produce_no_tokens() {
    let toks = kinds("# leading comment\n\n\nfoo: bar\n\n# trailing\n");
    assert_eq!(
        toks,
        vec![
            TokKind::Name,      // foo
            TokKind::Op,        // :
            TokKind::Name,      // bar
            TokKind::Newline,
            TokKind::EndMarker,
        ]
    );
}

#[test]
fn indented_alternatives_produce_indent_and_dedent() {
    let toks = kinds("foo:\n    | a\n    | b\nbar: c\n");
    assert_eq!(
        toks,
        vec![
            TokKind::Name, TokKind::Op, TokKind::Newline,       // foo :
            TokKind::Indent,
            TokKind::Op, TokKind::Name, TokKind::Newline,       // | a
            TokKind::Op, TokKind::Name, TokKind::Newline,       // | b
            TokKind::Dedent,
            TokKind::Name, TokKind::Op, TokKind::Name, TokKind::Newline, // bar : c
            TokKind::EndMarker,
        ]
    );
}

#[test]
fn newlines_inside_brackets_are_not_significant() {
    // An action may span lines; the lexer must not emit NEWLINE inside it.
    let g = parse_ok("foo: a {\n  Node(\n    x: a\n  )\n}\n");
    assert_eq!(g.rules[0].alts[0].action.as_ref().unwrap().text, "Node(\n    x: a\n  )");
}

#[test]
fn braces_inside_string_literals_do_not_close_an_action() {
    // Depth is counted over tokens, so `"}"` is inert. This is the case that breaks a
    // naive character-level brace matcher.
    let g = parse_ok(r#"foo: a { x if op == "}" else "{" }"#);
    assert_eq!(
        g.rules[0].alts[0].action.as_ref().unwrap().text,
        r#"x if op == "}" else "{""#
    );
}

#[test]
fn unterminated_string_is_an_error() {
    assert!(meta::parse("foo: 'bar\n").is_err());
}

#[test]
fn inconsistent_dedent_is_an_error() {
    let err = meta::parse("foo:\n      | a\n   | b\n").unwrap_err();
    assert!(err.msg.contains("unindent"), "got: {}", err.msg);
}

// ---- rule headers -----------------------------------------------------------

#[test]
fn rule_type_annotation_is_captured_verbatim() {
    let g = parse_ok("foo[asdl_stmt_seq*]: bar\n");
    assert_eq!(g.rules[0].ty.as_ref().unwrap().text, "asdl_stmt_seq*");
}

#[test]
fn rule_flags_are_parsed() {
    let g = parse_ok("foo (memo): bar\nbaz (memo, error): qux\n");
    assert_eq!(g.rules[0].flags, vec!["memo"]);
    assert_eq!(g.rules[1].flags, vec!["memo", "error"]);
}

#[test]
fn three_rule_layouts_all_parse_to_the_same_alternatives() {
    let one_line = parse_ok("foo: a | b\n");
    let indented = parse_ok("foo:\n    | a\n    | b\n");
    let mixed = parse_ok("foo: a\n    | b\n");

    for g in [&one_line, &indented, &mixed] {
        assert_eq!(g.rules[0].alts.len(), 2, "layout produced wrong alternative count");
    }
}

#[test]
fn metas_accept_all_three_forms() {
    let g = parse_ok("@simple\n@named value\n@quoted \"text\"\nfoo: bar\n");
    assert_eq!(g.metas.len(), 3);
    assert_eq!(g.metas[0].name, "simple");
    assert!(g.metas[0].value.is_none());
}

#[test]
fn triple_quoted_meta_values_are_supported() {
    let g = parse_ok("@subheader \"\"\"\nline one\nline two\n\"\"\"\nfoo: bar\n");
    match g.metas[0].value.as_ref().unwrap() {
        pegen::meta::cst::MetaValue::String(s) => assert!(s.contains("line two")),
        other => panic!("expected a string meta value, got {other:?}"),
    }
}

// ---- items ------------------------------------------------------------------

fn first_item(src: &str) -> Item {
    parse_ok(src).rules.remove(0).alts.remove(0).items.remove(0).item
}

#[test]
fn every_item_form_parses() {
    assert!(matches!(first_item("f: a\n"), Item::Plain(_)));
    assert!(matches!(first_item("f: a?\n"), Item::Opt(_)));
    assert!(matches!(first_item("f: [a]\n"), Item::OptGroup(_)));
    assert!(matches!(first_item("f: a*\n"), Item::Repeat0(_)));
    assert!(matches!(first_item("f: a+\n"), Item::Repeat1(_)));
    assert!(matches!(first_item("f: ','.a+\n"), Item::Gather { .. }));
    assert!(matches!(first_item("f: &a\n"), Item::Lookahead { positive: true, .. }));
    assert!(matches!(first_item("f: !a\n"), Item::Lookahead { positive: false, .. }));
    assert!(matches!(first_item("f: &&a\n"), Item::Forced(_)));
    assert!(matches!(first_item("f: ~\n"), Item::Cut));
    assert!(matches!(first_item("f: (a b)\n"), Item::Plain(Atom { kind: AtomKind::Group(_), .. })));
}

#[test]
fn quote_style_distinguishes_hard_from_soft_keywords() {
    let hard = first_item("f: 'if'\n");
    let soft = first_item("f: \"type\"\n");
    match (hard, soft) {
        (Item::Plain(h), Item::Plain(s)) => {
            assert!(matches!(h.kind, AtomKind::Literal { soft: false, .. }));
            assert!(matches!(s.kind, AtomKind::Literal { soft: true, .. }));
        }
        _ => panic!("expected two plain literal items"),
    }
}

#[test]
fn items_can_be_named_and_annotated() {
    let g = parse_ok("f: a[stmt_ty]=b c=d e\n");
    let items = &g.rules[0].alts[0].items;
    assert_eq!(items[0].name.as_deref(), Some("a"));
    assert_eq!(items[0].ty.as_ref().unwrap().text, "stmt_ty");
    assert_eq!(items[1].name.as_deref(), Some("c"));
    assert_eq!(items[2].name, None);
}

#[test]
fn a_bare_name_is_not_mistaken_for_a_binding() {
    // `a` here is an item, not the left side of an `=`; the parser must backtrack.
    let g = parse_ok("f: a b\n");
    assert_eq!(g.rules[0].alts[0].items.len(), 2);
    assert!(g.rules[0].alts[0].items.iter().all(|i| i.name.is_none()));
}

#[test]
fn dollar_expands_to_a_trailing_endmarker() {
    let g = parse_ok("f: a $\n");
    let items = &g.rules[0].alts[0].items;
    assert_eq!(items.len(), 2);
    match &items[1].item {
        Item::Plain(Atom { kind: AtomKind::Name(n), .. }) => assert_eq!(n, "ENDMARKER"),
        other => panic!("expected ENDMARKER, got {other:?}"),
    }
}

// ---- the meta-grammar itself ------------------------------------------------

#[test]
fn the_meta_grammar_parses_itself() {
    // The precondition for milestone 8: if the bootstrap parser cannot read
    // `grammar/meta.peg`, that file cannot be the source of its replacement.
    let src = include_str!("../grammar/meta.peg");
    let ir = pegen::compile(src).expect("meta.peg must compile");
    assert!(
        ir.declared().any(|r| r.name == "start"),
        "meta.peg should declare a `start` rule"
    );
}

// ---- token blocks -------------------------------------------------------------

#[test]
fn both_regex_delimiters_parse_and_carry_flags() {
    let g = parse_ok(
        "tokens { A = /[0-9]+/ B = @https?://x@ C = @foo|bar@i D = /a\\/b/ }\nstart: A\n",
    );
    let pat = |i: usize| &g.tokens[i].patterns[0];

    assert_eq!(pat(0).regex, "[0-9]+");
    // `@…@` is the point: no escaping for a pattern full of slashes.
    assert_eq!(pat(1).regex, "https?://x");
    assert_eq!(pat(2).regex, "foo|bar");
    assert_eq!(pat(2).flags, "i");
    // `\/` inside `/…/` is the delimiter escaped; the engine must not see the backslash.
    assert_eq!(pat(3).regex, "a/b");
}

#[test]
fn a_token_may_have_alternative_patterns() {
    let g = parse_ok("tokens { skip = /[ \\t]+/ | /#[^\\n]*/ }\nstart: NAME\n");
    assert_eq!(g.tokens[0].name, "skip");
    assert_eq!(g.tokens[0].patterns.len(), 2);
    // A `#` inside a pattern is not a comment.
    assert_eq!(g.tokens[0].patterns[1].regex, "#[^\\n]*");
}

#[test]
fn regex_delimiters_are_only_special_after_a_pattern_marker() {
    // `@` still introduces a meta, and `tokens` is still usable as a rule name.
    let g = parse_ok("@class \"Foo\"\ntokens: NAME\nstart: tokens\n");
    assert_eq!(g.metas[0].name, "class");
    assert!(g.tokens.is_empty());
    assert_eq!(g.rules[0].name, "tokens");
}

#[test]
fn an_unterminated_regex_is_an_error() {
    let err = meta::parse("tokens { A = /[0-9]+ }\nstart: A\n").unwrap_err();
    assert!(err.msg.contains("unterminated regex"), "{}", err.msg);
}

#[test]
fn an_unknown_regex_flag_is_an_error() {
    let err = meta::parse("tokens { A = /a/z }\nstart: A\n").unwrap_err();
    assert!(err.msg.contains("unknown regex flag `z`"), "{}", err.msg);
}
