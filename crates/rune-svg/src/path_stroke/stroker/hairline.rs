//! Skia-style 1-device-pixel hairline stroking helpers for [`Stroke`] and [`PathStroker`].

use super::{MAX_RES_SCALE, MIN_RES_SCALE, PathBuf, PathStroker, Stroke};

impl Stroke {
    /// Creates a Skia-style hairline stroke (`width == 0.0`, butt caps, miter joins).
    ///
    /// Pass to [`PathStroker::stroke_or_hairline_into`] to expand as 1 device pixel wide at the
    /// target resolution scale. ([`PathStroker::stroke_into`] continues to treat `width == 0.0`
    /// as invisible to match SVG `stroke-width="0"`.)
    #[inline]
    pub fn hairline() -> Self {
        Self::new(0.0)
    }

    /// Returns `true` when `self.width == 0.0`.
    #[inline]
    pub fn is_hairline(&self) -> bool {
        self.width == 0.0
    }
}

impl PathStroker {
    /// Like [`Self::stroke_into`], except `stroke.width == 0.0` expands as a Skia-style
    /// 1-device-pixel hairline (`1.0 / res_scale` in path space) instead of returning `false`.
    pub fn stroke_or_hairline_into(
        &mut self,
        path: &PathBuf,
        stroke: &Stroke,
        res_scale: f32,
        out: &mut PathBuf,
    ) -> bool {
        if stroke.width == 0.0 {
            if !res_scale.is_finite() || res_scale <= 0.0 {
                out.clear();
                return false;
            }
            let clamped = res_scale.clamp(MIN_RES_SCALE, MAX_RES_SCALE);
            let mut hair = *stroke;
            hair.width = 1.0 / clamped;
            return self.stroke_into(path, &hair, clamped, out);
        }
        self.stroke_into(path, stroke, res_scale, out)
    }
}
