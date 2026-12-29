//! `Tx::live_only` skip accounting and debug stale-view checks.
use super::*;

/// Seconds after a commit before debug builds check a `Tx::live_only` event (`skip_view`).
#[cfg(debug_assertions)]
const LIVE_ONLY_CHECK: f64 = 0.25;

impl RuntimeCore {
    /// Events whose handler called [`Tx::live_only`] and so didn't re-run the view, since the
    /// runtime started.
    pub fn live_only_events(&self) -> u64 {
        self.frame.live_only_skips
    }

    /// Whether debug builds check `Tx::live_only` handlers (on by default): a live-only event
    /// a quarter second or more after the last commit still commits, and Rune warns when the
    /// view built something else. A test counting commits turns it off. Release builds never
    /// check.
    pub fn check_live_only(&mut self, on: bool) {
        #[cfg(debug_assertions)]
        { self.frame.live_only_check = on; }
        let _ = on;
    }

    /// The stale-view warnings debug builds have printed for `Tx::live_only` handlers, each
    /// naming the element and property that differed, so a test can assert there are none.
    /// Always empty in release builds.
    pub fn live_only_warnings(&self) -> &[String] {
        #[cfg(debug_assertions)]
        { self.frame.live_only_warnings() }
        #[cfg(not(debug_assertions))]
        { &[] }
    }

    /// An event whose handler called `Tx::live_only`: false, so it doesn't commit, while this
    /// frame still latches the live values it set. Debug builds check one such event a quarter
    /// second after the last commit by committing anyway (true) and comparing what it built.
    #[doc(hidden)] pub fn skip_view(&mut self, label: impl std::fmt::Display) -> bool {
        #[cfg(debug_assertions)]
        if self.frame.live_only_check && self.clock - self.commit.last_commit_clock() >= LIVE_ONLY_CHECK {
            if self.frame.live_check.is_none() { self.frame.live_check = Some((label.to_string(), self.view_print())); }
            self.frame.live_checks += 1;
            if self.frame.has_live_subscriptions() { self.frame.live.set(); }
            return true;
        }
        let _ = label;
        self.frame.live_only_skips += 1;
        if self.frame.has_live_subscriptions() { self.frame.live.set(); }
        false
    }

    /// Whether the commit about to run is a live-only check's, which builds what skipping it
    /// would have left on screen, so virtual lists keep their mounted rows.
    #[doc(hidden)] pub fn checking_live_only(&self) -> bool {
        #[cfg(debug_assertions)]
        { self.frame.live_check.is_some() }
        #[cfg(not(debug_assertions))]
        { false }
    }

    /// Scroll-current layout target rects and check modes for [`Self::view_print`] when any
    /// anchored overlay exists, mirroring `Measurement::place`, `place_deferred`, `place_span_y`,
    /// and `fit_anchored` without mutating `self`. Returns `None` on the zero-allocation fast path
    /// when no node carries `El::above` / `El::anchored`.
    #[cfg(debug_assertions)]
    fn live_check_targets(&self) -> Option<(Vec<[f32; 4]>, Vec<TargetMode>)> {
        if !self.tree.walk_nodes().any(|(_, n)| n.above.is_some()) {
            return None;
        }
        let cap = self.tree.slot_cap();
        let g = self.geom();
        let mut rects: Vec<[f32; 4]> = (0..cap)
            .map(|i| self.tree.get_node(i).map_or([0.0; 4], |n| g.target_of(n, g.origin(i))))
            .collect();
        let mut modes = vec![TargetMode::Exact; cap];
        let inset_win = self.anchor_window_bounds(false);
        let mut deferred: Vec<(usize, Option<usize>, Option<usize>)> = Vec::new();
        let mut deferred_roots: HashSet<usize> = HashSet::default();
        let mut span_y: Vec<usize> = Vec::new();
        for (i, ni) in self.tree.walk_nodes() {
            if ni.deferred_offscreen() {
                continue;
            }
            if ni.cold.get().is_some_and(|c| c.span_y_of.is_some()) {
                span_y.push(i);
            }
            let Some(a) = ni.above.as_ref() else { continue };
            let target = if a.rect.is_some() {
                a.explicit_target().map(|_| None)
            } else {
                anchor::anchor_index_tree(&self.tree, i, a).map(Some)
            };
            let Some(j) = target else {
                set_live_check_anchor_target(&self.tree, self.geom(), &mut rects, &mut modes, i, [0.0; 4], TargetMode::Exact);
                continue;
            };
            let b = anchor::boundary_index_tree(&self.tree, i);
            let ready = j.is_none_or(|j| j < i)
                && b.is_none_or(|b| b < i)
                && !anchor::layout::deferred::has_ancestor_in_tree(&self.tree, &deferred_roots, i, None)
                && !anchor::layout::deferred::has_deferred_dep_tree(&self.tree, &deferred_roots, i, j, b);
            if ready {
                let (placed, mode) = self.place_live_check_anchor(&rects, &modes, i, a, j, b, inset_win);
                set_live_check_anchor_target(&self.tree, self.geom(), &mut rects, &mut modes, i, placed, mode);
            } else {
                deferred.push((i, j, b));
                deferred_roots.insert(i);
            }
        }
        let (mut remaining, mut next) = (deferred, Vec::new());
        while !remaining.is_empty() {
            next.clear();
            let mut progressed = false;
            for &(i, j, b) in &remaining {
                if anchor::layout::deferred::has_deferred_dep_tree(&self.tree, &deferred_roots, i, j, b) {
                    next.push((i, j, b));
                    continue;
                }
                let Some(a) = self.tree.node(i).above.as_ref() else { continue };
                let (placed, mode) = self.place_live_check_anchor(&rects, &modes, i, a, j, b, inset_win);
                set_live_check_anchor_target(&self.tree, self.geom(), &mut rects, &mut modes, i, placed, mode);
                progressed = true;
            }
            if !progressed {
                for &(i, _, _) in &next {
                    rects[i] = [0.0; 4];
                }
                break;
            }
            if next.is_empty() {
                break;
            }
            deferred_roots.clear();
            deferred_roots.extend(next.iter().map(|&(k, _, _)| k));
            std::mem::swap(&mut remaining, &mut next);
        }
        for i in span_y {
            apply_live_check_span_y(&self.tree, self.geom(), &mut rects, &mut modes, i);
        }
        Some((rects, modes))
    }

    /// Scroll-current layout rect and [`TargetMode`] for anchored overlay `i`: reclamped
    /// `anchored_fit` / `anchored_rect_fit` subtrees are `Omitted`, non-fit siblings anchored to
    /// or bounded by them are `SizeOnly` (so position shifts from reclamping never false-warn
    /// while size mutations still fire), and all other overlays stay `Exact`.
    #[cfg(debug_assertions)]
    #[allow(clippy::too_many_arguments)]
    fn place_live_check_anchor(
        &self,
        rects: &[[f32; 4]],
        modes: &[TargetMode],
        i: usize,
        a: &crate::el::Anchor,
        j: Option<usize>,
        b: Option<usize>,
        inset_win: [f32; 4],
    ) -> ([f32; 4], TargetMode) {
        let win = if a.backdrop { [0.0, 0.0, self.viewport.0, self.viewport.1] } else { inset_win };
        let target = match j {
            Some(j) => self.live_check_target_rect(rects, j, inset_win),
            None => match a.explicit_target() {
                Some(t) => t,
                None => return ([0.0; 4], TargetMode::Exact),
            },
        };
        let bounds = self.live_check_anchor_bounds(rects, b, j.is_none(), win);
        let mut fit_clamped = a.fit
            && self.commit.reuse.above_fit_styles.iter().any(|&(idx, _)| idx == i);
        if a.fit && !fit_clamped {
            let (fit_target, k) = if let Some(j) = j {
                let k = anchor::inherited_zoom_tree(&self.tree, i, &|m: &Node| m.static_scale).max(anchor::MIN_ZOOM);
                let zt = if k == 1.0 { target } else { self.live_check_zoomed_rect(rects, j, target, inset_win) };
                (zt, k)
            } else {
                (target, 1.0)
            };
            let fit_bounds = self.live_check_anchor_bounds(rects, b, true, win);
            let zoomed;
            let fa = if k == 1.0 { a } else { zoomed = anchor::zoomed_gap(a, k); &zoomed };
            let vertical = matches!(fa.side, crate::el::Side::Top | crate::el::Side::Bottom);
            let (nw, nh) = self.node_size(self.tree.node(i)); let (main_len, cross_len) = if vertical { (nh, nw) } else { (nw, nh) };
            fit_clamped = anchor::fit::fit_bound(fa, fit_target, main_len * k, fit_bounds).is_some()
                || anchor::fit::cross_fit_bound(fa, cross_len * k, fit_bounds).is_some();
        }
        let dep_uncertain = j.is_some_and(|j| modes[j] != TargetMode::Exact)
            || b.is_some_and(|b| modes[b] != TargetMode::Exact);
        let mode = if fit_clamped || (a.fit && dep_uncertain) {
            TargetMode::Omitted
        } else if dep_uncertain {
            TargetMode::SizeOnly
        } else {
            TargetMode::Exact
        };
        let (w, h) = self.node_size(self.tree.node(i));
        let (x, y, _, _) = anchor::anchor_position(a, target, (w, h), bounds);
        ([x, y, x + w, y + h], mode)
    }

    /// Scroll-current target rect for node `j`, accounting for already-recomputed ancestor `above`
    /// deltas in `rects`.
    #[cfg(debug_assertions)]
    fn live_check_target_rect(&self, rects: &[[f32; 4]], j: usize, win: [f32; 4]) -> [f32; 4] {
        if let Some(t) = self.live_check_recomputed_target(rects, j) {
            return t;
        }
        sticky::anchored_target_tree(&self.tree, self.geom(), &self.scroll.scrolls, &self.commit.virtuals, j, self.viewport, win)
    }

    /// Scroll-current rect for `idx` when `idx` sits inside an already-placed `above` subtree with
    /// no sticky descendants under that `above` root, matching `Measurement::place` bit-for-bit.
    #[cfg(debug_assertions)]
    fn live_check_recomputed_target(&self, rects: &[[f32; 4]], idx: usize) -> Option<[f32; 4]> {
        let has_above_anc = std::iter::successors(Some(idx), |&p| self.tree.parent_of(p))
            .any(|p| self.tree.node(p).above.is_some());
        if !has_above_anc {
            return None;
        }
        let has_sticky = std::iter::successors(Some(idx), |&p| {
            self.tree.parent_of(p).filter(|_| self.tree.node(p).above.is_none())
        })
        .any(|a| self.tree.node(a).sticky.is_some());
        if has_sticky {
            return None;
        }
        let raw = rects[idx];
        let [sx, sy] = super::tracks::scrolling::scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, idx);
        Some([
            (f64::from(raw[0]) + sx) as f32,
            (f64::from(raw[1]) + sy) as f32,
            (f64::from(raw[2]) + sx) as f32,
            (f64::from(raw[3]) + sy) as f32,
        ])
    }

    /// Scroll-current rect `t` of node `idx` after its ancestors' static scales (mirroring
    /// `anchor::zoomed_rect`), reading scroll-current `rects` through moving `above` ancestors.
    #[cfg(debug_assertions)]
    fn live_check_zoomed_rect(&self, rects: &[[f32; 4]], idx: usize, t: [f32; 4], win: [f32; 4]) -> [f32; 4] {
        let mut has_scale = false;
        let mut at = self.tree.parent_of(idx);
        while let Some(p) = at {
            let n = self.tree.node(p);
            let scale = n.static_scale * anchor::inherited_zoom_tree(&self.tree, p, &|m: &Node| m.static_scale);
            if (scale - 1.0).abs() > 1e-5 {
                has_scale = true;
                break;
            }
            if n.above.is_some() {
                break;
            }
            at = n.parent();
        }
        if !has_scale {
            return t;
        }
        let mut chain = Vec::new();
        let mut at = self.tree.parent_of(idx);
        while let Some(p) = at {
            chain.push(p);
            let n = self.tree.node(p);
            if n.above.is_some() {
                break;
            }
            at = n.parent();
        }
        let (mut k, mut from, mut to) = (1.0f32, [0.0f32; 2], [0.0f32; 2]);
        for &p in chain.iter().rev() {
            let n = self.tree.node(p);
            let scale = n.static_scale * anchor::inherited_zoom_tree(&self.tree, p, &|m: &Node| m.static_scale);
            if (scale - 1.0).abs() <= 1e-5 {
                continue;
            }
            let pr = self.live_check_target_rect(rects, p, win);
            let [ox, oy] = match (n.above.is_some(), n.vis.origin) {
                (true, _) => [0.0, 0.0],
                (false, Some(o)) => o,
                (false, None) => [0.5, 0.5],
            };
            let pivot = [pr[0] + ox * (pr[2] - pr[0]), pr[1] + oy * (pr[3] - pr[1])];
            to = [to[0] + (pivot[0] - from[0]) * k, to[1] + (pivot[1] - from[1]) * k];
            from = pivot;
            k *= scale;
        }
        [to[0] + (t[0] - from[0]) * k, to[1] + (t[1] - from[1]) * k, to[0] + (t[2] - from[0]) * k, to[1] + (t[3] - from[1]) * k]
    }

    /// Scroll-current boundary rect for optional boundary node `b`, intersected with `win`,
    /// reading recomputed `rects` for both keyed and explicit-rect (`zoomed`) overlays.
    #[cfg(debug_assertions)]
    fn live_check_anchor_bounds(&self, rects: &[[f32; 4]], b: Option<usize>, zoomed: bool, win: [f32; 4]) -> [f32; 4] {
        let Some(b) = b else { return win };
        let t = self.live_check_target_rect(rects, b, win);
        let mut r = if zoomed { self.live_check_zoomed_rect(rects, b, t, win) } else { t };
        if zoomed {
            let own = self.tree.node(b).static_scale;
            if (own - 1.0).abs() > 1e-5 {
                let [ox, oy] = self.tree.node(b).vis.origin.unwrap_or([0.5, 0.5]);
                let (px, py) = (r[0] + ox * (r[2] - r[0]), r[1] + oy * (r[3] - r[1]));
                r = [px + (r[0] - px) * own, py + (r[1] - py) * own, px + (r[2] - px) * own, py + (r[3] - py) * own];
            }
        }
        let x0 = r[0].clamp(win[0], win[2]);
        let y0 = r[1].clamp(win[1], win[3]);
        let x1 = r[2].clamp(x0, win[2]);
        let y1 = r[3].clamp(y0, win[3]);
        [x0, y0, x1, y1]
    }

    /// What the last commit built: each element's path, layout, colours and text. Live values
    /// are left out, since a commit rebuilds them from the view and the next latch sets them.
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub fn view_print(&self) -> ViewPrint {
        let targets = self.live_check_targets();
        ViewPrint(self.tree.walk_nodes()
            // Retained exits can disappear between commits without a model change.
            .filter(|(_, n)| !self.is_exiting(n.id))
            .map(|(i, n)| {
                let live = super::paint_tracks::live_colors(n);
                let mut text = n.text().cloned();
                if live.text && let Some(t) = &mut text { t.color = Color::TRANSPARENT; }
                let input_text = n.text_spec()
                    .filter(|t| t.is_input_plain_content() && !t.redacted)
                    .and_then(|_| n.input.as_deref().map(|i| i.edit.text.clone()));
                let rect = targets.as_ref().map_or_else(|| self.node_target(i), |(rects, _)| rects[i]);
                let size = if n.deferred_offscreen() || rect == [0.0; 4] {
                    [0.0, 0.0]
                } else {
                    { let (w, h) = self.node_size(n); [w, h] }
                };
                let target = targets.as_ref().map_or(TargetCheck::Exact(rect), |(_, modes)| match modes[i] {
                    TargetMode::Exact => TargetCheck::Exact(rect),
                    TargetMode::SizeOnly => TargetCheck::SizeOnly(size),
                    TargetMode::Omitted => TargetCheck::Omitted,
                });
                NodePrint {
                    path: n.path.to_string(),
                    target,
                    size,
                    fill: (!live.fill).then_some(n.vis.fill),
                    border: (if live.border { Color::TRANSPARENT } else { n.vis.border() }, n.vis.border_width()),
                    opacity: n.vis.opacity,
                    radius: n.vis.radii(),
                    text,
                    input_text,
                }
            })
            .collect())
    }

    /// After the commit a live-only check forced: warn when the view built something else, as
    /// it does when the handler changed state the view reads. Names the first element that
    /// differs and what about it, once per handler, element and property.
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub fn compare_live_check(&mut self, check: Option<(String, ViewPrint)>) {
        let Some((handler, before)) = check else { return };
        let Some(d) = before.first_difference(&self.view_print()) else { return };
        use std::fmt::Write as _;
        let mut warning = format!(
            "rune: {handler} called Tx::live_only, but the view built something else after it: {} of {:?}",
            d.what, d.path
        );
        if self.frame.live_only_warnings.iter().any(|w| w.starts_with(&warning)) { return; }
        if let Some((was, now)) = d.values {
            write!(&mut warning, " went from {was} to {now}").ok();
        }
        warning.push_str(
            ". The handler may have changed state the view reads, which stays stale until another event \
             commits. Set only Live values in a live-only handler; for a time-dependent view, disable this heuristic \
             with check_live_only(false).",
        );
        eprintln!("{warning}");
        self.frame.live_only_warnings.push(warning);
    }
}

/// Propagates updated `(px, py)` from `root` into all non-`above` descendants using stored
/// post-RTL `Node::local` coordinates (mirroring `Measurement::place` / `place_deferred` to 0 ULP).
#[cfg(debug_assertions)]
fn propagate_live_check_subtree(tree: &types::TreeState, geom: types::NodeGeom<'_>, rects: &mut [[f32; 4]], root: usize) {
    let root_present = tree.is_present(root);
    let mut cur = tree.walk_preorder_skip(root);
    cur.next();
    while let Some(c) = cur.next() {
        let node = tree.node(c);
        let elided = geom.target_of(node, geom.origin(c)) == [0.0; 4]
            && node.parent().is_some_and(|p| tree.node(p).text().is_some_and(|t| !t.cold.inline_boxes.is_empty() || !t.cold.line_widgets.is_empty()));
        if (root_present && tree.is_exiting(c)) || node.above.is_some() || elided {
            cur.skip_subtree(c);
            continue;
        }
        let p = node.parent().unwrap();
        let (px, py) = (rects[p][0], rects[p][1]);
        rects[c] = if node.deferred_offscreen() {
            [px, py, px, py]
        } else {
            let l = geom.local_with_parent(node, Some(tree.node(p)));
            [px + l.x, py + l.y, px + l.x + l.w, py + l.y + l.h]
        };
    }
}

/// Marks `root` and its own non-`above` descendants with `mode` in `modes`.
#[cfg(debug_assertions)]
fn mark_live_check_mode_subtree(tree: &types::TreeState, modes: &mut [TargetMode], root: usize, mode: TargetMode) {
    modes[root] = mode;
    let root_present = tree.is_present(root);
    let mut cur = tree.walk_preorder_skip(root);
    cur.next();
    while let Some(c) = cur.next() {
        if (root_present && tree.is_exiting(c)) || tree.node(c).above.is_some() {
            cur.skip_subtree(c);
            continue;
        }
        modes[c] = mode;
    }
}

/// Writes `placed` into `rects[root]`, propagates into non-`above` descendants whenever `root`
/// moved, and marks `root`'s own non-`above` subtree in `modes` when non-`Exact`.
#[cfg(debug_assertions)]
fn set_live_check_anchor_target(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    rects: &mut [[f32; 4]],
    modes: &mut [TargetMode],
    root: usize,
    placed: [f32; 4],
    mode: TargetMode,
) {
    rects[root] = placed;
    if bits(&placed) != bits(&geom.target_of(tree.node(root), geom.origin(root))) {
        propagate_live_check_subtree(tree, geom, rects, root);
    }
    if mode != TargetMode::Exact {
        mark_live_check_mode_subtree(tree, modes, root, mode);
    }
}

/// Re-applies `El::span_y_of` vertical alignment on `rects` after anchored overlays move,
/// unconditionally normalizing descendants from `(px, py) + Node::local` in both `before` and
/// `after` snapshots so fractional moves stay bit-identical regardless of `orig_y`.
#[cfg(debug_assertions)]
fn apply_live_check_span_y(tree: &types::TreeState, geom: types::NodeGeom<'_>, rects: &mut [[f32; 4]], modes: &mut [TargetMode], i: usize) {
    let Some(parent) = tree.parent_of(i) else { return };
    let Some(key) = tree.node(i).cold.get().and_then(|c| c.span_y_of.as_deref()) else { return };
    let parent_present = tree.is_present(parent);
    let mut found = None;
    let mut cur = tree.walk_preorder_skip(parent);
    cur.next();
    while let Some(j) = cur.next() {
        if j == i || (parent_present && tree.is_exiting(j)) {
            cur.skip_subtree(j);
            continue;
        }
        if tree.node(j).key.as_deref() == Some(key) {
            found = Some(j);
            break;
        }
    }
    let Some(j) = found else { return };
    let y0 = rects[j][1];
    let h = (rects[j][3] - y0).max(0.0);
    rects[i][1] = y0;
    rects[i][3] = y0 + h;
    propagate_live_check_subtree(tree, geom, rects, i);
    if modes[j] != TargetMode::Exact && modes[i] != TargetMode::Omitted {
        mark_live_check_mode_subtree(tree, modes, i, modes[j]);
    }
}

/// What a commit built, node by node, taken only while a live-only check runs.
#[cfg(debug_assertions)]
#[doc(hidden)] pub struct ViewPrint(Vec<NodePrint>);

#[cfg(debug_assertions)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetMode {
    Exact,
    SizeOnly,
    Omitted,
}

#[cfg(debug_assertions)]
#[derive(Clone, Copy)]
enum TargetCheck {
    Exact([f32; 4]),
    SizeOnly([f32; 2]),
    Omitted,
}

#[cfg(debug_assertions)]
struct NodePrint {
    path: String,
    target: TargetCheck,
    size: [f32; 2],
    /// `None` while a `Live` sets it.
    fill: Option<Color>,
    border: (Color, f32),
    opacity: f32,
    radius: [f32; 4],
    text: Option<crate::cold::SharedBox<TextSpec>>,
    input_text: Option<String>,
}

/// The first element whose build differs: what differs, and the two values where they're short.
#[cfg(debug_assertions)]
#[derive(Debug, PartialEq)]
#[doc(hidden)] pub struct Difference {
    pub path: String,
    pub what: &'static str,
    pub values: Option<(String, String)>,
}

#[cfg(debug_assertions)]
impl ViewPrint {
    #[doc(hidden)] pub fn first_difference(&self, after: &ViewPrint) -> Option<Difference> {
        let (a, b) = (&self.0, &after.0);
        let has = |list: &[NodePrint], path: &str| list.iter().any(|n| n.path == path);
        let node = |what, path: &str| Difference { path: path.to_owned(), what, values: None };
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            let (x, y) = (&a[i], &b[j]);
            if x.path == y.path {
                if let Some(d) = x.difference(y) { return Some(d); }
                i += 1;
                j += 1;
            } else if !has(b, &x.path) {
                return Some(node("removed element", &x.path));
            } else if !has(a, &y.path) {
                return Some(node("added element", &y.path));
            } else {
                return Some(node("order", &x.path));
            }
        }
        a.get(i).map(|x| node("removed element", &x.path)).or_else(|| b.get(j).map(|y| node("added element", &y.path)))
    }
}

/// A property's hash, comparing floats by their bits as the check always has.
#[cfg(debug_assertions)]
fn key(f: impl FnOnce(&mut std::hash::DefaultHasher)) -> u64 {
    use std::hash::Hasher;
    let mut h = std::hash::DefaultHasher::new();
    f(&mut h);
    h.finish()
}

#[cfg(debug_assertions)]
fn bits<const N: usize>(xs: &[f32; N]) -> [u32; N] {
    xs.map(f32::to_bits)
}

#[cfg(debug_assertions)]
fn rgba(c: Color) -> [u32; 4] {
    bits(&[c.r, c.g, c.b, c.a])
}

#[cfg(debug_assertions)]
struct ColorHex(Color);

#[cfg(debug_assertions)]
impl std::fmt::Display for ColorHex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let byte = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
        write!(
            f,
            "#{:02x}{:02x}{:02x}{:02x}",
            byte(srgb_encode(self.0.r)),
            byte(srgb_encode(self.0.g)),
            byte(srgb_encode(self.0.b)),
            byte(self.0.a),
        )
    }
}

/// `#rrggbbaa` in sRGB.
#[cfg(debug_assertions)]
fn colour(c: Color) -> String {
    ColorHex(c).to_string()
}

#[cfg(debug_assertions)]
fn points(xs: &[f32]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(xs.len() * 6 + 2);
    out.push('[');
    for (i, x) in xs.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write!(&mut out, "{x:.1}").ok();
    }
    out.push(']');
    out
}

#[cfg(debug_assertions)]
fn snippet_str(t: &TextSpec, content: &str) -> String {
    if t.redacted { return "[redacted]".into(); }
    if t.cold.live.is_some() { return "(live)".into(); }
    const MAX: usize = 40;
    let cut = if content.is_ascii() {
        (content.len() > MAX).then_some(MAX)
    } else {
        content.char_indices().nth(MAX).map(|(at, _)| at)
    };
    match cut {
        Some(at) => {
            let mut out = format!("{:?}", &content[..at]);
            out.pop();
            out.push('…');
            out.push('"');
            out
        }
        None => format!("{content:?}"),
    }
}

#[cfg(debug_assertions)]
impl NodePrint {
    fn difference(&self, now: &NodePrint) -> Option<Difference> {
        use std::hash::Hash;
        let rect_diff = match (self.target, now.target) {
            (TargetCheck::Exact(a), TargetCheck::Exact(b)) if bits(&a) != bits(&b) => Some((points(&a), points(&b))),
            (TargetCheck::SizeOnly(a), TargetCheck::SizeOnly(b)) if bits(&a) != bits(&b) => Some((points(&a), points(&b))),
            (TargetCheck::SizeOnly(a), TargetCheck::Exact(_)) if bits(&a) != bits(&now.size) => Some((points(&a), points(&now.size))),
            (TargetCheck::Exact(_), TargetCheck::SizeOnly(b)) if bits(&self.size) != bits(&b) => Some((points(&self.size), points(&b))),
            _ => None,
        };
        if let Some(values) = rect_diff {
            return Some(Difference { path: self.path.clone(), what: "layout rect", values: Some(values) });
        }
        type Part = (&'static str, fn(&NodePrint) -> u64, fn(&NodePrint) -> String);
        let parts: [Part; 4] = [
            ("fill", |n| key(|h| n.fill.map(rgba).hash(h)), |n| n.fill.map_or_else(|| "(live)".into(), colour)),
            ("border", |n| key(|h| (rgba(n.border.0), n.border.1.to_bits()).hash(h)), |n| format!("{} {:.1}pt", ColorHex(n.border.0), n.border.1)),
            ("opacity", |n| key(|h| n.opacity.to_bits().hash(h)), |n| format!("{:.3}", n.opacity)),
            ("radius", |n| key(|h| bits(&n.radius).hash(h)), |n| points(&n.radius)),
        ];
        let differs = |(what, k, show): &Part| (k(self) != k(now)).then(|| Difference {
            path: self.path.clone(), what, values: Some((show(self), show(now))),
        });
        if let Some(d) = parts.iter().find_map(differs) { return Some(d); }
        let (a, b) = match (&self.text, &now.text) {
            (None, None) => return None,
            (Some(a), Some(b)) => (a, b),
            (a, b) => {
                let show = |t: &Option<crate::cold::SharedBox<TextSpec>>, inp: Option<&str>| {
                    t.as_ref().map_or_else(|| "no text".into(), |t| snippet_str(t, inp.unwrap_or(t.content.as_str())))
                };
                return Some(Difference { path: self.path.clone(), what: "text", values: Some((show(a, self.input_text.as_deref()), show(b, now.input_text.as_deref()))) });
            }
        };
        let (ca, cb) = (self.input_text.as_deref().unwrap_or(a.content.as_str()), now.input_text.as_deref().unwrap_or(b.content.as_str()));
        if key(|h| a.cold.live.is_none().then_some(ca).hash(h)) != key(|h| b.cold.live.is_none().then_some(cb).hash(h)) {
            return Some(Difference { path: self.path.clone(), what: "text", values: Some((snippet_str(a, ca), snippet_str(b, cb))) });
        }
        type TextPart = (&'static str, fn(&TextSpec) -> u64, Option<fn(&TextSpec) -> String>);
        let parts: [TextPart; 38] = [
            ("text colour", |t| key(|h| rgba(t.color).hash(h)), Some(|t| colour(t.color))),
            ("text style", |t| key(|h| bits(&[t.style.size, t.style.weight]).hash(h)), Some(|t| format!("{:.1}pt weight {}", t.style.size, t.style.weight))),
            ("text indent", |t| u64::from(if t.cold.text_indent == 0.0 { 0 } else { t.cold.text_indent.to_bits() }), Some(|t| format!("{:.1}pt", t.cold.text_indent))),
            ("hanging indent", |t| { let (tag, b) = t.cold.hanging_indent.hash_bits(); u64::from(b) | (u64::from(tag) << 32) }, Some(|t| match t.cold.hanging_indent { crate::text::HangingIndent::None => "none".into(), crate::text::HangingIndent::Points(pt) => format!("{pt:.1}pt"), crate::text::HangingIndent::Chars(n) => format!("{n}ch"), crate::text::HangingIndent::LeadingWhitespace { extra_cols } => format!("leading ws +{extra_cols}ch") })),
            ("line layouts", |t| crate::text::mix_line_layouts(0, &t.cold.line_layouts), Some(|t| format!("{} lines", t.cold.line_layouts.len()))),
            ("vertical align", |t| t.cold.align_y as u64, Some(|t| format!("{:?}", t.cold.align_y))),
            ("pills", |t| key(|h| for p in &t.cold.pills {
                (
                    p.start,
                    p.end,
                    p.icon.map(|i| i.name),
                    p.icon_anim_rate,
                    p.icon_playback,
                    p.image.as_ref().map(crate::pixels::Pixels::signature),
                    p.bg,
                    p.fg,
                    p.ring.map(|(c, w)| (c, w.to_bits())),
                    p.radius.map(f32::to_bits),
                    p.pad_x.map(f32::to_bits),
                    p.margin_x.map(f32::to_bits),
                ).hash(h);
                p.bare.as_ref().map(|b| (b.size.to_bits(), b.gap.to_bits(), b.radius.to_bits(), b.image.as_ref().map(crate::pixels::Pixels::signature), b.replace.map(|r| bits(&[r.width, r.ascent, r.descent, r.rise, r.bleed])), b.label.as_deref(), b.help.as_deref())).hash(h);
            }), None),
            ("rings", |t| key(|h| for &(a, b, c, w) in &t.cold.rings { (a, b, c, w.to_bits()).hash(h) }), None),
            ("strikes", |t| key(|h| t.cold.strikes.hash(h)), None),
            ("double strikes", |t| key(|h| t.cold.double_strikes.hash(h)), None),
            ("double underlines", |t| key(|h| t.cold.double_underlines.hash(h)), None),
            ("overlines", |t| key(|h| t.cold.overlines.hash(h)), None),
            ("text decorations", |t| key(|h| t.cold.text_decorations.hash(h)), None),
            ("span boxes", |t| key(|h| for b in &t.cold.span_boxes {
                (
                    b.start,
                    b.end,
                    b.style.bg_color(),
                    b.style.pad_left().to_bits(),
                    b.style.pad_right().to_bits(),
                    b.style.pad_top().to_bits(),
                    b.style.pad_bottom().to_bits(),
                    b.style.corner_radii().map(f32::to_bits),
                    b.style.border_ring().map(|(c, w)| (c, w.to_bits())),
                    b.style.is_open_start(),
                    b.style.is_open_end(),
                ).hash(h);
            }), None),
            ("inline boxes", |t| key(|h| for b in &t.cold.inline_boxes {
                (
                    b.at,
                    b.slot.width().to_bits(),
                    b.slot.height().to_bits(),
                    b.slot.alignment(),
                    b.slot.baseline_offset().map(f32::to_bits),
                    b.slot.keeps_with_prev(),
                    b.slot.keeps_with_next(),
                    b.child,
                ).hash(h);
            }), None),
            ("trailing on last line", |t| key(|h| t.cold.trailing_last_line.map(|tr| (tr.gap.to_bits(), tr.child)).hash(h)), None),
            ("ellipsis", |t| key(|h| (t.cold.ellipsis.as_deref(), t.cold.ellipsis_el).hash(h)), None),
            ("line widgets", |t| key(|h| for w in &t.cold.line_widgets {
                (w.at, w.height.to_bits(), w.child, w.auto).hash(h);
            }), None),
            ("highlights", |t| key(|h| for hl in &t.cold.highlights {
                (hl.start, hl.end, hl.authored_start, hl.authored_end).hash(h);
                (
                    hl.bg, hl.fg, hl.pad.to_bits(), &hl.key,
                    hl.ring.map(|(c, w)| (c, w.to_bits())),
                    hl.caret_width.to_bits(), hl.caret_inset.to_bits(), hl.caret_upstream, hl.mark,
                ).hash(h);
            }), None),
            ("line fills", |t| key(|h| t.cold.line_fills.hash(h)), None),
            ("no-wrap ranges", |t| key(|h| t.cold.no_wrap_ranges.hash(h)), None),
            ("text source", |t| key(|h| (t.case(), t.cold.live.is_none().then_some(&t.cold.source)).hash(h)), None),
            ("text case ranges", |t| key(|h| t.cold.case_ranges.hash(h)), None),
            ("concealed ranges", |t| key(|h| t.cold.concealed.hash(h)), None),
            ("replacement ranges", |t| key(|h| t.cold.replacements.hash(h)), None),
            ("a11y replacement ranges", |t| key(|h| t.cold.a11y_replacements.hash(h)), None),
            ("text stroke", |t| key(|h| t.cold.text_stroke.map(|s| (s.width.to_bits(), rgba(s.color))).hash(h)), None),
            ("text shadows", |t| key(|h| for sh in &t.cold.text_shadows {
                (sh.x.to_bits(), sh.y.to_bits(), sh.blur.to_bits(), rgba(sh.color)).hash(h);
            }), None),
            ("text stroke ranges", |t| key(|h| for &(a, b, st) in &t.cold.text_stroke_ranges {
                (a, b, st.map(|s| (s.width.to_bits(), rgba(s.color)))).hash(h);
            }), None),
            ("text shadow ranges", |t| key(|h| for &(a, b, sh) in &t.cold.text_shadow_ranges {
                (a, b, sh.map(|s| (s.x.to_bits(), s.y.to_bits(), s.blur.to_bits(), rgba(s.color)))).hash(h);
            }), None),
            ("text gradient", |t| key(|h| t.cold.text_gradient.hash(h)), None),
            ("text path", |t| key(|h| t.cold.text_path.as_deref().map(crate::TextPath::hash_bits).hash(h)), None),
            ("span styles", |t| key(|h| t.cold.span_styles.hash(h)), None),
            ("font features", |t| key(|h| t.cold.font_features.hash(h)), None),
            ("mono tab columns", |t| u64::from(t.cold.mono_tab_columns.get()), None),
            ("text helps", |t| key(|h| for th in &t.cold.helps {
                (th.start, th.end, &th.text, th.side.map(|s| s as u8), th.delay.map(f64::to_bits)).hash(h);
            }), None),
            ("line height mode", |t| t.cold.line_height_mode as u64, Some(|t| format!("{:?}", t.cold.line_height_mode))),
            ("text columns", |t| key(|h| t.cold.text_columns.hash_bits().hash(h)), None),
        ];
        parts.iter().find(|(_, k, _)| k(a) != k(b)).map(|&(what, _, show)| Difference {
            path: self.path.clone(),
            what,
            values: show.map(|s| (s(a), s(b))),
        })
    }
}

/// Folds one handler's `Tx::live_only` into its event's: live-only when every handler that
/// took the event said so.
#[doc(hidden)] pub fn fold_live(live: &mut Option<bool>, took: bool, one: &Tx) {
    if took { *live = Some(live.unwrap_or(true) && one.live_only); }
}

/// Folds one handler's `Tx::local_only` / `Tx::live_only` into its event's: stays local when
/// every handler that took the event asked for `local_only` or `live_only`.
#[doc(hidden)] pub fn fold_local(local: &mut Option<bool>, took: bool, one: &Tx) {
    if took { *local = Some(local.unwrap_or(true) && one.stays_local()); }
}

/// Folds one handler's `Tx::retained_only` into its event's: retained-only when every handler
/// that took the event asked for `retained_only` (and not `live_only`).
#[doc(hidden)] pub fn fold_retained(retained: &mut Option<bool>, took: bool, one: &Tx) {
    if took {
        let is_retained = !one.live_only && one.cold().is_some_and(|c| c.retained_only);
        *retained = Some(retained.unwrap_or(true) && is_retained);
    }
}
