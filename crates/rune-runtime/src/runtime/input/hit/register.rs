//! Per-node hit registration emitted during paint in paint order.
use super::*;

impl RuntimeCore {
    #[inline]
    #[doc(hidden)] pub fn register_node_hits(
        &mut self,
        i: usize,
        pinh_clip: [f32; 4],
        (effective_opacity, visible): (f32, bool),
        rect_pt: [f32; 4],
        (press_k, press_xy, press_anchor, press_off): (f32, Option<[f32; 2]>, [f32; 2], [f32; 2]),
    ) {
        if effective_opacity <= 0.001 || (!visible && self.commit.virtuals.is_empty()) {
            return;
        }
        let n = self.tree.node(i);
        if n.is_contents_active() {
            return;
        }
        let (visible, rect_pt) = if n.virtual_list() {
            self.virtual_list_hit_rect_cold(i, pinh_clip, visible, rect_pt)
        } else if !visible {
            return;
        } else {
            (visible, rect_pt)
        };
        if !visible {
            return;
        }
        let may_hit = n.vis_flags.hit()
            || n.vis_flags.raise()
            || n.handlers.get().is_some()
            || n.input.is_some()
            || n.scroll.is_some()
            || n.above.is_some()
            || n.sticky.is_some()
            || n.is_portal_surface()
            || n.role() == "textbox"
            || n.window_drag() != crate::el::WindowDrag::None
            || n.focus.get().is_some_and(|f| f.enabled)
            || n.vis.cold.get().is_some_and(|c| c.image_menu.is_some())
            || n.cold.get().is_some_and(|c| c.help.is_some())
            || self.is_selectable(i)
            || self.is_line_widget_child(i)
            || n.text().and_then(|t| t.cold.get()).is_some_and(|c| {
                !c.links.is_empty()
                    || !c.span_hovers.is_empty()
                    || c.on_hover_offset.is_some()
                    || (self.tree.has_text_help && !c.helps.is_empty())
                    || (self.tree.has_icon_help && !c.pills.is_empty())
            });
        if !may_hit {
            return;
        }
        self.register_node_hits_active(i, pinh_clip, (effective_opacity, visible), rect_pt, (press_k, press_xy, press_anchor, press_off));
    }

    /// Restores a growth-row virtual list container's true vertical hit span from its
    /// `scene_origin`-shifted, possibly rebased painted `rect_pt`.
    ///
    /// Paint shifts a growth-row virtual list by `+virtual_growth_origin(i)` so mounted rows stay
    /// in small scene coordinates, and rebasing omits `layout_origin` / `tail_omitted` spacers from
    /// Taffy past `VIRTUAL_REBASE_THRESHOLD`. Without restoring both here, a rebased container's
    /// painted box can sit entirely above the viewport (dropping `on_drag` and other container
    /// hits), and a non-rebased container's bottom edge overshoots by `scene_origin`.
    #[cold]
    #[inline(never)]
    fn virtual_list_hit_rect_cold(
        &self,
        i: usize,
        pinh_clip: [f32; 4],
        visible: bool,
        mut rect_pt: [f32; 4],
    ) -> (bool, [f32; 4]) {
        const CLIP_SLACK_PT: f64 = 4_096.0;
        let origin = self.virtual_growth_origin(i);
        if origin == 0.0 {
            return (visible, rect_pt);
        }
        let n = self.tree.node(i);
        let (layout_origin, tail_omitted) = self
            .commit
            .virtuals
            .get(n.path.as_str())
            .filter(|v| v.uses_growth_rows() && v.is_rebased())
            .map_or((0.0, 0.0), |v| (v.layout_origin, v.tail_omitted));
        let sc = f64::from(self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4));
        let y0 = f64::from(rect_pt[1]) - origin * sc;
        // An active growth stack's `row_h` already subtracts `scene_before`
        // (`scene_origin - layout_origin`), leaving only `tail_omitted` out of `rect_pt[3]`.
        // Without `row_h`, `rect_pt[3]` uses Taffy's height, which omits both rebased spacers
        // while still carrying the `+origin` shift.
        let bottom_delta = if n.growth.is_some() && self.paint.row_h_at(i) >= 0.0 {
            tail_omitted
        } else {
            layout_origin + tail_omitted - origin
        };
        let y1 = f64::from(rect_pt[3]) + bottom_delta * sc;
        let s = f64::from(self.env.scale);
        let (cx0, cy0, cx1, cy1) = if n.parent().is_some() && s > 0.0 && s.is_finite() {
            (
                f64::from(pinh_clip[0]) / s,
                f64::from(pinh_clip[1]) / s,
                f64::from(pinh_clip[2]) / s,
                f64::from(pinh_clip[3]) / s,
            )
        } else {
            (f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY)
        };
        // Clamp huge restored extents near the parent clip in `f64` before narrowing so deep lists
        // keep `f32` precision while preserving headroom for press offsets and `hit_slop`.
        if cy0.is_finite() && cy1.is_finite() {
            let ry1 = y1.min(cy1 + CLIP_SLACK_PT);
            let ry0 = y0.max(cy0 - CLIP_SLACK_PT).min(ry1);
            rect_pt[1] = ry0 as f32;
            rect_pt[3] = ry1 as f32;
        } else {
            rect_pt[1] = y0 as f32;
            rect_pt[3] = y1 as f32;
        }
        if visible {
            return (true, rect_pt);
        }
        let now_visible = cx1 > cx0
            && cy1 > cy0
            && f64::from(rect_pt[2]) > cx0
            && f64::from(rect_pt[0]) < cx1
            && y1 > cy0
            && y0 < cy1;
        (now_visible, rect_pt)
    }

    #[inline(never)]
    fn register_node_hits_active(
        &mut self,
        i: usize,
        pinh_clip: [f32; 4],
        (effective_opacity, visible): (f32, bool),
        rect_pt: [f32; 4],
        (press_k, press_xy, press_anchor, press_off): (f32, Option<[f32; 2]>, [f32; 2], [f32; 2]),
    ) {
        let s = self.env.scale;
        let n = self.tree.node(i);
        let hits_before = self.hit.hits_len();
        let wheel_before = self.hit.wheel_hits.len();
        let overlay_before = self.hit.overlay_hits.len();
        let help_before = self.hit.help_hits.len();
        let drop_before = self.hit.drop_hits.len();
        let takes_overlay = n.vis_flags.hit();
        let takes_input_hit = !n.is_delegated_text_provider() && (n.input.is_some() || n.role() == "textbox");
        let mut wheel_hit_behind_modal = false;
        if (takes_overlay || n.handlers.get().is_some_and(crate::el::Handlers::takes_hit) || takes_input_hit || n.window_drag() != crate::el::WindowDrag::None || n.focus.get().is_some_and(|f| f.enabled)
            || n.vis.cold.get().is_some_and(|c| c.image_menu.is_some())
            || self.is_selectable(i)
            || self.is_line_widget_child(i)
            || (n.text().is_some_and(|t| !t.cold.links.is_empty() || !t.cold.span_hovers.is_empty() || t.cold.on_hover_offset.is_some()) && !self.is_text_hidden(i)))
            && !self.subtree_exiting(i)
            && !n.inert() && effective_opacity > 0.001 && visible
        {
            // Keep native overlay `.hit()` regions live behind an active modal (still gated by
            // `!inert`, `!exiting`, opacity, and visibility) so the OS/compositor keeps routing
            // pointer events to the overlay for modal controls and click-outside dismissal, while
            // in-window `hits` stay gated on `modal_member(i)`.
            let modal_ok = self.modal_member(i);
            wheel_hit_behind_modal = !modal_ok;
            if modal_ok || takes_overlay {
                let c = if n.parent().is_some() { pinh_clip } else { self.paint.inh_clip_of(&self.paint.inh_scratch[0]) };
                let rect_pt = if (press_k - 1.0).abs() > 1e-5 {
                    let [ax, ay] = press_anchor;
                    [ax + (rect_pt[0] - ax) / press_k, ay + (rect_pt[1] - ay) / press_k,
                        ax + (rect_pt[2] - ax) / press_k, ay + (rect_pt[3] - ay) / press_k]
                } else { rect_pt };
                let rect_pt = if press_off != [0.0; 2] {
                    [rect_pt[0] - press_off[0], rect_pt[1] - press_off[1],
                        rect_pt[2] - press_off[0], rect_pt[3] - press_off[1]]
                } else { rect_pt };
                let rect_pt = if (self.tree.has_hover_scale || self.tree.has_group_scale) && n.above.is_none() && !n.vis.screen_box() {
                    let turn_k = self.paint.inh_scratch.get(i).map_or(0, |h| self.paint.inh_mod_of(h).turn);
                    self.unscale_hover_rect_from(n.parent(), rect_pt, turn_k)
                } else { rect_pt };
                let sc = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
                let rect_pt = crate::runtime::paint::state::expand_text_line_layout_x(n, self.node_inset(n), rect_pt.map(|v| v * s), sc, s).map(|v| v / s);
                let rect_pt = if let Some([px, py]) = press_xy {
                    let [ax, ay] = press_anchor;
                    [
                        ax + (rect_pt[0] - ax) / px,
                        ay + (rect_pt[1] - ay) / py,
                        ax + (rect_pt[2] - ax) / px,
                        ay + (rect_pt[3] - ay) / py,
                    ]
                } else { rect_pt };
                let rect_pt = if let Some(slop) = n.handlers.get().and_then(|h| h.rare_get()).map(|r| r.hit_slop).filter(|&e| e != [0.0; 4]) {
                    [rect_pt[0] - slop[3], rect_pt[1] - slop[0], rect_pt[2] + slop[1], rect_pt[3] + slop[2]]
                } else { rect_pt };
                let cr = [
                    rect_pt[0].max(c[0] / s),
                    rect_pt[1].max(c[1] / s),
                    rect_pt[2].min(c[2] / s),
                    rect_pt[3].min(c[3] / s),
                ];
                let rect = if n.parent().is_some() { cr } else { rect_pt };
                let node_id = n.id;
                if modal_ok {
                    let full_text_hit = self.tree.node(i)
                        .text()
                        .is_some_and(|t| t.cold.on_hover_offset.is_some() || !t.cold.span_hovers.is_empty());
                    if full_text_hit || !self.push_link_hits(i, rect_pt, rect) {
                        self.hit.push_hit(node_id, rect);
                    }
                    let hits_after = self.hit.hits_len();
                    if hits_after > hits_before {
                        let meta = self.bake_hit_entry_meta(i);
                        let drawn = self.paint.drawn.get(i).copied();
                        self.hit.record_packed_hits(
                            hits_before,
                            hits_after,
                            self.tree.nodes_gen(),
                            self.commit.commit_gen(),
                            meta,
                            drawn,
                        );
                    }
                }
                if takes_overlay && rect[2] > rect[0] && rect[3] > rect[1] {
                    let spatial_sid = self.paint.spatial.cur_sid_of(i);
                    let screen_rect = self.hit_screen_rect(node_id, rect);
                    if spatial_sid == 0 {
                        self.hit.push_overlay_hit(screen_rect);
                    } else {
                        self.hit.has_spatial_overlay_hit = true;
                        if screen_rect[2] > screen_rect[0] && screen_rect[3] > screen_rect[1] {
                            self.hit.push_overlay_hit(screen_rect);
                        }
                    }
                }
            }
        }
        // What a wheel chains up from, in the same paint order: what takes input, every scroll
        // view, and the roots of what is drawn over others (an anchored overlay, a `raise()`d
        // panel, a sticky element), whatever their fill, so a wheel over any of them starts there,
        // not on what lies beneath. Other boxes without a handler let the wheel through, as an
        // element with `pointer-events: none` does.
        let n = self.tree.node(i);
        if (self.hit.hits_len() > hits_before
            || wheel_hit_behind_modal
            || n.scroll.is_some()
            || n.above.is_some()
            || n.is_portal_surface()
            || n.vis_flags.raise()
            || n.sticky.is_some()
            || n.handlers.get().is_some_and(|h| h.edge_drags.is_some()))
            && !self.subtree_exiting(i) && self.wheel_allowed(i) && effective_opacity > 0.001 && visible
        {
            let c = if n.parent().is_some() { pinh_clip } else { self.paint.inh_clip_of(&self.paint.inh_scratch[0]) };
            let r = if n.parent().is_some() {
                [rect_pt[0].max(c[0] / s), rect_pt[1].max(c[1] / s), rect_pt[2].min(c[2] / s), rect_pt[3].min(c[3] / s)]
            } else { rect_pt };
            self.hit.push_wheel_hit(n.id, r);
        }
        if self.tree.node(i).cold.get().is_some_and(|c| c.help.is_some() && (!c.help_cut || c.help_cut_target.is_some() || c.help_cut_rest > 0 || self.tree.node(i).text_cut(self.geom(), s))) && !self.subtree_exiting(i) && self.allowed(i) && effective_opacity > 0.001 && visible {
            let c = if self.tree.node(i).parent().is_some() { pinh_clip } else { NO_CLIP };
            let r = [rect_pt[0].max(c[0] / s), rect_pt[1].max(c[1] / s), rect_pt[2].min(c[2] / s), rect_pt[3].min(c[3] / s)];
            self.hit.push_help_hit(self.tree.node(i).id, r, hits_before, None);
            // The cold block the test above read: a held-open tooltip costs nothing to find later.
            if self.hit.help_held.is_none() && r[2] > r[0] && r[3] > r[1] && self.tree.node(i).cold.get().is_some_and(|c| c.help_open) {
                let id = self.tree.node(i).id;
                let held_r = if self.paint.spatial.cur_sid_of(i) != 0 { self.hit_screen_rect(id, r) } else { r };
                if held_r[2] > held_r[0] && held_r[3] > held_r[1] { self.hit.help_held = Some(id); }
            }
        }
        if self.tree.has_link_help && self.tree.node(i).text().and_then(|t| t.cold.get()).is_some_and(|c| c.links.iter().any(|l| l.help.is_some())) && !self.subtree_exiting(i) && self.allowed(i) && effective_opacity > 0.001 && visible {
            let c = if self.tree.node(i).parent().is_some() { pinh_clip } else { NO_CLIP };
            self.push_link_help_hits(i, rect_pt, [c[0] / s, c[1] / s, c[2] / s, c[3] / s], hits_before);
        }
        if self.tree.has_text_help && self.tree.node(i).text().and_then(|t| t.cold.get()).is_some_and(|c| !c.helps.is_empty()) && !self.tree.node(i).is_secure() && !self.is_text_hidden(i) && !self.subtree_exiting(i) && self.allowed(i) && effective_opacity > 0.001 && visible {
            let c = if self.tree.node(i).parent().is_some() { pinh_clip } else { NO_CLIP };
            self.push_text_help_hits(i, rect_pt, [c[0] / s, c[1] / s, c[2] / s, c[3] / s], hits_before);
        }
        if self.tree.has_icon_help && self.tree.node(i).text().and_then(|t| t.cold.get()).is_some_and(|c| c.pills.iter().any(|p| p.bare.as_deref().is_some_and(|b| b.help.is_some()))) && !self.subtree_exiting(i) && self.allowed(i) && effective_opacity > 0.001 && visible {
            let c = if self.tree.node(i).parent().is_some() { pinh_clip } else { NO_CLIP };
            self.push_icon_help_hits(i, rect_pt, [c[0] / s, c[1] / s, c[2] / s, c[3] / s], hits_before);
        }
        if self.tree.node(i).handlers.get().is_some_and(|h| h.drop.is_some() || h.app_drop.is_some()) && !self.subtree_exiting(i) && self.allowed(i) && effective_opacity > 0.001 && visible {
            let c = if self.tree.node(i).parent().is_some() { pinh_clip } else { NO_CLIP };
            let r = [rect_pt[0].max(c[0] / s), rect_pt[1].max(c[1] / s), rect_pt[2].min(c[2] / s), rect_pt[3].min(c[3] / s)];
            self.hit.push_drop_hit(self.tree.node(i).id, r, hits_before);
        }
        if self.paint.spatial.is_active_entries() {
            let sid = self.paint.spatial.cur_sid_of(i);
            self.hit.record_spatial_since(hits_before, wheel_before, overlay_before, help_before, drop_before, sid);
        }
    }

    /// Unscales `rect` (points, `[x0, y0, x1, y1]`) by active `El::hover_scale` and
    /// `El::group_scale` factors walking up from `start` within the same `El::rotate` layer
    /// (stopping at any anchored overlay), so hover and hit geometry remain at the resting box.
    #[doc(hidden)] pub fn unscale_hover_rect_from(
        &self,
        start: Option<usize>,
        mut rect: [f32; 4],
        turn_k: u32,
    ) -> [f32; 4] {
        let mut cur = start;
        while let Some(p) = cur {
            let pn = self.tree.node(p);
            if self.paint.inh_scratch.get(p).map_or(0, |h| self.paint.inh_mod_of(h).turn) != turn_k {
                break;
            }
            let hk = pn.vis.cold.get().map_or(1.0, |vc| {
                let h = if vc.hover_scale.is_some() { self.scene_get_at(p, pn.id, P_HOVER_SCALE).unwrap_or(1.0) } else { 1.0 };
                let g = if vc.group_scale.is_some() { self.scene_get_at(p, pn.id, P_GROUP_SCALE).unwrap_or(1.0) } else { 1.0 };
                h * g
            });
            if hk > 1e-5 && (hk - 1.0).abs() > 1e-5 {
                let box_edges = if turn_k != 0 {
                    self.paint.unturned_drawn.get(p).map(|u| u.0)
                } else {
                    self.paint.drawn.get(p).map(|d| [d[0], d[1], d[0] + d[2], d[1] + d[3]])
                };
                if let Some(be) = box_edges {
                    let [ox, oy] = pn.vis.origin.unwrap_or([0.5, 0.5]);
                    let ax = be[0] + ox * (be[2] - be[0]);
                    let ay = be[1] + oy * (be[3] - be[1]);
                    rect = [
                        ax + (rect[0] - ax) / hk,
                        ay + (rect[1] - ay) / hk,
                        ax + (rect[2] - ax) / hk,
                        ay + (rect[3] - ay) / hk,
                    ];
                }
            }
            if pn.above.is_some() || pn.vis.screen_box() {
                break;
            }
            cur = pn.parent();
        }
        rect
    }

    /// Compensates unturned `rect` (points, `[x0, y0, x1, y1]`) by node `i`'s active
    /// `El::press_offset` and non-uniform `El::press_scale_xy` about `El::origin`, matching
    /// `register_node_hits` so turned `node_contains` and conservative bounds keep resting bounds.
    #[inline]
    #[doc(hidden)] pub fn unscale_press_xy_rect(&self, i: usize, mut rect: [f32; 4]) -> [f32; 4] {
        let n = self.tree.node(i);
        let Some(h) = n.handlers.get() else {
            return rect;
        };
        let press_xy = presented_press_scale_xy(&self.scene, n, self.node_target(i));
        let has_off = h.press_offset.is_some();
        if press_xy.is_none() && !has_off {
            return rect;
        }
        // Compute `press_anchor` before subtracting `press_offset`: `build.rs` pivots `own_turn`
        // around the offset-shifted box's `El::origin`.
        let [ox, oy] = n.vis.origin.unwrap_or([0.5, 0.5]);
        let ax = rect[0] + ox * (rect[2] - rect[0]);
        let ay = rect[1] + oy * (rect[3] - rect[1]);
        if has_off {
            let parent_scale = n
                .parent()
                .and_then(|p| self.paint.inh_scratch.get(p))
                .map_or(1.0, |ph| self.paint.inh_mod_of(ph).scale);
            let dx = self.scene_get_at(i, n.id, P_PRESS_OX).unwrap_or(0.0) * parent_scale;
            let dy = self.scene_get_at(i, n.id, P_PRESS_OY).unwrap_or(0.0) * parent_scale;
            if dx != 0.0 || dy != 0.0 {
                rect = [rect[0] - dx, rect[1] - dy, rect[2] - dx, rect[3] - dy];
            }
        }
        if let Some([px, py]) = press_xy {
            rect = [
                ax + (rect[0] - ax) / px,
                ay + (rect[1] - ay) / py,
                ax + (rect[2] - ax) / px,
                ay + (rect[3] - ay) / py,
            ];
        }
        rect
    }
}
