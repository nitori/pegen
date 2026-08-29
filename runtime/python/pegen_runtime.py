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
* **A memo cache is passed as the dict itself.** Rust needs a function to reach the
  field, because each rule's cache has that rule's own type; Python just hands over the
  object.
"""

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


def memo(p, cache, raw):
    """Blog-series `@memoize`, as a function taking the undecorated body."""
    mark = p.s.mark()
    hit = cache.get(mark)
    if hit is not None:
        end, res = hit
        p.s.reset(end)
        return res
    res = raw()
    cache[mark] = (p.s.mark(), res)
    return res


def memo_left_rec(p, cache, raw):
    """Blog-series `@memoize_left_rec`: plant a failure seed so the recursive call
    terminates, then re-run the body until it stops consuming more input."""
    mark = p.s.mark()
    hit = cache.get(mark)
    if hit is not None:
        end, res = hit
        p.s.reset(end)
        return res

    cache[mark] = (mark, None)
    last, last_end = None, mark
    while True:
        p.s.reset(mark)
        res = raw()
        end = p.s.mark()
        if res is None or end <= last_end:
            break
        last, last_end = res, end
        cache[mark] = (last_end, last)

    p.s.reset(last_end)
    return last


def traced(name, p, raw):
    """Trace bookkeeping around a rule. Only parsers generated with `--trace` call this."""
    p.s.trace(">", name)
    p.s.level += 1
    try:
        out = raw()
    except ParseError:
        p.s.level -= 1
        p.s.trace("!", name, "error")
        raise
    p.s.level -= 1
    p.s.trace("+" if out is not None else "-", name, "matched" if out is not None else "failed")
    return out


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
