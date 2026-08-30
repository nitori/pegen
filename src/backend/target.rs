//! The backend interface: what a target language has to say for itself.
//!
//! A backend is asked only how to write a construct down, never what to write — every
//! decision belongs to [`emit`](super::emit). Holding that line is what keeps the trait
//! from growing without bound.
//!
//! The unit is the parser-domain step ([`Step`]) rather than general control flow:
//! `emit_if` and `emit_let` would leave every backend to re-derive "try a parse, bind
//! the result, branch on failure", and they would drift.

use crate::ast::Ty;
use crate::backend::schema::Shape;
use crate::backend::tokens::Tokens;
use crate::backend::types::Types;
use crate::diag::{Result, Span};
use crate::ir::{Rule, RuleKind};

// ---- what the driver hands a backend ----------------------------------------

/// One leaf matcher, resolved: a backend never consults the IR to render one.
pub enum Matcher {
    Rule { method: String },
    /// Synthesised by the tokeniser, so it has no index in the table.
    EndMarker,
    Token { kind: usize, name: String },
    Literal { text: String },
    SoftKeyword { kind: usize, text: String },
}

pub struct Step<'a> {
    /// In four-space units.
    pub indent: usize,
    pub alt: usize,
    /// A loop's items must reset the cursor before leaving; an alternative's fall
    /// through to the reset that follows the block.
    pub in_loop: bool,
    /// `"    ".repeat(indent)`, precomputed because every renderer wants it.
    pub pad: &'a str,
}

pub enum Children<'a> {
    /// `e _loop0_M`, spliced so that `s.e+` is one flat list rather than a pair.
    Gather { first: &'a str, rest: &'a str },
    All(Vec<&'a str>),
    /// Some item is optional and contributes only when it matched.
    Mixed(&'a [super::Bound]),
}

pub struct RuleCtx<'a> {
    pub rule: &'a Rule,
    pub method: String,
    /// Also true, whether or not the grammar asked, for left-recursive rules:
    /// seed-and-grow keeps its seed in the cache.
    pub memo: bool,
    pub left_rec: bool,
    pub trace: bool,
    pub memo_field: String,
    /// Empty for a dynamically typed target.
    pub ret_ty: String,
}

impl RuleCtx<'_> {
    /// Whether anything wraps the body, and so whether it needs a name of its own.
    pub fn wrapped(&self) -> bool {
        self.memo || self.trace
    }
}

pub struct LoopCtx<'a> {
    pub rule: &'a Rule,
    /// Grammar notation, for the comment above the body.
    pub comment: &'a str,
    /// Empty for a dynamically typed target.
    pub elem_ty: String,
    pub min_one: bool,
}

pub struct DeclSpec<'a> {
    /// As written in the grammar, e.g. `expr`.
    pub decl: &'a str,
    /// As written in the target, e.g. `Expr`.
    pub name: &'a str,
    /// Already escaped; empty for a [`Shape::Value`], which claims no slot.
    pub arena: &'a str,
    pub shape: Shape,
}

pub struct FieldSpec {
    /// Already escaped.
    pub name: String,
    pub ty: Ty,
    /// Empty for a dynamically typed target.
    pub ty_text: String,
}

pub struct VariantSpec {
    /// Already escaped.
    pub name: String,
    pub fields: Vec<FieldSpec>,
}

pub struct Construct<'a> {
    pub decl: &'a str,
    pub name: &'a str,
    /// Already escaped.
    pub variant: &'a str,
    pub shape: Shape,
    /// Empty for a [`Shape::Value`], which allocates nothing.
    pub arena: &'a str,
    /// In declaration order, which is not the order an action may have written them.
    pub fields: &'a [(String, String)],
    pub span: &'a str,
}

// ---- the interface ----------------------------------------------------------

/// Spelling names. Every other trait needs it: everything a backend renders eventually
/// contains an identifier or a string.
pub trait Naming {
    /// As a diagnostic would write it: "Rust", "Python".
    fn lang(&self) -> &'static str;

    /// A hook rather than a shared keyword list because Rust can escape its keywords
    /// with `r#` and Python cannot escape any of them.
    fn ident(&self, name: &str, what: &str, span: Span) -> Result<String>;

    fn str_lit(&self, s: &str) -> String;

    /// The prefix is also what keeps a rule called `if`, `loop` or `class` legal.
    fn method_name(&self, rule: &Rule) -> String {
        format!("r_{}", rule.name)
    }

    fn type_name(&self, decl: &str) -> String {
        super::schema::camel(decl)
    }
}

/// Rendering the action DSL (`PLAN.md` §4). The traversal is shared in
/// [`super::action`]; every method here receives an already-resolved form.
pub trait Actions: Naming {
    /// A target handing out temporaries resets its counter here, so the names in one
    /// action do not depend on how many actions preceded it.
    fn begin_action(&self) {}

    /// Rust overrides to clone a value named more than once, since the first mention
    /// moves it.
    fn var_use(&self, var: &str, uses: usize) -> String {
        let _ = uses;
        var.to_string()
    }

    /// Spelling, not conversion: the checker already proved the two compatible, and a
    /// dynamically typed target has nothing to do.
    fn coerce(&self, code: String, from: &Ty, want: &Ty) -> String {
        let (_, _) = (from, want);
        code
    }

    fn token_field(&self, code: &str, field: &str) -> String;

    fn node_field(&self, code: &str, decl: &DeclSpec, field: &str) -> String;

    /// `a.[field]` over a list of node handles.
    fn project_node(&self, code: &str, decl: &DeclSpec, field: &str) -> String;

    fn project_token(&self, code: &str, field: &str) -> String;

    fn list(&self, parts: &[String]) -> String;

    fn concat(&self, left: &str, right: &str) -> String;

    /// `++` over two strings rather than two lists — what a diagnosis quoting the input
    /// is built from.
    fn str_concat(&self, left: &str, right: &str) -> String;

    fn cons(&self, head: &str, tail: &str) -> String;

    /// `a ?? b`. Must not evaluate the default when the optional matched, nor the
    /// optional twice.
    fn default(&self, opt: &str, alt: &str) -> String;

    fn flatten(&self, code: &str) -> String;

    /// The source text an alternative matched, as a string. Reconstructing it from the
    /// tokens is not the same thing: the spacing an author wrote is part of what an
    /// action body carried through to a target language means.
    fn raw(&self, span_var: &str) -> String;

    /// An optional field that is deliberately absent — `None()` in an action.
    fn absent(&self) -> String;

    /// Report a diagnosis and abandon the parse. Reached only from an `(error)` rule, so
    /// it never runs during a parse that could still succeed (`PLAN.md` §6.2).
    fn raise_error(&self, msg: &str, span_var: &str) -> String;

    /// Not always a source literal: Rust's `"a"` is a `&str` where the DSL means `String`.
    fn str_expr(&self, s: &str) -> String {
        self.str_lit(s)
    }

    fn int_lit(&self, digits: &str) -> String;
    fn float_lit(&self, digits: &str) -> String;
    fn bool_lit(&self, b: bool) -> String;

    fn construct(&self, c: &Construct) -> String;
}

/// Emitting the declared AST (`PLAN.md` §5).
pub trait Declarations: Naming {
    /// Empty for a dynamically typed target, so every caller reads "" as "say nothing".
    fn ty_text(&self, ty: &Ty, types: &Types) -> String {
        let (_, _) = (ty, types);
        String::new()
    }

    fn decls_header(&self) -> String;

    /// A type whose every variant is field-less, so it needs no storage.
    fn enum_decl(&self, name: &str, variants: &[String]) -> String;

    /// A product or sum type, with its handle and whatever reaches it in the arena.
    fn node_decl(&self, d: &DeclSpec, variants: &[VariantSpec]) -> String;

    fn arena_decl(&self, slots: &[DeclSpec]) -> String;

    fn parsed_decl(&self, root_ty: &str) -> String;

    /// Only how to reach a field and join strings: the format itself is fixed in
    /// [`super::dump`], down to the literal chunks, so two targets cannot disagree.
    fn dump_decl(&self, plan: &super::dump::Plan) -> String;
}

/// Emitting the parser.
pub trait Backend: Actions + Declarations {
    /// A DFA where the target has no regex engine, pattern source where it has one
    /// (`PLAN.md` §3).
    type Pattern;

    fn compile_pattern(&self, regex: &str, flags: &str, span: Span) -> Result<Self::Pattern>;

    /// Whether the grammar declared an AST, and so whether nodes are typed.
    fn typed(&self) -> bool;

    // ---- file scaffolding

    /// `memoised` is every rule needing a cache, for a target that gives each its own.
    fn prelude(&self, ir: &crate::ir::Ir, memoised: &[&Rule], types: Option<&Types>) -> String;

    fn entry_point(&self, start: &RuleCtx, error_rules: bool) -> String;

    /// Closes whatever `prelude` opened around the rules.
    fn rules_end(&self) -> String {
        String::new()
    }

    fn token_tables(&self, tokens: &Tokens<Self::Pattern>, literals: &[&str]) -> String;

    /// Emitted after everything else. Empty for a target whose output is only ever a
    /// library; a Python module is also a script, and can say so.
    fn epilogue(&self) -> String {
        String::new()
    }

    // ---- rules

    /// Down to the opening of the body, including any wrapper the decorators need.
    fn rule_open(&self, cx: &RuleCtx) -> String;

    /// Return nothing unless the error-reporting pass is running. Emitted at the top of
    /// an `(error)` rule, which is what keeps it from rejecting input the first pass
    /// would have accepted (`PLAN.md` §6.2).
    fn gate_error_rules(&self) -> String;

    fn rule_close(&self, cx: &RuleCtx) -> String {
        let _ = cx;
        String::new()
    }

    fn alt_indent(&self) -> usize {
        3
    }

    fn loop_indent(&self) -> usize;

    // ---- alternatives

    fn alts_open(&self, has_cut: bool) -> String;

    fn alt_open(&self, i: usize, comment: &str) -> String;

    fn alt_return(&self, i: usize, value: &str) -> String;

    fn generic_return(&self, i: usize, rule: &str, children: &Children) -> String;

    /// `has_cut` is set only for an alternative that can set the flag; anywhere else it
    /// is provably false, since a cut alternative returns at its own guard.
    fn alt_close(&self, i: usize, has_cut: bool) -> String;

    fn alts_end(&self) -> String;

    // ---- loops

    fn loop_open(&self, cx: &LoopCtx) -> String;

    fn loop_push(&self, cx: &LoopCtx, var: &str) -> String;

    /// The `e+` emptiness check, if any, and the return.
    fn loop_close(&self, cx: &LoopCtx, value: &str) -> String;

    fn generic_list(&self, rule: &str, items: &str) -> String;

    fn gather_value(&self, first: &str, rest: &str) -> String;

    // ---- items

    fn step_cut(&self, s: &Step) -> String;

    fn step_match(&self, s: &Step, var: &str, m: &Matcher) -> String;

    /// `&&e`. Fails the parse outright rather than backtracking, which keeps the
    /// position where the grammar stopped agreeing.
    fn step_forced(&self, s: &Step, var: &str, m: &Matcher, expected: &str) -> String;

    /// `&e` / `!e`. Matches without consuming.
    fn step_lookahead(&self, s: &Step, m: &Matcher, positive: bool) -> String;

    fn step_optional(&self, s: &Step, var: &str, m: &Matcher) -> String;

    fn matcher(&self, m: &Matcher) -> String;
}

pub fn is_loop(rule: &Rule) -> bool {
    matches!(rule.kind, RuleKind::Loop0 | RuleKind::Loop1)
}

/// Named here so the driver and a backend cannot arrive at different spellings.
pub fn memo_field(method: &str) -> String {
    format!("m_{method}")
}
