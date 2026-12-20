//! Where a frame presents each growth row: its top offset, its height and its bottom feather
//! mask, per node index, from its stack's tracks.
use super::*;

#[inline]
fn settled_top_tol(y: f64, top_rel: f64) -> f32 {
    (1e-3_f32).max((y.abs().max(top_rel.abs()) as f32) * (8.0 * f32::EPSILON))
}

#[inline]
fn is_within_settled_top_tol(diff: f32, y: f64, top_rel: f64) -> bool {
    diff.is_finite() && y.is_finite() && top_rel.is_finite() && diff.abs() <= settled_top_tol(y, top_rel)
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

/// Split-borrow variant of [`RuntimeCore::virtual_growth_origin`] for callers holding `&mut rt.paint`.
#[inline]
#[doc(hidden)] pub fn virtual_growth_origin_in(
    nodes: &[Node],
    motion: &tracks::MotionState,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    i: usize,
) -> f64 {
    let n = &nodes[i];
    if n.virtual_list() && n.growth.is_some() && motion.stacks.contains_key(&n.id) {
        virtuals
            .get(n.path.as_str())
            .filter(|v| v.uses_growth_rows())
            .map_or(0.0, crate::el::virtual_list::VirtualList::scene_origin)
    } else {
        0.0
    }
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
}

impl RuntimeCore {
    /// Device-pixel top clip edge for lifted fold row `i` (`GrowTrack::hide_above`), flush with
    /// its held/sticky header's painted top edge (exact continuous `f32`, matching `r[3]`) so
    /// lifted body content never peeks above the header and fractional `r[1]` never slices off
    /// the top of the header itself.
    #[doc(hidden)] pub fn fold_lift_clip_top_px(&self, i: usize, r: [f32; 4], k: f32) -> f32 {
        let Some(path) = self.motion.fold_headers.get(&self.tree.node(i).id) else {
            return r[1];
        };
        let Some(&h) = self.tree.path_ids.get(path.as_str()).and_then(|id| self.tree.node_index.get(id)) else {
            return r[1];
        };
        if h == i || !self.tree.contains_descendant(i, h) {
            return r[1];
        }
        let (ht, it) = (self.node_target(h), self.node_target(i));
        let inset = (ht[1] - it[1]).max(0.0);
        let mut top = r[1] + inset * k;
        // When the header is stuck or held below the viewport's top edge (unscaled viewport),
        // align the top clip to the header's stuck top (never past its bottom-clamped stop
        // inside `r`) so lifted body text never leaks above a stuck nested header.
        if (k - self.env.scale).abs() <= 1e-4
            && self.tree.has_sticky
            && let Some(sf) = self.scroll.sticky_frame.get(i)
            && sf[0].is_finite()
            && let Some((crate::el::StickyEdge::Top, st_inset, tail)) = self.scroll.sticky_y_of(&self.tree.nodes, h)
        {
            let hdr_h = (ht[3] - ht[1]).max(0.0);
            let eff_inset = if tail { st_inset - hdr_h } else { st_inset };
            let stuck_top = (sf[0] + eff_inset) * k;
            let below_hdr = (it[3] - ht[3]).max(0.0);
            let max_top = r[3] - (hdr_h + below_hdr) * k;
            if stuck_top > top {
                top = stuck_top.min(max_top).max(top);
            }
        }
        top
    }

    #[doc(hidden)] pub fn growth_feather(&self, i: usize) -> f32 {
        (self.paint.row_mask_at(i) * self.env.scale).clamp(0.0, 65504.0)
    }

    /// Exact wide `f64` origin `v.scene_origin()` restored on growth-row virtual list `i`
    /// (rebased against the viewport's wide `f64` scroll offset in `scroll_pose`): what its
    /// rows' scene rects leave out.
    #[inline]
    #[doc(hidden)] pub fn virtual_growth_origin(&self, i: usize) -> f64 {
        virtual_growth_origin_in(&self.tree.nodes, &self.motion, &self.commit.virtuals, i)
    }

    /// Exact `f64` rounding residual lost by `scene_rect.y = v.scene_y(local.y)` in `f32`
    /// for a direct child `i` of a growth-row virtual list (`0.0` when exact).
    #[inline]
    #[doc(hidden)] pub fn virtual_child_sub_err(&self, i: usize) -> f64 {
        let n = self.tree.node(i);
        let Some(p) = n.parent() else { return 0.0 };
        let pn = self.tree.node(p);
        if !pn.virtual_list() || pn.growth.is_none() || self.is_exiting(n.id) || !self.motion.stacks.contains_key(&pn.id) {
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
        {
            return;
        }
        self.place_growth_rows_cold();
    }

    #[inline(never)]
    fn place_growth_rows_cold(&mut self) {
        let n_nodes = self.tree.nodes.len();
        if self.motion.stacks.is_empty() {
            if !self.scroll.fold_sections.is_empty() {
                self.scroll.fold_sections.retain(|(row, section), _| {
                    self.tree.node_index.contains_key(row) && self.tree.node_index.contains_key(section)
                        && (self.motion.grows.get(row).is_some_and(|g| g.shutting_fold())
                            || self.tree.node_index.get(row).is_some_and(|&ri| {
                                { let t = self.tree.geom(&self.commit.layout).target(&self.tree.nodes, ri); self.paint.row_h_at(ri) > (t[3] - t[1]) + 0.5 }
                            }))
                });
            }
            if !self.motion.fold_headers.is_empty() {
                self.motion.fold_headers.retain(|id, _| {
                    self.tree.node_index.contains_key(id)
                        && self.motion.grows.get(id).is_some_and(GrowTrack::has_lift)
                });
            }
            self.apply_frozen_ride_dy(n_nodes, false);
            return;
        }
        for stack in self.motion.stacks.values_mut() {
            if !stack.shut_exits.is_empty() {
                stack.shut_exits.retain(|id| {
                    matches!(self.scene.phase(*id), Some(PresencePhase::Exiting { .. }))
                });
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
                .filter_map(|&cid| self.tree.node_index.get(&cid).copied().map(|ci| (ci, cid))),
        );
        if stack_order.len() > 1 {
            rune_core::sort::small_sort_unstable_by(&mut stack_order, |a, b| b.0 < a.0);
        }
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
            let cp_exact = self.scene.exact_rect(cn.id);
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
                    self.scene.exact_rest_with_y_f64(cn.id).is_none_or(|(er, ry64)| {
                        er.x == cp.x
                            && er.y == cp.y
                            && er.w == cp.w
                            && self.scene.exact_y_f64(cn.id) == Some(ry64)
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
            let cached_prefix = if can_elide_prefix
                && stack.place_prefix > 0
                && stack.place_prefix <= stack.settled_prefix
                && stack.place_prefix <= stack.order.len()
                && stack.place_prefix_stamp == stamp
                && !self.scene.has_pending_present()
                && (cur_touch_seq == stack.place_prefix_touch_seq
                    || store.touches_since(stack.place_prefix_touch_seq).is_some_and(|(h, t)| {
                        h.len() + t.len() <= 64
                            && !h.iter().chain(t).any(|&(aid, _)| {
                                self.tree.node_index.get(&aid).is_some_and(|&ri| {
                                    ri == ci
                                        || (self.tree.node(ri).parent() == Some(ci)
                                            && ri <= stack.place_prefix_max_ri)
                                })
                            })
                    }))
                && (store.active_len() == 0
                    || (store.active_len() <= 64
                        && !store.active().any(|(aid, pid)| {
                            props::is_spatial_prop(pid)
                                && aid != cid
                                && self.tree.node_index.get(&aid).is_some_and(|&ri| {
                                    self.tree.node(ri).parent() == Some(ci)
                                        && ri <= stack.place_prefix_max_ri
                                })
                        })))
            {
                stack.place_prefix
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
                    let dri = *self.tree.node_index.get(did).expect("cached place_prefix missing node_index");
                    let drn = self.tree.node(dri);
                    let dt = self.tree.geom(&self.commit.layout).target(&self.tree.nodes, dri);
                    let dri_h = self.tree.geom(&self.commit.layout).h(drn);
                    let dpres_h = f64::from(dg.h).max(0.0);
                    let dpres_f = dpres_h as f32;
                    let dtop_rel = f64::from(stack.tops.get(did).copied().unwrap_or(0.0)) - scene_before;
                    debug_assert!(is_within_settled_top_tol((dbg_y - dtop_rel) as f32, dbg_y, dtop_rel));
                    debug_assert!((dpres_f - (dt[3] - dt[1])).abs() <= 1e-4 && (dpres_f - dri_h).abs() <= 1e-4);
                    debug_assert!(dg.is_fully_idle() && !dg.streaming && !dg.shut());
                    debug_assert!(!self.is_exiting(drn.id) && (self.paint.edge_top.is_empty() || !self.paint.edge_top.contains_key(did)));
                    debug_assert!(!drn.has_live_rect() && !node_has_spatial_anim(self.scene.store(), drn.id) && self.scene.rest(drn.id).is_none());
                    let drp = self.scene.exact_rect(drn.id).expect("cached place_prefix missing exact_rect");
                    debug_assert!((drp.h - dpres_f).abs() <= 1e-4);
                    let drel_y = f64::from(drp.y) - f64::from(dbg_cp.y);
                    debug_assert!((drel_y - dtop_rel).abs() <= 1e-3 || (drel_y - dbg_y).abs() <= 1e-3);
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
                let top_rel = f64::from(stack.tops.get(id).copied().unwrap_or(0.0)) - scene_before;
                let cur = y;
                if let Some(&ri) = self.tree.node_index.get(id) {
                    let target = self.tree.geom(&self.commit.layout).target(&self.tree.nodes, ri);
                    let row_unsettled = (presented_h - (target[3] - target[1])).abs() > 1e-4
                        || stack.row_margin_unsettled(id, g.h);
                    any_row_unsettled |= row_unsettled;
                    let diff64 = cur - top_rel;
                    let diff = diff64 as f32;
                    let top_ok = is_within_settled_top_tol(diff, cur, top_rel);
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
                        && (presented_h - ri_h).abs() <= 1e-4
                        && !g.streaming
                        && !g.shut()
                        && g.is_fully_idle()
                        && !self.is_exiting(rn.id)
                        && !rn.has_live_rect()
                        && (self.paint.edge_top.is_empty() || !self.paint.edge_top.contains_key(id))
                        && !node_has_spatial_anim(self.scene.store(), rn.id)
                        && self.scene.rest(rn.id).is_none()
                        && cp_exact.zip(self.scene.exact_rect(rn.id)).is_some_and(|(cp, rp)| {
                            let rel_y = f64::from(rp.y) - f64::from(cp.y);
                            (rp.h - presented_h).abs() <= 1e-4
                                && ((rel_y - top_rel).abs() <= 1e-3 || (rel_y - cur).abs() <= 1e-3)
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
                    let folded = landed && self.holds_exiting(ri);
                    if landed && !folded { emptied.push(*id); }
                    if spec.edge.clip && !overflows && (g.h < g.target - 0.01 || g.mask > 0.01 || withheld > 0.01 || rewrap || g.shutting_fold() || folded) {
                        let grow_k = if g.moving() {
                            ((g.target - g.h).max(0.0) * 0.25)
                                .max(g.mask / spec.edge.mask_max.max(1.0))
                                .clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let reveal_k = if withheld > 0.01 && grow_k < 1.0 {
                            self.motion.subtree_reveal_remaining(&self.tree, &self.scene, self.time_scale, ri)
                        } else {
                            0.0
                        };
                        let motion_k = grow_k.max(reveal_k);
                        let withheld_floor = spec.edge.floor + (spec.edge.mask_max * 0.5 - spec.edge.floor).max(0.0) * motion_k;
                        let mut want = g.mask.max(withheld.min(withheld_floor)).max(if rewrap { spec.edge.floor } else { 0.0 });
                        if (g.streaming || g.paced()) && g.target >= g.h - 1e-3 {
                            let lead = g.text_lead();
                            let bottom = g.h + lead;
                            if self.tree.node(ri).vis.adaptive_stream.is_some() {
                                want = want.min(g.text_feather(spec.edge.mask_max));
                            }
                            want += 1.55 * lead;
                            if !self.paint.edge_top.is_empty() && let Some(&top) = self.paint.edge_top.get(id) {
                                want = want.min((bottom - top).max(0.0));
                            }
                            let top = self.paint.edge_top.entry(*id).or_insert(f32::NEG_INFINITY);
                            *top = (*top).max(bottom - want);
                        } else if !self.paint.edge_top.is_empty() {
                            self.paint.edge_top.remove(id);
                        }
                        self.paint.row_mask[ri] = want;
                        self.paint.mark_growth_dirty(ri);
                    } else if spec.edge.clip && !overflows && (g.streaming || g.paced()) && g.target >= g.h - 1e-3 {
                        let top = self.paint.edge_top.entry(*id).or_insert(f32::NEG_INFINITY);
                        *top = (*top).max(g.h);
                    } else if !self.paint.edge_top.is_empty() {
                        self.paint.edge_top.remove(id);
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
                for (id, dy) in stack.slides.shifts() {
                    if let Some(&i) = self.tree.node_index.get(&id) {
                        self.paint.row_dy[i] += dy;
                        self.paint.mark_growth_dirty(i);
                        if dy != 0.0 || !self.paint.row_dy_exact.is_empty() {
                            self.paint.ensure_row_phases(n_nodes);
                            self.paint.row_dy_exact[i] += f64::from(dy);
                        }
                    }
                }
            }
            let touch_changed = cur_touch_seq != stack.place_prefix_touch_seq;
            if !can_elide_prefix || new_place_prefix != cached_prefix || cached_prefix == 0 || touch_changed {
                let had_cached = stack.place_prefix > 0;
                if ((can_elide_prefix && new_place_prefix > 0) || had_cached)
                    && let Some(stack) = self.motion.stacks.get_mut(&cid)
                {
                    if can_elide_prefix && new_place_prefix > 0 {
                        stack.place_prefix = new_place_prefix;
                        stack.place_prefix_y = new_place_y;
                        stack.place_prefix_max_ri = new_place_max_ri;
                        stack.place_prefix_touch_seq = cur_touch_seq;
                        stack.place_prefix_stamp = stamp;
                    } else {
                        stack.invalidate_place_prefix();
                    }
                }
            }
        }
        if any_row_unsettled || !self.paint.row_after_phase_pt.is_empty() {
            let stack_count = stack_order.len();
            for idx in 0..stack_count {
                let mut cur = self.tree.node(stack_order[idx].0).parent();
                while let Some(p) = cur {
                    let pn = self.tree.node(p);
                    if pn.scroll.is_some() || pn.growth.is_some() {
                        break;
                    }
                    if !pn.virtual_list() {
                        let vertical = crate::runtime::commit::apply::node_stacks_forward_vertically(
                            &self.commit.layout,
                            pn,
                        );
                        if vertical
                            && !stack_order[stack_count..].iter().any(|&(existing, _)| existing == p)
                        {
                            stack_order.push((p, pn.id));
                        }
                    }
                    cur = pn.parent();
                }
            }
            for idx in stack_count..stack_order.len() {
                let p = stack_order[idx].0;
                let mut cum_dy = 0.0f64;
                let mut cum_phase = 0.0f64;
                for ch in self.tree.children(p) {
                    let cn = self.tree.node(ch);
                    if cn.in_flow() && !self.is_exiting(cn.id) {
                        if cum_dy.abs() > 1e-6 || cum_phase != 0.0 {
                            self.paint.ensure_growth_rows_tracked(n_nodes);
                            self.paint.row_dy[ch] += cum_dy as f32;
                            self.paint.mark_growth_dirty(ch);
                            self.paint.ensure_row_phases(n_nodes);
                            self.paint.row_dy_exact[ch] += cum_dy;
                            self.paint.row_phase_pt[ch] += cum_phase;
                            self.paint.row_after_phase_pt[ch] += cum_phase;
                        }
                        let deficit = crate::runtime::commit::apply::compute_nested_growth_deficit(
                            &self.tree.nodes,
                            self.commit.memo.present_len,
                            self.tree.geom(&self.commit.layout),
                            &self.commit.virtuals,
                            &self.motion,
                            |nid| self.is_exiting(nid),
                            ch,
                        )
                        .0;
                        cum_dy -= deficit;
                        cum_phase += self.subtree_pinned_after_delta(ch);
                    }
                }
            }
        }
        stack_order.clear();
        self.motion.order_scratch = stack_order;
        // The height spring may finish before the presence fade. The row has left
        // stack.order (including its gap), but its retained paint must stay clipped.
        for id in self.scene.exiting() {
            if let Some(&i) = self.tree.node_index.get(id)
                && self.tree.node(i).parent().is_some_and(|p| {
                    self.motion
                        .stacks
                        .get(&self.tree.node(p).id)
                        .is_some_and(|stack| stack.shut_exits.contains(id))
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
        if !emptied.is_empty() {
            for id in emptied {
                if let Some(g) = self.motion.grows.get_mut(&id) { g.forget_folded(); }
            }
            self.motion.mark_growth_active();
        }
        if !self.scroll.fold_sections.is_empty() {
            self.scroll.fold_sections.retain(|(row, section), _| {
                self.tree.node_index.contains_key(row) && self.tree.node_index.contains_key(section)
                    && (self.motion.grows.get(row).is_some_and(|g| g.shutting_fold())
                        || self.tree.node_index.get(row).is_some_and(|&ri| {
                            { let t = self.tree.geom(&self.commit.layout).target(&self.tree.nodes, ri); self.paint.row_h_at(ri) > (t[3] - t[1]) + 0.5 }
                        }))
            });
        }
        // A fold's lifted contents (`GrowTrack::hide_above`) draw that far up inside it, all but
        // the header it shuts under.
        for idx in 0..self.paint.row_lifts().len() {
            let (ri, lift) = self.paint.row_lifts()[idx];
            let ri_exiting = self.tree.is_exiting(ri);
            for k in self.tree.children(ri).filter(|&k| self.tree.is_present(k) || ri_exiting) {
                self.paint.row_dy[k] -= lift;
                self.paint.mark_growth_dirty(k);
                if !self.paint.row_dy_exact.is_empty() {
                    self.paint.row_dy_exact[k] -= f64::from(lift);
                }
            }
            let header = self.motion.fold_headers.get(&self.tree.node(ri).id).and_then(|p| self.tree.path_ids.get(p.as_str())).and_then(|id| self.tree.node_index.get(id));
            if let Some(&h) = header.filter(|&&h| h != ri && (self.tree.is_present(h) || ri_exiting) && self.tree.contains_descendant(ri, h)) {
                self.paint.row_dy[h] += lift;
                self.paint.mark_growth_dirty(h);
                if !self.paint.row_dy_exact.is_empty() {
                    self.paint.row_dy_exact[h] += f64::from(lift);
                }
            }
        }
        // `El::ride_bottom`: an element rides its growth row's presented bottom, never above
        // `min_top` (unless its layout already puts it there). Live rows at their layout move
        // nothing; exiting elements preserve the `ride_bottom` offset they held before exit start
        // so removing them mid-ride neither snaps them back nor pushes them with a shrinking row.
        let any_ride_phase = !self.paint.row_after_phase_pt.is_empty();
        if self.tree.has_ride_bottom && (any_row_unsettled || any_ride_phase) {
            for i in 0..n_nodes {
                use crate::el::RowBottom;
                let Some(ride) = self.tree.node(i).cold.get().and_then(|c| c.ride_bottom) else { continue };
                let id = self.tree.node(i).id;
                if self.subtree_exiting(i) {
                    if any_row_unsettled
                        && let Some(&frozen) = self.motion.ride_dy.get(&id)
                    {
                        let mut anc_dy = 0.0f64;
                        let mut cur = self.tree.node(i).parent();
                        while let Some(anc) = cur {
                            if self.tree.node(anc).scroll.is_some()
                                || (self.paint.row_h[anc] >= 0.0
                                    && self.tree.node(anc).growth.is_none()
                                    && !self.tree.node(anc).cold.get().is_some_and(|c| c.ride_bottom == Some(RowBottom::Stretch)))
                            {
                                break;
                            }
                            anc_dy += if !self.paint.row_dy_exact.is_empty() {
                                self.paint.row_dy_exact_at(anc)
                            } else {
                                f64::from(self.paint.row_dy_at(anc))
                            };
                            cur = self.tree.node(anc).parent();
                        }
                        let rem64 = f64::from(frozen) - anc_dy;
                        let rem = rem64 as f32;
                        if rem.abs() > 1e-4 {
                            self.paint.row_dy[i] += rem;
                            self.paint.mark_growth_dirty(i);
                            if !self.paint.row_dy_exact.is_empty() {
                                self.paint.row_dy_exact[i] += rem64;
                            }
                        }
                    }
                    continue;
                }
                let mut cur = self.tree.node(i).parent();
                let mut applied: Option<f32> = None;
                let mut carried_dy = if !self.paint.row_dy_exact.is_empty() {
                    self.paint.row_dy_exact_at(i)
                } else {
                    f64::from(self.paint.row_dy_at(i))
                };
                let mut carried_phase = self.paint.row_phase_pt_at(i);
                while let Some(anc) = cur {
                    if self.tree.node(anc).scroll.is_some() { break; }
                    if self.paint.row_h[anc] >= 0.0 && self.tree.node(anc).growth.is_none()
                        && !self.tree.node(anc).cold.get().is_some_and(|c| c.ride_bottom == Some(RowBottom::Stretch))
                    {
                        let anct = self.tree.geom(&self.commit.layout).target(&self.tree.nodes, anc);
                        let layout_h = anct[3] - anct[1];
                        let delta = self.paint.row_h[anc] - layout_h;
                        let RowBottom::Move { min_top_bits } = ride else {
                            // Apply the row's actual displacement to the painted frame only.
                            // Its own children (including bottom riders) still use the row.
                            if any_row_unsettled && delta.abs() > 1e-4 && self.paint.row_h[i] < 0.0 {
                                self.paint.row_h[i] = (self.tree.geom(&self.commit.layout).h(self.tree.node(i)) + delta).max(0.0);
                                self.paint.mark_growth_dirty(i);
                            }
                            break;
                        };
                        let phase_delta = (self.paint.row_after_phase_pt_at(anc) - self.paint.row_phase_pt_at(anc))
                            - carried_phase;
                        if phase_delta.abs() > 1e-9 {
                            self.paint.ensure_row_phases(n_nodes);
                            self.paint.row_phase_pt[i] += phase_delta;
                            self.paint.mark_growth_dirty(i);
                        }
                        if any_row_unsettled {
                            let min_top = f32::from_bits(min_top_bits);
                            let local_y = self.tree.geom(&self.commit.layout).target(&self.tree.nodes, i)[1] - anct[1];
                            let deficit = self.nested_growth_height_delta(i);
                            let effective_layout_h = if deficit > 0.0 {
                                (layout_h - deficit).max(self.paint.row_h[anc].min(layout_h)).max(0.0)
                            } else {
                                (layout_h - deficit).max(0.0)
                            };
                            let total_shift64 = (f64::from(self.paint.row_h[anc]) - f64::from(effective_layout_h))
                                .max(f64::from((min_top - local_y).min(0.0)));
                            let shift64 = total_shift64 - carried_dy;
                            let shift = shift64 as f32;
                            if shift.abs() > 1e-4 {
                                self.paint.row_dy[i] += shift;
                                self.paint.mark_growth_dirty(i);
                                if !self.paint.row_dy_exact.is_empty() || phase_delta.abs() > 1e-9 {
                                    self.paint.ensure_row_phases(n_nodes);
                                    self.paint.row_dy_exact[i] += shift64;
                                }
                            }
                            if total_shift64.abs() > 1e-4 || carried_dy.abs() > 1e-4 {
                                applied = Some(total_shift64 as f32);
                            }
                        }
                        break;
                    }
                    carried_dy += if !self.paint.row_dy_exact.is_empty() {
                        self.paint.row_dy_exact_at(anc)
                    } else {
                        f64::from(self.paint.row_dy_at(anc))
                    };
                    carried_phase += self.paint.row_phase_pt_at(anc);
                    cur = self.tree.node(anc).parent();
                }
                if let Some(total) = applied {
                    self.motion.ride_dy.insert(id, total);
                } else {
                    self.motion.ride_dy.remove(&id);
                }
            }
        }
        self.apply_frozen_ride_dy(n_nodes, any_row_unsettled);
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
        if !self.motion.fold_headers.is_empty() {
            let lifted: Vec<NodeId> = self.paint.row_lifts().iter().map(|&(ri, _)| self.tree.node(ri).id).collect();
            self.motion.fold_headers.retain(|id, _| {
                self.tree.node_index.contains_key(id)
                    && (lifted.contains(id) || self.motion.grows.get(id).is_some_and(GrowTrack::has_lift))
            });
        }
    }

    /// Returns `true` when growth stack `ci` and all of its mounted rows sit at rest at their
    /// exact layout geometry with no active animations, margins, masks, lifts, exits, seams, or
    /// causal phases, allowing `place_growth_rows` to leave `row_dy`/`row_h`/`row_mask` empty.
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
        {
            return false;
        }
        let cn = self.tree.node(ci);
        let store = self.scene.store();
        if store.is_node_animating(cn.id) {
            return false;
        }
        let Some(cp) = self.scene.exact_rect(cn.id) else {
            return false;
        };
        let ct = self.node_target(ci);
        let c_layout_h = ct[3] - ct[1];
        if (cp.h - c_layout_h).abs() > 1e-4 {
            return false;
        }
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
            let Some(g) = self.motion.grows.get(id) else {
                continue;
            };
            if g.moving()
                || g.streaming
                || g.paced()
                || g.shut()
                || g.shutting_fold()
                || g.mask > 0.01
                || g.lift() > 0.0
                || stack.row_margin_unsettled(id, g.h)
            {
                return false;
            }
            if !first_row {
                y += f64::from(stack.gap);
            }
            first_row = false;
            let (mt, mb) = stack.row_margin(id, g.h);
            y += f64::from(mt);
            let Some(&ri) = self.tree.node_index.get(id) else {
                return false;
            };
            let rn = self.tree.node(ri);
            if store.is_node_animating(rn.id) {
                return false;
            }
            let Some(rp) = self.scene.exact_rect(rn.id) else {
                return false;
            };
            let rt = self.node_target(ri);
            let target_h = rt[3] - rt[1];
            if (g.h - g.target).abs() > 1e-4
                || (g.h - target_h).abs() > 1e-4
                || (rp.h - g.h).abs() > 1e-4
                || (!stack.pending_heights.is_empty() && stack.pending_heights.contains_key(id) && self.node_h(rn) > g.h + 0.01)
            {
                return false;
            }
            let top_rel = f64::from(stack.tops.get(id).copied().unwrap_or(0.0)) - scene_before;
            let diff = (y - top_rel) as f32;
            if !is_within_settled_top_tol(diff, y, top_rel) {
                return false;
            }
            let rel_y = f64::from(rp.y) - f64::from(cp.y);
            if (rel_y - top_rel).abs() > 1e-3 && (rel_y - y).abs() > 1e-3 {
                return false;
            }
            y += f64::from(g.h) + f64::from(mb);
        }
        let stack_h = (y + f64::from(stack.pad_bottom) + scene_before) as f32;
        (stack_h - c_layout_h).abs() <= 1e-4 && (stack_h - cp.h).abs() <= 1e-4
    }

    /// Restores frozen `El::ride_bottom` offsets for exiting nodes (even once stacks settle or
    /// disappear) and drops stale entries for unmounted or settled live nodes.
    fn apply_frozen_ride_dy(&mut self, n_nodes: usize, keep_live: bool) {
        if self.motion.ride_dy.is_empty() {
            return;
        }
        let mut ride_dy = std::mem::take(&mut self.motion.ride_dy);
        ride_dy.retain(|&id, &mut dy| {
            let Some(&i) = self.tree.node_index.get(&id) else { return false };
            if self.subtree_exiting(i) {
                if !keep_live {
                    self.paint.ensure_growth_rows(n_nodes);
                    self.paint.row_dy[i] += dy;
                    if !self.paint.row_dy_exact.is_empty() {
                        self.paint.row_dy_exact[i] += f64::from(dy);
                    }
                }
                return true;
            }
            keep_live && self.tree.node(i).cold.get().and_then(|c| c.ride_bottom).is_some()
        });
        self.motion.ride_dy = ride_dy;
    }

    /// Signed height deficit (`layout_h - presented_h`) of nested growth stacks (including
    /// vertical growth-row virtual lists) inside node `root`'s live in-flow subtree.
    fn nested_growth_height_delta(&self, root: usize) -> f32 {
        crate::runtime::commit::apply::compute_nested_growth_deficit(
            &self.tree.nodes,
            self.commit.memo.present_len,
            self.geom(),
            &self.commit.virtuals,
            &self.motion,
            |nid| self.is_exiting(nid),
            root,
        )
        .0 as f32
    }

    /// Aggregate causal pinned-growth phase (`pinned_lead + sum(pinned_after)`) across top-most
    /// live in-flow vertical growth stacks at or under `root`, stopping at nested scrollports,
    /// non-growth virtual lists, and exiting subtrees. Vertical containers sum child phases while
    /// horizontal/parallel containers compare `max(cur_h) - max(prev_h)` across live in-flow
    /// children so neither overtaking nor side-by-side stacks overcount.
    fn subtree_pinned_after_delta(&self, root: usize) -> f64 {
        fn visit(core: &RuntimeCore, idx: usize) -> f64 {
            let node = core.tree.node(idx);
            let non_growth_virtual = node.virtual_list()
                && !core
                    .commit
                    .virtuals
                    .get(node.path.as_str())
                    .is_some_and(crate::el::virtual_list::VirtualList::uses_growth_rows);
            if !node.in_flow()
                || node.scroll.is_some()
                || non_growth_virtual
                || core.is_exiting(node.id)
            {
                return 0.0;
            }
            if node.growth.is_some()
                && let Some(stack) = core.motion.stacks.get(&node.id)
            {
                return stack.pinned_lead + stack.pinned_after.values().copied().sum::<f64>();
            }
            let vertical = crate::runtime::commit::apply::node_stacks_vertically(
                &core.commit.layout,
                node,
            );
            let mut sum = 0.0f64;
            let mut max_cur_h = 0.0f64;
            let mut max_prev_h = 0.0f64;
            for k in core.tree.children(idx) {
                let child = core.tree.node(k);
                let in_flow_live = child.in_flow() && !core.is_exiting(child.id);
                let cur_h = if !vertical && in_flow_live {
                    f64::from(core.node_h(child).max(0.0))
                } else {
                    0.0
                };
                let phase = visit(core, k);
                if vertical {
                    sum += phase;
                } else if in_flow_live {
                    let prev_h = (cur_h - phase).max(0.0);
                    max_cur_h = max_cur_h.max(cur_h);
                    max_prev_h = max_prev_h.max(prev_h);
                }
            }
            let combined = if vertical { sum } else { max_cur_h - max_prev_h };
            if combined.abs() <= 1e-9 { 0.0 } else { combined }
        }
        if self.motion.stacks.is_empty() || root >= self.tree.nodes.len() {
            return 0.0;
        }
        visit(self, root)
    }

    /// Something inside row `ri` is leaving. Leaving nodes follow the ones that stay, so they
    /// needn't sit in one run after it.
    fn holds_exiting(&self, ri: usize) -> bool {
        self.tree.walk_preorder(ri).skip(1).any(|i| self.is_exiting(self.tree.node(i).id))
    }
}
