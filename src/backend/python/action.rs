//! Compiling an action-DSL expression to Python.
//!
//! Shorter than the Rust equivalent, and every difference is the language rather than
//! the design:
//!
//! * **No temporaries.** Rust binds each constructor argument first, so that an argument
//!   reading the arena does not share a borrow with the allocation it feeds. Python has
//!   no borrow checker and the nesting is fine as written.
//! * **No clones.** Rust moves a binding used once and clones one used twice; Python
//!   objects are shared by reference, so a name is just a name.
//! * **Concatenation is an operator.** `a ++ b` is `a + b`, and `a :: b` is `[a] + b`,
//!   where Rust needs a block to build the vector.

use std::cell::Cell;
use std::collections::HashMap;

use crate::ast::Ty;
use crate::ast::check::expr_ty;
use crate::backend::python::py_str;
use crate::backend::python::types::{Types, ident};
use crate::backend::schema::Shape;
use crate::diag::Result;
use crate::meta::cst::{Arg, Expr, ExprKind};

pub struct Binding {
    pub var: String,
    pub ty: Ty,
}

pub struct Compiler<'a> {
    types: &'a Types<'a>,
    env: HashMap<String, Binding>,
    span_var: String,
    /// Names one `??` apart from another, since each needs its own walrus target.
    fresh: Cell<usize>,
}

impl<'a> Compiler<'a> {
    pub fn new(types: &'a Types<'a>, env: HashMap<String, Binding>, span_var: &str) -> Self {
        Compiler {
            types,
            env,
            span_var: span_var.to_string(),
            fresh: Cell::new(0),
        }
    }

    pub fn compile(&mut self, e: &Expr, want: &Ty) -> Result<String> {
        let (code, _) = self.expr(e, want)?;
        Ok(code)
    }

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
                let out = match &base_ty {
                    Ty::Token => {
                        format!("{code}.{}", if name == "text" { "text" } else { "value" })
                    }
                    Ty::Node(d) => {
                        let arena = self.types.arena(d, e.span)?;
                        let f = ident(name, "field", e.span)?;
                        format!("self.ast.{arena}[{code}].{f}")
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
                        let arena = self.types.arena(d, e.span)?;
                        let f = ident(field, "field", e.span)?;
                        format!("[self.ast.{arena}[_r].{f} for _r in {code}]")
                    }
                    Ty::Token => {
                        let f = if field == "text" { "text" } else { "value" };
                        format!("[_t.{f} for _t in {code}]")
                    }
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
                    .map(|i| Ok(self.expr(i, &elem)?.0))
                    .collect::<Result<Vec<_>>>()?;
                Ok((format!("[{}]", parts.join(", ")), self.ty_of(e)?))
            }

            ExprKind::Concat(l, r) => {
                let (lc, lt) = self.expr(l, want)?;
                let (rc, _) = self.expr(r, want)?;
                Ok((format!("{lc} + {rc}"), lt))
            }

            ExprKind::Cons(head, tail) => {
                let elem = match want {
                    Ty::List(t) => (**t).clone(),
                    _ => Ty::Unknown,
                };
                let (hc, _) = self.expr(head, &elem)?;
                let (tc, tt) = self.expr(tail, want)?;
                Ok((format!("[{hc}] + {tc}"), tt))
            }

            // The default must not be evaluated when the optional matched, and the
            // optional must not be evaluated twice — hence the walrus rather than
            // `a if a is not None else b`.
            ExprKind::Default(l, r) => {
                let n = self.fresh.get();
                self.fresh.set(n + 1);
                let tmp = format!("_d{n}");
                let (lc, _) = self.expr(l, &Ty::Opt(Box::new(want.clone())))?;
                let (rc, _) = self.expr(r, want)?;
                Ok((
                    format!("({tmp} if ({tmp} := {lc}) is not None else {rc})"),
                    self.ty_of(e)?,
                ))
            }

            ExprKind::Str(s) => Ok((py_str(s), Ty::Scalar("string"))),
            ExprKind::Number(n) if n.contains('.') => Ok((n.clone(), Ty::Scalar("float"))),
            ExprKind::Number(n) => Ok((n.clone(), Ty::Scalar("int"))),
            ExprKind::Bool(b) => Ok((
                (if *b { "True" } else { "False" }).to_string(),
                Ty::Scalar("bool"),
            )),
        }
    }

    fn var(&self, name: &str, e: &Expr) -> Result<(String, Ty)> {
        if let Some(b) = self.env.get(name) {
            return Ok((b.var.clone(), b.ty.clone()));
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
            let mut fields = Vec::new();
            for field in &variant.fields {
                let arg = args
                    .iter()
                    .find(|a| a.name.as_deref() == Some(field.name.as_str()))
                    .expect("checked: every field is given");
                let (code, _) = self.expr(&arg.value, &field.ty)?;
                fields.push((ident(&field.name, "field", field.span)?, code));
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
        Ok((format!("[_x for _xs in {code} for _x in _xs]"), inner))
    }

    /// Build one node: an enumeration value, or an arena allocation returning a handle.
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
            return Ok(format!("{ty}.{var}"));
        }

        let args: Vec<String> = fields.iter().map(|(n, c)| format!("{n}={c}")).collect();
        let arena = self.types.arena(decl, e.span)?;

        let node = match self.types.shape(decl) {
            Shape::Product => {
                let mut all = args;
                all.push(format!("span={span}"));
                format!("{ty}({})", all.join(", "))
            }
            _ => format!("{ty}({ty}.{var}({}), {span})", args.join(", ")),
        };
        Ok(format!("self.ast.alloc_{arena}({node})"))
    }
}

/// Emit the declared types: an enumeration, a class, or a class with nested variants.
pub fn declarations(types: &Types) -> Result<String> {
    let mut out = String::from(
        "

# ---- ast -------------------------------------------------------------------
#
# Declared by the grammar's `ast { … }` block. Nodes live in the `Ast` arena and are
# referred to by an integer handle, so a subtree is passed and memoised by index rather
# than copied (`PLAN.md` §5). Spans are attached automatically.
#
# Variant classes are nested inside their type, which keeps a variant called `Foo` from
# colliding with a declared type of the same name — Rust gets that from its enums.
",
    );

    let mut arena_fields = Vec::new();
    let mut allocs = String::new();

    for decl in &types.schema.decls {
        let name = types.name(&decl.name);
        let shape = types.shape(&decl.name);

        if shape == Shape::Value {
            let variants: String = decl
                .variants
                .iter()
                .map(|v| {
                    let n = ident(&v.name, "variant", v.span)?;
                    Ok(format!("    {n} = \"{n}\"\n"))
                })
                .collect::<Result<String>>()?;
            out.push_str(&format!("\n\nclass {name}(enum.Enum):\n{variants}"));
            continue;
        }

        let arena = types.arena(&decl.name, decl.span)?;
        match shape {
            Shape::Product => {
                let v = decl.as_product().expect("a product has its one variant");
                out.push_str(&class(name, &v.fields, true)?);
            }
            _ => {
                out.push_str(&format!(
                    "\n\nclass {name}:
    __slots__ = (\"kind\", \"span\")

    def __init__(self, kind, span):
                self.kind = kind
                self.span = span

    __repr__ = node_repr
"
                ));
                for v in &decl.variants {
                    let inner = class(&ident(&v.name, "variant", v.span)?, &v.fields, false)?;
                    // Nested one level in, so `Expr.BinOp` is how it is written.
                    for line in inner.lines() {
                        out.push_str(&format!("    {line}\n").replace("    \n", "\n"));
                    }
                }
            }
        }

        arena_fields.push(arena.clone());
        allocs.push_str(&format!(
            "
    def alloc_{arena}(self, node):
        self.{arena}.append(node)
        return len(self.{arena}) - 1
"
        ));
    }

    let init: String = arena_fields
        .iter()
        .map(|f| format!("        self.{f} = []\n"))
        .collect();
    let slots: String = arena_fields.iter().map(|f| format!("\"{f}\", ")).collect();

    out.push_str(&format!(
        "

class Ast:
    \"\"\"Every node the parse produced, owned in one place.

    A handle is only meaningful against the arena it came from.
    \"\"\"

    __slots__ = ({slots})

    def __init__(self):
{init}{allocs}"
    ));

    Ok(out)
}

/// One node class: its slots, its constructor, and a shared `__repr__`.
fn class(name: &str, fields: &[crate::ast::Field], with_span: bool) -> Result<String> {
    let mut names: Vec<String> = fields
        .iter()
        .map(|f| ident(&f.name, "field", f.span))
        .collect::<Result<Vec<_>>>()?;
    if with_span {
        names.push("span".to_string());
    }

    let slots = match names.as_slice() {
        [] => "()".to_string(),
        // A one-element tuple needs its trailing comma, or it is not a tuple.
        [one] => format!("(\"{one}\",)"),
        _ => format!(
            "({})",
            names
                .iter()
                .map(|n| format!("\"{n}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };

    // A variant with no fields needs no constructor: the default one already takes
    // nothing, and an empty `def` body would not even parse.
    let ctor = match names.as_slice() {
        [] => String::new(),
        _ => {
            let assigns: String = names
                .iter()
                .map(|n| format!("        self.{n} = {n}\n"))
                .collect();
            format!("\n    def __init__(self, {}):\n{assigns}", names.join(", "))
        }
    };

    Ok(format!(
        "

class {name}:
    __slots__ = {slots}
{ctor}
    __repr__ = node_repr
"
    ))
}

/// Reject names that cannot be Python identifiers, before anything is emitted.
pub fn check_names(types: &Types) -> Result<()> {
    let mut seen: HashMap<String, &str> = HashMap::new();
    for decl in &types.schema.decls {
        if types.shape(&decl.name) == Shape::Value {
            continue;
        }
        let arena = types.arena(&decl.name, decl.span)?;
        if let Some(other) = seen.insert(arena.clone(), &decl.name) {
            return Err(crate::diag::Diagnostic::new(
                decl.span,
                format!(
                    "`{}` and `{other}` would share the arena slot `{arena}`",
                    decl.name
                ),
            ));
        }
        for v in &decl.variants {
            ident(&v.name, "variant", v.span)?;
            for f in &v.fields {
                ident(&f.name, "field", f.span)?;
            }
        }
    }
    Ok(())
}
