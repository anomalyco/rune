//! Per-frame collection of visible `El::native_view` placements in physical device pixels.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use crate::native_view::{NativeViewDraw, NativeViewPlacement, NativeViewRoundedClip};

/// Tolerance in physical pixels when checking whether a visible native-view box enters an
/// enclosing rounded clip's corner square (avoids 1-ULP drift at fractional DPI).
const ROUNDED_CLIP_CORNER_EPS: f32 = 1e-3;

/// Intersects two `[x0, y0, x1, y1]` edge boxes.
#[inline]
fn intersect_edges(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}

/// True when `visible` (`[x0, y0, x1, y1]`) enters any positive-radius corner square of `mask`
/// (`[x0, y0, x1, y1]`, `radii = [tl, tr, br, bl]`).
#[inline]
fn rounded_clip_touches_box(mask: [f32; 4], radii: [f32; 4], visible: [f32; 4]) -> bool {
    let [mx0, my0, mx1, my1] = mask;
    let [vx0, vy0, vx1, vy1] = visible;
    if vx1 <= mx0 || vx0 >= mx1 || vy1 <= my0 || vy0 >= my1 {
        return false;
    }
    let [tl, tr, br, bl] = radii;
    let eps = ROUNDED_CLIP_CORNER_EPS;
    (tl > 0.0 && vx0 + eps < mx0 + tl && vy0 + eps < my0 + tl)
        || (tr > 0.0 && vx1 - eps > mx1 - tr && vy0 + eps < my0 + tr)
        || (br > 0.0 && vx1 - eps > mx1 - br && vy1 - eps > my1 - br)
        || (bl > 0.0 && vx0 + eps < mx0 + bl && vy1 - eps > my1 - bl)
}

/// Finds the nearest upright enclosing rounded clip (`El::clip_rounded` or `El::clip_corners`,
/// inset inside any active border) whose positive-radius corner zones intersect `visible`
/// (`[x0, y0, x1, y1]`) in physical device pixels. Returns `None` when no ancestor applies a
/// non-zero rounded clip touching `visible`.
fn nearest_rounded_ancestor_clip(
    rt: &RuntimeCore,
    i: usize,
    visible: [f32; 4],
) -> Option<NativeViewRoundedClip> {
    let s = rt.env.scale;
    if !s.is_finite() || s <= 0.0 {
        return None;
    }
    let mut parent = rt.tree.node(i).parent();
    while let Some(p) = parent {
        let anc = rt.tree.node(p);
        parent = anc.parent();
        let Some(inh) = rt.paint.inh_scratch.get(p) else {
            continue;
        };
        let pmod = rt.paint.inh_mod_of(inh);
        if pmod.turn != 0 {
            continue;
        }
        if anc.vis.clip_radius.is_none() && anc.vis.clip_corners.is_none() {
            continue;
        }
        let Some(&d) = rt.paint.drawn.get(p) else {
            continue;
        };
        let r_px = [d[0] * s, d[1] * s, (d[0] + d[2]) * s, (d[1] + d[3]) * s];
        if r_px[2] <= r_px[0] || r_px[3] <= r_px[1] {
            return None;
        }
        let snap_off = inh.snap_off() || anc.vis_flags.no_pixel_snap();
        let mask_px = rt.clamp_to_scroll_viewport(p, r_px, snap_off, s);
        let (mw, mh) = ((mask_px[2] - mask_px[0]).max(0.0), (mask_px[3] - mask_px[1]).max(0.0));
        if mw <= 0.0 || mh <= 0.0 {
            return None;
        }
        let raw_radii = anc.vis.clip_corners.unwrap_or_else(|| {
            if anc.vis.radii() != [0.0; 4] {
                rt.scene_presented_at(p, anc.id).map_or_else(|| anc.vis.radii(), |pr| pr.radius.0)
            } else {
                [anc.vis.clip_radius.unwrap_or(0.0); 4]
            }
        });
        let half_px = mw.min(mh) * 0.5;
        let sc_p = if pmod.scale.is_finite() && pmod.scale > 0.0 { pmod.scale } else { 0.0 };
        let own_radii_px = raw_radii.map(|v| {
            if v.is_finite() && v > 0.0 { (v * sc_p * s).min(half_px) } else { 0.0 }
        });
        let border_inset_px = rt.node_active_border_inset_px(p, s);
        let (mask_px, radii_px) = if border_inset_px != [0.0; 4] {
            let (inner_edges, inner_round) = border::inset_round_mask_for_border(
                r_px,
                (mask_px, own_radii_px),
                border_inset_px,
            );
            (inner_edges, inner_round.map_or([0.0; 4], |(_, ir)| ir.map(f32::abs)))
        } else {
            (mask_px, own_radii_px)
        };
        let radii_px = radii_px.map(|v| if v.is_finite() && v > 0.0 { v } else { 0.0 });
        let (fw, fh) = ((mask_px[2] - mask_px[0]).max(0.0), (mask_px[3] - mask_px[1]).max(0.0));
        if fw <= 0.0 || fh <= 0.0 {
            return None;
        }
        if visible[2] <= mask_px[0]
            || visible[0] >= mask_px[2]
            || visible[3] <= mask_px[1]
            || visible[1] >= mask_px[3]
        {
            return None;
        }
        if rounded_clip_touches_box(mask_px, radii_px, visible) {
            return Some(NativeViewRoundedClip {
                rect: [mask_px[0], mask_px[1], fw, fh],
                radii: radii_px,
            });
        }
    }
    None
}

#[allow(clippy::type_complexity)]
struct NativeViewPaintHooks {
    record: fn(
        &mut RuntimeCore,
        usize,
        [f32; 4],
        [f32; 4],
        f32,
        [f32; 4],
        [f32; 4],
        [f32; 4],
        [f32; 4],
        [f32; 4],
        Option<([f32; 4], [f32; 4])>,
        bool,
    ) -> bool,
    resolve_occluders: fn(&mut RuntimeCore),
}

static NATIVE_VIEW_PAINT_HOOK: crate::runtime::hooks::HookSlot<NativeViewPaintHooks> =
    crate::runtime::hooks::HookSlot::new();

#[inline]
#[doc(hidden)] pub fn register_native_view_paint() {
    if NATIVE_VIEW_PAINT_HOOK.get().is_some() {
        return;
    }
    register_native_view_paint_cold();
}

#[cold]
#[inline(never)]
fn register_native_view_paint_cold() {
    NATIVE_VIEW_PAINT_HOOK.register(NativeViewPaintHooks {
        record: RuntimeCore::record_native_view_draw_impl,
        resolve_occluders: RuntimeCore::resolve_native_view_occluders_impl,
    });
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn native_view_paint_hook_registered() -> bool {
    NATIVE_VIEW_PAINT_HOOK.get().is_some()
}

impl PaintNativeViewCoreExt for RuntimeCore {
    /// Visible `El::native_view` elements of the last built frame, in paint order and physical pixels.
    #[inline]
    fn native_views(&self) -> &[NativeViewDraw] {
        self.paint.native_views()
    }

    /// Computes physical-pixel rect, effective rectangular clip (including scroll/ancestor clips
    /// and window viewport), corner radius, opacity, placement, and `inert` flag for a painted
    /// `El::native_view` / `El::native_view_under` node, pushing a [`NativeViewDraw`] when visible.
    ///
    /// Neutralizes any earlier root-pass [`NativeViewPlacement::Under`] hole punch for the same
    /// slot (matching last-wins deduplication across platform hosts), then punches a transparent
    /// hole at this element's paint-order position when `placement == NativeViewPlacement::Under`.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn record_native_view_draw(
        &mut self,
        i: usize,
        r: [f32; 4],
        radii: [f32; 4],
        effective_opacity: f32,
        pinh_clip: [f32; 4],
        content_clip: [f32; 4],
        fade: [f32; 4],
        fade_origin: [f32; 4],
        vp: [f32; 4],
        turned: Option<([f32; 4], [f32; 4])>,
        in_isolated_layer: bool,
    ) -> bool {
        let Some(h) = NATIVE_VIEW_PAINT_HOOK.get() else {
            debug_assert!(false, "record_native_view_draw dispatched without native view hook registered");
            return false;
        };
        (h.record)(
            self,
            i,
            r,
            radii,
            effective_opacity,
            pinh_clip,
            content_clip,
            fade,
            fade_origin,
            vp,
            turned,
            in_isolated_layer,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record_native_view_draw_impl(
        &mut self,
        i: usize,
        r: [f32; 4],
        radii: [f32; 4],
        effective_opacity: f32,
        pinh_clip: [f32; 4],
        content_clip: [f32; 4],
        fade: [f32; 4],
        fade_origin: [f32; 4],
        vp: [f32; 4],
        turned: Option<([f32; 4], [f32; 4])>,
        in_isolated_layer: bool,
    ) -> bool {
        let placement = {
            let Some(nv) = self.tree.node(i).native_view.as_ref() else {
                return false;
            };
            match nv.placement() {
                NativeViewPlacement::Under if nv.has_windows_hwnd_child() => NativeViewPlacement::Above,
                NativeViewPlacement::Under
                    if nv.requires_runtime_under() && !self.host.native_view_under_supported =>
                {
                    NativeViewPlacement::Above
                }
                other => other,
            }
        };
        if self.tree.node(i).hidden() || self.subtree_exiting(i) {
            return false;
        }
        let in_modal = self.modal_member(i);
        // `Above` views composite above CAMetalLayer, so omit them behind an active modal.
        // `Under` views composite beneath Rune's canvas, so keep them visible with `inert: true`
        // while a modal renders over them (disabling `hitTest:` and VoiceOver).
        if placement == NativeViewPlacement::Above && !in_modal {
            return false;
        }
        // An `Under` view cannot punch through an offscreen isolated/cached/turned layer; hide the
        // under-host for those frames instead of flipping it above or emitting a stray hole punch.
        if placement == NativeViewPlacement::Under && in_isolated_layer {
            return false;
        }
        // OS-hosted native views need exact window-space frames and viewport clips every scroll
        // frame, so spill enclosing spatial scopes instead of deferring translation to the GPU.
        if self.paint.spatial.has_open() {
            if !self.paint.suppress_under_punch() {
                #[cfg(debug_assertions)]
                {
                    let id = self.tree.node(i).id;
                    self.paint.spatial.mark_active_spilled_for(id, "a native view");
                }
                self.spill_active_spatial();
            }
            return false;
        }
        let n = self.tree.node(i);
        let Some(nv) = n.native_view.as_ref() else {
            return false;
        };
        let id = n.id;
        let view_id = nv.view_id();
        let weak = nv.downgrade();
        let continuous = n.vis_flags.continuous_corners();
        let inert = n.inert() || !in_modal;
        let ignores_invert_colors = n.ignores_invert_colors();
        let paint_alpha = n.vis.paint_alpha;
        let opacity = (effective_opacity * self.tree.effective_layer_opacity(i) * paint_alpha)
            .clamp(0.0, 1.0);
        if opacity <= 0.001 {
            return false;
        }
        let (w, h) = ((r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0));
        if w <= 0.0 || h <= 0.0 {
            return false;
        }
        let (box_edges, hard_clip) = match turned {
            Some((bbox, outer_clip)) => (bbox, intersect_edges(outer_clip, vp)),
            None => (
                r,
                intersect_edges(intersect_edges(pinh_clip, content_clip), vp),
            ),
        };
        let visible = intersect_edges(box_edges, hard_clip);
        if visible[2] <= visible[0] || visible[3] <= visible[1] {
            return false;
        }
        let clip_cuts = visible[0] > box_edges[0] + 0.01
            || visible[1] > box_edges[1] + 0.01
            || visible[2] < box_edges[2] - 0.01
            || visible[3] < box_edges[3] - 0.01;
        let clip = clip_cuts.then_some([
            visible[0],
            visible[1],
            visible[2] - visible[0],
            visible[3] - visible[1],
        ]);
        // Last draw wins for a duplicate `NativeViewId` slot (`dedup_last_indices`); neutralize any
        // earlier `Under` hole punch for `view_id` in place so no orphaned transparent hole remains
        // where no native view mounts (preserving all downstream instance/mark/surface indices).
        let mut prev_punch = None;
        for prev in self.paint.native_views_mut().iter_mut() {
            if prev.view_id == view_id
                && let Some(at) = prev.punch_at.take()
            {
                prev_punch = Some(at);
            }
        }
        if let Some(at) = prev_punch
            && at + 2 < self.instances.len()
            && self.instances[at].kind() == Some(crate::render::Kind::Layer)
        {
            let noop = Instance {
                rect: [0.0; 4],
                radii: [0.0; 4],
                fill: [0.0; 4],
                border: [0.0; 4],
                params: [0.0, KIND_RECT, 0.0, 1.0],
                uv: [0.0; 4],
                clip: [0.0; 4],
                fade: [0; 4],
            };
            self.instances[at] = noop;
            self.instances[at + 1] = noop;
            self.instances[at + 2] = noop;
            if let Some(k) = self.paint.keep.get_mut() { k.invalidate_clean_inst_spans_from(at); }
        }
        let punch_at = (placement == NativeViewPlacement::Under && !self.paint.suppress_under_punch()).then(|| {
            self.push_native_view_under_punch([r[0], r[1], w, h], radii, content_clip, fade, fade_origin)
        });
        let rounded_clip = nearest_rounded_ancestor_clip(self, i, visible);
        let radius = crate::system_material::clamp_radius(radii.map(f32::abs), w, h);
        self.paint.push_native_view(
            NativeViewDraw::from_parts(
                id,
                view_id,
                [r[0], r[1], w, h],
                clip,
                radius,
                continuous,
                opacity,
                placement,
                inert,
                ignores_invert_colors,
                Vec::new(),
                weak,
                punch_at,
            )
            .with_rounded_clip(rounded_clip),
        );
        punch_at.is_some()
    }

    /// Punches a root-pass [`NativeViewPlacement::Under`] element's clipped, rounded, soft-faded
    /// box to premultiplied `(0, 0, 0, 0)` via a root-scoped `BlendMode::DstOut` layer (`Sa = 1.0`)
    /// so the native view compositing beneath Rune's canvas shows through while borders, outlines,
    /// children, overlays, and glass drawn afterward composite over it. Returns the start index in
    /// `self.instances` of the 3-instance punch sequence.
    fn push_native_view_under_punch(
        &mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        clip: [f32; 4],
        fade: [f32; 4],
        fade_origin: [f32; 4],
    ) -> usize {
        let start = self.instances.len();
        let mut begin = Instance::begin_layer(rect, clip, crate::render::LayerSpec::default())
            .with_blend_mode(crate::BlendMode::DstOut);
        begin.fade = crate::render::pack_fade(fade, fade_origin, clip);
        self.instances.push(begin);
        self.instances.push(Instance {
            rect,
            radii,
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        });
        self.instances.push(Instance::end_layer());
        start
    }

    /// Populates [`NativeViewDraw::occluders`] for every recorded native view once the frame's
    /// full paint order, `El::help` tooltips, and active in-app drag preview have finished.
    ///
    /// Returns immediately in O(1) when the frame contains no native views.
    #[inline]
    fn resolve_native_view_occluders(&mut self) {
        if self.paint.native_views().is_empty() {
            return;
        }
        let Some(h) = NATIVE_VIEW_PAINT_HOOK.get() else {
            debug_assert!(false, "resolve_native_view_occluders dispatched without native view hook registered");
            return;
        };
        (h.resolve_occluders)(self);
    }

    #[cold]
    #[inline(never)]
    fn resolve_native_view_occluders_impl(&mut self) {
        let len = self.paint.native_views().len();
        if len == 0 {
            return;
        }
        let s = self.env.scale;
        if !s.is_finite() || s <= 0.0 {
            return;
        }
        let mut resolved = Vec::with_capacity(len);
        for idx in 0..len {
            let draw = &self.paint.native_views()[idx];
            let occs = self
                .tree
                .slot_of_id(draw.id)
                .map(|node_idx| {
                    let vis = draw.clip.unwrap_or(draw.rect);
                    let target_vis = [
                        vis[0] / s,
                        vis[1] / s,
                        (vis[0] + vis[2]) / s,
                        (vis[1] + vis[3]) / s,
                    ];
                    let include_descendants = draw.placement == NativeViewPlacement::Under;
                    let mut list = self.drawn_above_node_with_descendants(
                        node_idx,
                        target_vis,
                        include_descendants,
                    );
                    for occ in &mut list {
                        occ.rect = occ.rect.map(|v| v * s);
                        occ.radii = occ.radii.map(|v| v * s);
                    }
                    list
                })
                .unwrap_or_default();
            resolved.push(occs);
        }
        for (draw, occs) in self.paint.native_views_mut().iter_mut().zip(resolved) {
            draw.occluders = occs;
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintNativeViewCoreExt {
    fn native_views(&self) -> &[NativeViewDraw];
    fn record_native_view_draw(&mut self, i: usize, r: [f32; 4], radii: [f32; 4], effective_opacity: f32, pinh_clip: [f32; 4], content_clip: [f32; 4], fade: [f32; 4], fade_origin: [f32; 4], vp: [f32; 4], turned: Option<([f32; 4], [f32; 4])>, in_isolated_layer: bool) -> bool;
    fn record_native_view_draw_impl(&mut self, i: usize, r: [f32; 4], radii: [f32; 4], effective_opacity: f32, pinh_clip: [f32; 4], content_clip: [f32; 4], fade: [f32; 4], fade_origin: [f32; 4], vp: [f32; 4], turned: Option<([f32; 4], [f32; 4])>, in_isolated_layer: bool) -> bool;
    fn push_native_view_under_punch(&mut self, rect: [f32; 4], radii: [f32; 4], clip: [f32; 4], fade: [f32; 4], fade_origin: [f32; 4]) -> usize;
    fn resolve_native_view_occluders(&mut self);
    fn resolve_native_view_occluders_impl(&mut self);
}
