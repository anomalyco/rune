//! Non-recursive SVG `<pattern>` tile preparation and tiled sampling with strict size & live-byte caps.

use crate::geom::Transform;

use crate::blit::pixmap::{Pixmap, scale_premul};
use crate::compile::PatternPlan;
use crate::compile::shapes::{concat_tf, invert_tf, map_pt, tf_scale};
use crate::limits::{CompileBudget, SvgError};

/// Validated pattern tile dimensions & transforms ready to render on `blit`'s explicit heap stack.
pub(crate) struct PreparedPattern {
    pub(crate) pw: u32,
    pub(crate) ph: u32,
    pub(crate) charged_bytes: u64,
    pub(crate) tile_root_tf: Transform,
    pub(crate) inv_tf: Transform,
    pub(crate) tile_x: f32,
    pub(crate) tile_y: f32,
    pub(crate) tile_w: f32,
    pub(crate) tile_h: f32,
    pub(crate) scale_x: f32,
    pub(crate) scale_y: f32,
    pub(crate) opacity_u8: u8,
}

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

impl PreparedPattern {
    /// Validates tile size against `budget` and charges its live pixmap bytes before sub-rendering.
    pub(crate) fn prepare(
        pat: &PatternPlan,
        device_ctm: Transform,
        opacity: f32,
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
        let Some(inv_tf) = invert_tf(pat_dev_tf) else {
            return Ok(None);
        };
        let scale_x = pw as f32 / tw_u;
        let scale_y = ph as f32 / th_u;
        if !scale_x.is_finite() || !scale_y.is_finite() || scale_x <= 0.0 || scale_y <= 0.0 {
            return Ok(None);
        }
        let charged_bytes = budget.charge_pixmap(pw, ph)?;
        let tile_root_tf = Transform::new(scale_x, 0.0, 0.0, scale_y, 0.0, 0.0);

        Ok(Some(Self {
            pw,
            ph,
            charged_bytes,
            tile_root_tf,
            inv_tf,
            tile_x: tx,
            tile_y: ty,
            tile_w: tw_u,
            tile_h: th_u,
            scale_x,
            scale_y,
            opacity_u8,
        }))
    }
}

impl PatternSampler {
    pub(crate) fn from_tile(prep: PreparedPattern, tile: Pixmap) -> Self {
        Self {
            tile,
            inv_tf: prep.inv_tf,
            tile_x: prep.tile_x,
            tile_y: prep.tile_y,
            tile_w: prep.tile_w,
            tile_h: prep.tile_h,
            scale_x: prep.scale_x,
            scale_y: prep.scale_y,
            opacity_u8: prep.opacity_u8,
        }
    }

    #[inline]
    pub(crate) fn sample(&self, px: u32, py: u32) -> [u8; 4] {
        let (ux, uy) = map_pt(self.inv_tf, px as f32 + 0.5, py as f32 + 0.5);
        if !ux.is_finite() || !uy.is_finite() {
            return [0, 0, 0, 0];
        }
        let rx = ((f64::from(ux) - f64::from(self.tile_x)).rem_euclid(f64::from(self.tile_w))
            * f64::from(self.scale_x)) as f32;
        let ry = ((f64::from(uy) - f64::from(self.tile_y)).rem_euclid(f64::from(self.tile_h))
            * f64::from(self.scale_y)) as f32;
        if !rx.is_finite() || !ry.is_finite() {
            return [0, 0, 0, 0];
        }
        let p = self.tile.sample_bilinear(rx, ry);
        scale_premul(p, self.opacity_u8)
    }
}