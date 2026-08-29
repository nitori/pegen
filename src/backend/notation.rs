//! Rendering a rule back as grammar notation, for the comments generated code carries.
//!
//! Target-independent: the output is the grammar's own syntax, not any target's, so
//! every backend wants the same string. A reader comparing generated code against the
//! grammar should not have to chase a `_loop0_N` to find out what it was.

use crate::ir::{Alt, Ir, Item, ItemKind, Rule, RuleKind};

pub struct Notation<'a> {
    pub ir: &'a Ir,
}

impl<'a> Notation<'a> {
    pub fn new(ir: &'a Ir) -> Self {
        Notation { ir }
    }

    /// A short rendering of an alternative, for the comment above its code.
    ///
    /// A declared alternative is **quoted from the grammar file**, because that is the
    /// one rendering guaranteed to match what the author wrote. Reconstructing it from
    /// the desugared items cannot: `[args]` and `args?` are the same thing by the time a
    /// backend sees them, so the brackets are already gone.
    pub fn alt(&self, rule: &Rule, alt: &Alt) -> String {
        if rule.kind == RuleKind::Declared
            && let Some(text) = self.quote(alt)
        {
            return text;
        }
        // A synthetic rule has no source of its own — its span covers the construct it
        // was lifted out of, not this alternative — so rebuild it from the items.
        self.items(alt)
    }

    /// The alternative as written, minus its action, on one line.
    fn quote(&self, alt: &Alt) -> Option<String> {
        let end = match &alt.action {
            Some(a) => a.span.start.offset,
            None => alt.span.end.offset,
        };
        let text = self.ir.source.get(alt.span.start.offset..end)?;
        // An alternative may be spread over several lines when a group is; the comment
        // is one line either way.
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        (!text.is_empty()).then_some(text)
    }

    /// An alternative rebuilt from its desugared items, for the rules nobody wrote.
    pub fn items(&self, alt: &Alt) -> String {
        alt.items
            .iter()
            .map(|i| self.item(i))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn item(&self, item: &Item) -> String {
        let body = self.kind(&item.kind);
        match &item.name {
            Some(n) => format!("{n}={body}"),
            None => body,
        }
    }

    /// One item on its own — also what a forced item's error message names.
    pub fn kind(&self, kind: &ItemKind) -> String {
        match kind {
            ItemKind::Rule(id) => self.rule(self.ir.rule(*id)),
            ItemKind::Token(t) => t.clone(),
            ItemKind::Keyword(k) => format!("'{k}'"),
            ItemKind::SoftKeyword(k) => format!("\"{k}\""),
            // `[ … ]` and `x?` are the same thing after desugaring, so the bracket form
            // is used where it survived as a group and `?` where it did not.
            ItemKind::Optional(i) => match i.as_ref() {
                ItemKind::Rule(id) if self.ir.rule(*id).kind == RuleKind::Tmp => {
                    format!("[{}]", self.alts(self.ir.rule(*id)))
                }
                other => format!("{}?", self.kind(other)),
            },
            ItemKind::Lookahead { positive, inner } => {
                format!("{}{}", if *positive { '&' } else { '!' }, self.kind(inner))
            }
            ItemKind::Forced(i) => format!("&&{}", self.kind(i)),
            ItemKind::Cut => "~".into(),
        }
    }

    /// A reference to a rule: its name if the grammar wrote it, otherwise the construct
    /// the desugarer replaced.
    fn rule(&self, rule: &Rule) -> String {
        match rule.kind {
            RuleKind::Declared => rule.name.clone(),
            RuleKind::Loop0 => format!("{}*", self.element(rule)),
            RuleKind::Loop1 => format!("{}+", self.element(rule)),
            RuleKind::Gather => self.gather(rule),
            RuleKind::Tmp => format!("({})", self.alts(rule)),
        }
    }

    /// What a loop repeats. More than one item only happens for a gather's inner loop,
    /// which `gather` unpacks instead.
    fn element(&self, rule: &Rule) -> String {
        match rule.alts[0].items.as_slice() {
            [one] => self.kind(&one.kind),
            _ => format!("({})", self.items(&rule.alts[0])),
        }
    }

    /// `s.e+`, reassembled from `_gather_N: e _loop0_M` and `_loop0_M: s e`.
    fn gather(&self, rule: &Rule) -> String {
        let [node, rest] = rule.alts[0].items.as_slice() else {
            return rule.name.clone();
        };
        let ItemKind::Rule(loop_id) = rest.kind else {
            return rule.name.clone();
        };
        let [sep, _] = self.ir.rule(loop_id).alts[0].items.as_slice() else {
            return rule.name.clone();
        };
        format!("{}.{}+", self.kind(&sep.kind), self.kind(&node.kind))
    }

    fn alts(&self, rule: &Rule) -> String {
        rule.alts
            .iter()
            .map(|a| self.items(a))
            .collect::<Vec<_>>()
            .join(" | ")
    }
}
