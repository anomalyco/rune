//! Rust-heap gauge (`rune.text.shaper`) tracking live `parley_engine::Shaper` caches across
//! `parley::LayoutContext` active shaping, commit, reset, trim, rest, and drop with zero overhead
//! on cache hits and when gauges are disabled.

use std::ops::{Deref, DerefMut};
use std::sync::Mutex;

use crate::Ink;

/// Estimated Rust-heap bytes retained by live `parley_engine::Shaper` LRU caches and scratch
/// buffers (`Shaper::retained_bytes` combines exact cache-table/key/scratch allocations with a
/// conservative per-entry estimate of 8 KiB per `ShaperData`, 1 KiB per `ShapePlan`, and
/// `peak_buffer_chars` for `UnicodeBuffer`).
pub(crate) static SHAPER_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.shaper");

static SHAPER_GAUGE_LOCK: Mutex<()> = Mutex::new(());

/// Synchronizes `rune.text.shaper` with live `parley_engine::Shaper` caches. Serializes the
/// read-and-store under `SHAPER_GAUGE_LOCK` (only when gauges are enabled) so concurrent drops
/// cannot overwrite a newer lower total with a stale sample.
#[inline]
pub(crate) fn sync_shaper_gauge() {
    if !procwatch::gauges_enabled() {
        return;
    }
    let _guard = SHAPER_GAUGE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bytes = parley_engine::Shaper::total_retained_bytes();
    if i64::try_from(bytes).ok() != Some(SHAPER_GAUGE.get()) {
        SHAPER_GAUGE.set(bytes);
    }
}

/// Lock-free change-checked refresh invoked when `TrackedLayoutCx` is mutably borrowed for active
/// cold shaping: skips `SHAPER_GAUGE_LOCK` whenever `parley_engine::Shaper`'s live total already
/// matches `SHAPER_GAUGE` (two relaxed atomic loads), and compiles out when gauges are disabled.
#[inline]
fn sync_shaper_gauge_if_changed() {
    if !procwatch::gauges_enabled() {
        return;
    }
    let bytes = parley_engine::Shaper::total_retained_bytes();
    if i64::try_from(bytes).ok() != Some(SHAPER_GAUGE.get()) {
        sync_shaper_gauge();
    }
}

struct ShaperGaugeDrop;

impl Drop for ShaperGaugeDrop {
    fn drop(&mut self) {
        sync_shaper_gauge();
    }
}

/// `parley::LayoutContext` wrapper that refreshes `rune.text.shaper` across active shaping,
/// reset, and drop (after the inner `Shaper`'s own `Drop` subtracts its retained bytes) with zero
/// overhead on layout cache hits and when gauges are disabled.
pub(crate) struct TrackedLayoutCx {
    cx: parley::LayoutContext<Ink>,
    _sync_on_drop: ShaperGaugeDrop,
}

impl TrackedLayoutCx {
    /// Creates a fresh empty context (0 retained shaper bytes; skips syncing the gauge).
    #[inline]
    pub(crate) fn new() -> Self {
        Self { cx: parley::LayoutContext::new(), _sync_on_drop: ShaperGaugeDrop }
    }

    #[inline]
    pub(crate) fn reset(&mut self) {
        self.cx = parley::LayoutContext::new();
        sync_shaper_gauge();
    }
}

impl Deref for TrackedLayoutCx {
    type Target = parley::LayoutContext<Ink>;
    #[inline]
    fn deref(&self) -> &Self::Target { &self.cx }
}

impl DerefMut for TrackedLayoutCx {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        sync_shaper_gauge_if_changed();
        &mut self.cx
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TextStyle, TextSystem};

    #[test]
    fn shaper_gauge_syncs_during_active_shaping_and_balances_without_underflow() {
        assert_eq!(SHAPER_GAUGE.name(), "rune.text.shaper");
        assert_eq!(SHAPER_GAUGE.kind(), procwatch::GaugeKind::Heap);

        let mut text = TextSystem::default();
        let _ = text.layout_rich(
            "Active shaper gauge warm-up alpha",
            &[],
            TextStyle::new(14.0, 400.0),
            1.0,
            None,
        );
        // Second cold shape enters `TrackedLayoutCx::deref_mut` without calling `end_commit()`,
        // refreshing `SHAPER_GAUGE` live from `parley_engine::Shaper::total_retained_bytes()`.
        let _ = text.layout_rich(
            "Active shaper gauge probe beta",
            &[],
            TextStyle::new(16.0, 400.0),
            1.0,
            None,
        );
        if procwatch::gauges_enabled() {
            assert!(
                SHAPER_GAUGE.get() > 0,
                "rune.text.shaper must update during active shaping before end_commit",
            );
        }

        sync_shaper_gauge();
        if procwatch::gauges_enabled() {
            assert!(SHAPER_GAUGE.get() > 0);
        }

        text.rest();
        drop(text);

        let mut lcx = TrackedLayoutCx::new();
        lcx.reset();
        drop(lcx);
        sync_shaper_gauge();
        assert!(SHAPER_GAUGE.get() >= 0, "rune.text.shaper must never underflow");
    }
}
