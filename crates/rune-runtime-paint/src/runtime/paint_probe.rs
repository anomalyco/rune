//! What each node paints this frame, for `rune::motion_gate`: its presented colours, corners,
//! blurs, shadow, effect payload, image and place in the paint order.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use rune_el::runtime_pods::motion_gate::{C_BORDER, C_FILL, C_GRADIENT, C_OUTLINE, C_SHADOW, C_TEXT, FrameMeta, GlyphProbe, NodeMotionProbe, Paint, S_BACKDROP, S_BLUR, S_BORDER, S_RADIUS, S_SHADOW, ScrollSample, VerticalThumbMetrics};

/// Per-node device-pixel geometry captured while `paint_rank` is active (`motion_gate`).
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct PixelProbe {
    #[doc(hidden)] pub exact_px: [f32; 4],
    #[doc(hidden)] pub box_px: [f32; 4],
    #[doc(hidden)] pub glyph_px: Option<GlyphProbe>,
}

#[derive(Default)]
#[repr(transparent)]
struct PixelProbesSlot(Vec<Option<PixelProbe>>);

impl crate::runtime::paint::state::PaintEngineSlot for PixelProbesSlot {
    #[inline(always)]
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    #[inline(always)]
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

impl PaintStateProbeExt for crate::runtime::paint::state::PaintState {
    #[inline]
    fn pixel_probes(&self) -> Option<&Vec<Option<PixelProbe>>> {
        self.pixel_probes_slot()
            .and_then(|slot| slot.as_any().downcast_ref::<PixelProbesSlot>())
            .map(|slot| &slot.0)
    }

    #[inline]
    fn pixel_probes_mut(&mut self) -> Option<&mut Vec<Option<PixelProbe>>> {
        self.pixel_probes_slot_mut()
            .and_then(|slot| slot.as_any_mut().downcast_mut::<PixelProbesSlot>())
            .map(|slot| &mut slot.0)
    }

    #[inline]
    fn pixel_probes_or_insert(&mut self) -> &mut Vec<Option<PixelProbe>> {
        &mut self
            .pixel_probes_slot_or_insert_with(|| {
                Box::<PixelProbesSlot>::default()
                    as Box<dyn crate::runtime::paint::state::PaintEngineSlot>
            })
            .as_any_mut()
            .downcast_mut::<PixelProbesSlot>()
            .expect("PaintState::pixel_probes slot must hold PixelProbesSlot")
            .0
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateProbeExt {
    fn pixel_probes(&self) -> Option<&Vec<Option<PixelProbe>>>;
    fn pixel_probes_mut(&mut self) -> Option<&mut Vec<Option<PixelProbe>>>;
    fn pixel_probes_or_insert(&mut self) -> &mut Vec<Option<PixelProbe>>;
}

impl PaintProbeCoreExt for RuntimeCore {
    /// Captures node `i`'s unsnapped exact rect, snapped box rect, and emitted `KIND_GLYPH`
    /// device-pixel bounds + per-glyph origins when `motion_gate` recording (`paint_rank`) is
    /// enabled.
    #[cold]
    #[inline(never)]
    fn record_pixel_probe(
        &mut self,
        i: usize,
        exact_px: [f32; 4],
        box_px: [f32; 4],
        content_start: usize,
    ) {
        let mut g_bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
        let mut g_origins = Vec::new();
        let is_icon = self.tree.node(i).vis.icon.is_some();
        for inst in &self.instances[content_start..] {
            if inst.kind() == Some(crate::render::Kind::Glyph) {
                // Skip icons with an active 1-texel filtering apron (rotating/scaling icons drop
                // their transparent apron at rest, which shifts quad bounds without moving ink).
                if is_icon && !self.paint.icon_aprons().is_empty() && inst.uv[2] > 0.0 {
                    let key = [inst.uv[0].to_bits(), inst.uv[1].to_bits(), inst.params[2].to_bits()];
                    if self.paint.icon_aprons().contains(&key) {
                        continue;
                    }
                }
                let [x, y, w, h_px] = inst.rect;
                g_bounds[0] = g_bounds[0].min(x);
                g_bounds[1] = g_bounds[1].min(y);
                g_bounds[2] = g_bounds[2].max(x + w);
                g_bounds[3] = g_bounds[3].max(y + h_px);
                g_origins.push([x, y]);
            }
        }
        let glyph_px = (!g_origins.is_empty()).then(|| GlyphProbe {
            bounds: g_bounds,
            origins: std::sync::Arc::from(g_origins),
        });
        let n_nodes = self.tree.slot_cap();
        let probes = self.paint.pixel_probes_or_insert();
        if probes.len() < n_nodes {
            probes.resize(n_nodes, None);
        }
        probes[i] = Some(PixelProbe { exact_px, box_px, glyph_px });
    }

    /// Every presented node's paint, keyed by its path and whether it's leaving. Paint ranks come
    /// from the last frame built once [`Runtime::paint_rank`] is on.
    fn paints(&self) -> HashMap<(String, bool), Paint> {
        let mut out = HashMap::default();
        for i in crate::runtime::paint::helpers::iter_all_slots(&self.tree) {
            let n = self.tree.node(i);
            let Some(p) = self.scene_presented_at(i, n.id) else { continue };
            let v = &n.vis;
            let mut overlay = Color::TRANSPARENT;
            let mut pointer = [0.0; 2];
            let mut over_c = |c: Color, k: f32| {
                if k > 0.0 && c.a > 0.0 { overlay = unpremul(over(c.premul(k), overlay.premul(1.0))); }
            };
            let focus_flat = n.focus.flat_within && self.focus_within(i);
            let hov_v = if !focus_flat && (v.tracks_hover_paint() || self.scene.store().is_animating(n.id, P_HOVER_C)) {
                self.scene_get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
            } else { 0.0 };
            let prs_v = if v.tracks_press() || self.scene.store().is_animating(n.id, P_PRESS_C) {
                self.scene_get(n.id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0)
            } else { 0.0 };
            if v.tracks_hover_paint() || self.scene.store().is_animating(n.id, P_HOVER_C) {
                pointer[0] = hov_v;
                if v.hover().a > 0.0 || self.scene.store().is_animating(n.id, P_HOVER_C) {
                    over_c(self.color(n.id, P_HOVER_C, v.hover()), hov_v);
                }
            }
            if v.tracks_press() || self.scene.store().is_animating(n.id, P_PRESS_C) {
                pointer[1] = prs_v;
                if v.press().a > 0.0 || self.scene.store().is_animating(n.id, P_PRESS_C) {
                    over_c(self.color(n.id, P_PRESS_C, v.press()), prs_v);
                }
            }
            let inherited_group = n.parent().and_then(|p| self.paint.inh_scratch.get(p)).map_or(0.0, |h| self.paint.inh_mod_of(h).group);
            let group_v = if v.group_fill.is_some() || v.group_border.is_some() || v.group_radius.is_some() {
                group_paint_lit(&self.scene, self.kbd.focus.keyboard(), self.kbd.focus.path(), n, inherited_group)
            } else { 0.0 };
            let (base, fill_replace_w) = paint_tracks::replace_color(
                self.color(n.id, P_FILL, v.fill),
                (v.group_fill, group_v),
                (if focus_flat { None } else { v.hover_fill }, hov_v),
                (v.press_fill, prs_v),
            );
            let fill = unpremul(over(overlay.premul(1.0), base.premul(1.0)));
            // Static fades, as they show: its own `dim` and the layer opacity of it and every
            // element it sits in.
            let k = v.paint_alpha * self.tree.effective_layer_opacity(i);
            let mut colors = [Color::TRANSPARENT; 6];
            colors[C_FILL] = fill.alpha(fill.a * k);
            if v.border_width() > 0.0 {
                let bc = n.focus.border.filter(|_| self.focus_ring_visible(i)).unwrap_or_else(|| {
                    paint_tracks::replace_color(
                        self.color(n.id, P_BORDER, v.border()),
                        (v.group_border, group_v),
                        (if focus_flat { None } else { v.hover_border }, hov_v),
                        (v.press_border, prs_v),
                    ).0
                });
                colors[C_BORDER] = bc.alpha_times(k);
            }
            // As it paints: a hovered group's `El::group_color` mixes in.
            let group = group_lit(&self.scene, n, self.paint.inh_scratch.get(i).map_or(0.0, |h| self.paint.inh_mod_of(h).group));
            if let Some(c) = paint_tracks::text_color(n) { colors[C_TEXT] = paint_tracks::group_tint(n, self.color(n.id, P_TEXT, c), group).alpha_times(k); }
            // A group's hover lands its colour as the pointer moves, as a hover fill does.
            if v.group_color.is_some() { pointer[0] = pointer[0].max(group); }
            if v.group_fill.is_some() || v.group_border.is_some() || v.group_radius.is_some() { pointer[0] = pointer[0].max(group_v); }
            // Corners as they show: scaled with the element and everything it sits in.
            let sc = self.paint.inh_scratch.get(i).map_or(p.transform.scale.x, |h| self.paint.inh_mod_of(h).scale);
            let corners = paint_tracks::resolve_radius(
                p.radius.0.map(|r| r * sc),
                (v.group_radius, group_v),
                (if focus_flat { None } else { v.hover_radius }, hov_v),
                sc,
            );
            let mut sizes = [0.0; 5];
            sizes[S_RADIUS] = corners[0];
            sizes[S_BORDER] = v.border_width();
            sizes[S_BLUR] = self.paint.inh_scratch.get(i).map_or(p.blur, |h| self.paint.inh_cold_of(h).blur);
            sizes[S_BACKDROP] = v.backdrop_blur;
            if let Some((slot, sh, is_retreat)) = v.shadows.iter().enumerate().find(|(_, s)| !s.inset).map(|(idx, s)| (idx, *s, false))
                .or_else(|| self.motion.retreating_shadows_of(n.id).iter().find(|rs| !rs.shadow.inset).map(|rs| (rs.slot as usize, rs.shadow, true)))
            {
                let at = if is_retreat { sh } else { self.shadow_at(n.id, slot, &sh) };
                let la = if is_retreat { 1.0 } else { self.shadow_loop_alpha(n.id, slot) };
                let col = P_SHADOWS.get(slot).map_or(sh.color, |&p| self.color(n.id, p, sh.color));
                colors[C_SHADOW] = col.alpha_times(k * la);
                sizes[S_SHADOW] = at.blur + at.spread.abs() + at.x.abs().max(at.y.abs());
            }
            let gk = k * (1.0 - fill_replace_w).clamp(0.0, 1.0);
            let mut gradient_end = Color::TRANSPARENT;
            if let Some(g) = &v.gradient {
                colors[C_GRADIENT] = self.color(n.id, P_GRADIENT[0], g[0]).alpha_times(gk);
                gradient_end = self.color(n.id, P_GRADIENT[1], g[1]).alpha_times(gk);
            } else if let Some(g) = &v.radial && let (Some(first), Some(last)) = (g.stops.first(), g.stops.last()) {
                colors[C_GRADIENT] = self.color(n.id, P_RADIAL[0], first.1).alpha_times(gk);
                let end = (g.stops.len() - 1).min(P_RADIAL.len() - 1);
                gradient_end = if g.stops.len() - 1 < P_RADIAL.len() { self.color(n.id, P_RADIAL[end], last.1) } else { last.1 }.alpha_times(gk);
            }
            if let Some(o) = v.outline.filter(|o| o.width > 0.0) { colors[C_OUTLINE] = self.color(n.id, P_OUTLINE, o.color).alpha_times(k); }
            let eff_b = self.paint.inh_scratch.get(i).map_or(1.0, |h| self.paint.inh_cold_of(h).brightness);
            if (eff_b - 1.0).abs() > 1e-6 {
                for c in &mut colors { *c = c.brightness(eff_b); }
                gradient_end = gradient_end.brightness(eff_b);
            }
            let intent = std::iter::successors(Some(i), |&j| self.tree.node(j).parent()).fold(0u16, |bits, j| bits | self.tree.node(j).vis.motion_intent.bits());
            let probe = self
                .paint
                .pixel_probes()
                .and_then(|probes| probes.get(i))
                .and_then(Option::as_ref);
            let paint = Paint {
                colors,
                sizes,
                corners,
                gradient_end,
                effect: v.effect.as_ref().map(|e| crate::runtime::paint::slots::resolve_effect_data(&self.scene, n.id, e.data)),
                image: v.pixels.as_ref().map(crate::pixels::Pixels::signature),
                rank: self.paint.paint_rank(i),
                intent,
                own_intent: n.vis.motion_intent.bits(),
                instant: n.instant_changes(),
                at_once: rune_el::runtime_pods::motion_gate::at_once(v.instant_motion, v.blur_motion.as_deref().map(|a| a.curve == rune_motion::Curve::Instant)),
                pointer,
                exact_px: probe.map(|p| p.exact_px),
                box_px: probe.map(|p| p.box_px),
                glyph_px: probe.and_then(|p| p.glyph_px.clone()),
            };
            out.entry((n.path.to_string(), self.subtree_exiting(i))).or_insert(paint);
        }
        out
    }
    /// Per-node presented motion probes (post-keep ancestor clip, effective opacity, velocities,
    /// opacity target, and active spring tag) for `rune::motion_gate`.
    fn motion_probes(
        &self,
    ) -> HashMap<(String, bool), NodeMotionProbe> {
        let mut out = HashMap::default();
        let s = self.env.scale.max(1e-3);
        let store = self.scene.store();
        for i in crate::runtime::paint::helpers::iter_all_slots(&self.tree) {
            let n = self.tree.node(i);
            let Some(p) = self.scene_presented_at(i, n.id) else { continue };
            let exiting = self.subtree_exiting(i);
            let flight = self
                .motion
                .flights()
                .iter()
                .find(|f| f.lands(&n.path, n.key.as_deref()));
            let drawn = self.offset_xywh_for_presented(
                i,
                self.paint.drawn.get(i).copied().unwrap_or_else(|| {
                    [p.rect.x, p.rect.y + self.root_y_offset(), p.rect.w, p.rect.h]
                }),
            );
            let rect = flight.map_or(drawn, |f| {
                let (d, c) = (f.destination, f.presented);
                let (zx, zy) = (c.w / d.w.max(1e-3), c.h / d.h.max(1e-3));
                [
                    c.x + (drawn[0] - d.x) * zx,
                    c.y + (drawn[1] - d.y) * zy,
                    drawn[2] * zx,
                    drawn[3] * zy,
                ]
            });
            let clip_px = match flight {
                Some(f) if !self.motion.launches().flying(n.id) => f.clip.map(|v| v * s),
                _ => self.presented_node_clip_px(i, rect[1]),
            };
            let ancestor_clip = if clip_px[0] > -1e6
                && clip_px[1] > -1e6
                && clip_px[2] < 1e6
                && clip_px[3] < 1e6
            {
                let (x0, y0) = (clip_px[0] / s, clip_px[1] / s);
                let (x1, y1) = (clip_px[2] / s, clip_px[3] / s);
                [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
            } else {
                [0.0, 0.0, self.viewport.0, self.viewport.1]
            };
            let eff_opacity = flight.map_or_else(
                || {
                    let base_op = self.paint.inh_scratch.get(i).map_or(p.opacity, |h| h.opacity);
                    base_op * self.tree.effective_layer_opacity(i) * n.vis.paint_alpha
                },
                |f| f.target_alpha,
            );

            let fv = store
                .sample_velocity(n.id, prop::FRAME)
                .map_or([0.0; 4], |r| [r.x, r.y, r.w, r.h]);
            let ov = store
                .sample_velocity(n.id, prop::OFFSET)
                .map_or([0.0; 2], |v| [v.x, v.y]);
            let (mut anc_vx, mut anc_vy, mut anc_anim) = (0.0_f32, 0.0_f32, false);
            let mut anc = n.parent();
            while let Some(pi) = anc {
                let pn = self.tree.node(pi);
                if let Some(af) = store.sample_velocity(pn.id, prop::FRAME) {
                    anc_vx += af.x;
                    anc_vy += af.y;
                }
                if let Some(ao) = store.sample_velocity(pn.id, prop::OFFSET) {
                    anc_vx += ao.x;
                    anc_vy += ao.y;
                }
                if store.is_animating(pn.id, prop::FRAME) || store.is_animating(pn.id, prop::OFFSET) {
                    anc_anim = true;
                }
                anc = pn.parent();
            }
            let gv = self.motion.grows.get(&n.id).map_or(0.0, |g| g.v);
            let velocity = [
                fv[0] + ov[0] + anc_vx,
                fv[1] + ov[1] + anc_vy,
                fv[2],
                if gv.abs() > fv[3].abs() { gv } else { fv[3] },
            ];

            let (target_op, vel_op, op_active) = if store.is_animating(n.id, prop::PRESENCE_OPACITY)
            {
                (
                    store.target(n.id, prop::PRESENCE_OPACITY).unwrap_or(f32::NAN),
                    store.sample_velocity(n.id, prop::PRESENCE_OPACITY).unwrap_or(0.0),
                    true,
                )
            } else if store.is_animating(n.id, prop::OPACITY) {
                (
                    store.target(n.id, prop::OPACITY).unwrap_or(f32::NAN),
                    store.sample_velocity(n.id, prop::OPACITY).unwrap_or(0.0),
                    true,
                )
            } else {
                (f32::NAN, 0.0, false)
            };

            let mut active_mask = u32::from(anc_anim) * 16;
            if store.is_animating(n.id, prop::FRAME) {
                active_mask |= 1;
            }
            if store.is_animating(n.id, prop::OFFSET) {
                active_mask |= 2;
            }
            if self.motion.grows.get(&n.id).is_some_and(|g| g.moving()) {
                active_mask |= 4;
            }
            if op_active {
                active_mask |= 8;
            }
            if flight.is_some() {
                active_mask |= 32;
            }
            let spring_id = if active_mask != 0 {
                ((n.id.0 as u32).wrapping_mul(0x9e37_79b1) ^ active_mask).max(1)
            } else {
                0
            };

            out.entry((n.path.to_string(), exiting)).or_insert(
                NodeMotionProbe {
                    ancestor_clip,
                    eff_opacity,
                    velocity,
                    target_op,
                    vel_op,
                    spring_id,
                },
            );
        }
        out
    }

    /// Per-frame timing, scale, and wake/deadline metadata captured after `RuntimeCore::frame`.
    fn frame_meta(
        &self,
        why: u16,
        script_step: Option<String>,
    ) -> FrameMeta {
        let wake_sources = if self.animating { self.anim_sources() } else { 0 };
        let wake_deadline_s = self.wake_deadline();
        let has_pending_wakes = self.has_pending_wakes();
        let mut reasons: Vec<&str> = Vec::new();
        if wake_sources != 0 {
            reasons.extend(AnimSource::names(wake_sources));
        }
        if self.frame.pending.has_arming_wakes() {
            reasons.push("pending-wake");
        }
        if self.motion.loop_wake().is_some() {
            reasons.push("loop-deadline");
        }
        if self.poll_wake_deadline().is_some() {
            reasons.push("poll-timer");
        }
        let wake_reason = (!reasons.is_empty()).then(|| reasons.join(","));
        FrameMeta {
            timestamp_s: self.now_clock(),
            scale: self.env.scale,
            script_step,
            wake_sources,
            wake_reason,
            wake_deadline_s,
            has_pending_wakes,
            animating: self.animating,
            commit_why: why,
        }
    }

    /// Rich post-keep vertical scroll viewport snapshots (including painted scrollbar rail & thumb)
    /// for `rune::motion_gate`.
    fn rich_scroll_samples(&self) -> Vec<ScrollSample> {
        let mut out = Vec::new();
        for i in crate::runtime::paint::helpers::iter_all_slots(&self.tree) {
            let n = self.tree.node(i);
            if n.scroll.is_none() || !n.scroll_axes.y() || self.subtree_exiting(i) {
                continue;
            }
            let Some(st) = self.scroll.scrolls.get(&n.id) else { continue };
            let offset_y = match st.drawn {
                PixelHold::Unseen => st.offset as f32 + st.slack.height(),
                other => other.y() as f32,
            };
            let viewport_rect = self.paint.drawn.get(i).copied().unwrap_or_else(|| {
                self.scene_presented_at(i, n.id).map_or(
                    { let l = self.node_local(i); [l.x, l.y, l.w, l.h] },
                    |p| [p.rect.x, p.rect.y + self.root_y_offset(), p.rect.w, p.rect.h],
                )
            });

            // Locate any visible companion vertical scrollbar track & thumb under the scroll-area wrapper.
            let (mut painted_track, mut painted_thumb) = (None, None);
            if let Some(area_idx) = n.parent() {
                let mut inspect_bar = |j: usize, cn: &Node| {
                    let Some(k) = cn.key.as_deref() else { return };
                    if !matches!(k, "scroll-bar" | "v-scroll-bar" | "thumb") {
                        return;
                    }
                    let mut under_area = false;
                    let mut nested_scroll = false;
                    let mut in_vertical_bar = false;
                    let mut in_horizontal_bar = false;
                    let mut anc_opt = cn.parent();
                    while let Some(anc) = anc_opt {
                        if anc == area_idx {
                            under_area = true;
                            break;
                        }
                        if anc == i || self.tree.node(anc).scroll.is_some() {
                            nested_scroll = true;
                            break;
                        }
                        match self.tree.node(anc).key.as_deref() {
                            Some("scroll-bar" | "v-scroll-bar") => in_vertical_bar = true,
                            Some("scroll-bar-x" | "h-scroll-bar") => in_horizontal_bar = true,
                            _ => {}
                        }
                        anc_opt = self.tree.node(anc).parent();
                    }
                    if !under_area || nested_scroll || in_horizontal_bar || (k == "thumb" && !in_vertical_bar) {
                        return;
                    }
                    let Some(cp) = self.scene_presented_at(j, cn.id) else { return };
                    let cop = self.paint.inh_scratch.get(j).map_or(cp.opacity, |h| h.opacity)
                        * self.tree.effective_layer_opacity(j);
                    if cop <= 0.02 {
                        return;
                    }
                    let crect = self.paint.drawn.get(j).copied().unwrap_or([
                        cp.rect.x,
                        cp.rect.y + self.root_y_offset(),
                        cp.rect.w,
                        cp.rect.h,
                    ]);
                    if crect[2] <= 0.0 || crect[3] <= 0.0 {
                        return;
                    }
                    if k == "thumb" {
                        painted_thumb = Some(crect);
                    } else if painted_track.is_none() || crect[3] >= crect[2] {
                        painted_track = Some(crect);
                    }
                };
                if self.tree.topo_is_synced() {
                    let area_present = self.tree.is_present(area_idx);
                    let mut cur = self.tree.walk_preorder_skip(area_idx);
                    while let Some(j) = cur.next() {
                        if j == area_idx {
                            continue;
                        }
                        if j == i || (area_present && self.tree.is_exiting(j)) || self.subtree_exiting(j) {
                            cur.skip_subtree(j);
                            continue;
                        }
                        let cn = self.tree.node(j);
                        inspect_bar(j, cn);
                        if cn.scroll.is_some() {
                            cur.skip_subtree(j);
                        }
                    }
                } else {
                    for (j, cn) in self.tree.walk_nodes() {
                        if j == i || self.subtree_exiting(j) {
                            continue;
                        }
                        inspect_bar(j, cn);
                    }
                }
            }

            let thumb_spec = n.cold.get().and_then(|c| c.rare.get()).and_then(|r| {
                r.scroll_chrome
                    .as_ref()
                    .and_then(|d| d.vertical_thumb_metrics(self.clock))
                    .or_else(|| {
                        r.data.iter()
                            .find_map(|d| d.downcast_ref::<VerticalThumbMetrics>())
                            .map(|m| (m.min_thumb, m.device_pixels, m.clear_border))
                    })
            });

            let touch_y = self
                .pointer
                .touch_scroll()
                .is_some_and(|ts| ts.id() == n.id && !ts.horizontal());
            let mode_scrolling = matches!(
                st.mode,
                scroll_mode::ScrollMode::Wheel { .. }
                    | scroll_mode::ScrollMode::Glide { .. }
                    | scroll_mode::ScrollMode::Momentum { .. }
            );
            let user_scrolling = st.frame_scroll_motion
                || st.user_scrolling
                || st.user_direct
                || mode_scrolling
                || touch_y;

            out.push(ScrollSample {
                path: n.path.to_string(),
                offset_y,
                max_y: st.max as f32,
                pinned: st.pinned(),
                raw_offset_y: st.offset as f32,
                slack_y: st.slack.height(),
                viewport_h: viewport_rect[3],
                viewport_rect,
                input_delta_y: 0.0,
                committed_keep_y: st.frame_keep_y as f32,
                user_scrolling,
                painted_thumb,
                painted_track,
                thumb_spec,
            });
        }
        out
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintProbeCoreExt {
    fn record_pixel_probe(&mut self, i: usize, exact_px: [f32; 4], box_px: [f32; 4], content_start: usize);
    fn paints(&self) -> HashMap<(String, bool), Paint>;
    fn motion_probes(&self) -> HashMap<(String, bool), NodeMotionProbe>;
    fn frame_meta(&self, why: u16, script_step: Option<String>) -> FrameMeta;
    fn rich_scroll_samples(&self) -> Vec<ScrollSample>;
}

fn unpremul([r, g, b, a]: [f32; 4]) -> Color {
    if a <= 1e-6 { Color::TRANSPARENT } else { Color { r: r / a, g: g / a, b: b / a, a } }
}

trait AlphaTimes {
    fn alpha_times(self, k: f32) -> Self;
}

impl AlphaTimes for Color {
    fn alpha_times(self, k: f32) -> Color {
        self.alpha(self.a * k)
    }
}
