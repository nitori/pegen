//! How Rust spells names and types, and how it declares the AST.
//!
//! Grammar names are ASDL-flavoured (`expr`, `unaryop`), Rust wants `Expr` and
//! `Unaryop`, and either could collide with a keyword.

use std::fmt::Write as _;

use crate::ast::Ty;
use crate::backend::dump::{self, Plan};
use crate::backend::rust::Rust;
use crate::backend::schema::Shape;
use crate::backend::target::{DeclSpec, Declarations, Naming, VariantSpec};
use crate::backend::types::Types;
use crate::diag::{Diagnostic, Result, Span};

impl Naming for Rust<'_> {
    fn lang(&self) -> &'static str {
        "Rust"
    }

    fn ident(&self, name: &str, what: &str, span: Span) -> Result<String> {
        ident(name, what, span)
    }

    fn str_lit(&self, s: &str) -> String {
        quote(s)
    }
}

impl Declarations for Rust<'_> {
    fn ty_text(&self, ty: &Ty, types: &Types) -> String {
        match ty {
            Ty::Node(n) => match types.shape(n) {
                // The value is the whole node, so there is no handle to hold.
                Shape::Value => types.name(n).to_string(),
                _ => handle(types.name(n)),
            },
            Ty::Scalar("string") => "String".into(),
            Ty::Scalar("int") => "i64".into(),
            Ty::Scalar("float") => "f64".into(),
            Ty::Scalar(_) => "bool".into(),
            Ty::Token => "rt::Token".into(),
            Ty::List(t) => format!("Vec<{}>", self.ty_text(t, types)),
            Ty::Opt(t) => format!("Option<{}>", self.ty_text(t, types)),
            // Unreachable: `RuleTypes` refuses an unannotated rule, lookahead never binds.
            Ty::Unknown | Ty::Unit => "()".into(),
        }
    }

    fn decls_header(&self) -> String {
        String::from(
            "
// ---- ast -------------------------------------------------------------------
//
// Declared by the grammar's `ast { … }` block. Nodes live in the `Ast` arena and are
// referred to by a `Copy` handle, so a subtree is passed and memoised by index rather
// than deep-cloned (`PLAN.md` §5). Spans are attached automatically.
",
        )
    }

    fn enum_decl(&self, name: &str, variants: &[String]) -> String {
        format!(
            "
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum {name} {{ {} }}
",
            variants.join(", ")
        )
    }

    fn node_decl(&self, d: &DeclSpec, variants: &[VariantSpec]) -> String {
        let (name, field, handle) = (d.name, d.arena, handle(d.name));

        let mut out = format!(
            "
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct {handle}(pub u32);
"
        );

        match d.shape {
            // Fields always present, so they sit on the struct with no discriminant.
            Shape::Product => {
                let mut fields = String::new();
                for f in &variants[0].fields {
                    let _ = writeln!(fields, "    pub {}: {},", f.name, f.ty_text);
                }
                let _ = write!(
                    out,
                    "
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct {name} {{
{fields}    pub span: rt::Span,
}}
"
                );
            }
            _ => {
                let mut kinds = String::new();
                for v in variants {
                    if v.fields.is_empty() {
                        let _ = writeln!(kinds, "    {},", v.name);
                        continue;
                    }
                    let fields = v
                        .fields
                        .iter()
                        .map(|f| format!("{}: {}", f.name, f.ty_text))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let _ = writeln!(kinds, "    {} {{ {fields} }},", v.name);
                }
                let _ = write!(
                    out,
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
{kinds}}}
"
                );
            }
        }

        let _ = write!(
            out,
            "
impl std::ops::Index<{handle}> for Ast {{
    type Output = {name};
    fn index(&self, r: {handle}) -> &{name} {{
        &self.{field}[r.0 as usize]
    }}
}}
"
        );
        out
    }

    fn arena_decl(&self, slots: &[DeclSpec]) -> String {
        let fields = slots
            .iter()
            .map(|d| format!("    pub {}: Vec<{}>,", d.arena, d.name))
            .collect::<Vec<_>>()
            .join("\n");

        let allocs: String = slots
            .iter()
            .map(|d| {
                let (field, name, handle) = (d.arena, d.name, handle(d.name));
                format!(
                    "
    pub fn alloc_{field}(&mut self, node: {name}) -> {handle} {{
        self.{field}.push(node);
        {handle}((self.{field}.len() - 1) as u32)
    }}
"
                )
            })
            .collect();

        format!(
            "
/// Every node the parse produced, owned in one place. A handle is only meaningful
/// against the arena it came from.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct Ast {{
{fields}
}}

#[allow(dead_code)]
impl Ast {{{allocs}}}
"
        )
    }

    fn parsed_decl(&self, root_ty: &str) -> String {
        format!(
            "
/// A successful parse: every node, and a handle to the one the start rule produced.
/// The handle is only meaningful against this `ast`.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Parsed {{
    pub ast: Ast,
    pub root: {root_ty},
}}
"
        )
    }

    fn dump_decl(&self, plan: &Plan) -> String {
        let mut enums = String::new();
        let mut methods = String::new();

        for t in &plan.types {
            let (f, name) = (t.fn_name(), t.name.as_str());

            // The value is the whole node, so this is a free function rather than a
            // method that reads the arena.
            if t.shape == Shape::Value {
                let arms: String = t
                    .variants
                    .iter()
                    .map(|v| format!("        {name}::{} => \"{}\",\n", v.name, v.chunks[0]))
                    .collect();
                let _ = write!(
                    enums,
                    "
#[allow(dead_code, clippy::all)]
fn {f}(v: {name}) -> String {{
    match v {{
{arms}    }}
    .to_string()
}}
"
                );
                continue;
            }

            let handle = handle(name);
            let body = match t.shape {
                // Fields sit on the node itself, so there is nothing to match on.
                Shape::Product => {
                    let v = &t.variants[0];
                    let reads: Vec<String> =
                        v.fields.iter().map(|f| format!("&_n.{}", f.name)).collect();
                    format!("{}\n", value(plan, v, &reads, "        ", "self"))
                }
                _ => {
                    let arms: String = t
                        .variants
                        .iter()
                        .map(|v| {
                            // A `match` on `&kind` binds references, which is the shape
                            // `value` renders against.
                            let reads: Vec<String> =
                                v.fields.iter().map(|f| f.name.clone()).collect();
                            let head = format!("            {name}Kind::{}", v.name);
                            if v.fields.is_empty() {
                                return format!(
                                    "{head} => {},\n",
                                    value(plan, v, &reads, "", "self")
                                );
                            }
                            format!(
                                "{head} {{ {} }} => {{\n{}\n            }}\n",
                                reads.join(", "),
                                value(plan, v, &reads, "                ", "self"),
                            )
                        })
                        .collect();
                    format!("        match &_n.kind {{\n{arms}        }}\n")
                }
            };

            let _ = write!(
                methods,
                "
    pub fn {f}(&self, r: {handle}) -> String {{
        let _n = &self[r];
{body}    }}
"
            );
        }

        // So the harness can call `parse(src).dump()` with no per-grammar knowledge.
        let root = dump_value(plan, "&self.root", &plan.root, "_a");

        format!(
            "
// ---- dump ------------------------------------------------------------------
//
// One canonical rendering of the tree, byte for byte the same as the one a parser
// generated for any other target produces — which is what lets the differential harness
// diff two backends' ASTs rather than only their generic trees. The format is fixed by
// the generator, not by this file; see `src/backend/dump.rs`.
{enums}
#[allow(dead_code, clippy::all)]
impl Ast {{{methods}}}

#[allow(dead_code, clippy::all)]
impl Parsed {{
    /// The whole tree as canonical text.
    pub fn dump(&self) -> String {{
        let _a = &self.ast;
        {root}
    }}

    /// The same text as `dump`, re-indented for reading.
    pub fn dump_pretty(&self, indent: usize) -> String {{
        rt::pretty(&self.dump(), indent)
    }}
}}
"
        )
    }
}

/// Every `reads` entry must evaluate to a reference; that is what makes the list and
/// optional cases uniform, since `.iter()` and a `match` on `&Option<T>` both hand one back.
fn value(
    plan: &Plan,
    v: &dump::DumpVariant,
    reads: &[String],
    pad: &str,
    arena: &str,
) -> String {
    if v.fields.is_empty() {
        return format!("{pad}{}.to_string()", quote(&v.chunks[0]));
    }
    let mut out = format!("{pad}let mut _s = String::from({});\n", quote(&v.chunks[0]));
    for (i, f) in v.fields.iter().enumerate() {
        let _ = writeln!(
            out,
            "{pad}_s.push_str(&{});",
            dump_value(plan, &reads[i], &f.ty, arena)
        );
        let _ = writeln!(out, "{pad}_s.push_str({});", quote(&v.chunks[i + 1]));
    }
    let _ = write!(out, "{pad}_s");
    out
}

/// `arena` is whatever holds the `Ast`: `self` inside its own methods, and the field
/// inside `Parsed::dump`, the one caller that is not the arena itself.
fn dump_value(plan: &Plan, code: &str, ty: &Ty, arena: &str) -> String {
    if let Some(t) = dump::fn_for(plan, ty) {
        return match t.shape {
            Shape::Value => format!("{}({})", t.fn_name(), deref(code)),
            _ => format!("{arena}.{}({})", t.fn_name(), deref(code)),
        };
    }
    if let Some(helper) = dump::scalar_helper(ty) {
        // `&str` and `&Token` pass as they are; the `Copy` scalars want the value.
        return match ty {
            Ty::Scalar("string") | Ty::Token => format!("rt::{helper}({code})"),
            _ => format!("rt::{helper}({})", deref(code)),
        };
    }
    match ty {
        // `place`, because a leading `&` would bind to the whole method chain rather
        // than the list — formatting the same and meaning something else.
        Ty::List(inner) => format!(
            "format!(\"[{{}}]\", {}.iter().map(|_x| {}).collect::<Vec<_>>().join(\" \"))",
            place(code),
            dump_value(plan, "_x", inner, arena)
        ),
        Ty::Opt(inner) => format!(
            "match {code} {{ Some(_x) => {}, None => {}.to_string() }}",
            dump_value(plan, "_x", inner, arena),
            quote(dump::NONE)
        ),
        // Unreachable: `Unknown` and `Unit` are not writable as field types.
        _ => format!("{}.to_string()", quote("?")),
    }
}

/// Avoids writing `*&x` when the reference was just taken.
fn deref(code: &str) -> String {
    match code.strip_prefix('&') {
        Some(rest) => rest.to_string(),
        None => format!("*{code}"),
    }
}

/// `(&x).iter()` and `x.iter()` mean the same thing; `&x.iter()…` does not, because the
/// `&` reaches past the whole chain.
fn place(code: &str) -> &str {
    code.strip_prefix('&').unwrap_or(code)
}

/// e.g. `Expr` → `ExprRef`.
pub fn handle(name: &str) -> String {
    format!("{name}Ref")
}

pub fn quote(s: &str) -> String {
    format!("{s:?}")
}

/// Keywords a raw identifier cannot rescue.
const UNUSABLE: &[&str] = &["crate", "self", "Self", "super"];

/// Every Rust keyword, so a field called `type` or `match` becomes `r#type`.
const KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate",
    "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "if", "gen", "impl",
    "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref",
    "return", "self", "static", "struct", "super", "trait", "true", "try", "type", "typeof",
    "unsafe", "unsized", "use", "virtual", "where", "while", "yield", "Self",
];

/// `Python.asdl` carries the comment *"use 'orelse' because else is a keyword in target
/// languages"*: the problem is real, and ignoring it emits code that does not compile.
pub fn ident(name: &str, what: &str, span: Span) -> Result<String> {
    if UNUSABLE.contains(&name) {
        return Err(Diagnostic::new(
            span,
            format!("{what} `{name}` cannot be spelled as a Rust identifier"),
        )
        .note("rename it in the grammar; not even a raw identifier can carry this one"));
    }
    if KEYWORDS.contains(&name) {
        return Ok(format!("r#{name}"));
    }
    Ok(name.to_string())
}
