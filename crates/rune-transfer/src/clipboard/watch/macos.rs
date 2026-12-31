//! macOS clipboard watcher polling `NSPasteboard.changeCount` on a dedicated background thread
//! strictly while at least one subscription is live (250 ms interval, zero idle wakeups when
//! unsubscribed, immediate `Condvar` teardown on drop).

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use super::EmitFn;
use crate::clipboard::lock;

/// Matches `clipboard::WATCH` on Apple targets (~250 ms).
pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(250);

struct Stop {
    stopped: Mutex<bool>,
    wake: Condvar,
}

/// Active macOS `NSPasteboard.changeCount` poller.
pub(super) struct MacClipboardWatch {
    stop: Arc<Stop>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MacClipboardWatch {
    pub(super) fn start(emit: EmitFn) -> Option<(Self, u64)> {
        Self::start_with_poll(emit, POLL_INTERVAL, poll_pasteboard_revision)
    }

    pub(super) fn start_with_poll(
        emit: EmitFn,
        interval: Duration,
        poll: impl Fn() -> Option<u64> + Send + 'static,
    ) -> Option<(Self, u64)> {
        let initial = poll()?;
        let stop = Arc::new(Stop { stopped: Mutex::new(false), wake: Condvar::new() });
        let stop_bg = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("rune-clip-watch".into())
            .spawn(move || {
                struct WakeOnExit;
                impl Drop for WakeOnExit {
                    fn drop(&mut self) {
                        crate::clipboard::macos::notify_main_waiters();
                    }
                }
                let _wake = WakeOnExit;
                let mut guard = lock(&stop_bg.stopped);
                while !*guard {
                    let (next_guard, _) = stop_bg
                        .wake
                        .wait_timeout(guard, interval)
                        .unwrap_or_else(|e| e.into_inner());
                    guard = next_guard;
                    if *guard {
                        break;
                    }
                    drop(guard);
                    emit(poll());
                    guard = lock(&stop_bg.stopped);
                }
            })
            .ok()?;
        Some((Self { stop, thread: Some(thread) }, initial))
    }
}

impl Drop for MacClipboardWatch {
    fn drop(&mut self) {
        *lock(&self.stop.stopped) = true;
        self.stop.wake.notify_all();
        if let Some(thread) = self.thread.take()
            && thread.thread().id() != std::thread::current().id()
        {
            crate::clipboard::macos::join_pumping(thread);
        }
    }
}

fn poll_pasteboard_revision() -> Option<u64> {
    crate::clipboard::native::revision()
}
