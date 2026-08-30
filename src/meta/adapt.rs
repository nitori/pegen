//! The generated parser's tree, as the CST the rest of the compiler reads.
//!
//! Two shapes for one grammar, and the seam between them is here. The generated parser
//! hands back an arena of handles with byte-offset spans; everything downstream wants
//! [`cst`]'s owned tree with line-and-column spans, because that is what a diagnostic
//! quotes. Nothing is decided here — every field is carried across unchanged, which is
//! what `the_generated_meta_parser_matches_the_bootstrap` checks.
//!
//! Two things the tree cannot carry, filled in on the way through:
//!
//! * **Line and column.** Computed from the byte offset against an index of line starts.
//! * **An action's tokens.** [`cst::Action`] keeps them so the DSL is read from the same
//!   token stream as everything else; the generated parser keeps only the text, so the
//!   fragment is re-lexed here.

use crate::diag::{Pos, Result, Span};
use crate::meta::cst;
use crate::meta::generated as g;

pub fn parse(source: &str) -> Result<cst::Grammar> {
    let parsed = g::Parser::parse(source).map_err(|e| lift(source, &e))?;
    let mut grammar =
        Adapt { ast: &parsed.ast, lines: Lines::new(source), source }.grammar(parsed.root)?;

    // Actions are only a DSL when there is a declared AST to check them against.
    if !grammar.ast().is_empty() {
        crate::meta::action::parse_all(&mut grammar.rules_mut())?;
    }
    Ok(grammar)
}

/// A runtime `ParseError` carries a byte offset; a `Diagnostic` wants a span.
fn lift(source: &str, e: &crate::runtime::ParseError) -> crate::diag::Diagnostic {
    let at = Lines::new(source).pos(e.pos);
    crate::diag::Diagnostic::new(Span::new(at, at), e.msg.clone())
}

/// Byte offset to line and column, for a source read once.
struct Lines<'a> {
    source: &'a str,
    /// Byte offset of the start of each line.
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    fn new(source: &'a str) -> Lines<'a> {
        let mut starts = vec![0];
        starts.extend(source.match_indices('\n').map(|(i, _)| i + 1));
        Lines { source, starts }
    }

    /// Columns count characters, not the bytes the offsets are in: a caret placed by byte
    /// lands past its target once anything above U+007F precedes it on the line.
    fn pos(&self, offset: usize) -> Pos {
        let line = self.starts.partition_point(|&s| s <= offset).max(1);
        let start = self.starts[line - 1];
        Pos {
            offset,
            line: line as u32,
            col: self.source[start..offset].chars().count() as u32 + 1,
        }
    }

    fn span(&self, s: crate::runtime::Span) -> Span {
        Span::new(self.pos(s.start), self.pos(s.end))
    }
}

struct Adapt<'a> {
    ast: &'a g::Ast,
    lines: Lines<'a>,
    source: &'a str,
}

impl Adapt<'_> {
    fn grammar(&self, root: g::GrammarRef) -> Result<cst::Grammar> {
        let n = &self.ast[root];
        Ok(cst::Grammar {
            source: self.source.to_string(),
            metas: n.metas.iter().map(|m| self.meta(*m)).collect(),
            sections: n
                .sections
                .iter()
                .map(|s| self.section(*s))
                .collect::<Result<Vec<_>>>()?,
            span: self.lines.span(n.span),
        })
    }

    fn meta(&self, r: g::MetaRef) -> cst::Meta {
        let n = &self.ast[r];
        cst::Meta {
            name: n.name.clone(),
            value: n.value.map(|v| match &self.ast[v].kind {
                g::MetaValueKind::MetaName { text } => cst::MetaValue::MetaName(text.clone()),
                g::MetaValueKind::MetaStr { text } => cst::MetaValue::MetaStr(text.clone()),
            }),
            span: self.lines.span(n.span),
        }
    }

    fn section(&self, r: g::SectionRef) -> Result<cst::Section> {
        Ok(match &self.ast[r].kind {
            g::SectionKind::Lexer { entries } => {
                cst::Section::Lexer(entries.iter().map(|e| self.lexer_entry(*e)).collect())
            }
            g::SectionKind::Ast { decls } => {
                cst::Section::Ast(decls.iter().map(|d| self.ast_decl(*d)).collect())
            }
            g::SectionKind::Rules { rule } => cst::Section::Rules(self.rule(*rule)?),
        })
    }

    fn lexer_entry(&self, r: g::LexerEntryRef) -> cst::LexerEntry {
        let n = &self.ast[r];
        let span = self.lines.span(n.span);
        match &n.kind {
            g::LexerEntryKind::Indents { dialect } => {
                cst::LexerEntry::Indents { dialect: dialect.clone(), span }
            }
            g::LexerEntryKind::Strings { dialect } => {
                cst::LexerEntry::Strings { dialect: dialect.clone(), span }
            }
            g::LexerEntryKind::Brackets { text } => {
                cst::LexerEntry::Brackets { text: text.clone(), span }
            }
            g::LexerEntryKind::Tokens { defs } => {
                cst::LexerEntry::Tokens(defs.iter().map(|d| self.token_def(*d)).collect())
            }
        }
    }

    fn token_def(&self, r: g::TokenDefRef) -> cst::TokenDef {
        let n = &self.ast[r];
        cst::TokenDef {
            name: n.name.clone(),
            patterns: n
                .patterns
                .iter()
                .map(|p| {
                    let p = &self.ast[*p];
                    cst::Pattern { text: p.text.clone(), span: self.lines.span(p.span) }
                })
                .collect(),
            after: n.after.clone(),
            span: self.lines.span(n.span),
        }
    }

    fn ast_decl(&self, r: g::AstDeclRef) -> cst::AstDecl {
        let n = &self.ast[r];
        cst::AstDecl {
            name: n.name.clone(),
            variants: n
                .variants
                .iter()
                .map(|v| {
                    let v = &self.ast[*v];
                    cst::Variant {
                        name: v.name.clone(),
                        fields: v.fields.iter().map(|f| self.field(*f)).collect(),
                        span: self.lines.span(v.span),
                    }
                })
                .collect(),
            span: self.lines.span(n.span),
        }
    }

    fn field(&self, r: g::FieldRef) -> cst::Field {
        let n = &self.ast[r];
        let t = &self.ast[n.ty];
        cst::Field {
            ty: cst::TypeExpr {
                name: t.name.clone(),
                card: match t.card {
                    g::Card::One => cst::Card::One,
                    g::Card::Many => cst::Card::Many,
                    g::Card::Opt => cst::Card::Opt,
                },
                span: self.lines.span(t.span),
            },
            name: n.name.clone(),
            span: self.lines.span(n.span),
        }
    }

    fn rule(&self, r: g::RuleRef) -> Result<cst::Rule> {
        let n = &self.ast[r];
        let span = self.lines.span(n.span);
        Ok(cst::Rule {
            name: n.name.clone(),
            ty: n.ty.as_ref().map(|t| cst::Annotation { text: t.clone(), span }),
            flags: n.flags.clone(),
            alts: n
                .alts
                .iter()
                .map(|a| self.alt(*a))
                .collect::<Result<Vec<_>>>()?,
            span,
        })
    }

    fn alt(&self, r: g::AltRef) -> Result<cst::Alt> {
        let n = &self.ast[r];
        let span = self.lines.span(n.span);
        // The action is a node of its own, so it carries the span the DSL parser needs
        // to report through — the alternative's would point at the wrong place.
        let action = match n.action {
            None => None,
            Some(r) => {
                let a = &self.ast[r];
                Some(cst::Action {
                    toks: action_tokens(&a.text)?,
                    text: a.text.clone(),
                    expr: None,
                    span: self.lines.span(a.span),
                })
            }
        };
        Ok(cst::Alt {
            items: n
                .items
                .iter()
                .map(|i| self.named_item(*i))
                .collect::<Result<Vec<_>>>()?,
            action,
            span,
        })
    }

    fn named_item(&self, r: g::NamedItemRef) -> Result<cst::NamedItem> {
        let n = &self.ast[r];
        let span = self.lines.span(n.span);
        Ok(cst::NamedItem {
            name: n.name.clone(),
            ty: n.ty.as_ref().map(|t| cst::Annotation { text: t.clone(), span }),
            item: self.item(n.item)?,
            span,
        })
    }

    fn item(&self, r: g::ItemRef) -> Result<cst::Item> {
        Ok(match &self.ast[r].kind {
            g::ItemKind::Optional { atom } => cst::Item::Optional(self.atom(*atom)?),
            g::ItemKind::OptGroup { alts } => cst::Item::OptGroup(self.alts(alts)?),
            g::ItemKind::Repeat0 { atom } => cst::Item::Repeat0(self.atom(*atom)?),
            g::ItemKind::Repeat1 { atom } => cst::Item::Repeat1(self.atom(*atom)?),
            g::ItemKind::Gather { sep, node } => {
                cst::Item::Gather { sep: self.atom(*sep)?, node: self.atom(*node)? }
            }
            g::ItemKind::Forced { atom } => cst::Item::Forced(self.atom(*atom)?),
            g::ItemKind::Lookahead { positive, atom } => {
                cst::Item::Lookahead { positive: *positive, atom: self.atom(*atom)? }
            }
            g::ItemKind::Cut => cst::Item::Cut,
            g::ItemKind::Plain { atom } => cst::Item::Plain(self.atom(*atom)?),
        })
    }

    fn atom(&self, r: g::AtomRef) -> Result<cst::Atom> {
        let n = &self.ast[r];
        Ok(cst::Atom {
            kind: match &n.kind {
                g::AtomKind::Group { alts } => cst::AtomKind::Group(self.alts(alts)?),
                g::AtomKind::Name { id } => cst::AtomKind::Name(id.clone()),
                g::AtomKind::Literal { text } => cst::AtomKind::Literal { text: text.clone() },
            },
            span: self.lines.span(n.span),
        })
    }

    fn alts(&self, alts: &[g::AltRef]) -> Result<Vec<cst::Alt>> {
        alts.iter().map(|a| self.alt(*a)).collect()
    }
}

/// Re-lex an action body, which the generated parser hands back as text.
///
/// Inside its own braces, as it sits in the file: the lexer suppresses newlines while a
/// bracket is open, so a multi-line action read bare would gain NEWLINE and INDENT tokens
/// that the same action never has when read in place.
fn action_tokens(text: &str) -> Result<Vec<crate::meta::token::Token>> {
    let toks = crate::meta::lexer::lex(&format!("{{{text}}}"))?;
    let close = toks
        .iter()
        .rposition(|t| t.is_op("}"))
        .expect("the closing brace was just added");
    Ok(toks[1..close].to_vec())
}
