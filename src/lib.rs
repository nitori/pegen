//! `pegen` — a language-agnostic PEG parser generator.
//!
//! One grammar file in, a parser for any supported target language out. The parsing
//! method is the one from Guido van Rossum's PEG series: recursive descent with unlimited
//! backtracking, memoisation, and seed-and-grow left recursion. The notation follows
//! PEP 617 / CPython's `Grammar/python.gram`.
//!
//! See `PLAN.md` for the design.
//!
//! ```text
//! grammar file ──► meta::generated ──► meta::adapt ──► meta::cst ──► ir::desugar ──► ir::Ir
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

pub mod ast;
pub mod backend;
pub mod diag;
pub mod dialect;
pub mod ir;
pub mod meta;
pub mod regex;
pub mod runtime;

pub use diag::{Diagnostic, Result, Span};
pub use ir::Ir;

/// Parse a grammar file and lower it to the flat IR.
pub fn compile(source: &str) -> Result<Ir> {
    let cst = meta::parse(source)?;

    // Opt-in: with no `ast { … }` block there is nothing to check against, and the
    // actions stay opaque text.
    let schema = match cst.ast().is_empty() {
        true => None,
        false => {
            let schema = ast::Schema::build(&cst.ast())?;
            ast::check::check(&cst, &schema)?;
            Some(schema)
        }
    };

    let mut ir = ir::desugar::desugar(&cst)?;
    ir.schema = schema;
    ir::analysis::mark_left_recursion(&mut ir);
    Ok(ir)
}

pub fn generate_rust(source: &str, opts: &backend::rust::Options) -> Result<String> {
    let ir = compile(source)?;
    backend::rust::generate(&ir, opts)
}

pub fn generate_python(source: &str, opts: &backend::python::Options) -> Result<String> {
    let ir = compile(source)?;
    backend::python::generate(&ir, opts)
}
