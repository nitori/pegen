//! Render a parsed pattern back to source, for targets that have a regex engine.
//!
//! Never the author's text: `\w` is Unicode to `re` and ASCII to JavaScript, and
//! `\p{Greek}` is not syntax Python accepts at all, so passing it through would make a
//! grammar silently mean different things per target.
//!
//! Rendering from the [`Hir`] instead yields only constructs every engine agrees on —
//! literals, `[…]` ranges, `(?:…)`, `|`, greedy quantifiers — and no flags at all, `i`
//! having become case-folded ranges and `s` a wider class for `.`.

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

        // Never capturing: a token pattern yields one match, not groups.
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

    // Listing what such a class contains would run to the top of the code point space,
    // and the negated form is the same set in every engine.
    if let Class::Unicode(u) = class {
        let mut complement = u.clone();
        complement.negate();
        let inverted: Vec<(char, char)> =
            complement.iter().map(|r| (r.start(), r.end())).collect();
        // `[^]` is a syntax error in Python and "any character" in JavaScript; the
        // positive form says the same thing everywhere.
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

/// ASCII punctuation is escaped whether or not it is meta here, since every engine
/// accepts an escaped one and that saves tracking which matter where. Non-ASCII is
/// emitted as itself, engines disagreeing about `\u` versus `\u{…}`.
fn escape(c: char, in_class: bool) -> String {
    let _ = in_class;
    match c {
        c if c.is_ascii_alphanumeric() => c.to_string(),
        c if c.is_ascii_graphic() || c == ' ' => format!("\\{c}"),
        c if c.is_ascii() => format!("\\x{:02x}", c as u32),
        c => c.to_string(),
    }
}
