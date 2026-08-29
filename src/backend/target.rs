//! The backend interface: what a target language has to say for itself.
//!
//! Extracted at milestone 6, once two concrete emitters existed to generalise over
//! (`PLAN.md` §8 — "do not design the trait until the second backend exists"). The shape
//! it settled into is the one that section predicted: every *decision* is shared and
//! every *spelling* is per target.
//!
//! The line is worth stating precisely, because it is what keeps the trait from growing
//! without bound. A backend is never asked what to do — only how to write it down:
//!
//! * Which rules are memoised, which alternatives can cut, what each rule produces, in
//!   what order items bind, which item a loop repeats, which one an action-less
//!   alternative passes through, what goes in the token table — all decided once, in
//!   [`emit`](super::emit), [`schema`](super::schema) and [`tokens`](super::tokens).
//! * How a match is spelled, how failure is signalled, how a node is allocated, how a
//!   keyword is escaped — asked here, once per construct.
//!
//! Deliberately *not* general control flow. §8 makes the point: `emit_if` / `emit_let`
//! would have every backend re-derive "try a parse, bind the result, branch on failure"
//! — `if let Some(a) = …` in Rust, a walrus ladder in Python, `NULL` plus `goto` in C —
//! and they would drift. So the unit of the interface is the parser-domain step
//! ([`Step`] below), rendered whole, once per target.
//!
//! The interface is split three ways so that an implementation can be too: [`Naming`]
//! for identifiers, [`Actions`] for the action DSL (§4), [`Declarations`] for the AST
//! types (§5), and [`Backend`] for the parser itself.

use crate::ast::Ty;
use crate::backend::schema::Shape;
use crate::backend::tokens::Tokens;
use crate::backend::types::Types;
use crate::diag::{Result, Span};
use crate::ir::{Rule, RuleKind};

// ---- what the driver hands a backend ----------------------------------------

/// One leaf matcher, resolved. Token names are already looked up, rule references
/// already turned into method names, so a backend never consults the IR to render one.
pub enum Matcher {
    /// A call to another rule's method.
    Rule { method: String },
    /// The synthesised end-of-input token, which is not in the table.
    EndMarker,
    /// A declared token type, by table index. `name` is for the comment.
    Token { kind: usize, name: String },
    /// A reserved word, matched by text.
    Literal { text: String },
    /// A contextual keyword: an identifier of type `kind` whose text is `text`.
    SoftKeyword { kind: usize, text: String },
}

/// Where a step is being emitted, and what "give up" means there.
pub struct Step<'a> {
    /// Indentation depth, in four-space units.
    pub indent: usize,
    /// Which alternative of the rule this is. Rust labels its blocks with it.
    pub alt: usize,
    /// Whether the enclosing construct is a loop rather than an alternative. A loop's
    /// failure has to reset the cursor before leaving; an alternative's falls through to
    /// the reset that follows it.
    pub in_loop: bool,
    /// `"    ".repeat(indent)`, precomputed because every renderer wants it.
    pub pad: &'a str,
}

/// The children of a generic (untyped) node, once the driver has decided their shape.
pub enum Children<'a> {
    /// A gather rule, `e _loop0_M`: the first element spliced onto the rest, so that
    /// `s.e+` is one flat list rather than a pair.
    Gather { first: &'a str, rest: &'a str },
    /// Every item is required, so the list is a literal.
    All(Vec<&'a str>),
    /// Some item is optional and contributes only when it matched.
    Mixed(&'a [super::Bound]),
}

/// A rule about to be emitted, with every decision about it already made.
pub struct RuleCtx<'a> {
    pub rule: &'a Rule,
    /// The method this rule becomes.
    pub method: String,
    /// Wrap in the memo decorator. True for `(memo)` rules and, whether or not the
    /// grammar asked, for left-recursive ones — seed-and-grow keeps its seed there.
    pub memo: bool,
    /// Wrap in seed-and-grow rather than plain memoisation.
    pub left_rec: bool,
    pub trace: bool,
    /// The cache belonging to this rule, for a target that needs one per rule.
    pub memo_field: String,
    /// How the rule's result type is spelled, empty for a dynamically typed target.
    pub ret_ty: String,
}

impl RuleCtx<'_> {
    /// Whether anything wraps the body, and so whether the body needs a name of its own.
    pub fn wrapped(&self) -> bool {
        self.memo || self.trace
    }
}

/// A loop rule (`e*`, `e+`) about to be emitted.
pub struct LoopCtx<'a> {
    pub rule: &'a Rule,
    /// The alternative, rendered in grammar notation for the comment above it.
    pub comment: &'a str,
    /// How one element is spelled, empty for a dynamically typed target.
    pub elem_ty: String,
    /// `e+` must match at least once.
    pub min_one: bool,
}

/// One declared type, as [`Declarations`] receives it.
pub struct DeclSpec<'a> {
    /// The name written in the grammar, e.g. `expr`.
    pub decl: &'a str,
    /// That name in the target, e.g. `Expr`.
    pub name: &'a str,
    /// The arena slot holding this type's nodes, already escaped.
    pub arena: &'a str,
    pub shape: Shape,
}

pub struct FieldSpec {
    /// Already escaped for the target.
    pub name: String,
    pub ty: Ty,
    /// How that type is spelled, empty for a dynamically typed target.
    pub ty_text: String,
}

pub struct VariantSpec {
    /// Already escaped for the target.
    pub name: String,
    pub fields: Vec<FieldSpec>,
}

/// One node being built by an action, with the shape dispatch already resolved.
pub struct Construct<'a> {
    pub decl: &'a str,
    pub name: &'a str,
    /// Already escaped for the target.
    pub variant: &'a str,
    pub shape: Shape,
    /// The arena slot to allocate in; empty when [`Shape::Value`], which needs none.
    pub arena: &'a str,
    /// `(field name, code)`, in declaration order — actions may write them in any.
    pub fields: &'a [(String, String)],
    /// The expression holding the current alternative's span.
    pub span: &'a str,
}

// ---- the interface ----------------------------------------------------------

/// Spelling names. Every other trait needs this one, because everything a backend
/// renders eventually contains an identifier or a string.
pub trait Naming {
    /// The language's name, as a diagnostic would write it: "Rust", "Python".
    fn lang(&self) -> &'static str;

    /// A grammar name made safe as a target identifier, or a diagnostic if it cannot be.
    ///
    /// `Python.asdl` already carries the comment *"use 'orelse' because else is a keyword
    /// in target languages"* — the problem is real and language-agnostic, and a generator
    /// that ignores it emits code that does not compile. Rust can escape its keywords and
    /// Python cannot, which is exactly why this is a hook and not a shared keyword list.
    fn ident(&self, name: &str, what: &str, span: Span) -> Result<String>;

    /// A string literal holding `s`.
    fn str_lit(&self, s: &str) -> String;

    /// The method a rule becomes.
    ///
    /// The default prefixes, which is also how a rule called `if`, `loop` or `class`
    /// stays legal without a per-target keyword list.
    fn method_name(&self, rule: &Rule) -> String {
        format!("r_{}", rule.name)
    }

    /// A declared type's name in the target. Both targets so far want upper camel case.
    fn type_name(&self, decl: &str) -> String {
        super::schema::camel(decl)
    }
}

/// Compiling the action DSL (`PLAN.md` §4).
///
/// The traversal — argument ordering, type lookup, which builtin is which — is shared in
/// [`super::action`]; every method here renders one already-resolved form.
pub trait Actions: Naming {
    /// Called once before each action is compiled.
    ///
    /// A target that hands out temporaries resets its counter here, so that the names in
    /// one action do not depend on how many actions preceded it.
    fn begin_action(&self) {}

    /// A binding named in this action `uses` times.
    ///
    /// The default just names it. Rust overrides to clone a value named more than once,
    /// since the first mention moves it.
    fn var_use(&self, var: &str, uses: usize) -> String {
        let _ = uses;
        var.to_string()
    }

    /// Adapt a value of type `from` where `want` is expected.
    ///
    /// The checker already proved the two compatible, so this is spelling and not
    /// conversion: Rust wraps a bare `T` where `T?` is wanted, Python has nothing to do.
    fn coerce(&self, code: String, from: &Ty, want: &Ty) -> String {
        let (_, _) = (from, want);
        code
    }

    /// `t.text` / `t.value` on a token.
    fn token_field(&self, code: &str, field: &str) -> String;

    /// `a.field` on a node handle, which has to go through the arena.
    fn node_field(&self, code: &str, decl: &DeclSpec, field: &str) -> String;

    /// `a.[field]` over a list of node handles.
    fn project_node(&self, code: &str, decl: &DeclSpec, field: &str) -> String;

    /// `a.[text]` / `a.[value]` over a list of tokens.
    fn project_token(&self, code: &str, field: &str) -> String;

    fn list(&self, parts: &[String]) -> String;

    /// `a ++ b`.
    fn concat(&self, left: &str, right: &str) -> String;

    /// `a :: b`.
    fn cons(&self, head: &str, tail: &str) -> String;

    /// `a ?? b`. The default must not be evaluated when the optional matched, and the
    /// optional must not be evaluated twice.
    fn default(&self, opt: &str, alt: &str) -> String;

    /// `flatten(a)`, the one builtin the DSL knows.
    fn flatten(&self, code: &str) -> String;

    /// A string literal *as a value of the DSL's `string` type*, which is not always the
    /// same thing as a literal in the source: Rust's `"a"` is a `&str` and the DSL means
    /// an owned `String`.
    fn str_expr(&self, s: &str) -> String {
        self.str_lit(s)
    }

    fn int_lit(&self, digits: &str) -> String;
    fn float_lit(&self, digits: &str) -> String;
    fn bool_lit(&self, b: bool) -> String;

    /// Build one node: an enumeration value, or an allocation in the arena.
    fn construct(&self, c: &Construct) -> String;
}

/// Emitting the declared AST (`PLAN.md` §5).
pub trait Declarations: Naming {
    /// How a value of this type is spelled. Empty for a dynamically typed target, which
    /// is why every caller treats an empty string as "say nothing".
    fn ty_text(&self, ty: &Ty, types: &Types) -> String {
        let (_, _) = (ty, types);
        String::new()
    }

    /// The comment introducing the generated AST.
    fn decls_header(&self) -> String;

    /// A type whose every variant is field-less, so it needs no storage.
    fn enum_decl(&self, name: &str, variants: &[String]) -> String;

    /// A product or sum type, with its handle and whatever reaches it in the arena.
    fn node_decl(&self, d: &DeclSpec, variants: &[VariantSpec]) -> String;

    /// The arena itself, given every slot in declaration order.
    fn arena_decl(&self, slots: &[DeclSpec]) -> String;

    /// The type a successful parse returns: the arena plus the start rule's handle.
    fn parsed_decl(&self, root_ty: &str) -> String;

    /// The routines that render a typed AST as text.
    ///
    /// The *format* is fixed in [`super::dump`], down to the literal chunks handed over
    /// in `plan`, so that two targets cannot disagree about it — that agreement is what
    /// the differential harness rests on. All that is asked here is how to reach a field
    /// and how to join strings.
    fn dump_decl(&self, plan: &super::dump::Plan) -> String;
}

/// Emitting the parser.
pub trait Backend: Actions + Declarations {
    /// What one token pattern compiles to for this target: a DFA where there is no regex
    /// engine, pattern source where there is one (`PLAN.md` §3).
    type Pattern;

    fn compile_pattern(&self, regex: &str, flags: &str, span: Span) -> Result<Self::Pattern>;

    /// Whether the grammar declared an AST, and so whether nodes are typed. Set when the
    /// backend is constructed; asked here because several renderings turn on it.
    fn typed(&self) -> bool;

    // ---- file scaffolding

    /// The header, imports, parser type and constructor. `memoised` is every rule
    /// needing a cache, for a target that gives each its own.
    fn prelude(&self, ir: &crate::ir::Ir, memoised: &[&Rule], types: Option<&Types>) -> String;

    /// The static `parse` entry point.
    fn entry_point(&self, start: &RuleCtx) -> String;

    /// Closes whatever `prelude` opened around the rules — an `impl` block in Rust, a
    /// class body in Python, which needs nothing.
    fn rules_end(&self) -> String {
        String::new()
    }

    /// The token tables, as data.
    fn token_tables(&self, tokens: &Tokens<Self::Pattern>, literals: &[&str]) -> String;

    // ---- rules

    /// Everything from the rule's first line down to the opening of its body, including
    /// any wrapper the decorators need.
    fn rule_open(&self, cx: &RuleCtx) -> String;

    /// Closes the body `rule_open` began.
    fn rule_close(&self, cx: &RuleCtx) -> String {
        let _ = cx;
        String::new()
    }

    /// Indentation inside an alternative. Both targets so far open exactly one block.
    fn alt_indent(&self) -> usize {
        3
    }

    /// Indentation inside a loop body, which nests differently per target.
    fn loop_indent(&self) -> usize;

    // ---- alternatives

    /// The cursor mark, and the cut flag when any alternative can set one.
    fn alts_open(&self, has_cut: bool) -> String;

    /// The comment naming this alternative, and whatever opens its block.
    fn alt_open(&self, i: usize, comment: &str) -> String;

    /// Leaving with a value, in typed mode.
    fn alt_return(&self, i: usize, value: &str) -> String;

    /// Leaving with a generic node, when the grammar declared no AST.
    fn generic_return(&self, i: usize, rule: &str, children: &Children) -> String;

    /// The reset between alternatives, and the cut check when this one could have
    /// committed. Emitted only after an alternative that can set the flag: anywhere else
    /// it is provably false, since a cut alternative returns at its own guard.
    fn alt_close(&self, i: usize, has_cut: bool) -> String;

    /// Falling off the end of every alternative: no match.
    fn alts_end(&self) -> String;

    // ---- loops

    fn loop_open(&self, cx: &LoopCtx) -> String;

    /// Keeping the element this pass matched.
    fn loop_push(&self, cx: &LoopCtx, var: &str) -> String;

    /// The `e+` emptiness check, if any, and the return.
    fn loop_close(&self, cx: &LoopCtx, value: &str) -> String;

    /// A generic node wrapping a list, for a loop in an untyped grammar.
    fn generic_list(&self, rule: &str, items: &str) -> String;

    /// A gather's value in typed mode: the first element spliced onto the rest.
    fn gather_value(&self, first: &str, rest: &str) -> String;

    // ---- items

    /// `~`. Matches nothing; records that the rest of this alternative is committed.
    fn step_cut(&self, s: &Step) -> String;

    /// An ordinary item: bind it, or give up on this alternative.
    fn step_match(&self, s: &Step, var: &str, m: &Matcher) -> String;

    /// `&&e`. Fails the parse outright rather than backtracking, which keeps the
    /// position where the grammar stopped agreeing.
    fn step_forced(&self, s: &Step, var: &str, m: &Matcher, expected: &str) -> String;

    /// `&e` / `!e`. Matches without consuming.
    fn step_lookahead(&self, s: &Step, m: &Matcher, positive: bool) -> String;

    /// `e?`. Binds either way.
    fn step_optional(&self, s: &Step, var: &str, m: &Matcher) -> String;

    /// One leaf matcher as an expression.
    fn matcher(&self, m: &Matcher) -> String;
}

/// Whether a rule's body is a repetition rather than a list of alternatives.
pub fn is_loop(rule: &Rule) -> bool {
    matches!(rule.kind, RuleKind::Loop0 | RuleKind::Loop1)
}

/// The cache belonging to one rule, for a target that keeps one per rule rather than a
/// single table keyed by `(position, rule)`. Named here so the driver and a backend
/// cannot arrive at different spellings of the same field.
pub fn memo_field(method: &str) -> String {
    format!("m_{method}")
}
