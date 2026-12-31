//! The window's controls over the app's titlebar: the macOS traffic lights, the Windows custom
//! frame and Rune's own frame on Linux (`App::titlebar`), and what they take of it
//! (`Cx::titlebar_inset`, `Cx::chrome_insets`, the caption buttons drawn over the view).
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

use winit::dpi::{LogicalSize, PhysicalSize};
use winit::window::Window;

use crate::runtime::RuntimeCore;
use crate::app::Chrome;
use crate::window::surface::Win;

#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub mod float_on_open;
#[doc(hidden)] pub mod full_screen;
#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub mod linux_wm_state;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod mac;
#[doc(hidden)] pub mod platform_sync;

#[doc(hidden)] pub use platform_sync::sync_platform_core;

/// Native titlebar behaviour the framework owns: traffic-light placement, drag regions and the
/// double-click action. Elsewhere only the portable parts apply.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn uses_drag_regions(chrome: Chrome, borderless: bool, panel: bool) -> bool {
    chrome.drag_regions && (borderless || chrome.full_size_content) && !panel
}

/// Places the traffic lights and returns `Cx::titlebar_inset`.
#[doc(hidden)] pub fn place_chrome(window: &Window, chrome: Chrome) -> f32 {
    #[cfg(target_os = "macos")]
    { place_chrome_for(window, chrome, mac::initial_full_screen_state(window)) }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, chrome);
        0.0
    }
}

#[cfg(target_os = "macos")]
fn place_chrome_for(window: &Window, chrome: Chrome, state: full_screen::State) -> f32 {
    if state.is_full_screen() {
        return 0.0;
    }
    if let Some(p) = chrome.traffic_lights {
        crate::platform::macos::traffic_lights::place(window, p);
    }
    mac::titlebar_inset(window, state)
}

/// The frame the window draws for the app's `chrome` and `titlebar` as the view `set` it
/// (`Cx::set_titlebar`, `Cx::titlebar_height`): on macOS a titlebar is a full-size content
/// view with the traffic lights where the titlebar or the app placed them, else in the band's
/// middle.
#[doc(hidden)] pub fn frame_chrome(chrome: Chrome, titlebar: Option<crate::Titlebar>, set: crate::titlebar::TitlebarSet) -> Chrome {
    #[cfg(target_os = "macos")]
    return titlebar.map(|t| set.over(t)).map_or(chrome, |t| t.mac_chrome(chrome));
    #[cfg(not(target_os = "macos"))]
    { let _ = (titlebar, set); chrome }
}

/// Places the traffic lights, refreshes platform window-manager state, and tells the runtime
/// what the window's controls take of the titlebar and which caption buttons to draw over it. A
/// change re-runs the view.
#[doc(hidden)] pub fn sync_chrome_core(rt: &mut RuntimeCore, w: &Win, chrome: Chrome, titlebar: Option<crate::Titlebar>) {
    let _ = sync_wm_state_core(rt, w);
    sync_chrome_with_wm_state(rt, w, chrome, titlebar);
}

/// Refreshes chrome insets and caption buttons from the window-manager state already stored in
/// `rt`, without issuing another X11 property query (used on X11 when `sync_wm_state_core` just
/// ran or when only the desktop button layout changed).
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn sync_chrome_without_wm_query(
    rt: &mut RuntimeCore,
    w: &Win,
    chrome: Chrome,
    titlebar: Option<crate::Titlebar>,
) {
    sync_chrome_with_wm_state(rt, w, chrome, titlebar);
}

#[doc(hidden)] pub fn sync_chrome_with_wm_state(rt: &mut RuntimeCore, w: &Win, chrome: Chrome, titlebar: Option<crate::Titlebar>) {
    #[cfg(target_os = "macos")]
    w.sync_full_screen();
    let full_screen = w.is_full_screen();
    let resolved = titlebar.map(|t| rt.titlebar_set().over(t));
    #[cfg(target_os = "macos")]
    if let Some(t) = resolved && (!full_screen || !t.has_controls()) {
        crate::platform::macos::traffic_lights::set_hidden(&w.window, !t.has_controls());
    }
    let frame = frame_chrome(chrome, titlebar, rt.titlebar_set());
    #[cfg(target_os = "macos")]
    let leading = place_chrome_for(&w.window, frame, w.full_screen_state());
    #[cfg(not(target_os = "macos"))]
    let leading = place_chrome(&w.window, frame);
    rt.set_titlebar_inset(leading);
    let wm = rt.window_manager_state();
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    let (policy, borderless) = rt.resize_edges_config();
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    let borderless = false;
    let caption = caption(w, resolved, borderless, wm);
    let scale = w.window.scale_factor() as f32;
    let height = resolved.filter(|_| custom_frame(w, borderless, wm.decoration_mode)).map_or(0.0, |t| t.height());
    // A system headerbar sits above the app's view, so the app's content needs zero chrome insets.
    let buttons = caption.filter(|c| !c.system_bar).map_or(0.0, |c| c.width(scale));
    // The traffic lights' room is on the right in a right-to-left app on macOS, as the caption
    // buttons' is on the left on Windows.
    let (left, right) = if lights_right(w) { (0.0, leading) } else { (leading, 0.0) };
    let (left, right) = if caption.is_some_and(|c| c.mirrored) { (left + buttons, right) } else { (left, right + buttons) };
    #[cfg(target_os = "macos")]
    let top = mac::full_screen_top_inset(&w.window, w.full_screen_state());
    #[cfg(not(target_os = "macos"))]
    let top = 0.0;
    rt.set_chrome_insets(crate::ChromeInsets::new(left, right, height).with_top(top));
    rt.set_caption(caption);
    rt.set_maximized(w.is_maximized());
    rt.set_full_screen(full_screen);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        let own_frame = linux_uses_own_frame(
            w.native.own_frame,
            w.native.forced_native_frame,
            is_wayland_window(&w.window),
            borderless,
            wm.decoration_mode,
        );
        let edges = server_resize_edges(w, wm.decoration_mode, policy, borderless, own_frame || caption.is_some());
        rt.set_server_resize_edges(edges);
    }
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    rt.set_window_menu_trigger(resolve_window_menu_trigger(false, None, cfg!(target_os = "windows") && caption.is_some()));
}

/// Reads platform window-manager state (decoration mode, tiled edges, allowed actions) and updates
/// `rt`, returning whether the view was dirtied. Wayland reads `xdg_toplevel` / `xdg-decoration`
/// configure state; X11 queries EWMH / `_GTK_EDGE_CONSTRAINTS` properties; macOS and Windows
/// honestly leave the state at its default unknown values. On Linux this also updates the titlebar
/// secondary-click window-menu trigger from the same state read.
#[doc(hidden)] pub fn sync_wm_state_core(rt: &mut RuntimeCore, w: &Win) -> bool {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        let wayland = is_wayland_window(&w.window);
        let state = if wayland {
            linux_wm_state::read_wayland(&w.window)
        } else {
            x11_wm_state(&w.window, rt.window_manager_state().decoration_mode)
        };
        rt.set_window_menu_trigger(resolve_window_menu_trigger(wayland, state.actions.window_menu, false));
        rt.sync_window_manager_state(state)
    }
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    {
        let _ = (rt, w);
        false
    }
}

/// The traffic lights sit at the window's right: a right-to-left app on macOS.
fn lights_right(w: &Win) -> bool {
    #[cfg(target_os = "macos")]
    return mac::traffic_lights_right(&w.window);
    #[cfg(not(target_os = "macos"))]
    { let _ = w; false }
}

/// Whether a Linux/BSD window mounts Rune's own frame (`ChromeInsets` height and caption):
/// always `false` for borderless windows, otherwise follows creation-time `own_frame` plus the
/// Wayland fallback when the compositor confirms `DecorationMode::Client`.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub const fn linux_uses_own_frame(
    own_frame: bool,
    forced_native: bool,
    is_wayland: bool,
    borderless: bool,
    decoration_mode: crate::DecorationMode,
) -> bool {
    !borderless
        && crate::titlebar::linux::effective_own_frame(
            own_frame,
            forced_native,
            is_wayland,
            decoration_mode,
        )
}

/// Whether Rune replaced the native title bar: macOS draws the app's titlebar under its
/// transparent one; Windows has the custom frame, and Linux draws Rune's own frame when
/// `titlebar::linux::choose_frame` opted into it or Wayland negotiated `DecorationMode::Client`.
fn custom_frame(w: &Win, borderless: bool, decoration_mode: crate::DecorationMode) -> bool {
    #[cfg(target_os = "windows")]
    { let _ = (borderless, decoration_mode); w.native.frame.is_some() }
    #[cfg(target_os = "macos")]
    { let _ = (w, borderless, decoration_mode); true }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        linux_uses_own_frame(
            w.native.own_frame,
            w.native.forced_native_frame,
            is_wayland_window(&w.window),
            borderless,
            decoration_mode,
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
    { let _ = (w, borderless, decoration_mode); false }
}

/// Builds a Linux own-frame caption from the window's titlebar, desktop button layout, live
/// window flags, and synced window-manager state (Wayland configure state or X11 EWMH properties).
#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub fn linux_caption(
    titlebar: crate::Titlebar,
    layout: crate::titlebar::linux::ButtonLayout,
    maximized: bool,
    full_screen: bool,
    resizable: bool,
    wm: crate::WindowManagerState,
) -> crate::titlebar::Caption {
    let tiled = wm.tiled_edges.unwrap_or_default();
    let window = crate::titlebar::linux::WindowState {
        maximized,
        full_screen,
        resizable,
        minimizable: wm.actions.minimize != Some(false),
        maximizable: resizable && wm.actions.maximize != Some(false),
        tiled: crate::titlebar::linux::Sides {
            top: tiled.top,
            right: tiled.right,
            bottom: tiled.bottom,
            left: tiled.left,
        },
    };
    let caption = crate::titlebar::Caption::own_frame(titlebar.height(), layout, window);
    crate::titlebar::Caption { hidden: caption.hidden || !titlebar.has_controls(), ..caption }
}

/// Builds Rune's compact 36 pt GPU system headerbar caption for a default Linux/Wayland window
/// without custom `App::titlebar` on a compositor without server-side decorations.
#[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub fn linux_system_caption(
    layout: crate::titlebar::linux::ButtonLayout,
    maximized: bool,
    full_screen: bool,
    resizable: bool,
    wm: crate::WindowManagerState,
) -> crate::titlebar::Caption {
    let tiled = wm.tiled_edges.unwrap_or_default();
    let window = crate::titlebar::linux::WindowState {
        maximized,
        full_screen,
        resizable,
        minimizable: wm.actions.minimize != Some(false),
        maximizable: resizable && wm.actions.maximize != Some(false),
        tiled: crate::titlebar::linux::Sides {
            top: tiled.top,
            right: tiled.right,
            bottom: tiled.bottom,
            left: tiled.left,
        },
    };
    crate::titlebar::Caption::system_headerbar(layout, window)
}

/// The caption buttons a custom frame draws for `titlebar` (or Rune's compact system headerbar
/// for default SSD-less Wayland windows); hidden in full screen or when `Titlebar::controls(false)`
/// is set.
#[doc(hidden)] pub fn caption(
    w: &Win,
    titlebar: Option<crate::Titlebar>,
    borderless: bool,
    wm: crate::WindowManagerState,
) -> Option<crate::titlebar::Caption> {
    #[cfg(target_os = "windows")]
    {
        let _ = (borderless, wm);
        w.native.frame.as_ref().map(|f| {
            if let Some(t) = titlebar {
                f.set_height(t.height());
                f.set_controls(t.has_controls());
            }
            f.caption(&w.window)
        })
    }
    // Rune's own frame: overlay buttons for `App::titlebar`, or Rune's 36 pt GPU system headerbar
    // for default SSD-less Wayland windows (never on borderless windows).
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        let wayland = is_wayland_window(&w.window);
        if !linux_uses_own_frame(
            w.native.own_frame,
            w.native.forced_native_frame,
            wayland,
            borderless,
            wm.decoration_mode,
        ) {
            return None;
        }
        #[cfg(all(target_os = "linux", not(feature = "dbus")))]
        crate::titlebar::linux::ensure_fallback_layout();
        let (layout, generation) = crate::titlebar::linux::desktop_layout_with_generation();
        w.native.desktop_layout_gen.set(generation);
        let (maximized, full_screen, resizable) = (w.is_maximized(), w.is_full_screen(), w.window.is_resizable());
        let mut wm = wm;
        if !can_maximize_window(resizable, w.window.enabled_buttons()) {
            wm.actions.maximize = Some(false);
        }
        let mut caption = match titlebar {
            Some(t) => linux_caption(t, layout, maximized, full_screen, resizable, wm),
            None => linux_system_caption(layout, maximized, full_screen, resizable, wm),
        };
        if caption.system_bar {
            caption.focused = w.window.has_focus();
        }
        let tiled = wm.tiled_edges.unwrap_or_default();
        let csd_alpha = wayland
            && crate::window::surface::corners::surface_has_csd_alpha(w.config.alpha_mode);
        caption.csd_radius = crate::titlebar::linux::system_csd_corner_radius(
            csd_alpha,
            maximized,
            full_screen,
            crate::titlebar::linux::Sides {
                top: tiled.top,
                right: tiled.right,
                bottom: tiled.bottom,
                left: tiled.left,
            },
        );
        Some(caption)
    }
    #[cfg(not(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
    { let _ = (w, titlebar, borderless, wm); None }
}

/// Interior resize bands for a Wayland `DecorationMode::Server` window.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn server_resize_edges(
    w: &Win,
    decoration_mode: crate::DecorationMode,
    policy: crate::ResizeEdges,
    borderless: bool,
    own_frame: bool,
) -> Option<crate::titlebar::linux::Sides> {
    let wayland = is_wayland_window(&w.window);
    let window = crate::titlebar::linux::WindowState {
        maximized: w.is_maximized(),
        full_screen: w.is_full_screen(),
        resizable: w.window.is_resizable(),
        minimizable: true,
        maximizable: true,
        tiled: crate::titlebar::linux::Sides::NONE,
    };
    crate::titlebar::linux::server_resize_edges(
        policy,
        wayland,
        decoration_mode,
        crate::titlebar::linux::no_grab_compositor(),
        borderless,
        own_frame,
        window,
    )
}

/// Which native target carries out a titlebar action. Adopted macOS panels drag the `NSPanel`
/// directly and ignore `DoubleClick` so no titlebar action can reach winit's hidden source
/// `NSWindow`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TitlebarTarget {
    DragPanel,
    DragWindow,
    DoubleClickWindow,
    Ignore,
}

/// Selects the native target for a titlebar action based on whether the window is backed by an
/// adopted macOS `NSPanel`.
#[doc(hidden)] pub fn titlebar_target(action: crate::runtime::TitlebarAction, panel: bool) -> TitlebarTarget {
    match (action, panel) {
        (crate::runtime::TitlebarAction::Drag, true) => TitlebarTarget::DragPanel,
        (crate::runtime::TitlebarAction::Drag, false) => TitlebarTarget::DragWindow,
        (crate::runtime::TitlebarAction::DoubleClick, true) => TitlebarTarget::Ignore,
        (crate::runtime::TitlebarAction::DoubleClick, false) => TitlebarTarget::DoubleClickWindow,
    }
}

/// A double click on a titlebar: AppKit's action on macOS, else maximize or restore, as the
/// maximize button would. Adopted macOS panels ignore it.
#[doc(hidden)] pub fn titlebar_double_click(window: &Window) {
    #[cfg(target_os = "macos")]
    mac::titlebar_double_click(window);
    #[cfg(not(target_os = "macos"))]
    {
        #[cfg(target_os = "windows")]
        if window.fullscreen().is_some() {
            return;
        }
        toggle_maximized(window);
    }
}

/// Whether a non-maximized window may be maximized: requires both `resizable` and
/// `WindowButtons::MAXIMIZE` (on Wayland, winit's `enabled_buttons()` always returns
/// `WindowButtons::all()`, so checking `is_resizable()` prevents fixed-size windows from
/// maximizing on double-click or programmatic toggle).
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[doc(hidden)] pub const fn can_maximize_window(
    resizable: bool,
    enabled_buttons: winit::window::WindowButtons,
) -> bool {
    resizable && enabled_buttons.contains(winit::window::WindowButtons::MAXIMIZE)
}

/// Maximizes the window, or restores it when it is maximized. A window without a maximize
/// button (one that isn't resizable) only restores. Adopted macOS panels ignore it.
#[doc(hidden)] pub fn toggle_maximized(window: &Window) {
    #[cfg(target_os = "macos")]
    mac::toggle_maximized(window);
    #[cfg(not(target_os = "macos"))]
    {
        let maximized = window.is_maximized();
        if maximized || can_maximize_window(window.is_resizable(), window.enabled_buttons()) {
            window.set_maximized(!maximized);
        }
    }
}

/// Shows a window that opens maximized or full screen that way (`App::maximized`,
/// `App::full_screen`): maximized first, so leaving full screen returns to it.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn open_as(window: &Window, open_as: crate::windows::OpenAs) {
    open_as_on(window, open_as, None);
}

/// Like [`open_as`], targeting `monitor` when entering borderless full screen.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn open_as_on(
    window: &Window,
    open_as: crate::windows::OpenAs,
    monitor: Option<winit::monitor::MonitorHandle>,
) {
    if open_as.maximizes() { window.set_maximized(true); }
    if open_as.full_screens() { window.set_fullscreen(Some(winit::window::Fullscreen::Borderless(monitor))); }
}

/// Sets the window's full-screen state (`true` for borderless full screen over its display,
/// `false` to exit). Adopted macOS panels ignore it.
#[doc(hidden)] pub fn set_full_screen(window: &Window, full_screen: bool) {
    #[cfg(target_os = "macos")]
    if crate::platform::macos::is_panel(window) { return; }
    window.set_fullscreen(full_screen.then_some(winit::window::Fullscreen::Borderless(None)));
}

/// Enters borderless full screen on `monitor` (or the current/compositor-chosen display when
/// `None`). Adopted macOS panels ignore it.
#[doc(hidden)] pub fn set_full_screen_on(window: &Window, monitor: Option<winit::monitor::MonitorHandle>) {
    #[cfg(target_os = "macos")]
    if crate::platform::macos::is_panel(window) { return; }
    window.set_fullscreen(Some(winit::window::Fullscreen::Borderless(monitor)));
}

/// The window menu, where a custom titlebar (at `at`, the click's point in window points, else
/// the pointer) or the keyboard opens it.
#[doc(hidden)] pub fn window_menu(window: &Window, menu: crate::runtime::WindowMenu, at: Option<(f32, f32)>) {
    #[cfg(target_os = "windows")]
    {
        let scale = window.scale_factor();
        let at = at.zip(window.inner_position().ok()).map(|((x, y), o)| (o.x + (f64::from(x) * scale).round() as i32, o.y + (f64::from(y) * scale).round() as i32));
        crate::platform::win32::window_menu(window, menu, at);
    }
    // Wayland: `xdg_toplevel.show_window_menu`, at the click or the window's top-left corner.
    // X11: `_GTK_SHOW_WINDOW_MENU` when the window manager advertises it, at the click, the
    // pointer, or the window's top-left corner.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        use crate::runtime::WindowMenu;
        if is_wayland_window(window) {
            let (x, y) = match menu { WindowMenu::Keyboard => (0.0, 0.0), WindowMenu::Pointer => at.unwrap_or((0.0, 0.0)) };
            window.show_window_menu(winit::dpi::LogicalPosition::new(f64::from(x.max(0.0)), f64::from(y.max(0.0))));
            return;
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        {
            use crate::platform::x11::window_menu::{At, show_window_menu};
            let scale = window.scale_factor();
            let at = match (menu, at) {
                (WindowMenu::Keyboard, _) => At::Window(0, 0),
                (WindowMenu::Pointer, Some((x, y))) => At::Window((f64::from(x) * scale).round() as i32, (f64::from(y) * scale).round() as i32),
                (WindowMenu::Pointer, None) => At::Pointer,
            };
            show_window_menu(window, at);
        }
    }
    #[cfg(not(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
    let _ = (window, menu, at);
}

/// Resolves the titlebar secondary-click window-menu trigger from platform capabilities:
/// Wayland opens on press (for `xdg_toplevel.show_window_menu`'s press serial) unless the
/// compositor explicitly reported `window_menu == Some(false)`; X11 opens on release when
/// `WindowActions::window_menu` is `Some(true)` (`_GTK_SHOW_WINDOW_MENU` in `_NET_SUPPORTED`,
/// after X11's implicit pointer grab ends); Windows custom frames open on release (`WM_NCRBUTTONUP`).
#[doc(hidden)] pub const fn resolve_window_menu_trigger(
    wayland: bool,
    wm_window_menu: Option<bool>,
    windows_caption: bool,
) -> crate::runtime::WindowMenuTrigger {
    if wayland {
        if matches!(wm_window_menu, Some(false)) {
            crate::runtime::WindowMenuTrigger::None
        } else {
            crate::runtime::WindowMenuTrigger::OnPress
        }
    } else if matches!(wm_window_menu, Some(true)) || windows_caption {
        crate::runtime::WindowMenuTrigger::OnRelease
    } else {
        crate::runtime::WindowMenuTrigger::None
    }
}

/// X11 EWMH/GTK window-manager state, or default unknown state when built without `x11`.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
fn x11_wm_state(window: &Window, previous: crate::DecorationMode) -> crate::WindowManagerState {
    crate::platform::x11::wm_state::read(window, previous)
}
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11")))]
fn x11_wm_state(_: &Window, _: crate::DecorationMode) -> crate::WindowManagerState {
    crate::WindowManagerState::default()
}

/// Whether the X11 window manager advertises `_GTK_SHOW_WINDOW_MENU` for `window`.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
fn x11_window_menu(window: &Window) -> bool { crate::platform::x11::window_menu::has_window_menu(window) }
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11")))]
fn x11_window_menu(_: &Window) -> bool { false }

/// Whether Alt+Space opens this window's window menu when no handler takes it: on Wayland every
/// toplevel can ask; on X11, when the window manager advertises `_GTK_SHOW_WINDOW_MENU`.
#[doc(hidden)] pub fn has_window_menu(window: &Window) -> bool {
    #[cfg(target_os = "windows")]
    return crate::platform::win32::has_window_menu(window);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return is_wayland_window(window) || x11_window_menu(window);
    #[cfg(not(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
    { let _ = window; false }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
fn is_wayland_window(window: &Window) -> bool {
    use winit::platform::wayland::WindowExtWayland;
    window.is_wayland()
}

/// Sizes the window's content to `size` points. Returns the applied physical size when the
/// platform resizes immediately without sending `WindowEvent::Resized` (Wayland).
#[cfg_attr(
    all(
        target_os = "macos",
        not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")),
    ),
    allow(dead_code)
)]
#[doc(hidden)] pub fn request_inner_size(window: &Window, size: (f32, f32)) -> Option<PhysicalSize<u32>> {
    #[cfg(target_os = "windows")]
    if crate::platform::win32::request_inner_size(window, size) { return None; }
    window.request_inner_size(LogicalSize::new(size.0, size.1))
}
