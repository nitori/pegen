//! The declared AST: what an `ast { … }` block means, and the types actions are checked
//! against.
//!
//! Declared, not inferred. A typo in a node name would otherwise silently invent a node
//! type, and field cardinality is not recoverable from constructor calls alone — see
//! `PLAN.md` §5.

pub mod check;

use std::collections::HashMap;
use std::fmt;

use crate::diag::{Diagnostic, Result, Span};
use crate::meta::cst::{self, Card};

/// Field types that are not declared nodes. Deliberately few: the DSL knows how many
/// values a field holds and which node type it holds, and leaves everything else to the
/// backend's own vocabulary.
pub const SCALARS: &[&str] = &["string", "int", "float", "bool"];

#[derive(Clone, Debug)]
pub struct Decl {
    pub name: String,
    pub variants: Vec<Variant>,
    pub span: Span,
}

impl Decl {
    /// A product type — one variant, named after the type. Only these support field
    /// access, since on a sum type the field set depends on the variant.
    pub fn as_product(&self) -> Option<&Variant> {
        match self.variants.as_slice() {
            [v] if v.name == self.name => Some(v),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Variant {
    pub name: String,
    pub fields: Vec<Field>,
    pub span: Span,
}

impl Variant {
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.name == name)
    }
}

#[derive(Clone, Debug)]
pub struct Field {
    pub name: String,
    pub ty: Ty,
    pub span: Span,
}

/// The type of a value in the action DSL.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Ty {
    /// A declared type, named by the `ast` block.
    Node(String),
    Scalar(&'static str),
    /// A matched token or literal. `.text` and `.value` turn one into a string.
    Token,
    List(Box<Ty>),
    Opt(Box<Ty>),
    /// A rule with no type annotation, or an empty list. Assignable in both directions,
    /// which is what keeps a partly-annotated grammar checkable.
    Unknown,
    /// Lookahead and cut match without producing anything.
    Unit,
}

impl Ty {
    pub fn list(self) -> Ty {
        Ty::List(Box::new(self))
    }

    pub fn opt(self) -> Ty {
        Ty::Opt(Box::new(self))
    }

    /// Whether a value of type `self` may be used where `want` is expected.
    ///
    /// `Unknown` matches anything, and a plain `T` satisfies a `T?` field — writing
    /// `Return(value: e)` for `expr? value` is the common case, not an error.
    pub fn assignable_to(&self, want: &Ty) -> bool {
        match (self, want) {
            (Ty::Unknown, _) | (_, Ty::Unknown) => true,
            (Ty::Unit, _) | (_, Ty::Unit) => false,
            (Ty::List(a), Ty::List(b)) => a.assignable_to(b),
            (Ty::Opt(a), Ty::Opt(b)) => a.assignable_to(b),
            (a, Ty::Opt(b)) => a.assignable_to(b),
            (a, b) => a == b,
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::Node(n) => write!(f, "{n}"),
            Ty::Scalar(n) => write!(f, "{n}"),
            Ty::Token => write!(f, "token"),
            Ty::List(t) => write!(f, "{t}*"),
            Ty::Opt(t) => write!(f, "{t}?"),
            Ty::Unknown => write!(f, "?"),
            Ty::Unit => write!(f, "nothing"),
        }
    }
}

/// The declarations, indexed for lookup by type name and by variant name.
#[derive(Clone, Debug)]
pub struct Schema {
    pub decls: Vec<Decl>,
    by_type: HashMap<String, usize>,
    /// Variant name → its owning declaration. Variant names are unique across the whole
    /// block, which is what lets an action write `Add` without naming its type.
    by_variant: HashMap<String, (usize, usize)>,
}

impl Schema {
    pub fn build(decls: &[cst::AstDecl]) -> Result<Schema> {
        let mut by_type: HashMap<String, usize> = HashMap::new();
        for (i, d) in decls.iter().enumerate() {
            if SCALARS.contains(&d.name.as_str()) {
                return Err(Diagnostic::new(
                    d.span,
                    format!("`{}` is a built-in type and cannot be declared", d.name),
                ));
            }
            if by_type.insert(d.name.clone(), i).is_some() {
                return Err(Diagnostic::new(d.span, format!("duplicate type `{}`", d.name)));
            }
        }

        // Field types resolve against the whole block, so this runs after the index.
        let mut out = Vec::with_capacity(decls.len());
        let mut by_variant: HashMap<String, (usize, usize)> = HashMap::new();
        for (i, d) in decls.iter().enumerate() {
            let mut variants = Vec::with_capacity(d.variants.len());
            for (j, v) in d.variants.iter().enumerate() {
                if let Some(&(prev, _)) = by_variant.get(&v.name) {
                    return Err(Diagnostic::new(
                        v.span,
                        format!("duplicate variant `{}`", v.name),
                    )
                    .note(format!("already declared in `{}`", decls[prev].name)));
                }
                by_variant.insert(v.name.clone(), (i, j));

                let mut fields: Vec<Field> = Vec::with_capacity(v.fields.len());
                for f in &v.fields {
                    if fields.iter().any(|g| g.name == f.name) {
                        return Err(Diagnostic::new(
                            f.span,
                            format!("duplicate field `{}` in `{}`", f.name, v.name),
                        ));
                    }
                    fields.push(Field {
                        name: f.name.clone(),
                        ty: resolve(&f.ty, &by_type)?,
                        span: f.span,
                    });
                }
                variants.push(Variant { name: v.name.clone(), fields, span: v.span });
            }
            out.push(Decl { name: d.name.clone(), variants, span: d.span });
        }

        Ok(Schema { decls: out, by_type, by_variant })
    }

    pub fn decl(&self, name: &str) -> Option<&Decl> {
        self.by_type.get(name).map(|&i| &self.decls[i])
    }

    /// The variant with this name, and the type that owns it.
    pub fn variant(&self, name: &str) -> Option<(&Decl, &Variant)> {
        let &(i, j) = self.by_variant.get(name)?;
        Some((&self.decls[i], &self.decls[i].variants[j]))
    }

    /// Resolve a `[type]` annotation, which uses the same syntax as a field type.
    pub fn resolve_annotation(&self, text: &str, span: Span) -> Result<Ty> {
        let text = text.trim();
        let (name, card) = match text.strip_suffix('*') {
            Some(n) => (n.trim_end(), Card::Many),
            None => match text.strip_suffix('?') {
                Some(n) => (n.trim_end(), Card::Opt),
                None => (text, Card::One),
            },
        };
        resolve(&cst::TypeExpr { name: name.to_string(), card, span }, &self.by_type)
    }
}

fn resolve(ty: &cst::TypeExpr, by_type: &HashMap<String, usize>) -> Result<Ty> {
    let base = if let Some(&s) = SCALARS.iter().find(|s| **s == ty.name) {
        Ty::Scalar(s)
    } else if by_type.contains_key(&ty.name) {
        Ty::Node(ty.name.clone())
    } else {
        return Err(Diagnostic::new(ty.span, format!("unknown type `{}`", ty.name)).note(
            format!("built-in types are {}", SCALARS.join(", ")),
        ));
    };

    Ok(match ty.card {
        Card::One => base,
        Card::Many => base.list(),
        Card::Opt => base.opt(),
    })
}
