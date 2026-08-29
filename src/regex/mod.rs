//! Token patterns: the portable subset, and a compiler to DFA tables.
//!
//! [`validate`] runs for every target, and defines the subset a pattern may use if it is
//! to mean the same thing in every engine — which is what lets a Python backend hand the
//! source straight to `re` without the grammar silently meaning something else there.
//!
//! [`build`] is only for targets with no regex of their own. Shipping a DFA to Python
//! would reimplement `re` for no reason.
//!
//! `regex-syntax` and `regex-automata` are generator-only dependencies: nothing they
//! produce reaches a generated parser, which receives a table.
//!
//! ## The subset
//!
//! Anything `regex-syntax` parses, minus what [`parse`] refuses:
//!
//! | Refused | Why |
//! |---|---|
//! | backreferences, look-around | not regular — `regex-syntax` will not parse them at all |
//! | anchors `^ $ \A \z` | a token pattern always matches at the cursor, so they say nothing |
//! | `\b`, `\B` | would need the character before the cursor, which the runtime does not carry |
//! | lazy quantifiers `*?` | a matching *strategy*, not a language; every quantifier here is greedy |
//! | `(a*)*` and friends | harmless to a DFA, catastrophic in a backtracking engine a target might use |
//! | `{n,m}` above 256 | would expand into an enormous automaton |
//!
//! Everything else is in, including `\p{…}` and Unicode `\d \w \s`: classes are resolved
//! to explicit ranges before they reach the automaton, so they cost the runtime nothing.

pub mod compile;
pub mod parse;
pub mod render;

use crate::diag::{Diagnostic, Result, Span};

pub use compile::{Dfa, DfaState};

/// Flags a token pattern may carry, as `/re/i` or inline as `(?i:…)`.
///
/// No `m`: multiline only changes what `^` and `$` mean, and those are rejected.
pub const KNOWN_FLAGS: &str = "isx";

/// Check one pattern against the portable subset. Backend-independent.
pub fn validate(pattern: &str, flags: &str, span: Span) -> Result<()> {
    parse::parse(pattern, parse::Flags::parse(flags), span)?;
    Ok(())
}

/// Parse and re-render one pattern, for a target that has a regex engine.
///
/// The result is flag-free and uses only constructs every engine agrees on, so a
/// shorthand class never reaches the target and cannot mean something different there.
pub fn source(pattern: &str, flags: &str, span: Span) -> Result<String> {
    let hir = parse::parse(pattern, parse::Flags::parse(flags), span)?;
    Ok(render::render(&hir))
}

/// Whether any string this pattern matches can contain a newline.
///
/// `layout` needs it: a `skip` pattern that swallows `\n` would eat the line structure
/// the indent stack is built from, and the failure would show up as a parse error a long
/// way from its cause.
pub fn matches_newline(pattern: &str, flags: &str, span: Span) -> Result<bool> {
    let hir = parse::parse(pattern, parse::Flags::parse(flags), span)?;
    Ok(parse::contains_newline(&hir))
}

/// Parse and compile one pattern, for a target with no regex engine of its own.
pub fn build(pattern: &str, flags: &str, span: Span) -> Result<Dfa> {
    let hir = parse::parse(pattern, parse::Flags::parse(flags), span)?;
    compile::compile(&hir).map_err(|msg| {
        Diagnostic::new(span, format!("in token pattern `{pattern}`: {msg}"))
    })
}
