//! Named lexer dialects — the generator-side library a `lexer { … }` block selects from.
//!
//! A dialect is a *name*, not a bag of knobs, because a name has an oracle: "is `python3`
//! right?" is answered by running CPython and comparing, where `tab = 8, dedent = exact`
//! describes a language nobody ever specified. See `tokenizer.md` §5.
//!
//! What a name expands to is data, shared by every target, so adding a dialect within a
//! family costs no runtime code.

/// What indentation dialects vary in. One algorithm runs on all of them.
#[derive(Clone, Copy, Debug)]
pub struct Indents {
    /// What a tab advances the column to.
    pub tab: u32,
}

const INDENTS: &[(&str, Indents)] = &[("python3", Indents { tab: 8 })];

pub fn indents(name: &str) -> Option<Indents> {
    INDENTS.iter().find(|(n, _)| *n == name).map(|(_, d)| *d)
}

pub fn indent_names() -> String {
    names(INDENTS.iter().map(|(n, _)| *n))
}

/// A string dialect contributes the token type *and* the escapes that give its text a
/// value — the two are halves of one thing, which is why this is a bundle rather than an
/// annotation on a token a grammar declared itself.
#[derive(Clone, Copy, Debug)]
pub struct Strings {
    pub token: &'static str,
    pub pattern: &'static str,
    pub cook: Cook,
}

/// The parameters one escape-resolving algorithm runs on. Dialects here differ only in
/// the tail — `\xNN`, `\N{…}`, octal — so a second one is a table entry, not new code.
#[derive(Clone, Copy, Debug)]
pub struct Cook {
    /// `\<c>` and what it stands for.
    pub simple: &'static [(char, char)],
    /// `\uXXXX`, with surrogate pairs combined into one scalar.
    pub hex4: bool,
}

const JSON_ESCAPES: &[(char, char)] = &[
    ('"', '"'),
    ('\\', '\\'),
    ('/', '/'),
    ('b', '\u{8}'),
    ('f', '\u{c}'),
    ('n', '\n'),
    ('r', '\r'),
    ('t', '\t'),
];

const STRINGS: &[(&str, Strings)] = &[(
    "json",
    Strings {
        token: "STRING",
        pattern: r#""(?:[^"\\\x00-\x1f]|\\.)*""#,
        cook: Cook { simple: JSON_ESCAPES, hex4: true },
    },
)];

pub fn strings(name: &str) -> Option<Strings> {
    STRINGS.iter().find(|(n, _)| *n == name).map(|(_, d)| *d)
}

pub fn string_names() -> String {
    names(STRINGS.iter().map(|(n, _)| *n))
}

fn names<'a>(it: impl Iterator<Item = &'a str>) -> String {
    it.collect::<Vec<_>>().join(", ")
}
