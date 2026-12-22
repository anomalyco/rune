//! Compatibility presentation inspection helpers on [`Runtime<S>`].

use super::*;

impl<S: 'static> Runtime<S> {
    /// Returns `true` when the window has an active independent presentation executor.
    /// Always `false` (zero allocations, zero threads, zero wakeups).
    #[inline]
    pub fn present_has_active_executor(&self) -> bool {
        false
    }

    /// Admission and exact rejection-reason counters for the GPU pose-only retained scroll path.
    #[inline]
    pub fn present_pose_telemetry(&self) -> crate::present::PoseTelemetry {
        crate::present::PoseTelemetry::default()
    }

    /// Cumulative number of root `view()` rebuilds executed by this runtime.
    #[inline]
    pub fn present_view_commits(&self) -> u64 {
        self.core().commit.view_commits()
    }
}
