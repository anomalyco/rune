//! Per-window mutable state, Win32 style bitflags, diff application, and cursor confinement.

use std::io;
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use rune_alloc::bitflags;
use rune_win32::Win32::Foundation::{HWND, RECT};
use rune_win32::Win32::Graphics::Gdi::InvalidateRgn;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, EnableMenuItem, GWL_EXSTYLE, GWL_STYLE, GetMenu, GetSystemMenu,
    GetWindowLongW, GetWindowPlacement, HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOPMOST, IsZoomed,
    MF_BYCOMMAND, MF_DISABLED, MF_ENABLED, SC_CLOSE, SW_HIDE, SW_MINIMIZE, SW_RESTORE,
    SW_SHOWMINIMIZED, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOREPOSITION, SWP_NOSIZE, SWP_NOZORDER, SendMessageW,
    SetWindowLongW, SetWindowPlacement, SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
    WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED, WS_BORDER, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_EX_APPWINDOW, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_STATICEDGE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT,
    WS_EX_WINDOWEDGE, WS_MAXIMIZE, WS_MAXIMIZEBOX, WS_MINIMIZE, WS_MINIMIZEBOX,
    WS_OVERLAPPEDWINDOW, WS_POPUP, WS_SIZEBOX, WS_SYSMENU, WS_VISIBLE,
};

use crate::dpi::{PhysicalPosition, PhysicalSize, Size};
use crate::keyboard::ModifiersState;
use crate::window::{Fullscreen, Theme, WindowAttributes};

use super::dll;
use super::event_loop::SET_RETAIN_STATE_ON_SIZE_MSG_ID;
use super::fullscreen::apply_fullscreen_diff;
use super::icon::{SelectedCursor, WinIcon};
use super::show_plan::{
    execute_maximize_action, plan_apply_diff_show, show_window_maximized_no_activate,
};
use super::{
    WindowArea, get_cursor_clip, get_cursor_position, set_cursor_clip, set_cursor_hidden,
};

/// Saved pre-fullscreen window geometry for atomic restoration.
#[derive(Clone)]
pub(crate) struct SavedWindow {
    pub(crate) placement: WINDOWPLACEMENT,
    pub(crate) rect: RECT,
}

/// Bounds applied atomically alongside a fullscreen style change.
pub(crate) enum FullscreenBounds {
    Rect(RECT),
    Restore(SavedWindow),
    FrameOnly,
}

/// IME lifecycle phase for a Win32 window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImeState {
    Disabled,
    Enabled,
    Preedit,
}

bitflags! {
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub(crate) struct CursorFlags: u8 {
        const GRABBED   = 1 << 0;
        const HIDDEN    = 1 << 1;
        const IN_WINDOW = 1 << 2;
        const LOCKED    = 1 << 3;
    }
}

/// Screen-space `(left, top, right, bottom)` rectangle tuple for Win32 cursor clip tracking.
pub(crate) type RectTuple = (i32, i32, i32, i32);

/// Pure OS cursor synchronization plan derived from window state and an OS snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OsCursorSyncPlan {
    pub(crate) next_clip: Option<RectTuple>,
    pub(crate) release_prior_clip: Option<RectTuple>,
    pub(crate) set_hidden: Option<bool>,
}

/// Per-window pointer cursor, grab, and capture-count state.
#[derive(Clone)]
pub(crate) struct MouseProperties {
    pub(crate) selected_cursor: SelectedCursor,
    pub(crate) capture_count: u32,
    pub(crate) pressed_buttons: u8,
    cursor_flags: CursorFlags,
    pub(crate) os_clip_rect: Option<RectTuple>,
    pub(crate) os_hidden_applied: bool,
    pub(crate) last_position: Option<PhysicalPosition<f64>>,
}

impl MouseProperties {
    pub(crate) fn cursor_flags(&self) -> CursorFlags {
        self.cursor_flags
    }

    /// Clears tracked mouse-capture refcount and held-button bits.
    #[inline]
    pub(crate) fn clear_capture_tracking(&mut self) {
        self.capture_count = 0;
        self.pressed_buttons = 0;
    }

    pub(crate) fn set_cursor_flags_unlocked<F>(
        state: &Mutex<WindowState>,
        window: HWND,
        f: F,
    ) -> io::Result<()>
    where
        F: FnOnce(&mut CursorFlags),
    {
        let (old, new, snap) = {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            let old = guard.mouse.cursor_flags;
            f(&mut guard.mouse.cursor_flags);
            let new = guard.mouse.cursor_flags;
            let snap = (
                guard.can_own_cursor_clip(),
                guard.can_hide_cursor(),
                guard.mouse.os_clip_rect,
                guard.mouse.os_hidden_applied,
            );
            (old, new, snap)
        };
        if let Err(err) = apply_os_cursor_sync(state, window, new, snap.0, snap.1, snap.2, snap.3) {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.mouse.cursor_flags == new {
                guard.mouse.cursor_flags = old;
            }
            return Err(err);
        }
        Ok(())
    }

    /// Re-synchronizes Win32 cursor clip and visibility after a window lifecycle transition
    /// without holding the `WindowState` mutex across Win32 calls.
    pub(crate) fn sync_os_cursor_for_window(
        state: &Mutex<WindowState>,
        window: HWND,
        clear_in_window: bool,
    ) {
        let (flags, can_own_clip, can_hide, prior_clip, prior_hidden) = {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            if clear_in_window {
                guard.mouse.cursor_flags.remove(CursorFlags::IN_WINDOW);
            }
            let flags = guard.mouse.cursor_flags;
            let prior_clip = guard.mouse.os_clip_rect;
            let prior_hidden = guard.mouse.os_hidden_applied;
            if !flags.intersects(CursorFlags::GRABBED | CursorFlags::HIDDEN)
                && prior_clip.is_none()
                && !prior_hidden
            {
                return;
            }
            (flags, guard.can_own_cursor_clip(), guard.can_hide_cursor(), prior_clip, prior_hidden)
        };
        crate::win32::ignore(apply_os_cursor_sync(
            state,
            window,
            flags,
            can_own_clip,
            can_hide,
            prior_clip,
            prior_hidden,
        ));
    }

    /// Releases any OS cursor clip or `ShowCursor` hide applied by this window during teardown
    /// without querying its `HWND`.
    pub(crate) fn release_os_cursor_for_destroy(state: &Mutex<WindowState>) {
        let (prior_clip, prior_hidden) = {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            guard.mouse.cursor_flags = CursorFlags::empty();
            (
                guard.mouse.os_clip_rect.take(),
                mem::replace(&mut guard.mouse.os_hidden_applied, false),
            )
        };
        if let Some(prev) = prior_clip
            && get_cursor_clip().ok().map(rect_to_tuple) == Some(prev)
        {
            crate::win32::ignore(set_cursor_clip(None));
        }
        if prior_hidden {
            set_cursor_hidden(false);
        }
    }
}

bitflags! {
    /// Mirrors Win32 window style and lifecycle state for minimal style-diff updates.
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub(crate) struct WindowFlags: u32 {
        const RESIZABLE                    = 1 << 0;
        const MINIMIZABLE                  = 1 << 1;
        const MAXIMIZABLE                  = 1 << 2;
        const CLOSABLE                     = 1 << 3;
        const VISIBLE                      = 1 << 4;
        const ON_TASKBAR                   = 1 << 5;
        const ALWAYS_ON_TOP                = 1 << 6;
        const ALWAYS_ON_BOTTOM             = 1 << 7;
        const NO_BACK_BUFFER               = 1 << 8;
        const TRANSPARENT                  = 1 << 9;
        const CHILD                        = 1 << 10;
        const MAXIMIZED                    = 1 << 11;
        const POPUP                        = 1 << 12;
        const MARKER_EXCLUSIVE_FULLSCREEN  = 1 << 13;
        const MARKER_BORDERLESS_FULLSCREEN = 1 << 14;
        const MARKER_RETAIN_STATE_ON_SIZE  = 1 << 15;
        const MARKER_IN_SIZE_MOVE          = 1 << 16;
        const MINIMIZED                    = 1 << 17;
        const IGNORE_CURSOR_EVENT          = 1 << 18;
        const MARKER_DECORATIONS           = 1 << 19;
        const MARKER_UNDECORATED_SHADOW    = 1 << 20;
        const MARKER_ACTIVATE              = 1 << 21;
        const CLIP_CHILDREN                = 1 << 22;
        const NO_ACTIVATE                  = 1 << 23;
        const TOOL_WINDOW                  = 1 << 24;

        const EXCLUSIVE_FULLSCREEN_OR_MASK = Self::ALWAYS_ON_TOP.bits();
    }
}

crate::impl_flags_debug!(CursorFlags, WindowFlags);

/// Lock-free atomic snapshot of hot-path Win32 window queries (`scale_factor`, `has_focus`,
/// `is_visible`), updated alongside every `WindowState` write so `WM_MOUSEMOVE` never acquires
/// `Mutex<WindowState>`.
pub(crate) struct WindowAtomics {
    pub(crate) scale_factor_bits: AtomicU64,
    pub(crate) focused: AtomicBool,
    pub(crate) visible: AtomicBool,
}

impl WindowAtomics {
    pub(crate) fn new(scale_factor: f64, focused: bool, visible: bool) -> Self {
        Self {
            scale_factor_bits: AtomicU64::new(scale_factor.to_bits()),
            focused: AtomicBool::new(focused),
            visible: AtomicBool::new(visible),
        }
    }

    #[inline]
    pub(crate) fn scale_factor(&self) -> f64 {
        f64::from_bits(self.scale_factor_bits.load(Ordering::Relaxed))
    }

    #[inline]
    pub(crate) fn focused(&self) -> bool {
        self.focused.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn visible(&self) -> bool {
        self.visible.load(Ordering::Relaxed)
    }
}

/// Shared mutable state for a live Win32 window.
pub(crate) struct WindowState {
    pub(crate) atomics: Arc<WindowAtomics>,
    pub(crate) mouse: MouseProperties,
    pub(crate) min_size: Option<Size>,
    pub(crate) max_size: Option<Size>,
    pub(crate) resize_increments: Option<Size>,
    pub(crate) content_aspect_ratio: Option<(f32, f32)>,
    pub(crate) window_icon: Option<WinIcon>,
    pub(crate) taskbar_icon: Option<WinIcon>,
    pub(crate) saved_window: Option<SavedWindow>,
    pub(crate) scale_factor: f64,
    pub(crate) modifiers_state: ModifiersState,
    pub(crate) fullscreen: Option<Fullscreen>,
    pub(crate) current_theme: Theme,
    pub(crate) preferred_theme: Option<Theme>,
    pub(crate) window_flags: WindowFlags,
    pub(crate) ime_state: ImeState,
    pub(crate) ime_allowed: bool,
    pub(crate) is_active: bool,
    pub(crate) is_focused: bool,
    pub(crate) redraw_requested: bool,
    pub(crate) dragging: bool,
    pub(crate) skip_taskbar: bool,
}

impl WindowState {
    /// Marks an OS move/size drag as active and clears mouse capture/button tracking before
    /// `ReleaseCapture()` so the synchronous `WM_CAPTURECHANGED` does not emit `CaptureLost`
    /// ahead of the balancing `WM_LBUTTONUP` posted by `WM_EXITSIZEMOVE`.
    #[inline]
    pub(crate) fn begin_os_drag_tracking(&mut self) -> bool {
        if self.dragging {
            return false;
        }
        self.dragging = true;
        self.mouse.clear_capture_tracking();
        true
    }

    pub(crate) fn new(
        attributes: &WindowAttributes,
        scale_factor: f64,
        current_theme: Theme,
        preferred_theme: Option<Theme>,
    ) -> Self {
        Self {
            atomics: Arc::new(WindowAtomics::new(scale_factor, false, false)),
            mouse: MouseProperties {
                selected_cursor: SelectedCursor::default(),
                capture_count: 0,
                pressed_buttons: 0,
                cursor_flags: CursorFlags::empty(),
                os_clip_rect: None,
                os_hidden_applied: false,
                last_position: None,
            },
            min_size: attributes.min_inner_size,
            max_size: attributes.max_inner_size,
            resize_increments: attributes.resize_increments,
            content_aspect_ratio: None,
            window_icon: None,
            taskbar_icon: None,
            saved_window: None,
            scale_factor,
            modifiers_state: ModifiersState::default(),
            fullscreen: None,
            current_theme,
            preferred_theme,
            window_flags: WindowFlags::empty(),
            ime_state: ImeState::Disabled,
            ime_allowed: false,
            is_active: false,
            is_focused: false,
            redraw_requested: false,
            dragging: false,
            skip_taskbar: false,
        }
    }

    #[inline]
    pub(crate) fn window_flags(&self) -> WindowFlags {
        self.window_flags
    }

    #[inline]
    pub(crate) fn set_scale_factor(&mut self, scale_factor: f64) {
        self.scale_factor = scale_factor;
        self.atomics.scale_factor_bits.store(scale_factor.to_bits(), Ordering::Relaxed);
    }

    #[inline]
    fn sync_visible_atomic(&self) {
        self.atomics
            .visible
            .store(self.window_flags.contains(WindowFlags::VISIBLE), Ordering::Relaxed);
    }

    pub(crate) fn set_window_flags<F>(mut this: MutexGuard<'_, Self>, window: HWND, f: F)
    where
        F: FnOnce(&mut WindowFlags),
    {
        let old_flags = this.window_flags;
        f(&mut this.window_flags);
        let new_flags = this.window_flags;
        this.sync_visible_atomic();
        drop(this);
        old_flags.apply_diff(window, new_flags);
    }

    pub(crate) fn set_fullscreen_flags<F>(
        mut this: MutexGuard<'_, Self>,
        window: HWND,
        bounds: FullscreenBounds,
        f: F,
    ) where
        F: FnOnce(&mut WindowFlags),
    {
        let old_flags = this.window_flags;
        f(&mut this.window_flags);
        let new_flags = this.window_flags;
        this.sync_visible_atomic();
        drop(this);
        apply_fullscreen_diff(old_flags, window, new_flags, bounds);
    }

    #[inline]
    pub(crate) fn set_window_flags_in_place<F>(&mut self, f: F)
    where
        F: FnOnce(&mut WindowFlags),
    {
        f(&mut self.window_flags);
        self.sync_visible_atomic();
    }

    #[inline]
    pub(crate) fn has_active_focus(&self) -> bool {
        self.is_active && self.is_focused
    }

    #[inline]
    pub(crate) fn can_own_cursor_clip(&self) -> bool {
        self.has_active_focus() && self.can_hide_cursor()
    }

    #[inline]
    pub(crate) fn can_hide_cursor(&self) -> bool {
        self.atomics.visible() && !self.window_flags.contains(WindowFlags::MINIMIZED)
    }

    pub(crate) fn set_active(&mut self, is_active: bool) -> bool {
        let old = self.has_active_focus();
        self.is_active = is_active;
        let next = self.has_active_focus();
        self.atomics.focused.store(next, Ordering::Relaxed);
        old != next
    }

    pub(crate) fn set_focused(&mut self, is_focused: bool) -> bool {
        let old = self.has_active_focus();
        self.is_focused = is_focused;
        let next = self.has_active_focus();
        self.atomics.focused.store(next, Ordering::Relaxed);
        old != next
    }
}

impl WindowFlags {
    pub(crate) fn mask(mut self) -> Self {
        if self.contains(Self::MARKER_EXCLUSIVE_FULLSCREEN) {
            self |= Self::EXCLUSIVE_FULLSCREEN_OR_MASK;
        }
        self
    }

    /// Computes the exact Win32 `(WS_*, WS_EX_*)` pair for these flags.
    pub(crate) fn to_window_styles(self) -> (WINDOW_STYLE, WINDOW_EX_STYLE) {
        let mut style = WS_CAPTION | WS_BORDER | WS_CLIPSIBLINGS | WS_SYSMENU;
        let mut style_ex = WS_EX_WINDOWEDGE;

        if self.contains(Self::RESIZABLE) { style |= WS_SIZEBOX; }
        if self.contains(Self::MAXIMIZABLE) { style |= WS_MAXIMIZEBOX; }
        if self.contains(Self::MINIMIZABLE) { style |= WS_MINIMIZEBOX; }
        if self.contains(Self::VISIBLE) { style |= WS_VISIBLE; }
        if self.contains(Self::ON_TASKBAR) { style_ex |= WS_EX_APPWINDOW; }
        if self.contains(Self::ALWAYS_ON_TOP) { style_ex |= WS_EX_TOPMOST; }
        if self.contains(Self::NO_BACK_BUFFER) { style_ex |= WS_EX_NOREDIRECTIONBITMAP; }
        if self.contains(Self::CHILD) {
            style |= WS_CHILD;
            // Strip frame style bits only for undecorated child windows; top-level borderless
            // windows keep `WS_CAPTION | WS_BORDER | WS_EX_WINDOWEDGE` for taskbar
            // click-to-minimize, Aero Snap, DWM animations, and `adjust_rect` parity while
            // `WM_NCCALCSIZE` removes the visual chrome.
            if !self.contains(Self::MARKER_DECORATIONS) {
                style &= !(WS_CAPTION | WS_BORDER);
                style_ex &= !WS_EX_WINDOWEDGE;
            }
        }
        if self.contains(Self::POPUP) { style |= WS_POPUP; }
        if self.contains(Self::MAXIMIZED) { style |= WS_MAXIMIZE; }
        if self.contains(Self::MINIMIZED) { style |= WS_MINIMIZE; }
        if self.contains(Self::IGNORE_CURSOR_EVENT) { style_ex |= WS_EX_TRANSPARENT | WS_EX_LAYERED; }
        if self.contains(Self::CLIP_CHILDREN) { style |= WS_CLIPCHILDREN; }
        if self.contains(Self::NO_ACTIVATE) { style_ex |= WS_EX_NOACTIVATE; }
        if self.contains(Self::TOOL_WINDOW) {
            style_ex |= WS_EX_TOOLWINDOW;
            style_ex &= !WS_EX_APPWINDOW;
        }
        if self.intersects(Self::MARKER_EXCLUSIVE_FULLSCREEN | Self::MARKER_BORDERLESS_FULLSCREEN) {
            style &= !WS_OVERLAPPEDWINDOW;
            style_ex &=
                !(WS_EX_DLGMODALFRAME | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE);
        }
        (style, style_ex)
    }

    /// Applies the minimal Win32 style, z-order, and visibility delta from `self` to `new`.
    pub(crate) fn apply_diff(mut self, window: HWND, mut new: Self) {
        self = self.mask();
        new = new.mask();
        let mut diff = self ^ new;
        if diff == Self::empty() {
            return;
        }

        let activate = self.contains(Self::MARKER_ACTIVATE);
        let plan = plan_apply_diff_show(self, new, diff);
        if let Some(cmd) = plan.show_before_z_order {
            // SAFETY: `window` is a valid HWND owned by this UI thread.
            crate::win32::ignore(unsafe { ShowWindow(window, cmd) });
        }

        if diff.intersects(Self::ALWAYS_ON_TOP | Self::ALWAYS_ON_BOTTOM) {
            let insert_after = match (
                new.contains(Self::ALWAYS_ON_TOP),
                new.contains(Self::ALWAYS_ON_BOTTOM),
            ) {
                (true, false) => HWND_TOPMOST,
                (false, false) => HWND_NOTOPMOST,
                (false, true) => HWND_BOTTOM,
                (true, true) => unreachable!("window cannot be both top and bottom"),
            };
            // SAFETY: updates z-order without resizing, moving, or activating.
            unsafe {
                crate::win32::ignore(SetWindowPos(
                    window,
                    insert_after,
                    0,
                    0,
                    0,
                    0,
                    SWP_ASYNCWINDOWPOS | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                ));
                crate::win32::ignore(InvalidateRgn(window, ptr::null_mut(), 0));
            }
        }

        // SAFETY: executes planned maximize/restore transitions on the UI thread.
        unsafe { execute_maximize_action(window, plan.maximize) };

        if diff.contains(Self::MINIMIZED) {
            if new.contains(Self::VISIBLE) {
                // SAFETY: executes minimize/restore transitions on the UI thread.
                unsafe {
                    if new.contains(Self::MINIMIZED) {
                        let cmd = if self.contains(Self::VISIBLE) {
                            SW_MINIMIZE
                        } else if activate {
                            SW_SHOWMINIMIZED
                        } else {
                            SW_SHOWMINNOACTIVE
                        };
                        crate::win32::ignore(ShowWindow(window, cmd));
                    } else if activate {
                        crate::win32::ignore(ShowWindow(window, SW_RESTORE));
                    } else if new.contains(Self::MAXIMIZED) {
                        show_window_maximized_no_activate(window);
                    } else {
                        crate::win32::ignore(ShowWindow(window, SW_SHOWNOACTIVATE));
                    }
                }
            }
            diff.remove(Self::MINIMIZED);
        }

        // Skip copying the default system menu (~1.2 ms) when `CLOSABLE` starts true at creation.
        if diff.contains(Self::CLOSABLE) && !(self.is_empty() && new.contains(Self::CLOSABLE)) {
            let flags = MF_BYCOMMAND
                | if new.contains(Self::CLOSABLE) { MF_ENABLED } else { MF_DISABLED };
            // SAFETY: updates the Close menu item on `window`'s system menu.
            unsafe {
                let menu = GetSystemMenu(window, 0);
                if !menu.is_null() {
                    crate::win32::ignore(EnableMenuItem(menu, SC_CLOSE, flags));
                }
            }
        }

        if plan.hide {
            // SAFETY: hides `window`.
            crate::win32::ignore(unsafe { ShowWindow(window, SW_HIDE) });
        }

        // Show/hide alone already updated `WS_VISIBLE`; skip redundant style write + frame rebuild.
        if diff == Self::VISIBLE || diff == Self::empty() {
            return;
        }

        let (mut style, style_ex) = new.to_window_styles();
        // SAFETY: updates styles and triggers frame recalculation synchronously on `window`.
        unsafe {
            crate::win32::ignore(SendMessageW(
                window,
                SET_RETAIN_STATE_ON_SIZE_MSG_ID.get(),
                1,
                0,
            ));
            if !new.contains(Self::MINIMIZED) {
                let is_zoomed = IsZoomed(window) != 0;
                let hidden_restore = if !new.contains(Self::VISIBLE)
                    && new.contains(Self::MAXIMIZED)
                    && !is_zoomed
                {
                    style &= !WS_MAXIMIZE;
                    None
                } else if !new.contains(Self::VISIBLE)
                    && !new.contains(Self::MAXIMIZED)
                    && is_zoomed
                {
                    let mut placement = WINDOWPLACEMENT {
                        length: mem::size_of::<WINDOWPLACEMENT>() as u32,
                        ..Default::default()
                    };
                    if GetWindowPlacement(window, &mut placement) != 0
                        && placement.rcNormalPosition.right > placement.rcNormalPosition.left
                        && placement.rcNormalPosition.bottom > placement.rcNormalPosition.top
                    {
                        placement.flags &= !WPF_RESTORETOMAXIMIZED;
                        placement.showCmd = SW_HIDE as u32;
                        Some(placement)
                    } else {
                        None
                    }
                } else {
                    None
                };
                SetWindowLongW(window, GWL_STYLE, style as i32);
                SetWindowLongW(window, GWL_EXSTYLE, style_ex as i32);
                if let Some(placement) = hidden_restore {
                    crate::win32::ignore(SetWindowPlacement(window, &placement));
                }
            }
            let mut swp = SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED;
            if !new.contains(Self::VISIBLE)
                || !new.intersects(
                    Self::MARKER_EXCLUSIVE_FULLSCREEN | Self::MARKER_BORDERLESS_FULLSCREEN,
                )
            {
                swp |= SWP_NOACTIVATE;
            }
            crate::win32::ignore(SetWindowPos(window, ptr::null_mut(), 0, 0, 0, 0, swp));
            crate::win32::ignore(SendMessageW(
                window,
                SET_RETAIN_STATE_ON_SIZE_MSG_ID.get(),
                0,
                0,
            ));
        }
    }

    pub(crate) fn adjust_rect(self, hwnd: HWND, mut rect: RECT) -> io::Result<RECT> {
        // SAFETY: reads `hwnd` styles and adjusts `rect` for its non-client frame at current DPI.
        unsafe {
            let mut style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            let style_ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if !self.contains(Self::MARKER_DECORATIONS) {
                style &= !(WS_CAPTION | WS_SIZEBOX);
            }
            let has_menu = !GetMenu(hwnd).is_null();
            if let (Some(get_dpi), Some(adjust_for_dpi)) =
                (dll::get_dpi_for_window(), dll::adjust_window_rect_ex_for_dpi())
            {
                let dpi = get_dpi(hwnd);
                if adjust_for_dpi(&mut rect, style, i32::from(has_menu), style_ex, dpi) != 0 {
                    Ok(rect)
                } else {
                    Err(io::Error::last_os_error())
                }
            } else {
                if AdjustWindowRectEx(&mut rect, style, i32::from(has_menu), style_ex) != 0 {
                    Ok(rect)
                } else {
                    Err(io::Error::last_os_error())
                }
            }
        }
    }

    pub(crate) fn adjust_size(self, hwnd: HWND, size: PhysicalSize<u32>) -> PhysicalSize<u32> {
        let rect = RECT { left: 0, top: 0, right: size.width as i32, bottom: size.height as i32 };
        let rect = self.adjust_rect(hwnd, rect).unwrap_or(rect);
        PhysicalSize::new(
            (rect.right - rect.left).unsigned_abs(),
            (rect.bottom - rect.top).unsigned_abs(),
        )
    }

    pub(crate) fn set_size(self, hwnd: HWND, size: PhysicalSize<u32>) {
        let outer = self.adjust_size(hwnd, size);
        // SAFETY: resizes `hwnd` asynchronously without moving or activating it.
        unsafe {
            crate::win32::ignore(SetWindowPos(
                hwnd,
                ptr::null_mut(),
                0,
                0,
                outer.width as i32,
                outer.height as i32,
                SWP_ASYNCWINDOWPOS | SWP_NOZORDER | SWP_NOREPOSITION | SWP_NOMOVE | SWP_NOACTIVATE,
            ));
            crate::win32::ignore(InvalidateRgn(hwnd, ptr::null_mut(), 0));
        }
    }
}

#[inline]
fn rect_to_tuple(rect: RECT) -> RectTuple {
    (rect.left, rect.top, rect.right, rect.bottom)
}

#[inline]
fn tuple_to_rect((left, top, right, bottom): RectTuple) -> RECT {
    RECT { left, top, right, bottom }
}

/// Computes the next Win32 `ClipCursor` and `ShowCursor` transition without calling OS APIs.
pub(crate) fn plan_os_cursor_sync(
    flags: CursorFlags,
    can_own_clip: bool,
    can_hide_cursor: bool,
    prior_clip: Option<RectTuple>,
    prior_hidden: bool,
    client_rect: Option<RectTuple>,
    cursor_pos: Option<(i32, i32)>,
) -> OsCursorSyncPlan {
    let want_clip = can_own_clip && flags.contains(CursorFlags::GRABBED);
    let next_clip = want_clip.then_some(client_rect).flatten().and_then(|(l, t, r, b)| {
        if r <= l || b <= t {
            return None;
        }
        let center = (l.midpoint(r), t.midpoint(b));
        if flags.contains(CursorFlags::LOCKED) {
            let (raw_x, raw_y) = cursor_pos.unwrap_or(center);
            let px = raw_x.clamp(l, r - 1);
            let py = raw_y.clamp(t, b - 1);
            Some((px, py, px + 1, py + 1))
        } else if flags.contains(CursorFlags::HIDDEN) {
            Some((center.0, center.1, center.0 + 1, center.1 + 1))
        } else {
            Some((l, t, r, b))
        }
    });
    let release_prior_clip = if next_clip.is_none() { prior_clip } else { None };
    let want_hidden =
        can_hide_cursor && flags.contains(CursorFlags::IN_WINDOW | CursorFlags::HIDDEN);
    let set_hidden = (want_hidden != prior_hidden).then_some(want_hidden);
    OsCursorSyncPlan { next_clip, release_prior_clip, set_hidden }
}

fn apply_os_cursor_sync(
    state: &Mutex<WindowState>,
    window: HWND,
    flags: CursorFlags,
    can_own_clip: bool,
    can_hide: bool,
    prior_clip: Option<RectTuple>,
    prior_hidden: bool,
) -> io::Result<()> {
    let want_clip = can_own_clip && flags.contains(CursorFlags::GRABBED);
    let client_rect =
        if want_clip { Some(rect_to_tuple(WindowArea::Inner.get_rect(window)?)) } else { None };
    let cursor_pos = if want_clip && flags.contains(CursorFlags::LOCKED) {
        get_cursor_position().ok().map(|p| (p.x, p.y))
    } else {
        None
    };
    let plan = plan_os_cursor_sync(
        flags,
        can_own_clip,
        can_hide,
        prior_clip,
        prior_hidden,
        client_rect,
        cursor_pos,
    );
    if let Some(next) = plan.next_clip {
        if prior_clip != Some(next) || get_cursor_clip().ok().map(rect_to_tuple) != Some(next) {
            set_cursor_clip(Some(tuple_to_rect(next)))?;
        }
    } else if let Some(prev) = plan.release_prior_clip
        && get_cursor_clip().ok().map(rect_to_tuple) == Some(prev)
    {
        set_cursor_clip(None)?;
    }
    if let Some(hidden) = plan.set_hidden {
        set_cursor_hidden(hidden);
    }
    if plan.next_clip != prior_clip || plan.set_hidden.is_some() {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        guard.mouse.os_clip_rect = plan.next_clip;
        if let Some(hidden) = plan.set_hidden {
            guard.mouse.os_hidden_applied = hidden;
        }
    }
    Ok(())
}