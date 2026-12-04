//! Unit tests for `crate::power` process-wide startup GPU power preference storage.

use std::sync::Mutex;

use super::{choose, clear, current, preferred};

/// Serializes tests that touch the process-wide preference static.
static TEST_LOCK: Mutex<()> = Mutex::new(());

struct ResetGuard(wgpu::PowerPreference);

impl Drop for ResetGuard {
    fn drop(&mut self) {
        let _ = choose(self.0);
    }
}

#[test]
fn choose_updates_current_and_preferred_and_reports_effective_changes() {
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = ResetGuard(current());

    clear();
    assert_eq!(current(), wgpu::PowerPreference::None);
    assert_eq!(preferred(), None);
    assert!(!choose(wgpu::PowerPreference::None), "repeating None is a no-op");

    assert!(choose(wgpu::PowerPreference::HighPerformance));
    assert_eq!(current(), wgpu::PowerPreference::HighPerformance);
    assert_eq!(preferred(), Some(wgpu::PowerPreference::HighPerformance));
    assert!(
        !choose(wgpu::PowerPreference::HighPerformance),
        "repeating HighPerformance is a no-op",
    );

    assert!(choose(wgpu::PowerPreference::LowPower));
    assert_eq!(current(), wgpu::PowerPreference::LowPower);
    assert_eq!(preferred(), Some(wgpu::PowerPreference::LowPower));
    assert!(
        !choose(wgpu::PowerPreference::LowPower),
        "repeating LowPower is a no-op",
    );

    assert!(choose(wgpu::PowerPreference::None));
    assert_eq!(current(), wgpu::PowerPreference::None);
    assert_eq!(preferred(), None);
    assert!(!choose(wgpu::PowerPreference::None));
}