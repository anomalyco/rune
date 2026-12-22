//! Bounded `COMPOUND` (`COMPOUNDFLAG`/`BEGIN`/`MIDDLE`/`END`) and `COMPOUNDRULE` NFA checks.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::CheckHit;
use super::CheckOpts;
use crate::Dictionary;
use crate::aff::CompoundAtom;
use crate::aff::CompoundPos;
use crate::aff::CompoundQuant;
use crate::flags::Flag;
use crate::flags::contains_flag;

/// Maximum number of parts in a compound word (`Begin` + up to 2 `Middle` + `End`).
const MAX_COMPOUND_PARTS: usize = 4;
/// Maximum Unicode scalar count for `COMPOUNDRULE` NFA matching.
const MAX_COMPOUND_RULE_CHARS: usize = 64;
/// Maximum total `check_single` probes per `COMPOUNDRULE` check.
const MAX_COMPOUND_RULE_STEPS: usize = 2_048;
/// Maximum total NFA state inspections and closure insertions per `COMPOUNDRULE` check.
const MAX_COMPOUND_RULE_TRANSITIONS: usize = 65_536;

impl Dictionary {
    pub(super) fn check_compound(
        &self,
        word: &str,
        depth: usize,
        opts: CheckOpts,
        steps: &mut usize,
        stem: &mut String,
        mid: &mut String,
    ) -> bool {
        let min_len = self.aff.compound_min;
        let total_chars = word.chars().count();
        if total_chars < min_len.saturating_mul(2) { return false; }
        let left_pos = if depth == 0 { CompoundPos::Begin } else { CompoundPos::Middle };
        let mut char_idx = 0usize;
        for (byte_idx, _) in word.char_indices() {
            if char_idx >= min_len && total_chars - char_idx >= min_len {
                if *steps == 0 { return false; }
                *steps -= 1;
                let left = &word[..byte_idx];
                let right = &word[byte_idx..];
                let mut part_opts = opts.compound_part(left_pos);
                if self.check_single(left, part_opts, stem, mid) == CheckHit::Valid {
                    part_opts.compound = CompoundPos::End;
                    if self.check_single(right, part_opts, stem, mid) == CheckHit::Valid {
                        return true;
                    }
                    if depth + 2 < MAX_COMPOUND_PARTS
                        && total_chars - char_idx >= min_len.saturating_mul(2)
                        && self.check_compound(right, depth + 1, opts, steps, stem, mid)
                    {
                        return true;
                    }
                }
            }
            char_idx += 1;
        }
        false
    }

    pub(super) fn check_compound_rules(
        &self,
        word: &str,
        opts: CheckOpts,
        stem: &mut String,
        mid: &mut String,
    ) -> bool {
        let min_len = self.aff.compound_min.max(1);
        let mut char_starts = [0usize; MAX_COMPOUND_RULE_CHARS + 1];
        let mut total_chars = 0usize;
        for (byte_idx, _) in word.char_indices() {
            if total_chars >= MAX_COMPOUND_RULE_CHARS {
                return false;
            }
            char_starts[total_chars] = byte_idx;
            total_chars += 1;
        }
        if total_chars < min_len.saturating_mul(2) {
            return false;
        }
        char_starts[total_chars] = word.len();

        let rules = &self.aff.compound_rules;
        let mut active: Vec<Vec<(u16, u16)>> = vec![Vec::new(); total_chars + 1];
        let mut transitions = MAX_COMPOUND_RULE_TRANSITIONS;
        for r in 0..rules.len() {
            let atoms = rules.rule(r);
            if !atoms.is_empty() {
                if transitions == 0 {
                    break;
                }
                push_compound_closure(&mut active[0], r as u16, 0, atoms, &mut transitions);
            }
        }

        let mut needed: Vec<Flag> = Vec::new();
        let mut matched: Vec<Flag> = Vec::new();
        let mut steps = MAX_COMPOUND_RULE_STEPS;
        let last_start = total_chars - min_len;

        for i in 0..=last_start {
            if active[i].is_empty() {
                continue;
            }
            needed.clear();
            for &(r, a) in &active[i] {
                if transitions == 0 {
                    return false;
                }
                transitions -= 1;
                let flag = rules.rule(usize::from(r))[usize::from(a)].flag;
                if let Err(pos) = needed.binary_search(&flag) {
                    needed.insert(pos, flag);
                }
            }
            if needed.is_empty() {
                continue;
            }
            for j in (i + min_len)..=total_chars {
                // Require at least two parts so `n*t` cannot match standalone `ONLYINCOMPOUND`
                // entries such as `1th/tc`, and skip split points whose tail is shorter than
                // `min_len`.
                if (i == 0 && j == total_chars)
                    || (j < total_chars && total_chars - j < min_len)
                {
                    continue;
                }
                let piece = &word[char_starts[i]..char_starts[j]];
                if needed.len() >= 2 {
                    if steps == 0 {
                        return false;
                    }
                    steps -= 1;
                    if self.check_single(piece, opts.compound_part(CompoundPos::Any), stem, mid)
                        != CheckHit::Valid
                    {
                        continue;
                    }
                }
                matched.clear();
                for &flag in &needed {
                    if steps == 0 { return false; }
                    steps -= 1;
                    if self.check_single(piece, opts.compound_part(CompoundPos::Rule(flag)), stem, mid)
                        == CheckHit::Valid
                    {
                        matched.push(flag);
                    }
                }
                if matched.is_empty() {
                    continue;
                }
                let (head, tail) = active.split_at_mut(j);
                let src = &head[i];
                let dst = &mut tail[0];
                for &(r, a) in src {
                    if transitions == 0 {
                        return false;
                    }
                    transitions -= 1;
                    let atoms = rules.rule(usize::from(r));
                    let idx = usize::from(a);
                    if !contains_flag(&matched, atoms[idx].flag) {
                        continue;
                    }
                    let next_a = match atoms[idx].quant {
                        CompoundQuant::One | CompoundQuant::ZeroOrOne => idx + 1,
                        CompoundQuant::ZeroOrMore => idx,
                    };
                    if push_compound_closure(dst, r, next_a, atoms, &mut transitions)
                        && j == total_chars
                    {
                        return true;
                    }
                }
            }
        }
        false
    }
}

/// Inserts `(rule_idx, atom_idx)` and all epsilon-reachable non-terminal successors across
/// `ZeroOrOne` and `ZeroOrMore` atoms into sorted `states`. Returns `true` if the rule's terminal
/// position (`atoms.len()`) is reached.
fn push_compound_closure(
    states: &mut Vec<(u16, u16)>,
    rule_idx: u16,
    mut atom_idx: usize,
    atoms: &[CompoundAtom],
    transitions: &mut usize,
) -> bool {
    loop {
        if atom_idx >= atoms.len() {
            return true;
        }
        if *transitions == 0 {
            return false;
        }
        *transitions -= 1;
        let state = (rule_idx, atom_idx as u16);
        if states.last().is_none_or(|&last| state > last) {
            states.push(state);
        } else {
            match states.binary_search(&state) {
                Ok(_) => return false,
                Err(pos) => states.insert(pos, state),
            }
        }
        match atoms[atom_idx].quant {
            CompoundQuant::One => return false,
            CompoundQuant::ZeroOrOne | CompoundQuant::ZeroOrMore => atom_idx += 1,
        }
    }
}
