//! Scroll fast-snap hysteresis, per-axis Y resting for settled fold holds, and frame snap queries
//! for [`RigidTrack`].

use rune_motion::NodeId;

use super::{RIGID_EPS, RigidPhase, RigidTrack};
use super::super::{Glides, round};

/// Maximum real-time gap (seconds) between consecutive direct trackpad/wheel pan samples before
/// smoothed direct velocity resets to 0 (absorbs 60 Hz trackpad cadence on 120/240 Hz displays
/// without carrying stale speed across sparse isolated scroll steps).
const DIRECT_PAN_IDLE_TIMEOUT: f64 = 0.05;

/// Per-axis input feeding [`FastSnap`] evaluation inside `prepare_rigid_fast_snap`.
#[derive(Clone, Copy, Debug)]
enum FastSnapInput {
    Disabled,
    Driver { enter: bool, stay: bool, is_momentum: bool },
    Direct { enter_px_s: f64, exit_px_s: f64, time_scale: f32, can_sample: bool },
}

/// Per-axis smoothed direct trackpad/wheel pan velocity state stored inline on [`RigidTrack`].
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct DirectPanState {
    #[doc(hidden)] pub vel_px: [f32; 2],
    #[doc(hidden)] pub last_t: [f64; 2],
    #[doc(hidden)] pub samples: [u8; 2],
}

impl DirectPanState {
    #[doc(hidden)] pub const IDLE: Self =
        Self { vel_px: [0.0; 2], last_t: [f64::NEG_INFINITY; 2], samples: [0; 2] };

    #[inline]
    #[doc(hidden)] pub fn clear_axis(&mut self, a: usize) {
        self.vel_px[a] = 0.0;
        self.last_t[a] = f64::NEG_INFINITY;
        self.samples[a] = 0;
    }
}

/// Per-axis fast-scroll whole-pixel snap hysteresis state stored directly on [`RigidTrack`]
/// (independent of `PaintKeep` recording or `ScrollMode::hand().scrolling`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum FastSnap {
    /// Smooth sub-pixel gliding.
    #[default]
    Off,
    /// First coast frame handing off from an active direct pan: preserves sub-pixel continuity
    /// across finger-lift and arms whole-pixel snap on the following coast frame if still fast.
    MomentumHandoff,
    /// Active fast-scroll whole-pixel snap (`round(raw)`).
    Active,
}

impl FastSnap {
    #[inline]
    fn step(self, prev_moving: bool, enter: bool, stay: bool, is_momentum: bool) -> Self {
        match self {
            Self::Active => if stay { Self::Active } else { Self::Off },
            Self::MomentumHandoff => if enter { Self::Active } else { Self::Off },
            Self::Off => {
                if !enter {
                    Self::Off
                } else if is_momentum && prev_moving {
                    Self::MomentumHandoff
                } else {
                    Self::Active
                }
            }
        }
    }
}

impl Glides {
    /// Records axis `1` (Y) at `RigidPhase::Rest` with zero settling wakeups while preserving
    /// any active horizontal (X) rigid glide on a `scroll_xy` viewport.
    #[inline]
    #[doc(hidden)] pub fn rest_rigid_y(&mut self, id: NodeId, raw: [f32; 2]) {
        let rc_y = round(raw[1]) - raw[1];
        let frame = self.frame;
        if let Some(tr) = self.rigid_tracks.get_mut(&id) {
            tr.last_raw[1] = raw[1];
            tr.last_raw_prev[1] = raw[1];
            tr.corr[1] = rc_y;
            tr.phase[1] = RigidPhase::Rest;
            tr.seen = frame;
            tr.snapped[1] = false;
            tr.fast_snap[1] = FastSnap::Off;
            tr.fast_snap_prev[1] = FastSnap::Off;
            tr.fast_snap_prev_moving[1] = false;
            tr.clear_direct_pan_axis(1);
        } else {
            let rest_corr = [round(raw[0]) - raw[0], rc_y];
            self.rigid_tracks.insert(
                id,
                RigidTrack::new(raw, rest_corr, [RigidPhase::Rest; 2], frame),
            );
            self.reserve_rigid_snapshot();
        }
    }

    /// Whether axis `1` (Y) of `id` is currently in a target-locked held `RigidPhase::Moving`
    /// track (bottom-clamped / pinned fold hold).
    #[inline]
    #[doc(hidden)] pub fn has_held_target_rigid_y(&self, id: NodeId) -> bool {
        self.rigid_tracks.get(&id).is_some_and(|tr| {
            matches!(tr.phase[1], RigidPhase::Moving { held: true, target: Some(_), .. })
        })
    }

    /// Evaluates the next fast-scroll snap state for axis `axis` of `id` without mutating
    /// `RigidTrack`, returning `(snap_active, state_changed)` so `cycle/scroll.rs` stays
    /// bit-for-bit aligned with `step_node_rigid_glide`.
    #[inline]
    #[doc(hidden)] pub fn eval_rigid_fast_snap(
        &self,
        id: NodeId,
        axis: usize,
        enter: bool,
        stay: bool,
        is_momentum: bool,
    ) -> (bool, bool) {
        let (prev, prev_moving) = self.rigid_tracks.get(&id).map_or(
            (FastSnap::Off, false),
            |tr| (tr.fast_snap[axis], matches!(tr.phase[axis], RigidPhase::Moving { .. })),
        );
        let next = prev.step(prev_moving, enter, stay, is_momentum);
        (next == FastSnap::Active, next != prev)
    }

    /// Advances per-axis fast-scroll snap hysteresis directly on `id`'s `RigidTrack`, snapping
    /// active axes to `Rest` ahead of `rigid_glide_scroll` and persisting `fast_snap` (plus
    /// smoothed direct-pan velocity) from Frame 0. Guarded by `self.frame` so same-frame fallback
    /// retries (`reset_pass`) re-evaluate identically without double-stepping.
    #[inline]
    #[doc(hidden)] pub fn prepare_rigid_fast_snap(
        &mut self,
        id: NodeId,
        raw: [f32; 2],
        driver_axes: [Option<(bool, bool, bool)>; 2],
        direct_axes: [Option<(f64, f64, f32, bool)>; 2],
    ) -> [bool; 2] {
        let (frame, t) = (self.frame, self.t);
        let inputs: [FastSnapInput; 2] = core::array::from_fn(|a| {
            if let Some((enter, stay, is_momentum)) = driver_axes[a] {
                FastSnapInput::Driver { enter, stay, is_momentum }
            } else if let Some((enter_px_s, exit_px_s, time_scale, can_sample)) = direct_axes[a] {
                FastSnapInput::Direct { enter_px_s, exit_px_s, time_scale, can_sample }
            } else {
                FastSnapInput::Disabled
            }
        });
        let (prev, prev_moving, prev_direct, prev_raw) = self.rigid_tracks.get(&id).map_or(
            ([FastSnap::Off; 2], [false; 2], DirectPanState::IDLE, raw),
            |tr| {
                if tr.fast_snap_frame == Some(frame) {
                    (tr.fast_snap_prev, tr.fast_snap_prev_moving, tr.direct_prev, tr.last_raw_prev)
                } else {
                    (
                        tr.fast_snap,
                        [
                            matches!(tr.phase[0], RigidPhase::Moving { .. }),
                            matches!(tr.phase[1], RigidPhase::Moving { .. }),
                        ],
                        tr.direct,
                        tr.last_raw,
                    )
                }
            },
        );
        let mut next_direct = DirectPanState::IDLE;
        let mut next = [FastSnap::Off; 2];
        for a in 0..2 {
            match inputs[a] {
                FastSnapInput::Disabled => next[a] = prev[a].step(prev_moving[a], false, false, false),
                FastSnapInput::Driver { enter, stay, is_momentum } => {
                    next[a] = prev[a].step(prev_moving[a], enter, stay, is_momentum);
                }
                FastSnapInput::Direct { enter_px_s, exit_px_s, time_scale, can_sample } => {
                    if !time_scale.is_finite() || time_scale <= 0.0 {
                        next[a] = prev[a].step(prev_moving[a], false, false, false);
                        continue;
                    }
                    let delta = (raw[a] - prev_raw[a]).abs();
                    let elapsed_anim = if prev_direct.last_t[a].is_finite() { t - prev_direct.last_t[a] } else { f64::INFINITY };
                    let elapsed_real = elapsed_anim / f64::from(time_scale);
                    let (enter, stay) = if can_sample && delta > RIGID_EPS {
                        if elapsed_real > 1e-6 && elapsed_real <= DIRECT_PAN_IDLE_TIMEOUT {
                            let inst_px_s = (f64::from(delta) / elapsed_real) as f32;
                            let vel = if prev_direct.samples[a] == 0 { inst_px_s } else { prev_direct.vel_px[a] * 0.5 + inst_px_s * 0.5 };
                            let samples = prev_direct.samples[a].saturating_add(1);
                            (next_direct.vel_px[a], next_direct.last_t[a], next_direct.samples[a]) = (vel, t, samples);
                            (samples >= 2 && f64::from(vel) >= enter_px_s, samples >= 2 && f64::from(vel) >= exit_px_s)
                        } else {
                            next_direct.last_t[a] = t;
                            (false, false)
                        }
                    } else if prev_direct.last_t[a].is_finite()
                        && (0.0..=DIRECT_PAN_IDLE_TIMEOUT).contains(&elapsed_real)
                    {
                        next_direct.vel_px[a] = prev_direct.vel_px[a];
                        next_direct.last_t[a] = prev_direct.last_t[a];
                        next_direct.samples[a] = prev_direct.samples[a];
                        (false, prev_direct.samples[a] >= 2 && f64::from(prev_direct.vel_px[a]) >= exit_px_s)
                    } else {
                        (false, false)
                    };
                    next[a] = prev[a].step(prev_moving[a], enter, stay, false);
                }
            }
        }
        let active = [next[0] == FastSnap::Active, next[1] == FastSnap::Active];
        if let Some(tr) = self.rigid_tracks.get_mut(&id) {
            if tr.fast_snap_frame != Some(frame) {
                (tr.fast_snap_prev, tr.fast_snap_prev_moving, tr.direct_prev, tr.last_raw_prev, tr.fast_snap_frame) =
                    (prev, prev_moving, prev_direct, prev_raw, Some(frame));
            }
            (tr.fast_snap, tr.direct) = (next, next_direct);
            for a in 0..2 {
                if active[a] {
                    tr.phase[a] = RigidPhase::Rest;
                    tr.corr[a] = round(tr.last_raw[a]) - tr.last_raw[a];
                    tr.snapped[a] = true;
                }
            }
        } else if next != [FastSnap::Off; 2] || next_direct.last_t[0].is_finite() || next_direct.last_t[1].is_finite() {
            let rest_corr = [round(raw[0]) - raw[0], round(raw[1]) - raw[1]];
            let mut tr = RigidTrack::new(raw, rest_corr, [RigidPhase::Rest; 2], frame);
            (tr.snapped, tr.fast_snap, tr.fast_snap_prev, tr.fast_snap_prev_moving, tr.fast_snap_frame) =
                (active, next, prev, prev_moving, Some(frame));
            (tr.direct, tr.direct_prev, tr.last_raw_prev) = (next_direct, prev_direct, prev_raw);
            self.rigid_tracks.insert(id, tr);
            self.reserve_rigid_snapshot();
        }
        active
    }

    /// Whether any rigid owner snapped Y to `Rest` on the current paint frame.
    #[inline]
    #[doc(hidden)] pub fn any_snapped_y_this_frame(&self) -> bool {
        self.snapped_y_this_frame
    }

    /// Whether rigid owner `id` snapped Y to `Rest` on the current paint frame.
    #[inline]
    #[doc(hidden)] pub fn snapped_y_this_frame(&self, id: NodeId) -> bool {
        self.snapped_y_this_frame
            && self
                .rigid_tracks
                .get(&id)
                .is_some_and(|tr| tr.snapped_y_frame == Some(self.frame))
    }

    /// Keeps `rigid_frame_start` capacity at least `rigid_tracks.len()` when a track is inserted so
    /// [`Self::begin_frame`] never allocates on the following steady frame.
    #[inline]
    pub(super) fn reserve_rigid_snapshot(&mut self) {
        let need = self.rigid_tracks.len();
        if self.rigid_frame_start.capacity() < need {
            self.rigid_frame_start.reserve(need - self.rigid_frame_start.len());
        }
    }

    /// Restores `rigid_tracks` to the snapshot captured in [`Self::begin_frame`] before a
    /// same-frame paint retry, keeping `snapped_y_frame == Some(self.frame)` for owners that
    /// already snapped Y on this frame.
    #[cold]
    #[inline(never)]
    pub(in super::super) fn restore_rigid_pass(&mut self) {
        let frame = self.frame;
        if self.snapped_y_this_frame {
            for (id, prev) in &mut self.rigid_frame_start {
                if self.rigid_tracks.get(id).is_some_and(|tr| tr.snapped_y_frame == Some(frame)) {
                    prev.snapped_y_frame = Some(frame);
                }
            }
        }
        self.rigid_tracks.clear();
        self.rigid_tracks.extend(self.rigid_frame_start.iter().copied());
    }
}
