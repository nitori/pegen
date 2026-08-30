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
    for (i, rule) in grammar.rules().iter().enumerate() {
        if let Some(prev) = by_name.insert(&rule.name, RuleId(i)) {
            return Err(Diagnostic::new(
                rule.span,
                format!("rule `{}` is defined more than once", rule.name),
            )
            .note(format!(
                "first defined at line {}",
                grammar.rules()[prev.0].span.start.line
            )));
        }
    }

    let mut d = Desugar {
        by_name,
        declared_count: grammar.rules().len(),
        declared: Vec::with_capacity(grammar.rules().len()),
        synth: Vec::new(),
        dedup: HashMap::new(),
        counter: 0,
    };

    for (i, rule) in grammar.rules().iter().enumerate() {
        // Which flags exist is not something the grammar of grammar files can state, so
        // a parser generated from it accepts any name and the check belongs here.
        if let Some(bad) = rule.flags.iter().find(|f| !ir::KNOWN_FLAGS.contains(&f.as_str())) {
            return Err(Diagnostic::new(rule.span, format!("unknown rule flag `{bad}`"))
                .note(format!("known flags: {}", ir::KNOWN_FLAGS.join(", "))));
        }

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
                cst::MetaValue::MetaName(n) => n.clone(),
                cst::MetaValue::MetaStr(s) => crate::meta::cst::unquote(s),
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
    let mut seen: Vec<&str> = Vec::new();

    for entry in grammar.lexer() {
        // Checked here rather than while parsing, because "this name is not a dialect"
        // and "this setting is given twice" are not things the grammar of grammar files
        // can state — so a parser generated from it would let them through.
        if seen.contains(&entry.name()) {
            return Err(Diagnostic::new(
                entry.span(),
                format!("`{}` is declared twice", entry.name()),
            ));
        }
        seen.push(entry.name());

        match entry {
            cst::LexerEntry::Indents { dialect, span } => {
                let d = crate::dialect::indents(dialect).ok_or_else(|| {
                    Diagnostic::new(*span, format!("unknown `indents` dialect `{dialect}`"))
                        .note(format!(
                            "known dialects: {}",
                            crate::dialect::indent_names()
                        ))
                })?;
                out.layout = Some(ir::Layout { tab: d.tab, span: *span });
            }
            cst::LexerEntry::Strings { dialect, span } => {
                out.strings = Some(crate::dialect::strings(dialect).ok_or_else(|| {
                    Diagnostic::new(*span, format!("unknown `strings` dialect `{dialect}`"))
                        .note(format!(
                            "known dialects: {}",
                            crate::dialect::string_names()
                        ))
                })?);
            }
            cst::LexerEntry::Brackets { text, span } => {
                out.brackets = bracket_pairs(text, *span)?;
            }
            cst::LexerEntry::Tokens(_) => {}
        }
    }
    Ok(out)
}

/// Read `"()[]{}"` as consecutive open/close pairs.
fn bracket_pairs(text: &str, span: Span) -> Result<Vec<(char, char)>> {
    let chars: Vec<char> = crate::meta::cst::unquote(text).chars().collect();
    if chars.is_empty() {
        return Err(Diagnostic::new(span, "`brackets` names no delimiters"));
    }
    if !chars.len().is_multiple_of(2) {
        return Err(Diagnostic::new(span, "`brackets` needs an even number of characters")
            .note("each pair is an opening delimiter followed by its closing one"));
    }

    let mut pairs = Vec::new();
    for pair in chars.chunks(2) {
        let (open, close) = (pair[0], pair[1]);
        if open == close {
            return Err(Diagnostic::new(
                span,
                format!("`{open}` cannot be both the opening and closing delimiter"),
            )
            .note("nesting depth is not recoverable from a symmetric delimiter"));
        }
        pairs.push((open, close));
    }
    Ok(pairs)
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

            cst::Item::Optional(atom) => ItemKind::Optional(Box::new(self.atom(atom)?)),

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

            // Double quotes mark a soft keyword, single quotes a hard one.
            cst::AtomKind::Literal { text } => {
                let value = crate::meta::cst::unquote(text);
                match text.starts_with('"') {
                    true => ItemKind::SoftKeyword(value),
                    false => ItemKind::Keyword(value),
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

    for def in grammar.tokens() {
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

        if !def.after.is_empty() && def.name == ir::TokenDef::SKIP {
            return Err(Diagnostic::new(def.span, "`skip` cannot be guarded with `after`")
                .note("what is discarded must not depend on what preceded it"));
        }

        // Checked here, not in a backend: the portable subset is what makes a pattern
        // mean the same thing whether a target compiles it or hands it to its own engine.
        let mut patterns = Vec::new();
        for p in &def.patterns {
            let (regex, flags) = split_pattern(p)?;
            crate::regex::validate(&regex, &flags, p.span)?;
            patterns.push(ir::Pattern { regex, flags, span: p.span });
        }

        out.push(ir::TokenDef {
            name: def.name.clone(),
            patterns,
            after: def.after.iter().map(|a| crate::meta::cst::unquote(a)).collect(),
            span: def.span,
        });
    }

    Ok(out)
}

/// Split `/re/flags` into its two halves.
///
/// An interpretation, so it happens here rather than in the CST: `src/meta/cst.rs` holds
/// the literal as the author typed it, which is also the only form a generated parser can
/// hand back without a tokeniser that knows what a regex literal is made of.
fn split_pattern(p: &cst::Pattern) -> Result<(String, String)> {
    let delim = p.text.chars().next().expect("a regex literal keeps its delimiter");
    let close = p.text.rfind(delim).expect("a regex literal keeps its closing delimiter");

    let regex = resolve_delim(&p.text[delim.len_utf8()..close], delim);
    let flags = p.text[close + delim.len_utf8()..].to_string();

    for f in flags.chars() {
        if !crate::regex::KNOWN_FLAGS.contains(f) {
            return Err(Diagnostic::new(p.span, format!("unknown regex flag `{f}`"))
                .note(format!("known flags: {}", crate::regex::KNOWN_FLAGS)));
        }
    }
    Ok((regex, flags))
}

/// `\<delim>` inside a regex literal means a literal delimiter, and the regex engine
/// would reject the escape — so the backslash comes off here. Every other escape is the
/// engine's business and passes through untouched.
fn resolve_delim(s: &str, delim: char) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some(n) if n == delim => out.push(delim),
            Some(n) => {
                out.push('\\');
                out.push(n);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Upper-case names denote tokens — the convention `python.gram` documents and uses.
fn is_token_name(name: &str) -> bool {
    name.chars().any(|c| c.is_ascii_alphabetic())
        && name.chars().all(|c| !c.is_ascii_alphabetic() || c.is_ascii_uppercase())
}
