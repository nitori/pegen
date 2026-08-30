//! How Python spells names, and how it declares the AST.
//!
//! Smaller than the Rust counterpart because there is no return type to render and no
//! handle type to name — only naming, and one hard limit Rust does not have, since
//! Python has no equivalent of a raw identifier.

use std::fmt::Write as _;

use crate::ast::Ty;
use crate::backend::dump::{self, Plan};
use crate::backend::python::Python;
use crate::backend::python::py_str;
use crate::backend::schema::Shape;
use crate::backend::target::{DeclSpec, Declarations, FieldSpec, Naming, VariantSpec};
use crate::diag::{Diagnostic, Result, Span};

impl Naming for Python<'_> {
    fn lang(&self) -> &'static str {
        "Python"
    }

    fn ident(&self, name: &str, what: &str, span: Span) -> Result<String> {
        ident(name, what, span)
    }

    fn str_lit(&self, s: &str) -> String {
        py_str(s)
    }
}

impl Declarations for Python<'_> {
    // `ty_text` keeps its default: nothing in generated Python names a type.

    fn decls_header(&self) -> String {
        String::from(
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
        )
    }

    fn enum_decl(&self, name: &str, variants: &[String]) -> String {
        let body: String = variants.iter().map(|n| format!("    {n} = \"{n}\"\n")).collect();
        format!("\n\nclass {name}(enum.Enum):\n{body}")
    }

    fn node_decl(&self, d: &DeclSpec, variants: &[VariantSpec]) -> String {
        match d.shape {
            // Fields always present, so they are slots on the class with no discriminant.
            Shape::Product => class(d.name, &variants[0].fields, true),
            _ => {
                let mut out = format!(
                    "\n\nclass {}:
    __slots__ = (\"kind\", \"span\")

    def __init__(self, kind, span):
                self.kind = kind
                self.span = span

    __repr__ = node_repr
",
                    d.name
                );
                for v in variants {
                    // Nested one level in, so `Expr.BinOp` is how it is written.
                    for line in class(&v.name, &v.fields, false).lines() {
                        out.push_str(&format!("    {line}\n").replace("    \n", "\n"));
                    }
                }
                out
            }
        }
    }

    fn arena_decl(&self, slots: &[DeclSpec]) -> String {
        let names: String = slots.iter().map(|d| format!("\"{}\", ", d.arena)).collect();
        let init: String = slots
            .iter()
            .map(|d| format!("        self.{} = []\n", d.arena))
            .collect();
        let allocs: String = slots
            .iter()
            .map(|d| {
                let a = d.arena;
                format!(
                    "
    def alloc_{a}(self, node):
        self.{a}.append(node)
        return len(self.{a}) - 1
"
                )
            })
            .collect();

        format!(
            "

class Ast:
    \"\"\"Every node the parse produced, owned in one place.

    A handle is only meaningful against the arena it came from.
    \"\"\"

    __slots__ = ({names})

    def __init__(self):
{init}{allocs}"
        )
    }

    fn parsed_decl(&self, _root_ty: &str) -> String {
        String::from(
            "

class Parsed:
    \"\"\"A successful parse: every node, and a handle to the one the start rule produced.

    The handle is only meaningful against this `ast`.
    \"\"\"

    __slots__ = (\"ast\", \"root\")

    def __init__(self, ast, root):
        self.ast = ast
        self.root = root
",
        )
    }

    fn dump_decl(&self, plan: &Plan) -> String {
        let mut enums = String::new();
        let mut methods = String::new();

        for t in &plan.types {
            let f = t.fn_name();

            // Spelled out rather than reaching for the member's own name, so the text
            // comes from the plan here exactly as it does in every other target.
            if t.shape == Shape::Value {
                let arms: String = t
                    .variants
                    .iter()
                    .map(|v| {
                        format!(
                            "    if v is {}.{}:\n        return {}\n",
                            t.name,
                            v.name,
                            py_str(&v.chunks[0])
                        )
                    })
                    .collect();
                let _ = write!(
                    enums,
                    "

def {f}(v):
{arms}    raise AssertionError(v)
"
                );
                continue;
            }

            let body = match t.shape {
                // Fields sit on the node itself, so there is nothing to dispatch on.
                Shape::Product => {
                    let v = &t.variants[0];
                    let reads: Vec<String> =
                        v.fields.iter().map(|f| format!("_n.{}", f.name)).collect();
                    format!("    return {}\n", value(plan, v, &reads, "self"))
                }
                _ => {
                    let mut arms = String::new();
                    for v in &t.variants {
                        let reads: Vec<String> = v
                            .fields
                            .iter()
                            .map(|f| format!("_n.kind.{}", f.name))
                            .collect();
                        let _ = write!(
                            arms,
                            "    if isinstance(_n.kind, {}.{}):\n        return {}\n",
                            t.name,
                            v.name,
                            value(plan, v, &reads, "self")
                        );
                    }
                    // Every variant is covered, so falling through means the node came
                    // from something other than this parser.
                    format!("{arms}    raise AssertionError(_n.kind)\n")
                }
            };

            // Attached afterwards because `arena_decl` already closed the class, and
            // Python cannot reopen one.
            let _ = write!(
                methods,
                "

def _{f}(self, r):
    _n = self.{}[r]
{body}


Ast.{f} = _{f}
",
                t.slot
            );
        }

        // So the harness can call `parse(src).dump()` with no per-grammar knowledge.
        let root = dump_value(plan, "self.root", &plan.root, "self.ast");

        format!(
            "

# ---- dump ------------------------------------------------------------------
#
# One canonical rendering of the tree, byte for byte the same as the one a parser
# generated for any other target produces — which is what lets the differential harness
# diff two backends' ASTs rather than only their generic trees. The format is fixed by
# the generator, not by this file; see `src/backend/dump.rs`.
{enums}{methods}

def _parsed_dump(self):
    \"\"\"The whole tree as canonical text.\"\"\"
    return {root}


def _parsed_dump_pretty(self, indent=4):
    \"\"\"The same text as `dump`, re-indented for reading.\"\"\"
    return pretty(self.dump(), indent)


Parsed.dump = _parsed_dump
Parsed.dump_pretty = _parsed_dump_pretty
"
        )
    }
}

fn value(plan: &Plan, v: &dump::DumpVariant, reads: &[String], arena: &str) -> String {
    let mut parts = vec![py_str(&v.chunks[0])];
    for (i, f) in v.fields.iter().enumerate() {
        parts.push(dump_value(plan, &reads[i], &f.ty, arena));
        parts.push(py_str(&v.chunks[i + 1]));
    }
    parts.join(" + ")
}

/// `arena` is whatever holds the `Ast`: `self` inside its own methods, and the attribute
/// inside `Parsed.dump`, the one caller that is not the arena itself.
fn dump_value(plan: &Plan, code: &str, ty: &Ty, arena: &str) -> String {
    if let Some(t) = dump::fn_for(plan, ty) {
        return match t.shape {
            Shape::Value => format!("{}({code})", t.fn_name()),
            _ => format!("{arena}.{}({code})", t.fn_name()),
        };
    }
    if let Some(helper) = dump::scalar_helper(ty) {
        return format!("{helper}({code})");
    }
    match ty {
        Ty::List(inner) => format!(
            "\"[\" + \" \".join([{} for _x in {code}]) + \"]\"",
            dump_value(plan, "_x", inner, arena)
        ),
        // `code` is a plain attribute read, so evaluating it twice costs nothing and
        // saves a walrus.
        Ty::Opt(inner) => format!(
            "({} if {code} is not None else {})",
            dump_value(plan, code, inner, arena),
            py_str(dump::NONE)
        ),
        // Unreachable: `Unknown` and `Unit` are not writable as field types.
        _ => py_str("?"),
    }
}

fn class(name: &str, fields: &[FieldSpec], with_span: bool) -> String {
    let mut names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
    if with_span {
        names.push("span");
    }

    let slots = match names.as_slice() {
        [] => "()".to_string(),
        // A one-element tuple needs its trailing comma, or it is not a tuple.
        [one] => format!("(\"{one}\",)"),
        _ => format!(
            "({})",
            names.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(", ")
        ),
    };

    // With no fields the default constructor already suffices, and an empty `def` body
    // would not parse.
    let ctor = match names.as_slice() {
        [] => String::new(),
        _ => {
            let assigns: String = names.iter().map(|n| format!("        self.{n} = {n}\n")).collect();
            format!("\n    def __init__(self, {}):\n{assigns}", names.join(", "))
        }
    };

    format!(
        "

class {name}:
    __slots__ = {slots}
{ctor}
    __repr__ = node_repr
"
    )
}

/// Note what is *not* here: `match`, `case` and `type` are soft keywords, legal as
/// identifiers, so a field called `type` needs `r#type` in Rust and nothing at all here.
const KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

pub fn ident(name: &str, what: &str, span: Span) -> Result<String> {
    if KEYWORDS.contains(&name) {
        return Err(Diagnostic::new(
            span,
            format!("{what} `{name}` is a Python keyword and cannot be an identifier"),
        )
        .note("Python has no raw identifiers, so this one has to be renamed in the grammar"));
    }
    Ok(name.to_string())
}
