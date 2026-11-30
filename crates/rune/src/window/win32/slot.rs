//! Windows: when a window's or an overlay's swap chain can take its next frame. It holds at most
//! one frame the compositor hasn't shown (`FRAME_LATENCY`), and its waitable object is signalled
//! when it can take another. wgpu doesn't wait on it
//! (`Dx12UseFrameLatencyWaitableObject::DontWait`): a frame that blocked in `acquire` would be
//! built from the input that came before the wait, and the input that came during it would wait a
//! frame more. Instead a surface that wants a frame while the swap chain is full asks a
//! thread-pool wait to wake the loop when it isn't; the loop then handles every input that came
//! meanwhile, and the frame is built from all of it. Nothing waits, and no thread runs, while the
//! surface draws nothing.

#![cfg_attr(target_os = "windows", allow(unsafe_code))]

#[cfg(target_os = "windows")]
use std::ffi::c_void;

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
#[cfg(target_os = "windows")]
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, RegisterWaitForSingleObject, UnregisterWaitEx, WT_EXECUTEINWAITTHREAD, WT_EXECUTEONLYONCE, WaitForSingleObject,
};

/// How long a registered wait waits before it gives the frame anyway: a swap chain that was
/// made again or lost never signals the object the wait holds.
#[cfg(target_os = "windows")]
const GIVE_UP_MS: u32 = 100;

/// Upper bound on extra non-blocking polls used to drain surplus semaphore counts, in case a
/// handle is not a semaphore (such as a manual-reset event in tests).
#[cfg(target_os = "windows")]
const MAX_DRAIN: usize = 64;

/// Invokes `wake` inside `catch_unwind` so a Win32 thread-pool wait callback (`came`) never
/// unwinds across `extern "system"`.
pub(crate) fn run_wake_guarded(wake: &(dyn Fn() + Send)) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(wake)) {
        Ok(()) => true,
        Err(_) => {
            eprintln!("rune: swap-chain slot wake callback panicked");
            false
        }
    }
}

/// One surface's swap chain, as the next frame sees it: an app window's or an overlay's.
#[cfg(target_os = "windows")]
#[derive(Default)]
pub(crate) enum Slot {
    /// No frame of ours is queued (none yet, or the swap chain was made again).
    #[default]
    Free,
    /// A frame was presented: the next one waits until the object says the queue has room.
    Owed,
    /// Owed, and the wait that asks for the next frame is registered (dropping it unregisters it).
    Waiting(#[allow(dead_code)] Wait),
}

/// What the surface's next frame does (`Slot::take`).
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Take {
    /// Draw now.
    Draw,
    /// Don't: the registered wait asks for the frame (`WakeEvent::FrameSlot`).
    Later,
}

#[cfg(target_os = "windows")]
impl Slot {
    /// Whether a thread-pool wait is currently registered for swap-chain room.
    pub(crate) fn waiting(&self) -> bool {
        matches!(self, Slot::Waiting(_))
    }

    /// Takes room on `surface`'s swap chain, polling or waiting on its DX12 waitable object.
    pub(crate) fn take_surface(&mut self, surface: &wgpu::Surface, wake: impl Fn() + Send + 'static) -> Take {
        // SAFETY: the object is the live swap chain's; `Slot` waits on its own duplicated copy.
        let waitable = unsafe { surface.as_hal::<wgpu::hal::api::Dx12>().and_then(|h| h.waitable_handle()) };
        self.take(waitable.map(|h| h.0), wake)
    }

    /// The frame about to draw takes the swap chain's room, or waits for it. `waitable` is the
    /// swap chain's object; `wake` asks the loop for the frame from the thread-pool thread.
    pub(crate) fn take(&mut self, waitable: Option<HANDLE>, wake: impl Fn() + Send + 'static) -> Take {
        match self {
            Slot::Free => Take::Draw,
            // A resize configures the same swap chain again (`ResizeBuffers`): its kernel
            // semaphore and count survive even though wgpu closes its old handle and fetches a new
            // one, so a wait registered on a duplicated handle still wakes, and a frame owed
            // before the configure still waits after it. Only a replaced or lost swap chain starts
            // afresh (`reset`, or `waitable` disappearing); a wait on a lost object still gives up
            // after `GIVE_UP_MS`.
            Slot::Waiting(_) => {
                if waitable.is_some() {
                    Take::Later
                } else {
                    *self = Slot::Free;
                    Take::Draw
                }
            }
            Slot::Owed => {
                let Some(object) = waitable else { *self = Slot::Free; return Take::Draw };
                // SAFETY: the swap chain's live object; a zero timeout only polls it (and takes its
                // count when it's signalled).
                if unsafe { WaitForSingleObject(object, 0) } == WAIT_OBJECT_0 {
                    // A frame drawn without taking the count (after `reset`, or a wait that gave
                    // up) leaves a surplus count in the semaphore: drain them so later frames keep
                    // waiting for the compositor. Bounded in case the handle is not a semaphore.
                    for _ in 0..MAX_DRAIN {
                        // SAFETY: `object` is the swap chain's live waitable handle; zero timeout polls without blocking.
                        if unsafe { WaitForSingleObject(object, 0) } != WAIT_OBJECT_0 { break; }
                    }
                    *self = Slot::Free;
                    return Take::Draw;
                }
                match Wait::register(object, Box::new(wake)) {
                    Some(wait) => { *self = Slot::Waiting(wait); Take::Later }
                    // No thread-pool wait: draw, and let `acquire` find what it finds.
                    None => { *self = Slot::Free; Take::Draw }
                }
            }
        }
    }

    /// The registered wait came back: the swap chain has room (its count is ours now).
    pub(crate) fn came_back(&mut self) {
        if matches!(self, Slot::Waiting(_)) { *self = Slot::Free; }
    }

    /// A frame was presented.
    pub(crate) fn presented(&mut self) { *self = Slot::Owed; }

    /// The swap chain was configured in place (`ResizeBuffers`): on success it is the same swap
    /// chain and keeps its waitable semaphore and count, so any `Owed` or `Waiting` state stays;
    /// on failure wgpu dropped the swap chain, so any outstanding wait is cleared.
    pub(crate) fn reconfigured(&mut self, ok: bool) {
        if !ok { self.reset(); }
    }

    /// The swap chain was replaced or dropped: nothing of ours is queued on it.
    pub(crate) fn reset(&mut self) { *self = Slot::Free; }
}

/// A one-shot thread-pool wait on a copy of the swap chain's object, so wgpu closing its handle
/// (a reconfigure makes a new one) never leaves the wait on a closed handle.
#[cfg(target_os = "windows")]
pub(crate) struct Wait {
    wait: HANDLE,
    object: HANDLE,
    wake: *mut Box<dyn Fn() + Send>,
}

#[cfg(target_os = "windows")]
impl Wait {
    fn register(object: HANDLE, wake: Box<dyn Fn() + Send>) -> Option<Wait> {
        let mut copy: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicates a live handle of this process into this process.
        let ok = unsafe { DuplicateHandle(GetCurrentProcess(), object, GetCurrentProcess(), &mut copy, 0, 0, DUPLICATE_SAME_ACCESS) };
        if ok == 0 { return None; }
        let wake = Box::into_raw(Box::new(wake));
        let mut wait: HANDLE = std::ptr::null_mut();
        // SAFETY: `wake` lives until `drop` has unregistered the wait and its callback is done;
        // the callback only calls it.
        let ok = unsafe { RegisterWaitForSingleObject(&mut wait, copy, Some(came), wake.cast(), GIVE_UP_MS, WT_EXECUTEONLYONCE | WT_EXECUTEINWAITTHREAD) };
        if ok == 0 {
            // SAFETY: both are ours and unused.
            unsafe { drop(Box::from_raw(wake)); CloseHandle(copy); }
            return None;
        }
        Some(Wait { wait, object: copy, wake })
    }
}

#[cfg(target_os = "windows")]
impl Drop for Wait {
    fn drop(&mut self) {
        // SAFETY: waits for a running callback to finish, so `wake` is no longer in use.
        unsafe {
            UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE);
            drop(Box::from_raw(self.wake));
            CloseHandle(self.object);
        }
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn came(context: *mut c_void, _timed_out: bool) {
    // SAFETY: the `Box` `register` made, alive until the wait is unregistered.
    let wake = unsafe { &*(context as *const Box<dyn Fn() + Send>) };
    let _ = run_wake_guarded(wake.as_ref());
}

#[cfg(test)]
#[path = "slot_tests.rs"]
mod tests;
