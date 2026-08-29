//! Code generation backends.
//!
//! One module per target language, plus everything that is the same for all of them —
//! which, since milestone 6, is most of it.
//!
//! The split follows `PLAN.md` §8's table. A backend is asked *how to write something
//! down*, never *what to write*:
//!
//! | Layer | Where | Contains |
//! |---|---|---|
//! | Decisions | [`emit`], [`schema`], [`tokens`], [`types`], [`action`] | memo choices, rule types, item binding, gather splicing, pass-through, the token table, the action-DSL walk |
//! | Notation | [`notation`] | grammar syntax, for the comment above each alternative |
//! | Spelling | [`target::Backend`] and its implementors | every character of the output |
//!
//! [`target`] states why that line falls where it does. The short version: the trait was
//! deliberately not designed until a second backend existed, and what the second one
//! revealed is that almost nothing in a parser generator is target-specific except the
//! surface syntax.

pub mod action;
pub mod dump;
pub mod emit;
pub mod notation;
pub mod python;
pub mod rust;
pub mod schema;
pub mod target;
pub mod tokens;
pub mod types;

/// One item bound by an alternative, as the driver tracks it.
pub struct Bound {
    pub var: String,
    pub optional: bool,
    /// Index into the alternative's items, so the action compiler can find the binding
    /// name and type. Lookahead binds nothing, so this is not just a running count.
    pub item: usize,
}
