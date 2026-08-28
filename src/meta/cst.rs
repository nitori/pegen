//! Surface syntax tree for grammar files — the grammar exactly as written.
//!
//! This mirrors CPython's `Tools/peg_generator/pegen/metagrammar.gram` node-for-node, so
//! that milestone 8 (self-hosting) can replace the hand-written parser with a generated
//! one without disturbing anything downstream.
//!
//! Nothing here is desugared; `(a | b)*` is still nested. Flattening happens in
//! [`crate::ir::desugar`].

use crate::diag::Span;

#[derive(Clone, Debug)]
pub struct Grammar {
    pub metas: Vec<Meta>,
    /// Contents of the `tokens { … }` block. Empty when the grammar declares none, in
    /// which case the backend falls back to its built-in token set.
    pub tokens: Vec<TokenDef>,
    pub rules: Vec<Rule>,
    pub span: Span,
}

/// One line of a `tokens { … }` block: `NAME = /re/ | /re2/i`.
#[derive(Clone, Debug)]
pub struct TokenDef {
    pub name: String,
    pub patterns: Vec<Pattern>,
    pub span: Span,
}

/// A regex literal, with delimiters stripped and `\<delim>` already resolved.
#[derive(Clone, Debug)]
pub struct Pattern {
    pub regex: String,
    /// Trailing flag letters, e.g. `i`.
    pub flags: String,
    pub span: Span,
}

/// A `@name`, `@name value` or `@name "string"` directive in the preamble.
#[derive(Clone, Debug)]
pub struct Meta {
    pub name: String,
    pub value: Option<MetaValue>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum MetaValue {
    Name(String),
    /// String literal with quotes stripped and escapes resolved.
    String(String),
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub name: String,
    /// The `[type]` annotation, if any. Opaque text until milestone 4.
    pub ty: Option<Annotation>,
    /// Flags from `(memo)`, `(memo, foo)` etc.
    pub flags: Vec<String>,
    pub alts: Vec<Alt>,
    pub span: Span,
}

/// Bracketed text carried through verbatim: a rule or item type annotation.
#[derive(Clone, Debug)]
pub struct Annotation {
    pub text: String,
    pub span: Span,
}

/// A `{ ... }` action. Captured as the raw source slice between the braces, which
/// preserves formatting exactly and gives milestone 4 a precise span to parse from.
#[derive(Clone, Debug)]
pub struct Action {
    pub text: String,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Alt {
    pub items: Vec<NamedItem>,
    pub action: Option<Action>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct NamedItem {
    /// Binding name from `name=item`.
    pub name: Option<String>,
    /// Annotation from `name[type]=item`.
    pub ty: Option<Annotation>,
    pub item: Item,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum Item {
    /// `atom?`
    Opt(Atom),
    /// `[ alts ]`
    OptGroup(Vec<Alt>),
    /// `atom*`
    Repeat0(Atom),
    /// `atom+`
    Repeat1(Atom),
    /// `sep.node+`
    Gather { sep: Atom, node: Atom },
    /// `&&atom` — commit to this parse, failing hard rather than backtracking.
    Forced(Atom),
    /// `&atom` / `!atom`
    Lookahead { positive: bool, atom: Atom },
    /// `~`
    Cut,
    Plain(Atom),
}

#[derive(Clone, Debug)]
pub struct Atom {
    pub kind: AtomKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum AtomKind {
    /// `( alts )`
    Group(Vec<Alt>),
    /// A rule or token reference.
    Name(String),
    /// A literal. `'if'` is a hard keyword, `"type"` a soft keyword — the quote style
    /// carries the distinction, exactly as in `python.gram`.
    Literal { value: String, soft: bool },
}
