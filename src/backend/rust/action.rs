//! How Rust spells an action-DSL expression. The walk is shared
//! ([`crate::backend::action`]); everything here is spelling.
//!
//! Two renderings are the borrow checker talking rather than taste: constructor
//! arguments go to temporaries first, since one that reads or extends the arena cannot
//! be evaluated inside the call that borrows it mutably; and a binding named twice is
//! cloned.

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

    /// Only the `T` into `T?` case: the checker proved the rest compatible and rustc
    /// infers it.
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

    fn str_concat(&self, left: &str, right: &str) -> String {
        format!("({left} + &{right})")
    }

    fn cons(&self, head: &str, tail: &str) -> String {
        format!("{{ let mut _v = vec![{head}]; _v.extend({tail}); _v }}")
    }

    /// `match` rather than `unwrap_or`, since the default may allocate a node of its own.
    fn default(&self, opt: &str, alt: &str) -> String {
        format!("match {opt} {{ Some(_x) => _x, None => {alt} }}")
    }

    fn flatten(&self, code: &str) -> String {
        format!("{code}.into_iter().flatten().collect::<Vec<_>>()")
    }

    fn raw(&self, span_var: &str) -> String {
        format!("self.s.raw({span_var}).to_string()")
    }

    fn absent(&self) -> String {
        "None".to_string()
    }

    /// No semicolon: the block's tail is the `return`, so its type is `!` and it coerces
    /// to whatever the alternative was going to produce.
    fn raise_error(&self, msg: &str, span_var: &str) -> String {
        format!("{{ return self.s.raise({msg}, {span_var}.start) }}")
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

        // An argument that reads or extends the arena must not be evaluated inside the
        // call that borrows it mutably.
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
        // With no fields the block would bind nothing, and rustc would complain.
        match c.fields.is_empty() {
            true => alloc,
            false => format!("{{ {lets}{alloc} }}"),
        }
    }
}
