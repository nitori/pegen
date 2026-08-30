//! Surface-syntax coverage for the grammar-file front end.
//!
//! The front end accepts the full PEP 617 surface, including constructs no backend
//! implements yet. These pin that down, so "not implemented" never leaks back into
//! "does not parse".

use pegen::meta::cst::{Atom, AtomKind, Item};
use pegen::meta::{self, lexer};
use pegen::meta::token::TokKind;

mod oracle;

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
    assert_eq!(g.rules()[0].alts[0].action.as_ref().unwrap().text, "Node(\n    x: a\n  )");
}

#[test]
fn braces_inside_string_literals_do_not_close_an_action() {
    // Depth is counted over tokens, so `"}"` is inert. This is the case that breaks a
    // naive character-level brace matcher.
    let g = parse_ok(r#"foo: a { x if op == "}" else "{" }"#);
    assert_eq!(
        g.rules()[0].alts[0].action.as_ref().unwrap().text,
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
    assert_eq!(g.rules()[0].ty.as_ref().unwrap().text, "asdl_stmt_seq*");
}

#[test]
fn rule_flags_are_parsed() {
    let g = parse_ok("foo (memo): bar\nbaz (memo, error): qux\n");
    assert_eq!(g.rules()[0].flags, vec!["memo"]);
    assert_eq!(g.rules()[1].flags, vec!["memo", "error"]);
}

#[test]
fn three_rule_layouts_all_parse_to_the_same_alternatives() {
    let one_line = parse_ok("foo: a | b\n");
    let indented = parse_ok("foo:\n    | a\n    | b\n");
    let mixed = parse_ok("foo: a\n    | b\n");

    for g in [&one_line, &indented, &mixed] {
        assert_eq!(g.rules()[0].alts.len(), 2, "layout produced wrong alternative count");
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
        pegen::meta::cst::MetaValue::MetaStr(s) => assert!(s.contains("line two")),
        other => panic!("expected a string meta value, got {other:?}"),
    }
}

// ---- the lexer block --------------------------------------------------------

/// The message from a grammar that must not parse.
fn parse_err(src: &str) -> String {
    match meta::parse(src) {
        Ok(_) => panic!("expected a parse error"),
        Err(e) => e.msg,
    }
}

#[test]
fn a_lexer_block_declares_the_structural_modes() {
    use pegen::meta::cst::LexerEntry;

    let g = parse_ok("lexer {\n    indents = python3\n    brackets = \"()[]\"\n}\nfoo: bar\n");
    assert_eq!(g.lexer().len(), 2);
    match &g.lexer()[0] {
        LexerEntry::Indents { dialect, .. } => assert_eq!(dialect, "python3"),
        other => panic!("expected indents, got {other:?}"),
    }
    match &g.lexer()[1] {
        // The CST holds the string as written; pairing it up happens when desugaring.
        LexerEntry::Brackets { text, .. } => assert_eq!(text, "\"()[]\""),
        other => panic!("expected brackets, got {other:?}"),
    }

    let ir = pegen::compile("lexer { indents = python3 brackets = \"()[]\" \
                             tokens { NAME = /[a-z]+/ skip = /[ ]+/ } }\nfoo: NAME\n")
        .expect("compile failed");
    assert_eq!(ir.lexer.brackets, [('(', ')'), ('[', ']')]);
}

#[test]
fn the_lexer_block_holds_the_token_patterns() {
    // `tokens { … }` is an entry of the block like any other, so it counts as one.
    let g = parse_ok("lexer { indents = python3 tokens { A = /[0-9]+/ } }\nstart: A\n");
    assert_eq!(g.lexer().len(), 2);
    assert_eq!(g.tokens().len(), 1);
    assert_eq!(g.tokens()[0].name, "A");
}

#[test]
fn a_dialect_name_resolves_to_its_parameters() {
    // The tab width is what `python3` *means*, not something a grammar chooses.
    let src = "lexer { indents = python3 tokens { NAME = /[a-z]+/ skip = /[ ]+/ } }\nfoo: NAME\n";
    let ir = pegen::compile(src).expect("compile failed");
    assert_eq!(ir.lexer.layout.expect("layout declared").tab, 8);
}

#[test]
fn lexer_is_not_a_reserved_word() {
    // Only the following `{` makes it a block, exactly as for `tokens` and `ast`.
    let g = parse_ok("start: lexer\nlexer: NAME\n");
    assert!(g.lexer().is_empty());
    assert_eq!(g.rules()[1].name, "lexer");
}

#[test]
fn a_malformed_lexer_block_is_rejected() {
    for (src, expected) in [
        ("lexer {\n}\nfoo: bar\n", "`lexer` block is empty"),
        // The tokeniser tracks brackets, so it names the brace rather than the block.
        ("lexer {\n", "unclosed `{`"),
        ("lexer { indent = python3 }\nfoo: bar\n", "unknown lexer setting"),
    ] {
        let msg = parse_err(src);
        assert!(msg.contains(expected), "for {src:?}: got {msg}");
    }
}

/// The rest are not shapes: "this name is not a dialect" and "this setting is given
/// twice" cannot be stated in the grammar of grammar files, so a parser generated from it
/// accepts them and the check belongs to desugaring.
#[test]
fn a_lexer_block_the_grammar_cannot_refuse_is_refused_when_desugaring() {
    for (src, expected) in [
        ("lexer { indents = python9 }\nfoo: NAME\n", "unknown `indents` dialect"),
        ("lexer { strings = json5 }\nfoo: NAME\n", "unknown `strings` dialect"),
        (
            "lexer { indents = python3 indents = python3 }\nfoo: NAME\n",
            "`indents` is declared twice",
        ),
        (
            "lexer { tokens { A = /a/ } tokens { B = /b/ } }\nfoo: NAME\n",
            "`tokens` is declared twice",
        ),
        ("start (memoo): NAME\n", "unknown rule flag `memoo`"),
    ] {
        let err = pegen::compile(src).unwrap_err();
        assert!(err.msg.contains(expected), "for {src:?}: got {}", err.msg);
    }
}

/// Reading `"()[]{}"` as pairs is an interpretation, so a bad one is caught when
/// desugaring rather than when parsing — the CST holds what was written either way.
#[test]
fn a_malformed_bracket_string_is_rejected() {
    for (src, expected) in [
        ("lexer { brackets = \"(\" }\nfoo: NAME\n", "even number of characters"),
        ("lexer { brackets = \"\" }\nfoo: NAME\n", "names no delimiters"),
        (
            "lexer { brackets = \"||\" }\nfoo: NAME\n",
            "cannot be both the opening and closing delimiter",
        ),
    ] {
        let err = pegen::compile(src).unwrap_err();
        assert!(err.msg.contains(expected), "for {src:?}: got {}", err.msg);
    }
}

#[test]
fn a_token_type_may_be_guarded_by_what_precedes_it() {
    let g = parse_ok("lexer { tokens { A = /a/ | /b/ after '=' | '|' } }\nstart: A\n");
    assert_eq!(g.tokens()[0].patterns.len(), 2);
    // Quoted as written; the quotes come off when desugaring, like every other literal.
    assert_eq!(g.tokens()[0].after, vec!["'='".to_string(), "'|'".to_string()]);

    let ir = pegen::compile("lexer { tokens { A = /a/ after '=' skip = /[ ]+/ } }\nstart: A\n")
        .expect("compile failed");
    assert_eq!(ir.tokens[0].after, vec!["=".to_string()]);

    // Unguarded is the default, and `after` is not a reserved word elsewhere.
    let g = parse_ok("lexer { tokens { A = /a/ } }\nstart: after\nafter: A\n");
    assert!(g.tokens()[0].after.is_empty());
    assert_eq!(g.rules()[1].name, "after");
}

#[test]
fn a_guard_on_skip_is_refused() {
    let src = "lexer { tokens { A = /a/ skip = /[ ]+/ after '=' } }\nstart: A\n";
    let err = pegen::compile(src).unwrap_err();
    assert!(err.msg.contains("`skip` cannot be guarded"), "{}", err.msg);
}

#[test]
fn a_top_level_tokens_block_says_where_it_belongs() {
    // The old notation, which should name its replacement rather than fail obscurely.
    let msg = parse_err("tokens { A = /[0-9]+/ }\nstart: A\n");
    assert!(msg.contains("must be declared inside a `lexer"), "got {msg}");
}

// ---- items ------------------------------------------------------------------

fn first_item(src: &str) -> Item {
    let g = parse_ok(src);
    g.rules()[0].alts[0].items[0].item.clone()
}

#[test]
fn every_item_form_parses() {
    assert!(matches!(first_item("f: a\n"), Item::Plain(_)));
    assert!(matches!(first_item("f: a?\n"), Item::Optional(_)));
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
    use pegen::ir::ItemKind;

    // The CST keeps the quotes; reading them is an interpretation, so it happens when
    // desugaring and the distinction is checked there.
    let hard = first_item("f: 'if'\n");
    let soft = first_item("f: \"type\"\n");
    match (hard, soft) {
        (Item::Plain(h), Item::Plain(s)) => {
            assert!(matches!(&h.kind, AtomKind::Literal { text } if text == "'if'"));
            assert!(matches!(&s.kind, AtomKind::Literal { text } if text == "\"type\""));
        }
        _ => panic!("expected two plain literal items"),
    }

    let kind_of = |src: &str| {
        let ir = pegen::compile(src).expect("compile failed");
        ir.rules[0].alts[0].items[0].kind.clone()
    };
    assert!(matches!(kind_of("f: 'if'\n"), ItemKind::Keyword(k) if k == "if"));
    assert!(matches!(kind_of("f: \"type\"\n"), ItemKind::SoftKeyword(k) if k == "type"));
}

#[test]
fn items_can_be_named_and_annotated() {
    let g = parse_ok("f: a[stmt_ty]=b c=d e\n");
    let items = &g.rules()[0].alts[0].items;
    assert_eq!(items[0].name.as_deref(), Some("a"));
    assert_eq!(items[0].ty.as_ref().unwrap().text, "stmt_ty");
    assert_eq!(items[1].name.as_deref(), Some("c"));
    assert_eq!(items[2].name, None);
}

#[test]
fn a_bare_name_is_not_mistaken_for_a_binding() {
    // `a` here is an item, not the left side of an `=`; the parser must backtrack.
    let g = parse_ok("f: a b\n");
    assert_eq!(g.rules()[0].alts[0].items.len(), 2);
    assert!(g.rules()[0].alts[0].items.iter().all(|i| i.name.is_none()));
}

#[test]
fn dollar_expands_to_a_trailing_endmarker() {
    let g = parse_ok("f: a $\n");
    let items = &g.rules()[0].alts[0].items;
    assert_eq!(items.len(), 2);
    match &items[1].item {
        Item::Plain(Atom { kind: AtomKind::Name(n), .. }) => assert_eq!(n, "ENDMARKER"),
        other => panic!("expected ENDMARKER, got {other:?}"),
    }
}

// ---- the meta-grammar itself ------------------------------------------------

#[test]
fn the_meta_grammar_parses_itself() {
    // The precondition for self-hosting: a bootstrap parser that cannot read
    // `grammar/meta.peg` can never be replaced from it.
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
    // Splitting a literal into pattern and flags is an interpretation, so the CST keeps
    // it whole and the IR is where the two halves exist.
    let ir = pegen::compile(
        "lexer { tokens { A = /[0-9]+/ B = @https?://x@ C = @foo|bar@i D = /a\\/b/ } }\n\
         start: A\n",
    )
    .expect("compile failed");
    let pat = |i: usize| &ir.tokens[i].patterns[0];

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
    let src = "lexer { tokens { skip = /[ \\t]+/ | /#[^\\n]*/ } }\nstart: NAME\n";
    let g = parse_ok(src);
    assert_eq!(g.tokens()[0].name, "skip");
    assert_eq!(g.tokens()[0].patterns.len(), 2);
    // A `#` inside a pattern is not a comment.
    let ir = pegen::compile(src).expect("compile failed");
    assert_eq!(ir.tokens[0].patterns[1].regex, "#[^\\n]*");
}

#[test]
fn regex_delimiters_are_only_special_after_a_pattern_marker() {
    // `@` still introduces a meta, and `tokens` is still usable as a rule name.
    let g = parse_ok("@class \"Foo\"\ntokens: NAME\nstart: tokens\n");
    assert_eq!(g.metas[0].name, "class");
    assert!(g.tokens().is_empty());
    assert_eq!(g.rules()[0].name, "tokens");
}

/// A regex literal that never closes is refused — but only as a syntax error.
///
/// The one diagnostic self-hosting cost. "Unterminated" is not a shape a pattern can
/// describe: `REGEX` simply fails to match, the `/` becomes an `OP`, and what is left is
/// a rule that does not parse. Saying more would need the token grammar to express "this
/// started and did not finish", which is what a lexer mode stack is for.
#[test]
fn an_unterminated_regex_is_an_error() {
    let src = "lexer { tokens { A = /[0-9]+ } }\nstart: A\n";
    assert!(meta::parse(src).is_err());
    // The bootstrap still says it precisely, and is still checked against.
    let err = oracle::parser::parse(src).unwrap_err();
    assert!(err.msg.contains("unterminated regex"), "{}", err.msg);
}

#[test]
fn an_unknown_regex_flag_is_an_error() {
    // Splitting the literal is desugaring's job, so this is where the flags are read.
    let err = pegen::compile("lexer { tokens { A = /a/z } }\nstart: A\n").unwrap_err();
    assert!(err.msg.contains("unknown regex flag `z`"), "{}", err.msg);
}
