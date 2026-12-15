//! SVG `<pattern>` tile rasterization and tiling sampler with strict tile size & pixel budget checks.

use zeno::Transform;

use crate::blit::pixmap::{Pixmap, scale_premul};
use crate::compile::PatternPlan;
use crate::compile::shapes::{concat_tf, invert_tf, map_pt, tf_scale};
use crate::limits::{CompileBudget, SvgError};

/// Pre-rendered pattern tile ready for per-pixel tiled sampling.
pub(crate) struct PatternSampler {
    tile: Pixmap,
    inv_tf: Transform,
    tile_x: f32,
    tile_y: f32,
    tile_w: f32,
    tile_h: f32,
    scale_x: f32,
    scale_y: f32,
    opacity_u8: u8,
}

impl PatternSampler {
    /// Renders `pat` into a bounded tile pixmap and prepares its inverse sampling transform.
    pub(crate) fn build(
        pat: &PatternPlan,
        device_ctm: Transform,
        opacity: f32,
        current_color: [u8; 4],
        stroke_scale: f32,
        budget: &mut CompileBudget,
    ) -> Result<Option<Self>, SvgError> {
        let opacity_u8 = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        if opacity_u8 == 0 {
            return Ok(None);
        }
        let [tx, ty, tw_u, th_u] = pat.tile_rect;
        if !tw_u.is_finite() || !th_u.is_finite() || tw_u <= 0.0 || th_u <= 0.0 {
            return Ok(None);
        }
        let pat_dev_tf = concat_tf(device_ctm, pat.pattern_tf);
        let (sx, sy) = tf_scale(pat_dev_tf);
        let pw_f = (f64::from(tw_u) * f64::from(sx)).round();
        let ph_f = (f64::from(th_u) * f64::from(sy)).round();
        if !pw_f.is_finite()
            || !ph_f.is_finite()
            || pw_f > f64::from(budget.max_side)
            || ph_f > f64::from(budget.max_side)
        {
            return Err(SvgError::new("SVG pattern tile is too large"));
        }
        if pw_f < 1.0 || ph_f < 1.0 {
            return Ok(None);
        }
        let pw = pw_f as u32;
        let ph = ph_f as u32;
        budget.charge_pixmap(pw, ph)?;

        let Some(inv_tf) = invert_tf(pat_dev_tf) else {
            return Ok(None);
        };
        let tile_scale_x = pw as f32 / tw_u;
        let tile_scale_y = ph as f32 / th_u;
        let tile_root_tf = Transform::new(tile_scale_x, 0.0, 0.0, tile_scale_y, 0.0, 0.0);

        let tile = super::render_commands_into_pixmap(
            &pat.cmds,
            pw,
            ph,
            tile_root_tf,
            [tw_u, th_u],
            current_color,
            stroke_scale,
            budget,
        )?;
        Ok(Some(Self {
            tile,
            inv_tf,
            tile_x: tx,
            tile_y: ty,
            tile_w: tw_u,
            tile_h: th_u,
            scale_x: tile_scale_x,
            scale_y: tile_scale_y,
            opacity_u8,
        }))
    }

    /// Evaluates premultiplied RGBA8 at device pixel `(px, py)`.
    #[inline]
    pub(crate) fn sample(&self, px: u32, py: u32) -> [u8; 4] {
        let (ux, uy) = map_pt(self.inv_tf, px as f32 + 0.5, py as f32 + 0.5);
        let rx = (ux - self.tile_x).rem_euclid(self.tile_w) * self.scale_x;
        let ry = (uy - self.tile_y).rem_euclid(self.tile_h) * self.scale_y;
        let p = self.tile.sample_bilinear(rx, ry);
        scale_premul(p, self.opacity_u8)
    }
}