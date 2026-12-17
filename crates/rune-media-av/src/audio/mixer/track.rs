//! Lock-free per-track mixer controls ([`TrackHandle`]), track metadata ([`TrackId`],
//! [`TrackRole`], [`TrackConfig`]), and internal mixer slots.

use crate::audio::scrub::PcmWindowSource;
use std::f32::consts::FRAC_PI_2;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Maximum linear per-track or master gain (+12 dB).
pub(super) const MAX_LINEAR_GAIN: f32 = 4.0;

/// Unique monotonic identifier for a track registered in a
/// [`MultiTrackMixer`](super::MultiTrackMixer).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TrackId(pub u64);

impl TrackId {
    /// Wraps a raw numeric track identifier.
    #[must_use]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Returns the raw numeric track identifier.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for TrackId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "track#{}", self.0)
    }
}

/// Semantic role of a track in a multi-track editing timeline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TrackRole {
    /// Primary dialogue or camera/shot audio.
    #[default]
    Dialogue,
    /// Background music or score stem.
    Music,
    /// Sound effects or foley stem.
    Effects,
    /// Scratch or reference audio stem.
    Reference,
    /// Application-defined custom stem role.
    Custom(u32),
}

/// Initial configuration for a track added to [`MultiTrackMixer`](super::MultiTrackMixer).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackConfig {
    pub(super) role: TrackRole,
    pub(super) gain: f32,
    pub(super) pan: f32,
    pub(super) muted: bool,
    pub(super) solo: bool,
    pub(super) start_frame: u64,
}

impl Default for TrackConfig {
    fn default() -> Self {
        Self::new(TrackRole::Dialogue)
    }
}

impl TrackConfig {
    /// Creates a track configuration with unity gain (`1.0`), center pan (`0.0`), unmuted,
    /// unsoloed, starting at timeline frame `0`.
    #[must_use]
    pub const fn new(role: TrackRole) -> Self {
        Self {
            role,
            gain: 1.0,
            pan: 0.0,
            muted: false,
            solo: false,
            start_frame: 0,
        }
    }

    /// Sets initial linear gain (clamped to `0.0..=4.0`; non-finite values ignored).
    #[must_use]
    pub fn gain(mut self, gain: f32) -> Self {
        if gain.is_finite() {
            self.gain = gain.clamp(0.0, MAX_LINEAR_GAIN);
        }
        self
    }

    /// Sets initial stereo pan in `-1.0..=1.0` (`-1.0` left, `0.0` center, `+1.0` right).
    #[must_use]
    pub fn pan(mut self, pan: f32) -> Self {
        if pan.is_finite() {
            self.pan = pan.clamp(-1.0, 1.0);
        }
        self
    }

    /// Sets initial mute state.
    #[must_use]
    pub const fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    /// Sets initial solo state.
    #[must_use]
    pub const fn solo(mut self, solo: bool) -> Self {
        self.solo = solo;
        self
    }

    /// Sets the timeline frame offset where sample frame `0` of this track begins.
    #[must_use]
    pub const fn start_frame(mut self, frame: u64) -> Self {
        self.start_frame = frame;
        self
    }
}

/// Lock-free atomic control block shared between UI [`TrackHandle`]s and the audio render thread.
#[derive(Debug)]
pub(super) struct AtomicTrackControls {
    gain_bits: AtomicU32,
    pan_bits: AtomicU32,
    muted: AtomicBool,
    solo: AtomicBool,
    start_frame: AtomicU64,
}

impl AtomicTrackControls {
    pub(super) fn from_config(cfg: TrackConfig) -> Self {
        let gain = if cfg.gain.is_finite() {
            cfg.gain.clamp(0.0, MAX_LINEAR_GAIN)
        } else {
            1.0
        };
        let pan = if cfg.pan.is_finite() {
            cfg.pan.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        Self {
            gain_bits: AtomicU32::new(gain.to_bits()),
            pan_bits: AtomicU32::new(pan.to_bits()),
            muted: AtomicBool::new(cfg.muted),
            solo: AtomicBool::new(cfg.solo),
            start_frame: AtomicU64::new(cfg.start_frame),
        }
    }

    #[inline]
    pub(super) fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Acquire))
    }

    #[inline]
    pub(super) fn set_gain(&self, gain: f32) {
        if gain.is_finite() {
            self.gain_bits
                .store(gain.clamp(0.0, MAX_LINEAR_GAIN).to_bits(), Ordering::Release);
        }
    }

    #[inline]
    pub(super) fn pan(&self) -> f32 {
        f32::from_bits(self.pan_bits.load(Ordering::Acquire))
    }

    #[inline]
    pub(super) fn set_pan(&self, pan: f32) {
        if pan.is_finite() {
            self.pan_bits
                .store(pan.clamp(-1.0, 1.0).to_bits(), Ordering::Release);
        }
    }

    #[inline]
    pub(super) fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Acquire)
    }

    #[inline]
    pub(super) fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
    }

    #[inline]
    pub(super) fn is_solo(&self) -> bool {
        self.solo.load(Ordering::Acquire)
    }

    #[inline]
    pub(super) fn set_solo(&self, solo: bool) {
        self.solo.store(solo, Ordering::Release);
    }

    #[inline]
    pub(super) fn start_frame(&self) -> u64 {
        self.start_frame.load(Ordering::Acquire)
    }

    #[inline]
    pub(super) fn set_start_frame(&self, frame: u64) {
        self.start_frame.store(frame, Ordering::Release);
    }
}

/// Cheap, cloneable, lock-free control handle for a single track inside a
/// [`MultiTrackMixer`](super::MultiTrackMixer).
///
/// Every getter and setter uses atomic operations and never acquires the audio render mutex.
#[derive(Clone, Debug)]
pub struct TrackHandle {
    id: TrackId,
    role: TrackRole,
    controls: Arc<AtomicTrackControls>,
}

impl TrackHandle {
    pub(super) fn new(id: TrackId, role: TrackRole, controls: Arc<AtomicTrackControls>) -> Self {
        Self { id, role, controls }
    }

    /// Unique identifier of this track.
    #[must_use]
    pub const fn id(&self) -> TrackId {
        self.id
    }

    /// Semantic [`TrackRole`] of this track.
    #[must_use]
    pub const fn role(&self) -> TrackRole {
        self.role
    }

    /// Current linear gain (`0.0..=4.0`).
    #[must_use]
    pub fn gain(&self) -> f32 {
        self.controls.gain()
    }

    /// Updates linear gain lock-free (`0.0..=4.0`; non-finite values ignored).
    pub fn set_gain(&self, gain: f32) {
        self.controls.set_gain(gain);
    }

    /// Current stereo pan (`-1.0..=1.0`).
    #[must_use]
    pub fn pan(&self) -> f32 {
        self.controls.pan()
    }

    /// Updates stereo pan lock-free (`-1.0..=1.0`; non-finite values ignored).
    pub fn set_pan(&self, pan: f32) {
        self.controls.set_pan(pan);
    }

    /// Whether this track is muted.
    #[must_use]
    pub fn is_muted(&self) -> bool {
        self.controls.is_muted()
    }

    /// Updates mute state lock-free.
    pub fn set_muted(&self, muted: bool) {
        self.controls.set_muted(muted);
    }

    /// Whether this track is soloed.
    #[must_use]
    pub fn is_solo(&self) -> bool {
        self.controls.is_solo()
    }

    /// Updates solo state lock-free.
    pub fn set_solo(&self, solo: bool) {
        self.controls.set_solo(solo);
    }

    /// Timeline frame offset where frame `0` of this track begins.
    #[must_use]
    pub fn start_frame(&self) -> u64 {
        self.controls.start_frame()
    }

    /// Updates the timeline frame offset lock-free.
    pub fn set_start_frame(&self, frame: u64) {
        self.controls.set_start_frame(frame);
    }
}

pub(super) struct TrackSlot {
    pub(super) id: TrackId,
    pub(super) role: TrackRole,
    pub(super) source: Arc<dyn PcmWindowSource>,
    pub(super) controls: Arc<AtomicTrackControls>,
    /// Smoothed effective gain (used when `ramp_frames > 0`).
    pub(super) smoothed_gain: f32,
    pub(super) gain_initialized: bool,
}

impl TrackSlot {
    pub(super) fn new(
        id: TrackId,
        role: TrackRole,
        source: Arc<dyn PcmWindowSource>,
        controls: Arc<AtomicTrackControls>,
    ) -> Self {
        Self {
            id,
            role,
            source,
            controls,
            smoothed_gain: 0.0,
            gain_initialized: false,
        }
    }

    pub(super) fn handle(&self) -> TrackHandle {
        TrackHandle::new(self.id, self.role, self.controls.clone())
    }
}

/// Computes `(left_gain, right_gain)` for a stereo balance pan law with exact unity (`1.0, 1.0`)
/// at center (`pan == 0.0`), `(1.0, 0.0)` at hard left (`-1.0`), and `(0.0, 1.0)` at hard right
/// (`+1.0`).
#[inline]
pub(super) fn stereo_pan_gains(pan: f32) -> (f32, f32) {
    let p = if pan.is_finite() {
        pan.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    if p == 0.0 {
        (1.0, 1.0)
    } else if p < 0.0 {
        (1.0, ((1.0 + p) * FRAC_PI_2).sin())
    } else {
        (((1.0 - p) * FRAC_PI_2).sin(), 1.0)
    }
}