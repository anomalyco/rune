//! Process-wide and thread-scoped headless runtime signaling shared across Rune workspace
//! crates (such as `rune`, `rune-notify`, and companion crates that do not depend on `rune`).
//!
//! `rune` engages this automatically during headless runs (`rune::is_headless()`, `--snap`,
//! `--script`, `--tree`, `--html`, `App::headless_runtime`, and scoped `App::try_run*` runs) so
//! companion crates record requests and skip host OS side effects without extra app boilerplate.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static HEADLESS: AtomicBool = AtomicBool::new(false);
static ACTIVE_SCOPED_HEADLESS: AtomicUsize = AtomicUsize::new(0);

crate::tls::thread_local! {
    static HEADLESS_LOCAL: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Latches process-wide headless mode so workspace crates avoid host OS side effects.
pub fn set_headless(headless: bool) {
    HEADLESS.store(headless, Ordering::Relaxed);
}

/// Returns whether the current thread (or process) is running inside a headless Rune session.
pub fn is_headless() -> bool {
    HEADLESS_LOCAL
        .try_with(Cell::get)
        .ok()
        .flatten()
        .unwrap_or_else(|| HEADLESS.load(Ordering::Relaxed))
}

/// Returns whether any thread currently holds a scoped headless run guard (such as a fallible
/// `App::try_run*` headless run), so background worker threads avoid touching host OS APIs
/// without weakening thread-local [`is_headless`] isolation.
#[doc(hidden)]
pub fn any_scoped_headless_active() -> bool {
    ACTIVE_SCOPED_HEADLESS.load(Ordering::Relaxed) > 0
}

/// Thread-local headless override so parallel unit tests never leak headless state across
/// threads.
#[doc(hidden)]
pub fn set_headless_for_thread(headless: Option<bool>) {
    HEADLESS_LOCAL.with(|cell| cell.set(headless));
}

/// Replaces the thread-local headless override and returns its previous value so scoped runs
/// can restore it on drop (including during unwind).
#[doc(hidden)]
pub fn swap_headless_for_thread(headless: Option<bool>) -> Option<bool> {
    HEADLESS_LOCAL.with(|cell| cell.replace(headless))
}

/// Increments the count of active scoped headless guards across threads.
#[doc(hidden)]
pub fn enter_scoped_headless() {
    ACTIVE_SCOPED_HEADLESS.fetch_add(1, Ordering::Relaxed);
}

/// Decrements the count of active scoped headless guards across threads.
#[doc(hidden)]
pub fn exit_scoped_headless() {
    ACTIVE_SCOPED_HEADLESS.fetch_sub(1, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_local_override_isolates_and_restores() {
        let prev = swap_headless_for_thread(Some(false));
        assert!(!is_headless());

        let mid = swap_headless_for_thread(Some(true));
        assert_eq!(mid, Some(false));
        assert!(is_headless());

        set_headless_for_thread(prev);
    }

    #[test]
    fn scoped_active_counter_tracks_nested_entries() {
        enter_scoped_headless();
        assert!(any_scoped_headless_active());
        enter_scoped_headless();
        assert!(any_scoped_headless_active());
        exit_scoped_headless();
        assert!(any_scoped_headless_active());
        exit_scoped_headless();
    }
}
