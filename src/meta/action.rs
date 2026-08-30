//! Parser for the action DSL — the `{ … }` body of an alternative.
//!
//! A total expression language: construction, lists, projection and defaulting, and
//! nothing else. No statements, no arithmetic, no calls except the builtins. See
//! `PLAN.md` §4 for why.
//!
//! It runs over the tokens the grammar lexer already produced for the action body, so
//! `'{'` inside a string literal and multi-line actions are already handled.

use crate::diag::{Diagnostic, Result, Span};
use crate::meta::cst::{Alt, Arg, Atom, AtomKind, Expr, ExprKind, Item, Rule};
use crate::meta::cst::unquote;
use crate::meta::token::{TokKind, Token};

/// Parse one action body. `span` covers the braces, for errors on an empty body.
pub fn parse(toks: &[Token], span: Span) -> Result<Expr> {
    let mut p = P { toks, pos: 0, span };
    let e = p.expr()?;
    if let Some(t) = p.peek() {
        return Err(Diagnostic::new(t.span, format!("unexpected `{}` after the action", t.text)));
    }
    Ok(e)
}

struct P<'a> {
    toks: &'a [Token],
    pos: usize,
    span: Span,
}

impl<'a> P<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.toks.get(self.pos)
    }

    fn at_op(&self, s: &str) -> bool {
        self.peek().is_some_and(|t| t.is_op(s))
    }

    /// True for two adjacent single-character operators, e.g. `++`. Adjacency is checked
    /// by offset so `a + + b` is not silently a concatenation.
    fn at_op2(&self, a: &str, b: &str) -> bool {
        match (self.toks.get(self.pos), self.toks.get(self.pos + 1)) {
            (Some(x), Some(y)) => {
                x.is_op(a) && y.is_op(b) && x.span.end.offset == y.span.start.offset
            }
            _ => false,
        }
    }

    fn eat_op2(&mut self, a: &str, b: &str) -> bool {
        if self.at_op2(a, b) {
            self.pos += 2;
            true
        } else {
            false
        }
    }

    fn bump(&mut self) -> &'a Token {
        let t = &self.toks[self.pos];
        self.pos += 1;
        t
    }

    fn expect_op(&mut self, s: &str) -> Result<&'a Token> {
        if self.at_op(s) {
            Ok(self.bump())
        } else {
            Err(self.err(&format!("expected `{s}`")))
        }
    }

    fn expect_name(&mut self) -> Result<&'a Token> {
        match self.peek() {
            Some(t) if t.kind == TokKind::Name => Ok(self.bump()),
            _ => Err(self.err("expected a name")),
        }
    }

    fn err(&self, msg: &str) -> Diagnostic {
        match self.peek() {
            Some(t) => Diagnostic::new(t.span, format!("{msg}, found `{}`", t.text)),
            None => Diagnostic::new(self.span, format!("{msg}, found the end of the action")),
        }
    }

    fn prev_span(&self) -> Span {
        self.toks[self.pos.saturating_sub(1)].span
    }

    // ---- expressions, loosest binding first -----------------------------------

    fn expr(&mut self) -> Result<Expr> {
        self.default_expr()
    }

    /// `a ?? b`
    fn default_expr(&mut self) -> Result<Expr> {
        let mut lhs = self.concat()?;
        while self.eat_op2("?", "?") {
            let rhs = self.concat()?;
            let span = lhs.span.to(rhs.span);
            lhs = Expr { kind: ExprKind::Default(Box::new(lhs), Box::new(rhs)), span };
        }
        Ok(lhs)
    }

    /// `a ++ b`
    fn concat(&mut self) -> Result<Expr> {
        let mut lhs = self.cons()?;
        while self.eat_op2("+", "+") {
            let rhs = self.cons()?;
            let span = lhs.span.to(rhs.span);
            lhs = Expr { kind: ExprKind::Concat(Box::new(lhs), Box::new(rhs)), span };
        }
        Ok(lhs)
    }

    /// `a :: b`, right-associative — the tail of a cons is itself a list.
    fn cons(&mut self) -> Result<Expr> {
        let lhs = self.postfix()?;
        if self.eat_op2(":", ":") {
            let rhs = self.cons()?;
            let span = lhs.span.to(rhs.span);
            return Ok(Expr { kind: ExprKind::Cons(Box::new(lhs), Box::new(rhs)), span });
        }
        Ok(lhs)
    }

    /// `a.field` and `a.[field]`
    fn postfix(&mut self) -> Result<Expr> {
        let mut e = self.primary()?;
        while self.at_op(".") {
            let base = e.span;
            self.bump();
            let kind = if self.at_op("[") {
                self.bump();
                let f = self.expect_name()?.text.clone();
                self.expect_op("]")?;
                ExprKind::Project { base: Box::new(e), field: f }
            } else {
                let f = self.expect_name()?.text.clone();
                ExprKind::Attr { base: Box::new(e), name: f }
            };
            e = Expr { kind, span: base.to(self.prev_span()) };
        }
        Ok(e)
    }

    fn primary(&mut self) -> Result<Expr> {
        let t = match self.peek() {
            Some(t) => t,
            None => return Err(Diagnostic::new(self.span, "the action is empty")),
        };
        let start = t.span;

        match t.kind {
            TokKind::Name => {
                let name = self.bump().text.clone();
                if name == "true" || name == "false" {
                    return Ok(Expr { kind: ExprKind::Bool(name == "true"), span: start });
                }
                if self.at_op("(") {
                    let args = self.args()?;
                    let span = start.to(self.prev_span());
                    return Ok(Expr { kind: ExprKind::Apply { name, args }, span });
                }
                Ok(Expr { kind: ExprKind::Var(name), span: start })
            }
            TokKind::Number => {
                let text = self.bump().text.clone();
                Ok(Expr { kind: ExprKind::Number(text), span: start })
            }
            TokKind::String => {
                let text = self.bump().text.clone();
                Ok(Expr { kind: ExprKind::Str(unquote(&text)), span: start })
            }
            TokKind::Op if t.text == "[" => {
                self.bump();
                let mut items = Vec::new();
                if !self.at_op("]") {
                    loop {
                        items.push(self.expr()?);
                        if !self.at_op(",") {
                            break;
                        }
                        self.bump();
                    }
                }
                self.expect_op("]")?;
                let span = start.to(self.prev_span());
                Ok(Expr { kind: ExprKind::List(items), span })
            }
            TokKind::Op if t.text == "(" => {
                self.bump();
                let inner = self.expr()?;
                self.expect_op(")")?;
                Ok(inner)
            }
            _ => Err(self.err("expected an expression")),
        }
    }

    /// `'(' ')' | '(' ','.(NAME ':' expr | expr)+ ')'`
    ///
    /// Named and positional arguments are both parsed here; which is legal depends on
    /// whether the name turns out to be a constructor or a builtin, which only the
    /// checker knows.
    fn args(&mut self) -> Result<Vec<Arg>> {
        self.expect_op("(")?;
        let mut out = Vec::new();
        if !self.at_op(")") {
            loop {
                out.push(self.arg()?);
                if !self.at_op(",") {
                    break;
                }
                self.bump();
            }
        }
        self.expect_op(")")?;
        Ok(out)
    }

    fn arg(&mut self) -> Result<Arg> {
        let start = self.peek().map(|t| t.span).unwrap_or(self.span);

        // `name: value`, but not `a :: b`, which is a positional cons.
        let named = matches!(self.peek(), Some(t) if t.kind == TokKind::Name)
            && self.toks.get(self.pos + 1).is_some_and(|t| t.is_op(":"))
            && !self.at_op2_at(self.pos + 1, ":", ":");

        let name = if named {
            let n = self.bump().text.clone();
            self.bump(); // `:`
            Some(n)
        } else {
            None
        };

        let value = self.expr()?;
        Ok(Arg { name, span: start.to(value.span), value })
    }

    fn at_op2_at(&self, pos: usize, a: &str, b: &str) -> bool {
        match (self.toks.get(pos), self.toks.get(pos + 1)) {
            (Some(x), Some(y)) => {
                x.is_op(a) && y.is_op(b) && x.span.end.offset == y.span.start.offset
            }
            _ => false,
        }
    }
}

/// Read every action in a grammar as a DSL expression.
///
/// Only called when the grammar declares an `ast { … }` block: without one an action may
/// hold anything the target understands, and re-reading it would be wrong.
pub fn parse_all(rules: &mut [&mut Rule]) -> Result<()> {
    fn walk(alts: &mut [Alt]) -> Result<()> {
        for alt in alts {
            if let Some(action) = &mut alt.action {
                action.expr = Some(crate::meta::action::parse(&action.toks, action.span)?);
            }
            for item in &mut alt.items {
                walk_item(&mut item.item)?;
            }
        }
        Ok(())
    }

    fn walk_item(item: &mut Item) -> Result<()> {
        match item {
            Item::OptGroup(alts) => walk(alts),
            Item::Optional(a) | Item::Repeat0(a) | Item::Repeat1(a) | Item::Forced(a) => walk_atom(a),
            Item::Lookahead { atom, .. } => walk_atom(atom),
            Item::Gather { sep, node } => {
                walk_atom(sep)?;
                walk_atom(node)
            }
            Item::Plain(a) => walk_atom(a),
            Item::Cut => Ok(()),
        }
    }

    fn walk_atom(atom: &mut Atom) -> Result<()> {
        match &mut atom.kind {
            AtomKind::Group(alts) => walk(alts),
            _ => Ok(()),
        }
    }

    for rule in rules {
        walk(&mut rule.alts)?;
    }
    Ok(())
}
