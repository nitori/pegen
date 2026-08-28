//! Code generation backends.
//!
//! One module per target language. There is intentionally no `Backend` trait yet — see
//! `PLAN.md` §8: the trait is extracted at milestone 6, when a second backend makes the
//! real axes of variation visible. Until then, [`rust`] is written concretely.

pub mod rust;
