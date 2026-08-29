//! Code generation backends: one module per target language, plus the much larger part
//! that is the same for all of them.
//!
//! | Layer | Where | Contains |
//! |---|---|---|
//! | Decisions | [`emit`], [`schema`], [`tokens`], [`types`], [`action`] | memo choices, rule types, item binding, gather splicing, pass-through, the token table, the action-DSL walk |
//! | Notation | [`notation`] | grammar syntax, for the comment above each alternative |
//! | Spelling | [`target::Backend`] and its implementors | every character of the output |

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
    /// Index into the alternative's items, not a running count: lookahead binds nothing.
    pub item: usize,
}
