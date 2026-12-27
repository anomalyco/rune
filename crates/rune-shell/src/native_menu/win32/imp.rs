use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use rune_win32::Win32::Foundation::{HWND, RECT};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateMenu, CreatePopupMenu, DestroyMenu, DrawMenuBar, GetClientRect, GetMenu,
    GetWindowRect, HMENU, IsWindow, IsZoomed, MF_SEPARATOR, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOZORDER, SetMenu, SetWindowPos,
};
use winit::platform::windows::{Win32MenuHook, set_hwnd_menu_hook};

use super::{
    AcceleratorEntry, BarPlan, CommandTable, EntryPlan, find_accelerator, plan_menu_bar_from,
    top_menu_flags,
};
use crate::native_menu::{Description, MenuError};
use crate::{KeyEvent, Mods, PhysicalKeyCode};

#[doc(hidden)] pub type Sink = Arc<dyn Fn(&str) + Send + Sync>;

/// An owned Win32 `HMENU`, destroyed with all of its submenus when dropped.
#[doc(hidden)] pub struct OwnedMenu(#[doc(hidden)] pub HMENU);

impl Drop for OwnedMenu {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a menu created by this thread and not attached to a live window.
            unsafe { DestroyMenu(self.0) };
        }
    }
}

#[doc(hidden)] pub fn wide(s: &str) -> Vec<u16> {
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
#[doc(hidden)] pub unsafe fn build_bar(plan: &BarPlan) -> Result<Option<OwnedMenu>, MenuError> {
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

struct PendingBar {
    menu: Option<OwnedMenu>,
    commands: CommandTable,
    accelerators: Vec<AcceleratorEntry>,
    sink: Sink,
}

struct BarState {
    hwnd: HWND,
    attached: HMENU,
    commands: CommandTable,
    /// Command table of a menu bar swapped out during `WM_EXITMENULOOP`, kept until the single
    /// `WM_COMMAND` posted by Win32 before exit is dispatched or the next menu loop begins.
    exiting_commands: Option<CommandTable>,
    accelerators: Vec<AcceleratorEntry>,
    sink: Option<Sink>,
    modal_turns: Option<crate::popup_menu::Turns>,
    in_menu_loop: bool,
    pending: Option<PendingBar>,
    destroyed: bool,
}

fn apply_bar(
    state: &Rc<RefCell<BarState>>,
    hwnd: HWND,
    pending: PendingBar,
    retain_exiting: bool,
) -> Result<(), MenuError> {
    let new_raw = pending.menu.as_ref().map_or(std::ptr::null_mut(), |m| m.0);
    let before_height = client_height(hwnd);
    let old_raw = state.borrow().attached;
    if old_raw.is_null() && new_raw.is_null() {
        let mut s = state.borrow_mut();
        let prev = std::mem::replace(&mut s.commands, pending.commands);
        if retain_exiting {
            s.exiting_commands = Some(prev);
        }
        s.accelerators = pending.accelerators;
        s.sink = Some(pending.sink);
        return Ok(());
    }
    // SAFETY: `hwnd` is a live window owned by this UI thread and no menu-bar modal loop is
    // active; `pending.menu` transfers ownership to `hwnd` only after `SetMenu` succeeds, and
    // `old_raw` is destroyed only after being detached.
    unsafe {
        if SetMenu(hwnd, new_raw) == 0 {
            return Err(MenuError::Backend("SetMenu failed".into()));
        }
        if let Some(menu) = pending.menu {
            std::mem::forget(menu);
        }
        {
            let mut s = state.borrow_mut();
            s.attached = new_raw;
            let prev = std::mem::replace(&mut s.commands, pending.commands);
            if retain_exiting {
                s.exiting_commands = Some(prev);
            }
            s.accelerators = pending.accelerators;
            s.sink = Some(pending.sink);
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

struct ModalTurnsState {
    hwnd: HWND,
    modal_turns: Option<crate::popup_menu::Turns>,
    destroyed: bool,
}

struct ModalTurnsHook(Rc<RefCell<ModalTurnsState>>);

impl Win32MenuHook for ModalTurnsHook {
    fn on_enter_menu_loop(&self, hwnd: isize, is_track_popup_menu: bool) {
        if !is_track_popup_menu {
            let mut s = self.0.borrow_mut();
            if s.modal_turns.is_none() {
                s.modal_turns = Some(crate::popup_menu::turns(hwnd as HWND));
            }
        }
    }

    fn on_exit_menu_loop(&self, _hwnd: isize) {
        self.0.borrow_mut().modal_turns = None;
    }

    fn on_ncdestroy(&self, _hwnd: isize) {
        let mut s = self.0.borrow_mut();
        s.destroyed = true;
        s.modal_turns = None;
    }
}

/// Lightweight `RuneWndProc` menu-loop guard keeping `WM_ENTERMENULOOP` modal-loop idle turns
/// alive for standard OS-decorated windows when custom native menus are unregistered.
#[doc(hidden)] pub struct ModalTurnsGuard {
    state: Rc<RefCell<ModalTurnsState>>,
}

impl ModalTurnsGuard {
    #[doc(hidden)] pub fn new(hwnd: HWND) -> Option<Self> {
        let state = Rc::new(RefCell::new(ModalTurnsState {
            hwnd,
            modal_turns: None,
            destroyed: false,
        }));
        let hook: Rc<dyn Win32MenuHook> = Rc::new(ModalTurnsHook(Rc::clone(&state)));
        if !set_hwnd_menu_hook(hwnd as isize, Some(hook)) {
            return None;
        }
        Some(Self { state })
    }

    #[doc(hidden)] pub fn hwnd(&self) -> HWND {
        self.state.borrow().hwnd
    }
}

impl Drop for ModalTurnsGuard {
    fn drop(&mut self) {
        let (hwnd, destroyed) = {
            let mut s = self.state.borrow_mut();
            s.modal_turns = None;
            (s.hwnd, s.destroyed)
        };
        if !destroyed {
            let _ = set_hwnd_menu_hook(hwnd as isize, None);
        }
    }
}

struct BarHook(Rc<RefCell<BarState>>);

impl Win32MenuHook for BarHook {
    fn on_menu_command(&self, _hwnd: isize, cmd_id: u16) -> bool {
        let found = {
            let mut s = self.0.borrow_mut();
            let exiting = s.exiting_commands.take();
            if let Some(item_id) = exiting.as_ref().and_then(|c| c.lookup(cmd_id)) {
                // Win32 posts `WM_COMMAND` and sends `WM_EXITMENULOOP` synchronously before the
                // posted click is dispatched. Resolve against the menu that just closed, and run
                // it only if that item is still present and enabled in the replacement bar.
                s.commands
                    .has_enabled(item_id)
                    .then(|| s.sink.clone().map(|sink| (item_id.to_owned(), sink)))
                    .flatten()
            } else if let Some(item_id) = s.commands.lookup(cmd_id) {
                if let Some(pending) = &s.pending {
                    pending
                        .commands
                        .has_enabled(item_id)
                        .then(|| (item_id.to_owned(), pending.sink.clone()))
                } else {
                    s.sink.clone().map(|sink| (item_id.to_owned(), sink))
                }
            } else {
                None
            }
        };
        if let Some((item_id, sink)) = found {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink(&item_id))).is_err() {
                eprintln!("rune: native menu callback panicked");
            }
            return true;
        }
        false
    }

    fn on_enter_menu_loop(&self, hwnd: isize, is_track_popup_menu: bool) {
        if !is_track_popup_menu {
            let mut s = self.0.borrow_mut();
            s.in_menu_loop = true;
            s.exiting_commands = None;
            if s.modal_turns.is_none() {
                s.modal_turns = Some(crate::popup_menu::turns(hwnd as HWND));
            }
        }
    }

    fn on_exit_menu_loop(&self, _hwnd: isize) {
        let (hwnd, destroyed, pending) = {
            let mut s = self.0.borrow_mut();
            s.in_menu_loop = false;
            s.modal_turns = None;
            (s.hwnd, s.destroyed, s.pending.take())
        };
        if let Some(pending) = pending
            && !destroyed
            // SAFETY: validates `hwnd` on the UI thread before applying the deferred menu swap.
            && unsafe { IsWindow(hwnd) != 0 }
            && let Err(error) = apply_bar(&self.0, hwnd, pending, true)
        {
            eprintln!("rune: {error}");
        }
    }

    fn on_ncdestroy(&self, _hwnd: isize) {
        let pending = {
            let mut s = self.0.borrow_mut();
            s.destroyed = true;
            s.in_menu_loop = false;
            s.attached = std::ptr::null_mut();
            s.exiting_commands = None;
            s.modal_turns = None;
            s.sink = None;
            s.pending.take()
        };
        drop(pending);
    }
}

/// Per-window Win32 menu bar controller attached to one standard OS-decorated `HWND`.
#[doc(hidden)] pub struct Native {
    state: Rc<RefCell<BarState>>,
}

impl Native {
    #[doc(hidden)] pub fn new(hwnd: HWND) -> Result<Self, MenuError> {
        let state = Rc::new(RefCell::new(BarState {
            hwnd,
            attached: std::ptr::null_mut(),
            commands: CommandTable::default(),
            exiting_commands: None,
            accelerators: Vec::new(),
            sink: None,
            modal_turns: None,
            in_menu_loop: false,
            pending: None,
            destroyed: false,
        }));
        let hook: Rc<dyn Win32MenuHook> = Rc::new(BarHook(Rc::clone(&state)));
        if !set_hwnd_menu_hook(hwnd as isize, Some(hook)) {
            return Err(MenuError::Backend("failed to attach Win32MenuHook".into()));
        }
        Ok(Self { state })
    }

    #[doc(hidden)] pub fn set(
        &mut self,
        descriptions: &[Description],
        app_menu_title: Option<&str>,
        sink: Sink,
    ) -> Result<(), MenuError> {
        let (hwnd, destroyed, start_offset) = {
            let s = self.state.borrow();
            (s.hwnd, s.destroyed, s.commands.next_start())
        };
        // SAFETY: validates `hwnd` on the UI thread before calling Win32 menu APIs.
        if destroyed || unsafe { IsWindow(hwnd) == 0 } {
            return Ok(());
        }
        let plan = plan_menu_bar_from(
            descriptions,
            app_menu_title,
            start_offset,
            |name| crate::labels::label(crate::Label::Menu(name)),
        );
        // SAFETY: builds the replacement menu bar before touching the existing one so failures
        // leave the previous bar intact.
        let new_menu = unsafe { build_bar(&plan)? };
        let pending = PendingBar {
            menu: new_menu,
            commands: plan.commands,
            accelerators: plan.accelerators,
            sink,
        };
        let (immediate, replaced) = {
            let mut s = self.state.borrow_mut();
            if s.in_menu_loop {
                (None, s.pending.replace(pending))
            } else {
                (Some(pending), None)
            }
        };
        drop(replaced);
        if let Some(pending) = immediate {
            apply_bar(&self.state, hwnd, pending, false)?;
        }
        Ok(())
    }

    /// Whether a Win32 menu bar (`HMENU`) is actually attached to the live window (not merely an
    /// active subclass controller with no visible menu bar).
    #[doc(hidden)] pub fn has_attached_menubar(&self) -> bool {
        let s = self.state.borrow();
        if s.destroyed || s.attached.is_null() {
            return false;
        }
        // SAFETY: read-only Win32 queries on the UI thread for the tracked window handle.
        unsafe { IsWindow(s.hwnd) != 0 && GetMenu(s.hwnd) == s.attached }
    }

    /// Looks up a keyboard shortcut among the currently attached Win32 menu bar's enabled items.
    /// Returns `(run, keys_first)`.
    #[doc(hidden)] pub fn match_accelerator(
        &self,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&KeyEvent>,
        mods: Mods,
        alt_graph: bool,
    ) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> {
        let s = self.state.borrow();
        let (id, keys_first) = find_accelerator(&s.accelerators, physical, logical, mods, alt_graph)?;
        let sink = s.sink.clone()?;
        let id = id.to_owned();
        Some((Arc::new(move || sink(&id)), keys_first))
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        let (hwnd, attached, destroyed, pending) = {
            let mut s = self.state.borrow_mut();
            s.in_menu_loop = false;
            s.exiting_commands = None;
            s.modal_turns = None;
            s.sink = None;
            let attached = std::mem::replace(&mut s.attached, std::ptr::null_mut());
            (s.hwnd, attached, s.destroyed, s.pending.take())
        };
        drop(pending);
        // SAFETY: only touches `hwnd` if it has not already run `WM_NCDESTROY` and is live.
        unsafe {
            if !destroyed && IsWindow(hwnd) != 0 {
                let _ = set_hwnd_menu_hook(hwnd as isize, None);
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
