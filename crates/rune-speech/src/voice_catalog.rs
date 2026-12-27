//! Coalesced, off-main-thread voice catalog loader used by the Apple backend.

#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};
use std::thread;

use crate::model::SpeechVoice;

/// Background enumeration phase for [`VoiceCatalog`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoadPhase {
    /// No enumeration worker is currently running.
    Idle,
    /// One enumeration worker is currently running.
    Running,
    /// One enumeration worker is running and another refresh was requested while it ran.
    RunningWithPending,
    /// The owning backend shut down; ignore further requests and drop late results.
    ShutDown,
}

struct CatalogState {
    /// `None` until the first enumeration completes; `Some` (possibly empty) thereafter.
    /// Kept populated during subsequent refreshes so callers never observe a spurious empty list.
    voices: Option<Arc<[SpeechVoice]>>,
    phase: LoadPhase,
}

/// Thread-safe, coalescing cache for a platform voice catalog loaded off the main thread.
///
/// At most one background thread enumerates voices at a time. Calls to [`Self::request_load`]
/// arriving while a scan is active coalesce into a single follow-up pass on that same worker so
/// snapshots always publish in request order without spawning unbounded threads.
pub(crate) struct VoiceCatalog {
    state: Mutex<CatalogState>,
}

impl VoiceCatalog {
    /// Creates a catalog in the unloaded (`loaded == false`) or already-empty (`loaded == true`)
    /// state.
    pub(crate) fn new(loaded: bool) -> Self {
        Self {
            state: Mutex::new(CatalogState {
                voices: loaded.then(|| Arc::from([])),
                phase: LoadPhase::Idle,
            }),
        }
    }

    /// Returns the latest loaded voice snapshot, or an empty slice while the initial load is
    /// still in flight.
    pub(crate) fn voices(&self) -> Arc<[SpeechVoice]> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.voices.clone().unwrap_or_else(|| Arc::from([]))
    }

    /// Returns `true` once at least one voice listing has completed (or when constructed loaded).
    pub(crate) fn is_loaded(&self) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.voices.is_some()
    }

    /// Marks the catalog shut down so no new scans start and any in-flight scan suppresses its
    /// completion callback.
    pub(crate) fn shutdown(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.phase = LoadPhase::ShutDown;
    }

    /// Schedules `enumerate` on a background thread and invokes `on_updated` after each completed
    /// scan publishes its snapshot.
    ///
    /// If a scan is already running, this coalesces into one follow-up pass reusing the active
    /// worker's `enumerate` and `on_updated`. If the OS refuses to spawn a thread, `enumerate`
    /// runs inline so callers never wait forever for the initial catalog.
    pub(crate) fn request_load<E, N>(self: &Arc<Self>, enumerate: E, on_updated: N)
    where
        E: Fn() -> Arc<[SpeechVoice]> + Send + 'static,
        N: Fn() + Send + 'static,
    {
        if !self.begin_load() {
            return;
        }
        let job = Arc::new(Mutex::new(Some((enumerate, on_updated))));
        let worker_job = Arc::clone(&job);
        let catalog = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("rune-speech-voices".into())
            .spawn(move || {
                let taken = worker_job.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some((enumerate, on_updated)) = taken {
                    catalog.run_loop(enumerate, on_updated);
                }
            });
        if spawned.is_err() {
            let taken = job.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some((enumerate, on_updated)) = taken {
                self.run_loop(enumerate, on_updated);
            }
        }
    }

    fn begin_load(&self) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match guard.phase {
            LoadPhase::Idle => {
                guard.phase = LoadPhase::Running;
                true
            }
            LoadPhase::Running => {
                guard.phase = LoadPhase::RunningWithPending;
                false
            }
            LoadPhase::RunningWithPending | LoadPhase::ShutDown => false,
        }
    }

    fn finish_pass(&self, list: Arc<[SpeechVoice]>) -> (bool, bool) {
        let (notify, rerun, retired) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match guard.phase {
                LoadPhase::ShutDown | LoadPhase::Idle => (false, false, None),
                LoadPhase::Running => {
                    let retired = guard.voices.replace(list);
                    guard.phase = LoadPhase::Idle;
                    (true, false, retired)
                }
                LoadPhase::RunningWithPending => {
                    let retired = guard.voices.replace(list);
                    guard.phase = LoadPhase::Running;
                    (true, true, retired)
                }
            }
        };
        drop(retired);
        (notify, rerun)
    }

    fn run_loop<E, N>(&self, enumerate: E, on_updated: N)
    where
        E: Fn() -> Arc<[SpeechVoice]>,
        N: Fn(),
    {
        struct ResetOnUnwind<'a> {
            catalog: &'a VoiceCatalog,
            active: bool,
        }

        impl Drop for ResetOnUnwind<'_> {
            fn drop(&mut self) {
                if !self.active {
                    return;
                }
                let mut guard = self.catalog.state.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(guard.phase, LoadPhase::Running | LoadPhase::RunningWithPending) {
                    guard.phase = LoadPhase::Idle;
                }
            }
        }

        let mut reset = ResetOnUnwind { catalog: self, active: true };
        loop {
            let list = enumerate();
            let (notify, rerun) = self.finish_pass(list);
            if !rerun {
                reset.active = false;
            }
            if notify {
                on_updated();
            }
            if !rerun {
                break;
            }
        }
    }
}
