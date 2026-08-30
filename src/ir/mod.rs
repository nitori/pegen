//! The flat intermediate representation handed to backends.
//!
//! The defining property is **flatness**: rules contain alternatives, alternatives
//! contain items, and an item is a leaf. There are no nested alternatives anywhere —
//! `(a | b)*` has already become a reference to a synthetic rule.
//!
//! Not an aesthetic choice: CPython's `Parser/parser.c` emits 459 rule functions from
//! 277 declared rules, and a backend that had to handle nesting would re-derive that
//! expansion once per target language.

pub mod analysis;
pub mod desugar;

use crate::diag::Span;

/// Index into [`Ir::rules`]. Stable, and used as the memo-cache key by generated parsers.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct RuleId(pub usize);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RuleKind {
    /// Written by hand in the grammar file.
    Declared,
    /// Synthesised from `e*`.
    Loop0,
    /// Synthesised from `e+`.
    Loop1,
    /// Synthesised from `s.e+`.
    Gather,
    /// Synthesised from `( … )` or `[ … ]`.
    Tmp,
}

impl RuleKind {
    pub fn is_synthetic(self) -> bool {
        !matches!(self, RuleKind::Declared)
    }
}

#[derive(Clone, Debug)]
pub struct Meta {
    pub name: String,
    pub value: Option<String>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Ir {
    /// Kept so a backend quoting an alternative need not reconstruct it from spans.
    pub source: String,
    pub metas: Vec<Meta>,
    /// The structural modes the grammar declared. Default means a stateless tokeniser.
    pub lexer: Lexer,
    /// In source order, and empty when the grammar has no `tokens` block — which is
    /// what selects the built-in set.
    pub tokens: Vec<TokenDef>,
    /// Declared rules first, in source order, then synthetic ones. `rules[i].id == i`.
    pub rules: Vec<Rule>,
    pub start: RuleId,
    /// Actions are already checked against it. Without one there is nothing to build,
    /// so the backend falls back to a generic tree.
    pub schema: Option<crate::ast::Schema>,
}

impl Ir {
    pub fn rule(&self, id: RuleId) -> &Rule {
        &self.rules[id.0]
    }

    pub fn declared(&self) -> impl Iterator<Item = &Rule> {
        self.rules.iter().filter(|r| !r.kind.is_synthetic())
    }

    pub fn synthetic(&self) -> impl Iterator<Item = &Rule> {
        self.rules.iter().filter(|r| r.kind.is_synthetic())
    }
}

/// A declared token type. `skip` is the reserved name for what the tokeniser discards.
/// The stateful half of tokenising (`PLAN.md` §3, Axis B), as declared by `lexer { … }`.
///
/// Unlike a token pattern, none of this is data a runtime can interpret generically — it
/// is an algorithm each target implements by hand, so what reaches a backend is only the
/// configuration it runs on.
#[derive(Clone, Debug, Default)]
pub struct Lexer {
    pub layout: Option<Layout>,
    /// The dialect that supplies a string token type and resolves its escapes.
    pub strings: Option<crate::dialect::Strings>,
    /// Pairs whose nesting depth suppresses layout, so a bracketed construct may span
    /// lines. Meaningful without `layout` only in that it costs nothing.
    pub brackets: Vec<(char, char)>,
}

impl Lexer {
    /// Whether anything here makes the tokeniser stateful.
    pub fn is_stateless(&self) -> bool {
        self.layout.is_none() && self.brackets.is_empty()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    /// What a tab advances the column to.
    pub tab: u32,
    pub span: Span,
}

/// Emitted by `layout` rather than matched by a pattern, so these occupy token-type
/// indices without appearing in the pattern table.
pub const LAYOUT_TOKENS: &[&str] = &["NEWLINE", "INDENT", "DEDENT"];

/// Rule flags the front end recognises. `error` marks a rule that exists only to
/// diagnose bad input; it is a flag rather than a name convention so a grammar cannot
/// opt into it by accident.
pub const KNOWN_FLAGS: &[&str] = &["memo", "error"];

#[derive(Clone, Debug)]
pub struct TokenDef {
    pub name: String,
    /// Alternative patterns, already combined-ready; each carries its own flags.
    pub patterns: Vec<Pattern>,
    /// Texts the preceding token must have had for these patterns to be tried. Empty
    /// means unguarded. This is what lets `/` be a regex in one position and an operator
    /// in another without a lexer mode.
    pub after: Vec<String>,
    pub span: Span,
}

impl TokenDef {
    pub const SKIP: &'static str = "skip";

    pub fn is_skip(&self) -> bool {
        self.name == Self::SKIP
    }
}

#[derive(Clone, Debug)]
pub struct Pattern {
    pub regex: String,
    pub flags: String,
    pub span: Span,
}

impl Pattern {
    /// Flags folded in as an inline group, which is how every engine we target spells
    /// them.
    pub fn source(&self) -> String {
        if self.flags.is_empty() {
            self.regex.clone()
        } else {
            format!("(?{}:{})", self.flags, self.regex)
        }
    }
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub id: RuleId,
    pub name: String,
    /// Verbatim: only a grammar with a declared AST resolves it into a type.
    pub ty: Option<String>,
    pub flags: Vec<String>,
    pub kind: RuleKind,
    pub alts: Vec<Alt>,
    pub span: Span,
    /// From `(memo)`. Opt-in: CPython memoises 18 of 277 rules, not all of them.
    pub memo: bool,
    /// From `(error)`. These belong to the second, error-reporting pass; ungated they
    /// would match during a normal parse.
    pub second_pass_only: bool,
    /// Computed by [`analysis::mark_left_recursion`].
    pub left_recursive: bool,
    /// Reaches itself through another rule. Seed-and-grow does not cover this.
    pub left_recursive_indirect: bool,
}

#[derive(Clone, Debug)]
pub struct Alt {
    pub items: Vec<Item>,
    pub action: Option<Action>,
    pub span: Span,
}

/// An action body. `expr` is present only when there is a declared AST, which is also
/// the only case where a backend compiles the action rather than ignoring it.
#[derive(Clone, Debug)]
pub struct Action {
    pub text: String,
    pub expr: Option<crate::meta::cst::Expr>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Item {
    /// Binding name from `name=item`, if given.
    pub name: Option<String>,
    pub ty: Option<String>,
    pub kind: ItemKind,
    pub span: Span,
}

/// A leaf of a flattened alternative. `Optional`, `Lookahead` and `Forced` wrap another
/// kind, but that inner kind is always a leaf: grouping is already lifted into a rule.
#[derive(Clone, Debug)]
pub enum ItemKind {
    /// Declared or synthetic.
    Rule(RuleId),
    /// A token type, e.g. `NAME`.
    Token(String),
    /// A reserved word, written `'if'`.
    Keyword(String),
    /// A contextual keyword, written `"type"`.
    SoftKeyword(String),
    /// `e?` or `[ e ]` — matches, but never fails.
    Optional(Box<ItemKind>),
    /// `&e` / `!e` — matches without consuming input.
    Lookahead { positive: bool, inner: Box<ItemKind> },
    /// `&&e` — commit; fail the parse outright rather than backtracking.
    Forced(Box<ItemKind>),
    /// `~` — commit to this alternative; do not try later ones if it fails.
    Cut,
}

// ---- debug rendering ----------------------------------------------------------

impl Ir {
    /// Grammar-like text, so the desugaring can be eyeballed.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        for meta in &self.metas {
            match &meta.value {
                Some(v) => out.push_str(&format!("@{} {:?}\n", meta.name, v)),
                None => out.push_str(&format!("@{}\n", meta.name)),
            }
        }
        if !self.metas.is_empty() {
            out.push('\n');
        }

        for rule in &self.rules {
            if rule.id == self.start {
                out.push_str("# start rule\n");
            }
            out.push_str(&format!("[{}] {}", rule.id.0, rule.name));
            if let Some(ty) = &rule.ty {
                out.push_str(&format!("[{ty}]"));
            }
            if !rule.flags.is_empty() {
                out.push_str(&format!(" ({})", rule.flags.join(", ")));
            }
            out.push(':');

            if rule.alts.len() == 1 {
                out.push_str(&format!(" {}\n", self.dump_alt(&rule.alts[0])));
            } else {
                out.push('\n');
                for alt in &rule.alts {
                    out.push_str(&format!("    | {}\n", self.dump_alt(alt)));
                }
            }
        }
        out
    }

    fn dump_alt(&self, alt: &Alt) -> String {
        let mut parts: Vec<String> = alt.items.iter().map(|i| self.dump_item(i)).collect();
        if let Some(a) = &alt.action {
            parts.push(format!("{{ {} }}", a.text));
        }
        parts.join(" ")
    }

    fn dump_item(&self, item: &Item) -> String {
        let body = self.dump_kind(&item.kind);
        match &item.name {
            Some(n) => format!("{n}={body}"),
            None => body,
        }
    }

    fn dump_kind(&self, kind: &ItemKind) -> String {
        match kind {
            ItemKind::Rule(id) => self.rules[id.0].name.clone(),
            ItemKind::Token(t) => t.clone(),
            ItemKind::Keyword(k) => format!("'{k}'"),
            ItemKind::SoftKeyword(k) => format!("\"{k}\""),
            ItemKind::Optional(inner) => format!("{}?", self.dump_kind(inner)),
            ItemKind::Lookahead { positive, inner } => {
                format!("{}{}", if *positive { "&" } else { "!" }, self.dump_kind(inner))
            }
            ItemKind::Forced(inner) => format!("&&{}", self.dump_kind(inner)),
            ItemKind::Cut => "~".to_string(),
        }
    }
}
