//! Caret normalization: clamping, pill and display-transform snapping, and overlap merging.

use super::*;

struct Entry {
    order: usize,
    primary: bool,
    anchor: usize,
    focus: usize,
    column: Column,
    affinity: Affinity,
}

impl Entry {
    fn range(&self) -> (usize, usize) {
        (self.anchor.min(self.focus), self.anchor.max(self.focus))
    }
}

fn pill_around_in(pills: &[(usize, usize)], i: usize) -> Option<(usize, usize)> {
    pills.get(pills.partition_point(|&(_, e)| e <= i)).copied().filter(|&(s, e)| s < i && i < e)
}

pub(super) fn out_of_pill_in(pills: &[(usize, usize)], i: usize, forward: bool) -> usize {
    pill_around_in(pills, i).map_or(i, |(s, e)| if forward { e } else { s })
}

fn snap_pair_to_pill_list(pills: &[(usize, usize)], anchor: usize, focus: usize) -> (usize, usize) {
    if pills.is_empty() {
        return (anchor, focus);
    }
    if anchor == focus {
        let to = pill_around_in(pills, focus)
            .map_or(focus, |(s, e)| if focus - s < e - focus { s } else { e });
        (to, to)
    } else {
        let forward = focus > anchor;
        (out_of_pill_in(pills, anchor, !forward), out_of_pill_in(pills, focus, forward))
    }
}

impl TextEdit {
    pub(super) fn collect_pill_ranges(&self) -> Vec<(usize, usize)> {
        if self.marks.iter().any(|m| m.mark.is_pill()) {
            self.pills().map(|(r, _)| (r.start, r.end)).collect()
        } else {
            Vec::new()
        }
    }

    fn snap_pair_to_pills(&self, mut anchor: usize, mut focus: usize) -> (usize, usize) {
        if !self.marks.iter().any(|m| m.mark.is_pill()) {
            return (anchor, focus);
        }
        if anchor == focus {
            if let Some((s, e)) = self.pill_around(focus) {
                let to = if focus - s < e - focus { s } else { e };
                (anchor, focus) = (to, to);
            }
        } else {
            let forward = focus > anchor;
            anchor = self.out_of_pill(anchor, !forward);
            focus = self.out_of_pill(focus, forward);
        }
        (anchor, focus)
    }

    /// Clamps primary and secondary carets to char boundaries, snaps them out of pills and
    /// collapsed carets off horizontal rules (dropping collapsed secondary carets on all-rule
    /// documents), and merges overlapping or duplicate carets while keeping primary primary and
    /// secondary sorted.
    pub(crate) fn normalize_carets(&mut self) {
        self.normalize_carets_with_rule_dir(true);
    }

    pub(super) fn normalize_carets_with_rule_dir(&mut self, forward: bool) {
        self.anchor = Self::clamp_char_boundary(&self.text, self.anchor);
        self.focus = Self::clamp_char_boundary(&self.text, self.focus);
        let has_rules = !self.secure && self.blocks.contains(Block::Rule);
        if self.secure || self.secondary.is_empty() {
            if has_rules {
                self.snap_off_rules(forward);
            }
            let (pa, pf) = self.snap_pair_to_pills(self.anchor, self.focus);
            let (pa, pf) = self.snap_pair_to_display_transforms(pa, pf);
            (self.anchor, self.focus) = (pa, pf);
            if has_rules {
                self.snap_off_rules(forward);
            }
            if self.secure {
                self.secondary.clear();
            }
            return;
        }
        // Hoist sorted canonical pills once so snapping `K` carets runs in `O(M + K log P)`.
        let pills = self.collect_pill_ranges();
        if has_rules {
            self.snap_off_rules(forward);
        }
        let (pa, pf) = snap_pair_to_pill_list(&pills, self.anchor, self.focus);
        let (pa, pf) = self.snap_pair_to_display_transforms(pa, pf);
        (self.anchor, self.focus) = (pa, pf);
        if has_rules {
            self.snap_off_rules(forward);
        }
        let mut entries = Vec::with_capacity(1 + self.secondary.len());
        entries.push(Entry {
            order: 0,
            primary: true,
            anchor: self.anchor,
            focus: self.focus,
            column: self.column,
            affinity: self.affinity,
        });
        let prev_secondary = std::mem::take(&mut self.secondary);
        for (idx, c) in prev_secondary.into_iter().enumerate() {
            let mut a = Self::clamp_char_boundary(&self.text, c.anchor);
            let mut f = Self::clamp_char_boundary(&self.text, c.focus);
            if has_rules && a == f && self.on_rule(f) {
                let to = self.out_of_rule(f, true);
                if self.on_rule(to) {
                    continue;
                }
                (a, f) = (to, to);
            }
            (a, f) = snap_pair_to_pill_list(&pills, a, f);
            (a, f) = self.snap_pair_to_display_transforms(a, f);
            if has_rules && a == f && self.on_rule(f) {
                let to = self.out_of_rule(f, true);
                if self.on_rule(to) {
                    continue;
                }
                (a, f) = (to, to);
            }
            entries.push(Entry {
                order: idx + 1,
                primary: false,
                anchor: a,
                focus: f,
                column: c.column,
                affinity: c.affinity,
            });
        }
        rune_core::sort::small_sort_unstable_by(&mut entries, |a, b| {
            (a.range(), !a.primary, a.order) < (b.range(), !b.primary, b.order)
        });
        let mut merged: Vec<Entry> = Vec::with_capacity(entries.len());
        for cur in entries {
            if let Some(prev) = merged.last_mut() {
                let (a1, b1) = prev.range();
                let (a2, b2) = cur.range();
                if ranges_overlap((a1, b1), (a2, b2)) {
                    let start = a1.min(a2);
                    let end = b1.max(b2);
                    let forward = if cur.primary {
                        cur.focus >= cur.anchor
                    } else {
                        prev.focus >= prev.anchor
                    };
                    if cur.primary {
                        prev.primary = true;
                        prev.column = cur.column;
                        prev.affinity = cur.affinity;
                    }
                    (prev.anchor, prev.focus) = if forward { (start, end) } else { (end, start) };
                    continue;
                }
            }
            merged.push(cur);
        }
        for e in merged {
            if e.primary {
                self.anchor = e.anchor;
                self.focus = e.focus;
                self.column = e.column;
                self.affinity = e.affinity;
            } else {
                self.secondary.push(SecondaryCaret {
                    anchor: e.anchor,
                    focus: e.focus,
                    column: e.column,
                    affinity: e.affinity,
                });
            }
        }
    }
}
