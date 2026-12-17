//! Per-frame collection of visible `El::native_view` placements in physical device pixels.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use crate::native_view::{NativeViewDraw, NativeViewPlacement};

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
        let Some(nv) = self.tree.nodes[i].native_view.as_ref() else {
            return false;
        };
        let placement = match nv.placement() {
            NativeViewPlacement::Under if nv.has_windows_hwnd_child() => NativeViewPlacement::Above,
            other => other,
        };
        if self.tree.nodes[i].hidden() || self.subtree_exiting(i) {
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
        let n = &self.tree.nodes[i];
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
            && self.instances[at].params[1] == crate::render::KIND_LAYER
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
        }
        let punch_at = (placement == NativeViewPlacement::Under && !self.paint.suppress_under_punch()).then(|| {
            self.push_native_view_under_punch([r[0], r[1], w, h], radii, content_clip, fade, fade_origin)
        });
        let radius = crate::system_material::clamp_radius(radii.map(f32::abs), w, h);
        self.paint.push_native_view(NativeViewDraw::from_parts(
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
        ));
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
                .node_index
                .get(&draw.id)
                .copied()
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
