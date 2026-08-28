//! Tokeniser for grammar files.
//!
//! This is hand-written on purpose — it is the bootstrap. Milestone 3 replaces it with a
//! generated, declarative tokeniser; until then it implements the two structural modes
//! that the grammar-file language needs (see `PLAN.md` §3, Axis B):
//!
//! * `layout`   — INDENT / DEDENT / NEWLINE, because multi-line alternatives are
//!                indentation-delimited (`rule:` NEWLINE INDENT `| alt` ... DEDENT).
//! * `brackets` — newlines are not significant inside `(`, `[` or `{`, so actions may
//!                span lines.

use crate::diag::{Diagnostic, Pos, Result, Span};
use crate::meta::token::{TokKind, Token};

const TAB_WIDTH: u32 = 8;

pub struct Lexer {
    chars: Vec<(usize, char)>,
    idx: usize,
    line: u32,
    col: u32,
    /// Indentation stack, always non-empty and starting with 0.
    indents: Vec<u32>,
    /// Nesting depth of `(`, `[`, `{`. Newlines are ignored while this is non-zero.
    depth: u32,
    /// True when nothing has been emitted yet on the current logical line.
    at_line_start: bool,
    out: Vec<Token>,
}

/// Tokenise a whole grammar file.
pub fn lex(source: &str) -> Result<Vec<Token>> {
    Lexer::new(source).run()
}

impl Lexer {
    fn new(source: &str) -> Self {
        Lexer {
            chars: source.char_indices().collect(),
            idx: 0,
            line: 1,
            col: 1,
            indents: vec![0],
            depth: 0,
            at_line_start: true,
            out: Vec::new(),
        }
    }

    fn pos(&self) -> Pos {
        Pos {
            offset: self.chars.get(self.idx).map(|(o, _)| *o).unwrap_or_else(|| {
                self.chars.last().map(|(o, c)| o + c.len_utf8()).unwrap_or(0)
            }),
            line: self.line,
            col: self.col,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.idx).map(|(_, c)| *c)
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.chars.get(self.idx + n).map(|(_, c)| *c)
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.idx += 1;
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else if c == '\t' {
            self.col = ((self.col - 1) / TAB_WIDTH + 1) * TAB_WIDTH + 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn push(&mut self, kind: TokKind, text: String, start: Pos) {
        let span = Span::new(start, self.pos());
        self.out.push(Token { kind, text, span });
    }

    fn run(mut self) -> Result<Vec<Token>> {
        loop {
            if self.at_line_start && self.depth == 0 {
                if !self.handle_line_start()? {
                    break;
                }
                continue;
            }

            // Skip horizontal whitespace and comments.
            match self.peek() {
                Some(' ') | Some('\t') | Some('\r') => {
                    self.bump();
                    continue;
                }
                Some('#') => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                    continue;
                }
                Some('\n') => {
                    let start = self.pos();
                    self.bump();
                    if self.depth == 0 {
                        self.push(TokKind::Newline, "\n".into(), start);
                        self.at_line_start = true;
                    }
                    continue;
                }
                None => break,
                _ => {}
            }

            self.lex_token()?;
        }

        // Close the final logical line, then unwind the indent stack.
        if !self.at_line_start {
            let p = self.pos();
            self.push(TokKind::Newline, "\n".into(), p);
        }
        while self.indents.len() > 1 {
            self.indents.pop();
            let p = self.pos();
            self.push(TokKind::Dedent, String::new(), p);
        }
        let p = self.pos();
        self.push(TokKind::EndMarker, String::new(), p);
        Ok(self.out)
    }

    /// Measure indentation and emit INDENT / DEDENT.
    ///
    /// Returns `false` at end of input. Blank and comment-only lines are skipped
    /// entirely — they neither produce a NEWLINE nor affect the indent stack.
    fn handle_line_start(&mut self) -> Result<bool> {
        let mut width: u32 = 0;
        loop {
            match self.peek() {
                Some(' ') => {
                    width += 1;
                    self.bump();
                }
                Some('\t') => {
                    width = (width / TAB_WIDTH + 1) * TAB_WIDTH;
                    self.bump();
                }
                Some('\r') => {
                    self.bump();
                }
                _ => break,
            }
        }

        match self.peek() {
            None => return Ok(false),
            // Blank line: no tokens, indentation not considered.
            Some('\n') => {
                self.bump();
                return Ok(true);
            }
            // Comment-only line: likewise.
            Some('#') => {
                while let Some(c) = self.peek() {
                    if c == '\n' {
                        break;
                    }
                    self.bump();
                }
                return Ok(true);
            }
            _ => {}
        }

        let start = self.pos();
        let current = *self.indents.last().unwrap();
        if width > current {
            self.indents.push(width);
            self.push(TokKind::Indent, String::new(), start);
        } else if width < current {
            while *self.indents.last().unwrap() > width {
                self.indents.pop();
                self.push(TokKind::Dedent, String::new(), start);
            }
            if *self.indents.last().unwrap() != width {
                return Err(Diagnostic::new(
                    Span::new(start, start),
                    "unindent does not match any outer indentation level",
                ));
            }
        }

        self.at_line_start = false;
        Ok(true)
    }

    fn lex_token(&mut self) -> Result<()> {
        let start = self.pos();
        let c = self.peek().expect("lex_token called at end of input");

        if c.is_alphabetic() || c == '_' {
            let mut text = String::new();
            while let Some(c) = self.peek() {
                if c.is_alphanumeric() || c == '_' {
                    text.push(c);
                    self.bump();
                } else {
                    break;
                }
            }
            self.push(TokKind::Name, text, start);
            return Ok(());
        }

        if c.is_ascii_digit() {
            let mut text = String::new();
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() || c == '_' {
                    text.push(c);
                    self.bump();
                } else {
                    break;
                }
            }
            // A fractional part, but only when a digit actually follows the dot, so
            // that `sep.item+` is not mis-lexed.
            if self.peek() == Some('.') && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
                text.push('.');
                self.bump();
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() || c == '_' {
                        text.push(c);
                        self.bump();
                    } else {
                        break;
                    }
                }
            }
            self.push(TokKind::Number, text, start);
            return Ok(());
        }

        if c == '\'' || c == '"' {
            return self.lex_string(c, start);
        }

        // A regex literal, but only directly after `=` or `|` — the positions where a
        // token pattern can appear. Elsewhere `@` introduces a meta and `/` is an
        // ordinary operator, so this needs no lexer mode.
        if (c == '/' || c == '@') && self.after_pattern_marker() {
            return self.lex_regex(c, start);
        }

        // Everything else is a single-character operator. Keeping operators
        // single-character is deliberate: the parser never needs multi-character
        // operators (`&&` is two `&` tokens, exactly as in CPython's metagrammar), and
        // action bodies are captured as raw source slices rather than re-assembled from
        // tokens, so `->` and `<=` inside an action survive untouched.
        self.bump();
        let text = c.to_string();
        match c {
            '(' | '[' | '{' => self.depth += 1,
            ')' | ']' | '}' => self.depth = self.depth.saturating_sub(1),
            _ => {}
        }
        self.push(TokKind::Op, text, start);
        Ok(())
    }

    /// True when the previous token was `=` or `|`, the only places a pattern follows.
    fn after_pattern_marker(&self) -> bool {
        matches!(self.out.last(), Some(t) if t.is_op("=") || t.is_op("|"))
    }

    /// `/re/flags` or `@re@flags`. `\<delim>` is the only escape the lexer resolves —
    /// everything else reaches the regex engine untouched.
    fn lex_regex(&mut self, delim: char, start: Pos) -> Result<()> {
        self.bump();
        let mut text = String::new();
        text.push(delim);

        loop {
            match self.peek() {
                None | Some('\n') => {
                    return Err(Diagnostic::new(
                        Span::new(start, self.pos()),
                        "unterminated regex literal",
                    ));
                }
                // `\/` inside `/…/` means a literal delimiter. The regex engine would
                // reject the escape, so drop the backslash here.
                Some('\\') if self.peek_at(1) == Some(delim) => {
                    self.bump();
                    self.bump();
                    text.push(delim);
                }
                Some('\\') => {
                    text.push('\\');
                    self.bump();
                    if let Some(c) = self.bump() {
                        text.push(c);
                    }
                }
                Some(c) if c == delim => {
                    self.bump();
                    text.push(delim);
                    break;
                }
                Some(c) => {
                    text.push(c);
                    self.bump();
                }
            }
        }

        while let Some(c) = self.peek() {
            if c.is_ascii_alphabetic() {
                text.push(c);
                self.bump();
            } else {
                break;
            }
        }

        self.push(TokKind::Regex, text, start);
        Ok(())
    }

    fn lex_string(&mut self, quote: char, start: Pos) -> Result<()> {
        let mut text = String::new();
        text.push(quote);
        self.bump();

        // Triple-quoted strings, used by `@subheader """..."""` style metas.
        let triple = self.peek() == Some(quote) && self.peek_at(1) == Some(quote);
        if triple {
            text.push(quote);
            text.push(quote);
            self.bump();
            self.bump();
            loop {
                match self.peek() {
                    None => {
                        return Err(Diagnostic::new(
                            Span::new(start, self.pos()),
                            "unterminated triple-quoted string",
                        ));
                    }
                    Some(c) if c == quote
                        && self.peek_at(1) == Some(quote)
                        && self.peek_at(2) == Some(quote) =>
                    {
                        text.push(quote);
                        text.push(quote);
                        text.push(quote);
                        self.bump();
                        self.bump();
                        self.bump();
                        break;
                    }
                    Some('\\') => {
                        text.push('\\');
                        self.bump();
                        if let Some(c) = self.bump() {
                            text.push(c);
                        }
                    }
                    Some(c) => {
                        text.push(c);
                        self.bump();
                    }
                }
            }
            self.push(TokKind::String, text, start);
            return Ok(());
        }

        loop {
            match self.peek() {
                None | Some('\n') => {
                    return Err(Diagnostic::new(
                        Span::new(start, self.pos()),
                        "unterminated string literal",
                    ));
                }
                Some('\\') => {
                    text.push('\\');
                    self.bump();
                    if let Some(c) = self.bump() {
                        text.push(c);
                    }
                }
                Some(c) if c == quote => {
                    text.push(c);
                    self.bump();
                    break;
                }
                Some(c) => {
                    text.push(c);
                    self.bump();
                }
            }
        }
        self.push(TokKind::String, text, start);
        Ok(())
    }
}
