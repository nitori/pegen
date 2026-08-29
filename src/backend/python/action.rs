//! How Python spells an action-DSL expression.
//!
//! Shorter than the Rust equivalent, and every difference is the language rather than
//! the design:
//!
//! * **No temporaries.** Rust binds each constructor argument first, so that an argument
//!   reading the arena does not share a borrow with the allocation it feeds. Python has
//!   no borrow checker and the nesting is fine as written.
//! * **No clones, and no coercion.** Rust moves a binding used once and clones one used
//!   twice, and wraps a bare `T` where `T?` is wanted; Python objects are shared by
//!   reference and `None` needs no wrapper, so both hooks keep their do-nothing default.
//! * **Concatenation is an operator.** `a ++ b` is `a + b`, and `a :: b` is `[a] + b`,
//!   where Rust needs a block to build the vector.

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

    fn cons(&self, head: &str, tail: &str) -> String {
        format!("[{head}] + {tail}")
    }

    /// The default must not be evaluated when the optional matched, and the optional
    /// must not be evaluated twice — hence the walrus rather than
    /// `a if a is not None else b`.
    fn default(&self, opt: &str, alt: &str) -> String {
        let n = self.fresh.get();
        self.fresh.set(n + 1);
        let tmp = format!("_d{n}");
        format!("({tmp} if ({tmp} := {opt}) is not None else {alt})")
    }

    fn flatten(&self, code: &str) -> String {
        format!("[_x for _xs in {code} for _x in _xs]")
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

/// `t.text` is the matched text; anything else is the token's value.
fn value_attr(field: &str) -> &'static str {
    match field {
        "text" => "text",
        _ => "value",
    }
}

/// Where the walrus targets `??` needs come from: a counter on the backend, so that two
/// `??` in one action do not share a name.
pub type Fresh = Cell<usize>;
