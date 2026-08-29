//! The token table every backend builds, differing only in what a pattern compiles to.
//!
//! Shared because this is the *language* rather than a target detail. A grammar with no
//! `tokens { … }` block gets [`DEFAULT_TOKENS`], and if each backend kept its own copy
//! of that list the same grammar could quietly tokenise differently per target — which
//! is exactly the class of bug the differential harness exists to catch, and better not
//! to make possible.
//!
//! What is *not* shared is the payload: Rust compiles each pattern to a DFA because it
//! has no regex engine, Python renders it back to source because it has one (`PLAN.md`
//! §3). Hence the type parameter.

use crate::diag::{Diagnostic, Result, Span};
use crate::ir::{Ir, ItemKind, Rule, TokenDef};

/// Synthesised by the tokeniser rather than declared, so it is never in the table.
pub const ENDMARKER: &str = "ENDMARKER";

/// What a grammar gets when it declares no `tokens { … }` block, so that grammars
/// written before the block existed still generate. Ordered: first match wins.
pub const DEFAULT_TOKENS: &[(&str, &[&str])] = &[
    ("NAME", &["[A-Za-z_][A-Za-z0-9_]*"]),
    ("NUMBER", &[r"[0-9]+(\.[0-9]+)?"]),
    ("STRING", &[r#""(?:[^"\\]|\\.)*""#, r"'(?:[^'\\]|\\.)*'"]),
    ("skip", &[r"[ \t\r\n]+"]),
];

/// The token types of one grammar. `P` is whatever a pattern becomes for this target.
pub struct Tokens<P> {
    pub names: Vec<String>,
    /// `(index into names, pattern)`, in declaration order — first match wins.
    pub patterns: Vec<(usize, P)>,
    /// Patterns whose matches are discarded: whitespace, comments.
    pub skip: Vec<P>,
}

impl<P> Tokens<P> {
    /// `compile` turns one pattern and its flags into whatever the target needs.
    pub fn build(ir: &Ir, compile: impl Fn(&str, &str, Span) -> Result<P>) -> Result<Tokens<P>> {
        let mut t = Tokens {
            names: Vec::new(),
            patterns: Vec::new(),
            skip: Vec::new(),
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

/// Every punctuation literal the grammar mentions, longest first.
///
/// Longest first so the tokeniser's first match is the greediest one, and `**` is one
/// token rather than two. Alphanumeric literals such as `'true'` are excluded: the
/// tokeniser produces those as identifiers, and matching them here would split
/// `truthy` into `true` + `thy`.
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
