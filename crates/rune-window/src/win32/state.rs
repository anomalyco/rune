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
    GetWindowLongW, GetWindowPlacement, HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOPMOST, IsWindowVisible,
    IsZoomed,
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

pub(crate) mod cursor_sync;
pub(crate) use self::cursor_sync::{OsCursorSyncPlan, RectTuple, plan_os_cursor_sync};

use super::dll;
use super::event_loop::SET_RETAIN_STATE_ON_SIZE_MSG_ID;
use super::fullscreen::{apply_fullscreen_diff, fullscreen_swp_activate_flag};
use super::icon::{SelectedCursor, WinIcon};
use super::show_plan::{
    execute_maximize_action, plan_apply_diff_show, show_window_maximized_no_activate,
    show_window_with_startup_recovery,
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

/// Deferred client-area `HTCAPTION` drag awaiting pointer travel past `(SM_CXDRAG, SM_CYDRAG)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingOsDrag {
    pub(crate) origin: (i32, i32),
    pub(crate) threshold: (u32, u32),
}

impl PendingOsDrag {
    /// Returns whether `pos` has reached or crossed `SM_CXDRAG` or `SM_CYDRAG` from `origin`.
    #[inline]
    pub(crate) const fn exceeded_by(self, pos: (i32, i32)) -> bool {
        pos.0.abs_diff(self.origin.0) >= self.threshold.0
            || pos.1.abs_diff(self.origin.1) >= self.threshold.1
    }
}

/// Per-window pointer cursor, grab, and capture-count state.
#[derive(Clone)]
pub(crate) struct MouseProperties {
    pub(crate) selected_cursor: SelectedCursor,
    pub(crate) capture_count: u32,
    pub(crate) pressed_buttons: u8,
    cursor_flags: CursorFlags,
    pub(crate) os_clip_owner_id: u64,
    pub(crate) os_clip_rect: Option<RectTuple>,
    pub(crate) os_hidden_applied: bool,
    pub(crate) os_cursor_gen: u64,
    pub(crate) os_cursor_destroyed: bool,
    pub(crate) last_position: Option<PhysicalPosition<f64>>,
    pub(crate) left_down_position: Option<(i32, i32)>,
    pub(crate) left_move_position: Option<(i32, i32)>,
}

impl MouseProperties {
    pub(crate) fn cursor_flags(&self) -> CursorFlags {
        self.cursor_flags
    }

    #[inline]
    pub(crate) fn bump_os_cursor_gen(&mut self) -> u64 {
        self.os_cursor_gen = self.os_cursor_gen.wrapping_add(1);
        self.os_cursor_gen
    }

    /// Clears tracked mouse-capture refcount and held-button bits.
    #[inline]
    pub(crate) fn clear_capture_tracking(&mut self) {
        self.capture_count = 0;
        self.pressed_buttons = 0;
        self.left_down_position = None;
        self.left_move_position = None;
    }

    pub(crate) fn set_cursor_flags_unlocked<F>(
        state: &Mutex<WindowState>,
        window: HWND,
        f: F,
    ) -> io::Result<()>
    where
        F: FnOnce(&mut CursorFlags),
    {
        let ops = cursor_sync::Win32CursorOps::new(Some(window));
        cursor_sync::set_cursor_flags_with_ops(state, cursor_sync::active_clip_registry(), &ops, f)
    }

    /// Re-synchronizes Win32 cursor clip and visibility after a window lifecycle transition
    /// without holding the `WindowState` mutex across Win32 calls.
    pub(crate) fn sync_os_cursor_for_window(
        state: &Mutex<WindowState>,
        window: HWND,
        clear_in_window: bool,
    ) {
        let needs_sync = {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            guard.mouse.bump_os_cursor_gen();
            if guard.mouse.os_cursor_destroyed {
                guard.mouse.os_clip_rect.is_some() || guard.mouse.os_hidden_applied
            } else {
                if clear_in_window {
                    guard.mouse.cursor_flags.remove(CursorFlags::IN_WINDOW);
                }
                guard.mouse.cursor_flags.intersects(CursorFlags::GRABBED | CursorFlags::HIDDEN)
                    || guard.mouse.os_clip_rect.is_some()
                    || guard.mouse.os_hidden_applied
            }
        };
        if !needs_sync {
            return;
        }
        let ops = cursor_sync::Win32CursorOps::new(Some(window));
        crate::win32::ignore(cursor_sync::reconcile_os_cursor(
            state,
            cursor_sync::active_clip_registry(),
            &ops,
        ));
    }

    /// Releases any OS cursor clip or `ShowCursor` hide applied by this window during teardown
    /// without querying its `HWND`.
    pub(crate) fn release_os_cursor_for_destroy(state: &Mutex<WindowState>) {
        cursor_sync::release_for_destroy_with_ops(
            state,
            cursor_sync::active_clip_registry(),
            &cursor_sync::Win32CursorOps::new(None),
        );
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
    pub(crate) pending_drag: Option<PendingOsDrag>,
    pub(crate) active_pointer_down: Option<(u32, (i32, i32))>,
    pub(crate) promoted_drag_pointer: Option<u32>,
    pub(crate) active_rune_pointers: Vec<u32>,
    pub(crate) forwarded_drag_pointers: Vec<u32>,
    pub(crate) skip_taskbar: bool,
}

impl WindowState {
    /// Marks an OS move/size drag as active and clears mouse capture/button tracking before
    /// `ReleaseCapture()` so the synchronous `WM_CAPTURECHANGED` does not emit `CaptureLost`
    /// ahead of the balancing `WM_LBUTTONUP` posted by `WM_EXITSIZEMOVE`.
    #[inline]
    pub(crate) fn begin_os_drag_tracking(&mut self) -> bool {
        self.pending_drag = None;
        if self.dragging {
            return false;
        }
        self.dragging = true;
        self.mouse.clear_capture_tracking();
        true
    }

    /// Starts an OS caption drag immediately (`true`) unless the primary mouse button is held
    /// within `threshold` (`(SM_CXDRAG, SM_CYDRAG)`) of its press origin, in which case the drag
    /// stays parked in `pending_drag` and returns `false` until `WM_MOUSEMOVE` crosses it.
    pub(crate) fn begin_or_defer_caption_drag(
        &mut self,
        left_held: bool,
        threshold: (u32, u32),
    ) -> bool {
        if self.dragging {
            self.pending_drag = None;
            return false;
        }
        if left_held && let Some(origin) = self.mouse.left_down_position {
            let current = self.mouse.left_move_position.unwrap_or(origin);
            let pending = self
                .pending_drag
                .unwrap_or(PendingOsDrag { origin, threshold });
            if !pending.exceeded_by(current) {
                self.pending_drag = Some(pending);
                return false;
            }
        }
        self.begin_os_drag_tracking()
    }

    /// Advances a deferred client-area caption drag on `WM_MOUSEMOVE`, returning `true` when
    /// `pos` crosses `SM_CXDRAG` or `SM_CYDRAG` and active drag tracking has been claimed.
    pub(crate) fn advance_pending_drag(&mut self, pos: (i32, i32), left_down: bool) -> bool {
        let Some(pending) = self.pending_drag else {
            return false;
        };
        if !left_down || self.dragging || self.is_fullscreen() {
            self.pending_drag = None;
            return false;
        }
        if !pending.exceeded_by(pos) {
            return false;
        }
        self.begin_os_drag_tracking()
    }

    /// Whether the window is in (or transitioning into) borderless or exclusive fullscreen.
    #[inline]
    pub(crate) fn is_fullscreen(&self) -> bool {
        self.fullscreen.is_some()
            || self.window_flags.intersects(
                WindowFlags::MARKER_BORDERLESS_FULLSCREEN | WindowFlags::MARKER_EXCLUSIVE_FULLSCREEN,
            )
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
                os_clip_owner_id: cursor_sync::next_clip_owner_id(),
                os_clip_rect: None,
                os_hidden_applied: false,
                os_cursor_gen: 0,
                os_cursor_destroyed: false,
                last_position: None,
                left_down_position: None,
                left_move_position: None,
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
            pending_drag: None,
            active_pointer_down: None,
            promoted_drag_pointer: None,
            active_rune_pointers: Vec::new(),
            forwarded_drag_pointers: Vec::new(),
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
    fn finish_window_flags_update(&mut self, old_flags: WindowFlags) {
        let new_flags = self.window_flags;
        self.atomics.visible.store(new_flags.contains(WindowFlags::VISIBLE), Ordering::Relaxed);
        if (old_flags ^ new_flags).intersects(WindowFlags::VISIBLE | WindowFlags::MINIMIZED) {
            self.mouse.bump_os_cursor_gen();
        }
    }

    pub(crate) fn set_window_flags<F>(mut this: MutexGuard<'_, Self>, window: HWND, f: F)
    where
        F: FnOnce(&mut WindowFlags),
    {
        let old_flags = this.window_flags;
        f(&mut this.window_flags);
        let new_flags = this.window_flags;
        this.finish_window_flags_update(old_flags);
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
        this.finish_window_flags_update(old_flags);
        drop(this);
        apply_fullscreen_diff(old_flags, window, new_flags, bounds);
    }

    #[inline]
    pub(crate) fn set_window_flags_in_place<F>(&mut self, f: F)
    where
        F: FnOnce(&mut WindowFlags),
    {
        let old_flags = self.window_flags;
        f(&mut self.window_flags);
        self.finish_window_flags_update(old_flags);
    }

    /// Updates cached `WindowFlags::VISIBLE` and `atomics.visible` from a Win32 visibility message,
    /// then reconciles the OS cursor without holding `state`.
    pub(crate) fn sync_external_visibility(state: &Mutex<Self>, window: HWND, visible: bool) {
        {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            guard.set_window_flags_in_place(|f| f.set(WindowFlags::VISIBLE, visible));
        }
        MouseProperties::sync_os_cursor_for_window(state, window, !visible);
    }

    /// Reconciles cached visibility with live `WS_VISIBLE` before applying `ShowWindow` on delta,
    /// dropping `state` inside `set_window_flags` before Win32 dispatches synchronous messages.
    pub(crate) fn apply_set_visible(state: &Mutex<Self>, window: HWND, visible: bool) {
        // SAFETY: queries live `WS_VISIBLE` on `window` without holding `state`.
        let live_visible = unsafe { IsWindowVisible(window) } != 0;
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        guard.set_window_flags_in_place(|f| f.set(WindowFlags::VISIBLE, live_visible));
        Self::set_window_flags(guard, window, |f| f.set(WindowFlags::VISIBLE, visible));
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
        if old != next {
            self.mouse.bump_os_cursor_gen();
        }
        old != next
    }

    pub(crate) fn set_focused(&mut self, is_focused: bool) -> bool {
        let old = self.has_active_focus();
        self.is_focused = is_focused;
        let next = self.has_active_focus();
        self.atomics.focused.store(next, Ordering::Relaxed);
        if old != next {
            self.mouse.bump_os_cursor_gen();
        }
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
            // `WS_OVERLAPPEDWINDOW` excludes `WS_MAXIMIZE`; strip it too so entering fullscreen
            // from a maximized window clears `IsZoomed(hwnd)` while fullscreen.
            style &= !(WS_OVERLAPPEDWINDOW | WS_MAXIMIZE);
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

        let activate = self.contains(Self::MARKER_ACTIVATE) && !new.contains(Self::NO_ACTIVATE);
        let plan = plan_apply_diff_show(self, new, diff);
        if let Some(cmd) = plan.show_before_z_order {
            // SAFETY: `window` is a valid HWND owned by this UI thread.
            unsafe { show_window_with_startup_recovery(window, new, cmd, activate) };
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
        unsafe { execute_maximize_action(window, new, plan.maximize, !self.contains(Self::VISIBLE)) };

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
            let swp = SWP_NOZORDER
                | SWP_NOMOVE
                | SWP_NOSIZE
                | SWP_FRAMECHANGED
                | fullscreen_swp_activate_flag(new);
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
        let zero_frame = self.adjust_rect(hwnd, RECT::default()).unwrap_or_default();
        outer_size_from_chrome_rect(size, zero_frame)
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
                clamp_u32_to_i32(outer.width),
                clamp_u32_to_i32(outer.height),
                SWP_ASYNCWINDOWPOS | SWP_NOZORDER | SWP_NOREPOSITION | SWP_NOMOVE | SWP_NOACTIVATE,
            ));
            crate::win32::ignore(InvalidateRgn(hwnd, ptr::null_mut(), 0));
        }
    }
}

/// Clamps a `u32` pixel extent into the signed Win32 `i32` range.
#[inline]
pub(crate) fn clamp_u32_to_i32(v: u32) -> i32 {
    i32::try_from(v).unwrap_or(i32::MAX)
}

/// Adds non-client chrome measured from an adjusted zero-sized `RECT` to `size` with saturation.
#[inline]
pub(crate) fn outer_size_from_chrome_rect(
    size: PhysicalSize<u32>,
    zero_frame: RECT,
) -> PhysicalSize<u32> {
    let chrome_w = (i64::from(zero_frame.right) - i64::from(zero_frame.left)).max(0) as u32;
    let chrome_h = (i64::from(zero_frame.bottom) - i64::from(zero_frame.top)).max(0) as u32;
    PhysicalSize::new(size.width.saturating_add(chrome_w), size.height.saturating_add(chrome_h))
}
