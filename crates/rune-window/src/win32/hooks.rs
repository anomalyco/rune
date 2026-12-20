//! Bitmask-gated per-window `RuneWndProc` hook slots, re-entrancy-safe `LIVE_WINDOWS` registry,
//! native `MouseActivateTracker`, pointer-sample scoping, and standalone test HWND creation.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Mutex;

use rune_alloc::bitflags;
use rune_core::{FxBuildHasher, FxHashMap};
use rune_win32::Win32::Foundation::{HWND, LPARAM, WPARAM};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    DM_POINTERHITTEST, HTCLIENT, MA_ACTIVATE, PostMessageW, WM_ACTIVATE, WM_ACTIVATEAPP,
    WM_COMMAND, WM_ENTERMENULOOP, WM_EXITMENULOOP, WM_GETOBJECT, WM_IME_COMPOSITION,
    WM_IME_ENDCOMPOSITION, WM_IME_NOTIFY, WM_IME_REQUEST, WM_IME_STARTCOMPOSITION,
    WM_INPUTLANGCHANGE, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MBUTTONDBLCLK,
    WM_MBUTTONDOWN, WM_NCACTIVATE, WM_PASTE, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_SETFOCUS,
    WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED, WM_WTSSESSION_CHANGE,
    WM_XBUTTONDBLCLK, WM_XBUTTONDOWN,
};

use crate::event::WindowEvent;
use crate::platform::windows::{
    SystemSettingsHook, Win32A11yHook, Win32ChromeHook, Win32DirectManipulationHook,
    Win32HookOutcome, Win32ImeHook, Win32MenuHook, Win32NativeViewHook, Win32Next,
    Win32OverlayHook, Win32PointerSample, Win32PopupParentHook, Win32ResizeModalHook,
    Win32WtsSessionHook, hiword_u16, loword_u16,
};
use crate::window::WindowId;

use super::dark_mode::try_theme;
use super::event_loop::DEFERRED_ACTION_MSG_ID;
pub(crate) use super::standalone::{
    create_standalone_hwnd, destroy_standalone_hwnd, dispatch_standalone_mouse_button,
    make_standalone_window_data, send_standalone_kill_focus, send_standalone_mouse_activate,
    send_standalone_wm_paste, take_standalone_init_flags,
};
#[cfg(test)]
pub(crate) use super::standalone::send_standalone_message;
use super::state::WindowFlags;
use super::window::Win32Window;
use super::wndproc::WindowData;
use super::ignore;

bitflags! {
    /// Fast bitmask of installed hooks on a window (0 `RefCell` borrows when bits are clear).
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    pub(crate) struct HookMask: u16 {
        const POPUP_PARENT = 1 << 0;
        const NATIVE_VIEW  = 1 << 1;
        const A11Y         = 1 << 2;
        const DIRECT_MANIP = 1 << 3;
        const IME          = 1 << 4;
        const OVERLAY      = 1 << 5;
        const CHROME       = 1 << 6;
        const RESIZE_MODAL = 1 << 7;
        const MENU         = 1 << 8;
        const WTS_SESSION  = 1 << 9;
        const PASTE        = 1 << 10;
        const TASKBAR_BTN  = 1 << 11;
    }
}

crate::impl_flags_debug!(HookMask);

/// Button family for pairing `WM_MOUSEACTIVATE` with the client button-down message that follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ButtonDownKind {
    Left,
    Right,
    Middle,
    X,
}

#[inline]
pub(crate) const fn button_down_kind(msg: u32) -> Option<ButtonDownKind> {
    match msg {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => Some(ButtonDownKind::Left),
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => Some(ButtonDownKind::Right),
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => Some(ButtonDownKind::Middle),
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK => Some(ButtonDownKind::X),
        _ => None,
    }
}

static SYSTEM_SETTINGS_HOOK: Mutex<Option<SystemSettingsHook>> = Mutex::new(None);

thread_local! {
    /// Live `RuneWndProc` windows on the calling UI thread, registered in `WM_NCCREATE` and
    /// removed in `WM_NCDESTROY`.
    static LIVE_WINDOWS: RefCell<FxHashMap<isize, NonNull<WindowData>>> =
        const { RefCell::new(FxHashMap::with_hasher(FxBuildHasher)) };
    /// Active `(hwnd, x, y)` physical client point while a mouse button message is dispatching.
    static ACTIVE_PRESS_POINT: Cell<Option<(isize, i32, i32)>> = const { Cell::new(None) };
    /// Active `(hwnd, activated)` flag while a mouse button-down message is dispatching.
    static ACTIVE_BUTTON_ACTIVATED: Cell<Option<(isize, bool)>> = const { Cell::new(None) };
    /// Active `(pointer_id, sample)` while a `WM_TOUCH` / `WM_POINTER*` (or buffered touch) event dispatches.
    static ACTIVE_POINTER_SAMPLE: Cell<Option<(Option<u32>, Win32PointerSample)>> = const { Cell::new(None) };
}

/// RAII guard pinning `WindowData` via `recurse_depth` across message dispatch or unwind.
pub(crate) struct RecurseDepthGuard(*mut WindowData);

impl RecurseDepthGuard {
    /// # Safety
    /// `ptr` must address a live UI-thread `WindowData` allocation that stays valid while
    /// `recurse_depth > 0`.
    #[inline]
    pub(crate) unsafe fn enter(ptr: *mut WindowData) -> Self {
        // SAFETY: caller guarantees `ptr` is live on this UI thread.
        let wd = unsafe { &*ptr };
        wd.recurse_depth.set(wd.recurse_depth.get() + 1);
        Self(ptr)
    }
}

impl Drop for RecurseDepthGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` stays allocated until `recurse_depth` reaches 0 after `WM_NCDESTROY`.
        let wd = unsafe { &*self.0 };
        let depth = wd.recurse_depth.get() - 1;
        wd.recurse_depth.set(depth);
        if wd.userdata_removed.get() && depth == 0 {
            // SAFETY: last active frame after `WM_NCDESTROY` cleared `GWL_USERDATA`.
            drop(unsafe { Box::from_raw(self.0) });
        }
    }
}

/// RAII guard scoping `ACTIVE_PRESS_POINT` (and optional `ACTIVE_BUTTON_ACTIVATED`) across nested dispatch.
pub(crate) struct PressPointScope {
    prev_point: Option<(isize, i32, i32)>,
    prev_activated: Option<Option<(isize, bool)>>,
}

impl PressPointScope {
    pub(crate) fn enter(hwnd: HWND, x: i32, y: i32, activated: Option<bool>) -> Self {
        let raw = hwnd as isize;
        let prev_point = ACTIVE_PRESS_POINT.replace(Some((raw, x, y)));
        let prev_activated = activated.map(|act| ACTIVE_BUTTON_ACTIVATED.replace(Some((raw, act))));
        Self { prev_point, prev_activated }
    }
}

impl Drop for PressPointScope {
    fn drop(&mut self) {
        if let Some(prev) = self.prev_activated {
            ACTIVE_BUTTON_ACTIVATED.set(prev);
        }
        ACTIVE_PRESS_POINT.set(self.prev_point);
    }
}

/// RAII guard scoping `ACTIVE_POINTER_SAMPLE` around `WindowEvent::Touch` delivery.
pub(crate) struct PointerSampleScope {
    prev: Option<(Option<u32>, Win32PointerSample)>,
}

impl PointerSampleScope {
    pub(crate) fn enter(sample: Option<(Option<u32>, Win32PointerSample)>) -> Self {
        let prev = ACTIVE_POINTER_SAMPLE.replace(sample);
        Self { prev }
    }
}

impl Drop for PointerSampleScope {
    fn drop(&mut self) {
        ACTIVE_POINTER_SAMPLE.set(self.prev);
    }
}

pub(crate) fn current_pointer_sample() -> Option<Win32PointerSample> {
    ACTIVE_POINTER_SAMPLE.get().map(|(_, s)| s)
}

pub(crate) fn current_pointer_sample_for(pointer_id: u32) -> Option<Win32PointerSample> {
    match ACTIVE_POINTER_SAMPLE.get() {
        Some((Some(id), s)) if id == pointer_id => Some(s),
        Some((None, s)) => Some(s),
        _ => None,
    }
}

pub(crate) fn with_pointer_sample_for_test<R>(
    pointer_id: Option<u32>,
    sample: Option<Win32PointerSample>,
    f: impl FnOnce() -> R,
) -> R {
    let _scope = PointerSampleScope::enter(sample.map(|s| (pointer_id, s)));
    f()
}

pub(crate) fn set_system_settings_hook(hook: Option<SystemSettingsHook>) {
    *SYSTEM_SETTINGS_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = hook;
}

/// Reads a bounded NUL-terminated UTF-16 `WM_SETTINGCHANGE` area name into `buf`.
pub(crate) unsafe fn read_setting_change_area(
    lparam: LPARAM,
    buf: &mut [u16; 128],
) -> Option<&[u16]> {
    if lparam == 0 {
        return None;
    }
    let ptr = std::ptr::with_exposed_provenance::<u16>(lparam as usize);
    let mut len = 0usize;
    while len < buf.len() {
        // SAFETY: `lparam` on `WM_SETTINGCHANGE` addresses a NUL-terminated UTF-16 string.
        let ch = unsafe { *ptr.add(len) };
        if ch == 0 {
            break;
        }
        buf[len] = ch;
        len += 1;
    }
    Some(&buf[..len])
}

pub(crate) unsafe fn handle_system_settings_change(
    window: HWND,
    window_id: WindowId,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    userdata: &WindowData,
) {
    let mut run_theme_check = || {
        let follow_system_theme =
            msg == WM_SETTINGCHANGE && userdata.window_state_lock().preferred_theme.is_none();
        if follow_system_theme {
            let new_theme = try_theme(window, None);
            let changed = {
                let mut state = userdata.window_state_lock();
                let diff = state.current_theme != new_theme;
                state.current_theme = new_theme;
                diff
            };
            if changed {
                userdata.send_window_event(window_id, WindowEvent::ThemeChanged(new_theme));
            }
        }
    };
    let mut area_buf = [0u16; 128];
    let area = if msg == WM_SETTINGCHANGE {
        // SAFETY: on `WM_SETTINGCHANGE`, `lparam` is null or a NUL-terminated UTF-16 string.
        unsafe { read_setting_change_area(lparam, &mut area_buf) }
    } else {
        None
    };
    let hook = *SYSTEM_SETTINGS_HOOK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hook) = hook {
        hook(window as isize, msg, wparam, area, &mut run_theme_check);
    } else {
        run_theme_check();
    }
    if msg == WM_SETTINGCHANGE {
        let _held = super::cursor::clear_stock_cursor_cache();
        if !userdata.destroyed.load(std::sync::atomic::Ordering::Acquire) {
            super::cursor::reapply_window_cursor(window, &userdata.window_state);
        }
    }
}

pub(crate) fn register_live_window(hwnd: HWND, ptr: NonNull<WindowData>) {
    LIVE_WINDOWS.with(|map| {
        map.borrow_mut().insert(hwnd as isize, ptr);
    });
}

pub(crate) fn unregister_live_window(hwnd: HWND) {
    LIVE_WINDOWS.with(|map| {
        map.borrow_mut().remove(&(hwnd as isize));
    });
}

pub(crate) fn is_rune_hwnd(hwnd: isize) -> bool {
    hwnd != 0 && LIVE_WINDOWS.with(|map| map.borrow().contains_key(&hwnd))
}

/// Runs `f` with `&WindowData` for a live UI-thread `hwnd`, pinning `WindowData` via
/// [`RecurseDepthGuard`] so even a re-entrant `WM_NCDESTROY` or unwind cannot free it prematurely.
pub(crate) fn with_live_window<R>(hwnd: isize, f: impl FnOnce(&WindowData) -> R) -> Option<R> {
    if hwnd == 0 {
        return None;
    }
    let ptr = LIVE_WINDOWS.with(|map| map.borrow().get(&hwnd).copied())?;
    // SAFETY: `ptr` was registered in `LIVE_WINDOWS` on this UI thread and stays allocated
    // while `_guard` holds `recurse_depth > 0`.
    let _guard = unsafe { RecurseDepthGuard::enter(ptr.as_ptr()) };
    // SAFETY: `ptr` is pinned live by `_guard` for the entire call to `f`.
    Some(f(unsafe { ptr.as_ref() }))
}

pub(crate) fn current_hwnd_button_press_point(hwnd: isize) -> Option<(i32, i32)> {
    ACTIVE_PRESS_POINT.get().filter(|&(h, _, _)| h == hwnd).map(|(_, x, y)| (x, y))
}

pub(crate) fn current_hwnd_button_activated(hwnd: isize) -> Option<bool> {
    ACTIVE_BUTTON_ACTIVATED.get().filter(|&(h, _)| h == hwnd).map(|(_, act)| act)
}

/// Per-window typed delegate slots owned by [`WindowData`].
#[derive(Default)]
pub(crate) struct WindowHooks {
    mask: Cell<HookMask>,
    next_token: Cell<u64>,
    popup_parents: RefCell<Vec<(u64, Rc<dyn Win32PopupParentHook>)>>,
    native_view: RefCell<Option<Rc<dyn Win32NativeViewHook>>>,
    a11y: RefCell<Option<Rc<dyn Win32A11yHook>>>,
    direct_manipulation: RefCell<Option<Rc<dyn Win32DirectManipulationHook>>>,
    ime: RefCell<Option<Rc<dyn Win32ImeHook>>>,
    overlay: RefCell<Option<Rc<dyn Win32OverlayHook>>>,
    chrome: RefCell<Option<Rc<dyn Win32ChromeHook>>>,
    resize_modal: RefCell<Option<Rc<dyn Win32ResizeModalHook>>>,
    menu: RefCell<Option<Rc<dyn Win32MenuHook>>>,
    wts_session: Cell<Option<Win32WtsSessionHook>>,
    taskbar_button_created: RefCell<Option<Rc<dyn Fn(isize)>>>,
    paste_pending: Cell<u32>,
    paste_cap: Cell<u32>,
    paste_waker: RefCell<Option<Rc<dyn Fn()>>>,
    deferred_actions: RefCell<VecDeque<(u64, Box<dyn FnOnce(bool)>)>>,
    mouse_activate_pending: Cell<Option<ButtonDownKind>>,
}

impl WindowHooks {
    #[inline]
    pub(crate) fn mask(&self) -> HookMask { self.mask.get() }

    #[inline]
    fn set_bit(&self, bit: HookMask, on: bool) {
        let mut m = self.mask.get();
        m.set(bit, on);
        self.mask.set(m);
    }

    #[inline]
    fn alloc_token(&self) -> u64 {
        let id = self.next_token.get().wrapping_add(1).max(1);
        self.next_token.set(id);
        id
    }

    pub(crate) fn note_mouse_activate(&self, lparam: isize, result: isize) {
        let hit = u32::from(loword_u16(lparam));
        let trigger = u32::from(hiword_u16(lparam));
        if result == MA_ACTIVATE as isize && hit == HTCLIENT {
            self.mouse_activate_pending.set(button_down_kind(trigger));
        } else {
            self.mouse_activate_pending.set(None);
        }
    }

    pub(crate) fn take_pending_mouse_activate(&self, kind: ButtonDownKind) -> bool {
        self.mouse_activate_pending.take() == Some(kind)
    }

    pub(crate) fn clear_mouse_activate(&self) {
        self.mouse_activate_pending.set(None);
    }

    pub(crate) fn on_wm_paste(&self) -> bool {
        if !self.mask.get().contains(HookMask::PASTE) {
            return false;
        }
        let waker = self.paste_waker.borrow().clone();
        let Some(wake) = waker else { return false };
        let cap = self.paste_cap.get().max(1);
        let prev = self.paste_pending.get();
        self.paste_pending.set(prev.saturating_add(1).min(cap));
        if prev == 0 {
            wake();
        }
        true
    }

    pub(crate) fn has_menu(&self) -> bool {
        self.mask.get().contains(HookMask::MENU)
    }

    pub(crate) fn on_menu_command(&self, hwnd: isize, cmd_id: u16) -> bool {
        let hook = self.menu.borrow().clone();
        hook.is_some_and(|h| h.on_menu_command(hwnd, cmd_id))
    }

    pub(crate) fn on_enter_menu_loop(&self, hwnd: isize, is_track_popup_menu: bool) {
        let hook = self.menu.borrow().clone();
        if let Some(h) = hook {
            h.on_enter_menu_loop(hwnd, is_track_popup_menu);
        }
    }

    pub(crate) fn on_exit_menu_loop(&self, hwnd: isize) {
        let hook = self.menu.borrow().clone();
        if let Some(h) = hook {
            h.on_exit_menu_loop(hwnd);
        }
    }

    pub(crate) fn on_wts_session_change(&self, hwnd: isize, wparam: usize) {
        if let Some(hook) = self.wts_session.get() {
            (hook.on_session_change)(hwnd, wparam);
        }
    }

    /// Handles built-in `WM_PASTE`, `WM_COMMAND`, `WM_ENTERMENULOOP`, `WM_EXITMENULOOP`, and
    /// `WM_WTSSESSION_CHANGE` hook arms for `core_wndproc`, returning `Some(0)` when consumed.
    pub(crate) fn handle_core_hook_message(
        &self,
        hwnd: isize,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> Option<isize> {
        match msg {
            WM_PASTE if self.on_wm_paste() => Some(0),
            WM_COMMAND
                if self.has_menu()
                    && lparam == 0
                    && hiword_u16(wparam as isize) == 0
                    && self.on_menu_command(hwnd, loword_u16(wparam as isize)) =>
            {
                Some(0)
            }
            WM_ENTERMENULOOP if self.has_menu() => { self.on_enter_menu_loop(hwnd, wparam != 0); None }
            WM_EXITMENULOOP if self.has_menu() => { self.on_exit_menu_loop(hwnd); None }
            WM_WTSSESSION_CHANGE if self.mask.get().contains(HookMask::WTS_SESSION) => {
                self.on_wts_session_change(hwnd, wparam);
                None
            }
            _ => None,
        }
    }

    pub(crate) fn notify_taskbar_button_created(&self, hwnd: isize) {
        if !self.mask.get().contains(HookMask::TASKBAR_BTN) {
            return;
        }
        let cb = self.taskbar_button_created.borrow().clone();
        if let Some(cb) = cb {
            cb(hwnd);
        }
    }

    pub(crate) fn post_deferred_action(&self, hwnd: HWND, action: Box<dyn FnOnce(bool)>) -> bool {
        let id = self.alloc_token();
        self.deferred_actions.borrow_mut().push_back((id, action));
        // SAFETY: posts registered `DEFERRED_ACTION_MSG_ID` to live UI-thread `hwnd`.
        let posted = unsafe {
            PostMessageW(hwnd, DEFERRED_ACTION_MSG_ID.get(), id as usize, 0)
        };
        if posted == 0 {
            let dropped = {
                let mut q = self.deferred_actions.borrow_mut();
                q.iter().position(|(k, _)| *k == id).and_then(|pos| q.remove(pos))
            };
            drop(dropped);
            return false;
        }
        true
    }

    pub(crate) fn run_deferred_action(&self, id: u64) {
        let action = {
            let mut q = self.deferred_actions.borrow_mut();
            q.iter().position(|(k, _)| *k == id).and_then(|pos| q.remove(pos)).map(|(_, a)| a)
        };
        if let Some(action) = action {
            action(true);
        }
    }

    /// Runs pre-filter hooks (steps 1–5) and `around_message` wrappers (steps 6–8) around `core`.
    pub(crate) fn dispatch(
        &self,
        hwnd: HWND,
        msg: u32,
        wparam: usize,
        lparam: isize,
        core: &mut dyn FnMut(isize) -> isize,
    ) -> isize {
        let mask = self.mask.get();
        if mask.is_empty() {
            return core(lparam);
        }
        let raw_hwnd = hwnd as isize;

        // 1. popup_parents (LIFO reverse order)
        if mask.contains(HookMask::POPUP_PARENT) {
            let hooks: Vec<Rc<dyn Win32PopupParentHook>> =
                self.popup_parents.borrow().iter().rev().map(|(_, h)| Rc::clone(h)).collect();
            for h in hooks {
                if let Win32HookOutcome::Handled(res) = h.on_parent_message(raw_hwnd, msg, wparam, lparam) {
                    return res;
                }
            }
        }

        // 2. native_view
        if mask.contains(HookMask::NATIVE_VIEW) {
            let hook = self.native_view.borrow().clone();
            if let Some(h) = hook {
                if let Win32HookOutcome::Handled(res) = h.on_parent_message(raw_hwnd, msg, wparam, lparam) {
                    return res;
                }
            }
        }

        // 3. a11y (only on relevant UIA/focus/theme messages)
        if mask.contains(HookMask::A11Y)
            && matches!(
                msg,
                WM_GETOBJECT
                    | WM_SETFOCUS
                    | WM_KILLFOCUS
                    | WM_ACTIVATE
                    | WM_ACTIVATEAPP
                    | WM_SETTINGCHANGE
                    | WM_SYSCOLORCHANGE
                    | WM_THEMECHANGED
            )
        {
            let hook = self.a11y.borrow().clone();
            if let Some(h) = hook {
                if let Win32HookOutcome::Handled(res) = h.on_message(raw_hwnd, msg, wparam, lparam) {
                    return res;
                }
            }
        }

        // 4. direct_manipulation (only on DM_POINTERHITTEST)
        if mask.contains(HookMask::DIRECT_MANIP) && msg == DM_POINTERHITTEST {
            let hook = self.direct_manipulation.borrow().clone();
            if let Some(h) = hook {
                if let Win32HookOutcome::Handled(res) = h.on_pointer_hittest(raw_hwnd, wparam, lparam) {
                    return res;
                }
            }
        }

        // 5. ime (only on WM_IME_* / WM_INPUTLANGCHANGE; never WM_IME_SETCONTEXT)
        if mask.contains(HookMask::IME)
            && matches!(
                msg,
                WM_IME_STARTCOMPOSITION
                    | WM_IME_COMPOSITION
                    | WM_IME_ENDCOMPOSITION
                    | WM_IME_NOTIFY
                    | WM_IME_REQUEST
                    | WM_INPUTLANGCHANGE
            )
        {
            let hook = self.ime.borrow().clone();
            if let Some(h) = hook {
                if let Win32HookOutcome::Handled(res) = h.on_ime_message(raw_hwnd, msg, wparam, lparam) {
                    return res;
                }
            }
        }

        // 6 -> 7 -> 8 -> 9 (`overlay` -> `chrome` -> `resize_modal` -> `core`)
        // `Win32Next` only forwards the original OS-delivered `(msg, wparam, lparam)` or, for
        // `WM_NCACTIVATE` only, the documented `lparam = -1` non-client repaint sentinel.
        let overlay = mask.contains(HookMask::OVERLAY).then(|| self.overlay.borrow().clone()).flatten();
        let chrome = mask.contains(HookMask::CHROME).then(|| self.chrome.borrow().clone()).flatten();
        let resize_modal = mask.contains(HookMask::RESIZE_MODAL).then(|| self.resize_modal.borrow().clone()).flatten();

        let eff_lp = |lp: isize, suppress: bool| -> isize {
            if suppress && msg == WM_NCACTIVATE { -1 } else { lp }
        };
        let mut run_resize = |lp: isize| -> isize {
            match &resize_modal {
                Some(h) => {
                    let mut fwd = |sup: bool| core(eff_lp(lp, sup));
                    let mut next = Win32Next::new(&mut fwd);
                    h.around_message(raw_hwnd, msg, wparam, lp, &mut next)
                }
                None => core(lp),
            }
        };
        let mut run_chrome = |lp: isize| -> isize {
            match &chrome {
                Some(h) => {
                    let mut fwd = |sup: bool| run_resize(eff_lp(lp, sup));
                    let mut next = Win32Next::new(&mut fwd);
                    h.around_message(raw_hwnd, msg, wparam, lp, &mut next)
                }
                None => run_resize(lp),
            }
        };
        match &overlay {
            Some(h) => {
                let mut fwd = |sup: bool| run_chrome(eff_lp(lparam, sup));
                let mut next = Win32Next::new(&mut fwd);
                h.around_message(raw_hwnd, msg, wparam, lparam, &mut next)
            }
            None => run_chrome(lparam),
        }
    }

    /// Reentrant-safe teardown of all installed hooks and queued deferred actions on `WM_NCDESTROY`.
    /// Extracts every hook out of its `RefCell` before invoking `on_ncdestroy` or dropping it, and
    /// loop-drains deferred actions strictly AFTER all `on_ncdestroy` callbacks finish.
    pub(crate) fn on_ncdestroy(&self, hwnd: HWND) {
        let raw = hwnd as isize;
        self.mask.set(HookMask::empty());
        self.mouse_activate_pending.set(None);
        self.paste_pending.set(0);
        self.paste_cap.set(0);

        let popups: Vec<_> = { self.popup_parents.borrow_mut().drain(..).collect() };
        let native_view = { self.native_view.borrow_mut().take() };
        let a11y = { self.a11y.borrow_mut().take() };
        let direct_manipulation = { self.direct_manipulation.borrow_mut().take() };
        let ime = { self.ime.borrow_mut().take() };
        let overlay = { self.overlay.borrow_mut().take() };
        let chrome = { self.chrome.borrow_mut().take() };
        let resize_modal = { self.resize_modal.borrow_mut().take() };
        let menu = { self.menu.borrow_mut().take() };
        let wts = self.wts_session.take();
        let paste_waker = { self.paste_waker.borrow_mut().take() };
        let taskbar_cb = { self.taskbar_button_created.borrow_mut().take() };

        drop(paste_waker);
        drop(taskbar_cb);
        for (_, h) in popups.into_iter().rev() {
            ignore(catch_unwind(AssertUnwindSafe(|| h.on_ncdestroy(raw))));
        }
        if let Some(h) = native_view { ignore(catch_unwind(AssertUnwindSafe(|| h.on_ncdestroy(raw)))); }
        if let Some(h) = a11y { ignore(catch_unwind(AssertUnwindSafe(|| h.on_ncdestroy(raw)))); }
        if let Some(h) = direct_manipulation { ignore(catch_unwind(AssertUnwindSafe(|| h.on_ncdestroy(raw)))); }
        if let Some(h) = ime { ignore(catch_unwind(AssertUnwindSafe(|| h.on_ncdestroy(raw)))); }
        if let Some(h) = overlay { ignore(catch_unwind(AssertUnwindSafe(|| h.on_ncdestroy(raw)))); }
        if let Some(h) = chrome { ignore(catch_unwind(AssertUnwindSafe(|| h.on_ncdestroy(raw)))); }
        if let Some(h) = resize_modal { ignore(catch_unwind(AssertUnwindSafe(|| h.on_ncdestroy(raw)))); }
        if let Some(h) = menu { ignore(catch_unwind(AssertUnwindSafe(|| h.on_ncdestroy(raw)))); }
        if let Some(wts) = wts { ignore(catch_unwind(AssertUnwindSafe(|| (wts.unregister)(raw)))); }

        loop {
            let deferred: Vec<_> = { self.deferred_actions.borrow_mut().drain(..).collect() };
            if deferred.is_empty() {
                break;
            }
            for (_, action) in deferred {
                ignore(catch_unwind(AssertUnwindSafe(|| action(false))));
            }
        }
    }
}

pub(crate) fn has_hwnd_paste_waker(hwnd: isize) -> bool {
    with_live_window(hwnd, |wd| wd.hooks.mask().contains(HookMask::PASTE)).unwrap_or(false)
}

pub(crate) fn set_hwnd_paste_waker(hwnd: isize, max_pending: u32, wake: Option<Box<dyn Fn()>>) -> bool {
    let mut prev = None;
    let ok = with_live_window(hwnd, |wd| {
        wd.hooks.paste_cap.set(max_pending);
        wd.hooks.paste_pending.set(0);
        let has = wake.is_some();
        prev = mem::replace(&mut *wd.hooks.paste_waker.borrow_mut(), wake.map(Rc::from));
        wd.hooks.set_bit(HookMask::PASTE, has);
    })
    .is_some();
    drop(prev);
    ok
}

pub(crate) fn take_hwnd_pending_pastes(hwnd: isize) -> u32 {
    with_live_window(hwnd, |wd| wd.hooks.paste_pending.replace(0)).unwrap_or(0)
}

pub(crate) fn post_hwnd_deferred_action(hwnd: isize, action: Box<dyn FnOnce(bool)>) -> bool {
    let raw = std::ptr::with_exposed_provenance_mut::<c_void>(hwnd as usize);
    with_live_window(hwnd, |wd| wd.hooks.post_deferred_action(raw, action)).unwrap_or(false)
}

pub(crate) fn set_hwnd_wts_session_hook(hwnd: isize, hook: Option<Win32WtsSessionHook>) -> bool {
    with_live_window(hwnd, |wd| {
        wd.hooks.wts_session.set(hook);
        wd.hooks.set_bit(HookMask::WTS_SESSION, hook.is_some());
    })
    .is_some()
}

pub(crate) fn set_hwnd_taskbar_button_created_hook(hwnd: isize, hook: Option<Box<dyn Fn(isize)>>) {
    let mut prev = None;
    let _ = with_live_window(hwnd, |wd| {
        let has = hook.is_some();
        prev = mem::replace(&mut *wd.hooks.taskbar_button_created.borrow_mut(), hook.map(Rc::from));
        wd.hooks.set_bit(HookMask::TASKBAR_BTN, has);
    });
    drop(prev);
}

macro_rules! impl_slot_setter {
    ($fn_name:ident, $field:ident, $bit:ident, $trait_ty:path) => {
        pub(crate) fn $fn_name(hwnd: isize, hook: Option<Rc<dyn $trait_ty>>) -> bool {
            let mut prev = None;
            let ok = with_live_window(hwnd, |wd| {
                let has = hook.is_some();
                prev = mem::replace(&mut *wd.hooks.$field.borrow_mut(), hook);
                wd.hooks.set_bit(HookMask::$bit, has);
            })
            .is_some();
            drop(prev);
            ok
        }
    };
}

impl_slot_setter!(set_hwnd_menu_hook, menu, MENU, Win32MenuHook);
impl_slot_setter!(set_hwnd_native_view_hook, native_view, NATIVE_VIEW, Win32NativeViewHook);
impl_slot_setter!(set_hwnd_a11y_hook, a11y, A11Y, Win32A11yHook);
impl_slot_setter!(set_hwnd_direct_manipulation_hook, direct_manipulation, DIRECT_MANIP, Win32DirectManipulationHook);
impl_slot_setter!(set_hwnd_ime_hook, ime, IME, Win32ImeHook);
impl_slot_setter!(set_hwnd_overlay_hook, overlay, OVERLAY, Win32OverlayHook);
impl_slot_setter!(set_hwnd_chrome_hook, chrome, CHROME, Win32ChromeHook);
impl_slot_setter!(set_hwnd_resize_modal_hook, resize_modal, RESIZE_MODAL, Win32ResizeModalHook);

pub(crate) fn add_hwnd_popup_parent_hook(hwnd: isize, hook: Rc<dyn Win32PopupParentHook>) -> Option<u64> {
    with_live_window(hwnd, |wd| {
        let token = wd.hooks.alloc_token();
        wd.hooks.popup_parents.borrow_mut().push((token, hook));
        wd.hooks.set_bit(HookMask::POPUP_PARENT, true);
        token
    })
}

pub(crate) fn remove_hwnd_popup_parent_hook(hwnd: isize, token: u64) -> bool {
    let mut retired = None;
    let removed = with_live_window(hwnd, |wd| {
        let mut list = wd.hooks.popup_parents.borrow_mut();
        if let Some(pos) = list.iter().position(|(t, _)| *t == token) {
            retired = Some(list.remove(pos));
            wd.hooks.set_bit(HookMask::POPUP_PARENT, !list.is_empty());
            true
        } else {
            false
        }
    })
    .unwrap_or(false);
    drop(retired);
    removed
}

pub(crate) fn set_hwnd_skip_taskbar_reapply(hwnd: isize, skip: bool) -> bool {
    with_live_window(hwnd, |wd| { wd.window_state_lock().skip_taskbar = skip; }).is_some()
}

pub(crate) fn sync_hwnd_fullscreen_taskbar(hwnd: isize) -> bool {
    let Some((fullscreen, visible, always_on_bottom)) = with_live_window(hwnd, |wd| {
        let state = wd.window_state_lock();
        let flags = state.window_flags();
        (
            state.fullscreen.is_some(),
            flags.contains(WindowFlags::VISIBLE),
            flags.contains(WindowFlags::ALWAYS_ON_BOTTOM),
        )
    }) else {
        return false;
    };
    let raw = std::ptr::with_exposed_provenance_mut::<c_void>(hwnd as usize);
    // SAFETY: `with_live_window` confirmed `hwnd` is a live window on this UI thread and released
    // the state lock before invoking COM / `SetWindowPos`.
    unsafe {
        super::fullscreen::resync_taskbar_fullscreen(raw, fullscreen, visible, always_on_bottom);
    }
    true
}

pub(crate) fn set_hwnd_content_aspect_ratio(hwnd: isize, ratio: Option<(f32, f32)>) -> bool {
    with_live_window(hwnd, |wd| { wd.window_state_lock().content_aspect_ratio = ratio; }).is_some()
}

impl Win32Window {
    #[inline]
    pub(crate) fn win32_hwnd(&self) -> Option<isize> {
        if self.is_destroyed() || !self.in_event_loop_thread() {
            return None;
        }
        let raw = self.hwnd() as isize;
        (raw != 0).then_some(raw)
    }
    pub(crate) fn set_no_activate(&self, on: bool) { self.update_flags(move |f| f.set(WindowFlags::NO_ACTIVATE, on)); }
    pub(crate) fn set_tool_window(&self, on: bool) { self.update_flags(move |f| f.set(WindowFlags::TOOL_WINDOW, on)); }
    pub(crate) fn set_content_aspect_ratio(&self, ratio: Option<(f32, f32)>) { self.set_aspect_ratio_state(ratio); }
}