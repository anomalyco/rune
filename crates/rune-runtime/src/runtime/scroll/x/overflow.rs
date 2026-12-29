//! Horizontal viewport overflow measurement, per-frame x-axis stepping, and `Tx::scroll_into_view`
//! horizontal reveal.
use super::*;

impl requests::ScrollTables {
    /// Steps viewport `id`'s horizontal limit and momentum once `overflow` is known.
    /// Returns `(moving, hand_stepped, scroll_motion)`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn step_x_state(
        &mut self,
        id: NodeId,
        overflow: f64,
        dt: f32,
        catch_up: bool,
        scale: f64,
        land_wheel: bool,
        now: f64,
        track_hand: bool,
        allow_rubber: bool,
        instant: bool,
        settled: bool,
        shared_t_stop: Option<f64>,
    ) -> (bool, bool, bool) {
        let Some(st) = self.scrolls.get_mut(&id) else {
            return (false, false, false);
        };
        st.x.max = super::super::snap::clamp_max(overflow);
        if !st.x.offset.is_finite() {
            st.x.offset = scroll_offset::clamp_axis_offset(st.x.offset, st.x.max);
        }
        let (was_wheel, before) = (matches!(st.x.motion, XMotion::Wheel(_)), st.x.offset);
        let elastic = st.coast_elastic[0] && matches!(st.x.motion, XMotion::Momentum(_) | XMotion::Rest);
        if !elastic {
            st.coast_elastic[0] = false;
            st.coast_decel[0] = 0.0;
            st.coast_keep_reduced[0] = false;
        }
        let hand = track_hand
            && (was_wheel
                || matches!(st.x.motion, XMotion::Momentum(_))
                || elastic
                || (matches!(st.x.motion, XMotion::Glide { snap: true, .. }) && st.hand_at(now)));
        let defer_x = st.defer_upper_clamp[0];
        let max = if defer_x { st.x.max.max(st.x.offset).max(f64::from(f32::MAX) * 0.5) } else { st.x.max };
        let stepped = if elastic {
            let brake = scroll_fling::CoastBrake::from_decel(st.coast_decel[0], shared_t_stop);
            st.x.motion.step_elastic(&mut st.x.offset, max, dt, allow_rubber, instant, brake)
        } else if let Some(stepped) = scroll_offset::step_x_tween(st, max, dt, settled) {
            stepped
        } else {
            let frame = mode::XFrame {
                spring: st.spring,
                dt,
                catch_up,
                scale,
                land_wheel,
                settled,
            };
            st.x.motion.step(&mut st.x.offset, max, frame)
        };
        if elastic && !stepped.moving {
            st.coast_elastic[0] = false;
            st.coast_decel[0] = 0.0;
            if !st.snap.was_coasting(true) {
                st.coast_keep_reduced[0] = false;
            }
        }
        if !matches!(st.x.motion, XMotion::Glide { snap: true, .. }) {
            st.fling_snap[0] = false;
        }
        if stepped.by_hand {
            st.moved();
        }
        if let Some(source) = stepped.source {
            st.note_source(source);
        }
        let moving = stepped.moving;
        let elastic_motion = elastic && (moving || (st.x.offset - before).abs() > 1e-6);
        if elastic_motion {
            st.frame_scroll_motion = true;
        }
        if !st.coast_elastic[0] {
            let clamped = if defer_x {
                if st.x.offset.is_finite() { st.x.offset.max(0.0) } else { 0.0 }
            } else {
                scroll_offset::clamp_axis_offset(st.x.offset, st.x.max)
            };
            if !st.x.offset.is_finite() || (clamped - st.x.offset).abs() > 1e-6 {
                st.x.offset = clamped;
                st.note_source(crate::ScrollSource::Programmatic);
            }
        } else if !st.x.offset.is_finite() {
            st.x.offset = scroll_offset::clamp_axis_offset(st.x.offset, st.x.max);
        }
        let hand_stepped =
            hand && dt > 0.0 && ((st.x.offset - before).abs() > 1e-6 || (was_wheel && moving));
        (moving, hand_stepped, elastic_motion || stepped.source.is_some())
    }
}

impl RuntimeCore {
    /// End-edge padding + laid-out border inset of horizontal scroll viewport `i` (points),
    /// clamped at 0 (physical right in LTR, physical left in RTL).
    #[inline]
    #[doc(hidden)] pub fn scroll_end_inset_x(&self, i: usize) -> f32 {
        let ins = self.node_inset(self.tree.node(i));
        (match self.tree.node(i).flow() {
            crate::el::Flow::Ltr => ins[2],
            crate::el::Flow::Rtl => ins[0],
        })
        .max(0.0)
    }

    /// How far horizontal viewport `i`'s content reaches past its end edge (its right, or its
    /// left right to left), negative while it fits.
    #[doc(hidden)] pub fn scroll_overflow_x(&self, i: usize) -> f64 {
        let view = self.node_target(i);
        let flow = self.tree.node(i).flow();
        let end_pad = f64::from(self.scroll_end_inset_x(i));
        let s = self.env.scale;
        let mut content_w = self
            .scroll_children(i)
            .map(|c| {
                let child = self.tree.node(c);
                // A reflow can outlive the commit that narrowed the content. Clamp to
                // its current local layout edge, without counting paint offsets or scale.
                if self.scene.store().is_reflowing(child.id, prop::FRAME)
                    && let Some(frame) = self.scene_get_at(c, child.id, prop::FRAME)
                {
                    return f64::from(match flow {
                        crate::el::Flow::Ltr => frame.x + frame.w,
                        crate::el::Flow::Rtl => view[2] - view[0] - frame.x,
                    }) + end_pad;
                }
                let r = self.node_target(c);
                f64::from(match flow {
                    crate::el::Flow::Ltr => r[2] - view[0],
                    crate::el::Flow::Rtl => view[2] - r[0],
                }) + end_pad
            })
            .reduce(f64::max)
            .unwrap_or(0.0);
        // Per-line `LineLayout { nowrap: true }` can overflow a fixed-width wrapped text leaf.
        let vp_present = self.tree.is_present(i);
        let mut cur = self.tree.walk_preorder_skip(i);
        cur.next();
        while let Some(j) = cur.next() {
            let n = self.tree.node(j);
            if (vp_present && self.tree.is_exiting(j)) || self.is_exiting(n.id) || !self.scene_contains_at(j, n.id) {
                cur.skip_subtree(j);
                continue;
            }
            if let (Some(spec), Some(laid)) = (n.text_spec(), n.text_layout())
                && spec.cold.has_nowrap_line_layout()
            {
                let ins = self.node_inset(n);
                let nt = self.node_target(j);
                let inner_w = (nt[2] - nt[0] - ins[0] - ins[2]).max(0.0);
                let full_w = laid.view().full_width() / s;
                let caret_pad = if n.input.is_some() { 2.0 } else { 0.0 };
                match flow {
                    crate::el::Flow::Ltr if full_w > inner_w + 0.5 => {
                        let right =
                            nt[0] + ins[0] + full_w.ceil() + ins[2].max(caret_pad);
                        content_w = content_w.max(f64::from(right - view[0]) + end_pad);
                    }
                    crate::el::Flow::Rtl => {
                        if let Some((lo, _)) = laid.view().extent() {
                            let lo_pt = lo / s;
                            if lo_pt < -0.5 {
                                let left = nt[0] + ins[0] + lo_pt.floor()
                                    - ins[0].max(caret_pad);
                                content_w = content_w.max(f64::from(view[2] - left) + end_pad);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if (n.vis.clip.is_some() && n.vis.clip_axes.x())
                || (n.scroll.is_some() && n.scroll_axes.x())
            {
                cur.skip_subtree(j);
            }
        }
        content_w - f64::from(view[2] - view[0])
    }

    /// Steps viewport `i`'s horizontal limit and momentum, as `step_scroll` does the vertical.
    #[doc(hidden)] pub fn step_scroll_x(
        &mut self,
        i: usize,
        dt: f32,
        catch_up: bool,
        shared_t_stop: Option<f64>,
    ) -> bool {
        let id = self.tree.node(i).id;
        let overflow = self.scroll_overflow_x(i);
        if let Some(active) = self.step_touch_scroll(id, overflow, dt, true) {
            self.scroll.scroll_motion_frame = self.frame.last_outer_frame_id();
            return active;
        }
        let scale = f64::from(self.env.scale);
        let land_wheel = !self.wheel_glides();
        let track_hand = self.tracks_hand_scroll_hover();
        let allow_rubber = self.allows_rubber_band(id, true);
        let keep_reduced = self
            .scroll
            .scrolls
            .get(&id)
            .is_some_and(|st| st.coast_keep_reduced[0]);
        let instant = (self.reduced_motion && !keep_reduced) || self.settled;
        let (moving, hand_stepped, scroll_motion) = self.scroll.step_x_state(
            id, overflow, dt, catch_up, scale, land_wheel, self.clock, track_hand, allow_rubber,
            instant, self.settled, shared_t_stop,
        );
        if moving || hand_stepped || scroll_motion {
            self.scroll.scroll_motion_frame = self.frame.last_outer_frame_id();
        }
        if hand_stepped {
            self.note_hand_scroll_frame(id, self.clock);
        }
        moving
    }

    /// `Tx::scroll_into_view` on x: scrolls the nearest horizontal viewport around row `key`
    /// (within `scope`, when given) just far enough to show it, leaving its `El::scroll_margin`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn reveal_row_x(
        &mut self,
        app: &mut dyn AppDriver,
        scope: Option<&str>,
        key: &str,
        highlight: Option<&str>,
        instant: bool,
        exact_virtual: Option<(&str, &str)>,
        focus_ring: bool,
    ) {
        self.reveal_row_x_inner(app, scope, key, highlight, instant, exact_virtual, focus_ring, &[]);
    }

    /// [`Self::reveal_row_x`] respecting `r`'s per-viewport horizontal skip list.
    pub(crate) fn reveal_row_x_for(
        &mut self,
        app: &mut dyn AppDriver,
        r: &crate::runtime::ScrollReveal,
        instant: bool,
        exact_virtual: Option<(&str, &str)>,
    ) {
        self.reveal_row_x_inner(
            app,
            r.scope.as_deref(),
            &r.key,
            r.highlight.as_deref(),
            instant,
            exact_virtual,
            r.focus_ring,
            &r.skip_viewports,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn reveal_row_x_inner(
        &mut self,
        app: &mut dyn AppDriver,
        scope: Option<&str>,
        key: &str,
        highlight: Option<&str>,
        instant: bool,
        exact_virtual: Option<(&str, &str)>,
        focus_ring: bool,
        skip_viewports: &[(NodeId, crate::el::ScrollAxes)],
    ) {
        let mut was: Option<(NodeId, f64, Option<super::super::reveal::focus::PrevGlide>, f64, scroll_offset::GlideCurve)> = None;
        for pass in 0..4 {
            let mut estimated = false;
            let mut target_idx = None;
            let geometry = exact_virtual
                .map_or_else(
                    || self.resolve_reveal_target(scope, key, highlight),
                    |_| self.live(key).map(|i| (i, self.node_target(i), true)),
                )
                .map(|(i, [x0, _, x1, _], _)| (i, x0, (x1 - x0).max(0.0)))
                .and_then(|(i, target_x, target_w)| {
                    target_idx = Some(i);
                    let v = self
                        .scroll_viewport_x(i)
                        .filter(|&p| in_scope(&self.tree.node(p).path, scope))?;
                    let view = self.tree.node(v);
                    let vt = self.node_target(v);
                    let start = match view.flow() {
                        crate::el::Flow::Ltr => target_x - vt[0],
                        crate::el::Flow::Rtl => vt[2] - (target_x + target_w),
                    };
                    Some((
                        v,
                        f64::from(start),
                        f64::from(target_w),
                        f64::from(self.node_w(view)),
                    ))
                })
                .or_else(|| {
                    let (list, index) = exact_virtual.map_or_else(|| self.resolve_virtual_row(scope, key), |(lp, rk)| self.commit.virtuals.get(lp).and_then(|v| v.index_of(rk).map(|i| (v, i))))?;
                    if list.horizontal {
                        let id = *self.tree.path_ids.get(list.scroll_path.as_str())?;
                        let v = self.tree.slot_of_id(id)?;
                        estimated = true;
                        let left =
                            list.top + f64::from(list.pad_left) + list.item_offset(index);
                        let width = f64::from(list.item_extent(index));
                        Some((v, left, width, f64::from(list.viewport)))
                    } else if list.is_col_windowed() {
                        let sx_path = list.grid_scroll_x_path();
                        if !in_scope(sx_path, scope) {
                            return None;
                        }
                        let id = *self.tree.path_ids.get(sx_path)?;
                        let v = self.tree.slot_of_id(id)?;
                        let view = self.tree.node(v);
                        if !view.scroll_axes.x() {
                            return None;
                        }
                        estimated = true;
                        let col = index % list.grid_cols;
                        let stride_x =
                            f64::from(list.grid_cell_w) + f64::from(list.grid_col_gap.max(0.0));
                        let left = list.grid_left + f64::from(list.pad_left) + col as f64 * stride_x;
                        Some((v, left, f64::from(list.grid_cell_w), f64::from(self.node_w(view))))
                    } else {
                        None
                    }
                });
            let Some((v, left, width, viewport)) = geometry else {
                return;
            };
            let v_node = self.tree.node(v);
            if v_node.hidden() || skip_viewports.iter().any(|&(id, a)| id == v_node.id && a.x()) {
                return;
            }
            let (margin, id) = (
                self.apply_focus_ring_margin(
                    scroll_edge::reveal_margins_x(self.tree.node(v)),
                    target_idx,
                    v,
                    true,
                    viewport - width,
                    focus_ring,
                ),
                self.tree.node(v).id,
            );
            let max = super::super::snap::clamp_max(self.scroll_overflow_x(v));
            let focus_curve = (pass == 0)
                .then(|| self.focus_reveal_curve(v, focus_ring, instant))
                .flatten();
            let (cur, base, prev_glide) = {
                let Some(st) = self.scroll.scrolls.get_mut(&id) else {
                    return;
                };
                st.x.max = max;
                let base = if focus_curve.is_some() {
                    super::super::reveal::focus::glide_base_x(st, max)
                } else {
                    st.x.offset
                };
                (st.x.offset, base, super::super::reveal::focus::prev_glide_x(st, max))
            };
            let raw_offset = if focus_ring {
                scroll_edge::reveal_focus_sides(base, left, width, viewport, margin)
            } else {
                scroll_edge::reveal_sides(base, left, width, viewport, margin)
            }.clamp(0.0, max);
            if focus_curve.is_some() && !estimated && prev_glide.is_some() && (raw_offset - base).abs() <= 0.5 {
                return;
            }
            let offset = if estimated {
                if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    st.snap.clear_axis(true);
                }
                raw_offset
            } else if pass > 0 || (raw_offset - base).abs() > 1e-6 {
                let (ms, me) = scroll_edge::clamp_reveal_margins(margin, width, viewport);
                let vis_lo = left + width + me - viewport;
                let vis_hi = left - ms;
                self.snap_reveal_target(v, true, raw_offset, (vis_lo, vis_hi), max)
            } else {
                base
            };
            if focus_curve.is_some() && !estimated && prev_glide.is_some() && (offset - base).abs() <= 0.5 {
                return;
            }
            if let Some(curve) = focus_curve {
                was = Some((id, cur, prev_glide, viewport, curve));
            }
            if (offset - cur).abs() < 1e-6 && pass > 0 {
                break;
            }
            let stop_glide = focus_curve.is_some() && prev_glide.is_some();
            if offset.is_finite() && (!cur.is_finite() || (offset - cur).abs() > 1e-6 || stop_glide) {
                self.interrupt_scroll_coast(Some((id, true)));
            }
            if let Some(st) = self.scroll.scrolls.get_mut(&id)
                && (offset != st.x.offset || stop_glide)
            {
                let before = st.x.offset;
                st.x.offset = offset;
                st.x.motion = XMotion::Rest;
                st.tween[0] = None;
                st.moved();
                if offset != before {
                    st.note_source(crate::ScrollSource::Programmatic);
                }
            }
            let window = if pass == 0 {
                self.virtual_window_changed()
            } else {
                self.virtual_viewport_uncovered()
            };
            if !window {
                break;
            }
            self.commit_virtual_scroll(
                app,
                &Tx {
                    commit: if instant || was.is_some() {
                        Commit::Instant
                    } else {
                        Commit::Animate
                    },
                    ..Tx::default()
                },
            );
        }
        if let Some((id, start, prev_glide, viewport, curve)) = was
            && let Some(st) = self.scroll.scrolls.get_mut(&id)
            && (st.x.offset - start).abs() > 0.5
        {
            let end = st.x.offset;
            super::super::reveal::focus::launch_focus_glide_x(st, curve, start, end, viewport, prev_glide);
            if self.virtual_window_changed() {
                self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
            }
        }
    }
}
