//! Per-job unresolved tracking and inbox storage for off-thread system fallback loading.

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use super::FallbackJob;
use super::FallbackResult;

/// Identifies a deduplicated async fallback job whose completion may be waited on by a later
/// uncovered request (`HoldBack` or pending script bit), allowing it to be promoted to unresolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingJobKey {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Other,
    Script(u8),
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    Msyh,
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    Segoe,
}

/// Per-job unresolved flag moved unchanged from queue -> worker -> [`Inbox`] and flipped at most
/// once on the UI thread via `AsyncFallbacks::promote_unresolved` before the result is drained.
#[derive(Default)]
pub enum UnresolvedFlag {
    #[default]
    No,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Yes,
    #[cfg(not(target_arch = "wasm32"))]
    Promotable(Arc<AtomicBool>),
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
impl UnresolvedFlag {
    fn is_unresolved(&self) -> bool {
        match self {
            Self::No => false,
            Self::Yes => true,
            #[cfg(not(target_arch = "wasm32"))]
            Self::Promotable(flag) => flag.load(Ordering::Acquire),
        }
    }
}

/// Lock-free-checked delivery queue pairing each completed [`FallbackResult`] with its
/// [`UnresolvedFlag`].
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
pub struct Inbox {
    ready: AtomicBool,
    results: Mutex<Vec<(FallbackResult, UnresolvedFlag)>>,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks")))))]
impl Inbox {
    pub(super) fn new() -> Self {
        Self { ready: AtomicBool::new(false), results: Mutex::new(Vec::new()) }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(super) fn push(&self, result: FallbackResult, unresolved: UnresolvedFlag) {
        self.results.lock().unwrap_or_else(|e| e.into_inner()).push((result, unresolved));
        self.ready.store(true, Ordering::Release);
    }

    pub(super) fn drain(&self) -> (Vec<FallbackResult>, usize) {
        if !self.ready.swap(false, Ordering::AcqRel) {
            return (Vec::new(), 0);
        }
        let items = std::mem::take(&mut *self.results.lock().unwrap_or_else(|e| e.into_inner()));
        let mut unresolved = 0usize;
        let out = items
            .into_iter()
            .map(|(result, flag)| {
                unresolved += usize::from(flag.is_unresolved());
                result
            })
            .collect();
        (out, unresolved)
    }

    pub(super) fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }
}

/// Zero-sized no-op delivery queue on browser `wasm32-unknown-unknown` builds without `test` or
/// `test-hooks`, where off-thread system fallback workers are never spawned.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))]
#[derive(Debug, Default)]
pub struct Inbox {
    _private: (),
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(any(test, feature = "test-hooks"))))]
impl Inbox {
    #[inline]
    pub(super) fn new() -> Self {
        Self { _private: () }
    }

    #[allow(dead_code)]
    #[inline]
    pub(super) fn push(&self, _result: FallbackResult, _unresolved: UnresolvedFlag) {}

    #[inline]
    pub(super) fn drain(&self) -> (Vec<FallbackResult>, usize) {
        (Vec::new(), 0)
    }

    #[inline]
    pub(super) fn is_ready(&self) -> bool {
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn job_key(job: &FallbackJob) -> PendingJobKey {
    match job {
        FallbackJob::Script { index, .. } if *index < 64 => PendingJobKey::Script(*index as u8),
        #[cfg(any(windows, test, feature = "test-hooks"))]
        FallbackJob::Cjk(job) if !job.msyh_weights.is_empty() => PendingJobKey::Msyh,
        #[cfg(any(windows, test, feature = "test-hooks"))]
        FallbackJob::MissingChars(job) if !job.windows_segoe_styles.is_empty() => {
            PendingJobKey::Segoe
        }
        _ => PendingJobKey::Other,
    }
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub(super) fn result_key(res: &FallbackResult) -> PendingJobKey {
    match res {
        FallbackResult::Script { index, .. } if *index < 64 => PendingJobKey::Script(*index as u8),
        FallbackResult::Cjk(res) if !res.msyh_weights.is_empty() => PendingJobKey::Msyh,
        FallbackResult::MissingChars(res) if !res.windows_segoe_styles.is_empty() => {
            PendingJobKey::Segoe
        }
        _ => PendingJobKey::Other,
    }
}
