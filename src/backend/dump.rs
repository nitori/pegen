//! One canonical rendering of a typed AST, decided here and spelled by each backend.
//!
//! `PLAN.md` §7 asks for the differential harness to assert that the *serialised ASTs*
//! from every backend are identical. Until milestone 6 nothing serialised an AST at all:
//! the harness could only diff the generic `Node` tree, which is the path a grammar with
//! no `ast { … }` block takes — so the action DSL and the arena, the whole of milestone
//! 4, crossed no backend boundary and were never compared.
//!
//! The obvious way to close that would be for each backend to emit its own dump, and it
//! is the wrong way: two hand-written formats that happen to agree today would be free
//! to drift, and a harness that reports a difference in *formatting* as a difference in
//! *parsing* is worse than no harness. So the format lives here, as literal text, and a
//! backend never invents any of it. What a backend supplies is only how to reach a field
//! and how to concatenate strings.
//!
//! The format itself, by example — a node is its variant, then `field=value` for each
//! declared field, in declaration order:
//!
//! ```text
//! (BinOp left=(Num value="1") op=Add right=(Num value="2"))
//! (Object members=[(Member key="a" value=(Null)) (Member key="b" value=(Bool value=true))])
//! (Lambda args=none body=(Name id="x"))
//! ```
//!
//! Scalars are rendered by the runtime rather than by generated code — `dump_str` and
//! its neighbours in each runtime library, listed by [`scalar_helper`] — because
//! escaping is exactly the kind of fiddly agreement that should exist once per target
//! and not once per grammar.

use crate::ast::Ty;
use crate::backend::schema::Shape;
use crate::backend::target::Naming;
use crate::backend::types::Types;
use crate::diag::Result;

/// What a missing optional renders as. Not `null` or `None`: both are words some target
/// would rather spell its own way, and the point is that neither gets to.
pub const NONE: &str = "none";

/// Every declared type, with the exact text its dump produces.
pub struct Plan {
    pub types: Vec<DumpType>,
    /// What the start rule produces, so that every target can offer the same one-call
    /// entry point — `parse(src).dump()` — whatever that type turns out to be.
    pub root: Ty,
}

pub struct DumpType {
    /// The name written in the grammar, e.g. `expr`.
    pub decl: String,
    /// That name in the target, e.g. `Expr`.
    pub name: String,
    /// The arena slot holding it — and, for an enumeration that has none, still the
    /// suffix its dump function is named with.
    pub slot: String,
    pub shape: Shape,
    pub variants: Vec<DumpVariant>,
}

impl DumpType {
    /// The routine that renders one value of this type.
    pub fn fn_name(&self) -> String {
        format!("dump_{}", self.slot)
    }
}

pub struct DumpVariant {
    /// The variant's name in the target, already escaped.
    pub name: String,
    /// The literal text around the fields — one more of these than there are fields, so
    /// that rendering is `chunks[0] + f[0] + chunks[1] + f[1] + … + chunks[n]`.
    pub chunks: Vec<String>,
    pub fields: Vec<DumpField>,
}

pub struct DumpField {
    /// How the field is reached in the target, already escaped.
    pub name: String,
    pub ty: Ty,
}

/// Work out what every declared type's dump prints.
pub fn plan(types: &Types, root: &Ty, b: &impl Naming) -> Result<Plan> {
    let mut out = Vec::new();

    for decl in &types.schema.decls {
        let shape = types.shape(&decl.name);
        let mut variants = Vec::new();

        for v in &decl.variants {
            let name = b.ident(&v.name, "variant", v.span)?;
            let mut fields = Vec::new();
            let mut chunks = Vec::new();

            // An enumeration's value carries nothing, so it prints as the bare variant:
            // `op=Add`, not `op=(Add)`. The parentheses mean "there is something inside".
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
                // The *grammar's* field name is the label, not the target's: Rust would
                // print `r#type` where Python prints `type`, and a dump that differs by
                // target is precisely what this module exists to prevent.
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

/// The dump function for the type a value of type `ty` belongs to, if it has one.
pub fn fn_for<'p>(plan: &'p Plan, ty: &Ty) -> Option<&'p DumpType> {
    match ty {
        Ty::Node(n) => plan.types.iter().find(|t| t.decl == *n),
        _ => None,
    }
}

/// Every runtime helper the declared AST actually needs, in a stable order.
///
/// A target that has to name its imports asks for this rather than importing all five:
/// an unused import is noise a reader has to discount.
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

/// What a list of optionals of … is ultimately a list of.
fn leaf(ty: &Ty) -> &Ty {
    match ty {
        Ty::List(t) | Ty::Opt(t) => leaf(t),
        other => other,
    }
}

/// The runtime helper that renders a scalar or a token.
///
/// Named identically in every runtime library, so that the generated code is the same
/// call in every target and the escaping is agreed once per target rather than once per
/// grammar.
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
