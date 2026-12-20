//! Same-length `Kind::Layer` / `Kind::LayerEnd` flattening when offscreen layer-effect hooks are
//! unavailable or the renderer runs on `Uber::FlatCore`.
//!
//! Keeps the raw caller slice intact in `Uploads::baseline` (preserving `last_instances`,
//! `held_instances`, partial `Damage`, and `UploadPrefixProof`) while pushing each scope's
//! composed clip, soft clip fade, rounded clip radii, opacity, and `spatial_id` directly onto its
//! interior primitives and replacing `Kind::Layer` / `Kind::LayerEnd` markers with inert,
//! clipped-out zero-area `Kind::Rect` records.

#![forbid(unsafe_code)]

use std::ops::Range;

use crate::instance::{
    Instance, KIND_RECT, Kind, NO_CLIP, STOP_FADE_BIAS, pack_clip_radii, pack_fade,
    unpack_clip_radii, unpack_fade,
};

use super::image_fast::SpanImageScan;

const FADE_MAX_PX: f32 = 65_504.0;
const FADE_STOPS_BIT: u32 = 0x80;

/// Zero-area, fully clipped-out `Kind::Rect` (`RunKind::RectFast`) replacing `Kind::Layer` and
/// `Kind::LayerEnd` markers so neither `shader.wgsl` (`kind == 8.0` image-atlas read) nor
/// `rect_fast.wgsl` emits fragments or changes instance indices.
const INERT_RECT: Instance = Instance {
    rect: [0.0; 4],
    radii: [0.0; 4],
    fill: [0.0; 4],
    border: [0.0; 4],
    params: [0.0, KIND_RECT, 0.0, 1.0],
    uv: [0.0; 4],
    clip: [0.0; 4],
    fade: [0; 4],
};

#[derive(Clone, Copy)]
struct FlatLayerScope {
    begin: u32,
    clip: [f32; 4],
    fade: [u32; 4],
    opacity: f32,
    spatial_id: u16,
}

/// Action `write_instances` must apply after reconciling raw-stream dirty spans with flattened
/// layer scopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlatDirtyEffect {
    /// No flattening transition occurred and no dirty span touched a flattened layer scope.
    None,
    /// Flattening toggled on/off or scope boundaries changed; `dirty_spans` covers `0..len`.
    Full,
    /// A dirty span modified an interior primitive inside an unchanged scope (no header dirty);
    /// rebatch and invalidate occlusion because composed `clip`/`fade` can change `RunKind`.
    InteriorTouched,
    /// One or more scope headers fell in `dirty_spans`; their `[begin..=end]` spans were merged
    /// starting at the returned earliest `begin`.
    Expanded(usize),
}

/// Returns `true` when `instances` contains any `Kind::Layer` or `Kind::LayerEnd` marker and
/// offscreen layer-effect hooks are unavailable (or the renderer runs on `Uber::FlatCore`).
///
/// Short-circuits in O(1) without scanning `instances` when concrete FX hooks are registered on a
/// non-`FlatCore` renderer.
#[inline]
pub(crate) fn should_flatten_layers(is_flat_core: bool, instances: &[Instance]) -> bool {
    (is_flat_core || !crate::layers_core::fx_hooks::has_fx_renderer_hooks())
        && instances
            .iter()
            .any(|i| matches!(i.kind(), Some(Kind::Layer | Kind::LayerEnd)))
}

#[inline]
fn sanitize_opacity(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        v.min(1.0)
    } else {
        0.0
    }
}

#[inline]
fn clip_is_empty(c: [f32; 4]) -> bool {
    !(c[2] > c[0] && c[3] > c[1])
}

#[inline]
fn fade_extent(w: f32) -> f32 {
    if w > STOP_FADE_BIAS {
        w - STOP_FADE_BIAS
    } else {
        w.abs()
    }
}

#[inline]
fn same_fade_kind(a: f32, b: f32) -> bool {
    (a > STOP_FADE_BIAS) == (b > STOP_FADE_BIAS) && (a < 0.0) == (b < 0.0)
}

#[inline]
fn with_fade_tag(template: f32, extent: f32) -> f32 {
    let e = extent.clamp(0.0, FADE_MAX_PX);
    if template > STOP_FADE_BIAS {
        let tagged = STOP_FADE_BIAS + e;
        if tagged > STOP_FADE_BIAS { tagged } else { e }
    } else if template < 0.0 {
        -e
    } else {
        e
    }
}

#[inline]
fn decode_fade(clip: [f32; 4], fade: [u32; 4]) -> ([f32; 4], [f32; 4]) {
    if (fade[0] | fade[1]) == 0 {
        return ([0.0; 4], clip);
    }
    let (raw_w, offsets) = unpack_fade(fade);
    let mut widths = [0.0f32; 4];
    let mut origins = clip;
    for edge in 0..4 {
        let raw = raw_w[edge];
        let mag = raw.abs();
        let off_byte = (fade[2] >> (edge * 8)) & 0x7f;
        if mag <= 0.0 || !raw.is_finite() || off_byte >= 127 {
            continue;
        }
        let is_stops = ((fade[2] >> (edge * 8)) & FADE_STOPS_BIT) != 0;
        widths[edge] = if is_stops {
            let tagged = STOP_FADE_BIAS + mag;
            if tagged > STOP_FADE_BIAS { tagged } else { mag }
        } else {
            raw
        };
        let dist = offsets[edge] * mag;
        origins[edge] = if edge < 2 { clip[edge] - dist } else { clip[edge] + dist };
    }
    (widths, origins)
}

#[inline]
fn compose_clip_radii(
    outer_clip: [f32; 4],
    outer_word: u32,
    inner_clip: [f32; 4],
    inner_word: u32,
    next_clip: [f32; 4],
) -> u32 {
    if outer_word == 0 && inner_word == 0 {
        return 0;
    }
    if inner_word == 0 && next_clip == outer_clip {
        return outer_word;
    }
    if outer_word == 0 && next_clip == inner_clip {
        return inner_word;
    }
    let outer_r = unpack_clip_radii(outer_word);
    let inner_r = unpack_clip_radii(inner_word);
    let corner_matches = |clip: [f32; 4], corner: usize| -> bool {
        let (xi, yi) = match corner {
            0 => (0, 1),
            1 => (2, 1),
            2 => (2, 3),
            _ => (0, 3),
        };
        next_clip[xi] == clip[xi] && next_clip[yi] == clip[yi]
    };
    let clean = |v: f32| if v.is_nan() { 0.0 } else { v };
    let mut out = [0.0f32; 4];
    for c in 0..4 {
        let or = if outer_word != 0 && corner_matches(outer_clip, c) {
            clean(outer_r[c])
        } else {
            0.0
        };
        let ir = if inner_word != 0 && corner_matches(inner_clip, c) {
            clean(inner_r[c])
        } else {
            0.0
        };
        out[c] = if ir.abs() > or.abs() { ir } else { or };
    }
    pack_clip_radii(next_clip, out)
}

#[inline]
fn compose_clip_fade(
    outer_clip: [f32; 4],
    outer_fade: [u32; 4],
    inner_clip: [f32; 4],
    inner_fade: [u32; 4],
) -> ([f32; 4], [u32; 4]) {
    if clip_is_empty(outer_clip) || clip_is_empty(inner_clip) {
        return ([0.0; 4], [0; 4]);
    }
    if inner_clip == NO_CLIP && inner_fade == [0; 4] {
        return (outer_clip, outer_fade);
    }
    if outer_clip == NO_CLIP && outer_fade == [0; 4] {
        return (inner_clip, inner_fade);
    }
    let next_clip = [
        outer_clip[0].max(inner_clip[0]),
        outer_clip[1].max(inner_clip[1]),
        outer_clip[2].min(inner_clip[2]),
        outer_clip[3].min(inner_clip[3]),
    ];
    if clip_is_empty(next_clip) {
        return ([0.0; 4], [0; 4]);
    }
    if next_clip == outer_clip && inner_fade == [0; 4] {
        return (outer_clip, outer_fade);
    }
    if next_clip == inner_clip && outer_fade == [0; 4] {
        return (inner_clip, inner_fade);
    }

    let (mut widths, mut origins) = decode_fade(outer_clip, outer_fade);
    let (in_w, in_o) = decode_fade(inner_clip, inner_fade);
    for edge in 0..4 {
        let mut w = fade_extent(widths[edge]);
        if w > 0.0 && w.is_finite() {
            let d_out = if edge < 2 {
                next_clip[edge] - origins[edge]
            } else {
                origins[edge] - next_clip[edge]
            };
            if !d_out.is_finite() || d_out >= w {
                widths[edge] = 0.0;
                origins[edge] = next_clip[edge];
                w = 0.0;
            }
        }
        let o = fade_extent(in_w[edge]);
        if o <= 0.0 || !o.is_finite() {
            continue;
        }
        let d_in = if edge < 2 {
            next_clip[edge] - in_o[edge]
        } else {
            in_o[edge] - next_clip[edge]
        };
        if !d_in.is_finite() || d_in >= o {
            continue;
        }
        if w <= 0.0 || !w.is_finite() {
            widths[edge] = in_w[edge];
            origins[edge] = in_o[edge];
            continue;
        }
        let d_out = if edge < 2 {
            next_clip[edge] - origins[edge]
        } else {
            origins[edge] - next_clip[edge]
        };
        let (d_o, d_i) = (d_out.max(0.0), d_in.max(0.0));
        let (r_out, r_in) = (w - d_o, o - d_i);
        if r_out <= 0.0 {
            widths[edge] = in_w[edge];
            origins[edge] = in_o[edge];
        } else if r_in <= 0.0 || (d_i * w >= d_o * o && r_in <= r_out) {
            // Outer ramp is already at least as dark at the edge and reaches at least as far in.
        } else if d_i * w <= d_o * o && r_in >= r_out {
            widths[edge] = if same_fade_kind(widths[edge], in_w[edge]) {
                in_w[edge]
            } else {
                with_fade_tag(widths[edge], o)
            };
            origins[edge] = in_o[edge];
        } else {
            // Preserve the darker boundary progress and deeper opaque distance under the outer tag.
            let (eff_w, eff_r) = if r_in > r_out {
                ((r_in * (w / r_out)).min(FADE_MAX_PX), r_in)
            } else {
                ((r_out * (o / r_in)).min(FADE_MAX_PX), r_out)
            };
            let eff_d = (eff_w - eff_r).max(0.0);
            widths[edge] = with_fade_tag(widths[edge], eff_w);
            origins[edge] = if edge < 2 {
                next_clip[edge] - eff_d
            } else {
                next_clip[edge] + eff_d
            };
        }
    }

    let mut out_fade = if widths == [0.0; 4] {
        [0; 4]
    } else {
        pack_fade(widths, origins, next_clip)
    };
    out_fade[3] =
        compose_clip_radii(outer_clip, outer_fade[3], inner_clip, inner_fade[3], next_clip);
    (next_clip, out_fade)
}

/// Flattens `Kind::Layer` / `Kind::LayerEnd` scopes from `instances` into `out` with identical
/// length (`out.len() == instances.len()`), and populates `scopes` with sorted `(begin, end)`
/// inclusive index pairs for every opened `Kind::Layer` (unclosed scopes terminate at
/// `instances.len() - 1`). Stray `Kind::LayerEnd` markers become inert rects without panicking.
///
/// Soft-fade words are kept intact because `CompactGlyphPlan` accepts faded glyphs and
/// `Uber::FlatCore`'s `rect_fast` / `glyph_compact_unfaded` pipelines enforce `clip` while
/// ignoring `fade`.
pub(crate) fn flatten_layers_into(
    instances: &[Instance],
    out: &mut Vec<Instance>,
    scopes: &mut Vec<(u32, u32)>,
) {
    out.clear();
    scopes.clear();
    if instances.is_empty() {
        return;
    }
    out.reserve(instances.len());
    let mut stack: Vec<FlatLayerScope> = Vec::with_capacity(8);
    for (idx, inst) in instances.iter().enumerate() {
        let idx_u32 = idx as u32;
        match inst.kind() {
            Some(Kind::Layer) => {
                let raw_opacity = sanitize_opacity(inst.fill[3]);
                let raw_sid = inst.spatial_id();
                let scope = if let Some(&outer) = stack.last() {
                    let opacity = outer.opacity * raw_opacity;
                    let (clip, fade) = if opacity == 0.0 {
                        ([0.0; 4], [0; 4])
                    } else {
                        compose_clip_fade(outer.clip, outer.fade, inst.clip, inst.fade)
                    };
                    let spatial_id = if raw_sid != 0 { raw_sid } else { outer.spatial_id };
                    FlatLayerScope { begin: idx_u32, clip, fade, opacity, spatial_id }
                } else {
                    let (clip, fade) = if raw_opacity == 0.0 || clip_is_empty(inst.clip) {
                        ([0.0; 4], [0; 4])
                    } else {
                        (inst.clip, inst.fade)
                    };
                    FlatLayerScope {
                        begin: idx_u32,
                        clip,
                        fade,
                        opacity: raw_opacity,
                        spatial_id: raw_sid,
                    }
                };
                stack.push(scope);
                out.push(INERT_RECT);
            }
            Some(Kind::LayerEnd) => {
                if let Some(scope) = stack.pop() {
                    scopes.push((scope.begin, idx_u32));
                }
                out.push(INERT_RECT);
            }
            _ => {
                if let Some(&scope) = stack.last() {
                    let mut child = *inst;
                    if child.spatial_id() == 0 && scope.spatial_id != 0 {
                        child = child.with_spatial_id(scope.spatial_id);
                    }
                    if scope.opacity == 0.0 {
                        child.scale_opacity(0.0);
                        child.clip = [0.0; 4];
                        child.fade = [0; 4];
                    } else {
                        if scope.opacity < 1.0 {
                            child.scale_opacity(scope.opacity);
                        }
                        let (clip, fade) =
                            compose_clip_fade(scope.clip, scope.fade, child.clip, child.fade);
                        child.clip = clip;
                        child.fade = fade;
                    }
                    out.push(child);
                } else {
                    out.push(*inst);
                }
            }
        }
    }
    let last_idx = (instances.len() - 1) as u32;
    while let Some(scope) = stack.pop() {
        scopes.push((scope.begin, last_idx));
    }
    scopes.sort_unstable_by_key(|&(begin, _)| begin);
}

/// Reconciles raw-instance `dirty_spans` against flattening transitions and active `scopes`,
/// keeping `dirty_spans` sorted and disjoint before compact-aware flushing.
pub(crate) fn reconcile_dirty_spans(
    dirty_spans: &mut Vec<(Range<usize>, SpanImageScan)>,
    scopes: &[(u32, u32)],
    prev_scopes: &[(u32, u32)],
    was_flat: bool,
    flatten_active: bool,
    len: usize,
) -> FlatDirtyEffect {
    if flatten_active != was_flat || scopes != prev_scopes {
        dirty_spans.clear();
        if len > 0 {
            dirty_spans.push((0..len, SpanImageScan::Unknown));
        }
        return FlatDirtyEffect::Full;
    }
    if !flatten_active || dirty_spans.is_empty() || scopes.is_empty() || len == 0 {
        return FlatDirtyEffect::None;
    }
    // Invalidate raw `SpanImageScan` metadata on spans touching any flattened scope because
    // inherited `spatial_id` updates `params[1]` and can invalidate `KIND_IMAGE` tag scans.
    let mut touched_scope = false;
    for (span, scan) in dirty_spans.iter_mut() {
        let overlaps = scopes.iter().any(|&(b, e)| {
            let s = b as usize;
            let end = (e as usize).saturating_add(1).min(len);
            span.start < end && s < span.end
        });
        if overlaps {
            touched_scope = true;
            *scan = SpanImageScan::Unknown;
        }
    }
    let orig_len = dirty_spans.len();
    let mut earliest_header: Option<usize> = None;
    for &(b, e) in scopes {
        let begin = b as usize;
        if begin >= len {
            continue;
        }
        if dirty_spans[..orig_len].iter().any(|(r, _)| r.start <= begin && begin < r.end) {
            let end = (e as usize).saturating_add(1).min(len);
            if end > begin {
                dirty_spans.push((begin..end, SpanImageScan::Unknown));
                earliest_header = Some(earliest_header.map_or(begin, |prev| prev.min(begin)));
            }
        }
    }
    let Some(earliest) = earliest_header else {
        return if touched_scope { FlatDirtyEffect::InteriorTouched } else { FlatDirtyEffect::None };
    };
    dirty_spans.sort_unstable_by_key(|(r, _)| (r.start, r.end));
    let mut write = 0usize;
    for read in 0..dirty_spans.len() {
        let (span, scan) = dirty_spans[read].clone();
        if span.is_empty() {
            continue;
        }
        if write > 0 && span.start <= dirty_spans[write - 1].0.end {
            if span.end > dirty_spans[write - 1].0.end {
                dirty_spans[write - 1].0.end = span.end;
            }
            dirty_spans[write - 1].1 = SpanImageScan::Unknown;
        } else {
            dirty_spans[write] = (span, scan);
            write += 1;
        }
    }
    dirty_spans.truncate(write);
    FlatDirtyEffect::Expanded(earliest)
}

/// Updates `uploads`'s flattened instance cache and reconciles `dirty_spans`, compact-sync flags,
/// `diff`, and `shadow_prev_len` for `write_instances`.
#[allow(clippy::too_many_arguments)]
pub(super) fn sync_flattened_uploads(
    uploads: &mut super::Uploads,
    instances: &[Instance],
    was_flat: bool,
    flatten_active: bool,
    has_prev_compact: bool,
    compact_synced: bool,
    dirty_spans: &mut Vec<(Range<usize>, SpanImageScan)>,
    needs_compact_sync: &mut bool,
    compact_first_dirty: &mut usize,
    diff: &mut super::DiffOutcome,
    shadow_prev_len: &mut Option<usize>,
) {
    let prev_scopes = std::mem::take(&mut uploads.flat_layer_scopes);
    if flatten_active {
        flatten_layers_into(instances, &mut uploads.flat_layers, &mut uploads.flat_layer_scopes);
    } else {
        uploads.flat_layers.clear();
    }
    uploads.flat_layers_active = flatten_active;
    match reconcile_dirty_spans(
        dirty_spans,
        &uploads.flat_layer_scopes,
        &prev_scopes,
        was_flat,
        flatten_active,
        instances.len(),
    ) {
        FlatDirtyEffect::None => {}
        FlatDirtyEffect::Full => {
            *needs_compact_sync = !instances.is_empty() || has_prev_compact || !compact_synced;
            *compact_first_dirty = 0;
            diff.rebatch = true;
            diff.invalidate_occlusion = true;
            diff.first_changed = None;
            diff.uploaded_spans = u64::from(!instances.is_empty());
            diff.uploaded_instances = instances.len() as u64;
            *shadow_prev_len = None;
        }
        FlatDirtyEffect::InteriorTouched => {
            diff.rebatch = true;
            diff.invalidate_occlusion = true;
            *shadow_prev_len = None;
        }
        FlatDirtyEffect::Expanded(earliest) => {
            *needs_compact_sync = true;
            *compact_first_dirty = (*compact_first_dirty).min(earliest);
            diff.rebatch = true;
            diff.invalidate_occlusion = true;
            diff.first_changed = diff.first_changed.map(|fc| fc.min(earliest));
            diff.uploaded_spans = dirty_spans.len() as u64;
            diff.uploaded_instances = dirty_spans.iter().map(|(r, _)| r.len() as u64).sum();
            *shadow_prev_len = None;
        }
    }
}

#[cfg(test)]
#[path = "flat_layers_tests.rs"]
mod tests;
