//! Renderer-agnostic interactive playback controls and timeline cursor for animated vector
//! graphics (such as monochrome SMIL SVG icons).
//!
//! Composes cleanly with [`AnimRate`](crate::AnimRate): [`AnimPlayback`] declares how a clip
//! plays, pauses, loops, reverses, restarts, or seeks to an explicit progress/timestamp, while
//! [`PlaybackClock`] advances per-instance clip time continuously across mid-flight transitions.

use std::hash::{Hash, Hasher};

/// How clock-driven playback repeats at clip boundaries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AnimLoop {
    /// Play once to the target endpoint (`duration` when forward, `0.0` when reversed) and hold.
    #[default]
    Once,
    /// Repeat continuously, wrapping modulo `duration` in either direction.
    Loop,
    /// Alternate forward and reverse continuously (`0 -> duration -> 0 -> ...`).
    PingPong,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PlaybackMode {
    /// Default clip behavior: indefinite clips run lockstep on the runtime clock until paused or
    /// switched to another playback mode (then resume continuously from the current position);
    /// finite clips run once from mount time; reduced motion holds the resting `t = 0` pose.
    Auto,
    /// Clock-driven playback at `speed` under `loop_mode`.
    Play,
    /// Hold the current playback position (or `0.0` if never started).
    Pause,
    /// Hold at an explicit normalized progress in `0.0..=1.0` of clip duration.
    Progress(f32),
    /// Hold at an explicit timestamp in seconds (`>= 0.0`).
    Seconds(f32),
}

impl PlaybackMode {
    #[inline]
    const fn disc(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::Play => 1,
            Self::Pause => 2,
            Self::Progress(_) => 3,
            Self::Seconds(_) => 4,
        }
    }

    #[inline]
    const fn payload_bits(self) -> u32 {
        match self {
            Self::Progress(v) | Self::Seconds(v) => v.to_bits(),
            Self::Auto | Self::Play | Self::Pause => 0,
        }
    }
}

/// Application-controlled playback configuration for an animated vector clip (such as a
/// monochrome SMIL SVG icon).
///
/// Value-semantic, `Copy`, `const`-constructible, and zero-cost when left at [`Self::AUTO`]
/// (the default). Compose with [`AnimRate`](crate::AnimRate) to control sampling frequency and
/// with `El::live_icon_progress` for 120 Hz zero-rebuild scrubbing via `Live<f32>`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnimPlayback {
    mode: PlaybackMode,
    speed: f32,
    loop_mode: Option<AnimLoop>,
    restart_token: u64,
    reduced_motion_snap: bool,
}

#[inline]
const fn norm_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

#[inline]
const fn norm_progress(p: f32) -> f32 {
    if !p.is_finite() {
        if p.is_sign_positive() && !p.is_nan() { 1.0 } else { 0.0 }
    } else if p <= 0.0 {
        0.0
    } else if p >= 1.0 {
        1.0
    } else {
        p
    }
}

#[inline]
const fn norm_seconds(s: f32) -> f32 {
    if s.is_finite() && s > 0.0 { s } else { 0.0 }
}

#[inline]
const fn norm_speed(speed: f32) -> f32 {
    if speed.is_finite() { norm_zero(speed) } else { 1.0 }
}

impl AnimPlayback {
    /// Default automatic playback: indefinite clips run lockstep on the runtime clock (resuming
    /// continuously from the current position after pausing or switching modes), finite clips run
    /// once from mount time, and reduced motion holds `t = 0`.
    pub const AUTO: Self = Self {
        mode: PlaybackMode::Auto,
        speed: 1.0,
        loop_mode: None,
        restart_token: 0,
        reduced_motion_snap: false,
    };

    /// Play forward at `1.0x` speed using the clip's natural loop behavior (`Loop` for
    /// indefinite clips, `Once` for finite clips).
    #[inline]
    pub const fn play() -> Self {
        Self { mode: PlaybackMode::Play, ..Self::AUTO }
    }

    /// Pause playback, holding the current sample position (including the unwrapped timestamp of an
    /// indefinite clip in [`Self::AUTO`], or `0.0` if newly mounted).
    #[inline]
    pub const fn paused() -> Self {
        Self { mode: PlaybackMode::Pause, ..Self::AUTO }
    }

    /// Hold the animation at normalized `progress` in `0.0..=1.0` of the clip's duration.
    /// Honored even under reduced motion.
    #[inline]
    pub const fn progress(progress: f32) -> Self {
        Self { mode: PlaybackMode::Progress(norm_progress(progress)), ..Self::AUTO }
    }

    /// Hold the animation at an explicit timestamp `seconds` (`>= 0.0`).
    /// Honored even under reduced motion.
    #[inline]
    pub const fn seconds(seconds: f32) -> Self {
        Self { mode: PlaybackMode::Seconds(norm_seconds(seconds)), ..Self::AUTO }
    }

    /// Toggle between playing and paused while preserving speed, loop mode, restart token, and
    /// reduced-motion settings.
    #[inline]
    pub const fn playing(mut self, playing: bool) -> Self {
        self.mode = if playing { PlaybackMode::Play } else { PlaybackMode::Pause };
        self
    }

    /// Playback speed multiplier (default `1.0`). Negative values play in reverse; `0.0` holds
    /// the current frame; non-finite values fall back to `1.0`.
    #[inline]
    pub const fn speed(mut self, speed: f32) -> Self {
        self.speed = norm_speed(speed);
        if matches!(self.mode, PlaybackMode::Auto) {
            self.mode = PlaybackMode::Play;
        }
        self
    }

    /// Play in reverse at the current speed magnitude (or `-1.0` if speed was `0.0`).
    #[inline]
    pub const fn reverse(mut self) -> Self {
        let mag = if self.speed == 0.0 { 1.0 } else if self.speed < 0.0 { -self.speed } else { self.speed };
        self.speed = -mag;
        if matches!(self.mode, PlaybackMode::Auto) {
            self.mode = PlaybackMode::Play;
        }
        self
    }

    /// Set playback direction: `true` plays in reverse (negative speed), `false` plays forward
    /// (positive speed), preserving speed magnitude.
    #[inline]
    pub const fn reversed(mut self, reversed: bool) -> Self {
        let mag = if self.speed == 0.0 {
            if reversed { 1.0 } else { 0.0 }
        } else if self.speed < 0.0 {
            -self.speed
        } else {
            self.speed
        };
        self.speed = if reversed { -mag } else { mag };
        if matches!(self.mode, PlaybackMode::Auto) {
            self.mode = PlaybackMode::Play;
        }
        self
    }

    /// Override how clock-driven playback behaves at clip boundaries.
    #[inline]
    pub const fn loop_mode(mut self, mode: AnimLoop) -> Self {
        self.loop_mode = Some(mode);
        if matches!(self.mode, PlaybackMode::Auto) {
            self.mode = PlaybackMode::Play;
        }
        self
    }

    /// Play once to the target endpoint and hold ([`AnimLoop::Once`]).
    #[inline]
    pub const fn once(self) -> Self {
        self.loop_mode(AnimLoop::Once)
    }

    /// Repeat continuously ([`AnimLoop::Loop`]).
    #[inline]
    pub const fn looping(self) -> Self {
        self.loop_mode(AnimLoop::Loop)
    }

    /// Alternate forward and reverse continuously ([`AnimLoop::PingPong`]).
    #[inline]
    pub const fn ping_pong(self) -> Self {
        self.loop_mode(AnimLoop::PingPong)
    }

    /// Restart token: whenever `token` changes from the previous frame, playback resets to its
    /// starting endpoint (`0.0` when forward, `duration` when reversed) without remounting.
    #[inline]
    pub const fn restart(mut self, token: u64) -> Self {
        self.restart_token = token;
        if matches!(self.mode, PlaybackMode::Auto) {
            self.mode = PlaybackMode::Play;
        }
        self
    }

    /// Under reduced motion, snap one-shot state-change playback ([`AnimLoop::Once`]) to its
    /// target endpoint (`duration` when forward, `0.0` when reversed) instead of holding `0.0`.
    /// Decorative animations leave this `false` (the default) so reduced motion keeps the
    /// resting `t = 0` pose. Explicit progress/seconds seeks are always honored.
    #[inline]
    pub const fn snap_on_reduced_motion(mut self, snap: bool) -> Self {
        self.reduced_motion_snap = snap;
        self
    }

    /// True when using default automatic SMIL playback.
    #[inline]
    pub const fn is_auto(self) -> bool {
        matches!(self.mode, PlaybackMode::Auto)
    }

    /// True when clock-driven playback is active (not paused, auto, or explicitly seeked).
    #[inline]
    pub const fn is_playing(self) -> bool {
        matches!(self.mode, PlaybackMode::Play)
    }

    /// True when explicitly paused.
    #[inline]
    pub const fn is_paused(self) -> bool {
        matches!(self.mode, PlaybackMode::Pause)
    }

    /// True when holding an explicit normalized progress or timestamp.
    #[inline]
    pub const fn is_explicit_seek(self) -> bool {
        matches!(self.mode, PlaybackMode::Progress(_) | PlaybackMode::Seconds(_))
    }

    /// Configured signed speed multiplier.
    #[inline]
    pub const fn speed_factor(self) -> f32 {
        self.speed
    }

    /// Explicitly configured loop mode, or `None` to follow the clip's natural loop behavior.
    #[inline]
    pub const fn configured_loop_mode(self) -> Option<AnimLoop> {
        self.loop_mode
    }

    /// Effective loop mode for a clip whose tracks are `is_indefinite`.
    #[inline]
    pub const fn resolve_loop(self, is_indefinite: bool) -> AnimLoop {
        match self.loop_mode {
            Some(mode) => mode,
            None if is_indefinite => AnimLoop::Loop,
            None => AnimLoop::Once,
        }
    }

    /// Restart token set via [`Self::restart`].
    #[inline]
    pub const fn restart_token(self) -> u64 {
        self.restart_token
    }

    /// Whether one-shot playback snaps to its target endpoint under reduced motion.
    #[inline]
    pub const fn snaps_on_reduced_motion(self) -> bool {
        self.reduced_motion_snap
    }

    /// Explicit normalized progress if constructed with [`Self::progress`].
    #[inline]
    pub const fn explicit_progress(self) -> Option<f32> {
        match self.mode {
            PlaybackMode::Progress(p) => Some(p),
            _ => None,
        }
    }

    /// Explicit timestamp in seconds if constructed with [`Self::seconds`].
    #[inline]
    pub const fn explicit_seconds(self) -> Option<f32> {
        match self.mode {
            PlaybackMode::Seconds(s) => Some(s),
            _ => None,
        }
    }
}

impl Default for AnimPlayback {
    #[inline]
    fn default() -> Self {
        Self::AUTO
    }
}

impl Eq for AnimPlayback {}

impl Hash for AnimPlayback {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.mode.disc().hash(state);
        self.mode.payload_bits().hash(state);
        self.speed.to_bits().hash(state);
        self.loop_mode.hash(state);
        self.restart_token.hash(state);
        self.reduced_motion_snap.hash(state);
    }
}

/// Output of sampling a [`PlaybackClock`] at a runtime timestamp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackSample {
    /// Sample timestamp in seconds within the clip (`>= 0.0`).
    pub sample_t: f64,
    /// True while the playback cursor is advancing over time (requires future frames or timer wakes).
    pub advancing: bool,
    /// Effective signed playback rate `d(sample_t) / d(runtime_t)` (`0.0` when not advancing).
    pub velocity: f64,
    /// True when sampling an explicit end boundary (`Progress(1.0)`, finished forward `Once`,
    /// `PingPong` apex, or reverse `Loop` start at `duration`), so indefinite tracks evaluate
    /// their final keyframe instead of wrapping to `0.0`.
    pub hold_end: bool,
}

/// Per-instance playback cursor advancing a clip of known duration under [`AnimPlayback`].
///
/// Pure and renderer-agnostic: preserves clip time across mid-flight play, pause, speed, and
/// reverse transitions without jumping or remounting.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlaybackClock {
    clip_t: f64,
    ping_reverse_leg: bool,
    /// True while `clip_t` holds an unwrapped indefinite-`Auto` timestamp (not wrapped modulo
    /// `duration`), so `Pause` preserves multi-track phases without setting `hold_end`.
    unwrapped_auto: bool,
    /// True after entering a non-`Auto` mode so returning to indefinite `Auto` resumes continuously
    /// from `clip_t` instead of jumping back to the runtime clock.
    auto_detached: bool,
    last_t: f64,
    last_restart: u64,
    last_playback: AnimPlayback,
    initialized: bool,
}

impl PlaybackClock {
    /// Creates an uninitialized playback cursor.
    #[inline]
    pub const fn new() -> Self {
        Self {
            clip_t: 0.0,
            ping_reverse_leg: false,
            unwrapped_auto: false,
            auto_detached: false,
            last_t: 0.0,
            last_restart: 0,
            last_playback: AnimPlayback::AUTO,
            initialized: false,
        }
    }

    /// Current clip time in seconds.
    #[inline]
    pub const fn position(&self) -> f64 {
        self.clip_t
    }

    /// Pure lookahead evaluation at runtime timestamp `now` without mutating `self`.
    #[inline]
    pub fn peek(
        &self,
        playback: AnimPlayback,
        duration: f64,
        is_indefinite: bool,
        now: f64,
        reduced_motion: bool,
    ) -> PlaybackSample {
        let mut copy = *self;
        copy.advance(playback, duration, is_indefinite, now, reduced_motion)
    }

    /// Whether playback will still advance after runtime timestamp `now`.
    #[inline]
    pub fn is_live(
        &self,
        playback: AnimPlayback,
        duration: f64,
        is_indefinite: bool,
        now: f64,
        reduced_motion: bool,
    ) -> bool {
        self.peek(playback, duration, is_indefinite, now, reduced_motion).advancing
    }

    /// Advances the playback cursor to runtime timestamp `now` under `playback` and returns the
    /// resulting sample time, advancing status, and effective velocity.
    pub fn advance(
        &mut self,
        playback: AnimPlayback,
        duration: f64,
        is_indefinite: bool,
        now: f64,
        reduced_motion: bool,
    ) -> PlaybackSample {
        let dur = if duration.is_finite() && duration > 0.0 { duration } else { 0.0 };
        let now = if now.is_finite() { now } else { self.last_t };

        // Explicit seek overrides position immediately (honored even under reduced motion).
        match playback.mode {
            PlaybackMode::Progress(p) => {
                let sample_t = (p as f64) * dur;
                self.clip_t = sample_t;
                self.ping_reverse_leg = false;
                self.unwrapped_auto = false;
                self.auto_detached = true;
                self.last_t = now;
                self.last_restart = playback.restart_token;
                self.last_playback = playback;
                self.initialized = true;
                return PlaybackSample {
                    sample_t,
                    advancing: false,
                    velocity: 0.0,
                    hold_end: p >= 1.0 && dur > 0.0,
                };
            }
            PlaybackMode::Seconds(s) => {
                let sample_t = s as f64;
                self.clip_t = sample_t;
                self.ping_reverse_leg = false;
                self.unwrapped_auto = false;
                self.auto_detached = true;
                self.last_t = now;
                self.last_restart = playback.restart_token;
                self.last_playback = playback;
                self.initialized = true;
                return PlaybackSample {
                    sample_t,
                    advancing: false,
                    velocity: 0.0,
                    hold_end: dur > 0.0 && (sample_t - dur).abs() <= 1e-9,
                };
            }
            PlaybackMode::Auto | PlaybackMode::Play | PlaybackMode::Pause => {}
        }

        // Catch up elapsed time under the previous playback configuration before applying a
        // mid-flight transition (e.g. Play -> Pause or forward -> reverse), unless restarting.
        let restarting = self.initialized && playback.restart_token != self.last_restart;
        if self.initialized && !restarting && playback != self.last_playback && now > self.last_t {
            let prev = self.last_playback;
            self.step_steady(prev, dur, is_indefinite, now, reduced_motion);
        }

        if restarting {
            self.last_restart = playback.restart_token;
            self.last_t = now;
            self.ping_reverse_leg = false;
            self.unwrapped_auto = false;
            self.clip_t = if playback.speed < 0.0 { dur } else { 0.0 };
        }

        let sample = self.step_steady(playback, dur, is_indefinite, now, reduced_motion);
        self.last_playback = playback;
        sample
    }

    fn step_steady(
        &mut self,
        playback: AnimPlayback,
        dur: f64,
        is_indefinite: bool,
        now: f64,
        reduced_motion: bool,
    ) -> PlaybackSample {
        match playback.mode {
            PlaybackMode::Auto => {
                if reduced_motion {
                    self.clip_t = 0.0;
                    self.ping_reverse_leg = false;
                    self.unwrapped_auto = false;
                    self.auto_detached = false;
                    self.last_t = now;
                    self.last_restart = playback.restart_token;
                    self.initialized = true;
                    return PlaybackSample { sample_t: 0.0, advancing: false, velocity: 0.0, hold_end: false };
                }
                if is_indefinite {
                    // Keep indefinite `Auto` timestamps unwrapped in `clip_t` because overall clip
                    // `duration` need not be a common period of all tracks; resume continuously
                    // from `clip_t` once a non-`Auto` mode has detached from the runtime clock.
                    let sample_t = if self.initialized && self.auto_detached {
                        let dt = (now - self.last_t).max(0.0);
                        let next = self.clip_t + dt;
                        if next.is_finite() { next.max(0.0) } else { self.clip_t.max(0.0) }
                    } else {
                        self.auto_detached = false;
                        now.max(0.0)
                    };
                    self.clip_t = sample_t;
                    self.ping_reverse_leg = false;
                    self.unwrapped_auto = true;
                    self.last_t = now;
                    self.last_restart = playback.restart_token;
                    self.initialized = true;
                    return PlaybackSample { sample_t, advancing: true, velocity: 1.0, hold_end: false };
                }
                self.unwrapped_auto = false;
                self.auto_detached = false;
                if !self.initialized {
                    self.clip_t = 0.0;
                    self.ping_reverse_leg = false;
                    self.last_t = now;
                    self.last_restart = playback.restart_token;
                    self.initialized = true;
                } else {
                    let dt = (now - self.last_t).max(0.0);
                    let next = self.clip_t + dt;
                    self.clip_t = if next.is_finite() { next.max(0.0) } else { dur };
                    self.last_t = now;
                }
                let advancing = dur > 0.0 && self.clip_t < dur;
                PlaybackSample {
                    sample_t: self.clip_t,
                    advancing,
                    velocity: if advancing { 1.0 } else { 0.0 },
                    hold_end: false,
                }
            }
            PlaybackMode::Pause => {
                if !self.initialized {
                    self.clip_t = 0.0;
                    self.ping_reverse_leg = false;
                    self.unwrapped_auto = false;
                    self.last_restart = playback.restart_token;
                    self.initialized = true;
                }
                self.auto_detached = true;
                self.last_t = now;
                PlaybackSample {
                    sample_t: self.clip_t,
                    advancing: false,
                    velocity: 0.0,
                    hold_end: !self.unwrapped_auto && dur > 0.0 && (self.clip_t - dur).abs() <= 1e-9,
                }
            }
            PlaybackMode::Play => {
                let loop_mode = playback.resolve_loop(is_indefinite);
                let speed = playback.speed as f64;
                self.auto_detached = true;
                if reduced_motion {
                    let sample_t = if playback.reduced_motion_snap && loop_mode == AnimLoop::Once && speed != 0.0 {
                        if speed > 0.0 { dur } else { 0.0 }
                    } else {
                        0.0
                    };
                    self.clip_t = sample_t;
                    self.ping_reverse_leg = false;
                    self.unwrapped_auto = false;
                    self.last_t = now;
                    self.last_restart = playback.restart_token;
                    self.initialized = true;
                    return PlaybackSample {
                        sample_t,
                        advancing: false,
                        velocity: 0.0,
                        hold_end: dur > 0.0 && (sample_t - dur).abs() <= 1e-9,
                    };
                }
                if !self.initialized {
                    self.clip_t = if speed < 0.0 { dur } else { 0.0 };
                    self.ping_reverse_leg = false;
                    self.unwrapped_auto = false;
                    self.last_t = now;
                    self.last_restart = playback.restart_token;
                    self.initialized = true;
                } else if self.unwrapped_auto {
                    self.clip_t = if dur > 0.0 { self.clip_t.rem_euclid(dur) } else { 0.0 };
                    self.unwrapped_auto = false;
                }
                if speed == 0.0 || dur <= 0.0 {
                    self.last_t = now;
                    let clamped = self.clip_t.clamp(0.0, dur);
                    self.clip_t = clamped;
                    return PlaybackSample {
                        sample_t: clamped,
                        advancing: false,
                        velocity: 0.0,
                        hold_end: dur > 0.0 && (clamped - dur).abs() <= 1e-9,
                    };
                }
                let dt = (now - self.last_t).max(0.0);
                self.last_t = now;
                match loop_mode {
                    AnimLoop::Once => {
                        let next = self.clip_t + dt * speed;
                        if speed > 0.0 {
                            if next >= dur {
                                self.clip_t = dur;
                                PlaybackSample { sample_t: dur, advancing: false, velocity: 0.0, hold_end: true }
                            } else {
                                self.clip_t = next.max(0.0);
                                PlaybackSample { sample_t: self.clip_t, advancing: true, velocity: speed, hold_end: false }
                            }
                        } else if next <= 0.0 {
                            self.clip_t = 0.0;
                            PlaybackSample { sample_t: 0.0, advancing: false, velocity: 0.0, hold_end: false }
                        } else {
                            let clamped = next.min(dur);
                            self.clip_t = clamped;
                            PlaybackSample {
                                sample_t: clamped,
                                advancing: true,
                                velocity: speed,
                                hold_end: (clamped - dur).abs() <= 1e-9,
                            }
                        }
                    }
                    AnimLoop::Loop => {
                        let raw = self.clip_t + dt * speed;
                        let hold_start_end = dt == 0.0 && (raw - dur).abs() <= 1e-9 && speed < 0.0;
                        let wrapped = if hold_start_end {
                            dur
                        } else if raw.is_finite() {
                            raw.rem_euclid(dur)
                        } else if self.clip_t.is_finite() {
                            self.clip_t.rem_euclid(dur)
                        } else if speed < 0.0 {
                            dur
                        } else {
                            0.0
                        };
                        self.clip_t = wrapped;
                        PlaybackSample {
                            sample_t: wrapped,
                            advancing: true,
                            velocity: speed,
                            hold_end: hold_start_end,
                        }
                    }
                    AnimLoop::PingPong => {
                        let period = 2.0 * dur;
                        let clamped = self.clip_t.clamp(0.0, dur);
                        let (sample_t, rev_leg, velocity) = if !period.is_finite() {
                            let step = dt * speed;
                            if !step.is_finite() {
                                (clamped, self.ping_reverse_leg, if self.ping_reverse_leg { -speed } else { speed })
                            } else {
                                let (mut leg0, mut off0) =
                                    if self.ping_reverse_leg { (1.0_f64, dur - clamped) } else { (0.0_f64, clamped) };
                                if off0 >= dur {
                                    off0 = 0.0;
                                    leg0 += 1.0;
                                }
                                let direct = off0 + step;
                                let (rem, q) = if direct.is_finite() && (0.0..dur).contains(&direct) {
                                    (direct, leg0)
                                } else {
                                    let mut dq = (step / dur).floor();
                                    if step < 0.0 && dq == 0.0 {
                                        dq = -1.0;
                                    }
                                    let mut drem = step.rem_euclid(dur);
                                    if drem >= dur {
                                        drem = 0.0;
                                        dq += 1.0;
                                    }
                                    let mut rem = off0 + drem;
                                    let mut carry = 0.0_f64;
                                    if !rem.is_finite() || rem >= dur {
                                        rem = (off0 - (dur - drem)).clamp(0.0, dur);
                                        carry = 1.0;
                                    }
                                    (rem, leg0 + dq + carry)
                                };
                                let odd = q.is_finite() && q.rem_euclid(2.0) >= 1.0;
                                if !odd {
                                    let v = if ((rem - dur).abs() <= 1e-9 && speed > 0.0)
                                        || (rem <= 1e-9 && speed < 0.0)
                                    {
                                        -speed
                                    } else {
                                        speed
                                    };
                                    (rem, false, v)
                                } else if rem == 0.0 && speed < 0.0 {
                                    (dur, false, speed)
                                } else {
                                    ((dur - rem).clamp(0.0, dur), true, -speed)
                                }
                            }
                        } else {
                            let phase = if self.ping_reverse_leg { period - clamped } else { clamped };
                            let raw = phase + dt * speed;
                            let next_phase = if raw.is_finite() {
                                raw.rem_euclid(period)
                            } else {
                                phase.rem_euclid(period)
                            };
                            if next_phase <= dur {
                                let v = if ((next_phase - dur).abs() <= 1e-9 && speed > 0.0)
                                    || (next_phase <= 1e-9 && speed < 0.0)
                                {
                                    -speed
                                } else {
                                    speed
                                };
                                (next_phase, false, v)
                            } else {
                                ((period - next_phase).clamp(0.0, dur), true, -speed)
                            }
                        };
                        self.clip_t = sample_t;
                        self.ping_reverse_leg = rev_leg;
                        PlaybackSample {
                            sample_t,
                            advancing: true,
                            velocity,
                            hold_end: (sample_t - dur).abs() <= 1e-9,
                        }
                    }
                }
            }
            PlaybackMode::Progress(_) | PlaybackMode::Seconds(_) => {
                self.last_t = now;
                PlaybackSample {
                    sample_t: self.clip_t,
                    advancing: false,
                    velocity: 0.0,
                    hold_end: dur > 0.0 && (self.clip_t - dur).abs() <= 1e-9,
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "playback_tests.rs"]
mod tests;
