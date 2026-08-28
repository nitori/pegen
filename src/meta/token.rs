//! Tokens of the grammar-file language.

use crate::diag::Span;
use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TokKind {
    /// `foo`, `NAME`
    Name,
    /// `42`
    Number,
    /// `'if'` or `"type"` — quotes are retained in `text`.
    String,
    /// `/[0-9]+/i` or `@a/b@` — delimiters and flags are retained in `text`.
    Regex,
    /// Any single punctuation character.
    Op,
    /// End of a logical line.
    Newline,
    Indent,
    Dedent,
    EndMarker,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokKind,
    /// Raw source text. For `String` this includes the surrounding quotes.
    pub text: String,
    pub span: Span,
}

impl Token {
    /// True for an `Op` token whose text is exactly `s`.
    pub fn is_op(&self, s: &str) -> bool {
        self.kind == TokKind::Op && self.text == s
    }

    /// True if this is a `Name` spelled entirely in upper case — the convention that
    /// distinguishes a token reference (`NAME`) from a rule reference (`expr`).
    pub fn is_upper_name(&self) -> bool {
        self.kind == TokKind::Name
            && self.text.chars().any(|c| c.is_ascii_alphabetic())
            && self
                .text
                .chars()
                .all(|c| !c.is_ascii_alphabetic() || c.is_ascii_uppercase())
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            TokKind::Newline => write!(f, "NEWLINE"),
            TokKind::Indent => write!(f, "INDENT"),
            TokKind::Dedent => write!(f, "DEDENT"),
            TokKind::EndMarker => write!(f, "ENDMARKER"),
            _ => write!(f, "{:?}({})", self.kind, self.text),
        }
    }
}
