//! Analyses over the flat IR.
//!
//! Currently just left-recursion detection. The seed-and-grow algorithm from part 5 of
//! the blog series lands in milestone 5; until then the point of detecting it is to
//! *refuse* — a generated parser that recurses into itself at the same input position
//! overflows the stack, and `PLAN.md` §6.3 is explicit that a clear generator error beats
//! a runtime crash.

use crate::ir::{Ir, ItemKind, RuleId, RuleKind};

/// Set `Rule::left_recursive` on every rule that can reach itself in leading position.
///
/// Detects **indirect and mutual** left recursion, not just the direct `expr: expr '+' …`
/// case: `a: b …` / `b: a …` is caught too. Milestone 5 may only *implement* the direct
/// case, but detection has to be complete or the rejection is unsound.
pub fn mark_left_recursion(ir: &mut Ir) {
    let nullable = nullability(ir);
    let leading: Vec<Vec<RuleId>> =
        (0..ir.rules.len()).map(|i| leading_calls(ir, RuleId(i), &nullable)).collect();

    for i in 0..ir.rules.len() {
        ir.rules[i].left_recursive = reaches_self(RuleId(i), &leading);
    }
}

/// Which rules can match the empty string.
///
/// Needed because an item only occupies leading position when everything before it is
/// nullable: in `a: b? a`, the recursive reference really is leading.
fn nullability(ir: &Ir) -> Vec<bool> {
    let mut nullable = vec![false; ir.rules.len()];

    // `e*` always succeeds, matching zero occurrences, whatever its body does.
    for (i, rule) in ir.rules.iter().enumerate() {
        if rule.kind == RuleKind::Loop0 {
            nullable[i] = true;
        }
    }

    // Fixpoint: keep propagating until nothing new becomes nullable.
    loop {
        let mut changed = false;
        for (i, rule) in ir.rules.iter().enumerate() {
            if nullable[i] {
                continue;
            }
            let any_alt_nullable = rule
                .alts
                .iter()
                .any(|alt| alt.items.iter().all(|item| kind_nullable(&item.kind, &nullable)));
            if any_alt_nullable {
                nullable[i] = true;
                changed = true;
            }
        }
        if !changed {
            return nullable;
        }
    }
}

fn kind_nullable(kind: &ItemKind, nullable: &[bool]) -> bool {
    match kind {
        // These consume no input at all.
        ItemKind::Optional(_) | ItemKind::Lookahead { .. } | ItemKind::Cut => true,
        ItemKind::Token(_) | ItemKind::Keyword(_) | ItemKind::SoftKeyword(_) => false,
        ItemKind::Forced(inner) => kind_nullable(inner, nullable),
        ItemKind::Rule(id) => nullable[id.0],
    }
}

/// Rules called at a position where no input has been consumed yet.
fn leading_calls(ir: &Ir, id: RuleId, nullable: &[bool]) -> Vec<RuleId> {
    let mut out = Vec::new();

    for alt in &ir.rule(id).alts {
        for item in &alt.items {
            collect_rules(&item.kind, &mut out);
            // Once an item must consume something, later items are no longer leading.
            if !kind_nullable(&item.kind, nullable) {
                break;
            }
        }
    }

    out.sort_by_key(|r| r.0);
    out.dedup();
    out
}

/// Every rule an item can call, including through wrappers.
///
/// Lookaheads count: `x: &x …` calls `x` at the same position and recurses just as
/// fatally as a plain reference would.
fn collect_rules(kind: &ItemKind, out: &mut Vec<RuleId>) {
    match kind {
        ItemKind::Rule(id) => out.push(*id),
        ItemKind::Optional(inner) | ItemKind::Forced(inner) => collect_rules(inner, out),
        ItemKind::Lookahead { inner, .. } => collect_rules(inner, out),
        ItemKind::Token(_) | ItemKind::Keyword(_) | ItemKind::SoftKeyword(_) | ItemKind::Cut => {}
    }
}

/// Whether `start` is reachable from itself by following leading calls.
fn reaches_self(start: RuleId, leading: &[Vec<RuleId>]) -> bool {
    let mut seen = vec![false; leading.len()];
    let mut stack = leading[start.0].clone();

    while let Some(id) = stack.pop() {
        if id == start {
            return true;
        }
        if seen[id.0] {
            continue;
        }
        seen[id.0] = true;
        stack.extend_from_slice(&leading[id.0]);
    }
    false
}
