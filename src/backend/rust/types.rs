//! What each declared type is called in Rust.
//!
//! Grammar names are ASDL-flavoured (`expr`, `unaryop`), Rust wants `Expr` and
//! `Unaryop`, and either could collide with a keyword. What every *rule* produces is a
//! target-independent question, answered once in [`crate::backend::schema`].

use std::collections::HashMap;

use crate::ast::{Schema, Ty};
pub use crate::backend::schema::Shape;
use crate::backend::schema::{self, RuleTypes};
use crate::diag::{Diagnostic, Result};
use crate::ir::{Ir, ItemKind, Rule};

pub struct Types<'a> {
    pub schema: &'a Schema,
    /// Declared type name → its Rust name.
    names: HashMap<String, String>,
    rules: RuleTypes,
}

impl<'a> Types<'a> {
    pub fn new(ir: &Ir, schema: &'a Schema) -> Result<Types<'a>> {
        let mut names = HashMap::new();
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
            names.insert(d.name.clone(), rust);
        }

        Ok(Types { schema, names, rules: RuleTypes::new(ir, schema)? })
    }

    pub fn shape(&self, decl: &str) -> Shape {
        schema::shape(self.schema.decl(decl).expect("declared types are indexed"))
    }

    /// The Rust name of a declared type, e.g. `expr` → `Expr`.
    pub fn name(&self, decl: &str) -> &str {
        self.names.get(decl).expect("declared types are indexed")
    }

    /// The handle type for an arena-allocated declared type, e.g. `ExprRef`.
    pub fn handle(&self, decl: &str) -> String {
        format!("{}Ref", self.name(decl))
    }

    pub fn rule_ty(&self, rule: &Rule) -> &Ty {
        self.rules.of(rule)
    }

    /// What one item binds, once every rule's type is settled.
    pub fn item(&self, kind: &ItemKind) -> Ty {
        self.rules.item(kind)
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
