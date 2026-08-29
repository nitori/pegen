//! Compiling an action-DSL expression to Rust.
//!
//! The expression has already been checked against the declared AST, so nothing here
//! reports a type error — it looks types up only to decide how to spell things: whether
//! a value needs wrapping in `Some`, whether a name is a binding or a variant, and
//! whether a constructor allocates in the arena or is a plain enum value.
//!
//! Constructor arguments are bound to temporaries before the allocation, so a nested
//! constructor or a field read never has to share a borrow of the arena with the
//! allocation it feeds.

use std::collections::HashMap;

use crate::ast::Ty;
use crate::ast::check::expr_ty;
use crate::backend::rust::types::{Shape, Types, ident};
use crate::diag::{Diagnostic, Result};
use crate::meta::cst::{Expr, ExprKind};

pub struct Binding {
    pub var: String,
    pub ty: Ty,
}

pub struct Compiler<'a> {
    pub types: &'a Types<'a>,
    /// Binding name → the variable holding it and its type.
    pub env: HashMap<String, Binding>,
    /// The Rust expression for the current alternative's span.
    pub span_var: String,
    /// How often each binding is named, so a value used once can be moved.
    uses: HashMap<String, usize>,
}

impl<'a> Compiler<'a> {
    pub fn new(types: &'a Types<'a>, env: HashMap<String, Binding>, span_var: &str) -> Self {
        Compiler {
            types,
            env,
            span_var: span_var.to_string(),
            uses: HashMap::new(),
        }
    }

    /// Compile `e`, producing a value of type `want`.
    pub fn compile(&mut self, e: &Expr, want: &Ty) -> Result<String> {
        self.uses.clear();
        count_uses(e, &mut self.uses);
        let (code, ty) = self.expr(e, want)?;
        Ok(coerce(code, &ty, want))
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

    fn expr(&self, e: &Expr, want: &Ty) -> Result<(String, Ty)> {
        match &e.kind {
            ExprKind::Var(n) => self.var(n, e),
            ExprKind::Apply { name, args } => self.apply(name, args, e),

            ExprKind::Field { base, name } => {
                let base_ty = self.ty_of(base)?;
                let (code, _) = self.expr(base, &Ty::Unknown)?;
                let out = match (&base_ty, name.as_str()) {
                    (Ty::Token, "text") => format!("{code}.text.clone()"),
                    (Ty::Token, _) => format!("{code}.value().to_string()"),
                    (Ty::Node(d), _) => {
                        let f = self.field_name(d, name, e)?;
                        format!("self.ast[{code}].{f}.clone()")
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
                        let f = self.field_name(d, field, e)?;
                        format!(
                            "{code}.iter().map(|_r| self.ast[*_r].{f}.clone()).collect::<Vec<_>>()"
                        )
                    }
                    Ty::Token if field == "text" => {
                        format!("{code}.iter().map(|_t| _t.text.clone()).collect::<Vec<_>>()")
                    }
                    Ty::Token => format!(
                        "{code}.iter().map(|_t| _t.value().to_string()).collect::<Vec<_>>()"
                    ),
                    _ => unreachable!("checked: only a node or a token has fields"),
                };
                Ok((out, self.ty_of(e)?))
            }

            ExprKind::List(items) => {
                let elem = match want {
                    Ty::List(t) => (**t).clone(),
                    _ => Ty::Unknown,
                };
                let parts = items
                    .iter()
                    .map(|i| {
                        let (c, t) = self.expr(i, &elem)?;
                        Ok(coerce(c, &t, &elem))
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok((format!("vec![{}]", parts.join(", ")), self.ty_of(e)?))
            }

            ExprKind::Concat(l, r) => {
                let (lc, lt) = self.expr(l, want)?;
                let (rc, _) = self.expr(r, want)?;
                Ok((format!("{{ let mut _v = {lc}; _v.extend({rc}); _v }}"), lt))
            }

            ExprKind::Cons(head, tail) => {
                let elem = match want {
                    Ty::List(t) => (**t).clone(),
                    _ => Ty::Unknown,
                };
                let (hc, ht) = self.expr(head, &elem)?;
                let hc = coerce(hc, &ht, &elem);
                let (tc, tt) = self.expr(tail, want)?;
                Ok((
                    format!("{{ let mut _v = vec![{hc}]; _v.extend({tc}); _v }}"),
                    tt,
                ))
            }

            // The left side is optional by construction, so this is the one place an
            // `Option` is unwrapped — and the default is only evaluated when it is None.
            ExprKind::Default(l, r) => {
                let (lc, _) = self.expr(l, &Ty::Opt(Box::new(want.clone())))?;
                let (rc, rt) = self.expr(r, want)?;
                let rc = coerce(rc, &rt, want);
                Ok((
                    format!("match {lc} {{ Some(_x) => _x, None => {rc} }}"),
                    self.ty_of(e)?,
                ))
            }

            ExprKind::Str(s) => Ok((format!("{s:?}.to_string()"), Ty::Scalar("string"))),
            ExprKind::Number(n) if n.contains('.') => Ok((format!("{n}f64"), Ty::Scalar("float"))),
            ExprKind::Number(n) => Ok((format!("{n}i64"), Ty::Scalar("int"))),
            ExprKind::Bool(b) => Ok((b.to_string(), Ty::Scalar("bool"))),
        }
    }

    /// A bare name: a binding, or a variant that takes no fields.
    fn var(&self, name: &str, e: &Expr) -> Result<(String, Ty)> {
        if let Some(b) = self.env.get(name) {
            // Moved when it is named once, cloned when it is named again. A handle is
            // `Copy` so this costs nothing; a `String` or a list is where it matters.
            let code = match self.uses.get(name) {
                Some(n) if *n > 1 => format!("{}.clone()", b.var),
                _ => b.var.clone(),
            };
            return Ok((code, b.ty.clone()));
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

    fn apply(&self, name: &str, args: &[crate::meta::cst::Arg], e: &Expr) -> Result<(String, Ty)> {
        if let Some((decl, variant)) = self.types.schema.variant(name) {
            // Arguments arrive in whatever order the author wrote; the struct literal
            // needs them in declaration order.
            let mut parts: Vec<(String, String)> = Vec::new();
            for field in &variant.fields {
                let arg = args
                    .iter()
                    .find(|a| a.name.as_deref() == Some(field.name.as_str()))
                    .expect("checked: every field is given");
                let (code, ty) = self.expr(&arg.value, &field.ty)?;
                let f = ident(&field.name, "field", field.span)?;
                parts.push((f, coerce(code, &ty, &field.ty)));
            }
            let ty = Ty::Node(decl.name.clone());
            return Ok((self.construct(&decl.name, &variant.name, &parts, e)?, ty));
        }

        // `flatten` is the only builtin; the checker rejected anything else.
        let arg = &args[0];
        let (code, ty) = self.expr(&arg.value, &Ty::Unknown)?;
        let inner = match ty {
            Ty::List(t) => (*t).clone(),
            other => other,
        };
        Ok((
            format!("{code}.into_iter().flatten().collect::<Vec<_>>()"),
            inner,
        ))
    }

    /// Build one node: a plain enum value, or an arena allocation returning a handle.
    fn construct(
        &self,
        decl: &str,
        variant: &str,
        fields: &[(String, String)],
        e: &Expr,
    ) -> Result<String> {
        let ty = self.types.name(decl);
        let var = ident(variant, "variant", e.span)?;
        let span = &self.span_var;

        if self.types.shape(decl) == Shape::Value {
            return Ok(format!("{ty}::{var}"));
        }

        // Bind the arguments first: an argument that reads the arena, or allocates in
        // it, must not be evaluated inside the allocating call.
        let mut lets = String::new();
        let mut names = Vec::new();
        for (i, (fname, code)) in fields.iter().enumerate() {
            lets.push_str(&format!("let _f{i} = {code}; "));
            names.push(format!("{fname}: _f{i}"));
        }

        let arena = self.arena_field(decl, e)?;
        let body = match self.types.shape(decl) {
            Shape::Product => {
                names.push(format!("span: {span}"));
                format!("{ty} {{ {} }}", names.join(", "))
            }
            _ if names.is_empty() => {
                format!("{ty} {{ kind: {ty}Kind::{var}, span: {span} }}")
            }
            _ => format!(
                "{ty} {{ kind: {ty}Kind::{var} {{ {} }}, span: {span} }}",
                names.join(", ")
            ),
        };

        let alloc = format!("self.ast.alloc_{arena}({body})");
        // A variant with no fields binds nothing, so the block would be an empty wrapper
        // and rustc would rightly complain about it.
        Ok(match fields.is_empty() {
            true => alloc,
            false => format!("{{ {lets}{alloc} }}"),
        })
    }

    /// The arena's field for a declared type: the declared name, lower-cased.
    fn arena_field(&self, decl: &str, e: &Expr) -> Result<String> {
        ident(&decl.to_lowercase(), "type", e.span)
    }

    fn field_name(&self, decl: &str, field: &str, e: &Expr) -> Result<String> {
        let _ = decl;
        ident(field, "field", e.span)
    }
}

/// Wrap a value where an optional is expected. Everything else the checker already
/// proved compatible, and Rust infers the rest.
pub fn coerce(code: String, from: &Ty, want: &Ty) -> String {
    match (from, want) {
        (Ty::Opt(_), _) | (Ty::Unknown, _) => code,
        (_, Ty::Opt(_)) => format!("Some({code})"),
        _ => code,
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

/// Emit the declared types: one handle, one node type and one arena slot each.
pub fn declarations(types: &Types) -> Result<String> {
    let mut out = String::from(
        "
// ---- ast -------------------------------------------------------------------
//
// Declared by the grammar's `ast { … }` block. Nodes live in the `Ast` arena and are
// referred to by a `Copy` handle, so a subtree is passed and memoised by index rather
// than deep-cloned (`PLAN.md` §5). Spans are attached automatically.
",
    );

    let mut arena_fields = Vec::new();
    let mut allocs = String::new();

    for decl in &types.schema.decls {
        let name = types.name(&decl.name);
        let shape = types.shape(&decl.name);
        let span = decl.span;

        if shape == Shape::Value {
            let variants = decl
                .variants
                .iter()
                .map(|v| ident(&v.name, "variant", v.span))
                .collect::<Result<Vec<_>>>()?
                .join(", ");
            out.push_str(&format!(
                "
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum {name} {{ {variants} }}
"
            ));
            continue;
        }

        let field = ident(&decl.name.to_lowercase(), "type", span)?;
        let handle = types.handle(&decl.name);
        out.push_str(&format!(
            "
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct {handle}(pub u32);
"
        ));

        match shape {
            Shape::Product => {
                let v = decl.as_product().expect("a product has its one variant");
                let mut fields = String::new();
                for f in &v.fields {
                    let fname = ident(&f.name, "field", f.span)?;
                    let fty = types.rust(&f.ty);
                    fields.push_str(&format!("    pub {fname}: {fty},\n"));
                }
                out.push_str(&format!(
                    "
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct {name} {{
{fields}    pub span: rt::Span,
}}
"
                ));
            }
            _ => {
                let mut variants = String::new();
                for v in &decl.variants {
                    let vname = ident(&v.name, "variant", v.span)?;
                    if v.fields.is_empty() {
                        variants.push_str(&format!("    {vname},\n"));
                        continue;
                    }
                    let fields = v
                        .fields
                        .iter()
                        .map(|f| {
                            Ok(format!(
                                "{}: {}",
                                ident(&f.name, "field", f.span)?,
                                types.rust(&f.ty)
                            ))
                        })
                        .collect::<Result<Vec<_>>>()?
                        .join(", ");
                    variants.push_str(&format!("    {vname} {{ {fields} }},\n"));
                }
                out.push_str(&format!(
                    "
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct {name} {{
    pub kind: {name}Kind,
    pub span: rt::Span,
}}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub enum {name}Kind {{
{variants}}}
"
                ));
            }
        }

        arena_fields.push(format!("    pub {field}: Vec<{name}>,"));
        allocs.push_str(&format!(
            "
    pub fn alloc_{field}(&mut self, node: {name}) -> {handle} {{
        self.{field}.push(node);
        {handle}((self.{field}.len() - 1) as u32)
    }}
"
        ));
        out.push_str(&format!(
            "
impl std::ops::Index<{handle}> for Ast {{
    type Output = {name};
    fn index(&self, r: {handle}) -> &{name} {{
        &self.{field}[r.0 as usize]
    }}
}}
"
        ));
    }

    out.push_str(&format!(
        "
/// Every node the parse produced, owned in one place. A handle is only meaningful
/// against the arena it came from.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct Ast {{
{}
}}

#[allow(dead_code)]
impl Ast {{{allocs}}}
",
        arena_fields.join("\n")
    ));

    Ok(out)
}

/// Guard against two declared types wanting the same arena field.
pub fn check_arena_fields(types: &Types) -> Result<()> {
    let mut seen: HashMap<String, &str> = HashMap::new();
    for decl in &types.schema.decls {
        if types.shape(&decl.name) == Shape::Value {
            continue;
        }
        let field = decl.name.to_lowercase();
        if let Some(other) = seen.insert(field.clone(), &decl.name) {
            return Err(Diagnostic::new(
                decl.span,
                format!(
                    "`{}` and `{other}` would share the arena slot `{field}`",
                    decl.name
                ),
            ));
        }
    }
    Ok(())
}
