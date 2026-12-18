//! `Shell_NotifyIcon` on a hidden top-level tool window that owns its thread and message loop.
//! Using an unparented `WS_POPUP` window (rather than `HWND_MESSAGE`) lets Explorer's
//! `HWND_BROADCAST` `"TaskbarCreated"` notifications arrive after an Explorer restart or
//! primary-DPI change. If initial `NIM_ADD` fails transiently before Explorer is ready, the
//! window stays alive and registers automatically once `"TaskbarCreated"` arrives (or on a later
//! tooltip/icon update).
//!
//! By default a primary click (`WM_LBUTTONUP`) or keyboard select (`NIN_KEYSELECT`) activates,
//! while a secondary click (`WM_RBUTTONUP`) or keyboard context menu (`WM_CONTEXTMENU`) sends
//! `TrayEvent::MenuOpened` before opening a `TrackPopupMenu` menu; with
//! `TraySpec::menu_on_primary_click`, primary actions also open the menu while it has items.
//! `TraySpec::accept_file_drops` is unsupported on Windows and ignored as a no-op.

#![allow(unsafe_code)]

use super::{
    Handler, MAX_SUBMENU_DEPTH, TrayError, TrayEvent, TrayIcon, TrayItem, TraySpec,
    win32_state::{
        CallbackAction, FinishAction, IconState, MenuAnchor, MenuPhase, OpenAction, UpdateOp,
        Win32MenuEntry, applied_dark_after_rebuild, applied_dark_after_taskbar_created,
        classify_callback, icon_state_after_add, icon_state_after_update, is_taskbar_created,
        plan_theme_transition, plan_win32_menu, resolve_anchor_point, retain_window_on_add_failure,
        system_uses_light_theme_is_dark, template_tint_rgb, update_op,
    },
};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use super::win32_state::picked_menu_item_id;
use std::{
    cell::{Cell, RefCell},
    ptr,
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
};
use rune_host::platform::win32::{dark_mode, win_com};
use rune_win32::Win32::{
    Foundation::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Shell::*, WindowsAndMessaging::*},
};

#[doc(hidden)] pub const CALLBACK: u32 = WM_APP + 1;
#[doc(hidden)] pub const UPDATE: u32 = WM_APP + 2;
#[doc(hidden)] pub const REOPEN_MENU: u32 = WM_APP + 3;
#[doc(hidden)] pub const ICON_ID: u32 = 1;

#[doc(hidden)] pub struct Model {
    #[doc(hidden)] pub tooltip: String,
    #[doc(hidden)] pub accessibility_label: String,
    #[doc(hidden)] pub menu: Vec<TrayItem>,
    #[doc(hidden)] pub menu_on_primary_click: bool,
    #[doc(hidden)] pub pending_icon: Option<TrayIcon>,
    #[doc(hidden)] pub registered: bool,
}

#[doc(hidden)] pub struct Context {
    #[doc(hidden)] pub model: Arc<Mutex<Model>>,
    #[doc(hidden)] pub on_event: Handler,
    #[doc(hidden)] pub icon: Cell<HICON>,
    #[doc(hidden)] pub taskbar_created: u32,
    #[doc(hidden)] pub icon_state: Cell<IconState>,
    #[doc(hidden)] pub menu_phase: Cell<MenuPhase>,
    #[doc(hidden)] pub template_icon: RefCell<Option<TrayIcon>>,
    #[doc(hidden)] pub taskbar_dark: Cell<bool>,
    #[doc(hidden)]
    pub applied_dark: Cell<Option<bool>>,
}

#[doc(hidden)] pub struct MenuPhaseGuard<'a>(#[doc(hidden)] pub &'a Cell<MenuPhase>);
impl Drop for MenuPhaseGuard<'_> {
    fn drop(&mut self) {
        let mut phase = self.0.get();
        phase.unwind_reset();
        self.0.set(phase);
    }
}

#[doc(hidden)] pub struct OwnedPopup(#[doc(hidden)] pub HMENU);
impl Drop for OwnedPopup {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a live non-null `HMENU` created by `CreatePopupMenu` on this thread.
        unsafe { DestroyMenu(self.0) };
    }
}

#[doc(hidden)] pub fn dispatch_event(on_event: &Handler, event: TrayEvent) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_event(event))).is_err() {
        eprintln!("rune: tray callback panicked");
    }
}

#[doc(hidden)] pub fn set_icon_state(context: &Context, next: IconState, emit: bool) {
    let prev = context.icon_state.replace(next);
    if prev != next {
        let shown = next == IconState::Registered;
        context.model.lock().unwrap_or_else(|e| e.into_inner()).registered = shown;
        if emit {
            dispatch_event(&context.on_event, TrayEvent::HostChanged(shown));
        }
    }
}

#[doc(hidden)] pub struct Native {
    #[doc(hidden)] pub window: isize,
    #[doc(hidden)] pub model: Arc<Mutex<Model>>,
    #[doc(hidden)] pub worker: Option<JoinHandle<()>>,
}

#[doc(hidden)] pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn last_error(what: &str) -> TrayError {
    // SAFETY: Reads this thread's last Win32 status immediately after a failed call.
    TrayError::Backend(format!("{what} failed: Win32 error {}", unsafe { GetLastError() }))
}

/// Validates that every bitmap on `icon` has non-zero dimensions that fit `CreateIcon`.
#[doc(hidden)] pub fn validate_icon_dimensions(icon: &TrayIcon) -> Result<(), TrayError> {
    for bitmap in icon.bitmaps() {
        if bitmap.width == 0 || bitmap.height == 0 {
            return Err(TrayError::Backend("tray icon dimensions must be non-zero".into()));
        }
        if i32::try_from(bitmap.width).is_err() || i32::try_from(bitmap.height).is_err() {
            return Err(TrayError::Backend("tray icon dimensions overflow".into()));
        }
    }
    Ok(())
}

#[doc(hidden)] pub fn target_icon_size() -> (u32, u32) {
    // SAFETY: `GetSystemMetrics` reads read-only system small-icon dimensions.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)) };
    (u32::try_from(w).unwrap_or(16).max(1), u32::try_from(h).unwrap_or(16).max(1))
}

/// Reads `HKCU\...\Themes\Personalize\SystemUsesLightTheme` (`0` or absent -> `true` dark).
#[doc(hidden)] pub fn taskbar_dark() -> bool {
    const SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    let val = rune_core::win_reg::CURRENT_USER
        .open(SUBKEY).ok().and_then(|k| win_com::read_u32_lossless(&k, "SystemUsesLightTheme"));
    system_uses_light_theme_is_dark(val)
}

/// 32-bit BGRA icon with a 1-bit AND mask for transparent pixels; picks the bitmap best matching
/// `target_w × target_h` and auto-tints `template` icons for `dark` taskbars.
#[doc(hidden)] pub fn create_icon_for_size_tinted(icon: &TrayIcon, target_w: u32, target_h: u32, dark: bool) -> HICON {
    if super::validate_icon(icon).is_err() || validate_icon_dimensions(icon).is_err() {
        return ptr::null_mut();
    }
    let b = super::select_bitmap_for_size(icon, target_w, target_h);
    let (Ok(w), Ok(h)) = (i32::try_from(b.width), i32::try_from(b.height)) else { return ptr::null_mut(); };
    let tint = template_tint_rgb(icon.template, dark);
    let Some((mask, bgra)) = super::win32_icon_bits_tinted(b.width, b.height, b.rgba, tint) else {
        return ptr::null_mut();
    };
    // SAFETY: `mask` holds h WORD-aligned 1-bit rows and `bgra` h rows of w 32-bit pixels, the
    // sizes `CreateIcon` reads for these dimensions; both outlive the call, which copies them.
    unsafe { CreateIcon(ptr::null_mut(), w, h, 1, 32, mask.as_ptr(), bgra.as_ptr()) }
}

/// Builds a Win32 `HICON` best matching `target_w × target_h` for the current taskbar theme.
#[doc(hidden)] pub fn create_icon_for_size(icon: &TrayIcon, tw: u32, th: u32) -> HICON {
    create_icon_for_size_tinted(icon, tw, th, taskbar_dark())
}

#[doc(hidden)] pub fn create_icon_for_theme(icon: &TrayIcon, dark: bool) -> HICON {
    let (tw, th) = target_icon_size();
    create_icon_for_size_tinted(icon, tw, th, dark)
}

/// Builds a Win32 `HICON` using the representation best matching `SM_CXSMICON × SM_CYSMICON`.
#[doc(hidden)] pub fn create_icon(icon: &TrayIcon) -> HICON { create_icon_for_theme(icon, taskbar_dark()) }

/// Replaces `slot` with `next` when non-null and returns the previous handle so the caller can
/// destroy it after `Shell_NotifyIconW` completes.
#[doc(hidden)] pub fn swap_icon(slot: &Cell<HICON>, next: HICON) -> Option<HICON> {
    if next.is_null() {
        return None;
    }
    let old = slot.replace(next);
    (!old.is_null()).then_some(old)
}

#[doc(hidden)] pub fn icon_identifier(hwnd: HWND) -> NOTIFYICONIDENTIFIER {
    // SAFETY: NOTIFYICONIDENTIFIER is plain data; zero is its documented empty value.
    let mut id: NOTIFYICONIDENTIFIER = unsafe { std::mem::zeroed() };
    id.cbSize = size_of::<NOTIFYICONIDENTIFIER>() as u32;
    id.hWnd = hwnd;
    id.uID = ICON_ID;
    id
}

#[doc(hidden)] pub fn rect_to_xywh(r: RECT) -> Option<[i32; 4]> {
    let w = r.right.checked_sub(r.left)?;
    let h = r.bottom.checked_sub(r.top)?;
    (w > 0 && h > 0).then_some([r.left, r.top, w, h])
}

#[doc(hidden)] pub fn icon_rect(hwnd: HWND) -> Option<[i32; 4]> {
    if hwnd.is_null() {
        return None;
    }
    let id = icon_identifier(hwnd);
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: `id` is initialized with `cbSize` and names this tray's window and icon id; `rect`
    // is a valid out-pointer.
    let hr = unsafe { Shell_NotifyIconGetRect(&id, &mut rect) };
    (hr >= 0).then(|| rect_to_xywh(rect)).flatten()
}

#[doc(hidden)] pub fn anchor_point(hwnd: HWND, anchor: MenuAnchor) -> POINT {
    let cursor = || {
        let mut at = POINT { x: 0, y: 0 };
        // SAFETY: `at` is a valid out-pointer for `GetCursorPos`.
        (unsafe { GetCursorPos(&mut at) } != 0).then_some([at.x, at.y])
    };
    let [x, y] = match anchor {
        MenuAnchor::Cursor => {
            let c = cursor();
            let r = if c.is_none() { icon_rect(hwnd) } else { None };
            resolve_anchor_point(anchor, r, c)
        }
        MenuAnchor::IconOrCursor => {
            let r = icon_rect(hwnd);
            let c = if r.is_none() { cursor() } else { None };
            resolve_anchor_point(anchor, r, c)
        }
    };
    POINT { x, y }
}

#[doc(hidden)] pub fn menu_item_flags(enabled: bool, checked: Option<bool>) -> u32 {
    let mut flags = MF_STRING;
    if !enabled {
        flags |= MF_GRAYED;
    }
    if let Some(is_checked) = checked {
        flags |= if is_checked { MF_CHECKED } else { MF_UNCHECKED };
    }
    flags
}

#[doc(hidden)] pub fn submenu_item_flags(enabled: bool) -> u32 {
    MF_STRING | MF_POPUP | if enabled { 0 } else { MF_GRAYED }
}

/// Builds a Win32 `HMENU` popup tree from planned entries. Each attached child submenu transfers
/// ownership to its parent only after `AppendMenuW` succeeds; failed appends destroy the child
/// via `OwnedPopup::drop`.
#[doc(hidden)] pub fn build_popup_menu(entries: &[Win32MenuEntry]) -> Option<OwnedPopup> {
    build_popup_level(entries, 0)
}

#[doc(hidden)] pub fn build_popup_level(entries: &[Win32MenuEntry], depth: usize) -> Option<OwnedPopup> {
    // SAFETY: `CreatePopupMenu` / `AppendMenuW` run on the calling thread; UTF-16 labels are
    // NUL-terminated and copied by Win32.
    unsafe {
        let popup = OwnedPopup(CreatePopupMenu());
        if popup.0.is_null() {
            return None;
        }
        for entry in entries {
            match entry {
                Win32MenuEntry::Action { command_id, label, enabled, checked } => {
                    let flags = menu_item_flags(*enabled, *checked);
                    AppendMenuW(popup.0, flags, usize::from(*command_id), wide(label).as_ptr());
                }
                Win32MenuEntry::Submenu { label, enabled, children } => {
                    let child_entries = if depth < MAX_SUBMENU_DEPTH { children.as_slice() } else { &[] };
                    let Some(child) = build_popup_level(child_entries, depth + 1) else { continue };
                    let flags = submenu_item_flags(*enabled);
                    if AppendMenuW(popup.0, flags, child.0 as usize, wide(label).as_ptr()) != 0 {
                        std::mem::forget(child);
                    }
                }
                Win32MenuEntry::Separator => {
                    AppendMenuW(popup.0, MF_SEPARATOR, 0, ptr::null());
                }
            }
        }
        Some(popup)
    }
}

#[doc(hidden)] pub fn data(hwnd: HWND, flags: u32) -> NOTIFYICONDATAW {
    // SAFETY: NOTIFYICONDATAW is plain data; zero is its documented empty value.
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = ICON_ID;
    data.uFlags = flags;
    data
}

#[doc(hidden)] pub fn set_tip(data: &mut NOTIFYICONDATAW, tooltip: &str) {
    let tip = super::truncate_utf16(tooltip, data.szTip.len() - 1);
    data.szTip[..tip.len()].copy_from_slice(&tip);
    data.szTip[tip.len()] = 0;
}

#[doc(hidden)] pub fn notify(hwnd: HWND, context: &Context, message: NOTIFY_ICON_MESSAGE) -> bool {
    let mut data = data(hwnd, NIF_MESSAGE | NIF_ICON | NIF_TIP);
    data.uCallbackMessage = CALLBACK;
    data.hIcon = context.icon.get();
    let tip = {
        let model = context.model.lock().unwrap_or_else(|e| e.into_inner());
        super::win32_resolved_tip(&model.tooltip, &model.accessibility_label).to_owned()
    };
    set_tip(&mut data, &tip);
    // SAFETY: `data` is fully initialized for this window's icon.
    unsafe { Shell_NotifyIconW(message, &data) != 0 }
}

#[doc(hidden)] pub fn handle_update(
    context: &Context,
    make_icon: impl FnOnce(&TrayIcon) -> HICON,
    send_notify: impl FnOnce(NOTIFY_ICON_MESSAGE) -> bool,
    destroy_icon: impl FnOnce(HICON),
) {
    let pending = context.model.lock().unwrap_or_else(|e| e.into_inner()).pending_icon.take();
    let dark = context.taskbar_dark.get();
    let mut new_template = None;
    let replaced = pending.and_then(|icon| {
        let next = make_icon(&icon);
        let old = swap_icon(&context.icon, next);
        if !next.is_null() {
            new_template = Some(icon.template);
            *context.template_icon.borrow_mut() = icon.template.then_some(icon);
        }
        old
    });
    let state = context.icon_state.get();
    let message = match update_op(state) {
        UpdateOp::Add => NIM_ADD,
        UpdateOp::Modify => NIM_MODIFY,
    };
    let ok = send_notify(message);
    if let Some(is_template) = new_template {
        context
            .applied_dark
            .set((is_template && ok).then_some(dark));
    }
    set_icon_state(context, icon_state_after_update(state, ok), true);
    if let Some(old) = replaced {
        destroy_icon(old);
    }
}

#[doc(hidden)] pub fn refresh_theme(
    context: &Context, next_dark: bool, make_icon: impl FnOnce(&TrayIcon, bool) -> HICON,
    send_modify: impl FnOnce() -> bool, destroy_icon: impl FnOnce(HICON),
) -> bool {
    let prev = context.taskbar_dark.replace(next_dark);
    let prev_applied = context.applied_dark.get();
    let template = context.template_icon.borrow().clone();
    let tr = plan_theme_transition(prev, prev_applied, next_dark, template.is_some());
    if tr.rebuild_icon && let Some(icon) = template.as_ref() {
        let next = make_icon(icon, next_dark);
        let created = !next.is_null();
        let old = swap_icon(&context.icon, next);
        let delivered =
            created && context.icon_state.get() == IconState::Registered && send_modify();
        let updated = applied_dark_after_rebuild(prev_applied, next_dark, created, delivered);
        context.applied_dark.set(updated);
        if let Some(old) = old {
            destroy_icon(old);
        }
    }
    if tr.changed { dispatch_event(&context.on_event, TrayEvent::ThemeChanged(next_dark)); }
    tr.changed
}

#[doc(hidden)] pub fn handle_taskbar_created(
    context: &Context,
    delete_icon: impl FnOnce(),
    add_icon: impl FnOnce() -> bool,
) {
    // Delete before re-adding so primary-display DPI changes (where Explorer broadcasts
    // `TaskbarCreated` while keeping the previous icon registered) do not fail with duplicate id.
    delete_icon();
    set_icon_state(context, icon_state_after_add(add_icon()), true);
}

/// Cancels this thread's active modal menu loop, falling back to `WM_CANCELMODE` if `EndMenu`
/// reports failure.
#[doc(hidden)] pub fn cancel_active_menu_with(end_menu: impl FnOnce() -> bool, cancel_mode: impl FnOnce()) {
    if !end_menu() {
        cancel_mode();
    }
}

#[doc(hidden)] pub fn cancel_active_menu(hwnd: HWND) {
    cancel_active_menu_with(
        // SAFETY: Ends the active menu tracking loop on this thread, if any.
        || unsafe { EndMenu() != 0 },
        || {
            // SAFETY: `hwnd` is this thread's live tray window; `WM_CANCELMODE` asks its modal
            // menu loop to exit synchronously when `EndMenu` returns false.
            unsafe { SendMessageW(hwnd, WM_CANCELMODE, 0, 0) };
        },
    );
}

/// Orchestrates a tray menu open request through [`MenuPhase`]:
/// - Idle: emits [`TrayEvent::MenuOpened`] before foreground admission so lazy state refreshes
///   always trigger, aborts when empty or when `admit_foreground` fails, runs `track`, and either
///   returns the picked value or discards it and invokes `post_reopen` (after `WM_NULL`).
/// - Tracking: transitions to `Cancelling` and runs `cancel_active` without emitting a nested
///   `MenuOpened` or re-entering `TrackPopupMenu`.
/// - Preparing / Cancelling / ReopenPosted / Closing: coalesces the latest anchor and returns
///   `None`.
#[doc(hidden)] pub fn run_menu_request<T>(
    context: &Context,
    anchor: MenuAnchor,
    cancel_active: impl FnOnce(),
    admit_foreground: impl FnOnce() -> bool,
    track: impl FnOnce(&[TrayItem], MenuAnchor) -> Option<T>,
    post_reopen: impl FnOnce() -> bool,
) -> Option<T> {
    let mut phase = context.menu_phase.get();
    let action = phase.request_open(anchor);
    context.menu_phase.set(phase);
    match action {
        OpenAction::Start => {}
        OpenAction::CancelActive => {
            cancel_active();
            return None;
        }
        OpenAction::Coalesced => return None,
    }

    let _guard = MenuPhaseGuard(&context.menu_phase);
    dispatch_event(&context.on_event, TrayEvent::MenuOpened);

    let menu = context.model.lock().unwrap_or_else(|e| e.into_inner()).menu.clone();
    if menu.is_empty() {
        let mut phase = context.menu_phase.get();
        phase.abort_prepare();
        context.menu_phase.set(phase);
        return None;
    }

    if context.menu_phase.get() == MenuPhase::Closing {
        return None;
    }

    if !admit_foreground() {
        let mut phase = context.menu_phase.get();
        phase.abort_prepare();
        context.menu_phase.set(phase);
        return None;
    }

    let mut phase = context.menu_phase.get();
    let Some(resolved_anchor) = phase.begin_tracking() else {
        return None;
    };
    context.menu_phase.set(phase);

    let picked = track(&menu, resolved_anchor);

    let mut phase = context.menu_phase.get();
    let finish = phase.finish_tracking();
    context.menu_phase.set(phase);
    match finish {
        FinishAction::AcceptCommand => picked,
        FinishAction::DiscardAndPostReopen => {
            if !post_reopen() {
                let mut phase = context.menu_phase.get();
                phase.reopen_post_failed();
                context.menu_phase.set(phase);
            }
            None
        }
        FinishAction::Discard => None,
    }
}

/// Shows the menu at `anchor` (or cancels an active popup to reopen after `WM_NULL`) and returns
/// the picked enabled item's id.
#[doc(hidden)] pub fn pick(hwnd: HWND, context: &Context, anchor: MenuAnchor) -> Option<String> {
    run_menu_request(
        context,
        anchor,
        || cancel_active_menu(hwnd),
        // Without the foreground, the popup menu can fail to dismiss when clicking elsewhere.
        // SAFETY: `hwnd` is this thread's live hidden top-level tray window.
        || unsafe { SetForegroundWindow(hwnd) != 0 },
        |menu, resolved_anchor| {
            let plan = plan_win32_menu(menu);
            let popup = build_popup_menu(&plan.entries)?;
            let at = anchor_point(hwnd, resolved_anchor);
            let flags =
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | crate::popup_menu::layout();
            // SAFETY: `popup.0` and `hwnd` are live handles created on this window's thread.
            let picked = unsafe {
                let picked = TrackPopupMenu(popup.0, flags, at.x, at.y, 0, hwnd, ptr::null());
                // Post WM_NULL before any deferred REOPEN_MENU so the shell completes dismissal
                // first (per Microsoft Q135788).
                PostMessageW(hwnd, WM_NULL, 0, 0);
                picked
            };
            plan.lookup(picked)
        },
        // SAFETY: Posting to a window owned by this thread; a gone window drops the message.
        || unsafe { PostMessageW(hwnd, REOPEN_MENU, 0, 0) != 0 },
    )
}

#[doc(hidden)] pub unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Windows owns the message parameters. The context outlives the window and is only
    // used on its thread; it is cleared before destruction completes.
    unsafe {
        if message == WM_NCCREATE {
            let create = &*(l as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let Some(context) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Context).as_ref()
        else {
            return DefWindowProcW(hwnd, message, w, l);
        };
        match message {
            CALLBACK => {
                if let Some(action) = classify_callback(w, ICON_ID, l as u32) {
                    match action {
                        CallbackAction::Primary(anchor) => {
                            let open_menu = {
                                let model = context.model.lock().unwrap_or_else(|e| e.into_inner());
                                super::primary_click_opens_menu(
                                    model.menu_on_primary_click,
                                    !model.menu.is_empty(),
                                )
                            };
                            if open_menu {
                                if let Some(id) = pick(hwnd, context, anchor) {
                                    dispatch_event(&context.on_event, TrayEvent::Menu(id));
                                }
                            } else {
                                dispatch_event(
                                    &context.on_event,
                                    TrayEvent::Activate { token: None },
                                );
                            }
                        }
                        CallbackAction::ContextMenu(anchor) => {
                            if let Some(id) = pick(hwnd, context, anchor) {
                                dispatch_event(&context.on_event, TrayEvent::Menu(id));
                            }
                        }
                    }
                }
                0
            }
            REOPEN_MENU => {
                let mut phase = context.menu_phase.get();
                let anchor = phase.take_reopen();
                context.menu_phase.set(phase);
                if let Some(anchor) = anchor
                    && let Some(id) = pick(hwnd, context, anchor)
                {
                    dispatch_event(&context.on_event, TrayEvent::Menu(id));
                }
                0
            }
            UPDATE => {
                let dark = context.taskbar_dark.get();
                // SAFETY: `old` was replaced out of `context.icon` after `Shell_NotifyIconW`.
                handle_update(context, |icon| create_icon_for_theme(icon, dark), |m| notify(hwnd, context, m), |old| { DestroyIcon(old); });
                0
            }
            WM_SETTINGCHANGE => {
                if dark_mode::should_refresh_color_policy(l) {
                    // SAFETY: `old` was replaced out of `context.icon` after `NIM_MODIFY`.
                    refresh_theme(context, taskbar_dark(), create_icon_for_theme, || notify(hwnd, context, NIM_MODIFY), |old| { DestroyIcon(old); });
                }
                0
            }
            WM_DESTROY => {
                let prev = context.menu_phase.get();
                let mut phase = prev;
                phase.mark_closing();
                context.menu_phase.set(phase);
                if matches!(prev, MenuPhase::Tracking | MenuPhase::Cancelling { .. }) {
                    EndMenu();
                }
                Shell_NotifyIconW(NIM_DELETE, &data(hwnd, 0));
                context.applied_dark.set(None);
                set_icon_state(context, IconState::Pending, false);
                PostQuitMessage(0);
                0
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                DefWindowProcW(hwnd, message, w, l)
            }
            m if is_taskbar_created(m, context.taskbar_created) => {
                let next_dark = taskbar_dark();
                let template = context.template_icon.borrow().clone();
                let prev = context.taskbar_dark.replace(next_dark);
                let prev_applied = context.applied_dark.get();
                let tr = plan_theme_transition(prev, prev_applied, next_dark, template.is_some());
                let next = template
                    .as_ref()
                    .filter(|_| tr.rebuild_icon)
                    .map_or(ptr::null_mut(), |i| create_icon_for_theme(i, next_dark));
                let old = swap_icon(&context.icon, next);
                // SAFETY: `data` names this window's icon; deleting an unregistered one is a no-op.
                handle_taskbar_created(context, || { Shell_NotifyIconW(NIM_DELETE, &data(hwnd, 0)); }, || notify(hwnd, context, NIM_ADD));
                let added = context.icon_state.get() == IconState::Registered;
                let updated = applied_dark_after_taskbar_created(
                    prev_applied,
                    next_dark,
                    template.is_some(),
                    tr.rebuild_icon,
                    !next.is_null(),
                    added,
                );
                context.applied_dark.set(updated);
                // SAFETY: `old` was replaced out of `context.icon` and `NIM_ADD` used the new one.
                if let Some(old) = old { DestroyIcon(old); }
                if tr.changed { dispatch_event(&context.on_event, TrayEvent::ThemeChanged(next_dark)); }
                0
            }
            _ => DefWindowProcW(hwnd, message, w, l),
        }
    }
}

/// Creates the invisible, unparented top-level `WS_POPUP` tool window for tray callbacks and
/// `HWND_BROADCAST` `"TaskbarCreated"` notifications.
#[doc(hidden)] pub fn create_window(context: &mut Context) -> Result<HWND, TrayError> {
    let class = wide("RuneTray");
    // SAFETY: Class name is NUL-terminated; the context is stable until the message loop ends.
    unsafe {
        let instance = GetModuleHandleW(ptr::null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(last_error("RegisterClassW"));
        }
        // Unparented hidden WS_POPUP (not HWND_MESSAGE) so HWND_BROADCAST "TaskbarCreated" arrives
        // after Explorer restarts and primary-DPI changes. WS_EX_TOOLWINDOW keeps it out of the
        // taskbar, Alt+Tab, and single-instance window enumeration without blocking
        // SetForegroundWindow.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            ptr::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            (context as *mut Context).cast(),
        );
        if hwnd.is_null() {
            return Err(last_error("CreateWindowExW"));
        }
        Ok(hwnd)
    }
}

/// Creates the window and attempts initial `NIM_ADD` on this thread; the context lives as long as
/// the window. Keeps the hidden window alive in [`IconState::Pending`] if initial `NIM_ADD` fails
/// while `"TaskbarCreated"` is registered, so auto-started apps recover once Explorer starts.
#[doc(hidden)] pub fn create(context: &mut Context) -> Result<HWND, TrayError> {
    let hwnd = create_window(context)?;
    let added = notify(hwnd, context, NIM_ADD);
    if added && context.template_icon.borrow().is_some() && !context.icon.get().is_null() {
        context.applied_dark.set(Some(context.taskbar_dark.get()));
    }
    set_icon_state(context, icon_state_after_add(added), false);
    if !added && !retain_window_on_add_failure(context.taskbar_created) {
        let err = last_error("Shell_NotifyIconW");
        // SAFETY: `hwnd` was created above on this thread and cannot recover without a registered
        // `TaskbarCreated` message id.
        unsafe { DestroyWindow(hwnd) };
        return Err(err);
    }
    Ok(hwnd)
}

impl Native {
    #[doc(hidden)] pub fn new(spec: TraySpec, on_event: Handler) -> Result<Self, TrayError> {
        validate_icon_dimensions(&spec.icon)?;
        let model = Arc::new(Mutex::new(Model {
            tooltip: spec.tooltip.clone(),
            accessibility_label: String::new(),
            menu: spec.menu.clone(),
            menu_on_primary_click: spec.menu_on_primary_click,
            pending_icon: None,
            registered: false,
        }));
        let shared = model.clone();
        let (ready, result) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("rune-tray".into())
            .spawn(move || {
                let dark = taskbar_dark();
                let icon = create_icon_for_theme(&spec.icon, dark);
                let template_icon = spec.icon.template.then_some(spec.icon);
                // SAFETY: The name is NUL-terminated.
                let taskbar_created = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
                let mut context = Box::new(Context {
                    model: shared, on_event, icon: Cell::new(icon), taskbar_created,
                    icon_state: Cell::new(IconState::Pending), menu_phase: Cell::new(MenuPhase::Idle),
                    template_icon: RefCell::new(template_icon),
                    taskbar_dark: Cell::new(dark),
                    applied_dark: Cell::new(None),
                });
                match create(&mut context) {
                    Ok(hwnd) => {
                        ready.send(Ok(hwnd as isize)).ok();
                    }
                    Err(e) => {
                        let current = context.icon.replace(ptr::null_mut());
                        // SAFETY: The icon was created above and nothing else holds it.
                        if !current.is_null() {
                            unsafe { DestroyIcon(current) };
                        }
                        ready.send(Err(e)).ok();
                        return;
                    }
                }
                // SAFETY: A plain message loop for this thread's window; it ends with WM_QUIT.
                unsafe {
                    let mut msg: MSG = std::mem::zeroed();
                    while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    let current = context.icon.replace(ptr::null_mut());
                    if !current.is_null() {
                        DestroyIcon(current);
                    }
                }
                drop(context);
            })
            .map_err(|e| TrayError::Backend(e.to_string()))?;
        match result.recv() {
            Ok(Ok(window)) => {
                LIVE.lock().unwrap_or_else(|e| e.into_inner()).push(window);
                Ok(Self { window, model, worker: Some(worker) })
            }
            Ok(Err(e)) => {
                worker.join().ok();
                Err(e)
            }
            Err(_) => {
                worker.join().ok();
                Err(TrayError::Backend("tray thread exited".into()))
            }
        }
    }

    #[doc(hidden)] pub fn update(&self) {
        // SAFETY: Posting to a window owned by the tray thread; a gone window drops the message.
        unsafe { PostMessageW(self.window as HWND, UPDATE, 0, 0) };
    }

    #[doc(hidden)] pub fn set_menu(&self, menu: Vec<TrayItem>) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).menu = menu;
    }

    #[doc(hidden)] pub fn set_tooltip(&self, tooltip: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).tooltip = tooltip;
        self.update();
    }

    #[doc(hidden)] pub fn set_accessibility_label(&self, label: String) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).accessibility_label = label;
        self.update();
    }

    #[doc(hidden)] pub fn set_icon(&self, icon: TrayIcon) -> Result<(), TrayError> {
        validate_icon_dimensions(&icon)?;
        self.model.lock().unwrap_or_else(|e| e.into_inner()).pending_icon = Some(icon);
        self.update();
        Ok(())
    }

    #[doc(hidden)] pub fn set_icon_name(&self, _name: String) {}
    #[doc(hidden)] pub fn set_title(&self, _title: String) {}

    #[doc(hidden)] pub fn rect(&self) -> Option<[i32; 4]> {
        icon_rect(self.window as HWND)
    }

    #[doc(hidden)] pub fn host_shown(&self) -> Option<bool> {
        Some(self.model.lock().unwrap_or_else(|e| e.into_inner()).registered)
    }
}

/// The windows of the trays alive now, so a fast exit can take their icons off the
/// notification area (an icon a process leaves behind stays until the pointer passes over it).
#[doc(hidden)] pub static LIVE: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// Removes every tray icon at once, from whatever thread (`NIM_DELETE` names the icon by its
/// window and id); their threads and windows go with the process.
#[doc(hidden)] pub fn remove_all() {
    for &window in LIVE.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        // SAFETY: `data` names an icon this process added; a removed one fails harmlessly.
        unsafe { Shell_NotifyIconW(NIM_DELETE, &data(window as HWND, 0)) };
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).retain(|&w| w != self.window);
        // SAFETY: WM_CLOSE destroys the window on its own thread, which then quits its loop.
        unsafe { PostMessageW(self.window as HWND, WM_CLOSE, 0, 0) };
        if let Some(worker) = self.worker.take() {
            worker.join().ok();
        }
    }
}
