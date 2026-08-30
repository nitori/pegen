//! The bootstrap CST in the canonical dump format, so it can be compared with the tree a
//! generated parser builds (`MILESTONES.md`, milestone 8).
//!
//! The format is not invented here: it is [`pegen::backend::dump`]'s, which every backend
//! renders and no backend chooses. Written by hand because this tree is written by hand —
//! that is the whole point of keeping the bootstrap as an oracle, and a derive would make
//! the two agree by construction rather than by check.

use pegen::meta::cst::*;
use pegen::runtime::dump_str;

/// A node's rendering: `(Name field=value …)`.
fn node(name: &str, fields: &[(&str, String)]) -> String {
    let mut s = String::from("(");
    s.push_str(name);
    for (f, v) in fields {
        s.push(' ');
        s.push_str(f);
        s.push('=');
        s.push_str(v);
    }
    s.push(')');
    s
}

fn list<T>(items: &[T], f: impl Fn(&T) -> String) -> String {
    format!("[{}]", items.iter().map(f).collect::<Vec<_>>().join(" "))
}

fn opt<T>(value: Option<&T>, f: impl Fn(&T) -> String) -> String {
    match value {
        Some(v) => f(v),
        None => pegen::backend::dump::NONE.to_string(),
    }
}

/// The whole tree, in the canonical format.
pub fn dump(g: &Grammar) -> String {
    {
        node(
            "Grammar",
            &[
                ("metas", list(&g.metas, dump_meta)),
                ("sections", list(&g.sections, dump_section)),
            ],
        )
    }
}

fn dump_meta(m: &Meta) -> String {
    node(
        "Meta",
        &[
            ("name", dump_str(&m.name)),
            ("value", opt(m.value.as_ref(), dump_meta_value)),
        ],
    )
}

fn dump_meta_value(v: &MetaValue) -> String {
    match v {
        MetaValue::MetaName(t) => node("MetaName", &[("text", dump_str(t))]),
        MetaValue::MetaStr(t) => node("MetaStr", &[("text", dump_str(t))]),
    }
}

fn dump_section(s: &Section) -> String {
    match s {
        Section::Lexer(entries) => {
            node("Lexer", &[("entries", list(entries, dump_lexer_entry))])
        }
        Section::Ast(decls) => node("Ast", &[("decls", list(decls, dump_ast_decl))]),
        Section::Rules(r) => node("Rules", &[("rule", dump_rule(r))]),
    }
}

fn dump_lexer_entry(e: &LexerEntry) -> String {
    match e {
        LexerEntry::Indents { dialect, .. } => {
            node("Indents", &[("dialect", dump_str(dialect))])
        }
        LexerEntry::Strings { dialect, .. } => {
            node("Strings", &[("dialect", dump_str(dialect))])
        }
        LexerEntry::Brackets { text, .. } => node("Brackets", &[("text", dump_str(text))]),
        LexerEntry::Tokens(defs) => node("Tokens", &[("defs", list(defs, dump_token_def))]),
    }
}

fn dump_token_def(d: &TokenDef) -> String {
    node(
        "TokenDef",
        &[
            ("name", dump_str(&d.name)),
            ("patterns", list(&d.patterns, dump_pattern)),
            ("after", list(&d.after, |a| dump_str(a))),
        ],
    )
}

fn dump_pattern(p: &Pattern) -> String {
    node("Pattern", &[("text", dump_str(&p.text))])
}

fn dump_ast_decl(d: &AstDecl) -> String {
    node(
        "AstDecl",
        &[
            ("name", dump_str(&d.name)),
            ("variants", list(&d.variants, dump_variant)),
        ],
    )
}

fn dump_variant(v: &Variant) -> String {
    // The bootstrap gives a product's variant the type's own name; the grammar leaves it
    // absent and lets the same rule fill it in, so the tree it built holds `none`.
    node(
        "Variant",
        &[
            ("name", opt(v.name.as_ref(), |n| dump_str(n))),
            ("fields", list(&v.fields, dump_field)),
        ],
    )
}

fn dump_field(f: &Field) -> String {
    node(
        "Field",
        &[("ty", dump_type_expr(&f.ty)), ("name", dump_str(&f.name))],
    )
}

fn dump_type_expr(t: &TypeExpr) -> String {
    node(
        "TypeExpr",
        &[("name", dump_str(&t.name)), ("card", dump_card(t.card))],
    )
}

/// An enumeration variant is bare: the parentheses mean "there is something inside".
fn dump_card(c: Card) -> String {
    match c {
        Card::One => "One",
        Card::Many => "Many",
        Card::Opt => "Opt",
    }
    .to_string()
}

fn dump_rule(r: &Rule) -> String {
    node(
        "Rule",
        &[
            ("name", dump_str(&r.name)),
            ("ty", opt(r.ty.as_ref(), |a| dump_str(&a.text))),
            ("flags", list(&r.flags, |f| dump_str(f))),
            ("alts", list(&r.alts, dump_alt)),
        ],
    )
}

fn dump_alt(a: &Alt) -> String {
    node(
        "Alt",
        &[
            ("items", list(&a.items, dump_named_item)),
            ("action", opt(a.action.as_ref(), |x| {
                node("Action", &[("text", dump_str(&x.text))])
            })),
        ],
    )
}

fn dump_named_item(i: &NamedItem) -> String {
    node(
        "NamedItem",
        &[
            ("name", opt(i.name.as_ref(), |n| dump_str(n))),
            ("ty", opt(i.ty.as_ref(), |a| dump_str(&a.text))),
            ("item", dump_item(&i.item)),
        ],
    )
}

fn dump_item(i: &Item) -> String {
    match i {
        Item::Optional(a) => node("Optional", &[("atom", dump_atom(a))]),
        Item::OptGroup(alts) => node("OptGroup", &[("alts", list(alts, dump_alt))]),
        Item::Repeat0(a) => node("Repeat0", &[("atom", dump_atom(a))]),
        Item::Repeat1(a) => node("Repeat1", &[("atom", dump_atom(a))]),
        Item::Gather { sep, node: n } => {
            node("Gather", &[("sep", dump_atom(sep)), ("node", dump_atom(n))])
        }
        Item::Forced(a) => node("Forced", &[("atom", dump_atom(a))]),
        Item::Lookahead { positive, atom } => node(
            "Lookahead",
            &[("positive", positive.to_string()), ("atom", dump_atom(atom))],
        ),
        Item::Cut => node("Cut", &[]),
        Item::Plain(a) => node("Plain", &[("atom", dump_atom(a))]),
    }
}

fn dump_atom(a: &Atom) -> String {
    match &a.kind {
        AtomKind::Group(alts) => node("Group", &[("alts", list(alts, dump_alt))]),
        AtomKind::Name(id) => node("Name", &[("id", dump_str(id))]),
        AtomKind::Literal { text } => node("Literal", &[("text", dump_str(text))]),
    }
}
