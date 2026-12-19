//! Spellcheck cache revision tracking and deterministic test-override hooks.

use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Bumped on [`crate::learn`] so accessibility stamps detect newly learned words without
/// resetting platform checkers.
static LEARN_REV: AtomicU64 = AtomicU64::new(0);

type TestMisspelledFn = fn(&str) -> Vec<(usize, usize)>;

rune_core::tls::thread_local! {
    /// Thread-local deterministic checker override for headless cross-platform tests.
    static TEST_OVERRIDE: Cell<Option<TestMisspelledFn>> = const { Cell::new(None) };
    /// Bumped when [`TEST_OVERRIDE`] changes so accessibility stamps invalidate on this thread.
    static TEST_OVERRIDE_REV: Cell<u64> = const { Cell::new(0) };
    /// Thread-local count of [`crate::learn`] calls so parallel tests can observe learns deterministically.
    static THREAD_LEARN_COUNT: Cell<u64> = const { Cell::new(0) };
}

/// Restores the previous thread-local test spellchecker override on drop.
#[doc(hidden)]
pub struct TestOverrideGuard {
    prev: Option<TestMisspelledFn>,
}

impl Drop for TestOverrideGuard {
    fn drop(&mut self) {
        TEST_OVERRIDE.with(|c| c.set(self.prev));
        TEST_OVERRIDE_REV.with(|r| r.set(r.get().wrapping_add(1)));
    }
}

/// Installs a thread-local deterministic spellcheck function for tests, bypassing platform
/// dictionaries and background worker threads until the returned guard drops.
#[doc(hidden)]
pub fn with_test_misspelled(f: fn(&str) -> Vec<(usize, usize)>) -> TestOverrideGuard {
    let prev = TEST_OVERRIDE.with(|c| c.replace(Some(f)));
    TEST_OVERRIDE_REV.with(|r| r.set(r.get().wrapping_add(1)));
    TestOverrideGuard { prev }
}

/// Whether a thread-local test spellcheck override is currently installed.
#[inline]
pub(crate) fn has_test_override() -> bool {
    TEST_OVERRIDE.with(Cell::get).is_some()
}

/// Evaluates any active thread-local test spellcheck override on `text`.
#[inline]
pub(crate) fn test_misspelled(text: &str) -> Option<crate::Ranges> {
    TEST_OVERRIDE.with(Cell::get).map(|f| Rc::from(f(text)))
}

/// Records a user dictionary addition for [`revision`] and [`thread_learn_count`].
#[inline]
pub(crate) fn note_learned() {
    LEARN_REV.fetch_add(1, Ordering::AcqRel);
    THREAD_LEARN_COUNT.with(|c| c.set(c.get().wrapping_add(1)));
}

/// Thread-local count of [`crate::learn`] calls on the current thread (for race-free tests).
#[doc(hidden)]
pub fn thread_learn_count() -> u64 {
    THREAD_LEARN_COUNT.with(Cell::get)
}

/// Fast `FxHasher` digest of a string slice for thread-local spellcheck caches.
#[inline]
pub(crate) fn hash_str(s: &str) -> u64 {
    let mut h = rune_core::fx::FxHasher::default();
    s.hash(&mut h);
    h.finish()
}

/// Monotonic signature of spellcheck dictionary generation, async arrivals, learned words, and
/// thread-local test overrides so accessibility stamps know when misspelled runs may have changed.
#[doc(hidden)]
pub fn revision() -> u64 {
    let mut h = rune_core::fx::FxHasher::default();
    (
        crate::generation(),
        crate::arrivals(),
        LEARN_REV.load(Ordering::Acquire),
        TEST_OVERRIDE_REV.with(Cell::get),
    )
        .hash(&mut h);
    h.finish()
}
