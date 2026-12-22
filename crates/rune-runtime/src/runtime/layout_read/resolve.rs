//! Resolve layout reads against the placed tree and settle them across commit passes.
use super::*;
use crate::runtime::key_index::{self, KeyIndex};
use crate::runtime::layout_seed;

impl types::TreeState {
    /// Node `i`'s unscrolled layout rect, under its own and its ancestors' static `El::scale`,
    /// `El::origin` and `El::rotate`.
    #[doc(hidden)] pub fn static_layout(&self, geom: types::NodeGeom<'_>, i: usize) -> [f32; 4] {
        let t = geom.target_of(self.node(i), geom.origin(i));
        let (k, turn) = std::iter::successors(Some(i), |&p| self.node(p).parent())
            .fold((1.0_f32, 0.0_f32), |(k, a), p| {
                let [ox, oy] = self.node(p).vis.origin.unwrap_or([0.5, 0.5]);
                let af = self.node(p).vis.cold.get().and_then(|c| c.affine.as_deref()).map_or(0.0, |t| {
                    let m = t.matrix.map_or(0.0, |m| m[0] + m[1] * 2.0 + m[2] * 3.0 + m[3] * 4.0 + m[4] * 5.0 + m[5] * 6.0);
                    (t.scale_xy[0] - 1.0) * 7.0 + (t.scale_xy[1] - 1.0) * 11.0 + t.skew_xy[0] * 13.0 + t.skew_xy[1] * 17.0 + m
                });
                let t3d = self.node(p).vis.transform_3d().map_or(0.0, |t| {
                    let r3 = t.rotate_3d.map_or(0.0, |r| r[0] * 29.0 + r[1] * 31.0 + r[2] * 37.0 + r[3] * 41.0);
                    let m4 = t.matrix_4x4.map_or(0.0, |m| {
                        m.iter().enumerate().fold(0.0, |acc, (k, &v)| acc + v * (k as f32 + 1.0))
                    });
                    r3 + m4
                });
                let persp = self.node(p).vis.rotate_y * 19.0 + self.node(p).vis.rotate_x * 23.0 + self.node(p).vis.perspective * 0.001 + t3d;
                (k * self.node(p).static_scale * self.node(p).vis.uniform_scale_xy(), a + self.node(p).vis.rotate + af + persp + (ox - 0.5) + (oy - 0.5))
            });
        [t[0] * k + turn, t[1] * k + turn, (t[2] - t[0]) * k, (t[3] - t[1]) * k]
    }
}

#[derive(Clone, Copy)]
enum ResolveNodes<'a> { Slice(&'a [Node]), Tree(&'a types::TreeState) }
impl<'a> ResolveNodes<'a> {
    #[inline] fn node(self, i: usize) -> &'a Node { match self { Self::Slice(ns) => &ns[i], Self::Tree(t) => t.node(i) } }
}

#[allow(clippy::too_many_arguments)]
#[inline] fn placed_in(nodes: &[Node], geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>, viewport: (f32, f32), inset_win: &dyn Fn() -> [f32; 4], has_sticky: bool, i: usize, scrolled: bool) -> [f32; 4] {
    placed_in_with(ResolveNodes::Slice(nodes), geom, scrolls, virtuals, viewport, inset_win, has_sticky, i, scrolled)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)] fn placed_in_with(
    nodes: ResolveNodes<'_>, geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>, viewport: (f32, f32),
    inset_win: &dyn Fn() -> [f32; 4], has_sticky: bool, i: usize, scrolled: bool,
) -> [f32; 4] {
    let unscrolled;
    let scrolls = if scrolled { scrolls } else { unscrolled = HashMap::default(); &unscrolled };
    let t = geom.target_of(nodes.node(i), geom.origin(i));
    let [mut sx, mut sy] = if scrolled {
        let [mut dx, mut dy] = match nodes { ResolveNodes::Slice(ns) => scrolled_delta_f64(ns, scrolls, virtuals, i), ResolveNodes::Tree(tr) => tracks::scrolled_delta_f64_tree(tr, scrolls, virtuals, i) };
        if has_sticky {
            let [st_dx, st_dy] = match nodes { ResolveNodes::Slice(ns) => sticky::target_shift(ns, geom, scrolls, virtuals, i), ResolveNodes::Tree(tr) => sticky::target_shift_tree(tr, geom, scrolls, virtuals, i) };
            dx += f64::from(st_dx); dy += f64::from(st_dy);
        }
        [dx, dy]
    } else {
        [0.0, match nodes { ResolveNodes::Slice(ns) => virtual_layout_origin_between_in(ns, virtuals, i, None), ResolveNodes::Tree(tr) => tracks::virtual_layout_origin_between_tree(tr, virtuals, i, None) }]
    };
    if let Some(anc) = std::iter::successors(Some(i), |&p| nodes.node(p).parent()).find(|&p| nodes.node(p).above.is_some())
        && let Some(a) = &nodes.node(anc).above
    {
        let inset_win = inset_win();
        let target = if a.rect.is_some() { a.explicit_target() } else { match nodes {
            ResolveNodes::Slice(ns) => anchor_index(ns, anc, a).map(|k| sticky::anchored_target(ns, geom, scrolls, virtuals, k, viewport, inset_win)),
            ResolveNodes::Tree(tr) => anchor::anchor_index_tree(tr, anc, a).map(|k| sticky::anchored_target_tree(tr, geom, scrolls, virtuals, k, viewport, inset_win)),
        } };
        if let Some(at) = target {
            let win = if a.backdrop { [0.0, 0.0, viewport.0, viewport.1] } else { inset_win };
            let bounds = match nodes {
                ResolveNodes::Slice(ns) => { let b = anchor::boundary_index(ns, anc); if a.rect.is_some() { anchor::anchor_bounds_zoomed(ns, geom, scrolls, virtuals, b, viewport, win) } else { anchor::anchor_bounds(ns, geom, scrolls, virtuals, b, viewport, win) } }
                ResolveNodes::Tree(tr) => { let b = anchor::boundary_index_tree(tr, anc); if a.rect.is_some() { anchor::anchor_bounds_zoomed_tree(tr, geom, scrolls, virtuals, b, viewport, win) } else { anchor::anchor_bounds_tree(tr, geom, scrolls, virtuals, b, viewport, win) } }
            };
            let ant = geom.target_of(nodes.node(anc), geom.origin(anc));
            let (ax, ay, _, _) = anchor_position(a, at, (ant[2] - ant[0], ant[3] - ant[1]), bounds);
            sx += f64::from(ax - ant[0]); sy += f64::from(ay - ant[1]);
        }
    }
    // Layout's own size, not the edges' difference, which rounds differently where it sits.
    { let (w, h) = geom.size(nodes.node(i)); [(f64::from(t[0]) + sx) as f32, (f64::from(t[1]) + sy) as f32, w, h] }
}

impl Measurement<'_> {
    #[doc(hidden)] pub fn with_layout_fallback_build<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if !layout_fallback_active() { return f(self); }
        let seen = self.layout_seen.clone();
        with_fallback_build(&seen, || f(self))
    }

    // EG2-PR7A: pre-finalize_apply (runs during `commit/` measurement over `&[Node]`).
    #[doc(hidden)] pub fn with_committed_layout_fallback<R>(&self, f: impl FnOnce() -> R) -> R {
        let index = std::cell::OnceCell::new();
        with_committed_fallback(&self.layout_seen, |cfg, misses, key| {
            let (scope, key, scrolled) = parse_layout_key(key)?;
            let present = &self.nodes[..cfg.present_len.min(self.nodes.len())];
            let first = if misses >= key_index::SCAN_READS {
                index.get_or_init(|| KeyIndex::of(present)).first_in(present, scope, key)
            } else {
                key_index::scan_first_in(present, scope, key)
            };
            Some(first.map(|i| placed_in(present, self.prev_geom(self.layout), self.scrolls, self.virtuals, self.viewport, &|| self.anchor_window_bounds(false), cfg.has_sticky, i, scrolled)))
        }, f)
    }
}

impl RuntimeCore {
    /// Enables first-time `seen_rect` fallback against the committed present tree for a committing
    /// pass-0 measurement, then merges any resolved entries into `layout_seen.rects`.
    #[doc(hidden)] pub fn with_layout_fallback<R>(&mut self, committing: bool, passes: usize, f: impl FnOnce(&mut Self) -> R) -> R {
        let present_len = self.commit.memo.present_len.min(self.tree.live_len());
        let env = ColdLayoutEnv { viewport: self.viewport, scale: self.env.scale };
        let cfg = (committing && passes == 0 && self.commit.commits > 0 && self.tree.built
            && present_len > 0 && self.commit.layout_seen.settled_env == Some(env))
            .then_some(FallbackConfig { present_len, has_sticky: self.tree.has_sticky });
        let (out, seeded) = with_fallback_session(cfg, || f(self));
        if !seeded.is_empty() {
            let rects = &mut *self.commit.layout_seen.rects;
            for (key, rect) in seeded { rects.entry(key).or_insert(rect); }
        }
        out
    }

    /// Node `i`'s laid-out rect `[x, y, w, h]` in window points, after its viewports' scrolling
    /// and any sticky shift on `i` or its ancestors.
    #[doc(hidden)] pub fn laid_out(&self, nodes: &[Node], i: usize) -> [f32; 4] { self.placed(nodes, i, true) }
    /// [`Self::laid_out`] on the committed `TreeState`.
    #[doc(hidden)] pub fn laid_out_tree(&self, i: usize) -> [f32; 4] { self.placed_tree(i, true) }

    /// [`Self::laid_out`], or when not `scrolled`, where it would be with every viewport
    /// scrolled to its origin and no sticky shift applied, which only a commit moves.
    #[doc(hidden)] pub fn placed(&self, nodes: &[Node], i: usize, scrolled: bool) -> [f32; 4] {
        let has_sticky = self.tree.has_sticky || nodes.as_ptr().addr() != self.tree.storage_ptr() || nodes.len() != self.tree.live_len();
        placed_in(nodes, self.geom(), &self.scroll.scrolls, &self.commit.virtuals, self.viewport, &|| self.anchor_window_bounds(false), has_sticky, i, scrolled)
    }
    /// [`Self::placed`] on the committed `TreeState`.
    #[inline] #[doc(hidden)] pub fn placed_tree(&self, i: usize, scrolled: bool) -> [f32; 4] {
        placed_in_with(ResolveNodes::Tree(&self.tree), self.geom(), &self.scroll.scrolls, &self.commit.virtuals, self.viewport, &|| self.anchor_window_bounds(false), self.tree.has_sticky, i, scrolled)
    }

    #[doc(hidden)] pub fn layout_of(&self, nodes: &[Node], index: Option<&KeyIndex>, key: &str) -> Option<[f32; 4]> { self.layout_of_opt(Some(nodes), index, key) }
    #[doc(hidden)] pub fn layout_of_tree(&self, index: Option<&KeyIndex>, key: &str) -> Option<[f32; 4]> { self.layout_of_opt(None, index, key) }
    fn layout_of_opt(&self, nodes: Option<&[Node]>, index: Option<&KeyIndex>, key: &str) -> Option<[f32; 4]> {
        let (scope, key, scrolled) = parse_layout_key(key)?;
        let first = match (nodes, index) { (Some(ns), Some(ix)) => ix.first_in(ns, scope, key), (Some(ns), None) => key_index::scan_first_in(ns, scope, key), (None, Some(ix)) => ix.first_in_tree(&self.tree, scope, key), (None, None) => key_index::scan_first_in_tree(&self.tree, scope, key) };
        if let Some(i) = first { return Some(nodes.map_or_else(|| self.placed_tree(i, scrolled), |ns| self.placed(ns, i, scrolled))); }
        let (i, [x0, y0, x1, y1]) = match nodes { Some(ns) => self.highlight_target_with(ns, index, scope, key)?, None => self.highlight_target_with_tree(index, scope, key)? };
        let (node_rect, t) = match nodes { Some(ns) => (self.placed(ns, i, scrolled), self.geom().target(ns, i)), None => (self.placed_tree(i, scrolled), self.node_target(i)) };
        Some([node_rect[0] + (x0 - t[0]), node_rect[1] + (y0 - t[1]), x1 - x0, y1 - y0])
    }

    /// The resolved `(Side, Align)` of the anchored node named `key`; when `live_scroll` is true
    /// and a viewport is scrolled, re-evaluates against current scroll offsets so a scroll that
    /// flips the overlay wakes readers while a non-flipping scroll does not.
    fn anchor_placement_of_opt(&self, nodes: Option<&[Node]>, index: Option<&KeyIndex>, key: &str, live_scroll: bool) -> Option<(crate::Side, crate::Align)> {
        let i = match (nodes, index) { (Some(ns), Some(ix)) => ix.first(ns, key), (Some(ns), None) => key_index::scan_first(ns, key), (None, Some(ix)) => ix.first_tree(&self.tree, key), (None, None) => key_index::scan_first_tree(&self.tree, key) }?;
        let n = nodes.map_or_else(|| self.tree.node(i), |ns| &ns[i]);
        let placed = n.resolved_anchor?;
        if !live_scroll || self.scroll.scrolls.is_empty() { return Some(placed); }
        let a = n.above.as_ref()?;
        let inset_win = self.anchor_window_bounds(false);
        match nodes {
            Some(ns) => {
                let j = if a.rect.is_some() { None } else { Some(anchor_index(ns, i, a)?) };
                anchor::resolved_placement(ns, self.geom(), &self.scroll.scrolls, &self.commit.virtuals, i, j, anchor::boundary_index(ns, i), a, self.node_size(n), self.viewport, inset_win)
            }
            None => {
                let j = if a.rect.is_some() { None } else { Some(anchor::anchor_index_tree(&self.tree, i, a)?) };
                anchor::resolved_placement_tree(&self.tree, self.geom(), &self.scroll.scrolls, &self.commit.virtuals, i, j, anchor::boundary_index_tree(&self.tree, i), a, self.node_size(n), self.viewport, inset_win)
            }
        }
    }

    /// Checks `reads` (the last view's when `None`) against `nodes` (the current frame's when
    /// `None`), by what each read depends on. When one moved, or when `force`, the next view
    /// gets the current rects; otherwise it keeps what the reads last saw, so drift below a
    /// read's threshold adds up. Returns whether one moved.
    #[doc(hidden)] pub fn layout_moved(&mut self, reads: Option<LayoutReads>, pass: Option<(&[Node], &[SelectedRange])>, force: bool) -> bool { self.layout_moved_inner(reads, pass, force, true) }
    pub(super) fn layout_moved_inner(&mut self, reads: Option<LayoutReads>, pass: Option<(&[Node], &[SelectedRange])>, force: bool, commit: bool) -> bool {
        let reads = reads.unwrap_or_else(|| std::mem::take(&mut self.commit.layout_seen.reads));
        #[cfg(debug_assertions)]
        let nodes_given = pass.is_some();
        // A pass's own nodes are seen once; the current nodes are seen again every frame.
        let own;
        let (nodes, index) = match pass {
            Some((ns, _)) => { own = (reads.len() > key_index::SCAN_READS).then(|| KeyIndex::of(ns)); (Some(ns), own.as_ref()) }
            None => { self.tree.prepare_key_index(self.commit.commit_gen(), reads.len()); (None, self.tree.key_index_at(self.commit.commit_gen())) }
        };
        let now: Vec<Option<[f32; 4]>> = reads.iter().map(|r| self.layout_of_opt(nodes, index, &r.key)).collect();
        let now_placements = reads.iter().any(|r| r.key.starts_with(ANCHOR)).then(|| {
            reads.iter().map(|r| r.key.strip_prefix(ANCHOR).and_then(|k| self.anchor_placement_of_opt(nodes, index, k, pass.is_none()))).collect::<Vec<_>>()
        });
        let boxes = reads.iter().any(|r| r.key == SELECTION).then(|| match pass {
            Some((ns, ranges)) => self.selection_boxes_in(ns, ranges),
            None => self.selection_boxes(),
        });
        let field_boxes = reads.iter().any(|r| field_selection_read_key(&r.key).is_some())
            .then(|| nodes.map_or_else(|| self.field_selection_boxes_in_tree(), |ns| self.field_selection_boxes_in(ns)));
        let field_bounds = reads.iter().any(|r| field_selection_bounds_read_key(&r.key).is_some())
            .then(|| nodes.map_or_else(|| self.field_selection_bounds_in_tree(), |ns| self.field_selection_bounds_in(ns)));
        let touch_selection = reads.iter().any(|r| r.key == TOUCH_SELECTION).then(|| {
            match pass { Some((ns, ranges)) => self.touch_selection_snapshot_in(ns, Some(ranges)), None => self.touch_selection_snapshot_in_tree(None) }.map(Rc::new)
        });
        // The first commit's layout, checking rects the last launch read (`layout_seed`).
        let seed = self.seed_unchecked();
        let field_moved = field_boxes.as_ref().is_some_and(|now_fs| {
            self.commit.layout_seen.field_selection_changed_for_keys(
                now_fs,
                reads.iter().filter_map(|r| field_selection_read_key(&r.key)),
            )
        });
        let field_bounds_moved = field_bounds.as_ref().is_some_and(|now_fb| {
            self.commit.layout_seen.field_selection_bounds_changed_for_keys(
                now_fb,
                reads.iter().filter_map(|r| field_selection_bounds_read_key(&r.key)),
            )
        });
        let rects = &mut self.commit.layout_seen.rects;
        let moved = reads.iter().enumerate().position(|(idx, r)| {
            if is_field_selection_read_key(&r.key) {
                false
            } else if let Some(k) = r.key.strip_prefix(ANCHOR) {
                let p = now_placements.as_ref().and_then(|v| v[idx]);
                seen_placement(rects, k) != p
            } else {
                let rect = now[idx];
                rects.get(&r.key).is_none_or(|old| r.moved(*old, rect))
            }
        });
        let touch_moved = touch_selection.as_ref().is_some_and(|now_ts| {
            touch_selection_moved(rects.touch_selection.as_deref(), now_ts.as_deref())
        });
        let changed = moved.is_some()
            || boxes.as_ref().is_some_and(|b| boxes_moved(&rects.selection, b))
            || field_moved
            || field_bounds_moved
            || touch_moved;
        if commit && seed && moved.is_some() {
            for (r, rect) in reads.iter().zip(&now) {
                if r.key == SELECTION || r.key == TOUCH_SELECTION || r.key.starts_with(ANCHOR) || is_field_selection_read_key(&r.key) { continue; }
                let seeded = rects.get(&r.key).copied();
                if seeded.is_none_or(|old| r.moved(old, *rect)) { layout_seed::log_moved(&r.key, seeded, *rect); }
            }
        }
        // The once-a-frame check names the read for the scroll warning.
        #[cfg(debug_assertions)]
        if commit && !nodes_given && let Some(k) = moved { self.commit.watch.meter.read(&reads[k].key, reads[k].at); }
        let mut field_selection_updated = false;
        if commit && (changed || force) {
            if let Some(b) = boxes { rects.selection = b.into(); }
            if let Some(fs) = field_boxes {
                rects.field_selection = fs;
                field_selection_updated = true;
            }
            if let Some(fb) = field_bounds {
                set_field_selection_bounds(rects, fb);
            }
            if let Some(ts) = touch_selection { rects.touch_selection = ts; }
            for (idx, (r, rect)) in reads.iter().zip(now).enumerate() {
                if is_field_selection_read_key(&r.key) { continue; }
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
        if field_selection_updated {
            self.commit.layout_seen.note_field_selection_seen_updated();
        }
        self.commit.layout_seen.reads = reads;
        if commit && seed { self.seed_checked(!changed); }
        if commit && pass.is_none() && !self.commit.layout_seen.is_empty() { self.record_scroll_offsets(); }
        changed
    }

    /// Before a commit runs the view: what it is given for each key it read becomes the
    /// current rect, since it re-runs anyway. Cold keys retained from unmounted tabs keep their
    /// last settled rect or placement when absent from `self.tree.nodes`, so switching back to a
    /// resident tab sees its cached rect in Pass 1 and settles in one pass unless it moved.
    #[doc(hidden)] pub fn refresh_layout_seen(&mut self) {
        if !self.commit.layout_seen.is_empty() { self.record_scroll_offsets(); }
        self.commit
            .layout_seen
            .flush_cold_if_env_changed(self.viewport, self.env.scale);
        let has_field_sel = self
            .commit
            .layout_seen
            .reads
            .iter()
            .any(|r| field_selection_read_key(&r.key).is_some());
        let has_field_bounds = self
            .commit
            .layout_seen
            .reads
            .iter()
            .any(|r| field_selection_bounds_read_key(&r.key).is_some());
        let len = self.commit.layout_seen.rects.len()
            + self.commit.layout_seen.rects.placements.len();
        if len == 0 && !has_field_sel && !has_field_bounds {
            return;
        }
        if len > 0 {
            self.tree.prepare_key_index(self.commit.commit_gen(), len);
            let index = self.tree.key_index_at(self.commit.commit_gen());
            let mut rect_updates: Vec<(String, Option<[f32; 4]>)> = Vec::new();
            for (k, seen) in self.commit.layout_seen.rects.iter() {
                if k.as_str() == SELECTION || k.as_str() == TOUCH_SELECTION || field_selection_bounds_read_key(k).is_some() { continue; }
                let now = self.layout_of_tree(index, k);
                let in_last_reads = self.commit.layout_seen.is_rect_in_last_reads(k);
                if (now.is_some() || in_last_reads) && *seen != now {
                    rect_updates.push((k.clone(), now));
                }
            }
            if !rect_updates.is_empty() {
                let rects = &mut *self.commit.layout_seen.rects;
                for (k, rect) in rect_updates { if let Some(seen) = rects.get_mut(&k) { *seen = rect; } }
            }
            if !self.commit.layout_seen.rects.placements.is_empty() {
                let mut placement_updates: Vec<(String, Option<(crate::Side, crate::Align)>)> =
                    Vec::new();
                for (k, seen) in self.commit.layout_seen.rects.placements.iter() {
                    let now = self.anchor_placement_of_opt(None, index, k, true);
                    let in_last_reads = self.commit.layout_seen.is_placement_in_last_reads(k);
                    if (now.is_some() || in_last_reads) && *seen != now {
                        placement_updates.push((k.clone(), now));
                    }
                }
                if !placement_updates.is_empty() {
                    let placements = Rc::make_mut(&mut self.commit.layout_seen.rects.placements);
                    for (k, p) in placement_updates { if let Some(seen) = placements.get_mut(&k) { *seen = p; } }
                }
            }
            if self.commit.layout_seen.rects.contains_key(SELECTION) {
                self.commit.layout_seen.rects.selection = self.selection_boxes().into();
            }
            if self.commit.layout_seen.rects.contains_key(TOUCH_SELECTION) {
                let snap = self.touch_selection_snapshot_in_tree(None).map(Rc::new);
                self.commit.layout_seen.rects.touch_selection = snap;
            }
        }
        if has_field_sel {
            let fs = self.field_selection_boxes_in_tree();
            self.commit.layout_seen.rects.field_selection = fs;
            self.commit.layout_seen.note_field_selection_seen_updated();
        }
        if has_field_bounds {
            let fb = self.field_selection_bounds_in_tree();
            set_field_selection_bounds(&mut self.commit.layout_seen.rects, fb);
        }
    }

    /// Once a frame: whether a layout read moved, so the view re-runs. Scrolling reopens
    /// feedback first, so the first scroll frame after feedback stopped still checks.
    #[doc(hidden)] pub fn layout_reads_moved(&mut self) -> bool {
        if self.commit.layout_seen.is_empty() { return false; }
        if self.scrolling() { self.commit.step_feedback(FeedbackEvent::Reopened); }
        if self.selection_read_moved() || self.field_selection_read_moved() { self.commit.dirty = true; }
        self.layout_feedback_open() && self.layout_moved(None, None, false)
    }

    /// Re-measures `measured` while a layout read moved, at most [`PASSES`] times, then leaves
    /// the reads matching the final layout so a view that can't settle doesn't loop. Previously
    /// live keys not read in this commit transition to bounded cold retention rather than being
    /// discarded immediately, so switching back to a resident tab settles in one pass.
    #[doc(hidden)] pub fn settle_layout_reads(&mut self, app: &dyn ViewDriver, mut measured: Measured, tx: &Tx) -> Measured {
        if measured.layout_reads.is_empty() {
            self.commit.layout_seen.reads.clear(); self.commit.layout_seen.clear_scroll_offsets();
            if self.seed_unchecked() {
                self.seed_checked(true);
            }
            self.commit
                .layout_seen
                .finish_settle(self.viewport, self.env.scale);
            return measured;
        }
        let mut settled = false;
        for _ in 0..PASSES {
            let full = measured.in_place_retained.is_none();
            std::mem::swap(&mut self.commit.layout, &mut measured.layout); std::mem::swap(&mut self.tree.local_overrides, &mut measured.local_overrides); if full { std::mem::swap(&mut self.tree.root_origins, &mut measured.root_origins); }
            let moved = self.layout_moved(Some(std::mem::take(&mut measured.layout_reads)), Some((&measured.nodes, &measured.selection)), false);
            std::mem::swap(&mut self.commit.layout, &mut measured.layout); std::mem::swap(&mut self.tree.local_overrides, &mut measured.local_overrides); if full { std::mem::swap(&mut self.tree.root_origins, &mut measured.root_origins); }
            if !moved { settled = true; break; }
            self.discard_measured_for(measured, crate::memo::retained::RetainedFallbackReason::LayoutBoundsChanged);
            measured = without_layout_fallback(|| self.measure(app, tx));
        }
        if !settled { let full = measured.in_place_retained.is_none(); std::mem::swap(&mut self.commit.layout, &mut measured.layout); std::mem::swap(&mut self.tree.local_overrides, &mut measured.local_overrides); if full { std::mem::swap(&mut self.tree.root_origins, &mut measured.root_origins); } self.layout_moved(Some(std::mem::take(&mut measured.layout_reads)), Some((&measured.nodes, &measured.selection)), true); std::mem::swap(&mut self.commit.layout, &mut measured.layout); std::mem::swap(&mut self.tree.local_overrides, &mut measured.local_overrides); if full { std::mem::swap(&mut self.tree.root_origins, &mut measured.root_origins); } }
        self.record_scroll_offsets();
        self.commit
            .layout_seen
            .finish_settle(self.viewport, self.env.scale);
        measured
    }
}

impl LayoutSeen {
    #[inline]
    #[doc(hidden)] pub fn is_rect_in_last_reads(&self, key: &str) -> bool {
        matches!(
            self.rect_retention.get(key).map(|r| r.phase),
            Some(RetentionPhase::Live)
        )
    }

    #[inline]
    #[doc(hidden)] pub fn is_placement_in_last_reads(&self, key: &str) -> bool {
        matches!(
            self.placement_retention.get(key).map(|r| r.phase),
            Some(RetentionPhase::Live)
        )
    }

    /// Flushes retained cold entries when viewport or display scale changed since the last
    /// settled commit, leaving live entries intact so Pass 1 does not consume stale coordinates.
    #[doc(hidden)] pub fn flush_cold_if_env_changed(
        &mut self,
        viewport: (f32, f32),
        scale: f32,
    ) {
        let current = ColdLayoutEnv { viewport, scale };
        if self.settled_env.is_some_and(|env| env != current) {
            self.flush_cold();
        }
    }

    /// Updates explicit `Live`/`Cold` retention state after `settle_layout_reads`, transitioning
    /// previously-live keys to `Cold` (bounded by LRU caps), dropping unread launch-seed keys and
    /// stale keys after viewport/scale changes, and clearing transient selection caches.
    #[doc(hidden)] pub fn finish_settle(&mut self, viewport: (f32, f32), scale: f32) {
        let current_env = ColdLayoutEnv { viewport, scale };
        let env_changed = self.settled_env.is_some_and(|env| env != current_env);
        self.settled_env = Some(current_env);
        self.settle_seq = self.settle_seq.saturating_add(1);
        let seq = self.settle_seq;

        let mut has_selection = false;
        let mut has_field_selection = false;
        let mut has_field_selection_bounds = false;
        let mut has_touch_selection = false;
        for r in &self.reads {
            if field_selection_read_key(&r.key).is_some() {
                has_field_selection = true;
            } else if field_selection_bounds_read_key(&r.key).is_some() {
                has_field_selection_bounds = true;
            } else if r.key == SELECTION {
                has_selection = true;
            } else if r.key == TOUCH_SELECTION {
                has_touch_selection = true;
            } else if let Some(k) = r.key.strip_prefix(ANCHOR) {
                if self.rects.placements.contains_key(k) {
                    if let Some(slot) = self.placement_retention.get_mut(k) {
                        slot.last_read_commit = seq;
                        slot.phase = RetentionPhase::Live;
                    } else {
                        self.placement_retention.insert(
                            k.to_owned(),
                            LayoutKeyRetention {
                                last_read_commit: seq,
                                phase: RetentionPhase::Live,
                            },
                        );
                    }
                }
            } else if self.rects.contains_key(r.key.as_str()) {
                if let Some(slot) = self.rect_retention.get_mut(r.key.as_str()) {
                    slot.last_read_commit = seq;
                    slot.phase = RetentionPhase::Live;
                } else {
                    self.rect_retention.insert(
                        r.key.clone(),
                        LayoutKeyRetention {
                            last_read_commit: seq,
                            phase: RetentionPhase::Live,
                        },
                    );
                }
            }
        }

        if !has_selection {
            if self.rects.contains_key(SELECTION) {
                Rc::make_mut(&mut self.rects.rects).remove(SELECTION);
            }
            self.rects.selection = Rc::default();
        }
        if !has_field_selection {
            self.rects.field_selection = None;
            *self.field_selection_cache.get_mut() = None;
        } else if env_changed {
            self.drop_unshared_field_selection_cache();
        }
        if !has_field_selection_bounds {
            set_field_selection_bounds(&mut self.rects, None);
            *self.field_selection_bounds_cache.get_mut() = None;
        } else if env_changed {
            self.drop_field_selection_bounds_cache();
        }
        if !has_touch_selection {
            if self.rects.contains_key(TOUCH_SELECTION) {
                Rc::make_mut(&mut self.rects.rects).remove(TOUCH_SELECTION);
            }
            self.rects.touch_selection = None;
        }

        settle_retention_entries(
            &mut self.rects.rects,
            &mut self.rect_retention,
            &SettlePolicy { seq, env_changed, cap: COLD_LAYOUT_RECTS_CAP, skip_keys: &[SELECTION, TOUCH_SELECTION], skip_field_bounds: true },
        );
        settle_retention_entries(
            &mut self.rects.placements,
            &mut self.placement_retention,
            &SettlePolicy { seq, env_changed, cap: COLD_LAYOUT_PLACEMENTS_CAP, skip_keys: &[], skip_field_bounds: false },
        );
    }

    /// Stamps newly-cold entries once at commit end with `now_s`, matching `MemoCache` and
    /// `RecentVirtuals` so subsequent commits never extend expiry.
    #[doc(hidden)] pub fn stamp_pending_cold(&mut self, now_s: f64) {
        let stamp = ColdStamp::from_clock(now_s);
        for r in self.rect_retention.values_mut() {
            if let RetentionPhase::Cold { stamp: s } = &mut r.phase
                && *s == ColdStamp::Pending
            {
                *s = stamp;
            }
        }
        for r in self.placement_retention.values_mut() {
            if let RetentionPhase::Cold { stamp: s } = &mut r.phase
                && *s == ColdStamp::Pending
            {
                *s = stamp;
            }
        }
    }

    /// Expires cold layout entries aged `>= MemoCache::COLD_MAX_AGE_SECS` at `now_s` while keeping
    /// live entries intact.
    #[doc(hidden)] pub fn trim_unused(&mut self, now_s: f64) {
        remove_retained_keys(&mut self.rects.rects, drain_aged_cold_keys(&mut self.rect_retention, now_s));
        remove_retained_keys(&mut self.rects.placements, drain_aged_cold_keys(&mut self.placement_retention, now_s));
    }

    /// Drops all cold layout entries while preserving live reads for the currently mounted view.
    #[doc(hidden)] pub fn flush_cold(&mut self) {
        remove_retained_keys(&mut self.rects.rects, drain_cold_keys(&mut self.rect_retention));
        remove_retained_keys(&mut self.rects.placements, drain_cold_keys(&mut self.placement_retention));
        self.drop_unshared_field_selection_cache();
        self.drop_field_selection_bounds_cache();
    }

    /// Shrinks slack capacity across rect, placement, read, and retention tables without copying
    /// shared `Rc` maps unless their capacity actually exceeds the shrink threshold.
    #[doc(hidden)] pub fn shrink_tables(&mut self) {
        use crate::runtime::rest::shrink_map;
        if self.rects.capacity() > (self.rects.len().saturating_mul(2)).max(32) {
            shrink_map(&mut self.rects, 32);
        }
        if self.rects.placements.capacity()
            > (self.rects.placements.len().saturating_mul(2)).max(16)
        {
            shrink_map(Rc::make_mut(&mut self.rects.placements), 16);
        }
        shrink_map(&mut self.rect_retention, 32);
        shrink_map(&mut self.placement_retention, 16);
        let reads_cap = (self.reads.len().saturating_mul(2)).max(32);
        if self.reads.capacity() > reads_cap {
            self.reads.shrink_to(reads_cap);
        }
        self.drop_unshared_field_selection_cache();
        self.drop_field_selection_bounds_cache();
    }

    /// Estimates heap bytes retained by `LayoutSeen` rects, placements, reads, and retention state.
    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        let rects = self.rects.keys().fold(
            self.rects
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, Option<[f32; 4]>)>() + 1),
            |acc, k| acc.saturating_add(k.capacity()),
        );
        let placements = self.rects.placements.keys().fold(
            self.rects.placements.capacity().saturating_mul(
                std::mem::size_of::<(String, Option<(crate::Side, crate::Align)>)>() + 1,
            ),
            |acc, k| acc.saturating_add(k.capacity()),
        );
        let rect_ret = self.rect_retention.keys().fold(
            self.rect_retention
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, LayoutKeyRetention)>() + 1),
            |acc, k| acc.saturating_add(k.capacity()),
        );
        let placement_ret = self.placement_retention.keys().fold(
            self.placement_retention
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, LayoutKeyRetention)>() + 1),
            |acc, k| acc.saturating_add(k.capacity()),
        );
        let reads = self.reads.iter().fold(
            self.reads
                .capacity()
                .saturating_mul(std::mem::size_of::<LayoutRead>()),
            |acc, r| acc.saturating_add(r.key.capacity()),
        );
        let field_sel = self.rects.field_selection.as_ref().map_or(0, |(_, sb)| {
            sb.len().saturating_mul(std::mem::size_of::<[f32; 4]>())
        });
        let field_sel_cache = self
            .field_selection_cache
            .borrow()
            .as_ref()
            .map_or(0, |c| {
                let ranges = c
                    .displayed_ranges
                    .len()
                    .saturating_mul(std::mem::size_of::<(usize, usize)>());
                let shared = self
                    .rects
                    .field_selection
                    .as_ref()
                    .is_some_and(|(_, sb)| Rc::ptr_eq(sb, &c.boxes));
                if shared {
                    ranges
                } else {
                    ranges.saturating_add(
                        c.boxes.len().saturating_mul(std::mem::size_of::<[f32; 4]>()),
                    )
                }
            });
        rects
            .saturating_add(placements)
            .saturating_add(rect_ret)
            .saturating_add(placement_ret)
            .saturating_add(reads)
            .saturating_add(field_sel)
            .saturating_add(field_sel_cache)
            .saturating_add(self.field_selection_bounds_cache_bytes())
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn cold_rect_count(&self) -> usize {
        self.rect_retention
            .values()
            .filter(|r| r.phase.is_cold())
            .count()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn cold_placement_count(&self) -> usize {
        self.placement_retention
            .values()
            .filter(|r| r.phase.is_cold())
            .count()
    }
}

struct SettlePolicy<'a> {
    seq: u64,
    env_changed: bool,
    cap: usize,
    skip_keys: &'a [&'a str],
    skip_field_bounds: bool,
}

#[inline]
fn remove_retained_keys<V: Clone>(map: &mut Rc<HashMap<String, V>>, keys: Vec<String>) {
    if keys.is_empty() { return; }
    let m = Rc::make_mut(map);
    for k in keys { m.remove(&k); }
}

#[inline]
fn settle_retention_entries<V: Clone>(
    map: &mut Rc<HashMap<String, V>>,
    retention: &mut HashMap<String, LayoutKeyRetention>,
    policy: &SettlePolicy<'_>,
) {
    let drop_keys = {
        let mut keys = map.keys().map(String::as_str);
        collect_settle_drops(&mut keys, &|k: &str| map.contains_key(k), retention, policy)
    };
    remove_retained_keys(map, drop_keys);
}

#[inline(never)]
fn collect_settle_drops(
    keys: &mut dyn Iterator<Item = &str>,
    has_key: &dyn Fn(&str) -> bool,
    retention: &mut HashMap<String, LayoutKeyRetention>,
    policy: &SettlePolicy<'_>,
) -> Vec<String> {
    let mut drop_keys: Vec<String> = Vec::new();
    let mut cold_count = 0usize;
    for k in keys {
        if policy.skip_keys.contains(&k)
            || (policy.skip_field_bounds && field_selection_bounds_read_key(k).is_some())
        {
            continue;
        }
        match retention.get_mut(k) {
            Some(entry) if entry.last_read_commit == policy.seq && entry.phase == RetentionPhase::Live => {}
            Some(entry) if !policy.env_changed => {
                if !entry.phase.is_cold() {
                    entry.phase = RetentionPhase::new_cold();
                }
                cold_count += 1;
            }
            _ => drop_keys.push(k.to_owned()),
        }
    }
    retention.retain(|k, _| has_key(k.as_str()));
    if cold_count > policy.cap {
        let mut cold: Vec<(u64, String)> = retention
            .iter()
            .filter(|(_, r)| r.phase.is_cold())
            .map(|(k, r)| (r.last_read_commit, k.clone()))
            .collect();
        if cold.len() > policy.cap {
            let excess = cold.len() - policy.cap;
            rune_core::sort::small_sort_unstable_by(&mut cold, |a, b| a < b);
            for (_, k) in cold.into_iter().take(excess) {
                drop_keys.push(k);
            }
        }
    }
    for k in &drop_keys {
        retention.remove(k);
    }
    drop_keys
}

#[inline(never)]
fn drain_cold_keys(retention: &mut HashMap<String, LayoutKeyRetention>) -> Vec<String> {
    let mut drop_keys: Vec<String> = Vec::new();
    retention.retain(|k, r| {
        if r.phase.is_cold() {
            drop_keys.push(k.clone());
            false
        } else {
            true
        }
    });
    drop_keys
}

#[inline(never)]
fn drain_aged_cold_keys(
    retention: &mut HashMap<String, LayoutKeyRetention>,
    now_s: f64,
) -> Vec<String> {
    let mut drop_keys: Vec<String> = Vec::new();
    if !now_s.is_finite() || retention.is_empty() {
        return drop_keys;
    }
    retention.retain(|k, r| match &mut r.phase {
        RetentionPhase::Live => true,
        RetentionPhase::Cold { stamp } => match *stamp {
            ColdStamp::Pending => {
                *stamp = ColdStamp::At(now_s);
                true
            }
            ColdStamp::Unstamped => true,
            ColdStamp::At(cold_since_s) => {
                if crate::memo::MemoCache::cold_aged(
                    cold_since_s,
                    now_s,
                    crate::memo::MemoCache::COLD_MAX_AGE_SECS,
                ) {
                    drop_keys.push(k.clone());
                    false
                } else {
                    true
                }
            }
        },
    });
    drop_keys
}
