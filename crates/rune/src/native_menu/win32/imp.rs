use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateMenu, CreatePopupMenu, DestroyMenu, DrawMenuBar, GetClientRect, GetMenu,
    GetWindowRect, HMENU, IsWindow, IsZoomed, MF_SEPARATOR, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOZORDER, SetMenu, SetWindowPos, WM_COMMAND, WM_ENTERMENULOOP,
    WM_EXITMENULOOP, WM_NCDESTROY,
};

use super::{
    AcceleratorEntry, BarPlan, CommandTable, EntryPlan, find_accelerator, menu_command_id,
    plan_menu_bar, top_menu_flags,
};
use crate::native_menu::{Description, MenuError};
use crate::{KeyEvent, Mods, PhysicalKeyCode};

type Sink = Arc<dyn Fn(&str) + Send + Sync>;

/// Unique subclass ids for attached Win32 menu bars (`RUNM` prefix).
static NEXT_SUBCLASS: AtomicUsize = AtomicUsize::new(0x5255_4E4D);

/// An owned Win32 `HMENU`, destroyed with all of its submenus when dropped.
pub(crate) struct OwnedMenu(pub(crate) HMENU);

impl Drop for OwnedMenu {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a menu created by this thread and not attached to a live window.
            unsafe { DestroyMenu(self.0) };
        }
    }
}

pub(crate) fn wide(s: &str) -> Vec<u16> {
    let mut out = Vec::with_capacity(s.len() + 1);
    if s.is_ascii() {
        out.extend(s.bytes().map(u16::from));
    } else {
        out.extend(s.encode_utf16());
    }
    out.push(0);
    out
}

/// Builds a Win32 menu bar (`CreateMenu`) and its pop-ups from `plan`. Returns `Ok(None)`
/// when `plan.tops` is empty so no empty bar is attached to the window.
pub(super) unsafe fn build_bar(plan: &BarPlan) -> Result<Option<OwnedMenu>, MenuError> {
    if plan.tops.is_empty() {
        return Ok(None);
    }
    // SAFETY: Win32 menu creation on the UI thread; every submenu handed to `AppendMenuW`
    // becomes owned by `bar` and is forgotten only after `AppendMenuW` succeeds.
    unsafe {
        let bar = OwnedMenu(CreateMenu());
        if bar.0.is_null() {
            return Err(MenuError::Backend("CreateMenu failed".into()));
        }
        for top in &plan.tops {
            let popup = build_popup(&top.entries)?;
            if AppendMenuW(bar.0, top_menu_flags(), popup.0 as usize, wide(&top.title).as_ptr()) == 0 {
                return Err(MenuError::Backend("AppendMenuW failed for top-level menu".into()));
            }
            std::mem::forget(popup);
        }
        Ok(Some(bar))
    }
}

unsafe fn build_popup(entries: &[EntryPlan]) -> Result<OwnedMenu, MenuError> {
    // SAFETY: Win32 popup creation on the UI thread; NUL-terminated UTF-16 labels are copied
    // by `AppendMenuW`. Nested submenus transfer ownership to `popup` on success.
    unsafe {
        let popup = OwnedMenu(CreatePopupMenu());
        if popup.0.is_null() {
            return Err(MenuError::Backend("CreatePopupMenu failed".into()));
        }
        for entry in entries {
            match entry {
                EntryPlan::Action { command_id, label, flags } => {
                    if AppendMenuW(popup.0, *flags, usize::from(*command_id), wide(label).as_ptr()) == 0 {
                        return Err(MenuError::Backend("AppendMenuW failed for menu item".into()));
                    }
                }
                EntryPlan::Separator => {
                    if AppendMenuW(popup.0, MF_SEPARATOR, 0, std::ptr::null()) == 0 {
                        return Err(MenuError::Backend("AppendMenuW failed for separator".into()));
                    }
                }
                EntryPlan::Submenu { label, flags, children } => {
                    let child = build_popup(children)?;
                    if AppendMenuW(popup.0, *flags, child.0 as usize, wide(label).as_ptr()) == 0 {
                        return Err(MenuError::Backend("AppendMenuW failed for submenu".into()));
                    }
                    std::mem::forget(child);
                }
            }
        }
        Ok(popup)
    }
}

fn client_height(hwnd: HWND) -> i32 {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: queries a live window's client rect on this thread.
    unsafe { GetClientRect(hwnd, &mut r) };
    r.bottom - r.top
}

/// Preserves a restored window's client height when attaching or removing its menu bar,
/// mirroring `CustomFrame::install`.
fn preserve_client_height(hwnd: HWND, before_height: i32) {
    let delta = before_height - client_height(hwnd);
    if delta == 0 {
        return;
    }
    // SAFETY: live window owned by this thread; only adjusts restored outer height.
    unsafe {
        if IsZoomed(hwnd) != 0 {
            return;
        }
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetWindowRect(hwnd, &mut r) != 0 {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                r.right - r.left,
                (r.bottom - r.top + delta).max(1),
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
        }
    }
}

struct BarState {
    hwnd: HWND,
    subclass_id: usize,
    attached: HMENU,
    commands: CommandTable,
    accelerators: Vec<AcceleratorEntry>,
    sink: Option<Sink>,
    modal_turns: Option<crate::popup_menu::Turns>,
    destroyed: bool,
}

struct ModalTurnsState {
    hwnd: HWND,
    subclass_id: usize,
    modal_turns: Option<crate::popup_menu::Turns>,
    destroyed: bool,
}

/// Lightweight Win32 subclass keeping `WM_ENTERMENULOOP` modal-loop idle turns alive for standard
/// OS-decorated windows when custom native menus (`NATIVE_MENU_HOOK`) are unregistered.
pub(crate) struct ModalTurnsGuard {
    state: Rc<RefCell<ModalTurnsState>>,
}

impl ModalTurnsGuard {
    pub(crate) fn new(hwnd: HWND) -> Option<Self> {
        let subclass_id = NEXT_SUBCLASS.fetch_add(1, Ordering::Relaxed);
        let state = Rc::new(RefCell::new(ModalTurnsState {
            hwnd,
            subclass_id,
            modal_turns: None,
            destroyed: false,
        }));
        let raw = Rc::into_raw(state.clone());
        // SAFETY: `raw` stays alive until either `Drop` or `WM_NCDESTROY` removes the subclass.
        if unsafe { SetWindowSubclass(hwnd, Some(modal_turns_proc), subclass_id, raw as usize) } == 0 {
            drop(unsafe { Rc::from_raw(raw) });
            return None;
        }
        Some(Self { state })
    }

    pub(crate) fn hwnd(&self) -> HWND {
        self.state.borrow().hwnd
    }
}

impl Drop for ModalTurnsGuard {
    fn drop(&mut self) {
        let (hwnd, subclass_id, destroyed) = {
            let mut s = self.state.borrow_mut();
            s.modal_turns = None;
            (s.hwnd, s.subclass_id, s.destroyed)
        };
        if !destroyed {
            // SAFETY: removes this thread's subclass and reclaims the `Rc` owned by it.
            unsafe {
                if IsWindow(hwnd) != 0
                    && RemoveWindowSubclass(hwnd, Some(modal_turns_proc), subclass_id) != 0
                {
                    let ptr = Rc::as_ptr(&self.state);
                    drop(Rc::from_raw(ptr));
                }
            }
        }
    }
}

unsafe extern "system" fn modal_turns_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass_id: usize,
    data: usize,
) -> LRESULT {
    let ptr = data as *const RefCell<ModalTurnsState>;
    if message == WM_NCDESTROY {
        // SAFETY: last message to the window; remove the subclass and release its `Rc`.
        unsafe {
            if RemoveWindowSubclass(hwnd, Some(modal_turns_proc), subclass_id) != 0 {
                let state = Rc::from_raw(ptr);
                let mut s = state.borrow_mut();
                s.destroyed = true;
                s.modal_turns = None;
            }
            return DefSubclassProc(hwnd, message, wparam, lparam);
        }
    }
    // SAFETY: `ptr` is live while this subclass is installed.
    let state: Rc<RefCell<ModalTurnsState>> = unsafe {
        Rc::increment_strong_count(ptr);
        Rc::from_raw(ptr)
    };
    match message {
        WM_ENTERMENULOOP if wparam == 0 => {
            let mut s = state.borrow_mut();
            if s.modal_turns.is_none() {
                s.modal_turns = Some(crate::popup_menu::turns(hwnd));
            }
        }
        WM_EXITMENULOOP => {
            state.borrow_mut().modal_turns = None;
        }
        _ => {}
    }
    // SAFETY: chains every unhandled message to winit's window procedure.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// Per-window Win32 menu bar controller attached to one standard OS-decorated `HWND`.
pub(crate) struct Native {
    state: Rc<RefCell<BarState>>,
}

impl Native {
    pub(crate) fn new(hwnd: HWND) -> Result<Self, MenuError> {
        let subclass_id = NEXT_SUBCLASS.fetch_add(1, Ordering::Relaxed);
        let state = Rc::new(RefCell::new(BarState {
            hwnd,
            subclass_id,
            attached: std::ptr::null_mut(),
            commands: CommandTable::default(),
            accelerators: Vec::new(),
            sink: None,
            modal_turns: None,
            destroyed: false,
        }));
        let raw = Rc::into_raw(state.clone());
        // SAFETY: `raw` stays alive until either `Drop` or `WM_NCDESTROY` removes the subclass.
        if unsafe { SetWindowSubclass(hwnd, Some(procedure), subclass_id, raw as usize) } == 0 {
            // SAFETY: subclass registration failed, so reclaim the reference immediately.
            drop(unsafe { Rc::from_raw(raw) });
            return Err(MenuError::Backend("SetWindowSubclass failed".into()));
        }
        Ok(Self { state })
    }

    pub(in crate::native_menu) fn set(
        &mut self,
        descriptions: &[Description],
        app_menu_title: Option<&str>,
        sink: Sink,
    ) -> Result<(), MenuError> {
        let (hwnd, destroyed) = {
            let s = self.state.borrow();
            (s.hwnd, s.destroyed)
        };
        // SAFETY: validates `hwnd` on the UI thread before calling Win32 menu APIs.
        if destroyed || unsafe { IsWindow(hwnd) == 0 } {
            return Ok(());
        }
        let plan = plan_menu_bar(
            descriptions,
            app_menu_title,
            |name| crate::labels::label(crate::Label::Menu(name)),
        );
        // SAFETY: builds the replacement menu bar before touching the existing one so failures
        // leave the previous bar intact.
        unsafe {
            let new_menu = build_bar(&plan)?;
            let new_raw = new_menu.as_ref().map_or(std::ptr::null_mut(), |m| m.0);
            let before_height = client_height(hwnd);
            let old_raw = self.state.borrow().attached;
            if old_raw.is_null() && new_raw.is_null() {
                let mut s = self.state.borrow_mut();
                s.commands = plan.commands;
                s.accelerators = plan.accelerators;
                s.sink = Some(sink);
                return Ok(());
            }
            if SetMenu(hwnd, new_raw) == 0 {
                return Err(MenuError::Backend("SetMenu failed".into()));
            }
            if let Some(menu) = new_menu {
                std::mem::forget(menu);
            }
            {
                let mut s = self.state.borrow_mut();
                s.attached = new_raw;
                s.commands = plan.commands;
                s.accelerators = plan.accelerators;
                s.sink = Some(sink);
            }
            DrawMenuBar(hwnd);
            if !old_raw.is_null() {
                DestroyMenu(old_raw);
            }
            if old_raw.is_null() != new_raw.is_null() {
                preserve_client_height(hwnd, before_height);
            }
        }
        Ok(())
    }

    /// Whether a Win32 menu bar (`HMENU`) is actually attached to the live window (not merely an
    /// active subclass controller with no visible menu bar).
    pub(crate) fn has_attached_menubar(&self) -> bool {
        let s = self.state.borrow();
        if s.destroyed || s.attached.is_null() {
            return false;
        }
        // SAFETY: read-only Win32 queries on the UI thread for the tracked window handle.
        unsafe { IsWindow(s.hwnd) != 0 && GetMenu(s.hwnd) == s.attached }
    }

    /// Looks up a keyboard shortcut among the currently attached Win32 menu bar's enabled items.
    /// Returns `(run, keys_first)`.
    pub(crate) fn match_accelerator(
        &self,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&KeyEvent>,
        mods: Mods,
    ) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> {
        let s = self.state.borrow();
        let (id, keys_first) = find_accelerator(&s.accelerators, physical, logical, mods)?;
        let sink = s.sink.clone()?;
        let id = id.to_owned();
        Some((Arc::new(move || sink(&id)), keys_first))
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        let (hwnd, subclass_id, attached, destroyed) = {
            let mut s = self.state.borrow_mut();
            s.modal_turns = None;
            s.sink = None;
            let attached = std::mem::replace(&mut s.attached, std::ptr::null_mut());
            (s.hwnd, s.subclass_id, attached, s.destroyed)
        };
        // SAFETY: only touches `hwnd` if it has not already run `WM_NCDESTROY` and is live.
        unsafe {
            if !destroyed && IsWindow(hwnd) != 0 {
                if RemoveWindowSubclass(hwnd, Some(procedure), subclass_id) != 0 {
                    // SAFETY: reclaims the `Rc` clone handed to `SetWindowSubclass`.
                    drop(Rc::from_raw(Rc::as_ptr(&self.state)));
                }
                if !attached.is_null() {
                    if GetMenu(hwnd) == attached {
                        let before_height = client_height(hwnd);
                        SetMenu(hwnd, std::ptr::null_mut());
                        DrawMenuBar(hwnd);
                        preserve_client_height(hwnd, before_height);
                    }
                    DestroyMenu(attached);
                }
            }
        }
    }
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let ptr = data as *const RefCell<BarState>;
    if message == WM_NCDESTROY {
        // SAFETY: removes the subclass and reclaims its `Rc` clone; Windows destroys the
        // attached `HMENU` automatically during `DestroyWindow`, so we clear `attached`
        // without calling `DestroyMenu`.
        unsafe {
            if RemoveWindowSubclass(hwnd, Some(procedure), id) != 0 {
                let state = Rc::from_raw(ptr);
                let mut s = state.borrow_mut();
                s.destroyed = true;
                s.attached = std::ptr::null_mut();
                s.modal_turns = None;
                s.sink = None;
            }
            return DefSubclassProc(hwnd, message, wparam, lparam);
        }
    }
    // Hold an owned `Rc` across the call so re-entrant `set_menu` or window teardown cannot
    // free `BarState` while `procedure` is on the stack.
    // SAFETY: `ptr` is live while this subclass is installed.
    let state: Rc<RefCell<BarState>> = unsafe {
        Rc::increment_strong_count(ptr);
        Rc::from_raw(ptr)
    };
    match message {
        WM_COMMAND => {
            if let Some(cmd_id) = menu_command_id(wparam, lparam) {
                let found = {
                    let s = state.borrow();
                    s.commands
                        .lookup(cmd_id)
                        .and_then(|item_id| s.sink.clone().map(|sink| (item_id.to_owned(), sink)))
                };
                if let Some((item_id, sink)) = found {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink(&item_id))).is_err() {
                        eprintln!("rune: native menu callback panicked");
                    }
                    return 0;
                }
            }
        }
        WM_ENTERMENULOOP if wparam == 0 => {
            let mut s = state.borrow_mut();
            if s.modal_turns.is_none() {
                s.modal_turns = Some(crate::popup_menu::turns(hwnd));
            }
        }
        WM_EXITMENULOOP => {
            state.borrow_mut().modal_turns = None;
        }
        _ => {}
    }
    // SAFETY: chains every unhandled message to winit's window procedure.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}
