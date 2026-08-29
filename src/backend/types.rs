//! What every rule produces, and what each declared type is called in the target.
//!
//! Both halves were duplicated per backend before milestone 6, and the duplication was
//! not benign: the *questions* are target-independent — that `Value*` is a list of
//! `Value`, that `expr` and `Expr` would collide once camel-cased — and two copies of an
//! answer are two chances to drift. What genuinely varies is the spelling, and that is
//! [`Naming`]'s job.
//!
//! [`crate::backend::schema::RuleTypes`] does the harder half: the fixpoint that types
//! the synthetic rules the desugarer invented.

use std::collections::HashMap;

use crate::ast::{Schema, Ty};
use crate::backend::schema::{self, RuleTypes, Shape};
use crate::backend::target::Naming;
use crate::diag::{Diagnostic, Result, Span};
use crate::ir::{Ir, ItemKind, Rule};

pub struct Types<'a> {
    pub schema: &'a Schema,
    /// Declared type name → its name in the target.
    names: HashMap<String, String>,
    rules: RuleTypes,
}

impl<'a> Types<'a> {
    pub fn new(ir: &Ir, schema: &'a Schema, b: &impl Naming) -> Result<Types<'a>> {
        let mut names = HashMap::new();
        let mut taken: HashMap<String, String> = HashMap::new();
        for d in &schema.decls {
            let target = b.type_name(&d.name);
            if let Some(other) = taken.insert(target.clone(), d.name.clone()) {
                return Err(Diagnostic::new(
                    d.span,
                    format!(
                        "`{}` and `{other}` would both be `{target}` in {}",
                        d.name,
                        b.lang()
                    ),
                )
                .note("type names are converted to upper camel case for this target"));
            }
            names.insert(d.name.clone(), target);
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

    /// The target's name for a declared type, e.g. `expr` → `Expr`.
    pub fn name(&self, decl: &str) -> &str {
        self.names.get(decl).expect("declared types are indexed")
    }

    /// The arena slot holding a declared type's nodes: its name, lower-cased, escaped.
    pub fn arena(&self, decl: &str, span: Span, b: &impl Naming) -> Result<String> {
        b.ident(&decl.to_lowercase(), "type", span)
    }

    pub fn rule_ty(&self, rule: &Rule) -> &Ty {
        self.rules.of(rule)
    }

    /// What one item binds, once every rule's type is settled.
    pub fn item(&self, kind: &ItemKind) -> Ty {
        self.rules.item(kind)
    }
}

/// Reject names the target cannot spell, and arena slots two types would share.
///
/// Up front, before anything is emitted, so a grammar that cannot work in this target
/// says so once rather than producing a file that will not compile.
pub fn check_names(types: &Types, b: &impl Naming) -> Result<()> {
    let mut seen: HashMap<String, &str> = HashMap::new();
    for decl in &types.schema.decls {
        for v in &decl.variants {
            b.ident(&v.name, "variant", v.span)?;
            for f in &v.fields {
                b.ident(&f.name, "field", f.span)?;
            }
        }

        // An enumeration's values need no storage, so they claim no slot.
        if types.shape(&decl.name) == Shape::Value {
            continue;
        }
        let arena = types.arena(&decl.name, decl.span, b)?;
        if let Some(other) = seen.insert(arena.clone(), &decl.name) {
            return Err(Diagnostic::new(
                decl.span,
                format!(
                    "`{}` and `{other}` would share the arena slot `{arena}`",
                    decl.name
                ),
            ));
        }
    }
    Ok(())
}
