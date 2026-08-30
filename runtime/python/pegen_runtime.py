"""Runtime support for generated Python parsers — the hand-written half of the backend
(`PLAN.md` §8), and the counterpart of `src/runtime/mod.rs`.

Keeping it thin is what makes a target cheap to add, so anything that starts growing here
probably belongs in generated code.

A missing value must be tested with `is not None`, never truthiness: a rule built from
`e*` returns `[]` on a legitimate match of zero items, and `if items:` would call that a
failure. The blog series' walrus ladder survives only because its toy grammar has no such
rule.

A generated parser is expected to expose `self.s` (a `ParserState`) and, if any rule is
memoised, `self._memo` (a dict).
"""

import functools

# What generated code expects of this file. Every parser pegen emits checks it, so a
# runtime left behind by an upgrade says so at once instead of failing later at whatever
# it happens to be missing. `src/runtime/mod.rs` declares the same number.
RUNTIME_VERSION = 1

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
    __slots__ = ("kind", "text", "cooked", "start", "end")

    def __init__(self, kind, text, start, end, cooked=None):
        self.kind = kind
        self.text = text
        self.cooked = cooked
        self.start = start
        self.end = end

    @property
    def value(self):
        """What an action sees: the resolved text for a cooked type, else the match."""
        return self.text if self.cooked is None else self.cooked

    def span(self):
        return Span(self.start, self.end)

    def __repr__(self):
        return f"Token({self.kind}, {self.text!r})"


class Node:
    """A generic parse tree node, for a grammar that declares no `ast { … }` block.

    Leaves are `Token`s directly, needing none of the wrapper Rust's enum does.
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
    """A compact repr, shared rather than emitted per class.

    The span is left out: it is on every node and says nothing about the shape.
    """
    fields = ", ".join(f"{s}={getattr(self, s)!r}" for s in self.__slots__ if s != "span")
    return f"{type(self).__name__}({fields})"


# ---- dumping a typed tree ---------------------------------------------------
#
# The leaves the generated `Ast.dump_*` routines bottom out in. Here rather than in
# generated code so that escaping is agreed once per target rather than once per grammar;
# the counterparts in `src/runtime/mod.rs` must produce identical text. Format in
# `src/backend/dump.rs`.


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


def pretty(text, indent=4):
    """The canonical dump re-indented for reading.

    Breaks only inside non-empty lists: everything else on a line is what one node is
    made of, and splitting it buys nothing. A pass over finished text rather than a
    second rendering path, so no target can indent differently from another — the
    agreement is inherited from the form they already share.
    """
    out, stack, level, i, n = [], [], 0, 0, len(text)

    def newline(k):
        out.append("\n" + " " * (indent * k))

    while i < n:
        c = text[i]
        if c == '"':
            j = i + 1
            while j < n:
                if text[j] == "\\":
                    j += 2
                elif text[j] == '"':
                    j += 1
                    break
                else:
                    j += 1
            out.append(text[i:j])
            i = j
        elif c == "[" and text[i + 1 : i + 2] == "]":
            out.append("[]")
            i += 2
        elif c == "[":
            stack.append(True)
            level += 1
            out.append("[")
            newline(level)
            i += 1
        elif c == "]":
            if stack:
                stack.pop()
            level = max(level - 1, 0)
            newline(level)
            out.append("]")
            i += 1
        elif c in "()":
            if c == "(":
                stack.append(False)
            elif stack:
                stack.pop()
            out.append(c)
            i += 1
        elif c == " " and stack and stack[-1]:
            newline(level)
            i += 1
        else:
            out.append(c)
            i += 1
    return "".join(out)


class Location:
    """1-based line and column, and the line itself so an error can draw its own caret.

    Columns count characters rather than bytes — what a reader counts, and what CPython's
    `SyntaxError.offset` reports, so a tab is one column like anything else. `pos` is a
    byte offset, which is why the source is measured here as bytes and decoded after.
    """

    __slots__ = ("line", "col", "text")

    def __init__(self, source, pos):
        # Either form, since `ParserState` already holds the source as bytes and the
        # tokeniser still has the string it was handed.
        raw = source if isinstance(source, bytes) else source.encode()
        pos = min(pos, len(raw))
        start = raw.rfind(b"\n", 0, pos) + 1
        end = raw.find(b"\n", start)
        if end < 0:
            end = len(raw)
        self.line = raw.count(b"\n", 0, start) + 1
        self.col = len(raw[start:pos].decode("utf-8", "replace")) + 1
        self.text = raw[start:end].decode("utf-8", "replace").rstrip("\r")


class ParseError(Exception):
    """A hard failure: the parse cannot continue.

    Distinct from returning `None`, which means "this alternative did not match, back up
    and try the next". Raised by forced items (`&&e`).
    """

    def __init__(self, msg, pos):
        super().__init__(msg)
        self.msg = msg
        self.pos = pos
        # Filled in wherever the source is in hand. The escape decoders raise with an
        # offset and nothing else, so `tokenize` locates what comes back from them.
        self.at = None

    def locate(self, source):
        self.at = Location(source, self.pos)
        return self

    def __str__(self):
        if self.at is None:
            return f"{self.msg} at byte {self.pos}"
        return f"{self.msg} at {self.at.line}:{self.at.col}"

    def render(self):
        """With the offending line and a caret under it, the way the generator reports a
        bad grammar. One line when the error was never located."""
        if self.at is None:
            return str(self)
        # Expanded in the caret's padding too, so the two stay aligned whatever the
        # terminal would have done with a tab.
        pad = " " * len(str(self.at.line))
        text = self.at.text.replace("\t", "    ")
        prefix = self.at.text[: self.at.col - 1].replace("\t", "    ")
        caret = "".join(" " for _ in prefix)
        return f"{self}\n{pad} |\n{self.at.line} | {text}\n{pad} | {caret}^"


class ParserState:
    """The token buffer and cursor, plus the primitive matchers generated code calls."""

    __slots__ = ("source", "tokens", "pos", "level", "error_rules_enabled", "furthest_token")

    def __init__(self, source, tokens):
        # Held as bytes because spans are byte offsets, so that a span means the same
        # thing here as it does in a target whose strings are bytes.
        self.source = source.encode()
        self.tokens = tokens
        self.pos = 0
        self.level = 0
        # Whether `(error)` rules may run. Off for the first pass, so a rule that exists
        # only to diagnose bad input cannot reject good input.
        self.error_rules_enabled = False
        # The furthest the cursor reached, which is the best guess at where a parse went
        # wrong when no `(error)` rule has anything more specific to say.
        self.furthest_token = 0

    def furthest_pos(self):
        """Where the first pass ran out, for when nothing more specific is known."""
        return self.tokens[min(self.furthest_token, len(self.tokens) - 1)].start

    def raise_(self, msg, pos):
        """Fail the whole parse with a diagnosis, from an `(error)` rule's action."""
        raise ParseError(msg, pos).locate(self.source)

    def raw(self, span):
        """The source an alternative matched, from the span the parser computed for it."""
        return self.source[span.start:span.end].decode()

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
        if self.pos > self.furthest_token:
            self.furthest_token = self.pos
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
        return ParseError(f"expected {expected}, found {found}", self.byte_pos()).locate(
            self.source
        )

    def trace(self, marker, rule, detail=""):
        import sys

        print(f"{' ' * (self.level * 2)}{marker} {rule}[0] {detail}", file=sys.stderr)


# ---- rule decorators --------------------------------------------------------


def memo(func):
    """Blog-series `@memoize`.

    One dict keyed by `(position, rule)`: per-rule maps buy nothing here, the key being
    a tuple either way.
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

    __slots__ = (
        "names", "patterns", "skip", "literals", "layout", "brackets", "cook", "after"
    )

    def __init__(
        self, names, patterns, skip, literals, layout=None, brackets=(), cook=(), after=()
    ):
        self.names = names
        self.patterns = patterns
        self.skip = skip
        self.literals = literals
        self.layout = layout
        self.brackets = brackets
        self.cook = dict(cook)
        self.after = dict(after)


class Cook:
    """What a string dialect resolves, as parameters rather than code, so a second
    dialect in the family is a different table and not a second algorithm."""

    __slots__ = ("simple", "hex4")

    def __init__(self, simple, hex4):
        self.simple = simple
        self.hex4 = hex4


class Layout:
    """What `layout` emits, and the column arithmetic it runs on."""

    __slots__ = ("tab", "newline", "indent", "dedent")

    def __init__(self, tab, newline, indent, dedent):
        self.tab = tab
        self.newline = newline
        self.indent = indent
        self.dedent = dedent


def _skip(source, table, pos):
    """Run the discard patterns until none of them matches."""
    n = len(source)
    while True:
        advanced = False
        for pattern in table.skip:
            m = pattern.match(source, pos)
            if m is not None and m.end() > pos:
                pos = m.end()
                advanced = True
                break
        if not advanced or pos >= n:
            return pos


def _line_start(source, table, layout, indents, out, byte_of, pos):
    """Measure one line's indentation and emit whatever the change calls for.

    A blank or comment-only line produces nothing at all — no `NEWLINE`, no change to the
    stack — which is why the skip patterns run *after* the indentation is measured.

    Returns whether a line actually began. Running out of input while skipping blank
    lines means none did, and the caller must not treat the file as mid-line.
    """
    n = len(source)
    while True:
        width = 0
        while pos < n:
            c = source[pos]
            if c == " ":
                width += 1
            elif c == "\t":
                width = (width // layout.tab + 1) * layout.tab
            elif c != "\r":
                break
            pos += 1

        pos = _skip(source, table, pos)
        if pos >= n:
            return pos, False
        if source[pos] == "\n":
            # The line held nothing but space, or a comment: go round again rather than
            # letting its indentation count.
            pos += 1
            continue
        break

    at = byte_of(pos)
    current = indents[-1]
    if width > current:
        indents.append(width)
        out.append(Token(layout.indent, "", at, at))
    elif width < current:
        while indents[-1] > width:
            indents.pop()
            out.append(Token(layout.dedent, "", at, at))
        if indents[-1] != width:
            raise ParseError("unindent does not match any outer indentation level", at)
    return pos, True


def _first_match(table, source, pos, out, guarded):
    """The first pattern matching at `pos`, among either the guarded types or the
    unguarded ones. A guarded type is offered only directly after one of the texts it
    names, which is what keeps `/` from starting a regex where a division could stand."""
    for kind, pattern in table.patterns:
        texts = table.after.get(kind)
        if (texts is not None) != guarded:
            continue
        if texts is not None and not (out and out[-1].text in texts):
            continue
        m = pattern.match(source, pos)
        if m is not None and m.end() > pos:
            return kind, m.end()
    return None


def _cook(text, c, at):
    """Resolve a quoted match into the value an action sees. The delimiters are stripped
    unconditionally: the dialect supplies the pattern that matched them, so a cooked
    token always carries exactly one on each side.

    Positions are byte offsets, so an error lands where the Rust runtime puts it.
    """
    inner = text[1:-1]
    out = []
    i = 0
    n = len(inner)

    while i < n:
        ch = inner[i]
        if ch != "\\":
            out.append(ch)
            i += 1
            continue

        pos = at + 1 + len(inner[:i].encode())
        if i + 1 >= n:
            raise ParseError("string ends in a backslash", pos)
        esc = inner[i + 1]
        i += 2

        to = c.simple.get(esc)
        if to is not None:
            out.append(to)
            continue
        if c.hex4 and esc == "u":
            ch, i = _scalar(inner, i, pos)
            out.append(ch)
            continue
        raise ParseError(f"unknown escape `\\{esc}`", pos)

    return "".join(out)


def _scalar(inner, i, pos):
    """One `\\uXXXX`, joining a surrogate pair into the scalar it encodes. Rejecting a
    lone surrogate is what keeps the result a valid string in every target."""
    hi, i = _hex4(inner, i, pos)
    if 0xD800 <= hi < 0xDC00:
        if inner[i:i + 2] != "\\u":
            raise ParseError("unpaired surrogate escape", pos)
        lo, i = _hex4(inner, i + 2, pos)
        if not 0xDC00 <= lo < 0xE000:
            raise ParseError("unpaired surrogate escape", pos)
        return chr(0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)), i
    if 0xDC00 <= hi < 0xE000:
        raise ParseError("unpaired surrogate escape", pos)
    return chr(hi), i


def _hex4(inner, i, pos):
    digits = inner[i:i + 4]
    if len(digits) != 4 or any(d not in "0123456789abcdefABCDEF" for d in digits):
        raise ParseError("`\\u` needs four hexadecimal digits", pos)
    return int(digits, 16), i + 4


def _track_brackets(table, text, open_):
    """Follow the nesting depth, which is what suppresses layout inside a bracketed
    construct. A stray closer is left for the parser to complain about."""
    if len(text) != 1:
        return
    for o, close in table.brackets:
        if text == o:
            open_.append(o)
            return
        if text == close:
            if open_ and open_[-1] == o:
                open_.pop()
            return


def tokenize(source, table):
    """Split `source` into tokens: skip what is discardable, then take the first literal
    or pattern that matches. Order is significant, exactly as in the Rust runtime.

    With `layout` declared this also maintains an indent stack (Axis B) — an algorithm
    rather than a table, written by hand here and, identically, in `src/runtime/mod.rs`.
    """
    try:
        return _scan(source, table)
    except ParseError as e:
        raise e.locate(source) from None


def _scan(source, table):
    """The scan proper. Split out only so that one handler above covers every way it can
    fail, the escape decoders included — they see a token's text and an offset, never the
    source a line and column are counted in.
    """
    out = []
    pos = 0  # index into `source`, which `re` and slicing use
    n = len(source)
    indents = [0]
    open_ = []  # open delimiters, kept rather than counted so one can be named
    at_line_start = table.layout is not None

    # Spans are byte offsets, so that a span means the same thing in every target.
    prefix = 0
    seen = 0

    def byte_of(index):
        nonlocal prefix, seen
        if index < seen:
            prefix, seen = 0, 0
        prefix += len(source[seen:index].encode())
        seen = index
        return prefix

    while pos < n:
        if table.layout is not None and not open_ and at_line_start:
            pos, started = _line_start(
                source, table, table.layout, indents, out, byte_of, pos
            )
            at_line_start = not started
            continue

        pos = _skip(source, table, pos)
        if pos >= n:
            break

        # `layout` owns the newline; a `skip` pattern matching one is refused at codegen,
        # so reaching here means the line really has ended.
        if table.layout is not None and source[pos] == "\n":
            if not open_:
                at = byte_of(pos)
                out.append(Token(table.layout.newline, "", at, at + 1))
                at_line_start = True
            pos += 1
            continue

        # A guarded type is tried ahead of the literals, because its guard exists to say
        # that here this character is not the operator it usually spells.
        hit = _first_match(table, source, pos, out, True)

        if hit is None:
            for lit in table.literals:
                if source.startswith(lit, pos):
                    at = byte_of(pos)
                    out.append(Token(LITERAL, lit, at, at + len(lit.encode())))
                    pos += len(lit)
                    _track_brackets(table, lit, open_)
                    break
            else:
                hit = _first_match(table, source, pos, out, False)
                if hit is None:
                    raise ParseError(
                        f"unexpected character `{source[pos]}`", byte_of(pos)
                    )
            if hit is None:
                continue

        kind, stop = hit
        text = source[pos:stop]
        at = byte_of(pos)
        c = table.cook.get(kind)
        cooked = None if c is None else _cook(text, c, at)
        out.append(Token(kind, text, at, at + len(text.encode()), cooked))
        pos = stop
        _track_brackets(table, text, open_)

    end = byte_of(n)
    if open_:
        raise ParseError(f"unclosed `{open_[0]}`", end)

    # Close the final logical line, then unwind the indent stack.
    if table.layout is not None:
        if not at_line_start:
            out.append(Token(table.layout.newline, "", end, end))
        while len(indents) > 1:
            indents.pop()
            out.append(Token(table.layout.dedent, "", end, end))

    out.append(Token(ENDMARKER, "", end, end))
    return out
