//! Win32 window classes, panic-shielded `WndProc`s, direct-child auto-resize, and thread-local
//! RAII parking window for hosted [`NativeView`](super::super::NativeView) containers.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;

use rune_core::fx::{FxBuildHasher, FxHashMap};
use rune_win32::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use rune_win32::Win32::System::Threading::GetCurrentProcessId;
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT, VK_TAB,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GW_CHILD, GW_HWNDNEXT, GetClientRect,
    GetWindow, GetWindowThreadProcessId, HTTRANSPARENT, HWND_MESSAGE, RegisterClassExW,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowPos, WM_CREATE,
    WM_ERASEBKGND, WM_KEYDOWN, WM_NCDESTROY, WM_NCHITTEST, WM_PARENTNOTIFY, WM_SIZE, WNDCLASSEXW,
};

use crate::platform::win32::is_live_hwnd;

use super::super::NativeViewId;
use super::super::focus::{FocusInbox, PlatformFocusEvent};
use super::plan::{child_resize_uses_async_pos, classify_tab_key};

/// Cap child-window traversal inside one container to bound degenerate Win32 sibling chains.
const MAX_DIRECT_CHILDREN: usize = 256;

/// NUL-terminated UTF-16 class name for the hidden per-thread `HWND_MESSAGE` parking window.
#[doc(hidden)] pub const PARKING_CLASS: &[u16] = &[
    b'R' as u16, b'u' as u16, b'n' as u16, b'e' as u16, b'N' as u16, b'a' as u16, b't' as u16,
    b'i' as u16, b'v' as u16, b'e' as u16, b'V' as u16, b'i' as u16, b'e' as u16, b'w' as u16,
    b'P' as u16, b'a' as u16, b'r' as u16, b'k' as u16, b'i' as u16, b'n' as u16, b'g' as u16, 0,
];

/// NUL-terminated UTF-16 class name for the outer clipping child `HWND`.
#[doc(hidden)] pub const CLIP_CLASS: &[u16] = &[
    b'R' as u16, b'u' as u16, b'n' as u16, b'e' as u16, b'N' as u16, b'a' as u16, b't' as u16,
    b'i' as u16, b'v' as u16, b'e' as u16, b'V' as u16, b'i' as u16, b'e' as u16, b'w' as u16,
    b'C' as u16, b'l' as u16, b'i' as u16, b'p' as u16, 0,
];

/// NUL-terminated UTF-16 class name for the inner app-facing container `HWND`.
#[doc(hidden)] pub const CONTAINER_CLASS: &[u16] = &[
    b'R' as u16, b'u' as u16, b'n' as u16, b'e' as u16, b'N' as u16, b'a' as u16, b't' as u16,
    b'i' as u16, b'v' as u16, b'e' as u16, b'V' as u16, b'i' as u16, b'e' as u16, b'w' as u16,
    b'C' as u16, b'o' as u16, b'n' as u16, b't' as u16, b'a' as u16, b'i' as u16, b'n' as u16,
    b'e' as u16, b'r' as u16, 0,
];

/// Shared per-slot state read by `clip_wndproc` and `container_wndproc` via thread-local registry
/// (avoiding raw pointers in `GWLP_USERDATA`).
#[doc(hidden)] pub struct SlotWndState {
    #[doc(hidden)] pub id: NativeViewId,
    #[doc(hidden)] pub hit_enabled: Cell<bool>,
    #[doc(hidden)] pub clip_alive: Cell<bool>,
    #[doc(hidden)] pub container_alive: Cell<bool>,
    #[doc(hidden)] pub inbox: RefCell<Option<Weak<FocusInbox>>>,
}

impl SlotWndState {
    #[doc(hidden)] pub fn new(id: NativeViewId) -> Rc<Self> {
        Rc::new(Self {
            id,
            hit_enabled: Cell::new(true),
            clip_alive: Cell::new(true),
            container_alive: Cell::new(true),
            inbox: RefCell::new(None),
        })
    }
}

thread_local! {
    /// Thread-local map from `clip_hwnd`/`container_hwnd` (`hwnd.addr()`) to weak slot state.
    ///
    /// HWND addresses are trusted OS handles, so Fx skips SipHash; the `const` initializer
    /// drops the lazy-init check from every lookup.
    static SLOTS: RefCell<FxHashMap<usize, Weak<SlotWndState>>> =
        const { RefCell::new(FxHashMap::with_hasher(FxBuildHasher)) };
    /// Thread-local hidden `HWND_MESSAGE` parent holding detached/unmounted `clip_hwnd`s.
    static PARKING: RefCell<Weak<ParkingWindow>> = const { RefCell::new(Weak::new()) };
}

#[doc(hidden)] pub fn register_hwnd(hwnd: HWND, state: &Rc<SlotWndState>) {
    if hwnd.is_null() {
        return;
    }
    SLOTS.with(|m| {
        m.borrow_mut().insert(hwnd.addr(), Rc::downgrade(state));
    });
}

#[doc(hidden)] pub fn unregister_hwnd(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    let _ = SLOTS.try_with(|m| {
        m.borrow_mut().remove(&hwnd.addr());
    });
}

fn lookup_slot(hwnd: HWND) -> Option<Rc<SlotWndState>> {
    if hwnd.is_null() {
        return None;
    }
    SLOTS
        .try_with(|m| m.borrow().get(&hwnd.addr()).and_then(Weak::upgrade))
        .ok()
        .flatten()
}

/// Hidden per-thread `HWND_MESSAGE` window that owns unmounted or detached `clip_hwnd`s so they
/// remain `WS_CHILD` windows at all times and survive host window destruction without leaks.
///
/// Destroyed automatically when the last live [`super::Backend`] on the thread drops.
#[doc(hidden)] pub struct ParkingWindow {
    hwnd: HWND,
}

impl ParkingWindow {
    #[doc(hidden)] pub fn acquire(instance: HMODULE) -> Option<Rc<Self>> {
        if let Some(existing) = PARKING
            .try_with(|slot| slot.borrow().upgrade())
            .ok()
            .flatten()
            .filter(|p| is_live_hwnd(p.hwnd))
        {
            return Some(existing);
        }
        // SAFETY: `PARKING_CLASS` is NUL-terminated and registered by `ensure_classes`; creates a
        // hidden message-only window owned by the current thread and destroyed in `Drop`.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                PARKING_CLASS.as_ptr(),
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                ptr::null_mut(),
                instance,
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        let parking = Rc::new(Self { hwnd });
        let _ = PARKING.try_with(|slot| {
            *slot.borrow_mut() = Rc::downgrade(&parking);
        });
        Some(parking)
    }

    #[inline]
    #[doc(hidden)] pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for ParkingWindow {
    fn drop(&mut self) {
        if is_live_hwnd(self.hwnd) {
            // SAFETY: `self.hwnd` is our thread-owned message-only parking window; every `Backend`
            // destroys its own `clip_hwnd` in `Backend::drop` before its `Rc<ParkingWindow>` drops.
            unsafe {
                DestroyWindow(self.hwnd);
            }
        }
    }
}

fn register_class(
    instance: HMODULE,
    class_name: &'static [u16],
    wndproc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> bool {
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: ptr::null_mut(),
        hCursor: ptr::null_mut(),
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: ptr::null_mut(),
    };
    // SAFETY: `wc` is fully initialized with a static NUL-terminated class name and a valid
    // `extern "system"` window procedure.
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom != 0 {
        return true;
    }
    // SAFETY: `GetLastError` reads thread-local Win32 error state.
    unsafe { GetLastError() == ERROR_CLASS_ALREADY_EXISTS }
}

/// Registers the three Rune native view Win32 window classes once per process.
#[doc(hidden)] pub fn ensure_classes(instance: HMODULE) -> bool {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    *REGISTERED.get_or_init(|| {
        register_class(instance, PARKING_CLASS, parking_wndproc)
            && register_class(instance, CLIP_CLASS, clip_wndproc)
            && register_class(instance, CONTAINER_CLASS, container_wndproc)
    })
}

/// Portable 32/64-bit `GetWindowLongPtrW` wrapper.
#[inline]
#[doc(hidden)] pub unsafe fn get_window_long_ptr(hwnd: HWND, index: i32) -> isize {
    #[cfg(target_pointer_width = "64")]
    // SAFETY: caller guarantees `hwnd` is a live window and `index` is a valid Win32 offset.
    unsafe {
        rune_win32::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, index)
    }
    #[cfg(target_pointer_width = "32")]
    // SAFETY: caller guarantees `hwnd` is a live window and `index` is a valid Win32 offset.
    unsafe {
        rune_win32::Win32::UI::WindowsAndMessaging::GetWindowLongW(hwnd, index) as isize
    }
}

/// Portable 32/64-bit `SetWindowLongPtrW` wrapper.
#[inline]
#[doc(hidden)] pub unsafe fn set_window_long_ptr(hwnd: HWND, index: i32, value: isize) -> isize {
    #[cfg(target_pointer_width = "64")]
    // SAFETY: caller guarantees `hwnd` is a live thread-owned window and `index` is valid.
    unsafe {
        rune_win32::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(hwnd, index, value)
    }
    #[cfg(target_pointer_width = "32")]
    // SAFETY: caller guarantees `hwnd` is a live thread-owned window and `index` is valid.
    unsafe {
        rune_win32::Win32::UI::WindowsAndMessaging::SetWindowLongW(hwnd, index, value as i32)
            as isize
    }
}

/// Resizes a single live direct child `HWND` to `(0, 0, w, h)` in its parent's client area.
///
/// Same-process children resize synchronously to stay tear-free with the host container; children
/// owned by another process receive `SWP_ASYNCWINDOWPOS` so `SetWindowPos` posts the resize
/// asynchronously when the foreign thread runs on a separate unattached input queue (preventing
/// synchronous cross-process `SendMessage` stalls during `WM_SIZE` / `WM_PARENTNOTIFY`). Win32
/// input-queue attachment (explicit `AttachThreadInput` or implicit cross-process parent/child
/// input attachment) can still synchronize the two threads.
fn resize_child_hwnd(child: HWND, current_pid: u32, w: i32, h: i32) {
    let mut child_pid = 0u32;
    // SAFETY: `GetWindowThreadProcessId` accepts any `HWND` and writes the owning process ID into
    // `child_pid`, returning `0` if `child` is no longer a live window.
    let child_tid = unsafe { GetWindowThreadProcessId(child, &raw mut child_pid) };
    let Some(use_async) = child_resize_uses_async_pos(current_pid, child_tid, child_pid) else {
        return;
    };
    let mut flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
    if use_async {
        flags |= SWP_ASYNCWINDOWPOS;
    }
    // SAFETY: `child` was confirmed live by `GetWindowThreadProcessId`; `SetWindowPos` resizes it
    // without changing Z-order or stealing activation, passing `SWP_ASYNCWINDOWPOS` across processes
    // to post asynchronously when input queues are unattached (input-queue attachment can still
    // synchronize the two threads).
    unsafe {
        SetWindowPos(child, ptr::null_mut(), 0, 0, w, h, flags);
    }
}

/// Resizes every direct child `HWND` of `container` to fill `container`'s current client rect.
#[doc(hidden)] pub fn resize_direct_children(container: HWND) {
    if !is_live_hwnd(container) {
        return;
    }
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: `container` is a live `HWND` owned by this thread; `rc` is a valid out-pointer.
    if unsafe { GetClientRect(container, &raw mut rc) } == 0 {
        return;
    }
    let w = rc.right.saturating_sub(rc.left).max(0);
    let h = rc.bottom.saturating_sub(rc.top).max(0);
    // SAFETY: `GetCurrentProcessId` is a read-only query for the current process ID.
    let current_pid = unsafe { GetCurrentProcessId() };
    // SAFETY: `GetWindow(container, GW_CHILD)` walks `container`'s direct children on the UI
    // thread; each live child is resized without altering Z-order or activation.
    unsafe {
        let mut child = GetWindow(container, GW_CHILD);
        let mut count = 0usize;
        while !child.is_null() && count < MAX_DIRECT_CHILDREN {
            let next = GetWindow(child, GW_HWNDNEXT);
            if is_live_hwnd(child) {
                resize_child_hwnd(child, current_pid, w, h);
            }
            child = next;
            count += 1;
        }
    }
}

#[doc(hidden)] pub fn resize_single_child_to_client(container: HWND, child: HWND) {
    if !is_live_hwnd(container) || !is_live_hwnd(child) {
        return;
    }
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: `container` is a live `HWND`; `rc` is a valid out-pointer.
    if unsafe { GetClientRect(container, &raw mut rc) } == 0 {
        return;
    }
    let w = rc.right.saturating_sub(rc.left).max(0);
    let h = rc.bottom.saturating_sub(rc.top).max(0);
    if w == 0 && h == 0 {
        return;
    }
    // SAFETY: `GetCurrentProcessId` is a read-only query for the current process ID.
    let current_pid = unsafe { GetCurrentProcessId() };
    resize_child_hwnd(child, current_pid, w, h);
}

unsafe extern "system" fn parking_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: forwards message to Win32 default window procedure; wrapped in `catch_unwind` so no
    // panic can ever unwind across the FFI boundary.
    catch_unwind(AssertUnwindSafe(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }))
        .unwrap_or(0)
}

unsafe extern "system" fn clip_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = catch_unwind(AssertUnwindSafe(|| {
        match msg {
            WM_ERASEBKGND => return 1,
            WM_NCHITTEST => {
                if lookup_slot(hwnd).is_some_and(|s| !s.hit_enabled.get()) {
                    return HTTRANSPARENT as LRESULT;
                }
            }
            WM_NCDESTROY => {
                if let Some(slot) = lookup_slot(hwnd) {
                    slot.clip_alive.set(false);
                }
                unregister_hwnd(hwnd);
            }
            _ => {}
        }
        // SAFETY: `hwnd` is the live window receiving this Win32 message.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }));
    match result {
        Ok(ret) => ret,
        Err(_) => {
            eprintln!("rune: Win32 native view clip WndProc panicked");
            // SAFETY: fallback to default Win32 handler after catching panic across FFI.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

unsafe extern "system" fn container_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = catch_unwind(AssertUnwindSafe(|| {
        match msg {
            WM_ERASEBKGND => return 1,
            WM_SIZE => {
                resize_direct_children(hwnd);
                return 0;
            }
            WM_PARENTNOTIFY => {
                let event = (wparam & 0xFFFF) as u32;
                if event == WM_CREATE {
                    let child = lparam as HWND;
                    resize_single_child_to_client(hwnd, child);
                }
            }
            WM_NCHITTEST => {
                if lookup_slot(hwnd).is_some_and(|s| !s.hit_enabled.get()) {
                    return HTTRANSPARENT as LRESULT;
                }
            }
            WM_KEYDOWN => {
                let vk = (wparam & 0xFFFF) as u16;
                // SAFETY: `GetKeyState` reads the calling thread's synchronous key state.
                let (shift, ctrl, alt) = unsafe {
                    (
                        (GetKeyState(VK_SHIFT as i32) as u16 & 0x8000) != 0,
                        (GetKeyState(VK_CONTROL as i32) as u16 & 0x8000) != 0,
                        (GetKeyState(VK_MENU as i32) as u16 & 0x8000) != 0,
                    )
                };
                if let Some(dir) = classify_tab_key(vk, shift, ctrl, alt, VK_TAB)
                    && let Some(slot) = lookup_slot(hwnd)
                    && slot.hit_enabled.get()
                    && let Some(inbox) = slot.inbox.borrow().as_ref().and_then(Weak::upgrade)
                {
                    inbox.push(PlatformFocusEvent::TabbedOut { view: slot.id, dir });
                    return 0;
                }
            }
            WM_NCDESTROY => {
                if let Some(slot) = lookup_slot(hwnd) {
                    slot.container_alive.set(false);
                }
                unregister_hwnd(hwnd);
            }
            _ => {}
        }
        // SAFETY: `hwnd` is the live window receiving this Win32 message.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }));
    match result {
        Ok(ret) => ret,
        Err(_) => {
            eprintln!("rune: Win32 native view container WndProc panicked");
            // SAFETY: fallback to default Win32 handler after catching panic across FFI.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}
