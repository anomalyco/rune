//! Dark native menus. Windows draws pop-up, context, window and tray menus light unless the
//! process asks for the dark theme through two functions uxtheme exports by ordinal only:
//! `SetPreferredAppMode` (135) and `FlushMenuThemes` (136). Both have kept their ordinals since
//! Windows 10 1903 (build 18362); earlier builds export something else there, so they're left
//! alone and menus stay light.

#![allow(unsafe_code)]

use std::sync::{Mutex, Once, OnceLock};

use rune_win32::Win32::Foundation::{HWND, LPARAM};
use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
use rune_win32::Win32::UI::WindowsAndMessaging::{WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED};

/// `PreferredAppMode`: follow the system's app mode, or force one.
#[doc(hidden)] pub const ALLOW_DARK: i32 = 1;
#[doc(hidden)] pub const FORCE_DARK: i32 = 2;
#[doc(hidden)] pub const FORCE_LIGHT: i32 = 3;

/// First Windows 10 build (1809) with uxtheme ordinal 104 (`RefreshImmersiveColorPolicyState`).
const FIRST_COLOR_POLICY_BUILD: u32 = 17763;
/// First Windows 10 build (1903) with uxtheme ordinals 135 (`SetPreferredAppMode`) & 136 (`FlushMenuThemes`).
#[doc(hidden)] pub const FIRST_BUILD: u32 = 18362;

/// Desired process-wide Win32 native menu theme (`PreferredAppMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MenuTheme {
    /// Follow Windows' app mode (`ALLOW_DARK`).
    System,
    /// Force light native menus (`FORCE_LIGHT`).
    Light,
    /// Force dark native menus (`FORCE_DARK`).
    Dark,
}

impl MenuTheme {
    #[doc(hidden)] pub const fn preferred_app_mode(self) -> i32 {
        match self {
            MenuTheme::System => ALLOW_DARK,
            MenuTheme::Light => FORCE_LIGHT,
            MenuTheme::Dark => FORCE_DARK,
        }
    }
}

/// Chooses the Win32 menu theme for a focused window.
///
/// Stays in `MenuTheme::System` (`ALLOW_DARK`) whenever the window follows the OS scheme and
/// its rendered surface matches `system_dark` (or is transparent), so uxtheme's
/// `ShouldAppsUseDarkMode` continues to reflect live OS Settings switches and tray/unfocused
/// menus follow the OS too. Forces `Dark` or `Light` only when the window diverges from the OS.
#[doc(hidden)] pub const fn menu_theme_for_window(
    effective_scheme: crate::ColorScheme,
    backdrop_dark: Option<bool>,
    system_dark: bool,
) -> MenuTheme {
    let dark = effective_scheme.surface_dark(backdrop_dark, system_dark);
    if matches!(effective_scheme, crate::ColorScheme::System) && dark == system_dark {
        MenuTheme::System
    } else if dark {
        MenuTheme::Dark
    } else {
        MenuTheme::Light
    }
}

#[doc(hidden)] pub struct Uxtheme {
    #[doc(hidden)] pub set_preferred_app_mode: unsafe extern "system" fn(i32) -> i32,
    #[doc(hidden)] pub flush_menu_themes: unsafe extern "system" fn(),
}

/// Seam over uxtheme's ordinal calls so the mode state machine is unit-testable off-screen.
#[doc(hidden)] pub trait UxthemeSeam {
    fn set_preferred_app_mode(&mut self, mode: i32);
    fn refresh_color_policy(&mut self);
    fn flush_menu_themes(&mut self);
}

#[doc(hidden)] pub struct RealUxthemeSeam;

impl UxthemeSeam for RealUxthemeSeam {
    fn set_preferred_app_mode(&mut self, mode: i32) {
        if let Some(ux) = uxtheme() {
            // SAFETY: uxtheme ordinal 135 takes `PreferredAppMode` on build 18362 and later.
            unsafe { (ux.set_preferred_app_mode)(mode); }
        }
    }

    fn refresh_color_policy(&mut self) {
        if let Some(refresh) = refresh_fn() {
            // SAFETY: uxtheme ordinal 104 takes no arguments on build 17763 and later.
            unsafe { refresh(); }
        }
    }

    fn flush_menu_themes(&mut self) {
        if let Some(ux) = uxtheme() {
            // SAFETY: uxtheme ordinal 136 takes no arguments on build 18362 and later.
            unsafe { (ux.flush_menu_themes)(); }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ModeActions {
    set_mode: Option<i32>,
    #[doc(hidden)] pub refresh: bool,
    flush: bool,
}

impl ModeActions {
    const NONE: Self = Self { set_mode: None, refresh: false, flush: false };

    #[doc(hidden)] pub fn run(self, seam: &mut impl UxthemeSeam) {
        if let Some(mode) = self.set_mode {
            seam.set_preferred_app_mode(mode);
        }
        if self.refresh {
            seam.refresh_color_policy();
        }
        if self.flush {
            seam.flush_menu_themes();
        }
    }
}

/// Three-layer state for process-wide `PreferredAppMode`:
/// 1. Active OS theme queries (`query_depth > 0`) always hold `ALLOW_DARK` so winit's
///    `ShouldAppsUseDarkMode` (ordinal 132) sees the real OS app mode rather than a forced menu
///    override.
/// 2. An active native pop-up menu (`popup`) forces dark/light only while `TrackPopupMenuEx`
///    tracks.
/// 3. The focused window's `base` theme (`MenuTheme::System` by default).
#[doc(hidden)] pub struct ModeController {
    #[doc(hidden)] pub base: MenuTheme,
    #[doc(hidden)] pub popup: Option<bool>,
    #[doc(hidden)] pub query_depth: u32,
    #[doc(hidden)] pub applied: i32,
    #[doc(hidden)] pub pending_flush: bool,
}

impl ModeController {
    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            base: MenuTheme::System,
            popup: None,
            query_depth: 0,
            applied: 0,
            pending_flush: false,
        }
    }

    const fn resolve(&self) -> i32 {
        if self.query_depth > 0 {
            ALLOW_DARK
        } else if let Some(dark) = self.popup {
            if dark { FORCE_DARK } else { FORCE_LIGHT }
        } else {
            self.base.preferred_app_mode()
        }
    }

    fn sync_after_change(&mut self) -> ModeActions {
        let target = self.resolve();
        if self.applied != target {
            self.applied = target;
            ModeActions { set_mode: Some(target), refresh: false, flush: true }
        } else {
            if self.query_depth > 0 {
                self.pending_flush = true;
            }
            ModeActions::NONE
        }
    }

    #[doc(hidden)] pub fn set_base(&mut self, theme: MenuTheme) -> ModeActions {
        self.base = theme;
        self.sync_after_change()
    }

    #[doc(hidden)] pub fn push_popup(&mut self, dark: bool) -> (Option<bool>, ModeActions) {
        let prev = self.popup.replace(dark);
        (prev, self.sync_after_change())
    }

    #[doc(hidden)] pub fn pop_popup(&mut self, prev: Option<bool>) -> ModeActions {
        self.popup = prev;
        self.sync_after_change()
    }

    #[doc(hidden)] pub fn enter_query(&mut self, flush_if_system: bool) -> ModeActions {
        self.query_depth = self.query_depth.saturating_add(1);
        let target = self.resolve();
        let set_mode = (self.applied != target).then(|| {
            self.applied = target;
            target
        });
        let flush = flush_if_system && self.base == MenuTheme::System && self.popup.is_none();
        ModeActions { set_mode, refresh: true, flush }
    }

    #[doc(hidden)] pub fn exit_query(&mut self) -> ModeActions {
        self.query_depth = self.query_depth.saturating_sub(1);
        let target = self.resolve();
        let set_mode = (self.applied != target).then(|| {
            self.applied = target;
            target
        });
        let flush = self.query_depth == 0 && std::mem::take(&mut self.pending_flush);
        ModeActions { set_mode, refresh: false, flush }
    }
}

static MODE: Mutex<ModeController> = Mutex::new(ModeController::new());

/// Menus follow the system's dark or light app mode until a window diverges from it.
#[doc(hidden)] pub fn follow_system() { set_menu_theme(MenuTheme::System); }

/// Updates the process-wide menu theme for the focused window.
#[doc(hidden)] pub fn set_menu_theme(theme: MenuTheme) {
    let actions = MODE.lock().unwrap_or_else(|e| e.into_inner()).set_base(theme);
    actions.run(&mut RealUxthemeSeam);
}

/// RAII guard forcing dark or light native menus only while a Win32 modal pop-up menu tracks.
#[doc(hidden)] pub struct PopupMenuThemeGuard {
    #[doc(hidden)] pub prev: Option<bool>,
}

impl Drop for PopupMenuThemeGuard {
    fn drop(&mut self) {
        let actions = MODE.lock().unwrap_or_else(|e| e.into_inner()).pop_popup(self.prev);
        actions.run(&mut RealUxthemeSeam);
    }
}

/// Temporarily forces dark or light native menus for the lifetime of the returned guard.
#[doc(hidden)] pub fn scoped_popup_menus(dark: bool) -> PopupMenuThemeGuard {
    let (prev, actions) = MODE.lock().unwrap_or_else(|e| e.into_inner()).push_popup(dark);
    actions.run(&mut RealUxthemeSeam);
    PopupMenuThemeGuard { prev }
}

struct QueryScopeGuard;

impl Drop for QueryScopeGuard {
    fn drop(&mut self) {
        let actions = MODE.lock().unwrap_or_else(|e| e.into_inner()).exit_query();
        actions.run(&mut RealUxthemeSeam);
    }
}

fn with_system_theme_query_inner<R>(flush_if_system: bool, f: impl FnOnce() -> R) -> R {
    let actions = MODE.lock().unwrap_or_else(|e| e.into_inner()).enter_query(flush_if_system);
    actions.run(&mut RealUxthemeSeam);
    let _guard = QueryScopeGuard;
    f()
}

/// Runs `f` with uxtheme temporarily in `ALLOW_DARK` and its immersive color policy refreshed so
/// winit's `ShouldAppsUseDarkMode` (ordinal 132) reads the real OS setting instead of a forced
/// menu override, then restores any previously forced menu mode.
#[doc(hidden)] pub fn with_system_theme_query<R>(f: impl FnOnce() -> R) -> R {
    with_system_theme_query_inner(false, f)
}

/// Like [`with_system_theme_query`], and flushes cached menu themes when menus follow the system
/// (for `WM_SETTINGCHANGE` broadcasts from Windows Settings).
#[doc(hidden)] pub fn with_system_theme_query_and_flush<R>(f: impl FnOnce() -> R) -> R {
    with_system_theme_query_inner(true, f)
}

#[doc(hidden)] pub fn uxtheme() -> Option<&'static Uxtheme> {
    static UXTHEME: OnceLock<Option<Uxtheme>> = OnceLock::new();
    UXTHEME.get_or_init(|| {
        if windows_build()? < FIRST_BUILD { return None; }
        // SAFETY: loads `uxtheme.dll` from System32 via the process-wide cache and looks up two
        // exports by ordinal (a pointer value below 0x10000). The module stays loaded for the
        // process.
        unsafe {
            let module = super::load_system_dll("uxtheme.dll");
            if module.is_null() { return None; }
            let set = GetProcAddress(module, 135 as *const u8);
            let flush = GetProcAddress(module, 136 as *const u8);
            let (Some(set), Some(flush)) = (set, flush) else {
                return None;
            };
            Some(Uxtheme {
                set_preferred_app_mode: std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn(i32) -> i32>(set),
                flush_menu_themes: std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn()>(flush),
            })
        }
    }).as_ref()
}

/// The Windows build number, cached for the process by [`procwatch::os_version`] via
/// `RtlGetVersion` (which reports the true build regardless of the app's manifest).
#[doc(hidden)] pub fn windows_build() -> Option<u32> {
    procwatch::os_version().and_then(procwatch::OsVersion::build)
}

/// Whether a `WM_SETTINGCHANGE` area string (`lParam`) should trigger an uxtheme color-policy
/// refresh: matches `"ImmersiveColorSet"` (case-insensitive, broadcast by Windows Settings on
/// Light/Dark and accent switches) or `None` (`lParam == 0`, generic settings broadcast).
#[doc(hidden)] pub fn should_refresh_color_policy_area(area: Option<&[u16]>) -> bool {
    crate::platform::accent::is_immersive_color_set_area(area)
}

/// Pure decision helper behind [`refresh_color_policy`] for off-screen tests.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn refresh_color_policy_with(
    build: Option<u32>,
    area: Option<&[u16]>,
    refresh: impl FnOnce(),
) -> bool {
    if build.is_none_or(|b| b < FIRST_COLOR_POLICY_BUILD) || !should_refresh_color_policy_area(area) {
        return false;
    }
    refresh();
    true
}

/// Inspects a `WM_SETTINGCHANGE` message's `lParam` (NULL or NUL-terminated UTF-16 area name).
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn should_refresh_color_policy(lparam: LPARAM) -> bool {
    if lparam == 0 {
        return should_refresh_color_policy_area(None);
    }
    let ptr = std::ptr::with_exposed_provenance::<u16>(lparam as usize);
    let mut len = 0usize;
    // Bounded scan: "ImmersiveColorSet" is 17 code units; longer names cannot match.
    // SAFETY: on `WM_SETTINGCHANGE`, a non-zero `lParam` points to a NUL-terminated UTF-16
    // string supplied by Windows for the duration of the message dispatch. Each read is one raw
    // `u16` before the NUL, and the scan stops after 64 units without reading the 65th.
    while len < 64 && unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    if len == 64 {
        return false;
    }
    // SAFETY: `ptr` has `len` initialized UTF-16 code units before the NUL terminator.
    let area = unsafe { std::slice::from_raw_parts(ptr, len) };
    should_refresh_color_policy_area(Some(area))
}

fn refresh_fn() -> Option<unsafe extern "system" fn()> {
    static REFRESH: OnceLock<Option<unsafe extern "system" fn()>> = OnceLock::new();
    *REFRESH.get_or_init(|| {
        if windows_build()? < FIRST_COLOR_POLICY_BUILD { return None; }
        // SAFETY: loads `uxtheme.dll` from System32 via the process-wide cache and resolves
        // ordinal 104 (`RefreshImmersiveColorPolicyState`), present since Windows 10 1809
        // (build 17763).
        unsafe {
            let module = super::load_system_dll("uxtheme.dll");
            if module.is_null() { return None; }
            let f = GetProcAddress(module, 104 as *const u8)?;
            Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn()>(f))
        }
    })
}

/// Registers the process-wide `RuneWndProc` system-settings callback once for all Rune windows
/// and overlays (theme/accent refresh, scroll bars, system material, tablet posture, and locale).
#[doc(hidden)] pub fn ensure_theme_refresh_hook() {
    static REGISTERED: Once = Once::new();
    REGISTERED.call_once(|| {
        winit::platform::windows::set_system_settings_hook(Some(on_system_settings_change));
    });
}

/// Ensures `RuneWndProc`'s unified system-settings hook is registered so `WM_SETTINGCHANGE`
/// refreshes uxtheme's cached immersive color policy before checking `ShouldAppsUseDarkMode`.
#[doc(hidden)] pub fn install_theme_refresh(_window: &winit::window::Window) {
    ensure_theme_refresh_hook();
}

/// Whether a `WM_SETTINGCHANGE` broadcast can change Windows font smoothing or ClearType
/// subpixel geometry (from `SystemParametersInfoW` or the ClearType Text Tuner).
#[doc(hidden)] pub fn is_font_smoothing_setting_change(
    wparam: usize,
    area_utf16: Option<&[u16]>,
) -> bool {
    const SPI_SETFONTSMOOTHING: usize = 0x004B;
    const SPI_SETFONTSMOOTHINGTYPE: usize = 0x200B;
    const SPI_SETFONTSMOOTHINGCONTRAST: usize = 0x200D;
    const SPI_SETFONTSMOOTHINGORIENTATION: usize = 0x2013;
    if matches!(
        wparam,
        SPI_SETFONTSMOOTHING
            | SPI_SETFONTSMOOTHINGTYPE
            | SPI_SETFONTSMOOTHINGCONTRAST
            | SPI_SETFONTSMOOTHINGORIENTATION
    ) {
        return true;
    }
    if wparam != 0 {
        return false;
    }
    match area_utf16 {
        None | Some([]) => true,
        Some(units) => {
            const WINDOW_METRICS: &[u8] = b"WindowMetrics";
            units.len() == WINDOW_METRICS.len()
                && units
                    .iter()
                    .zip(WINDOW_METRICS)
                    .all(|(&u, &b)| u8::try_from(u).is_ok_and(|c| c.eq_ignore_ascii_case(&b)))
        }
    }
}

fn on_system_settings_change(
    hwnd: isize,
    message: u32,
    wparam: usize,
    area_utf16: Option<&[u16]>,
    run_theme_check: &mut dyn FnMut(),
) {
    let refresh_theme = message == WM_SETTINGCHANGE && should_refresh_color_policy_area(area_utf16);
    if message == WM_SETTINGCHANGE {
        crate::platform::scroll_bars::notify_wm_setting_change();
        crate::runtime::invalidate_windows_wheel_spi_cache();
        if is_font_smoothing_setting_change(wparam, area_utf16) {
            crate::text::subpixel::notify_system_font_smoothing_change();
            super::paint_wake::request_internal_paint(hwnd as HWND);
        }
        super::touch_input::on_wm_setting_change(hwnd as HWND, area_utf16);
    }
    #[cfg(feature = "windows-system-material")]
    if matches!(message, WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED) {
        crate::window::shell_hooks::system_material_windows_notify_wm_setting_change();
    }
    if refresh_theme {
        with_system_theme_query_and_flush(|| {
            crate::platform::preferences::on_windows_setting_change();
            crate::platform::accent::on_windows_setting_change();
            run_theme_check();
        });
    } else {
        if matches!(message, WM_SYSCOLORCHANGE | WM_THEMECHANGED) {
            crate::platform::accent::on_windows_setting_change();
        }
        run_theme_check();
    }
}
