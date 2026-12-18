#![cfg(target_os = "windows")]
#![allow(unsafe_code)]

//! Compile-time ABI checks and live thread-local `WH_CALLWNDPROC` hook verification
//! for `CWPSTRUCT`, `WH_CALLWNDPROC`, `WM_APPCOMMAND`, `XBUTTON1`, `XBUTTON2`, and `VK_0`.

use core::mem::{align_of, offset_of, size_of};
use std::cell::{Cell, RefCell};
use std::ptr;
use std::sync::Once;

use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use rune_win32::Win32::System::LibraryLoader::GetModuleHandleW;
use rune_win32::Win32::System::Threading::GetCurrentThreadId;
use rune_win32::Win32::UI::{
    Input::KeyboardAndMouse::{VK_0, VK_NUMPAD0, VK_XBUTTON1, VK_XBUTTON2},
    WindowsAndMessaging::{
        CWPSTRUCT, CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, HC_ACTION,
        HHOOK, HWND_MESSAGE, RegisterClassExW, SendMessageW, SetWindowsHookExW,
        UnhookWindowsHookEx, WH_CALLWNDPROC, WM_APP, WM_APPCOMMAND, WNDCLASSEXW, XBUTTON1,
        XBUTTON2,
    },
};
use rune_win32::w;

// Verify exact SDK values, widths, signedness, and parity against `windows-sys` 0.61.2
// at compile time on every checked Windows architecture.
const _: () = {
    const _VK_0_TY: u16 = VK_0;
    const _WH_CALLWNDPROC_TY: i32 = WH_CALLWNDPROC;
    const _WM_APPCOMMAND_TY: u32 = WM_APPCOMMAND;
    const _XBUTTON1_TY: u16 = XBUTTON1;
    const _XBUTTON2_TY: u16 = XBUTTON2;

    assert!(VK_0 == 0x30u16);
    assert!(VK_0 == windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_0);
    assert!(VK_0 != VK_NUMPAD0);

    assert!(WH_CALLWNDPROC == 4i32);
    assert!(WH_CALLWNDPROC == windows_sys::Win32::UI::WindowsAndMessaging::WH_CALLWNDPROC);

    assert!(WM_APPCOMMAND == 0x0319u32);
    assert!(WM_APPCOMMAND == windows_sys::Win32::UI::WindowsAndMessaging::WM_APPCOMMAND);

    assert!(XBUTTON1 == 1u16);
    assert!(XBUTTON2 == 2u16);
    assert!(XBUTTON1 == windows_sys::Win32::UI::WindowsAndMessaging::XBUTTON1);
    assert!(XBUTTON2 == windows_sys::Win32::UI::WindowsAndMessaging::XBUTTON2);
    assert!(XBUTTON1 != VK_XBUTTON1);
    assert!(XBUTTON2 != VK_XBUTTON2);

    type SysCwp = windows_sys::Win32::UI::WindowsAndMessaging::CWPSTRUCT;
    assert!(size_of::<CWPSTRUCT>() == size_of::<SysCwp>());
    assert!(align_of::<CWPSTRUCT>() == align_of::<SysCwp>());
    assert!(offset_of!(CWPSTRUCT, lParam) == offset_of!(SysCwp, lParam));
    assert!(offset_of!(CWPSTRUCT, wParam) == offset_of!(SysCwp, wParam));
    assert!(offset_of!(CWPSTRUCT, message) == offset_of!(SysCwp, message));
    assert!(offset_of!(CWPSTRUCT, hwnd) == offset_of!(SysCwp, hwnd));

    #[cfg(target_pointer_width = "64")]
    {
        assert!(size_of::<CWPSTRUCT>() == 32);
        assert!(align_of::<CWPSTRUCT>() == 8);
        assert!(offset_of!(CWPSTRUCT, lParam) == 0);
        assert!(offset_of!(CWPSTRUCT, wParam) == 8);
        assert!(offset_of!(CWPSTRUCT, message) == 16);
        assert!(offset_of!(CWPSTRUCT, hwnd) == 24);
    }

    #[cfg(target_pointer_width = "32")]
    {
        assert!(size_of::<CWPSTRUCT>() == 16);
        assert!(align_of::<CWPSTRUCT>() == 4);
        assert!(offset_of!(CWPSTRUCT, lParam) == 0);
        assert!(offset_of!(CWPSTRUCT, wParam) == 4);
        assert!(offset_of!(CWPSTRUCT, message) == 8);
        assert!(offset_of!(CWPSTRUCT, hwnd) == 12);
    }
};

const TEST_MSG: u32 = WM_APP + 0x42;
const TEST_WPARAM: WPARAM = VK_0 as WPARAM;
const TEST_LPARAM: LPARAM = ((XBUTTON2 as usize) << 16 | (XBUTTON1 as usize)) as LPARAM;
const TEST_WNDPROC_RESULT: LRESULT = 0x1357;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookSlot {
    Outer,
    Inner,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HookObservation {
    slot: HookSlot,
    hwnd_addr: usize,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    same_thread: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WndProcObservation {
    hwnd_addr: usize,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
}

thread_local! {
    static TARGET_HWND_ADDR: Cell<usize> = const { Cell::new(0) };
    static INNER_HOOK: Cell<HHOOK> = const { Cell::new(ptr::null_mut()) };
    static OUTER_HOOK: Cell<HHOOK> = const { Cell::new(ptr::null_mut()) };
    static HOOK_OBSERVATIONS: RefCell<Vec<HookObservation>> = const { RefCell::new(Vec::new()) };
    static WNDPROC_OBSERVATION: Cell<Option<WndProcObservation>> = const { Cell::new(None) };
}

fn record_hook_observation(slot: HookSlot, code: i32, wparam: WPARAM, lparam: LPARAM) {
    if code != HC_ACTION as i32 || lparam == 0 {
        return;
    }
    let target_addr = TARGET_HWND_ADDR.with(Cell::get);
    if target_addr == 0 {
        return;
    }

    // Read the borrowed `CWPSTRUCT` by value strictly within the hook callback;
    // never retain the OS-supplied pointer past callback return.
    let cwp_ptr = ptr::with_exposed_provenance::<CWPSTRUCT>(lparam as usize);
    // SAFETY: In a `WH_CALLWNDPROC` callback with `code == HC_ACTION` and non-zero `lparam`,
    // Win32 supplies a valid aligned pointer to `CWPSTRUCT` for the duration of the callback.
    let cwp = unsafe { cwp_ptr.read() };

    if cwp.hwnd.addr() == target_addr && cwp.message == TEST_MSG {
        HOOK_OBSERVATIONS.with(|obs| {
            obs.borrow_mut().push(HookObservation {
                slot,
                hwnd_addr: cwp.hwnd.addr(),
                message: cwp.message,
                wparam: cwp.wParam,
                lparam: cwp.lParam,
                same_thread: wparam != 0,
            });
        });
    }
}

unsafe extern "system" fn outer_callwndproc_hook(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    record_hook_observation(HookSlot::Outer, code, wparam, lparam);
    let hhk = OUTER_HOOK.with(Cell::get);
    // SAFETY: Forwarding to the next hook in the thread's `WH_CALLWNDPROC` chain.
    unsafe { CallNextHookEx(hhk, code, wparam, lparam) }
}

unsafe extern "system" fn inner_callwndproc_hook(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    record_hook_observation(HookSlot::Inner, code, wparam, lparam);
    let hhk = INNER_HOOK.with(Cell::get);
    // SAFETY: Forwarding to the next hook in the thread's `WH_CALLWNDPROC` chain.
    unsafe { CallNextHookEx(hhk, code, wparam, lparam) }
}

unsafe extern "system" fn test_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == TEST_MSG {
        WNDPROC_OBSERVATION.with(|cell| {
            cell.set(Some(WndProcObservation {
                hwnd_addr: hwnd.addr(),
                message: msg,
                wparam,
                lparam,
            }));
        });
        return TEST_WNDPROC_RESULT;
    }
    // SAFETY: Standard Win32 default handling for all other window messages.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

struct WindowGuard(HWND);

impl Drop for WindowGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was created on this thread by `CreateWindowExW`.
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }
}

struct HookGuard {
    hhk: HHOOK,
    slot: &'static std::thread::LocalKey<Cell<HHOOK>>,
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        self.slot.with(|cell| cell.set(ptr::null_mut()));
        if !self.hhk.is_null() {
            // SAFETY: `self.hhk` was installed on this thread by `SetWindowsHookExW`.
            let _ = unsafe { UnhookWindowsHookEx(self.hhk) };
        }
    }
}

struct ThreadStateReset;

impl Drop for ThreadStateReset {
    fn drop(&mut self) {
        TARGET_HWND_ADDR.with(|cell| cell.set(0));
        HOOK_OBSERVATIONS.with(|obs| obs.borrow_mut().clear());
        WNDPROC_OBSERVATION.with(|cell| cell.set(None));
    }
}

#[test]
fn cwpstruct_default_is_zeroed() {
    let cwp = CWPSTRUCT::default();
    assert_eq!(cwp.lParam, 0);
    assert_eq!(cwp.wParam, 0);
    assert_eq!(cwp.message, 0);
    assert!(cwp.hwnd.is_null());
}

#[test]
fn thread_local_callwndproc_hook_observes_message_and_preserves_chain() {
    let class_name = w!("RuneWin32CallWndProcHookTest");
    // SAFETY: Null module name returns the current executable's HMODULE.
    let hinstance = unsafe { GetModuleHandleW(ptr::null()) };
    assert!(!hinstance.is_null(), "GetModuleHandleW returned null");

    static REGISTER_CLASS: Once = Once::new();
    REGISTER_CLASS.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(test_wndproc),
            hInstance: hinstance,
            lpszClassName: class_name,
            ..Default::default()
        };
        // SAFETY: `wc` is fully initialized with a valid static UTF-16 class name and wndproc.
        let atom = unsafe { RegisterClassExW(&wc) };
        assert_ne!(atom, 0, "RegisterClassExW failed");
    });

    // SAFETY: Creates a private message-only window on the calling thread.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name,
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            ptr::null_mut(),
            hinstance,
            ptr::null(),
        )
    };
    assert!(!hwnd.is_null(), "CreateWindowExW failed");
    let _window = WindowGuard(hwnd);
    let _reset = ThreadStateReset;

    TARGET_HWND_ADDR.with(|cell| cell.set(hwnd.addr()));
    HOOK_OBSERVATIONS.with(|obs| obs.borrow_mut().clear());
    WNDPROC_OBSERVATION.with(|cell| cell.set(None));

    // SAFETY: Returns the calling thread's Win32 identifier.
    let thread_id = unsafe { GetCurrentThreadId() };

    // Install inner hook first, then outer hook; Win32 invokes outer -> inner -> wndproc.
    // SAFETY: Installs a thread-local `WH_CALLWNDPROC` hook for the calling thread.
    let inner_hhk = unsafe {
        SetWindowsHookExW(
            WH_CALLWNDPROC,
            Some(inner_callwndproc_hook),
            ptr::null_mut(),
            thread_id,
        )
    };
    assert!(!inner_hhk.is_null(), "SetWindowsHookExW (inner) failed");
    INNER_HOOK.with(|cell| cell.set(inner_hhk));
    let _inner_guard = HookGuard {
        hhk: inner_hhk,
        slot: &INNER_HOOK,
    };

    // SAFETY: Installs a second thread-local `WH_CALLWNDPROC` hook ahead of `inner_hhk`.
    let outer_hhk = unsafe {
        SetWindowsHookExW(
            WH_CALLWNDPROC,
            Some(outer_callwndproc_hook),
            ptr::null_mut(),
            thread_id,
        )
    };
    assert!(!outer_hhk.is_null(), "SetWindowsHookExW (outer) failed");
    OUTER_HOOK.with(|cell| cell.set(outer_hhk));
    let _outer_guard = HookGuard {
        hhk: outer_hhk,
        slot: &OUTER_HOOK,
    };

    // SAFETY: Sends a private `WM_APP`-range message with scalar payloads to our live window.
    let result = unsafe { SendMessageW(hwnd, TEST_MSG, TEST_WPARAM, TEST_LPARAM) };
    assert_eq!(result, TEST_WNDPROC_RESULT);

    let expected_wndproc = WndProcObservation {
        hwnd_addr: hwnd.addr(),
        message: TEST_MSG,
        wparam: TEST_WPARAM,
        lparam: TEST_LPARAM,
    };
    assert_eq!(WNDPROC_OBSERVATION.with(Cell::get), Some(expected_wndproc));

    let observations = HOOK_OBSERVATIONS.with(|obs| obs.borrow().clone());
    assert_eq!(
        observations,
        vec![
            HookObservation {
                slot: HookSlot::Outer,
                hwnd_addr: hwnd.addr(),
                message: TEST_MSG,
                wparam: TEST_WPARAM,
                lparam: TEST_LPARAM,
                same_thread: true,
            },
            HookObservation {
                slot: HookSlot::Inner,
                hwnd_addr: hwnd.addr(),
                message: TEST_MSG,
                wparam: TEST_WPARAM,
                lparam: TEST_LPARAM,
                same_thread: true,
            },
        ],
    );
}
