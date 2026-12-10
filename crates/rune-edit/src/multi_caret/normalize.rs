//! Caret normalization: clamping, pill and display-transform snapping, and overlap merging.

use super::*;

struct Entry {
    order: usize,
    primary: bool,
    anchor: usize,
    focus: usize,
    column: Column,
    affinity: parley::Affinity,
}

impl Entry {
    fn range(&self) -> (usize, usize) {
        (self.anchor.min(self.focus), self.anchor.max(self.focus))
    }
}

impl TextEdit {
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

    /// Clamps primary and secondary carets to char boundaries, snaps them out of pills, and
    /// merges overlapping or duplicate carets while keeping primary primary and secondary sorted.
    pub(crate) fn normalize_carets(&mut self) {
        self.anchor = Self::clamp_char_boundary(&self.text, self.anchor);
        self.focus = Self::clamp_char_boundary(&self.text, self.focus);
        let (pa, pf) = self.snap_pair_to_pills(self.anchor, self.focus);
        let (pa, pf) = self.snap_pair_to_display_transforms(pa, pf);
        self.anchor = pa;
        self.focus = pf;
        if self.secure {
            self.secondary.clear();
            return;
        }
        if self.secondary.is_empty() {
            return;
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
        for (idx, mut c) in prev_secondary.into_iter().enumerate() {
            c.anchor = Self::clamp_char_boundary(&self.text, c.anchor);
            c.focus = Self::clamp_char_boundary(&self.text, c.focus);
            let (a, f) = self.snap_pair_to_pills(c.anchor, c.focus);
            let (a, f) = self.snap_pair_to_display_transforms(a, f);
            entries.push(Entry {
                order: idx + 1,
                primary: false,
                anchor: a,
                focus: f,
                column: c.column,
                affinity: c.affinity,
            });
        }
        entries.sort_unstable_by_key(|e| {
            let (s, end) = e.range();
            (s, end, !e.primary, e.order)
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
