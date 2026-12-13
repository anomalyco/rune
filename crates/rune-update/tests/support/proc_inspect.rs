//! Process exit-waiting and sandbox hygiene helpers shared across Phase-C subprocess suites.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::io;
use std::process::{Child, ExitStatus};
use std::time::Duration;

use rune_core::time::now;

/// Waits for `child` to exit within `timeout`, returning `Ok(Some(status))` if it exited in time
/// or `Ok(None)` if it is still running after the deadline.
pub fn wait_child_timeout(child: &mut Child, timeout: Duration) -> io::Result<Option<ExitStatus>> {
    let start = now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if now().saturating_duration_since(start) >= timeout {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Kills `child` if still running and reaps it so tests never leave zombie processes behind.
pub fn kill_and_reap(child: &mut Child) {
    child.kill().ok();
    child.wait().ok();
}
