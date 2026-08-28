//! Parse a token pattern and check it against the portable subset.
//!
//! `regex-syntax` does the parsing. What is left here is the subset check, which is the
//! part that is actually ours — and it reads cleanly at this level because the `Hir` has
//! already resolved classes to explicit ranges and named the constructs we care about.

use regex_syntax::ParserBuilder;
use regex_syntax::hir::{self, Hir, HirKind};

use crate::diag::{Diagnostic, Result, Span};

/// Bounded so `a{1,100000}` cannot expand into an enormous automaton.
const MAX_REPEAT: u32 = 256;

/// Flags in effect for a whole pattern, from `/re/flags`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Flags {
    pub icase: bool,
    pub dot_nl: bool,
    pub extended: bool,
}

impl Flags {
    pub fn parse(s: &str) -> Flags {
        Flags {
            icase: s.contains('i'),
            dot_nl: s.contains('s'),
            extended: s.contains('x'),
        }
    }
}

pub fn parse(pattern: &str, flags: Flags, span: Span) -> Result<Hir> {
    let hir = ParserBuilder::new()
        .case_insensitive(flags.icase)
        .dot_matches_new_line(flags.dot_nl)
        .ignore_whitespace(flags.extended)
        .build()
        .parse(pattern)
        .map_err(|e| {
            // `regex-syntax` refuses backreferences and look-around outright, so those
            // arrive here rather than needing a rejection of our own.
            err(span, pattern, e.to_string().lines().last().unwrap_or("invalid pattern"))
        })?;

    check(&hir, span, pattern)?;
    Ok(hir)
}

fn err(span: Span, pattern: &str, msg: impl std::fmt::Display) -> Diagnostic {
    Diagnostic::new(span, format!("in token pattern `{pattern}`: {msg}"))
}

fn unsupported(span: Span, pattern: &str, what: &str) -> Diagnostic {
    err(span, pattern, format!("{what} is not supported")).note(
        "token patterns must compile to a finite automaton, so the generator accepts a \
         fixed subset; see `PLAN.md` §3",
    )
}

fn check(hir: &Hir, span: Span, pattern: &str) -> Result<()> {
    match hir.kind() {
        HirKind::Empty | HirKind::Literal(_) => {}

        HirKind::Class(hir::Class::Unicode(_)) => {}
        // Only reachable with `unicode(false)`, which this builder never sets.
        HirKind::Class(hir::Class::Bytes(_)) => {
            return Err(unsupported(span, pattern, "a byte-oriented class"));
        }

        // `^ $ \b \A \z` — a token pattern is always matched at the cursor, so an anchor
        // has nothing to say, and `\b` would need the character before it, which the
        // runtime does not carry.
        HirKind::Look(look) => {
            let what = match look {
                hir::Look::WordAscii | hir::Look::WordUnicode => "the word boundary `\\b`",
                hir::Look::WordAsciiNegate | hir::Look::WordUnicodeNegate => {
                    "the word boundary `\\B`"
                }
                _ => "an anchor",
            };
            return Err(unsupported(span, pattern, what));
        }

        HirKind::Repetition(rep) => {
            if !rep.greedy {
                return Err(unsupported(span, pattern, "a lazy quantifier").note(
                    "every quantifier here is greedy; `*?` exists only to invert that, \
                     which no token needs",
                ));
            }
            // An unbounded repeat of something that can match nothing adds nothing to
            // the inner pattern, and is the classic catastrophic-backtracking shape. A
            // DFA shrugs it off, but a target using its own engine would not.
            if rep.max.is_none() && rep.sub.properties().minimum_len() == Some(0) {
                return Err(err(
                    span,
                    pattern,
                    "a repeated sub-pattern must consume input; `(a*)*` says no more \
                     than `a*`",
                ));
            }
            if let Some(max) = rep.max
                && max > MAX_REPEAT
            {
                return Err(err(
                    span,
                    pattern,
                    format!("a repeat count above {MAX_REPEAT} is not supported"),
                ));
            }
            check(&rep.sub, span, pattern)?;
        }

        // Captures are accepted and ignored: nothing downstream reads them, and
        // backreferences — the only thing that could — are already rejected.
        HirKind::Capture(cap) => check(&cap.sub, span, pattern)?,

        HirKind::Concat(items) | HirKind::Alternation(items) => {
            for h in items {
                check(h, span, pattern)?;
            }
        }
    }
    Ok(())
}
