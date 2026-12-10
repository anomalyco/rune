//! Single-point scoped pixel attribution (`blame_pixel`) over supported flat primitives.
//!
//! Avoids allocating a full-frame `Vec<Option<usize>>` owner surface (126.56 MiB at 3840x2160 on
//! 64-bit targets) or full-frame RGBA / offscreen layer buffers. Evaluates one pixel `(x, y)` in
//! `O(primitives)` time using a fixed-depth inline scissor stack (`MAX_LAYER_DEPTH`), reusing
//! `Scene::atlas`, and bounding both contributor and unsupported-primitive lists explicitly.
//!
//! Translucent top draws (such as antialiased glyph edges) are never disguised as the sole owner
//! of their background: both `translucent_top` and the bounded back-to-front `contributors` list
//! are reported, along with explicit truncation markers when more draws touch `(x, y)` than the
//! configured cap.

use std::collections::VecDeque;

use serde::Serialize;

use crate::{MAX_LAYER_DEPTH, NO_CLIP, Primitive, Scene, decode, encode, layer, shader};

/// Default maximum contributors retained per [`blame_pixel`] query (keeps the topmost draws).
pub const DEFAULT_MAX_CONTRIBUTORS: usize = 32;
/// Hard ceiling on `max_contributors` to keep auxiliary storage strictly bounded.
pub const MAX_CONTRIBUTORS_LIMIT: usize = 256;
/// Hard ceiling on unsupported-primitive diagnostics recorded for a single pixel query.
pub const MAX_UNSUPPORTED_HITS: usize = 64;

/// Reason a primitive covering the queried pixel cannot be attributed by the flat single-point
/// scalar scan without extra buffers or unimplemented shader paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsupportedReason {
    /// Image draw (`kind == 7`), not implemented in `rune-ref`.
    Image,
    /// Backdrop blur (`kind == 13`), requires a neighborhood readback of prior pixels.
    BackdropBlur,
    /// Blurred layer (`kind == 8` with `params[2] != 0`), requires a filter neighborhood buffer.
    LayerBlur,
    /// Compositor effect slot / custom shader (`kind == 12`).
    CustomShader,
    /// Non-inline isolated/cached/faded/masked layer (`kind == 8`) requiring an offscreen buffer.
    IsolatedLayer,
    /// Rotated or affine-transformed layer (`kind == 8`) requiring bilinear 2x2 compositing.
    TransformedLayer,
    /// Conic gradient (`kind == 11` with `uv[2] < 0`), unimplemented in `rune-ref`.
    ConicGradient,
    /// Glyph draw (`kind == 2`) with a missing/malformed atlas buffer or invalid gamma parameter.
    InvalidAtlas,
    /// Layer nesting exceeded `MAX_LAYER_DEPTH`.
    LayerDepthExceeded,
    /// Layer open (`kind == 8`) and close (`kind == 9`) tags were unbalanced.
    UnbalancedLayer,
    /// Primitive carried a non-finite (`NaN`/`Inf`) coordinate or parameter.
    NonFinitePrimitive,
    /// Unrecognized primitive kind.
    UnknownKind,
}

/// One unsupported primitive whose scope or bounds intersected the queried pixel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UnsupportedHit {
    pub index: usize,
    pub node: u32,
    pub source: String,
    pub kind: u32,
    pub reason: UnsupportedReason,
}

/// One nonzero-alpha flat primitive contribution at `(x, y)`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PixelContribution {
    /// Index into [`Scene::primitives`].
    pub index: usize,
    pub node: u32,
    pub source: String,
    pub kind: u32,
    /// Premultiplied linear RGBA output of `shader::fragment` at `(x + 0.5, y + 0.5)`.
    pub premul_rgba: [f32; 4],
    /// Straight alpha (`premul_rgba[3]`, strictly `> 0.0`).
    pub alpha: f32,
    /// True when `alpha >= 1.0 - 1e-6` (effectively hides prior draws under source-over).
    pub opaque: bool,
}

/// Result of a single-point scoped pixel attribution query ([`Scene::blame_pixel`]).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PixelAttribution {
    pub x: u32,
    pub y: u32,
    /// False when `(x, y)` lies outside `0..scene.width` x `0..scene.height`.
    pub in_bounds: bool,
    /// True only when `(x, y)` is in bounds AND zero unsupported primitives intersected `(x, y)`.
    pub complete: bool,
    /// Single-pixel sRGB RGBA8 result across evaluated supported flat draws (matches `Frame::rgba`
    /// when `complete` is true on a validated flat scene).
    pub resolved_rgba: [u8; 4],
    /// Last nonzero-alpha supported contributor (matches `Frame::owners` when `complete` is true
    /// on a validated flat scene). Always exact even when `max_contributors == 0`.
    pub last_contributor: Option<PixelContribution>,
    /// True when `last_contributor` has `0.0 < alpha < 1.0` (e.g. a translucent glyph edge over a
    /// background, so `last_contributor` is not the sole visual cause of the pixel).
    pub translucent_top: bool,
    /// Total nonzero-alpha supported contributors encountered at `(x, y)` before capping.
    pub total_contributors: usize,
    /// Up to `max_contributors` topmost contributors in back-to-front draw order.
    pub contributors: Vec<PixelContribution>,
    /// True when `total_contributors > contributors.len()`.
    pub contributors_truncated: bool,
    /// Number of earliest contributors evicted to honor `max_contributors`.
    pub dropped_contributors: usize,
    /// Bounded list of unsupported primitives intersecting `(x, y)`.
    pub unsupported: Vec<UnsupportedHit>,
    /// Total unsupported hits encountered (may exceed `unsupported.len()`).
    pub total_unsupported: usize,
    /// True when `total_unsupported > unsupported.len()`.
    pub unsupported_truncated: bool,
}

fn all_finite(p: &Primitive) -> bool {
    [
        p.rect,
        p.radii,
        p.fill,
        p.border,
        p.params,
        p.uv,
        p.clip,
        p.fade,
        p.fade_origin.unwrap_or(p.clip),
    ]
    .iter()
    .flatten()
    .all(|v| v.is_finite())
        && p.clip_radii.is_none_or(|r| r.iter().all(|v| v.is_finite()))
        && p.turn.is_none_or(|t| t.iter().all(|v| v.is_finite()))
}

fn point_in_rect_aa(p: &Primitive, sx: f32, sy: f32) -> bool {
    if p.clip != NO_CLIP && (sx < p.clip[0] || sy < p.clip[1] || sx >= p.clip[2] || sy >= p.clip[3])
    {
        return false;
    }
    let lo_x = p.rect[0] - 1.0;
    let lo_y = p.rect[1] - 1.0;
    let hi_x = p.rect[0] + p.rect[2].max(0.0) + 1.0;
    let hi_y = p.rect[1] + p.rect[3].max(0.0) + 1.0;
    sx >= lo_x && sx < hi_x && sy >= lo_y && sy < hi_y
}

fn layer_scope_may_hit_pixel(
    primitives: &[Primitive],
    start: usize,
    close: usize,
    parent: layer::LayerCtx,
    pt: [f32; 2],
    pad: f32,
) -> bool {
    let p = &primitives[start];
    if p.clip != NO_CLIP
        && (pt[0] < p.clip[0] - 1.0
            || pt[1] < p.clip[1] - 1.0
            || pt[0] >= p.clip[2] + 1.0
            || pt[1] >= p.clip[3] + 1.0)
    {
        return false;
    }
    if !primitives[start + 1..close].iter().all(all_finite) {
        return true;
    }
    let scope = layer::plan_scope(primitives, start, close, parent);
    if !scope.visible && pad <= 1.0 {
        return false;
    }
    let bounds = if scope.visible {
        let [lx, ly, rx, ry] = scope.target.map(|v| v as f32);
        let perspective = layer::layer_perspective(p);
        let affine = (p.params[3] == 3.0).then_some([
            p.border[0],
            p.border[1],
            p.border[2],
            p.border[3],
            p.uv[0],
            p.uv[1],
        ]);
        let turn = if affine.is_some() || perspective.is_some() {
            None
        } else {
            p.turn.filter(|t| t[0] != 0.0)
        };
        match (perspective, affine, turn) {
            (Some(h), _, _) => layer::perspective_bounds([lx - pad, ly - pad, rx + pad, ry + pad], h),
            (None, Some(m), _) => layer::affine_bounds([lx - pad, ly - pad, rx + pad, ry + pad], m),
            (None, None, Some([a, px, py])) => {
                layer::turned_bounds([lx - pad, ly - pad, rx + pad, ry + pad], a, [px, py])
            }
            (None, None, None) => [
                scope.outer[0] - pad,
                scope.outer[1] - pad,
                scope.outer[2] + pad,
                scope.outer[3] + pad,
            ],
        }
    } else {
        // Blurred layer whose child was clamped just outside the viewport: check unclipped union.
        let mut lo = [p.rect[0], p.rect[1]];
        let mut hi = [p.rect[0] + p.rect[2], p.rect[1] + p.rect[3]];
        let mut any = p.rect[2] > 0.0 && p.rect[3] > 0.0;
        for c in &primitives[start + 1..close] {
            if c.rect[2] > 0.0 && c.rect[3] > 0.0 {
                if !any {
                    lo = [c.rect[0], c.rect[1]];
                    hi = [c.rect[0] + c.rect[2], c.rect[1] + c.rect[3]];
                    any = true;
                } else {
                    lo = [lo[0].min(c.rect[0]), lo[1].min(c.rect[1])];
                    hi = [
                        hi[0].max(c.rect[0] + c.rect[2]),
                        hi[1].max(c.rect[1] + c.rect[3]),
                    ];
                }
            }
        }
        if !any {
            return false;
        }
        [lo[0] - pad, lo[1] - pad, hi[0] + pad, hi[1] + pad]
    };
    pt[0] >= bounds[0] && pt[0] < bounds[2] && pt[1] >= bounds[1] && pt[1] < bounds[3]
}

fn push_unsupported(
    list: &mut Vec<UnsupportedHit>,
    total: &mut usize,
    truncated: &mut bool,
    index: usize,
    p: &Primitive,
    kind: u32,
    reason: UnsupportedReason,
) {
    *total = total.saturating_add(1);
    if list.len() < MAX_UNSUPPORTED_HITS {
        list.push(UnsupportedHit {
            index,
            node: p.node,
            source: p.source.clone(),
            kind,
            reason,
        });
    } else {
        *truncated = true;
    }
}

/// Evaluates single-point scoped pixel attribution at `(x, y)` using [`DEFAULT_MAX_CONTRIBUTORS`].
pub fn blame_pixel(scene: &Scene, x: u32, y: u32) -> PixelAttribution {
    scene.blame_pixel_with_limit(x, y, DEFAULT_MAX_CONTRIBUTORS)
}

impl Scene {
    /// Attributes pixel `(x, y)` without allocating a full-frame `Frame` or `owners` array,
    /// retaining up to [`DEFAULT_MAX_CONTRIBUTORS`] topmost contributors.
    pub fn blame_pixel(&self, x: u32, y: u32) -> PixelAttribution {
        self.blame_pixel_with_limit(x, y, DEFAULT_MAX_CONTRIBUTORS)
    }

    /// Attributes pixel `(x, y)` without allocating a full-frame owner surface, retaining up to
    /// `max_contributors.min(MAX_CONTRIBUTORS_LIMIT)` topmost contributors.
    pub fn blame_pixel_with_limit(
        &self,
        x: u32,
        y: u32,
        max_contributors: usize,
    ) -> PixelAttribution {
        if self.width == 0 || self.height == 0 || x >= self.width || y >= self.height {
            return PixelAttribution {
                x,
                y,
                in_bounds: false,
                complete: false,
                resolved_rgba: [0, 0, 0, 0],
                last_contributor: None,
                translucent_top: false,
                total_contributors: 0,
                contributors: Vec::new(),
                contributors_truncated: false,
                dropped_contributors: 0,
                unsupported: Vec::new(),
                total_unsupported: 0,
                unsupported_truncated: false,
            };
        }

        let cap = max_contributors.min(MAX_CONTRIBUTORS_LIMIT);
        let clear = if self.clear.iter().all(|v| v.is_finite()) {
            self.clear
        } else {
            [0.0; 4]
        };
        let mut resolved_rgba = encode(clear);

        let atlas_expected = (self.atlas.width as usize).checked_mul(self.atlas.height as usize);
        let atlas_ok = self.atlas.width > 0
            && self.atlas.height > 0
            && atlas_expected == Some(self.atlas.data.len());

        let sx = x as f32 + 0.5;
        let sy = y as f32 + 0.5;

        let mut scissor_stack = [[0u32, 0u32, self.width, self.height]; MAX_LAYER_DEPTH + 1];
        let mut ctx_stack = [layer::LayerCtx::root((self.width, self.height)); MAX_LAYER_DEPTH + 1];
        let mut depth = 0usize;

        let mut ring: VecDeque<PixelContribution> = VecDeque::with_capacity(cap.min(32));
        // With `cap > 0` the ring's back is always the last contributor, so only `cap == 0` keeps
        // one here: each contribution's `source` is then cloned once at the end, not per hit.
        let mut uncapped_last: Option<PixelContribution> = None;
        let mut total_contributors = 0usize;
        let mut dropped_contributors = 0usize;
        let mut unsupported = Vec::new();
        let mut total_unsupported = 0usize;
        let mut unsupported_truncated = false;

        let end = self.primitives.len();
        let mut cursor = 0usize;
        while cursor < end {
            let p = &self.primitives[cursor];
            if !all_finite(p) {
                push_unsupported(
                    &mut unsupported,
                    &mut total_unsupported,
                    &mut unsupported_truncated,
                    cursor,
                    p,
                    u32::MAX,
                    UnsupportedReason::NonFinitePrimitive,
                );
                cursor += 1;
                continue;
            }

            let raw_kind = p.params[1];
            let kind = if (0.0..=100.0).contains(&raw_kind) && raw_kind.fract() == 0.0 {
                raw_kind as u32
            } else {
                push_unsupported(
                    &mut unsupported,
                    &mut total_unsupported,
                    &mut unsupported_truncated,
                    cursor,
                    p,
                    u32::MAX,
                    UnsupportedReason::UnknownKind,
                );
                cursor += 1;
                continue;
            };

            let scissor = scissor_stack[depth];
            let inside_scissor =
                x >= scissor[0] && x < scissor[2] && y >= scissor[1] && y < scissor[3];

            if kind == 8 {
                let close = layer::find_layer_close(&self.primitives, cursor, end);
                if close >= end {
                    push_unsupported(
                        &mut unsupported,
                        &mut total_unsupported,
                        &mut unsupported_truncated,
                        cursor,
                        p,
                        kind,
                        UnsupportedReason::UnbalancedLayer,
                    );
                    break;
                }
                if p.params[2] != 0.0 {
                    if p.fill[3] > 0.0
                        && inside_scissor
                        && layer_scope_may_hit_pixel(
                            &self.primitives,
                            cursor,
                            close,
                            ctx_stack[depth],
                            [sx, sy],
                            p.params[2].abs() * 3.0 + 1.0,
                        )
                    {
                        push_unsupported(
                            &mut unsupported,
                            &mut total_unsupported,
                            &mut unsupported_truncated,
                            cursor,
                            p,
                            kind,
                            UnsupportedReason::LayerBlur,
                        );
                    }
                    cursor = close + 1;
                    continue;
                }
                let clip_radii = if matches!(p.params[3], 3.0 | 5.0) {
                    p.clip_radii.unwrap_or([0.0; 4])
                } else {
                    p.clip_radii.unwrap_or(p.border)
                };
                let inline = p.params[3] == 0.0
                    && p.fill[3] == 1.0
                    && p.params[0] == 0.0
                    && p.params[2] == 0.0
                    && shader::pack_clip_radii(p.clip, clip_radii) == 0
                    && layer::is_scissor_clip(p.clip, p.fade)
                    && p.radii[3] == 0.0
                    && p.turn.is_none();

                if inline {
                    if depth >= MAX_LAYER_DEPTH {
                        if inside_scissor {
                            push_unsupported(
                                &mut unsupported,
                                &mut total_unsupported,
                                &mut unsupported_truncated,
                                cursor,
                                p,
                                kind,
                                UnsupportedReason::LayerDepthExceeded,
                            );
                        }
                        cursor = close + 1;
                        continue;
                    }
                    let sub_scissor = if p.clip == NO_CLIP {
                        scissor
                    } else {
                        let edge = |v: f32, max: u32| v.clamp(0.0, max as f32) as u32;
                        [
                            edge(libm::floorf(p.clip[0]), self.width).max(scissor[0]),
                            edge(libm::floorf(p.clip[1]), self.height).max(scissor[1]),
                            edge(libm::ceilf(p.clip[2]), self.width).min(scissor[2]),
                            edge(libm::ceilf(p.clip[3]), self.height).min(scissor[3]),
                        ]
                    };
                    if x < sub_scissor[0]
                        || x >= sub_scissor[2]
                        || y < sub_scissor[1]
                        || y >= sub_scissor[3]
                    {
                        cursor = close + 1;
                        continue;
                    }
                    let next_ctx = ctx_stack[depth].inline_child(p.clip);
                    depth += 1;
                    scissor_stack[depth] = sub_scissor;
                    ctx_stack[depth] = next_ctx;
                    cursor += 1;
                    continue;
                }

                // Non-inline layer: zero alpha draws nothing; narrow hits using `plan_scope`
                // bounds so off-pixel isolated/transformed layers do not taint unrelated pixels.
                if p.fill[3] > 0.0
                    && inside_scissor
                    && layer_scope_may_hit_pixel(
                        &self.primitives,
                        cursor,
                        close,
                        ctx_stack[depth],
                        [sx, sy],
                        1.0,
                    )
                {
                    let transformed = p.turn.is_some_and(|t| t[0] != 0.0) || matches!(p.params[3], 3.0 | 5.0);
                    if transformed {
                        push_unsupported(
                            &mut unsupported,
                            &mut total_unsupported,
                            &mut unsupported_truncated,
                            cursor,
                            p,
                            kind,
                            UnsupportedReason::TransformedLayer,
                        );
                    } else if shader::layer_clip_coverage(p, [sx, sy]) > 0.0 {
                        push_unsupported(
                            &mut unsupported,
                            &mut total_unsupported,
                            &mut unsupported_truncated,
                            cursor,
                            p,
                            kind,
                            UnsupportedReason::IsolatedLayer,
                        );
                    }
                }
                cursor = close + 1;
                continue;
            }

            if kind == 9 {
                if depth == 0 {
                    push_unsupported(
                        &mut unsupported,
                        &mut total_unsupported,
                        &mut unsupported_truncated,
                        cursor,
                        p,
                        kind,
                        UnsupportedReason::UnbalancedLayer,
                    );
                } else {
                    depth -= 1;
                }
                cursor += 1;
                continue;
            }

            if !inside_scissor {
                cursor += 1;
                continue;
            }

            match kind {
                7 => {
                    if point_in_rect_aa(p, sx, sy) {
                        push_unsupported(
                            &mut unsupported,
                            &mut total_unsupported,
                            &mut unsupported_truncated,
                            cursor,
                            p,
                            kind,
                            UnsupportedReason::Image,
                        );
                    }
                    cursor += 1;
                    continue;
                }
                13 => {
                    if point_in_rect_aa(p, sx, sy) {
                        push_unsupported(
                            &mut unsupported,
                            &mut total_unsupported,
                            &mut unsupported_truncated,
                            cursor,
                            p,
                            kind,
                            UnsupportedReason::BackdropBlur,
                        );
                    }
                    cursor += 1;
                    continue;
                }
                12 => {
                    let unbounded = p.rect[2] == 0.0 && p.rect[3] == 0.0;
                    if unbounded || point_in_rect_aa(p, sx, sy) {
                        push_unsupported(
                            &mut unsupported,
                            &mut total_unsupported,
                            &mut unsupported_truncated,
                            cursor,
                            p,
                            kind,
                            UnsupportedReason::CustomShader,
                        );
                    }
                    cursor += 1;
                    continue;
                }
                11 if p.uv[2] < 0.0 => {
                    if point_in_rect_aa(p, sx, sy) {
                        push_unsupported(
                            &mut unsupported,
                            &mut total_unsupported,
                            &mut unsupported_truncated,
                            cursor,
                            p,
                            kind,
                            UnsupportedReason::ConicGradient,
                        );
                    }
                    cursor += 1;
                    continue;
                }
                2 if !atlas_ok || p.params[3] <= 0.0 => {
                    if point_in_rect_aa(p, sx, sy) {
                        push_unsupported(
                            &mut unsupported,
                            &mut total_unsupported,
                            &mut unsupported_truncated,
                            cursor,
                            p,
                            kind,
                            UnsupportedReason::InvalidAtlas,
                        );
                    }
                    cursor += 1;
                    continue;
                }
                0..=6 | 10 | 11 => {}
                _ => {
                    push_unsupported(
                        &mut unsupported,
                        &mut total_unsupported,
                        &mut unsupported_truncated,
                        cursor,
                        p,
                        kind,
                        UnsupportedReason::UnknownKind,
                    );
                    cursor += 1;
                    continue;
                }
            }

            let col = shader::fragment(p, &self.atlas, [sx, sy]);
            if col[3] > 0.0 {
                let dst = decode(resolved_rgba);
                let blended = std::array::from_fn(|c| col[c] + dst[c] * (1.0 - col[3]));
                resolved_rgba = encode(blended);

                total_contributors = total_contributors.saturating_add(1);
                let alpha = col[3];
                let contrib = PixelContribution {
                    index: cursor,
                    node: p.node,
                    source: p.source.clone(),
                    kind,
                    premul_rgba: col,
                    alpha,
                    opaque: alpha >= 1.0 - 1e-6,
                };
                if cap > 0 {
                    if ring.len() == cap {
                        ring.pop_front();
                        dropped_contributors = dropped_contributors.saturating_add(1);
                    }
                    ring.push_back(contrib);
                } else {
                    dropped_contributors = dropped_contributors.saturating_add(1);
                    uncapped_last = Some(contrib);
                }
            }
            cursor += 1;
        }

        if depth != 0
            && let Some(last_p) = self.primitives.last()
        {
            push_unsupported(
                &mut unsupported,
                &mut total_unsupported,
                &mut unsupported_truncated,
                self.primitives.len().saturating_sub(1),
                last_p,
                last_p.params[1] as u32,
                UnsupportedReason::UnbalancedLayer,
            );
        }

        let last_contributor = if cap > 0 { ring.back().cloned() } else { uncapped_last };
        let translucent_top = last_contributor
            .as_ref()
            .is_some_and(|c| c.alpha > 0.0 && !c.opaque);
        // `Vec::from` reuses the ring's buffer in place; collecting would allocate and copy.
        let contributors: Vec<PixelContribution> = Vec::from(ring);
        let contributors_truncated = total_contributors > contributors.len();

        PixelAttribution {
            x,
            y,
            in_bounds: true,
            complete: total_unsupported == 0,
            resolved_rgba,
            last_contributor,
            translucent_top,
            total_contributors,
            contributors,
            contributors_truncated,
            dropped_contributors,
            unsupported,
            total_unsupported,
            unsupported_truncated,
        }
    }
}
