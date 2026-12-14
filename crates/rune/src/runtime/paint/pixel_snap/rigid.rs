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

/// Maximum real-time gap (seconds) between consecutive direct trackpad/wheel pan samples before
/// smoothed direct velocity resets to 0 (absorbs 60 Hz trackpad cadence on 120/240 Hz displays
/// without carrying stale speed across sparse isolated scroll steps).
const DIRECT_PAN_IDLE_TIMEOUT: f64 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq)]
enum RigidPhase {
    Rest,
    Moving {
        /// Correction active when motion began (or when `to_corr` last changed).
        from_corr: f32,
        /// Target correction blended toward over `release_px` (`0.0` for standard release,
        /// `from_corr` when holding the starting grid phase, or `round(target_raw) - target_raw`
        /// when target-locked to a known resting end).
        to_corr: f32,
        /// Cumulative travel (device px) since leaving `Rest` or retargeting `to_corr`
        /// (clamped at `release_px`).
        travel: f32,
        /// Travel span (device px) over which `from_corr -> to_corr` completes (`RIGID_RELEASE_PX`
        /// for normal travel, or `|target_raw - prev_raw|.min(RIGID_RELEASE_PX)` when target-locked
        /// so late retargets with small remaining travel converge cleanly before landing).
        release_px: f32,
        /// Whether this moving phase ran under `hold_corr` (growth / pinned tail / `give_way`
        /// tracking) so its final settling delta without a new motion/direct-scroll driver lands
        /// directly at `Rest` (matching phase) or enters `Settling` from `tr.corr` (off-phase)
        /// instead of starting a new direct-scroll glide.
        held: bool,
        /// Target quantized rigid position when target-locked under `hold_corr`, so a final
        /// landing step arriving at `target` on the frame `moving_hint` flips `false` lands at `Rest`.
        target: Option<f32>,
        /// True while carrying over a targeted/held correction across consecutive wheel steps
        /// after detaching mid-fold, cleared once scrolling stops/settles.
        carry: bool,
    },
    Settling {
        /// Correction drawn when motion stopped.
        from_corr: f32,
        /// Animation time `t` when settling began.
        since: f64,
    },
}

/// Per-axis input feeding [`FastSnap`] evaluation inside `prepare_rigid_fast_snap`.
#[derive(Clone, Copy, Debug)]
enum FastSnapInput {
    Disabled,
    Driver { enter: bool, stay: bool, is_momentum: bool },
    Direct { enter_px_s: f64, exit_px_s: f64, time_scale: f32, can_sample: bool },
}

/// Per-axis smoothed direct trackpad/wheel pan velocity state stored inline on [`RigidTrack`].
#[derive(Clone, Copy)]
struct DirectPanState {
    vel_px: [f32; 2],
    last_t: [f64; 2],
    samples: [u8; 2],
}

impl DirectPanState {
    const IDLE: Self = Self { vel_px: [0.0; 2], last_t: [f64::NEG_INFINITY; 2], samples: [0; 2] };

    #[inline]
    fn clear_axis(&mut self, a: usize) {
        self.vel_px[a] = 0.0;
        self.last_t[a] = f64::NEG_INFINITY;
        self.samples[a] = 0;
    }
}

/// Per-axis fast-scroll whole-pixel snap hysteresis state stored directly on [`RigidTrack`]
/// (independent of `PaintKeep` recording or `ScrollMode::hand().scrolling`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FastSnap {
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

/// Per-rigid-owner (scroll viewport or growth stack) continuous sub-pixel correction state.
#[derive(Clone, Copy)]
pub(super) struct RigidTrack {
    last_raw: [f32; 2],
    corr: [f32; 2],
    phase: [RigidPhase; 2],
    pub(super) seen: u32,
    /// Set per axis by `snap_rigid` / `snap_rigid_x` / `snap_rigid_y` so instant jumps land at
    /// `Rest` when `!moving_hint[a]`, while immediate motion from rest (`delta < RIGID_RELEASE_PX`)
    /// still continues from `round(prev_raw) - raw` without a frame-1 jump across a half-pixel
    /// boundary.
    snapped: [bool; 2],
    /// Frame number on which `was_snapped[1]` landed this owner at `Rest` (used so idle
    /// descendant `.growth()` stacks snap cleanly alongside an ancestor scroll jump).
    snapped_y_frame: Option<u32>,
    /// Per-axis fast-scroll snap hysteresis state (persists from Frame 0 across `Wheel`, `Glide`,
    /// and `Momentum` even when `PaintKeep` is off or `st.mode.hand().scrolling` is false).
    fast_snap: [FastSnap; 2],
    /// Pre-step `(fast_snap, prev_moving)` snapshot for `fast_snap_frame` so same-frame fallback
    /// retries (`reset_pass` without incrementing `self.frame`) re-evaluate identically instead of
    /// advancing `MomentumHandoff` twice in one displayed frame.
    fast_snap_prev: [FastSnap; 2],
    fast_snap_prev_moving: [bool; 2],
    fast_snap_frame: Option<u32>,
    /// Smoothed direct pan velocity state and per-frame retry snapshot.
    direct: DirectPanState,
    direct_prev: DirectPanState,
    last_raw_prev: [f32; 2],
}

impl RigidTrack {
    #[inline]
    fn clear_direct_pan(&mut self) {
        self.direct = DirectPanState::IDLE;
        self.direct_prev = DirectPanState::IDLE;
    }

    #[inline]
    fn clear_direct_pan_axis(&mut self, a: usize) {
        self.direct.clear_axis(a);
        self.direct_prev.clear_axis(a);
    }

    #[inline]
    fn new(last_raw: [f32; 2], corr: [f32; 2], phase: [RigidPhase; 2], seen: u32) -> Self {
        Self {
            last_raw, corr, phase, seen, snapped: [false; 2], snapped_y_frame: None,
            fast_snap: [FastSnap::Off; 2], fast_snap_prev: [FastSnap::Off; 2],
            fast_snap_prev_moving: [false; 2], fast_snap_frame: None,
            direct: DirectPanState::IDLE, direct_prev: DirectPanState::IDLE, last_raw_prev: last_raw,
        }
    }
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
        self.rigid_glide_with(id, raw, moving_hint, reflow_only, [false, false], wake_direct)
    }

    /// Like [`Self::rigid_glide`], with `hold_corr[a]` keeping the resting pixel-grid phase
    /// `from_corr` locked across growth-driven motion (pinned tails / anchored folds) instead of
    /// releasing `from_corr -> 0` and drifting back over `RIGID_SETTLE`. Moving rows still glide
    /// continuously sub-pixel, while stationary tail rows stay locked on their exact resting pixels.
    pub(in crate::runtime) fn rigid_glide_with(
        &mut self,
        id: NodeId,
        raw: [f32; 2],
        moving_hint: [bool; 2],
        reflow_only: [bool; 2],
        hold_corr: [bool; 2],
        wake_direct: bool,
    ) -> ([f32; 2], [bool; 2]) {
        self.rigid_glide_targeted(id, raw, moving_hint, reflow_only, hold_corr, [None; 2], wake_direct)
    }

    /// Like [`Self::rigid_glide_with`], accepting an optional resting target quantized rigid
    /// position `target_raw[a]` when `hold_corr[a]` is true.
    ///
    /// When `target_raw[a]` is `Some(traw)`, blends `from_corr -> round(traw) - traw` over
    /// `RIGID_RELEASE_PX` during early motion: if the resting phase matches `from_corr` the
    /// correction stays identically constant (`0.00 px` drift on every frame), and if it differs
    /// (fractional fold height or `give_way` descent) the track lands already aligned on the
    /// resting pixel grid with zero post-settle `RIGID_SETTLE` drift.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn rigid_glide_targeted(
        &mut self,
        id: NodeId,
        raw: [f32; 2],
        moving_hint: [bool; 2],
        reflow_only: [bool; 2],
        hold_corr: [bool; 2],
        target_raw: [Option<f32>; 2],
        wake_direct: bool,
    ) -> ([f32; 2], [bool; 2]) {
        self.rigid_glide_scroll(id, raw, moving_hint, [false; 2], reflow_only, hold_corr, target_raw, wake_direct)
    }

    /// Like [`Self::rigid_glide_targeted`], also accepting `direct_hint[a]` for untracked direct
    /// user scrolling (e.g. non-notched wheel or trackpad deltas where `moving_hint[a]` stays
    /// `false` so `snap_rigid` still snaps discrete notches and `wake_direct` still wakes
    /// settling, while a direct user scroll interrupting a held growth axis keeps gliding even
    /// when it lands on the same pixel grid phase).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn rigid_glide_scroll(
        &mut self,
        id: NodeId,
        raw: [f32; 2],
        moving_hint: [bool; 2],
        direct_hint: [bool; 2],
        reflow_only: [bool; 2],
        hold_corr: [bool; 2],
        target_raw: [Option<f32>; 2],
        wake_direct: bool,
    ) -> ([f32; 2], [bool; 2]) {
        let (t, frame) = (self.t, self.frame);
        let rest_corr = [round(raw[0]) - raw[0], round(raw[1]) - raw[1]];
        let target_corr: [Option<f32>; 2] = core::array::from_fn(|a| {
            target_raw[a].filter(|v| v.is_finite()).map(|v| {
                let tc = round(v) - v;
                if tc.abs() < RIGID_EPS { 0.0 } else { tc }
            })
        });
        if self.settled || self.reduced_motion || self.cpu_integer_rigid {
            // Always record the previous painted `rigid` even at rest so starting motion across
            // a half-pixel boundary on frame 1 (e.g. 10.49 -> 10.51 px) never jumps 1 px.
            self.rest_rigid(id, raw);
            return ([0.0; 2], [false; 2]);
        }
        let Some(tr) = self.rigid_tracks.get_mut(&id) else {
            let mut phase = [RigidPhase::Rest; 2];
            let mut corr = rest_corr;
            let mut out_corr = [0.0; 2];
            let mut gliding = [false; 2];
            for a in 0..2 {
                if moving_hint[a] {
                    // Brand-new owner with no prior painted rest frame: start on the nearest
                    // integer grid and release smoothly over the first `RIGID_RELEASE_PX`.
                    let from_corr = if rest_corr[a].abs() < RIGID_EPS { 0.0 } else { rest_corr[a] };
                    let to_corr = if hold_corr[a] { target_corr[a].unwrap_or(from_corr) } else { 0.0 };
                    let release_px = if hold_corr[a] {
                        target_raw[a]
                            .filter(|v| v.is_finite())
                            .map_or(RIGID_RELEASE_PX, |traw| {
                                (traw - raw[a]).abs().max((to_corr - from_corr).abs()).min(RIGID_RELEASE_PX)
                            })
                    } else {
                        RIGID_RELEASE_PX
                    };
                    phase[a] = RigidPhase::Moving { from_corr, to_corr, travel: 0.0, release_px, held: hold_corr[a], target: hold_corr[a].then(|| target_raw[a].filter(|v| v.is_finite())).flatten(), carry: false };
                    corr[a] = from_corr;
                    out_corr[a] = from_corr;
                    gliding[a] = true;
                }
            }
            self.rigid_tracks.insert(id, RigidTrack::new(raw, corr, phase, frame));
            return (out_corr, gliding);
        };
        tr.seen = frame;
        let was_snapped = core::mem::take(&mut tr.snapped);
        let mut out_corr = [0.0; 2];
        let mut gliding = [false; 2];
        for a in 0..2 {
            let prev_raw = tr.last_raw[a];
            let delta = (raw[a] - prev_raw).abs();
            tr.last_raw[a] = raw[a];
            let rc = rest_corr[a];
            if was_snapped[a] {
                if moving_hint[a] {
                    // Seed `from_corr = round(prev_rigid) - rigid_now` so motion crossing a
                    // half-pixel boundary on frame 1 (e.g. 10.49 -> 10.51 px) continues from
                    // 10.0 px with zero jump and releases smoothly over the first 1 px.
                    let (from_corr, to_corr, travel, release_px) = if hold_corr[a] {
                        let fc = if rc.abs() < RIGID_EPS { 0.0 } else { rc };
                        let tc = target_corr[a].unwrap_or(fc);
                        let target_span = target_raw[a]
                            .filter(|v| v.is_finite())
                            .map_or(RIGID_RELEASE_PX, |traw| {
                                (traw - prev_raw).abs().max((tc - fc).abs()).min(RIGID_RELEASE_PX)
                            });
                        let trv = if (tc - fc).abs() < RIGID_EPS { 0.0 } else { delta.min(target_span) };
                        (fc, tc, trv, target_span)
                    } else if delta < RIGID_RELEASE_PX {
                        let fc = round(prev_raw) - raw[a];
                        (if fc.abs() < RIGID_EPS { 0.0 } else { fc }, 0.0, 0.0, RIGID_RELEASE_PX)
                    } else {
                        (0.0, 0.0, RIGID_RELEASE_PX, RIGID_RELEASE_PX)
                    };
                    let arrived = hold_corr[a]
                        && target_raw[a]
                            .filter(|v| v.is_finite())
                            .is_some_and(|traw| (traw - raw[a]).abs() < RIGID_EPS);
                    let u = if arrived || release_px <= RIGID_EPS {
                        1.0
                    } else {
                        (travel / release_px).clamp(0.0, 1.0)
                    };
                    let c = from_corr + (to_corr - from_corr) * u;
                    let c = if c.abs() < RIGID_EPS { 0.0 } else { c };
                    tr.phase[a] = RigidPhase::Moving { from_corr, to_corr, travel, release_px, held: hold_corr[a], target: hold_corr[a].then(|| target_raw[a].filter(|v| v.is_finite())).flatten(), carry: false };
                    tr.corr[a] = c;
                    out_corr[a] = c;
                    gliding[a] = true;
                } else {
                    tr.phase[a] = RigidPhase::Rest;
                    tr.corr[a] = rc;
                    if a == 1 {
                        tr.snapped_y_frame = Some(frame);
                        self.snapped_y_this_frame = true;
                    }
                }
                continue;
            }
            if reflow_only[a] && tr.phase[a] == RigidPhase::Rest {
                tr.corr[a] = rc;
                continue;
            }
            let held_stopping = !moving_hint[a]
                && !hold_corr[a]
                && !direct_hint[a]
                && matches!(tr.phase[a], RigidPhase::Moving { held: true, .. });
            if moving_hint[a] || (delta > RIGID_EPS && !reflow_only[a] && !held_stopping) {
                let target_span_for = |fc: f32, tc: f32| {
                    if hold_corr[a] {
                        target_raw[a]
                            .filter(|v| v.is_finite())
                            .map_or(RIGID_RELEASE_PX, |traw| {
                                (traw - prev_raw).abs().max((tc - fc).abs()).min(RIGID_RELEASE_PX)
                            })
                    } else {
                        RIGID_RELEASE_PX
                    }
                };
                let (from_corr, to_corr, travel, release_px, next_carry) = match tr.phase[a] {
                    RigidPhase::Rest | RigidPhase::Settling { .. } => {
                        let fc = tr.corr[a];
                        let tc = if hold_corr[a] { target_corr[a].unwrap_or(fc) } else { 0.0 };
                        let span = target_span_for(fc, tc);
                        let trv = if (tc - fc).abs() < RIGID_EPS { 0.0 } else { delta.min(span) };
                        (fc, tc, trv, span, false)
                    }
                    RigidPhase::Moving { from_corr, to_corr, travel, release_px, held, target, carry } => {
                        let carrying = !hold_corr[a] && ((held && target.is_some()) || carry);
                        let next_to = if hold_corr[a] {
                            target_corr[a].unwrap_or(to_corr)
                        } else if carrying {
                            tr.corr[a]
                        } else {
                            0.0
                        };
                        if (next_to - to_corr).abs() >= RIGID_EPS {
                            let fc = tr.corr[a];
                            let span = target_span_for(fc, next_to);
                            (fc, next_to, delta.min(span), span, carrying)
                        } else if (to_corr - from_corr).abs() < RIGID_EPS {
                            (from_corr, to_corr, 0.0, release_px, carrying)
                        } else {
                            (from_corr, to_corr, (travel + delta).min(release_px), release_px, carrying)
                        }
                    }
                };
                let arrived = hold_corr[a]
                    && target_raw[a]
                        .filter(|v| v.is_finite())
                        .is_some_and(|traw| (traw - raw[a]).abs() < RIGID_EPS);
                let u = if arrived || release_px <= RIGID_EPS {
                    1.0
                } else {
                    (travel / release_px).clamp(0.0, 1.0)
                };
                let c = from_corr + (to_corr - from_corr) * u;
                let c = if c.abs() < RIGID_EPS { 0.0 } else { c };
                tr.phase[a] = RigidPhase::Moving { from_corr, to_corr, travel, release_px, held: hold_corr[a] || next_carry, target: hold_corr[a].then(|| target_raw[a].filter(|v| v.is_finite())).flatten(), carry: next_carry };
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
                    RigidPhase::Moving { held, target, .. } => {
                        let from_corr = tr.corr[a];
                        let landed_at_target = held && target.is_some_and(|traw| (traw - raw[a]).abs() < RIGID_EPS);
                        if landed_at_target || (rc - from_corr).abs() < RIGID_EPS {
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
        tr.fast_snap = [FastSnap::Off; 2];
        tr.fast_snap_prev = [FastSnap::Off; 2];
        tr.fast_snap_prev_moving = [false; 2];
        tr.fast_snap_frame = None;
        tr.clear_direct_pan();
        for a in 0..2 {
            let rc = round(tr.last_raw[a]) - tr.last_raw[a];
            if self.settled || self.reduced_motion || self.cpu_integer_rigid {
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

    /// Immediately lands axis `axis` (`0` = X, `1` = Y) of `id`'s rigid glide at rest with zero
    /// follow-up frames, leaving the orthogonal axis untouched while retaining `last_raw[axis]` so
    /// subsequent motion from rest stays continuous across half-pixel edges.
    #[inline]
    fn snap_rigid_axis(&mut self, id: NodeId, axis: usize) {
        if let Some(tr) = self.rigid_tracks.get_mut(&id) {
            tr.phase[axis] = RigidPhase::Rest;
            tr.corr[axis] = round(tr.last_raw[axis]) - tr.last_raw[axis];
            tr.snapped[axis] = true;
            tr.clear_direct_pan_axis(axis);
        }
    }

    /// Immediately lands the horizontal (X) axis of `id`'s rigid glide at rest without
    /// interrupting an independent vertical glide on a `scroll_xy` viewport.
    #[inline]
    pub(in crate::runtime) fn snap_rigid_x(&mut self, id: NodeId) {
        self.snap_rigid_axis(id, 0);
    }

    /// Immediately lands the vertical (Y) axis of `id`'s rigid glide at rest without
    /// interrupting an independent horizontal glide on a `scroll_xy` viewport.
    #[inline]
    pub(in crate::runtime) fn snap_rigid_y(&mut self, id: NodeId) {
        self.snap_rigid_axis(id, 1);
    }

    /// Immediately lands `id`'s rigid glide at rest on both axes with zero follow-up frames (used
    /// by explicit `stop_scroll`, `scroll_to_instant` jumps, and reduced-motion/opt-out
    /// cancellations), while retaining `last_raw` so subsequent motion from rest stays continuous
    /// across half-pixel edges.
    #[inline]
    pub(in crate::runtime) fn snap_rigid(&mut self, id: NodeId) {
        self.snap_rigid_x(id);
        self.snap_rigid_y(id);
    }

    /// Records `raw` at `RigidPhase::Rest` on both axes with zero settling/easing wakeups so
    /// rigid translations snap to whole physical pixels (`round(raw)`) while keeping `last_raw`
    /// synced for clean transitions back to continuous glides.
    #[inline]
    pub(in crate::runtime) fn rest_rigid(&mut self, id: NodeId, raw: [f32; 2]) {
        let rest_corr = [round(raw[0]) - raw[0], round(raw[1]) - raw[1]];
        let frame = self.frame;
        let mut snapped_y = false;
        self.rigid_tracks
            .entry(id)
            .and_modify(|tr| {
                snapped_y = tr.snapped_y_frame == Some(frame)
                    || tr.snapped[1]
                    || (raw[1] - tr.last_raw[1]).abs() > RIGID_EPS;
                tr.last_raw = raw;
                tr.corr = rest_corr;
                tr.phase = [RigidPhase::Rest; 2];
                tr.seen = frame;
                tr.snapped = [false; 2];
                tr.snapped_y_frame = snapped_y.then_some(frame);
                tr.fast_snap = [FastSnap::Off; 2];
                tr.fast_snap_prev = [FastSnap::Off; 2];
                tr.fast_snap_prev_moving = [false; 2];
                tr.fast_snap_frame = None;
                tr.clear_direct_pan();
                tr.last_raw_prev = raw;
            })
            .or_insert_with(|| RigidTrack::new(raw, rest_corr, [RigidPhase::Rest; 2], frame));
        if snapped_y {
            self.snapped_y_this_frame = true;
        }
    }

    /// Keeps `id`'s recorded raw rigid position synced across `loop_step` fast-path scroll ticks
    /// that bypass `RuntimeCore::build`.
    #[inline]
    pub(in crate::runtime) fn advance_rigid_raw(&mut self, id: NodeId, raw: [f32; 2]) {
        if let Some(tr) = self.rigid_tracks.get_mut(&id) {
            tr.last_raw = raw;
            tr.last_raw_prev = raw;
            tr.clear_direct_pan();
            for a in 0..2 {
                if tr.phase[a] == RigidPhase::Rest {
                    tr.corr[a] = round(raw[a]) - raw[a];
                }
            }
            tr.seen = self.frame;
        }
    }

    /// Whether `id` currently has a recorded rigid-glide track (resting, moving, or settling).
    #[inline]
    pub(in crate::runtime) fn has_rigid_track(&self, id: NodeId) -> bool {
        self.rigid_tracks.contains_key(&id)
    }

    /// Whether `id` currently has an active moving or settling rigid-glide track on either axis.
    #[inline]
    pub(in crate::runtime) fn has_active_rigid(&self, id: NodeId) -> bool {
        self.rigid_tracks
            .get(&id)
            .is_some_and(|tr| tr.phase[0] != RigidPhase::Rest || tr.phase[1] != RigidPhase::Rest)
    }

    /// Whether `id` currently has an active moving/settling rigid-glide track or a pending
    /// `snap_rigid` / `snap_rigid_x` / `snap_rigid_y` handoff waiting to be consumed on the next
    /// paint.
    #[inline]
    pub(in crate::runtime) fn has_active_or_snapped_rigid(&self, id: NodeId) -> bool {
        self.rigid_tracks.get(&id).is_some_and(|tr| {
            tr.snapped[0]
                || tr.snapped[1]
                || tr.phase[0] != RigidPhase::Rest
                || tr.phase[1] != RigidPhase::Rest
        })
    }

    /// Whether any rigid-glide track is currently moving, settling, or pending a `snap_rigid` /
    /// `snap_rigid_x` / `snap_rigid_y` handoff (O(#scroll/growth owners); `false` on settled/idle
    /// frames).
    #[inline]
    pub(in crate::runtime) fn has_any_active_rigid(&self) -> bool {
        self.rigid_tracks.values().any(|tr| {
            tr.snapped[0]
                || tr.snapped[1]
                || tr.phase[0] != RigidPhase::Rest
                || tr.phase[1] != RigidPhase::Rest
        })
    }

    /// Seeds a released moving track at `raw` when handing off an already-gliding retained layer
    /// into fresh fallback paint so it continues at exact continuous coordinates without jumping.
    #[inline]
    pub(in crate::runtime) fn seed_moving_rigid(&mut self, id: NodeId, raw: [f32; 2]) {
        if self.settled || self.reduced_motion || self.cpu_integer_rigid {
            return;
        }
        self.rigid_tracks.entry(id).or_insert_with(|| {
            RigidTrack::new(
                raw,
                [0.0; 2],
                [RigidPhase::Moving { from_corr: 0.0, to_corr: 0.0, travel: RIGID_RELEASE_PX, release_px: RIGID_RELEASE_PX, held: false, target: None, carry: false }; 2],
                self.frame,
            )
        });
    }


    /// Evaluates the next fast-scroll snap state for axis `axis` of `id` without mutating
    /// `RigidTrack`, returning `(snap_active, state_changed)` so `cycle/scroll.rs` stays
    /// bit-for-bit aligned with `step_node_rigid_glide`.
    #[inline]
    pub(in crate::runtime) fn eval_rigid_fast_snap(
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
    pub(in crate::runtime) fn prepare_rigid_fast_snap(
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
        }
        active
    }

    /// Whether any rigid owner snapped Y to `Rest` on the current paint frame.
    #[inline]
    pub(in crate::runtime) fn any_snapped_y_this_frame(&self) -> bool {
        self.snapped_y_this_frame
    }

    /// Whether rigid owner `id` snapped Y to `Rest` on the current paint frame.
    #[inline]
    pub(in crate::runtime) fn snapped_y_this_frame(&self, id: NodeId) -> bool {
        self.snapped_y_this_frame
            && self
                .rigid_tracks
                .get(&id)
                .is_some_and(|tr| tr.snapped_y_frame == Some(self.frame))
    }
}
