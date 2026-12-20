//! Background poll(2) socket watcher (`Watch`) for XWayland overlay connections.

use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::platform::layer_shell_machine::connection;
use crate::runtime::Waker;

/// Wakes the event loop when an XWayland overlay's own X connection becomes readable.
/// Wayland layer surfaces wake through winit's `set_wake_on_wayland_read` instead of a
/// background reader thread.
#[cfg_attr(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11")), allow(dead_code))]
#[doc(hidden)] pub struct Watch {
    stop: Arc<AtomicBool>,
    /// Wakes `poll(2)` immediately on drop so teardown joins without waiting out a poll timeout.
    stop_signal: Option<Arc<crate::platform::wayland::pipe::unix::StopSignal>>,
    /// How many times the overlay has dispatched, so the watcher waits for the loop to read
    /// what woke it instead of spinning on a socket that stays readable until then.
    turns: Arc<(Mutex<u64>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg_attr(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11")), allow(dead_code))]
impl Watch {
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn spawn(fd: RawFd, wake: Waker) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_signal = crate::platform::wayland::pipe::unix::StopSignal::new().map(Arc::new);
        let turns = Arc::new((Mutex::new(0u64), Condvar::new()));
        let (stopped, stop_fd, seen) = (stop.clone(), stop_signal.clone(), turns.clone());
        let thread = std::thread::Builder::new().name("rune-layer-watch".into()).spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                let mut pfds = [
                    libc::pollfd { fd, events: libc::POLLIN, revents: 0 },
                    libc::pollfd {
                        fd: stop_fd.as_ref().map_or(-1, |signal| signal.poll_fd()),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let (nfds, timeout): (libc::nfds_t, libc::c_int) = if stop_fd.is_some() { (2, -1) } else { (1, 250) };
                // SAFETY: `fd` belongs to the display connection and stays open until `Watch::drop`
                // joins this thread; when `nfds == 2`, `stop_fd` stays owned by `Arc<StopSignal>`
                // for the thread's lifetime.
                let ret = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, timeout) };
                if stopped.load(Ordering::Acquire) || (nfds == 2 && pfds[1].revents != 0) {
                    break;
                }
                let result = if ret < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        connection::WatchPoll::Interrupted
                    } else {
                        connection::WatchPoll::Error
                    }
                } else if ret == 0 {
                    connection::WatchPoll::TimedOut
                } else {
                    connection::WatchPoll::Ready {
                        readable: pfds[0].revents & libc::POLLIN != 0,
                        hangup_or_error: pfds[0].revents & (libc::POLLHUP | libc::POLLERR) != 0,
                        invalid: pfds[0].revents & libc::POLLNVAL != 0,
                    }
                };
                match connection::watch_action(result) {
                    connection::WatchAction::Continue => {}
                    connection::WatchAction::Stop => break,
                    connection::WatchAction::WakeAndStop => {
                        if !stopped.load(Ordering::Acquire) { wake(); }
                        break;
                    }
                    connection::WatchAction::Wake => {
                        let (count, turned) = &*seen;
                        let before = *count.lock().unwrap_or_else(|e| e.into_inner());
                        if stopped.load(Ordering::Acquire) { break; }
                        wake();
                        let guard = count.lock().unwrap_or_else(|e| e.into_inner());
                        drop(
                            turned
                                .wait_while(guard, |n| *n == before && !stopped.load(Ordering::Acquire))
                                .unwrap_or_else(|e| e.into_inner()),
                        );
                    }
                }
            }
        }).ok();
        Watch { stop, stop_signal, turns, thread }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn join(mut self) {
        if let Some(handle) = self.thread.take()
            && handle.thread().id() != std::thread::current().id()
        {
            handle.join().ok();
        }
    }

    #[doc(hidden)] pub fn turned(&self) {
        let (count, turned) = &*self.turns;
        let mut count = count.lock().unwrap_or_else(|e| e.into_inner());
        *count = count.wrapping_add(1);
        turned.notify_all();
    }
}

impl Drop for Watch {
    /// Signals the watch thread out of `poll(2)` or its turn wait and joins it so the watched
    /// descriptor cannot be closed or reused while the thread still polls it.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(signal) = &self.stop_signal {
            signal.signal();
        }
        {
            let (count, turned) = &*self.turns;
            let _guard = count.lock().unwrap_or_else(|e| e.into_inner());
            turned.notify_all();
        }
        if let Some(handle) = self.thread.take()
            && handle.thread().id() != std::thread::current().id()
        {
            handle.join().ok();
        }
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
