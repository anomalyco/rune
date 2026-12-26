//! The scalar front-to-back scan behind [`Scene::blame_pixel_with_limit`].

use std::collections::VecDeque;

use crate::{MAX_LAYER_DEPTH, NO_CLIP, Scene, decode, encode, layer, shader};

use super::support::{all_finite, layer_scope_may_hit_pixel, point_in_rect_aa, push_unsupported};
use super::{
    DEFAULT_MAX_CONTRIBUTORS, MAX_CONTRIBUTORS_LIMIT, PixelAttribution, PixelContribution,
    UnsupportedReason,
};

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
                let raw_kind = p.params[1];
                let kind = if raw_kind == 8.0 {
                    8
                } else if raw_kind == 9.0 {
                    9
                } else {
                    u32::MAX
                };
                push_unsupported(
                    &mut unsupported,
                    &mut total_unsupported,
                    &mut unsupported_truncated,
                    cursor,
                    p,
                    kind,
                    UnsupportedReason::NonFinitePrimitive,
                );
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
                    cursor = close + 1;
                } else {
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
                    }
                    cursor += 1;
                }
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
                            depth,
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
                if layer::is_inline_layer(p, false) {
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
                            edge(rune_libm::floorf(p.clip[0]), self.width).max(scissor[0]),
                            edge(rune_libm::floorf(p.clip[1]), self.height).max(scissor[1]),
                            edge(rune_libm::ceilf(p.clip[2]), self.width).min(scissor[2]),
                            edge(rune_libm::ceilf(p.clip[3]), self.height).min(scissor[3]),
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
                        depth,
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

            if p.rect[2] < 0.0 || p.rect[3] < 0.0 || p.params[2] < 0.0 {
                cursor += 1;
                continue;
            }

            let col = shader::fragment(p, &self.atlas, [sx, sy]);
            if !col.iter().all(|v| v.is_finite()) {
                push_unsupported(
                    &mut unsupported,
                    &mut total_unsupported,
                    &mut unsupported_truncated,
                    cursor,
                    p,
                    kind,
                    UnsupportedReason::NonFinitePrimitive,
                );
                cursor += 1;
                continue;
            }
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
            let raw_kind = last_p.params[1];
            let last_kind = if (0.0..=100.0).contains(&raw_kind) && raw_kind.fract() == 0.0 {
                raw_kind as u32
            } else {
                u32::MAX
            };
            push_unsupported(
                &mut unsupported,
                &mut total_unsupported,
                &mut unsupported_truncated,
                self.primitives.len().saturating_sub(1),
                last_p,
                last_kind,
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
