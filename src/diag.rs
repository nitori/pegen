//! Source positions, spans and diagnostics.
//!
//! Every CST and IR node carries a [`Span`], because retrofitting them through an IR
//! later is miserable and without one nothing can report `grammar.peg:42:7`.

use std::fmt;

/// A byte offset plus 1-based line/column, for error reporting.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Pos {
    pub offset: usize,
    pub line: u32,
    pub col: u32,
}

impl fmt::Debug for Pos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.col)
    }
}

/// A half-open range of source text.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub start: Pos,
    pub end: Pos,
}

impl Span {
    pub fn new(start: Pos, end: Pos) -> Self {
        Span { start, end }
    }

    /// The span covering both `self` and `other`.
    pub fn to(self, other: Span) -> Span {
        Span { start: self.start, end: other.end }
    }
}

impl fmt::Debug for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}..{:?}", self.start, self.end)
    }
}

/// A fatal problem in a grammar file.
#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub span: Span,
    pub msg: String,
    pub notes: Vec<String>,
}

impl Diagnostic {
    pub fn new(span: Span, msg: impl Into<String>) -> Self {
        Diagnostic { span, msg: msg.into(), notes: Vec::new() }
    }

    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// Render with the offending source line and a caret, rustc-style.
    pub fn render(&self, path: &str, source: &str) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "error: {}\n  --> {}:{}:{}\n",
            self.msg, path, self.span.start.line, self.span.start.col
        ));

        if let Some(line) = source.lines().nth(self.span.start.line.saturating_sub(1) as usize) {
            let gutter = format!("{}", self.span.start.line);
            let pad = " ".repeat(gutter.len());
            let col = self.span.start.col.saturating_sub(1) as usize;
            // A tab is one column, so the padding has to expand it exactly as the line
            // above does or the caret drifts by three per tab.
            let before: String = line.chars().take(col).collect();
            let expand = |s: &str| s.replace('\t', "    ");
            out.push_str(&format!("{pad} |\n{gutter} | {}\n{pad} | ", expand(line)));

            // Underline the span when it fits on one line, otherwise a single caret.
            let width = if self.span.end.line == self.span.start.line {
                (self.span.end.col.saturating_sub(self.span.start.col) as usize).max(1)
            } else {
                1
            };
            out.push_str(&" ".repeat(expand(&before).chars().count()));
            out.push_str(&"^".repeat(width));
            out.push('\n');
        }

        for note in &self.notes {
            out.push_str(&format!("  = note: {note}\n"));
        }
        out
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.span.start.line, self.span.start.col, self.msg)
    }
}

pub type Result<T> = std::result::Result<T, Diagnostic>;
