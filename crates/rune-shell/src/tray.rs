//! A system tray icon with a native menu (including nested submenus and display-only shortcut
//! hints): StatusNotifierItem and `com.canonical.dbusmenu` over
//! `rune-dbus` on Linux, `NSStatusBar` / `NSStatusItem` on macOS, and `Shell_NotifyIcon` on its own
//! hidden top-level window on Windows. By default a primary click sends [`TrayEvent::Activate`]
//! and a secondary click (or Control-click on macOS, or keyboard `WM_CONTEXTMENU` on Windows)
//! sends [`TrayEvent::MenuOpened`] before opening the menu, whose picks send [`TrayEvent::Menu`];
//! [`TraySpec::menu_on_primary_click`] opts into opening the menu on a primary click whenever the
//! menu is non-empty. Dropping the [`Tray`] removes the icon.
//!
//! Linux and Windows run each tray on its own thread, so it needs no event loop of the app's
//! and answers while the app's window is closed. On macOS [`Tray::new`] must run on the main
//! thread (and works while every window is hidden, including in an accessory app), while
//! [`Tray::set_menu`], [`Tray::set_tooltip`], [`Tray::set_accessibility_label`],
//! [`Tray::set_icon`], [`Tray::set_icon_name`], [`Tray::set_title`], [`Tray::set_highlighted`],
//! [`Tray::rect`] and dropping [`Tray`] may happen from any thread.
//!
//! Linux shows the icon only where a tray host runs (KDE, waybar, most bars; GNOME needs an
//! extension). Without one, [`Tray::new`] still succeeds and the icon appears once a host
//! starts; call [`Tray::host_shown`] or listen for [`TrayEvent::HostChanged`] to tell whether a
//! host currently displays it. On Windows, if initial registration fails while Explorer is
//! unavailable, the hidden top-level window stays alive and registers automatically once
//! `TaskbarCreated` arrives. The Linux backend needs the default `dbus` feature.
use std::path::PathBuf;
#[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
use std::sync::Arc;

use crate::Shortcut;

/// Maximum submenu nesting depth honored across all tray backends.
///
/// Depth `0` is the root menu; a submenu at depth `MAX_SUBMENU_DEPTH` renders empty and omits
/// deeper descendants. `16` keeps `com.canonical.dbusmenu`'s `(ia{sv}av)` wire layout within the
/// D-Bus specification's container nesting limits (32 struct/array, 64 total).
#[cfg_attr(
    not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows", test, feature = "test-hooks")),
    allow(dead_code)
)]
#[doc(hidden)] pub const MAX_SUBMENU_DEPTH: usize = 16;

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[path = "tray/sni.rs"]
#[doc(hidden)] pub mod native;
#[cfg(target_os = "macos")]
#[path = "tray/macos.rs"]
#[doc(hidden)] pub mod native;
#[cfg(target_os = "windows")]
#[path = "tray/win32.rs"]
#[doc(hidden)] pub mod native;
#[cfg(any(all(target_os = "linux", feature = "dbus"), test, feature = "test-hooks"))]
#[path = "tray/dbusmenu.rs"]
#[doc(hidden)] pub mod dbusmenu;
#[cfg(any(all(target_os = "linux", feature = "dbus"), test, feature = "test-hooks"))]
#[allow(unused_imports)] use dbusmenu::{DBUSMENU_ROOT, DbusMenu, DbusMenuValue};
#[cfg(any(all(target_os = "linux", feature = "dbus"), test, feature = "test-hooks"))]
#[doc(hidden)] pub use dbusmenu::dbusmenu_shortcut;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use dbusmenu::dbusmenu_label;
#[cfg(any(all(target_os = "linux", feature = "dbus"), test, feature = "test-hooks"))]
#[path = "tray/sni_state.rs"]
#[doc(hidden)] pub mod sni_state;
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[path = "tray/win32_state.rs"]
#[doc(hidden)] pub mod win32_state;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[path = "tray/file_drop.rs"]
#[doc(hidden)] pub mod file_drop;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[path = "tray/menu_diff.rs"]
#[doc(hidden)] pub mod menu_diff;

#[doc(hidden)] pub mod handle;
#[doc(hidden)] pub mod item;

#[path = "tray/icon.rs"]
#[doc(hidden)] pub mod icon;
pub use icon::TrayIcon;
#[cfg(all(any(test, feature = "test-hooks"), feature = "png"))]
#[allow(unused_imports)] use icon::MAX_PNG_SIDE;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use icon::scaled_icon_size;
#[cfg(target_os = "macos")]
use icon::TrayBitmapRef;
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[allow(unused_imports)] use icon::select_bitmap_for_size;
use icon::validate_icon;

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrayItem {
    /// `id` comes back in [`TrayEvent::Menu`] when it's picked.
    Action { id: String, label: String, enabled: bool },
    /// A toggleable menu item with a checkmark. `id` comes back in [`TrayEvent::Menu`] when it's
    /// picked; update the checked state by calling [`Tray::set_menu`] with the new items.
    ///
    /// Drawn with a native checkmark on macOS (`NSMenuItem.state`), Windows (`MF_CHECKED`), and
    /// Linux (`com.canonical.dbusmenu` `toggle-type = "checkmark"`, `toggle-state = 0 | 1`).
    Check { id: String, label: String, enabled: bool, checked: bool },
    /// A titled submenu holding nested [`TrayItem`] entries. Picking an enabled descendant emits
    /// that item's `id` in [`TrayEvent::Menu`]; disabling a submenu prevents any descendant from
    /// firing. Nesting beyond the backend depth bound (`16` levels) renders an empty submenu.
    ///
    /// Drawn with a child `NSMenu` on macOS, `AppendMenuW(MF_POPUP)` on Windows, and
    /// `com.canonical.dbusmenu` `children-display = "submenu"` on Linux.
    Submenu { label: String, enabled: bool, items: Vec<TrayItem> },
    /// An [`Action`](Self::Action) or [`Check`](Self::Check) paired with a display-only keyboard
    /// shortcut hint set via [`TrayItem::key_equivalent`].
    ///
    /// Kept as a separate `#[non_exhaustive]` variant so existing `TrayItem::Action` and
    /// `TrayItem::Check` struct literals and exhaustive patterns stay source-compatible.
    #[non_exhaustive]
    KeyEquivalent { item: Box<TrayItem>, shortcut: Shortcut },
    Separator,
}

#[cfg_attr(
    not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows", test, feature = "test-hooks")),
    allow(dead_code)
)]
#[doc(hidden)] pub enum ResolvedTrayItem<'a> {
    Action {
        id: &'a str,
        label: &'a str,
        enabled: bool,
        shortcut: Option<&'a Shortcut>,
    },
    Check {
        id: &'a str,
        label: &'a str,
        enabled: bool,
        checked: bool,
        shortcut: Option<&'a Shortcut>,
    },
    Submenu {
        label: &'a str,
        enabled: bool,
        items: &'a [TrayItem],
    },
    Separator,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrayEvent {
    /// The icon's primary click. `token` is the XDG activation token a Wayland tray host hands
    /// over with it, for showing a window with focus.
    Activate { token: Option<String> },
    /// The tray's context menu is about to open.
    ///
    /// Calling [`Tray::set_menu`] synchronously from this callback updates the items before the
    /// menu is shown on macOS, Windows, and Linux hosts that invoke `com.canonical.dbusmenu`
    /// `AboutToShow`.
    MenuOpened,
    /// A menu item's `id`.
    ///
    /// On Linux Wayland StatusNotifierItem hosts that call `ProvideXdgActivationToken` before the
    /// menu click, call [`Tray::take_activation_token`] inside the event callback to retrieve it.
    Menu(String),
    /// Whether a tray host is currently showing the icon resolved or changed.
    ///
    /// Emitted only when [`Tray::host_shown`] transitions to a new `Some(bool)` value (including
    /// the initial `None -> Some(bool)` resolution on Linux). On Windows, emitted when an icon
    /// transitions between pending and registered (for example after `TaskbarCreated`). Never
    /// emitted on macOS, where [`Tray::host_shown`] is `Some(true)` from construction.
    HostChanged(bool),
    /// Local files or folders dropped onto the tray icon (macOS opt-in via
    /// [`TraySpec::accept_file_drops`]). Emitted once per accepted drop without activating the app,
    /// opening a window, or reading file contents.
    FilesDropped(Vec<PathBuf>),
    /// The system taskbar theme changed (`true` when dark, `false` when light).
    ///
    /// Emitted on Windows when `SystemUsesLightTheme` transitions (detected on
    /// `WM_SETTINGCHANGE` for `"ImmersiveColorSet"` / null `lParam` and on `TaskbarCreated`).
    /// Never emitted on other platforms.
    ThemeChanged(bool),
}

#[derive(Clone, Debug)]
#[cfg_attr(not(all(target_os = "linux", feature = "dbus")), allow(dead_code))]
pub struct TraySpec {
    /// A stable application id (Linux `Id`, macOS `NSStatusBarButton.accessibilityIdentifier`).
    #[doc(hidden)] pub id: String,
    #[doc(hidden)] pub title: String,
    #[doc(hidden)] pub tooltip: String,
    #[doc(hidden)] pub icon_name: String,
    #[doc(hidden)] pub icon: TrayIcon,
    #[doc(hidden)] pub menu: Vec<TrayItem>,
    #[doc(hidden)] pub menu_on_primary_click: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub accept_file_drops: bool,
}
impl TraySpec {
    pub fn new(id: impl Into<String>, title: impl Into<String>, icon: TrayIcon) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            tooltip: String::new(),
            icon_name: String::new(),
            icon,
            menu: Vec::new(),
            menu_on_primary_click: false,
            accept_file_drops: false,
        }
    }
    pub fn tooltip(mut self, tooltip: impl Into<String>) -> Self { self.tooltip = tooltip.into(); self }
    /// A freedesktop icon theme name (Linux `IconName`) a host may draw instead of the pixels.
    pub fn icon_name(mut self, name: impl Into<String>) -> Self { self.icon_name = name.into(); self }
    pub fn menu(mut self, menu: Vec<TrayItem>) -> Self { self.menu = menu; self }
    /// Opens the tray menu on a primary click while the menu is non-empty, instead of sending
    /// [`TrayEvent::Activate`].
    ///
    /// Off by default. When enabled and the menu has items, a primary click opens the native
    /// menu (on mouse-down on macOS, on button-up on Windows, and via `ItemIsMenu = true` on
    /// Linux StatusNotifierItem hosts). When the menu is empty, a primary click still sends
    /// [`TrayEvent::Activate`].
    pub fn menu_on_primary_click(mut self, enabled: bool) -> Self {
        self.menu_on_primary_click = enabled;
        self
    }
    /// Opts into accepting local file drops on the tray icon (macOS only), emitting
    /// [`TrayEvent::FilesDropped`]. Off by default; unsupported (no-op) on other platforms.
    pub fn accept_file_drops(mut self, enabled: bool) -> Self {
        self.accept_file_drops = enabled;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrayError { Unsupported, Backend(String) }
impl std::fmt::Display for TrayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self { Self::Unsupported => f.write_str("no system tray on this platform"), Self::Backend(e) => f.write_str(e) }
    }
}
impl std::error::Error for TrayError {}

/// Runs on the tray's thread (or the main thread on macOS); keep it short and hand work to the app.
#[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
#[doc(hidden)] pub type Handler = Arc<dyn Fn(TrayEvent) + Send + Sync>;

#[cfg(all(target_os = "linux", feature = "dbus"))]
thread_local! {
    static MENU_ACTIVATION_TOKEN: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
fn with_menu_activation_token<R>(token: Option<String>, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<String>);
    impl Drop for Reset {
        fn drop(&mut self) {
            MENU_ACTIVATION_TOKEN.with(|slot| {
                *slot.borrow_mut() = self.0.take();
            });
        }
    }
    let prev = MENU_ACTIVATION_TOKEN.with(|slot| slot.replace(token));
    let _reset = Reset(prev);
    f()
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
fn take_menu_activation_token() -> Option<String> {
    MENU_ACTIVATION_TOKEN.with(|slot| slot.borrow_mut().take())
}

pub struct Tray {
    #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
    #[doc(hidden)] pub native: native::Native,
}

/// Whether the Windows taskbar is currently dark (`Some(true)` when `SystemUsesLightTheme` is
/// `0` or absent, `Some(false)` when non-zero), or `None` on non-Windows platforms.
///
/// Callable before [`Tray::new`] to pick an initial bitmap for multi-color tray icons; monochrome
/// icons can instead set [`TrayIcon::template`] to `true` for automatic Windows tinting.
pub fn taskbar_dark() -> Option<bool> {
    #[cfg(target_os = "windows")]
    {
        Some(native::taskbar_dark())
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// Takes every tray icon off the notification area now, before a fast exit ends the process
/// (`crate::fast_exit`). Elsewhere the icon goes with the process: its D-Bus name (Linux) or
/// status item (macOS) ends when the connection does.
#[cfg(not(target_arch = "wasm32"))]
/// Removes every live tray icon at once without waiting for `Tray::drop` (called by fast exit
/// and by `Windows::exiting` before any background GPU warm-up drain wait so no tray icon
/// stays visible on screen after the user quits). Safe to call before `Tray::drop`.
#[doc(hidden)] pub fn remove_all() {
    #[cfg(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows"))]
    native::remove_all();
}

/// Escapes a tray menu label so Win32 `AppendMenuW` shows it literally: `&` would underline the
/// next character as a mnemonic, `\t` would start a right-aligned shortcut column, and `\0`
/// would truncate the wide string.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn win32_menu_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    for c in label.chars() {
        match c {
            '&' => out.push_str("&&"),
            '\t' => out.push(' '),
            '\0' => {}
            _ => out.push(c),
        }
    }
    out
}

/// Formats a Win32 tray menu label with an optional right-aligned shortcut hint after `\t`.
/// The base label escapes `&`, `\t`, and `\0` via [`win32_menu_label`]; the shortcut text uses
/// `Shortcut::menu_keycaps().join("+")` (matching `native_menu::win32::format_item_label`),
/// with interior NULs stripped.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn win32_menu_label_with_shortcut(label: &str, shortcut: Option<&Shortcut>) -> String {
    let mut base = win32_menu_label(label);
    if let Some(shortcut) = shortcut {
        let caps = shortcut.menu_keycaps();
        let mut wrote_any = false;
        for (i, cap) in caps.iter().enumerate() {
            if i > 0 {
                if !wrote_any {
                    base.push('\t');
                    wrote_any = true;
                }
                base.push('+');
            }
            if !cap.contains('\0') {
                if !cap.is_empty() {
                    if !wrote_any {
                        base.push('\t');
                        wrote_any = true;
                    }
                    base.push_str(cap);
                }
            } else {
                for ch in cap.chars().filter(|&c| c != '\0') {
                    if !wrote_any {
                        base.push('\t');
                        wrote_any = true;
                    }
                    base.push(ch);
                }
            }
        }
    }
    base
}

/// Encodes `text` as UTF-16 code units fitting in `max_units` without splitting a surrogate pair
/// or embedding interior NULs.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn truncate_utf16(text: &str, max_units: usize) -> Vec<u16> {
    let mut out = Vec::with_capacity(text.len().min(max_units));
    let mut buf = [0u16; 2];
    for c in text.chars() {
        if c == '\0' { continue; }
        let encoded = c.encode_utf16(&mut buf);
        if out.len() + encoded.len() > max_units { break; }
        out.extend_from_slice(encoded);
    }
    out
}

/// Builds the two bitmaps Win32 `CreateIcon` copies for a 32-bit icon: the 1-bit AND mask and the
/// BGRA colour. The mask's rows run top-down, each padded to a WORD (`((width + 15) / 16) * 2`
/// bytes), most significant bit first, with a bit set where the pixel is fully transparent.
/// `None` unless `rgba` holds exactly `width × height` pixels of a non-empty icon.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn win32_icon_bits(width: u32, height: u32, rgba: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    win32_icon_bits_tinted(width, height, rgba, None)
}

/// Like [`win32_icon_bits`], optionally replacing every non-transparent pixel's RGB channels with
/// `tint_rgb` while preserving alpha (and writing `[0, 0, 0, 0]` where `alpha == 0` so the 1-bit
/// AND mask never XORs stale RGB). Used to auto-tint `TrayIcon::template(true)` icons on Windows.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn win32_icon_bits_tinted(
    width: u32,
    height: u32,
    rgba: &[u8],
    tint_rgb: Option<u8>,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let (w, h) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    if w == 0 || h == 0 || w.checked_mul(h)?.checked_mul(4)? != rgba.len() {
        return None;
    }
    let stride = w.div_ceil(16) * 2;
    let mut mask = vec![0u8; stride.checked_mul(h)?];
    let mut bgra = Vec::with_capacity(rgba.len());
    for (y, row) in rgba.chunks_exact(w * 4).enumerate() {
        for (x, p) in row.as_chunks::<4>().0.iter().enumerate() {
            let a = p[3];
            let px = match tint_rgb {
                Some(_) if a == 0 => [0, 0, 0, 0],
                Some(v) => [v, v, v, a],
                None => [p[2], p[1], p[0], a],
            };
            bgra.extend_from_slice(&px);
            if a == 0 {
                mask[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    Some((mask, bgra))
}

/// Computes the logical point size `(width, height)` for a macOS status-bar icon of pixel
/// dimensions `width × height` so its height matches `bar_thickness` while preserving aspect
/// ratio. Returns `None` for zero dimensions or non-positive/non-finite bar thickness.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn macos_icon_point_size(width: u32, height: u32, bar_thickness: f64) -> Option<(f64, f64)> {
    if width == 0 || height == 0 || !bar_thickness.is_finite() || bar_thickness <= 0.0 {
        return None;
    }
    let pt_w = (bar_thickness * f64::from(width)) / f64::from(height);
    pt_w.is_finite().then_some((pt_w, bar_thickness))
}

/// Resolves the logical point size `(width, height)` for a macOS `NSImage`: uses
/// `icon.point_size` when explicitly set, otherwise sizes the primary bitmap's aspect ratio to
/// `bar_thickness`.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn macos_resolved_point_size(icon: &TrayIcon, bar_thickness: f64) -> Option<(f64, f64)> {
    if let Some(size) = icon.point_size {
        let (w, h) = size.as_f64();
        return (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some((w, h));
    }
    macos_icon_point_size(icon.width, icon.height, bar_thickness)
}

/// Converts a row of straight RGBA pixels into premultiplied RGBA pixels.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn premultiply_rgba(straight_rgba: &[u8], out: &mut [u8]) {
    crate::pixels::premultiply(straight_rgba, out);
}

/// What a macOS status-bar click should trigger.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MacClickAction {
    Activate,
    ShowMenu,
}

/// Whether a primary click on the tray icon opens the native menu instead of sending
/// [`TrayEvent::Activate`]. Holds only when `menu_on_primary_click` is enabled and the menu has
/// at least one item.
#[cfg_attr(
    not(any(all(target_os = "linux", feature = "dbus"), target_os = "macos", target_os = "windows", test, feature = "test-hooks")),
    allow(dead_code)
)]
#[doc(hidden)] pub fn primary_click_opens_menu(menu_on_primary_click: bool, has_items: bool) -> bool {
    menu_on_primary_click && has_items
}

/// Resolves the Win32 `NOTIFYICONDATAW::szTip` text: a non-empty tooltip wins, otherwise falls
/// back to the accessibility label (which Narrator reads).
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn win32_resolved_tip<'a>(tooltip: &'a str, accessibility_label: &'a str) -> &'a str {
    if !tooltip.is_empty() { tooltip } else { accessibility_label }
}

/// Primary click activates; secondary click or Control-click opens the tray menu.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn classify_mac_click(is_right_button: bool, control_modifier: bool) -> MacClickAction {
    if is_right_button || control_modifier {
        MacClickAction::ShowMenu
    } else {
        MacClickAction::Activate
    }
}

/// Converts an AppKit bottom-up screen rectangle in logical points to top-down physical desktop
/// pixels `[x, y, width, height]` matching winit's `PhysicalPosition` / `AppHandle::set_position`.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn macos_screen_rect_to_physical(
    origin_x: f64,
    origin_y: f64,
    width: f64,
    height: f64,
    primary_screen_height: f64,
    scale: f64,
) -> Option<[i32; 4]> {
    if ![origin_x, origin_y, width, height, primary_screen_height, scale]
        .into_iter()
        .all(f64::is_finite)
        || width <= 0.0
        || height <= 0.0
        || primary_screen_height <= 0.0
        || scale <= 0.0
    {
        return None;
    }
    let top_y = primary_screen_height - origin_y - height;
    let x = (origin_x * scale).round();
    let y = (top_y * scale).round();
    let w = (width * scale).round();
    let h = (height * scale).round();
    if x < f64::from(i32::MIN)
        || x > f64::from(i32::MAX)
        || y < f64::from(i32::MIN)
        || y > f64::from(i32::MAX)
        || w <= 0.0
        || w > f64::from(i32::MAX)
        || h <= 0.0
        || h > f64::from(i32::MAX)
    {
        return None;
    }
    Some([x as i32, y as i32, w as i32, h as i32])
}
