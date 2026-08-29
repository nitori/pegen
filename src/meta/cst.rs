//! Surface syntax tree for grammar files — the grammar exactly as written.
//!
//! This mirrors CPython's `Tools/peg_generator/pegen/metagrammar.gram` node-for-node, so
//! that milestone 8 (self-hosting) can replace the hand-written parser with a generated
//! one without disturbing anything downstream.
//!
//! Nothing here is desugared; `(a | b)*` is still nested. Flattening happens in
//! [`crate::ir::desugar`].

use crate::diag::Span;
use crate::meta::token::Token;

#[derive(Clone, Debug)]
pub struct Grammar {
    /// The grammar file itself. Every span here is a byte range into this, which is what
    /// lets a later stage quote the source rather than reconstruct it.
    pub source: String,
    pub metas: Vec<Meta>,
    /// Contents of the `tokens { … }` block. Empty when the grammar declares none, in
    /// which case the backend falls back to its built-in token set.
    pub tokens: Vec<TokenDef>,
    /// Contents of the `ast { … }` block. Empty when the grammar declares none, which
    /// is also what makes action checking opt-in: with no declared AST there is nothing
    /// to check an action against, and actions stay opaque text.
    pub ast: Vec<AstDecl>,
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

/// One declaration in an `ast { … }` block.
///
/// A sum type lists its variants: `expr = BinOp(…) | Name(…)`. A product is written as
/// a single parenthesised field list, `Member = (string key, Value value)`, and gets one
/// variant named after the type itself.
#[derive(Clone, Debug)]
pub struct AstDecl {
    pub name: String,
    pub variants: Vec<Variant>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Variant {
    pub name: String,
    /// Empty for an enumeration variant like `Add`.
    pub fields: Vec<Field>,
    pub span: Span,
}

/// `Value* items` — type first, then name, as in ASDL.
#[derive(Clone, Debug)]
pub struct Field {
    pub ty: TypeExpr,
    pub name: String,
    pub span: Span,
}

/// `Name`, `Name*` or `Name?`.
#[derive(Clone, Debug)]
pub struct TypeExpr {
    pub name: String,
    pub card: Card,
    pub span: Span,
}

/// How many values a field or rule holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Card {
    One,
    /// `*`
    Many,
    /// `?`
    Opt,
}

/// An action-DSL expression.
#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    /// A binding name, or a variant that takes no fields.
    Var(String),
    /// `BinOp(left: a, op: Add)` or `flatten(a)`. Whether this is a constructor or a
    /// builtin is decided by the name, which the parser cannot know.
    Apply { name: String, args: Vec<Arg> },
    /// `a.value`
    Field { base: Box<Expr>, name: String },
    /// `a.[key]` — pull one field out of every element of a list.
    Project { base: Box<Expr>, field: String },
    /// `[a, b]`
    List(Vec<Expr>),
    /// `a ++ b`
    Concat(Box<Expr>, Box<Expr>),
    /// `a :: b`
    Cons(Box<Expr>, Box<Expr>),
    /// `a ?? b` — the value of `a`, or `b` when `a` is absent.
    Default(Box<Expr>, Box<Expr>),
    Str(String),
    /// Kept as written; `.` is what makes it a float.
    Number(String),
    Bool(bool),
}

#[derive(Clone, Debug)]
pub struct Arg {
    /// `None` for a positional argument.
    pub name: Option<String>,
    pub value: Expr,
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
    /// The `[type]` annotation, if any. Resolved against the `ast { … }` block when
    /// there is one, and otherwise carried through as text for the target to read.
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

/// A `{ ... }` action.
///
/// `text` is the raw source slice between the braces, which preserves formatting exactly.
/// `expr` is the same thing parsed as the action DSL, and is filled in only when the
/// grammar declares an `ast { … }` block — a grammar without one may write anything here,
/// including host-language code.
#[derive(Clone, Debug)]
pub struct Action {
    pub text: String,
    /// The tokens between the braces, kept so the DSL is parsed from the same token
    /// stream as everything else rather than re-lexed from `text`.
    pub toks: Vec<Token>,
    pub expr: Option<Expr>,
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
