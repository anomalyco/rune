//! Zero-allocation, text-free layout visitor (`RuntimeCore::visit_layout`).

use super::super::{P_BORDER, RuntimeCore, step_up};
use super::LayoutNode;

impl RuntimeCore {
    /// Visits every presented element in the last frame without allocating strings or vectors.
    ///
    /// Callable directly (including inside `App::on_frame_drawn`). Exposes stable internal `u64`
    /// node IDs, geometry, visual styling, scroll offsets, interaction/privacy flags, and
    /// static-only labels (`role` and `trace_name`) — never dynamic text, labels, keys, or input
    /// content.
    #[inline]
    pub fn visit_layout(&self, mut f: impl FnMut(&LayoutNode)) {
        self.visit_layout_dyn(&mut f);
    }

    fn visit_layout_dyn(&self, f: &mut dyn FnMut(&LayoutNode)) {
        let nodes = &self.tree.nodes;
        let limit = nodes.len();
        let s = self.env.scale;
        let inv_s = if s > 0.0 && s.is_finite() {
            1.0 / s
        } else {
            1.0
        };
        let focused_path = self.kbd.focus.path();
        let hovered_path = self.pointer.hovered.as_deref();
        let hover_hit_path = self.pointer.hover_hit.as_deref();
        let held_path = self
            .pointer
            .press
            .held()
            .filter(|h| h.inside())
            .map(|h| h.path.as_str());

        for i in self.tree.walk_present().chain(self.tree.exiting_slots()) {
            let n = self.tree.node(i);
            let Some(p) = self.scene.presented(n.id) else {
                continue;
            };
            let flight = self
                .motion
                .flights()
                .iter()
                .find(|fl| fl.lands(&n.path, n.key.as_deref()));
            let drawn = match self.paint.drawn.get(i).copied() {
                Some(d) => self.offset_xywh_for_presented(i, d),
                None => {
                    let fb = [
                        p.rect.x,
                        p.rect.y + self.root_y_offset(),
                        p.rect.w,
                        p.rect.h,
                    ];
                    if self.paint.has_active_retained_layers() {
                        self.offset_xywh_for_presented(i, fb)
                    } else {
                        fb
                    }
                }
            };
            let rect = flight.map_or(drawn, |fl| {
                let (d, c) = (fl.destination, fl.presented);
                let (zx, zy) = (c.w / d.w.max(1e-3), c.h / d.h.max(1e-3));
                [
                    c.x + (drawn[0] - d.x) * zx,
                    c.y + (drawn[1] - d.y) * zy,
                    drawn[2] * zx,
                    drawn[3] * zy,
                ]
            });
            let clip = match flight {
                Some(fl) if !self.motion.launches().flying(n.id) => fl.clip.map(|v| v * s),
                _ => self.presented_node_clip_px(i, rect[1]),
            };
            let (x0, y0) = (rect[0].max(clip[0] * inv_s), rect[1].max(clip[1] * inv_s));
            let (x1, y1) = (
                (rect[0] + rect[2]).min(clip[2] * inv_s),
                (rect[1] + rect[3]).min(clip[3] * inv_s),
            );
            let visible = [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)];

            let mut disabled = n.a11y.disabled || n.focus.disabled;
            let mut scrolled = [0.0f32; 2];
            let mut parent_id: Option<u64> = None;
            let mut lifted: Option<(f32, u32)> = None;
            let mut j = i;
            let mut steps = 0usize;
            loop {
                let to_window = |at: Option<usize>, v: [f32; 2]| match lifted {
                    Some((k, turn)) => {
                        let [x, y] = v.map(|c| c * k);
                        match turn
                            .checked_sub(1)
                            .and_then(|t| self.paint.turn_scratch.get(t as usize))
                        {
                            Some(t) => {
                                let [wx, wy] = t.map_vector_f64([f64::from(x), f64::from(y)]);
                                [wx as f32, wy as f32]
                            }
                            None => [x, y],
                        }
                    }
                    None => at.map_or(v, |at| self.content_to_window(at, v)),
                };
                if j != i
                    && let Some(st) = self.scroll.scrolls.get(&nodes[j].id)
                {
                    let [x, y] = to_window(Some(j), [st.drawn_x, st.drawn.y() as f32]);
                    scrolled = [scrolled[0] + x, scrolled[1] + y];
                }
                let cur_id = nodes[j].id;
                let cur_parent = nodes[j].parent();
                let fix = self.motion.launches().carried(&self.scene, cur_id);
                if fix != [0.0; 2] {
                    let k = cur_parent
                        .and_then(|pi| self.paint.inh_scratch.get(pi))
                        .map_or(1.0, |h| self.paint.inh_cold_of(h).still.0);
                    scrolled = [scrolled[0] - fix[0] * k, scrolled[1] - fix[1] * k];
                }
                if lifted.is_none() && self.motion.flying.iter().any(|fl| fl.0 == cur_id) {
                    let is_launch = self.motion.launches().launched(cur_id);
                    let in_place = nodes[j].vis.flight_in_place && !is_launch;
                    lifted = Some(
                        cur_parent
                            .and_then(|pi| self.paint.inh_scratch.get(pi))
                            .map_or((1.0, 0), |h| {
                                let c = self.paint.inh_cold_of(h);
                                (
                                    if is_launch { c.still.0 } else { c.held.0 },
                                    if in_place {
                                        self.paint.inh_mod_of(h).turn
                                    } else {
                                        0
                                    },
                                )
                            }),
                    );
                }
                steps += 1;
                if steps >= limit {
                    break;
                }
                let Some(pi) = step_up(nodes, j) else {
                    break;
                };
                let anc = &nodes[pi];
                if parent_id.is_none() && self.scene.presented(anc.id).is_some() {
                    parent_id = Some(anc.id.0);
                }
                disabled |= anc.a11y.disabled || anc.focus.disabled;
                j = pi;
            }

            let is_scroll = n.scroll.is_some();
            let scroll_offset = if is_scroll {
                self.scroll
                    .scrolls
                    .get(&n.id)
                    .map_or([0.0; 2], |st| [st.drawn_x, st.drawn.y() as f32])
            } else {
                [0.0; 2]
            };
            let is_secure = self.tree.node_is_secure(i)
                || n.input.as_ref().is_some_and(|inp| inp.edit.is_secure());
            let path = n.path.as_str();
            let hovered = hovered_path == Some(path)
                || hover_hit_path == Some(path)
                || self.pointer.hover_within.iter().any(|hp| hp == path);
            let opacity = flight.map_or_else(
                || {
                    self.paint
                        .inh_scratch
                        .get(i)
                        .map_or(p.opacity, |h| h.opacity)
                },
                |fl| fl.target_alpha,
            );
            let border_color =
                (n.vis.border_width() > 0.0).then(|| self.color(n.id, P_BORDER, n.vis.border()));

            let node = LayoutNode::new(
                n.id.0,
                parent_id,
                rect,
                visible,
                n.role(),
                n.trace_name,
                self.effective_surface_fill(i),
                border_color,
                p.radius.0[0],
                opacity,
                is_scroll
                    || n.vis.clip.is_some()
                    || n.vis.clip_radius.is_some()
                    || !p.mask.is_none(),
                [
                    is_scroll && n.scroll_axes.x(),
                    is_scroll && n.scroll_axes.y(),
                ],
                scroll_offset,
                scrolled,
                is_secure,
                disabled,
                focused_path == Some(&n.path),
                hovered,
                held_path == Some(path),
            );
            f(&node);
        }
    }
}
