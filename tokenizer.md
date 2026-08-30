# The tokenizer: how far Axis B generalises

A design discussion, prompted by a fair question after milestone 7: *does `layout { }`
just bolt on Python's indent/dedent? The goal is that virtually any grammar can be
expressed — some use no indentation at all, some use it differently.*

The short answer is that one third of the worry is a misunderstanding worth clearing up
(§2), one third is real and mostly a matter of missing parameters (§3), and one third is a
genuine architectural limit that should be named rather than papered over (§3, Tier 3).

**What it settled on:** the default stays a plain scanner; a grammar that needs more names
the behaviour it wants — `indents = python3` — and the generator expands that name into
parameters for one algorithm the runtimes already have (§5). §6 separates the four
mechanisms this touches, which is what keeps "extendable tokeniser" from looking like one
large problem. §7 says what to do and when, and §8 is the evidence, read out of CPython's
own tokeniser.

---

## 1. What `indents` actually does

It reports column changes. Nothing else.

```
'if x:\n    1\n' -> NAME NAME ':' NEWLINE INDENT NUMBER NEWLINE DEDENT ENDMARKER
'if x:\n1\n'     -> NAME NAME ':' NEWLINE NUMBER NEWLINE ENDMARKER
'if x:\n'        -> NAME NAME ':' NEWLINE ENDMARKER
```

The tokeniser never looks at the `:`. It does not know that a colon means anything, and
it does not enforce that an indented line follows one. That is CPython's design too —
`tokenize` happily tokenises `if x:\n1\n`, and the `IndentationError` comes from the
parser.

## 2. The Python-vs-YAML difference is a *grammar* choice, and already works

Requiring the indented follow-up line is one rule; making it optional is another. Both
are expressible today, against the identical `indents = python3` tokeniser.

**Required** (`grammar/blocks.peg`, Python-shaped):

```
suite[stmt*]: NEWLINE INDENT a=statements &&DEDENT { a }
```

**Optional** (YAML-shaped) — verified working:

```
item[node]: a=NAME ':' NEWLINE b=[suite] { Item(name: a.text, body: b ?? []) }
suite[node*]: INDENT a=items DEDENT { a }
```

```
'a:\n'                    => [(Item name="a" body=[])]
'a:\n    b:\n'            => [(Item name="a" body=[(Item name="b" body=[])])]
'a:\nb:\n'                => [(Item name="a" body=[]) (Item name="b" body=[])]
'a:\n    b:\n        c:\n'=> [(Item name="a" body=[(Item name="b" body=[(Item name="c" body=[])])])]
```

So the specific example that prompted this needs no new mechanism. This is the split the
design is *supposed* to have: the tokeniser reports structure, the grammar decides what
that structure obliges.

## 3. Where the real limits are

Three tiers, and they want different answers.

### Tier 1 — missing parameters of the same algorithm

Column-diffing is right, we just do not expose enough knobs. Each is a small, bounded
addition to one algorithm:

| Missing | Needed by |
|---|---|
| **Line continuation** (`\` at end of line suppresses NEWLINE) | Python itself — so milestone 10 needs it |
| **Tab consistency** — we resolve tabs to a width and move on; Python *rejects* ambiguous mixing (`TabError`) | strict Python parity |
| **Formfeed resets the column** (`\014` → column 0) | Python parity |
| **Depth caps** — we have none; Python errors past 100 indents / 200 brackets | Python parity |
| **Blank-line policy** — we always ignore them; some formats let one close a block | config and data formats, and Python's own interactive mode |
| **Dedent leniency** — we require an exact match to an outer level | languages that round down |

None of these needs a new architecture. **Line continuation is the one with a known
consumer**, and it should land when milestone 10 needs it, not speculatively. §8 gives the
exact shape of each from CPython's implementation — two of them are less obvious than the
one-line description above suggests.

### Tier 2 — genuinely different algorithms

These cannot be produced by diffing columns, however parameterised:

- **Haskell's offside rule.** A layout context opens after `let`/`where`/`do`/`of`, and
  the reference column is that of the first *token* after the keyword — not the line's
  indentation. Contexts are opened by tokens, not by lines.
- **YAML's block/flow contexts.** In `- - a`, the nesting comes from the `- ` markers, not
  from a column change. And inside a block scalar (`|`, `>`) indentation is *content*.

### Tier 3 — out of reach on purpose

- **Haskell's `parse-error(t)` rule**, which closes an implicit block when the enclosing
  parse fails. That makes the tokeniser and parser mutually recursive. No pre-pass or
  pipeline can express it, and it should be stated as out of scope rather than chased.
- **Indentation as content** (Markdown code blocks, YAML block scalars). The right answer
  there is that the *grammar* consumes the indentation, which needs the token stream to
  carry column information — a different request from layout, and worth keeping separate.

The honest position on YAML: its structural indentation is reachable, but *full* YAML is
not, and we should not claim it.

## 4. The constraint that shapes any fix

`PLAN.md` §3 opens by naming the trap:

> The mistake to avoid is a growing catalog of `@`-flags for tokenizer behaviours, where
> every flag must be implemented by every target runtime — that is O(behaviours × targets)
> of hand-written code.

A pluggable chain of handlers, as first imagined, walks straight into that — *if the
handlers live in the runtimes*. Today `indents` is hand-written twice (`src/runtime/mod.rs`
and `runtime/python/pegen_runtime.py`), and it already needed a cross-check against
`meta::lexer` because a port from one to the other makes correlated error the likely
failure. Three dialects × four targets is twelve hand-written state machines that must
agree byte for byte. That does not scale, and no amount of harness catches a bug present
in all of them.

## 5. Named dialects, not knobs

The design this discussion settled on, and what the notation now is. A grammar names the
behaviour it wants, in the block that owns everything lexical:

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

The default remains what it is today for a grammar that says nothing: a plain scanner,
one regex match at a time, which is all a whitespace-insensitive language ever needs.

The naming matters for a reason beyond ergonomics. Compare it against the alternative the
Tier-1 list would otherwise grow into:

```
indents(tab = 8, alt_tab = 1, continuation = "\\", formfeed = reset,
        blank = ignore, max_indent = 100, dedent = exact)
```

**A name has an oracle; a combination of knobs does not.** "Is `python3` correct?" has an
executable answer — run CPython and compare. "Is `tab=8, blank=close, continuation=none`
correct?" has no answer at all, because nobody has ever specified that language, so there
is nothing to be correct against. Named dialects also cannot be combined into nonsense,
and versioning them (`python3`, not `python`) is right: Python 2 and 3 genuinely differ on
tabs.

### Where the implementations live

The obvious reading of "a library of prepared tokenizer extensions" is one hand-written
implementation per dialect per target. §8 shows that is mostly avoidable.

Go back through what CPython's layout actually does: two tab widths compared for
`TabError`, formfeed resetting the column, backslash continuation in both its forms,
blank and comment lines ignored, depth caps, suppression at bracket depth zero,
exact-match dedent. **Every one is a parameter of the same column-diffing algorithm.**
There is no step in CPython's tokeniser that ours could not perform given the right
constants.

So a dialect need not be a new implementation. It can be a **preset the generator expands
into the parameter table** — the dialect library lives generator-side, as data, while each
runtime keeps one parameterised algorithm per *family*. That splits the cost cleanly:

| | Cost |
|---|---|
| A new dialect in an existing family — `python3`, `nim`, `coffee` | **Zero per-target work.** Different constants in a table already emitted. |
| A new *family* — Haskell's offside rule, where contexts open from tokens rather than line indentation | **One implementation per target.** No constant makes column-diffing do that. |

And the second set is small and closes fast: column-diffing (built), offside, mode-stack.
That is `PLAN.md` §3's original bet — *"there are only three"* — and it is holding.

### Why the algorithm itself cannot be generated

The tempting alternative: the generator already writes code in every target, so express a
dialect once as an emitter and render it per backend, the way `backend::dump` renders one
canonical format into two languages.

It does not carry over. `dump` needs only field access and string concatenation. A layout
algorithm needs loops, a mutable stack and branching — which means exposing general
control flow on the `Backend` trait, and that is exactly what `PLAN.md` §8 examined and
rejected: *"the naive trait exposes `emit_if`, `emit_let`, `emit_return` — general control
flow. That fails."* So a genuinely new family does cost N implementations, and there is no
clever way out.

*(An earlier draft of this document proposed splitting scanning from layout into a
pipeline of pure token-stream transformers, so stages could be generated. Presets make
that unnecessary for the whole column-diffing family, and §8 found that CPython
interleaves the two exactly as we do. Not worth the refactor on present evidence.)*

### The cost that actually hurts, and what fixes it

Writing an algorithm four times is a bounded afternoon each. Keeping four implementations
in agreement *forever* is the expensive part — and milestone 7 hit precisely that: the
Python runtime was ported from the Rust one, which makes correlated error the likely
failure rather than divergence, which is why the differential harness alone was not enough
and the `meta::lexer` cross-check had to be added.

**Named dialects are what make that tractable**, and it is the strongest argument for the
design. A named dialect can carry a **conformance corpus**: inputs plus expected token
streams, stored once, run against every target. Not targets checked against each other,
but every target checked against one external specification.

For `python3` the specification does not even need writing. CPython's own `tokenize`
module emits the stream, and the only adjustment is filtering `NL` and `COMMENT`, which
exist for round-tripping and correspond to the C tokeniser's `tok_extra_tokens` flag:

```
'if x:\n\n    # c\n    1\n'  ->  NAME NAME OP NEWLINE [NL] [COMMENT] [NL] INDENT NUMBER NEWLINE ... DEDENT
```

Strip the bracketed entries and that is our stream exactly. An anonymous bag of knobs can
never have this, because there is nothing to be conformant to.

## 6. Four mechanisms, not one

"Extendable tokeniser" looks like one large problem and is four small ones with very
different costs. Separating them is most of the work:

| | What it decides | Cost of a new one | State |
|---|---|---|---|
| **A. Patterns** | which bytes form a token | none — regex compiled to a table, portable data | built |
| **B. Cook** | what a token's text *means* | a table per dialect, one reader per target | built |
| **C. Stream shape** | which tokens exist at all | a state machine per *family* per target (§5) | one family built |
| **D. Mode switch** | which patterns are active | one mode stack per target, then data | open |

Where the grammars land:

| | json | meta | yaml | xml |
|---|---|---|---|---|
| A. Patterns | ✓ | ✓ | ✓ | ✓ |
| B. Cook | ✓ | ✓ | ✓ | ✓ entities |
| C. Stream shape | – | ✓ `python3` | ✓ *a second family* | – |
| D. Mode switch | – | – *a guard suffices* | ✓ block scalars | ✓ dominant |

**A. also covers one thing that looks like D.** A token type can be *guarded* by what
precedes it — `REGEX = /…/ after '=' | '|'` — which is lookbehind on one token, not a
mode. That is what `meta.peg` needs for a regex literal, and what JavaScript needs to
tell `/` division from `/` regex. Reach for the mode stack only where something must be
counted or nested: an f-string's braces, a heredoc's terminator, a tag language's
attribute region. A guarded type is offered ahead of the punctuation literals, since the
guard exists precisely to say that here a character is not the operator it usually
spells.

### B is the cheap one, and it was missing entirely

A cooker is a pure function `&str -> Result<String>`: no state, no interaction with the
scanner loop, none of what makes C and D expensive. `Token::value()` was the seam
reserved for it in both runtimes and was still the identity function, so what a grammar
got was the raw match, quotes included — `json.peg` producing `Str(value: "\"a\"")` where
JSON says `a`, and a `\n` reaching the AST as a backslash and an `n`.

**Now built, as `strings = json`.** Three decisions worth recording, because they are what
generalises:

- **The dialect contributes the token type**, rather than annotating one the grammar
  declared — the same mechanism `indents` uses to contribute `NEWLINE`/`INDENT`/`DEDENT`.
  A per-token annotation was rejected because a language has *several* string kinds with
  different rules (Python's `r"…"` cooks nothing; YAML's four quotings differ), and only a
  bundle can say that. `json.peg` no longer spells its own `STRING` pattern.
- **Cooking runs at tokenise time**, not inside `value()`, because a bad escape is a
  lexical error that wants a position and `value()` cannot fail. `\ud83d` alone is
  refused at the backslash, not at the token.
- **The dialect is parameters, not code.** `Cook { simple, hex4 }` is emitted as a table
  and one algorithm in each runtime reads it, so the next dialect in the family is a row.
  That is §5's claim made concrete on the cheapest of the four mechanisms: JSON, YAML,
  Python and Rust share `\n \t \\ \"` and differ only in the tail — `\xNN`, `\N{NAME}`,
  octal, `\u{…}` versus surrogate pairs, YAML's `\U`.

The oracle problem is the same as everywhere else here, and got the same answer: the
Rust and Python cookers were written twice, so the differential harness alone would pass
on a shared mistake. What makes the check real is a table of expected values taken from
json.org — `"😀"` is one scalar, `\/` is `/` — plus a round-trip through a
re-encoder, so a wrong decoding cannot survive by being wrong consistently.

### Where regex genuinely gives out — and where it does not

An escaped quote is *not* a reason to reach for D. `"this is a \"test\""` is matched
correctly today by `/"(?:[^"\\]|\\.)*"/`: the `\\.` branch consumes backslash-plus-next as
a unit, so an escaped `"` never terminates. An escaped string is a regular language — no
counting, no nesting — so a DFA settles it.

What actually needs D is nesting and recursion: `<tagname` switching to an attribute mode
and `>` to a content mode; `f"{'}'}"`, where the closing brace sits inside a nested
string; a heredoc whose terminator is *data read at runtime*, which no fixed pattern can
contain; and `meta.peg`'s own regex literal, recognised only after `=` or `|`.

That last one moves D forward in the plan. `PLAN.md` §3 deferred the mode stack on the
grounds that f-strings and heredocs were its only consumers and neither arrived before
`python.gram` at milestone 10. Milestone 8 needs it.

## 7. What to do, and when

**Done: the notation.** `lexer { … }` owns everything lexical, `tokens { … }` is a
sub-block of it, and `layout(tab = 8)` became `indents = python3`. That is the part worth
doing early even with one dialect, because it is the part that gets expensive later:
`meta.peg` describes the notation and milestone 8 makes it *parse* the notation, after
which every surface change is a two-stage bootstrap. Generated output was byte-identical
across all six grammars, which is what makes it a notation change and not a semantic one.

**Done: string cooking** (§6, B) — the cheapest of the four mechanisms and the only one
that was *wrong* rather than merely absent. It is also the first place the parameter
table is real rather than argued: `Cook { simple, hex4 }` is emitted as data, one reader
per runtime, so a second dialect in that family is a row.

**Not done: the same for `indents`.** One dialect exists, and designing its preset table
from a single instance is the mistake `PLAN.md` §8 documented for the backend trait,
*"you cannot design a good N-target interface from one target"*. The honest move is to add
the Tier-1 parameters when milestone 10 forces them and let the preset fall out once there
are two — but implement them **knowing they will be bundled behind a name**, rather than
exposing them individually and having to take them back.

**The triggers, in order:**

1. **The mode stack (§6, D)** — but *not* at milestone 8, as an earlier draft of this
   section guessed. `meta.peg`'s regex literal turned out to need a one-token guard, so
   the mode stack still waits for a consumer that nests: f-strings, heredocs, tags.
2. **Line continuation, at milestone 10.** A Tier-1 parameter with a real consumer, and
   §8 shows it is two rules rather than one.
3. **A second Python-like dialect.** That is when the `indents` preset table earns its
   existence — and it should cost no runtime code at all, exactly as a second string
   dialect now costs none. If it does, the parameterisation was wrong.
4. **A second *family*** (offside). That is the one that costs N implementations, and it
   is also when a conformance corpus stops being optional.

**What to hold onto regardless:**

- The tokeniser reports structure; the grammar decides what it obliges. Do not move rules
  like "a colon requires a suite" into the tokeniser, however tempting — that is what
  makes Python and YAML the same mechanism today (§2).
- A dialect is a *preset over parameters* until proven otherwise. Reach for a new
  hand-written implementation only when the algorithm's shape genuinely differs.
- Anything hand-written N times needs an external oracle, not a mutual comparison. The
  differential harness compares two implementations ported from one another; `meta::lexer`
  is what makes the current `indents` check real, json.org's table is what makes `json`
  real, and CPython's `tokenize` is what would make `python3` real.

**Out of scope, stated plainly:** parser-feedback layout (Haskell's `parse-error(t)`), and
indentation-as-content (YAML block scalars, Markdown). A grammar needing those needs a
different tool, and saying so is better than a mechanism that almost works.

---

## 8. What CPython actually does

Read from `var/cpython` (master), which splits the old `Parser/tokenizer.c` into
`Parser/lexer/` (token rules and state) and `Parser/tokenizer/` (source, reader, decoder).
The layout logic is `_PyLexer_get_normal_mode` in `lexer/lexer.c:170-295`, and the state
is `struct tok_state` in `lexer/state.h`.

### What it confirms

- **Indentation is processed only at bracket depth zero** — `if (!blankline && tok->level
  == 0)` (`lexer.c:229`). Same condition we use.
- **Blank and comment-only lines are ignored entirely** — `c == '#' || c == '\n' || c ==
  '\r'` sets `blankline` (`lexer.c:207`), with the comment *"shouldn't affect the
  indentation and are not passed to the parser as NEWLINE tokens"*.
- **A dedent must land exactly on an outer level**, else `E_DEDENT` (`lexer.c:262`).
- **`tabsize` is a field**, not a constant — so layout is parameterised there too.
- **The mode stack is real and is called that.** `tok_mode_stack[MAXFSTRINGLEVEL]` with
  `tok_mode_stack_index` (`state.h`), a `tokenizer_mode` struct pushed at `FSTRING_START`
  (`string.c:260-302`) and popped at `FSTRING_END` (`string.c:472`). `PLAN.md` §3's claim
  that f-strings *are* an instance of a lexer mode stack is not an analogy — it is
  CPython's own data structure, by name.

### What it corrects

**Tab consistency is not a parameter — it is the same algorithm run twice.** CPython
keeps two indent stacks: `indstack` computed with `TABSIZE` (8) and `altindstack` with
`ALTTABSIZE` (1). Every comparison checks both, and any disagreement raises `TabError`
(`lexer.c:236, 247, 266`). So "strict vs lenient" is the wrong shape for the knob; the
right one is *run the width computation at two tab widths and require them to agree*. If
we adopt this, it costs one extra accumulator rather than a mode.

**Line continuation is two rules, not one.**

1. Outside the indentation, `\` before a newline just resumes — the NEWLINE is never
   emitted (`lexer.c:526-533`, `goto again`).
2. *Inside* the leading whitespace it is also legal, and CPython comments the subtlety
   directly: *"Indentation cannot be split over multiple physical lines using backslashes.
   This means that if we found a backslash preceded by whitespace, the first one we find
   determines the level of indentation of whatever comes next"* — the `cont_line_col`
   variable (`lexer.c:191-199`). I would not have guessed that rule, which is the argument
   for reading the reference before writing the parameter.

**Blank-line policy is genuinely modal**, which settles it as a real parameter rather than
a hypothetical: in interactive mode (`tok->prompt != NULL`) a wholly blank line is *let
through* rather than ignored, because it ends a command group (`lexer.c:212-218`).

**There are hard caps**: `MAXINDENT` 100 → `E_TOODEEP`, `MAXLEVEL` 200 for brackets,
`MAXFSTRINGLEVEL` 150. We cap nothing. Not a correctness bug — our stacks just grow — but
Python parity means erroring where CPython errors.

**Open brackets carry their position.** `parenstack` is accompanied by
`parenlinenostack` and `parencolstack`, so an unclosed-bracket error can name where it was
*opened*. We keep only the character, so ours says `unclosed \`(\`` and points at end of
input. Cheap improvement, independent of everything else here.

### What it does *not* support

CPython interleaves layout with scanning in one function over one large state struct,
exactly as we do. The recent `lexer/` ÷ `tokenizer/` split is source-and-reader versus
lexer — not scan versus layout. So the pure-stream-transformer pipeline that §5's aside
sets aside has **no existence proof in the reference implementation** either, which is the
second reason not to reach for it: interleaving is demonstrably workable at the scale of
the most demanding target there is.
