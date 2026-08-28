//! Desugaring: surface CST to the flat IR.
//!
//! The invariant every backend depends on is that alternatives contain no nested
//! alternatives. Grouping, repetition and gathering are lifted into synthetic rules, and
//! identical synthetic rules are shared.

use pegen::Ir;
use pegen::ir::{ItemKind, Rule, RuleKind};

fn ir(src: &str) -> Ir {
    match pegen::compile(src) {
        Ok(ir) => ir,
        Err(e) => panic!("expected compile to succeed:\n{}", e.render("<test>", src)),
    }
}

fn rule<'a>(ir: &'a Ir, name: &str) -> &'a Rule {
    ir.rules
        .iter()
        .find(|r| r.name == name)
        .unwrap_or_else(|| panic!("no rule named `{name}`\n{}", ir.dump()))
}

fn of_kind(ir: &Ir, kind: RuleKind) -> Vec<&Rule> {
    ir.rules.iter().filter(|r| r.kind == kind).collect()
}

/// The single item of a rule's single alternative.
fn only_item(r: &Rule) -> &ItemKind {
    assert_eq!(r.alts.len(), 1, "expected one alternative in `{}`", r.name);
    assert_eq!(r.alts[0].items.len(), 1, "expected one item in `{}`", r.name);
    &r.alts[0].items[0].kind
}

// ---- name resolution --------------------------------------------------------

#[test]
fn lower_case_names_resolve_to_rules_and_upper_case_to_tokens() {
    let ir = ir("start: other NAME\nother: NUMBER\n");
    let items = &rule(&ir, "start").alts[0].items;
    assert!(matches!(items[0].kind, ItemKind::Rule(_)));
    assert!(matches!(&items[1].kind, ItemKind::Token(t) if t == "NAME"));
}

#[test]
fn an_unknown_rule_is_an_error_with_a_span() {
    let err = pegen::compile("start: nope\n").unwrap_err();
    assert!(err.msg.contains("unknown rule `nope`"), "got: {}", err.msg);
    assert_eq!(err.span.start.line, 1);
}

#[test]
fn a_duplicate_rule_is_an_error() {
    let err = pegen::compile("foo: NAME\nfoo: NUMBER\n").unwrap_err();
    assert!(err.msg.contains("defined more than once"), "got: {}", err.msg);
}

#[test]
fn quote_style_selects_keyword_or_soft_keyword() {
    let ir = ir("start: 'if' \"type\"\n");
    let items = &rule(&ir, "start").alts[0].items;
    assert!(matches!(&items[0].kind, ItemKind::Keyword(k) if k == "if"));
    assert!(matches!(&items[1].kind, ItemKind::SoftKeyword(k) if k == "type"));
}

// ---- repetition -------------------------------------------------------------

#[test]
fn star_and_plus_create_loop_rules() {
    let ir = ir("start: NAME* NUMBER+\n");
    let loop0 = of_kind(&ir, RuleKind::Loop0);
    let loop1 = of_kind(&ir, RuleKind::Loop1);
    assert_eq!(loop0.len(), 1);
    assert_eq!(loop1.len(), 1);
    assert!(matches!(only_item(loop0[0]), ItemKind::Token(t) if t == "NAME"));
    assert!(matches!(only_item(loop1[0]), ItemKind::Token(t) if t == "NUMBER"));
}

#[test]
fn gather_creates_a_loop_rule_and_a_gather_rule() {
    // `s.e+` becomes `_loop0_M: s e` and `_gather_N: e _loop0_M`, exactly as CPython
    // emits it (`_gather_4: simple_stmt _loop0_3`).
    let ir = ir("start: ','.NAME+\n");

    let gather = of_kind(&ir, RuleKind::Gather);
    let loops = of_kind(&ir, RuleKind::Loop0);
    assert_eq!(gather.len(), 1);
    assert_eq!(loops.len(), 1);

    let loop_items = &loops[0].alts[0].items;
    assert!(matches!(&loop_items[0].kind, ItemKind::Keyword(k) if k == ","));
    assert!(matches!(&loop_items[1].kind, ItemKind::Token(t) if t == "NAME"));

    let gather_items = &gather[0].alts[0].items;
    assert!(matches!(&gather_items[0].kind, ItemKind::Token(t) if t == "NAME"));
    assert!(matches!(&gather_items[1].kind, ItemKind::Rule(id) if *id == loops[0].id));
}

// ---- grouping and optionality -----------------------------------------------

#[test]
fn a_multi_item_group_becomes_a_tmp_rule() {
    let ir = ir("start: (NAME NUMBER) NAME\n");
    assert_eq!(of_kind(&ir, RuleKind::Tmp).len(), 1);
}

#[test]
fn a_single_item_group_is_collapsed() {
    // `(a)` adds nothing, so it should not cost a rule function.
    let ir = ir("start: (NAME) NUMBER\n");
    assert!(of_kind(&ir, RuleKind::Tmp).is_empty(), "{}", ir.dump());
    assert!(matches!(&rule(&ir, "start").alts[0].items[0].kind, ItemKind::Token(t) if t == "NAME"));
}

#[test]
fn a_single_item_optional_is_collapsed() {
    // `[',']` occurs fifteen times in python.gram; none of them should create a rule.
    let ir = ir("start: [','] NAME\n");
    assert!(of_kind(&ir, RuleKind::Tmp).is_empty(), "{}", ir.dump());
    match &rule(&ir, "start").alts[0].items[0].kind {
        ItemKind::Optional(inner) => {
            assert!(matches!(&**inner, ItemKind::Keyword(k) if k == ","))
        }
        other => panic!("expected an optional keyword, got {other:?}"),
    }
}

#[test]
fn a_multi_item_optional_creates_a_tmp_rule_and_stays_optional() {
    let ir = ir("start: ['as' NAME] NUMBER\n");
    assert_eq!(of_kind(&ir, RuleKind::Tmp).len(), 1);
    assert!(matches!(
        &rule(&ir, "start").alts[0].items[0].kind,
        ItemKind::Optional(inner) if matches!(&**inner, ItemKind::Rule(_))
    ));
}

#[test]
fn question_mark_and_brackets_agree() {
    let bracket = ir("start: [NAME] NUMBER\n");
    let question = ir("start: NAME? NUMBER\n");
    assert_eq!(bracket.dump(), question.dump());
}

// ---- deduplication ----------------------------------------------------------

#[test]
fn identical_groups_share_one_rule() {
    let ir = ir("start: a b\na: (NAME NUMBER)\nb: (NAME NUMBER)\n");
    assert_eq!(of_kind(&ir, RuleKind::Tmp).len(), 1, "{}", ir.dump());
}

#[test]
fn dedup_is_conservative_about_binding_names_and_actions() {
    // Alpha-equivalent, but proving that needs a parsed action DSL (milestone 4).
    // Under-merging costs a rule; over-merging would miscompile.
    let ir = ir("start: a b\na: (',' c=NAME { c })\nb: (',' z=NAME { z })\n");
    assert_eq!(of_kind(&ir, RuleKind::Tmp).len(), 2, "{}", ir.dump());
}

#[test]
fn inner_synthetic_rules_are_numbered_before_outer_ones() {
    // CPython emits `_gather_4: simple_stmt _loop0_3`; the referenced rule always has
    // the lower number. Keeping this makes generated output diffable against parser.c.
    let ir = ir("start: ','.NAME+\n");
    let gather = of_kind(&ir, RuleKind::Gather)[0];
    let inner = of_kind(&ir, RuleKind::Loop0)[0];
    assert!(inner.id.0 < gather.id.0);
}

// ---- rule metadata ----------------------------------------------------------

#[test]
fn rule_flags_are_recorded() {
    let ir = ir("start: bad\nfoo (memo): NAME\nbad (error): NUMBER\n");
    assert!(rule(&ir, "foo").memo);
    assert!(!rule(&ir, "foo").second_pass_only);
    assert!(rule(&ir, "bad").second_pass_only);
    assert!(!rule(&ir, "bad").memo);
}

#[test]
fn flags_combine_and_a_name_prefix_means_nothing() {
    let g = ir("start: invalid_foo\ninvalid_foo (memo, error): NUMBER\nplain: NAME\n");
    let r = rule(&g, "invalid_foo");
    assert!(r.memo && r.second_pass_only);
    // Only the flag marks an error rule; the name means nothing.
    assert!(!rule(&g, "plain").second_pass_only);
    let unflagged = ir("start: invalid_bar\ninvalid_bar: NUMBER\n");
    assert!(!rule(&unflagged, "invalid_bar").second_pass_only);
}

#[test]
fn an_unknown_flag_is_an_error() {
    let err = pegen::compile("start (memoo): NAME\n").unwrap_err();
    assert!(err.msg.contains("unknown rule flag `memoo`"), "{}", err.msg);
}

#[test]
fn the_start_rule_is_named_start_when_present_and_the_first_rule_otherwise() {
    let named = ir("first: NAME\nstart: NUMBER\n");
    assert_eq!(named.rule(named.start).name, "start");

    let unnamed = ir("first: NAME\nsecond: NUMBER\n");
    assert_eq!(unnamed.rule(unnamed.start).name, "first");
}

#[test]
fn rule_ids_are_indices_and_declared_rules_come_first() {
    let ir = ir("start: NAME* other\nother: NUMBER\n");
    for (i, r) in ir.rules.iter().enumerate() {
        assert_eq!(r.id.0, i, "rule ids must equal their index");
    }
    let first_synthetic = ir.rules.iter().position(|r| r.kind.is_synthetic()).unwrap();
    assert!(ir.rules[..first_synthetic].iter().all(|r| !r.kind.is_synthetic()));
}

// ---- whole grammars ---------------------------------------------------------

#[test]
fn shipped_grammars_compile() {
    for (name, src) in [
        ("meta.peg", include_str!("../grammar/meta.peg")),
        ("json.peg", include_str!("../grammar/json.peg")),
        ("calc.peg", include_str!("../grammar/calc.peg")),
    ] {
        if let Err(e) = pegen::compile(src) {
            panic!("{name} failed to compile:\n{}", e.render(name, src));
        }
    }
}

#[test]
fn json_desugars_to_the_expected_shape() {
    let ir = ir(include_str!("../grammar/json.peg"));

    // Two `s.e+` uses, so two gathers and their two loop rules.
    assert_eq!(of_kind(&ir, RuleKind::Gather).len(), 2);
    assert_eq!(of_kind(&ir, RuleKind::Loop0).len(), 2);
    // Nothing in JSON needs a group or an optional.
    assert!(of_kind(&ir, RuleKind::Tmp).is_empty());

    // `'{'` is a keyword literal, not an action delimiter.
    let object = rule(&ir, "object");
    assert!(matches!(&object.alts[0].items[0].kind, ItemKind::Keyword(k) if k == "{"));
}

/// Stress test against the most demanding PEG grammar in existence.
///
/// This is not the primary target for the early milestones — the small grammars above
/// are — but it is the one that proves the desugaring is right. The synthetic rule counts
/// are compared against CPython's generated `Parser/parser.c`, which emits 459 rule
/// functions from the same 279 declared rules.
#[test]
fn python_grammar_desugars_to_cpython_counts() {
    let src = include_str!("fixtures/python.gram");
    let ir = match pegen::compile(src) {
        Ok(ir) => ir,
        Err(e) => panic!("python.gram failed:\n{}", e.render("python.gram", src)),
    };

    assert_eq!(ir.declared().count(), 279, "declared rules");

    // Exact agreement with parser.c.
    assert_eq!(of_kind(&ir, RuleKind::Loop0).len(), 44, "_loop0 rules");
    assert_eq!(of_kind(&ir, RuleKind::Loop1).len(), 23, "_loop1 rules");
    assert_eq!(of_kind(&ir, RuleKind::Gather).len(), 26, "_gather rules");

    // parser.c has 87. The five extra are alpha-equivalent pairs that differ only in
    // binding names and action text; see `desugar::Desugar::add_synth`.
    assert_eq!(of_kind(&ir, RuleKind::Tmp).len(), 92, "_tmp rules");


    // The flatness invariant every backend relies on.
    for r in &ir.rules {
        for alt in &r.alts {
            for item in &alt.items {
                assert!(is_flat(&item.kind), "nested alternative survived in `{}`", r.name);
            }
        }
    }
}

/// No item may contain alternatives; grouping must already be a rule reference.
fn is_flat(kind: &ItemKind) -> bool {
    match kind {
        ItemKind::Rule(_)
        | ItemKind::Token(_)
        | ItemKind::Keyword(_)
        | ItemKind::SoftKeyword(_)
        | ItemKind::Cut => true,
        ItemKind::Optional(i) | ItemKind::Forced(i) => is_flat(i),
        ItemKind::Lookahead { inner, .. } => is_flat(inner),
    }
}
