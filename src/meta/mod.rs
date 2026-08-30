//! The grammar-file front end.
//!
//! `grammar/meta.peg` is the normative description of this language, and [`generated`] is
//! the parser pegen produces from it — the one [`parse`] uses. [`adapt`] is the seam
//! between its arena and the owned [`cst`] tree everything downstream reads.
//!
//! The hand-written bootstrap that used to live here is now `tests/oracle/`: it is no
//! longer on the path, and its one remaining job is to be the thing self-hosting is
//! checked against. `the_generated_meta_parser_matches_the_bootstrap` parses every
//! grammar in the tree with both and compares the trees — a generated parser checked only
//! against itself would prove nothing.

pub mod action;
pub mod adapt;
pub mod cst;
#[rustfmt::skip]
pub mod generated;
pub mod lexer;
pub mod token;

pub use adapt::parse;
