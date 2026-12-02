//! Windows idle-inhibit backend using `SetThreadExecutionState`.
//!
//! `SetThreadExecutionState` is per-thread rather than per-window, so windows on the UI thread
//! share a thread-local [`RefCountState`](super::machine::RefCountState):
//! - `0 -> 1` calls `SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)`.
//! - `1 -> 0` calls `SetThreadExecutionState(ES_CONTINUOUS)` to release cleanly.

/// Win32 `ES_SYSTEM_REQUIRED` (`0x0000_0001`).
pub(crate) const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
/// Win32 `ES_DISPLAY_REQUIRED` (`0x0000_0002`).
pub(crate) const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;
/// Win32 `ES_CONTINUOUS` (`0x8000_0000`).
pub(crate) const ES_CONTINUOUS: u32 = 0x8000_0000;

/// Returns the `EXECUTION_STATE` flags passed to `SetThreadExecutionState`.
pub(crate) const fn execution_state_flags(keep_awake: bool) -> u32 {
    if keep_awake {
        ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED
    } else {
        ES_CONTINUOUS
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod imp {
    use std::cell::RefCell;

    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS as WIN_ES_CONTINUOUS,
        ES_DISPLAY_REQUIRED as WIN_ES_DISPLAY_REQUIRED,
        ES_SYSTEM_REQUIRED as WIN_ES_SYSTEM_REQUIRED,
        SetThreadExecutionState,
    };

    use super::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, execution_state_flags};
    use crate::platform::idle_inhibit::machine::{
        RefCountEffect, RefCountEvent, RefCountState, step_refcount,
    };

    const _: () = {
        assert!(ES_CONTINUOUS == WIN_ES_CONTINUOUS);
        assert!(ES_DISPLAY_REQUIRED == WIN_ES_DISPLAY_REQUIRED);
        assert!(ES_SYSTEM_REQUIRED == WIN_ES_SYSTEM_REQUIRED);
    };

    thread_local! {
        static THREAD_STATE: RefCell<RefCountState> = const { RefCell::new(RefCountState::Idle) };
    }

    /// RAII hold contributing one reference to the calling thread's `SetThreadExecutionState`.
    pub(crate) struct Win32Guard {
        active: bool,
    }

    impl Win32Guard {
        pub(crate) fn acquire() -> Result<Self, &'static str> {
            let mut engage = false;
            THREAD_STATE.with(|cell| {
                let mut state = cell.borrow_mut();
                for effect in step_refcount(&mut state, RefCountEvent::Acquire) {
                    if effect == RefCountEffect::Engage {
                        engage = true;
                    }
                }
            });
            if engage {
                // SAFETY: `SetThreadExecutionState` is a thread-local Win32 power API with no
                // pointer parameters.
                let prev = unsafe { SetThreadExecutionState(execution_state_flags(true)) };
                if prev == 0 {
                    THREAD_STATE.with(|cell| {
                        let mut state = cell.borrow_mut();
                        let _ = step_refcount(&mut state, RefCountEvent::AcquireFailed);
                    });
                    return Err("SetThreadExecutionState failed");
                }
            }
            Ok(Self { active: true })
        }

        pub(crate) fn release(&mut self) {
            if !std::mem::take(&mut self.active) {
                return;
            }
            let mut disengage = false;
            THREAD_STATE.with(|cell| {
                let mut state = cell.borrow_mut();
                for effect in step_refcount(&mut state, RefCountEvent::Release) {
                    if effect == RefCountEffect::Disengage {
                        disengage = true;
                    }
                }
            });
            if disengage {
                // SAFETY: `SetThreadExecutionState(ES_CONTINUOUS)` clears the thread's continuous
                // display/system sleep requirement.
                unsafe {
                    let _ = SetThreadExecutionState(execution_state_flags(false));
                }
            }
        }
    }

    impl Drop for Win32Guard {
        fn drop(&mut self) {
            self.release();
        }
    }

    #[cfg(test)]
    pub(crate) fn thread_refcount() -> usize {
        THREAD_STATE.with(|cell| cell.borrow().count())
    }
}

#[cfg(target_os = "windows")]
pub(crate) use imp::Win32Guard;
#[cfg(all(test, target_os = "windows"))]
pub(crate) use imp::thread_refcount;
