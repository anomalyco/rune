//! A Linux window's own frame for `App::titlebar`, where the Wayland compositor draws none or
//! where the app opts in with `Titlebar::own_frame(true)`.
//!
//! GNOME offers no server-side decorations (`xdg-decoration`), so winit would draw its own grey
//! bar above the app's titlebar. Rune takes that bar away instead (the window opens without
//! decorations), draws the caption buttons the desktop's button layout asks for
//! (`org.gnome.desktop.wm.preferences` `button-layout`, through the settings portal) over the
//! app's titlebar, and resizes the window from a band inside its edges (`caption::edges`). By
//! default a compositor that draws the frame itself (KDE, Sway, Hyprland, niri) keeps it, as X11
//! does; setting `Titlebar::own_frame(true)` suppresses native decorations and draws Rune's own
//! frame there too.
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
        Self { buttons: CaptionButton::ALL.map(Some), leading: false }
    }
}

impl ButtonLayout {
    /// GNOME's `button-layout`: the left side's buttons, a colon, the right side's, each a
    /// comma-separated list (`appmenu:close`, `close,minimize,maximize:`). Names that aren't
    /// caption buttons (`appmenu`, `icon`, `spacer`) are skipped, and so is a button's second
    /// mention. The buttons sit together on the side that holds close, else the side with more
    /// of them: a layout that splits them across both sides draws that side's only.
    pub(crate) fn parse(layout: &str) -> Self {
        let side = |names: &str| -> Vec<CaptionButton> {
            names.split(',').filter_map(|name| match name.trim() {
                "minimize" => Some(CaptionButton::Minimize),
                "maximize" => Some(CaptionButton::Maximize),
                "close" => Some(CaptionButton::Close),
                _ => None,
            }).collect()
        };
        let (left, right) = layout.split_once(':').map_or((side(layout), Vec::new()), |(l, r)| (side(l), side(r)));
        let close = |side: &[CaptionButton]| side.contains(&CaptionButton::Close);
        let leading = close(&left) || (!close(&right) && left.len() > right.len());
        // The left side reads from the window's edge inwards.
        let order: Vec<CaptionButton> = if leading { left.into_iter().rev().collect() } else { right };
        let mut buttons = [None; 3];
        let mut n = 0;
        for button in order {
            if !buttons.contains(&Some(button)) {
                buttons[n] = Some(button);
                n += 1;
            }
        }
        Self { buttons, leading }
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

/// The desktop's button layout, once the settings portal answered with one.
static DESKTOP: Mutex<Option<ButtonLayout>> = Mutex::new(None);
/// Incremented each time `set_desktop_layout` stores a different layout so X11 own-frame windows
/// can refresh their caption on paint without polling X11 properties.
static DESKTOP_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Notes the desktop's `button-layout`, as the settings portal read or signalled it. Returns
/// whether it is another layout than before: the windows then draw again.
#[cfg_attr(not(feature = "dbus"), allow(dead_code))]
pub(crate) fn set_desktop_layout(layout: &str) -> bool {
    let layout = Some(ButtonLayout::parse(layout));
    let mut desktop = DESKTOP.lock().unwrap_or_else(|e| e.into_inner());
    let changed = std::mem::replace(&mut *desktop, layout) != layout;
    if changed {
        DESKTOP_GENERATION.fetch_add(1, Ordering::Release);
    }
    changed
}

/// The current desktop button layout paired with its generation counter, read atomically under
/// the layout lock so callers never observe a newer generation with an older layout.
pub(crate) fn desktop_layout_with_generation() -> (ButtonLayout, u64) {
    let desktop = DESKTOP.lock().unwrap_or_else(|e| e.into_inner());
    let generation = DESKTOP_GENERATION.load(Ordering::Acquire);
    (desktop.unwrap_or_default(), generation)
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

/// Decides per window whether a Linux window with `titlebar` draws Rune's own frame instead of
/// the native one. Calls `probe_wayland_needs_frame` only when its answer can change the result
/// (`titlebar` is `Some`, `forced` is `None`, `titlebar.has_own_frame()` is `false`, and the
/// display is Wayland).
pub(crate) fn decide_own_frame(
    titlebar: Option<crate::Titlebar>,
    forced: Option<bool>,
    is_wayland: bool,
    probe_wayland_needs_frame: impl FnOnce() -> bool,
) -> bool {
    let Some(titlebar) = titlebar else { return false };
    if let Some(forced) = forced {
        return forced;
    }
    if titlebar.has_own_frame() {
        return true;
    }
    if !is_wayland {
        return false;
    }
    probe_wayland_needs_frame()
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

/// Whether a Linux window created with `titlebar` on `event_loop`'s display gets Rune's own frame:
/// - `RUNE_LINUX_FRAME=0` keeps the native/winit frame whatever the app asks.
/// - `RUNE_LINUX_FRAME=1` draws Rune's own frame on both Wayland and X11.
/// - `Titlebar::own_frame(true)` draws Rune's own frame on both Wayland and X11.
/// - Otherwise Wayland probes `zxdg_decoration_manager_v1` once per process (true when absent,
///   as on GNOME) and X11 keeps the native frame.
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
