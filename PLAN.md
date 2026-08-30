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

Design decisions below are grounded in measurements of the real
[`Grammar/python.gram`](https://github.com/python/cpython/blob/main/Grammar/python.gram)
(1661 lines, fetched 2026-08-24), not on the toy grammar from the blog series.

| Measure | Value |
|---|---|
| Rules | 277 |
| …of which `invalid_*` (error-recovery only) | 70 (25%) |
| …of which explicitly `(memo)` | **18 (6.5%)** |
| Actions `{ … }` | ~257 |
| Distinct `_PyPegen_*` runtime helpers | 59 |
| `~` (cut) uses | 9 |
| `&&` (eager) uses | 9 |
| Distinct token types referenced | ~14 |
| Left-recursive rules | 10 |

And of the *generated* [`Parser/parser.c`](https://github.com/python/cpython/blob/main/Parser/parser.c)
(39,628 lines from 1,661 lines of grammar — a **24× expansion**):

| Measure | Value |
|---|---|
| Rule functions emitted | 459 |
| …declared in the grammar | 277 |
| …**synthetic** (desugared) | **180 (39%)** |
| — `_loop0_N` (`e*`) | 44 |
| — `_loop1_N` (`e+`) | 23 |
| — `_gather_N` (`s.e+`) | 26 |
| — `_tmp_N` (groups, lookahead bodies) | 87 |

Action breakdown (~257 total):

| Kind | Count | Example |
|---|---|---|
| AST node construction | ~98 | `_PyAST_BinOp(a, Add, b, EXTRA)` |
| Runtime helper call | ~57 | `_PyPegen_singleton_seq(p, a)` |
| Pass-through (`{ a }`) | 45 | `a` |
| Mixed helper + AST | ~20 | `_PyAST_Global(CHECK(…, _PyPegen_map_names_to_ids(p, a)), EXTRA)` |
| Version gate | 20 | `CHECK_VERSION(stmt_ty, 6, "…", …)` |
| Error reporting | ~13 | `RAISE_SYNTAX_ERROR_ON_NEXT_TOKEN("…")` |

**The finding that drives the whole design:** of ~150 helper call sites, roughly 90 are
generic collection plumbing — `singleton_seq` (17), `seq_insert_in_front` (9),
`seq_append_to_end` (5), `seq_flatten`, `join_sequences`, `map_names_to_ids` (4), and the
`get_keys`/`get_values`/`get_exprs`/`get_patterns`/`get_cmpops` family (~12), plus pair
constructors like `cmpop_expr_pair` (10), `name_default_pair` (8), `star_etc` (7),
`key_value_pair`, `slash_with_default` (4). Every one of these is list construction,
concatenation, field projection over a list, or a tuple type.

The remaining ~60 are genuinely Python-specific: `set_expr_context` (10),
`make_arguments` (10), `augoperator` (13), and the f-string / numeric-literal /
diagnostic families.

**Therefore: the action language needs to cover construction + list ops + projection
natively, and everything else through a declared escape hatch.** Roughly 85% declarative
is achievable; 100% is not, and designing as if it were is the main trap.

---

## 2. Pipeline

```
grammar.peg ─┬─► [tokens section]  ─► token DFA + mode table ─┐
             ├─► [ast section]     ─► node type declarations ─┤
             └─► [rules section]   ─► rule IR ────────────────┤
                                                              ▼
                                                    typecheck + analysis
                                    (left-recursion detection, memo hints,
                                     action ⊢ AST checking, extern collection)
                                                              │
                                                              ▼
                                                         backend IR
                                                              │
                              ┌───────────────┬───────────────┼───────────────┐
                              ▼               ▼               ▼               ▼
                            Rust            Python           C              …
                        parser + AST    parser + AST    parser + AST
                              +               +               +
                          runtime lib     runtime lib     runtime lib   (hand-written,
                                                                         one per target)
```

Two artifacts per target language:

1. **Generated code** — one parser method per rule, AST type definitions. Fat, ugly,
   readable, debuggable. Exactly the shape of the blog series' output.
2. **A hand-written runtime library** — `Tokenizer` (mark/reset/peek), the memo cache,
   and the `lookahead()`/`loop()`/`separated()` helpers. Small and written once per
   target. This is unavoidable, so keep it *thin* and put all the complexity in
   generated code.

   Refined at milestone 5: "thin" means *free of target-specific policy*, not literally
   small. Trace, memo and seed-and-grow are byte-identical for every rule in a target, so
   emitting them per rule is duplication, not expressiveness — the Rust runtime exposes
   them as decorators taking the raw rule as a `fn` pointer, and generated wrappers are
   one line. That is the blog series' Python decorator without a macro, and it removed
   a third of the generated code. The test is whether a *new target* has to reimplement
   the logic (then it belongs in generated code) or merely re-express it once (then it
   belongs in the runtime).

---

## 3. Tokenizer

The mistake to avoid is a growing catalog of `@`-flags for tokenizer behaviours, where
every flag must be implemented by every target runtime — that is O(behaviours × targets)
of hand-written code.

Split the problem in two:

### Axis A — the token grammar (fully declarative, zero per-target work)

What counts as an identifier, a number, an operator. This is regular; declare it in the
grammar and compile it to a table the runtime interprets. **There is no built-in token
catalog** — no privileged `NUMBER`. This dissolves the `1.` vs `.1` problem: it is a
regex question, not a generator question, and a grammar wanting three numeric token
types simply declares three.

```
lexer {
    tokens {
        INT      = /[0-9](_?[0-9])*/
        FLOAT    = /[0-9]*\.[0-9]+([eE][+-]?[0-9]+)?/   # allows .1
        IMAGINARY= /{FLOAT}[jJ]/
        NAME     = /[A-Za-z_][A-Za-z0-9_]*/
        skip     = /[ \t]+/ | /#[^\n]*/
    }
}
```

Keywords need first-class support, because they are a token/grammar *interaction*, not a
regex: a keyword is a `NAME` that is reserved, and a **soft keyword** is a `NAME` matched
contextually. `python.gram` marks the distinction by quote style — `'if'` hard,
`"type"` soft — and it is painful to retrofit, so build it in from the start.

#### As built at M3

`/re/flags` or `@re@flags`; the second delimiter exists so a pattern full of slashes
needs no escaping. Flags are `i s x` — no `m`, since it only changes what `^` and `$`
mean and those are rejected. `skip` is the reserved name for what is discarded.

Matching is **ordered first-match**, not longest-match — the same discipline as the
parser's alternatives, and deterministic for the same reason. At each position: `skip`
patterns, then the grammar's punctuation literals longest-first, then declared patterns
in declaration order. The consequence is that declaration order is semantic: `INT` before
`FLOAT` takes the `1` of `1.5` and leaves `.5`.

A grammar that declares no block gets a built-in `NAME`/`NUMBER`/`STRING` set, so
grammars written before the block existed still generate. `ENDMARKER` is synthesised and
never declared.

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

`indents` and `brackets` only; the mode stack is deferred until a grammar in the tree
needs it, on the same reasoning §8 gives for the backend trait. `meta.peg` looked like the
consumer that would force it, and was not: a regex literal recognised only after `=` or
`|` is one token of lookbehind, which the guard above covers. What still wants a mode
stack is what genuinely nests — f-strings, heredocs, a tag language switching at
`<tagname`.

A grammar declares them in a `lexer { … }` block, which owns everything lexical — the
stateful dialects and the patterns they run beside:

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
  against (`tokenizer.md` §5). The tab width is part of what the name *means*. The
  `opener` this section asks for was left out for the same kind of reason: CPython's
  tokeniser never consults the `:` — `INDENT`/`DEDENT` come purely from column changes,
  and the grammar handles the colon — so there is no reference behaviour to copy.
- **`NEWLINE`, `INDENT` and `DEDENT` are reserved and appended** after the declared token
  types. Appending rather than prepending means adding `indents` to an existing grammar
  moves no index. They carry no pattern, since the algorithm emits them.
- **A `skip` pattern that can match a newline is refused** when `indents` is declared. Every
  grammar written before this used `skip = /[ \t\r\n]+/`, which would swallow the very
  line structure the indent stack is built from — and the resulting parse error would
  surface a long way from its cause. The check walks the pattern's `Hir`, so a newline
  hidden inside `[\x00-\x20]` is caught too.

The algorithm is hand-written in each runtime, as this section always intended. That makes
correlated error the likely failure rather than divergence — the Python copy was ported
from the Rust one, so the differential harness would happily agree on two identical
mistakes. It is therefore also checked against `meta::lexer`, the bootstrap lexer, which
is an independent implementation that predates both.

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

The DSL above, parsed by `meta::action` and checked by `ast::check`. Four decisions the
sketch did not settle:

**Checking is opt-in, on the presence of an `ast { … }` block.** A grammar with no block
declares nothing, so its actions stay opaque text and are never even parsed as the DSL.
That is what lets `python.gram` — 257 actions of C — keep compiling, and it means the
DSL can grow without breaking grammars that never asked for it.

**How much is checked: structure and node types, not scalars.** The checker verifies
arity, field names, cardinality, unknown nodes, and that a field declared `expr` receives
an `expr`. It does *not* distinguish `identifier` from `string` from `constant` — those
are four opaque built-in names (`string`, `int`, `float`, `bool`) that the backend maps
to its own vocabulary. This answers §11's "typed or untyped" question in the middle:
the win is real and the DSL never has to model a target's type system to get it.

**`Unknown` keeps a partly-annotated grammar checkable.** A rule with no `[type]`
annotation has an unknown type, which is assignable in both directions. Its own action is
still checked internally — an unknown binding or a misspelt node is still an error — but
its result is not compared against anything. Without this, adding an `ast` block would
mean annotating every rule in the same commit.

**The implicit pass-through needed a stated rule.** `{ a }` is never written, but "the
alternative has one named item" is not quite it: `start: expression ENDMARKER` has two
items and one obvious answer. The rule is that bindings are the candidates if any exist,
otherwise rule references — tokens and literals are not values anyone wants. Exactly one
candidate passes through; zero or several is an error, unless the rule is unannotated.

Two more the emitter forced. **Constructor arguments are bound to temporaries before the
allocation** — `{ let _f0 = …; self.ast.alloc_expr(…) }` — because an argument that reads
the arena, or allocates in it, cannot be evaluated inside the call that borrows it
mutably. And **a binding named once is moved, named twice is cloned**: a handle is `Copy`
so it costs nothing either way, but a `String` or a list is where it would.

Not yet built, and deliberately: the DSL knows `flatten` and no other function, so an
unknown name in call position is an error rather than a call into the target. Externs
below are what turns that into a feature.

Also deliberate: **a rule in an AST-declaring grammar must carry a `[type]`**. Checking
tolerates its absence, since an unannotated rule simply is not compared against anything;
codegen cannot, because the function needs a return type. The line falls where every
other unsupported construct's does — at codegen, never at parse.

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

### Node representation: an arena — decided at M5, implemented at M4

**Decided.** Nodes live in an arena owned by the parser state, and a node handle is a
small `Copy` integer index. Children are indices, not owned values and not `Rc`.

The forcing constraint is memoisation. The memo has to store a result and hand it back on
every hit, so both directions must be O(1). Today `Node` is an owned tree and both
`memo_put` and `memo_get` deep-clone it, which makes seed-and-grow O(n²) — and hits are
*more* frequent than writes, since every recursive call in the grow loop is a hit.

`Rc<Node>` fixes that but only in Rust, and it has to go all the way down (a tree with
owned children still deep-clones below the memo boundary), so it trades one allocation
per rule node for one per node plus a refcount header, and scatters what is currently
contiguous. §8's memory axis has three columns — ownership/`Box`, GC, manual/arena — and
an index is the only representation that works in all of them. A C backend needs the
arena regardless; choosing it now means one representation instead of two.

**Built at M4.** Each declared type gets a `Vec` in a generated `Ast` struct, a
`Copy` handle (`ExprRef(u32)`) and an `Index` impl, so `ast[r]` reads a node and a
subtree is passed by index. A parse returns `Parsed { ast, root }`, because a handle
without its arena means nothing.

Two refinements the sketch did not anticipate. A declared type whose variants are *all*
field-less — `operator = Add | Sub` — is a plain `Copy` enum rather than an arena entry,
since a handle to nothing costs an indirection and buys none. And lists are `Vec<Ref>`
inline in the node rather than arena slices: the memo still clones one on a hit, but a
vector of handles is flat and shallow, which is the part that mattered.

A grammar that declares no AST keeps the generic `Node`, and keeps the O(n²) memo with
it. That is the honest cost of not saying what you are building.

### Declaring the types

**Declare them; do not infer them.** Inference from actions is superficially attractive
and wrong: a typo in a node name silently invents a node type, field cardinality
(single / list / optional) is not recoverable from constructor calls alone, and the AST
is a public contract for downstream consumers that deserves to be written down.

Steal the shape of [ASDL](https://github.com/python/cpython/blob/main/Parser/Python.asdl),
which already has exactly the right vocabulary — sum types, named variants, `*` sequence,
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

Offer `--scaffold-ast` as a *convenience*: infer a first draft from the actions, print it,
let the author edit and commit it. Captures the ergonomic benefit without the semantic
cost.

**Reserved-word escaping is a real, non-obvious requirement.** `Python.asdl` already
carries the comment *"use 'orelse' because else is a keyword in target languages"* — a
language-agnostic concern present in CPython's own AST. Every generated field, variant,
and rule name must be checked against a per-target reserved-word list and escaped
(`r#else` in Rust, `else_` in Python, …) rather than silently emitting broken code.

---

## 6. What the blog series does not tell you

Three things visible in `python.gram` but absent from the series, each of which is
expensive to retrofit:

### 6.1 Memoise selectively, not universally

The series says memoise every rule. **CPython memoises 18 of 277.** Full packrat costs a
lot of memory and is frequently *slower* than plain backtracking, because most rules are
cheap and never re-entered at the same position.

Design: `(memo)` is opt-in per rule. Left-recursive rules get `memo_left_rec`
automatically (they require it). Ship a `--profile` mode that counts re-entries per rule
per position over a corpus and *suggests* where to add `(memo)`.

### 6.2 Error recovery is a first-class feature, not a postscript

70 of 277 rules — a quarter of the grammar — exist only to produce good error messages,
via a **two-pass strategy**: parse normally; if it fails, re-parse with `invalid_*` rules
enabled to find a specific diagnosis; if the second pass also produces only a generic
error, report the *first* pass's location (so bad `invalid_` rules cannot make messages
worse).

This needs designing in from the start, because it touches the engine (two-pass driver,
rule gating), the action DSL (a portable diagnostic vocabulary replacing
`RAISE_SYNTAX_ERROR_KNOWN_RANGE` and friends), and every target runtime.

pegen marks these rules with an explicit `(error)` flag rather than CPython's `invalid_*`
name prefix, which a grammar can collide with by accident (`invalid_escape`) and which
bakes one language's naming habits into the notation.

#### As built at milestone 9

A rule flagged `(error)` returns immediately unless `ParserState::error_rules_enabled` is
set — named for what it means rather than for which pass it happens to be. The entry point
runs the two passes and applies the rule above: the second pass's diagnosis wins if it has
one, and otherwise the first pass's report stands, taken from the furthest the cursor
reached rather than from where it stopped. It is emitted only for a grammar that has an
`(error)` rule, so nothing pays for a feature it does not use.

The vocabulary is one function: `error("…")` reports and abandons the parse, at the
alternative's span. `++` joins strings as well as lists, so a diagnosis can quote the
input. Both are deliberately less than CPython's `RAISE_SYNTAX_ERROR_*` family —
`error_at`, to point somewhere other than the alternative's start, waits for a grammar
that needs it.

### 6.3 Left recursion has limits

The seed-and-grow algorithm from Part 5 handles **direct** left recursion. Indirect and
mutual left recursion need the full Warth et al. treatment and interact subtly with
memoisation. Decide the supported scope explicitly and **detect and reject** what is out
of scope with a clear message, rather than emitting a parser that stack-overflows at
runtime.

---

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
Plugins are a possible future; they are overkill now.

The way to make that extension *cheap* is not to make the trait rich. It is to push work
down into shared code so the trait stays thin:

| Layer | Shared? | Contains |
|---|---|---|
| Front end | shared | grammar parsing, IR, left-recursion detection, memo decisions, action↔AST checking |
| Lowering | shared | rule IR → parser-domain IR (alternatives, binds, guards, spans) |
| **Backend trait** | **per target** | rendering that IR as surface syntax; AST type declarations; reserved-word escaping |
| Runtime library | per target | `Tokenizer` (mark/reset/peek), memo cache, `lookahead()`/`loop()`/`separated()` |

### Optional: a second Rust backend built on macros

`rust` emits plain functions on purpose — the generated file says what it does, which is
why it is worth committing to the repo. A `rust-macro` variant using a `#[memoize]`-style
attribute would suit people who do not care to read the output, and it costs them a
proc-macro dependency.

Worth doing *only after* the trait exists, because it is the cheapest real test of
whether the trait actually abstracts over surface syntax: two backends, one target
language, radically different output. If `rust-macro` cannot be written against the
trait, the trait is modelling Rust rather than parsing. Strictly optional.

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
each backend render the whole shape once. Backend authors write that pattern one time,
not once per rule.

That puts the trait at roughly 15–25 methods: the alternative shape, the item matchers,
the action-DSL expression forms (§4), AST type declarations (§5), and name escaping.

### Do not design the trait until the second backend exists

You cannot design a good N-target interface from one target. Write the Rust backend
**concretely and directly** — no trait, no abstraction — through milestones 2–5. Extract
the trait when adding the second backend, where the real axes of variation become
visible. This is the single biggest simplification available to the initial attempt, and
it costs nothing: the extraction is mechanical once two concrete emitters exist.

#### What it became, at milestone 6

`src/backend/target.rs`, split four ways so an implementation can be split across files
too: `Naming` (identifiers, keyword escaping, string literals), `Actions` (the §4
expression forms), `Declarations` (the §5 types, plus the canonical dump), and `Backend`
(the parser itself). Around 45 methods rather than the 15–25 guessed above, and the
overrun is worth being honest about: it is not abstraction that grew, it is that a
backend renders more distinct constructs than the estimate counted — every step kind,
every alternative and loop boundary, the prelude and the token table. Each one is a
handful of lines per target and none of them makes a decision.

The driver is `src/backend/emit.rs`, and it took *more* than the sketch expected. Every
one of these was being decided twice, once per emitter, and is now decided once: which
rules need a memo cache, what each rule and item produces, the order items bind in, how a
gather splices its separator away, which item an action-less alternative passes through,
which item a loop repeats, what the token table holds, what a grammar with an `(error)`
rule or an indirect left-recursive cycle is told, the whole action-DSL traversal, and the
walk over declared types. The two prose explanations of several of those had already
begun to diverge, which is the failure mode the extraction was really for.

Two hooks exist only because Rust needs them and a dynamic target does not, and both have
a do-nothing default: `Actions::coerce` (wrap a bare `T` where `T?` is wanted) and
`Actions::var_use` (clone a binding named twice). A third, `Declarations::ty_text`,
returns the empty string for Python — the driver asks how a type is spelled and a
dynamically typed target has no answer. Designing the interface from Rust alone would
have baked all three in as unconditional, which is exactly the argument for waiting.

The extraction was verified by requiring both backends' output to stay **byte-identical**
across every grammar in the tree and both trace modes. That is the property worth having
for a refactor of a code generator: the test suite proves the output still works, and the
byte comparison proves it is still the same output.

### Choose the second backend for maximum contrast

Since the trait's shape is determined by whichever two languages come first, pick the
second to be as *unlike* Rust as possible rather than as similar as possible. Three axes
matter, and they are the ones that break naive abstractions:

| Axis | Rust | Python | C |
|---|---|---|---|
| Memory | ownership, `Box` | GC | manual / arena |

Node storage is settled ahead of this: an arena with integer handles, which is the one
representation that survives all three columns. See §5.
| Failure | `Option` / `Result` | truthiness, exceptions | `NULL` + explicit propagation |
| Types | static, explicit | dynamic | static, manual |

Rust + Python covers memory and failure. **C is the real test** — arena allocation and
NULL propagation are what `python.gram`'s actions are shaped around, and CPython's pegen
proves a C backend is achievable. A generator that emits Rust, Python and C will emit
Java, Go, TypeScript and C# almost for free; one that emits three GC'd dynamic languages
will need reworking the first time someone asks for C.

### Make one backend the oracle

With a fixed backend set, the differential harness (§7) gets sharper: designate one
backend — Rust, since the generator is Rust and it is the easiest to debug in-process —
as the **reference implementation**. Every other backend is diffed against it over the
corpus. Divergence is then not just "a bug somewhere" but "a bug in *that* backend."

### Budget for the runtime

Adding a language is codegen **plus** a hand-written runtime, and the runtime is the part
that cannot be generated. Keeping it thin is therefore what actually makes targets cheap
to add. Target a few hundred lines: tokenizer buffer with `mark`/`reset`/`peek`, the memo
cache, and the three helpers. Anything more that starts accumulating there is a sign it
belongs in generated code instead.

---

## 9. Milestones 1–2: concrete design

All decided. This section is the spec for the first two milestones.

### 9.1 The generated rule skeleton

Every rule function in `parser.c` has the same shape. Stripped of C-specific noise
(`goto done`, `p->level--`, manual `realloc`, arena handling), it is:

```
guard recursion depth
guard hard-error flag
[if memoised -> return cached]
mark = p.mark
capture start position                  # for spans
for each alternative:
    if (item1 && item2 && ...):         # bind each item as it matches
        capture end position
        _res = <action>
        return _res
    p.mark = mark                       # reset, try next alternative
return NO_MATCH
```

That skeleton is language-independent and is what the backend renders. Everything the
C output adds on top of it is target-specific.

### 9.2 Desugaring belongs to the front end — settled by evidence

`parser.c` emits **459 rule functions from 279 declared rules**; 180 are synthetic. The
backend never sees `(a | b)*` or `','.item+` — only a flat rule named `_loop0_7`.

**Therefore the IR handed to any backend is flat: rules → alternatives → items.** The
desugarer is a substantial, shared front-end pass, not an afterthought, and it runs
before codegen ever sees the grammar:

| Surface | Desugars to |
|---|---|
| `( a b )` | `_tmp_N` rule |
| `( a )` | *nothing* — collapses to `a` |
| `[ a b ]` | `_tmp_N` rule, optional at the use site |
| `[ a ]` / `a?` | *nothing* — an optional item, no rule |
| `e*` | `_loop0_N` rule |
| `e+` | `_loop1_N` rule |
| `s.e+` | `_loop0_M: s e` **and** `_gather_N: e _loop0_M` |

Two behaviours are not obvious from reading the grammar and were recovered by diffing
generated output against `parser.c`:

- **Synthetic rules are deduplicated.** `python.gram` writes `[',']` fifteen times; all
  fifteen share one rule. Without this, desugaring `python.gram` produces 409 synthetic
  rules instead of 180.
- **Single-item groups and optionals produce no rule at all.** `[',']` is just an
  optional token.

With both implemented, the synthetic counts match CPython **exactly** for `_loop0` (44),
`_loop1` (23) and `_gather` (26). `_tmp` comes out at 92 against CPython's 87; the five
extra are alpha-equivalent pairs differing only in binding names and action text, which
cannot be proven equivalent while actions are opaque (see §9.4). Under-merging costs a
rule function; over-merging would miscompile, so the conservative direction is correct.

Naming the synthetic rules after CPython's scheme is worth doing: it makes generated
output diffable against `parser.c` when debugging.

### 9.3 Three structural facts to build in from the start

- **Left-recursive rules emit two functions** — `X_rule` (the seed-and-grow loop from
  Part 5) and `X_raw` (the undecorated body). The blog's decorator, made concrete. Only
  10 of 277 rules need it.
- ~~**The memo cache is keyed by a rule-id enum**~~ — *superseded at M4:* once each rule
  returns its own type, one shared cache cannot hold them. Each memoised rule has its own
  map, reached by a `fn` pointer passed to the decorator, so the id is no longer a key.
- **Cut (`~`) is a local flag.** Set `cut = true` when the marker is passed; after an
  alternative fails, if `cut` is set, stop trying further alternatives and fail the rule.
  Far simpler than its reputation — *built, and it was: one flag per rule that needs one,
  set where the `~` sits, checked after each alternative resets.*

### 9.4 Decisions

**M1 parses the full PEP 617 surface; M2 implements a subset.**
The grammar parser accepts everything `python.gram` uses — rule types, `~`, `&&`,
`s.e+`, `(memo)`, lookaheads, all the repetition forms — and builds IR for all of it.
Actions are captured as **opaque text** at M1 and are not interpreted. Constructs whose
semantics are not yet implemented fail at *codegen* with "not yet implemented", never at
parse time. Rationale: parsing surface syntax is cheap, and this avoids reopening the
grammar parser, the IR and the desugarer at every subsequent milestone.

**M2 ignores actions entirely and emits a generic parse tree.**
Rules return `Node { rule, children }`, exactly as in blog Parts 2–3. Rule return types
(`rule[type]`) are parsed and ignored. This keeps M2 strictly ahead of the action DSL
(§4) and the AST declarations (§5), which arrive at M4 — and it sidesteps the trap that
Part 6's calculator grammar is an *evaluator* (`{ expr + term }`), which the construction-
only DSL deliberately cannot express.

**Failure model: `Result<Option<T>, ParseError>`.**
Two channels, because there are genuinely two kinds of failure and conflating them is a
bug source:

| | Meaning | Caller does |
|---|---|---|
| `Ok(None)` | this alternative did not match | backtrack, try the next |
| `Err(e)` | hard error (syntax error raised, OOM, depth exceeded) | abort the whole parse |

CPython needs `if (p->error_indicator) { return NULL; }` at the top of **every**
alternative block — hundreds of hand-emitted checks — precisely because C cannot
propagate the second channel automatically. In Rust, `?` does it for free and makes the
omission unrepresentable.

**Tracing is emitted from M2, behind a generator flag.**
`pegen gen-rust --trace` emits the wrappers; without it they are absent entirely, not
compiled out. Originally a cargo feature, changed at M5: `cfg`/features are a Rust
mechanism, and every other target would need its own equivalent, whereas a generator flag
is the same switch everywhere. It also keeps the default output at one function per rule
— a rule only splits into `X`/`X_body` when something genuinely wraps it, which makes the
split a signal that the rule is memoised. Tracing is the prerequisite for the Part 4
visualisation and for debugging generated parsers at all, and retrofitting it means
touching every codegen path a second time.

### 9.5 What milestone 2 changed about the plan

Two things surfaced during implementation that move work earlier than scheduled.

**Left-recursion *detection* had to land in milestone 2, not 5.** `calc.peg` is
left-recursive, and a generated parser for it recurses at the same input position and
overflows the stack. Emitting that is not an acceptable intermediate state, so the
backend refused it until the implementation arrived. Note the asymmetry: the
*implementation* handles only direct left recursion, but **detection must be complete or
the rejection is unsound** — so it covers indirect recursion (`a: b …` / `b: a …`) and
recursion behind a nullable prefix (`a: b? a`), which needs a nullability fixpoint over
the whole grammar. That analysis is in `ir::analysis`; milestone 5 added the direct /
indirect split on top of it, and indirect cycles are still refused.

**The tokeniser needs the grammar's literal set.** `power: atom ['**' factor]` failed
because a hand-written tokeniser emitting single-character operators turns `**` into two
`*`. The fix is not a hardcoded operator table — that would be wrong for the next
language — but for the generator to collect every punctuation literal the grammar
mentions, sort longest-first, and emit it alongside the parser. Alphanumeric literals
(`'true'`) are excluded, since they arrive as identifiers and are matched by text.

That is a preview of §3's Axis A in miniature, and evidence for it: even the toy
tokeniser could not be written without knowing what the grammar says. The remaining
hardcoded decisions are exactly the ones milestone 3 must move into the grammar — most
visibly that a leading `-` is always an operator, which is right for `expr.peg` (`a - 1`)
and wrong for JSON (`-1.5`).

**`&&` (forced items) came forward too, and it was nearly free.** The hard-error channel
existed for it already, so implementing it was one codegen arm plus one runtime
constructor. `json.peg` now writes `'{' a=','.member+ &&'}'`, and an unterminated object
reports `expected '}', found end of input` at the right byte instead of a generic failure
at the start of the document.

What it does *not* do is worth stating, because it marks the line M9 has to cross. A bare
`{` never reaches the forced item — the first alternative fails on `}`, the second fails
inside `member+`, and both are ordinary soft failures. `&&` can only fire on a path the
parser actually walks far enough to commit on. Catching the rest means alternatives
written solely to fail, which is precisely what CPython's 70 `invalid_*` rules are and why
§6.2 gives them a two-pass driver rather than treating them as ordinary rules.

### 9.6 Explicitly out of scope for M1–M2

Deferred, with the milestone that owns them: the declarative tokeniser (M3 — M2 hand-writes
a tokeniser for the toy grammar), the action DSL and AST declarations (M4), the backend
trait (M6 — the Rust backend stays concrete until a second backend exists, per §8), `~`
semantics (parsed at M1, implemented later).

`&&` was in that list and came forward into M2 — see §9.5.

---

## 10. Milestones

**Status lives in `MILESTONES.md`**, not here — one table, so the two cannot disagree.
What follows is why two of them are worth the trouble.

Milestone 8 was worth taking seriously for the same reason Part 7 gives: it is the
forcing function that proves the notation is expressive enough. It behaved like one. What
it forced was not the mechanism anyone expected — it was that the CST had been quietly
*interpreting* rather than recording, and no grammar can describe a tree whose contents
depend on a hand-written reading of the source. Moving every one of those readings into
desugaring is what made `meta.peg` expressible, and it cost no new notation.

It also found a codegen bug nothing else could: `meta.peg` is the first grammar with a
rule whose name contains `_p`, which the Rust backend was substituting for `self`.

Milestone 10 is the honest acceptance test — `python.gram` is the most demanding PEG
grammar in existence, and CPython's `ast` module gives a ground-truth AST to diff
against.

---

## 11. Open questions

- ~~**Backend interface**~~ — *decided, see §8:* fixed in-tree backends behind a thin
  trait; no templates, no plugins. *Built at 6* — `src/backend/target.rs`, and §8 records
  what it became. Remaining sub-question: **which languages ship first**, which matters
  only for sequencing (see §8, "maximum contrast"). C is still the one that would test
  the interface hardest.
- ~~**Typed or untyped action DSL?**~~ — *decided at 4a, see §4:* typed over structure
  and node types, untyped below that. Scalars are four opaque built-in names the backend
  maps, so the DSL never has to model a target's type system. ~~*Sub-question: whether a
  backend ever needs `identifier` and `string` to differ.*~~ — *answered at 6: no.* Python
  wanted exactly what Rust wanted from the four names, and the only place the two targets
  differ on a scalar at all is how a literal is spelled (`"x".to_string()` against `"x"`),
  which is one method. A target where they had to differ would need a type system the DSL
  is deliberately not modelling.
- **Do externs get a portable default?** For a handful (`flatten`, projection) the answer
  is clearly yes — they should be builtins. Where exactly is the line?
- ~~**What regex syntax is portable?**~~ — *decided, see §3:* the subset is whatever
  `src/regex/parse.rs` accepts, checked for every target during desugaring. ~~*Remaining
  sub-question: whether any real target's engine rejects something in the subset.*~~ —
  *answered at 6 for Python: no.* Every pattern in the tree re-renders through
  `regex::source` and Python's `re` accepts all of them, and the harness compares what
  they tokenise rather than only that they compile. That is one engine, not a proof; a
  target with a weaker engine would still show up here first.
- **`\d \w \s` and `i` are Unicode, which matches Python but not JavaScript.** Since the
  front end is `regex-syntax`, these resolve exactly as the `regex` crate resolves them —
  Unicode-aware — and the DFA is over scalar ranges, so Unicode matching costs nothing.
  Python's `re` agrees; JavaScript makes `\d \w` ASCII-only, so `\w+` would lex `café` as
  five characters here and three there. The fix is not to pick a definition: a backend
  that emits pattern *source* should re-render it from the parsed AST, where the shorthand
  is already an explicit range list, so it never reaches the target engine at all. Worth
  doing when a source-emitting backend exists, not before.
- **Unicode in the tokeniser.** Identifier classes are `XID_Start`/`XID_Continue` in
  Python but ASCII in C. Per-target Unicode tables are heavy; is a declared character
  class vocabulary enough?
- **Incremental / error-tolerant parsing** for editor use — worth designing for now, or
  explicitly out of scope? (Tree-sitter's niche; probably out of scope, but say so.)
