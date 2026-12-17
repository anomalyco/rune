//! Off-UI-thread streaming waveform mipmap builder ([`WaveformBuilder`], [`WaveformJob`]) with
//! [`WakerSlot`] progress notifications, cancellation, and `wasm32` inline completion.

use super::{WaveformConfig, WaveformError, WaveformMipmap, build_pyramid_streaming};
use crate::audio::scrub::{PcmWindowSource, validate_pcm_format};
use crate::lock::lock;
use crate::video::WakerSlot;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Condvar;
use std::sync::{Arc, Mutex};

/// Progress snapshot reported by a running [`WaveformJob`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaveformProgress {
    /// PCM frames streamed and folded so far.
    pub processed_frames: u64,
    /// Total PCM frames reported by the source.
    pub total_frames: u64,
}

impl WaveformProgress {
    /// Completion fraction in `0.0..=1.0` (`1.0` for empty sources).
    #[must_use]
    pub fn fraction(self) -> f32 {
        if self.total_frames == 0 {
            1.0
        } else {
            ((self.processed_frames as f64) / (self.total_frames as f64)).clamp(0.0, 1.0) as f32
        }
    }
}

/// Lifecycle state of an off-thread [`WaveformJob`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WaveformState {
    /// Streaming PCM chunks and building mipmap levels on a background worker.
    Running,
    /// Completed cleanly; [`WaveformJob::mipmap`] returns `Some(...)`.
    Ready,
    /// Cancelled via [`WaveformJob::cancel`].
    Cancelled,
    /// Failed while reading from the source.
    Failed(String),
}

enum JobOutcome {
    Pending,
    Ready(WaveformMipmap),
    Cancelled,
    Failed(WaveformError),
}

struct JobShared {
    total_frames: u64,
    processed_frames: AtomicU64,
    cancelled: AtomicBool,
    handles: AtomicUsize,
    wake_generation: AtomicU64,
    waker: WakerSlot,
    outcome: Mutex<JobOutcome>,
    #[cfg(not(target_arch = "wasm32"))]
    condvar: Condvar,
}

/// Builder launching an off-UI-thread [`WaveformJob`] for any [`PcmWindowSource`].
pub struct WaveformBuilder {
    source: Arc<dyn PcmWindowSource>,
    config: WaveformConfig,
    waker: Option<rune_core::Waker>,
}

impl fmt::Debug for WaveformBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaveformBuilder")
            .field("sample_rate", &self.source.sample_rate())
            .field("channels", &self.source.channels())
            .field("total_frames", &self.source.total_frames())
            .field("config", &self.config)
            .field("waker", &self.waker.is_some())
            .finish()
    }
}

impl WaveformBuilder {
    /// Starts configuring an off-thread waveform mipmap build for `source`.
    #[must_use]
    pub fn new(source: Arc<dyn PcmWindowSource>) -> Self {
        Self {
            source,
            config: WaveformConfig::new(),
            waker: None,
        }
    }

    /// Sets the [`WaveformConfig`] (base bin size, level cap, chunk size, beat detection).
    #[must_use]
    pub fn config(mut self, config: WaveformConfig) -> Self {
        self.config = config;
        self
    }

    /// Installs a waker notified as progress advances and when the mipmap completes or fails.
    #[must_use]
    pub fn waker(mut self, waker: rune_core::Waker) -> Self {
        self.waker = Some(waker);
        self
    }

    /// Validates the source format and starts streaming waveform extraction off the UI thread (or
    /// completes inline on `wasm32`).
    pub fn start(self) -> Result<WaveformJob, WaveformError> {
        validate_pcm_format(self.source.sample_rate(), self.source.channels())
            .map_err(|e| WaveformError::InvalidFormat(e.to_string()))?;

        let shared = Arc::new(JobShared {
            total_frames: self.source.total_frames(),
            processed_frames: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
            handles: AtomicUsize::new(1),
            wake_generation: AtomicU64::new(0),
            waker: WakerSlot::default(),
            outcome: Mutex::new(JobOutcome::Pending),
            #[cfg(not(target_arch = "wasm32"))]
            condvar: Condvar::new(),
        });
        if let Some(w) = self.waker {
            shared.waker.set(w);
        }

        let source = self.source;
        let config = self.config;
        let worker_shared = shared.clone();

        #[cfg(not(target_arch = "wasm32"))]
        {
            let spawn_res = std::thread::Builder::new()
                .name("rune-waveform-mipmap".into())
                .spawn(move || run_job(&source, config, &worker_shared));
            if let Err(err) = spawn_res {
                return Err(WaveformError::Source(
                    crate::audio::scrub::ScrubError::Source(format!(
                        "failed to spawn waveform mipmap worker thread: {err}"
                    )),
                ));
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            run_job(&source, config, &worker_shared);
        }

        Ok(WaveformJob { shared })
    }
}

fn run_job(source: &Arc<dyn PcmWindowSource>, config: WaveformConfig, shared: &JobShared) {
    let result = build_pyramid_streaming(
        source.as_ref(),
        config,
        Some(&shared.cancelled),
        |processed, _total| {
            shared.processed_frames.store(processed, Ordering::Release);
            let g = shared
                .wake_generation
                .fetch_add(1, Ordering::AcqRel)
                .wrapping_add(1)
                .max(1);
            shared.waker.tell(g);
        },
    );

    {
        let mut out = lock(&shared.outcome);
        *out = match result {
            Ok(mipmap) => JobOutcome::Ready(mipmap),
            Err(WaveformError::Cancelled) => JobOutcome::Cancelled,
            Err(err) => JobOutcome::Failed(err),
        };
    }
    #[cfg(not(target_arch = "wasm32"))]
    shared.condvar.notify_all();
    let g = shared
        .wake_generation
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1)
        .max(1);
    shared.waker.tell(g);
}

/// Cheap, cloneable handle to an off-UI-thread waveform mipmap build.
///
/// Dropping the last handle cleanly cancels the background worker at the next chunk boundary
/// without blocking.
pub struct WaveformJob {
    shared: Arc<JobShared>,
}

impl Clone for WaveformJob {
    fn clone(&self) -> Self {
        self.shared.handles.fetch_add(1, Ordering::Relaxed);
        Self {
            shared: self.shared.clone(),
        }
    }
}

impl Drop for WaveformJob {
    fn drop(&mut self) {
        if self.shared.handles.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.shared.cancelled.store(true, Ordering::Release);
        }
    }
}

impl fmt::Debug for WaveformJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaveformJob")
            .field("state", &self.state())
            .field("progress", &self.progress())
            .finish()
    }
}

impl WaveformJob {
    /// Current streaming progress snapshot.
    #[must_use]
    pub fn progress(&self) -> WaveformProgress {
        WaveformProgress {
            processed_frames: self.shared.processed_frames.load(Ordering::Acquire),
            total_frames: self.shared.total_frames,
        }
    }

    /// Current lifecycle [`WaveformState`].
    #[must_use]
    pub fn state(&self) -> WaveformState {
        match &*lock(&self.shared.outcome) {
            JobOutcome::Pending => WaveformState::Running,
            JobOutcome::Ready(_) => WaveformState::Ready,
            JobOutcome::Cancelled => WaveformState::Cancelled,
            JobOutcome::Failed(err) => WaveformState::Failed(err.to_string()),
        }
    }

    /// Whether the build has finished (ready, cancelled, or failed).
    #[must_use]
    pub fn is_done(&self) -> bool {
        !matches!(&*lock(&self.shared.outcome), JobOutcome::Pending)
    }

    /// Returns the finished [`WaveformMipmap`] when ready, or `None` while running/cancelled/failed.
    #[must_use]
    pub fn mipmap(&self) -> Option<WaveformMipmap> {
        match &*lock(&self.shared.outcome) {
            JobOutcome::Ready(mipmap) => Some(mipmap.clone()),
            JobOutcome::Pending | JobOutcome::Cancelled | JobOutcome::Failed(_) => None,
        }
    }

    /// Returns the failure or cancellation error once done, if the build did not succeed.
    #[must_use]
    pub fn error(&self) -> Option<WaveformError> {
        match &*lock(&self.shared.outcome) {
            JobOutcome::Cancelled => Some(WaveformError::Cancelled),
            JobOutcome::Failed(err) => Some(err.clone()),
            JobOutcome::Pending | JobOutcome::Ready(_) => None,
        }
    }

    /// Installs or replaces the waker notified on progress and completion.
    pub fn set_waker(&self, waker: rune_core::Waker) {
        self.shared.waker.set(waker);
    }

    /// Requests cancellation of the background job at the next chunk boundary without blocking.
    pub fn cancel(&self) {
        self.shared.cancelled.store(true, Ordering::Release);
    }

    /// Blocks until the off-thread build finishes and returns the resulting [`WaveformMipmap`].
    pub fn wait(&self) -> Result<WaveformMipmap, WaveformError> {
        let guard = lock(&self.shared.outcome);
        #[cfg(not(target_arch = "wasm32"))]
        let guard = {
            let mut g = guard;
            while matches!(*g, JobOutcome::Pending) {
                g = self
                    .shared
                    .condvar
                    .wait(g)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            g
        };
        match &*guard {
            JobOutcome::Ready(mipmap) => Ok(mipmap.clone()),
            JobOutcome::Cancelled => Err(WaveformError::Cancelled),
            JobOutcome::Failed(err) => Err(err.clone()),
            JobOutcome::Pending => Err(WaveformError::Cancelled),
        }
    }
}