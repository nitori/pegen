//! Compile a validated `Hir` to a DFA table.
//!
//! `regex-automata` builds the automaton — it is the engine half of the `regex` crate and
//! a **generator-only** dependency. What is ours is the extraction: walking the finished
//! DFA and writing it out as data a runtime with no regex engine can interpret.
//!
//! Two things about that walk are worth knowing.
//!
//! The DFA is **byte-oriented**. Unicode classes are already encoded as UTF-8 byte
//! sequences, so the runtime iterates bytes and gets Unicode matching without knowing
//! anything about it.
//!
//! Match detection in `regex-automata` is **delayed by one byte**: entering a match state
//! on the byte at index `i` means a match ended at `i`. Extraction un-delays it by asking
//! each state what would happen if the input stopped there — `is_match_state` after
//! `next_eoi_state` — so the emitted `accepting` flag means what it says and the runtime
//! loop stays a plain "walk and remember the last accept".

use std::collections::HashMap;

use regex_automata::dfa::{Automaton, StartKind, dense};
use regex_automata::nfa::thompson;
use regex_automata::util::primitives::StateID;
use regex_automata::{Anchored, Input, MatchKind};
use regex_syntax::hir::Hir;

/// A compiled pattern: `states[0]` is the start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dfa {
    pub states: Vec<DfaState>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DfaState {
    /// Sorted, non-overlapping `(lo, hi, target)` over bytes.
    pub transitions: Vec<(u8, u8, u32)>,
    /// True when a match ends at this position, not one byte later.
    pub accepting: bool,
}

impl Dfa {
    /// Longest prefix of `s` this automaton accepts, in bytes.
    ///
    /// Mirrors `runtime::dfa_match`; the generator having its own copy is what lets the
    /// engine be tested directly rather than only through a generated parser.
    pub fn find(&self, s: &str) -> Option<usize> {
        let mut state = 0usize;
        let mut last = self.states[0].accepting.then_some(0);

        for (i, b) in s.as_bytes().iter().enumerate() {
            let Some(&(_, _, next)) =
                self.states[state].transitions.iter().find(|(lo, hi, _)| lo <= b && b <= hi)
            else {
                break;
            };
            state = next as usize;
            if self.states[state].accepting {
                last = Some(i + 1);
            }
        }
        last
    }
}

pub fn compile(hir: &Hir) -> Result<Dfa, String> {
    // Captures cost states and nothing reads them: backreferences, the only thing that
    // could, are rejected before we get here.
    let nfa = thompson::Compiler::new()
        .configure(thompson::Config::new().which_captures(thompson::WhichCaptures::None))
        .build_from_hir(hir)
        .map_err(|e| e.to_string())?;

    // `LeftmostFirst` is the semantics the tokeniser uses between token types, applied
    // inside a pattern too; `Anchored` because a token always starts at the cursor.
    let dfa = dense::Builder::new()
        .configure(
            dense::Config::new()
                .start_kind(StartKind::Anchored)
                .match_kind(MatchKind::LeftmostFirst)
                // Costs generation time, which is free, and shrinks a checked-in table.
                .minimize(true),
        )
        .build_from_nfa(&nfa)
        .map_err(|e| e.to_string())?;

    extract(&dfa)
}

fn extract(dfa: &dense::DFA<Vec<u32>>) -> Result<Dfa, String> {
    let start = dfa
        .start_state_forward(&Input::new("").anchored(Anchored::Yes))
        .map_err(|e| e.to_string())?;

    // Breadth-first over the reachable states, numbering them as we go so `states[0]`
    // is the start. Dead states are simply absent: the runtime breaks on a missing
    // transition, which is the same thing.
    let mut ids: HashMap<StateID, u32> = HashMap::from([(start, 0)]);
    let mut order: Vec<StateID> = vec![start];
    let mut i = 0;
    while i < order.len() {
        let sid = order[i];
        i += 1;
        for b in 0..=u8::MAX {
            let next = dfa.next_state(sid, b);
            if dfa.is_dead_state(next) {
                continue;
            }
            if dfa.is_quit_state(next) {
                return Err("the automaton gave up on a byte; no quit bytes are configured, \
                            so this should be unreachable"
                    .into());
            }
            if let std::collections::hash_map::Entry::Vacant(slot) = ids.entry(next) {
                slot.insert(order.len() as u32);
                order.push(next);
            }
        }
    }

    let mut states = Vec::with_capacity(order.len());
    for sid in &order {
        let mut transitions: Vec<(u8, u8, u32)> = Vec::new();
        for b in 0..=u8::MAX {
            let next = dfa.next_state(*sid, b);
            if dfa.is_dead_state(next) {
                continue;
            }
            let to = ids[&next];
            match transitions.last_mut() {
                Some(last) if last.2 == to && last.1.checked_add(1) == Some(b) => last.1 = b,
                _ => transitions.push((b, b, to)),
            }
        }
        states.push(DfaState {
            transitions,
            accepting: dfa.is_match_state(dfa.next_eoi_state(*sid)),
        });
    }

    Ok(dedup(prune(Dfa { states })))
}

/// Merge states that became identical once the dead ends were pruned.
///
/// `regex-automata` minimises before we prune, so two states can differ only in which
/// dead end they point at and survive as duplicates. Repeat until nothing merges: a
/// merge rewrites transitions, which can make another pair identical.
fn dedup(mut dfa: Dfa) -> Dfa {
    /// A state's observable behaviour: what it accepts and where it goes.
    type Signature = (bool, Vec<(u8, u8, u32)>);

    loop {
        let mut seen: HashMap<Signature, u32> = HashMap::new();
        let mut renumber: Vec<u32> = Vec::with_capacity(dfa.states.len());
        let mut merged = false;

        for s in &dfa.states {
            let key = (s.accepting, s.transitions.clone());
            match seen.get(&key) {
                Some(first) => {
                    renumber.push(*first);
                    merged = true;
                }
                None => {
                    let id = seen.len() as u32;
                    seen.insert(key, id);
                    renumber.push(id);
                }
            }
        }
        if !merged {
            return dfa;
        }

        let mut states: Vec<DfaState> = Vec::with_capacity(seen.len());
        for (old, s) in dfa.states.iter().enumerate() {
            // States are visited in order, so the first occurrence of a new id is
            // exactly where it belongs and `states[0]` stays the start.
            if renumber[old] as usize != states.len() {
                continue;
            }
            let mut transitions: Vec<(u8, u8, u32)> = Vec::new();
            for (lo, hi, to) in &s.transitions {
                let to = renumber[*to as usize];
                match transitions.last_mut() {
                    Some(last) if last.2 == to && last.1.checked_add(1) == Some(*lo) => {
                        last.1 = *hi;
                    }
                    _ => transitions.push((*lo, *hi, to)),
                }
            }
            states.push(DfaState { transitions, accepting: s.accepting });
        }
        dfa = Dfa { states };
    }
}

/// Drop states from which no match is reachable, and the transitions into them.
///
/// A leftmost-first DFA has an explicit "match already determined, stop" state, so every
/// state carries transitions for the whole byte range. Those are dead ends — the runtime
/// breaking on a missing transition means the same thing — and dropping them is what
/// keeps the emitted tables readable as well as small.
fn prune(dfa: Dfa) -> Dfa {
    let n = dfa.states.len();
    let mut useful: Vec<bool> = dfa.states.iter().map(|s| s.accepting).collect();

    loop {
        let mut changed = false;
        for (i, s) in dfa.states.iter().enumerate() {
            if !useful[i] && s.transitions.iter().any(|(_, _, to)| useful[*to as usize]) {
                useful[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // The start survives even in a pattern that can never match, so `states[0]` is real.
    useful[0] = true;

    let mut renumber = vec![u32::MAX; n];
    let mut next = 0u32;
    for (i, u) in useful.iter().enumerate() {
        if *u {
            renumber[i] = next;
            next += 1;
        }
    }

    let states = dfa
        .states
        .into_iter()
        .enumerate()
        .filter(|(i, _)| useful[*i])
        .map(|(_, s)| {
            let mut transitions: Vec<(u8, u8, u32)> = Vec::new();
            for (lo, hi, to) in s.transitions {
                if !useful[to as usize] {
                    continue;
                }
                let to = renumber[to as usize];
                // Ranges that were separated only by a dropped one can now join.
                match transitions.last_mut() {
                    Some(last) if last.2 == to && last.1.checked_add(1) == Some(lo) => {
                        last.1 = hi;
                    }
                    _ => transitions.push((lo, hi, to)),
                }
            }
            DfaState { transitions, accepting: s.accepting }
        })
        .collect();

    Dfa { states }
}
