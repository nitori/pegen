//! The token-pattern engine.
//!
//! These test the compiler directly rather than through a generated parser, because the
//! subset it accepts *is* the portability contract (`PLAN.md` §3): a pattern that means
//! one thing here and another in Python's `re` would be a silent miscompile.

use pegen::diag::{Pos, Span};
use pegen::regex;

fn span() -> Span {
    Span::new(Pos { offset: 0, line: 1, col: 1 }, Pos { offset: 0, line: 1, col: 1 })
}

/// Length in bytes of the match at the start of `s`, or `None`.
fn m(pattern: &str, s: &str) -> Option<usize> {
    regex::build(pattern, "", span()).expect("should compile").find(s)
}

fn m_flags(pattern: &str, flags: &str, s: &str) -> Option<usize> {
    regex::build(pattern, flags, span()).expect("should compile").find(s)
}

fn err(pattern: &str) -> String {
    regex::build(pattern, "", span()).expect_err("should be rejected").msg
}

// ---- the accepted subset -----------------------------------------------------

#[test]
fn literals_and_escapes() {
    assert_eq!(m("abc", "abcd"), Some(3));
    assert_eq!(m("abc", "abd"), None);
    assert_eq!(m(r"a\.c", "a.c"), Some(3));
    assert_eq!(m(r"a\.c", "abc"), None);
    assert_eq!(m(r"\\", r"\x"), Some(1));
    assert_eq!(m(r"\n", "\n"), Some(1));
    assert_eq!(m(r"\x41", "A"), Some(1));
    assert_eq!(m(r"\u{263A}", "\u{263A}"), Some(3), "a multi-byte match counts bytes");
}

#[test]
fn classes_ranges_and_shorthands() {
    assert_eq!(m("[a-c]+", "abcd"), Some(3));
    assert_eq!(m("[^a-c]+", "xyza"), Some(3));
    assert_eq!(m(r"\d+", "123a"), Some(3));
    assert_eq!(m(r"\w+", "a_1-"), Some(3));
    assert_eq!(m(r"\s+", " \t\nx"), Some(3));
    assert_eq!(m(r"[\d.]+", "1.5"), Some(3));
    assert_eq!(m(r"[\]]", "]"), Some(1), "an escaped bracket inside a class");
    assert_eq!(m("[]a]", "]"), Some(1), "`]` first is a literal");
}

#[test]
fn quantifiers_are_greedy() {
    assert_eq!(m("a*", "aaa"), Some(3));
    assert_eq!(m("a*", "bbb"), Some(0), "a zero-length match is still a match");
    assert_eq!(m("a+", "bbb"), None);
    assert_eq!(m("ab?", "ab"), Some(2));
    assert_eq!(m("ab?", "ac"), Some(1));
    assert_eq!(m("a{2}", "aaa"), Some(2));
    assert_eq!(m("a{2,}", "aaaa"), Some(4));
    assert_eq!(m("a{2,3}", "aaaa"), Some(3));
    assert_eq!(m("a{2,3}", "a"), None);
}

#[test]
fn groups_and_alternation() {
    assert_eq!(m("(ab)+", "ababc"), Some(4));
    assert_eq!(m("(?:ab)+", "ababc"), Some(4));
    assert_eq!(m("a(b|c)d", "acd"), Some(3));
    assert_eq!(m("(a|b)*", "abab"), Some(4));
}

#[test]
fn flags_apply_inline_and_from_the_delimiter() {
    assert_eq!(m_flags("abc", "i", "ABC"), Some(3));
    assert_eq!(m_flags("[a-c]+", "i", "ABC"), Some(3));
    assert_eq!(m("(?i:abc)", "ABC"), Some(3), "how the generator folds a token's flags");
    assert_eq!(m("a(?i:b)c", "aBc"), Some(3));
    assert_eq!(m("a(?i:b)c", "aBC"), None, "a flag group ends at its `)`");

    assert_eq!(m(".", "\n"), None);
    assert_eq!(m_flags(".", "s", "\n"), Some(1));

    assert_eq!(m_flags("a b   # trailing\nc", "x", "abc"), Some(3));
}

// ---- leftmost-first ----------------------------------------------------------

#[test]
fn alternation_is_ordered_not_longest() {
    // The semantics the tokeniser already uses between token types, applied inside one
    // pattern too. A longest-match engine would answer 6 here.
    assert_eq!(m("foo|foobar", "foobar"), Some(3));
    assert_eq!(m("foobar|foo", "foobar"), Some(6));
}

#[test]
fn a_greedy_quantifier_still_beats_a_shorter_alternative() {
    // Greediness is priority, not length: "go round again" simply outranks "stop".
    assert_eq!(m("a+|ab", "aaa"), Some(3));
}

#[test]
fn ordered_choice_composes_with_repetition_the_way_it_reads() {
    // `(a|ab)+` on "abab" is 1, not 4: the first repetition takes `a`, the second finds
    // no `a` and no `ab` at "b", so the `+` stops with one repetition satisfied. A
    // longest-match engine would answer 4. This is the same answer Perl gives.
    assert_eq!(m("(a|ab)+", "abab"), Some(1));
    // Swapping the alternatives is what the author wanted here.
    assert_eq!(m("(ab|a)+", "abab"), Some(4));
}

// ---- what it refuses ---------------------------------------------------------

#[test]
fn constructs_outside_the_subset_are_refused() {
    for (pattern, expected) in [
        // The first two `regex-syntax` refuses itself; the rest are ours.
        (r"a\1", "backreferences are not supported"),
        ("(?=a)", "look-around"),
        ("(?<=a)", "look-around"),
        ("^a", "an anchor"),
        ("a$", "an anchor"),
        (r"\ba", "the word boundary `\\b`"),
        (r"\Ba", "the word boundary `\\B`"),
        ("a*?", "a lazy quantifier"),
        // Fine for a DFA, catastrophic in a backtracking engine a target might use.
        ("(a*)*", "must consume input"),
        ("a{1,100000}", "repeat count above"),
    ] {
        let msg = err(pattern);
        assert!(msg.contains(expected), "`{pattern}` should mention {expected:?}, got: {msg}");
        assert!(msg.contains(pattern), "the message should quote the pattern: {msg}");
    }
}

/// Wording here comes from `regex-syntax`; the value is that each is refused at
/// generation time with the pattern quoted, not that it phrases things a particular way.
#[test]
fn malformed_patterns_are_refused() {
    for (pattern, expected) in [
        ("[a", "unclosed character class"),
        ("[]", "unclosed character class"),
        ("(a", "unclosed group"),
        ("a)", "unopened group"),
        ("*a", "repetition operator missing expression"),
        ("[z-a]", "invalid character class range"),
        ("a{3,1}", "invalid repetition count range"),
        (r"a\q", "unrecognized escape sequence"),
        // Stricter than Python or JS, which read this as a literal `{`. Being stricter
        // than every target is the safe direction for a portable subset.
        ("a{x", "repetition quantifier"),
    ] {
        let msg = err(pattern);
        assert!(msg.contains(expected), "`{pattern}` should mention {expected:?}, got: {msg}");
        assert!(msg.contains(pattern), "the message should quote the pattern: {msg}");
    }
}

// ---- the real grammars' patterns ---------------------------------------------

#[test]
fn the_json_number_pattern_behaves() {
    let p = r"-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][-+]?[0-9]+)?";
    assert_eq!(m(p, "-1.5"), Some(4));
    assert_eq!(m(p, "0"), Some(1));
    assert_eq!(m(p, "2e10"), Some(4));
    assert_eq!(m(p, "-3.5e-2"), Some(7));
    assert_eq!(m(p, "007"), Some(1), "a leading zero stands alone, as RFC 8259 says");
    assert_eq!(m(p, "abc"), None);
}

#[test]
fn the_json_string_pattern_handles_escapes() {
    let p = r#""(?:[^"\\]|\\.)*""#;
    assert_eq!(m(p, r#""hi""#), Some(4));
    assert_eq!(m(p, r#""a\"b""#), Some(6), "an escaped quote does not end the string");
    assert_eq!(m(p, r#""unterminated"#), None);
}

#[test]
fn shorthand_classes_are_unicode() {
    // `regex-syntax` resolves these against Unicode, not ASCII, so a DFA over scalar
    // ranges gets Unicode matching for free — the byte counts below are the giveaway.
    assert_eq!(m(r"\w+", "café"), Some(5), "`é` is one char, two bytes");
    assert_eq!(m(r"\d+", "٣٤"), Some(4), "Arabic-Indic digits are `\\d`");
    assert_eq!(m(r"\s+", "\u{2003}x"), Some(3), "an em space is `\\s`");
}
