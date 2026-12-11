//! Opt-in lazy `std::panic::set_hook` location capture and window/element context formatting for
//! [`super::PanicReport`].
//!
//! By default (`App::capture_panic_location(false)`), [`LocationScopeGuard::enter`] is a zero-cost
//! no-op that never calls `std::panic::set_hook`, preserving Rune's guarantee that host crash
//! reporters remain in full control of the process panic hook. When opted in alongside panic
//! recovery, [`ensure_location_hook_installed`] chains `std::panic::set_hook` once (forwarding
//! unconditionally to the previously installed hook) and records `file:line:col` only while an
//! active recovery scope is executing on the panicking thread.

use std::cell::{Cell, RefCell};
use std::panic::Location;
use std::sync::Once;

thread_local! {
    /// Nesting depth of active panic-recovery scopes with opt-in location capture enabled on the
    /// current thread.
    static LOCATION_SCOPE_DEPTH: Cell<u32> = const { Cell::new(0) };
    /// Most recent `file:line:col` recorded by Rune's chained panic hook while
    /// `LOCATION_SCOPE_DEPTH > 0` on the current thread.
    static LAST_PANIC_LOCATION: RefCell<Option<String>> = const { RefCell::new(None) };
    #[cfg(test)]
    static HOOK_INSTALL_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
}

static LOCATION_HOOK_INSTALLED: Once = Once::new();

#[cold]
#[inline(never)]
fn record_location_if_active(location: Option<&Location<'_>>) {
    let active = LOCATION_SCOPE_DEPTH
        .try_with(Cell::get)
        .unwrap_or(0)
        > 0;
    if !active {
        return;
    }
    let Some(loc) = location else { return };
    let file = loc.file();
    if file.is_empty() {
        return;
    }
    let formatted = format!("{file}:{}:{}", loc.line(), loc.column());
    let _ = LAST_PANIC_LOCATION.try_with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            *guard = Some(formatted);
        }
    });
}

/// Lazily chains `std::panic::set_hook` once for the process (forwarding unconditionally to the
/// previously installed hook) so `PanicHookInfo::location()` can be captured inside active
/// opt-in recovery scopes.
fn ensure_location_hook_installed() {
    #[cfg(test)]
    let _ = HOOK_INSTALL_ATTEMPTS.try_with(|c| c.set(c.get().saturating_add(1)));

    LOCATION_HOOK_INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            record_location_if_active(info.location());
            prev(info);
        }));
    });
}

/// RAII scope guard activating thread-local panic location capture only when the window opted
/// into [`App::capture_panic_location`](crate::App::capture_panic_location).
///
/// When `capture_location` is `false` (the default), this guard is a zero-cost no-op and never
/// touches `std::panic::set_hook`.
pub(crate) struct LocationScopeGuard {
    active: bool,
}

impl LocationScopeGuard {
    #[inline]
    pub(crate) fn enter(capture_location: bool) -> Self {
        if !capture_location {
            return Self { active: false };
        }
        Self::enter_cold()
    }

    #[cold]
    #[inline(never)]
    fn enter_cold() -> Self {
        ensure_location_hook_installed();
        let _ = LOCATION_SCOPE_DEPTH.try_with(|d| d.set(d.get().saturating_add(1)));
        let _ = LAST_PANIC_LOCATION.try_with(|slot| {
            if let Ok(mut guard) = slot.try_borrow_mut() {
                *guard = None;
            }
        });
        Self { active: true }
    }
}

impl Drop for LocationScopeGuard {
    #[inline]
    fn drop(&mut self) {
        if self.active {
            let _ = LOCATION_SCOPE_DEPTH.try_with(|d| d.set(d.get().saturating_sub(1)));
            let _ = LAST_PANIC_LOCATION.try_with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    *guard = None;
                }
            });
        }
    }
}

/// Takes any `file:line:col` captured by Rune's chained panic hook for an unwinding panic inside
/// the active thread's recovery scope.
#[inline]
pub(crate) fn take_captured_location() -> Option<String> {
    if LOCATION_SCOPE_DEPTH.try_with(Cell::get).unwrap_or(0) == 0 {
        return None;
    }
    LAST_PANIC_LOCATION
        .try_with(|slot| slot.try_borrow_mut().ok().and_then(|mut g| g.take()))
        .ok()
        .flatten()
}

#[cfg(test)]
pub(crate) fn hook_install_attempts_on_this_thread() -> usize {
    HOOK_INSTALL_ATTEMPTS.try_with(Cell::get).unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn record_location_for_test(location: Option<&Location<'_>>) -> Option<String> {
    record_location_if_active(location);
    LAST_PANIC_LOCATION
        .try_with(|slot| slot.try_borrow_mut().ok().and_then(|mut g| g.take()))
        .ok()
        .flatten()
}

/// Formats optional window key and view/element key or path into a concise context label for
/// [`super::PanicReport::context`].
pub(crate) fn format_panic_context(window_key: Option<&str>, element: Option<&str>) -> Option<String> {
    let win = window_key.filter(|s| !s.is_empty());
    let elem = element.filter(|s| !s.is_empty());
    match (win, elem) {
        (Some(w), Some(e)) => Some(format!("window={w}, element={e}")),
        (Some(w), None) => Some(format!("window={w}")),
        (None, Some(e)) => Some(format!("element={e}")),
        (None, None) => None,
    }
}