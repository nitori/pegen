//! The flat intermediate representation handed to backends.
//!
//! The defining property is **flatness**: rules contain alternatives, alternatives
//! contain items, and an item is a leaf. There are no nested alternatives anywhere —
//! `(a | b)*` has already become a reference to a synthetic rule.
//!
//! This is not an aesthetic choice. CPython's generated `Parser/parser.c` emits 459 rule
//! functions from 277 declared rules; the other 180 are synthetic. A backend that had to
//! handle nesting would be re-deriving that expansion, once per target language.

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
    /// The grammar file, kept so spans can be resolved back to what was written. A
    /// backend that wants to quote an alternative should not have to reconstruct it.
    pub source: String,
    pub metas: Vec<Meta>,
    /// Declared token types, in source order. Empty when the grammar has no `tokens`
    /// block, which means the backend's built-in set applies.
    pub tokens: Vec<TokenDef>,
    /// Declared rules first, in source order, then synthetic ones. `rules[i].id == i`.
    pub rules: Vec<Rule>,
    pub start: RuleId,
    /// The declared AST, when the grammar has an `ast { … }` block. Actions have already
    /// been checked against it, and a backend emits its types. Without one there is
    /// nothing to build, so the backend falls back to a generic tree.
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
#[derive(Clone, Debug)]
pub struct TokenDef {
    pub name: String,
    /// Alternative patterns, already combined-ready; each carries its own flags.
    pub patterns: Vec<Pattern>,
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
    /// The pattern with its flags folded in as an inline group, which is how every
    /// engine we target spells them.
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
    /// Return type annotation, verbatim. A backend with a declared AST to resolve it
    /// against turns it into a type; without one it is opaque text nobody reads.
    pub ty: Option<String>,
    pub flags: Vec<String>,
    pub kind: RuleKind,
    pub alts: Vec<Alt>,
    pub span: Span,
    /// From the `(memo)` flag. Opt-in: CPython memoises 18 of 277 rules, not all of them.
    pub memo: bool,
    /// From the `(error)` flag. Milestone 9 runs these only in the second, error-
    /// reporting pass; ungated they would match during a normal parse.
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

/// An action body.
///
/// `text` is the source verbatim, and is all a grammar without an `ast { … }` block has.
/// `expr` is the parsed action DSL, present only when there is a declared AST — which is
/// also the only case where a backend compiles the action rather than ignoring it.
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

/// A leaf of a flattened alternative.
///
/// `Optional`, `Lookahead` and `Forced` wrap another kind, but that inner kind is always
/// a leaf — grouping has already been lifted into a synthetic rule.
#[derive(Clone, Debug)]
pub enum ItemKind {
    /// Reference to a rule, declared or synthetic.
    Rule(RuleId),
    /// Reference to a token type, e.g. `NAME`.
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
    /// Render the IR back as grammar-like text, so the desugaring can be eyeballed.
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
