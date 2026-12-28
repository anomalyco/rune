//! Opt-in periodic feed re-check while a staging download is in flight.

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use crate::machine::Attempt;
#[cfg(not(target_arch = "wasm32"))]
use crate::machine::Target;
use crate::platform::Platform;
use crate::store::UpdateStore;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct RecheckState {
    done: bool,
    superseded: Option<(String, Option<String>)>,
}

/// RAII handle stopping the background feed re-check thread once `Platform::stage` returns.
pub(super) struct RecheckGuard {
    #[cfg(not(target_arch = "wasm32"))]
    shared: Arc<(Mutex<RecheckState>, Condvar)>,
    downloading: Arc<AtomicBool>,
}

impl RecheckGuard {
    /// Updates whether staging is still in a downloading step (rather than patching/unpacking).
    pub(super) fn set_downloading(&self, active: bool) {
        self.downloading.store(active, Ordering::Release);
    }

    /// Marks staging complete and returns the superseding `(version, digest)` if the watcher
    /// cancelled this attempt for a verified newer release.
    pub(super) fn finish(self) -> Option<(String, Option<String>)> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (lock, cvar) = &*self.shared;
            let superseded = {
                let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                state.done = true;
                state.superseded.take()
            };
            cvar.notify_all();
            superseded
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for RecheckGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            if state.done {
                return;
            }
            state.done = true;
        }
        cvar.notify_all();
    }
}

/// Spawns a watcher that polls `platform.check()` every `interval` while `attempt` is downloading
/// `staging_version`. If a verified, non-quarantined newer `Target::Restart` release appears, the
/// watcher records it and calls `platform.cancel_in_flight()` under the same lock that
/// [`RecheckGuard::finish`] closes, so a late check can never cancel a subsequent attempt.
pub(super) fn spawn_recheck(
    platform: Arc<dyn Platform>,
    store: Arc<dyn UpdateStore>,
    stopped: Arc<AtomicBool>,
    cancelled_before: Arc<AtomicU64>,
    attempt: Attempt,
    staging_version: String,
    interval: Duration,
) -> Option<RecheckGuard> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (
            platform,
            store,
            stopped,
            cancelled_before,
            attempt,
            staging_version,
            interval,
        );
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if interval.is_zero()
            || stopped.load(Ordering::Acquire)
            || cancelled_before.load(Ordering::Acquire) >= attempt
        {
            return None;
        }
        let shared = Arc::new((Mutex::new(RecheckState::default()), Condvar::new()));
        let downloading = Arc::new(AtomicBool::new(true));
        let shared_bg = Arc::clone(&shared);
        let downloading_bg = Arc::clone(&downloading);

        std::thread::Builder::new()
            .name("rune-updater-recheck".to_owned())
            .spawn(move || {
                let (lock, cvar) = &*shared_bg;
                loop {
                    let should_stop = {
                        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        let (guard, _) = cvar
                            .wait_timeout_while(guard, interval, |s| !s.done)
                            .unwrap_or_else(|e| e.into_inner());
                        guard.done
                    };
                    if should_stop
                        || stopped.load(Ordering::Acquire)
                        || cancelled_before.load(Ordering::Acquire) >= attempt
                    {
                        return;
                    }
                    if !downloading_bg.load(Ordering::Acquire) {
                        continue;
                    }
                    let Ok(Some(Target::Restart(newer))) = platform.check() else {
                        continue;
                    };
                    if !is_superseding_release(&staging_version, &newer) {
                        continue;
                    }
                    let digest = platform
                        .pending_version_digest()
                        .filter(|(v, _)| *v == newer)
                        .and_then(|(_, d)| d);
                    if store
                        .load()
                        .ok()
                        .is_some_and(|d| d.is_quarantined(&newer, digest.as_deref()))
                    {
                        continue;
                    }
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.done
                        || stopped.load(Ordering::Acquire)
                        || cancelled_before.load(Ordering::Acquire) >= attempt
                    {
                        return;
                    }
                    guard.superseded = Some((newer, digest));
                    platform.cancel_in_flight();
                    return;
                }
            })
            .ok()?;

        Some(RecheckGuard {
            shared,
            downloading,
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn is_superseding_release(staging_version: &str, candidate_version: &str) -> bool {
    if candidate_version == staging_version {
        return false;
    }
    match crate::feed::compare_semver(candidate_version, staging_version) {
        Some(std::cmp::Ordering::Greater) => true,
        Some(std::cmp::Ordering::Equal | std::cmp::Ordering::Less) => false,
        // Non-semver version tags: any distinct verified release supersedes (monotonic `sequence`
        // is already enforced during `check_feed`).
        None => true,
    }
}
