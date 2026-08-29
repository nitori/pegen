//! What each declared type is called in Python.
//!
//! Smaller than the Rust backend's counterpart, and the difference is the point: Python
//! is dynamically typed, so there is no return type to render and no handle type to
//! name. All that is left is naming — and one hard limit Rust does not have, since
//! Python has no equivalent of a raw identifier.

use std::collections::HashMap;

use crate::ast::{Schema, Ty};
use crate::backend::schema::{self, RuleTypes, Shape, camel};
use crate::diag::{Diagnostic, Result};
use crate::ir::{Ir, ItemKind, Rule};

pub struct Types<'a> {
    pub schema: &'a Schema,
    names: HashMap<String, String>,
    rules: RuleTypes,
}

impl<'a> Types<'a> {
    pub fn new(ir: &Ir, schema: &'a Schema) -> Result<Types<'a>> {
        let mut names = HashMap::new();
        let mut taken: HashMap<String, String> = HashMap::new();
        for d in &schema.decls {
            let py = camel(&d.name);
            if let Some(other) = taken.insert(py.clone(), d.name.clone()) {
                return Err(Diagnostic::new(
                    d.span,
                    format!("`{}` and `{other}` would both be `{py}` in Python", d.name),
                )
                .note("type names are converted to upper camel case for this target"));
            }
            names.insert(d.name.clone(), py);
        }

        Ok(Types {
            schema,
            names,
            rules: RuleTypes::new(ir, schema)?,
        })
    }

    pub fn shape(&self, decl: &str) -> Shape {
        schema::shape(self.schema.decl(decl).expect("declared types are indexed"))
    }

    /// The Python class name of a declared type, e.g. `expr` → `Expr`.
    pub fn name(&self, decl: &str) -> &str {
        self.names.get(decl).expect("declared types are indexed")
    }

    /// The arena attribute holding this type's nodes.
    pub fn arena(&self, decl: &str, span: crate::diag::Span) -> Result<String> {
        ident(&decl.to_lowercase(), "type", span)
    }

    pub fn rule_ty(&self, rule: &Rule) -> &Ty {
        self.rules.of(rule)
    }

    pub fn item(&self, kind: &ItemKind) -> Ty {
        self.rules.item(kind)
    }
}

/// Python keywords. Unlike Rust, there is no escape hatch — no raw identifiers — so a
/// field named `class` cannot be emitted at all and has to be renamed in the grammar.
///
/// Note what is *not* here: `match`, `case` and `type` are soft keywords, legal as
/// identifiers. A grammar field called `type` needs `r#type` in Rust and nothing here,
/// which is exactly the sort of thing a per-target escaping hook has to allow for.
const KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

pub fn ident(name: &str, what: &str, span: crate::diag::Span) -> Result<String> {
    if KEYWORDS.contains(&name) {
        return Err(Diagnostic::new(
            span,
            format!("{what} `{name}` is a Python keyword and cannot be an identifier"),
        )
        .note("Python has no raw identifiers, so this one has to be renamed in the grammar"));
    }
    Ok(name.to_string())
}
