//! `pegen` — a language-agnostic PEG parser generator.
//!
//! One grammar file in, a parser for any supported target language out. The parsing
//! method is the one from Guido van Rossum's PEG series: recursive descent with unlimited
//! backtracking, memoisation, and seed-and-grow left recursion. The notation follows
//! PEP 617 / CPython's `Grammar/python.gram`.
//!
//! See `PLAN.md` for the design and milestones.
//!
//! ```text
//! grammar file ──► meta::lexer ──► meta::parser ──► meta::cst ──► ir::desugar ──► ir::Ir
//!                                                       │                           │
//!                                                  ast::check                       │
//!                                             (only with an `ast` block)            │
//!                                                                                   │
//!                                                              backend::emit ◄───────┘
//!                                                                    │
//!                                              one walk, every decision made here
//!                                                                    │
//!                                              ┌─────────────────────┴──────────────┐
//!                                     backend::rust                        backend::python
//!                                    (surface syntax only)                (surface syntax only)
//!                                              │                                    │
//!                                      generated parser + runtime           generated parser + runtime
//! ```
//!
//! The line between the driver and a backend is the subject of `PLAN.md` §8, and
//! [`backend::target`] states it: the driver decides, a backend spells.

pub mod ast;
pub mod backend;
pub mod diag;
pub mod ir;
pub mod meta;
pub mod regex;
pub mod runtime;

pub use diag::{Diagnostic, Result, Span};
pub use ir::Ir;

/// Parse a grammar file and lower it to the flat IR.
pub fn compile(source: &str) -> Result<Ir> {
    let cst = meta::parse(source)?;

    // Both the action DSL and the checking of it are opt-in: a grammar with no
    // `ast { … }` block has nothing to check against, and its actions stay opaque text.
    let schema = match cst.ast.is_empty() {
        true => None,
        false => {
            let schema = ast::Schema::build(&cst.ast)?;
            ast::check::check(&cst, &schema)?;
            Some(schema)
        }
    };

    let mut ir = ir::desugar::desugar(&cst)?;
    ir.schema = schema;
    ir::analysis::mark_left_recursion(&mut ir);
    Ok(ir)
}

/// Compile a grammar file and generate a Rust parser for it.
pub fn generate_rust(source: &str, opts: &backend::rust::Options) -> Result<String> {
    let ir = compile(source)?;
    backend::rust::generate(&ir, opts)
}

/// Compile a grammar file and generate a Python parser for it.
pub fn generate_python(source: &str, opts: &backend::python::Options) -> Result<String> {
    let ir = compile(source)?;
    backend::python::generate(&ir, opts)
}
