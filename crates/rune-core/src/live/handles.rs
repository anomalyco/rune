//! [`LiveRev`]: counter-only live handle that wakes its subscribers through a shared [`Source`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::Source;

/// Thread-safe active invalidation counter backed by an active wake source.
///
/// Pair with `canvas_with_live` or `El::shape_with_live` when paint-time geometry depends on
/// laid-out `[width, height]` and device `scale`. Calling [`Self::bump`] advances the revision
/// and wakes idle windows and overlays without rebuilding or laying out the view.
#[derive(Clone)]
pub struct LiveRev {
    rev: Arc<AtomicU64>,
    #[doc(hidden)]
    pub source: Arc<Source>,
}

impl Default for LiveRev {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for LiveRev {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveRev").field("rev", &self.get()).finish_non_exhaustive()
    }
}

impl LiveRev {
    /// Creates a new counter starting at revision `0`.
    pub fn new() -> Self {
        Self { rev: Arc::new(AtomicU64::new(0)), source: Source::new(0) }
    }

    /// Returns the current revision counter.
    #[inline]
    pub fn get(&self) -> u64 {
        self.rev.load(Ordering::Acquire)
    }

    /// Advances the revision counter by one (wrapping on overflow), wakes subscribed windows, and
    /// returns the new revision.
    pub fn bump(&self) -> u64 {
        let next = self.rev.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.source.notify();
        next
    }
}
