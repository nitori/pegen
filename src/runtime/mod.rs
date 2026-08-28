//! Runtime support for generated Rust parsers.
//!
//! This is the hand-written half of the Rust backend (see `PLAN.md` §8): generated code
//! is fat and target-specific, while this stays thin and is written once. Keeping it
//! small is what makes adding a target cheap, so anything that starts accumulating here
//! should probably be emitted into generated code instead.
//!
//! Scope so far: a generic [`Node`] tree, the memo cache, and a table-driven tokeniser
//! that interprets the token definitions the grammar declares.

use std::collections::HashMap;
use std::fmt;


// ---- tokens -----------------------------------------------------------------

/// There is no built-in token catalog (`PLAN.md` §3): a token type is whatever the
/// grammar declared, identified by its index in [`TokenTable::names`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TokenKind {
    Type(u32),
    /// Punctuation the grammar mentions, matched by text rather than by pattern.
    Literal,
    EndMarker,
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

    /// Match a declared token type by its table index.
    pub fn expect_kind(&mut self, kind: u32) -> Option<Node> {
        if self.peek().kind == TokenKind::Type(kind) { Some(self.advance()) } else { None }
    }

    /// Match the end of input.
    pub fn expect_end(&mut self) -> Option<Node> {
        if self.peek().kind == TokenKind::EndMarker { Some(self.advance()) } else { None }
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
    /// rather than reserved. `kind` is the grammar's identifier token type.
    pub fn expect_soft_keyword(&mut self, kind: u32, text: &str) -> Option<Node> {
        let t = self.peek();
        if t.kind == TokenKind::Type(kind) && t.text == text {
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

/// Everything the generator knows about a grammar's tokens, emitted as data.
///
/// This is Axis A of `PLAN.md` §3: the token definitions live in the grammar file, and
/// the runtime only interprets a table. Nothing here is language-specific.
pub struct TokenTable {
    /// Token type names. A `TokenKind::Type(i)` indexes this.
    pub names: &'static [&'static str],
    /// `(kind, automaton)` in **declaration order**.
    pub patterns: &'static [(u32, Dfa)],
    /// Automata whose matches are discarded — whitespace, comments.
    pub skip: &'static [Dfa],
    /// Punctuation literals the grammar mentions, longest first.
    pub literals: &'static [&'static str],
}

/// A compiled token pattern. `states[0]` is the start state.
///
/// The generator does the regex work and emits this; the runtime never parses a pattern,
/// which is what makes the token definitions portable data rather than a dependency.
pub struct Dfa {
    pub states: &'static [DfaState],
}

pub struct DfaState {
    /// Sorted, non-overlapping `(lo, hi, target)` over bytes.
    pub transitions: &'static [(u8, u8, u32)],
    pub accepting: bool,
}

/// Longest prefix of `s` this automaton accepts, in bytes.
///
/// Byte-oriented: Unicode classes were encoded as UTF-8 byte sequences when the table was
/// built, so this loop matches Unicode without knowing that Unicode exists. The table
/// already encodes leftmost-first, so once a higher-priority thread has matched there are
/// no transitions left to follow and this stops on its own.
pub fn dfa_match(dfa: &Dfa, s: &str) -> Option<usize> {
    let mut state = 0usize;
    let mut last = dfa.states[0].accepting.then_some(0);

    for (i, b) in s.as_bytes().iter().enumerate() {
        let Some(&(_, _, next)) =
            dfa.states[state].transitions.iter().find(|(lo, hi, _)| lo <= b && b <= hi)
        else {
            break;
        };
        state = next as usize;
        if dfa.states[state].accepting {
            last = Some(i + 1);
        }
    }
    last
}

/// Match one token at `pos`. **First match wins**, in this order:
///
/// 1. `skip` patterns, repeatedly, discarding what they match;
/// 2. punctuation literals, longest first, so `**` beats `*`;
/// 3. declared token patterns, in declaration order.
///
/// Ordered choice rather than longest-match, so the tokeniser is as deterministic as the
/// parser and for the same reason. The consequence is that declaration order is
/// semantic: `INT` before `FLOAT` would take the `1` of `1.5` and leave `.5` behind.
pub fn tokenize(source: &str, table: &TokenTable) -> Result<Vec<Token>, ParseError> {
    let mut out = Vec::new();
    let mut pos = 0usize;

    'next: while pos < source.len() {
        loop {
            let mut advanced = false;
            for dfa in table.skip {
                match dfa_match(dfa, &source[pos..]) {
                    Some(n) if n > 0 => {
                        pos += n;
                        advanced = true;
                        break;
                    }
                    _ => {}
                }
            }
            if !advanced || pos >= source.len() {
                break;
            }
        }
        if pos >= source.len() {
            break;
        }

        for lit in table.literals {
            if source[pos..].starts_with(lit) {
                out.push(Token {
                    kind: TokenKind::Literal,
                    text: (*lit).to_string(),
                    start: pos,
                    end: pos + lit.len(),
                });
                pos += lit.len();
                continue 'next;
            }
        }

        for (kind, dfa) in table.patterns {
            match dfa_match(dfa, &source[pos..]) {
                Some(n) if n > 0 => {
                    let end = pos + n;
                    out.push(Token {
                        kind: TokenKind::Type(*kind),
                        text: source[pos..end].to_string(),
                        start: pos,
                        end,
                    });
                    pos = end;
                    continue 'next;
                }
                _ => {}
            }
        }

        let c = source[pos..].chars().next().expect("pos is inside source");
        return Err(ParseError { msg: format!("unexpected character `{c}`"), pos });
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
        // `[A-Za-z]+` and ` +`, by hand — the generator is what normally builds these.
        const LETTERS: &[DfaState] = &[
            DfaState { transitions: &[(b'A', b'Z', 1), (b'a', b'z', 1)], accepting: false },
            DfaState { transitions: &[(b'A', b'Z', 1), (b'a', b'z', 1)], accepting: true },
        ];
        const SPACES: &[DfaState] = &[
            DfaState { transitions: &[(b' ', b' ', 1)], accepting: false },
            DfaState { transitions: &[(b' ', b' ', 1)], accepting: true },
        ];
        const TABLE: TokenTable = TokenTable {
            names: &["NAME"],
            patterns: &[(0, Dfa { states: LETTERS })],
            skip: &[Dfa { states: SPACES }],
            literals: &[],
        };
        let mut s = ParserState::new(tokenize("a b c", &TABLE).unwrap());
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
