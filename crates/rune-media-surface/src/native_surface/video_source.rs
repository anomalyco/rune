//! Type-erased video source contract and pure POD types shared between [`NativeSurface`] and
//! playback backends (such as `video::Shared`) without upward dependencies or orphan impls.

use super::NativeSurface;
use rune_core::time::Instant;
use std::sync::Arc;
use std::time::Duration;

/// A playing clip whose next picture is due sooner than this (seconds) draws every refresh;
/// later, the window sleeps until then.
#[doc(hidden)]
pub const WAKE_MIN: f64 = 0.002;

/// Playback state. Video reports it as of the last frame that drew it; audio as of its last
/// tick or edit.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlayerState {
    /// Opening the source (and, for video, decoding its first frame).
    Loading,
    /// Loaded and paused.
    Ready,
    Playing,
    /// Reached the end without looping. `play` starts again from the beginning.
    Ended,
    Failed(String),
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
}

/// The clock a pull samples: a window's next presentation, or a headless run's virtual time.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum Clock {
    Display(Instant),
    Virtual(f64),
}

/// What one pull tells the runtime.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pulled {
    /// Keep drawing frames: playing, or waiting on a seek.
    pub active: bool,
    /// Changes when state, duration or size change, so views reading them re-run.
    pub generation: u64,
    /// While active: no frame is needed before this, when the next picture is due. None asks
    /// for every refresh.
    pub due: Option<Instant>,
    /// Wall time spent opening or decoding a virtual-clock frame during this pull.
    /// Always `Duration::ZERO` on live display-clock pulls and cached frames.
    pub decode: Duration,
}

/// What `--tree` reports for a media element.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub kind: Kind,
    pub state: PlayerState,
    pub time: f64,
    pub duration: Option<f64>,
    pub size: Option<(u32, u32)>,
    pub rate: f32,
    pub looping: bool,
    pub muted: bool,
}

/// Folds one drawn video's `generation` into a frame's signature, which changes, re-running
/// views, only when some video's state does. Order-free, so paint order doesn't count.
#[doc(hidden)]
pub fn fold(signature: u64, generation: u64, key: usize) -> u64 {
    signature.wrapping_add(
        (generation ^ (key as u64).rotate_left(32))
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .rotate_left(31),
    )
}

/// Type-erased video source attached to a [`NativeSurface`].
#[doc(hidden)]
pub trait SurfaceVideoSource: std::any::Any + Send + Sync + 'static {
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync);
    fn pull(
        self: Arc<Self>,
        surface: &NativeSurface,
        clock: Clock,
        wake: &Arc<rune_core::live::Wake>,
        drawn_px: Option<(u32, u32)>,
    ) -> Pulled;
    fn fold_unpulled(&self, signature: u64, surface_key: usize) -> u64;
    fn snapshot(&self) -> Snapshot;
    #[cfg(target_os = "linux")]
    fn note_surface_submitted(&self, frame_id: u64);
}

impl NativeSurface {
    /// Returns the attached type-erased video source, if any.
    #[doc(hidden)]
    pub fn video(&self) -> Option<Arc<dyn SurfaceVideoSource>> {
        self.video_source()
    }

    /// Pull this frame's picture from the surface's video, if it has one.
    /// `drawn_px` is the surface's drawn pixel size `(width, height)` when known, allowing
    /// virtual-clock decodes to scale down to the drawn size instead of full natural resolution.
    #[doc(hidden)]
    pub fn pull_video(
        &self,
        clock: Clock,
        wake: &Arc<rune_core::live::Wake>,
        drawn_px: Option<(u32, u32)>,
    ) -> Option<Pulled> {
        Some(self.video_source()?.pull(self, clock, wake, drawn_px))
    }

    /// [`fold`] for an element that isn't pulled this frame (out of sight, transparent): what it
    /// last heard, without pulling a frame. Nothing for a surface with no video.
    #[doc(hidden)]
    pub fn fold_unpulled_video(&self, signature: u64) -> u64 {
        match self.video_source() {
            Some(video) => video.fold_unpulled(signature, self.key()),
            None => signature,
        }
    }

    /// Snapshot of the attached video source's playback state, for `--tree` inspection.
    #[doc(hidden)]
    pub fn video_snapshot(&self) -> Option<Snapshot> {
        Some(self.video_source()?.snapshot())
    }

    /// Bumps this surface's monotonic revision and notifies its waker when attached
    /// post-processing state changes without pushing a new decoded frame.
    #[doc(hidden)]
    pub fn bump_revision(&self) {
        let wake = {
            let mut s = self.state();
            s.revision = super::next_revision();
            s.waker.clone()
        };
        if let Some(wake) = wake {
            wake();
        }
    }
}
