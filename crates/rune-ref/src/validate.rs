//! [`Scene::validate`]: rejects malformed replay files before CPU allocation or GPU upload.

use crate::{MAX_LAYER_DEPTH, Primitive, Scene};

/// `"{what} {node} ({source})"`, a primitive [`Scene::validate`] rejects. Out of line: a valid
/// scene never formats one.
#[cold]
#[inline(never)]
fn reject(what: &str, p: &Primitive) -> String {
    format!("{what} {} ({})", p.node, p.source)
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
        for p in &self.primitives {
            if p.params[1] == 8.0 {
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
        Ok(())
    }
}
