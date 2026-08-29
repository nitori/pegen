//! Lower the surface CST to the flat [`Ir`].
//!
//! This pass does two things:
//!
//! 1. **Resolves names.** A `NAME` becomes either a rule reference or a token reference;
//!    a literal becomes a hard or soft keyword depending on its quote style.
//! 2. **Flattens.** Grouping, repetition and gathering are lifted out into synthetic
//!    rules, so that no alternative ever contains a nested alternative.
//!
//! Synthetic rules are named after CPython's scheme (`_loop0_N`, `_loop1_N`,
//! `_gather_N`, `_tmp_N`) and numbered from a single shared counter, bottom-up. That
//! keeps generated output diffable against `Parser/parser.c` when debugging.

use std::collections::HashMap;

use crate::diag::{Diagnostic, Result, Span};
use crate::ir::{self, Action, Alt, Ir, Item, ItemKind, Meta, Rule, RuleId, RuleKind};
use crate::meta::cst;

pub fn desugar(grammar: &cst::Grammar) -> Result<Ir> {
    let mut by_name: HashMap<&str, RuleId> = HashMap::new();
    for (i, rule) in grammar.rules.iter().enumerate() {
        if let Some(prev) = by_name.insert(&rule.name, RuleId(i)) {
            return Err(Diagnostic::new(
                rule.span,
                format!("rule `{}` is defined more than once", rule.name),
            )
            .note(format!(
                "first defined at line {}",
                grammar.rules[prev.0].span.start.line
            )));
        }
    }

    let mut d = Desugar {
        by_name,
        declared_count: grammar.rules.len(),
        declared: Vec::with_capacity(grammar.rules.len()),
        synth: Vec::new(),
        dedup: HashMap::new(),
        counter: 0,
    };

    for (i, rule) in grammar.rules.iter().enumerate() {
        let alts = d.alts(&rule.alts)?;
        let memo = rule.flags.iter().any(|f| f == "memo");
        d.declared.push(Rule {
            id: RuleId(i),
            name: rule.name.clone(),
            ty: rule.ty.as_ref().map(|a| a.text.clone()),
            flags: rule.flags.clone(),
            kind: RuleKind::Declared,
            alts,
            span: rule.span,
            memo,
            second_pass_only: rule.flags.iter().any(|f| f == "error"),
            left_recursive: false,
            left_recursive_indirect: false,
        });
    }

    // The start rule is `start` if present, otherwise the first declared rule.
    let start = d
        .by_name
        .get("start")
        .copied()
        .unwrap_or(RuleId(0));

    let metas = grammar
        .metas
        .iter()
        .map(|m| Meta {
            name: m.name.clone(),
            value: m.value.as_ref().map(|v| match v {
                cst::MetaValue::Name(n) => n.clone(),
                cst::MetaValue::String(s) => s.clone(),
            }),
            span: m.span,
        })
        .collect();

    let mut rules = d.declared;
    rules.extend(d.synth);
    debug_assert!(rules.iter().enumerate().all(|(i, r)| r.id.0 == i));

    let lexer = lexer(grammar)?;
    let tokens = tokens(grammar)?;
    check_lexer(&lexer, &tokens)?;

    // The schema is attached by `crate::compile`, which is where checking happens.
    Ok(Ir {
        source: grammar.source.clone(),
        metas,
        lexer,
        tokens,
        rules,
        start,
        schema: None,
    })
}

/// Fold the `lexer { … }` entries into the configuration a backend reads.
fn lexer(grammar: &cst::Grammar) -> Result<ir::Lexer> {
    let mut out = ir::Lexer::default();
    for decl in &grammar.lexer {
        match decl {
            cst::LexerDecl::Indents { dialect, span } => {
                let d = crate::dialect::indents(dialect)
                    .expect("the parser rejects an unknown dialect");
                out.layout = Some(ir::Layout { tab: d.tab, span: *span });
            }
            cst::LexerDecl::Strings { dialect, .. } => {
                out.strings = Some(
                    crate::dialect::strings(dialect)
                        .expect("the parser rejects an unknown dialect"),
                );
            }
            cst::LexerDecl::Brackets { pairs, .. } => out.brackets = pairs.clone(),
        }
    }
    Ok(out)
}

/// What `layout` demands of the token declarations around it.
fn check_lexer(lexer: &ir::Lexer, tokens: &[ir::TokenDef]) -> Result<()> {
    if let Some(strings) = &lexer.strings
        && let Some(def) = tokens.iter().find(|d| d.name == strings.token)
    {
        return Err(Diagnostic::new(
            def.span,
            format!("`{}` is supplied by `strings` and cannot be declared", strings.token),
        )
        .note("the dialect owns the pattern and the escapes together"));
    }

    let Some(layout) = &lexer.layout else {
        return Ok(());
    };

    for def in tokens {
        if let Some(reserved) = ir::LAYOUT_TOKENS.iter().find(|n| **n == def.name) {
            return Err(Diagnostic::new(
                def.span,
                format!("`{reserved}` is emitted by `indents` and cannot be declared"),
            )
            .note("remove the declaration; the token type exists either way"));
        }

        // A skip pattern that swallows `\n` would eat the line structure the indent
        // stack is built from, and the parse error would surface far from its cause.
        if !def.is_skip() {
            continue;
        }
        for pattern in &def.patterns {
            if crate::regex::matches_newline(&pattern.regex, &pattern.flags, pattern.span)? {
                return Err(Diagnostic::new(
                    pattern.span,
                    "a `skip` pattern cannot match a newline when `indents` is declared",
                )
                .note("`indents` owns line structure; drop `\\n` from the pattern")
                .note(format!(
                    "declared at {}:{}",
                    layout.span.start.line, layout.span.start.col
                )));
            }
        }
    }
    Ok(())
}

struct Desugar<'a> {
    by_name: HashMap<&'a str, RuleId>,
    declared_count: usize,
    declared: Vec<Rule>,
    synth: Vec<Rule>,
    /// Structural key -> existing synthetic rule, so identical bodies are shared.
    dedup: HashMap<String, RuleId>,
    counter: usize,
}

impl<'a> Desugar<'a> {
    /// Deduplicating roughly halves the emitted rule functions: `python.gram` mentions
    /// `[',']` fifteen times and all fifteen should share one rule.
    ///
    /// The key includes binding names and action text, so alpha-equivalent bodies are
    /// not merged — 5 extra rules out of 92 over `python.gram`. Under-merging wastes a
    /// function where over-merging would silently miscompile, so this is the correct
    /// direction to be wrong in.
    ///
    /// Must be called bottom-up, so an inner rule is numbered below the outer rule
    /// referring to it, as in CPython's `_gather_4` referring to `_loop0_3`.
    fn add_synth(
        &mut self,
        kind: RuleKind,
        prefix: &str,
        alts: Vec<Alt>,
        span: Span,
    ) -> RuleId {
        let key = key_for(kind, &alts);
        if let Some(id) = self.dedup.get(&key) {
            return *id;
        }

        self.counter += 1;
        let id = RuleId(self.declared_count + self.synth.len());
        self.synth.push(Rule {
            id,
            name: format!("{prefix}_{}", self.counter),
            ty: None,
            flags: Vec::new(),
            kind,
            alts,
            span,
            memo: false,
            second_pass_only: false,
            left_recursive: false,
            left_recursive_indirect: false,
        });
        self.dedup.insert(key, id);
        id
    }

    /// A group or optional wrapping one unnamed, action-less item needs no rule of its
    /// own: `[',']` is just an optional token.
    fn collapse(&mut self, alts: &'a [cst::Alt]) -> Result<Option<ItemKind>> {
        let [alt] = alts else { return Ok(None) };
        let [item] = alt.items.as_slice() else { return Ok(None) };
        if alt.action.is_some() || item.name.is_some() {
            return Ok(None);
        }
        Ok(Some(self.item(&item.item, item.span)?))
    }

    /// A synthetic rule with a single alternative made of the given item kinds.
    fn single_alt(&self, kinds: Vec<(ItemKind, Span)>, span: Span) -> Vec<Alt> {
        let items = kinds
            .into_iter()
            .map(|(kind, span)| Item { name: None, ty: None, kind, span })
            .collect();
        vec![Alt { items, action: None, span }]
    }

    fn alts(&mut self, alts: &'a [cst::Alt]) -> Result<Vec<Alt>> {
        alts.iter().map(|a| self.alt(a)).collect()
    }

    fn alt(&mut self, alt: &'a cst::Alt) -> Result<Alt> {
        let items = alt.items.iter().map(|i| self.named_item(i)).collect::<Result<_>>()?;
        Ok(Alt {
            items,
            action: alt.action.as_ref().map(|a| Action {
                text: a.text.clone(),
                expr: a.expr.clone(),
                span: a.span,
            }),
            span: alt.span,
        })
    }

    fn named_item(&mut self, item: &'a cst::NamedItem) -> Result<Item> {
        let kind = self.item(&item.item, item.span)?;
        Ok(Item {
            name: item.name.clone(),
            ty: item.ty.as_ref().map(|a| a.text.clone()),
            kind,
            span: item.span,
        })
    }

    fn item(&mut self, item: &'a cst::Item, span: Span) -> Result<ItemKind> {
        Ok(match item {
            cst::Item::Plain(atom) => self.atom(atom)?,

            cst::Item::Opt(atom) => ItemKind::Optional(Box::new(self.atom(atom)?)),

            // `[ a | b ]` — the alternatives become a `_tmp_N` rule, then the reference
            // to it is marked optional. `[ a ]` collapses to a plain optional item.
            cst::Item::OptGroup(alts) => {
                let inner = match self.collapse(alts)? {
                    Some(kind) => kind,
                    None => {
                        let alts = self.alts(alts)?;
                        ItemKind::Rule(self.add_synth(RuleKind::Tmp, "_tmp", alts, span))
                    }
                };
                ItemKind::Optional(Box::new(inner))
            }

            cst::Item::Repeat0(atom) => {
                let inner = self.atom(atom)?;
                let alts = self.single_alt(vec![(inner, atom.span)], span);
                ItemKind::Rule(self.add_synth(RuleKind::Loop0, "_loop0", alts, span))
            }

            cst::Item::Repeat1(atom) => {
                let inner = self.atom(atom)?;
                let alts = self.single_alt(vec![(inner, atom.span)], span);
                ItemKind::Rule(self.add_synth(RuleKind::Loop1, "_loop1", alts, span))
            }

            // `s.e+` becomes two rules, exactly as CPython emits them:
            //     _loop0_M: s e
            //     _gather_N: e _loop0_M
            cst::Item::Gather { sep, node } => {
                let sep_kind = self.atom(sep)?;
                let node_kind = self.atom(node)?;

                let loop_alts = self.single_alt(
                    vec![(sep_kind, sep.span), (node_kind.clone(), node.span)],
                    span,
                );
                let loop_id = self.add_synth(RuleKind::Loop0, "_loop0", loop_alts, span);

                let gather_alts = self.single_alt(
                    vec![(node_kind, node.span), (ItemKind::Rule(loop_id), span)],
                    span,
                );
                ItemKind::Rule(self.add_synth(RuleKind::Gather, "_gather", gather_alts, span))
            }

            cst::Item::Forced(atom) => ItemKind::Forced(Box::new(self.atom(atom)?)),

            cst::Item::Lookahead { positive, atom } => ItemKind::Lookahead {
                positive: *positive,
                inner: Box::new(self.atom(atom)?),
            },

            cst::Item::Cut => ItemKind::Cut,
        })
    }

    fn atom(&mut self, atom: &'a cst::Atom) -> Result<ItemKind> {
        Ok(match &atom.kind {
            // `( a )` around a single item is redundant; only real alternation or a
            // sequence needs a rule of its own.
            cst::AtomKind::Group(alts) => match self.collapse(alts)? {
                Some(kind) => kind,
                None => {
                    let alts = self.alts(alts)?;
                    ItemKind::Rule(self.add_synth(RuleKind::Tmp, "_tmp", alts, atom.span))
                }
            },

            cst::AtomKind::Name(name) => {
                if let Some(id) = self.by_name.get(name.as_str()) {
                    ItemKind::Rule(*id)
                } else if is_token_name(name) {
                    // Accepted unchecked: which token types exist is settled by the
                    // backend's table, not here.
                    ItemKind::Token(name.clone())
                } else {
                    return Err(Diagnostic::new(
                        atom.span,
                        format!("unknown rule `{name}`"),
                    )
                    .note(
                        "names in lower case refer to rules; write a token reference in \
                         upper case",
                    ));
                }
            }

            cst::AtomKind::Literal { value, soft } => {
                if *soft {
                    ItemKind::SoftKeyword(value.clone())
                } else {
                    ItemKind::Keyword(value.clone())
                }
            }
        })
    }
}

/// Keying rule references by id rather than name is sound only because synthetic rules
/// are built and deduplicated bottom-up, so any inner rule is already canonical.
fn key_for(kind: RuleKind, alts: &[Alt]) -> String {
    let mut s = format!("{kind:?}#");
    for alt in alts {
        for item in &alt.items {
            if let Some(name) = &item.name {
                s.push_str(name);
                s.push('=');
            }
            s.push_str(&key_kind(&item.kind));
            s.push(' ');
        }
        if let Some(action) = &alt.action {
            s.push('{');
            s.push_str(&action.text);
            s.push('}');
        }
        s.push('|');
    }
    s
}

fn key_kind(kind: &ItemKind) -> String {
    match kind {
        ItemKind::Rule(id) => format!("r{}", id.0),
        ItemKind::Token(t) => format!("T{t}"),
        ItemKind::Keyword(k) => format!("k'{k}'"),
        ItemKind::SoftKeyword(k) => format!("s\"{k}\""),
        ItemKind::Optional(inner) => format!("?{}", key_kind(inner)),
        ItemKind::Lookahead { positive, inner } => {
            format!("{}{}", if *positive { '&' } else { '!' }, key_kind(inner))
        }
        ItemKind::Forced(inner) => format!("F{}", key_kind(inner)),
        ItemKind::Cut => "~".to_string(),
    }
}

/// Lower the `tokens { … }` block, checking names and compiling nothing.
///
/// Whether a pattern is a valid regex is the backend's business — the front end only has
/// to know that the names are usable and distinct.
fn tokens(grammar: &cst::Grammar) -> Result<Vec<ir::TokenDef>> {
    let mut out: Vec<ir::TokenDef> = Vec::new();

    for def in &grammar.tokens {
        if let Some(prev) = out.iter().find(|d| d.name == def.name) {
            return Err(Diagnostic::new(
                def.span,
                format!("token `{}` is declared more than once", def.name),
            )
            .note(format!("first declared at line {}", prev.span.start.line)));
        }
        if def.name != ir::TokenDef::SKIP && !is_token_name(&def.name) {
            return Err(Diagnostic::new(
                def.span,
                format!("token name `{}` must be upper case", def.name),
            )
            .note("upper case is how a token reference is told from a rule reference")
            .note("`skip` is the one exception, naming what the tokeniser discards"));
        }

        // Checked here, not in a backend: the portable subset is what makes a pattern
        // mean the same thing whether a target compiles it or hands it to its own engine.
        for p in &def.patterns {
            crate::regex::validate(&p.regex, &p.flags, p.span)?;
        }

        out.push(ir::TokenDef {
            name: def.name.clone(),
            patterns: def
                .patterns
                .iter()
                .map(|p| ir::Pattern {
                    regex: p.regex.clone(),
                    flags: p.flags.clone(),
                    span: p.span,
                })
                .collect(),
            span: def.span,
        });
    }

    Ok(out)
}

/// Upper-case names denote tokens — the convention `python.gram` documents and uses.
fn is_token_name(name: &str) -> bool {
    name.chars().any(|c| c.is_ascii_alphabetic())
        && name.chars().all(|c| !c.is_ascii_alphabetic() || c.is_ascii_uppercase())
}
