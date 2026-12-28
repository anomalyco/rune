//! 2D geometric arrow focus navigation (`El::directional_focus`).
//!
//! Unhandled arrow keys inside a `directional_focus` container move focus to the nearest reachable
//! focusable control in the pressed direction using laid-out/drawn geometry, while keeping every
//! control as a normal Tab stop.
use super::*;
use crate::edit::Key;

/// Tolerance in logical points for touching or subpixel-rounded edges along the travel axis.
const EDGE_EPS: f32 = 0.5;
/// Orthogonal gap weight so aligned candidates along the perpendicular band beat diagonal ones
/// without jumping across whole sections to reach a distant aligned control.
const CROSS_WEIGHT: f32 = 3.0;
/// Bounded penalty (in points) for partial or zero perpendicular-band overlap.
const OVERLAP_PENALTY: f32 = 2.0;
/// Bounded tie-breaker (strictly < 1 pt) preferring closer perpendicular-center alignment at
/// matching main-axis distance without overriding a nearer aligned row.
const CENTER_TIE_SCALE: f32 = 1.0;
/// Upper bound on consecutive non-focusable virtual rows (headers, dividers, disabled rows)
/// skipped in a single directional step so an all-disabled list never loops unboundedly.
const MAX_VIRTUAL_SKIP_ROWS: usize = 64;

enum VirtualStep {
    Found(usize),
    Exhausted { mutated: bool },
}

#[inline]
fn axis_target_shift(x: &crate::runtime::types::AxisScroll) -> f64 {
    let target = x.target();
    match x.flow {
        crate::el::Flow::Ltr => target,
        crate::el::Flow::Rtl => -target,
    }
}

#[inline]
fn shift_rect(r: [f32; 4], dx: f64, dy: f64) -> [f32; 4] {
    [
        (f64::from(r[0]) + dx) as f32,
        (f64::from(r[1]) + dy) as f32,
        (f64::from(r[2]) + dx) as f32,
        (f64::from(r[3]) + dy) as f32,
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FocusDir {
    Up,
    Down,
    Left,
    Right,
}

impl FocusDir {
    fn from_key(key: &Key) -> Option<Self> {
        match key {
            Key::Up => Some(Self::Up),
            Key::Down => Some(Self::Down),
            Key::Left => Some(Self::Left),
            Key::Right => Some(Self::Right),
            _ => None,
        }
    }

    fn is_forward(self) -> bool {
        matches!(self, Self::Down | Self::Right)
    }
}

/// Projects `[x0, y0, x1, y1]` into canonical `(main, cross)` intervals where `dir` always
/// points in the `+main` direction and `main[0] <= main[1]`, `cross[0] <= cross[1]`.
#[inline]
fn project(r: [f32; 4], dir: FocusDir) -> ([f32; 2], [f32; 2]) {
    match dir {
        FocusDir::Right => ([r[0], r[2]], [r[1], r[3]]),
        FocusDir::Left => ([-r[2], -r[0]], [r[1], r[3]]),
        FocusDir::Down => ([r[1], r[3]], [r[0], r[2]]),
        FocusDir::Up => ([-r[3], -r[1]], [r[0], r[2]]),
    }
}

/// Geometric score `(primary, main_center_dist)` for moving from `origin` to `cand` in `dir`,
/// or `None` when `cand` does not lie in `dir`. Lower scores win.
#[doc(hidden)] pub fn candidate_score(origin: [f32; 4], cand: [f32; 4], dir: FocusDir) -> Option<(f32, f32)> {
    let ([om0, om1], [oc0, oc1]) = project(origin, dir);
    let ([cm0, cm1], [cc0, cc1]) = project(cand, dir);
    if !(om1 > om0 && oc1 > oc0 && cm1 > cm0 && cc1 > cc0) {
        return None;
    }
    let om_mid = 0.5 * (om0 + om1);
    let cm_mid = 0.5 * (cm0 + cm1);
    if !(cm1 > om1 + EDGE_EPS && cm_mid > om_mid + EDGE_EPS) {
        return None;
    }
    let cross_overlap = (oc1.min(cc1) - oc0.max(cc0)).max(0.0);
    let cross_gap = if cc1 < oc0 {
        oc0 - cc1
    } else if cc0 > oc1 {
        cc0 - oc1
    } else {
        0.0
    };
    let disjoint_ahead = cm0 >= om1 - EDGE_EPS;
    let partial_ahead = cm0 > om0 + EDGE_EPS && (cross_overlap > 0.0 || (cm_mid - om_mid) > cross_gap);
    if !disjoint_ahead && !partial_ahead {
        return None;
    }

    let main_dist = (cm0 - om1).max(0.0);
    let main_center_dist = (cm_mid - om_mid).max(0.0);
    let oc_mid = 0.5 * (oc0 + oc1);
    let cc_mid = 0.5 * (cc0 + cc1);
    let cross_center_dist = (cc_mid - oc_mid).abs();

    let primary = main_dist.hypot(CROSS_WEIGHT * cross_gap);
    let min_cross = (oc1 - oc0).min(cc1 - cc0).max(1e-3);
    let overlap_ratio = (cross_overlap / min_cross).clamp(0.0, 1.0);
    let overlap_term = (1.0 - overlap_ratio) * OVERLAP_PENALTY;
    let center_term = CENTER_TIE_SCALE * (cross_center_dist / (cross_center_dist + 100.0));
    let score = primary + overlap_term + center_term;
    (score.is_finite() && main_center_dist.is_finite()).then_some((score, main_center_dist))
}

impl RuntimeCore {
    /// Remaining `[dx, dy]` translation (in window points) moving node `i` from its ancestors'
    /// current scroll offsets to where active scroll glides and wheel eases will come to rest.
    /// Sticky descendants skip the remaining delta of the nearest enclosing viewport on their
    /// pinned axis so pinned headers stay anchored while scrolled content settles underneath.
    fn scroll_rest_delta(&self, i: usize) -> [f64; 2] {
        if self.scroll.scrolls.is_empty() {
            return [0.0, 0.0];
        }
        let has_sticky = self.tree.has_sticky();
        let (mut dx, mut dy) = (0.0_f64, 0.0_f64);
        let (mut sticky_x, mut sticky_y) = (false, false);
        let mut node = self.tree.node(i);
        if has_sticky && let Some(st) = node.sticky.as_ref() {
            sticky_x = st.horizontal().is_some();
            sticky_y = st.vertical().is_some();
        }
        let mut up = node.parent().filter(|_| node.above.is_none());
        while let Some(p) = up {
            let pn = self.tree.node(p);
            if pn.scroll.is_some() && let Some(st) = self.scroll.scrolls.get(&pn.id) {
                if pn.scroll_axes.x() {
                    if sticky_x {
                        sticky_x = false;
                    } else {
                        let rem_x = axis_target_shift(&st.x) - st.x.shift();
                        if rem_x.is_finite() {
                            dx -= rem_x;
                        }
                    }
                }
                if pn.scroll_axes.y() {
                    if sticky_y {
                        sticky_y = false;
                    } else {
                        let rem_y = st.target_y() - st.offset;
                        if rem_y.is_finite() {
                            dy -= rem_y;
                        }
                    }
                }
            }
            if has_sticky && let Some(st) = pn.sticky.as_ref() {
                sticky_x |= st.horizontal().is_some();
                sticky_y |= st.vertical().is_some();
            }
            node = pn;
            up = node.parent().filter(|_| node.above.is_none());
        }
        [dx, dy]
    }

    /// Node `i`'s bounding box `[x0, y0, x1, y1]` in window points for directional navigation,
    /// projected to where active ancestor scroll glides will come to rest: drawn bounds (reflecting
    /// transforms and current scroll offsets) when available, falling back to laid-out target
    /// bounds before the first paint or when offscreen.
    fn directional_box(&self, i: usize) -> Option<[f32; 4]> {
        if self.tree.built && self.paint.drawn.len() == self.tree.slot_cap() {
            let d = self.paint.drawn[i];
            if d[2] > 0.0 && d[3] > 0.0 {
                let r = self.offset_rect_for_presented(i, [d[0], d[1], d[0] + d[2], d[1] + d[3]]);
                let [rx, ry] = self.scroll_rest_delta(i);
                return Some(shift_rect(r, rx, ry));
            }
            if !self.paint.seen().get(i).copied().unwrap_or(true)
                && self.paint.inh_scratch.get(i).is_some_and(|inh| inh.anchor_hidden())
            {
                return None;
            }
        }
        let t = self.target_box_in_window(i);
        if !(t[2] > t[0] && t[3] > t[1]) {
            return None;
        }
        let [sx, sy] = crate::runtime::motion::tracks::scrolling::scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, i);
        let [rx, ry] = self.scroll_rest_delta(i);
        Some(shift_rect(t, sx + rx, sy + ry))
    }

    /// Logical step (`+1` or `-1`) along a 1D virtual list (`virtual_rows` / `virtual_cols`) when
    /// `dir` matches its axis, or `None` for the cross axis and 2D grids.
    fn directional_virtual_scan_dir(
        &self,
        vl: usize,
        v: &crate::el::virtual_list::VirtualList,
        dir: FocusDir,
    ) -> Option<isize> {
        if v.is_grid() {
            return None;
        }
        if v.horizontal {
            let rtl = self.tree.node(vl).flow() == crate::el::Flow::Rtl;
            match dir {
                FocusDir::Right => Some(if rtl { -1 } else { 1 }),
                FocusDir::Left => Some(if rtl { 1 } else { -1 }),
                FocusDir::Up | FocusDir::Down => None,
            }
        } else {
            match dir {
                FocusDir::Down => Some(1),
                FocusDir::Up => Some(-1),
                FocusDir::Left | FocusDir::Right => None,
            }
        }
    }

    /// Logical item index in `v` whose direct row child of `vl` contains `node_idx`, stopping at
    /// `El::above` boundaries so lifted overlays do not step the list behind them.
    fn directional_virtual_row(
        &self,
        vl: usize,
        v: &crate::el::virtual_list::VirtualList,
        node_idx: usize,
    ) -> Option<usize> {
        let mut cur = node_idx;
        loop {
            let n = self.tree.node(cur);
            if n.above.is_some() {
                return None;
            }
            let p = n.parent()?;
            if p == vl {
                let key = n.key.as_deref()?;
                return v.index_of(key);
            }
            cur = p;
        }
    }

    /// Best reachable focusable node inside mounted virtual row `anchor`, preferring alignment
    /// with `origin_cross` (and the edge nearest the origin along `dir`).
    fn best_focusable_in_row(
        &self,
        anchor: usize,
        dir: FocusDir,
        origin_cross: Option<[f32; 2]>,
    ) -> Option<usize> {
        let anchor_present = self.tree.is_present(anchor);
        let mut best: Option<(usize, (f32, f32, f32))> = None;
        let mut fallback: Option<usize> = None;
        let mut cur = self.tree.walk_preorder_skip(anchor);
        while let Some(j) = cur.next() {
            if anchor_present && self.tree.is_exiting(j) {
                cur.skip_subtree(j);
                continue;
            }
            if !self.can_focus(j) {
                continue;
            }
            let Some(cand_box) = self.directional_box(j) else { continue };
            let Some([oc0, oc1]) = origin_cross else {
                if dir.is_forward() {
                    return Some(j);
                }
                fallback = Some(j);
                continue;
            };
            let ([cm0, cm1], [cc0, cc1]) = project(cand_box, dir);
            if !(cm1 > cm0 && cc1 > cc0) {
                continue;
            }
            let cross_gap = if cc1 < oc0 { oc0 - cc1 } else if cc0 > oc1 { cc0 - oc1 } else { 0.0 };
            let cross_center = (0.5 * (cc0 + cc1) - 0.5 * (oc0 + oc1)).abs();
            let key = (cross_gap, cm0, cross_center);
            let better = match best {
                None => true,
                Some((_, b)) => {
                    key.0
                        .total_cmp(&b.0)
                        .then_with(|| key.1.total_cmp(&b.1))
                        .then_with(|| key.2.total_cmp(&b.2))
                        == std::cmp::Ordering::Less
                }
            };
            if better {
                best = Some((j, key));
            }
        }
        best.map(|(j, _)| j).or(fallback)
    }

    /// Steps from `focused` along `dir` inside enclosing virtual list `list_path`, mounting and
    /// revealing the next unmounted row before callers consider candidates outside the list.
    fn step_virtual_directional(
        &mut self,
        app: &mut dyn AppDriver,
        list_path: &str,
        focused: usize,
        dir: FocusDir,
        origin_cross: Option<[f32; 2]>,
    ) -> VirtualStep {
        let Some(vl) = self.live(list_path) else {
            return VirtualStep::Exhausted { mutated: false };
        };
        let Some((scan_dir, cur_row, len)) = self.commit.virtuals.get(list_path).and_then(|v| {
            let scan_dir = self.directional_virtual_scan_dir(vl, v, dir)?;
            let cur_row = self.directional_virtual_row(vl, v, focused)?;
            Some((scan_dir, cur_row, v.logical_item_count()))
        }) else {
            return VirtualStep::Exhausted { mutated: false };
        };
        if let Some(found) = self.directional_candidate(vl, focused, dir) {
            let has_unmounted_gap = self.commit.virtuals.get(list_path).is_some_and(|v| {
                self.directional_virtual_row(vl, v, found).is_some_and(|found_row| {
                    let (lo, hi) = if cur_row < found_row {
                        (cur_row + 1, found_row)
                    } else {
                        (found_row + 1, cur_row)
                    };
                    (lo..hi).any(|idx| !v.is_mounted(idx))
                })
            });
            if !has_unmounted_gap {
                return VirtualStep::Found(found);
            }
        }
        let advance = |idx: usize, total: usize| -> Option<usize> {
            if scan_dir > 0 {
                (idx + 1 < total).then_some(idx + 1)
            } else {
                idx.checked_sub(1)
            }
        };
        let Some(mut cur) = advance(cur_row, len) else {
            return VirtualStep::Exhausted { mutated: false };
        };
        let mut mutated = false;
        for _ in 0..MAX_VIRTUAL_SKIP_ROWS {
            if self
                .commit
                .virtuals
                .get(list_path)
                .is_some_and(|v| v.has_unhydrated_prefix() && cur >= v.keys.len())
            {
                self.hydrate_virtual_prefix_to(app, list_path, cur.saturating_add(1));
                mutated = true;
            }
            let Some((total, row_key, mounted)) = self.commit.virtuals.get(list_path).and_then(|v| {
                let key = v.keys.get(cur)?.as_str().to_owned();
                Some((v.logical_item_count(), key, v.is_mounted(cur)))
            }) else {
                break;
            };
            let row_path = crate::runtime::commit::path::node_path(list_path, Some(&row_key), 0);
            if !mounted {
                mutated = true;
                self.reveal_row_resolved(
                    app,
                    &crate::runtime::ScrollReveal::for_focus(None, row_path.clone()),
                    true,
                    &[],
                    Some((list_path, &row_key)),
                );
                if !self.commit.virtuals.get(list_path).is_some_and(|v| {
                    v.index_of(&row_key).is_some_and(|idx| v.is_mounted(idx))
                }) {
                    self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
                }
            }
            let Some(anchor) = self.live(&row_path) else {
                break;
            };
            if let Some(target) = self.best_focusable_in_row(anchor, dir, origin_cross) {
                return VirtualStep::Found(target);
            }
            let Some(next) = advance(cur, total) else {
                break;
            };
            cur = next;
        }
        VirtualStep::Exhausted { mutated }
    }

    /// Best reachable focusable descendant of `scope` in `dir` from `origin`.
    fn directional_candidate(&self, scope: usize, origin: usize, dir: FocusDir) -> Option<usize> {
        let origin_box = self.directional_box(origin)?;
        let scope_present = self.tree.is_present(scope);
        let mut best: Option<(usize, (f32, f32))> = None;
        let mut cur = self.tree.walk_preorder_skip(scope);
        cur.next();
        while let Some(j) = cur.next() {
            if j == origin || (scope_present && self.tree.is_exiting(j)) {
                cur.skip_subtree(j);
                continue;
            }
            if !self.can_focus(j) || self.tree.contains_descendant(j, origin) {
                continue;
            }
            let Some(cand_box) = self.directional_box(j) else { continue };
            let Some(score) = candidate_score(origin_box, cand_box, dir) else { continue };
            let better = match best {
                None => true,
                Some((_, (bs, bm))) => {
                    score.0.total_cmp(&bs).then_with(|| score.1.total_cmp(&bm)) == std::cmp::Ordering::Less
                }
            };
            if better {
                best = Some((j, score));
            }
        }
        best.map(|(j, _)| j)
    }

    /// Opposite-edge wrap candidate inside `scope` when `directional_candidate` finds none and
    /// `scope` opted into `El::directional_focus_wrap(true)`.
    fn directional_wrap_candidate(&self, scope: usize, origin: usize, dir: FocusDir) -> Option<usize> {
        let origin_box = self.directional_box(origin)?;
        let (_, [oc0, oc1]) = project(origin_box, dir);
        let oc_mid = 0.5 * (oc0 + oc1);
        let scope_present = self.tree.is_present(scope);
        let mut best: Option<(usize, (f32, f32, f32))> = None;
        let mut cur = self.tree.walk_preorder_skip(scope);
        cur.next();
        while let Some(j) = cur.next() {
            if j == origin || (scope_present && self.tree.is_exiting(j)) {
                cur.skip_subtree(j);
                continue;
            }
            if !self.can_focus(j) || self.tree.contains_descendant(j, origin) {
                continue;
            }
            let Some(cand_box) = self.directional_box(j) else { continue };
            let ([cm0, cm1], [cc0, cc1]) = project(cand_box, dir);
            if !(cm1 > cm0 && cc1 > cc0) {
                continue;
            }
            let cross_gap = if cc1 < oc0 { oc0 - cc1 } else if cc0 > oc1 { cc0 - oc1 } else { 0.0 };
            let cross_center = (0.5 * (cc0 + cc1) - oc_mid).abs();
            let key = (cross_gap, cm0, cross_center);
            let better = match best {
                None => true,
                Some((_, b)) => {
                    key.0.total_cmp(&b.0).then_with(|| key.1.total_cmp(&b.1)).then_with(|| key.2.total_cmp(&b.2))
                        == std::cmp::Ordering::Less
                }
            };
            if better {
                best = Some((j, key));
            }
        }
        best.map(|(j, _)| j)
    }

    /// First (for Down/Right) or last (for Up/Left) reachable focusable descendant of a focused
    /// `directional_focus` container itself.
    fn directional_enter(&self, container: usize, dir: FocusDir) -> Option<usize> {
        let c_present = self.tree.is_present(container);
        let ok = |j: usize| {
            j != container
                && !(c_present && self.tree.is_exiting(j))
                && self.can_focus(j)
                && self.directional_box(j).is_some()
        };
        if dir.is_forward() {
            self.tree.walk_preorder(container).skip(1).find(|&j| ok(j))
        } else {
            crate::runtime::input::for_each_rev_preorder(&self.tree, container, |j| {
                if ok(j) {
                    std::ops::ControlFlow::Break(j)
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            })
        }
    }

    /// Moves focus geometrically inside the nearest enclosing `El::directional_focus` scope (or
    /// into a self-focused `directional_focus` container) when `ev` is an unmodified arrow key.
    /// Returns `false` without wrapping when no candidate exists in the pressed direction.
    #[doc(hidden)] pub fn directional_focus_key(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        focused: usize,
        layer_scope: Option<usize>,
        tx: &mut Tx,
    ) -> bool {
        let Some(dir) = FocusDir::from_key(&ev.key) else { return false };
        let mut focused = focused;
        let mut layer_scope = layer_scope;
        let has_virtuals = !self.commit.virtuals.is_empty();
        let mut pending_vls: Vec<String> = Vec::new();
        let mut origin_cross: Option<Option<[f32; 2]>> = None;
        let mut target = None;
        let mut anc = self.tree.node(focused).parent();
        while let Some(mut scope) = anc {
            if !self.allowed(scope)
                || self.subtree_exiting(scope)
                || layer_scope.is_some_and(|l| !self.node_inside_layer(scope, l))
            {
                break;
            }
            if has_virtuals && self.tree.node(scope).virtual_list() {
                let path = self.tree.node(scope).path.as_str();
                if self
                    .commit
                    .virtuals
                    .get(path)
                    .is_some_and(|v| self.directional_virtual_scan_dir(scope, v, dir).is_some())
                {
                    pending_vls.push(path.to_owned());
                }
            }
            if self.tree.node(scope).focus.directional {
                if !pending_vls.is_empty() {
                    let cross = *origin_cross
                        .get_or_insert_with(|| self.directional_box(focused).map(|b| project(b, dir).1));
                    let focused_path = self.tree.node(focused).path.to_string();
                    let scope_path = self.tree.node(scope).path.to_string();
                    let layer_path = layer_scope.map(|l| self.tree.node(l).path.to_string());
                    for list_path in pending_vls.drain(..) {
                        match self.step_virtual_directional(app, &list_path, focused, dir, cross) {
                            VirtualStep::Found(found) => {
                                self.focus_and_reveal_links(app, found, !dir.is_forward(), tx);
                                return true;
                            }
                            VirtualStep::Exhausted { mutated: true } => {
                                let Some(nf) = self.live(&focused_path) else { return false };
                                let Some(ns) = self.live(&scope_path) else { return false };
                                if let Some(lp) = layer_path.as_deref() {
                                    let Some(nl) = self.live(lp) else { return false };
                                    layer_scope = Some(nl);
                                }
                                focused = nf;
                                scope = ns;
                            }
                            VirtualStep::Exhausted { mutated: false } => {}
                        }
                    }
                }
                if let Some(found) = self.directional_candidate(scope, focused, dir).or_else(|| {
                    self.tree.node(scope)
                        .focus_extra()
                        .is_some_and(|f| f.directional_wrap)
                        .then(|| self.directional_wrap_candidate(scope, focused, dir))
                        .flatten()
                }) {
                    target = Some(found);
                    break;
                }
            }
            if self.is_active_modal(scope) {
                break;
            }
            anc = self.tree.node(scope).parent();
        }
        if target.is_none() && self.tree.node(focused).focus.directional {
            target = self.directional_enter(focused, dir);
        }
        let Some(target) = target else { return false };
        self.focus_and_reveal_links(app, target, !dir.is_forward(), tx);
        true
    }

    /// Enters a reachable `El::directional_focus` scope when nothing currently has focus and an
    /// unmodified arrow key arrives (such as a cold-launch D-pad press on Android TV).
    ///
    /// Respects active modal traps, `El::inert`, disabled/hidden/zero-size nodes, and
    /// `layer_scope`. Prefers an `El::autofocus` descendant inside a directional scope when
    /// present; otherwise focuses the first reachable focusable descendant on `Down`/`Right` and
    /// the last on `Up`/`Left`.
    #[doc(hidden)] pub fn directional_focus_enter_unfocused(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        layer_scope: Option<usize>,
        tx: &mut Tx,
    ) -> bool {
        let Some(dir) = FocusDir::from_key(&ev.key) else { return false };
        let trap_modal = self.modal_tab_scope();
        let in_directional_scope = |j: usize| -> bool {
            let mut anc = self.tree.parent_of(j);
            while let Some(scope) = anc {
                if !self.allowed(scope)
                    || self.subtree_exiting(scope)
                    || layer_scope.is_some_and(|l| !self.node_inside_layer(scope, l))
                {
                    return false;
                }
                if self.tree.node(scope).focus.directional {
                    return true;
                }
                if self.is_active_modal(scope) {
                    return false;
                }
                anc = self.tree.parent_of(scope);
            }
            false
        };
        let mut first: Option<usize> = None;
        let mut last: Option<usize> = None;
        let mut autofocus: Option<usize> = None;
        let mut visit = |j: usize| {
            if !self.can_focus(j)
                || trap_modal.is_some_and(|m| !self.modal_own_member(m, j))
                || layer_scope.is_some_and(|l| !self.node_inside_layer(j, l))
                || self.directional_box(j).is_none()
                || !in_directional_scope(j)
            {
                return;
            }
            if first.is_none() {
                first = Some(j);
            }
            last = Some(j);
            if autofocus.is_none() && self.tree.node(j).focus.autofocus {
                autofocus = Some(j);
            }
        };
        if let Some(m) = trap_modal {
            let _: Option<std::convert::Infallible> = self.for_each_modal_own_present(m, |j| {
                visit(j);
                std::ops::ControlFlow::Continue(())
            });
        } else {
            for j in self.tree.walk_present() {
                visit(j);
            }
        }
        let target = autofocus.or(if dir.is_forward() { first } else { last });
        let Some(target) = target else { return false };
        self.focus_and_reveal_links(app, target, !dir.is_forward(), tx);
        true
    }
}
