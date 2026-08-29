//! One canonical rendering of a typed AST, decided here and spelled by each backend.
//!
//! ```text
//! (BinOp left=(Num value="1") op=Add right=(Num value="2"))
//! (Object members=[(Member key="a" value=(Null)) (Member key="b" value=(Bool value=true))])
//! (Lambda args=none body=(Name id="x"))
//! ```
//!
//! The format lives here, as literal text a backend never invents any of, because two
//! hand-written formats that agree today are free to drift — and a harness reporting a
//! *formatting* difference as a *parsing* difference is worse than no harness. Scalars
//! go through the runtime ([`scalar_helper`]) so that escaping is agreed once per target
//! rather than once per grammar.

use crate::ast::Ty;
use crate::backend::schema::Shape;
use crate::backend::target::Naming;
use crate::backend::types::Types;
use crate::diag::Result;

/// Not `null` or `None`: both are words some target would rather spell its own way, and
/// the point is that none of them gets to.
pub const NONE: &str = "none";

pub struct Plan {
    pub types: Vec<DumpType>,
    /// Lets every target offer the same `parse(src).dump()` whatever the start rule
    /// produces.
    pub root: Ty,
}

pub struct DumpType {
    /// As written in the grammar, e.g. `expr`.
    pub decl: String,
    /// As written in the target, e.g. `Expr`.
    pub name: String,
    /// The arena slot, and for an enumeration — which has none — still the suffix its
    /// dump function is named with.
    pub slot: String,
    pub shape: Shape,
    pub variants: Vec<DumpVariant>,
}

impl DumpType {
    pub fn fn_name(&self) -> String {
        format!("dump_{}", self.slot)
    }
}

pub struct DumpVariant {
    /// Already escaped.
    pub name: String,
    /// One more than there are fields, so rendering is
    /// `chunks[0] + f[0] + chunks[1] + … + chunks[n]`.
    pub chunks: Vec<String>,
    pub fields: Vec<DumpField>,
}

pub struct DumpField {
    /// Already escaped.
    pub name: String,
    pub ty: Ty,
}

pub fn plan(types: &Types, root: &Ty, b: &impl Naming) -> Result<Plan> {
    let mut out = Vec::new();

    for decl in &types.schema.decls {
        let shape = types.shape(&decl.name);
        let mut variants = Vec::new();

        for v in &decl.variants {
            let name = b.ident(&v.name, "variant", v.span)?;
            let mut fields = Vec::new();
            let mut chunks = Vec::new();

            // Bare, as `op=Add`: the parentheses mean "there is something inside".
            if shape == Shape::Value {
                variants.push(DumpVariant {
                    name,
                    chunks: vec![v.name.clone()],
                    fields,
                });
                continue;
            }

            let mut head = format!("({}", v.name);

            for f in &v.fields {
                // The grammar's field name, not the target's: Rust would print `r#type`
                // where Python prints `type`.
                head.push_str(&format!(" {}=", f.name));
                chunks.push(std::mem::take(&mut head));
                fields.push(DumpField {
                    name: b.ident(&f.name, "field", f.span)?,
                    ty: f.ty.clone(),
                });
            }
            head.push(')');
            chunks.push(head);

            variants.push(DumpVariant {
                name,
                chunks,
                fields,
            });
        }

        out.push(DumpType {
            decl: decl.name.clone(),
            name: types.name(&decl.name).to_string(),
            slot: types.arena(&decl.name, decl.span, b)?,
            shape,
            variants,
        });
    }

    Ok(Plan {
        types: out,
        root: root.clone(),
    })
}

pub fn fn_for<'p>(plan: &'p Plan, ty: &Ty) -> Option<&'p DumpType> {
    match ty {
        Ty::Node(n) => plan.types.iter().find(|t| t.decl == *n),
        _ => None,
    }
}

/// Only the helpers this AST reaches, so a target naming its imports emits no unused one.
pub fn helpers(schema: &crate::ast::Schema) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for decl in &schema.decls {
        for v in &decl.variants {
            for f in &v.fields {
                if let Some(h) = scalar_helper(leaf(&f.ty))
                    && !out.contains(&h)
                {
                    out.push(h);
                }
            }
        }
    }
    out.sort_unstable();
    out
}

/// What a list of optionals of … is ultimately made of.
fn leaf(ty: &Ty) -> &Ty {
    match ty {
        Ty::List(t) | Ty::Opt(t) => leaf(t),
        other => other,
    }
}

/// Named identically in every runtime library, so generated code is the same call
/// whatever the target.
pub fn scalar_helper(ty: &Ty) -> Option<&'static str> {
    Some(match ty {
        Ty::Scalar("string") => "dump_str",
        Ty::Scalar("int") => "dump_int",
        Ty::Scalar("float") => "dump_float",
        Ty::Scalar(_) => "dump_bool",
        Ty::Token => "dump_token",
        _ => return None,
    })
}
