//! Check every action against the declared AST — the payoff of declaring it rather than
//! inferring it.
//!
//! Runs on the surface tree, before desugaring, so that every binding still refers to
//! something the author wrote and no synthetic rule needs a type invented for it.

use std::collections::{HashMap, HashSet};

use crate::ast::{Schema, Ty};
use crate::diag::{Diagnostic, Result, Span};
use crate::meta::cst::*;

/// Functions the DSL provides itself. Anything else in call position is an error until
/// externs land.
const BUILTINS: &[&str] = &["flatten", "raw", "None", "error"];

pub fn check(grammar: &Grammar, schema: &Schema) -> Result<()> {
    let rules: HashSet<&str> = grammar.rules().iter().map(|r| r.name.as_str()).collect();

    let mut rule_ty: HashMap<&str, Ty> = HashMap::new();
    for rule in grammar.rules() {
        let ty = match &rule.ty {
            Some(a) => schema.resolve_annotation(&a.text, a.span)?,
            None => Ty::Unknown,
        };
        rule_ty.insert(rule.name.as_str(), ty);
    }

    let c = Checker { exprs: Exprs { schema }, rules, rule_ty };
    for rule in grammar.rules() {
        let want = &c.rule_ty[rule.name.as_str()];
        for alt in &rule.alts {
            let got = c.alt_ty(alt, want)?;
            if !got.assignable_to(want) {
                return Err(Diagnostic::new(
                    alt.span,
                    format!("this alternative produces `{got}`, but rule `{}` is declared `{want}`", rule.name),
                ));
            }
        }
    }
    Ok(())
}

struct Checker<'a> {
    exprs: Exprs<'a>,
    rules: HashSet<&'a str>,
    rule_ty: HashMap<&'a str, Ty>,
}

/// Typing for action expressions alone. One implementation, shared by the checker and by
/// codegen, so the two cannot disagree about what an expression produces.
pub struct Exprs<'a> {
    pub schema: &'a Schema,
}

/// The type of one action expression under `env`.
pub fn expr_ty(schema: &Schema, e: &Expr, env: &HashMap<&str, Ty>) -> Result<Ty> {
    Exprs { schema }.ty(e, env)
}

impl<'a> Checker<'a> {
    // ---- grammar shapes -------------------------------------------------------

    /// The type an alternative produces. `want` is what the enclosing rule expects, and
    /// is used only to decide whether a missing action is worth complaining about.
    fn alt_ty(&self, alt: &Alt, want: &Ty) -> Result<Ty> {
        let mut env: HashMap<&str, Ty> = HashMap::new();
        for item in &alt.items {
            if let Some(name) = &item.name {
                env.insert(name.as_str(), self.item_ty(&item.item)?);
            }
        }

        if let Some(action) = &alt.action {
            // `expr` is set whenever the grammar declares an AST, which is the only way
            // to reach this function.
            let expr = action.expr.as_ref().expect("actions are parsed when an AST is declared");
            return self.exprs.ty(expr, &env);
        }

        // Bindings win where there are any, otherwise rule references: tokens and
        // literals are not values anyone wants to pass through.
        let candidates = self.passthrough_candidates(alt);
        match candidates.as_slice() {
            [one] => self.item_ty(&one.item),
            _ if matches!(want, Ty::Unknown) => Ok(Ty::Unknown),
            [] => Err(Diagnostic::new(
                alt.span,
                "this alternative has no action and nothing to pass through",
            )),
            many => Err(Diagnostic::new(
                alt.span,
                format!("this alternative has no action, and {} items could be passed through", many.len()),
            )
            .note("give it an action, or bind the one item that is the result")),
        }
    }

    fn passthrough_candidates<'b>(&self, alt: &'b Alt) -> Vec<&'b NamedItem> {
        let named: Vec<&NamedItem> = alt.items.iter().filter(|i| i.name.is_some()).collect();
        if !named.is_empty() {
            return named;
        }
        alt.items.iter().filter(|i| self.is_rule_ref(&i.item)).collect()
    }

    fn is_rule_ref(&self, item: &Item) -> bool {
        match item {
            Item::Plain(a) => match &a.kind {
                AtomKind::Name(n) => self.rules.contains(n.as_str()),
                _ => false,
            },
            _ => false,
        }
    }

    fn item_ty(&self, item: &Item) -> Result<Ty> {
        Ok(match item {
            Item::Plain(a) => self.atom_ty(a)?,
            Item::Forced(a) => self.atom_ty(a)?,
            Item::Optional(a) => self.atom_ty(a)?.opt(),
            Item::OptGroup(alts) => self.alts_ty(alts)?.opt(),
            Item::Repeat0(a) | Item::Repeat1(a) => self.atom_ty(a)?.list(),
            Item::Gather { node, .. } => self.atom_ty(node)?.list(),
            Item::Lookahead { .. } | Item::Cut => Ty::Unit,
        })
    }

    fn atom_ty(&self, atom: &Atom) -> Result<Ty> {
        Ok(match &atom.kind {
            AtomKind::Group(alts) => self.alts_ty(alts)?,
            AtomKind::Literal { .. } => Ty::Token,
            AtomKind::Name(n) => match self.rule_ty.get(n.as_str()) {
                Some(t) => t.clone(),
                // Not a rule, so a token type. Undefined names are desugaring's problem.
                None => Ty::Token,
            },
        })
    }

    /// The common type of a group's alternatives, or `Unknown` when they disagree —
    /// a group is not declared anywhere, so there is nothing to hold it to.
    fn alts_ty(&self, alts: &[Alt]) -> Result<Ty> {
        let mut common: Option<Ty> = None;
        for alt in alts {
            let ty = self.alt_ty(alt, &Ty::Unknown)?;
            common = match common {
                None => Some(ty),
                Some(prev) if prev == ty => Some(prev),
                Some(_) => return Ok(Ty::Unknown),
            };
        }
        Ok(common.unwrap_or(Ty::Unknown))
    }

}

// ---- expressions ------------------------------------------------------------

impl<'a> Exprs<'a> {
    pub fn ty(&self, e: &Expr, env: &HashMap<&str, Ty>) -> Result<Ty> {
        match &e.kind {
            ExprKind::Var(n) => self.var_ty(n, e.span, env),
            ExprKind::Apply { name, args } => self.apply_ty(name, args, e.span, env),
            ExprKind::Attr { base, name } => {
                let base_ty = self.ty(base, env)?;
                self.field_ty(&base_ty, name, e.span)
            }
            ExprKind::Project { base, field } => {
                let base_ty = self.ty(base, env)?;
                match base_ty {
                    Ty::Unknown => Ok(Ty::Unknown),
                    Ty::List(inner) => Ok(self.field_ty(&inner, field, e.span)?.list()),
                    other => Err(Diagnostic::new(
                        e.span,
                        format!("`.[{field}]` needs a list, but this is `{other}`"),
                    )),
                }
            }
            ExprKind::List(items) => {
                let mut common = Ty::Unknown;
                for item in items {
                    let ty = self.ty(item, env)?;
                    if matches!(common, Ty::Unknown) {
                        common = ty;
                    } else if !ty.assignable_to(&common) {
                        return Err(Diagnostic::new(
                            item.span,
                            format!("list elements are `{common}`, but this one is `{ty}`"),
                        ));
                    }
                }
                Ok(common.list())
            }
            ExprKind::Concat(l, r) => {
                let (lt, rt) = (self.ty(l, env)?, self.ty(r, env)?);
                // Strings join too, which is what lets a diagnosis quote the input.
                if matches!(lt, Ty::Scalar("string")) || matches!(rt, Ty::Scalar("string")) {
                    return unify(&lt, &rt, e.span, "++");
                }
                for (side, ty) in [(l, &lt), (r, &rt)] {
                    if !matches!(ty, Ty::List(_) | Ty::Unknown) {
                        return Err(Diagnostic::new(
                            side.span,
                            format!("`++` joins two lists, but this is `{ty}`"),
                        ));
                    }
                }
                unify(&lt, &rt, e.span, "++")
            }
            ExprKind::Cons(head, tail) => {
                let (ht, tt) = (self.ty(head, env)?, self.ty(tail, env)?);
                match &tt {
                    Ty::Unknown => Ok(ht.list()),
                    Ty::List(inner) if ht.assignable_to(inner) => Ok(tt.clone()),
                    Ty::List(inner) => Err(Diagnostic::new(
                        head.span,
                        format!("`::` needs `{inner}` on the left to build a `{inner}*`, but this is `{ht}`"),
                    )),
                    other => Err(Diagnostic::new(
                        tail.span,
                        format!("`::` needs a list on the right, but this is `{other}`"),
                    )),
                }
            }
            ExprKind::Default(l, r) => {
                let lt = self.ty(l, env)?;
                let rt = self.ty(r, env)?;
                let inner = match &lt {
                    Ty::Opt(inner) => (**inner).clone(),
                    Ty::Unknown => return Ok(rt),
                    other => {
                        return Err(Diagnostic::new(
                            l.span,
                            format!("`??` needs an optional on the left, but this is `{other}`"),
                        )
                        .note("only an optional item can be absent"));
                    }
                };
                if !rt.assignable_to(&inner) {
                    return Err(Diagnostic::new(
                        r.span,
                        format!("the default is `{rt}`, but `{inner}` is expected"),
                    ));
                }
                Ok(inner)
            }
            ExprKind::Str(_) => Ok(Ty::Scalar("string")),
            ExprKind::Number(n) => {
                Ok(Ty::Scalar(if n.contains('.') { "float" } else { "int" }))
            }
            ExprKind::Bool(_) => Ok(Ty::Scalar("bool")),
        }
    }

    /// A bare name is a binding, or a variant that takes no fields.
    fn var_ty(&self, name: &str, span: Span, env: &HashMap<&str, Ty>) -> Result<Ty> {
        if let Some(t) = env.get(name) {
            return Ok(t.clone());
        }
        match self.schema.variant(name) {
            Some((decl, v)) if v.fields.is_empty() => Ok(Ty::Node(decl.name.clone())),
            Some((_, v)) => Err(Diagnostic::new(
                span,
                format!("`{name}` needs its fields: {}", field_list(&v.fields)),
            )),
            None => {
                let mut d = Diagnostic::new(span, format!("unknown name `{name}`"));
                if !env.is_empty() {
                    let mut names: Vec<&str> = env.keys().copied().collect();
                    names.sort_unstable();
                    d = d.note(format!("bound in this alternative: {}", names.join(", ")));
                }
                Err(d)
            }
        }
    }

    fn apply_ty(
        &self,
        name: &str,
        args: &[Arg],
        span: Span,
        env: &HashMap<&str, Ty>,
    ) -> Result<Ty> {
        if let Some((decl, variant)) = self.schema.variant(name) {
            let mut seen: HashSet<&str> = HashSet::new();
            for arg in args {
                let field_name = match &arg.name {
                    Some(n) => n.as_str(),
                    None => {
                        return Err(Diagnostic::new(
                            arg.span,
                            format!("`{name}` takes named fields, e.g. `{name}({}: …)`",
                                variant.fields.first().map(|f| f.name.as_str()).unwrap_or("field")),
                        ));
                    }
                };
                let field = match variant.field(field_name) {
                    Some(f) => f,
                    None => {
                        let mut d = Diagnostic::new(
                            arg.span,
                            format!("`{name}` has no field `{field_name}`"),
                        );
                        let names = variant.fields.iter().map(|f| f.name.as_str());
                        d = match nearest(field_name, names) {
                            Some(s) => d.note(format!("did you mean `{s}`?")),
                            None => d.note(format!("it has {}", field_list(&variant.fields))),
                        };
                        return Err(d);
                    }
                };
                if !seen.insert(field_name) {
                    return Err(Diagnostic::new(
                        arg.span,
                        format!("field `{field_name}` is given twice"),
                    ));
                }
                let got = self.ty(&arg.value, env)?;
                if !got.assignable_to(&field.ty) {
                    return Err(Diagnostic::new(
                        arg.value.span,
                        format!("`{name}.{field_name}` is `{}`, but this is `{got}`", field.ty),
                    ));
                }
            }

            let missing: Vec<&str> = variant
                .fields
                .iter()
                .filter(|f| !seen.contains(f.name.as_str()))
                .map(|f| f.name.as_str())
                .collect();
            if !missing.is_empty() {
                return Err(Diagnostic::new(
                    span,
                    format!("`{name}` is missing {}", missing.join(", ")),
                ));
            }
            return Ok(Ty::Node(decl.name.clone()));
        }

        // Reports a diagnosis and abandons the parse, so it stands in for any type —
        // an `(error)` rule is declared to produce whatever it is diagnosing.
        if name == "error" {
            let arg = match args {
                [a] if a.name.is_none() => a,
                _ => return Err(Diagnostic::new(span, "`error` takes one message")),
            };
            return match self.ty(&arg.value, env)? {
                Ty::Scalar("string") | Ty::Unknown => Ok(Ty::Unknown),
                other => Err(Diagnostic::new(
                    arg.value.span,
                    format!("`error` needs a string message, but this is `{other}`"),
                )),
            };
        }

        // An optional field that is deliberately absent. `Opt(Unknown)` rather than a
        // fresh type variable, since assignability already treats `Unknown` as agreeing
        // in both directions.
        if name == "None" {
            if !args.is_empty() {
                return Err(Diagnostic::new(span, "`None` takes no arguments"));
            }
            return Ok(Ty::Opt(Box::new(Ty::Unknown)));
        }

        // The source an alternative matched, which no reconstruction from tokens can
        // recover: an action body carried through to a target language must keep the
        // spacing the author wrote, or `->` comes back as two tokens.
        if name == "raw" {
            if !args.is_empty() {
                return Err(Diagnostic::new(
                    span,
                    "`raw` takes no arguments; it is the source this alternative matched",
                ));
            }
            return Ok(Ty::Scalar("string"));
        }

        if name == "flatten" {
            let arg = match args {
                [a] if a.name.is_none() => a,
                _ => return Err(Diagnostic::new(span, "`flatten` takes one list of lists")),
            };
            return match self.ty(&arg.value, env)? {
                Ty::Unknown => Ok(Ty::Unknown),
                Ty::List(inner) => match *inner {
                    Ty::List(_) | Ty::Unknown => Ok(*inner),
                    other => Err(Diagnostic::new(
                        arg.value.span,
                        format!("`flatten` needs a list of lists, but this is `{other}*`"),
                    )),
                },
                other => Err(Diagnostic::new(
                    arg.value.span,
                    format!("`flatten` needs a list of lists, but this is `{other}`"),
                )),
            };
        }

        let known = self.schema.decls.iter().flat_map(|d| d.variants.iter().map(|v| v.name.as_str()));
        let mut d = Diagnostic::new(span, format!("unknown constructor or function `{name}`"));
        d = match nearest(name, known) {
            Some(s) => d.note(format!("did you mean `{s}`?")),
            None => d.note(format!("built-in functions are {}", BUILTINS.join(", "))),
        };
        Err(d)
    }

    fn field_ty(&self, base: &Ty, name: &str, span: Span) -> Result<Ty> {
        match base {
            Ty::Unknown => Ok(Ty::Unknown),
            // Every token carries its source text; `value` is the same text with
            // whatever the tokeniser strips already stripped.
            Ty::Token => match name {
                "text" | "value" => Ok(Ty::Scalar("string")),
                _ => Err(Diagnostic::new(
                    span,
                    format!("a token has no `{name}`; it has text, value"),
                )),
            },
            Ty::Node(t) => {
                let decl = self.schema.decl(t).expect("node types come from the schema");
                let product = decl.as_product().ok_or_else(|| {
                    Diagnostic::new(
                        span,
                        format!("`{t}` has several variants, so `.{name}` is not always there"),
                    )
                })?;
                match product.field(name) {
                    Some(f) => Ok(f.ty.clone()),
                    None => {
                        let d = Diagnostic::new(span, format!("`{t}` has no field `{name}`"));
                        let names = product.fields.iter().map(|f| f.name.as_str());
                        Err(match nearest(name, names) {
                            Some(s) => d.note(format!("did you mean `{s}`?")),
                            None => d.note(format!("it has {}", field_list(&product.fields))),
                        })
                    }
                }
            }
            other => Err(Diagnostic::new(
                span,
                format!("`.{name}` needs a node or a token, but this is `{other}`"),
            )),
        }
    }
}

fn unify(a: &Ty, b: &Ty, span: Span, op: &str) -> Result<Ty> {
    if a.assignable_to(b) {
        return Ok(if matches!(a, Ty::Unknown) { b.clone() } else { a.clone() });
    }
    if b.assignable_to(a) {
        return Ok(a.clone());
    }
    Err(Diagnostic::new(span, format!("`{op}` needs both sides to agree, but they are `{a}` and `{b}`")))
}

/// A misspelt node name is the failure mode declaring the AST exists to catch, so it is
/// worth a few lines to name the intended one.
fn nearest<'a>(name: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let limit = match name.len() {
        0..=3 => 1,
        4..=7 => 2,
        _ => 3,
    };
    candidates
        .map(|c| (distance(name, c), c))
        .filter(|(d, _)| *d <= limit)
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| c)
}

/// Edit distance counting a transposition as one edit, since `Nmu` for `Num` is one
/// typo and plain Levenshtein would score it two.
fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];

    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }

    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best =
                (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
        }
    }
    d[a.len()][b.len()]
}

fn field_list(fields: &[crate::ast::Field]) -> String {
    if fields.is_empty() {
        return "no fields".to_string();
    }
    fields.iter().map(|f| format!("{} {}", f.ty, f.name)).collect::<Vec<_>>().join(", ")
}
