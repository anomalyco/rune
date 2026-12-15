//! Windows (Win32 / DWM) window and event-loop configuration, extension traits, and hooks.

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
}

impl WindowExtWindows for Window {
    fn set_enable(&self, enabled: bool) { self.platform().windows_set_enable(enabled); }
    fn set_taskbar_icon(&self, taskbar_icon: Option<Icon>) { self.platform().windows_set_taskbar_icon(taskbar_icon); }
    fn set_skip_taskbar(&self, skip: bool) { self.platform().windows_set_skip_taskbar(skip); }
    fn set_undecorated_shadow(&self, shadow: bool) { self.platform().windows_set_undecorated_shadow(shadow); }
    fn set_system_backdrop(&self, backdrop_type: BackdropType) { self.platform().windows_set_system_backdrop(backdrop_type); }
    fn set_border_color(&self, color: Option<Color>) { self.platform().windows_set_border_color(color); }
    fn set_title_background_color(&self, color: Option<Color>) { self.platform().windows_set_title_background_color(color); }
    fn set_title_text_color(&self, color: Color) { self.platform().windows_set_title_text_color(color); }
    fn set_corner_preference(&self, preference: CornerPreference) { self.platform().windows_set_corner_preference(preference); }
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