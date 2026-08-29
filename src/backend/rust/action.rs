//! How Rust spells an action-DSL expression.
//!
//! The walk itself is shared ([`crate::backend::action`]); everything here is spelling.
//! Two of the renderings are load-bearing rather than cosmetic, and both are the borrow
//! checker talking:
//!
//! * **Constructor arguments are bound to temporaries before the allocation.** An
//!   argument that reads the arena, or allocates in it, cannot be evaluated inside the
//!   call that borrows the arena mutably.
//! * **A binding named once is moved, named twice is cloned.** A handle is `Copy`, so it
//!   costs nothing either way; a `String` or a list is where it would.

use crate::ast::Ty;
use crate::backend::rust::Rust;
use crate::backend::schema::Shape;
use crate::backend::target::{Actions, Construct, DeclSpec, Naming};

impl Actions for Rust<'_> {
    fn var_use(&self, var: &str, uses: usize) -> String {
        match uses > 1 {
            true => format!("{var}.clone()"),
            false => var.to_string(),
        }
    }

    /// Wrap a value where an optional is expected. Everything else the checker already
    /// proved compatible, and rustc infers the rest.
    fn coerce(&self, code: String, from: &Ty, want: &Ty) -> String {
        match (from, want) {
            (Ty::Opt(_), _) | (Ty::Unknown, _) => code,
            (_, Ty::Opt(_)) => format!("Some({code})"),
            _ => code,
        }
    }

    fn token_field(&self, code: &str, field: &str) -> String {
        match field {
            "text" => format!("{code}.text.clone()"),
            _ => format!("{code}.value().to_string()"),
        }
    }

    fn node_field(&self, code: &str, _decl: &DeclSpec, field: &str) -> String {
        format!("self.ast[{code}].{field}.clone()")
    }

    fn project_node(&self, code: &str, _decl: &DeclSpec, field: &str) -> String {
        format!("{code}.iter().map(|_r| self.ast[*_r].{field}.clone()).collect::<Vec<_>>()")
    }

    fn project_token(&self, code: &str, field: &str) -> String {
        match field {
            "text" => format!("{code}.iter().map(|_t| _t.text.clone()).collect::<Vec<_>>()"),
            _ => format!("{code}.iter().map(|_t| _t.value().to_string()).collect::<Vec<_>>()"),
        }
    }

    fn list(&self, parts: &[String]) -> String {
        format!("vec![{}]", parts.join(", "))
    }

    fn concat(&self, left: &str, right: &str) -> String {
        format!("{{ let mut _v = {left}; _v.extend({right}); _v }}")
    }

    fn cons(&self, head: &str, tail: &str) -> String {
        format!("{{ let mut _v = vec![{head}]; _v.extend({tail}); _v }}")
    }

    /// `match` rather than `unwrap_or`, so the default is evaluated only when it is
    /// needed — it may allocate a node of its own.
    fn default(&self, opt: &str, alt: &str) -> String {
        format!("match {opt} {{ Some(_x) => _x, None => {alt} }}")
    }

    fn flatten(&self, code: &str) -> String {
        format!("{code}.into_iter().flatten().collect::<Vec<_>>()")
    }

    fn str_expr(&self, s: &str) -> String {
        format!("{}.to_string()", self.str_lit(s))
    }

    fn int_lit(&self, digits: &str) -> String {
        format!("{digits}i64")
    }

    fn float_lit(&self, digits: &str) -> String {
        format!("{digits}f64")
    }

    fn bool_lit(&self, b: bool) -> String {
        b.to_string()
    }

    fn construct(&self, c: &Construct) -> String {
        let (ty, var, span) = (c.name, c.variant, c.span);

        if c.shape == Shape::Value {
            return format!("{ty}::{var}");
        }

        // Bind the arguments first: an argument that reads the arena, or allocates in
        // it, must not be evaluated inside the allocating call.
        let mut lets = String::new();
        let mut names = Vec::new();
        for (i, (fname, code)) in c.fields.iter().enumerate() {
            lets.push_str(&format!("let _f{i} = {code}; "));
            names.push(format!("{fname}: _f{i}"));
        }

        let body = match c.shape {
            Shape::Product => {
                names.push(format!("span: {span}"));
                format!("{ty} {{ {} }}", names.join(", "))
            }
            _ if names.is_empty() => format!("{ty} {{ kind: {ty}Kind::{var}, span: {span} }}"),
            _ => format!(
                "{ty} {{ kind: {ty}Kind::{var} {{ {} }}, span: {span} }}",
                names.join(", ")
            ),
        };

        let alloc = format!("self.ast.alloc_{}({body})", c.arena);
        // A variant with no fields binds nothing, so the block would be an empty wrapper
        // and rustc would rightly complain about it.
        match c.fields.is_empty() {
            true => alloc,
            false => format!("{{ {lets}{alloc} }}"),
        }
    }
}
