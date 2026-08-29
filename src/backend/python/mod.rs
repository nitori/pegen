//! The Python backend.
//!
//! The second target, chosen for contrast (`PLAN.md` §8): Python differs from Rust on
//! all three axes that break naive abstractions — GC rather than ownership, `None`
//! rather than `Option`, dynamic rather than static types. Written concretely, like the
//! Rust backend, so that extracting the trait afterwards has two real emitters to
//! generalise over rather than one and a guess.
//!
//! Three things the shape of the output turns on:
//!
//! * **Patterns, not automata.** Python has `re`, so shipping it a DFA would be
//!   reimplementing the standard library (§3). The pattern text is re-rendered from the
//!   parsed form rather than copied from the grammar, so a shorthand class cannot mean
//!   something different here.
//! * **`is not None`, never truthiness.** A rule built from `e*` returns `[]` on a
//!   successful match of zero items. `if items:` would call that a failure — the blog
//!   series' walrus ladder survives only because its toy grammar has no such rule.
//! * **`while True:` for an alternative.** Python has no labelled block, and this is the
//!   nearest thing: `break` falls out to the reset, `return` leaves with a value.

pub mod action;
pub mod types;

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::backend::Bound;
use crate::backend::notation::Notation;
use crate::backend::schema::{self, alt_has_cut};
use crate::backend::tokens::{self, ENDMARKER, Tokens};
use crate::diag::{Diagnostic, Result};
use crate::ir::{Alt, Ir, ItemKind, Rule, RuleKind};
use crate::regex;
use action::{Binding, Compiler};
use types::Types;

pub struct Options {
    /// Module the runtime is imported from, as written in the generated `from … import`.
    pub runtime: String,
    /// Name of the generated parser class.
    pub parser_name: String,
    /// Emit tracing calls.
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
    let types = match &ir.schema {
        Some(schema) => Some(Types::new(ir, schema)?),
        None => None,
    };
    Gen {
        ir,
        opts,
        tokens: Tokens::build(ir, regex::source)?,
        types,
        out: String::new(),
    }
    .run()
}

struct Gen<'a> {
    ir: &'a Ir,
    opts: &'a Options,
    tokens: Tokens<String>,
    types: Option<Types<'a>>,
    out: String,
}

impl<'a> Gen<'a> {
    fn run(mut self) -> Result<String> {
        if let Some(rule) = self.ir.rules.iter().find(|r| r.left_recursive_indirect) {
            return Err(Diagnostic::new(
                rule.span,
                format!("rule `{}` is indirectly left-recursive", rule.name),
            )
            .note("seed-and-grow handles direct left recursion only; see `PLAN.md` §6.3"));
        }
        if let Some(rule) = self.ir.rules.iter().find(|r| r.second_pass_only) {
            return Err(Diagnostic::new(
                rule.span,
                format!("rule `{}` is an error-recovery rule", rule.name),
            )
            .note("`(error)` rules await milestone 9's two-pass driver"));
        }
        if let Some(types) = &self.types {
            action::check_names(types)?;
        }

        self.prelude();
        self.entry_point();
        for rule in &self.ir.rules {
            self.rule(rule)?;
        }
        if let Some(types) = &self.types {
            self.out.push_str(&action::declarations(types)?);
            let _ = write!(
                self.out,
                "

class Parsed:
    \"\"\"A successful parse: every node, and a handle to the one the start rule produced.

    The handle is only meaningful against this `ast`.
    \"\"\"

    __slots__ = (\"ast\", \"root\")

    def __init__(self, ast, root):
        self.ast = ast
        self.root = root
"
            );
        }
        self.token_tables();
        Ok(self.out)
    }

    fn typed(&self) -> bool {
        self.types.is_some()
    }

    fn memoised(&self) -> Vec<&Rule> {
        self.ir
            .rules
            .iter()
            .filter(|r| r.memo || r.left_recursive)
            .collect()
    }

    /// Whether any declared type is an enumeration, and so needs `import enum`.
    fn needs_enum(&self) -> bool {
        let Some(types) = &self.types else {
            return false;
        };
        types
            .schema
            .decls
            .iter()
            .any(|d| types.shape(&d.name) == crate::backend::schema::Shape::Value)
    }

    /// Rule names are prefixed to form method names, which is also how a rule called
    /// `class` or `def` stays legal.
    fn method_name(&self, rule: &Rule) -> String {
        format!("r_{}", rule.name)
    }

    fn describe(&self, rule: &Rule, alt: &Alt) -> String {
        Notation::new(self.ir).alt(rule, alt)
    }

    // ---- fixed scaffolding --------------------------------------------------

    fn prelude(&mut self) {
        let rt = &self.opts.runtime;
        let name = &self.opts.parser_name;
        let start = &self.ir.rule(self.ir.start).name;

        let tree_note = if self.typed() {
            "Nodes are the types the grammar's `ast { … }` block declares, held in\n# the `Ast` arena at the end of this file."
        } else {
            "This grammar declares no `ast { … }` block, so actions are ignored and\n# every rule yields a generic `Node`."
        };

        let mut init = String::new();
        if self.typed() {
            init.push_str("        self.ast = Ast()\n");
        }
        // One dict, keyed by `(position, rule)`. A grammar that memoises nothing gets
        // none at all.
        if !self.memoised().is_empty() {
            init.push_str("        self._memo = {}\n");
        }

        // Only what the emitted code names: an unused import is noise a reader has to
        // discount, and Python has no `#[allow]` to wave it away.
        let mut imports = vec!["ParseError", "ParserState", "TokenTable", "tokenize"];
        match self.typed() {
            true => imports.push("node_repr"),
            false => imports.push("Node"),
        }
        if self.ir.rules.iter().any(|r| r.memo && !r.left_recursive) {
            imports.push("memo");
        }
        if self.ir.rules.iter().any(|r| r.left_recursive) {
            imports.push("memo_left_rec");
        }
        if self.opts.trace {
            imports.push("traced");
        }
        imports.sort_unstable();
        let imports: String = imports.iter().map(|n| format!("    {n},\n")).collect();

        // `enum` only when some declared type is an enumeration.
        let stdlib = match self.needs_enum() {
            true => "import enum\nimport re",
            false => "import re",
        };

        let _ = write!(
            self.out,
            "\
# @generated by pegen. Do not edit.
#
# Start rule: `{start}`.
# {tree_note}

{stdlib}

from {rt} import (
{imports})

# The token tables are at the end of this file: they are data, and a wall of patterns
# ahead of the parser would bury it.


class {name}:
    def __init__(self, tokens):
        self.s = ParserState(tokens)
{init}"
        );
    }

    fn entry_point(&mut self) {
        let rule = self.ir.rule(self.ir.start);
        let start = self.method_name(rule);
        let ok = if self.typed() {
            "Parsed(p.ast, root)"
        } else {
            "root"
        };

        let _ = write!(
            self.out,
            "
    @staticmethod
    def parse(source):
        \"\"\"Parse `source`, returning the tree the start rule produced.\"\"\"
        p = {}(tokenize(source, TABLE))
        root = p.{start}()
        if root is None:
            raise ParseError(\"syntax error\", p.s.byte_pos())
        return {ok}
",
            self.opts.parser_name
        );
    }

    fn token_tables(&mut self) {
        let names = self
            .tokens
            .names
            .iter()
            .map(|n| py_str(n))
            .collect::<Vec<_>>()
            .join(", ");
        let literals = tokens::punctuation_literals(self.ir)
            .iter()
            .map(|l| py_str(l))
            .collect::<Vec<_>>()
            .join(", ");
        let patterns = self
            .tokens
            .patterns
            .iter()
            .map(|(k, p)| format!("    ({k}, re.compile({})),\n", py_str(p)))
            .collect::<String>();
        let skip = self
            .tokens
            .skip
            .iter()
            .map(|p| format!("    re.compile({}),\n", py_str(p)))
            .collect::<String>();

        let _ = write!(
            self.out,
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

TABLE = TokenTable(TOKEN_NAMES, TOKEN_PATTERNS, SKIP_PATTERNS, LITERALS)
"
        );
    }

    /// Resolve a token name to its table index.
    fn token_index(&self, name: &str, rule: &Rule) -> Result<usize> {
        self.tokens.index(name, rule, self.ir)
    }

    // ---- rules --------------------------------------------------------------

    fn rule(&mut self, rule: &Rule) -> Result<()> {
        let method = self.method_name(rule);

        // Python has decorators, so a memoised rule is one line rather than a wrapper
        // function around a `_body`. Trace goes outermost, to report the call the memo
        // would otherwise have served silently.
        self.out.push('\n');
        if self.opts.trace {
            self.out.push_str("    @traced\n");
        }
        match (rule.left_recursive, rule.memo) {
            (true, _) => self.out.push_str("    @memo_left_rec\n"),
            (false, true) => self.out.push_str("    @memo\n"),
            (false, false) => {}
        }

        let _ = write!(self.out, "    def {method}(self):\n");
        match rule.kind {
            RuleKind::Loop0 | RuleKind::Loop1 => self.loop_body(rule)?,
            _ => self.alts_body(rule)?,
        }
        Ok(())
    }

    fn alts_body(&mut self, rule: &Rule) -> Result<()> {
        self.out.push_str("        _mark = self.s.mark()\n");
        if rule.alts.iter().any(alt_has_cut) {
            self.out.push_str("        _cut = False\n");
        }

        for alt in &rule.alts {
            let _ = write!(self.out, "\n        # {}\n", self.describe(rule, alt));
            self.out.push_str("        while True:\n");

            let bound = self.emit_items(alt, 3, rule)?;
            if self.typed() {
                let value = self.alt_value(rule, alt, &bound)?;
                let _ = write!(
                    self.out,
                    "            _span = self.s.span_from(_mark)\n            return {value}\n"
                );
            } else {
                let children = self.build_children(&bound, rule);
                let _ = write!(
                    self.out,
                    "{children}            return Node({}, _children)\n",
                    py_str(&rule.name)
                );
            }
            self.out.push_str("        self.s.reset(_mark)\n");
            if alt_has_cut(alt) {
                self.out
                    .push_str("        if _cut:\n            return None\n");
            }
        }

        self.out.push_str("\n        return None\n");
        Ok(())
    }

    /// `e*` and `e+`. One alternative and no cut by construction, so the items can be
    /// inlined straight into the loop — there is nothing to fall through to.
    fn loop_body(&mut self, rule: &Rule) -> Result<()> {
        debug_assert_eq!(
            rule.alts.len(),
            1,
            "loop rules have exactly one alternative"
        );
        let alt = &rule.alts[0];

        let _ = write!(
            self.out,
            "        _start = self.s.mark()\n        _items = []\n        while True:\n            _mark = self.s.mark()\n            # {}\n",
            self.describe(rule, alt)
        );

        let bound = self.emit_items(alt, 3, rule)?;
        let Some(last) = bound.last() else {
            return Err(Diagnostic::new(rule.span, "loop rule has no items"));
        };
        if last.optional {
            return Err(Diagnostic::new(
                rule.span,
                "the repeated element of a loop cannot be optional",
            ));
        }
        let _ = write!(self.out, "            _items.append({})\n", last.var);

        if rule.kind == RuleKind::Loop1 {
            self.out.push_str(
                "\n        if not _items:\n            self.s.reset(_start)\n            return None\n",
            );
        }
        let value = match self.typed() {
            true => "_items".to_string(),
            false => format!("Node({}, _items)", py_str(&rule.name)),
        };
        let _ = write!(self.out, "        return {value}\n");
        Ok(())
    }

    // ---- items --------------------------------------------------------------

    /// Bind each item, leaving the block on the first that does not match.
    ///
    /// `indent` is in four-space units. A loop's items break out of the loop itself,
    /// which needs the cursor reset first; an alternative's fall through to the reset
    /// that follows the block.
    fn emit_items(&mut self, alt: &Alt, indent: usize, rule: &Rule) -> Result<Vec<Bound>> {
        let pad = "    ".repeat(indent);
        let loop_rule = matches!(rule.kind, RuleKind::Loop0 | RuleKind::Loop1);
        let fail = match loop_rule {
            true => format!("\n{pad}    self.s.reset(_mark)\n{pad}    break"),
            false => format!("\n{pad}    break"),
        };

        let mut bound = Vec::new();
        for (i, item) in alt.items.iter().enumerate() {
            let var = format!("v{i}");
            match &item.kind {
                ItemKind::Cut => {
                    let _ = writeln!(self.out, "{pad}_cut = True");
                }

                ItemKind::Forced(inner) => {
                    let expr = self.matcher(inner, rule)?;
                    let expected = self.describe_kind(inner);
                    let _ = write!(
                        self.out,
                        "{pad}{var} = {expr}\n{pad}if {var} is None:\n{pad}    raise self.s.forced_error({})\n",
                        py_str(&expected)
                    );
                    bound.push(Bound {
                        var,
                        optional: false,
                        item: i,
                    });
                }

                ItemKind::Lookahead { positive, inner } => {
                    let expr = self.matcher(inner, rule)?;
                    let test = if *positive { "not _ok" } else { "_ok" };
                    let _ = write!(
                        self.out,
                        "{pad}_la = self.s.mark()\n{pad}_ok = ({expr}) is not None\n{pad}self.s.reset(_la)\n{pad}if {test}:{fail}\n"
                    );
                }

                ItemKind::Optional(inner) => {
                    let expr = self.matcher(inner, rule)?;
                    let _ = writeln!(self.out, "{pad}{var} = {expr}");
                    bound.push(Bound {
                        var,
                        optional: true,
                        item: i,
                    });
                }

                other => {
                    let expr = self.matcher(other, rule)?;
                    let _ = write!(
                        self.out,
                        "{pad}{var} = {expr}\n{pad}if {var} is None:{fail}\n"
                    );
                    bound.push(Bound {
                        var,
                        optional: false,
                        item: i,
                    });
                }
            }
        }
        Ok(bound)
    }

    /// The expression that matches a single leaf. Every one yields a value or `None`,
    /// so there is no second channel to unwrap — a hard failure is an exception.
    fn matcher(&self, kind: &ItemKind, rule: &Rule) -> Result<String> {
        Ok(match kind {
            ItemKind::Rule(id) => {
                format!("self.{}()", self.method_name(self.ir.rule(*id)))
            }
            ItemKind::Token(name) if name == ENDMARKER => "self.s.expect_end()".into(),
            ItemKind::Token(name) => {
                let kind = self.token_index(name, rule)?;
                format!("self.s.expect_kind({kind})  # {name}")
            }
            ItemKind::Keyword(k) => format!("self.s.expect_literal({})", py_str(k)),
            ItemKind::SoftKeyword(k) => {
                let kind = self.token_index("NAME", rule)?;
                format!("self.s.expect_soft_keyword({kind}, {})", py_str(k))
            }
            ItemKind::Optional(_)
            | ItemKind::Lookahead { .. }
            | ItemKind::Forced(_)
            | ItemKind::Cut => {
                return Err(Diagnostic::new(
                    rule.span,
                    "unexpected nested item; the IR should be flat",
                ));
            }
        })
    }

    fn describe_kind(&self, kind: &ItemKind) -> String {
        Notation::new(self.ir).kind(kind)
    }

    /// The children list, for a grammar with no declared AST.
    fn build_children(&self, bound: &[Bound], rule: &Rule) -> String {
        if rule.kind == RuleKind::Gather && bound.len() == 2 {
            return format!(
                "            _children = [{}] + {}.children\n",
                bound[0].var, bound[1].var
            );
        }
        if bound.iter().all(|b| !b.optional) {
            let names: Vec<&str> = bound.iter().map(|b| b.var.as_str()).collect();
            return format!("            _children = [{}]\n", names.join(", "));
        }
        let parts: Vec<String> = bound
            .iter()
            .map(|b| match b.optional {
                true => format!("*([{}] if {} is not None else [])", b.var, b.var),
                false => b.var.clone(),
            })
            .collect();
        format!("            _children = [{}]\n", parts.join(", "))
    }

    /// The value an alternative produces, in typed mode.
    fn alt_value(&self, rule: &Rule, alt: &Alt, bound: &[Bound]) -> Result<String> {
        let types = self.types.as_ref().expect("typed mode");
        let want = types.rule_ty(rule).clone();

        if rule.kind == RuleKind::Gather && bound.len() == 2 {
            return Ok(format!("[{}] + {}", bound[0].var, bound[1].var));
        }

        let mut env: HashMap<String, Binding> = HashMap::new();
        for b in bound {
            let item = &alt.items[b.item];
            if let Some(name) = &item.name {
                env.insert(
                    name.clone(),
                    Binding {
                        var: b.var.clone(),
                        ty: types.item(&item.kind),
                    },
                );
            }
        }

        if let Some(act) = &alt.action {
            let expr = act.expr.as_ref().expect("an AST is declared");
            return Compiler::new(types, env, "_span").compile(expr, &want);
        }

        let candidates = schema::passthrough(alt);
        let [one] = candidates.as_slice() else {
            return Err(Diagnostic::new(
                alt.span,
                format!(
                    "cannot tell what this alternative of `{}` produces",
                    rule.name
                ),
            ));
        };
        let idx = alt
            .items
            .iter()
            .position(|i| std::ptr::eq(i, *one))
            .expect("the candidate came from this alternative");
        let b = bound
            .iter()
            .find(|b| b.item == idx)
            .expect("a candidate is always bound");
        Ok(b.var.clone())
    }
}

/// A Python string literal.
///
/// Non-ASCII goes through as itself — the file is UTF-8 and Python 3 reads it as such,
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
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
