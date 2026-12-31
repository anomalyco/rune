//! Continuous sub-pixel rigid-translation glide (`RigidGlide`): scroll offsets, `GrowTrack`
//! row climbs, `ContentSlides`, `ride_bottom`, and `fold_lifts` release smoothly from their
//! resting integer correction over the first device pixel, glide at exact continuous `f32`
//! while moving (shared uniformly across boxes, borders, icons, shapes, and text so siblings
//! never desync by 1 px), and smoothstep-ease back onto `round(rigid)` over [`RIGID_SETTLE`]
//! once motion settles.

#[doc(hidden)] pub mod scroll;

use rune_motion::NodeId;

use self::scroll::{DirectPanState, FastSnap};
use super::{Glides, quantize_px, round};

/// Seconds a settled rigid translation takes to ease onto the integer device pixel grid.
#[doc(hidden)] pub const RIGID_SETTLE: f64 = 0.08;

/// Cumulative travel (device px) over which a resting rigid correction smoothly releases.
const RIGID_RELEASE_PX: f32 = 1.0;

/// Sub-pixel threshold (device px) below which motion/residual is treated as settled.
#[doc(hidden)] pub const RIGID_EPS: f32 = 1.0 / 256.0;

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

/// Snapshot of scalar per-frame [`Glides`] fields for rollback on speculative spatial pure-scroll.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct RigidFrameSnap {
    frame: u32,
    t: f64,
    size: [f32; 2],
    easing: bool,
    snapped_y_this_frame: bool,
    settled: bool,
    reduced_motion: bool,
    cpu_integer_rigid: bool,
}

/// Per-rigid-owner (scroll viewport or growth stack) continuous sub-pixel correction state.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct RigidTrack {
    last_raw: [f32; 2],
    corr: [f32; 2],
    phase: [RigidPhase; 2],
    #[doc(hidden)] pub seen: u32,
    // A nested scroll can land on its pixel before its parent does.
    independent_y: bool,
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
            last_raw, corr, phase, seen, independent_y: false, snapped: [false; 2], snapped_y_frame: None,
            fast_snap: [FastSnap::Off; 2], fast_snap_prev: [FastSnap::Off; 2],
            fast_snap_prev_moving: [false; 2], fast_snap_frame: None,
            direct: DirectPanState::IDLE, direct_prev: DirectPanState::IDLE, last_raw_prev: last_raw,
        }
    }
}

/// Effective rigid translation (device px) on each axis: `rigid + rigid_corr` while a rigid
/// glide is active on that axis, or `round(rigid)` at rest.
#[inline]
#[doc(hidden)] pub fn rigid_shift_px(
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
    #[doc(hidden)] pub fn rigid_glide(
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
    #[doc(hidden)] pub fn rigid_glide_with(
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
    #[doc(hidden)] pub fn rigid_glide_targeted(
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
    #[doc(hidden)] pub fn rigid_glide_scroll(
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
            self.reserve_rigid_snapshot();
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
            if tr.phase[a] == RigidPhase::Rest
                && delta <= RIGID_EPS
                && tr.corr[a].abs() < RIGID_EPS
                && !moving_hint[a]
            {
                tr.corr[a] = rc;
                if was_snapped[a] && a == 1 {
                    tr.snapped_y_frame = Some(frame);
                    self.snapped_y_this_frame = true;
                }
                continue;
            }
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
                    let travel = if arrived { release_px } else { travel };
                    let u = if release_px <= RIGID_EPS {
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
                let travel = if arrived { release_px } else { travel };
                let u = if release_px <= RIGID_EPS {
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
                        // Clamp to `[from_corr, rc]` so rounding an unquantized `from_corr` to the
                        // 1/64 px grid cannot step backward away from `rc` or overshoot it.
                        let (lo, hi) = (from_corr.min(rc), from_corr.max(rc));
                        let c = quantize_px(from_corr + (rc - from_corr) * smooth).max(lo).min(hi);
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
    #[doc(hidden)] pub fn settle_rigid(&mut self, id: NodeId) {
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

    /// Keep the child's settled pixel until the parent finishes settling.
    /// Inheriting again one frame earlier would replay the parent's residual.
    #[doc(hidden)] pub fn set_independent_y(&mut self, id: NodeId, independent: bool) {
        if let Some(tr) = self.rigid_tracks.get_mut(&id) { tr.independent_y = independent; }
    }

    /// Yield Y to an enclosing glide without announcing a snap or disturbing X.
    /// The following reflow-only step records the current raw Y and its rest correction.
    #[inline]
    #[doc(hidden)] pub fn inherit_rigid_y(&mut self, id: NodeId) {
        if let Some(tr) = self.rigid_tracks.get_mut(&id) {
            tr.phase[1] = RigidPhase::Rest;
            tr.clear_direct_pan_axis(1);
        }
    }

    /// A child on a different pixel phase needs its own release and settle. Borrow
    /// the owner's motion and remaining travel, never its pixel correction.
    #[doc(hidden)] pub fn nested_motion_y(
        &self, id: NodeId, owners: impl Iterator<Item = NodeId>, raw: f32, local_phase: bool,
    ) -> Option<(bool, bool, Option<f32>)> {
        // Equal rest phases don't imply equal corrections: a child can be
        // halfway through its own settle when its parent begins to pan.
        let child = self.rigid_tracks.get(&id);
        let active = child.is_some_and(|tr| tr.phase[1] != RigidPhase::Rest || tr.independent_y);
        if !active && !local_phase { return None; }
        let owner = owners.filter_map(|id| self.rigid_tracks.get(&id))
            .find(|tr| tr.seen == self.frame && tr.phase[1] != RigidPhase::Rest)?;
        let outer = owner.last_raw[1];
        if !active && round(outer) - outer == round(raw) - raw { return None; }
        match owner.phase[1] {
            RigidPhase::Moving { held, target, carry, .. } => {
                // A wheel has taken over a held fold. Both viewports must
                // carry their corrections until the hand lets go.
                Some((true, held && !carry, target.map(|y| y - outer)))
            }
            RigidPhase::Settling { .. } => Some((false, false, None)),
            RigidPhase::Rest => None,
        }
    }

    /// Immediately lands axis `axis` (`0` = X, `1` = Y) of `id`'s rigid glide at rest with zero
    /// follow-up frames, leaving the orthogonal axis untouched while retaining `last_raw[axis]` so
    /// subsequent motion from rest stays continuous across half-pixel edges.
    #[inline]
    fn snap_rigid_axis(&mut self, id: NodeId, axis: usize) {
        if let Some(tr) = self.rigid_tracks.get_mut(&id) {
            if axis == 1 { tr.independent_y = false; }
            tr.phase[axis] = RigidPhase::Rest;
            tr.corr[axis] = round(tr.last_raw[axis]) - tr.last_raw[axis];
            tr.snapped[axis] = true;
            tr.clear_direct_pan_axis(axis);
        }
    }

    /// Immediately lands the horizontal (X) axis of `id`'s rigid glide at rest without
    /// interrupting an independent vertical glide on a `scroll_xy` viewport.
    #[inline]
    #[doc(hidden)] pub fn snap_rigid_x(&mut self, id: NodeId) {
        self.snap_rigid_axis(id, 0);
    }

    /// Immediately lands the vertical (Y) axis of `id`'s rigid glide at rest without
    /// interrupting an independent horizontal glide on a `scroll_xy` viewport.
    #[inline]
    #[doc(hidden)] pub fn snap_rigid_y(&mut self, id: NodeId) {
        self.snap_rigid_axis(id, 1);
    }

    /// Immediately lands `id`'s rigid glide at rest on both axes with zero follow-up frames (used
    /// by explicit `stop_scroll`, `scroll_to_instant` jumps, and reduced-motion/opt-out
    /// cancellations), while retaining `last_raw` so subsequent motion from rest stays continuous
    /// across half-pixel edges.
    #[inline]
    #[doc(hidden)] pub fn snap_rigid(&mut self, id: NodeId) {
        self.snap_rigid_x(id);
        self.snap_rigid_y(id);
    }

    /// Records `raw` at `RigidPhase::Rest` on both axes with zero settling/easing wakeups so
    /// rigid translations snap to whole physical pixels (`round(raw)`) while keeping `last_raw`
    /// synced for clean transitions back to continuous glides.
    #[inline]
    #[doc(hidden)] pub fn rest_rigid(&mut self, id: NodeId, raw: [f32; 2]) {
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
                tr.independent_y = false;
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
        self.reserve_rigid_snapshot();
        if snapped_y {
            self.snapped_y_this_frame = true;
        }
    }

    /// Advances only the scalar frame fields needed by `step_node_rigid_glide` during a spatial
    /// pure-scroll attempt, returning a snapshot for [`Self::restore_rigid_frame`] on fallback.
    #[inline]
    #[doc(hidden)] pub fn begin_rigid_frame(&mut self, t: f64, size: [f32; 2], settled: bool, reduced_motion: bool, cpu_integer_rigid: bool) -> RigidFrameSnap {
        let snap = RigidFrameSnap {
            frame: self.frame, t: self.t, size: self.size, easing: self.easing,
            snapped_y_this_frame: self.snapped_y_this_frame, settled: self.settled,
            reduced_motion: self.reduced_motion, cpu_integer_rigid: self.cpu_integer_rigid,
        };
        self.frame = self.frame.wrapping_add(1);
        (self.t, self.size, self.easing, self.snapped_y_this_frame) = (t, size, false, false);
        (self.settled, self.reduced_motion, self.cpu_integer_rigid) = (settled, reduced_motion, cpu_integer_rigid);
        snap
    }

    /// Restores scalar frame fields captured by [`Self::begin_rigid_frame`] when falling back to `build`.
    #[inline]
    #[doc(hidden)] pub fn restore_rigid_frame(&mut self, snap: RigidFrameSnap) {
        (self.frame, self.t, self.size, self.easing) = (snap.frame, snap.t, snap.size, snap.easing);
        (self.snapped_y_this_frame, self.settled, self.reduced_motion, self.cpu_integer_rigid) =
            (snap.snapped_y_this_frame, snap.settled, snap.reduced_motion, snap.cpu_integer_rigid);
    }

    /// Copies `id`'s current [`RigidTrack`] (if any) for speculative rollback.
    #[inline]
    #[doc(hidden)] pub fn rigid_track(&self, id: NodeId) -> Option<RigidTrack> {
        self.rigid_tracks.get(&id).copied()
    }

    /// Restores `id`'s prior [`RigidTrack`] (removing any newly inserted entry when `None`).
    #[inline]
    #[doc(hidden)] pub fn restore_rigid_track(&mut self, id: NodeId, prev: Option<RigidTrack>) {
        match prev {
            Some(tr) => { self.rigid_tracks.insert(id, tr); }
            None => { self.rigid_tracks.remove(&id); }
        }
    }

    /// Keeps `id`'s recorded raw rigid position synced across `loop_step` fast-path scroll ticks
    /// that bypass `RuntimeCore::build`.
    #[inline]
    #[doc(hidden)] pub fn advance_rigid_raw(&mut self, id: NodeId, raw: [f32; 2]) {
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
    #[doc(hidden)] pub fn has_rigid_track(&self, id: NodeId) -> bool {
        self.rigid_tracks.contains_key(&id)
    }

    /// Whether `id` currently has an active moving or settling rigid-glide track on either axis.
    #[inline]
    #[doc(hidden)] pub fn has_active_rigid(&self, id: NodeId) -> bool {
        self.rigid_tracks
            .get(&id)
            .is_some_and(|tr| tr.phase[0] != RigidPhase::Rest || tr.phase[1] != RigidPhase::Rest)
    }

    /// Whether `id` currently has an active moving/settling rigid-glide track or a pending
    /// `snap_rigid` / `snap_rigid_x` / `snap_rigid_y` handoff waiting to be consumed on the next
    /// paint.
    #[inline]
    #[doc(hidden)] pub fn has_active_or_snapped_rigid(&self, id: NodeId) -> bool {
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
    #[doc(hidden)] pub fn has_any_active_rigid(&self) -> bool {
        self.rigid_tracks.values().any(|tr| {
            tr.snapped[0]
                || tr.snapped[1]
                || tr.phase[0] != RigidPhase::Rest
                || tr.phase[1] != RigidPhase::Rest
        })
    }

    /// Visits every node id with an active moving/settling rigid-glide track or a pending
    /// `snap_rigid` / `snap_rigid_x` / `snap_rigid_y` handoff.
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[inline]
    pub(crate) fn for_each_active_or_snapped_rigid(&self, mut f: impl FnMut(NodeId)) {
        for (&id, tr) in &self.rigid_tracks {
            if tr.snapped[0]
                || tr.snapped[1]
                || tr.phase[0] != RigidPhase::Rest
                || tr.phase[1] != RigidPhase::Rest
            {
                f(id);
            }
        }
    }

    /// Seeds a released moving track at `raw` when handing off an already-gliding retained layer
    /// into fresh fallback paint so it continues at exact continuous coordinates without jumping.
    #[inline]
    #[doc(hidden)] pub fn seed_moving_rigid(&mut self, id: NodeId, raw: [f32; 2]) {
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
        self.reserve_rigid_snapshot();
    }


}
