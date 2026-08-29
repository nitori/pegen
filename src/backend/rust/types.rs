//! What every rule returns, and what each declared type is called in Rust.
//!
//! Two jobs. The first is naming: grammar names are ASDL-flavoured (`expr`, `unaryop`),
//! Rust wants `Expr` and `Unaryop`, and either could collide with a keyword. The second
//! is typing every rule in the IR — including the synthetic ones, which carry no
//! annotation because nobody wrote them.

use std::collections::HashMap;

use crate::ast::{Schema, Ty};
use crate::ast::check::expr_ty;
use crate::diag::{Diagnostic, Result};
use crate::ir::{Alt, Ir, ItemKind, Rule, RuleKind};

/// A declared type's shape in Rust.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shape {
    /// Every variant is field-less, so it is a plain `Copy` enum passed by value. An
    /// arena entry for `Add` would be a handle to nothing.
    Value,
    /// One variant named after the type: a struct, with its fields always present.
    Product,
    /// Several variants: an enum of them, plus a `…Kind` for the variant itself.
    Sum,
}

pub struct Types<'a> {
    pub schema: &'a Schema,
    /// Declared type name → its Rust name and shape.
    decls: HashMap<String, (String, Shape)>,
    /// One entry per IR rule, in id order.
    rules: Vec<Ty>,
}

impl<'a> Types<'a> {
    pub fn new(ir: &Ir, schema: &'a Schema) -> Result<Types<'a>> {
        let mut decls = HashMap::new();
        let mut taken: HashMap<String, String> = HashMap::new();
        for d in &schema.decls {
            let rust = camel(&d.name);
            if let Some(other) = taken.insert(rust.clone(), d.name.clone()) {
                return Err(Diagnostic::new(
                    d.span,
                    format!("`{}` and `{other}` would both be `{rust}` in Rust", d.name),
                )
                .note("type names are converted to upper camel case for this target"));
            }
            let shape = if d.variants.iter().all(|v| v.fields.is_empty()) {
                Shape::Value
            } else if d.as_product().is_some() {
                Shape::Product
            } else {
                Shape::Sum
            };
            decls.insert(d.name.clone(), (rust, shape));
        }

        let mut t = Types { schema, decls, rules: Vec::new() };
        t.rules = t.rule_types(ir)?;
        Ok(t)
    }

    pub fn shape(&self, decl: &str) -> Shape {
        self.decls.get(decl).expect("declared types are indexed").1
    }

    /// The Rust name of a declared type, e.g. `expr` → `Expr`.
    pub fn name(&self, decl: &str) -> &str {
        &self.decls.get(decl).expect("declared types are indexed").0
    }

    /// The handle type for an arena-allocated declared type, e.g. `ExprRef`.
    pub fn handle(&self, decl: &str) -> String {
        format!("{}Ref", self.name(decl))
    }

    pub fn rule_ty(&self, rule: &Rule) -> &Ty {
        &self.rules[rule.id.0]
    }

    /// What one item binds, once every rule's type is settled.
    pub fn item(&self, kind: &ItemKind) -> Ty {
        self.item_ty(kind, &|i| Some(self.rules[i].clone()))
            .expect("every rule is typed by the time items are emitted")
    }

    /// How a value of this type is spelled in Rust.
    pub fn rust(&self, ty: &Ty) -> String {
        match ty {
            Ty::Node(n) => match self.shape(n) {
                Shape::Value => self.name(n).to_string(),
                _ => self.handle(n),
            },
            Ty::Scalar("string") => "String".into(),
            Ty::Scalar("int") => "i64".into(),
            Ty::Scalar("float") => "f64".into(),
            Ty::Scalar(_) => "bool".into(),
            Ty::Token => "rt::Token".into(),
            Ty::List(t) => format!("Vec<{}>", self.rust(t)),
            Ty::Opt(t) => format!("Option<{}>", self.rust(t)),
            // Neither reaches codegen: a declared rule without an annotation is refused
            // below, and lookahead is never bound.
            Ty::Unknown => "()".into(),
            Ty::Unit => "()".into(),
        }
    }

    // ---- typing the rules -----------------------------------------------------

    /// Declared rules take their annotation; synthetic ones are worked out from what
    /// they were built from, which needs a fixpoint because they can refer to each other.
    fn rule_types(&self, ir: &Ir) -> Result<Vec<Ty>> {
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
            known[rule.id.0] = Some(self.schema.resolve_annotation(text, rule.span)?);
        }

        // Each pass resolves the synthetic rules whose dependencies are now known. They
        // form a DAG, so this settles; the bound is belt and braces.
        for _ in 0..ir.rules.len() + 1 {
            let mut progress = false;
            for rule in ir.synthetic() {
                if known[rule.id.0].is_some() {
                    continue;
                }
                if let Some(ty) = self.synthetic_ty(rule, &known)? {
                    known[rule.id.0] = Some(ty);
                    progress = true;
                }
            }
            if !progress {
                break;
            }
        }

        known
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
            .collect()
    }

    fn synthetic_ty(&self, rule: &Rule, known: &[Option<Ty>]) -> Result<Option<Ty>> {
        let alt = &rule.alts[0];
        Ok(match rule.kind {
            // `e*` and `e+` repeat their last item; `s.e+` is `e _loop0_M`, and the
            // element is the first item because the separator is dropped.
            RuleKind::Loop0 | RuleKind::Loop1 => match alt.items.last() {
                Some(last) => self.item_ty(&last.kind, &|i| known[i].clone()).map(Ty::list),
                None => None,
            },
            RuleKind::Gather => match alt.items.first() {
                Some(first) => self.item_ty(&first.kind, &|i| known[i].clone()).map(Ty::list),
                None => None,
            },
            // A group or `[ … ]`: whatever its alternatives produce, if they agree.
            RuleKind::Tmp => {
                let mut common: Option<Ty> = None;
                for alt in &rule.alts {
                    let Some(ty) = self.alt_ty(alt, known)? else { return Ok(None) };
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

    fn alt_ty(&self, alt: &Alt, known: &[Option<Ty>]) -> Result<Option<Ty>> {
        let mut env: HashMap<&str, Ty> = HashMap::new();
        for item in &alt.items {
            if let Some(name) = &item.name {
                let Some(ty) = self.item_ty(&item.kind, &|i| known[i].clone()) else { return Ok(None) };
                env.insert(name.as_str(), ty);
            }
        }

        if let Some(action) = &alt.action {
            let expr = action.expr.as_ref().expect("an AST is declared");
            return expr_ty(self.schema, expr, &env).map(Some);
        }

        match passthrough(alt).as_slice() {
            [one] => Ok(self.item_ty(&one.kind, &|i| known[i].clone())),
            _ => Ok(None),
        }
    }

    /// `known` is a lookup rather than a slice so the fixpoint below and the settled
    /// table above share one implementation.
    fn item_ty(&self, kind: &ItemKind, known: &dyn Fn(usize) -> Option<Ty>) -> Option<Ty> {
        match kind {
            ItemKind::Rule(id) => known(id.0),
            ItemKind::Token(_) | ItemKind::Keyword(_) | ItemKind::SoftKeyword(_) => {
                Some(Ty::Token)
            }
            ItemKind::Optional(inner) => self.item_ty(inner, known).map(Ty::opt),
            ItemKind::Forced(inner) => self.item_ty(inner, known),
            ItemKind::Lookahead { .. } | ItemKind::Cut => Some(Ty::Unit),
        }
    }
}

/// The items an alternative could pass through when it has no action: its bindings if it
/// has any, otherwise its rule references. Same rule the checker applies to the surface
/// tree, restated over flat items.
pub fn passthrough(alt: &Alt) -> Vec<&crate::ir::Item> {
    let named: Vec<_> = alt.items.iter().filter(|i| i.name.is_some()).collect();
    if !named.is_empty() {
        return named;
    }
    alt.items.iter().filter(|i| matches!(i.kind, ItemKind::Rule(_))).collect()
}

/// `expr_context` → `ExprContext`. Already-camel names are left alone.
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

/// Rust keywords that a raw identifier cannot rescue.
const UNUSABLE: &[&str] = &["crate", "self", "Self", "super"];

/// Every Rust keyword, so a field called `type` or `match` becomes `r#type`.
const KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue",
    "crate", "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "if",
    "gen", "impl", "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override",
    "priv", "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true",
    "try", "type", "typeof", "unsafe", "unsized", "use", "virtual", "where", "while",
    "yield", "Self",
];

/// A name safe to emit as a Rust identifier.
///
/// `Python.asdl` already carries the comment *"use 'orelse' because else is a keyword in
/// target languages"* — the problem is real and language-agnostic, and a generator that
/// ignores it emits code that does not compile.
pub fn ident(name: &str, what: &str, span: crate::diag::Span) -> Result<String> {
    if UNUSABLE.contains(&name) {
        return Err(Diagnostic::new(
            span,
            format!("{what} `{name}` cannot be spelled as a Rust identifier"),
        )
        .note("rename it in the grammar; not even a raw identifier can carry this one"));
    }
    if KEYWORDS.contains(&name) {
        return Ok(format!("r#{name}"));
    }
    Ok(name.to_string())
}
