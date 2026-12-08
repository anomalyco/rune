//! Windows push clipboard watcher over a dedicated hidden message-only window (`HWND_MESSAGE`)
//! using `AddClipboardFormatListener` and `WM_CLIPBOARDUPDATE` (zero idle polling).

#![allow(unsafe_code)]

use std::cell::Cell;
use std::sync::mpsc;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, GetClipboardSequenceNumber, RemoveClipboardFormatListener,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetWindowLongPtrW, HWND_MESSAGE, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    SetWindowLongPtrW, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WNDCLASSW,
};

use super::EmitFn;

struct WatcherState {
    emit: EmitFn,
    destroyed: Cell<bool>,
}

/// Active Win32 clipboard format listener running on its own blocking `GetMessageW` thread.
pub(super) struct Win32ClipboardWatch {
    hwnd: usize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Win32ClipboardWatch {
    pub(super) fn start(emit: EmitFn) -> Option<(Self, u64)> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("rune-clip-watch".into())
            .spawn(move || run_loop(emit, ready_tx))
            .ok()?;
        let Some((hwnd, initial_rev)) = ready_rx.recv_timeout(Duration::from_secs(2)).ok().flatten() else {
            thread.join().ok();
            return None;
        };
        Some((Self { hwnd, thread: Some(thread) }, initial_rev))
    }

    #[cfg(test)]
    pub(super) fn hwnd(&self) -> HWND {
        self.hwnd as HWND
    }
}

impl Drop for Win32ClipboardWatch {
    fn drop(&mut self) {
        // SAFETY: `self.hwnd` was created on the watcher thread; `PostMessageW` is thread-safe
        // and cleanly returns 0 if the window already closed.
        unsafe {
            let _ = PostMessageW(self.hwnd as HWND, WM_CLOSE, 0, 0);
        }
        if let Some(thread) = self.thread.take()
            && thread.thread().id() != std::thread::current().id()
        {
            thread.join().ok();
        }
    }
}

fn run_loop(emit: EmitFn, ready_tx: mpsc::Sender<Option<(usize, u64)>>) {
    let class: Vec<u16> = "RuneClipboardWatch\0".encode_utf16().collect();
    // SAFETY: `class` is NUL-terminated and outlives both calls; the message-only window lives on
    // this thread and is destroyed before `state` is freed.
    let hwnd = unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        let _ = RegisterClassW(&wc);
        CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        ready_tx.send(None).ok();
        return;
    }
    let state = Box::into_raw(Box::new(WatcherState { emit, destroyed: Cell::new(false) }));
    // SAFETY: `hwnd` is a live window owned by this thread; `state` remains valid until after the
    // `GetMessageW` loop terminates and `GWLP_USERDATA` is cleared.
    let registered = unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
        AddClipboardFormatListener(hwnd) != 0
    };
    if !registered {
        // SAFETY: `hwnd` is alive on this thread and `state` came from `Box::into_raw`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(state));
        }
        ready_tx.send(None).ok();
        return;
    }
    // SAFETY: `GetClipboardSequenceNumber` takes no pointers and is safe on any thread.
    let initial_rev = unsafe { GetClipboardSequenceNumber() } as u64;
    ready_tx.send(Some((hwnd as usize, initial_rev))).ok();

    // SAFETY: `msg` is zero-initialized and read/dispatched exclusively on the owning thread.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            let _ = DispatchMessageW(&msg);
        }
        if !(*state).destroyed.get() {
            (*state).destroyed.set(true);
            let _ = RemoveClipboardFormatListener(hwnd);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        drop(Box::from_raw(state));
    }
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` is either 0 or the live `*mut WatcherState` installed by `run_loop`
    // on this thread.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WatcherState;
    match message {
        WM_CLIPBOARDUPDATE if !ptr.is_null() => {
            // SAFETY: non-null `GWLP_USERDATA` points to the live `WatcherState` owned by this thread.
            let state = unsafe { &*ptr };
            // SAFETY: `GetClipboardSequenceNumber` takes no pointers and is safe on any thread.
            let rev = unsafe { GetClipboardSequenceNumber() } as u64;
            (state.emit)(Some(rev));
            return 0;
        }
        WM_CLOSE => {
            if !ptr.is_null() {
                // SAFETY: non-null `GWLP_USERDATA` points to the live `WatcherState` owned by this thread.
                unsafe { (*ptr).destroyed.set(true); }
            }
            // SAFETY: `hwnd` is our live listener window; detach listener and clear user data
            // before destroying it.
            unsafe {
                let _ = RemoveClipboardFormatListener(hwnd);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
            return 0;
        }
        WM_DESTROY => {
            // SAFETY: ends `run_loop`'s `GetMessageW` loop once `hwnd` is torn down.
            unsafe {
                PostQuitMessage(0);
            }
            return 0;
        }
        _ => {}
    }
    // SAFETY: parameters are forwarded unmodified to Windows' default window procedure.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}
