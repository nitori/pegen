//! Hand-written recursive-descent parser for grammar files.
//!
//! This is the bootstrap parser, and it is written to be thrown away: it mirrors
//! `grammar/meta.peg` rule-for-rule and uses the same `mark`/`reset` discipline that
//! generated parsers use, so milestone 8 can replace it with generated code without
//! touching the CST or anything downstream.
//!
//! It accepts the **full** PEP 617 surface — including `~`, `&&`, `s.e+`, rule flags and
//! type annotations — even where later stages do not yet implement the semantics.
//! Unimplemented constructs must fail at codegen, never here.

use crate::diag::{Diagnostic, Result, Span};
use crate::meta::cst::*;
use crate::meta::lexer;
use crate::meta::token::{TokKind, Token};

/// Rule flags the front end recognises. `error` marks a rule that exists only to
/// diagnose bad input; it is a flag rather than a name convention so a grammar cannot
/// opt into it by accident.
pub const KNOWN_FLAGS: &[&str] = &["memo", "error"];

/// Regex flags a token pattern may carry; the set is owned by the regex module, which
/// is what actually has to honour them.
pub use crate::regex::KNOWN_FLAGS as KNOWN_REGEX_FLAGS;

pub fn parse(source: &str) -> Result<Grammar> {
    let tokens = lexer::lex(source)?;
    Parser { toks: tokens, pos: 0, source }.grammar()
}

struct Parser<'a> {
    toks: Vec<Token>,
    pos: usize,
    source: &'a str,
}

impl<'a> Parser<'a> {
    // ---- token plumbing -------------------------------------------------------

    fn mark(&self) -> usize {
        self.pos
    }

    fn reset(&mut self, pos: usize) {
        self.pos = pos;
    }

    fn peek(&self) -> &Token {
        // The lexer always terminates with EndMarker, so this cannot run off the end.
        &self.toks[self.pos.min(self.toks.len() - 1)]
    }

    fn at(&self, kind: TokKind) -> bool {
        self.peek().kind == kind
    }

    fn at_op(&self, s: &str) -> bool {
        self.peek().is_op(s)
    }

    fn peek_at(&self, n: usize) -> &Token {
        &self.toks[(self.pos + n).min(self.toks.len() - 1)]
    }

    fn at_name(&self, s: &str) -> bool {
        self.peek().kind == TokKind::Name && self.peek().text == s
    }

    fn bump(&mut self) -> Token {
        let t = self.peek().clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }

    fn eat_op(&mut self, s: &str) -> bool {
        if self.at_op(s) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn eat(&mut self, kind: TokKind) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect_op(&mut self, s: &str) -> Result<Token> {
        if self.at_op(s) {
            Ok(self.bump())
        } else {
            Err(self.err(&format!("expected `{s}`")))
        }
    }

    fn expect(&mut self, kind: TokKind) -> Result<Token> {
        if self.at(kind) {
            Ok(self.bump())
        } else {
            Err(self.err(&format!("expected {kind:?}")))
        }
    }

    fn err(&self, msg: &str) -> Diagnostic {
        let t = self.peek();
        let found = match t.kind {
            TokKind::Newline => "end of line".to_string(),
            TokKind::Indent => "indent".to_string(),
            TokKind::Dedent => "dedent".to_string(),
            TokKind::EndMarker => "end of file".to_string(),
            _ => format!("`{}`", t.text),
        };
        Diagnostic::new(t.span, format!("{msg}, found {found}"))
    }

    // ---- grammar --------------------------------------------------------------

    /// `start: metas? rules ENDMARKER`
    fn grammar(&mut self) -> Result<Grammar> {
        let start = self.peek().span;

        let mut metas = Vec::new();
        while self.at_op("@") {
            metas.push(self.meta()?);
        }

        let mut tokens = Vec::new();
        let mut ast = Vec::new();
        let mut rules = Vec::new();
        while !self.at(TokKind::EndMarker) {
            // Stray NEWLINEs between rules are harmless.
            if self.eat(TokKind::Newline) {
                continue;
            }
            // `tokens` and `ast` are not reserved: only the following `{` makes either a
            // block, so a grammar may still have rules with those names.
            if self.at_name("tokens") && self.peek_at(1).is_op("{") {
                tokens.extend(self.token_block()?);
                continue;
            }
            if self.at_name("ast") && self.peek_at(1).is_op("{") {
                ast.extend(self.ast_block()?);
                continue;
            }
            rules.push(self.rule()?);
        }

        if rules.is_empty() {
            return Err(Diagnostic::new(start, "grammar contains no rules"));
        }

        // Actions are only a DSL when there is a declared AST to check them against.
        if !ast.is_empty() {
            parse_actions(&mut rules)?;
        }

        let end = self.peek().span;
        Ok(Grammar { source: self.source.to_string(), metas, tokens, ast, rules, span: start.to(end) })
    }

    /// ```text
    /// ast_block: "ast" "{" ast_decl+ "}" NEWLINE
    /// ast_decl:  NAME "=" "|".variant+
    /// variant:   NAME fields? | fields
    /// fields:    "(" ",".field* ")"
    /// field:     NAME ("*" | "?")? NAME
    /// ```
    ///
    /// Self-delimiting like `token_block`, and for the same reason: braces suppress
    /// layout, so a declaration ends where the next `NAME =` begins.
    fn ast_block(&mut self) -> Result<Vec<AstDecl>> {
        let open = self.bump().span; // `ast`
        self.expect_op("{")?;

        let mut decls = Vec::new();
        while !self.at_op("}") {
            if self.at(TokKind::EndMarker) {
                return Err(Diagnostic::new(open, "unterminated `ast` block"));
            }
            decls.push(self.ast_decl()?);
        }

        self.expect_op("}")?;
        self.eat(TokKind::Newline);

        if decls.is_empty() {
            return Err(Diagnostic::new(open, "`ast` block is empty"));
        }
        Ok(decls)
    }

    fn ast_decl(&mut self) -> Result<AstDecl> {
        let name = self.expect(TokKind::Name)?;
        self.expect_op("=")?;

        let mut variants = vec![self.variant(&name.text)?];
        while self.eat_op("|") {
            variants.push(self.variant(&name.text)?);
        }

        let span = name.span.to(variants.last().expect("at least one variant").span);
        Ok(AstDecl { name: name.text, variants, span })
    }

    fn variant(&mut self, owner: &str) -> Result<Variant> {
        let start = self.peek().span;

        // `Name = (fields)` — a product, whose single variant takes the type's own name.
        if self.at_op("(") {
            let fields = self.field_list()?;
            let span = start.to(self.prev_span());
            return Ok(Variant { name: owner.to_string(), fields, span });
        }

        let name = self.expect(TokKind::Name)?;
        let fields = if self.at_op("(") { self.field_list()? } else { Vec::new() };
        Ok(Variant { name: name.text, fields, span: start.to(self.prev_span()) })
    }

    fn field_list(&mut self) -> Result<Vec<Field>> {
        self.expect_op("(")?;
        let mut out = Vec::new();
        if !self.at_op(")") {
            loop {
                out.push(self.field()?);
                if !self.eat_op(",") {
                    break;
                }
            }
        }
        self.expect_op(")")?;
        Ok(out)
    }

    fn field(&mut self) -> Result<Field> {
        let ty = self.type_expr()?;
        let name = self.expect(TokKind::Name)?;
        Ok(Field { span: ty.span.to(name.span), ty, name: name.text })
    }

    fn type_expr(&mut self) -> Result<TypeExpr> {
        let name = self.expect(TokKind::Name)?;
        let (card, end) = if self.at_op("*") {
            (Card::Many, self.bump().span)
        } else if self.at_op("?") {
            (Card::Opt, self.bump().span)
        } else {
            (Card::One, name.span)
        };
        Ok(TypeExpr { name: name.text, card, span: name.span.to(end) })
    }

    /// ```text
    /// token_block: "tokens" "{" token_def+ "}" NEWLINE
    /// token_def:   NAME "=" "|".regex+
    /// ```
    ///
    /// Braces suppress layout in this lexer — the same reason action bodies can span
    /// lines — so definitions carry no NEWLINE. They do not need one: a definition ends
    /// where the next `NAME =` begins, which also lets a short block sit on one line.
    fn token_block(&mut self) -> Result<Vec<TokenDef>> {
        let open = self.bump().span; // `tokens`
        self.expect_op("{")?;

        let mut defs = Vec::new();
        while !self.at_op("}") {
            if self.at(TokKind::EndMarker) {
                return Err(Diagnostic::new(open, "unterminated `tokens` block"));
            }
            defs.push(self.token_def()?);
        }

        self.expect_op("}")?;
        self.eat(TokKind::Newline);

        if defs.is_empty() {
            return Err(Diagnostic::new(open, "`tokens` block is empty"));
        }
        Ok(defs)
    }

    fn token_def(&mut self) -> Result<TokenDef> {
        let name = self.expect(TokKind::Name)?;
        self.expect_op("=")?;

        let mut patterns = vec![self.pattern()?];
        while self.eat_op("|") {
            patterns.push(self.pattern()?);
        }

        let span = name.span.to(patterns.last().expect("at least one pattern").span);
        Ok(TokenDef { name: name.text, patterns, span })
    }

    /// A `Regex` token, split into its pattern and trailing flags.
    fn pattern(&mut self) -> Result<Pattern> {
        if !self.at(TokKind::Regex) {
            return Err(self.err("expected a regex literal"));
        }
        let tok = self.bump();
        let delim = tok.text.chars().next().expect("lexer keeps the delimiter");
        let close = tok.text.rfind(delim).expect("lexer keeps the closing delimiter");

        let regex = tok.text[delim.len_utf8()..close].to_string();
        let flags = tok.text[close + delim.len_utf8()..].to_string();

        for f in flags.chars() {
            if !KNOWN_REGEX_FLAGS.contains(f) {
                return Err(Diagnostic::new(
                    tok.span,
                    format!("unknown regex flag `{f}`"),
                )
                .note(format!("known flags: {KNOWN_REGEX_FLAGS}")));
            }
        }

        Ok(Pattern { regex, flags, span: tok.span })
    }

    /// `meta: "@" NAME NEWLINE | "@" NAME NAME NEWLINE | "@" NAME STRING NEWLINE`
    fn meta(&mut self) -> Result<Meta> {
        let at = self.expect_op("@")?;
        let name = self.expect(TokKind::Name)?;

        let value = match self.peek().kind {
            TokKind::Name => Some(MetaValue::Name(self.bump().text)),
            TokKind::String => {
                let t = self.bump();
                Some(MetaValue::String(unquote(&t.text)))
            }
            _ => None,
        };

        let nl = self.expect(TokKind::Newline)?;
        Ok(Meta { name: name.text, value, span: at.span.to(nl.span) })
    }

    /// ```text
    /// rule:
    ///     | rulename flags? ":" alts NEWLINE INDENT more_alts DEDENT
    ///     | rulename flags? ":" NEWLINE INDENT more_alts DEDENT
    ///     | rulename flags? ":" alts NEWLINE
    /// ```
    fn rule(&mut self) -> Result<Rule> {
        let start = self.peek().span;

        let name_tok = self.expect(TokKind::Name)?;
        let ty = if self.at_op("[") { Some(self.annotation()?) } else { None };
        let flags = if self.at_op("(") { self.flags()? } else { Vec::new() };
        self.expect_op(":")?;

        let mut alts = Vec::new();
        if !self.at(TokKind::Newline) {
            alts = self.alts()?;
        }
        self.expect(TokKind::Newline)?;

        // Continuation alternatives on following indented lines.
        if self.at(TokKind::Indent) {
            self.bump();
            alts.extend(self.more_alts()?);
            self.expect(TokKind::Dedent)?;
        }

        if alts.is_empty() {
            return Err(Diagnostic::new(
                name_tok.span,
                format!("rule `{}` has no alternatives", name_tok.text),
            ));
        }

        let end = alts.last().unwrap().span;
        Ok(Rule { name: name_tok.text, ty, flags, alts, span: start.to(end) })
    }

    /// `flags: '(' ','.flag+ ')'`
    ///
    /// Names are checked: a typo'd flag would otherwise silently not apply.
    fn flags(&mut self) -> Result<Vec<String>> {
        self.expect_op("(")?;
        let mut out = Vec::new();
        loop {
            let tok = self.expect(TokKind::Name)?;
            if !KNOWN_FLAGS.contains(&tok.text.as_str()) {
                return Err(Diagnostic::new(
                    tok.span,
                    format!("unknown rule flag `{}`", tok.text),
                )
                .note(format!("known flags: {}", KNOWN_FLAGS.join(", "))));
            }
            out.push(tok.text);
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_op(")")?;
        Ok(out)
    }

    /// `more_alts: ("|" alts NEWLINE)+`
    fn more_alts(&mut self) -> Result<Vec<Alt>> {
        let mut out = Vec::new();
        while self.at_op("|") {
            self.bump();
            out.extend(self.alts()?);
            self.expect(TokKind::Newline)?;
        }
        if out.is_empty() {
            return Err(self.err("expected `|`"));
        }
        Ok(out)
    }

    /// `alts: '|'.alt+`
    fn alts(&mut self) -> Result<Vec<Alt>> {
        let mut out = vec![self.alt()?];
        while self.at_op("|") {
            self.bump();
            out.push(self.alt()?);
        }
        Ok(out)
    }

    /// `alt: items '$'? action?`
    fn alt(&mut self) -> Result<Alt> {
        let start = self.peek().span;
        let mut items = self.items()?;

        // `$` is shorthand for a trailing ENDMARKER.
        if self.at_op("$") {
            let t = self.bump();
            items.push(NamedItem {
                name: None,
                ty: None,
                item: Item::Plain(Atom {
                    kind: AtomKind::Name("ENDMARKER".into()),
                    span: t.span,
                }),
                span: t.span,
            });
        }

        let action = if self.at_op("{") { Some(self.action()?) } else { None };
        let end = action
            .as_ref()
            .map(|a| a.span)
            .or_else(|| items.last().map(|i| i.span))
            .unwrap_or(start);

        Ok(Alt { items, action, span: start.to(end) })
    }

    /// `items: named_item+`
    fn items(&mut self) -> Result<Vec<NamedItem>> {
        let mut out = Vec::new();
        while self.starts_item() {
            out.push(self.named_item()?);
        }
        if out.is_empty() {
            return Err(self.err("expected an item"));
        }
        Ok(out)
    }

    /// Whether the current token can begin an item.
    fn starts_item(&self) -> bool {
        let t = self.peek();
        match t.kind {
            TokKind::Name | TokKind::String => true,
            TokKind::Op => matches!(t.text.as_str(), "(" | "[" | "&" | "!" | "~"),
            _ => false,
        }
    }

    /// ```text
    /// named_item:
    ///     | NAME annotation? '=' ~ item
    ///     | item
    ///     | forced_atom
    ///     | lookahead
    /// ```
    fn named_item(&mut self) -> Result<NamedItem> {
        let start = self.peek().span;

        // Try the `name=` / `name[type]=` form, backtracking if there is no `=`.
        if self.at(TokKind::Name) {
            let mark = self.mark();
            let name = self.bump().text;
            let ty = if self.at_op("[") { self.annotation().ok() } else { None };
            if self.eat_op("=") {
                let item = self.item()?;
                let end = self.prev_span();
                return Ok(NamedItem { name: Some(name), ty, item, span: start.to(end) });
            }
            self.reset(mark);
        }

        // `&&atom` — two `&` tokens, as in CPython's metagrammar.
        if self.at_op("&") && self.toks.get(self.pos + 1).is_some_and(|t| t.is_op("&")) {
            self.bump();
            self.bump();
            let atom = self.atom()?;
            let end = self.prev_span();
            return Ok(NamedItem {
                name: None,
                ty: None,
                item: Item::Forced(atom),
                span: start.to(end),
            });
        }

        if self.at_op("&") || self.at_op("!") {
            let positive = self.peek().text == "&";
            self.bump();
            let atom = self.atom()?;
            let end = self.prev_span();
            return Ok(NamedItem {
                name: None,
                ty: None,
                item: Item::Lookahead { positive, atom },
                span: start.to(end),
            });
        }

        if self.at_op("~") {
            let t = self.bump();
            return Ok(NamedItem { name: None, ty: None, item: Item::Cut, span: t.span });
        }

        let item = self.item()?;
        let end = self.prev_span();
        Ok(NamedItem { name: None, ty: None, item, span: start.to(end) })
    }

    /// ```text
    /// item:
    ///     | '[' ~ alts ']'
    ///     | atom '?' | atom '*' | atom '+'
    ///     | sep=atom '.' node=atom '+'
    ///     | atom
    /// ```
    fn item(&mut self) -> Result<Item> {
        if self.at_op("[") {
            self.bump();
            let alts = self.alts()?;
            self.expect_op("]")?;
            return Ok(Item::OptGroup(alts));
        }

        let atom = self.atom()?;

        if self.eat_op("?") {
            return Ok(Item::Opt(atom));
        }
        if self.eat_op("*") {
            return Ok(Item::Repeat0(atom));
        }
        if self.eat_op("+") {
            return Ok(Item::Repeat1(atom));
        }
        if self.at_op(".") {
            self.bump();
            let node = self.atom()?;
            self.expect_op("+")?;
            return Ok(Item::Gather { sep: atom, node });
        }
        Ok(Item::Plain(atom))
    }

    /// `atom: '(' ~ alts ')' | NAME | STRING`
    fn atom(&mut self) -> Result<Atom> {
        let t = self.peek().clone();
        match t.kind {
            TokKind::Op if t.text == "(" => {
                self.bump();
                let alts = self.alts()?;
                let close = self.expect_op(")")?;
                Ok(Atom { kind: AtomKind::Group(alts), span: t.span.to(close.span) })
            }
            TokKind::Name => {
                self.bump();
                Ok(Atom { kind: AtomKind::Name(t.text.clone()), span: t.span })
            }
            TokKind::String => {
                self.bump();
                // Double quotes mark a soft keyword, single quotes a hard one.
                let soft = t.text.starts_with('"');
                Ok(Atom {
                    kind: AtomKind::Literal { value: unquote(&t.text), soft },
                    span: t.span,
                })
            }
            _ => Err(self.err("expected a rule name, token name, literal or `(`")),
        }
    }

    /// `annotation: '[' target_atoms ']'` — captured verbatim.
    fn annotation(&mut self) -> Result<Annotation> {
        let (text, span, _) = self.balanced("[", "]")?;
        Ok(Annotation { text, span })
    }

    /// `action: '{' target_atoms '}'` — captured verbatim. `expr` is filled in later,
    /// once the whole file has been read and it is known whether an AST was declared.
    fn action(&mut self) -> Result<Action> {
        let (text, span, toks) = self.balanced("{", "}")?;
        Ok(Action { text, toks, expr: None, span })
    }

    /// Consume a bracketed region, returning the raw source between the delimiters and
    /// the tokens it was made of.
    ///
    /// Depth is counted over *tokens*, so brackets appearing inside string literals in
    /// an action body do not confuse the matcher. The text is taken as a source slice
    /// rather than re-assembled from tokens, which preserves the author's formatting;
    /// the tokens come back alongside it so the action DSL is parsed from the same
    /// stream as everything else rather than re-lexed.
    fn balanced(&mut self, open: &str, close: &str) -> Result<(String, Span, Vec<Token>)> {
        let open_tok = self.expect_op(open)?;
        let text_start = open_tok.span.end.offset;
        let tok_start = self.pos;

        let mut depth = 1usize;
        loop {
            let t = self.peek().clone();
            match t.kind {
                TokKind::EndMarker => {
                    return Err(Diagnostic::new(
                        open_tok.span,
                        format!("unclosed `{open}`"),
                    ));
                }
                TokKind::Op => {
                    if matches!(t.text.as_str(), "(" | "[" | "{") {
                        depth += 1;
                    } else if matches!(t.text.as_str(), ")" | "]" | "}") {
                        depth -= 1;
                        if depth == 0 {
                            if t.text != close {
                                return Err(Diagnostic::new(
                                    t.span,
                                    format!("expected `{close}`, found `{}`", t.text),
                                ));
                            }
                            let inner = self.toks[tok_start..self.pos].to_vec();
                            self.bump();
                            let text = self.source[text_start..t.span.start.offset].trim();
                            return Ok((text.to_string(), open_tok.span.to(t.span), inner));
                        }
                    }
                    self.bump();
                }
                _ => {
                    self.bump();
                }
            }
        }
    }

    /// Span of the token just consumed.
    fn prev_span(&self) -> Span {
        self.toks[self.pos.saturating_sub(1)].span
    }
}

/// Parse every action body as the action DSL, including those in nested groups.
fn parse_actions(rules: &mut [Rule]) -> Result<()> {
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
            Item::Opt(a) | Item::Repeat0(a) | Item::Repeat1(a) | Item::Forced(a) => walk_atom(a),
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

/// Strip quotes from a literal and resolve backslash escapes.
pub(crate) fn unquote(raw: &str) -> String {
    let body = if raw.len() >= 6 && (raw.starts_with("'''") || raw.starts_with("\"\"\"")) {
        &raw[3..raw.len() - 3]
    } else if raw.len() >= 2 {
        &raw[1..raw.len() - 1]
    } else {
        raw
    };

    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('0') => out.push('\0'),
            Some('\\') => out.push('\\'),
            Some('\'') => out.push('\''),
            Some('"') => out.push('"'),
            Some('\n') => {}
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}
