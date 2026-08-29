//! The token table every backend builds, differing only in what a pattern compiles to —
//! hence the type parameter (`PLAN.md` §3).
//!
//! Shared because this is the language rather than a target detail: two copies of
//! [`DEFAULT_TOKENS`] would let the same grammar tokenise differently per target.

use crate::diag::{Diagnostic, Result, Span};
use crate::ir::{Ir, ItemKind, Rule, TokenDef};

/// Synthesised by the tokeniser rather than declared, so it is never in the table.
pub const ENDMARKER: &str = "ENDMARKER";

/// What a grammar declaring no `tokens { … }` block gets. Ordered: first match wins.
pub const DEFAULT_TOKENS: &[(&str, &[&str])] = &[
    ("NAME", &["[A-Za-z_][A-Za-z0-9_]*"]),
    ("NUMBER", &[r"[0-9]+(\.[0-9]+)?"]),
    ("STRING", &[r#""(?:[^"\\]|\\.)*""#, r"'(?:[^'\\]|\\.)*'"]),
    ("skip", &[r"[ \t\r\n]+"]),
];

/// What `layout` needs at runtime: its parameters, and the kind indices it emits.
///
/// The indices are decided here rather than per backend for the same reason the rest of
/// this module is shared — two answers would let the targets disagree about what a token
/// stream means.
pub struct LayoutTable {
    pub tab: u32,
    /// Indices into [`Tokens::names`], in [`crate::ir::LAYOUT_TOKENS`] order.
    pub newline: usize,
    pub indent: usize,
    pub dedent: usize,
}

/// The token types of one grammar. `P` is whatever a pattern becomes for this target.
pub struct Tokens<P> {
    pub names: Vec<String>,
    /// `(index into names, pattern)`, in declaration order — first match wins.
    pub patterns: Vec<(usize, P)>,
    /// Patterns whose matches are discarded: whitespace, comments.
    pub skip: Vec<P>,
    /// Present exactly when the grammar declared `layout`.
    pub layout: Option<LayoutTable>,
    /// Delimiter pairs whose nesting depth suppresses layout.
    pub brackets: Vec<(char, char)>,
    /// `(index into names, escapes to resolve)` for token types whose text has a value
    /// distinct from its match.
    pub cook: Vec<(usize, crate::dialect::Cook)>,
}

impl<P> Tokens<P> {
    /// `compile` turns one pattern and its flags into whatever the target needs.
    pub fn build(ir: &Ir, compile: impl Fn(&str, &str, Span) -> Result<P>) -> Result<Tokens<P>> {
        let mut t = Tokens {
            names: Vec::new(),
            patterns: Vec::new(),
            skip: Vec::new(),
            layout: None,
            brackets: ir.lexer.brackets.clone(),
            cook: Vec::new(),
        };
        let fallback = ir.rule(ir.start).span;

        if ir.tokens.is_empty() {
            for (name, patterns) in DEFAULT_TOKENS {
                let built = patterns
                    .iter()
                    .map(|p| compile(p, "", fallback))
                    .collect::<Result<Vec<_>>>()?;
                t.add(name, built);
            }
        } else {
            for def in &ir.tokens {
                let built = def
                    .patterns
                    .iter()
                    .map(|p| compile(&p.regex, &p.flags, p.span))
                    .collect::<Result<Vec<_>>>()?;
                t.add(&def.name, built);
            }
        }

        // Appended like the layout names, and for the same reason. Nothing else can
        // start with its opening quote, so trying it after the declared patterns is
        // indistinguishable from trying it first.
        if let Some(strings) = &ir.lexer.strings {
            let idx = t.names.len();
            t.add(strings.token, vec![compile(strings.pattern, "", fallback)?]);
            t.cook.push((idx, strings.cook));
        }

        // Appended after the declared types, so adding `layout` to a grammar leaves
        // every existing index where it was.
        if let Some(layout) = &ir.lexer.layout {
            let base = t.names.len();
            t.names.extend(crate::ir::LAYOUT_TOKENS.iter().map(|n| n.to_string()));
            t.layout = Some(LayoutTable {
                tab: layout.tab,
                newline: base,
                indent: base + 1,
                dedent: base + 2,
            });
        }
        Ok(t)
    }

    fn add(&mut self, name: &str, built: Vec<P>) {
        if name == TokenDef::SKIP {
            self.skip.extend(built);
            return;
        }
        let idx = self.names.len();
        self.names.push(name.to_string());
        self.patterns.extend(built.into_iter().map(|p| (idx, p)));
    }

    /// Every pattern in emission order, so each gets a stable name in the output.
    pub fn all(&self) -> impl Iterator<Item = &P> {
        self.patterns.iter().map(|(_, p)| p).chain(self.skip.iter())
    }

    /// Resolve a token name to its table index.
    pub fn index(&self, name: &str, rule: &Rule, ir: &Ir) -> Result<usize> {
        if let Some(i) = self.names.iter().position(|n| n == name) {
            return Ok(i);
        }
        let known = self.names.join(", ");
        let mut d = Diagnostic::new(rule.span, format!("unknown token type `{name}`"));
        d = if ir.tokens.is_empty() {
            d.note(format!(
                "this grammar declares no `tokens {{ … }}` block, so the built-in set \
                 applies: {known}, {ENDMARKER}"
            ))
        } else {
            d.note(format!("declared token types: {known}, {ENDMARKER}"))
        };
        Err(d)
    }
}

/// Longest first, so the tokeniser's first match is the greediest and `**` is one token
/// rather than two. Alphanumeric literals are excluded: they arrive as identifiers, and
/// matching them here would split `truthy` into `true` + `thy`.
pub fn punctuation_literals(ir: &Ir) -> Vec<&str> {
    let mut lits: Vec<&str> = Vec::new();
    for rule in &ir.rules {
        for alt in &rule.alts {
            for item in &alt.items {
                collect_keywords(&item.kind, &mut lits);
            }
        }
    }

    lits.retain(|l| {
        !l.is_empty() && !l.chars().next().unwrap().is_alphanumeric() && !l.starts_with('_')
    });
    lits.sort_unstable();
    lits.dedup();
    lits.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));
    lits
}

/// Collect every keyword literal reachable from an item, including through wrappers.
fn collect_keywords<'a>(kind: &'a ItemKind, out: &mut Vec<&'a str>) {
    match kind {
        ItemKind::Keyword(k) => out.push(k),
        ItemKind::Optional(inner) | ItemKind::Forced(inner) => collect_keywords(inner, out),
        ItemKind::Lookahead { inner, .. } => collect_keywords(inner, out),
        ItemKind::Rule(_) | ItemKind::Token(_) | ItemKind::SoftKeyword(_) | ItemKind::Cut => {}
    }
}
