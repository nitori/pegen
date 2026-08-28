//! `pegen` — a language-agnostic PEG parser generator.
//!
//! One grammar file in, a parser for any supported target language out. The parsing
//! method is the one from Guido van Rossum's PEG series: recursive descent with unlimited
//! backtracking, memoisation, and seed-and-grow left recursion. The notation follows
//! PEP 617 / CPython's `Grammar/python.gram`.
//!
//! See `PLAN.md` for the design and milestones. This crate currently implements
//! milestones 1 and 2: the grammar-file front end, the flat IR, and a Rust backend.
//!
//! ```text
//! grammar file ──► meta::lexer ──► meta::parser ──► meta::cst ──► ir::desugar ──► ir::Ir
//!                                                                                   │
//!                                                              backend::rust ◄───────┘
//!                                                                    │
//!                                                       generated parser + runtime
//! ```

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
    let mut ir = ir::desugar::desugar(&cst)?;
    ir::analysis::mark_left_recursion(&mut ir);
    Ok(ir)
}

/// Compile a grammar file and generate a Rust parser for it.
pub fn generate_rust(source: &str, opts: &backend::rust::Options) -> Result<String> {
    let ir = compile(source)?;
    backend::rust::generate(&ir, opts)
}
