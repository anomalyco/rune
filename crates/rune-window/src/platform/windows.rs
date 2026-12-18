//! Windows (Win32 / DWM) window and event-loop configuration, extension traits, and hooks.

use std::rc::Rc;
use std::sync::Mutex;

use crate::dpi::PhysicalSize;
use crate::event_loop::EventLoopBuilder;
use crate::icon::{BadIcon, Icon, IconData};
use crate::monitor::{MonitorHandle, MonitorNativeId};
use crate::window::{Window, WindowAttributes};

/// Win32 `HWND` handle representation.
pub type HWND = isize;

/// Win32 `HMENU` handle representation.
pub type HMENU = isize;

/// Win32 `HMONITOR` handle representation.
pub type HMONITOR = isize;

#[path = "windows_hooks.rs"]
mod hooks_api;
pub use hooks_api::*;

static KEYBOARD_LAYOUT_WARMER: Mutex<Option<fn(u32)>> = Mutex::new(None);

/// Registers the Win32 backend's `ToUnicodeEx` keyboard layout warmer for [`warm_keyboard_layout`].
pub fn register_keyboard_layout_warmer(hook: fn(u32)) {
    *KEYBOARD_LAYOUT_WARMER.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

/// Pre-warms the keyboard layout translation table for Win32 UI thread `thread_id` off the UI
/// thread during launch (no-op when no Win32 backend is registered).
pub fn warm_keyboard_layout(thread_id: u32) {
    let hook = *KEYBOARD_LAYOUT_WARMER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = hook {
        f(thread_id);
    } else {
        #[cfg(all(target_os = "windows", feature = "windows"))]
        crate::win32::keyboard::warm_keyboard_layout(thread_id);
        #[cfg(not(all(target_os = "windows", feature = "windows")))]
        let _ = thread_id;
    }
}

/// Windows 11 DWM system backdrop material (`DWM_SYSTEMBACKDROP_TYPE`).
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub enum BackdropType {
    #[default]
    Auto = 0,
    None = 1,
    MainWindow = 2,
    TransientWindow = 3,
    TabbedWindow = 4,
}

/// Win32 `COLORREF` (`0x00BBGGRR`) plus DWM sentinel values (`NONE`, `SYSTEM_DEFAULT`).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct Color(pub u32);

impl Color {
    /// DWM sentinel disabling the border or caption tint (`DWMWA_COLOR_NONE`).
    pub const NONE: Self = Self(0xffff_fffe);
    /// DWM sentinel restoring the system default color (`DWMWA_COLOR_DEFAULT`).
    pub const SYSTEM_DEFAULT: Self = Self(0xffff_ffff);

    /// Constructs a Win32 `COLORREF` (`0x00BBGGRR`) from 8-bit RGB channels.
    #[inline]
    pub const fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
    }
}

impl Default for Color {
    fn default() -> Self {
        Self::SYSTEM_DEFAULT
    }
}

/// Windows 11 DWM window corner rounding preference (`DWM_WINDOW_CORNER_PREFERENCE`).
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub enum CornerPreference {
    #[default]
    Default = 0,
    DoNotRound = 1,
    Round = 2,
    RoundSmall = 3,
}

/// Windows-specific window creation options stored in [`WindowAttributes::windows`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsWindowAttributes {
    pub owner: Option<HWND>,
    pub menu: Option<HMENU>,
    pub taskbar_icon: Option<Icon>,
    pub no_redirection_bitmap: bool,
    pub drag_and_drop: bool,
    pub skip_taskbar: bool,
    pub class_name: String,
    pub undecorated_shadow: bool,
    pub system_backdrop: BackdropType,
    pub clip_children: bool,
    pub border_color: Option<Color>,
    pub title_background_color: Option<Color>,
    pub title_text_color: Color,
    pub corner_preference: CornerPreference,
}

impl Default for WindowsWindowAttributes {
    fn default() -> Self {
        Self {
            owner: None,
            menu: None,
            taskbar_icon: None,
            no_redirection_bitmap: false,
            drag_and_drop: true,
            skip_taskbar: false,
            class_name: String::from("RuneWindow"),
            undecorated_shadow: false,
            system_backdrop: BackdropType::Auto,
            clip_children: true,
            border_color: None,
            title_background_color: None,
            title_text_color: Color::SYSTEM_DEFAULT,
            corner_preference: CornerPreference::Default,
        }
    }
}

/// Windows-specific event-loop configuration stored in [`EventLoopBuilder::windows`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsEventLoopConfig {
    pub any_thread: bool,
    pub dpi_aware: bool,
}

impl Default for WindowsEventLoopConfig {
    fn default() -> Self {
        Self { any_thread: false, dpi_aware: true }
    }
}

/// Windows-specific icon constructors on [`Icon`].
pub trait IconExtWindows: Sized {
    /// Creates an [`Icon`] referencing an executable resource ordinal (`MAKEINTRESOURCEW`).
    fn from_resource(ordinal: u16, size: Option<PhysicalSize<u32>>) -> Result<Self, BadIcon>;

    /// Creates an [`Icon`] referencing a named executable resource.
    fn from_resource_name(name: &str, size: Option<PhysicalSize<u32>>) -> Result<Self, BadIcon>;
}

impl IconExtWindows for Icon {
    fn from_resource(ordinal: u16, size: Option<PhysicalSize<u32>>) -> Result<Self, BadIcon> {
        if let Some(s) = size {
            if s.width == 0 || s.height == 0 {
                return Err(BadIcon::ZeroDimensions { width: s.width, height: s.height });
            }
        }
        Ok(Icon::from_data(IconData::WindowsResource { resource_id: ordinal, size }))
    }

    fn from_resource_name(name: &str, size: Option<PhysicalSize<u32>>) -> Result<Self, BadIcon> {
        if let Some(s) = size {
            if s.width == 0 || s.height == 0 {
                return Err(BadIcon::ZeroDimensions { width: s.width, height: s.height });
            }
        }
        Ok(Icon::from_data(IconData::WindowsResourceName { name: name.to_owned(), size }))
    }
}

/// Windows-specific builders on [`WindowAttributes`].
pub trait WindowAttributesExtWindows {
    fn with_owner_window(self, parent: HWND) -> Self;
    fn with_menu(self, menu: HMENU) -> Self;
    fn with_taskbar_icon(self, taskbar_icon: Option<Icon>) -> Self;
    fn with_no_redirection_bitmap(self, flag: bool) -> Self;
    fn with_drag_and_drop(self, flag: bool) -> Self;
    fn with_skip_taskbar(self, skip: bool) -> Self;
    fn with_class_name<S: Into<String>>(self, class_name: S) -> Self;
    fn with_undecorated_shadow(self, shadow: bool) -> Self;
    fn with_system_backdrop(self, backdrop_type: BackdropType) -> Self;
    fn with_clip_children(self, flag: bool) -> Self;
    fn with_border_color(self, color: Option<Color>) -> Self;
    fn with_title_background_color(self, color: Option<Color>) -> Self;
    fn with_title_text_color(self, color: Color) -> Self;
    fn with_corner_preference(self, corners: CornerPreference) -> Self;
}

impl WindowAttributesExtWindows for WindowAttributes {
    fn with_owner_window(mut self, parent: HWND) -> Self { self.windows.owner = Some(parent); self }
    fn with_menu(mut self, menu: HMENU) -> Self { self.windows.menu = Some(menu); self }
    fn with_taskbar_icon(mut self, taskbar_icon: Option<Icon>) -> Self { self.windows.taskbar_icon = taskbar_icon; self }
    fn with_no_redirection_bitmap(mut self, flag: bool) -> Self { self.windows.no_redirection_bitmap = flag; self }
    fn with_drag_and_drop(mut self, flag: bool) -> Self { self.windows.drag_and_drop = flag; self }
    fn with_skip_taskbar(mut self, skip: bool) -> Self { self.windows.skip_taskbar = skip; self }
    fn with_class_name<S: Into<String>>(mut self, class_name: S) -> Self { self.windows.class_name = class_name.into(); self }
    fn with_undecorated_shadow(mut self, shadow: bool) -> Self { self.windows.undecorated_shadow = shadow; self }
    fn with_system_backdrop(mut self, backdrop_type: BackdropType) -> Self { self.windows.system_backdrop = backdrop_type; self }
    fn with_clip_children(mut self, flag: bool) -> Self { self.windows.clip_children = flag; self }
    fn with_border_color(mut self, color: Option<Color>) -> Self { self.windows.border_color = color; self }
    fn with_title_background_color(mut self, color: Option<Color>) -> Self { self.windows.title_background_color = color; self }
    fn with_title_text_color(mut self, color: Color) -> Self { self.windows.title_text_color = color; self }
    fn with_corner_preference(mut self, corners: CornerPreference) -> Self { self.windows.corner_preference = corners; self }
}

/// Windows-specific methods on [`Window`].
pub trait WindowExtWindows {
    fn set_enable(&self, enabled: bool);
    fn set_taskbar_icon(&self, taskbar_icon: Option<Icon>);
    fn set_skip_taskbar(&self, skip: bool);
    fn set_undecorated_shadow(&self, shadow: bool);
    fn set_system_backdrop(&self, backdrop_type: BackdropType);
    fn set_border_color(&self, color: Option<Color>);
    fn set_title_background_color(&self, color: Option<Color>);
    fn set_title_text_color(&self, color: Color);
    fn set_corner_preference(&self, preference: CornerPreference);

    fn win32_hwnd(&self) -> Option<HWND> { None }
    fn set_no_activate(&self, _no_activate: bool) {}
    fn set_tool_window(&self, _tool_window: bool) {}
    fn set_content_aspect_ratio(&self, _ratio: Option<(f32, f32)>) {}
    fn current_button_press_point(&self) -> Option<(i32, i32)> { None }
    fn current_button_activated_window(&self) -> Option<bool> { None }
    fn set_win32_paste_waker(&self, _max_pending: u32, _wake: Option<Box<dyn Fn()>>) {}
    fn take_win32_pending_pastes(&self) -> u32 { 0 }
    fn post_win32_deferred_action(&self, _action: Box<dyn FnOnce(bool)>) -> bool { false }
    fn set_win32_wts_session_hook(&self, _hook: Option<Win32WtsSessionHook>) -> bool { false }
    fn set_win32_taskbar_button_created_hook(&self, _hook: Option<Box<dyn Fn(HWND)>>) {}
    fn set_win32_menu_hook(&self, _hook: Option<Rc<dyn Win32MenuHook>>) -> bool { false }
    fn add_win32_popup_parent_hook(&self, _hook: Rc<dyn Win32PopupParentHook>) -> Option<u64> { None }
    fn remove_win32_popup_parent_hook(&self, _token: u64) -> bool { false }
    fn set_win32_native_view_hook(&self, _hook: Option<Rc<dyn Win32NativeViewHook>>) -> bool { false }
    fn set_win32_a11y_hook(&self, _hook: Option<Rc<dyn Win32A11yHook>>) -> bool { false }
    fn set_win32_direct_manipulation_hook(&self, _hook: Option<Rc<dyn Win32DirectManipulationHook>>) -> bool { false }
    fn set_win32_ime_hook(&self, _hook: Option<Rc<dyn Win32ImeHook>>) -> bool { false }
    fn set_win32_overlay_hook(&self, _hook: Option<Rc<dyn Win32OverlayHook>>) -> bool { false }
    fn set_win32_chrome_hook(&self, _hook: Option<Rc<dyn Win32ChromeHook>>) -> bool { false }
    fn set_win32_resize_modal_hook(&self, _hook: Option<Rc<dyn Win32ResizeModalHook>>) -> bool { false }
}

macro_rules! on_win32 {
    ($then:expr, else $fallback:expr) => {{
        #[cfg(all(target_os = "windows", feature = "windows"))]
        { $then }
        #[cfg(not(all(target_os = "windows", feature = "windows")))]
        { $fallback }
    }};
}

impl WindowExtWindows for Window {
    fn set_enable(&self, enabled: bool) { on_win32!(self.inner.windows_set_enable(enabled), else { let _ = enabled; }) }
    fn set_taskbar_icon(&self, taskbar_icon: Option<Icon>) { on_win32!(self.inner.windows_set_taskbar_icon(taskbar_icon), else { let _ = taskbar_icon; }) }
    fn set_skip_taskbar(&self, skip: bool) { on_win32!(self.inner.windows_set_skip_taskbar(skip), else { let _ = skip; }) }
    fn set_undecorated_shadow(&self, shadow: bool) { on_win32!(self.inner.windows_set_undecorated_shadow(shadow), else { let _ = shadow; }) }
    fn set_system_backdrop(&self, backdrop_type: BackdropType) { on_win32!(self.inner.windows_set_system_backdrop(backdrop_type), else { let _ = backdrop_type; }) }
    fn set_border_color(&self, color: Option<Color>) { on_win32!(self.inner.windows_set_border_color(color), else { let _ = color; }) }
    fn set_title_background_color(&self, color: Option<Color>) { on_win32!(self.inner.windows_set_title_background_color(color), else { let _ = color; }) }
    fn set_title_text_color(&self, color: Color) { on_win32!(self.inner.windows_set_title_text_color(color), else { let _ = color; }) }
    fn set_corner_preference(&self, preference: CornerPreference) { on_win32!(self.inner.windows_set_corner_preference(preference), else { let _ = preference; }) }

    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn win32_hwnd(&self) -> Option<HWND> { self.inner.win32_hwnd() }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_no_activate(&self, no_activate: bool) { self.inner.set_no_activate(no_activate); }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_tool_window(&self, tool_window: bool) { self.inner.set_tool_window(tool_window); }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_content_aspect_ratio(&self, ratio: Option<(f32, f32)>) { self.inner.set_content_aspect_ratio(ratio); }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn current_button_press_point(&self) -> Option<(i32, i32)> { current_hwnd_button_press_point(self.win32_hwnd()?) }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn current_button_activated_window(&self) -> Option<bool> { current_hwnd_button_activated(self.win32_hwnd()?) }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_win32_paste_waker(&self, max_pending: u32, wake: Option<Box<dyn Fn()>>) {
        if let Some(h) = self.win32_hwnd() { let _ = set_hwnd_paste_waker(h, max_pending, wake); }
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn take_win32_pending_pastes(&self) -> u32 { self.win32_hwnd().map_or(0, take_hwnd_pending_pastes) }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn post_win32_deferred_action(&self, action: Box<dyn FnOnce(bool)>) -> bool {
        self.win32_hwnd().is_some_and(|h| post_hwnd_deferred_action(h, action))
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_win32_wts_session_hook(&self, hook: Option<Win32WtsSessionHook>) -> bool {
        self.win32_hwnd().is_some_and(|h| crate::win32::hooks::set_hwnd_wts_session_hook(h, hook))
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_win32_taskbar_button_created_hook(&self, hook: Option<Box<dyn Fn(HWND)>>) {
        if let Some(h) = self.win32_hwnd() { crate::win32::hooks::set_hwnd_taskbar_button_created_hook(h, hook); }
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_win32_menu_hook(&self, hook: Option<Rc<dyn Win32MenuHook>>) -> bool {
        self.win32_hwnd().is_some_and(|h| set_hwnd_menu_hook(h, hook))
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn add_win32_popup_parent_hook(&self, hook: Rc<dyn Win32PopupParentHook>) -> Option<u64> {
        add_hwnd_popup_parent_hook(self.win32_hwnd()?, hook)
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn remove_win32_popup_parent_hook(&self, token: u64) -> bool {
        self.win32_hwnd().is_some_and(|h| remove_hwnd_popup_parent_hook(h, token))
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_win32_native_view_hook(&self, hook: Option<Rc<dyn Win32NativeViewHook>>) -> bool {
        self.win32_hwnd().is_some_and(|h| set_hwnd_native_view_hook(h, hook))
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_win32_a11y_hook(&self, hook: Option<Rc<dyn Win32A11yHook>>) -> bool {
        self.win32_hwnd().is_some_and(|h| set_hwnd_a11y_hook(h, hook))
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_win32_direct_manipulation_hook(&self, hook: Option<Rc<dyn Win32DirectManipulationHook>>) -> bool {
        self.win32_hwnd().is_some_and(|h| crate::win32::hooks::set_hwnd_direct_manipulation_hook(h, hook))
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_win32_ime_hook(&self, hook: Option<Rc<dyn Win32ImeHook>>) -> bool {
        self.win32_hwnd().is_some_and(|h| crate::win32::hooks::set_hwnd_ime_hook(h, hook))
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_win32_overlay_hook(&self, hook: Option<Rc<dyn Win32OverlayHook>>) -> bool {
        self.win32_hwnd().is_some_and(|h| set_hwnd_overlay_hook(h, hook))
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_win32_chrome_hook(&self, hook: Option<Rc<dyn Win32ChromeHook>>) -> bool {
        self.win32_hwnd().is_some_and(|h| set_hwnd_chrome_hook(h, hook))
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    fn set_win32_resize_modal_hook(&self, hook: Option<Rc<dyn Win32ResizeModalHook>>) -> bool {
        self.win32_hwnd().is_some_and(|h| set_hwnd_resize_modal_hook(h, hook))
    }
}

/// Returns the pointer sample for the `WM_TOUCH` / `WM_POINTER*` message currently dispatching.
pub fn current_pointer_sample() -> Option<Win32PointerSample> {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::current_pointer_sample() }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { None }
}

/// Returns the pointer sample for `pointer_id` when the currently dispatching `WM_TOUCH` /
/// `WM_POINTER*` (or buffered touch) event belongs to `pointer_id`.
pub fn current_pointer_sample_for(pointer_id: u32) -> Option<Win32PointerSample> {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::current_pointer_sample_for(pointer_id) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = pointer_id; None }
}

/// Scopes a synthetic [`Win32PointerSample`] around `f` using the production pointer-sample slot.
#[doc(hidden)]
pub fn with_win32_pointer_sample_for_test<R>(
    pointer_id: Option<u32>,
    sample: Option<Win32PointerSample>,
    f: impl FnOnce() -> R,
) -> R {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::with_pointer_sample_for_test(pointer_id, sample, f) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = (pointer_id, sample); f() }
}

/// Registers the process-wide Win32 system settings callback (`WM_SETTINGCHANGE` / `WM_SYSCOLORCHANGE` / `WM_THEMECHANGED`).
pub fn set_system_settings_hook(hook: Option<SystemSettingsHook>) {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    crate::win32::hooks::set_system_settings_hook(hook);
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    let _ = hook;
}

/// Returns whether `hwnd` is a live `RuneWndProc` window on the current UI thread.
pub fn is_rune_hwnd(hwnd: HWND) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::is_rune_hwnd(hwnd) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = hwnd; false }
}

/// Returns the physical client point of the button message `hwnd` is currently handling.
pub fn current_hwnd_button_press_point(hwnd: HWND) -> Option<(i32, i32)> {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::current_hwnd_button_press_point(hwnd) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = hwnd; None }
}

/// Returns whether the button-down message `hwnd` is currently handling activated the window.
pub fn current_hwnd_button_activated(hwnd: HWND) -> Option<bool> {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::current_hwnd_button_activated(hwnd) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = hwnd; None }
}

/// Returns whether a `WM_PASTE` waker is installed on `hwnd`.
pub fn has_hwnd_paste_waker(hwnd: HWND) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::has_hwnd_paste_waker(hwnd) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = hwnd; false }
}

/// Installs or clears the `WM_PASTE` waker on `hwnd`.
pub fn set_hwnd_paste_waker(hwnd: HWND, max_pending: u32, wake: Option<Box<dyn Fn()>>) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::set_hwnd_paste_waker(hwnd, max_pending, wake) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { drop((hwnd, max_pending, wake)); false }
}

/// Drains and returns the number of pending `WM_PASTE` messages recorded for `hwnd`.
pub fn take_hwnd_pending_pastes(hwnd: HWND) -> u32 {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::take_hwnd_pending_pastes(hwnd) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = hwnd; 0 }
}

/// Posts a deferred UI-thread action onto `hwnd`'s `RuneWndProc` message queue.
pub fn post_hwnd_deferred_action(hwnd: HWND, action: Box<dyn FnOnce(bool)>) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::post_hwnd_deferred_action(hwnd, action) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { drop((hwnd, action)); false }
}

/// Installs or clears the per-window native menu hook on `hwnd`.
pub fn set_hwnd_menu_hook(hwnd: HWND, hook: Option<Rc<dyn Win32MenuHook>>) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::set_hwnd_menu_hook(hwnd, hook) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { drop((hwnd, hook)); false }
}

/// Adds a popup parent observer on `hwnd`, returning a unique removal token.
pub fn add_hwnd_popup_parent_hook(hwnd: HWND, hook: Rc<dyn Win32PopupParentHook>) -> Option<u64> {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::add_hwnd_popup_parent_hook(hwnd, hook) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { drop((hwnd, hook)); None }
}

/// Removes a popup parent observer previously registered on `hwnd`.
pub fn remove_hwnd_popup_parent_hook(hwnd: HWND, token: u64) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::remove_hwnd_popup_parent_hook(hwnd, token) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = (hwnd, token); false }
}

/// Installs or clears the per-window `NativeView` parent hook on `hwnd`.
pub fn set_hwnd_native_view_hook(hwnd: HWND, hook: Option<Rc<dyn Win32NativeViewHook>>) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::set_hwnd_native_view_hook(hwnd, hook) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { drop((hwnd, hook)); false }
}

/// Installs or clears the per-window accessibility hook on `hwnd`.
pub fn set_hwnd_a11y_hook(hwnd: HWND, hook: Option<Rc<dyn Win32A11yHook>>) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::set_hwnd_a11y_hook(hwnd, hook) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { drop((hwnd, hook)); false }
}

/// Installs or clears the per-window custom chrome / drag-regions hook on `hwnd`.
pub fn set_hwnd_chrome_hook(hwnd: HWND, hook: Option<Rc<dyn Win32ChromeHook>>) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::set_hwnd_chrome_hook(hwnd, hook) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { drop((hwnd, hook)); false }
}

/// Installs or clears the per-window overlay hook on `hwnd`.
pub fn set_hwnd_overlay_hook(hwnd: HWND, hook: Option<Rc<dyn Win32OverlayHook>>) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::set_hwnd_overlay_hook(hwnd, hook) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { drop((hwnd, hook)); false }
}

/// Installs or clears the per-window resize/modal hook on `hwnd`.
pub fn set_hwnd_resize_modal_hook(hwnd: HWND, hook: Option<Rc<dyn Win32ResizeModalHook>>) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::set_hwnd_resize_modal_hook(hwnd, hook) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { drop((hwnd, hook)); false }
}

/// Installs or clears the per-window `IDirectManipulation` hook on `hwnd`.
pub fn set_hwnd_direct_manipulation_hook(hwnd: HWND, hook: Option<Rc<dyn Win32DirectManipulationHook>>) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::set_hwnd_direct_manipulation_hook(hwnd, hook) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { drop((hwnd, hook)); false }
}

/// Updates the `skip_taskbar` re-apply flag stored in `hwnd`'s `WindowState`.
pub fn set_hwnd_skip_taskbar_reapply(hwnd: HWND, skip: bool) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::set_hwnd_skip_taskbar_reapply(hwnd, skip) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = (hwnd, skip); false }
}

/// Re-syncs `ITaskbarList2::MarkFullscreenWindow` (and raises to `HWND_TOP` when visible,
/// foreground, and not always-on-bottom) for `hwnd` after it becomes visible to DWM again.
#[doc(hidden)]
pub fn sync_hwnd_fullscreen_taskbar(hwnd: HWND) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::sync_hwnd_fullscreen_taskbar(hwnd) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = hwnd; false }
}

/// Updates the content aspect ratio stored in `hwnd`'s `WindowState`.
pub fn set_hwnd_content_aspect_ratio(hwnd: HWND, ratio: Option<(f32, f32)>) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::set_hwnd_content_aspect_ratio(hwnd, ratio) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = (hwnd, ratio); false }
}

/// Creates a hidden standalone `RuneWindow` `HWND` driven by the real `RuneWndProc` + `WindowData`
/// without touching `EVENT_LOOP_CREATED`, enabling parallel live-HWND unit tests.
#[doc(hidden)]
pub fn create_standalone_hwnd(
    style: u32,
    ex_style: u32,
    rect: [i32; 4],
    message_only: bool,
) -> Option<HWND> {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::create_standalone_hwnd(style, ex_style, rect, message_only) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = (style, ex_style, rect, message_only); None }
}

/// Safe test helper sending `WM_PASTE` (zero pointer payload) to a standalone `RuneWindow` `HWND`.
#[doc(hidden)]
pub fn send_standalone_wm_paste(hwnd: HWND) -> isize {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::send_standalone_wm_paste(hwnd) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = hwnd; 0 }
}

/// Safe test helper sending `WM_MOUSEACTIVATE` (pure scalar hit-test + trigger) to a standalone `HWND`.
#[doc(hidden)]
pub fn send_standalone_mouse_activate(hwnd: HWND, hit_test: u16, trigger_msg: u16) -> isize {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::send_standalone_mouse_activate(hwnd, hit_test, trigger_msg) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = (hwnd, hit_test, trigger_msg); 0 }
}

/// Safe test helper sending `WM_KILLFOCUS` (null gaining HWND) to a standalone `HWND`.
#[doc(hidden)]
pub fn send_standalone_kill_focus(hwnd: HWND) -> isize {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::send_standalone_kill_focus(hwnd) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = hwnd; 0 }
}

/// Safe test helper dispatching a client mouse button message (`WM_LBUTTONDOWN..=WM_XBUTTONDBLCLK`)
/// on a standalone `RuneWindow` `HWND`, invoking `inspect` while the button handler runs.
#[doc(hidden)]
pub fn dispatch_standalone_mouse_button(
    hwnd: HWND,
    msg: u32,
    x: i16,
    y: i16,
    inspect: impl FnOnce(),
) -> bool {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    { crate::win32::hooks::dispatch_standalone_mouse_button(hwnd, msg, x, y, inspect) }
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    { let _ = (hwnd, msg, x, y); drop(inspect); false }
}

/// Destroys a standalone test `RuneWindow` `HWND` created by [`create_standalone_hwnd`].
#[doc(hidden)]
pub fn destroy_standalone_hwnd(hwnd: HWND) {
    #[cfg(all(target_os = "windows", feature = "windows"))]
    crate::win32::hooks::destroy_standalone_hwnd(hwnd);
    #[cfg(not(all(target_os = "windows", feature = "windows")))]
    let _ = hwnd;
}

/// Windows-specific builders on [`EventLoopBuilder`].
pub trait EventLoopBuilderExtWindows {
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self;
    fn with_dpi_aware(&mut self, dpi_aware: bool) -> &mut Self;
}

impl<T: Send + 'static> EventLoopBuilderExtWindows for EventLoopBuilder<T> {
    fn with_any_thread(&mut self, any_thread: bool) -> &mut Self { self.windows.any_thread = any_thread; self }
    fn with_dpi_aware(&mut self, dpi_aware: bool) -> &mut Self { self.windows.dpi_aware = dpi_aware; self }
}

/// Windows-specific monitor accessors on [`MonitorHandle`].
pub trait MonitorHandleExtWindows {
    /// Returns the Win32 display device name (e.g. `\\.\DISPLAY1`).
    fn native_id(&self) -> String;
    /// Returns the underlying Win32 `HMONITOR` handle (or `0` off Windows).
    fn hmonitor(&self) -> HMONITOR;
}

impl MonitorHandleExtWindows for MonitorHandle {
    fn native_id(&self) -> String {
        match self.native_id_info() {
            MonitorNativeId::Windows { device_name, .. } => device_name.clone(),
            _ => String::new(),
        }
    }

    fn hmonitor(&self) -> HMONITOR {
        match *self.native_id_info() {
            MonitorNativeId::Windows { hmonitor, .. } => hmonitor,
            _ => 0,
        }
    }
}