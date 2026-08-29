//! What every rule produces, and what shape each declared type has.
//!
//! Target-independent, and shared by every backend. Which Rust type a `Value*` becomes
//! is the backend's business; *that* it is a list of `Value` is the grammar's, and
//! working it out twice would only let the two answers drift apart.

use std::collections::HashMap;

use crate::ast::check::expr_ty;
use crate::ast::{Decl, Schema, Ty};
use crate::diag::{Diagnostic, Result};
use crate::ir::{Alt, Ir, Item, ItemKind, Rule, RuleKind};

/// How a declared type is built, which decides what a backend emits for it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shape {
    /// Every variant is field-less, so the type is an enumeration and its values need
    /// no storage of their own.
    Value,
    /// One variant, named after the type: its fields are always present.
    Product,
    /// Several variants, so reading a field means knowing which one it is.
    Sum,
}

pub fn shape(decl: &Decl) -> Shape {
    if decl.variants.iter().all(|v| v.fields.is_empty()) {
        Shape::Value
    } else if decl.as_product().is_some() {
        Shape::Product
    } else {
        Shape::Sum
    }
}

/// The type of every rule in the IR, declared and synthetic alike.
pub struct RuleTypes {
    rules: Vec<Ty>,
}

impl RuleTypes {
    pub fn new(ir: &Ir, schema: &Schema) -> Result<RuleTypes> {
        let mut known: Vec<Option<Ty>> = vec![None; ir.rules.len()];

        for rule in ir.declared() {
            let Some(text) = &rule.ty else {
                return Err(Diagnostic::new(
                    rule.span,
                    format!("rule `{}` needs a `[type]` annotation", rule.name),
                )
                .note(
                    "this grammar declares an `ast { … }` block, so every rule has to say \
                     which declared type it produces",
                ));
            };
            known[rule.id.0] = Some(schema.resolve_annotation(text, rule.span)?);
        }

        // Each pass settles the synthetic rules whose dependencies are now known. They
        // form a DAG — the desugarer numbers them bottom-up — so this terminates; the
        // bound is belt and braces.
        let mut solver = Solver { schema, known };
        for _ in 0..ir.rules.len() + 1 {
            let mut progress = false;
            for rule in ir.synthetic() {
                if solver.known[rule.id.0].is_some() {
                    continue;
                }
                if let Some(ty) = solver.synthetic(rule)? {
                    solver.known[rule.id.0] = Some(ty);
                    progress = true;
                }
            }
            if !progress {
                break;
            }
        }

        let rules = solver
            .known
            .into_iter()
            .enumerate()
            .map(|(i, ty)| {
                ty.ok_or_else(|| {
                    let rule = &ir.rules[i];
                    Diagnostic::new(
                        rule.span,
                        format!("cannot work out what `{}` produces", rule.name),
                    )
                    .note("a group's alternatives have to agree on one type")
                })
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(RuleTypes { rules })
    }

    pub fn of(&self, rule: &Rule) -> &Ty {
        &self.rules[rule.id.0]
    }

    /// What one item binds, once every rule's type is settled.
    pub fn item(&self, kind: &ItemKind) -> Ty {
        item_ty(kind, &|i| Some(self.rules[i].clone()))
            .expect("every rule is typed by the time items are read")
    }
}

/// The fixpoint's working state: the same lookups, over partial knowledge.
struct Solver<'a> {
    schema: &'a Schema,
    known: Vec<Option<Ty>>,
}

impl<'a> Solver<'a> {
    fn synthetic(&self, rule: &Rule) -> Result<Option<Ty>> {
        let alt = &rule.alts[0];
        Ok(match rule.kind {
            // `e*` and `e+` repeat their last item; `s.e+` is `e _loop0_M`, and the
            // element is the first item because the separator is dropped.
            RuleKind::Loop0 | RuleKind::Loop1 => alt
                .items
                .last()
                .and_then(|last| self.item(&last.kind))
                .map(Ty::list),
            RuleKind::Gather => alt
                .items
                .first()
                .and_then(|first| self.item(&first.kind))
                .map(Ty::list),
            // A group or `[ … ]`: whatever its alternatives produce, if they agree.
            RuleKind::Tmp => {
                let mut common: Option<Ty> = None;
                for alt in &rule.alts {
                    let Some(ty) = self.alt(alt)? else {
                        return Ok(None);
                    };
                    match &common {
                        None => common = Some(ty),
                        Some(prev) if *prev == ty => {}
                        Some(_) => return Ok(None),
                    }
                }
                common
            }
            RuleKind::Declared => unreachable!("declared rules take their annotation"),
        })
    }

    fn alt(&self, alt: &Alt) -> Result<Option<Ty>> {
        let mut env: HashMap<&str, Ty> = HashMap::new();
        for item in &alt.items {
            if let Some(name) = &item.name {
                let Some(ty) = self.item(&item.kind) else {
                    return Ok(None);
                };
                env.insert(name.as_str(), ty);
            }
        }

        if let Some(action) = &alt.action {
            let expr = action.expr.as_ref().expect("an AST is declared");
            return expr_ty(self.schema, expr, &env).map(Some);
        }

        match passthrough(alt).as_slice() {
            [one] => Ok(self.item(&one.kind)),
            _ => Ok(None),
        }
    }

    fn item(&self, kind: &ItemKind) -> Option<Ty> {
        item_ty(kind, &|i| self.known[i].clone())
    }
}

/// `known` is a lookup rather than a slice so the fixpoint and the settled table share
/// one implementation.
fn item_ty(kind: &ItemKind, known: &dyn Fn(usize) -> Option<Ty>) -> Option<Ty> {
    match kind {
        ItemKind::Rule(id) => known(id.0),
        ItemKind::Token(_) | ItemKind::Keyword(_) | ItemKind::SoftKeyword(_) => Some(Ty::Token),
        ItemKind::Optional(inner) => item_ty(inner, known).map(Ty::opt),
        ItemKind::Forced(inner) => item_ty(inner, known),
        ItemKind::Lookahead { .. } | ItemKind::Cut => Some(Ty::Unit),
    }
}

/// Whether an alternative contains a `~`, and so can commit part-way through.
pub fn alt_has_cut(alt: &Alt) -> bool {
    alt.items.iter().any(|i| matches!(i.kind, ItemKind::Cut))
}

/// `expr_context` → `ExprContext`. Already-camel names are left alone.
///
/// Shared because both targets so far want upper camel case for a type name; a target
/// that does not can render its own.
pub fn camel(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = true;
    for c in name.chars() {
        if c == '_' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// The items an alternative could pass through when it has no action: its bindings if it
/// has any, otherwise its rule references. The same rule the checker applies to the
/// surface tree, restated over flat items.
pub fn passthrough(alt: &Alt) -> Vec<&Item> {
    let named: Vec<_> = alt.items.iter().filter(|i| i.name.is_some()).collect();
    if !named.is_empty() {
        return named;
    }
    alt.items
        .iter()
        .filter(|i| matches!(i.kind, ItemKind::Rule(_)))
        .collect()
}
