//! The Rust backend.
//!
//! The oracle (`PLAN.md` §8): the generator is written in Rust, so this is the target
//! that is easiest to debug in-process, and every other backend is diffed against it.
//!
//! Two modes, chosen by the grammar rather than by a flag. A grammar with an
//! `ast { … }` block gets typed nodes in a generated arena, built by its actions; one
//! without gets a generic [`Node`](crate::runtime::Node) tree and its actions ignored,
//! because there is nothing to build them into.
//!
//! The emitted shape follows the skeleton every rule function in CPython's `parser.c`
//! has, with the C-specific noise (`goto done`, manual `realloc`, `p->error_indicator`
//! checks) replaced by Rust equivalents:
//!
//! ```text
//! mark = self.mark()
//! for each alternative:
//!     'alt: {  bind each item, or break 'alt;  return Ok(Some(node))  }
//!     self.reset(mark)
//! Ok(None)
//! ```
//!
//! What is *here* rather than in [`crate::backend::emit`] is only the spelling of that
//! skeleton. Two renderings are worth naming because they are where Rust differs most
//! from a dynamic target: failure travels in an `Option` inside a `PResult`, so a rule
//! call needs `?` for the hard-error channel and `let Some(v) = … else` for the soft
//! one; and there is no decorator syntax, so a memoised rule is a one-line wrapper
//! function around a `_body` where Python writes `@memo`.

pub mod action;
pub mod types;

use std::fmt::Write as _;

use crate::backend::target::{
    Backend, Children, Declarations, LoopCtx, Matcher, Naming, RuleCtx, Step, memo_field,
};
use crate::backend::tokens::Tokens;
use crate::backend::types::Types;
use crate::diag::{Result, Span};
use crate::ir::{Ir, Rule};
use crate::regex::{self, Dfa};
use types::quote;

pub struct Options {
    /// Module path where the runtime lives, as written in the generated `use`.
    pub runtime: String,
    /// Name of the generated parser struct.
    pub parser_name: String,
    /// Emit tracing calls. A generator flag rather than a target build flag, since
    /// `cfg`/cargo features have no equivalent in most targets.
    pub trace: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            runtime: "pegen::runtime".into(),
            parser_name: "Parser".into(),
            trace: false,
        }
    }
}

pub fn generate(ir: &Ir, opts: &Options) -> Result<String> {
    let b = Rust {
        opts,
        typed: ir.schema.is_some(),
    };
    crate::backend::emit::generate(ir, &b, opts.trace)
}

pub struct Rust<'o> {
    pub opts: &'o Options,
    /// Whether the grammar declared an AST. Several renderings turn on it — a matcher
    /// yields a `Token` where nodes are typed and a `Node` where they are not.
    pub typed: bool,
}

impl Rust<'_> {
    /// The type a rule's function returns. `Node` is the untyped fallback, which the
    /// shared driver cannot know about because it has no type to spell.
    fn ret(&self, ret_ty: &str) -> String {
        match ret_ty.is_empty() {
            true => "Node".to_string(),
            false => ret_ty.to_string(),
        }
    }

    fn rule_ret(&self, rule: &Rule, types: Option<&Types>) -> String {
        match types {
            Some(t) => self.ty_text(t.rule_ty(rule), t),
            None => "Node".to_string(),
        }
    }
}

impl Backend for Rust<'_> {
    /// Rust has no regex engine, so every pattern is compiled to a DFA the runtime walks
    /// (`PLAN.md` §3). The generated parser therefore has no dependencies at all.
    type Pattern = Dfa;

    fn compile_pattern(&self, re: &str, flags: &str, span: Span) -> Result<Dfa> {
        regex::build(re, flags, span)
    }

    fn typed(&self) -> bool {
        self.typed
    }

    // ---- fixed scaffolding --------------------------------------------------

    fn prelude(&self, ir: &Ir, memoised: &[&Rule], types: Option<&Types>) -> String {
        let rt = &self.opts.runtime;
        let name = &self.opts.parser_name;
        let start = &ir.rule(ir.start).name;

        let (node_import, tree_note) = if self.typed {
            (
                "",
                "Nodes are the types the grammar's `ast { … }` block declares, held in\n// the `Ast` arena at the end of this file.",
            )
        } else {
            (
                " Node,",
                "This grammar declares no `ast { … }` block, so actions are ignored and\n// every rule yields a generic `Node`.",
            )
        };

        // One cache per memoised rule, since each holds that rule's own result type.
        let mut fields = String::new();
        let mut inits = String::new();
        for rule in memoised {
            let ty = self.rule_ret(rule, types);
            let m = memo_field(&self.method_name(rule));
            let _ = writeln!(fields, "    {m}: rt::MemoCache<{ty}>,");
            let _ = write!(inits, ", {m}: Default::default()");
        }
        if self.typed {
            fields.insert_str(0, "    /// Every node built so far.\n    pub ast: Ast,\n");
            inits.insert_str(0, ", ast: Ast::default()");
        }

        let mut out = format!(
            "\
// @generated by pegen. Do not edit.
//
// Start rule: `{start}`.
// {tree_note}

use {rt}::{{self as rt,{node_import} PResult, ParseError, ParserState, tokenize}};

// The token tables are at the end of this file: they are data, and several hundred
// lines of DFA transitions ahead of the parser would bury it.

#[allow(dead_code)]
pub struct {name} {{
    s: ParserState,
{fields}}}

// Lets the runtime's rule decorators — trace, memo, seed-and-grow — reach the cursor.
impl rt::HasState for {name} {{
    fn state(&self) -> &ParserState {{
        &self.s
    }}
    fn state_mut(&mut self) -> &mut ParserState {{
        &mut self.s
    }}
}}

// `non_snake_case` is allowed because synthetic rules are named `_loop0_1`, which becomes
// the method `r__loop0_1`. Keeping the double underscore preserves the correspondence to
// the IR — and to CPython's naming — which is worth more than satisfying the lint.
#[allow(dead_code, unused_variables, unused_labels, non_snake_case, clippy::all)]
impl {name} {{
    pub fn new(tokens: Vec<{rt}::Token>) -> Self {{
        {name} {{ s: ParserState::new(tokens){inits} }}
    }}
"
        );

        // The accessors the memo decorators take as `fn` pointers. A method and a field
        // may share a name in Rust, so each cache is reached by its own name.
        for rule in memoised {
            let ty = self.rule_ret(rule, types);
            let m = memo_field(&self.method_name(rule));
            let _ = write!(
                out,
                "
    fn {m}(&mut self) -> &mut rt::MemoCache<{ty}> {{
        &mut self.{m}
    }}
"
            );
        }
        out
    }

    fn entry_point(&self, start: &RuleCtx) -> String {
        let method = &start.method;

        // Typed nodes are handles into the arena, so the arena has to come back with the
        // root — a handle on its own would mean nothing.
        let (ret, ok) = match self.typed {
            true => ("Parsed", "Ok(Parsed { ast: p.ast, root })"),
            false => ("Node", "Ok(root)"),
        };

        format!(
            "
    /// Parse `source`, returning the tree the start rule produced.
    pub fn parse(source: &str) -> Result<{ret}, ParseError> {{
        let tokens = tokenize(source, &TABLE)?;
        let mut p = Self::new(tokens);
        match p.{method}()? {{
            Some(root) => {ok},
            None => Err(ParseError {{
                msg: \"syntax error\".to_string(),
                pos: p.s.byte_pos(),
            }}),
        }}
    }}
"
        )
    }

    fn rules_end(&self) -> String {
        "}\n".to_string()
    }

    /// The token tables, emitted last.
    ///
    /// Rust does not care where a `const` sits, and a reader opening the file wants the
    /// parser, not a wall of transition ranges. A target with declare-before-use rules
    /// would have to emit these first.
    fn token_tables(&self, t: &Tokens<Dfa>, literals: &[&str]) -> String {
        let literals = literals.iter().map(|l| quote(l)).collect::<Vec<_>>().join(", ");
        let token_names = t.names.iter().map(|n| quote(n)).collect::<Vec<_>>().join(", ");
        let dfas: String = t.all().enumerate().map(|(i, d)| dfa_const(i, d)).collect();
        let token_patterns = t
            .patterns
            .iter()
            .enumerate()
            .map(|(i, (k, _))| format!("({k}, rt::Dfa {{ states: DFA_{i} }})"))
            .collect::<Vec<_>>()
            .join(", ");
        let skip_start = t.patterns.len();
        let skip_patterns = (skip_start..skip_start + t.skip.len())
            .map(|i| format!("rt::Dfa {{ states: DFA_{i} }}"))
            .collect::<Vec<_>>()
            .join(", ");

        format!(
            "
// ---- token tables ----------------------------------------------------------

/// Punctuation the grammar mentions, longest first, so that the tokeniser matches `**`
/// as one token rather than two. Alphanumeric literals are absent: those arrive as
/// identifiers and are matched by text.
const LITERALS: &[&str] = &[{literals}];

/// Token types, in declaration order — the index is the kind generated code matches on.
const TOKEN_NAMES: &[&str] = &[{token_names}];

const TABLE: rt::TokenTable = rt::TokenTable {{
    names: TOKEN_NAMES,
    patterns: TOKEN_PATTERNS,
    skip: SKIP_PATTERNS,
    literals: LITERALS,
}};

/// `(kind, automaton)`. First match wins, so order is significant.
const TOKEN_PATTERNS: &[(u32, rt::Dfa)] = &[{token_patterns}];

/// Matched and discarded: whitespace, comments.
const SKIP_PATTERNS: &[rt::Dfa] = &[{skip_patterns}];

// Each pattern compiled to a DFA by the generator. The runtime walks these and never
// sees a regex, which is what keeps the token definitions portable data.
{dfas}"
        )
    }

    // ---- rules --------------------------------------------------------------

    fn rule_open(&self, cx: &RuleCtx) -> String {
        let (method, name, cache) = (&cx.method, &cx.rule.name, &cx.memo_field);
        let ret = self.ret(&cx.ret_ty);

        // Left-recursive rules need the memo cache to hold the seed, so they get one
        // whether or not the grammar asked for `(memo)`.
        let decorator = match (cx.left_rec, cx.memo) {
            (true, _) => Some(format!(
                "rt::memo_left_rec(_p, Self::{cache}, Self::{method}_body)"
            )),
            (false, true) => Some(format!("rt::memo(_p, Self::{cache}, Self::{method}_body)")),
            (false, false) => None,
        };

        // The body only needs a function of its own when something wraps it. Where that
        // does not happen the rule is one function, and the split stays a signal that
        // this rule is memoised.
        let mut out = String::new();
        let body_fn = match cx.wrapped() {
            false => method.clone(),
            true => {
                let call = match (&decorator, cx.trace) {
                    (Some(d), false) => d.replace("_p", "self"),
                    (Some(d), true) => format!("rt::traced(\"{name}\", self, |_p| {d})"),
                    (None, _) => format!("rt::traced(\"{name}\", self, Self::{method}_body)"),
                };
                let _ = write!(
                    out,
                    "
    fn {method}(&mut self) -> PResult<{ret}> {{
        {call}
    }}
"
                );
                format!("{method}_body")
            }
        };

        let _ = write!(out, "\n    fn {body_fn}(&mut self) -> PResult<{ret}> {{\n");
        out
    }

    fn rule_close(&self, _cx: &RuleCtx) -> String {
        "    }\n".to_string()
    }

    /// One deeper than an alternative's, because the loop's own block wraps it.
    fn loop_indent(&self) -> usize {
        4
    }

    // ---- alternatives -------------------------------------------------------

    fn alts_open(&self, has_cut: bool) -> String {
        let mut out = String::from("        let _mark = self.s.mark();\n");
        // `~` commits to an alternative: if the rest of it fails, the *rule* fails
        // rather than falling through to the next alternative. One flag serves them all,
        // because a cut alternative returns before the next one is reached.
        if has_cut {
            out.push_str("        let mut _cut = false;\n");
        }
        out
    }

    fn alt_open(&self, i: usize, comment: &str) -> String {
        format!("\n        // {comment}\n        'alt{i}: {{\n")
    }

    fn alt_return(&self, _i: usize, value: &str) -> String {
        // Every node built by this alternative shares its span: from the token the
        // alternative started on to the last one it consumed.
        format!(
            "            let _span = self.s.span_from(_mark);\n            return Ok(Some({value}));\n"
        )
    }

    fn generic_return(&self, _i: usize, rule: &str, children: &Children) -> String {
        format!(
            "{}            return Ok(Some(Node::rule(\"{rule}\", _children)));\n",
            build_children(children)
        )
    }

    fn alt_close(&self, _i: usize, has_cut: bool) -> String {
        let mut out = String::from("        }\n        self.s.reset(_mark);\n");
        // Only after an alternative that could have set the flag. Anywhere else it is
        // provably false: a cut alternative returns at its own guard, so control never
        // carries a set flag into the next one.
        if has_cut {
            out.push_str("        if _cut { return Ok(None); }\n");
        }
        out
    }

    fn alts_end(&self) -> String {
        "\n        Ok(None)\n".to_string()
    }

    // ---- loops --------------------------------------------------------------

    fn loop_open(&self, cx: &LoopCtx) -> String {
        let elem = self.ret(&cx.elem_ty);
        let comment = cx.comment;
        format!(
            "        let _start = self.s.mark();
        let mut _items: Vec<{elem}> = Vec::new();
        'outer: loop {{
            let _mark = self.s.mark();
            // {comment}
            'alt0: {{
"
        )
    }

    fn loop_push(&self, _cx: &LoopCtx, var: &str) -> String {
        format!(
            "                _items.push({var});
                continue 'outer;
            }}
            self.s.reset(_mark);
            break 'outer;
        }}
"
        )
    }

    fn loop_close(&self, cx: &LoopCtx, value: &str) -> String {
        match cx.min_one {
            true => format!(
                "
        if _items.is_empty() {{
            self.s.reset(_start);
            return Ok(None);
        }}
        Ok(Some({value}))
"
            ),
            false => format!("\n        Ok(Some({value}))\n"),
        }
    }

    fn generic_list(&self, rule: &str, items: &str) -> String {
        format!("Node::rule({}, {items})", quote(rule))
    }

    fn gather_value(&self, first: &str, rest: &str) -> String {
        format!("{{ let mut _v = vec![{first}]; _v.extend({rest}); _v }}")
    }

    // ---- items --------------------------------------------------------------

    fn step_cut(&self, s: &Step) -> String {
        format!("{}_cut = true;\n", s.pad)
    }

    fn step_match(&self, s: &Step, var: &str, m: &Matcher) -> String {
        format!(
            "{pad}let Some({var}) = {} else {{ break 'alt{}; }};\n",
            self.matcher(m),
            s.alt,
            pad = s.pad,
        )
    }

    fn step_forced(&self, s: &Step, var: &str, m: &Matcher, expected: &str) -> String {
        format!(
            "{pad}let Some({var}) = {} else {{\
             \n{pad}    return Err(self.s.forced_error({}));\
             \n{pad}}};\n",
            self.matcher(m),
            self.str_lit(expected),
            pad = s.pad,
        )
    }

    fn step_lookahead(&self, s: &Step, m: &Matcher, positive: bool) -> String {
        let test = match positive {
            true => "!_ok",
            false => "_ok",
        };
        format!(
            "{pad}{{
{pad}    let _la = self.s.mark();
{pad}    let _ok = {}.is_some();
{pad}    self.s.reset(_la);
{pad}    if {test} {{ break 'alt{}; }}
{pad}}}
",
            self.matcher(m),
            s.alt,
            pad = s.pad,
        )
    }

    fn step_optional(&self, s: &Step, var: &str, m: &Matcher) -> String {
        format!("{}let {var} = {};\n", s.pad, self.matcher(m))
    }

    fn matcher(&self, m: &Matcher) -> String {
        // The token matchers all yield a `Token`. Typed code wants exactly that; generic
        // code wants it as a tree node, so it is wrapped here rather than at every use.
        let tok = |expr: String| match self.typed {
            true => expr,
            false => format!("{expr}.map(Node::Token)"),
        };

        match m {
            // The one matcher with a hard-error channel to unwrap: a rule can fail the
            // whole parse, where a token match only fails to match.
            Matcher::Rule { method } => format!("self.{method}()?"),
            Matcher::EndMarker => tok("self.s.expect_end()".into()),
            Matcher::Token { kind, name } => {
                tok(format!("self.s.expect_kind({kind} /* {name} */)"))
            }
            Matcher::Literal { text } => tok(format!("self.s.expect_literal({})", quote(text))),
            Matcher::SoftKeyword { kind, text } => {
                tok(format!("self.s.expect_soft_keyword({kind}, {})", quote(text)))
            }
        }
    }
}

/// Assemble the children vector from the bound variables.
fn build_children(children: &Children) -> String {
    let pad = "            ";
    match children {
        // Splicing the loop's children in place of the node itself turns a nested pair
        // into a flat list, which is what the grammar author wrote and what makes the
        // tree readable.
        Children::Gather { first, rest } => format!(
            "{pad}let mut _children: Vec<Node> = vec![{first}];\n\
             {pad}if let Node::Rule {{ children, .. }} = {rest} {{\n\
             {pad}    _children.extend(children);\n\
             {pad}}}\n"
        ),
        Children::All(vars) => format!(
            "{pad}let _children: Vec<Node> = vec![{}];\n",
            vars.join(", ")
        ),
        Children::Mixed(bound) => {
            let mut s = format!("{pad}let mut _children: Vec<Node> = Vec::new();\n");
            for b in *bound {
                let _ = match b.optional {
                    true => writeln!(s, "{pad}if let Some(_x) = {} {{ _children.push(_x); }}", b.var),
                    false => writeln!(s, "{pad}_children.push({});", b.var),
                };
            }
            s
        }
    }
}

/// Render one automaton as a `const` table.
fn dfa_const(i: usize, dfa: &Dfa) -> String {
    let mut out = format!("const DFA_{i}: &[rt::DfaState] = &[\n");
    for st in &dfa.states {
        let t = st
            .transitions
            .iter()
            .map(|(lo, hi, to)| format!("({lo}, {hi}, {to})"))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "    rt::DfaState {{ transitions: &[{t}], accepting: {} }},",
            st.accepting
        );
    }
    out.push_str("];\n");
    out
}
