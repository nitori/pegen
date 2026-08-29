//! Token patterns: the portable subset, and a compiler to DFA tables.
//!
//! Two separate jobs, and only one of them is every backend's business.
//!
//! [`validate`] runs for **all** targets. It defines the portable subset — the syntax a
//! pattern may use if it is to mean the same thing in every engine — and it is the reason
//! a Python backend can simply hand the pattern source to `re`, and a JavaScript one to
//! `RegExp`, without the grammar silently meaning something else there.
//!
//! [`build`] compiles to a DFA table, and is for targets with **no regex of their own**.
//! Rust has none in its standard library, and C has none at all, so those backends emit
//! transition tables and walk them with a twenty-line loop. A target whose standard
//! library already has an engine should skip this entirely — shipping a DFA to Python
//! would be reimplementing `re` for no reason.
//!
//! Both jobs are done by the `regex` crate's own halves, `regex-syntax` and
//! `regex-automata`, as **generator-only** dependencies: nothing they produce reaches a
//! generated parser, which receives a table. What is ours is the subset check and the
//! extraction of that table.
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

/// Parse and compile one pattern, for a target with no regex engine of its own.
pub fn build(pattern: &str, flags: &str, span: Span) -> Result<Dfa> {
    let hir = parse::parse(pattern, parse::Flags::parse(flags), span)?;
    compile::compile(&hir).map_err(|msg| {
        Diagnostic::new(span, format!("in token pattern `{pattern}`: {msg}"))
    })
}
