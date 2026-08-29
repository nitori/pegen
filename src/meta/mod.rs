//! The grammar-file front end: lexer, surface CST, and the hand-written parser.
//!
//! Everything in here is the bootstrap. `grammar/meta.peg` is the normative description
//! of this language, and milestone 8 replaces [`parser`] with code generated from it.

pub mod action;
pub mod cst;
pub mod lexer;
pub mod parser;
pub mod token;

pub use parser::parse;
