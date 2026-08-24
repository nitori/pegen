//! `pegen` — a language-agnostic PEG parser generator.
//!
//! One grammar file in, a parser for any supported target language out. The parsing
//! method is the one from Guido van Rossum's PEG series: recursive descent with unlimited
//! backtracking, memoisation, and seed-and-grow left recursion. The notation follows
//! PEP 617 / CPython's `Grammar/python.gram`.
//!
//! See `PLAN.md` for the design and milestones. This crate currently implements
//! milestone 1: the grammar-file front end and the flat IR.
//!
//! ```text
//! grammar file ──► meta::lexer ──► meta::parser ──► meta::cst ──► ir::desugar ──► ir::Ir
//! ```

pub mod diag;
pub mod ir;
pub mod meta;

pub use diag::{Diagnostic, Result, Span};
pub use ir::Ir;

/// Parse a grammar file and lower it to the flat IR.
pub fn compile(source: &str) -> Result<Ir> {
    let cst = meta::parse(source)?;
    ir::desugar::desugar(&cst)
}
