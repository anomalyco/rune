//! Pure, `Send + Sync` spatial-node motion paths carrying position, opacity, and scale.
//!
//! Each [`SpatialMotionPath`] captures the analytic tracks driving one committed spatial node so
//! an off-thread presenter can evaluate it at future timestamps while the app thread is busy.

use rune_motion::TrackSnapshot;

/// Tolerance for treating a sampled scale factor as identity (`1.0`).
pub const IDENTITY_SCALE_EPS: f32 = 1e-5;

/// Sampled pose of one spatial node at a single store-clock timestamp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialPoseSample {
    /// Local translation offset in points (`[dx, dy]`).
    pub position: [f32; 2],
    /// Local opacity clamped to `0.0..=1.0`.
    pub opacity: f32,
    /// Local uniform scale factor (`1.0` = identity).
    pub scale: f32,
}

impl SpatialPoseSample {
    /// Returns `true` when `scale` differs from `1.0` beyond [`IDENTITY_SCALE_EPS`].
    #[inline]
    pub fn has_non_identity_scale(self) -> bool {
        !self.scale.is_finite() || (self.scale - 1.0).abs() > IDENTITY_SCALE_EPS
    }
}

/// Analytic motion path for one spatial node, carrying position, opacity, and scale together.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialMotionPath {
    /// Resting/committed translation offset in points when `position` is `None`.
    pub base_position: [f32; 2],
    /// Resting/committed local opacity when `opacity` is `None`.
    pub base_opacity: f32,
    /// Resting/committed uniform scale when `scale` is `None`.
    pub base_scale: f32,
    /// Optional active `prop::OFFSET` track snapshot (points).
    pub position: Option<TrackSnapshot<2>>,
    /// Optional active `prop::OPACITY` track snapshot.
    pub opacity: Option<TrackSnapshot<1>>,
    /// Optional active `prop::SCALE` track snapshot.
    pub scale: Option<TrackSnapshot<1>>,
}

impl SpatialMotionPath {
    /// Returns `true` when at least one of position, opacity, or scale has an active track.
    #[inline]
    pub const fn is_moving(&self) -> bool {
        self.position.is_some() || self.opacity.is_some() || self.scale.is_some()
    }

    /// Evaluates `(pose, all_settled)` at `store_now`.
    ///
    /// Returns `None` if any active track hits a delayed pending segment or produces a non-finite
    /// value.
    pub fn sample_at(&self, store_now: f64) -> Option<(SpatialPoseSample, bool)> {
        let mut settled = true;
        let position = match &self.position {
            Some(track) => {
                let (v, done) = track.sample_at(store_now)?;
                settled &= done;
                v
            }
            None => self.base_position,
        };
        let opacity = match &self.opacity {
            Some(track) => {
                let ([v], done) = track.sample_at(store_now)?;
                settled &= done;
                v.clamp(0.0, 1.0)
            }
            None => self.base_opacity.clamp(0.0, 1.0),
        };
        let scale = match &self.scale {
            Some(track) => {
                let ([v], done) = track.sample_at(store_now)?;
                settled &= done;
                v
            }
            None => self.base_scale,
        };
        if !(position[0].is_finite()
            && position[1].is_finite()
            && opacity.is_finite()
            && scale.is_finite())
        {
            return None;
        }
        Some((SpatialPoseSample { position, opacity, scale }, settled))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune_motion::{AnimationStore, NodeId, Spring, Vec2, prop};

    #[test]
    fn samples_position_opacity_and_scale_together() {
        let mut store = AnimationStore::new();
        let id = NodeId(9);
        store.set(id, prop::OFFSET, Vec2::new(0.0, 0.0));
        store.set(id, prop::OPACITY, 0.25);
        store.set(id, prop::SCALE, 0.8);
        store.animate(id, prop::OFFSET, Vec2::new(100.0, 50.0), Spring::new(0.4, 0.0));
        store.animate(id, prop::OPACITY, 1.0, Spring::new(0.4, 0.0));
        store.animate(id, prop::SCALE, 1.0, Spring::new(0.4, 0.0));
        store.tick_at(0.02);

        let path = SpatialMotionPath {
            base_position: [0.0, 0.0],
            base_opacity: 0.25,
            base_scale: 0.8,
            position: store.snapshot_moving_vec2(id, prop::OFFSET),
            opacity: store.snapshot_moving_f32(id, prop::OPACITY),
            scale: store.snapshot_moving_f32(id, prop::SCALE),
        };
        assert!(path.is_moving());
        let (mid, settled) = path.sample_at(0.15).expect("mid sample");
        assert!(!settled);
        assert!(mid.position[0] > 0.0 && mid.position[0] < 100.0);
        assert!(mid.position[1] > 0.0 && mid.position[1] < 50.0);
        assert!(mid.opacity > 0.25 && mid.opacity < 1.0);
        assert!(mid.scale > 0.8 && mid.scale < 1.0);
        assert!(mid.has_non_identity_scale());

        let (end, settled) = path.sample_at(5.0).expect("settled sample");
        assert!(settled);
        assert_eq!(end.position, [100.0, 50.0]);
        assert_eq!(end.opacity, 1.0);
        assert_eq!(end.scale, 1.0);
        assert!(!end.has_non_identity_scale());
    }
}
