//! Render a parsed pattern back to source, for targets that have a regex engine.
//!
//! A backend that emits pattern *text* must not simply pass the author's pattern
//! through. `\w` means one thing to the `regex` crate and Python's `re` (Unicode) and
//! another to JavaScript (ASCII), and `\p{Greek}` is not syntax Python accepts at all.
//! Handing the source over unchanged would make a grammar mean different things in
//! different targets — silently.
//!
//! So render from the [`Hir`] instead, where every class is already an explicit list of
//! ranges and every flag has been folded in. What comes out uses only the constructs
//! every engine agrees on: literals, `[…]` ranges, `(?:…)`, `|`, and the greedy
//! quantifiers. It carries **no flags**: `i` has become case-folded ranges, `s` a wider
//! class for `.`, and `x` was resolved when the pattern was parsed.

use regex_syntax::hir::{self, Class, Hir, HirKind, Repetition};

/// The pattern as portable source. `hir` must have passed [`super::parse`].
pub fn render(hir: &Hir) -> String {
    expr(hir)
}

/// The whole pattern, alternation included.
fn expr(h: &Hir) -> String {
    match h.kind() {
        HirKind::Alternation(alts) => {
            alts.iter().map(expr).collect::<Vec<_>>().join("|")
        }
        _ => seq(h),
    }
}

/// One branch: a run of pieces, with no bare `|`.
fn seq(h: &Hir) -> String {
    match h.kind() {
        HirKind::Concat(parts) => parts.iter().map(bare).collect(),
        _ => bare(h),
    }
}

/// A piece of a concatenation. Nothing will attach a quantifier to it, so `abc` needs no
/// group here even though it would under a `*`.
fn bare(h: &Hir) -> String {
    match h.kind() {
        HirKind::Literal(lit) => literal(lit),
        HirKind::Capture(c) => bare(&c.sub),
        HirKind::Repetition(r) => format!("{}{}", atom(&r.sub), quantifier(r)),
        _ => atom(h),
    }
}

/// A unit a quantifier can attach to, grouped where it would not otherwise be one.
fn atom(h: &Hir) -> String {
    match h.kind() {
        // `(?:)` rather than nothing: an empty branch of an alternation has to be
        // visible, or `(?:a|)` would render as `(?:a|)` with the empty side lost.
        HirKind::Empty => "(?:)".to_string(),

        // More than one character only holds together under a quantifier if it is
        // grouped: `abc*` repeats the `c`, `(?:abc)*` repeats all three.
        HirKind::Literal(lit) => match lit.0.iter().filter(|b| !is_continuation(**b)).count() {
            1 => literal(lit),
            _ => format!("(?:{})", literal(lit)),
        },

        HirKind::Class(class) => render_class(class),

        // Capturing is never meaningful here — a token pattern yields one match, not
        // groups. The group itself is only needed where the contents would not already
        // be one atom, which is exactly what `atom` decides.
        HirKind::Capture(c) => atom(&c.sub),

        HirKind::Concat(_) | HirKind::Alternation(_) | HirKind::Repetition(_) => {
            format!("(?:{})", expr(h))
        }

        // `parse` rejects these, so reaching one means the subset check was bypassed.
        HirKind::Look(_) => unreachable!("look-around is outside the portable subset"),
    }
}

/// A literal run, escaped but not grouped.
fn literal(lit: &hir::Literal) -> String {
    String::from_utf8_lossy(&lit.0).chars().map(|c| escape(c, false)).collect()
}

/// A UTF-8 continuation byte, which is not a character of its own.
fn is_continuation(b: u8) -> bool {
    b & 0xc0 == 0x80
}

fn quantifier(r: &Repetition) -> String {
    match (r.min, r.max) {
        (0, None) => "*".to_string(),
        (1, None) => "+".to_string(),
        (0, Some(1)) => "?".to_string(),
        (min, None) => format!("{{{min},}}"),
        (min, Some(max)) if min == max => format!("{{{min}}}"),
        (min, Some(max)) => format!("{{{min},{max}}}"),
    }
}

fn render_class(class: &Class) -> String {
    let ranges: Vec<(char, char)> = match class {
        Class::Unicode(u) => u.iter().map(|r| (r.start(), r.end())).collect(),
        // Only reachable for a pattern compiled in bytes mode, which this front end
        // never does; ranges are still meaningful, so render them rather than panic.
        Class::Bytes(b) => {
            b.iter().map(|r| (r.start() as char, r.end() as char)).collect()
        }
    };

    // A single character is clearer unbracketed, and it is what the author wrote.
    if let [(lo, hi)] = ranges.as_slice()
        && lo == hi
    {
        return escape(*lo, false);
    }

    let positive = format!("[{}]", ranges_body(&ranges));

    // A class that excludes a few characters covers nearly all of Unicode, so listing
    // what it *contains* runs to the top of the code point space. Negating is the same
    // set in every engine, and it is what the author wrote in the first place.
    if let Class::Unicode(u) = class {
        let mut complement = u.clone();
        complement.negate();
        let inverted: Vec<(char, char)> =
            complement.iter().map(|r| (r.start(), r.end())).collect();
        // A class that excludes nothing has an empty complement, and `[^]` is not a
        // class at all — it is a syntax error in Python and "any character" in
        // JavaScript. The positive form says the same thing everywhere.
        if !inverted.is_empty() {
            let negated = format!("[^{}]", ranges_body(&inverted));
            if negated.len() < positive.len() {
                return negated;
            }
        }
    }
    positive
}

fn ranges_body(ranges: &[(char, char)]) -> String {
    ranges
        .iter()
        .map(|(lo, hi)| match lo == hi {
            true => escape(*lo, true),
            false => format!("{}-{}", escape(*lo, true), escape(*hi, true)),
        })
        .collect()
}

/// One character, safe to drop into a pattern.
///
/// ASCII punctuation is backslash-escaped whether or not it is meta in this position:
/// every engine accepts an escaped punctuation character, so there is no need to track
/// which ones matter where. Control characters become `\xXX`, and everything else is
/// emitted as itself — a literal `é` is more portable than an escape, since engines
/// disagree about `\u` versus `\u{…}`.
fn escape(c: char, in_class: bool) -> String {
    let _ = in_class;
    match c {
        c if c.is_ascii_alphanumeric() => c.to_string(),
        c if c.is_ascii_graphic() || c == ' ' => format!("\\{c}"),
        c if c.is_ascii() => format!("\\x{:02x}", c as u32),
        c => c.to_string(),
    }
}
