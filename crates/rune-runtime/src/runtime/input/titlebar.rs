//! Presses that move or zoom the window: `.window_drag()` regions, and the titlebar band
//! AppKit drags itself when the app leaves window dragging to it. Also the window's chrome
//! over a custom titlebar (`App::titlebar`): its insets, the Windows caption buttons and the
//! window menu.
use super::*;

#[doc(hidden)] pub mod chrome;
#[doc(hidden)] pub mod press;

#[doc(hidden)] pub use press::{DEFER_MOUSE_DRAG, Event, Request, TitlebarPress, step};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use press::{DRAG_THRESHOLD, Pair};

#[derive(Default)]
#[doc(hidden)] pub struct Titlebar {
    /// What the press just delivered asks the shell to do, for `take_titlebar_action`.
    #[doc(hidden)] pub action: Option<TitlebarAction>,
    /// Window resize edge requested by the press just delivered, for `take_resize_action`.
    #[doc(hidden)] pub resize: Option<crate::ResizeEdge>,
    /// The press in flight (`step`).
    #[doc(hidden)] pub press: TitlebarPress,
    /// Test-only override for [`DEFER_MOUSE_DRAG`] so every platform can drive both deferred
    /// (Linux) and immediate (macOS/Windows) modes through `Runtime`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub defer_drag_override: Option<bool>,
    /// Window points from the top that AppKit drags natively, over the content (0 elsewhere).
    native_band: f32,
    /// The window menu the shell opens next.
    window_menu: Option<WindowMenu>,
    /// Whether and when a secondary click on a bare `.window_drag()` region opens the window menu.
    window_menu_trigger: WindowMenuTrigger,
    /// What `Cx::chrome_insets` reports.
    #[doc(hidden)] pub insets: crate::ChromeInsets,
    /// The Windows caption buttons the view gets drawn over it, with their state.
    #[doc(hidden)] pub caption: Option<crate::titlebar::Caption>,
    /// Configured Wayland `DecorationMode::Server` interior resize-edge policy.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub resize_edges_policy: crate::ResizeEdges,
    /// Whether the host window was configured `WindowOptions { borderless: true, .. }`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub resize_edges_borderless: bool,
    /// Interior resize bands drawn over the view for Wayland `DecorationMode::Server`.
    #[doc(hidden)] pub server_resize_edges: Option<crate::titlebar::linux::Sides>,
    /// `Tx::toggle_maximized`, for the shell.
    #[doc(hidden)] pub toggle_maximized: bool,
    /// `Tx::toggle_full_screen` and `Tx::set_full_screen`, for the shell; last call wins.
    #[doc(hidden)] pub full_screen: Option<crate::el::FullScreenRequest>,
    /// `Cx::set_titlebar` and `Cx::titlebar_height`, as the last view set them, and whether the
    /// shell has yet to see them.
    #[doc(hidden)] pub set: crate::titlebar::TitlebarSet,
    set_changed: bool,
    /// What a run without a window draws for `App::titlebar` (`headless_chrome`), so a new
    /// `Cx::set_titlebar` or `Cx::titlebar_height` draws again.
    headless: Option<(crate::app::Chrome, crate::Titlebar)>,
    /// The resolved macOS chrome last computed by `headless_chrome`, kept current when
    /// `set_titlebar` runs so headless `--chrome` overlays and overlap checks follow it.
    #[doc(hidden)] pub headless_chrome: crate::app::Chrome,
}

/// One entry in the committed bare `.window_drag()` / `.window_drag_only()` hit-test region, in
/// top-to-bottom paint order and window points `[x0, y0, x1, y1]`: the first rect containing a
/// point decides whether Windows answers `HTCAPTION` (`drag == true`) or `HTCLIENT`
/// (`drag == false`), and whether a double-click on that `HTCAPTION` region zooms (`double_click`).
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct DragHit {
    pub rect: [f32; 4],
    pub drag: bool,
    pub double_click: bool,
}

/// What a window point hits in the committed bare drag hit-test list.
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DragHitKind {
    /// Client area (`HTCLIENT`).
    Client,
    /// Bare drag region (`HTCAPTION`); `double_click` is `true` for `El::window_drag` and
    /// `false` for `El::window_drag_only`.
    Caption { double_click: bool },
}

/// What window point `(x, y)` hits in `hits` (top-to-bottom).
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn drag_hit_at(hits: &[DragHit], x: f32, y: f32) -> DragHitKind {
    for hit in hits {
        let r = hit.rect;
        if x >= r[0] && y >= r[1] && x < r[2] && y < r[3] {
            return if hit.drag {
                DragHitKind::Caption { double_click: hit.double_click }
            } else {
                DragHitKind::Client
            };
        }
    }
    DragHitKind::Client
}

/// The window menu (Restore, Move, Size, Minimize, Maximize, Close) a custom titlebar opens
/// where the native title bar would.
#[cfg_attr(not(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WindowMenu {
    /// At the pointer: a secondary click on a bare `.window_drag()` region.
    Pointer,
    /// Under the window's top-left corner, from the keyboard: Alt+Space no handler took.
    Keyboard,
}

/// Whether and when a secondary click on a bare `.window_drag()` region opens the OS/WM
/// window menu.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum WindowMenuTrigger {
    /// This window has no titlebar window menu.
    #[default]
    None,
    /// Open on secondary press (Wayland: `xdg_toplevel.show_window_menu` needs the press
    /// serial while winit's `latest_button_serial()` still holds it).
    OnPress,
    /// Open on secondary release (Windows custom frame: `WM_NCRBUTTONUP`; X11: after the X
    /// server releases winit's implicit button-press pointer grab).
    OnRelease,
}

impl Titlebar {
    /// Whether mouse presses on bare `.window_drag()` regions defer [`TitlebarAction::Drag`]
    /// until motion crosses [`press::DRAG_THRESHOLD`].
    #[doc(hidden)] pub fn defer_mouse_drag(&self) -> bool {
        #[cfg(any(test, feature = "test-helpers"))]
        if let Some(defer) = self.defer_drag_override {
            return defer;
        }
        DEFER_MOUSE_DRAG
    }

    /// A press on a `.window_drag()` or `.window_drag_only()` region: drag (at once or after
    /// [`press::DRAG_THRESHOLD`] when `defer`), or the double-click action on its second press
    /// when `double_click` is true.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn press_region(
        &mut self,
        now: f64,
        x: f32,
        y: f32,
        interval: f64,
        defer: bool,
        touch: bool,
        double_click: bool,
    ) {
        self.act(Event::Region { now, point: (x, y), interval, defer, touch, double_click });
    }

    /// Pointer motion while a deferred bare `.window_drag()` press may be held.
    #[doc(hidden)] pub fn move_pointer(&mut self, x: f32, y: f32) {
        self.act(Event::Move { point: (x, y) });
    }

    /// Primary button release, ending a held deferred drag wait while keeping its press armed
    /// for a double-click.
    #[doc(hidden)] pub fn release_primary(&mut self) {
        self.act(Event::Release);
    }

    /// The pointer left the window: ends any held deferred drag wait without disarming the pair,
    /// so a leave/enter sequence with no release still pairs a second press within time and slop.
    #[doc(hidden)] pub fn leave(&mut self) {
        self.act(Event::Leave);
    }

    /// A primary press landed on a non-drag element: cancels any held deferred press.
    #[doc(hidden)] pub fn other_press(&mut self) {
        self.act(Event::OtherPress);
    }

    /// A press on a `.window_resize(edge)` region: start an interactive resize from `edge`.
    #[doc(hidden)] pub fn press_resize(&mut self, edge: crate::ResizeEdge) {
        self.act(Event::Resize { edge });
    }

    /// Whether window y-coordinate `y` lies inside the native titlebar drag/zoom band.
    #[inline]
    #[doc(hidden)] pub fn in_native_band(&self, y: f32) -> bool {
        y < self.native_band
    }

    /// A press that hit nothing. In the native band AppKit moves the window itself but doesn't
    /// see the double click over the content view, so the second press asks for it here.
    #[doc(hidden)] pub fn press_empty(&mut self, now: f64, x: f32, y: f32, interval: f64, touch: bool) {
        let band = self.in_native_band(y);
        self.act(Event::Empty { now, point: (x, y), interval, band, touch });
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.act(Event::Clear);
    }

    /// Steps the press and hands its request to the host, where the shell takes it in that press.
    #[doc(hidden)] pub fn act(&mut self, event: Event) {
        for request in step(&mut self.press, event) {
            match request {
                Request::Action(action) => {
                    self.action = Some(action);
                    self.resize = None;
                }
                Request::Resize(edge) => {
                    self.resize = Some(edge);
                    self.action = None;
                }
                Request::Menu => self.window_menu = Some(WindowMenu::Pointer),
            }
        }
    }
}

impl RuntimeCore {
    /// The titlebar band, in window points from the top, that the system drags natively while
    /// the content view fills it (macOS full-size content without drag regions). Empty presses
    /// there take the titlebar double-click action. 0, the default, leaves them alone.
    pub fn set_native_titlebar_band(&mut self, points: f32) {
        self.host.titlebar.native_band = points;
    }

    /// Test-only override for deferred mouse window dragging on bare `.window_drag()` regions.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn set_defer_titlebar_drag(&mut self, defer: bool) {
        self.host.titlebar.defer_drag_override = Some(defer);
    }

    /// A window drag or titlebar double-click requested by the press or pointer motion just
    /// delivered. The shell must act on it before returning from that input event.
    pub fn take_titlebar_action(&mut self) -> Option<TitlebarAction> {
        self.host.titlebar.action.take()
    }

    /// Marks a synchronous titlebar double-click toggle as in flight.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn begin_titlebar_toggle(&mut self) {
        self.host.titlebar.act(Event::ToggleStart);
    }

    /// Marks the titlebar double-click toggle as completed at runtime clock time `until`; presses
    /// whose native event timestamp is strictly earlier than `until` are dropped.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn end_titlebar_toggle(&mut self, until: f64) {
        self.host.titlebar.act(Event::ToggleEnd { until });
    }

    /// Runs `perform` for a titlebar `action`, bracketing `TitlebarAction::DoubleClick` with
    /// `begin_titlebar_toggle` / `end_titlebar_toggle` so clicks whose native timestamps precede
    /// the end of a blocking toggle (macOS `NSWindow::zoom:`) are dropped.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn run_titlebar_action_with(
        &mut self,
        action: TitlebarAction,
        perform: impl FnOnce(TitlebarAction),
    ) {
        let toggling = action == TitlebarAction::DoubleClick;
        if toggling {
            self.begin_titlebar_toggle();
        }
        perform(action);
        if toggling {
            let until = self.now_clock();
            self.end_titlebar_toggle(until);
        }
    }

    /// A window resize edge requested by the press just delivered on an
    /// [`El::window_resize`](crate::El::window_resize) region. The shell must act on it before
    /// returning from that press event.
    pub fn take_resize_action(&mut self) -> Option<crate::ResizeEdge> {
        self.host.titlebar.resize.take()
    }

    /// Effective trigger for a bare `.window_drag()` secondary click: explicit host capability,
    /// falling back to release when a Windows caption is installed directly (e.g. headless tests).
    fn window_menu_trigger(&self) -> WindowMenuTrigger {
        match self.host.titlebar.window_menu_trigger {
            WindowMenuTrigger::None if self.host.titlebar.caption.is_some_and(|c| c.layout.is_none()) => WindowMenuTrigger::OnRelease,
            trigger => trigger,
        }
    }

    /// Notes whether a secondary press at (x, y) landed on a bare `.window_drag()` region of a
    /// window that can show a window menu, opening it on press (Wayland) or arming it for release
    /// (Windows, X11).
    #[doc(hidden)] pub fn secondary_region_down(&mut self, x: f32, y: f32, captured: bool) {
        let trigger = if !captured
            && self.primary_target(x, y).is_some_and(|t| self.bare_drag_region(t))
        {
            self.window_menu_trigger()
        } else {
            WindowMenuTrigger::None
        };
        self.host.titlebar.act(Event::SecondaryDown { trigger });
    }

    /// A secondary release that ends the press `secondary_region_down` noted on a drag region
    /// asks the shell for the window menu.
    #[doc(hidden)] pub fn secondary_region_up(&mut self, x: f32, y: f32) {
        // A release with no press on a region has nothing to ask for, as `take` returned false.
        if !self.host.titlebar.press.secondary_armed() { return; }
        let region = self.primary_target(x, y).is_some_and(|t| self.bare_drag_region(t));
        self.host.titlebar.act(Event::SecondaryUp { region });
    }

    /// A `.window_drag()`, `.window_drag_only()`, or `.window_drag_thresholded()` element with
    /// nothing of its own to do with a press: a press there moves the window, and a secondary
    /// click opens the window menu.
    #[doc(hidden)] pub fn bare_drag_region(&self, t: usize) -> bool {
        let n = &self.tree.nodes[t];
        n.window_drag().is_drag() && n.handlers.on_press.is_none() && n.handlers.on_double_press.is_none() && n.handlers.on_drag.is_none()
            && n.handlers.drag_out.is_none() && self.textbox_input(t).is_none()
    }

    /// A `.window_resize(edge)` element with nothing of its own to do with a press: a press
    /// there starts an interactive OS/compositor window resize from `edge`, and hover shows the
    /// matching resize cursor unless overridden.
    #[doc(hidden)] pub fn bare_resize_edge(&self, t: usize) -> Option<crate::ResizeEdge> {
        let n = &self.tree.nodes[t];
        let crate::el::WindowDrag::Resize(edge) = n.window_drag() else { return None };
        (n.handlers.on_press.is_none()
            && n.handlers.on_double_press.is_none()
            && n.handlers.on_drag.is_none()
            && n.handlers.drag_out.is_none()
            && self.textbox_input(t).is_none())
            .then_some(edge)
    }

    /// Number of committed view/layout passes so far.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn commit_generation(&self) -> u64 {
        self.commit.commits
    }

    /// A `.window_drag()` or `.window_drag_only()` element that Windows may answer `HTCAPTION` for
    /// directly: bare as [`Self::bare_drag_region`] defines it, not `El::window_drag_thresholded`,
    /// and with no secondary, middle, hover, pointer-move or gesture handler of its own that needs
    /// client messages over it.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn win32_bare_drag_region(&self, t: usize) -> bool {
        let n = &self.tree.nodes[t];
        self.bare_drag_region(t)
            && n.window_drag() != crate::el::WindowDrag::Thresholded
            && n.handlers.on_secondary_press.is_none()
            && n.handlers.on_middle_press.is_none()
            && n.handlers.on_hover.is_none()
            && n.handlers.on_hover_change.is_none()
            && n.handlers.on_pointer_move.is_none()
            && n.handlers.gestures.is_none()
    }

    /// Committed bare `.window_drag()` hit-test region in top-to-bottom paint order and window
    /// points, keeping only modal-exempt chrome active while a whole-window modal is open (and
    /// empty when no bare drag region is eligible).
    ///
    /// Keeps only hits overlapping the union bounds of bare drag regions (from the bottommost bare
    /// drag region upward), plus any non-drag tooltip regions above them, so Windows'
    /// `WM_NCHITTEST` stays bounded to controls over the titlebar and keeps interactive children,
    /// selectable text, `.no_window_drag()` elements, overlays and tooltips in `HTCLIENT`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn window_drag_hits(&self) -> Vec<DragHit> {
        let exempt_only = self.has_window_modal();
        if exempt_only && !self.has_modal_exempt() { return Vec::new(); }
        let help = self.hit.help_hits();
        let init = ([f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY], None::<usize>, help.len(), Vec::new());
        let (_, _, _, out) = self.visit_window_drag_source_hits(
            init,
            |(bounds, min_idx, _, _), idx, id, r| {
                let Some(&i) = self.tree.node_index.get(&id) else { return };
                if self.subtree_exiting(i) || !self.allowed(i) || !self.win32_bare_drag_region(i) || (exempt_only && !self.is_modal_exempt(i)) { return; }
                let rect = self.to_window(self.hit_screen_rect(id, r));
                if rect[2] <= rect[0] || rect[3] <= rect[1] { return; }
                min_idx.get_or_insert(idx);
                bounds[0] = bounds[0].min(rect[0]);
                bounds[1] = bounds[1].min(rect[1]);
                bounds[2] = bounds[2].max(rect[2]);
                bounds[3] = bounds[3].max(rect[3]);
            },
            |(_, min_idx, _, _), _| *min_idx,
            |(bounds, _, hi, out), idx, id, r| {
                let overlaps = |rect: [f32; 4]| rect[0] < bounds[2] && rect[2] > bounds[0] && rect[1] < bounds[3] && rect[3] > bounds[1];
                while *hi > 0 && help[*hi - 1].2 > idx {
                    *hi -= 1;
                    let (hid, hr, _, link) = help[*hi];
                    let Some(&j) = self.tree.node_index.get(&hid) else { continue };
                    if self.subtree_exiting(j) || !self.allowed(j) || self.win32_bare_drag_region(j) || self.help_text(j, link).is_none() { continue; }
                    let rect = self.to_window(self.hit_screen_rect(hid, hr));
                    if rect[2] <= rect[0] || rect[3] <= rect[1] || !overlaps(rect) { continue; }
                    out.push(DragHit { rect, drag: false, double_click: false });
                }
                let Some(&i) = self.tree.node_index.get(&id) else { return };
                if self.subtree_exiting(i) || !self.allowed(i) { return; }
                let rect = self.to_window(self.hit_screen_rect(id, r));
                if rect[2] <= rect[0] || rect[3] <= rect[1] || !overlaps(rect) { return; }
                let drag = self.win32_bare_drag_region(i) && (!exempt_only || self.is_modal_exempt(i));
                let double_click = drag && self.tree.nodes[i].window_drag().allows_double_click();
                out.push(DragHit { rect, drag, double_click });
            },
        );
        out
    }
}
