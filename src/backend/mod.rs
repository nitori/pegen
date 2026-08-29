//! Code generation backends.
//!
//! One module per target language, plus the parts that are the same for all of them.
//!
//! There is intentionally no `Backend` trait yet — see `PLAN.md` §8: the trait is
//! extracted once a second backend makes the real axes of variation visible, and
//! guessing it from one target would be guessing. What already belongs in the shared
//! column of §8's table lives here: [`notation`] renders grammar syntax for comments,
//! [`schema`] works out what every rule produces, and [`tokens`] builds the token table.
//! None of those answers depends on the target, and deriving them twice would only let
//! the copies drift — a grammar that tokenised differently per backend would be exactly
//! the bug the differential harness exists to catch, so better not to make it possible.

pub mod notation;
pub mod python;
pub mod rust;
pub mod schema;
pub mod tokens;

/// One item bound by an alternative, as both emitters track it.
pub struct Bound {
    pub var: String,
    pub optional: bool,
    /// Index into the alternative's items, so the action compiler can find the binding
    /// name and type. Lookahead binds nothing, so this is not just a running count.
    pub item: usize,
}
