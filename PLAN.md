# pegen — a language-agnostic PEG parser generator

**Status: see `MILESTONES.md`.** This file is the design and the reasoning; that one is
where things stand.

**Goal.** A generator written in Rust that reads one grammar file and emits a working
parser — tokenizer, parser, and AST types — for any of several target languages.
The parsing method is the one from Guido van Rossum's PEG series (summarised in
`var/`): recursive descent, unlimited backtracking, memoisation, seed-and-grow left
recursion. The grammar notation follows PEP 617 / `Grammar/python.gram`.

**Non-goal.** Being a general-purpose PEG library for Rust. The output is the product;
the Rust code is the compiler.

---

## 1. Evidence base

Design decisions below are grounded in the real `Grammar/python.gram` — a copy is
`tests/fixtures/python.gram` and the tree it came from is `var/cpython` — not on the toy
grammar from the blog series. The counts drift as CPython moves; these are the ones the
design turned on, and re-measuring is a `grep` away.

Of ~277 rules: **18 are marked `(memo)`** (6.5%, against the series' advice to memoise
everything — §6.1) and **70 are `invalid_*`**, existing only to produce good error
messages (25% of the grammar — §6.2). The generated `Parser/parser.c` is 39,628 lines from
1,661 of grammar, of which **39% of the rule functions are synthetic** — desugared loops,
gathers and groups — which is why desugaring belongs to the front end and not to a backend.

Of ~257 actions, roughly 90 of the ~150 helper call sites are generic collection
plumbing: `singleton_seq` (17), `seq_insert_in_front` (9), `seq_append_to_end` (5),
`seq_flatten`, `join_sequences`, `map_names_to_ids`, the
`get_keys`/`get_values`/`get_exprs`/`get_patterns`/`get_cmpops` family (~12), and pair
constructors like `cmpop_expr_pair` (10), `name_default_pair` (8), `star_etc` (7). Every
one is list construction, concatenation, field projection over a list, or a tuple type.

The remaining ~60 are genuinely Python-specific: `set_expr_context` (10),
`make_arguments` (10), `augoperator` (13), and the f-string, numeric-literal and
diagnostic families.

**The finding that drives the whole design:** the action language needs to cover
construction, list operations and projection natively, and everything else through a
declared escape hatch. Roughly 85% declarative is achievable; 100% is not, and designing
as if it were is the main trap.

## 2. Pipeline

```
grammar.peg ─┬─► lexer { }  ─► token table (DFA or pattern source) ─┐
             ├─► ast   { }  ─► node type declarations ──────────────┤
             └─► rules      ─► rule IR ─────────────────────────────┤
                                                                    ▼
                                                          typecheck + analysis
                                          (left-recursion detection, memo decisions,
                                           action ⊢ AST checking)
                                                                    │
                                                                    ▼
                                                               backend IR
                                                                    │
                                    ┌───────────────┬───────────────┼───────────┐
                                    ▼               ▼               ▼           ▼
                                  Rust            Python            C           …
                              parser + AST    parser + AST    parser + AST
                                    +               +               +
                                runtime lib     runtime lib     runtime lib
```

Two artifacts per target: **generated code** — one parser method per rule, plus the AST
types — and a **hand-written runtime library**, which is the part that cannot be
generated and therefore the part that decides whether a new target is cheap.

"Thin" for that runtime means *free of target-specific policy*, not literally small. Trace,
memo and seed-and-grow are byte-identical for every rule in a target, so emitting them per
rule is duplication rather than expressiveness: the runtime exposes them as decorators
taking the raw rule as a function pointer, and generated wrappers are one line. That is the
blog series' Python decorator without a macro, and it removed a third of the generated
code. The test for where something belongs is whether a *new target* would have to
reimplement the logic (then it is generated) or merely re-express it once (then it is the
runtime).


## 3. Tokenizer

The mistake to avoid is a growing catalog of `@`-flags for tokenizer behaviours, where
every flag must be implemented by every target runtime — that is O(behaviours × targets)
of hand-written code.

Split the problem in two:

### Axis A — the token grammar (fully declarative, zero per-target work)

What counts as an identifier, a number, an operator. This is regular; declare it in the
grammar and compile it to a table the runtime interprets. **There is no built-in token
catalog** — no privileged `NUMBER`. That dissolves the `1.` versus `.1` problem: it is a
regex question, not a generator question, and a grammar wanting three numeric token types
declares three.

```
lexer {
    tokens {
        NAME  = /[A-Za-z_][A-Za-z0-9_]*/
        FLOAT = /[0-9]*\.[0-9]+([eE][+-]?[0-9]+)?/   # allows .1
        INT   = /[0-9](_?[0-9])*/
        skip  = /[ \t]+/ | /#[^\n]*/
    }
}
```

Keywords need first-class support, because they are a token/grammar *interaction* rather
than a regex: a keyword is a `NAME` that is reserved, and a **soft keyword** is a `NAME`
matched contextually. `python.gram` marks the distinction by quote style — `'if'` hard,
`"type"` soft — and it is painful to retrofit, so it is built in from the start.

#### As built at M3

`/re/flags` or `@re@flags`; the second delimiter exists so a pattern full of slashes needs
no escaping. Flags are `i s x` — no `m`, since it only changes what `^` and `$` mean and
those are rejected. `skip` is the reserved name for what is discarded.

Matching is **ordered first-match**, not longest-match — the same discipline as the
parser's alternatives, and deterministic for the same reason. At each position: `skip`
patterns, then the grammar's punctuation literals longest-first, then declared patterns in
declaration order. So declaration order is semantic: `INT` before `FLOAT` takes the `1` of
`1.5` and leaves `.5`, which is why the example above declares them the other way round.

A grammar that declares no block gets a built-in `NAME`/`NUMBER`/`STRING` set.
`ENDMARKER` is synthesised and never declared.


#### Patterns are validated for everyone, compiled only where needed

Two separate jobs, and conflating them would have been a mistake.

**Validation runs for every target.** `src/regex/parse.rs` defines the portable subset —
the syntax a pattern may use if it is to mean the same thing in every engine — and the
front end checks every pattern against it during desugaring, before any backend is
chosen. This is what lets a Python backend hand the pattern source straight to `re`, and a
JavaScript one to `RegExp`, without a grammar quietly meaning something else there.

**Compilation to a DFA is a property of the target, not the pipeline.** Rust has no regex
in its standard library and C has none at all, so those backends compile patterns to
transition tables at generation time and walk them with a forty-line loop. A target whose
standard library already ships an engine should not do this: emitting a DFA to Python
would be reimplementing `re` for no reason. `src/regex/compile.rs` is therefore a service
backends may call, not a stage they must pass through.

Both halves lean on the `regex` crate's own components — `regex-syntax` to parse and
`regex-automata` to build the automaton — as **generator-only** dependencies. Nothing
they produce reaches a generated parser, which receives a table and walks it in twenty
lines. What pegen owns is the subset check and the table extraction, which is where the
project's own decisions actually live.

The subset is "anything `regex-syntax` parses, minus a short list": backreferences and
look-around (not regular — `regex-syntax` refuses them itself), anchors and `\b` (a token
pattern always matches at the cursor, so they have nothing to say), lazy quantifiers (a
matching *strategy* rather than a language), `(a*)*` (harmless to a DFA, catastrophic in
a backtracking engine a target might use), and repeat counts above 256. None is needed to
describe a token.

#### One token of lookbehind, which is not a mode

Some types are only themselves in some positions. A `/` starts a regex literal directly
after `=` or `|` and is an operator everywhere else — the rule `src/meta/lexer.rs` needs,
and the rule JavaScript needs to tell a regex from a division.

```
REGEX = /\/(?:[^\/\\\n]|\\.)*\/[A-Za-z]*/ after '=' | '|'
```

This was mistaken for the mode stack's job for a long time. It is not: nothing is pushed
or nested, and the decision is a glance at the previous token. Guards belong to Axis A
because they cost one table column and one comparison, where a mode stack costs a
hand-written state machine per target. Keep the mode stack for what genuinely nests —
f-strings, heredocs, tag languages.

A guarded type is tried **ahead of the punctuation literals**, because the guard exists to
say that here a character is not the operator it usually spells: `'@'` is a literal in
`meta.peg`, and trying literals first would mean `@re@` never lexed as a pattern.

#### A pattern says where a token ends, not what it means

A regex can match `"a\nb"` — an escaped quote never terminates it, since `\\.` consumes
the pair — but no regex can turn `\n` into a newline. That is computation, and it is the
second half of what a string type is.

So a **string dialect supplies both**: `strings = json` contributes the `STRING` token
*and* the escapes that give its text a value. Declaring the token yourself is refused,
because the pattern and the escapes are halves of one thing and letting them drift apart
is the whole failure mode. It is the same mechanism `indents` uses to contribute
`NEWLINE`/`INDENT`/`DEDENT`.

Cooking runs at tokenise time rather than in `Token::value()`, since a bad escape is a
lexical error that wants a position, and a `value()` accessor cannot fail. What each
runtime holds is one algorithm reading a table — `Cook { simple, hex4 }` — not one
function per dialect, so a second dialect in the family is a row and no target code.
This is Axis A's discipline applied one level up: the decision is shared, the spelling is
per target.

### Axis B — structural modes (small closed set, implemented per target)

These are stateful algorithms, not regexes. There are only three, and they are the only
things a new target must implement by hand:

| Mode | Emits | Covers |
|---|---|---|
| `indents` | `INDENT`, `DEDENT`, `NEWLINE` | Python, Haskell, YAML-ish |
| `brackets` | suppresses `NEWLINE` inside `()[]{}`| almost every language |
| `modes` | a lexer mode stack | f-strings, heredocs, template literals, regex literals, XML tags, Ruby/Scala interpolation |

The third is the important unification: **f-strings are not a special feature, they are
an instance of a lexer mode stack.** CPython's `FSTRING_START` / `FSTRING_MIDDLE` /
`FSTRING_END` tokens *are* the mode stack made visible in the token protocol. One
mechanism buys interpolation for every language that has it.

Layout should be parameterised rather than hardcoded to Python — at minimum whether a
block opener is required (`:` in Python) or inferred (YAML), and the tab policy.

#### As built at milestone 7

`indents` and `brackets` only; the mode stack waits for a grammar that needs it, on the
same reasoning §8 gives for the backend trait. `meta.peg` looked like the consumer that
would force it and was not — a regex literal after `=` or `|` is one token of lookbehind,
which the guard above covers.

Everything lexical lives in one block, the stateful dialects beside the patterns they run
with:

```
lexer {
    indents  = python3
    brackets = "()[]"

    tokens {
        NAME = /[A-Za-z_][A-Za-z0-9_]*/
        skip = /[ \t\r]+/
    }
}
```

Three decisions worth recording:

- **`indents` names a dialect rather than setting parameters.** A name has an oracle —
  "is `python3` right?" is answered by running CPython and comparing — where a knob
  combination describes a language nobody specified, so there is nothing to be correct
  against. The tab width is part of what the name *means*. The `opener` this section once
  asked for was dropped for the same reason: CPython's tokeniser never consults the `:`,
  so there is no reference behaviour to copy.
- **`NEWLINE`, `INDENT` and `DEDENT` are reserved and appended** after the declared types,
  so adding `indents` to an existing grammar moves no index. They carry no pattern, since
  the algorithm emits them.
- **A `skip` pattern that can match a newline is refused** when `indents` is declared.
  Every grammar written before this used `skip = /[ \t\r\n]+/`, which would swallow the
  line structure the indent stack is built from, and the resulting parse error would
  surface a long way from its cause. The check walks the pattern's `Hir`, so a newline
  hidden inside `[\x00-\x20]` is caught too.


#### What a dialect costs, and what a family costs

The obvious reading of "a library of prepared tokeniser extensions" is one hand-written
implementation per dialect per target. Most of that is avoidable:

| | Cost |
|---|---|
| A new dialect in an existing family — `python3`, `nim`, `coffee` | **none per target.** Different constants in a table already emitted. |
| A new *family* — Haskell's offside rule, where contexts open from tokens rather than from line indentation | **one implementation per target.** No constant makes column-diffing do that. |

Everything CPython's layout does — two tab widths compared for `TabError`, formfeed
resetting the column, backslash continuation, blank and comment lines ignored, depth caps,
suppression at bracket depth zero, exact-match dedent — is a parameter of the same
column-diffing algorithm. So the dialect library lives generator-side as data and each
runtime keeps one parameterised algorithm per family. `strings = json` already works that
way: `Cook { simple, hex4 }` is emitted as a table, so a second dialect in that family is
a row and no target code. If a second `indents` dialect ever needs runtime code, the
parameterisation was wrong. The families are few and the list closes: column-diffing
(built), offside, mode stack.

#### What reading CPython's tokeniser corrected

Worth recording because none of it is guessable, and milestone 10 will need all of it
(`Parser/lexer/lexer.c`).

**Tab consistency is not a parameter — it is the same algorithm run twice.** CPython keeps
two indent stacks, one computed at tab width 8 and one at 1, compares both at every step
and raises `TabError` on disagreement. "Strict versus lenient" is the wrong shape for that
knob; the right one costs an extra accumulator.

**Line continuation is two rules.** Outside the indentation, a `\` before a newline just
resumes and no NEWLINE is emitted. *Inside* the leading whitespace it is also legal, and
the first one found fixes the indentation level of whatever follows — the `cont_line_col`
variable, which CPython comments directly because it is surprising.

**There are hard caps**: `MAXINDENT` 100, `MAXLEVEL` 200 for brackets. We cap nothing and
our stacks simply grow. Not a correctness bug, but not Python parity either.

Two things to hold onto regardless. **The tokeniser reports structure; the grammar decides
what it obliges** — rules like "a colon requires a suite" belong in the grammar, which is
what makes Python and YAML the same mechanism rather than two. And **anything hand-written
N times needs an external oracle, not a mutual comparison**: `meta::lexer` is what makes
the current `indents` real, json.org's table what makes `json` real, and CPython's
`tokenize` module is what would make `python3` real.

Out of scope, stated plainly: parser-feedback layout (Haskell's `parse-error(t)`) and
indentation-as-content (YAML block scalars, Markdown). A grammar needing those needs a
different tool, and saying so beats a mechanism that almost works.

---


## 4. The action language

A small **total expression language**. Not general purpose. Deliberately not
Turing-complete: no loops, no recursion, no statements.

```
# construction — named fields, no positional guessing
if_stmt[stmt]:
    | 'if' c=expression ':' t=block e=[else_block] { If(test: c, body: t, orelse: e) }

# pass-through is the default when an alternative has one named item;
# `{ a }` never needs to be written

# list operations
statements[stmt*]:
    | a=statement+           { flatten(a) }
    | a=statement b=statements { [a] ++ b }

# projection over a list of pairs — replaces the whole get_keys/get_values family
kvpairs[pair*]: a=','.kvpair+ { a }
dict[expr]:     '{' a=[kvpairs] '}' { Dict(keys: a.[key], values: a.[value]) }

# optional defaulting
lambda[expr]: 'lambda' a=[params] ':' b=expression { Lambda(args: a ?? Params(), body: b) }
```

Provided natively:

- node construction with **named fields** (positional args are how `python.gram` actions
  become unreadable)
- list literal `[a]`, concat `++`, cons `::`, `flatten`
- field projection over lists `a.[field]`
- optional defaulting `??`, and `None()` for an optional deliberately absent
- token access `t.text`, `t.value`
- `raw()` — the **source text** the alternative matched, spacing and all
- **source spans are implicit** — the `EXTRA` macro appears in 129 of 257 actions and is
  pure noise. The generator attaches spans automatically from the alternative's first and
  last consumed token. Never written by hand.

`raw()` exists because a token stream is not a source text and cannot be turned back into
one. Rebuilding a region by joining token texts turns `->` into `- >` and collapses the
spacing an author chose — fine for a whitespace-insensitive DSL, fatal for an action body
carried through to a target language verbatim. It is the same implicit span the previous
point describes, read out of the source the parser was given, which is why it takes no
arguments.

### As built at milestone 4

Four decisions the sketch above did not settle:

**Checking is opt-in, on the presence of an `ast { … }` block.** A grammar with no block
declares nothing, so its actions stay opaque text and are never parsed as the DSL. That is
what lets `python.gram` — 257 actions of C — keep compiling, and it means the DSL can grow
without breaking grammars that never asked for it.

**Structure and node types are checked; scalars are not.** Arity, field names,
cardinality, unknown nodes, and that a field declared `expr` receives an `expr`. It does
*not* distinguish `identifier` from `string` from `constant`: those are four opaque
built-in names (`string`, `int`, `float`, `bool`) the backend maps to its own vocabulary.
This answers §9's "typed or untyped" question in the middle — the win is real and the DSL
never has to model a target's type system to get it.

**`Unknown` keeps a partly-annotated grammar checkable.** A rule with no `[type]` has an
unknown type, assignable in both directions. Its own action is still checked internally,
but its result is not compared against anything. Without this, adding an `ast` block would
mean annotating every rule in the same commit. Codegen is stricter than checking — the
function needs a return type — so a missing annotation fails there, which is where every
other unsupported construct fails too.

**The implicit pass-through needed a stated rule.** "The alternative has one named item"
is not quite it: `start: expression ENDMARKER` has two items and one obvious answer. The
rule is that bindings are the candidates if any exist, otherwise rule references — tokens
and literals are not values anyone wants. Exactly one candidate passes through; zero or
several is an error, unless the rule is unannotated.


### Externs — the escape hatch

The ~15% that is irreducibly host-specific gets a *declared, typed* extern:

```
extern set_expr_context(e: expr, ctx: expr_context) -> expr
extern make_arguments(slash: slash_etc?, plain: param*, star: star_etc?) -> arguments
```

A grammar using externs is **still target-independent** — you additionally ship one small
support file per target. The generator emits the signatures so a missing implementation
is a compile error in the target language, not a silent bug.

**Track extern count as a quality metric.** A grammar needing 40 externs has failed;
one needing 5 has not.

#### The hard case, stated honestly

`set_expr_context` (10 uses) is the counter-example that kills any "actions are pure
constructors" design. Parsing `a, b = c` requires walking an **already-built** `Tuple`/
`Name` subtree and rewriting its context from Load to Store — the information arrives
after the subtree exists. No constructor DSL expresses this.

Two ways out, and the grammar author should be able to choose:

1. **Extern** — a `map_context(tree, ctx)` tree rewrite. Cheap to write, ~10 lines per
   target, but it is real per-target logic.
2. **Duplicate the rules** — write separate `star_target` rules so targets are parsed as
   targets from the start. Fully declarative, costs grammar size and parse time.

`python.gram` does **both**, which is the honest signal that neither is strictly better.

---

## 5. AST definitions

### Node representation: an arena

**Decided at M5, implemented at M4.** Nodes live in an arena owned by the parser state,
and a node handle is a small `Copy` integer index. Children are indices, not owned values
and not `Rc`.

The forcing constraint is memoisation: the memo stores a result and hands it back on every
hit, so both directions must be O(1), and an owned tree deep-clones in both — which makes
seed-and-grow O(n²), with hits *more* frequent than writes. `Rc<Node>` fixes that only in
Rust, and §8's memory axis has three columns (ownership, GC, arena) of which an index is
the only representation that works in all of them. A C backend needs the arena regardless.

Each declared type gets a `Vec` in a generated `Ast` struct, a `Copy` handle (`ExprRef`)
and an `Index` impl, so `ast[r]` reads a node and a subtree is passed by index. A parse
returns `Parsed { ast, root }`, because a handle without its arena means nothing.

Two refinements the sketch did not anticipate. A declared type whose variants are *all*
field-less — `operator = Add | Sub` — is a plain `Copy` enum rather than an arena entry,
since a handle to nothing costs an indirection and buys none. And lists are `Vec<Ref>`
inline in the node rather than arena slices: the memo still clones one on a hit, but a
vector of handles is flat and shallow, which is the part that mattered.

A grammar that declares no AST keeps the generic `Node`, and keeps the O(n²) memo with it.
That is the honest cost of not saying what you are building.

### Declaring the types

**Declare them; do not infer them.** Inference from actions is superficially attractive
and wrong: a typo in a node name silently invents a node type, field cardinality
(single / list / optional) is not recoverable from constructor calls alone, and the AST is
a public contract for downstream consumers that deserves to be written down.

The shape is [ASDL](https://github.com/python/cpython/blob/main/Parser/Python.asdl)'s,
which already has the right vocabulary — sum types, named variants, `*` sequence,
`?` optional:

```
ast {
    stmt = If(expr test, stmt* body, stmt* orelse)
         | While(expr test, stmt* body)
         | Return(expr? value)

    expr = BinOp(expr left, operator op, expr right)
         | Name(identifier id, expr_context ctx)

    operator = Add | Sub | Mult | Div
}
```

The generator then **checks every action against this declaration** — wrong arity, wrong
field name, wrong cardinality, unknown node all become generator errors. That is the real
win, and it is only available because the AST was declared rather than inferred.

**Reserved-word escaping is a real, non-obvious requirement.** `Python.asdl` already
carries the comment *"use 'orelse' because else is a keyword in target languages"* — a
language-agnostic concern present in CPython's own AST. Every generated field, variant and
rule name is checked against a per-target reserved-word list and escaped (`r#else` in
Rust, and Python cannot escape at all, so it rejects), rather than silently emitting
broken code.

## 6. What the blog series does not tell you

Three things visible in `python.gram` but absent from the series, each expensive to
retrofit.

### 6.1 Memoise selectively, not universally

The series says memoise every rule. **CPython memoises 18 of 277.** Full packrat costs
memory and is frequently *slower* than plain backtracking, because most rules are cheap
and never re-entered at the same position. So `(memo)` is opt-in per rule, and
left-recursive rules get `memo_left_rec` automatically because they require it.

Where to put them is a measurement, not a guess: the generated meta-parser took 9.2
seconds on `python.gram` until seven annotations took it to 10.7ms, and the seven were not
predictable from reading the grammar.

### 6.2 Error recovery is a first-class feature, not a postscript

70 of 277 rules — a quarter of the grammar — exist only to produce good error messages,
via a **two-pass strategy**: parse normally; if it fails, re-parse with the error rules
enabled to find a specific diagnosis; if the second pass has nothing better to say, report
the *first* pass's location, so bad error rules cannot make messages worse.

This has to be designed in from the start, because it touches the engine (two-pass driver,
rule gating), the action DSL (a portable diagnostic vocabulary replacing
`RAISE_SYNTAX_ERROR_KNOWN_RANGE` and friends), and every target runtime.

pegen marks these rules with an explicit `(error)` flag rather than CPython's `invalid_*`
name prefix, which a grammar can collide with by accident (`invalid_escape`) and which
bakes one language's naming habits into the notation.

**As built at milestone 9.** An `(error)` rule returns immediately unless
`ParserState::error_rules_enabled` is set — named for what it means rather than for which
pass it happens to be. The first pass's fallback position is the furthest the cursor
reached, not where it stopped. The driver is emitted only for a grammar that has an
`(error)` rule, so nothing pays for a feature it does not use.

The vocabulary is one function: `error("…")` reports and abandons the parse at the
alternative's span, with `++` extended to strings so a diagnosis can quote the input. Both
are deliberately less than CPython's `RAISE_SYNTAX_ERROR_*` family; `error_at`, to point
somewhere other than the alternative's start, waits for a grammar that needs it.

### 6.3 Left recursion has limits

Seed-and-grow from Part 5 handles **direct** left recursion. Indirect and mutual left
recursion need the full Warth et al. treatment and interact subtly with memoisation, so
they are detected and rejected with a clear message rather than emitting a parser that
stack-overflows at runtime.

Milestone 10 turns that from a scoping decision into work: `python.gram` has a real
indirect cycle in its match-statement patterns, and CPython's own generator handles it.


## 7. Differential testing

Part 9 of the series is clear that what made the CPython grammar work was the
bulk-test-against-real-code loop. The multi-target analogue is stronger and should exist
early:

> One grammar → N generated parsers → run all N over the same corpus → assert the
> serialised ASTs are **identical**.

Any divergence is a backend bug, and it is found automatically. This is the single
highest-value piece of infrastructure in the project and it is cheap once AST
serialisation exists. Build it before the third backend, not after.

**As built at milestone 6.** `tests/differential.rs`, over four grammars: `expr.peg` for
the generic-tree path, and `calc.peg`, `json.peg` and `actions.peg` for the typed one.

The typed half is the part the sketch above underestimated, and the reason is worth
recording. "Once AST serialisation exists" was doing a lot of work: nothing serialised a
typed AST, and the obvious way to fix that — let each backend emit its own dump — is
wrong. Two hand-written formats that happen to agree today are free to drift, and a
harness that reports a formatting difference as a parsing difference is worse than none.
So the format is fixed in `src/backend/dump.rs` down to the literal text between the
fields, and a backend is asked only how to reach a field and how to join strings. The
scalar leaves are runtime functions (`dump_str` and its neighbours), because escaping is
exactly the sort of fiddly agreement that should be made once per target rather than once
per grammar.

Every generated parser therefore answers `parse(src).dump()`, whatever its start rule
produces. That is a debugging affordance worth having on its own; the harness is what
pays for it.

---

## 8. Backend architecture

**Decided:** a fixed, in-tree set of target languages. Adding one means implementing a
trait and registering it — no template engine, no plugin loading, no dynamic discovery.

The way to make that extension cheap is not to make the trait rich. It is to push work
down into shared code so the trait stays thin:

| Layer | Shared? | Contains |
|---|---|---|
| Front end | shared | grammar parsing, IR, left-recursion detection, memo decisions, action↔AST checking |
| Lowering | shared | rule IR → parser-domain IR (alternatives, binds, guards, spans) |
| **Backend trait** | **per target** | rendering that IR as surface syntax; AST type declarations; reserved-word escaping |
| Runtime library | per target | tokeniser buffer, memo cache, the rule decorators |

### Keep the IR parser-domain, not general-purpose

The naive trait exposes `emit_if`, `emit_let`, `emit_return` — general control flow. That
fails, because the target languages disagree about exactly the construct the generated
parser leans on hardest: *try a parse, bind the result, branch on failure.*

- Python: `if (a := self.expr()):` — the walrus ladder from the blog series
- Rust: `if let Some(a) = self.expr()` — no walrus, and `Option`, not truthiness
- C: call, assign, `if (a == NULL) goto error;` — plus arena allocation

If the IR is general control flow, every backend re-derives that pattern and they drift.
So model the *parser-domain* operation instead — "match this sequence of items, binding
each, falling through to the next alternative on failure" — as a single IR node, and let
each backend render the whole shape once.

### What it became, at milestone 6

The trait was deliberately not written until a second backend existed, on the principle
that you cannot design a good N-target interface from one target. That held up: three of
its hooks exist only because Rust needs them and a dynamic target does not, and each has a
do-nothing default — `Actions::coerce` (wrap a bare `T` where `T?` is wanted),
`Actions::var_use` (clone a binding named twice), and `Declarations::ty_text`, which
returns the empty string for Python because a dynamically typed target has no answer.
Designing from Rust alone would have baked all three in as unconditional.

`src/backend/target.rs` is split four ways so an implementation can be split across files
too: `Naming`, `Actions` (the §4 expression forms), `Declarations` (the §5 types, plus the
canonical dump) and `Backend` (the parser itself). Around 45 methods rather than the 15–25
the sketch guessed, and the overrun is worth being honest about: it is not abstraction that
grew, it is that a backend renders more distinct constructs than the estimate counted.
Each is a handful of lines per target and none of them makes a decision.

The driver, `src/backend/emit.rs`, took *more* than the sketch expected. Every one of
these was being decided twice, once per emitter, and is now decided once: which rules need
a memo cache, what each rule and item produces, the order items bind in, how a gather
splices its separator away, which item an action-less alternative passes through, what the
token table holds, what a grammar with an `(error)` rule or an indirect left-recursive
cycle is told, the whole action-DSL traversal, and the walk over declared types. Two prose
explanations of several of those had already begun to diverge, which is the failure mode
the extraction was really for.

Verified by requiring both backends' output to stay **byte-identical** across every
grammar and both trace modes. That is the property worth having for a refactor of a code
generator: the suite proves the output still works, and the byte comparison proves it is
still the same output.

### Which target comes next

The trait's shape is set by whichever languages come first, so the second was chosen to be
as *unlike* Rust as possible: Rust and Python between them cover the memory axis
(ownership against GC) and the failure axis (`Option` against truthiness and exceptions).

**C is the remaining real test** — arena allocation and NULL propagation are what
`python.gram`'s actions are shaped around, and CPython's pegen proves a C backend is
achievable. A generator that emits Rust, Python and C will emit Java, Go, TypeScript and
C# almost for free; one that emits three GC'd dynamic languages will need reworking the
first time someone asks for C. Node storage is already settled for it: §5's arena of
integer handles is the one representation that survives all three memory models.

A second *Rust* backend built on macros stays optional. Its value is as the cheapest real
test of whether the trait abstracts over surface syntax — two backends, one target
language, radically different output — rather than as something anyone needs.

## 9. Open questions

Answered, and recorded where they were decided: the **backend interface** (§8, a thin
in-tree trait), **typed or untyped actions** (§4, typed over structure and node types and
untyped below), and **what regex syntax is portable** (§3, whatever `src/regex/parse.rs`
accepts — one engine has since agreed, which is not a proof).

Still live:

- **Which target ships next.** Only sequencing, but C is the one that would test the
  interface hardest (§8).
- **Do externs get a portable default?** For a handful — `flatten`, projection — the
  answer is clearly yes and they are builtins already. Where exactly is the line?
- **`\d \w \s` and `i` are Unicode here, which matches Python but not JavaScript.** The
  front end is `regex-syntax`, so they resolve as the `regex` crate resolves them and the
  DFA is over scalar ranges, costing nothing. JavaScript makes `\d \w` ASCII-only, so
  `\w+` would lex `café` as five characters here and three there. The fix is not to pick a
  definition: a backend emitting pattern *source* should re-render from the parsed AST,
  where the shorthand is already an explicit range list, so it never reaches the target
  engine. Worth doing when such a backend exists, not before.
- **Unicode in the tokeniser.** Identifier classes are `XID_Start`/`XID_Continue` in
  Python but ASCII in C. Per-target Unicode tables are heavy; is a declared character-class
  vocabulary enough?
- **Incremental / error-tolerant parsing** for editor use — design for it, or say plainly
  that it is out of scope? (Tree-sitter's niche; probably out of scope, but say so.)
