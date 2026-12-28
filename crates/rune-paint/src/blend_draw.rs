//! Single-draw [`BlendMode`] emission helpers for the 128-byte [`Instance`] ABI.
//!
//! Non-layer [`Instance`] records carry no blend-mode field so the 128-byte GPU vertex layout and
//! precompiled shader archives stay untouched. These helpers emit [`BlendMode::Normal`] draws
//! directly with zero overhead, drop [`BlendMode::Dst`] no-ops, and wrap any other [`BlendMode`]
//! (including all [`BlendMode::reads_backdrop`] modes and destination-clearing Porter-Duff modes)
//! in a minimal isolated `Kind::Layer` / `Kind::LayerEnd` scope.

#![forbid(unsafe_code)]

use rune_core::BlendMode;

use crate::{Instance, Kind, LayerSpec, NO_CLIP};

#[inline]
fn intersect_clip(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}

#[inline]
fn is_finite_nonempty(r: [f32; 4]) -> bool {
    r.iter().all(|v| v.is_finite()) && r[2] > r[0] && r[3] > r[1]
}

#[inline]
fn mark_blend_used(mode: BlendMode) {
    if mode.reads_backdrop() {
        rune_core::render_used::mark_layer_effects();
    } else {
        rune_core::render_used::mark_layer_isolation();
    }
}

#[inline]
fn clearing_draw_edges(draw: &Instance) -> [f32; 4] {
    // For axis-aligned box primitives, use the exact un-padded `rect` so the 1 px AA apron in
    // `layer_bounds` does not clear pixels immediately outside an integer-aligned shape.
    let raw = match draw.kind() {
        Some(
            Kind::Rect
            | Kind::Gradient
            | Kind::Image
            | Kind::Inset
            | Kind::Dashed
            | Kind::Radial,
        ) => {
            let r = draw.rect;
            [r[0], r[1], r[0] + r[2], r[1] + r[3]]
        }
        _ => return draw.layer_bounds(),
    };
    if draw.clip == NO_CLIP {
        raw
    } else {
        intersect_clip(raw, draw.clip)
    }
}

#[inline]
fn emit_wrapped(
    out: &mut Vec<Instance>,
    draw: Instance,
    mode: BlendMode,
    edges: [f32; 4],
    layer_clip: [f32; 4],
) -> usize {
    if !is_finite_nonempty(edges) {
        return 0;
    }
    let x0 = edges[0].floor();
    let y0 = edges[1].floor();
    let x1 = edges[2].ceil();
    let y1 = edges[3].ceil();
    if !(x1 > x0 && y1 > y0) {
        return 0;
    }
    mark_blend_used(mode);
    let bounds = [x0, y0, x1 - x0, y1 - y0];
    out.reserve(3);
    out.push(Instance::begin_layer(bounds, layer_clip, LayerSpec::default()).with_blend_mode(mode));
    out.push(draw);
    out.push(Instance::end_layer());
    3
}

/// Appends a single [`Instance`] composited with `mode` to `out`, returning the number of
/// instances pushed (`0`, `1`, or `3`).
///
/// - [`BlendMode::Normal`] pushes `draw` inline with zero layer overhead.
/// - [`BlendMode::Dst`] pushes nothing because the destination is unchanged.
/// - `Kind::Layer` records attach `mode` directly via [`Instance::with_blend_mode`].
/// - All other modes wrap `draw` in a tight isolated `Kind::Layer` / `Kind::LayerEnd` scope
///   bounded to the primitive (intersected with `draw.clip`), preserving the 128-byte [`Instance`]
///   ABI and routing [`BlendMode::reads_backdrop`] modes through the GPU backdrop-copy shader and
///   `cpu_boot` premultiplied blender.
///
/// For destination-clearing modes (`!mode.preserves_transparent_source()`) that should also clear
/// pixels outside the primitive up to an active clip rectangle (such as `drawPaint` or
/// clip-bounded `DstIn` masking), use [`push_blended_draw_in_clip`].
pub fn push_blended_draw(out: &mut Vec<Instance>, draw: Instance, mode: BlendMode) -> usize {
    if mode.is_normal() {
        out.push(draw);
        return 1;
    }
    match draw.kind() {
        Some(Kind::Layer) => {
            mark_blend_used(mode);
            out.push(draw.with_blend_mode(mode));
            return 1;
        }
        Some(Kind::LayerEnd) => {
            out.push(draw);
            return 1;
        }
        _ => {}
    }
    if mode == BlendMode::Dst {
        return 0;
    }
    if mode.preserves_transparent_source() {
        let edges = draw.layer_bounds();
        emit_wrapped(out, draw, mode, edges, draw.clip)
    } else {
        let edges = clearing_draw_edges(&draw);
        emit_wrapped(out, draw, mode, edges, edges)
    }
}

/// Appends a single [`Instance`] composited with `mode` inside active device-pixel `clip`
/// (`[x0, y0, x1, y1]`), returning the number of instances pushed (`0`, `1`, or `3`).
///
/// For modes that preserve transparent source pixels, the emitted scope stays tightly bounded to
/// `draw` intersected with `clip`. For destination-clearing modes (`Clear`, `Src`, `SrcIn`,
/// `DstIn`, `SrcOut`, `DstAtop`, `Modulate`), a finite `clip` bounds the full isolated scope so
/// uncovered pixels inside `clip` receive `blend(0, dst) = 0`. When `clip` is [`NO_CLIP`] or
/// non-finite, this falls back to [`push_blended_draw`]'s primitive-bounded scope.
pub fn push_blended_draw_in_clip(
    out: &mut Vec<Instance>,
    mut draw: Instance,
    mode: BlendMode,
    clip: [f32; 4],
) -> usize {
    if clip.iter().any(|v| v.is_nan()) || !(clip[2] > clip[0] && clip[3] > clip[1]) {
        return 0;
    }
    if clip != NO_CLIP {
        draw.clip = if draw.clip == NO_CLIP { clip } else { intersect_clip(draw.clip, clip) };
    }
    if mode.is_normal()
        || mode == BlendMode::Dst
        || mode.preserves_transparent_source()
        || matches!(draw.kind(), Some(Kind::Layer | Kind::LayerEnd))
        || clip == NO_CLIP
        || !is_finite_nonempty(clip)
    {
        return push_blended_draw(out, draw, mode);
    }
    emit_wrapped(out, draw, mode, clip, clip)
}

impl Instance {
    /// Appends `self` composited with `mode` to `out`. See [`push_blended_draw`].
    #[inline]
    pub fn push_blended(self, out: &mut Vec<Instance>, mode: BlendMode) -> usize {
        push_blended_draw(out, self, mode)
    }

    /// Appends `self` composited with `mode` inside active device-pixel `clip` (`[x0, y0, x1, y1]`)
    /// to `out`. See [`push_blended_draw_in_clip`].
    #[inline]
    pub fn push_blended_in_clip(
        self,
        out: &mut Vec<Instance>,
        mode: BlendMode,
        clip: [f32; 4],
    ) -> usize {
        push_blended_draw_in_clip(out, self, mode, clip)
    }
}
