//! Compiling an action-DSL expression, once, for every target.
//!
//! The expression has already been checked against the declared AST, so nothing here
//! reports a type error — it looks types up only to decide *what* is being built:
//! whether a name is a binding or a field-less variant, whether a field access goes
//! through the arena, which constructor argument fills which field.
//!
//! Every one of those questions has the same answer in every language, which is why this
//! walk is shared and only its renderings ([`Actions`]) are not. The two differences
//! that looked structural at milestone 6 turned out not to be, and both are handled by a
//! hook with a do-nothing default:
//!
//! * **Rust moves a binding named once and clones one named twice.** Hence the use
//!   counting below and [`Actions::var_use`]. Python shares by reference, so a name is
//!   just a name.
//! * **Rust wraps a bare `T` where `T?` is wanted.** Hence [`Actions::coerce`], which in
//!   a dynamically typed target is the identity.

use std::collections::HashMap;

use crate::ast::Ty;
use crate::ast::check::expr_ty;
use crate::backend::target::{Actions, Construct, DeclSpec};
use crate::backend::types::Types;
use crate::diag::Result;
use crate::meta::cst::{Arg, Expr, ExprKind};

/// What a binding name resolves to inside an action.
pub struct Binding {
    /// The variable the item was bound to.
    pub var: String,
    pub ty: Ty,
}

pub struct Compiler<'a, B: Actions> {
    b: &'a B,
    types: &'a Types<'a>,
    env: HashMap<String, Binding>,
    /// The expression holding the current alternative's span. Spans are attached
    /// automatically (`PLAN.md` §4), so this never appears in what the author wrote.
    span_var: String,
    /// How often each binding is named, so a value used once can be moved.
    uses: HashMap<String, usize>,
}

impl<'a, B: Actions> Compiler<'a, B> {
    pub fn new(
        b: &'a B,
        types: &'a Types<'a>,
        env: HashMap<String, Binding>,
        span_var: &str,
    ) -> Self {
        Compiler {
            b,
            types,
            env,
            span_var: span_var.to_string(),
            uses: HashMap::new(),
        }
    }

    /// Compile `e`, producing a value of type `want`.
    pub fn compile(&mut self, e: &Expr, want: &Ty) -> Result<String> {
        self.b.begin_action();
        self.uses.clear();
        count_uses(e, &mut self.uses);
        let (code, ty) = self.expr(e, want)?;
        Ok(self.b.coerce(code, &ty, want))
    }

    /// The bindings as types, for looking an expression's type up.
    fn tyenv(&self) -> HashMap<&str, Ty> {
        self.env
            .iter()
            .map(|(k, b)| (k.as_str(), b.ty.clone()))
            .collect()
    }

    fn ty_of(&self, e: &Expr) -> Result<Ty> {
        expr_ty(self.types.schema, e, &self.tyenv())
    }

    /// The declared type `decl`, packaged for a renderer.
    fn decl_spec<'d>(&self, decl: &'d str, span: crate::diag::Span) -> Result<OwnedDecl<'d>> {
        Ok(OwnedDecl {
            decl,
            name: self.types.name(decl).to_string(),
            arena: self.types.arena(decl, span, self.b)?,
            shape: self.types.shape(decl),
        })
    }

    fn expr(&self, e: &Expr, want: &Ty) -> Result<(String, Ty)> {
        match &e.kind {
            ExprKind::Var(n) => self.var(n, e),
            ExprKind::Apply { name, args } => self.apply(name, args, e),

            ExprKind::Field { base, name } => {
                let base_ty = self.ty_of(base)?;
                let (code, _) = self.expr(base, &Ty::Unknown)?;
                let out = match &base_ty {
                    Ty::Token => self.b.token_field(&code, name),
                    Ty::Node(d) => {
                        let owned = self.decl_spec(d, e.span)?;
                        let f = self.b.ident(name, "field", e.span)?;
                        self.b.node_field(&code, &owned.spec(), &f)
                    }
                    _ => unreachable!("checked: only a token or a product has fields"),
                };
                Ok((out, self.ty_of(e)?))
            }

            ExprKind::Project { base, field } => {
                let Ty::List(inner) = self.ty_of(base)? else {
                    unreachable!("checked: projection needs a list")
                };
                let (code, _) = self.expr(base, &Ty::Unknown)?;
                let out = match *inner {
                    Ty::Node(ref d) => {
                        let owned = self.decl_spec(d, e.span)?;
                        let f = self.b.ident(field, "field", e.span)?;
                        self.b.project_node(&code, &owned.spec(), &f)
                    }
                    Ty::Token => self.b.project_token(&code, field),
                    _ => unreachable!("checked: only a node or a token has fields"),
                };
                Ok((out, self.ty_of(e)?))
            }

            ExprKind::List(items) => {
                let elem = elem_of(want);
                let parts = items
                    .iter()
                    .map(|i| {
                        let (c, t) = self.expr(i, &elem)?;
                        Ok(self.b.coerce(c, &t, &elem))
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok((self.b.list(&parts), self.ty_of(e)?))
            }

            ExprKind::Concat(l, r) => {
                let (lc, lt) = self.expr(l, want)?;
                let (rc, _) = self.expr(r, want)?;
                Ok((self.b.concat(&lc, &rc), lt))
            }

            ExprKind::Cons(head, tail) => {
                let elem = elem_of(want);
                let (hc, ht) = self.expr(head, &elem)?;
                let hc = self.b.coerce(hc, &ht, &elem);
                let (tc, tt) = self.expr(tail, want)?;
                Ok((self.b.cons(&hc, &tc), tt))
            }

            // The left side is optional by construction, so this is the one place an
            // optional is unwrapped.
            ExprKind::Default(l, r) => {
                let (lc, _) = self.expr(l, &Ty::Opt(Box::new(want.clone())))?;
                let (rc, rt) = self.expr(r, want)?;
                let rc = self.b.coerce(rc, &rt, want);
                Ok((self.b.default(&lc, &rc), self.ty_of(e)?))
            }

            ExprKind::Str(s) => Ok((self.b.str_expr(s), Ty::Scalar("string"))),
            ExprKind::Number(n) if n.contains('.') => {
                Ok((self.b.float_lit(n), Ty::Scalar("float")))
            }
            ExprKind::Number(n) => Ok((self.b.int_lit(n), Ty::Scalar("int"))),
            ExprKind::Bool(b) => Ok((self.b.bool_lit(*b), Ty::Scalar("bool"))),
        }
    }

    /// A bare name: a binding, or a variant that takes no fields.
    fn var(&self, name: &str, e: &Expr) -> Result<(String, Ty)> {
        if let Some(b) = self.env.get(name) {
            let uses = self.uses.get(name).copied().unwrap_or(1);
            return Ok((self.b.var_use(&b.var, uses), b.ty.clone()));
        }
        let (decl, variant) = self
            .types
            .schema
            .variant(name)
            .expect("checked: a bare name is a binding or a field-less variant");
        Ok((
            self.construct(&decl.name, &variant.name, &[], e)?,
            Ty::Node(decl.name.clone()),
        ))
    }

    fn apply(&self, name: &str, args: &[Arg], e: &Expr) -> Result<(String, Ty)> {
        if let Some((decl, variant)) = self.types.schema.variant(name) {
            // Arguments arrive in whatever order the author wrote them; a constructor
            // wants them in declaration order.
            let mut fields: Vec<(String, String)> = Vec::new();
            for field in &variant.fields {
                let arg = args
                    .iter()
                    .find(|a| a.name.as_deref() == Some(field.name.as_str()))
                    .expect("checked: every field is given");
                let (code, ty) = self.expr(&arg.value, &field.ty)?;
                let f = self.b.ident(&field.name, "field", field.span)?;
                fields.push((f, self.b.coerce(code, &ty, &field.ty)));
            }
            let ty = Ty::Node(decl.name.clone());
            return Ok((self.construct(&decl.name, &variant.name, &fields, e)?, ty));
        }

        // `flatten` is the only builtin; the checker rejected anything else.
        let (code, ty) = self.expr(&args[0].value, &Ty::Unknown)?;
        let inner = match ty {
            Ty::List(t) => (*t).clone(),
            other => other,
        };
        Ok((self.b.flatten(&code), inner))
    }

    fn construct(
        &self,
        decl: &str,
        variant: &str,
        fields: &[(String, String)],
        e: &Expr,
    ) -> Result<String> {
        let owned = self.decl_spec(decl, e.span)?;
        let var = self.b.ident(variant, "variant", e.span)?;
        Ok(self.b.construct(&Construct {
            decl,
            name: &owned.name,
            variant: &var,
            shape: owned.shape,
            arena: &owned.arena,
            fields,
            span: &self.span_var,
        }))
    }
}

/// A [`DeclSpec`] that owns its strings, since the caller builds them on the fly.
struct OwnedDecl<'a> {
    decl: &'a str,
    name: String,
    arena: String,
    shape: crate::backend::schema::Shape,
}

impl OwnedDecl<'_> {
    fn spec(&self) -> DeclSpec<'_> {
        DeclSpec {
            decl: self.decl,
            name: &self.name,
            arena: &self.arena,
            shape: self.shape,
        }
    }
}

/// The element type of a list, where one is expected.
fn elem_of(want: &Ty) -> Ty {
    match want {
        Ty::List(t) => (**t).clone(),
        _ => Ty::Unknown,
    }
}

fn count_uses(e: &Expr, out: &mut HashMap<String, usize>) {
    match &e.kind {
        ExprKind::Var(n) => *out.entry(n.clone()).or_insert(0) += 1,
        ExprKind::Apply { args, .. } => {
            for a in args {
                count_uses(&a.value, out);
            }
        }
        ExprKind::Field { base, .. } | ExprKind::Project { base, .. } => count_uses(base, out),
        ExprKind::List(items) => {
            for i in items {
                count_uses(i, out);
            }
        }
        ExprKind::Concat(a, b) | ExprKind::Cons(a, b) | ExprKind::Default(a, b) => {
            count_uses(a, out);
            count_uses(b, out);
        }
        ExprKind::Str(_) | ExprKind::Number(_) | ExprKind::Bool(_) => {}
    }
}
