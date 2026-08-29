"""Runtime support for generated Python parsers.

The hand-written half of the Python backend (`PLAN.md` §8), and the counterpart of
`src/runtime/mod.rs`. Same job, same shape: a token buffer with mark/reset, the memo
decorators, spans, and a table-driven tokeniser. Keeping it thin is what makes a target
cheap to add, so anything that starts growing here probably belongs in generated code.

Two things differ from the Rust runtime, and both are the language talking rather than
the design:

* **A missing value is `None`, and it must be tested with `is not None`.** Truthiness
  would be wrong: a rule built from `e*` returns `[]` on a legitimate match of zero
  items, and `if items:` would call that a failure. The blog series' walrus ladder gets
  away with `if (a := self.expr()):` only because its toy grammar has no such rule.
* **The rule decorators are decorators.** `@memo` and `@memo_left_rec` wrap the method
  where the Rust backend has to emit a wrapper function per rule, because Rust has no
  such syntax. This is the blog series' `@memoize` in its original form.

A generated parser is expected to expose `self.s` (a `ParserState`) and, if any rule is
memoised, `self._memo` (a dict).
"""

import functools

# A token's kind is the index of its declared type, or one of these. Negative so they
# cannot collide with a declared type's index.
LITERAL = -1
ENDMARKER = -2


class Span:
    """A byte range of the source.

    Byte offsets, not character indices, so that a span means the same thing here as in
    a parser generated for a target where strings are bytes.
    """

    __slots__ = ("start", "end")

    def __init__(self, start, end):
        self.start = start
        self.end = end

    def __eq__(self, other):
        return (self.start, self.end) == (other.start, other.end)

    def __repr__(self):
        return f"{self.start}..{self.end}"


class Token:
    __slots__ = ("kind", "text", "start", "end")

    def __init__(self, kind, text, start, end):
        self.kind = kind
        self.text = text
        self.start = start
        self.end = end

    @property
    def value(self):
        """What `t.value` yields in an action, as opposed to `t.text`.

        The same today, because no token type cooks its match.
        """
        return self.text

    def span(self):
        return Span(self.start, self.end)

    def __repr__(self):
        return f"Token({self.kind}, {self.text!r})"


class Node:
    """A generic parse tree node, for a grammar that declares no `ast { … }` block.

    Leaves are `Token`s directly — Python needs no wrapper to hold one in a list, where
    Rust's enum does.
    """

    __slots__ = ("name", "children")

    def __init__(self, name, children):
        self.name = name
        self.children = children

    def sexp(self):
        return sexp(self)

    def __repr__(self):
        return sexp(self)


def kind_name(kind):
    """A token kind as the Rust runtime names it, so the two agree when diffed."""
    if kind == ENDMARKER:
        return "EndMarker"
    if kind == LITERAL:
        return "Literal"
    return f"Type({kind})"


def sexp(x):
    """Render a generic tree compactly enough to assert on.

    Character for character what the Rust runtime's `Node::sexp` produces, so the same
    grammar over the same input can be diffed across the two backends.
    """
    if isinstance(x, Token):
        # ENDMARKER carries no text; name it so the tree stays readable.
        return f"<{kind_name(x.kind)}>" if x.text == "" else x.text
    if not x.children:
        return f"({x.name})"
    return f"({x.name} {' '.join(sexp(c) for c in x.children)})"


def node_repr(self):
    """A compact repr for a generated AST class, shared rather than emitted per class.

    The span is left out: it is on every node and says nothing about the shape.
    """
    fields = ", ".join(f"{s}={getattr(self, s)!r}" for s in self.__slots__ if s != "span")
    return f"{type(self).__name__}({fields})"


# ---- dumping a typed tree ---------------------------------------------------
#
# A grammar with an `ast { … }` block gets a generated `Ast.dump_*` per declared type;
# these are the leaves those routines bottom out in. They live here, not in generated
# code, for the reason everything else in this file does: escaping is agreed once per
# target rather than once per grammar. The counterparts in `src/runtime/mod.rs` produce
# character-for-character the same text, which is what the differential harness rests
# on — see `src/backend/dump.rs` for the format.


def dump_str(s):
    """A string, quoted and escaped."""
    out = ['"']
    for c in s:
        if c == "\\":
            out.append("\\\\")
        elif c == '"':
            out.append('\\"')
        elif c == "\n":
            out.append("\\n")
        elif c == "\r":
            out.append("\\r")
        elif c == "\t":
            out.append("\\t")
        elif ord(c) < 0x20 or ord(c) == 0x7F:
            out.append(f"\\x{ord(c):02x}")
        else:
            out.append(c)
    out.append('"')
    return "".join(out)


def dump_int(i):
    return str(i)


def dump_float(f):
    """Shortest text that round-trips, which is what Rust's `{:?}` gives too."""
    return repr(f)


def dump_bool(b):
    return "true" if b else "false"


def dump_token(t):
    """A token, as its matched text.

    The kind is not printed: two backends agree on the text they matched, and the
    numbering of declared types is the generator's business.
    """
    return dump_str(t.text)


class ParseError(Exception):
    """A hard failure: the parse cannot continue.

    Distinct from returning `None`, which means "this alternative did not match, back up
    and try the next". Raised by forced items (`&&e`).
    """

    def __init__(self, msg, pos):
        super().__init__(f"{msg} at byte {pos}")
        self.msg = msg
        self.pos = pos


class ParserState:
    """The token buffer and cursor, plus the primitive matchers generated code calls."""

    __slots__ = ("tokens", "pos", "level")

    def __init__(self, tokens):
        self.tokens = tokens
        self.pos = 0
        self.level = 0

    def mark(self):
        return self.pos

    def reset(self, pos):
        self.pos = pos

    def peek(self):
        # `tokenize` always appends an ENDMARKER, so this never runs off the end.
        return self.tokens[min(self.pos, len(self.tokens) - 1)]

    def span_from(self, mark):
        """The source range spanned by everything consumed since `mark`."""
        last = len(self.tokens) - 1
        start = self.tokens[min(mark, last)].start
        end = self.tokens[self.pos - 1].end if self.pos > mark else start
        return Span(start, end)

    def _advance(self):
        t = self.peek()
        if self.pos < len(self.tokens) - 1:
            self.pos += 1
        return t

    def expect_kind(self, kind):
        return self._advance() if self.peek().kind == kind else None

    def expect_end(self):
        return self._advance() if self.peek().kind == ENDMARKER else None

    def expect_literal(self, text):
        t = self.peek()
        return self._advance() if t.kind != ENDMARKER and t.text == text else None

    def expect_soft_keyword(self, kind, text):
        t = self.peek()
        return self._advance() if t.kind == kind and t.text == text else None

    def byte_pos(self):
        return self.peek().start

    def forced_error(self, expected):
        """The hard failure a forced item (`&&e`) raises."""
        t = self.peek()
        found = "end of input" if t.kind == ENDMARKER else f"`{t.text}`"
        return ParseError(f"expected {expected}, found {found}", self.byte_pos())

    def trace(self, marker, rule, detail=""):
        import sys

        print(f"{' ' * (self.level * 2)}{marker} {rule}[0] {detail}", file=sys.stderr)


# ---- rule decorators --------------------------------------------------------


def memo(func):
    """Blog-series `@memoize`, as an actual decorator.

    Python has these, so a decorated rule needs no wrapper of its own — where the Rust
    backend emits a wrapper function per rule, this backend emits one line. The cache is
    a single dict on the parser keyed by `(position, rule)`; per-rule maps buy nothing
    here, since the key is a tuple either way.
    """

    @functools.wraps(func)
    def wrapper(self):
        key = (self.s.mark(), func)
        hit = self._memo.get(key)
        if hit is not None:
            end, res = hit
            self.s.reset(end)
            return res
        res = func(self)
        self._memo[key] = (self.s.mark(), res)
        return res

    return wrapper


def memo_left_rec(func):
    """Blog-series `@memoize_left_rec`: plant a failure seed so the recursive call
    terminates, then re-run the body until it stops consuming more input."""

    @functools.wraps(func)
    def wrapper(self):
        mark = self.s.mark()
        key = (mark, func)
        hit = self._memo.get(key)
        if hit is not None:
            end, res = hit
            self.s.reset(end)
            return res

        self._memo[key] = (mark, None)
        last, last_end = None, mark
        while True:
            self.s.reset(mark)
            res = func(self)
            end = self.s.mark()
            if res is None or end <= last_end:
                break
            last, last_end = res, end
            self._memo[key] = (last_end, last)

        self.s.reset(last_end)
        return last

    return wrapper


def traced(func):
    """Trace bookkeeping around a rule. Only parsers generated with `--trace` use it.

    Stacked outside `@memo`, so it reports the call the memo would have served — which
    is the interesting part when reading a trace.
    """

    @functools.wraps(func)
    def wrapper(self):
        name = func.__name__.removeprefix("r_")
        self.s.trace(">", name)
        self.s.level += 1
        try:
            out = func(self)
        except ParseError:
            self.s.level -= 1
            self.s.trace("!", name, "error")
            raise
        self.s.level -= 1
        self.s.trace("+" if out is not None else "-", name, "matched" if out is not None else "failed")
        return out

    return wrapper


# ---- tokeniser --------------------------------------------------------------


class TokenTable:
    """Everything the generator knows about a grammar's tokens, emitted as data.

    Unlike the Rust table, `patterns` and `skip` hold compiled `re` objects: Python has
    a regex engine, so shipping it a DFA would be reimplementing `re` (`PLAN.md` §3).
    The pattern text is still generated rather than copied from the grammar, so a
    shorthand class means the same thing here as it does there.
    """

    __slots__ = ("names", "patterns", "skip", "literals")

    def __init__(self, names, patterns, skip, literals):
        self.names = names
        self.patterns = patterns
        self.skip = skip
        self.literals = literals


def tokenize(source, table):
    """Split `source` into tokens: skip what is discardable, then take the first literal
    or pattern that matches. Order is significant, exactly as in the Rust runtime."""
    out = []
    pos = 0  # index into `source`, which `re` and slicing use
    byte = 0  # byte offset, which spans use
    n = len(source)

    while pos < n:
        while True:
            advanced = False
            for pattern in table.skip:
                m = pattern.match(source, pos)
                if m is not None and m.end() > pos:
                    byte += len(source[pos:m.end()].encode())
                    pos = m.end()
                    advanced = True
                    break
            if not advanced or pos >= n:
                break
        if pos >= n:
            break

        for lit in table.literals:
            if source.startswith(lit, pos):
                width = len(lit.encode())
                out.append(Token(LITERAL, lit, byte, byte + width))
                pos += len(lit)
                byte += width
                break
        else:
            for kind, pattern in table.patterns:
                m = pattern.match(source, pos)
                if m is not None and m.end() > pos:
                    text = source[pos:m.end()]
                    width = len(text.encode())
                    out.append(Token(kind, text, byte, byte + width))
                    pos = m.end()
                    byte += width
                    break
            else:
                raise ParseError(f"unexpected character `{source[pos]}`", byte)

    out.append(Token(ENDMARKER, "", byte, byte))
    return out
