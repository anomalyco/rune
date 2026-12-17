//! Per-window live inspector state stored on desktop [`Host`](super::Host).
//!
//! Kept in `window::host` so `window` never imports `crate::tooling::inspect_socket`.
//! The `SemanticTracker` payload owned by `tooling::inspect_socket::desktop_host` is
//! stored lazily in a type-erased `Box<dyn Any>` slot so `window` stays independent of
//! `rewind::capture` and `rune_json`.

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum single virtual clock advance step (seconds), matching
/// `crate::tooling::inspect_socket::MAX_CLOCK_ADVANCE_S`.
const MAX_CLOCK_ADVANCE_S: f64 = 60.0;

/// Optional deterministic virtual clock mode for one windowed `Host`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct VirtualClock {
    enabled: bool,
    pending_dt: f64,
}

impl VirtualClock {
    /// Whether this window is currently driven by manual virtual clock steps instead of wall time.
    #[inline]
    #[doc(hidden)] pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Switches between virtual clock mode (`true`) and normal wall clock mode (`false`).
    /// Leaving virtual mode clears any queued virtual `dt`.
    #[doc(hidden)] pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.pending_dt = 0.0;
        }
    }

    /// Queues `dt` seconds to advance on the next rendered frame. Returns `Err` when virtual mode
    /// is disabled or `dt` is invalid.
    #[doc(hidden)] pub fn queue_advance(&mut self, dt: f64) -> Result<(), &'static str> {
        if !self.enabled {
            return Err("clock is in wall mode; switch to virtual mode first with {\"mode\": \"virtual\"}");
        }
        if !(dt.is_finite() && (0.0..=MAX_CLOCK_ADVANCE_S).contains(&dt)) {
            return Err("clock advance must be finite and between 0 and 60 seconds");
        }
        self.pending_dt = (self.pending_dt + dt).min(MAX_CLOCK_ADVANCE_S);
        Ok(())
    }

    /// Whether a positive virtual delta is still queued for a redraw.
    #[inline]
    #[doc(hidden)] pub fn has_pending_dt(&self) -> bool {
        self.enabled && self.pending_dt > 0.0
    }

    /// Consumes and returns the delta for the next rendered frame while in virtual mode, or `None`
    /// in wall clock mode.
    #[doc(hidden)] pub fn take_dt(&mut self) -> Option<f64> {
        if !self.enabled {
            return None;
        }
        let dt = self.pending_dt;
        self.pending_dt = 0.0;
        Some(dt)
    }

    /// Wire label for the current clock mode.
    #[doc(hidden)] pub const fn mode_str(&self) -> &'static str {
        if self.enabled { "virtual" } else { "wall" }
    }
}

/// Per-window state maintained for live inspector socket commands (`Host::inspect`).
#[derive(Default)]
#[doc(hidden)] pub struct HostInspectState {
    #[doc(hidden)] pub last_down: (f32, f32),
    #[doc(hidden)] pub drag_target: Option<(f32, f32)>,
    /// Starting logical viewport captured on the opening `(0, 0)` step of an eased `resize`
    /// gesture so subsequent cumulative offsets apply relative to the gesture origin.
    #[doc(hidden)] pub resize_from: Option<(f32, f32)>,
    #[doc(hidden)] pub virtual_clock: VirtualClock,
    /// Lazily initialized `SemanticTracker` owned by `tooling::inspect_socket::desktop_host`.
    semantic: Option<Box<dyn Any>>,
    /// Keeps this window non-activating under `--inspect-background` until explicitly promoted
    /// via `window.foreground`.
    #[doc(hidden)] pub background_lock: bool,
    /// Count of offscreen fallback frames rendered while this window was occluded or stalled.
    #[doc(hidden)] pub offscreen_presents: Arc<AtomicU64>,
}

impl std::fmt::Debug for HostInspectState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostInspectState")
            .field("last_down", &self.last_down)
            .field("drag_target", &self.drag_target)
            .field("resize_from", &self.resize_from)
            .field("virtual_clock", &self.virtual_clock)
            .field("semantic_initialized", &self.semantic.is_some())
            .field("background_lock", &self.background_lock)
            .field("offscreen_presents", &self.offscreen_presents)
            .finish()
    }
}

impl HostInspectState {
    #[inline]
    #[doc(hidden)] pub fn new(background_lock: bool) -> Self {
        Self {
            background_lock,
            ..Default::default()
        }
    }

    #[inline]
    #[doc(hidden)] pub const fn virtual_clock_enabled(&self) -> bool {
        self.virtual_clock.is_enabled()
    }

    #[inline]
    #[doc(hidden)] pub fn has_pending_virtual_dt(&self) -> bool {
        self.virtual_clock.has_pending_dt()
    }

    #[inline]
    #[doc(hidden)] pub fn take_virtual_dt(&mut self) -> Option<f64> {
        self.virtual_clock.take_dt()
    }

    #[inline]
    #[doc(hidden)] pub fn offscreen_presents(&self) -> u64 {
        self.offscreen_presents.load(Ordering::Acquire)
    }

    #[inline]
    #[doc(hidden)] pub fn record_offscreen_present(&self) -> u64 {
        self.offscreen_presents
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1)
    }

    #[inline]
    #[doc(hidden)] pub fn offscreen_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.offscreen_presents)
    }

    #[inline]
    #[doc(hidden)] pub fn semantic<T: 'static>(&self) -> Option<&T> {
        let any: &dyn Any = self.semantic.as_deref()?;
        any.downcast_ref::<T>()
    }

    #[inline]
    #[doc(hidden)] pub fn semantic_mut<T: 'static>(&mut self) -> Option<&mut T> {
        let any: &mut dyn Any = self.semantic.as_deref_mut()?;
        any.downcast_mut::<T>()
    }

    #[inline]
    #[doc(hidden)] pub fn ensure_semantic<T: Default + 'static>(&mut self) {
        self.semantic_or_init::<T>();
    }

    #[inline]
    #[doc(hidden)] pub fn semantic_or_init<T: Default + 'static>(&mut self) -> &mut T {
        let slot = self
            .semantic
            .get_or_insert_with(|| -> Box<dyn Any> { Box::new(T::default()) });
        let any: &mut dyn Any = &mut **slot;
        any.downcast_mut::<T>()
            .expect("HostInspectState semantic slot type mismatch")
    }
}
