//! Code generation backends.
//!
//! One module per target language, plus the parts that are the same for all of them.
//!
//! There is intentionally no `Backend` trait yet — see `PLAN.md` §8: the trait is
//! extracted once a second backend makes the real axes of variation visible, and
//! guessing it from one target would be guessing. What already belongs in the shared
//! column of §8's table lives here: [`notation`] renders grammar syntax for comments,
//! and [`schema`] works out what every rule produces. Neither answer depends on the
//! target, and deriving them twice would only let the two copies drift.

pub mod notation;
pub mod rust;
pub mod schema;
