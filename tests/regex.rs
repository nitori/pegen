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

// ---- rendering back to source ------------------------------------------------
//
// A target with its own regex engine gets pattern *text*, not a DFA (`PLAN.md` §3).
// Handing over the author's pattern unchanged would be a silent miscompile, since `\w`
// is Unicode here and in Python but ASCII in JavaScript, and `\p{…}` is not syntax
// Python accepts at all. So the text is re-rendered from the parsed form, where every
// class is already explicit. These tests are what hold that claim up.

fn rendered(pattern: &str, flags: &str) -> String {
    regex::source(pattern, flags, span()).expect("should render")
}

/// Byte lengths Python's `re` matches for the rendered pattern, or `None` if there is
/// no python3 to ask — the suite still has to run without one.
///
/// Everything crosses the process boundary hex-encoded, so no quoting or escaping
/// convention has to agree between the two languages.
fn python_lengths(pattern: &str, flags: &str, inputs: &[&str]) -> Option<Vec<Option<usize>>> {
    const SCRIPT: &str = "\
import sys, re
a = [bytes.fromhex(x).decode() for x in sys.argv[1:]]
p = re.compile(a[0])
for s in a[1:]:
    m = p.match(s)
    print(len(m.group(0).encode()) if m else '-')
";
    let hex = |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let args = std::iter::once(hex(&rendered(pattern, flags))).chain(inputs.iter().map(|s| hex(s)));

    let out = std::process::Command::new("python3")
        .arg("-c")
        .arg(SCRIPT)
        .args(args)
        .output()
        .ok()?;
    assert!(
        out.status.success(),
        "python rejected the rendered pattern for `{pattern}`:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).expect("utf-8");
    Some(text.lines().map(|l| l.trim().parse().ok()).collect())
}

#[test]
fn the_rendered_pattern_matches_exactly_what_the_dfa_matches() {
    // The whole portability claim in one assertion: the same grammar, compiled two ways
    // for two targets, agrees character for character.
    let cases: &[(&str, &str, &[&str])] = &[
        (
            r#""(?:[^"\\\x00-\x1f]|\\.)*""#,
            "",
            &[r#""hi""#, r#""a\"b""#, "\"a\nb\"", "\"unterminated", r#""héllo ☃""#],
        ),
        (
            r"-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][-+]?[0-9]+)?",
            "",
            &["-1.5", "0", "007", "2e10", "-3.5e-2", "1E+3", "x"],
        ),
        (r"[A-Za-z_][A-Za-z0-9_]*", "", &["abc9", "_x", "9a", ""]),
        // Shorthand classes: the case the expansion exists for.
        (r"\w+", "", &["café", "日本語", "!!", "a_1"]),
        (r"\d+", "", &["123", "٤٢", "x"]),
        (r"\s+", "", &[" \t\n", "\u{a0}", "x"]),
        // Ordered alternation must stay ordered, not become longest-match.
        (r"(a|ab)+", "", &["abab", "aab"]),
        (r"hello", "i", &["HeLLo", "HELLO", "hell"]),
        (r".", "", &["x", "\n", "é"]),
        (r"a{2,4}", "", &["a", "aaa", "aaaaa"]),
    ];

    for (pattern, flags, inputs) in cases {
        let dfa = regex::build(pattern, flags, span()).expect("should compile");
        let ours: Vec<Option<usize>> = inputs.iter().map(|s| dfa.find(s)).collect();
        let Some(theirs) = python_lengths(pattern, flags, inputs) else {
            eprintln!("skipped: no python3");
            return;
        };
        assert_eq!(ours, theirs, "`{pattern}` disagrees with Python on {inputs:?}");
    }
}

#[test]
fn rendering_resolves_what_python_could_not_have_parsed() {
    // `\p{Greek}` is in our subset because `regex-syntax` understands it. Python's `re`
    // does not, so passing the pattern through verbatim would not even compile there.
    // Expanded to ranges, it does — and matches the same text.
    let rendered = rendered(r"\p{Greek}+", "");
    assert!(!rendered.contains(r"\p"), "the class should be gone: {rendered}");

    let Some(theirs) = python_lengths(r"\p{Greek}+", "", &["αβγ", "abc"]) else {
        eprintln!("skipped: no python3");
        return;
    };
    assert_eq!(theirs, vec![Some(6), None]);
}

#[test]
fn rendering_folds_the_flags_away() {
    // `i`, `s` and `x` are resolved into the pattern itself, so the target engine never
    // has to support them — one less thing that can differ per language.
    assert_eq!(rendered("hello", "i"), "[Hh][Ee][Ll][Ll][Oo]");
    assert_eq!(rendered("a b", "x"), "ab");
    assert_eq!(rendered(".", ""), r"[^\x0a]");

    // `s` widens `.` to everything, whose complement is empty — and `[^]` is a syntax
    // error in Python, so the positive form has to be used instead.
    let dot_all = rendered(".", "s");
    assert_ne!(dot_all, "[^]");
    let Some(theirs) = python_lengths(".", "s", &["\n", "x"]) else {
        eprintln!("skipped: no python3");
        return;
    };
    assert_eq!(theirs, vec![Some(1), Some(1)], "`.` with `s` should match a newline");
}

#[test]
fn rendering_keeps_the_pattern_readable_where_it_can() {
    // A class that excludes a few characters is rendered negated rather than as every
    // code point it does contain.
    assert_eq!(rendered(r#"[^"\\]"#, ""), r#"[^\"\\]"#);
    // Groups are non-capturing, and not doubled up.
    assert_eq!(rendered("(abc)+", ""), "(?:abc)+");
    // An empty alternation branch has to stay visible.
    assert_eq!(rendered("a|b|", ""), "a|b|(?:)");
}
