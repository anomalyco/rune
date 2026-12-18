//! Pure state machines and classifiers for the Windows system tray backend (`win32.rs`).
//!
//! Kept free of Win32 handles so every transition compiles and runs under unit tests on all
//! platforms.

use super::{
    MAX_SUBMENU_DEPTH, ResolvedTrayItem, TrayItem, win32_menu_label,
    win32_menu_label_with_shortcut,
};

/// Win32 ABI message constants delivered via `NOTIFYICONDATAW::uCallbackMessage` (default version).
#[doc(hidden)] pub const WIN32_WM_CONTEXTMENU: u32 = 0x007B;
#[doc(hidden)] pub const WIN32_WM_LBUTTONUP: u32 = 0x0202;
#[doc(hidden)] pub const WIN32_WM_RBUTTONUP: u32 = 0x0205;
/// `NIN_SELECT | NINF_KEY` (`WM_USER + 1` in `shellapi.h`), not exported by `windows-sys`.
#[doc(hidden)] pub const WIN32_NIN_KEYSELECT: u32 = 0x0401;

/// Where a tray popup menu should anchor when shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MenuAnchor {
    /// Mouse-initiated open: prefer the live cursor position at show time.
    Cursor,
    /// Keyboard-initiated open: prefer the tray icon's bounding-box centre, falling back to the
    /// live cursor position if `Shell_NotifyIconGetRect` is unavailable.
    IconOrCursor,
}

/// How a default-version Win32 tray callback notification should be routed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CallbackAction {
    /// Primary click (`WM_LBUTTONUP`) or keyboard select (`NIN_KEYSELECT`).
    Primary(MenuAnchor),
    /// Secondary click (`WM_RBUTTONUP`) or keyboard context menu (`WM_CONTEXTMENU`).
    ContextMenu(MenuAnchor),
}

/// Classifies a default-version `NOTIFYICONDATAW::uCallbackMessage` notification.
///
/// Rejects notifications whose `wParam` does not match `expected_icon_id`.
#[doc(hidden)] pub fn classify_callback(
    wparam: usize,
    expected_icon_id: u32,
    lparam_msg: u32,
) -> Option<CallbackAction> {
    if wparam != expected_icon_id as usize {
        return None;
    }
    match lparam_msg {
        WIN32_WM_LBUTTONUP => Some(CallbackAction::Primary(MenuAnchor::Cursor)),
        WIN32_NIN_KEYSELECT => Some(CallbackAction::Primary(MenuAnchor::IconOrCursor)),
        WIN32_WM_RBUTTONUP => Some(CallbackAction::ContextMenu(MenuAnchor::Cursor)),
        WIN32_WM_CONTEXTMENU => Some(CallbackAction::ContextMenu(MenuAnchor::IconOrCursor)),
        _ => None,
    }
}

/// Computes the popup menu screen point `[x, y]` from the requested [`MenuAnchor`], optional icon
/// rectangle `[x, y, width, height]`, and optional cursor position `[x, y]`.
#[doc(hidden)] pub fn resolve_anchor_point(
    anchor: MenuAnchor,
    icon_rect: Option<[i32; 4]>,
    cursor: Option<[i32; 2]>,
) -> [i32; 2] {
    let icon_center =
        icon_rect.map(|[x, y, w, h]| [x.saturating_add(w / 2), y.saturating_add(h / 2)]);
    match anchor {
        MenuAnchor::Cursor => cursor.or(icon_center).unwrap_or([0, 0]),
        MenuAnchor::IconOrCursor => icon_center.or(cursor).unwrap_or([0, 0]),
    }
}

/// One allocated 16-bit Win32 popup command entry (1-based: slot `i` is command id `i + 1`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct Win32CommandEntry {
    #[doc(hidden)] pub id: String,
    #[doc(hidden)] pub enabled: bool,
}

/// One planned Win32 tray popup menu entry.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Win32MenuEntry {
    Action {
        command_id: u16,
        label: String,
        enabled: bool,
        checked: Option<bool>,
    },
    Submenu {
        label: String,
        enabled: bool,
        children: Vec<Win32MenuEntry>,
    },
    Separator,
}

/// Pure plan for a Win32 tray popup menu tree and its pre-order command-id table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct Win32MenuPlan {
    #[doc(hidden)] pub entries: Vec<Win32MenuEntry>,
    #[doc(hidden)] pub commands: Vec<Win32CommandEntry>,
}

impl Win32MenuPlan {
    /// Resolves a `TrackPopupMenu(..., TPM_RETURNCMD, ...)` return value (1-based command id) to
    /// the picked enabled item's id, rejecting disabled items and items inside disabled submenus.
    #[doc(hidden)] pub fn lookup(&self, picked: i32) -> Option<String> {
        let index = usize::try_from(picked).ok()?.checked_sub(1)?;
        let entry = self.commands.get(index)?;
        entry.enabled.then(|| entry.id.clone())
    }
}

/// Plans a Win32 tray popup menu tree from `items`, assigning consecutive 1-based `u16` command
/// ids to `Action` and `Check` leaves across nested submenus, propagating disabled parent
/// submenus, formatting shortcut labels after `\t`, and stopping submenu descent at
/// [`MAX_SUBMENU_DEPTH`]. Leaves past the 65,535th command id are omitted without wrapping to 0.
#[doc(hidden)] pub fn plan_win32_menu(items: &[TrayItem]) -> Win32MenuPlan {
    let mut commands = Vec::new();
    let entries = plan_win32_level(items, 0, true, &mut commands);
    Win32MenuPlan { entries, commands }
}

#[doc(hidden)] pub fn plan_win32_level(
    items: &[TrayItem],
    depth: usize,
    ancestors_enabled: bool,
    commands: &mut Vec<Win32CommandEntry>,
) -> Vec<Win32MenuEntry> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item.resolve() {
            ResolvedTrayItem::Action { id, label, enabled, shortcut } => {
                let Ok(command_id) = u16::try_from(commands.len() + 1) else { continue };
                let effective = ancestors_enabled && enabled;
                commands.push(Win32CommandEntry { id: id.to_owned(), enabled: effective });
                out.push(Win32MenuEntry::Action {
                    command_id,
                    label: win32_menu_label_with_shortcut(label, shortcut),
                    enabled: effective,
                    checked: None,
                });
            }
            ResolvedTrayItem::Check { id, label, enabled, checked, shortcut } => {
                let Ok(command_id) = u16::try_from(commands.len() + 1) else { continue };
                let effective = ancestors_enabled && enabled;
                commands.push(Win32CommandEntry { id: id.to_owned(), enabled: effective });
                out.push(Win32MenuEntry::Action {
                    command_id,
                    label: win32_menu_label_with_shortcut(label, shortcut),
                    enabled: effective,
                    checked: Some(checked),
                });
            }
            ResolvedTrayItem::Submenu { label, enabled, items: children } => {
                let effective = ancestors_enabled && enabled;
                let planned_children = if depth < MAX_SUBMENU_DEPTH {
                    plan_win32_level(children, depth + 1, effective, commands)
                } else {
                    Vec::new()
                };
                out.push(Win32MenuEntry::Submenu {
                    label: win32_menu_label(label),
                    enabled: effective,
                    children: planned_children,
                });
            }
            ResolvedTrayItem::Separator => out.push(Win32MenuEntry::Separator),
        }
    }
    out
}

/// Resolves a `TrackPopupMenu(..., TPM_RETURNCMD, ...)` return value (1-based command id across
/// pre-order `Action`/`Check` leaves) to the picked enabled item's id.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn picked_menu_item_id(menu: &[TrayItem], picked: i32) -> Option<String> {
    plan_win32_menu(menu).lookup(picked)
}

/// Whether the notification icon is currently registered with Explorer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum IconState {
    /// Initial `NIM_ADD` (or a `TaskbarCreated` re-add) failed while the shell was unavailable;
    /// the hidden top-level window stays alive to register when `"TaskbarCreated"` arrives or on
    /// a later tooltip/icon update.
    #[default]
    Pending,
    /// `Shell_NotifyIconW(NIM_ADD, ...)` succeeded.
    Registered,
}

/// Which `Shell_NotifyIconW` action an `UPDATE` message should execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum UpdateOp {
    Add,
    Modify,
}

/// Returns whether an incoming Win32 message matches the registered `"TaskbarCreated"` broadcast.
///
/// Guards against `taskbar_created == 0` (when `RegisterWindowMessageW` failed), which would
/// otherwise collide with `WM_NULL`.
#[doc(hidden)] pub fn is_taskbar_created(message: u32, taskbar_created: u32) -> bool {
    taskbar_created != 0 && message == taskbar_created
}

/// Returns whether `create()` should keep the hidden top-level window alive after initial
/// `NIM_ADD` fails so Explorer startup can register the icon via `"TaskbarCreated"`.
#[doc(hidden)] pub fn retain_window_on_add_failure(taskbar_created: u32) -> bool {
    taskbar_created != 0
}

/// Updates [`IconState`] after an `NIM_ADD` attempt (initial creation or `"TaskbarCreated"`).
#[doc(hidden)] pub fn icon_state_after_add(added: bool) -> IconState {
    if added { IconState::Registered } else { IconState::Pending }
}

/// Picks `NIM_ADD` while still [`IconState::Pending`] so live updates recover once Explorer is
/// ready, and `NIM_MODIFY` once [`IconState::Registered`].
#[doc(hidden)] pub fn update_op(state: IconState) -> UpdateOp {
    match state {
        IconState::Pending => UpdateOp::Add,
        IconState::Registered => UpdateOp::Modify,
    }
}

/// Updates [`IconState`] after executing [`update_op`].
#[doc(hidden)] pub fn icon_state_after_update(state: IconState, succeeded: bool) -> IconState {
    match state {
        IconState::Pending => icon_state_after_add(succeeded),
        IconState::Registered => IconState::Registered,
    }
}

/// Decodes Windows' `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`
/// `SystemUsesLightTheme` DWORD into whether the taskbar is dark.
///
/// `Some(0)` and `None` (absent value, the Windows default dark taskbar) map to `true` (dark);
/// any non-zero value maps to `false` (light).
#[doc(hidden)] pub const fn system_uses_light_theme_is_dark(value: Option<u32>) -> bool {
    !matches!(value, Some(v) if v != 0)
}

/// Whether a Windows `WM_SETTINGCHANGE` UTF-16 area name (`None` when `lParam == 0`) signals a
/// taskbar color-set refresh (`"ImmersiveColorSet"`, ASCII case-insensitive, or `None`).
#[doc(hidden)] pub fn should_refresh_theme_area(area: Option<&[u16]>) -> bool {
    rune_host::platform::accent::windows::is_immersive_color_set_area(area)
}

/// Returns the monochrome RGB channel (`0xff` white on a dark taskbar, `0x00` black on a light
/// taskbar) used to auto-tint `TrayIcon::template(true)` bitmaps on Windows, or `None` for
/// non-template icons.
#[doc(hidden)] pub const fn template_tint_rgb(template: bool, taskbar_dark: bool) -> Option<u8> {
    if template {
        Some(if taskbar_dark { 0xff } else { 0x00 })
    } else {
        None
    }
}

/// Planned action after re-reading the Windows taskbar theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ThemeTransition {
    /// Whether the taskbar's dark/light state changed from `reported_dark`.
    #[doc(hidden)]
    pub changed: bool,
    /// Whether the retained template `HICON` must be rebuilt and applied
    /// (`is_template && applied_dark != Some(next_dark)`).
    #[doc(hidden)]
    pub rebuild_icon: bool,
}

/// Computes whether a taskbar theme reading requires rebuilding a template icon and emitting
/// [`super::TrayEvent::ThemeChanged`].
///
/// Tracks the observed/reported taskbar theme (`reported_dark`) separately from the tint last
/// successfully applied to the live template icon (`applied_dark`), so a failed icon creation or
/// `Shell_NotifyIconW` update retries on the next same-theme notification (including
/// `TaskbarCreated`) without re-emitting `ThemeChanged`.
#[doc(hidden)]
pub const fn plan_theme_transition(
    reported_dark: bool,
    applied_dark: Option<bool>,
    next_dark: bool,
    is_template: bool,
) -> ThemeTransition {
    let changed = reported_dark != next_dark;
    let tint_matches = match applied_dark {
        Some(d) => d == next_dark,
        None => false,
    };
    ThemeTransition {
        changed,
        rebuild_icon: is_template && !tint_matches,
    }
}

/// Returns the updated `applied_dark` tint after attempting to rebuild and deliver a template icon
/// for `next_dark`.
///
/// - `created == false`: the existing `HICON` stays in place, so `prev_applied` is preserved.
/// - `created && delivered`: returns `Some(next_dark)`.
/// - `created && !delivered`: the slot was swapped without a confirmed shell update, so returns
///   `None` to force a retry on both same-theme and reverse-theme refreshes.
#[doc(hidden)]
pub const fn applied_dark_after_rebuild(
    prev_applied: Option<bool>,
    next_dark: bool,
    created: bool,
    delivered: bool,
) -> Option<bool> {
    match (created, delivered) {
        (false, _) => prev_applied,
        (true, true) => Some(next_dark),
        (true, false) => None,
    }
}

/// Returns the updated `applied_dark` tint after handling `TaskbarCreated` (`NIM_DELETE` +
/// `NIM_ADD`).
#[doc(hidden)]
pub const fn applied_dark_after_taskbar_created(
    prev_applied: Option<bool>,
    next_dark: bool,
    is_template: bool,
    rebuilt: bool,
    created: bool,
    added: bool,
) -> Option<bool> {
    if !is_template || !added {
        None
    } else if rebuilt {
        applied_dark_after_rebuild(prev_applied, next_dark, created, true)
    } else {
        prev_applied
    }
}

/// Explicit lifecycle state for the tray thread's modal `TrackPopupMenu` loop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum MenuPhase {
    #[default]
    Idle,
    /// Emitting `TrayEvent::MenuOpened` and checking `SetForegroundWindow` admission.
    Preparing { anchor: MenuAnchor },
    /// Inside `TrackPopupMenu`'s nested modal message loop.
    Tracking,
    /// A new menu request arrived during `Tracking`; cancellation was requested (`EndMenu` or
    /// `WM_CANCELMODE`), any raced command must be discarded, and a deferred reopen message will
    /// be posted after `WM_NULL`.
    Cancelling { reopen: MenuAnchor },
    /// `WM_NULL` and the deferred reopen message have been posted; awaiting dispatch.
    ReopenPosted { anchor: MenuAnchor },
    /// `WM_DESTROY` ran; suppress further opens, command dispatch, and deferred reopens.
    Closing,
}

/// Immediate action returned by [`MenuPhase::request_open`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum OpenAction {
    /// Proceed to emit `TrayEvent::MenuOpened`, snapshot items, check foreground, and track.
    Start,
    /// Cancel the active modal `TrackPopupMenu` loop (`EndMenu`, fallback `WM_CANCELMODE`).
    CancelActive,
    /// Coalesced into an active prepare, cancel, queued reopen, or teardown; no Win32 call now.
    Coalesced,
}

/// Outcome returned by [`MenuPhase::finish_tracking`] after `TrackPopupMenu` exits and `WM_NULL`
/// has been posted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FinishAction {
    /// Normal exit: accept the picked command id if enabled.
    AcceptCommand,
    /// Cancelled for replacement: discard any raced command id and post `REOPEN_MENU`.
    DiscardAndPostReopen,
    /// Window is closing (or unexpected state): discard any returned command id.
    Discard,
}

impl MenuPhase {
    /// Handles a request to open the tray popup menu at `anchor`.
    #[doc(hidden)] pub fn request_open(&mut self, anchor: MenuAnchor) -> OpenAction {
        match *self {
            Self::Idle => {
                *self = Self::Preparing { anchor };
                OpenAction::Start
            }
            Self::Preparing { .. } => {
                *self = Self::Preparing { anchor };
                OpenAction::Coalesced
            }
            Self::Tracking => {
                *self = Self::Cancelling { reopen: anchor };
                OpenAction::CancelActive
            }
            Self::Cancelling { .. } => {
                *self = Self::Cancelling { reopen: anchor };
                OpenAction::Coalesced
            }
            Self::ReopenPosted { .. } => {
                *self = Self::ReopenPosted { anchor };
                OpenAction::Coalesced
            }
            Self::Closing => OpenAction::Coalesced,
        }
    }

    /// Aborts preparation (empty menu or denied foreground admission), returning to [`Self::Idle`]
    /// unless the window is already [`Self::Closing`].
    #[doc(hidden)] pub fn abort_prepare(&mut self) {
        if matches!(*self, Self::Preparing { .. }) {
            *self = Self::Idle;
        }
    }

    /// Moves from [`Self::Preparing`] into [`Self::Tracking`], returning the latest anchor, or
    /// `None` if teardown began during preparation.
    #[doc(hidden)] pub fn begin_tracking(&mut self) -> Option<MenuAnchor> {
        match *self {
            Self::Preparing { anchor } => {
                *self = Self::Tracking;
                Some(anchor)
            }
            _ => None,
        }
    }

    /// Completes modal tracking after `TrackPopupMenu` returns and `WM_NULL` has been posted.
    #[doc(hidden)] pub fn finish_tracking(&mut self) -> FinishAction {
        match *self {
            Self::Tracking => {
                *self = Self::Idle;
                FinishAction::AcceptCommand
            }
            Self::Cancelling { reopen } => {
                *self = Self::ReopenPosted { anchor: reopen };
                FinishAction::DiscardAndPostReopen
            }
            Self::Closing => FinishAction::Discard,
            Self::Idle | Self::Preparing { .. } | Self::ReopenPosted { .. } => {
                *self = Self::Idle;
                FinishAction::Discard
            }
        }
    }

    /// Resets [`Self::ReopenPosted`] back to [`Self::Idle`] if posting the deferred reopen fails.
    #[doc(hidden)] pub fn reopen_post_failed(&mut self) {
        if matches!(*self, Self::ReopenPosted { .. }) {
            *self = Self::Idle;
        }
    }

    /// Consumes a queued deferred reopen when `REOPEN_MENU` is dispatched.
    #[doc(hidden)] pub fn take_reopen(&mut self) -> Option<MenuAnchor> {
        match *self {
            Self::ReopenPosted { anchor } => {
                *self = Self::Idle;
                Some(anchor)
            }
            _ => None,
        }
    }

    /// Marks the tray window as destroying.
    #[doc(hidden)] pub fn mark_closing(&mut self) {
        *self = Self::Closing;
    }

    /// Drop-guard safety reset if a panic unwinds mid-prepare or mid-track.
    #[doc(hidden)] pub fn unwind_reset(&mut self) {
        if matches!(*self, Self::Preparing { .. } | Self::Tracking | Self::Cancelling { .. }) {
            *self = Self::Idle;
        }
    }
}
