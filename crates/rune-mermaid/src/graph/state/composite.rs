//! Composite states: where edges enter and leave them, their concurrent regions (`--`), and
//! states named before their composite was declared.

use std::collections::HashMap;

use super::{Composite, Parser, StateKind};
use crate::MAX_DEPTH;
use crate::error::ParseFail;

impl Parser {
    /// Where an edge meets composite `cid`: it enters at the first state of each region and leaves
    /// from the last, the first region's being the one drawn.
    pub(super) fn composite_ends(&self, cid: usize, leaving: bool) -> Vec<usize> {
        self.composite_ends_with(cid, leaving, &[])
    }

    fn composite_ends_with(&self, cid: usize, leaving: bool, skip: &[bool]) -> Vec<usize> {
        let regions: Vec<usize> = (0..self.d.composites.len()).filter(|&r| self.d.composites[r].region && self.d.composites[r].parent == Some(cid)).collect();
        let scopes = if regions.is_empty() { vec![cid] } else { regions };
        let pick = |scope: usize| {
            let mut members = (0..self.d.states.len()).filter(|&i| {
                !skip.get(i).copied().unwrap_or(false)
                    && self.d.states[i].kind != StateKind::Note
                    && self.within(self.d.states[i].cluster, scope)
            });
            if leaving { members.rfind(|&i| self.d.states[i].kind != StateKind::Start) } else { members.next() }
        };
        scopes.into_iter().filter_map(pick).collect()
    }

    /// A state named before its composite was declared (`[*] --> Busy`, then `state Busy {`) is
    /// that composite: its edges move onto the composite as if named after it, and it goes.
    pub(super) fn resolve_composites(&mut self) {
        let candidates: Vec<(usize, usize)> = self
            .composite_ids
            .iter()
            .filter_map(|(id, &cid)| {
                let &at = self.ids.get(id)?;
                (!self.within(self.d.states[at].cluster, cid)).then_some((cid, at))
            })
            .collect();
        if candidates.is_empty() {
            return;
        }
        // A dense mask of candidate placeholders; simultaneously unmark any whose composite would
        // be left without a kept entry or exit so no edge redirects to a removed state.
        let mut gone = vec![false; self.d.states.len()];
        for &(_, at) in &candidates {
            gone[at] = true;
        }
        loop {
            let clear: Vec<usize> = candidates
                .iter()
                .filter_map(|&(cid, at)| {
                    if !gone[at] {
                        return None;
                    }
                    let empty = self.composite_ends_with(cid, false, &gone).is_empty()
                        || self.composite_ends_with(cid, true, &gone).is_empty();
                    empty.then_some(at)
                })
                .collect();
            if clear.is_empty() {
                break;
            }
            for at in clear {
                gone[at] = false;
            }
        }
        let mut moves: HashMap<usize, (Vec<usize>, Vec<usize>)> = HashMap::new();
        for &(cid, at) in &candidates {
            if gone[at] {
                let enter = self.composite_ends_with(cid, false, &gone);
                let leave = self.composite_ends_with(cid, true, &gone);
                moves.insert(at, (enter, leave));
            }
        }
        if moves.is_empty() {
            return;
        }
        for e in 0..self.d.edges.len() {
            let (from, to) = (self.d.edges[e].from, self.d.edges[e].to);
            // Borrow the moved ends (or the one end itself) instead of a fresh `Vec` per edge.
            let from: &[usize] = moves
                .get(&from)
                .map_or(std::slice::from_ref(&from), |m| m.1.as_slice());
            let to: &[usize] = moves
                .get(&to)
                .map_or(std::slice::from_ref(&to), |m| m.0.as_slice());
            (self.d.edges[e].from, self.d.edges[e].to) = (from[0], to[0]);
            self.hold_regions(from, to);
        }
        let mut remap = Vec::with_capacity(gone.len());
        let mut kept = 0;
        for &g in &gone {
            remap.push(kept);
            kept += usize::from(!g);
        }
        for e in &mut self.d.edges {
            debug_assert!(!gone[e.from] && !gone[e.to]);
            (e.from, e.to) = (remap[e.from], remap[e.to]);
        }
        let mut gone = gone.into_iter();
        self.d.states.retain(|_| !gone.next().unwrap_or(false));
        self.ids.clear();
    }

    /// Whether `cluster` is composite `cid` or sits inside it.
    fn within(&self, mut cluster: Option<usize>, cid: usize) -> bool {
        for _ in 0..=MAX_DEPTH {
            match cluster {
                Some(c) if c == cid => return true,
                Some(c) => cluster = self.d.composites[c].parent,
                None => return false,
            }
        }
        false
    }

    /// `--` inside a composite: what came before becomes its first region, and a new one opens.
    pub(super) fn divide(&mut self) -> Option<()> {
        let &top = self.stack.last()?;
        let parent = if self.d.composites[top].region {
            self.stack.pop();
            self.d.composites[top].parent?
        } else {
            let first = self.region(top)?;
            for st in &mut self.d.states {
                if st.cluster == Some(top) {
                    st.cluster = Some(first);
                }
            }
            for (i, c) in self.d.composites.iter_mut().enumerate() {
                if i != first && c.parent == Some(top) {
                    c.parent = Some(first);
                }
            }
            top
        };
        let next = self.region(parent)?;
        self.stack.push(next);
        Some(())
    }

    fn region(&mut self, parent: usize) -> Option<usize> {
        self.budget()?;
        if self.stack.len() >= MAX_DEPTH {
            self.limit = Some(ParseFail::DepthLimit(MAX_DEPTH));
            return None;
        }
        self.d.composites.push(Composite { title: String::new(), parent: Some(parent), region: true });
        Some(self.d.composites.len() - 1)
    }
}
