//! The Python backend: the second target, chosen for contrast (`PLAN.md` §8) — GC
//! rather than ownership, `None` rather than `Option`, dynamic rather than static types.
//!
//! Three things the shape of the output turns on:
//!
//! * **Patterns, not automata.** Python has `re`, so shipping it a DFA would reimplement
//!   the standard library (§3). The pattern text is re-rendered from the parsed form
//!   rather than copied from the grammar, so a shorthand class cannot mean something
//!   different here.
//! * **`is not None`, never truthiness.** A rule built from `e*` returns `[]` on a
//!   successful match of zero items, and `if items:` would call that a failure — the
//!   blog series' walrus ladder survives only because its toy grammar has no such rule.
//! * **`while True:` for an alternative.** With no labelled block, this is the nearest
//!   thing: `break` falls out to the reset, `return` leaves with a value.

pub mod action;
pub mod types;

use std::fmt::Write as _;

use crate::backend::schema::Shape;
use crate::backend::target::{
    Backend, Children, LoopCtx, Matcher, Naming, RuleCtx, Step,
};
use crate::backend::tokens::Tokens;
use crate::backend::types::Types;
use crate::diag::{Result, Span};
use crate::ir::{Ir, Rule};
use crate::regex;
use action::Fresh;

/// The runtime a generated parser imports, carried in the binary: an installed `pegen` is
/// nowhere near the source tree this file came from, and the import has to resolve
/// somewhere. Embedding it also ties the two versions together — the runtime written out
/// is the one this binary generates against.
pub const RUNTIME: &str = include_str!("../../../runtime/python/pegen_runtime.py");

/// Fixed, not a suggestion: it is the module name in the generated `from … import`.
pub const RUNTIME_FILE: &str = "pegen_runtime.py";

pub struct Options {
    /// As written in the generated `from … import`.
    pub runtime: String,
    pub parser_name: String,
    pub trace: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            runtime: "pegen_runtime".into(),
            parser_name: "Parser".into(),
            trace: false,
        }
    }
}

pub fn generate(ir: &Ir, opts: &Options) -> Result<String> {
    let b = Python {
        opts,
        typed: ir.schema.is_some(),
        fresh: Fresh::default(),
    };
    crate::backend::emit::generate(ir, &b, opts.trace)
}

pub struct Python<'o> {
    pub opts: &'o Options,
    pub typed: bool,
    /// On the backend rather than on one action's compiler because the trait's renderers
    /// take `&self`; reset by [`crate::backend::target::Actions::begin_action`].
    pub fresh: Fresh,
}

impl Python<'_> {
    /// Whether any declared type is an enumeration, and so needs `import enum`.
    fn needs_enum(&self, types: Option<&Types>) -> bool {
        let Some(types) = types else {
            return false;
        };
        types
            .schema
            .decls
            .iter()
            .any(|d| types.shape(&d.name) == Shape::Value)
    }
}

impl Backend for Python<'_> {
    /// Rendered from the parsed pattern rather than copied from the grammar, so a
    /// shorthand class cannot resolve differently here than in a Rust parser's DFA.
    type Pattern = String;

    fn compile_pattern(&self, re: &str, flags: &str, span: Span) -> Result<String> {
        regex::source(re, flags, span)
    }

    fn typed(&self) -> bool {
        self.typed
    }

    // ---- fixed scaffolding --------------------------------------------------

    fn prelude(&self, ir: &Ir, memoised: &[&Rule], types: Option<&Types>) -> String {
        let rt = &self.opts.runtime;
        let name = &self.opts.parser_name;
        let start = &ir.rule(ir.start).name;

        let tree_note = match self.typed {
            true => "Nodes are the types the grammar's `ast { … }` block declares, held in\n# the `Ast` arena at the end of this file.",
            false => "This grammar declares no `ast { … }` block, so actions are ignored and\n# every rule yields a generic `Node`.",
        };

        let mut init = String::new();
        if self.typed {
            init.push_str("        self.ast = Ast()\n");
        }
        // One dict, keyed by `(position, rule)`, and none at all if nothing memoises.
        if !memoised.is_empty() {
            init.push_str("        self._memo = {}\n");
        }

        // Only what the emitted code names: Python has no `#[allow]` to wave an unused
        // import away.
        let mut imports =
            vec!["RUNTIME_VERSION", "ParseError", "ParserState", "TokenTable", "tokenize"];
        if ir.lexer.layout.is_some() {
            imports.push("Layout");
        }
        if ir.lexer.strings.is_some() {
            imports.push("Cook");
        }
        match self.typed {
            true => {
                imports.push("node_repr");
                imports.push("pretty");
                if let Some(t) = types {
                    imports.extend(crate::backend::dump::helpers(t.schema));
                }
            }
            false => imports.push("Node"),
        }
        if ir.rules.iter().any(|r| r.memo && !r.left_recursive) {
            imports.push("memo");
        }
        if ir.rules.iter().any(|r| r.left_recursive) {
            imports.push("memo_left_rec");
        }
        if self.opts.trace {
            imports.push("traced");
        }
        imports.sort_unstable();
        let imports: String = imports.iter().map(|n| format!("    {n},\n")).collect();

        let version = crate::runtime::RUNTIME_VERSION;
        let stdlib = match self.needs_enum(types) {
            true => "import enum\nimport re",
            false => "import re",
        };

        format!(
            "\
# @generated by pegen. Do not edit.
#
# Start rule: `{start}`.
# {tree_note}

{stdlib}

from {rt} import (
{imports})

# A runtime an upgrade left behind fails here, rather than later at whatever it turns out
# not to have.
if RUNTIME_VERSION != {version}:
    raise ImportError(
        f\"{rt} is version {{RUNTIME_VERSION}}, this parser needs {version}; \"
        \"regenerate it with `pegen runtime -t python <dir>`\"
    )

# The token tables are at the end of this file: they are data, and a wall of patterns
# ahead of the parser would bury it.


class {name}:
    def __init__(self, source, tokens):
        self.s = ParserState(source, tokens)
{init}"
        )
    }

    fn entry_point(&self, start: &RuleCtx, error_rules: bool) -> String {
        let method = &start.method;
        let name = &self.opts.parser_name;
        let ok = match self.typed {
            true => "Parsed(p.ast, root)",
            false => "root",
        };

        if !error_rules {
            return format!(
                "
    @staticmethod
    def parse(source):
        \"\"\"Parse `source`, returning the tree the start rule produced.\"\"\"
        p = {name}(source, tokenize(source, TABLE))
        root = p.{method}()
        if root is None:
            raise ParseError(\"syntax error\", p.s.byte_pos()).locate(source)
        return {ok}
"
            );
        }

        format!(
            "
    @staticmethod
    def parse(source):
        \"\"\"Parse `source`, returning the tree the start rule produced.

        Two passes (`PLAN.md` §6.2). The first runs with the grammar's `(error)` rules
        inert, so they cannot reject input this parser should accept. Only if it fails do
        they run, to say something better than \"syntax error\" — and if they have nothing
        to say, the first pass's own report stands, so a bad `(error)` rule cannot make a
        message worse.
        \"\"\"
        p = {name}(source, tokenize(source, TABLE))
        try:
            root = p.{method}()
        except ParseError as e:
            fallback = e
        else:
            if root is not None:
                return {ok}
            fallback = ParseError(\"syntax error\", p.s.furthest_pos()).locate(source)

        q = {name}(source, tokenize(source, TABLE))
        q.s.error_rules_enabled = True
        q.{method}()
        raise fallback
"
        )
    }

    /// A generated module is also a script, which a generated Rust file cannot be. The
    /// import is inside the block so that using this as a library costs nothing.
    fn epilogue(&self) -> String {
        // A generic tree has no lists to break, so it has no laid-out form to ask for.
        let render = match self.typed {
            true => "dump_pretty(2)",
            false => "sexp()",
        };
        format!(
            "

if __name__ == \"__main__\":
    import sys

    try:
        if len(sys.argv) > 1:
            with open(sys.argv[1], \"rb\") as _f:
                _src = _f.read().decode(\"utf-8\")
        else:
            _src = sys.stdin.buffer.read().decode(\"utf-8\")
        print(Parser.parse(_src).{render})
    except ParseError as _e:
        print(f\"error: {{_e.render()}}\", file=sys.stderr)
        raise SystemExit(1)
    except (OSError, UnicodeError) as _e:
        print(f\"error: {{_e}}\", file=sys.stderr)
        raise SystemExit(1)
"
        )
    }

    fn token_tables(&self, t: &Tokens<String>, literals: &[&str]) -> String {
        let names = t.names.iter().map(|n| py_str(n)).collect::<Vec<_>>().join(", ");
        let literals = literals.iter().map(|l| py_str(l)).collect::<Vec<_>>().join(", ");
        let patterns: String = t
            .patterns
            .iter()
            .map(|(k, p)| format!("    ({k}, re.compile({})),\n", py_str(p)))
            .collect();
        let skip: String = t
            .skip
            .iter()
            .map(|p| format!("    re.compile({}),\n", py_str(p)))
            .collect();

        let layout = match &t.layout {
            None => "None".to_string(),
            Some(l) => format!(
                "Layout({}, {}, {}, {})",
                l.tab, l.newline, l.indent, l.dedent
            ),
        };
        let brackets = t
            .brackets
            .iter()
            .map(|(o, c)| {
                format!("({}, {})", py_str(&o.to_string()), py_str(&c.to_string()))
            })
            .collect::<Vec<_>>()
            .join(", ");
        let cook = t
            .cook
            .iter()
            .map(|(k, c)| {
                let simple = c
                    .simple
                    .iter()
                    .map(|(f, t)| {
                        format!("{}: {}", py_str(&f.to_string()), py_str(&t.to_string()))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let hex4 = if c.hex4 { "True" } else { "False" };
                format!("({k}, Cook({{{simple}}}, {hex4}))")
            })
            .collect::<Vec<_>>()
            .join(", ");
        let after = t
            .after
            .iter()
            .map(|(k, texts)| {
                let texts = texts.iter().map(|s| py_str(s)).collect::<Vec<_>>().join(", ");
                format!("({k}, ({texts},))")
            })
            .collect::<Vec<_>>()
            .join(", ");

        format!(
            "

# ---- token tables ----------------------------------------------------------

# Punctuation the grammar mentions, longest first, so that `**` is matched as one token
# rather than two. Alphanumeric literals are absent: those arrive as identifiers and are
# matched by text.
LITERALS = [{literals}]

# Token types, in declaration order — the index is the kind generated code matches on.
TOKEN_NAMES = [{names}]

# `(kind, pattern)`. First match wins, so order is significant. The patterns are
# generated rather than copied from the grammar, so a shorthand class means here exactly
# what it meant to the DFA a Rust parser would have used.
TOKEN_PATTERNS = [
{patterns}]

# Matched and discarded: whitespace, comments.
SKIP_PATTERNS = [
{skip}]

# Axis B: the stateful half, which is an algorithm the runtime implements by hand rather
# than a table it interprets.
LAYOUT = {layout}
BRACKETS = [{brackets}]

# `(kind, escapes)` for the types a string dialect supplied. Parameters, not code: a
# second dialect in the family changes this table and nothing else.
COOK = [{cook}]

# `(kind, texts)` the preceding token may have had for a guarded type to be tried.
AFTER = [{after}]

TABLE = TokenTable(
    TOKEN_NAMES, TOKEN_PATTERNS, SKIP_PATTERNS, LITERALS, LAYOUT, BRACKETS, COOK, AFTER
)
"
        )
    }

    // ---- rules --------------------------------------------------------------

    /// Trace goes outermost, to report the call the memo would otherwise serve silently.
    fn gate_error_rules(&self) -> String {
        "        if not self.s.error_rules_enabled:\n            return None\n".to_string()
    }

    fn rule_open(&self, cx: &RuleCtx) -> String {
        let mut out = String::from("\n");
        if cx.trace {
            out.push_str("    @traced\n");
        }
        match (cx.left_rec, cx.memo) {
            (true, _) => out.push_str("    @memo_left_rec\n"),
            (false, true) => out.push_str("    @memo\n"),
            (false, false) => {}
        }
        let _ = writeln!(out, "    def {}(self):", cx.method);
        out
    }

    /// `while True:` is one block, so a loop's items sit as deep as an alternative's.
    fn loop_indent(&self) -> usize {
        3
    }

    // ---- alternatives -------------------------------------------------------

    fn alts_open(&self, has_cut: bool) -> String {
        let mut out = String::from("        _mark = self.s.mark()\n");
        if has_cut {
            out.push_str("        _cut = False\n");
        }
        out
    }

    fn alt_open(&self, _i: usize, comment: &str) -> String {
        format!("\n        # {comment}\n        while True:\n")
    }

    fn alt_return(&self, _i: usize, value: &str) -> String {
        format!("            _span = self.s.span_from(_mark)\n            return {value}\n")
    }

    fn generic_return(&self, _i: usize, rule: &str, children: &Children) -> String {
        format!(
            "{}            return Node({}, _children)\n",
            build_children(children),
            py_str(rule)
        )
    }

    fn alt_close(&self, _i: usize, has_cut: bool) -> String {
        let mut out = String::from("        self.s.reset(_mark)\n");
        if has_cut {
            out.push_str("        if _cut:\n            return None\n");
        }
        out
    }

    fn alts_end(&self) -> String {
        "\n        return None\n".to_string()
    }

    // ---- loops --------------------------------------------------------------

    /// One alternative and no cut by construction, so there is nothing to fall through
    /// to and the items inline straight into the loop.
    fn loop_open(&self, cx: &LoopCtx) -> String {
        format!(
            "        _start = self.s.mark()\n        _items = []\n        while True:\n            _mark = self.s.mark()\n            # {}\n",
            cx.comment
        )
    }

    fn loop_push(&self, _cx: &LoopCtx, var: &str) -> String {
        format!("            _items.append({var})\n")
    }

    fn loop_close(&self, cx: &LoopCtx, value: &str) -> String {
        let mut out = String::new();
        if cx.min_one {
            out.push_str(
                "\n        if not _items:\n            self.s.reset(_start)\n            return None\n",
            );
        }
        let _ = writeln!(out, "        return {value}");
        out
    }

    fn generic_list(&self, rule: &str, items: &str) -> String {
        format!("Node({}, {items})", py_str(rule))
    }

    fn gather_value(&self, first: &str, rest: &str) -> String {
        format!("[{first}] + {rest}")
    }

    // ---- items --------------------------------------------------------------

    fn step_cut(&self, s: &Step) -> String {
        format!("{}_cut = True\n", s.pad)
    }

    fn step_match(&self, s: &Step, var: &str, m: &Matcher) -> String {
        format!(
            "{pad}{var} = {}\n{pad}if {var} is None:{}\n",
            self.matcher(m),
            fail(s),
            pad = s.pad,
        )
    }

    fn step_forced(&self, s: &Step, var: &str, m: &Matcher, expected: &str) -> String {
        format!(
            "{pad}{var} = {}\n{pad}if {var} is None:\n{pad}    raise self.s.forced_error({})\n",
            self.matcher(m),
            self.str_lit(expected),
            pad = s.pad,
        )
    }

    fn step_lookahead(&self, s: &Step, m: &Matcher, positive: bool) -> String {
        let test = match positive {
            true => "not _ok",
            false => "_ok",
        };
        format!(
            "{pad}_la = self.s.mark()\n{pad}_ok = ({}) is not None\n{pad}self.s.reset(_la)\n{pad}if {test}:{}\n",
            self.matcher(m),
            fail(s),
            pad = s.pad,
        )
    }

    fn step_optional(&self, s: &Step, var: &str, m: &Matcher) -> String {
        format!("{}{var} = {}\n", s.pad, self.matcher(m))
    }

    /// No second channel to unwrap, unlike Rust: a hard failure is an exception.
    fn matcher(&self, m: &Matcher) -> String {
        match m {
            Matcher::Rule { method } => format!("self.{method}()"),
            Matcher::EndMarker => "self.s.expect_end()".to_string(),
            Matcher::Token { kind, name } => format!("self.s.expect_kind({kind})  # {name}"),
            Matcher::Literal { text } => format!("self.s.expect_literal({})", py_str(text)),
            Matcher::SoftKeyword { kind, text } => {
                format!("self.s.expect_soft_keyword({kind}, {})", py_str(text))
            }
        }
    }
}

/// A loop's items break out of the loop itself, so the cursor is reset first; an
/// alternative's fall through to the reset that follows the block.
fn fail(s: &Step) -> String {
    match s.in_loop {
        true => format!("\n{pad}    self.s.reset(_mark)\n{pad}    break", pad = s.pad),
        false => format!("\n{pad}    break", pad = s.pad),
    }
}

fn build_children(children: &Children) -> String {
    match children {
        Children::Gather { first, rest } => {
            format!("            _children = [{first}] + {rest}.children\n")
        }
        Children::All(vars) => format!("            _children = [{}]\n", vars.join(", ")),
        Children::Mixed(bound) => {
            let parts: Vec<String> = bound
                .iter()
                .map(|b| match b.optional {
                    true => format!("*([{}] if {} is not None else [])", b.var, b.var),
                    false => b.var.clone(),
                })
                .collect();
            format!("            _children = [{}]\n", parts.join(", "))
        }
    }
}

/// Non-ASCII goes through as itself: the file is UTF-8 and Python 3 reads it as such,
/// which keeps a rendered pattern legible.
pub fn py_str(s: &str) -> String {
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
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            // Escaped rather than emitted, so the file is pure ASCII: it carries no
            // encoding declaration, and a resolved Unicode class puts thousands of these
            // in a token pattern.
            c if !c.is_ascii() && (c as u32) <= 0xffff => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if !c.is_ascii() => {
                let _ = write!(out, "\\U{:08x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
