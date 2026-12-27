//! Rust-heap gauge (`rune.text.shaper`) tracking live [`crate::engine::Shaper`] caches across
//! active shaping, commit, reset, trim, rest, and drop with zero overhead on cache hits and when
//! gauges are disabled.

use std::cell::OnceCell;
use std::ops::{Deref, DerefMut};
use std::sync::Mutex;

use crate::engine::EngineScratch;

/// Estimated Rust-heap bytes retained by live [`crate::engine::Shaper`] LRU caches and scratch
/// buffers.
pub(crate) static SHAPER_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.shaper");

static SHAPER_GAUGE_LOCK: Mutex<()> = Mutex::new(());

/// Synchronizes `rune.text.shaper` with live [`crate::engine::Shaper`] caches.
#[inline]
pub(crate) fn sync_shaper_gauge() {
    if !procwatch::gauges_enabled() {
        return;
    }
    let _guard = SHAPER_GAUGE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bytes = crate::engine::shaper::total_retained_bytes();
    if i64::try_from(bytes).ok() != Some(SHAPER_GAUGE.get()) {
        SHAPER_GAUGE.set(bytes);
    }
}

/// Lock-free change-checked refresh invoked after active cold shaping finishes.
#[inline]
pub(crate) fn sync_shaper_gauge_if_changed() {
    if !procwatch::gauges_enabled() {
        return;
    }
    let bytes = crate::engine::shaper::total_retained_bytes();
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

/// [`EngineScratch`] wrapper that refreshes `rune.text.shaper` across active shaping, reset, and
/// drop with zero overhead on layout cache hits and when gauges are disabled.
/// Text byte length above which shaping in [`EngineScratch`] can leave multi-MiB scratch
/// buffers behind.
pub(crate) const OVERSIZED_SCRATCH_TEXT_BYTES: usize = 16 << 10;

const OVERSIZED_QUIET_COMMITS: u8 = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ScratchTrim {
    #[default]
    Normal,
    Oversized { touched_this_commit: bool, quiet_commits: u8 },
}

#[cold]
#[inline(never)]
fn alloc_scratch(per_glyph_letter_spacing: bool) -> Box<EngineScratch> {
    let mut scratch = Box::new(EngineScratch::new());
    scratch.shaper.per_glyph_letter_spacing = per_glyph_letter_spacing;
    scratch
}

pub(crate) struct TrackedEngineScratch {
    scratch: OnceCell<Box<EngineScratch>>,
    dirty: bool,
    per_glyph_letter_spacing: bool,
    trim: ScratchTrim,
    _sync_on_drop: ShaperGaugeDrop,
}

impl TrackedEngineScratch {
    #[inline]
    pub(crate) fn new() -> Self {
        Self {
            scratch: OnceCell::new(),
            dirty: false,
            per_glyph_letter_spacing: false,
            trim: ScratchTrim::Normal,
            _sync_on_drop: ShaperGaugeDrop,
        }
    }

    #[inline]
    pub(crate) fn per_glyph_letter_spacing(&self) -> bool {
        self.per_glyph_letter_spacing
    }

    #[inline]
    pub(crate) fn set_per_glyph_letter_spacing(&mut self, enabled: bool) -> bool {
        if self.per_glyph_letter_spacing == enabled {
            return false;
        }
        self.per_glyph_letter_spacing = enabled;
        if let Some(scratch) = self.scratch.get_mut() {
            scratch.shaper.per_glyph_letter_spacing = enabled;
        }
        true
    }

    #[inline]
    pub(crate) fn note_oversized_shape(&mut self) {
        self.trim = ScratchTrim::Oversized { touched_this_commit: true, quiet_commits: 0 };
    }

    #[inline]
    pub(crate) fn is_oversized(&self) -> bool {
        !matches!(self.trim, ScratchTrim::Normal)
    }

    /// Advances quiet-commit tracking after an oversized shape, resetting caches once
    /// `OVERSIZED_QUIET_COMMITS` consecutive quiet commits pass. Returns `true` if reset.
    pub(crate) fn end_commit(&mut self) -> bool {
        match self.trim {
            ScratchTrim::Normal => false,
            ScratchTrim::Oversized { touched_this_commit: true, .. } => {
                self.trim = ScratchTrim::Oversized { touched_this_commit: false, quiet_commits: 0 };
                false
            }
            ScratchTrim::Oversized { touched_this_commit: false, quiet_commits } => {
                let next = quiet_commits.saturating_add(1);
                if next >= OVERSIZED_QUIET_COMMITS {
                    self.reset();
                    true
                } else {
                    self.trim = ScratchTrim::Oversized { touched_this_commit: false, quiet_commits: next };
                    false
                }
            }
        }
    }

    #[inline]
    pub(crate) fn reset(&mut self) {
        self.trim = ScratchTrim::Normal;
        if !self.dirty {
            return;
        }
        self.dirty = false;
        if let Some(scratch) = self.scratch.get_mut() {
            scratch.clear_caches();
        }
        sync_shaper_gauge();
    }
}

impl Deref for TrackedEngineScratch {
    type Target = EngineScratch;
    #[inline]
    fn deref(&self) -> &Self::Target {
        self.scratch.get_or_init(|| alloc_scratch(self.per_glyph_letter_spacing))
    }
}

impl DerefMut for TrackedEngineScratch {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.dirty = true;
        self.scratch.get_or_init(|| alloc_scratch(self.per_glyph_letter_spacing));
        self.scratch.get_mut().expect("scratch initialized above")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TextStyle, TextSystem};

    #[test]
    fn shaper_gauge_syncs_on_first_cold_shape_and_balances_without_underflow() {
        assert_eq!(SHAPER_GAUGE.name(), "rune.text.shaper");
        assert_eq!(SHAPER_GAUGE.kind(), procwatch::GaugeKind::Heap);

        let mut text = TextSystem::default();
        let _ = text.layout_rich(
            "Single cold shape gauge probe",
            &[],
            TextStyle::new(14.0, 400.0),
            1.0,
            None,
        );
        if procwatch::gauges_enabled() {
            assert!(
                SHAPER_GAUGE.get() > 0,
                "rune.text.shaper must update on the very first cold shape before end_commit",
            );
        }

        sync_shaper_gauge();
        if procwatch::gauges_enabled() {
            assert!(SHAPER_GAUGE.get() > 0);
        }

        text.rest();
        drop(text);

        let mut scratch = TrackedEngineScratch::new();
        scratch.reset();
        drop(scratch);
        sync_shaper_gauge();
        assert!(SHAPER_GAUGE.get() >= 0, "rune.text.shaper must never underflow");
    }
}