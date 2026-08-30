//! Runtime support for generated Rust parsers — the hand-written half of the backend
//! (`PLAN.md` §8).
//!
//! Keeping it thin is what makes adding a target cheap, so anything that starts
//! accumulating here probably belongs in generated code instead.
//!
//! Nothing here knows what a rule returns: typed arena nodes and [`Node`] are both just
//! `T` to the decorators below.

use std::collections::HashMap;
use std::fmt;

/// What generated code expects of this file. Every parser pegen emits checks it, so a
/// runtime left behind by an upgrade says so at once instead of failing later at whatever
/// it happens to be missing.
///
/// Bump it whenever generated code starts relying on something a previous runtime does
/// not have. `runtime/python/pegen_runtime.py` declares the same number, and
/// `the_runtimes_agree_on_their_version` is what keeps the two together.
pub const RUNTIME_VERSION: u32 = 1;

// ---- spans ------------------------------------------------------------------

/// Attached to every AST node automatically, from the first and last token an
/// alternative consumed; never written by hand (`PLAN.md` §4).
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl fmt::Debug for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.start, self.end)
    }
}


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
    /// What the text stands for once its escapes are resolved, when the token's type
    /// declares a string dialect. `None` means the match is its own value.
    pub cooked: Option<String>,
    /// Byte offsets into the source.
    pub start: usize,
    pub end: usize,
}

impl Token {
    /// What an action sees: the resolved text for a cooked type, the raw match otherwise.
    pub fn value(&self) -> &str {
        self.cooked.as_deref().unwrap_or(&self.text)
    }

    pub fn span(&self) -> Span {
        Span { start: self.start, end: self.end }
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}({})", self.kind, self.text)
    }
}

// ---- parse tree -------------------------------------------------------------

/// A generic parse tree, for a grammar that declares no `ast { … }` block: with nothing
/// declared, every rule produces the same shape and actions are ignored.
///
/// Carries a cost the arena does not: the memo deep-clones the tree on every put *and*
/// get, which makes seed-and-grow quadratic (`PLAN.md` §5).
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

// ---- dumping a typed tree ---------------------------------------------------
//
// The leaves the generated `Ast::dump_*` routines bottom out in. Here rather than in
// generated code so that escaping is agreed once per target rather than once per
// grammar; the counterparts in `runtime/python` must produce identical text. Format in
// `src/backend/dump.rs`.

/// A string, quoted and escaped.
pub fn dump_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn dump_int(i: i64) -> String {
    i.to_string()
}

/// Shortest text that round-trips, which is what Python's `repr` gives too.
pub fn dump_float(f: f64) -> String {
    format!("{f:?}")
}

pub fn dump_bool(b: bool) -> String {
    match b {
        true => "true".to_string(),
        false => "false".to_string(),
    }
}

/// A token, as its matched text. The kind is not printed: two backends agree on the
/// text they matched, and the numbering of declared types is the generator's business.
pub fn dump_token(t: &Token) -> String {
    dump_str(&t.text)
}

/// The canonical dump re-indented for reading, breaking only inside non-empty lists:
/// everything else on a line is what one node is made of, and splitting it buys nothing.
///
/// A pass over finished text rather than a second rendering path, so no target can indent
/// differently from another — the agreement is inherited from the form they already share.
pub fn pretty(text: &str, indent: usize) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut stack = Vec::new();
    let mut level = 0usize;
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push('"');
                while let Some(c) = chars.next() {
                    out.push(c);
                    match c {
                        '\\' => out.extend(chars.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '[' if chars.peek() == Some(&']') => {
                chars.next();
                out.push_str("[]");
            }
            '[' => {
                stack.push(true);
                level += 1;
                out.push('[');
                newline(&mut out, indent, level);
            }
            ']' => {
                stack.pop();
                level = level.saturating_sub(1);
                newline(&mut out, indent, level);
                out.push(']');
            }
            '(' => {
                stack.push(false);
                out.push('(');
            }
            ')' => {
                stack.pop();
                out.push(')');
            }
            ' ' if stack.last() == Some(&true) => newline(&mut out, indent, level),
            c => out.push(c),
        }
    }
    out
}

fn newline(out: &mut String, indent: usize, level: usize) {
    out.push('\n');
    out.extend(std::iter::repeat_n(' ', indent * level));
}

// ---- errors -----------------------------------------------------------------

/// A hard failure, distinct from `Ok(None)` — "this alternative did not match, try the
/// next". The nested `Result<Option<_>, _>` is what lets `?` propagate one automatically,
/// where CPython needs an `if (p->error_indicator)` at the top of every alternative.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub msg: String,
    /// The byte offset, which is what the parser actually knows; [`Location`] is a view of
    /// it, derived once rather than carried on every token to be read for one.
    pub pos: usize,
    /// Filled in wherever the source is in hand. The escape decoders raise with an offset
    /// and nothing else, so `tokenize` locates what comes back from them.
    pub at: Option<Location>,
}

/// 1-based line and column, and the line itself so an error can draw its own caret.
///
/// Columns count characters rather than bytes — what a reader counts, and what CPython's
/// `SyntaxError.offset` reports, so a tab is one column like anything else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub line: u32,
    pub col: u32,
    /// Without its line ending.
    pub text: String,
}

impl Location {
    pub fn of(source: &str, pos: usize) -> Location {
        let mut pos = pos.min(source.len());
        while !source.is_char_boundary(pos) {
            pos -= 1;
        }
        let start = source[..pos].rfind('\n').map_or(0, |i| i + 1);
        let end = source[start..].find('\n').map_or(source.len(), |i| start + i);
        Location {
            line: source[..start].matches('\n').count() as u32 + 1,
            col: source[start..pos].chars().count() as u32 + 1,
            text: source[start..end].trim_end_matches('\r').to_string(),
        }
    }
}

impl ParseError {
    pub fn new(msg: impl Into<String>, pos: usize) -> ParseError {
        ParseError { msg: msg.into(), pos, at: None }
    }

    pub fn locate(mut self, source: &str) -> ParseError {
        self.at = Some(Location::of(source, self.pos));
        self
    }

    /// With the offending line and a caret under it, the way the generator reports a bad
    /// grammar. One line when the error was never located.
    pub fn render(&self) -> String {
        let Some(at) = &self.at else {
            return self.to_string();
        };
        // Expanded in the caret's padding too, so the two stay aligned whatever the
        // terminal would have done with a tab.
        let expand = |s: String| s.replace('\t', "    ");
        let pad = " ".repeat(at.line.to_string().len());
        let prefix: String = at.text.chars().take(at.col.saturating_sub(1) as usize).collect();
        format!(
            "{self}\n{pad} |\n{} | {}\n{pad} | {}^",
            at.line,
            expand(at.text.clone()),
            expand(prefix).replace(|c: char| c != ' ', " ")
        )
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.at {
            Some(at) => write!(f, "{} at {}:{}", self.msg, at.line, at.col),
            None => write!(f, "{} at byte {}", self.msg, self.pos),
        }
    }
}

impl std::error::Error for ParseError {}

/// What every generated rule function returns. `T` is the rule's own declared type, or
/// [`Node`] when the grammar declares no AST.
pub type PResult<T> = Result<Option<T>, ParseError>;

/// One rule's memo cache: `position → (end position, result)`.
///
/// Rule-first rather than position-first, which would need one map per token, nearly all
/// holding an entry or two — and an empty `HashMap` still costs 48 bytes. A rule that is
/// not memoised has no map at all.
pub type MemoCache<T> = HashMap<usize, (usize, Option<T>)>;

// ---- parser state -----------------------------------------------------------

/// The token buffer and cursor, plus the primitive matchers generated code calls.
pub struct ParserState {
    /// Kept so an action can ask for the text it matched, which no reconstruction from
    /// tokens can recover — the spacing an author wrote is part of what it means.
    source: String,
    tokens: Vec<Token>,
    pos: usize,
    /// Nesting depth, used only for indenting trace output.
    pub level: usize,
    /// Whether `(error)` rules may run (`PLAN.md` §6.2). Off for the first pass, so a
    /// rule that exists only to diagnose bad input cannot reject good input.
    pub error_rules_enabled: bool,
    /// The furthest token the cursor reached, which is the best guess at where a parse
    /// went wrong when no `(error)` rule has anything more specific to say.
    pub furthest_token: usize,
}

impl ParserState {
    pub fn new(source: &str, tokens: Vec<Token>) -> Self {
        ParserState {
            source: source.to_string(),
            tokens,
            pos: 0,
            level: 0,
            error_rules_enabled: false,
            furthest_token: 0,
        }
    }

    /// The source an alternative matched, from the span the parser computed for it.
    pub fn raw(&self, span: Span) -> &str {
        &self.source[span.start..span.end]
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

    /// Where every node's span comes from: the alternative's start mark and the cursor
    /// at the point it succeeded, so no grammar ever writes one.
    pub fn span_from(&self, mark: usize) -> Span {
        let last = self.tokens.len() - 1;
        let start = self.tokens[mark.min(last)].start;
        let end = if self.pos > mark { self.tokens[self.pos - 1].end } else { start };
        Span { start, end }
    }

    fn advance(&mut self) -> Token {
        let t = self.peek().clone();
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
        self.furthest_token = self.furthest_token.max(self.pos);
        t
    }

    /// Where the first pass ran out of input, for when nothing more specific is known.
    pub fn furthest_pos(&self) -> usize {
        self.tokens[self.furthest_token.min(self.tokens.len() - 1)].start
    }

    /// Fail the whole parse with a diagnosis, from an `(error)` rule's action.
    pub fn raise<T>(&self, msg: String, pos: usize) -> PResult<T> {
        Err(ParseError::new(msg, pos).locate(&self.source))
    }

    /// Match a declared token type by its table index.
    pub fn expect_kind(&mut self, kind: u32) -> Option<Token> {
        if self.peek().kind == TokenKind::Type(kind) { Some(self.advance()) } else { None }
    }

    /// Match the end of input.
    pub fn expect_end(&mut self) -> Option<Token> {
        if self.peek().kind == TokenKind::EndMarker { Some(self.advance()) } else { None }
    }

    /// Match a hard keyword or punctuation written `'if'` or `'+'` in the grammar.
    pub fn expect_literal(&mut self, text: &str) -> Option<Token> {
        let t = self.peek();
        if t.kind != TokenKind::EndMarker && t.text == text {
            Some(self.advance())
        } else {
            None
        }
    }

    /// Match a soft keyword, written `"type"` — an identifier matched contextually
    /// rather than reserved. `kind` is the grammar's identifier token type.
    pub fn expect_soft_keyword(&mut self, kind: u32, text: &str) -> Option<Token> {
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
        ParseError::new(format!("expected {expected}, found {found}"), self.byte_pos())
            .locate(&self.source)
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
pub trait HasState {
    fn state(&self) -> &ParserState;
    fn state_mut(&mut self) -> &mut ParserState;
}

/// Blog-series `@memoize`, as a function taking the undecorated body — no macro needed,
/// since the raw rule is an ordinary `fn` pointer.
///
/// `cache` must be passed in rather than looked up by rule id, because each rule's
/// results have that rule's own type.
pub fn memo<P: HasState, T: Clone>(
    p: &mut P,
    cache: fn(&mut P) -> &mut MemoCache<T>,
    raw: fn(&mut P) -> PResult<T>,
) -> PResult<T> {
    let mark = p.state().mark();
    if let Some((end, res)) = cache(p).get(&mark).cloned() {
        p.state_mut().reset(end);
        return Ok(res);
    }
    let res = raw(p)?;
    let end = p.state().mark();
    cache(p).insert(mark, (end, res.clone()));
    Ok(res)
}

/// Blog-series `@memoize_left_rec`: seed the cache with a failure so the recursive call
/// terminates, then re-run the body until it stops consuming more input.
pub fn memo_left_rec<P: HasState, T: Clone>(
    p: &mut P,
    cache: fn(&mut P) -> &mut MemoCache<T>,
    raw: fn(&mut P) -> PResult<T>,
) -> PResult<T> {
    let mark = p.state().mark();
    if let Some((end, res)) = cache(p).get(&mark).cloned() {
        p.state_mut().reset(end);
        return Ok(res);
    }

    cache(p).insert(mark, (mark, None));
    let mut last: Option<T> = None;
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
        cache(p).insert(mark, (last_end, last.clone()));
    }

    p.state_mut().reset(last_end);
    Ok(last)
}

/// Trace bookkeeping around a rule. Only parsers generated with `--trace` call this.
pub fn traced<P: HasState, T>(
    name: &str,
    p: &mut P,
    raw: fn(&mut P) -> PResult<T>,
) -> PResult<T> {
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

/// Everything the generator knows about a grammar's tokens, emitted as data — Axis A of
/// `PLAN.md` §3, so nothing here is language-specific.
pub struct TokenTable {
    /// Token type names. A `TokenKind::Type(i)` indexes this.
    pub names: &'static [&'static str],
    /// `(kind, automaton)` in **declaration order**.
    pub patterns: &'static [(u32, Dfa)],
    /// Automata whose matches are discarded — whitespace, comments.
    pub skip: &'static [Dfa],
    /// Punctuation literals the grammar mentions, longest first.
    pub literals: &'static [&'static str],
    /// Axis B (`PLAN.md` §3): the stateful part, which is an algorithm rather than data
    /// and so is hand-written below rather than interpreted from a table.
    pub layout: Option<Layout>,
    /// Delimiter pairs whose nesting depth suppresses layout.
    pub brackets: &'static [(char, char)],
    /// `(token kind, escapes)` for the types a string dialect supplied.
    pub cook: &'static [(u32, Cook)],
    /// `(token kind, texts the preceding token may have had)`. Lookbehind rather than a
    /// mode, which is all a regex-or-divide distinction needs.
    pub after: &'static [(u32, &'static [&'static str])],
}

/// What a string dialect resolves, as parameters rather than code, so a second dialect
/// in the family is a different table and not a second algorithm (`tokenizer.md` §5).
pub struct Cook {
    /// `\<c>` and what it stands for.
    pub simple: &'static [(char, char)],
    /// `\uXXXX`, with surrogate pairs combined into one scalar.
    pub hex4: bool,
}

/// What `layout` emits, and the column arithmetic it runs on.
pub struct Layout {
    pub tab: u32,
    pub newline: u32,
    pub indent: u32,
    pub dedent: u32,
}

/// A compiled token pattern, `states[0]` being the start. The runtime never parses a
/// pattern, which is what makes token definitions portable data rather than a dependency.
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
///
/// With `layout` declared this also maintains an indent stack (Axis B). That half is an
/// algorithm rather than a table, so it is written by hand here and, identically, in
/// every other target's runtime — the differential harness is what holds them together.
pub fn tokenize(source: &str, table: &TokenTable) -> Result<Vec<Token>, ParseError> {
    scan(source, table).map_err(|e| e.locate(source))
}

/// The scan proper. Split out only so that one `map_err` above covers every way it can
/// fail, the escape decoders included — they see a token's text and an offset, never the
/// source a line and column are counted in.
fn scan(source: &str, table: &TokenTable) -> Result<Vec<Token>, ParseError> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut indents: Vec<u32> = vec![0];
    // Open delimiters, kept rather than counted so an unclosed one can be named.
    let mut open: Vec<char> = Vec::new();
    let mut at_line_start = table.layout.is_some();

    'next: while pos < source.len() {
        if let Some(layout) = &table.layout
            && open.is_empty()
            && at_line_start
        {
            let (next, started) = line_start(source, table, layout, &mut indents, &mut out, pos)?;
            pos = next;
            at_line_start = !started;
            continue;
        }

        pos = skip(source, table, pos);
        if pos >= source.len() {
            break;
        }

        // `layout` owns the newline; a `skip` pattern matching one is refused at
        // codegen, so reaching here means the line really has ended. Inside brackets it
        // is not significant, which is what lets a construct span lines.
        if let Some(layout) = &table.layout
            && source.as_bytes()[pos] == b'\n'
        {
            if open.is_empty() {
                out.push(Token {
                    kind: TokenKind::Type(layout.newline),
                    text: String::new(),
                    cooked: None,
                    start: pos,
                    end: pos + 1,
                });
                at_line_start = true;
            }
            pos += 1;
            continue;
        }

        // A guarded type is tried ahead of the literals, because its guard exists to say
        // that here this character is not the operator it usually spells.
        let mut hit = first_match(table, &source[pos..], &out, true);

        if hit.is_none() {
            for lit in table.literals {
                if source[pos..].starts_with(lit) {
                    out.push(Token {
                        kind: TokenKind::Literal,
                        text: (*lit).to_string(),
                        cooked: None,
                        start: pos,
                        end: pos + lit.len(),
                    });
                    pos += lit.len();
                    track_brackets(table, lit, &mut open);
                    continue 'next;
                }
            }
            hit = first_match(table, &source[pos..], &out, false);
        }

        if let Some((kind, n)) = hit {
            let end = pos + n;
            let text = source[pos..end].to_string();
            track_brackets(table, &text, &mut open);
            let cooked = match table.cook.iter().find(|(k, _)| *k == kind) {
                Some((_, c)) => Some(cook(&text, c, pos)?),
                None => None,
            };
            out.push(Token { kind: TokenKind::Type(kind), text, cooked, start: pos, end });
            pos = end;
            continue 'next;
        }

        let c = source[pos..].chars().next().expect("pos is inside source");
        return Err(ParseError::new(format!("unexpected character `{c}`"), pos));
    }

    if let Some(delim) = open.first() {
        return Err(ParseError::new(format!("unclosed `{delim}`"), source.len()));
    }

    // Close the final logical line, then unwind the indent stack.
    if let Some(layout) = &table.layout {
        if !at_line_start {
            out.push(Token {
                kind: TokenKind::Type(layout.newline),
                text: String::new(),
                cooked: None,
                start: source.len(),
                end: source.len(),
            });
        }
        while indents.len() > 1 {
            indents.pop();
            out.push(Token {
                kind: TokenKind::Type(layout.dedent),
                text: String::new(),
                cooked: None,
                start: source.len(),
                end: source.len(),
            });
        }
    }

    out.push(Token {
        kind: TokenKind::EndMarker,
        text: String::new(),
        cooked: None,
        start: source.len(),
        end: source.len(),
    });
    Ok(out)
}

/// Run the discard patterns until none of them matches.
fn skip(source: &str, table: &TokenTable, mut pos: usize) -> usize {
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
            return pos;
        }
    }
}

/// Measure one line's indentation and emit whatever the change calls for.
///
/// A blank or comment-only line produces nothing at all — no `NEWLINE`, no change to the
/// stack — which is why the skip patterns run *after* the indentation is measured.
///
/// Returns whether a line actually began. Running out of input while skipping blank
/// lines means none did, and the caller must not treat the file as mid-line.
fn line_start(
    source: &str,
    table: &TokenTable,
    layout: &Layout,
    indents: &mut Vec<u32>,
    out: &mut Vec<Token>,
    start: usize,
) -> Result<(usize, bool), ParseError> {
    let mut pos = start;
    let mut width: u32;
    loop {
        width = 0;
        while let Some(&b) = source.as_bytes().get(pos) {
            match b {
                b' ' => width += 1,
                b'\t' => width = (width / layout.tab + 1) * layout.tab,
                b'\r' => {}
                _ => break,
            }
            pos += 1;
        }

        pos = skip(source, table, pos);
        match source.as_bytes().get(pos) {
            // The line held nothing but space, or a comment: it never happened, so go
            // round again rather than letting its indentation count.
            Some(b'\n') => pos += 1,
            None => return Ok((pos, false)),
            _ => break,
        }
    }

    let current = *indents.last().expect("the stack starts with 0 and is never emptied");
    if width > current {
        indents.push(width);
        out.push(Token {
            kind: TokenKind::Type(layout.indent),
            text: String::new(),
            cooked: None,
            start: pos,
            end: pos,
        });
    } else if width < current {
        while *indents.last().expect("0 is never popped") > width {
            indents.pop();
            out.push(Token {
                kind: TokenKind::Type(layout.dedent),
                text: String::new(),
                cooked: None,
                start: pos,
                end: pos,
            });
        }
        if *indents.last().expect("0 is never popped") != width {
            return Err(ParseError::new(
                "unindent does not match any outer indentation level",
                pos,
            ));
        }
    }
    Ok((pos, true))
}

/// The first pattern that matches at the cursor, among either the guarded types or the
/// unguarded ones. A guarded type is offered only directly after one of the texts it
/// names, which is what keeps `/` from starting a regex where a division could stand.
fn first_match(
    table: &TokenTable,
    rest: &str,
    out: &[Token],
    guarded: bool,
) -> Option<(u32, usize)> {
    for (kind, dfa) in table.patterns {
        let after = table.after.iter().find(|(k, _)| k == kind).map(|(_, t)| *t);
        if after.is_some() != guarded {
            continue;
        }
        if let Some(texts) = after
            && !out.last().is_some_and(|p| texts.contains(&p.text.as_str()))
        {
            continue;
        }
        if let Some(n) = dfa_match(dfa, rest)
            && n > 0
        {
            return Some((*kind, n));
        }
    }
    None
}

/// Resolve a quoted match into the value an action sees. The delimiters are stripped
/// unconditionally: the dialect supplies the pattern that matched them, so a cooked
/// token always carries exactly one on each side.
fn cook(text: &str, c: &Cook, at: usize) -> Result<String, ParseError> {
    let inner = &text[1..text.len() - 1];
    let b = inner.as_bytes();
    let mut out = String::with_capacity(inner.len());
    let mut i = 0;

    while i < b.len() {
        if b[i] != b'\\' {
            let ch = inner[i..].chars().next().expect("i is on a char boundary");
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }

        let pos = at + 1 + i;
        let Some(esc) = inner[i + 1..].chars().next() else {
            return Err(ParseError::new("string ends in a backslash", pos));
        };
        i += 1 + esc.len_utf8();

        if let Some((_, to)) = c.simple.iter().find(|(from, _)| *from == esc) {
            out.push(*to);
            continue;
        }
        if c.hex4 && esc == 'u' {
            out.push(scalar(b, &mut i, pos)?);
            continue;
        }
        return Err(ParseError::new(format!("unknown escape `\\{esc}`"), pos));
    }
    Ok(out)
}

/// One `\uXXXX`, joining a surrogate pair into the scalar it encodes. Rejecting a lone
/// surrogate is what keeps the result a valid string in every target.
fn scalar(b: &[u8], i: &mut usize, pos: usize) -> Result<char, ParseError> {
    let hi = hex4(b, i, pos)?;
    let value = if (0xD800..0xDC00).contains(&hi) {
        if b.get(*i) != Some(&b'\\') || b.get(*i + 1) != Some(&b'u') {
            return Err(ParseError::new("unpaired surrogate escape", pos));
        }
        *i += 2;
        let lo = hex4(b, i, pos)?;
        if !(0xDC00..0xE000).contains(&lo) {
            return Err(ParseError::new("unpaired surrogate escape", pos));
        }
        0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
    } else if (0xDC00..0xE000).contains(&hi) {
        return Err(ParseError::new("unpaired surrogate escape", pos));
    } else {
        hi
    };
    char::from_u32(value)
        .ok_or_else(|| ParseError::new("escape is not a character", pos))
}

fn hex4(b: &[u8], i: &mut usize, pos: usize) -> Result<u32, ParseError> {
    let mut v = 0;
    for _ in 0..4 {
        let d = b
            .get(*i)
            .map(|c| *c as char)
            .and_then(|c| c.to_digit(16))
            .ok_or_else(|| ParseError::new("`\\u` needs four hexadecimal digits", pos))?;
        v = v * 16 + d;
        *i += 1;
    }
    Ok(v)
}

/// Follow the nesting depth, which is what suppresses layout inside a bracketed
/// construct. A stray closer is left for the parser to complain about.
fn track_brackets(table: &TokenTable, text: &str, open: &mut Vec<char>) {
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return;
    };
    for (o, close) in table.brackets {
        if c == *o {
            open.push(c);
            return;
        }
        if c == *close {
            if open.last() == Some(o) {
                open.pop();
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(text: &str, start: usize) -> Token {
        Token {
            kind: TokenKind::Literal,
            text: text.to_string(),
            cooked: None,
            start,
            end: start + text.len(),
        }
    }

    /// The smallest thing the decorators accept: a cursor, one cache, and a rule body.
    struct P {
        s: ParserState,
        cache: MemoCache<usize>,
        calls: usize,
    }

    impl HasState for P {
        fn state(&self) -> &ParserState {
            &self.s
        }
        fn state_mut(&mut self) -> &mut ParserState {
            &mut self.s
        }
    }

    impl P {
        fn new() -> P {
            let tokens = vec![
                tok("ab", 0),
                tok("cde", 3),
                Token {
                    kind: TokenKind::EndMarker,
                    text: String::new(),
                    cooked: None,
                    start: 6,
                    end: 6,
                },
            ];
            P { s: ParserState::new("a b c", tokens), cache: MemoCache::new(), calls: 0 }
        }

        fn cache(&mut self) -> &mut MemoCache<usize> {
            &mut self.cache
        }

        /// Consumes one token and reports how many times it has run.
        fn body(&mut self) -> PResult<usize> {
            self.calls += 1;
            self.s.reset(self.s.mark() + 1);
            Ok(Some(self.calls))
        }
    }

    #[test]
    fn a_memo_hit_replays_the_result_and_the_cursor_without_rerunning() {
        let mut p = P::new();

        assert_eq!(memo(&mut p, P::cache, P::body).unwrap(), Some(1));
        assert_eq!(p.s.mark(), 1, "the body consumed a token");

        // Same position again: the body must not run, and the cursor must land where it
        // did the first time.
        p.s.reset(0);
        assert_eq!(memo(&mut p, P::cache, P::body).unwrap(), Some(1));
        assert_eq!(p.calls, 1, "a hit re-ran the body");
        assert_eq!(p.s.mark(), 1);

        // A different position is a miss, and shares the one map.
        assert_eq!(memo(&mut p, P::cache, P::body).unwrap(), Some(2));
        assert_eq!(p.cache.len(), 2);
    }

    #[test]
    fn a_span_covers_from_the_mark_to_the_last_token_consumed() {
        let mut p = P::new();
        let mark = p.s.mark();

        // Nothing consumed yet: an empty span at the cursor, not a backwards one.
        assert_eq!(p.s.span_from(mark), Span { start: 0, end: 0 });

        p.s.reset(2);
        assert_eq!(p.s.span_from(mark), Span { start: 0, end: 6 });
    }
}
