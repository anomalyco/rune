//! Continuous sub-pixel rigid-translation glide (`RigidGlide`): scroll offsets, `GrowTrack`
//! row climbs, `ContentSlides`, `ride_bottom`, and `fold_lifts` release smoothly from their
//! resting integer correction over the first device pixel, glide at exact continuous `f32`
//! while moving (shared uniformly across boxes, borders, icons, shapes, and text so siblings
//! never desync by 1 px), and smoothstep-ease back onto `round(rigid)` over [`RIGID_SETTLE`]
//! once motion settles.

use rune_motion::NodeId;

use super::{Glides, round};

/// Seconds a settled rigid translation takes to ease onto the integer device pixel grid.
pub(in crate::runtime) const RIGID_SETTLE: f64 = 0.08;

/// Cumulative travel (device px) over which a resting rigid correction smoothly releases.
const RIGID_RELEASE_PX: f32 = 1.0;

/// Sub-pixel threshold (device px) below which motion/residual is treated as settled.
pub(in crate::runtime) const RIGID_EPS: f32 = 1.0 / 256.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum RigidPhase {
    Rest,
    Moving {
        /// Correction active when motion began, fading linearly to 0 over `RIGID_RELEASE_PX`.
        from_corr: f32,
        /// Cumulative travel (device px) since leaving `Rest` (clamped at `RIGID_RELEASE_PX`).
        travel: f32,
    },
    Settling {
        /// Correction drawn when motion stopped.
        from_corr: f32,
        /// Animation time `t` when settling began.
        since: f64,
    },
}

/// Per-rigid-owner (scroll viewport or growth stack) continuous sub-pixel correction state.
#[derive(Clone, Copy)]
pub(super) struct RigidTrack {
    last_raw: [f32; 2],
    corr: [f32; 2],
    phase: [RigidPhase; 2],
    pub(super) seen: u32,
}

/// Effective rigid translation (device px) on each axis: `rigid + rigid_corr` while a rigid
/// glide is active on that axis, or `round(rigid)` at rest.
#[inline]
pub(in crate::runtime) fn rigid_shift_px(
    rigid: [f32; 2],
    rigid_corr: [f32; 2],
    rigid_gliding: [bool; 2],
) -> [f32; 2] {
    core::array::from_fn(|a| if rigid_gliding[a] { rigid[a] + rigid_corr[a] } else { round(rigid[a]) })
}

impl Glides {
    /// Updates the rigid-translation glide state for owner `id` (a scroll viewport or growth
    /// stack) at quantized rigid device-pixel position `raw`.
    ///
    /// - `moving_hint[a]`: `true` while an active scroll track (`Wheel`, `Glide`, `Momentum`,
    ///   rubber-band, or pinned growth) or `GrowTrack` stack drives axis `a`.
    /// - `reflow_only[a]`: `true` when `raw[a]` changed solely from a stationary layout reflow
    ///   compensated by `SnapPhase` (must stay `Rest` with zero drift).
    /// - `wake_direct`: `true` when an untracked direct delta (e.g. non-phased wheel) should
    ///   schedule a follow-up frame if it landed off the integer grid; `false` while trackpad
    ///   fingers are actively holding a gesture.
    ///
    /// Returns `(rigid_corr, rigid_gliding)` to inherit down the subtree. When `rigid_gliding[a]`
    /// is `false`, descendants snap to `round(rigid[a])`; when `true`, they use
    /// `rigid[a] + rigid_corr[a]`.
    pub(in crate::runtime) fn rigid_glide(
        &mut self,
        id: NodeId,
        raw: [f32; 2],
        moving_hint: [bool; 2],
        reflow_only: [bool; 2],
        wake_direct: bool,
    ) -> ([f32; 2], [bool; 2]) {
        let (t, frame) = (self.t, self.frame);
        let rest_corr = [round(raw[0]) - raw[0], round(raw[1]) - raw[1]];
        if self.settled || self.reduced_motion {
            if let Some(tr) = self.rigid_tracks.get_mut(&id) {
                tr.last_raw = raw;
                tr.corr = rest_corr;
                tr.phase = [RigidPhase::Rest; 2];
                tr.seen = frame;
            }
            return ([0.0; 2], [false; 2]);
        }
        let Some(tr) = self.rigid_tracks.get_mut(&id) else {
            let mut phase = [RigidPhase::Rest; 2];
            let mut corr = rest_corr;
            let mut out_corr = [0.0; 2];
            let mut gliding = [false; 2];
            for a in 0..2 {
                if moving_hint[a] {
                    // Start on the pre-motion snapped grid (`prev_snapped - rigid_start`) and
                    // smoothly release `corr -> 0` over the first `RIGID_RELEASE_PX` of travel.
                    let from_corr = if rest_corr[a].abs() < RIGID_EPS { 0.0 } else { rest_corr[a] };
                    phase[a] = RigidPhase::Moving { from_corr, travel: 0.0 };
                    corr[a] = from_corr;
                    out_corr[a] = from_corr;
                    gliding[a] = true;
                }
            }
            self.rigid_tracks.insert(id, RigidTrack { last_raw: raw, corr, phase, seen: frame });
            return (out_corr, gliding);
        };
        tr.seen = frame;
        let mut out_corr = [0.0; 2];
        let mut gliding = [false; 2];
        for a in 0..2 {
            let delta = (raw[a] - tr.last_raw[a]).abs();
            tr.last_raw[a] = raw[a];
            let rc = rest_corr[a];
            if reflow_only[a] && tr.phase[a] == RigidPhase::Rest {
                tr.corr[a] = rc;
                continue;
            }
            if moving_hint[a] || (delta > RIGID_EPS && !reflow_only[a]) {
                let (from_corr, travel) = match tr.phase[a] {
                    RigidPhase::Rest | RigidPhase::Settling { .. } => {
                        (tr.corr[a], delta.min(RIGID_RELEASE_PX))
                    }
                    RigidPhase::Moving { from_corr, travel } => {
                        (from_corr, (travel + delta).min(RIGID_RELEASE_PX))
                    }
                };
                let u = (travel / RIGID_RELEASE_PX).clamp(0.0, 1.0);
                let c = from_corr * (1.0 - u);
                let c = if c.abs() < RIGID_EPS { 0.0 } else { c };
                tr.phase[a] = RigidPhase::Moving { from_corr, travel };
                tr.corr[a] = c;
                out_corr[a] = c;
                gliding[a] = true;
                if !moving_hint[a] && wake_direct && (rc - c).abs() >= RIGID_EPS {
                    self.easing = true;
                }
            } else {
                match tr.phase[a] {
                    RigidPhase::Rest => {
                        tr.corr[a] = rc;
                    }
                    RigidPhase::Moving { .. } => {
                        let from_corr = tr.corr[a];
                        if (rc - from_corr).abs() < RIGID_EPS {
                            tr.phase[a] = RigidPhase::Rest;
                            tr.corr[a] = rc;
                        } else {
                            tr.phase[a] = RigidPhase::Settling { from_corr, since: t };
                            tr.corr[a] = from_corr;
                            out_corr[a] = from_corr;
                            gliding[a] = true;
                            self.easing = true;
                        }
                    }
                    RigidPhase::Settling { from_corr, since } => {
                        let x = ((t - since) / RIGID_SETTLE).clamp(0.0, 1.0) as f32;
                        let smooth = x * x * (3.0 - 2.0 * x);
                        let c = from_corr + (rc - from_corr) * smooth;
                        if x >= 1.0 || (rc - c).abs() < RIGID_EPS {
                            tr.phase[a] = RigidPhase::Rest;
                            tr.corr[a] = rc;
                        } else {
                            tr.corr[a] = c;
                            out_corr[a] = c;
                            gliding[a] = true;
                            self.easing = true;
                        }
                    }
                }
            }
        }
        (out_corr, gliding)
    }

    /// Transitions `id`'s active rigid glide into smooth `RIGID_SETTLE` easing toward
    /// `round(last_raw)` instead of deleting the track (used when interrupting an in-bounds
    /// coast so sub-pixel residuals ease smoothly to the pixel grid without snapping).
    #[inline]
    pub(in crate::runtime) fn settle_rigid(&mut self, id: NodeId) {
        let Some(tr) = self.rigid_tracks.get_mut(&id) else {
            return;
        };
        let t = self.t;
        for a in 0..2 {
            let rc = round(tr.last_raw[a]) - tr.last_raw[a];
            if self.settled || self.reduced_motion {
                tr.phase[a] = RigidPhase::Rest;
                tr.corr[a] = rc;
                continue;
            }
            if matches!(tr.phase[a], RigidPhase::Moving { .. }) {
                let from_corr = tr.corr[a];
                if (rc - from_corr).abs() < RIGID_EPS {
                    tr.phase[a] = RigidPhase::Rest;
                    tr.corr[a] = rc;
                } else {
                    tr.phase[a] = RigidPhase::Settling { from_corr, since: t };
                    self.easing = true;
                }
            }
        }
    }

    /// Immediately lands `id`'s rigid glide at rest with zero follow-up frames (used by explicit
    /// `stop_scroll`, `scroll_to_instant` jumps, and reduced-motion/opt-out cancellations).
    #[inline]
    pub(in crate::runtime) fn snap_rigid(&mut self, id: NodeId) {
        self.rigid_tracks.remove(&id);
    }

    /// Keeps `id`'s recorded raw rigid position synced across `loop_step` fast-path scroll ticks
    /// that bypass `RuntimeCore::build`.
    #[inline]
    pub(in crate::runtime) fn advance_rigid_raw(&mut self, id: NodeId, raw: [f32; 2]) {
        if let Some(tr) = self.rigid_tracks.get_mut(&id) {
            tr.last_raw = raw;
            tr.seen = self.frame;
        }
    }
}
