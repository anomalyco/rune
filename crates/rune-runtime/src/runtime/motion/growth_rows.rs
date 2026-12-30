//! Where a frame presents each growth row: its top offset, its height and its bottom feather
//! mask, per node index, from its stack's tracks.
use super::*;

mod cold;
#[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(unused_imports))]
pub(crate) use cold::ride_bottom_total_shift;

#[inline]
fn settled_top_tol(y: f64, top_rel: f64, top_raw: f64) -> f32 {
    let mag = y.abs().max(top_rel.abs()).max(top_raw.abs());
    if mag.is_finite() {
        (1e-3_f32).max((mag as f32) * (8.0 * f32::EPSILON))
    } else {
        1e-3
    }
}

#[inline]
fn is_within_settled_top_tol(diff: f32, y: f64, top_rel: f64, top_raw: f64) -> bool {
    diff.is_finite()
        && y.is_finite()
        && top_rel.is_finite()
        && top_raw.is_finite()
        && diff.abs() <= settled_top_tol(y, top_rel, top_raw)
}

/// Scale-aware tolerance for comparing heights when either side comes from subtracting two `f32`
/// vertical edges (such as `target[3] - target[1]`). Far down a tall page, adjacent `f32` values
/// exceed a fixed `1e-4` (around 8,192 pt, 1 ULP is ~0.001 pt), which would otherwise keep a
/// stationary row unsettled and block scroll-only spatial frames.
#[inline]
fn settled_height_tol(edge: f32) -> f32 {
    if edge.is_finite() {
        (1e-4_f32).max(edge.abs() * (4.0 * f32::EPSILON))
    } else {
        1e-4
    }
}

#[inline]
fn is_within_height_tol(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol
}

#[inline]
fn node_has_spatial_anim(store: &rune_motion::AnimationStore, id: NodeId) -> bool {
    store.is_node_animating(id)
        && (store.active_len() > 64
            || store.active().any(|(aid, pid)| aid == id && props::is_spatial_prop(pid)))
}

/// True when stack container `id` has a spatial animation other than a pure `prop::FRAME` height
/// resize (lane 3), which does not move or resize its direct rows' origins or heights.
#[inline]
fn container_origin_animating(store: &rune_motion::AnimationStore, id: NodeId) -> bool {
    store.is_node_animating(id)
        && (store.active_len() > 64
            || store.active().any(|(aid, pid)| {
                aid == id
                    && props::is_spatial_prop(pid)
                    && (pid != rune_motion::prop::FRAME.id
                        || store.is_lane_animating(id, rune_motion::prop::FRAME, 0)
                        || store.is_lane_animating(id, rune_motion::prop::FRAME, 1)
                        || store.is_lane_animating(id, rune_motion::prop::FRAME, 2))
            }))
}

#[cold] #[inline(never)]
fn retain_shut_exits(shut_exits: &mut Vec<NodeId>, scene: &Scene) {
    shut_exits.retain(|id| scene_access::is_exiting_phase(scene, *id));
}

#[inline(never)]
fn resolve_cached_prefix(
    tree: &types::TreeState,
    scene: &Scene,
    container: (usize, NodeId),
    stack: &Stack,
    stamp: types::PlacePrefixStamp,
    cur_touch_seq: u64,
) -> usize {
    let (ci, cid) = container;
    let store = scene.store();
    if stack.place_prefix <= stack.settled_prefix
        && stack.place_prefix <= stack.order.len()
        && stack.place_prefix_stamp == stamp
        && !scene.has_pending_present()
        && (cur_touch_seq == stack.place_prefix_touch_seq
            || store.touches_since(stack.place_prefix_touch_seq).is_some_and(|(h, t)| {
                h.len() + t.len() <= 64
                    && !h.iter().chain(t).any(|&(aid, _)| {
                        tree.slot_of_id(aid).is_some_and(|ri| {
                            ri == ci
                                || (tree.node(ri).parent() == Some(ci)
                                    && ri <= stack.place_prefix_max_ri)
                        })
                    })
            }))
        && (store.active_len() == 0
            || (store.active_len() <= 64
                && !store.active().any(|(aid, pid)| {
                    props::is_spatial_prop(pid)
                        && aid != cid
                        && tree.slot_of_id(aid).is_some_and(|ri| {
                            tree.node(ri).parent() == Some(ci)
                                && ri <= stack.place_prefix_max_ri
                        })
                })))
    {
        stack.place_prefix
    } else {
        0
    }
}

#[cold] #[inline(never)]
fn update_place_prefix_cold(
    motion: &mut tracks::MotionState,
    cid: NodeId,
    should_store: bool,
    prefix: (usize, f64, usize),
    cur_touch_seq: u64,
    stamp: types::PlacePrefixStamp,
) {
    let Some(stack) = motion.stacks.get_mut(&cid) else { return };
    if should_store {
        stack.place_prefix = prefix.0;
        stack.place_prefix_y = prefix.1;
        stack.place_prefix_max_ri = prefix.2;
        stack.place_prefix_touch_seq = cur_touch_seq;
        stack.place_prefix_stamp = stamp;
    } else {
        stack.invalidate_place_prefix();
    }
}

#[cold] #[inline(never)]
fn sync_edge_top(paint: &mut paint_state::PaintState, id: NodeId, floor: Option<f32>) {
    if let Some(h) = floor {
        let top = paint.edge_top.entry(id).or_insert(f32::NEG_INFINITY);
        *top = (*top).max(h);
    } else {
        paint.edge_top.remove(&id);
    }
}

#[cold] #[inline(never)]
fn apply_stack_slides(
    tree: &types::TreeState, paint: &mut paint_state::PaintState,
    slides: &content_slide::ContentSlides, n_nodes: usize,
) {
    for (id, dy) in slides.shifts() {
        if let Some(i) = tree.slot_of_id(id) {
            paint.row_dy[i] += dy;
            paint.mark_growth_dirty(i);
            if dy != 0.0 || !paint.row_dy_exact.is_empty() {
                paint.ensure_row_phases(n_nodes);
                paint.row_dy_exact[i] += f64::from(dy);
            }
        }
    }
}

/// Split-borrow variant of [`RuntimeCore::virtual_growth_origin`] for callers holding `&mut rt.paint`.
#[inline]
#[doc(hidden)] pub fn virtual_growth_origin_of(
    n: &Node,
    motion: &tracks::MotionState,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
) -> f64 {
    if n.virtual_list() && (n.growth.is_none() || motion.stacks.contains_key(&n.id)) {
        virtuals
            .get(n.path.as_str())
            .filter(|v| v.uses_growth_rows())
            .map_or(0.0, crate::el::virtual_list::VirtualList::scene_origin)
    } else {
        0.0
    }
}

#[inline]
#[doc(hidden)] pub fn virtual_growth_origin_tree(
    tree: &types::TreeState,
    motion: &tracks::MotionState,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    i: usize,
) -> f64 {
    virtual_growth_origin_of(tree.node(i), motion, virtuals)
}

impl commit::CommitState {
    /// Paint's inherited offset already restores the scene origin of each
    /// virtual growth list. Convert the layout target the same way as its
    /// row's frame in apply, or a flight adds that origin a second time.
    #[doc(hidden)] pub fn flight_target_y(&self, nodes: &[Node], geom: types::NodeGeom<'_>, i: usize) -> f32 {
        let mut y = f64::from(geom.target(nodes, i)[1]);
        for p in std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent()) {
            let n = &nodes[p];
            if n.virtual_list() && let Some(v) = self.virtuals.get(n.path.as_str()) && v.uses_growth_rows() {
                y -= v.scene_before();
            }
        }
        y as f32
    }

    #[doc(hidden)] pub fn flight_target_y_tree(&self, tree: &types::TreeState, geom: types::NodeGeom<'_>, i: usize) -> f32 {
        let mut y = f64::from(geom.target_of(tree.node(i), geom.origin(i))[1]);
        for p in std::iter::successors(tree.parent_of(i), |&p| tree.parent_of(p)) {
            let n = tree.node(p);
            if n.virtual_list() && let Some(v) = self.virtuals.get(n.path.as_str()) && v.uses_growth_rows() {
                y -= v.scene_before();
            }
        }
        y as f32
    }
}

impl RuntimeCore {
    /// Device-pixel top clip edge for lifted fold row `i` (`GrowTrack::hide_above`), flush with
    /// its held/sticky header's painted top edge (exact continuous `f32`, matching `r[3]`) so
    /// lifted body content never peeks above the header and fractional `r[1]` never slices off
    /// the top of the header itself.
    #[doc(hidden)] pub fn fold_lift_clip_top_px(&self, i: usize, r: [f32; 4], k: f32) -> f32 {
        if self.motion.fold_headers.is_empty() {
            return r[1];
        }
        self.fold_lift_clip_top_px_cold(i, r, k)
    }

    #[doc(hidden)] pub fn growth_feather(&self, i: usize) -> f32 {
        (self.paint.row_mask_at(i) * self.env.scale).clamp(0.0, 65504.0)
    }

    /// Exact wide `f64` origin `v.scene_origin()` restored on growth-row virtual list `i`
    /// (rebased against the viewport's wide `f64` scroll offset in `scroll_pose`): what its
    /// rows' scene rects leave out.
    #[inline]
    #[doc(hidden)] pub fn virtual_growth_origin(&self, i: usize) -> f64 {
        virtual_growth_origin_of(self.tree.node(i), &self.motion, &self.commit.virtuals)
    }

    /// Exact `f64` rounding residual lost by `scene_rect.y = v.scene_y(local.y)` in `f32`
    /// for a direct child `i` of a growth-row virtual list (`0.0` when exact).
    #[inline]
    #[doc(hidden)] pub fn virtual_child_sub_err(&self, i: usize) -> f64 {
        let n = self.tree.node(i);
        let Some(p) = n.parent() else { return 0.0 };
        let pn = self.tree.node(p);
        if !pn.virtual_list() || self.is_exiting(n.id) || (pn.growth.is_some() && !self.motion.stacks.contains_key(&pn.id)) {
            return 0.0;
        }
        let origin = self.commit.virtuals
            .get(pn.path.as_str())
            .filter(|v| v.uses_growth_rows())
            .map_or(0.0, crate::el::virtual_list::VirtualList::scene_before);
        if origin == 0.0 {
            return 0.0;
        }
        let exact = f64::from(self.node_local_of(n).y) - origin;
        exact - f64::from(exact as f32)
    }

    /// Fills `row_dy`, `row_h` and `row_mask` for this frame's nodes. Leaves all three
    /// vectors empty (`len == 0`, never allocating until a `GrowthSpec` stack is active).
    #[inline]
    #[doc(hidden)] pub fn place_growth_rows(&mut self) {
        self.paint.row_dy.clear();
        self.paint.row_h.clear();
        self.paint.row_mask.clear();
        self.paint.row_phase_pt.clear();
        self.paint.row_after_phase_pt.clear();
        self.paint.row_dy_exact.clear();
        self.paint.growth_dirty_nodes.clear();
        self.paint.growth_dirty_overflow = false;
        self.paint.clear_row_lifts();
        self.motion.has_active_growth = false;
        if self.motion.stacks.is_empty()
            && self.scroll.fold_sections.is_empty()
            && self.motion.fold_headers.is_empty()
            && self.motion.ride_dy.is_empty()
            && self.motion.ride_phase_base.is_empty()
        {
            return;
        }
        self.place_growth_rows_cold();
    }

    #[inline(never)]
    fn place_growth_rows_cold(&mut self) {
        let n_nodes = self.tree.slot_cap();
        if self.motion.stacks.is_empty() {
            self.prune_empty_stacks_cold(n_nodes);
            return;
        }
        for stack in self.motion.stacks.values_mut() {
            if !stack.shut_exits.is_empty() {
                retain_shut_exits(&mut stack.shut_exits, &self.scene);
            }
        }
        let mut emptied = Vec::new();
        let mut any_row_unsettled = false;
        let mut stack_order = std::mem::take(&mut self.motion.order_scratch);
        stack_order.clear();
        stack_order.extend(
            self.motion
                .stacks
                .keys()
                .filter_map(|&cid| self.tree.slot_of_id(cid).map(|ci| (ci, cid))),
        );
        crate::runtime::commit::apply::growth::sort_stacks_bottom_up(&self.tree, &mut stack_order);
        for &(ci, cid) in &stack_order {
            let Some(stack) = self.motion.stacks.get(&cid) else { continue };
            if stack.moving || stack.growing || !stack.slides.is_empty() {
                self.motion.has_active_growth = true;
            }
            let Some(spec) = self.tree.node(ci).growth.as_deref().copied() else { continue };
            if self.stack_all_settled(ci, stack) {
                continue;
            }
            self.paint.ensure_growth_rows_tracked(n_nodes);
            let cn = self.tree.node(ci);
            // Rows live in the list's scene space: layout less `scene_before`.
            let scene_before = self.commit.virtuals
                .get(cn.path.as_str())
                .filter(|v| v.uses_growth_rows())
                .map_or(0.0, |v| v.scene_before());
            let cp_exact = self.scene_exact_rect_at(ci, cn.id);
            let store = self.scene.store();
            let can_elide_prefix = stack.pinned_lead == 0.0
                && stack.pinned_after.is_empty()
                && stack.nested_deficits.is_empty()
                && stack.margins.is_empty()
                && stack.seams.is_empty()
                && stack.slides.is_empty()
                && stack.shut_exits.is_empty()
                && self.scroll.fold_sections.is_empty()
                && self.motion.fold_headers.is_empty()
                && self.motion.ride_dy.is_empty()
                && !(self.tree.has_ride_bottom && self.motion.stacks.len() > 1)
                && cp_exact.is_some_and(|cp| {
                    self.scene_exact_rest_with_y_f64_at(ci, cn.id).is_none_or(|(er, ry64)| {
                        er.x == cp.x
                            && er.y == cp.y
                            && er.w == cp.w
                            && self.scene_exact_y_f64_at(ci, cn.id) == Some(ry64)
                    })
                })
                && !container_origin_animating(store, cn.id);
            let stamp = types::PlacePrefixStamp {
                scene_before_bits: scene_before.to_bits(),
                nodes_gen: self.tree.nodes_gen(),
                presence_gen: self.scene.presence_gen(),
                mutation_gen: self.scene.mutation_gen(),
                frame_land_gen: self.scene.frame_land_gen(),
                live_layout_gen: self.frame.live_layout_gen,
                commits: self.commit.commits,
                cp_y_bits: cp_exact.map_or(0, |r| r.y.to_bits()),
                scale_bits: self.env.scale.to_bits(),
                pad_top_bits: stack.pad_top.to_bits(),
                gap_bits: stack.gap.to_bits(),
            };
            let cur_touch_seq = store.touch_seq();
            let cached_prefix = if can_elide_prefix && stack.place_prefix > 0 {
                resolve_cached_prefix(&self.tree, &self.scene, (ci, cid), stack, stamp, cur_touch_seq)
            } else {
                0
            };
            #[cfg(debug_assertions)]
            if cached_prefix > 0 {
                let mut dbg_y = f64::from(stack.pad_top) - scene_before;
                let mut dbg_max_ri = 0usize;
                let dbg_cp = cp_exact.expect("cached place_prefix requires container exact_rect");
                for (dk, did) in stack.order[..cached_prefix].iter().enumerate() {
                    let dg = self.motion.grows.get(did).expect("cached place_prefix missing grow");
                    if dk > 0 { dbg_y += f64::from(stack.gap); }
                    let dri = self.tree.slot_of_id(*did).expect("cached place_prefix missing node_index");
                    let drn = self.tree.node(dri);
                    let geom = self.tree.geom(&self.commit.layout);
                    let dt = geom.target_of(drn, geom.origin(dri));
                    let dri_h = geom.h(drn);
                    let dpres_h = f64::from(dg.h).max(0.0);
                    let dpres_f = dpres_h as f32;
                    let dtop_raw = f64::from(stack.tops.get(did).copied().unwrap_or(0.0));
                    let dtop_rel = dtop_raw - scene_before;
                    let dtol = settled_height_tol(dt[1].abs().max(dt[3].abs()));
                    let drel_tol = f64::from(settled_top_tol(dbg_y, dtop_rel, dtop_raw).max(dtol));
                    debug_assert!(is_within_settled_top_tol((dbg_y - dtop_rel) as f32, dbg_y, dtop_rel, dtop_raw));
                    debug_assert!((dpres_f - (dt[3] - dt[1])).abs() <= dtol && (dpres_f - dri_h).abs() <= dtol);
                    debug_assert!(dg.is_fully_idle() && !dg.streaming && !dg.shut());
                    debug_assert!(!self.is_exiting(drn.id) && (self.paint.edge_top.is_empty() || !self.paint.edge_top.contains_key(did)));
                    debug_assert!(!drn.has_live_rect() && !node_has_spatial_anim(self.scene.store(), drn.id) && self.scene_rest_at(dri, drn.id).is_none());
                    let drp = self.scene_exact_rect_at(dri, drn.id).expect("cached place_prefix missing exact_rect");
                    debug_assert!((drp.h - dpres_f).abs() <= dtol);
                    let drel_y = f64::from(drp.y) - f64::from(dbg_cp.y);
                    debug_assert!((drel_y - dtop_rel).abs() <= drel_tol || (drel_y - dbg_y).abs() <= drel_tol);
                    dbg_max_ri = dbg_max_ri.max(dri);
                    dbg_y += dpres_h;
                }
                debug_assert_eq!(dbg_y.to_bits(), stack.place_prefix_y.to_bits());
                debug_assert_eq!(dbg_max_ri, stack.place_prefix_max_ri);
            }
            // `v.scene_origin()` stays out of `f32` `row_dy[ci]` so small animated row shifts are not
            // swallowed at large offsets; `scroll_pose::apply_row_dy` adds `virtual_origin` in `f64`.
            let mut y = if cached_prefix > 0 { stack.place_prefix_y } else { f64::from(stack.pad_top) - scene_before };
            let mut first_row = cached_prefix == 0;
            let mut settled_prefix = true;
            let mut prefix_pt = stack.pinned_lead;
            let mut new_place_prefix = cached_prefix;
            let mut new_place_y = y;
            let mut new_place_max_ri = if cached_prefix > 0 { stack.place_prefix_max_ri } else { 0 };
            let has_pinned_after = !stack.pinned_after.is_empty();
            let has_pending = !stack.pending_heights.is_empty();
            let has_closing = !stack.closing.is_empty();
            for (k, id) in stack.order.iter().enumerate().skip(cached_prefix) {
                let after_add = if has_pinned_after { stack.pinned_after.get(id).copied().unwrap_or(0.0) } else { 0.0 };
                let Some(g) = self.motion.grows.get(id) else {
                    prefix_pt += after_add;
                    continue;
                };
                if !first_row { y += f64::from(stack.gap); }
                first_row = false;
                let (mt, mb) = stack.row_margin(id, g.h);
                let nested_d = if stack.nested_deficits.is_empty() {
                    0.0
                } else {
                    stack.nested_deficits.get(id).copied().unwrap_or(0.0)
                };
                let presented_h64 = (f64::from(g.h) - nested_d).max(0.0);
                let presented_h = presented_h64 as f32;
                y += f64::from(mt);
                let top_raw = f64::from(stack.tops.get(id).copied().unwrap_or(0.0));
                let top_rel = top_raw - scene_before;
                let cur = y;
                if let Some(ri) = self.tree.slot_of_id(*id) {
                    let geom = self.tree.geom(&self.commit.layout);
                    let target = geom.target_of(self.tree.node(ri), geom.origin(ri));
                    let row_tol = settled_height_tol(target[1].abs().max(target[3].abs()));
                    let row_unsettled = !is_within_height_tol(presented_h, target[3] - target[1], row_tol)
                        || stack.row_margin_unsettled(id, g.h);
                    any_row_unsettled |= row_unsettled;
                    let diff64 = cur - top_rel;
                    let diff = diff64 as f32;
                    let top_ok = is_within_settled_top_tol(diff, cur, top_rel, top_raw);
                    if !(settled_prefix && top_ok) {
                        self.paint.row_dy[ri] += diff;
                        self.paint.mark_growth_dirty(ri);
                        if diff64 != 0.0 || !self.paint.row_dy_exact.is_empty() {
                            self.paint.ensure_row_phases(n_nodes);
                            self.paint.row_dy_exact[ri] += diff64;
                        }
                    }
                    if prefix_pt != 0.0 {
                        self.paint.ensure_row_phases(n_nodes);
                        self.paint.row_phase_pt[ri] += prefix_pt;
                        self.paint.mark_growth_dirty(ri);
                    }
                    prefix_pt += after_add;
                    if prefix_pt != 0.0 {
                        self.paint.ensure_row_phases(n_nodes);
                        self.paint.row_after_phase_pt[ri] += prefix_pt;
                        self.paint.mark_growth_dirty(ri);
                    }
                    settled_prefix &= !row_unsettled;
                    let rn = self.tree.node(ri);
                    let ri_h = self.tree.geom(&self.commit.layout).h(rn);
                    let rewrap = has_pending && stack.pending_heights.contains_key(id) && ri_h > g.h + 0.01;
                    let elide_row = can_elide_prefix
                        && settled_prefix
                        && top_ok
                        && k == new_place_prefix
                        && k < stack.settled_prefix
                        && !rewrap
                        && (!has_closing || !stack.closing.contains_key(id))
                        && (presented_h - ri_h).abs() <= row_tol
                        && !g.streaming
                        && !g.shut()
                        && g.is_fully_idle()
                        && !self.is_exiting(rn.id)
                        && !rn.has_live_rect()
                        && (self.paint.edge_top.is_empty() || !self.paint.edge_top.contains_key(id))
                        && !node_has_spatial_anim(self.scene.store(), rn.id)
                        && self.scene_rest_at(ri, rn.id).is_none()
                        && cp_exact.zip(self.scene_exact_rect_at(ri, rn.id)).is_some_and(|(cp, rp)| {
                            let rel_y = f64::from(rp.y) - f64::from(cp.y);
                            let rel_tol = f64::from(settled_top_tol(cur, top_rel, top_raw).max(row_tol));
                            (rp.h - presented_h).abs() <= row_tol
                                && ((rel_y - top_rel).abs() <= rel_tol || (rel_y - cur).abs() <= rel_tol)
                        });
                    if elide_row {
                        new_place_prefix += 1;
                        new_place_max_ri = new_place_max_ri.max(ri);
                        new_place_y = cur + presented_h64;
                        y = new_place_y;
                        continue;
                    }
                    self.paint.row_h[ri] = presented_h;
                    self.paint.mark_growth_dirty(ri);
                    let withheld = if g.streaming { (ri_h - g.target).max(0.0) } else { 0.0 };
                    let overflows = spec.edge.overflow && (g.streaming || g.paced());
                    // A fold that landed shut keeps what it folded away where it drew, lifted
                    // and clipped, until that has left: let go as it lands, the contents would
                    // drop back to their layout for the frames their exit has left.
                    let landed = g.shut() && !g.moving();
                    let folded = landed && (self.tree.is_exiting(ri) || self.holds_exiting(ri));
                    if landed && !folded { emptied.push(*id); }
                    if spec.edge.clip && !overflows && (g.h < g.target - 0.01 || g.mask > 0.01 || withheld > 0.01 || rewrap || g.shutting_fold() || folded) {
                        cold::apply_row_clip_mask(
                            &self.tree, &self.scene, &self.motion, &mut self.paint,
                            (ri, *id, *g), spec, (self.time_scale, withheld, rewrap),
                        );
                    } else if spec.edge.clip && !overflows && (g.streaming || g.paced()) && g.target >= g.h - 1e-3 {
                        sync_edge_top(&mut self.paint, *id, Some(g.h));
                    } else if !self.paint.edge_top.is_empty() {
                        sync_edge_top(&mut self.paint, *id, None);
                    }
                    let lift = if landed && !folded { 0.0 } else { g.lift() };
                    if lift > 0.0 {
                        self.paint.push_row_lift(ri, lift);
                    }
                } else {
                    prefix_pt += after_add;
                    if presented_h > 1e-4 || mt.abs() > 1e-4 || mb.abs() > 1e-4 {
                        settled_prefix = false;
                    }
                }
                y = cur + presented_h64 + f64::from(mb);
            }
            // The stack itself presents the rows' heights, which scrolling follows.
            self.paint.row_h[ci] = (y + f64::from(stack.pad_bottom)) as f32;
            self.paint.mark_growth_dirty(ci);
            if !stack.slides.is_empty() {
                apply_stack_slides(&self.tree, &mut self.paint, &stack.slides, n_nodes);
            }
            let touch_changed = cur_touch_seq != stack.place_prefix_touch_seq;
            let had_cached = stack.place_prefix > 0;
            let should_store = can_elide_prefix && new_place_prefix > 0;
            if (!can_elide_prefix || new_place_prefix != cached_prefix || cached_prefix == 0 || touch_changed)
                && (should_store || had_cached)
            {
                update_place_prefix_cold(
                    &mut self.motion, cid, should_store,
                    (new_place_prefix, new_place_y, new_place_max_ri), cur_touch_seq, stamp,
                );
            }
        }
        if any_row_unsettled || !self.paint.row_after_phase_pt.is_empty() {
            self.propagate_nested_deficits_cold(&mut stack_order, n_nodes);
        }
        stack_order.clear();
        self.motion.order_scratch = stack_order;
        if !self.scene.exiting().is_empty() {
            self.clip_shut_exits_cold(n_nodes);
        }
        if !emptied.is_empty() {
            self.forget_emptied_folds_cold(emptied);
        }
        if !self.scroll.fold_sections.is_empty() {
            self.retain_fold_sections_cold();
        }
        if !self.paint.row_lifts().is_empty() {
            self.apply_row_lifts_cold();
        }
        if !self.motion.ride_phase_base.is_empty() {
            self.retain_ride_phase_bases_cold();
        }
        if self.tree.has_ride_bottom
            && (any_row_unsettled
                || !self.paint.row_after_phase_pt.is_empty()
                || !self.motion.ride_phase_base.is_empty())
        {
            self.apply_ride_bottom_cold(n_nodes, any_row_unsettled);
        }
        if !self.motion.ride_dy.is_empty() {
            self.apply_frozen_ride_dy_cold(n_nodes, any_row_unsettled);
        }
        // Joined seams read each row's final `row_dy`, `ride_bottom` included.
        self.place_joined_rows();
        self.paint.finish_growth_dirty();
        #[cfg(debug_assertions)]
        if !self.paint.growth_dirty_overflow && !self.paint.row_dy.is_empty() {
            let neg_one = (-1.0_f32).to_bits();
            for i in 0..n_nodes {
                let non_default = self.paint.row_dy[i].to_bits() != 0
                    || self.paint.row_h[i].to_bits() != neg_one
                    || self.paint.row_mask[i].to_bits() != neg_one
                    || (!self.paint.row_dy_exact.is_empty() && self.paint.row_dy_exact[i] != 0.0)
                    || (!self.paint.row_phase_pt.is_empty() && self.paint.row_phase_pt[i] != 0.0);
                if non_default {
                    debug_assert!(
                        self.paint.growth_dirty_nodes.binary_search(&(i as u32)).is_ok(),
                        "growth_dirty_nodes missed node {i} (dy={}, h={}, mask={})",
                        self.paint.row_dy[i], self.paint.row_h[i], self.paint.row_mask[i],
                    );
                }
            }
        }
        if !self.paint.growth_dirty_overflow
            && self.paint.growth_dirty_nodes.is_empty()
            && !self.paint.row_dy.is_empty()
        {
            self.paint.row_dy.clear();
            self.paint.row_h.clear();
            self.paint.row_mask.clear();
            self.paint.row_dy_exact.clear();
            self.paint.row_phase_pt.clear();
        }
        if !self.motion.fold_headers.is_empty() {
            self.retain_fold_headers_cold(true);
        }
    }

    // The height spring may finish before the presence fade. The row has left
    // stack.order (including its gap), but its retained paint must stay clipped.
    #[cold] #[inline(never)]
    fn clip_shut_exits_cold(&mut self, n_nodes: usize) {
        for id in self.scene.exiting() {
            if let Some(i) = self.tree.slot_of_id(*id)
                && self.tree.node(i).parent().is_some_and(|p| {
                    self.motion.stacks.get(&self.tree.node(p).id).is_some_and(|s| s.shut_exits.contains(id))
                })
                && self.tree.node(i).in_flow()
                && !self.motion.grows.contains_key(id)
            {
                self.paint.ensure_growth_rows_tracked(n_nodes);
                self.paint.row_h[i] = 0.0;
                self.paint.row_mask[i] = 0.0;
                self.paint.mark_growth_dirty(i);
            }
        }
    }

    #[cold] #[inline(never)]
    fn forget_emptied_folds_cold(&mut self, emptied: Vec<NodeId>) {
        for id in emptied {
            if let Some(g) = self.motion.grows.get_mut(&id) { g.forget_folded(); }
        }
        self.motion.mark_growth_active();
    }

    /// Returns `true` when growth stack `ci` and all of its mounted rows sit at rest at their
    /// exact layout geometry with no active animations, margins, masks, lifts, exits, seams, or
    /// causal phases, allowing `place_growth_rows` to leave `row_dy`/`row_h`/`row_mask` empty.
    #[inline(never)]
    fn stack_all_settled(&self, ci: usize, stack: &Stack) -> bool {
        if stack.moving
            || stack.growing
            || stack.slides.shifts().next().is_some()
            || !stack.seams.is_empty()
            || stack.pinned_lead != 0.0
            || !stack.pinned_after.is_empty()
            || !stack.nested_deficits.is_empty()
            || !stack.shut_exits.is_empty()
            || !self.paint.edge_top.is_empty()
            || !self.scroll.fold_sections.is_empty()
            || !self.motion.fold_headers.is_empty()
            || !self.scene.exiting().is_empty()
            || !self.motion.ride_dy.is_empty()
            || !self.motion.ride_phase_base.is_empty()
        {
            return false;
        }
        let cn = self.tree.node(ci);
        let store = self.scene.store();
        if store.is_node_animating(cn.id) { return false; }
        let Some(cp) = self.scene_exact_rect_at(ci, cn.id) else { return false };
        let ct = self.node_target(ci);
        let c_layout_h = ct[3] - ct[1];
        let c_tol = settled_height_tol(ct[1].abs().max(ct[3].abs()));
        if !is_within_height_tol(cp.h, c_layout_h, c_tol) { return false; }
        let scene_before = self.commit.virtuals
            .get(cn.path.as_str())
            .filter(|v| v.uses_growth_rows())
            .map_or(0.0, |v| v.scene_before());
        if scene_before != 0.0
            && (crate::runtime::paint::state::own_paints(cn) > 0
                || cn.vis.clip.is_some()
                || cn.vis.clip_radius.is_some()
                || cn.vis.clip_corners.is_some()
                || cn.handlers.get().is_some())
        {
            return false;
        }
        let mut y = f64::from(stack.pad_top) - scene_before;
        let mut first_row = true;
        for id in &stack.order {
            let Some(g) = self.motion.grows.get(id) else { continue };
            if g.moving() || g.streaming || g.paced() || g.shut() || g.shutting_fold()
                || g.mask > 0.01 || g.lift() > 0.0 || stack.row_margin_unsettled(id, g.h)
            {
                return false;
            }
            if !first_row { y += f64::from(stack.gap); }
            first_row = false;
            let (mt, mb) = stack.row_margin(id, g.h);
            y += f64::from(mt);
            let Some(ri) = self.tree.slot_of_id(*id) else { return false };
            let rn = self.tree.node(ri);
            if store.is_node_animating(rn.id) { return false; }
            let Some(rp) = self.scene_exact_rect_at(ri, rn.id) else { return false };
            let rt = self.node_target(ri);
            let target_h = rt[3] - rt[1];
            let tol = settled_height_tol(rt[1].abs().max(rt[3].abs()));
            if !is_within_height_tol(g.h, g.target, tol)
                || !is_within_height_tol(g.h, target_h, tol)
                || !is_within_height_tol(rp.h, g.h, tol)
                || (!stack.pending_heights.is_empty() && stack.pending_heights.contains_key(id) && self.node_h(rn) > g.h + 0.01)
            {
                return false;
            }
            let top_raw = f64::from(stack.tops.get(id).copied().unwrap_or(0.0));
            let top_rel = top_raw - scene_before;
            let diff = (y - top_rel) as f32;
            if !is_within_settled_top_tol(diff, y, top_rel, top_raw) { return false; }
            let rel_y = f64::from(rp.y) - f64::from(cp.y);
            let rel_tol = f64::from(settled_top_tol(y, top_rel, top_raw).max(tol));
            if !((rel_y - top_rel).abs() <= rel_tol || (rel_y - y).abs() <= rel_tol) { return false; }
            y += f64::from(g.h) + f64::from(mb);
        }
        let stack_h = (y + f64::from(stack.pad_bottom) + scene_before) as f32;
        (stack_h - c_layout_h).abs() <= c_tol && (stack_h - cp.h).abs() <= c_tol
    }

    /// Something inside row `ri` is leaving. Leaving nodes follow the ones that stay, so they
    /// needn't sit in one run after it.
    fn holds_exiting(&self, ri: usize) -> bool {
        self.tree.walk_preorder(ri).skip(1).any(|i| self.is_exiting(self.tree.node(i).id))
    }
}
