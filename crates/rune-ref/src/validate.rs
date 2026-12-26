//! [`Scene::validate`]: rejects malformed replay files before CPU allocation or GPU upload.

use crate::{
    LayerBudget, MAX_LAYER_DEPTH, MAX_LAYER_TARGET_DIM, NO_CLIP, Primitive, Scene,
    checked_layer_target, layer, pixel_box,
};

/// `"{what} {node} ({source})"`, a primitive [`Scene::validate`] rejects. Out of line: a valid
/// scene never formats one.
#[cold]
#[inline(never)]
fn reject(what: &str, p: &Primitive) -> String {
    format!("{what} {} ({})", p.node, p.source)
}

#[expect(clippy::too_many_arguments)]
fn validate_layers(
    primitives: &[Primitive],
    range: std::ops::Range<usize>,
    ctx: layer::LayerCtx,
    depth: usize,
    additive: bool,
    origin: [i32; 2],
    size: (u32, u32),
    scissor: [u32; 4],
    budget: &mut LayerBudget,
) -> Result<(), String> {
    let (mut cursor, end) = (range.start, range.end);
    let max_dim = f64::from(MAX_LAYER_TARGET_DIM);
    while cursor < end {
        let p = &primitives[cursor];
        if p.params[1] == 8.0 {
            let close = layer::find_layer_close(primitives, cursor, end);
            if layer::is_inline_layer(p, additive) {
                let sub_scissor = if p.clip == NO_CLIP {
                    scissor
                } else {
                    pixel_box(p.clip, origin, size, scissor)
                };
                if sub_scissor[2] > sub_scissor[0] && sub_scissor[3] > sub_scissor[1] {
                    validate_layers(
                        primitives,
                        cursor + 1..close,
                        ctx.inline_child(p.clip),
                        depth + 1,
                        false,
                        origin,
                        size,
                        sub_scissor,
                        budget,
                    )?;
                }
            } else if p.fill[3] > 0.0 {
                let Some(scope) = layer::plan_scope(primitives, cursor, close, ctx, depth) else {
                    return Err(reject("unsupported layer", p));
                };
                if scope.visible {
                    let [x0, y0, x1, y1] = scope.target_edges;
                    let w = f64::from(x1) - f64::from(x0);
                    let h = f64::from(y1) - f64::from(y0);
                    if !w.is_finite() || !h.is_finite() || w > max_dim || h > max_dim {
                        return Err(reject("layer target exceeds maximum size", p));
                    }
                    if let Some(([lx, ly, _, _], lw, lh)) = checked_layer_target(&scope) {
                        let Some(reserved) = budget.try_reserve(lw, lh) else {
                            return Err(reject("layer target exceeds offscreen pixel budget", p));
                        };
                        validate_layers(
                            primitives,
                            cursor + 1..close,
                            scope.child_ctx,
                            depth + 1,
                            p.params[0] == 1.0,
                            [lx, ly],
                            (lw, lh),
                            [0, 0, lw, lh],
                            budget,
                        )?;
                        budget.release(reserved);
                    }
                }
            }
            cursor = close + 1;
            continue;
        }
        cursor += 1;
    }
    Ok(())
}

impl Scene {
    /// Reject malformed replay files before CPU allocation or GPU upload.
    pub fn validate(&self) -> Result<(), String> {
        if self.width == 0 || self.height == 0 || self.width > 4096 || self.height > 4096 {
            return Err("viewport must be 1..=4096".into());
        }
        if self.primitives.len() > 65536
            || self.atlas.width == 0
            || self.atlas.height == 0
            || self.atlas.width > 2048
            || self.atlas.height > 2048
            || self.atlas.data.len() != self.atlas.width as usize * self.atlas.height as usize
        {
            return Err("invalid atlas or primitive count".into());
        }
        let color = |c: &[f32; 4]| {
            c.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                && c[..3].iter().all(|v| *v <= c[3])
        };
        if !color(&self.clear) {
            return Err("clear must be premultiplied linear RGBA".into());
        }
        let mut layer_depth = 0usize;
        let mut has_layers = false;
        for p in &self.primitives {
            if p.params[1] == 8.0 {
                has_layers = true;
                // Each open scope holds a full-frame buffer, and the compositor has no layer blur.
                if layer_depth == MAX_LAYER_DEPTH || p.params[2] != 0.0 {
                    return Err(reject("unsupported layer", p));
                }
                if !matches!(p.params[0], 0.0 | 1.0) || !matches!(p.params[3], 0.0 | 1.0 | 3.0 | 5.0)
                    || (p.params[3] == 1.0 && p.radii.iter().chain(p.uv.iter())
                        .any(|v| !v.is_finite() || !(0.0..=65535.0).contains(v) || v.fract() != 0.0))
                {
                    return Err(reject("invalid layer", p));
                }
                layer_depth += 1;
            } else if p.params[1] == 9.0 {
                if layer_depth == 0 {
                    return Err(reject("unbalanced layer end", p));
                }
                layer_depth -= 1;
            }
            if [
                p.rect, p.radii, p.fill, p.border, p.params, p.uv, p.clip, p.fade, p.fade_origin.unwrap_or(p.clip),
            ]
            .iter()
            .flatten()
            .any(|v| !v.is_finite() || v.abs() > 1e6)
                // Triangles (kind 6), layers (kind 8, expanded by children), layer ends (kind 9)
                // and effect slots (kind 12) may have an empty rect.
                || (!matches!(p.params[1] as u32, 6 | 8 | 9 | 12) && (p.rect[2] <= 0.0 || p.rect[3] <= 0.0))
                || p.rect[2] < 0.0
                || p.rect[3] < 0.0
                // A negative fade width is a linear ramp.
                // Negative corner radii select Apple continuous corners (`sd_continuous`).
                // A layer's `radii` are its hole, whose centre may lie anywhere.
                || (p.params[1] == 8.0 && p.params[3] != 1.0 && (p.radii[2] < 0.0 || p.radii[3] < p.radii[2]))
                // Kinds 7 (image) and 13 (backdrop blur) are not implemented in the scalar oracle
                // and stay rejected.
                || !(0..=6).chain([8, 9, 10, 11, 12]).any(|k| p.params[1] == k as f32)
                // A glyph's params[0] is a signed turn; an inset shadow's params[0] is a signed spread.
                || (p.params[0] < 0.0 && !matches!(p.params[1] as u32, 2 | 3))
                || p.params[2] < 0.0
                || (if p.params[1] == 8.0 && p.params[3] == 5.0 {
                    !(0.0..=1.0).contains(&p.fill[3])
                } else {
                    !color(&p.fill)
                })
                || (if p.params[1] == 8.0 && !matches!(p.params[3], 3.0 | 5.0) {
                    p.border.iter().any(|&v| v < 0.0) && p.border.iter().any(|&v| v > 0.0)
                } else if p.params[1] == 8.0 && matches!(p.params[3], 3.0 | 5.0) {
                    false
                } else if p.params[1] == 12.0 {
                    // Effect slots carry their 32-bit mark as two 16-bit floats in `border[0..2]`.
                    false
                } else {
                    !color(&p.border)
                })
                || p.clip_radii.is_some_and(|r| {
                    r.iter().any(|v| !v.is_finite() || v.abs() > 1e6)
                        || (r.iter().any(|&v| v < 0.0) && r.iter().any(|&v| v > 0.0))
                })
                || p.turn.is_some_and(|t| {
                    p.params[1] != 8.0
                        || p.params[3] != 0.0
                        || t[0] == 0.0
                        || t.iter().any(|v| !v.is_finite() || v.abs() > 1e6)
                })
                || (p.params[1] == 1.0 && p.uv[2] > 0.0 && p.uv[3] <= 0.0)
                || (p.params[1] == 4.0 && !color(&p.uv))
                || (p.params[1] == 10.0 && (p.uv[0] <= 0.0 || p.uv[1] <= 0.0))
                // Kind 11 is radial (`uv[2] > 0`, `uv[3] > 0`) or angled linear (`uv[2] == 0`,
                // `uv[3]` = signed `El::slant` tangent); conic (`uv[2] < 0`) is unimplemented.
                || (p.params[1] == 11.0 && (p.uv[2] < 0.0 || (p.uv[2] > 0.0 && p.uv[3] <= 0.0)))
                || (p.params[1] == 2.0 && (p.params[3] <= 0.0 || p.uv.iter().any(|v| *v < 0.0)))
            {
                return Err(reject("invalid primitive", p));
            }
        }
        if layer_depth != 0 {
            return Err("unclosed layer scope".into());
        }
        if has_layers {
            let mut budget = LayerBudget::new();
            validate_layers(
                &self.primitives,
                0..self.primitives.len(),
                layer::LayerCtx::root((self.width, self.height)),
                0,
                false,
                [0, 0],
                (self.width, self.height),
                [0, 0, self.width, self.height],
                &mut budget,
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "validate_tests.rs"]
mod tests;
