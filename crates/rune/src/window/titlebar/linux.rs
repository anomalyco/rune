//! A Linux window's own GPU frame where the Wayland compositor draws no server-side decorations
//! (`zxdg_decoration_manager_v1` absent, such as GNOME) or where the app opts in with
//! `Titlebar::own_frame(true)`.
//!
//! - With `App::titlebar`, Rune suppresses native decorations, overlays the desktop's caption
//!   buttons (`org.freedesktop.appearance` `button-placement`, falling back to
//!   `org.gnome.desktop.wm.preferences` `button-layout` through the settings portal, or off-portal
//!   GSettings / GTK `settings.ini` / KDE `kwinrc`), and resizes from an interior edge band
//!   (`caption::edges`).
//! - Without `App::titlebar` (default system chrome on SSD-less Wayland), Rune renders its own
//!   compact `SYSTEM_HEADERBAR_HEIGHT` GPU headerbar strip with the window title, desktop
//!   `ButtonLayout` controls, interior resize bands, and `csd_corners` rounded bottom corners
//!   directly instead of pulling in `sctk-adwaita`.
//! - By default a compositor that draws the frame itself (KDE, Sway, Hyprland, niri) keeps it, as
//!   X11 does; setting `Titlebar::own_frame(true)` draws Rune's own frame there too.
//!
//! The parts that decide nothing about a live window are plain data, built on every platform so
//! the tests run on all of them.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::CaptionButton;

/// Points along the window's edges, inside it, that resize it.
pub(crate) const EDGE: f32 = 5.0;
/// Points from a corner, along either edge, that resize the window diagonally.
pub(crate) const CORNER: f32 = 16.0;
/// Height, in logical window points, of Rune's compact GPU system headerbar on Wayland
/// compositors without server-side decorations.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) const SYSTEM_HEADERBAR_HEIGHT: f32 = 36.0;
/// Bottom corner radius, in logical window points, of a floating Rune Linux GPU CSD window
/// (matching Adwaita's 10 pt corner arc; square when maximized, tiled, or full screen).
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) const SYSTEM_CORNER_RADIUS: f32 = 10.0;

/// The caption buttons the frame shows and the side they sit at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ButtonLayout {
    /// From the titlebar's middle towards the window's edge they sit at, as `Caption::buttons`
    /// lists them: a layout on the left is drawn mirrored (`Caption::mirrored`).
    pub buttons: [Option<CaptionButton>; 3],
    /// At the window's left (in an app that reads left to right).
    pub leading: bool,
}

impl Default for ButtonLayout {
    /// Minimize, maximize and close at the right, when the desktop doesn't say.
    fn default() -> Self {
        Self::DEFAULT
    }
}

fn parse_button_name(name: &str) -> Option<CaptionButton> {
    match name.trim() {
        "minimize" => Some(CaptionButton::Minimize),
        "maximize" => Some(CaptionButton::Maximize),
        "close" => Some(CaptionButton::Close),
        _ => None,
    }
}

fn button_index(button: CaptionButton) -> usize {
    match button {
        CaptionButton::Minimize => 0,
        CaptionButton::Maximize => 1,
        CaptionButton::Close => 2,
    }
}

impl ButtonLayout {
    /// Minimize, maximize and close at the right, when the desktop doesn't say.
    pub(crate) const DEFAULT: Self = Self {
        buttons: [
            Some(CaptionButton::Minimize),
            Some(CaptionButton::Maximize),
            Some(CaptionButton::Close),
        ],
        leading: false,
    };

    /// Builds a layout from leading (left in LTR) and trailing (right in LTR) button name lists,
    /// matching XDG `org.freedesktop.appearance` `button-placement` (`(asas)`) semantics: unknown
    /// names are skipped and duplicate buttons across both sides keep only their first mention.
    /// When buttons are split across both sides, the cluster sits on the side holding `close`,
    /// else the side with more buttons.
    pub(crate) fn from_sides<L, R>(leading_names: L, trailing_names: R) -> Self
    where
        L: IntoIterator,
        L::Item: AsRef<str>,
        R: IntoIterator,
        R::Item: AsRef<str>,
    {
        Self::from_button_sides(
            leading_names.into_iter().filter_map(|name| parse_button_name(name.as_ref())),
            trailing_names.into_iter().filter_map(|name| parse_button_name(name.as_ref())),
        )
    }

    fn from_button_sides(
        leading_buttons: impl IntoIterator<Item = CaptionButton>,
        trailing_buttons: impl IntoIterator<Item = CaptionButton>,
    ) -> Self {
        let mut seen = [false; 3];
        let mut left = Vec::with_capacity(3);
        for button in leading_buttons {
            let idx = button_index(button);
            if !seen[idx] {
                seen[idx] = true;
                left.push(button);
            }
        }
        let mut right = Vec::with_capacity(3);
        for button in trailing_buttons {
            let idx = button_index(button);
            if !seen[idx] {
                seen[idx] = true;
                right.push(button);
            }
        }
        let has_close = |side: &[CaptionButton]| side.contains(&CaptionButton::Close);
        let leading = has_close(&left) || (!has_close(&right) && left.len() > right.len());
        // The left side reads from the window's edge inwards.
        let order: Vec<CaptionButton> = if leading { left.into_iter().rev().collect() } else { right };
        let mut buttons = [None; 3];
        for (slot, button) in buttons.iter_mut().zip(order) {
            *slot = Some(button);
        }
        Self { buttons, leading }
    }

    /// GNOME/GTK's `button-layout` (`gtk-decoration-layout`): the left side's buttons, a colon,
    /// the right side's, each a comma-separated list (`appmenu:close`, `close,minimize,maximize:`).
    /// Names that aren't caption buttons (`appmenu`, `icon`, `spacer`) are skipped, and so is a
    /// button's second mention. Without a colon, all names are placed on the left side.
    pub(crate) fn parse(layout: &str) -> Self {
        match layout.split_once(':') {
            Some((left, right)) => Self::from_sides(left.split(','), right.split(',')),
            None => Self::from_sides(layout.split(','), std::iter::empty::<&str>()),
        }
    }
}

/// Sides of the window: the ones the compositor tiled, or the ones that resize it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sides {
    pub top: bool,
    pub right: bool,
    pub bottom: bool,
    pub left: bool,
}

impl Sides {
    pub(crate) const NONE: Sides = Sides { top: false, right: false, bottom: false, left: false };
    pub(crate) const ALL: Sides = Sides { top: true, right: true, bottom: true, left: true };

    pub(crate) fn any(self) -> bool {
        self.top || self.right || self.bottom || self.left
    }
}

/// What the frame's caption needs of its window (`Caption::own_frame`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowState {
    pub maximized: bool,
    pub full_screen: bool,
    pub resizable: bool,
    /// The compositor lets the window minimize and maximize (`Cx::window_actions`); one that
    /// doesn't say counts as yes.
    pub minimizable: bool,
    pub maximizable: bool,
    /// The sides tiled against a screen edge or another window (`Cx::tiled_edges`).
    pub tiled: Sides,
}

/// Authority rank of the cached desktop button layout so lower-priority sources never overwrite a
/// higher-priority answer: off-portal fallback < GNOME portal `button-layout` < standard XDG
/// portal `org.freedesktop.appearance` `button-placement`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(not(all(target_os = "linux", feature = "dbus")), allow(dead_code))]
pub(crate) enum LayoutSource {
    None = 0,
    Fallback = 1,
    PortalGnome = 2,
    PortalPlacement = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LayoutSlot {
    layout: Option<ButtonLayout>,
    source: LayoutSource,
}

impl LayoutSlot {
    const fn new() -> Self {
        Self { layout: None, source: LayoutSource::None }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn record(&mut self, layout: ButtonLayout, source: LayoutSource) -> bool {
        if source < self.source {
            return false;
        }
        let prev = self.layout.unwrap_or_default();
        self.source = source;
        self.layout = Some(layout);
        prev != layout
    }

    fn effective(self) -> ButtonLayout {
        self.layout.unwrap_or_default()
    }

    #[cfg_attr(not(all(target_os = "linux", feature = "dbus")), allow(dead_code))]
    fn has_portal(self) -> bool {
        self.source >= LayoutSource::PortalGnome
    }
}

/// The desktop's button layout, once the settings portal or off-portal fallback answered with one.
static DESKTOP: Mutex<LayoutSlot> = Mutex::new(LayoutSlot::new());
/// Incremented each time `record_desktop_layout` stores a different layout so X11 own-frame
/// windows can refresh their caption on paint without polling X11 properties.
static DESKTOP_GENERATION: AtomicU64 = AtomicU64::new(0);

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn record_desktop_layout(layout: ButtonLayout, source: LayoutSource) -> bool {
    let mut desktop = DESKTOP.lock().unwrap_or_else(|e| e.into_inner());
    let changed = desktop.record(layout, source);
    if changed {
        DESKTOP_GENERATION.fetch_add(1, Ordering::Release);
    }
    changed
}

/// Notes the desktop's GNOME portal `button-layout`. Ignored if the higher-priority XDG
/// `button-placement` key has already answered. Returns whether the effective layout changed.
#[cfg_attr(not(all(target_os = "linux", feature = "dbus")), allow(dead_code))]
pub(crate) fn set_desktop_layout(layout: &str) -> bool {
    record_desktop_layout(ButtonLayout::parse(layout), LayoutSource::PortalGnome)
}

/// Notes the desktop's XDG `org.freedesktop.appearance` `button-placement` layout. Supersedes
/// GNOME `button-layout` and off-portal fallback. Returns whether the effective layout changed.
#[cfg_attr(not(all(target_os = "linux", feature = "dbus")), allow(dead_code))]
pub(crate) fn set_desktop_layout_placement(layout: ButtonLayout) -> bool {
    record_desktop_layout(layout, LayoutSource::PortalPlacement)
}

/// Notes an off-portal fallback button layout (GSettings, GTK `settings.ini`, or KDE `kwinrc`).
/// Never overwrites an authoritative Settings portal answer. Returns whether the effective layout
/// changed.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn set_desktop_layout_fallback(layout: ButtonLayout) -> bool {
    record_desktop_layout(layout, LayoutSource::Fallback)
}

/// Whether either Settings portal button-layout key has answered.
#[cfg_attr(not(all(target_os = "linux", feature = "dbus")), allow(dead_code))]
pub(crate) fn has_portal_desktop_layout() -> bool {
    DESKTOP.lock().unwrap_or_else(|e| e.into_inner()).has_portal()
}

/// The current desktop button layout paired with its generation counter, read atomically under
/// the layout lock so callers never observe a newer generation with an older layout.
pub(crate) fn desktop_layout_with_generation() -> (ButtonLayout, u64) {
    let desktop = DESKTOP.lock().unwrap_or_else(|e| e.into_inner());
    let generation = DESKTOP_GENERATION.load(Ordering::Acquire);
    (desktop.effective(), generation)
}

/// Unwraps a string-array field (`as`) from an XDG `button-placement` D-Bus struct. Rejects
/// non-string arrays (including empty non-string arrays such as `au`).
#[cfg(all(target_os = "linux", feature = "dbus"))]
fn dbus_string_array<'a>(value: &'a zbus::zvariant::Value<'_>) -> Option<Vec<&'a str>> {
    use zbus::zvariant::{Signature, Value};
    let Value::Array(arr) = value else { return None };
    if arr.element_signature() != &Signature::Str {
        return None;
    }
    arr.inner()
        .iter()
        .map(|item| match item {
            Value::Str(s) => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

/// Unwraps an XDG `org.freedesktop.appearance` `button-placement` portal value (`(asas)`),
/// recursively stripping nested `v` variants (`Read` wraps twice, `ReadOne` once).
#[cfg(all(target_os = "linux", feature = "dbus"))]
pub(crate) fn parse_portal_button_placement(value: &zbus::zvariant::Value<'_>) -> Option<ButtonLayout> {
    use zbus::zvariant::Value;
    match value {
        Value::Structure(structure) => {
            let [left, right] = structure.fields() else { return None };
            let left = dbus_string_array(left)?;
            let right = dbus_string_array(right)?;
            Some(ButtonLayout::from_sides(left, right))
        }
        Value::Value(inner) => parse_portal_button_placement(inner),
        _ => None,
    }
}

/// Parses KDE KWin's `kwinrc` (`[org.kde.kdecoration2]` `ButtonsOnLeft` / `ButtonsOnRight`).
/// KWin uses single-letter codes (`I` = minimize, `A` = maximize, `X` = close; all other codes
/// such as `M`, `N`, `S`, `H`, `F`, `B`, `E`, `_` are skipped) and omits keys that remain at
/// their default (`ButtonsOnLeft=MSE`, `ButtonsOnRight=HIAX`). Returns `None` when neither key is
/// present under `[org.kde.kdecoration2]`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_kwinrc_button_layout(contents: &str) -> Option<ButtonLayout> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut in_section = false;
    let mut left = None;
    let mut right = None;
    for line in contents.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_section = section.trim() == "org.kde.kdecoration2";
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        match k.trim() {
            "ButtonsOnLeft" => left = Some(v.trim()),
            "ButtonsOnRight" => right = Some(v.trim()),
            _ => {}
        }
    }
    if left.is_none() && right.is_none() {
        return None;
    }
    fn decode(codes: &str) -> impl Iterator<Item = CaptionButton> + '_ {
        codes.chars().filter_map(|c| match c {
            'I' => Some(CaptionButton::Minimize),
            'A' => Some(CaptionButton::Maximize),
            'X' => Some(CaptionButton::Close),
            _ => None,
        })
    }
    Some(ButtonLayout::from_button_sides(
        decode(left.unwrap_or("")),
        decode(right.unwrap_or("HIAX")),
    ))
}

/// Parses GTK `settings.ini` (`gtk-4.0/settings.ini` or `gtk-3.0/settings.ini`), reading
/// `gtk-decoration-layout` under `[Settings]`. Returns `None` when the key is absent.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_gtk_settings_ini_button_layout(contents: &str) -> Option<ButtonLayout> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut in_settings = false;
    let mut raw = None;
    for line in contents.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_settings = section.trim().eq_ignore_ascii_case("Settings");
            continue;
        }
        if !in_settings {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        if k.trim().eq_ignore_ascii_case("gtk-decoration-layout") {
            raw = Some(v.trim().trim_matches(['\'', '"']));
        }
    }
    raw.map(ButtonLayout::parse)
}

/// Orders off-portal button-layout fallback sources so KDE does not misread an installed GNOME
/// schema's default (`appmenu:close`) as removing minimize/maximize, while non-KDE desktops prefer
/// GSettings, then GTK `settings.ini`, then `kwinrc`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn resolve_button_layout_fallback(
    is_kde: bool,
    kwinrc: impl FnOnce() -> Option<ButtonLayout>,
    gsettings: impl FnOnce() -> Option<ButtonLayout>,
    gtk_ini: impl FnOnce() -> Option<ButtonLayout>,
) -> Option<ButtonLayout> {
    if is_kde {
        kwinrc().or_else(gtk_ini)
    } else {
        gsettings().or_else(gtk_ini).or_else(kwinrc)
    }
}

#[cfg(target_os = "linux")]
fn xdg_config_dir() -> Option<std::path::PathBuf> {
    rune_core::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            rune_core::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| std::path::PathBuf::from(h).join(".config"))
        })
}

#[cfg(target_os = "linux")]
fn read_kwinrc_button_layout() -> Option<ButtonLayout> {
    let contents = std::fs::read_to_string(xdg_config_dir()?.join("kwinrc")).ok()?;
    parse_kwinrc_button_layout(&contents)
}

#[cfg(target_os = "linux")]
fn read_gtk_settings_ini_button_layout() -> Option<ButtonLayout> {
    let config = xdg_config_dir()?;
    for dir in ["gtk-4.0", "gtk-3.0"] {
        if let Ok(contents) = std::fs::read_to_string(config.join(dir).join("settings.ini"))
            && let Some(layout) = parse_gtk_settings_ini_button_layout(&contents)
        {
            return Some(layout);
        }
    }
    None
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn gnome_wm_button_layout() -> Option<String> {
    use std::ffi::{CStr, c_char, c_void};
    // SAFETY: `g_settings_get_string` and `g_free` match GIO/GLib's C ABI; `g_free` is resolved
    // before allocation so every non-null returned pointer is freed after copying into Rust.
    unsafe {
        crate::platform::preferences::with_gsettings(
            c"org.gnome.desktop.wm.preferences",
            c"button-layout",
            |gio, settings, key_ptr| {
                let get = gio
                    .get::<unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char>(
                        b"g_settings_get_string\0",
                    )
                    .ok()?;
                let free = gio.get::<unsafe extern "C" fn(*mut c_void)>(b"g_free\0").ok()?;
                let raw = get(settings, key_ptr);
                if raw.is_null() {
                    return None;
                }
                let value = CStr::from_ptr(raw).to_str().ok().map(str::to_owned);
                free(raw.cast());
                value
            },
        )
    }
}

/// Off-UI-thread fallback button-layout read for Linux desktops whose XDG Settings portal answers
/// neither `org.freedesktop.appearance` `button-placement` nor `org.gnome.desktop.wm.preferences`
/// `button-layout`, or builds without the `dbus` feature. Never spawns a subprocess.
#[cfg(target_os = "linux")]
pub(crate) fn read_button_layout_fallback() -> Option<ButtonLayout> {
    if crate::platform::preferences::left_to_app() {
        return None;
    }
    resolve_button_layout_fallback(
        crate::platform::preferences::is_kde_desktop(),
        read_kwinrc_button_layout,
        || gnome_wm_button_layout().as_deref().map(ButtonLayout::parse),
        read_gtk_settings_ini_button_layout,
    )
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
static CACHED_FALLBACK_LAYOUT: crate::platform::preferences::CachedPref<ButtonLayout> =
    crate::platform::preferences::CachedPref::new(ButtonLayout::DEFAULT);

/// Starts the one-shot off-UI-thread fallback button-layout read on Linux builds without `dbus`,
/// waiting at most `FIRST_ANSWER` (100 ms) so launch does not stall, and redrawing open windows if
/// a non-default layout arrives later.
#[cfg(all(target_os = "linux", not(feature = "dbus")))]
pub(crate) fn ensure_fallback_layout() {
    CACHED_FALLBACK_LAYOUT.get_or_init_with(
        "rune-button-layout",
        crate::platform::preferences::CachedPref::<ButtonLayout>::FIRST_ANSWER,
        || match read_button_layout_fallback() {
            Some(layout) => {
                set_desktop_layout_fallback(layout);
                layout
            }
            None => ButtonLayout::DEFAULT,
        },
        crate::platform::preferences::redraw_fallback_windows,
    );
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
pub(crate) fn fallback_late_changed() -> bool {
    CACHED_FALLBACK_LAYOUT.late_changed()
}

/// Monotonic generation bumped whenever `set_desktop_layout` changes the stored layout.
#[cfg_attr(not(any(test, x11)), allow(dead_code))]
pub(crate) fn desktop_layout_generation() -> u64 {
    DESKTOP_GENERATION.load(Ordering::Acquire)
}

/// What `RUNE_LINUX_FRAME` asks for: `0` keeps the native/winit frame whatever the app asks,
/// `1` draws Rune's own frame under any Wayland compositor or X11; anything else leaves it to
/// `Titlebar::own_frame` and what the Wayland compositor offers.
pub(crate) fn forced(value: Option<&str>) -> Option<bool> {
    match value {
        Some("0") => Some(false),
        Some("1") => Some(true),
        _ => None,
    }
}

/// Decides per window whether a Linux window draws Rune's own GPU frame instead of native
/// decorations. Calls `probe_wayland_needs_frame` only when its answer can change the result
/// (`forced` is `None`, `titlebar` does not set `own_frame(true)`, and the display is Wayland).
///
/// - With `titlebar: Some(_)`, draws overlay caption buttons + resize edges over the app's bar.
/// - With `titlebar: None` on SSD-less Wayland (or `RUNE_LINUX_FRAME=1`), suppresses winit's
///   fallback decorations so Rune draws its compact GPU system headerbar (unless borderless,
///   which `window::chrome` and `window::surface::corners` keep chrome-free).
pub(crate) fn decide_own_frame(
    titlebar: Option<crate::Titlebar>,
    forced: Option<bool>,
    is_wayland: bool,
    probe_wayland_needs_frame: impl FnOnce() -> bool,
) -> bool {
    if let Some(forced) = forced {
        return forced;
    }
    if titlebar.is_some_and(|t| t.has_own_frame()) {
        return true;
    }
    if !is_wayland {
        return false;
    }
    probe_wayland_needs_frame()
}

/// Logical bottom corner radius (in window points) for Rune's Linux GPU system CSD frame:
/// `SYSTEM_CORNER_RADIUS` while the window floats, and `0.0` when maximized, full screen, or
/// tiled on any edge.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn system_csd_corner_radius(
    system_csd: bool,
    maximized: bool,
    full_screen: bool,
    tiled: Sides,
) -> f32 {
    if system_csd && !maximized && !full_screen && !tiled.any() {
        SYSTEM_CORNER_RADIUS
    } else {
        0.0
    }
}

/// Probes once per process whether the Wayland compositor lacks `zxdg_decoration_manager_v1`.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[allow(unsafe_code)]
fn wayland_needs_own_frame(display: raw_window_handle::WaylandDisplayHandle) -> bool {
    use wayland_backend::client::Backend;
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::{Connection, Dispatch, QueueHandle};

    struct Probe;
    impl Dispatch<WlRegistry, GlobalListContents> for Probe {
        fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }

    static WAYLAND_NEEDS_OWN_FRAME: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WAYLAND_NEEDS_OWN_FRAME.get_or_init(|| {
        // SAFETY: winit owns this `wl_display` and keeps it alive for the event loop, which
        // outlives every window; a foreign backend never closes it.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let Ok((globals, _queue)) = registry_queue_init::<Probe>(&Connection::from_backend(backend)) else { return false };
        !globals.contents().with_list(|list| list.iter().any(|global| global.interface == "zxdg_decoration_manager_v1"))
    })
}

/// Whether a Wayland window uses Rune's GPU system CSD frame (no custom `App::titlebar` and
/// not borderless), so its surface keeps alpha for `csd_corners` rounded bottom corners.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn wayland_uses_system_csd(
    window: &winit::window::Window,
    titlebar: Option<crate::Titlebar>,
    borderless: bool,
) -> bool {
    if borderless || titlebar.is_some() {
        return false;
    }
    use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
    let Some(RawDisplayHandle::Wayland(w)) = window.display_handle().ok().map(|d| d.as_raw()) else {
        return false;
    };
    let forced = forced(crate::env::var("RUNE_LINUX_FRAME").as_deref());
    decide_own_frame(None, forced, true, || wayland_needs_own_frame(w))
}

/// Whether a Linux window created with `titlebar` on `event_loop`'s display gets Rune's own frame:
/// - `RUNE_LINUX_FRAME=0` keeps the native/winit frame whatever the app asks.
/// - `RUNE_LINUX_FRAME=1` draws Rune's own frame on both Wayland and X11.
/// - `Titlebar::own_frame(true)` draws Rune's own frame on both Wayland and X11.
/// - Otherwise Wayland probes `zxdg_decoration_manager_v1` once per process (true when absent,
///   as on GNOME — both for `App::titlebar` overlays and default system CSD headerbars) and X11
///   keeps the native frame.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn choose(
    event_loop: &winit::event_loop::ActiveEventLoop,
    titlebar: Option<crate::Titlebar>,
) -> bool {
    use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};

    let display = event_loop.display_handle().ok().map(|d| d.as_raw());
    let (supported_display, wayland_display) = match display {
        Some(RawDisplayHandle::Wayland(w)) => (true, Some(w)),
        Some(RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_)) => (true, None),
        _ => (false, None),
    };
    if !supported_display {
        return false;
    }
    let forced = forced(crate::env::var("RUNE_LINUX_FRAME").as_deref());
    decide_own_frame(titlebar, forced, wayland_display.is_some(), || {
        wayland_display.is_some_and(wayland_needs_own_frame)
    })
}

/// Whether the Wayland compositor draws server-side decorations without exterior grab borders
/// (currently niri, detected from a non-empty `NIRI_SOCKET` or a `niri` entry in
/// colon-separated `XDG_CURRENT_DESKTOP`, matched ASCII case-insensitively).
pub(crate) fn is_no_grab_compositor(
    niri_socket: Option<&str>,
    xdg_current_desktop: Option<&str>,
) -> bool {
    if niri_socket.is_some_and(|s| !s.trim().is_empty()) {
        return true;
    }
    xdg_current_desktop.is_some_and(|desktop| {
        desktop
            .split(':')
            .any(|entry| entry.trim().eq_ignore_ascii_case("niri"))
    })
}

/// Whether this session's Wayland compositor has no exterior grab borders in
/// `DecorationMode::Server`, cached once from `NIRI_SOCKET` and `XDG_CURRENT_DESKTOP`.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn no_grab_compositor() -> bool {
    static DETECTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DETECTED.get_or_init(|| {
        is_no_grab_compositor(
            crate::env::var("NIRI_SOCKET").as_deref(),
            crate::env::var("XDG_CURRENT_DESKTOP").as_deref(),
        )
    })
}

/// Interior resize bands for a Wayland `DecorationMode::Server` window:
///
/// - `None`: this window does not use Rune's server-decoration resize-band frame (non-Wayland,
///   non-server decoration mode, borderless, Rune's own CSD frame, `ResizeEdges::Never`, or
///   `ResizeEdges::Auto` on a compositor with outer grab handles such as KWin or labwc).
/// - `Some(Sides::ALL)`: add interior resize bands on all four sides (including tiled sides,
///   since tiling compositors such as niri accept `xdg_toplevel.resize` on tiled windows).
/// - `Some(Sides::NONE)`: keep the `FRAME_KEY` wrapper so view paths stay stable across
///   full-screen and maximize transitions, while suppressing bands when full screen, maximized,
///   or non-resizable.
pub(crate) fn server_resize_edges(
    policy: crate::ResizeEdges,
    wayland: bool,
    decoration_mode: crate::DecorationMode,
    no_grab_compositor: bool,
    borderless: bool,
    own_frame: bool,
    window: WindowState,
) -> Option<Sides> {
    if !wayland || borderless || own_frame || decoration_mode != crate::DecorationMode::Server {
        return None;
    }
    let enabled = match policy {
        crate::ResizeEdges::Auto => no_grab_compositor,
        crate::ResizeEdges::Always => true,
        crate::ResizeEdges::Never => false,
    };
    if !enabled {
        return None;
    }
    let active = window.resizable && !window.maximized && !window.full_screen;
    Some(if active { Sides::ALL } else { Sides::NONE })
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
