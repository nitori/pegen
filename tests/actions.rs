//! The action DSL and the declared AST it is checked against.
//!
//! The bet milestone 4 makes is that declaring the AST buys real checking, so most of
//! what follows is negative: each construct is broken on purpose to prove the checker
//! notices. A construct nobody can break is a construct nobody is checking.

use pegen::ast::{Schema, Ty};
use pegen::meta::cst::{Expr, ExprKind};

/// A `tokens` and `ast` preamble shared by the small grammars below.
const HEAD: &str = "\
tokens {
    NAME   = /[A-Za-z_][A-Za-z0-9_]*/
    NUMBER = /[0-9]+/
    skip   = /[ \\t\\r\\n]+/
}

ast {
    expr = BinOp(expr left, operator op, expr right)
         | Num(string value)
         | Nil

    operator = Add | Sub

    pair = (string key, expr value)
}

";

/// A rule that produces an `expr`, so test bodies have something to reference. `expr` is
/// a type name, not a rule name — the two live in separate namespaces.
const TAIL: &str = "\nnum[expr]: a=NUMBER { Num(value: a.value) }\n";

fn compile(body: &str) -> pegen::Result<pegen::Ir> {
    pegen::compile(&format!("{HEAD}{body}{TAIL}"))
}

/// The message from a grammar that must not compile.
fn reject(body: &str) -> String {
    match compile(body) {
        Ok(_) => panic!("expected this to be rejected:\n{body}"),
        Err(e) => e.msg,
    }
}

fn accept(body: &str) {
    let src = format!("{HEAD}{body}{TAIL}");
    if let Err(e) = pegen::compile(&src) {
        panic!("expected this to compile:\n{}", e.render("<test>", &src));
    }
}

// ---- the declarations themselves --------------------------------------------

#[test]
fn a_sum_type_and_a_product_type_both_parse() {
    let ir = compile("start[expr]: a=NUMBER { Num(value: a.value) }\n").unwrap();
    let schema = ir.schema.expect("an `ast` block produces a schema");

    let expr = schema.decl("expr").expect("`expr` is declared");
    assert_eq!(expr.variants.len(), 3);
    assert!(expr.as_product().is_none(), "a sum type is not a product");

    // A product is one variant carrying the type's own name, so its fields are always
    // present and `.key` is safe to read.
    let pair = schema.decl("pair").expect("`pair` is declared");
    let product = pair.as_product().expect("`pair` is a product");
    assert_eq!(product.name, "pair");
    assert_eq!(product.field("key").unwrap().ty, Ty::Scalar("string"));
    assert_eq!(product.field("value").unwrap().ty, Ty::Node("expr".into()));
}

#[test]
fn cardinality_markers_become_list_and_optional_types() {
    let cst = pegen::meta::parse(
        "ast { t = T(expr* many, expr? maybe, expr one)\n expr = E }\nstart: NAME\n",
    )
    .unwrap();
    let schema = Schema::build(&cst.ast).unwrap();
    let t = schema.variant("T").unwrap().1;

    let node = || Ty::Node("expr".into());
    assert_eq!(t.field("many").unwrap().ty, node().list());
    assert_eq!(t.field("maybe").unwrap().ty, node().opt());
    assert_eq!(t.field("one").unwrap().ty, node());
}

#[test]
fn a_variant_name_must_be_unique_across_the_whole_block() {
    let src = "ast { a = Dup\n b = Dup }\nstart: NAME\n";
    let err = pegen::compile(src).unwrap_err();
    assert!(err.msg.contains("duplicate variant `Dup`"), "got: {}", err.msg);
}

#[test]
fn a_type_may_not_be_declared_twice_or_shadow_a_builtin() {
    let dup = pegen::compile("ast { a = A\n a = B }\nstart: NAME\n").unwrap_err();
    assert!(dup.msg.contains("duplicate type `a`"), "got: {}", dup.msg);

    let builtin = pegen::compile("ast { string = A }\nstart: NAME\n").unwrap_err();
    assert!(builtin.msg.contains("built-in type"), "got: {}", builtin.msg);
}

#[test]
fn a_field_type_must_be_declared_or_built_in() {
    let err = pegen::compile("ast { a = A(nope x) }\nstart: NAME\n").unwrap_err();
    assert!(err.msg.contains("unknown type `nope`"), "got: {}", err.msg);
}

// ---- opting in ---------------------------------------------------------------

#[test]
fn without_an_ast_block_actions_stay_opaque() {
    // Host-language code in an action, which the DSL could never parse. A grammar that
    // declares no AST is not making any claims about its actions.
    let ir = pegen::compile("start: a=NAME { _Py_Name(a->v, Load, EXTRA) }\n").unwrap();
    assert!(ir.schema.is_none());
}

#[test]
fn the_python_grammar_still_compiles() {
    // 257 actions of C, and no `ast` block — the opt-in has to hold for the largest
    // grammar we have, or it is not really opt-in.
    let src = std::fs::read_to_string("tests/fixtures/python.gram").unwrap();
    let ir = pegen::compile(&src).expect("python.gram compiles");
    assert!(ir.schema.is_none());
}

// ---- parsing the DSL ---------------------------------------------------------

/// The action expression of the first alternative of the first rule.
fn action_expr(body: &str) -> Expr {
    let src = format!("{HEAD}{body}{TAIL}");
    let cst = pegen::meta::parse(&src).expect("parses");
    cst.rules[0].alts[0].action.clone().expect("has an action").expr.expect("is parsed")
}

#[test]
fn operators_bind_in_the_declared_order() {
    // `??` is loosest, then `++`, then `::`.
    let e = action_expr("start[expr]: a=NUMBER { a :: a ++ a ?? a }\n");
    let lhs = match e.kind {
        ExprKind::Default(l, _) => l,
        other => panic!("expected `??` at the top, got {other:?}"),
    };
    let cons_side = match lhs.kind {
        ExprKind::Concat(l, _) => l,
        other => panic!("expected `++` under `??`, got {other:?}"),
    };
    assert!(matches!(cons_side.kind, ExprKind::Cons(..)), "expected `::` to bind tightest");
}

#[test]
fn a_two_character_operator_must_be_written_without_a_gap() {
    // `a : : b` is not a cons, and there is nothing else it could be.
    let err = reject("start[expr]: a=NUMBER { a : : a }\n");
    assert!(err.contains("unexpected `:`"), "got: {err}");
}

#[test]
fn a_named_argument_is_not_confused_with_a_cons() {
    let e = action_expr("start[expr]: a=NUMBER { Num(value: a.value) }\n");
    match e.kind {
        ExprKind::Apply { name, args } => {
            assert_eq!(name, "Num");
            assert_eq!(args[0].name.as_deref(), Some("value"));
        }
        other => panic!("expected a constructor, got {other:?}"),
    }
}

#[test]
fn parentheses_group_without_appearing_in_the_tree() {
    let e = action_expr("start[expr]: a=NUMBER { (a) }\n");
    assert!(matches!(e.kind, ExprKind::Var(_)));
}

// ---- checking constructors ---------------------------------------------------

#[test]
fn a_misspelt_node_is_rejected_and_the_intended_one_suggested() {
    let src = format!("{HEAD}start[expr]: a=NUMBER {{ Nmu(value: a.value) }}\n{TAIL}");
    let err = pegen::compile(&src).unwrap_err();
    assert!(err.msg.contains("unknown constructor or function `Nmu`"), "got: {}", err.msg);
    // A transposition is one typo, so it has to be within suggesting distance.
    assert!(err.notes.iter().any(|n| n.contains("did you mean `Num`")), "got: {:?}", err.notes);
}

#[test]
fn a_constructor_must_name_every_field_exactly_once() {
    assert!(reject("start[expr]: a=NUMBER { Num(valu: a.value) }\n").contains("has no field `valu`"));
    assert!(reject("start[expr]: a=NUMBER { Num(value: a.value, value: a.text) }\n")
        .contains("given twice"));
    assert!(reject("start[expr]: a=num b=num { BinOp(left: a, op: Add) }\n")
        .contains("missing right"));
}

#[test]
fn constructor_arguments_are_named_not_positional() {
    let err = reject("start[expr]: a=NUMBER { Num(a.value) }\n");
    assert!(err.contains("takes named fields"), "got: {err}");
}

#[test]
fn field_order_does_not_matter() {
    accept("start[expr]: a=num b=num { BinOp(right: b, left: a, op: Add) }\n");
}

#[test]
fn a_field_is_checked_against_its_declared_type() {
    let err = reject("start[expr]: a=NUMBER { Num(value: Nil) }\n");
    assert!(err.contains("`Num.value` is `string`, but this is `expr`"), "got: {err}");
}

#[test]
fn an_enumeration_variant_is_written_bare() {
    accept("start[expr]: a=num b=num { BinOp(left: a, op: Add, right: b) }\n");
    // But one with fields is not a value on its own.
    let err = reject("start[expr]: a=num b=num { BinOp(left: a, op: Num, right: b) }\n");
    assert!(err.contains("`Num` needs its fields"), "got: {err}");
}

#[test]
fn an_unknown_binding_lists_the_ones_in_scope() {
    let src = format!("{HEAD}start[expr]: a=NUMBER {{ Num(value: b.value) }}\n{TAIL}");
    let err = pegen::compile(&src).unwrap_err();
    assert!(err.msg.contains("unknown name `b`"), "got: {}", err.msg);
    assert!(
        err.notes.iter().any(|n| n.contains("bound in this alternative: a")),
        "got: {:?}",
        err.notes
    );
}

// ---- checking rules ----------------------------------------------------------

#[test]
fn an_alternative_must_produce_what_its_rule_declares() {
    let err = reject("start[pair]: a=NUMBER { Num(value: a.value) }\n");
    assert!(err.contains("produces `expr`, but rule `start` is declared `pair`"), "got: {err}");
}

#[test]
fn a_rule_type_annotation_must_name_a_declared_type() {
    let err = reject("start[exprr]: a=NUMBER { Num(value: a.value) }\n");
    assert!(err.contains("unknown type `exprr`"), "got: {err}");
}

#[test]
fn an_unannotated_rule_is_unchecked_but_its_action_is_not() {
    // No `[type]`, so nothing to compare the result against — the action inside is still
    // checked, which is what keeps a partly-annotated grammar worth checking at all.
    accept("start: a=NUMBER { Num(value: a.value) }\n");
    assert!(reject("start: a=NUMBER { Num(value: nope) }\n").contains("unknown name `nope`"));
}

#[test]
fn a_single_item_passes_through_without_an_action() {
    // One binding, or one rule reference: `start: num ENDMARKER` has exactly one
    // candidate because a token is not a value anyone wants.
    accept("start[expr]: a=num ENDMARKER { a }\n");
    accept("start[expr]: num ENDMARKER\n");
}

#[test]
fn an_alternative_with_nothing_to_pass_through_is_rejected() {
    let err = reject("start[expr]: 'x' 'y'\n");
    assert!(err.contains("nothing to pass through"), "got: {err}");
}

#[test]
fn an_ambiguous_pass_through_is_rejected() {
    let err = reject("start[expr]: a=num b=num\n");
    assert!(err.contains("2 items could be passed through"), "got: {err}");
}

// ---- token fields ------------------------------------------------------------

#[test]
fn a_token_carries_text_and_value_and_nothing_else() {
    accept("start[expr]: a=NUMBER { Num(value: a.text) }\n");
    accept("start[expr]: a=NUMBER { Num(value: a.value) }\n");
    let err = reject("start[expr]: a=NUMBER { Num(value: a.lexeme) }\n");
    assert!(err.contains("a token has no `lexeme`"), "got: {err}");
}

#[test]
fn a_field_of_a_sum_type_cannot_be_read() {
    // `expr` might be a `Nil`, which has no fields at all.
    let err = reject("start[expr]: a=num { Num(value: a.value) }\n");
    assert!(err.contains("several variants"), "got: {err}");
}

// ---- lists -------------------------------------------------------------------

#[test]
fn the_empty_list_fits_any_list_field() {
    accept("ast { l = L(expr* items) }\nstart[l]: 'x' { L(items: []) }\n");
}

#[test]
fn list_elements_must_agree() {
    let err = reject("start[expr]: a=num { Num(value: [a, \"s\"]) }\n");
    assert!(err.contains("list elements are `expr`, but this one is `string`"), "got: {err}");
}

#[test]
fn repetition_and_gathering_produce_lists() {
    accept("ast { l = L(expr* items) }\nstart[l]: a=num* { L(items: a) }\n");
    accept("ast { l = L(expr* items) }\nstart[l]: a=','.num+ { L(items: a) }\n");
    let err = reject("start[expr]: a=num* { Num(value: a) }\n");
    assert!(err.contains("but this is `expr*`"), "got: {err}");
}

#[test]
fn an_optional_item_needs_a_default_before_it_fits_a_plain_field() {
    accept("start[expr]: a=[num] b=num { BinOp(left: a ?? Nil, op: Add, right: b) }\n");
    // The reverse is fine without any ceremony: a value satisfies an optional field.
    accept("ast { o = O(expr? maybe) }\nstart[o]: a=num { O(maybe: a) }\n");
}

#[test]
fn a_default_only_applies_to_something_that_can_be_absent() {
    let err = reject("start[expr]: a=num { a ?? Nil }\n");
    assert!(err.contains("needs an optional on the left"), "got: {err}");
}

// ---- the whole surface -------------------------------------------------------

#[test]
fn the_action_fixture_exercises_every_construct() {
    let src = std::fs::read_to_string("tests/fixtures/actions.peg").unwrap();
    if let Err(e) = pegen::compile(&src) {
        panic!("actions.peg should compile:\n{}", e.render("tests/fixtures/actions.peg", &src));
    }
}

/// Each mutation breaks one construct in `actions.peg`; each must be caught.
///
/// This is the test that keeps the fixture honest. Without it a construct could quietly
/// start returning `Unknown` and the fixture would still pass.
#[test]
fn breaking_any_construct_in_the_fixture_is_caught() {
    let src = std::fs::read_to_string("tests/fixtures/actions.peg").unwrap();

    let cases: &[(&str, &str, &str)] = &[
        ("needs a list of lists", "a=item_run+ { flatten(a) }", "a=item+ { flatten(a) }"),
        ("`::` needs", "{ h :: t }", "{ t :: t }"),
        ("joins two lists", "{ l ++ r }", "{ l ++ Num(value: \"0\") }"),
        ("needs an optional on the left", "value: v ?? Num", "value: n ?? Num"),
        ("needs a list", "a=bindings { a.[key] }", "a=binding { a.[key] }"),
        ("several variants", "a=binding { a.key }", "a=expr { a.name }"),
        ("has no field `valeu`", "{ a.[value] }", "{ a.[valeu] }"),
    ];

    for (expect, from, to) in cases {
        assert!(src.contains(from), "fixture no longer contains `{from}`");
        let broken = src.replacen(from, to, 1);
        match pegen::compile(&broken) {
            Ok(_) => panic!("replacing `{from}` with `{to}` should not have compiled"),
            Err(e) => assert!(e.msg.contains(expect), "for `{to}` got: {}", e.msg),
        }
    }
}

#[test]
fn the_shipped_grammars_type_check() {
    for name in ["json", "calc"] {
        let path = format!("grammar/{name}.peg");
        let src = std::fs::read_to_string(&path).unwrap();
        let ir = match pegen::compile(&src) {
            Ok(ir) => ir,
            Err(e) => panic!("{path}:\n{}", e.render(&path, &src)),
        };
        assert!(ir.schema.is_some(), "{path} declares an AST");
    }
}

// ---- what the declarations become in Rust ------------------------------------

fn emit(src: &str) -> pegen::Result<String> {
    pegen::generate_rust(src, &pegen::backend::rust::Options::default())
}

#[test]
fn a_type_name_becomes_upper_camel_case() {
    let out = emit("ast { expr_context = Load | Store }\nstart[expr_context]: 'x' { Load }\n")
        .unwrap();
    assert!(out.contains("pub enum ExprContext { Load, Store }"), "{out}");
    // Field-less throughout, so it is a plain value rather than an arena handle.
    assert!(!out.contains("ExprContextRef"), "{out}");
}

#[test]
fn a_type_with_fields_gets_an_arena_and_a_handle() {
    let out = emit("ast { e = E(string s) }\nstart[e]: a=NAME { E(s: a.text) }\n").unwrap();
    assert!(out.contains("pub struct ERef(pub u32);"), "{out}");
    assert!(out.contains("pub e: Vec<E>,"), "{out}");
    assert!(out.contains("fn alloc_e(&mut self, node: E) -> ERef"), "{out}");
    assert!(out.contains("impl std::ops::Index<ERef> for Ast"), "{out}");
}

#[test]
fn a_reserved_word_is_escaped_rather_than_emitted_raw() {
    // `Python.asdl` renames `else` to `orelse` by hand for exactly this reason. A
    // generator that ignores it emits code that does not compile.
    // A product declaration, so the field lands on a struct.
    let product = emit("ast { s = (string type) }\nstart[s]: a=NAME { s(type: a.text) }\n")
        .unwrap();
    assert!(product.contains("pub r#type: String,"), "{product}");
    assert!(product.contains("r#type: _f0"), "{product}");

    // And on a variant of a sum.
    let sum = emit("ast { s = S(string type) | T }\nstart[s]: a=NAME { S(type: a.text) }\n")
        .unwrap();
    assert!(sum.contains("S { r#type: String }"), "{sum}");
}

#[test]
fn a_name_no_raw_identifier_can_carry_is_refused() {
    let err = emit("ast { s = S(string self) }\nstart[s]: a=NAME { S(self: a.text) }\n")
        .unwrap_err();
    assert!(err.msg.contains("cannot be spelled as a Rust identifier"), "{}", err.msg);
}

#[test]
fn two_types_that_would_collide_in_rust_are_refused() {
    let camel = emit("ast { expr = A\n Expr = B }\nstart[expr]: 'x' { A }\n").unwrap_err();
    assert!(camel.msg.contains("would both be `Expr`"), "{}", camel.msg);

    // Distinct in Rust, but they would want the same arena slot.
    let arena = emit("ast { FOO = A(string x)\n Foo = B(string y) }\nstart[FOO]: a=NAME { A(x: a.text) }\n")
        .unwrap_err();
    assert!(arena.msg.contains("share the arena slot"), "{}", arena.msg);
}

#[test]
fn a_rule_must_say_what_it_produces_before_it_can_be_emitted() {
    // Checking tolerates a missing annotation; codegen cannot, because the function
    // needs a return type. The line is drawn where every other unsupported construct
    // draws it — at codegen, not at parse.
    let src = "ast { e = E }\nstart: a=NAME { E() }\n";
    assert!(pegen::compile(src).is_ok(), "it should still compile to IR");
    let err = emit(src).unwrap_err();
    assert!(err.msg.contains("needs a `[type]` annotation"), "{}", err.msg);
}

#[test]
fn a_group_whose_alternatives_disagree_cannot_be_emitted() {
    // `(a | b)` has no declaration to hold it to, so its type has to be inferred — and
    // there is nothing to infer when the branches produce different things.
    let src = "ast { a = A(string s)\n b = B(string s) }\n\
               start[a]: x=(p | q) { x }\n\
               p[a]: t=NAME { A(s: t.text) }\n\
               q[b]: t=NAME { B(s: t.text) }\n";
    let err = emit(src).unwrap_err();
    assert!(err.msg.contains("cannot work out what"), "{}", err.msg);
}

#[test]
fn schema_build_is_reachable_on_its_own() {
    // The schema is a public type, so a backend can read the declarations without going
    // back to the surface tree.
    let cst = pegen::meta::parse("ast { a = A(string s) }\nstart[a]: x=NAME { A(s: x.text) }\n")
        .unwrap();
    let schema = Schema::build(&cst.ast).unwrap();
    assert_eq!(schema.decls.len(), 1);
    assert!(schema.variant("A").is_some());
    assert!(schema.variant("B").is_none());
}
