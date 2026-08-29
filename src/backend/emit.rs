//! The shared driver: one walk of the IR, for every target.
//!
//! This is where milestone 6's extraction actually paid. Before it, the Rust and Python
//! emitters each decided — separately, in prose that had already begun to diverge —
//! which rules need a memo cache, which alternatives can commit, which item a loop
//! repeats, which one an action-less alternative passes through, how a gather splices
//! its separator away, and what a grammar with an `(error)` rule should be told. None of
//! those answers depends on the target. Two copies of an answer are two chances to
//! drift, and a grammar that meant different things in different targets is precisely
//! the bug the differential harness (`PLAN.md` §7) exists to catch — better not to make
//! it possible.
//!
//! So the shape is: this module decides, [`Backend`] spells. The emitted text is
//! assembled here in the order every target needs it; each piece of it comes back from
//! a trait method that knows nothing except how its own construct is written down.

use std::collections::HashMap;

use crate::ast::Ty;
use crate::backend::action::{Binding, Compiler};
use crate::backend::notation::Notation;
use crate::backend::schema::{alt_has_cut, passthrough};
use crate::backend::target::{
    Backend, Children, LoopCtx, Matcher, RuleCtx, Step, is_loop, memo_field,
};
use crate::backend::tokens::{self, ENDMARKER, Tokens};
use crate::backend::types::{self, Types};
use crate::backend::Bound;
use crate::diag::{Diagnostic, Result};
use crate::ir::{Alt, Ir, ItemKind, Rule, RuleKind};

/// Compile a grammar to one target's source.
pub fn generate<B: Backend>(ir: &Ir, b: &B, trace: bool) -> Result<String> {
    let types = match &ir.schema {
        Some(schema) => Some(Types::new(ir, schema, b)?),
        None => None,
    };
    let tokens = Tokens::build(ir, |regex, flags, span| b.compile_pattern(regex, flags, span))?;

    reject_unsupported(ir)?;
    if let Some(t) = &types {
        types::check_names(t, b)?;
    }

    Emit {
        ir,
        b,
        types,
        tokens,
        trace,
        out: String::new(),
    }
    .run()
}

/// Constructs the front end accepts but no backend can honour yet.
///
/// Refused here rather than at parse: the grammar notation is the same for every target,
/// and a construct that is merely unimplemented should still parse, dump and check.
fn reject_unsupported(ir: &Ir) -> Result<()> {
    // Seed-and-grow covers direct left recursion only; an indirect cycle would recurse
    // at the same position and overflow the stack.
    if let Some(rule) = ir.rules.iter().find(|r| r.left_recursive_indirect) {
        return Err(Diagnostic::new(
            rule.span,
            format!("rule `{}` is indirectly left-recursive", rule.name),
        )
        .note("seed-and-grow handles direct left recursion only; see `PLAN.md` §6.3")
        .note("rewrite the cycle so the recursion is direct, or use repetition"));
    }

    // Nothing honours `(error)` yet, and ungated it would run in the normal pass and
    // reject valid input — wrong, not merely unhelpful.
    if let Some(rule) = ir.rules.iter().find(|r| r.second_pass_only) {
        return Err(Diagnostic::new(
            rule.span,
            format!("rule `{}` is an error-recovery rule", rule.name),
        )
        .note(
            "`(error)` rules must be gated to the second, error-reporting pass; the \
             two-pass driver arrives in milestone 9",
        )
        .note(
            "emitting one as an ordinary alternative would let it match during a normal \
             parse and reject valid input",
        ));
    }
    Ok(())
}

struct Emit<'a, B: Backend> {
    ir: &'a Ir,
    b: &'a B,
    /// Present exactly when the grammar declared an AST, which is what selects typed
    /// emission over the generic tree.
    types: Option<Types<'a>>,
    tokens: Tokens<B::Pattern>,
    trace: bool,
    out: String,
}

impl<'a, B: Backend> Emit<'a, B> {
    fn run(mut self) -> Result<String> {
        let memoised = self.memoised();
        self.out
            .push_str(&self.b.prelude(self.ir, &memoised, self.types.as_ref()));
        let start = self.rule_ctx(self.ir.rule(self.ir.start));
        self.out.push_str(&self.b.entry_point(&start));

        for rule in &self.ir.rules {
            self.rule(rule)?;
        }
        self.out.push_str(&self.b.rules_end());

        if let Some(types) = &self.types {
            let root_ty = types.rule_ty(self.ir.rule(self.ir.start)).clone();
            self.out.push_str(&declarations(self.b, types)?);
            self.out
                .push_str(&self.b.parsed_decl(&self.b.ty_text(&root_ty, types)));
            let plan = crate::backend::dump::plan(types, &root_ty, self.b)?;
            self.out.push_str(&self.b.dump_decl(&plan));
        }

        let literals = tokens::punctuation_literals(self.ir);
        self.out
            .push_str(&self.b.token_tables(&self.tokens, &literals));
        Ok(self.out)
    }

    /// Whether the grammar declared an AST, and so gets typed nodes.
    fn typed(&self) -> bool {
        self.types.is_some()
    }

    /// Rules that need a memo cache: those asking for one, plus the left-recursive ones,
    /// which need somewhere to keep the seed whether or not the grammar asked.
    fn memoised(&self) -> Vec<&'a Rule> {
        self.ir
            .rules
            .iter()
            .filter(|r| r.memo || r.left_recursive)
            .collect()
    }

    fn rule_ctx<'r>(&self, rule: &'r Rule) -> RuleCtx<'r> {
        let method = self.b.method_name(rule);
        RuleCtx {
            rule,
            memo_field: memo_field(&method),
            method,
            memo: rule.memo || rule.left_recursive,
            left_rec: rule.left_recursive,
            trace: self.trace,
            ret_ty: self.ret_ty(rule),
        }
    }

    /// How a rule's result is spelled. Empty for a dynamically typed target.
    fn ret_ty(&self, rule: &Rule) -> String {
        match &self.types {
            Some(t) => self.b.ty_text(t.rule_ty(rule), t),
            None => String::new(),
        }
    }

    fn describe(&self, rule: &Rule, alt: &Alt) -> String {
        Notation::new(self.ir).alt(rule, alt)
    }

    // ---- rules --------------------------------------------------------------

    fn rule(&mut self, rule: &Rule) -> Result<()> {
        let cx = self.rule_ctx(rule);
        self.out.push_str(&self.b.rule_open(&cx));
        match is_loop(rule) {
            true => self.loop_body(rule)?,
            false => self.alts_body(rule)?,
        }
        self.out.push_str(&self.b.rule_close(&cx));
        Ok(())
    }

    /// The ordinary shape: try each alternative, resetting between them.
    fn alts_body(&mut self, rule: &Rule) -> Result<()> {
        let any_cut = rule.alts.iter().any(alt_has_cut);
        self.out.push_str(&self.b.alts_open(any_cut));

        for (i, alt) in rule.alts.iter().enumerate() {
            let comment = self.describe(rule, alt);
            self.out.push_str(&self.b.alt_open(i, &comment));

            let bound = self.items(alt, i, self.b.alt_indent(), false, rule)?;
            let text = match self.typed() {
                true => {
                    let value = self.alt_value(rule, alt, &bound)?;
                    self.b.alt_return(i, &value)
                }
                false => {
                    let kids = children(&bound, rule);
                    self.b.generic_return(i, &rule.name, &kids)
                }
            };
            self.out.push_str(&text);
            self.out.push_str(&self.b.alt_close(i, alt_has_cut(alt)));
        }

        self.out.push_str(&self.b.alts_end());
        Ok(())
    }

    /// `e*` and `e+`: repeat the single alternative until it stops matching.
    fn loop_body(&mut self, rule: &Rule) -> Result<()> {
        debug_assert_eq!(rule.alts.len(), 1, "loop rules have exactly one alternative");
        let alt = &rule.alts[0];

        // The list's element, not the list: a loop's own type is `T*`.
        let elem_ty = match &self.types {
            Some(t) => match t.rule_ty(rule) {
                Ty::List(inner) => self.b.ty_text(inner, t),
                other => self.b.ty_text(other, t),
            },
            None => String::new(),
        };
        let comment = self.describe(rule, alt);
        let cx = LoopCtx {
            rule,
            comment: &comment,
            elem_ty,
            min_one: rule.kind == RuleKind::Loop1,
        };
        self.out.push_str(&self.b.loop_open(&cx));

        let bound = self.items(alt, 0, self.b.loop_indent(), true, rule)?;

        // The repeated element is the last item. For a gather's loop rule
        // (`_loop0_M: sep e`) that drops the separator, which is what the notation
        // promises: "the generated parse tree does not include the separator".
        let Some(last) = bound.last() else {
            return Err(Diagnostic::new(rule.span, "loop rule has no items"));
        };
        if last.optional {
            return Err(Diagnostic::new(
                rule.span,
                "the repeated element of a loop cannot be optional",
            ));
        }
        self.out.push_str(&self.b.loop_push(&cx, &last.var));

        // A loop is the one rule whose value is not built by an action: it is the list
        // it just collected, or the same list wrapped as a generic node.
        let value = match self.typed() {
            true => "_items".to_string(),
            false => self.b.generic_list(&rule.name, "_items"),
        };
        self.out.push_str(&self.b.loop_close(&cx, &value));
        Ok(())
    }

    // ---- items --------------------------------------------------------------

    /// Bind each item in order, leaving on the first that does not match.
    fn items(
        &mut self,
        alt: &Alt,
        alt_idx: usize,
        indent: usize,
        in_loop: bool,
        rule: &Rule,
    ) -> Result<Vec<Bound>> {
        let pad = "    ".repeat(indent);
        let s = Step {
            indent,
            alt: alt_idx,
            in_loop,
            pad: &pad,
        };
        let mut bound = Vec::new();

        for (i, item) in alt.items.iter().enumerate() {
            let var = format!("v{i}");
            let mut binds = |optional| {
                bound.push(Bound {
                    var: format!("v{i}"),
                    optional,
                    item: i,
                })
            };

            let text = match &item.kind {
                // Matches nothing and binds nothing; it only records that everything
                // after it in this alternative is now committed.
                ItemKind::Cut => self.b.step_cut(&s),

                ItemKind::Forced(inner) => {
                    let m = self.matcher(inner, rule)?;
                    let expected = Notation::new(self.ir).kind(inner);
                    binds(false);
                    self.b.step_forced(&s, &var, &m, &expected)
                }

                ItemKind::Lookahead { positive, inner } => {
                    let m = self.matcher(inner, rule)?;
                    self.b.step_lookahead(&s, &m, *positive)
                }

                ItemKind::Optional(inner) => {
                    let m = self.matcher(inner, rule)?;
                    binds(true);
                    self.b.step_optional(&s, &var, &m)
                }

                other => {
                    let m = self.matcher(other, rule)?;
                    binds(false);
                    self.b.step_match(&s, &var, &m)
                }
            };
            self.out.push_str(&text);
        }
        Ok(bound)
    }

    /// Resolve one leaf to the matcher a backend renders.
    fn matcher(&self, kind: &ItemKind, rule: &Rule) -> Result<Matcher> {
        Ok(match kind {
            ItemKind::Rule(id) => Matcher::Rule {
                method: self.b.method_name(self.ir.rule(*id)),
            },
            ItemKind::Token(name) if name == ENDMARKER => Matcher::EndMarker,
            ItemKind::Token(name) => Matcher::Token {
                kind: self.tokens.index(name, rule, self.ir)?,
                name: name.clone(),
            },
            ItemKind::Keyword(k) => Matcher::Literal { text: k.clone() },
            // A soft keyword is an identifier matched by text, so it needs to know which
            // declared type the identifiers are. By convention that is `NAME`.
            ItemKind::SoftKeyword(k) => Matcher::SoftKeyword {
                kind: self.tokens.index("NAME", rule, self.ir)?,
                text: k.clone(),
            },
            // Nesting beyond one level cannot occur: the desugarer lifts groups into
            // rules, so an inner kind is always a leaf.
            ItemKind::Optional(_)
            | ItemKind::Lookahead { .. }
            | ItemKind::Forced(_)
            | ItemKind::Cut => {
                return Err(Diagnostic::new(
                    rule.span,
                    "unexpected nested item; the IR should be flat",
                ));
            }
        })
    }

    /// The value an alternative produces, in typed mode: its action, or the one item
    /// that passes through.
    fn alt_value(&self, rule: &Rule, alt: &Alt, bound: &[Bound]) -> Result<String> {
        let types = self.types.as_ref().expect("typed mode");
        let want = types.rule_ty(rule).clone();

        // A gather rule is `e _loop0_M`: the first element, then the rest. Splicing them
        // is what makes `s.e+` one flat list rather than a pair.
        if rule.kind == RuleKind::Gather && bound.len() == 2 {
            return Ok(self.b.gather_value(&bound[0].var, &bound[1].var));
        }

        let mut env: HashMap<String, Binding> = HashMap::new();
        for b in bound {
            let item = &alt.items[b.item];
            if let Some(name) = &item.name {
                env.insert(
                    name.clone(),
                    Binding {
                        var: b.var.clone(),
                        ty: types.item(&item.kind),
                    },
                );
            }
        }

        if let Some(act) = &alt.action {
            let expr = act.expr.as_ref().expect("an AST is declared");
            return Compiler::new(self.b, types, env, "_span").compile(expr, &want);
        }

        let candidates = passthrough(alt);
        let [one] = candidates.as_slice() else {
            return Err(Diagnostic::new(
                alt.span,
                format!(
                    "cannot tell what this alternative of `{}` produces",
                    rule.name
                ),
            )
            .note("give it an action, or bind the one item that is the result"));
        };
        let idx = alt
            .items
            .iter()
            .position(|i| std::ptr::eq(i, *one))
            .expect("the candidate came from this alternative");
        let b = bound
            .iter()
            .find(|b| b.item == idx)
            .expect("a pass-through candidate is always bound");
        Ok(self
            .b
            .coerce(b.var.clone(), &types.item(&one.kind), &want))
    }
}

/// What an untyped alternative's children are, before anyone spells them.
fn children<'b>(bound: &'b [Bound], rule: &Rule) -> Children<'b> {
    if rule.kind == RuleKind::Gather && bound.len() == 2 {
        return Children::Gather {
            first: &bound[0].var,
            rest: &bound[1].var,
        };
    }
    match bound.iter().all(|b| !b.optional) {
        true => Children::All(bound.iter().map(|b| b.var.as_str()).collect()),
        false => Children::Mixed(bound),
    }
}

/// Walk the declared AST once, emitting each type through the backend.
fn declarations<B: Backend>(b: &B, types: &Types) -> Result<String> {
    use crate::backend::schema::Shape;
    use crate::backend::target::{DeclSpec, FieldSpec, VariantSpec};

    let mut out = b.decls_header();
    // Kept so the arena can be emitted once, after every type it holds.
    let mut slots: Vec<(String, String, String, Shape)> = Vec::new();

    for decl in &types.schema.decls {
        let name = types.name(&decl.name).to_string();
        let shape = types.shape(&decl.name);

        // An enumeration's values carry nothing, so they need no arena slot and no
        // handle — the value itself is the whole node.
        if shape == Shape::Value {
            let variants = decl
                .variants
                .iter()
                .map(|v| b.ident(&v.name, "variant", v.span))
                .collect::<Result<Vec<_>>>()?;
            out.push_str(&b.enum_decl(&name, &variants));
            continue;
        }

        let arena = types.arena(&decl.name, decl.span, b)?;
        let variants = decl
            .variants
            .iter()
            .map(|v| {
                Ok(VariantSpec {
                    name: b.ident(&v.name, "variant", v.span)?,
                    fields: v
                        .fields
                        .iter()
                        .map(|f| {
                            Ok(FieldSpec {
                                name: b.ident(&f.name, "field", f.span)?,
                                ty_text: b.ty_text(&f.ty, types),
                                ty: f.ty.clone(),
                            })
                        })
                        .collect::<Result<Vec<_>>>()?,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        out.push_str(&b.node_decl(
            &DeclSpec {
                decl: &decl.name,
                name: &name,
                arena: &arena,
                shape,
            },
            &variants,
        ));
        slots.push((decl.name.clone(), name, arena, shape));
    }

    let specs: Vec<DeclSpec> = slots
        .iter()
        .map(|(decl, name, arena, shape)| DeclSpec {
            decl,
            name,
            arena,
            shape: *shape,
        })
        .collect();
    out.push_str(&b.arena_decl(&specs));
    Ok(out)
}
