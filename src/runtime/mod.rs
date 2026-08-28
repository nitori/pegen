//! Runtime support for generated Rust parsers.
//!
//! This is the hand-written half of the Rust backend (see `PLAN.md` §8): generated code
//! is fat and target-specific, while this stays thin and is written once. Keeping it
//! small is what makes adding a target cheap, so anything that starts accumulating here
//! should probably be emitted into generated code instead.
//!
//! Scope so far: a generic [`Node`] tree and the memo cache. The declarative tokeniser
//! (milestone 3) lands here later.

use std::collections::HashMap;
use std::fmt;

// ---- tokens -----------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TokenKind {
    Name,
    Number,
    String,
    Op,
    EndMarker,
}

impl TokenKind {
    /// Map a grammar-level token name (`NAME`, `NUMBER`, …) to a kind.
    ///
    /// The generator calls this at build time, so a grammar referring to a token this
    /// tokeniser cannot produce — `INDENT`, say — fails at generation rather than
    /// silently never matching.
    pub fn from_grammar_name(name: &str) -> Option<TokenKind> {
        Some(match name {
            "NAME" => TokenKind::Name,
            "NUMBER" => TokenKind::Number,
            "STRING" => TokenKind::String,
            "OP" => TokenKind::Op,
            "ENDMARKER" => TokenKind::EndMarker,
            _ => return None,
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub text: String,
    /// Byte offsets into the source.
    pub start: usize,
    pub end: usize,
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}({})", self.kind, self.text)
    }
}

// ---- parse tree -------------------------------------------------------------

/// A generic parse tree.
///
/// Milestone 2 ignores grammar actions entirely, so every rule produces the same shape.
/// Milestone 4 replaces this with typed AST nodes built by the action DSL, held in an
/// arena and referenced by index (`PLAN.md` §5). Until then the memo deep-clones this
/// tree on every put *and* get, which makes seed-and-grow quadratic.
#[derive(Clone, PartialEq, Eq)]
pub enum Node {
    Rule { name: &'static str, children: Vec<Node> },
    Token(Token),
}

impl Node {
    pub fn rule(name: &'static str, children: Vec<Node>) -> Node {
        Node::Rule { name, children }
    }

    /// Render as an S-expression, which is compact enough to assert on in tests.
    pub fn sexp(&self) -> String {
        match self {
            // ENDMARKER carries no text; name it so the tree stays readable.
            Node::Token(t) if t.text.is_empty() => format!("<{:?}>", t.kind),
            Node::Token(t) => t.text.clone(),
            Node::Rule { name, children } => {
                if children.is_empty() {
                    format!("({name})")
                } else {
                    let inner: Vec<String> = children.iter().map(|c| c.sexp()).collect();
                    format!("({name} {})", inner.join(" "))
                }
            }
        }
    }
}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.sexp())
    }
}

// ---- errors -----------------------------------------------------------------

/// A hard failure: the parse cannot continue.
///
/// Distinct from `Ok(None)`, which means "this alternative did not match, backtrack and
/// try the next". Generated parsers return `Result<Option<Node>, ParseError>` so that `?`
/// propagates hard failures automatically — CPython needs an explicit
/// `if (p->error_indicator)` check at the top of every alternative because C cannot.
///
/// Raised by forced items (`&&e`), and later by milestone 9's diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub msg: String,
    pub pos: usize,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at byte {}", self.msg, self.pos)
    }
}

impl std::error::Error for ParseError {}

pub type PResult = Result<Option<Node>, ParseError>;

// ---- parser state -----------------------------------------------------------

/// The token buffer and cursor, plus the primitive matchers generated code calls.
pub struct ParserState {
    tokens: Vec<Token>,
    pos: usize,
    /// Nesting depth, used only for indenting trace output.
    pub level: usize,
    /// `memo[rule id][pos] = (end position, result)`, grown on demand.
    ///
    /// Indexed by rule, not by position. Position-first would need one map per token,
    /// nearly all holding one or two entries, and an empty `HashMap` still costs 48
    /// bytes — a million tiny tables instead of a handful of large ones. Rules are few
    /// and static, so a grammar that memoises nothing never allocates at all.
    memo: Vec<HashMap<usize, (usize, Option<Node>)>>,
}

impl ParserState {
    pub fn new(tokens: Vec<Token>) -> Self {
        ParserState { tokens, pos: 0, level: 0, memo: Vec::new() }
    }

    /// Look up a memoised result for `rule` at the cursor. An unallocated cache misses.
    fn memo_get(&self, rule: u32) -> Option<(usize, Option<Node>)> {
        self.memo.get(rule as usize)?.get(&self.pos).cloned()
    }

    fn memo_put(&mut self, rule: u32, at: usize, end: usize, res: Option<Node>) {
        let rule = rule as usize;
        if self.memo.len() <= rule {
            self.memo.resize(rule + 1, HashMap::new());
        }
        self.memo[rule].insert(at, (end, res));
    }

    pub fn mark(&self) -> usize {
        self.pos
    }

    pub fn reset(&mut self, pos: usize) {
        self.pos = pos;
    }

    pub fn peek(&self) -> &Token {
        // `tokenize` always appends an EndMarker, so this never runs off the end.
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    fn advance(&mut self) -> Node {
        let t = self.peek().clone();
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
        Node::Token(t)
    }

    /// Match a token by kind, e.g. `NAME`.
    pub fn expect_kind(&mut self, kind: TokenKind) -> Option<Node> {
        if self.peek().kind == kind { Some(self.advance()) } else { None }
    }

    /// Match a hard keyword or punctuation written `'if'` or `'+'` in the grammar.
    pub fn expect_literal(&mut self, text: &str) -> Option<Node> {
        let t = self.peek();
        if t.kind != TokenKind::EndMarker && t.text == text {
            Some(self.advance())
        } else {
            None
        }
    }

    /// Match a soft keyword, written `"type"` — an identifier matched contextually
    /// rather than reserved.
    pub fn expect_soft_keyword(&mut self, text: &str) -> Option<Node> {
        let t = self.peek();
        if t.kind == TokenKind::Name && t.text == text {
            Some(self.advance())
        } else {
            None
        }
    }

    /// Position of the cursor in bytes, for error reporting.
    pub fn byte_pos(&self) -> usize {
        self.peek().start
    }

    /// The hard failure a forced item (`&&e`) raises. `expected` is the grammar's own
    /// rendering of the item, so the message tracks the grammar for free.
    pub fn forced_error(&self, expected: &str) -> ParseError {
        let t = self.peek();
        let found = if t.kind == TokenKind::EndMarker {
            "end of input".to_string()
        } else {
            format!("`{}`", t.text)
        };
        ParseError {
            msg: format!("expected {expected}, found {found}"),
            pos: self.byte_pos(),
        }
    }

    pub fn trace(&self, marker: char, rule: &str, alt: usize, detail: &str) {
        eprintln!(
            "{:width$}{marker} {rule}[{alt}] {detail}",
            "",
            width = self.level * 2
        );
    }
}

// ---- rule decorators --------------------------------------------------------

/// Implemented by every generated parser, so the decorators below can reach the cursor.
///
/// This is the first shard of the backend trait (`PLAN.md` §8), derived from one real
/// target rather than guessed.
pub trait HasState {
    fn state(&self) -> &ParserState;
    fn state_mut(&mut self) -> &mut ParserState;
}

/// Blog-series `@memoize`, as a function taking the undecorated body.
///
/// A decorator needs no macro here: the raw rule is an ordinary `fn` pointer, so the
/// wrapper is one generated line and the loop below is written once for all rules.
pub fn memo<P: HasState>(p: &mut P, id: u32, raw: fn(&mut P) -> PResult) -> PResult {
    let mark = p.state().mark();
    if let Some((end, res)) = p.state().memo_get(id) {
        p.state_mut().reset(end);
        return Ok(res);
    }
    let res = raw(p)?;
    let end = p.state().mark();
    p.state_mut().memo_put(id, mark, end, res.clone());
    Ok(res)
}

/// Blog-series `@memoize_left_rec`: seed the cache with a failure so the recursive call
/// terminates, then re-run the body until it stops consuming more input.
pub fn memo_left_rec<P: HasState>(p: &mut P, id: u32, raw: fn(&mut P) -> PResult) -> PResult {
    let mark = p.state().mark();
    if let Some((end, res)) = p.state().memo_get(id) {
        p.state_mut().reset(end);
        return Ok(res);
    }

    p.state_mut().memo_put(id, mark, mark, None);
    let mut last: Option<Node> = None;
    let mut last_end = mark;
    loop {
        p.state_mut().reset(mark);
        let res = raw(p)?;
        let end = p.state().mark();
        if res.is_none() || end <= last_end {
            break;
        }
        last = res;
        last_end = end;
        p.state_mut().memo_put(id, mark, last_end, last.clone());
    }

    p.state_mut().reset(last_end);
    Ok(last)
}

/// Trace bookkeeping around a rule. Only parsers generated with `--trace` call this.
pub fn traced<P: HasState>(name: &str, p: &mut P, raw: fn(&mut P) -> PResult) -> PResult {
    p.state().trace('>', name, 0, "");
    p.state_mut().level += 1;
    let out = raw(p);
    p.state_mut().level -= 1;
    match &out {
        Ok(Some(_)) => p.state().trace('+', name, 0, "matched"),
        Ok(None) => p.state().trace('-', name, 0, "failed"),
        Err(_) => p.state().trace('!', name, 0, "error"),
    }
    out
}

// ---- tokeniser --------------------------------------------------------------

/// A small hand-written tokeniser, sufficient for the milestone 2 example grammars.
///
/// `literals` is the set of punctuation literals the grammar mentions, longest first, so
/// that `**` is one token rather than two `*`. The generator collects it from the grammar
/// and emits it alongside the parser — without that the tokeniser would need a hardcoded
/// operator table, and would be wrong for any language whose operators differ.
///
/// That is a small preview of milestone 3, which moves the whole token definition into
/// the grammar file. The rest of this function shows why that milestone is needed: a
/// leading `-` is always an operator and never part of a number, which is right for
/// `expr.peg` (`a - 1`) and wrong for JSON (`-1.5`). Which of those a grammar wants is
/// exactly the kind of decision that belongs in the grammar rather than in the generator.
pub fn tokenize(source: &str, literals: &[&str]) -> Result<Vec<Token>, ParseError> {
    let chars: Vec<(usize, char)> = source.char_indices().collect();
    let mut out = Vec::new();
    let mut i = 0;

    let at = |i: usize| chars.get(i).map(|(_, c)| *c);
    let off = |i: usize| {
        chars.get(i).map(|(o, _)| *o).unwrap_or(source.len())
    };

    while i < chars.len() {
        let c = chars[i].1;

        if c.is_whitespace() {
            i += 1;
            continue;
        }

        let start = off(i);

        if c.is_alphabetic() || c == '_' {
            while at(i).is_some_and(|c| c.is_alphanumeric() || c == '_') {
                i += 1;
            }
            out.push(Token {
                kind: TokenKind::Name,
                text: source[start..off(i)].to_string(),
                start,
                end: off(i),
            });
            continue;
        }

        if c.is_ascii_digit() {
            while at(i).is_some_and(|c| c.is_ascii_digit()) {
                i += 1;
            }
            if at(i) == Some('.') && at(i + 1).is_some_and(|c| c.is_ascii_digit()) {
                i += 1;
                while at(i).is_some_and(|c| c.is_ascii_digit()) {
                    i += 1;
                }
            }
            if matches!(at(i), Some('e') | Some('E')) {
                let save = i;
                i += 1;
                if matches!(at(i), Some('+') | Some('-')) {
                    i += 1;
                }
                if at(i).is_some_and(|c| c.is_ascii_digit()) {
                    while at(i).is_some_and(|c| c.is_ascii_digit()) {
                        i += 1;
                    }
                } else {
                    i = save;
                }
            }
            out.push(Token {
                kind: TokenKind::Number,
                text: source[start..off(i)].to_string(),
                start,
                end: off(i),
            });
            continue;
        }

        if c == '"' {
            i += 1;
            loop {
                match at(i) {
                    None => {
                        return Err(ParseError {
                            msg: "unterminated string".into(),
                            pos: start,
                        });
                    }
                    Some('\\') => i += 2,
                    Some('"') => {
                        i += 1;
                        break;
                    }
                    Some(_) => i += 1,
                }
            }
            out.push(Token {
                kind: TokenKind::String,
                text: source[start..off(i)].to_string(),
                start,
                end: off(i),
            });
            continue;
        }

        // Longest-match against the grammar's punctuation, falling back to one character.
        let rest = &source[start..];
        let width = literals
            .iter()
            .find(|lit| rest.starts_with(**lit))
            .map(|lit| lit.chars().count())
            .unwrap_or(1);
        i += width;

        out.push(Token {
            kind: TokenKind::Op,
            text: source[start..off(i)].to_string(),
            start,
            end: off(i),
        });
    }

    out.push(Token {
        kind: TokenKind::EndMarker,
        text: String::new(),
        start: source.len(),
        end: source.len(),
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memo_cache_is_indexed_by_rule_and_grown_on_demand() {
        let mut s = ParserState::new(tokenize("a b c", &[]).unwrap());
        assert!(s.memo.is_empty());

        assert_eq!(s.memo_get(0), None);
        assert!(s.memo.is_empty(), "a lookup must not allocate");

        // Grows to the rule id, never to the input length.
        s.memo_put(1, 0, 4, None);
        assert_eq!(s.memo.len(), 2);
        assert!(s.memo.len() < s.tokens.len());
        assert_eq!(s.memo_get(1), Some((4, None)));

        // A different position under the same rule reuses the one map.
        s.memo_put(1, 2, 5, None);
        assert_eq!(s.memo.len(), 2);
        assert_eq!(s.memo[1].len(), 2);
    }
}
