//! Opt-in lazy `std::panic::set_hook` location capture and window/element context formatting for
//! [`super::PanicReport`].
//!
//! By default (`App::capture_panic_location(false)`), [`LocationScopeGuard::enter`] never calls
//! `std::panic::set_hook`, preserving Rune's guarantee that host crash reporters remain in full
//! control of the process panic hook. When opted in alongside panic recovery,
//! [`ensure_location_hook_installed`] chains `std::panic::set_hook` once (forwarding
//! unconditionally to the previously installed hook) and records `file:line:col` only while an
//! active capture-enabled recovery scope is innermost on the panicking thread.
//!
//! Nesting is isolated per scope: an inner capture-disabled scope nested inside an outer
//! capture-enabled scope temporarily pauses capture without reading, overwriting, or clearing the
//! outer scope's slot; an inner capture-enabled scope saves and restores the outer slot on drop.

use std::cell::{Cell, RefCell};
use std::panic::Location;
use std::sync::Once;

rune_core::tls::thread_local! {
    /// Nesting depth of active opt-in panic recovery (`catch_unwind`) scopes on this thread.
    static RECOVERY_SCOPE_DEPTH: Cell<usize> = const { Cell::new(0) };
    /// Whether the innermost active recovery scope on this thread opted into location capture.
    static CAPTURE_ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Most recent `file:line:col` recorded by Rune's chained panic hook for the innermost active
    /// capture-enabled scope on this thread.
    static LAST_PANIC_LOCATION: RefCell<Option<String>> = const { RefCell::new(None) };
    #[cfg(any(test, feature = "test-helpers"))]
    static HOOK_INSTALL_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
}

/// Whether the current thread is executing inside an opt-in panic recovery (`catch_unwind`) scope.
///
/// Used by Rune's `wasm32` panic hook under `panic = "unwind"` so panics that will be caught and
/// contained to a single island do not latch the entire module dead.
#[inline]
#[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub fn in_recovery_scope() -> bool {
    RECOVERY_SCOPE_DEPTH.try_with(|d| d.get() > 0).unwrap_or(false)
}

/// Lightweight RAII guard marking an active `catch_unwind` recovery boundary without changing
/// location-capture state.
#[doc(hidden)] pub struct RecoveryScopeGuard;

impl RecoveryScopeGuard {
    #[inline]
    #[doc(hidden)] pub fn enter() -> Self {
        RECOVERY_SCOPE_DEPTH
            .try_with(|d| d.set(d.get().saturating_add(1)))
            .ok();
        Self
    }
}

impl Drop for RecoveryScopeGuard {
    #[inline]
    fn drop(&mut self) {
        RECOVERY_SCOPE_DEPTH
            .try_with(|d| d.set(d.get().saturating_sub(1)))
            .ok();
    }
}

static LOCATION_HOOK_INSTALLED: Once = Once::new();

#[cold]
#[inline(never)]
fn record_location_if_active(location: Option<&Location<'_>>) {
    let active = CAPTURE_ACTIVE.try_with(Cell::get).unwrap_or(false);
    if !active {
        return;
    }
    let Some(loc) = location else { return };
    let file = loc.file();
    if file.is_empty() {
        return;
    }
    let formatted = format!("{file}:{}:{}", loc.line(), loc.column());
    LAST_PANIC_LOCATION
        .try_with(|slot| {
            if let Ok(mut guard) = slot.try_borrow_mut() {
                *guard = Some(formatted);
            }
        })
        .ok();
}

/// Lazily chains `std::panic::set_hook` once for the process (forwarding unconditionally to the
/// previously installed hook) so `PanicHookInfo::location()` can be captured inside active
/// opt-in recovery scopes.
fn ensure_location_hook_installed() {
    #[cfg(any(test, feature = "test-helpers"))]
    HOOK_INSTALL_ATTEMPTS
        .try_with(|c| c.set(c.get().saturating_add(1)))
        .ok();

    LOCATION_HOOK_INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            record_location_if_active(info.location());
            prev(info);
        }));
    });
}

enum ScopeMode {
    /// Capture disabled and no outer capture-enabled scope is active.
    Noop,
    /// Capture-disabled scope nested inside a capture-enabled outer scope: pauses capture without
    /// touching or clearing the outer scope's recorded location.
    PausedOuter,
    /// Capture-enabled scope: saves and restores both outer active flag and outer slot on drop.
    Active {
        prev_active: bool,
        saved_location: Option<String>,
    },
}

/// RAII scope guard managing thread-local panic location capture for a single recovery boundary.
///
/// When `capture_location` is `false` (the default), this guard never touches
/// `std::panic::set_hook` and never reads or clears any outer scope's captured location.
#[doc(hidden)] pub struct LocationScopeGuard {
    _recovery: RecoveryScopeGuard,
    mode: ScopeMode,
}

impl LocationScopeGuard {
    #[inline]
    #[doc(hidden)] pub fn enter(capture_location: bool) -> Self {
        let _recovery = RecoveryScopeGuard::enter();
        if !capture_location {
            let outer_active = CAPTURE_ACTIVE.try_with(Cell::get).unwrap_or(false);
            if !outer_active {
                return Self { _recovery, mode: ScopeMode::Noop };
            }
            CAPTURE_ACTIVE.try_with(|c| c.set(false)).ok();
            return Self { _recovery, mode: ScopeMode::PausedOuter };
        }
        Self::enter_active(_recovery)
    }

    #[cold]
    #[inline(never)]
    fn enter_active(_recovery: RecoveryScopeGuard) -> Self {
        ensure_location_hook_installed();
        let prev_active = CAPTURE_ACTIVE.try_with(|c| c.replace(true)).unwrap_or(false);
        let saved_location = LAST_PANIC_LOCATION
            .try_with(|slot| slot.try_borrow_mut().ok().and_then(|mut g| g.take()))
            .ok()
            .flatten();
        Self {
            _recovery,
            mode: ScopeMode::Active {
                prev_active,
                saved_location,
            },
        }
    }
}

impl Drop for LocationScopeGuard {
    #[inline]
    fn drop(&mut self) {
        match &mut self.mode {
            ScopeMode::Noop => {}
            ScopeMode::PausedOuter => {
                CAPTURE_ACTIVE.try_with(|c| c.set(true)).ok();
            }
            ScopeMode::Active {
                prev_active,
                saved_location,
            } => {
                let restore_active = *prev_active;
                let restore_loc = saved_location.take();
                CAPTURE_ACTIVE.try_with(|c| c.set(restore_active)).ok();
                LAST_PANIC_LOCATION
                    .try_with(|slot| {
                        if let Ok(mut guard) = slot.try_borrow_mut() {
                            *guard = restore_loc;
                        }
                    })
                    .ok();
            }
        }
    }
}

/// Takes any `file:line:col` captured by Rune's chained panic hook for an unwinding panic inside
/// the active thread's capture-enabled recovery scope.
///
/// Returns `None` without touching the thread-local slot when `capture_enabled` is `false`.
#[inline]
#[doc(hidden)] pub fn take_captured_location(capture_enabled: bool) -> Option<String> {
    if !capture_enabled || !CAPTURE_ACTIVE.try_with(Cell::get).unwrap_or(false) {
        return None;
    }
    LAST_PANIC_LOCATION
        .try_with(|slot| slot.try_borrow_mut().ok().and_then(|mut g| g.take()))
        .ok()
        .flatten()
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn hook_install_attempts_on_this_thread() -> usize {
    HOOK_INSTALL_ATTEMPTS.try_with(Cell::get).unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn record_location_for_test(location: Option<&Location<'_>>) -> Option<String> {
    record_location_if_active(location);
    LAST_PANIC_LOCATION
        .try_with(|slot| slot.try_borrow_mut().ok().and_then(|mut g| g.take()))
        .ok()
        .flatten()
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn record_location_into_active_slot_for_test(location: Option<&Location<'_>>) {
    record_location_if_active(location);
}

/// Formats optional window key and view/element key or path into a concise context label for
/// [`super::PanicReport::context`].
///
/// Omits the implicit default primary window key (`"main"`) so single-window default fallback
/// details stay concise, while preserving explicit named window keys (such as secondary
/// windows or embedded `LayerHost` keys).
#[doc(hidden)] pub fn format_panic_context(window_key: Option<&str>, element: Option<&str>) -> Option<String> {
    let win = window_key.filter(|s| !s.is_empty() && *s != "main");
    let elem = element.filter(|s| !s.is_empty());
    match (win, elem) {
        (Some(w), Some(e)) => Some(format!("window={w}, element={e}")),
        (Some(w), None) => Some(format!("window={w}")),
        (None, Some(e)) => Some(format!("element={e}")),
        (None, None) => None,
    }
}