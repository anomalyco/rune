//! Resolve layout reads against the placed tree and settle them across commit passes.
use super::*;
use crate::runtime::key_index::{self, KeyIndex};
use crate::runtime::layout_seed;

impl types::TreeState {
    /// Node `i`'s unscrolled layout rect, under its own and its ancestors' static `El::scale`,
    /// `El::origin` and `El::rotate`.
    pub(in crate::runtime) fn static_layout(&self, i: usize) -> [f32; 4] {
        let t = self.nodes[i].target;
        let (k, turn) = std::iter::successors(Some(i), |&p| self.nodes[p].parent())
            .fold((1.0_f32, 0.0_f32), |(k, a), p| {
                let [ox, oy] = self.nodes[p].vis.origin.unwrap_or([0.5, 0.5]);
                let af = self.nodes[p].vis.cold.get().and_then(|c| c.affine.as_deref()).map_or(0.0, |t| {
                    let m = t.matrix.map_or(0.0, |m| m[0] + m[1] * 2.0 + m[2] * 3.0 + m[3] * 4.0 + m[4] * 5.0 + m[5] * 6.0);
                    (t.scale_xy[0] - 1.0) * 7.0 + (t.scale_xy[1] - 1.0) * 11.0 + t.skew_xy[0] * 13.0 + t.skew_xy[1] * 17.0 + m
                });
                let t3d = self.nodes[p].vis.transform_3d().map_or(0.0, |t| {
                    let r3 = t.rotate_3d.map_or(0.0, |r| r[0] * 29.0 + r[1] * 31.0 + r[2] * 37.0 + r[3] * 41.0);
                    let m4 = t.matrix_4x4.map_or(0.0, |m| {
                        m.iter().enumerate().fold(0.0, |acc, (k, &v)| acc + v * (k as f32 + 1.0))
                    });
                    r3 + m4
                });
                let persp = self.nodes[p].vis.rotate_y * 19.0 + self.nodes[p].vis.rotate_x * 23.0 + self.nodes[p].vis.perspective * 0.001 + t3d;
                (k * self.nodes[p].static_scale * self.nodes[p].vis.uniform_scale_xy(), a + self.nodes[p].vis.rotate + af + persp + (ox - 0.5) + (oy - 0.5))
            });
        [t[0] * k + turn, t[1] * k + turn, (t[2] - t[0]) * k, (t[3] - t[1]) * k]
    }
}

impl RuntimeCore {
    /// Node `i`'s laid-out rect `[x, y, w, h]` in window points, after its viewports' scrolling.
    pub(super) fn laid_out(&self, nodes: &[Node], i: usize) -> [f32; 4] {
        self.placed(nodes, i, true)
    }

    /// [`Self::laid_out`], or when not `scrolled`, where it would be with every viewport
    /// scrolled to its origin, which only a commit moves.
    pub(in crate::runtime) fn placed(&self, nodes: &[Node], i: usize, scrolled: bool) -> [f32; 4] {
        let unscrolled;
        let scrolls = if scrolled { &self.scroll.scrolls } else { unscrolled = HashMap::default(); &unscrolled };
        let t = nodes[i].target;
        let [mut sx, mut sy] = if scrolled {
            scrolled_delta_f64(nodes, scrolls, &self.commit.virtuals, i)
        } else {
            [0.0, virtual_layout_origin_between_in(nodes, &self.commit.virtuals, i, None)]
        };
        if let Some(anc) = std::iter::successors(Some(i), |&p| nodes[p].parent()).find(|&p| nodes[p].above.is_some())
            && let Some(a) = &nodes[anc].above
            && let Some(k) = anchor_index(nodes, anc, a)
        {
            let inset_win = self.anchor_window_bounds(false);
            let at = sticky::anchored_target(nodes, &self.tree.tables, scrolls, &self.commit.virtuals, k, self.viewport, inset_win);
            let b = anchor::boundary_index(nodes, anc);
            let win = if a.backdrop { [0.0, 0.0, self.viewport.0, self.viewport.1] } else { inset_win };
            let bounds = anchor::anchor_bounds(nodes, &self.tree.tables, scrolls, &self.commit.virtuals, b, self.viewport, win);
            let (w, h) = (nodes[anc].target[2] - nodes[anc].target[0], nodes[anc].target[3] - nodes[anc].target[1]);
            let (ax, ay, _, _) = anchor_position(a, at, (w, h), bounds);
            sx += f64::from(ax - nodes[anc].target[0]);
            sy += f64::from(ay - nodes[anc].target[1]);
        }
        // Layout's own size, not the edges' difference, which rounds differently where it sits.
        [(f64::from(t[0]) + sx) as f32, (f64::from(t[1]) + sy) as f32, nodes[i].local.w, nodes[i].local.h]
    }

    pub(in crate::runtime) fn layout_of(&self, nodes: &[Node], index: Option<&KeyIndex>, key: &str) -> Option<[f32; 4]> {
        if key == SELECTION || key.starts_with(ANCHOR) || field_selection_read_key(key).is_some() { return None; }
        let (key, scrolled) = key.strip_prefix(WINDOW).map_or((key, false), |key| (key, true));
        let (scope, key) = split_scoped_key(key);
        let first = match index {
            Some(index) => index.first_in(nodes, scope, key),
            None => key_index::scan_first_in(nodes, scope, key),
        };
        if let Some(i) = first {
            return Some(self.placed(nodes, i, scrolled));
        }
        let (i, [x0, y0, x1, y1]) = self.highlight_target_with(nodes, index, scope, key)?;
        let node_rect = self.placed(nodes, i, scrolled);
        let t = nodes[i].target;
        Some([node_rect[0] + (x0 - t[0]), node_rect[1] + (y0 - t[1]), x1 - x0, y1 - y0])
    }

    /// The resolved `(Side, Align)` of the anchored node named `key`; when `live_scroll` is true
    /// and a viewport is scrolled, re-evaluates against current scroll offsets so a scroll that
    /// flips the overlay wakes readers while a non-flipping scroll does not.
    fn anchor_placement_of(&self, nodes: &[Node], index: Option<&KeyIndex>, key: &str, live_scroll: bool) -> Option<(crate::Side, crate::Align)> {
        let i = match index {
            Some(index) => index.first(nodes, key),
            None => key_index::scan_first(nodes, key),
        }?;
        let n = &nodes[i];
        let placed = n.resolved_anchor?;
        if !live_scroll || self.scroll.scrolls.is_empty() {
            return Some(placed);
        }
        let a = n.above.as_ref()?;
        let j = anchor_index(nodes, i, a)?;
        let b = anchor::boundary_index(nodes, i);
        let inset_win = self.anchor_window_bounds(false);
        Some(anchor::resolved_placement(nodes, &self.tree.tables, &self.scroll.scrolls, &self.commit.virtuals, i, j, b, a, (n.local.w, n.local.h), self.viewport, inset_win))
    }

    /// Checks `reads` (the last view's when `None`) against `nodes` (the current frame's when
    /// `None`), by what each read depends on. When one moved, or when `force`, the next view
    /// gets the current rects; otherwise it keeps what the reads last saw, so drift below a
    /// read's threshold adds up. Returns whether one moved.
    pub(in crate::runtime) fn layout_moved(&mut self, reads: Option<LayoutReads>, pass: Option<(&[Node], &[SelectedRange])>, force: bool) -> bool {
        let reads = reads.unwrap_or_else(|| std::mem::take(&mut self.commit.layout_seen.reads));
        #[cfg(debug_assertions)]
        let nodes_given = pass.is_some();
        // A pass's own nodes are seen once; the current nodes are seen again every frame.
        let own;
        let (nodes, index) = match pass {
            Some((nodes, _)) => {
                own = (reads.len() > key_index::SCAN_READS).then(|| KeyIndex::of(nodes));
                (nodes, own.as_ref())
            }
            None => {
                self.tree.prepare_key_index(self.commit.commit_gen(), reads.len());
                (&self.tree.nodes[..], self.tree.key_index_for(&self.tree.nodes, self.commit.commit_gen()))
            }
        };
        let now: Vec<Option<[f32; 4]>> = reads.iter().map(|r| self.layout_of(nodes, index, &r.key)).collect();
        let has_anchor = reads.iter().any(|r| r.key.starts_with(ANCHOR));
        let now_placements = has_anchor.then(|| {
            reads.iter()
                .map(|r| r.key.strip_prefix(ANCHOR).and_then(|k| self.anchor_placement_of(nodes, index, k, pass.is_none())))
                .collect::<Vec<_>>()
        });
        let boxes = reads.iter().any(|r| r.key == SELECTION).then(|| match pass {
            Some((nodes, ranges)) => self.selection_boxes_in(nodes, ranges),
            None => self.selection_boxes(),
        });
        let field_boxes = reads.iter().any(|r| field_selection_read_key(&r.key).is_some())
            .then(|| self.field_selection_boxes_in(nodes));
        // The first commit's layout, checking rects the last launch read (`layout_seed`).
        let seed = self.seed_unchecked();
        let rects = &mut self.commit.layout_seen.rects;
        let moved = reads.iter().enumerate().position(|(idx, r)| {
            if field_selection_read_key(&r.key).is_some() {
                false
            } else if let Some(k) = r.key.strip_prefix(ANCHOR) {
                let p = now_placements.as_ref().and_then(|v| v[idx]);
                seen_placement(rects, k) != p
            } else {
                let rect = now[idx];
                rects.get(&r.key).is_none_or(|old| r.moved(*old, rect))
            }
        });
        let field_moved = field_boxes.as_ref().is_some_and(|now_fs| {
            reads.iter().filter_map(|r| field_selection_read_key(&r.key)).any(|k| {
                boxes_moved(field_selection_of(&rects.field_selection, k), field_selection_of(now_fs, k))
            })
        });
        let changed = moved.is_some()
            || boxes.as_ref().is_some_and(|b| boxes_moved(&rects.selection, b))
            || field_moved;
        if seed && moved.is_some() {
            for (r, rect) in reads.iter().zip(&now) {
                if r.key.starts_with(ANCHOR) || field_selection_read_key(&r.key).is_some() { continue; }
                let seeded = rects.get(&r.key).copied();
                if seeded.is_none_or(|old| r.moved(old, *rect)) { layout_seed::log_moved(&r.key, seeded, *rect); }
            }
        }
        // The once-a-frame check names the read for the scroll warning.
        #[cfg(debug_assertions)]
        if !nodes_given && let Some(k) = moved { self.commit.watch.meter.read(&reads[k].key, reads[k].at); }
        if changed || force {
            if let Some(b) = boxes { rects.selection = b.into(); }
            if let Some(fs) = field_boxes { rects.field_selection = fs; }
            for (idx, (r, rect)) in reads.iter().zip(now).enumerate() {
                if field_selection_read_key(&r.key).is_some() { continue; }
                if let Some(k) = r.key.strip_prefix(ANCHOR) {
                    let p = now_placements.as_ref().and_then(|v| v[idx]);
                    if rects.placements.get(k).copied() != Some(p) {
                        let placements = Rc::make_mut(&mut rects.placements);
                        match placements.get_mut(k) {
                            Some(seen) => *seen = p,
                            None => { placements.insert(k.to_owned(), p); }
                        }
                    }
                } else {
                    match rects.get_mut(&r.key) {
                        Some(seen) => *seen = rect,
                        None => { rects.insert(r.key.clone(), rect); }
                    }
                }
            }
        }
        self.commit.layout_seen.reads = reads;
        if seed { self.seed_checked(!changed); }
        changed
    }

    /// Before a commit runs the view: what it is given for each key it read becomes the
    /// current rect, since it re-runs anyway.
    pub(in crate::runtime) fn refresh_layout_seen(&mut self) {
        let has_field_sel = self.commit.layout_seen.reads.iter().any(|r| field_selection_read_key(&r.key).is_some());
        let len = self.commit.layout_seen.rects.len() + self.commit.layout_seen.rects.placements.len();
        if len == 0 && !has_field_sel { return; }
        if len > 0 {
            self.tree.prepare_key_index(self.commit.commit_gen(), len);
            let index = self.tree.key_index_for(&self.tree.nodes, self.commit.commit_gen());
            let now: Vec<_> = self.commit.layout_seen.rects.keys().map(|k| self.layout_of(&self.tree.nodes, index, k)).collect();
            for (seen, rect) in self.commit.layout_seen.rects.values_mut().zip(now) { *seen = rect; }
            if !self.commit.layout_seen.rects.placements.is_empty() {
                let now_p: Vec<_> = self.commit.layout_seen.rects.placements.keys()
                    .map(|k| self.anchor_placement_of(&self.tree.nodes, index, k, true))
                    .collect();
                if self.commit.layout_seen.rects.placements.values().zip(&now_p).any(|(seen, p)| seen != p) {
                    for (seen, p) in Rc::make_mut(&mut self.commit.layout_seen.rects.placements).values_mut().zip(now_p) { *seen = p; }
                }
            }
            if self.commit.layout_seen.rects.contains_key(SELECTION) { self.commit.layout_seen.rects.selection = self.selection_boxes().into(); }
        }
        if has_field_sel {
            self.commit.layout_seen.rects.field_selection = self.field_selection_boxes_in(&self.tree.nodes);
        }
    }

    /// Once a frame: whether a layout read moved, so the view re-runs. Scrolling reopens
    /// feedback first, so the first scroll frame after feedback stopped still checks.
    pub(in crate::runtime) fn layout_reads_moved(&mut self) -> bool {
        if self.commit.layout_seen.is_empty() { return false; }
        if self.scrolling() { self.commit.step_feedback(FeedbackEvent::Reopened); }
        if self.selection_read_moved() || self.field_selection_read_moved() { self.commit.dirty = true; }
        self.layout_feedback_open() && self.layout_moved(None, None, false)
    }

    /// Re-measures `measured` while a layout read moved, at most [`PASSES`] times, then leaves
    /// the reads matching the final layout so a view that can't settle doesn't loop. Keys no
    /// pass read any more go only at the end, so one read behind a gate the next pass opens
    /// keeps its rect.
    pub(in crate::runtime) fn settle_layout_reads(&mut self, app: &dyn ViewDriver, mut measured: Measured, tx: &Tx) -> Measured {
        if measured.layout_reads.is_empty() {
            self.commit.layout_seen = LayoutSeen::default();
            return measured;
        }
        let mut settled = false;
        for _ in 0..PASSES {
            if !self.layout_moved(Some(std::mem::take(&mut measured.layout_reads)), Some((&measured.nodes, &measured.selection)), false) {
                settled = true;
                break;
            }
            self.discard_measured_for(measured, crate::memo::retained::RetainedFallbackReason::LayoutBoundsChanged);
            measured = self.measure(app, tx);
        }
        if !settled { self.layout_moved(Some(std::mem::take(&mut measured.layout_reads)), Some((&measured.nodes, &measured.selection)), true); }
        let LayoutSeen { rects, reads, .. } = &mut self.commit.layout_seen;
        rects.retain(|k, _| reads.iter().any(|r| r.key == *k));
        if rects.placements.keys().any(|k| !reads.iter().any(|r| r.key.strip_prefix(ANCHOR) == Some(k.as_str()))) {
            Rc::make_mut(&mut rects.placements).retain(|k, _| reads.iter().any(|r| r.key.strip_prefix(ANCHOR) == Some(k.as_str())));
        }
        if !rects.contains_key(SELECTION) { rects.selection = Rc::default(); }
        if !reads.iter().any(|r| field_selection_read_key(&r.key).is_some()) { rects.field_selection = None; }
        measured
    }
}
