# Generated parsers — committed on purpose

These files are produced by `pegen <grammar> -t rust`. They are checked in rather than
gitignored, for two reasons.

**The tests would not compile without them.** `tests/codegen.rs` uses `include!` so that
rustc compiles the generated code and the tests actually *run* it — a golden-file
comparison alone would prove only that the generator is self-consistent, not that its
output works. `include!` needs the file to exist at compile time, so a fresh clone with
these gitignored fails with `couldn't read tests/generated/json_parser.rs`.

**For a code generator, generated output is the reviewable artifact.** The diff on these
files is what shows the effect of an emitter change. CPython commits its 39,628-line
`Parser/parser.c` for the same reason.

They cannot go stale: `regenerating_is_byte_identical` in `tests/codegen.rs` regenerates
from the grammar and asserts the result matches byte for byte.

`calc` is checked in twice, with and without `--trace`, so both emitter paths are
compiled and run. One grammar is enough, and calc is the one whose traced output also
covers tracing composed over `memo_left_rec`.

`actions_parser.rs` comes from `tests/fixtures/actions.peg` rather than from `grammar/`.
It is not a language anyone would use; it exists because no real grammar here writes
`++`, `::`, `??`, `flatten` or a projection, and those emitter paths need to be compiled
and run by something. `tests/differential.rs` also diffs it against the Python backend,
so those paths are checked for agreement and not only for compiling.

`expr.peg` declares no `ast { … }` block, so its parser is the one that still builds a
generic `Node` tree — which keeps that path compiled too. It is also the one with no
`dump_pretty`: there is no declared list to break, so the method would have nothing to do.

To refresh after changing the emitter or a grammar:

```sh
cargo run -- grammar/json.peg -t rust -o tests/generated/json_parser.rs
cargo run -- grammar/expr.peg -t rust -o tests/generated/expr_parser.rs
cargo run -- grammar/calc.peg -t rust -o tests/generated/calc_parser.rs
cargo run -- grammar/blocks.peg -t rust -o tests/generated/blocks_parser.rs
cargo run -- grammar/meta.peg -t rust -o tests/generated/meta_parser.rs
cargo run -- tests/fixtures/actions.peg -t rust -o tests/generated/actions_parser.rs
cargo run -- tests/fixtures/errors.peg -t rust -o tests/generated/errors_parser.rs
cargo run -- grammar/calc.peg --trace -t rust -o tests/generated/calc_traced_parser.rs
```

`src/meta/generated.rs` is the same parser again, generated with `crate::runtime` and
compiled into the library — it is what `pegen::meta::parse` runs. Regenerate it with

```sh
cargo run -- grammar/meta.peg -t rust --runtime crate::runtime -o src/meta/generated.rs
```

`meta_parser.rs` is the milestone 8 one: a parser for grammar files, generated from the
grammar of grammar files. The bootstrap in `src/meta` stays, as the independent oracle
`the_generated_meta_parser_matches_the_bootstrap` checks against — a generated parser that
agreed only with itself would prove nothing. That test parses every grammar here with both
and compares the trees, `meta.peg` included, which is the parser reading its own source.

`blocks_parser.rs` is the only one whose tokeniser is stateful: `blocks.peg` declares
`indents` and `brackets`, so it is what compiles and runs the indent-stack path.
`json_parser.rs` is the only one that cooks, since `json.peg` declares `strings = json`.
`errors_parser.rs` is the only one with `(error)` rules, so it is what compiles and runs
the two-pass driver.

`.gitattributes` marks them `linguist-generated -diff`, so they collapse in review and do
not skew language statistics.

## If they should leave the repo later

The alternative is to generate into `OUT_DIR` from a `build.rs`. That does not work while
the generator and its tests live in one package — a `build.rs` cannot use the crate it is
building — so it would mean splitting into `pegen-core` (the library) and a separate test
package whose `build.rs` depends on it. Worth doing if the generated files become a
review burden; not worth it yet.
