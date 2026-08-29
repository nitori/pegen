//! The grammar-file front end: lexer, surface CST, and the hand-written parser.
//!
//! `grammar/meta.peg` is the normative description of this language; everything here is
//! the bootstrap until [`parser`] can be generated from it.

pub mod action;
pub mod cst;
pub mod lexer;
pub mod parser;
pub mod token;

pub use parser::parse;
