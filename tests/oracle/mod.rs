//! The hand-written grammar-file parser, kept as the oracle self-hosting is checked
//! against (`MILESTONES.md`, milestone 8.5).
//!
//! It is no longer part of the library: `pegen::meta::parse` is the parser pegen
//! generates from `grammar/meta.peg`. This one exists so that
//! `the_generated_meta_parser_matches_the_bootstrap` has something independent to compare
//! with — a generated parser checked only against itself would prove nothing.
//!
//! Compiled into each test binary that declares `mod oracle;`, which is why it is here
//! rather than in `src/`.

#![allow(dead_code)]

pub mod dump;
pub mod parser;
