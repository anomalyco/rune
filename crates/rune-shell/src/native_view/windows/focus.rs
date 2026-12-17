//! Windows (`HWND`) keyboard focus handoff, deferred `PostMessageW` responder dispatch, parent
//! `WM_SETFOCUS`/`WM_KILLFOCUS`/`WM_DESTROY` subclassing, and thread-scoped `EVENT_OBJECT_FOCUS`
//! click-in observation for hosted [`NativeView`](super::super::NativeView) containers.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use rune_win32::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled, SetFocus};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EVENT_OBJECT_FOCUS, GW_CHILD, GW_HWNDNEXT, GWL_STYLE, GetWindow, IsChild,
    IsWindowVisible, OBJID_CLIENT, PostMessageW, RegisterWindowMessageW, WINEVENT_OUTOFCONTEXT,
    WM_DESTROY, WM_KILLFOCUS, WM_SETFOCUS, WS_TABSTOP,
};
use winit::platform::windows::{
    Win32HookOutcome, Win32NativeViewHook, set_hwnd_native_view_hook,
};

use crate::platform::win32::is_live_hwnd;

use super::super::focus::{FocusDir, FocusInbox, PlatformFocusEvent, ResponderCommand};
use super::super::{NativeViewId, NativeViewInner};
use super::wndproc::get_window_long_ptr;

/// Upper bound on descendant traversal when searching for focusable child `HWND`s.
const MAX_FOCUS_CANDIDATES: usize = 256;

/// NUL-terminated UTF-16 name for our deferred focus-dispatch message (`RegisterWindowMessageW`).
const FOCUS_MSG_NAME: &[u16] = &[
    b'R' as u16, b'u' as u16, b'n' as u16, b'e' as u16, b'N' as u16, b'a' as u16, b't' as u16,
    b'i' as u16, b'v' as u16, b'e' as u16, b'V' as u16, b'i' as u16, b'e' as u16, b'w' as u16,
    b'F' as u16, b'o' as u16, b'c' as u16, b'u' as u16, b's' as u16, 0,
];

struct FocusHookEntry {
    hook: HWINEVENTHOOK,
    dispatch: Weak<WinDispatch>,
}

thread_local! {
    /// Set while Rune itself is executing a deferred `Enter` into a hosted container.
    static ENTERING: Cell<bool> = const { Cell::new(false) };
    /// Set while Rune itself is executing a deferred `Reclaim` back to its parent `HWND`.
    static RECLAIMING: Cell<bool> = const { Cell::new(false) };
    /// Per-thread list of active `(HWINEVENTHOOK, Weak<WinDispatch>)` entries notified by
    /// `EVENT_OBJECT_FOCUS` (`WINEVENT_OUTOFCONTEXT`).
    static FOCUS_HOOKS: RefCell<Vec<FocusHookEntry>> = const { RefCell::new(Vec::new()) };
}

/// RAII guard restoring a thread-local boolean flag even across early returns or panics.
struct Guard {
    slot: &'static std::thread::LocalKey<Cell<bool>>,
    prev: bool,
}

impl Guard {
    fn enter(slot: &'static std::thread::LocalKey<Cell<bool>>) -> Self {
        let prev = slot.with(|c| c.replace(true));
        Self { slot, prev }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.slot.with(|c| c.set(self.prev));
    }
}

#[inline]
#[doc(hidden)] pub fn is_guard_active() -> bool {
    ENTERING.with(Cell::get) || RECLAIMING.with(Cell::get)
}

fn focus_msg_id() -> u32 {
    static MSG_ID: OnceLock<u32> = OnceLock::new();
    *MSG_ID.get_or_init(|| {
        // SAFETY: `FOCUS_MSG_NAME` is a static NUL-terminated UTF-16 string.
        unsafe { RegisterWindowMessageW(FOCUS_MSG_NAME.as_ptr()) }
    })
}

/// Whether `target` equals (when `include_root`) or is a descendant of `root`.
#[doc(hidden)] pub fn is_hwnd_inside(target: HWND, root: HWND, include_root: bool) -> bool {
    if target.is_null() || !is_live_hwnd(root) {
        return false;
    }
    if target == root {
        return include_root;
    }
    // SAFETY: `root` is a live `HWND` verified above; `IsChild` is read-only.
    unsafe { IsChild(root, target) != 0 }
}

fn collect_descendants(
    root: HWND,
    require_tabstop: bool,
    out: &mut Vec<HWND>,
) {
    // SAFETY: `root` is a live thread-owned window; walks visible enabled children in DFS order.
    unsafe {
        let mut child = GetWindow(root, GW_CHILD);
        while !child.is_null() && out.len() < MAX_FOCUS_CANDIDATES {
            let next = GetWindow(child, GW_HWNDNEXT);
            if is_live_hwnd(child) && IsWindowVisible(child) != 0 && IsWindowEnabled(child) != 0 {
                let style = get_window_long_ptr(child, GWL_STYLE) as u32;
                if !require_tabstop || (style & WS_TABSTOP != 0) {
                    out.push(child);
                } else {
                    collect_descendants(child, require_tabstop, out);
                }
            }
            child = next;
        }
    }
}

/// Collects focusable descendants inside `container`, preferring `WS_TABSTOP` controls first and
/// falling back to any visible enabled child `HWND` (matching macOS `canBecomeKeyView` ->
/// `acceptsFirstResponder` fallback).
fn collect_focus_candidates(container: HWND) -> Vec<HWND> {
    let mut out = Vec::new();
    collect_descendants(container, true, &mut out);
    if !out.is_empty() {
        return out;
    }
    collect_descendants(container, false, &mut out);
    out
}

/// Moves Win32 keyboard focus into `container`'s first (`Forward`) or last (`Backward`) focusable
/// child `HWND`. Restores focus to `parent` if no descendant accepts.
#[doc(hidden)] pub fn enter_container(
    parent: HWND,
    clip: HWND,
    container: HWND,
    dir: FocusDir,
) -> bool {
    if !is_live_hwnd(clip) || !is_live_hwnd(container) {
        return false;
    }
    // SAFETY: `clip` is live on this thread.
    let visible_and_enabled =
        unsafe { IsWindowVisible(clip) != 0 && IsWindowEnabled(clip) != 0 };
    if !visible_and_enabled {
        return false;
    }
    let candidates = collect_focus_candidates(container);
    if candidates.is_empty() {
        return false;
    }

    let _guard = Guard::enter(&ENTERING);
    let mut accepted = false;
    if dir.is_backward() {
        for &cand in candidates.iter().rev() {
            // SAFETY: `cand` is a live visible enabled descendant on the current UI thread.
            unsafe {
                SetFocus(cand);
                if is_hwnd_inside(GetFocus(), container, false) {
                    accepted = true;
                    break;
                }
            }
        }
    } else {
        for &cand in &candidates {
            // SAFETY: `cand` is a live visible enabled descendant on the current UI thread.
            unsafe {
                SetFocus(cand);
                if is_hwnd_inside(GetFocus(), container, false) {
                    accepted = true;
                    break;
                }
            }
        }
    }
    drop(_guard);
    if accepted {
        return true;
    }
    let _restored = reclaim_to_parent(parent, Some(clip));
    false
}

/// Restores Win32 keyboard focus to `parent` when focus currently resides inside `scope` (or any
/// child of `parent` when `scope` is `None`), or when Win32 cleared focus (`NULL`) after hiding
/// or disabling a focused child window.
#[doc(hidden)] pub fn reclaim_to_parent(parent: HWND, scope: Option<HWND>) -> bool {
    if !is_live_hwnd(parent) {
        return false;
    }
    let _guard = Guard::enter(&RECLAIMING);
    // SAFETY: `GetFocus` reads the current thread's focused `HWND`.
    let cur = unsafe { GetFocus() };
    if cur == parent {
        return true;
    }
    let should_reclaim = if cur.is_null() {
        true
    } else {
        match scope {
            Some(root) => is_hwnd_inside(cur, root, true),
            None => is_hwnd_inside(cur, parent, false),
        }
    };
    if !should_reclaim {
        return false;
    }
    // SAFETY: `parent` is a live top-level `HWND` owned by the current thread.
    unsafe {
        SetFocus(parent);
        GetFocus() == parent
    }
}

/// Per-window shared state coordinating deferred `SetFocus` execution, `WM_KILLFOCUS`/`WM_SETFOCUS`
/// handoff, `EVENT_OBJECT_FOCUS` click-in sync, and `WM_DESTROY` detach safety.
#[doc(hidden)] pub struct WinDispatch {
    inbox: Rc<FocusInbox>,
    parent: Cell<HWND>,
    slots: RefCell<Vec<(NativeViewId, Weak<NativeViewInner>)>>,
    pending: Cell<Option<ResponderCommand>>,
    armed: Cell<bool>,
    last_active_hosted: Cell<Option<NativeViewId>>,
    subclass_installed: Cell<bool>,
}

impl WinDispatch {
    #[doc(hidden)] pub fn new(inbox: Rc<FocusInbox>) -> Rc<Self> {
        Rc::new(Self {
            inbox,
            parent: Cell::new(ptr::null_mut()),
            slots: RefCell::new(Vec::new()),
            pending: Cell::new(None),
            armed: Cell::new(false),
            last_active_hosted: Cell::new(None),
            subclass_installed: Cell::new(false),
        })
    }

    #[doc(hidden)] pub fn set_parent(&self, parent: HWND) {
        self.parent.set(parent);
    }

    #[doc(hidden)] pub fn set_slots(&self, slots: Vec<(NativeViewId, Weak<NativeViewInner>)>) {
        *self.slots.borrow_mut() = slots;
    }

    #[doc(hidden)] pub fn clear(&self) {
        self.pending.set(None);
        self.armed.set(false);
        self.last_active_hosted.set(None);
        self.slots.borrow_mut().clear();
        self.parent.set(ptr::null_mut());
    }

    /// Coalesces `cmd` and posts a custom deferred message to the parent `HWND` so Win32
    /// synchronous focus notifications never re-enter an active frame build or present.
    #[doc(hidden)] pub fn schedule(&self, cmd: ResponderCommand) {
        self.pending.set(Some(cmd));
        if !self.armed.replace(true) {
            let parent = self.parent.get();
            let msg = focus_msg_id();
            if msg != 0 && is_live_hwnd(parent) {
                // SAFETY: posts our registered custom message to the live parent `HWND`.
                let posted = unsafe { PostMessageW(parent, msg, 0, 0) != 0 };
                if !posted {
                    self.armed.set(false);
                }
            } else {
                self.armed.set(false);
            }
        }
    }

    /// Schedules a `Reclaim` only when no newer `Enter` command is queued.
    #[doc(hidden)] pub fn schedule_reclaim_if_idle(&self, view: Option<NativeViewId>) {
        if matches!(self.pending.get(), Some(ResponderCommand::Enter { .. })) {
            return;
        }
        self.schedule(ResponderCommand::Reclaim { view });
    }

    /// Executes the latest pending command synchronously on the UI thread.
    #[doc(hidden)] pub fn flush(&self) {
        self.armed.set(false);
        let Some(cmd) = self.pending.take() else {
            return;
        };
        let parent = self.parent.get();
        if !is_live_hwnd(parent) {
            if let ResponderCommand::Enter { view, seq, .. } = cmd {
                self.inbox.push(PlatformFocusEvent::Refused { view, seq });
            }
            return;
        }
        match cmd {
            ResponderCommand::Enter { view, dir, seq } => {
                let inner = self
                    .slots
                    .borrow()
                    .iter()
                    .find(|(id, _)| *id == view)
                    .and_then(|(_, w)| w.upgrade());
                let accepted =
                    inner.is_some_and(|slot| slot.backend.enter_in_window(parent, dir));
                if accepted {
                    self.last_active_hosted.set(Some(view));
                    self.inbox.push(PlatformFocusEvent::Entered { view, seq });
                } else {
                    self.last_active_hosted.set(None);
                    let _restored = reclaim_to_parent(parent, None);
                    self.inbox.push(PlatformFocusEvent::Refused { view, seq });
                }
            }
            ResponderCommand::Reclaim { view } => {
                let scope = view.and_then(|target| {
                    self.slots
                        .borrow()
                        .iter()
                        .find(|(id, _)| *id == target)
                        .and_then(|(_, w)| w.upgrade())
                        .filter(|slot| slot.backend.is_backed())
                        .map(|slot| slot.backend.clip_hwnd())
                });
                let restored = reclaim_to_parent(parent, scope);
                if restored {
                    self.last_active_hosted.set(None);
                }
            }
        }
    }

    /// Whether Win32 keyboard focus currently resides inside any hosted slot in this window.
    #[doc(hidden)] pub fn has_hosted_focus(&self) -> bool {
        // SAFETY: `GetFocus` reads the current thread's focused `HWND`.
        let focused = unsafe { GetFocus() };
        if focused.is_null() {
            return false;
        }
        let slots = self.slots.borrow().clone();
        slots.into_iter().any(|(_, weak)| {
            weak.upgrade().is_some_and(|inner| {
                inner.backend.is_backed() && is_hwnd_inside(focused, inner.backend.clip_hwnd(), true)
            })
        })
    }

    fn find_active_slot_containing(&self, target: HWND) -> Option<NativeViewId> {
        if target.is_null() {
            return None;
        }
        let slots = self.slots.borrow().clone();
        for (id, weak) in slots {
            if let Some(inner) = weak.upgrade()
                && inner.backend.contains_active_focus(target)
            {
                return Some(id);
            }
        }
        None
    }

    fn note_focus_changed(&self, focused_hwnd: HWND) {
        if is_guard_active() {
            return;
        }
        if let Some(id) = self.find_active_slot_containing(focused_hwnd) {
            if self.last_active_hosted.replace(Some(id)) != Some(id) {
                self.inbox.push(PlatformFocusEvent::ClickedIn { view: id });
            }
        } else {
            self.last_active_hosted.set(None);
        }
    }

    fn detach_all_on_parent_destroy(&self, parent: HWND) {
        let slots = self.slots.borrow().clone();
        for (_, weak) in slots {
            if let Some(inner) = weak.upgrade() {
                let _had = inner.backend.detach_if_in_parent(parent);
            }
        }
        self.clear();
    }
}

struct NativeViewParentHook(Rc<WinDispatch>);

impl Win32NativeViewHook for NativeViewParentHook {
    fn on_parent_message(
        &self,
        raw_hwnd: isize,
        msg: u32,
        wparam: usize,
        _lparam: isize,
    ) -> Win32HookOutcome {
        let hwnd = raw_hwnd as HWND;
        let handled = catch_unwind(AssertUnwindSafe(|| {
            let state = &self.0;
            let custom_msg = focus_msg_id();
            if custom_msg != 0 && msg == custom_msg {
                state.flush();
                return Some(0);
            }
            match msg {
                WM_DESTROY => {
                    state.detach_all_on_parent_destroy(hwnd);
                    None
                }
                WM_KILLFOCUS => {
                    let gaining = wparam as HWND;
                    if let Some(id) = state.find_active_slot_containing(gaining) {
                        if !is_guard_active()
                            && state.last_active_hosted.replace(Some(id)) != Some(id)
                        {
                            state.inbox.push(PlatformFocusEvent::ClickedIn { view: id });
                        }
                        return Some(0);
                    }
                    None
                }
                WM_SETFOCUS => {
                    let losing = wparam as HWND;
                    if !is_guard_active() && state.find_active_slot_containing(losing).is_some() {
                        state.last_active_hosted.set(None);
                    }
                    None
                }
                _ => None,
            }
        }));
        match handled {
            Ok(Some(ret)) => Win32HookOutcome::Handled(ret),
            Ok(None) => Win32HookOutcome::Pass,
            Err(_) => {
                eprintln!("rune: Win32 native view parent hook panicked");
                Win32HookOutcome::Pass
            }
        }
    }

    fn on_ncdestroy(&self, _hwnd: isize) {
        self.0.subclass_installed.set(false);
    }
}

/// RAII `RuneWndProc` parent hook guard on the host parent `HWND` handling deferred focus
/// dispatch, `WM_KILLFOCUS`/`WM_SETFOCUS` handoff, and `WM_DESTROY` detach safety.
#[doc(hidden)] pub struct ParentHook {
    hwnd: HWND,
    dispatch: Rc<WinDispatch>,
}

impl ParentHook {
    #[doc(hidden)] pub fn attach(hwnd: HWND, dispatch: &Rc<WinDispatch>) -> Option<Self> {
        if !is_live_hwnd(hwnd) {
            return None;
        }
        let hook: Rc<dyn Win32NativeViewHook> = Rc::new(NativeViewParentHook(Rc::clone(dispatch)));
        if !set_hwnd_native_view_hook(hwnd as isize, Some(hook)) {
            return None;
        }
        dispatch.subclass_installed.set(true);
        Some(Self { hwnd, dispatch: Rc::clone(dispatch) })
    }

    #[inline]
    #[doc(hidden)] pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for ParentHook {
    fn drop(&mut self) {
        if self.dispatch.subclass_installed.replace(false) {
            let _ = set_hwnd_native_view_hook(self.hwnd as isize, None);
        }
    }
}

/// Thread-scoped `EVENT_OBJECT_FOCUS` WinEvent hook catching direct clicks into hosted child
/// `HWND`s even when focus moves between two hosted slots or from another application.
#[doc(hidden)] pub struct FocusHook {
    hook: HWINEVENTHOOK,
}

impl FocusHook {
    #[doc(hidden)] pub fn attach(dispatch: &Rc<WinDispatch>) -> Option<Self> {
        // SAFETY: installs a thread-local `WINEVENT_OUTOFCONTEXT` hook scoped strictly to our own
        // process and UI thread; `Drop` removes it via `UnhookWinEvent`.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_FOCUS,
                EVENT_OBJECT_FOCUS,
                ptr::null_mut(),
                Some(win_event_focus_proc),
                GetCurrentProcessId(),
                GetCurrentThreadId(),
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if hook.is_null() {
            return None;
        }
        FOCUS_HOOKS.with(|list| {
            let mut list = list.borrow_mut();
            list.retain(|entry| entry.hook != hook && entry.dispatch.strong_count() > 0);
            list.push(FocusHookEntry { hook, dispatch: Rc::downgrade(dispatch) });
        });
        Some(Self { hook })
    }
}

impl Drop for FocusHook {
    fn drop(&mut self) {
        let hook = self.hook;
        FOCUS_HOOKS.try_with(|list| {
            list.borrow_mut().retain(|entry| entry.hook != hook);
        }).ok();
        if !hook.is_null() {
            // SAFETY: `hook` is a valid handle returned by `SetWinEventHook` on this thread.
            unsafe {
                UnhookWinEvent(hook);
            }
            self.hook = ptr::null_mut();
        }
    }
}

unsafe extern "system" fn win_event_focus_proc(
    hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if event != EVENT_OBJECT_FOCUS
        || id_object != OBJID_CLIENT
        || id_child != CHILDID_SELF as i32
        || hwnd.is_null()
    {
        return;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let dispatch = FOCUS_HOOKS
            .try_with(|list| {
                let mut list = list.borrow_mut();
                list.retain(|entry| entry.dispatch.strong_count() > 0);
                list.iter()
                    .find(|entry| entry.hook == hook)
                    .and_then(|entry| entry.dispatch.upgrade())
            })
            .ok()
            .flatten();
        if let Some(dispatch) = dispatch {
            dispatch.note_focus_changed(hwnd);
        }
    }))
    .ok();
}
