//! The Rust backend.
//!
//! Deliberately **concrete**: no trait, no abstraction layer. Per `PLAN.md` §8, the trait
//! is extracted at milestone 6 when a second backend exists and the real axes of
//! variation are visible. Guessing that interface from one target would be guessing.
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

pub mod action;
pub mod types;

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::ast::Ty;
use crate::diag::{Diagnostic, Result};
use crate::ir::{Alt, Ir, Item, ItemKind, Rule, RuleKind};
use crate::regex::{self, Dfa};
use action::{Binding, Compiler};
use types::Types;
/// Synthesised by the tokeniser rather than declared, so it is never in the table.
const ENDMARKER: &str = "ENDMARKER";

/// What a grammar gets when it declares no `tokens { … }` block, so that grammars
/// written before the block existed still generate. Ordered: first match wins.
const DEFAULT_TOKENS: &[(&str, &[&str])] = &[
    ("NAME", &["[A-Za-z_][A-Za-z0-9_]*"]),
    ("NUMBER", &[r"[0-9]+(\.[0-9]+)?"]),
    ("STRING", &[r#""(?:[^"\\]|\\.)*""#, r"'(?:[^'\\]|\\.)*'"]),
    ("skip", &[r"[ \t\r\n]+"]),
];

/// The token types of one grammar, with every pattern compiled to an automaton.
///
/// Rust has no regex in its standard library, so the alternatives are a crate dependency
/// or a table. A table is also what a C backend will need, whereas a Python or JavaScript
/// backend would skip this entirely and emit the pattern source for `re` / `RegExp`.
/// Compiling here is this backend's answer, not the pipeline's.
struct Tokens {
    names: Vec<String>,
    /// `(index into names, automaton)`, in declaration order.
    patterns: Vec<(usize, Dfa)>,
    skip: Vec<Dfa>,
}

impl Tokens {
    fn new(ir: &Ir) -> Result<Tokens> {
        let mut t = Tokens { names: Vec::new(), patterns: Vec::new(), skip: Vec::new() };
        let fallback = ir.rule(ir.start).span;

        if ir.tokens.is_empty() {
            for (name, pats) in DEFAULT_TOKENS {
                let dfas = pats
                    .iter()
                    .map(|p| regex::build(p, "", fallback))
                    .collect::<Result<Vec<_>>>()?;
                t.add(name, dfas);
            }
        } else {
            for def in &ir.tokens {
                let dfas = def
                    .patterns
                    .iter()
                    .map(|p| regex::build(&p.regex, &p.flags, p.span))
                    .collect::<Result<Vec<_>>>()?;
                t.add(&def.name, dfas);
            }
        }
        Ok(t)
    }

    fn add(&mut self, name: &str, dfas: Vec<Dfa>) {
        if name == crate::ir::TokenDef::SKIP {
            self.skip.extend(dfas);
            return;
        }
        let idx = self.names.len();
        self.names.push(name.to_string());
        self.patterns.extend(dfas.into_iter().map(|d| (idx, d)));
    }

    /// Every automaton in emission order, so each gets a stable `DFA_n` name.
    fn all(&self) -> impl Iterator<Item = &Dfa> {
        self.patterns.iter().map(|(_, d)| d).chain(self.skip.iter())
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
    let types = match &ir.schema {
        Some(schema) => Some(Types::new(ir, schema)?),
        None => None,
    };
    Gen { ir, opts, tokens: Tokens::new(ir)?, types, out: String::new() }.run()
}

struct Gen<'a> {
    ir: &'a Ir,
    opts: &'a Options,
    tokens: Tokens,
    /// Present exactly when the grammar declared an AST, which is what selects typed
    /// emission over the generic `Node` tree.
    types: Option<Types<'a>>,
    out: String,
}

/// How to call a matcher, and whether the call can fail hard.
struct Matcher {
    /// Rust expression evaluating to `Option<Node>` (or `PResult` when `fallible`).
    expr: String,
    /// Whether the expression needs `?` to unwrap the hard-error channel.
    fallible: bool,
}

impl Matcher {
    /// The expression as an `Option<Node>`.
    fn call(&self) -> String {
        if self.fallible { format!("{}?", self.expr) } else { self.expr.clone() }
    }
}

impl<'a> Gen<'a> {
    fn run(mut self) -> Result<String> {
        // Seed-and-grow covers direct left recursion only; indirect cycles would still
        // recurse at the same position and overflow the stack.
        if let Some(rule) = self.ir.rules.iter().find(|r| r.left_recursive_indirect) {
            return Err(Diagnostic::new(
                rule.span,
                format!("rule `{}` is indirectly left-recursive", rule.name),
            )
            .note("seed-and-grow handles direct left recursion only; see `PLAN.md` §6.3")
            .note("rewrite the cycle so the recursion is direct, or use repetition"));
        }

        // Nothing honours `(error)` yet, and ungated it would run in the normal pass and
        // reject valid input — wrong, not merely unhelpful.
        if let Some(rule) = self.ir.rules.iter().find(|r| r.second_pass_only) {
            return Err(Diagnostic::new(
                rule.span,
                format!("rule `{}` is an error-recovery rule", rule.name),
            )
            .note(
                "`(error)` rules must be gated to the second, error-reporting pass; the \
                 two-pass driver arrives in milestone 9",
            )
            .note(
                "emitting one as an ordinary alternative would let it match during a \
                 normal parse and reject valid input",
            ));
        }

        if let Some(types) = &self.types {
            action::check_arena_fields(types)?;
        }

        // Entry point first, next to `new`. A declare-before-use target would emit last.
        self.prelude()?;
        self.entry_point();
        for rule in &self.ir.rules {
            self.rule(rule)?;
        }
        self.out.push_str("}\n");
        if let Some(types) = &self.types {
            let root = types.rust(types.rule_ty(self.ir.rule(self.ir.start)));
            self.out.push_str(&action::declarations(types)?);
            let _ = write!(
                self.out,
                "
/// A successful parse: every node, and a handle to the one the start rule produced.
/// The handle is only meaningful against this `ast`.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Parsed {{
    pub ast: Ast,
    pub root: {root},
}}
"
            );
        }
        self.token_tables();
        Ok(self.out)
    }

    /// Whether the grammar declared an AST, and so gets typed nodes.
    fn typed(&self) -> bool {
        self.types.is_some()
    }

    /// The Rust type a rule's function returns.
    fn ret_ty(&self, rule: &Rule) -> String {
        match &self.types {
            Some(t) => t.rust(t.rule_ty(rule)),
            None => "Node".to_string(),
        }
    }

    /// Rules that need a memo cache: those asking for one, plus the left-recursive ones,
    /// which need somewhere to keep the seed whether or not the grammar asked.
    fn memoised(&self) -> Vec<&Rule> {
        self.ir.rules.iter().filter(|r| r.memo || r.left_recursive).collect()
    }

    // ---- fixed scaffolding --------------------------------------------------

    fn prelude(&mut self) -> Result<()> {
        let rt = &self.opts.runtime;
        let name = &self.opts.parser_name;
        let start = &self.ir.rule(self.ir.start).name;

        let (node_import, tree_note) = if self.typed() {
            ("", "Nodes are the types the grammar's `ast { … }` block declares, held in\n// the `Ast` arena at the end of this file.")
        } else {
            (
                " Node,",
                "This grammar declares no `ast { … }` block, so actions are ignored and\n// every rule yields a generic `Node`.",
            )
        };

        // One cache per memoised rule, since each holds that rule's own result type.
        let mut fields = String::new();
        let mut inits = String::new();
        for rule in self.memoised() {
            let ty = self.ret_ty(rule);
            let m = self.memo_field(rule);
            let _ = writeln!(fields, "    {m}: rt::MemoCache<{ty}>,");
            let _ = write!(inits, ", {m}: Default::default()");
        }
        if self.typed() {
            fields.insert_str(0, "    /// Every node built so far.\n    pub ast: Ast,\n");
            inits.insert_str(0, ", ast: Ast::default()");
        }

        let _ = write!(
            self.out,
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
        let accessors: String = self
            .memoised()
            .iter()
            .map(|rule| {
                let (ty, m) = (self.ret_ty(rule), self.memo_field(rule));
                format!(
                    "
    fn {m}(&mut self) -> &mut rt::MemoCache<{ty}> {{
        &mut self.{m}
    }}
"
                )
            })
            .collect();
        self.out.push_str(&accessors);
        Ok(())
    }

    fn memo_field(&self, rule: &Rule) -> String {
        format!("m_{}", self.method_name(rule))
    }

    /// The token tables, emitted last.
    ///
    /// Rust does not care where a `const` sits, and a reader opening the file wants the
    /// parser, not a wall of transition ranges. A target with declare-before-use rules
    /// would have to emit these first.
    fn token_tables(&mut self) {
        let literals = self.punctuation_literals();
        let token_names =
            self.tokens.names.iter().map(|n| quote(n)).collect::<Vec<_>>().join(", ");
        let dfas: String =
            self.tokens.all().enumerate().map(|(i, d)| dfa_const(i, d)).collect();
        let token_patterns = self
            .tokens
            .patterns
            .iter()
            .enumerate()
            .map(|(i, (k, _))| format!("({k}, rt::Dfa {{ states: DFA_{i} }})"))
            .collect::<Vec<_>>()
            .join(", ");
        let skip_start = self.tokens.patterns.len();
        let skip_patterns = (skip_start..skip_start + self.tokens.skip.len())
            .map(|i| format!("rt::Dfa {{ states: DFA_{i} }}"))
            .collect::<Vec<_>>()
            .join(", ");

        let _ = write!(
            self.out,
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
        );
    }

    fn entry_point(&mut self) {
        let rule = self.ir.rule(self.ir.start);
        let start = self.method_name(rule);

        // Typed nodes are handles into the arena, so the arena has to come back with the
        // root — a handle on its own would mean nothing.
        let (ret, ok) = if self.typed() {
            ("Parsed", "Ok(Parsed { ast: p.ast, root })")
        } else {
            ("Node", "Ok(root)")
        };

        let _ = write!(
            self.out,
            "
    /// Parse `source`, returning the tree the start rule produced.
    pub fn parse(source: &str) -> Result<{ret}, ParseError> {{
        let tokens = tokenize(source, &TABLE)?;
        let mut p = Self::new(tokens);
        match p.{start}()? {{
            Some(root) => {ok},
            None => Err(ParseError {{
                msg: \"syntax error\".to_string(),
                pos: p.s.byte_pos(),
            }}),
        }}
    }}
"
        );
    }

    /// Every punctuation literal the grammar mentions, longest first.
    ///
    /// Alphanumeric literals such as `'true'` are excluded: the tokeniser produces those
    /// as identifiers, and matching them here would split `truthy` into `true` + `thy`.
    fn punctuation_literals(&self) -> String {
        let mut lits: Vec<&str> = Vec::new();
        for rule in &self.ir.rules {
            for alt in &rule.alts {
                for item in &alt.items {
                    collect_keywords(&item.kind, &mut lits);
                }
            }
        }

        lits.retain(|l| {
            !l.is_empty() && !l.chars().next().unwrap().is_alphanumeric() && !l.starts_with('_')
        });
        lits.sort_unstable();
        lits.dedup();
        // Longest first, so the tokeniser's first match is the greediest one.
        lits.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()));

        lits.iter().map(|l| quote(l)).collect::<Vec<_>>().join(", ")
    }

    /// Resolve a token name to its table index.
    fn token_index(&self, name: &str, rule: &Rule) -> Result<usize> {
        if let Some(i) = self.tokens.names.iter().position(|n| n == name) {
            return Ok(i);
        }
        let known = self.tokens.names.join(", ");
        let mut d = Diagnostic::new(rule.span, format!("unknown token type `{name}`"));
        if self.ir.tokens.is_empty() {
            d = d.note(format!("this grammar declares no `tokens {{ … }}` block, so the \
                                built-in set applies: {known}, {ENDMARKER}"));
        } else {
            d = d.note(format!("declared token types: {known}, {ENDMARKER}"));
        }
        Err(d)
    }

    /// Rule names are prefixed to form method names.
    ///
    /// This is also how reserved words are handled: a rule called `if`, `loop` or `type`
    /// would otherwise emit a method name that does not compile. The prefix makes every
    /// rule name safe without a per-target keyword list.
    fn method_name(&self, rule: &Rule) -> String {
        format!("r_{}", rule.name)
    }

    // ---- rules --------------------------------------------------------------

    fn rule(&mut self, rule: &Rule) -> Result<()> {
        let method = self.method_name(rule);
        let name = &rule.name;

        // Left-recursive rules need the memo cache to hold the seed, so they get it
        // whether or not the grammar asked for `(memo)`.
        let cache = self.memo_field(rule);
        let decorator = match (rule.left_recursive, rule.memo) {
            (true, _) => Some(format!(
                "rt::memo_left_rec(_p, Self::{cache}, Self::{method}_body)"
            )),
            (false, true) => {
                Some(format!("rt::memo(_p, Self::{cache}, Self::{method}_body)"))
            }
            (false, false) => None,
        };

        // The body only needs a function of its own when something wraps it. Where that
        // does not happen the rule is one function, and the split stays a signal that
        // this rule is memoised.
        let split = decorator.is_some() || self.opts.trace;
        let body_fn = if split { format!("{method}_body") } else { method.clone() };

        if split {
            let call = match (&decorator, self.opts.trace) {
                (Some(d), false) => d.replace("_p", "self"),
                (Some(d), true) => format!("rt::traced(\"{name}\", self, |_p| {d})"),
                (None, _) => format!("rt::traced(\"{name}\", self, Self::{method}_body)"),
            };
            let ret = self.ret_ty(rule);
            let _ = write!(
                self.out,
                "
    fn {method}(&mut self) -> PResult<{ret}> {{
        {call}
    }}
"
            );
        }

        let ret = self.ret_ty(rule);
        let _ = write!(self.out, "\n    fn {body_fn}(&mut self) -> PResult<{ret}> {{\n");

        match rule.kind {
            RuleKind::Loop0 | RuleKind::Loop1 => self.loop_body(rule)?,
            _ => self.alts_body(rule)?,
        }

        self.out.push_str("    }\n");
        Ok(())
    }

    /// The ordinary shape: try each alternative, resetting between them.
    fn alts_body(&mut self, rule: &Rule) -> Result<()> {
        self.out.push_str("        let _mark = self.s.mark();\n");

        // `~` commits to an alternative: if the rest of it fails, the *rule* fails
        // rather than falling through to the next alternative. One flag serves them all,
        // because a cut alternative returns before the next one is reached.
        if rule.alts.iter().any(alt_has_cut) {
            self.out.push_str("        let mut _cut = false;\n");
        }

        for (i, alt) in rule.alts.iter().enumerate() {
            let _ = write!(self.out, "\n        // {}\n", self.describe(rule, alt));
            let _ = write!(self.out, "        'alt{i}: {{\n");

            let bound = self.emit_items(alt, i, 3, rule)?;
            let result = if self.typed() {
                // Every node built by this alternative shares its span: from the token
                // the alternative started on to the last one it consumed.
                let value = self.alt_value(rule, alt, &bound)?;
                format!("            let _span = self.s.span_from(_mark);\n            return Ok(Some({value}));\n")
            } else {
                let children = self.build_children(&bound, rule, 3);
                format!(
                    "{children}            return Ok(Some(Node::rule(\"{}\", _children)));\n",
                    rule.name
                )
            };
            self.out.push_str(&result);
            let _ = write!(self.out, "        }}\n        self.s.reset(_mark);\n");
            // Only after an alternative that could have set the flag. Anywhere else it
            // is provably false: a cut alternative returns at its own guard, so control
            // never carries a set flag into the next one.
            if alt_has_cut(alt) {
                self.out.push_str("        if _cut { return Ok(None); }\n");
            }
        }

        self.out.push_str("\n        Ok(None)\n");
        Ok(())
    }

    /// The value an alternative produces, in typed mode: its action, or the one item
    /// that passes through.
    fn alt_value(&self, rule: &Rule, alt: &Alt, bound: &[Bound]) -> Result<String> {
        let types = self.types.as_ref().expect("typed mode");
        let want = types.rule_ty(rule).clone();

        // A gather rule is `e _loop0_M`: the first element, then the rest. Splicing them
        // is what makes `s.e+` one flat list rather than a pair.
        if rule.kind == RuleKind::Gather && bound.len() == 2 {
            return Ok(format!(
                "{{ let mut _v = vec![{}]; _v.extend({}); _v }}",
                bound[0].var, bound[1].var
            ));
        }

        let mut env: HashMap<String, Binding> = HashMap::new();
        for b in bound {
            let item = &alt.items[b.item];
            if let Some(name) = &item.name {
                let ty = types.item(&item.kind);
                env.insert(name.clone(), Binding { var: b.var.clone(), ty });
            }
        }

        if let Some(act) = &alt.action {
            let expr = act.expr.as_ref().expect("an AST is declared");
            return Compiler::new(types, env, "_span").compile(expr, &want);
        }

        let candidates = types::passthrough(alt);
        let [one] = candidates.as_slice() else {
            return Err(Diagnostic::new(
                alt.span,
                format!("cannot tell what this alternative of `{}` produces", rule.name),
            )
            .note("give it an action, or bind the one item that is the result"));
        };
        let idx = alt
            .items
            .iter()
            .position(|i| std::ptr::eq(i, *one))
            .expect("the candidate came from this alternative");
        let b = bound
            .iter()
            .find(|b| b.item == idx)
            .expect("a pass-through candidate is always bound");
        Ok(action::coerce(b.var.clone(), &types.item(&one.kind), &want))
    }

    /// `e*` and `e+`: repeat the single alternative until it stops matching.
    fn loop_body(&mut self, rule: &Rule) -> Result<()> {
        debug_assert_eq!(rule.alts.len(), 1, "loop rules have exactly one alternative");
        let alt = &rule.alts[0];

        let elem = match &self.types {
            Some(t) => match t.rule_ty(rule) {
                Ty::List(inner) => t.rust(inner),
                other => t.rust(other),
            },
            None => "Node".to_string(),
        };

        let _ = write!(
            self.out,
            "        let _start = self.s.mark();
        let mut _items: Vec<{elem}> = Vec::new();
        'outer: loop {{
            let _mark = self.s.mark();
            // {}
            'alt0: {{
",
            self.describe(rule, alt)
        );

        let bound = self.emit_items(alt, 0, 4, rule)?;

        // The repeated element is the last item. For a gather's loop rule
        // (`_loop0_M: sep e`) that drops the separator, which is what the notation
        // promises: "the generated parse tree does not include the separator".
        let Some(last) = bound.last() else {
            return Err(Diagnostic::new(rule.span, "loop rule has no items"));
        };
        if last.optional {
            return Err(Diagnostic::new(
                rule.span,
                "the repeated element of a loop cannot be optional",
            ));
        }

        let _ = write!(
            self.out,
            "                _items.push({});
                continue 'outer;
            }}
            self.s.reset(_mark);
            break 'outer;
        }}
",
            last.var
        );

        // A loop is the one rule whose value is not built by an action: it is the list
        // it just collected, or the same list wrapped as a generic node.
        let value = match self.typed() {
            true => "_items".to_string(),
            false => format!("Node::rule({}, _items)", quote(&rule.name)),
        };

        if rule.kind == RuleKind::Loop1 {
            let _ = write!(
                self.out,
                "
        if _items.is_empty() {{
            self.s.reset(_start);
            return Ok(None);
        }}
        Ok(Some({value}))
"
            );
        } else {
            let _ = write!(self.out, "\n        Ok(Some({value}))\n");
        }
        Ok(())
    }

    // ---- items --------------------------------------------------------------

    fn emit_items(
        &mut self,
        alt: &Alt,
        alt_idx: usize,
        indent: usize,
        rule: &Rule,
    ) -> Result<Vec<Bound>> {
        let pad = "    ".repeat(indent);
        let mut bound = Vec::new();

        for (i, item) in alt.items.iter().enumerate() {
            let var = format!("v{i}");
            match &item.kind {
                // Matches nothing and binds nothing; it only records that everything
                // after it in this alternative is now committed.
                ItemKind::Cut => {
                    let _ = writeln!(self.out, "{pad}_cut = true;");
                }
                // `&&e` fails through the hard-error channel instead of backtracking,
                // keeping the position where the grammar stopped agreeing.
                ItemKind::Forced(inner) => {
                    let m = self.matcher(inner, rule)?;
                    let expected = quote(&self.describe_kind(inner));
                    let _ = writeln!(
                        self.out,
                        "{pad}let Some({var}) = {} else {{\
                         \n{pad}    return Err(self.s.forced_error({expected}));\
                         \n{pad}}};",
                        m.call()
                    );
                    bound.push(Bound { var, optional: false, item: i });
                }

                ItemKind::Lookahead { positive, inner } => {
                    let m = self.matcher(inner, rule)?;
                    let test = if *positive { "!_ok" } else { "_ok" };
                    let _ = write!(
                        self.out,
                        "{pad}{{
{pad}    let _la = self.s.mark();
{pad}    let _ok = {}.is_some();
{pad}    self.s.reset(_la);
{pad}    if {test} {{ break 'alt{alt_idx}; }}
{pad}}}
",
                        m.call()
                    );
                }

                ItemKind::Optional(inner) => {
                    let m = self.matcher(inner, rule)?;
                    let _ = writeln!(self.out, "{pad}let {var} = {};", m.call());
                    bound.push(Bound { var, optional: true, item: i });
                }

                other => {
                    let m = self.matcher(other, rule)?;
                    let _ = writeln!(
                        self.out,
                        "{pad}let Some({var}) = {} else {{ break 'alt{alt_idx}; }};",
                        m.call()
                    );
                    bound.push(Bound { var, optional: false, item: i });
                }
            }
        }
        Ok(bound)
    }

    /// The expression that matches a single leaf.
    fn matcher(&self, kind: &ItemKind, rule: &Rule) -> Result<Matcher> {
        // The matchers all yield a `Token`. Typed code wants exactly that; generic code
        // wants it as a tree node, so it is wrapped here rather than at every use.
        let tok = |expr: String| Matcher {
            expr: match self.typed() {
                true => expr,
                false => format!("{expr}.map(Node::Token)"),
            },
            fallible: false,
        };

        Ok(match kind {
            ItemKind::Rule(id) => {
                let callee = self.method_name(self.ir.rule(*id));
                Matcher { expr: format!("self.{callee}()"), fallible: true }
            }
            ItemKind::Token(name) if name == ENDMARKER => tok("self.s.expect_end()".into()),
            ItemKind::Token(name) => {
                let kind = self.token_index(name, rule)?;
                tok(format!("self.s.expect_kind({kind} /* {name} */)"))
            }
            ItemKind::Keyword(k) => tok(format!("self.s.expect_literal({})", quote(k))),
            // A soft keyword is an identifier matched by text, so it needs to know which
            // declared type the identifiers are. By convention that is `NAME`.
            ItemKind::SoftKeyword(k) => {
                let kind = self.token_index("NAME", rule)?;
                tok(format!("self.s.expect_soft_keyword({kind}, {})", quote(k)))
            }
            // Nesting beyond one level cannot occur: the desugarer lifts groups into
            // rules, so an inner kind is always a leaf.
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

    /// Assemble the children vector from the bound variables.
    fn build_children(&self, bound: &[Bound], rule: &Rule, indent: usize) -> String {
        let pad = "    ".repeat(indent);

        // A gather rule is `e _loop0_M`; splicing the loop's children in place of the
        // node itself turns a nested pair into a flat list, which is what the grammar
        // author wrote and what makes the tree readable.
        if rule.kind == RuleKind::Gather && bound.len() == 2 {
            return format!(
                "{pad}let mut _children: Vec<Node> = vec![{}];\n\
                 {pad}if let Node::Rule {{ children, .. }} = {} {{\n\
                 {pad}    _children.extend(children);\n\
                 {pad}}}\n",
                bound[0].var, bound[1].var
            );
        }

        if bound.iter().all(|b| !b.optional) {
            let names: Vec<&str> = bound.iter().map(|b| b.var.as_str()).collect();
            return format!("{pad}let _children: Vec<Node> = vec![{}];\n", names.join(", "));
        }

        let mut s = format!("{pad}let mut _children: Vec<Node> = Vec::new();\n");
        for b in bound {
            if b.optional {
                let _ = write!(
                    s,
                    "{pad}if let Some(_x) = {} {{ _children.push(_x); }}\n",
                    b.var
                );
            } else {
                let _ = write!(s, "{pad}_children.push({});\n", b.var);
            }
        }
        s
    }

    /// A short rendering of an alternative, emitted as a comment above its code — the
    /// same courtesy `parser.c` extends, and what makes generated output navigable.
    ///
    /// A declared alternative is **quoted from the grammar file**, because that is the
    /// one rendering guaranteed to match what the author wrote. Reconstructing it from
    /// the desugared items cannot: `[args]` and `args?` are the same thing by the time
    /// the backend sees them, so the brackets are already gone.
    fn describe(&self, rule: &Rule, alt: &Alt) -> String {
        if rule.kind == RuleKind::Declared
            && let Some(text) = self.quote(alt)
        {
            return text;
        }
        // A synthetic rule has no source of its own — its span covers the construct it
        // was lifted out of, not this alternative — so rebuild it from the items.
        self.describe_items(alt)
    }

    /// An alternative rebuilt from its desugared items, for the rules nobody wrote.
    fn describe_items(&self, alt: &Alt) -> String {
        let parts: Vec<String> = alt.items.iter().map(|i| self.describe_item(i)).collect();
        parts.join(" ")
    }

    /// The alternative as written, minus its action, on one line.
    fn quote(&self, alt: &Alt) -> Option<String> {
        let end = match &alt.action {
            Some(a) => a.span.start.offset,
            None => alt.span.end.offset,
        };
        let text = self.ir.source.get(alt.span.start.offset..end)?;
        // An alternative may be spread over several lines when a group is; the comment
        // is one line either way.
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        (!text.is_empty()).then_some(text)
    }

    fn describe_item(&self, item: &Item) -> String {
        let body = self.describe_kind(&item.kind);
        match &item.name {
            Some(n) => format!("{n}={body}"),
            None => body,
        }
    }

    fn describe_kind(&self, kind: &ItemKind) -> String {
        match kind {
            ItemKind::Rule(id) => self.describe_rule(self.ir.rule(*id)),
            ItemKind::Token(t) => t.clone(),
            ItemKind::Keyword(k) => format!("'{k}'"),
            ItemKind::SoftKeyword(k) => format!("\"{k}\""),
            // `[ … ]` and `x?` are the same thing after desugaring, so the bracket form
            // is used where it survived as a group and `?` where it did not.
            ItemKind::Optional(i) => match i.as_ref() {
                ItemKind::Rule(id) if self.ir.rule(*id).kind == RuleKind::Tmp => {
                    format!("[{}]", self.describe_alts(self.ir.rule(*id)))
                }
                other => format!("{}?", self.describe_kind(other)),
            },
            ItemKind::Lookahead { positive, inner } => {
                format!("{}{}", if *positive { '&' } else { '!' }, self.describe_kind(inner))
            }
            ItemKind::Forced(i) => format!("&&{}", self.describe_kind(i)),
            ItemKind::Cut => "~".into(),
        }
    }

    /// A reference to a rule: its name if the grammar wrote it, otherwise the construct
    /// the desugarer replaced.
    fn describe_rule(&self, rule: &Rule) -> String {
        match rule.kind {
            RuleKind::Declared => rule.name.clone(),
            RuleKind::Loop0 => format!("{}*", self.describe_element(rule)),
            RuleKind::Loop1 => format!("{}+", self.describe_element(rule)),
            RuleKind::Gather => self.describe_gather(rule),
            RuleKind::Tmp => format!("({})", self.describe_alts(rule)),
        }
    }

    /// What a loop repeats. One item is the whole element; more than one only happens
    /// for a gather's inner loop, which `describe_gather` unpacks instead.
    fn describe_element(&self, rule: &Rule) -> String {
        match rule.alts[0].items.as_slice() {
            [one] => self.describe_kind(&one.kind),
            _ => format!("({})", self.describe_items(&rule.alts[0])),
        }
    }

    /// `s.e+`, reassembled from `_gather_N: e _loop0_M` and `_loop0_M: s e`.
    fn describe_gather(&self, rule: &Rule) -> String {
        let [node, rest] = rule.alts[0].items.as_slice() else {
            return rule.name.clone();
        };
        let ItemKind::Rule(loop_id) = rest.kind else {
            return rule.name.clone();
        };
        let [sep, _] = self.ir.rule(loop_id).alts[0].items.as_slice() else {
            return rule.name.clone();
        };
        format!("{}.{}+", self.describe_kind(&sep.kind), self.describe_kind(&node.kind))
    }

    fn describe_alts(&self, rule: &Rule) -> String {
        rule.alts.iter().map(|a| self.describe_items(a)).collect::<Vec<_>>().join(" | ")
    }
}

/// Whether an alternative contains a `~`, and so can commit part-way through.
fn alt_has_cut(alt: &Alt) -> bool {
    alt.items.iter().any(|i| matches!(i.kind, ItemKind::Cut))
}

struct Bound {
    var: String,
    optional: bool,
    /// Index into the alternative's items, so the action compiler can find the binding
    /// name and type. Lookahead items bind nothing, so this is not just a running count.
    item: usize,
}

fn quote(s: &str) -> String {
    format!("{s:?}")
}

/// Collect every keyword literal reachable from an item, including through wrappers.
fn collect_keywords<'a>(kind: &'a ItemKind, out: &mut Vec<&'a str>) {
    match kind {
        ItemKind::Keyword(k) => out.push(k),
        ItemKind::Optional(inner) | ItemKind::Forced(inner) => collect_keywords(inner, out),
        ItemKind::Lookahead { inner, .. } => collect_keywords(inner, out),
        ItemKind::Rule(_)
        | ItemKind::Token(_)
        | ItemKind::SoftKeyword(_)
        | ItemKind::Cut => {}
    }
}
