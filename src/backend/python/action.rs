//! How Python spells an action-DSL expression.
//!
//! Shorter than the Rust equivalent because there is no borrow checker to appease: no
//! temporaries before an allocation, and `var_use` and `coerce` both keep their
//! do-nothing defaults.

use std::cell::Cell;

use crate::backend::python::Python;
use crate::backend::schema::Shape;
use crate::backend::target::{Actions, Construct, DeclSpec};

impl Actions for Python<'_> {
    fn begin_action(&self) {
        self.fresh.set(0);
    }

    fn token_field(&self, code: &str, field: &str) -> String {
        format!("{code}.{}", value_attr(field))
    }

    fn node_field(&self, code: &str, decl: &DeclSpec, field: &str) -> String {
        format!("self.ast.{}[{code}].{field}", decl.arena)
    }

    fn project_node(&self, code: &str, decl: &DeclSpec, field: &str) -> String {
        format!("[self.ast.{}[_r].{field} for _r in {code}]", decl.arena)
    }

    fn project_token(&self, code: &str, field: &str) -> String {
        format!("[_t.{} for _t in {code}]", value_attr(field))
    }

    fn list(&self, parts: &[String]) -> String {
        format!("[{}]", parts.join(", "))
    }

    fn concat(&self, left: &str, right: &str) -> String {
        format!("{left} + {right}")
    }

    fn str_concat(&self, left: &str, right: &str) -> String {
        format!("({left} + {right})")
    }

    fn cons(&self, head: &str, tail: &str) -> String {
        format!("[{head}] + {tail}")
    }

    /// A walrus rather than `a if a is not None else b`, which would evaluate `a` twice.
    fn default(&self, opt: &str, alt: &str) -> String {
        let n = self.fresh.get();
        self.fresh.set(n + 1);
        let tmp = format!("_d{n}");
        format!("({tmp} if ({tmp} := {opt}) is not None else {alt})")
    }

    fn flatten(&self, code: &str) -> String {
        format!("[_x for _xs in {code} for _x in _xs]")
    }

    fn raw(&self, span_var: &str) -> String {
        format!("self.s.raw({span_var})")
    }

    fn absent(&self) -> String {
        "None".to_string()
    }

    fn raise_error(&self, msg: &str, span_var: &str) -> String {
        format!("self.s.raise_({msg}, {span_var}.start)")
    }

    fn int_lit(&self, digits: &str) -> String {
        digits.to_string()
    }

    fn float_lit(&self, digits: &str) -> String {
        digits.to_string()
    }

    fn bool_lit(&self, b: bool) -> String {
        match b {
            true => "True".to_string(),
            false => "False".to_string(),
        }
    }

    fn construct(&self, c: &Construct) -> String {
        let (ty, var, span) = (c.name, c.variant, c.span);

        if c.shape == Shape::Value {
            return format!("{ty}.{var}");
        }

        let args: Vec<String> = c.fields.iter().map(|(n, code)| format!("{n}={code}")).collect();
        let node = match c.shape {
            Shape::Product => {
                let mut all = args;
                all.push(format!("span={span}"));
                format!("{ty}({})", all.join(", "))
            }
            _ => format!("{ty}({ty}.{var}({}), {span})", args.join(", ")),
        };
        format!("self.ast.alloc_{}({node})", c.arena)
    }
}

fn value_attr(field: &str) -> &'static str {
    match field {
        "text" => "text",
        _ => "value",
    }
}

/// Counts walrus targets, so two `??` in one action do not share a name.
pub type Fresh = Cell<usize>;
