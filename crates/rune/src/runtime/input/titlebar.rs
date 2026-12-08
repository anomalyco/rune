//! Presses that move or zoom the window: `.window_drag()` regions, and the titlebar band
//! AppKit drags itself when the app leaves window dragging to it. Also the window's chrome
//! over a custom titlebar (`App::titlebar`): its insets, the Windows caption buttons and the
//! window menu.
use crate::machine::Effects;

use super::*;

#[derive(Default)]
pub(in crate::runtime) struct Titlebar {
    /// What the press just delivered asks the shell to do, for `take_titlebar_action`.
    pub(in crate::runtime) action: Option<TitlebarAction>,
    /// Window resize edge requested by the press just delivered, for `take_resize_action`.
    pub(in crate::runtime) resize: Option<crate::ResizeEdge>,
    /// The press in flight (`step`).
    pub(in crate::runtime) press: TitlebarPress,
    /// Test-only override for [`DEFER_MOUSE_DRAG`] so every platform can drive both deferred
    /// (Linux) and immediate (macOS/Windows) modes through `Runtime`.
    #[cfg(test)]
    pub(in crate::runtime) defer_drag_override: Option<bool>,
    /// Window points from the top that AppKit drags natively, over the content (0 elsewhere).
    native_band: f32,
    /// The window menu the shell opens next.
    window_menu: Option<WindowMenu>,
    /// Whether and when a secondary click on a bare `.window_drag()` region opens the window menu.
    window_menu_trigger: WindowMenuTrigger,
    /// What `Cx::chrome_insets` reports.
    pub(in crate::runtime) insets: crate::ChromeInsets,
    /// The Windows caption buttons the view gets drawn over it, with their state.
    pub(in crate::runtime) caption: Option<crate::titlebar::Caption>,
    /// Configured Wayland `DecorationMode::Server` interior resize-edge policy.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(in crate::runtime) resize_edges_policy: crate::ResizeEdges,
    /// Whether the host window was configured `WindowOptions { borderless: true, .. }`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(in crate::runtime) resize_edges_borderless: bool,
    /// Interior resize bands drawn over the view for Wayland `DecorationMode::Server`.
    pub(in crate::runtime) server_resize_edges: Option<crate::titlebar::linux::Sides>,
    /// `Tx::toggle_maximized`, for the shell.
    pub(in crate::runtime) toggle_maximized: bool,
    /// `Tx::toggle_full_screen` and `Tx::set_full_screen`, for the shell; last call wins.
    pub(in crate::runtime) full_screen: Option<crate::el::FullScreenRequest>,
    /// `Cx::set_titlebar` and `Cx::titlebar_height`, as the last view set them, and whether the
    /// shell has yet to see them.
    set: crate::titlebar::TitlebarSet,
    set_changed: bool,
    /// What a run without a window draws for `App::titlebar` (`headless_chrome`), so a new
    /// `Cx::set_titlebar` or `Cx::titlebar_height` draws again.
    headless: Option<(crate::Chrome, crate::Titlebar)>,
    /// The resolved macOS chrome last computed by `headless_chrome`, kept current when
    /// `set_titlebar` runs so headless `--chrome` overlays and overlap checks follow it.
    headless_chrome: crate::Chrome,
}

/// One entry in the committed bare `.window_drag()` hit-test region, in top-to-bottom paint
/// order and window points `[x0, y0, x1, y1]`: the first rect containing a point decides whether
/// Windows answers `HTCAPTION` (`drag == true`) or `HTCLIENT` (`drag == false`).
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DragHit {
    pub rect: [f32; 4],
    pub drag: bool,
}

/// Whether window point `(x, y)` hits a bare `.window_drag()` region in `hits` (top-to-bottom).
#[cfg(target_os = "windows")]
pub(crate) fn drag_hit_at(hits: &[DragHit], x: f32, y: f32) -> bool {
    for hit in hits {
        let r = hit.rect;
        if x >= r[0] && y >= r[1] && x < r[2] && y < r[3] {
            return hit.drag;
        }
    }
    false
}

/// The window menu (Restore, Move, Size, Minimize, Maximize, Close) a custom titlebar opens
/// where the native title bar would.
#[cfg_attr(not(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowMenu {
    /// At the pointer: a secondary click on a bare `.window_drag()` region.
    Pointer,
    /// Under the window's top-left corner, from the keyboard: Alt+Space no handler took.
    Keyboard,
}

/// Whether and when a secondary click on a bare `.window_drag()` region opens the OS/WM
/// window menu.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WindowMenuTrigger {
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

/// Pointer travel (points, per axis) from a deferred bare `.window_drag()` mouse press before
/// the native move starts, matching GTK's `gtk-dnd-drag-threshold` (8) and Chromium's
/// `LinuxUi::kDefaultWindowDragThreshold` (8).
pub(in crate::runtime) const DRAG_THRESHOLD: f32 = 8.0;

/// Whether mouse presses on bare `.window_drag()` regions wait for pointer motion past
/// [`DRAG_THRESHOLD`] before requesting [`TitlebarAction::Drag`]: true on Linux/desktop Unix
/// (where `xdg_toplevel.move` / `_NET_WM_MOVERESIZE` grabs the pointer at once and would swallow
/// the second press of a double-click), false on macOS (AppKit's `performWindowDragWithEvent:`
/// runs inside mouse-down and handles click vs drag itself) and Windows (`WM_NCHITTEST`
/// `HTCAPTION` handles both natively).
pub(in crate::runtime) const DEFER_MOUSE_DRAG: bool =
    cfg!(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")));

/// Whether `point` has reached or crossed [`DRAG_THRESHOLD`] on either axis from `origin`,
/// matching Chromium's `WindowEventFilterLinux` and GTK's `gtk-dnd-drag-threshold`.
fn past_drag_threshold(origin: (f32, f32), point: (f32, f32)) -> bool {
    (point.0 - origin.0).abs() >= DRAG_THRESHOLD || (point.1 - origin.1).abs() >= DRAG_THRESHOLD
}

/// A press that may pair with the next one: when, where and with which pointer modality.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct Pair {
    /// Clock seconds it went down at.
    pub(in crate::runtime) at: f64,
    /// Window points it went down at.
    pub(in crate::runtime) point: (f32, f32),
    /// Whether the press came from a touchscreen contact.
    pub(in crate::runtime) touch: bool,
}

impl Pair {
    /// Whether a press at `point` at `now` is this press's second: same modality, within the
    /// double-click interval and that modality's multi-tap slop.
    fn second(self, now: f64, point: (f32, f32), interval: f64, touch: bool) -> bool {
        self.touch == touch && press_run::follows(self.at, self.point, now, point, interval, touch)
    }
}

/// The titlebar's press: whether a deferred drag press is held waiting for motion past
/// [`DRAG_THRESHOLD`], what a released press can pair with, and whether a secondary press on a
/// bare `.window_drag()` region still owes its release.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::runtime) enum TitlebarPress {
    /// No press is in flight.
    #[default]
    Rest,
    /// A primary mouse press went down on a bare `.window_drag()` region in deferred-drag mode
    /// and is still held within [`DRAG_THRESHOLD`]: moving past the threshold starts the drag,
    /// and releasing within it arms `Pair` for a double-click.
    Holding(Pair),
    /// A press went down where a second one means something.
    Armed(Pair),
    /// A secondary press began on a bare drag region: its release there opens the window menu.
    /// `Some` is the primary run it didn't end.
    SecondaryOnRegion(Option<Pair>),
    /// A synchronous titlebar double-click toggle (macOS `NSWindow::zoom:`) is in flight;
    /// titlebar presses arriving before `ToggleEnd` are dropped.
    Toggling,
    /// The last titlebar double-click toggle ended at runtime clock time `until`. Any press whose
    /// native event timestamp is strictly earlier than `until` was queued while the toggle blocked
    /// the main thread and is dropped; presses at or after `until` resume normal pairing.
    Settled { until: f64 },
}

impl TitlebarPress {
    /// Whether a secondary press `SecondaryDown` began on a bare region owes its release.
    pub(in crate::runtime) fn secondary_armed(self) -> bool { matches!(self, TitlebarPress::SecondaryOnRegion(_)) }
}

/// What the titlebar's press sees.
pub(in crate::runtime) enum Event {
    /// A primary press on a bare `.window_drag()` region. `defer` holds `TitlebarAction::Drag`
    /// until pointer motion crosses [`DRAG_THRESHOLD`].
    Region { now: f64, point: (f32, f32), interval: f64, defer: bool, touch: bool },
    /// The pointer moved to `point` while a deferred press may be held.
    Move { point: (f32, f32) },
    /// The primary pointer button was released.
    Release,
    /// The pointer left the window.
    Leave,
    /// A primary press on a bare `.window_resize(edge)` region.
    Resize { edge: crate::ResizeEdge },
    /// A primary press that hit nothing; `band` when it is in the native titlebar band, where
    /// the system drags the window itself and only the double click is Rune's.
    Empty { now: f64, point: (f32, f32), interval: f64, band: bool, touch: bool },
    /// A primary press on an interactive or non-drag element.
    OtherPress,
    /// A secondary press: `None` outside a bare drag region (or when the window has no menu),
    /// `OnPress` to open immediately (Wayland), or `OnRelease` to arm until release (Windows, X11).
    SecondaryDown { trigger: WindowMenuTrigger },
    /// A secondary release; `region` when it is over a bare drag region now.
    SecondaryUp { region: bool },
    /// Pointer cancellation or stage replacement ends both halves of any pending press.
    Clear,
    /// The host is starting a synchronous titlebar double-click toggle.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    ToggleStart,
    /// The host's titlebar double-click toggle finished at runtime clock time `until`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    ToggleEnd { until: f64 },
}

/// What a press or deferred drag motion asks the window for: the shell starts a native drag
/// inside that press or motion event, and the window menu opens where the pointer is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum Request {
    /// Move the window, or the titlebar's double-click action.
    Action(TitlebarAction),
    /// Resize the window from this edge or corner.
    Resize(crate::ResizeEdge),
    /// Open the window menu at the pointer.
    Menu,
}

/// The run a `Region` or `Empty` press carries on with or starts, and whether it was a double.
fn pair_of(last: Option<Pair>, now: f64, point: (f32, f32), interval: f64, touch: bool) -> (Option<Pair>, bool) {
    match last {
        Some(last) if last.second(now, point, interval, touch) => (None, true),
        _ => (Some(Pair { at: now, point, touch }), false),
    }
}

/// The press run `state` holds, whatever it is doing with a secondary press.
fn pair(state: &TitlebarPress) -> Option<Pair> {
    match *state {
        TitlebarPress::Rest | TitlebarPress::Toggling | TitlebarPress::Settled { .. } => None,
        TitlebarPress::Holding(pair) | TitlebarPress::Armed(pair) => Some(pair),
        TitlebarPress::SecondaryOnRegion(pair) => pair,
    }
}

fn armed(pair: Option<Pair>) -> TitlebarPress {
    pair.map_or(TitlebarPress::Rest, TitlebarPress::Armed)
}

/// The state with its press run replaced, keeping a secondary press that still owes its release.
fn keep_secondary(state: &TitlebarPress, pair: Option<Pair>) -> TitlebarPress {
    if state.secondary_armed() { TitlebarPress::SecondaryOnRegion(pair) } else { armed(pair) }
}

pub(in crate::runtime) fn step(state: &mut TitlebarPress, event: Event) -> Effects<Request> {
    match event {
        // A press on a drag region moves the window at once when `!defer`, or waits in
        // `Holding` until motion crosses `DRAG_THRESHOLD` when `defer`; a second press within
        // the double-click interval and slop always triggers the double-click action.
        Event::Region { now, point, interval, defer, touch } => {
            match *state {
                TitlebarPress::Toggling => return Effects::none(),
                TitlebarPress::Settled { until } if now < until => return Effects::none(),
                _ => {}
            }
            let (next, double) = pair_of(pair(state), now, point, interval, touch);
            if double {
                *state = keep_secondary(state, None);
                Effects::one(Request::Action(TitlebarAction::DoubleClick))
            } else if defer {
                *state = next.map_or(TitlebarPress::Rest, TitlebarPress::Holding);
                Effects::none()
            } else {
                *state = keep_secondary(state, next);
                Effects::one(Request::Action(TitlebarAction::Drag))
            }
        }
        Event::Move { point } => {
            let TitlebarPress::Holding(held) = *state else { return Effects::none() };
            if !past_drag_threshold(held.point, point) { return Effects::none(); }
            // Keep `held` armed, as Chromium's `WindowEventFilterLinux` and immediate-drag
            // platforms do: a caption double-click is judged by the time and distance between the
            // two presses, even if a slight drag started on the first press.
            *state = TitlebarPress::Armed(held);
            Effects::one(Request::Action(TitlebarAction::Drag))
        }
        // Release or pointer leave ends the held drag wait without losing the armed pair: after a
        // compositor grab the client may receive leave and enter with no release before the second
        // press arrives.
        Event::Release | Event::Leave => {
            if let TitlebarPress::Holding(held) = *state { *state = TitlebarPress::Armed(held); }
            Effects::none()
        }
        Event::OtherPress => {
            if matches!(*state, TitlebarPress::Holding(_)) { *state = TitlebarPress::Rest; }
            Effects::none()
        }
        Event::Resize { edge } => {
            if matches!(*state, TitlebarPress::Toggling) { return Effects::none(); }
            *state = keep_secondary(state, None);
            Effects::one(Request::Resize(edge))
        }
        // AppKit drags the band itself and never sees the double click over the content.
        Event::Empty { now, point, interval, band, touch } => {
            match *state {
                TitlebarPress::Toggling => return Effects::none(),
                TitlebarPress::Settled { until } if !band || now < until => return Effects::none(),
                _ => {}
            }
            if !band {
                if matches!(*state, TitlebarPress::Holding(_)) { *state = TitlebarPress::Rest; }
                return Effects::none();
            }
            let (next, double) = pair_of(pair(state), now, point, interval, touch);
            *state = keep_secondary(state, next);
            if double { Effects::one(Request::Action(TitlebarAction::DoubleClick)) } else { Effects::none() }
        }
        Event::SecondaryDown { trigger } => {
            if matches!(*state, TitlebarPress::Toggling) { return Effects::none(); }
            let kept = match *state {
                TitlebarPress::Holding(_) => None,
                _ => pair(state),
            };
            match trigger {
                WindowMenuTrigger::None => {
                    *state = armed(kept);
                    Effects::none()
                }
                WindowMenuTrigger::OnPress => {
                    *state = armed(kept);
                    Effects::one(Request::Menu)
                }
                WindowMenuTrigger::OnRelease => {
                    *state = TitlebarPress::SecondaryOnRegion(kept);
                    Effects::none()
                }
            }
        }
        Event::SecondaryUp { region } => {
            let TitlebarPress::SecondaryOnRegion(pair) = *state else { return Effects::none() };
            *state = armed(pair);
            if region { Effects::one(Request::Menu) } else { Effects::none() }
        }
        Event::Clear => {
            // Preserve an active or settled zoom toggle watermark across focus/modal cancellation
            // so stale presses queued during the zoom are still dropped.
            if !matches!(*state, TitlebarPress::Toggling | TitlebarPress::Settled { .. }) {
                *state = TitlebarPress::Rest;
            }
            Effects::none()
        }
        Event::ToggleStart => {
            *state = TitlebarPress::Toggling;
            Effects::none()
        }
        Event::ToggleEnd { until } => {
            let until = match *state {
                TitlebarPress::Settled { until: prev } => until.max(prev),
                _ => until,
            };
            *state = TitlebarPress::Settled { until };
            Effects::none()
        }
    }
}

impl Titlebar {
    /// Whether mouse presses on bare `.window_drag()` regions defer [`TitlebarAction::Drag`]
    /// until motion crosses [`DRAG_THRESHOLD`].
    pub(in crate::runtime) fn defer_mouse_drag(&self) -> bool {
        #[cfg(test)]
        if let Some(defer) = self.defer_drag_override {
            return defer;
        }
        DEFER_MOUSE_DRAG
    }

    /// A press on a `.window_drag()` region: drag (at once or after [`DRAG_THRESHOLD`] when
    /// `defer`), or the double-click action on its second press.
    pub(in crate::runtime) fn press_region(&mut self, now: f64, x: f32, y: f32, interval: f64, defer: bool, touch: bool) {
        self.act(Event::Region { now, point: (x, y), interval, defer, touch });
    }

    /// Pointer motion while a deferred bare `.window_drag()` press may be held.
    pub(in crate::runtime) fn move_pointer(&mut self, x: f32, y: f32) {
        self.act(Event::Move { point: (x, y) });
    }

    /// Primary button release, ending a held deferred drag wait while keeping its press armed
    /// for a double-click.
    pub(in crate::runtime) fn release_primary(&mut self) {
        self.act(Event::Release);
    }

    /// The pointer left the window: ends any held deferred drag wait without disarming the pair,
    /// so a leave/enter sequence with no release still pairs a second press within time and slop.
    pub(in crate::runtime) fn leave(&mut self) {
        self.act(Event::Leave);
    }

    /// A primary press landed on a non-drag element: cancels any held deferred press.
    pub(in crate::runtime) fn other_press(&mut self) {
        self.act(Event::OtherPress);
    }

    /// A press on a `.window_resize(edge)` region: start an interactive resize from `edge`.
    pub(in crate::runtime) fn press_resize(&mut self, edge: crate::ResizeEdge) {
        self.act(Event::Resize { edge });
    }

    /// A press that hit nothing. In the native band AppKit moves the window itself but doesn't
    /// see the double click over the content view, so the second press asks for it here.
    pub(in crate::runtime) fn press_empty(&mut self, now: f64, x: f32, y: f32, interval: f64, touch: bool) {
        let band = y < self.native_band;
        self.act(Event::Empty { now, point: (x, y), interval, band, touch });
    }

    pub(in crate::runtime) fn clear(&mut self) {
        self.act(Event::Clear);
    }

    /// Steps the press and hands its request to the host, where the shell takes it in that press.
    fn act(&mut self, event: Event) {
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
    #[cfg(test)]
    pub(crate) fn set_defer_titlebar_drag(&mut self, defer: bool) {
        self.host.titlebar.defer_drag_override = Some(defer);
    }

    /// A window drag or titlebar double-click requested by the press or pointer motion just
    /// delivered. The shell must act on it before returning from that input event.
    pub fn take_titlebar_action(&mut self) -> Option<TitlebarAction> {
        self.host.titlebar.action.take()
    }

    /// Marks a synchronous titlebar double-click toggle as in flight.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn begin_titlebar_toggle(&mut self) {
        self.host.titlebar.act(Event::ToggleStart);
    }

    /// Marks the titlebar double-click toggle as completed at runtime clock time `until`; presses
    /// whose native event timestamp is strictly earlier than `until` are dropped.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn end_titlebar_toggle(&mut self, until: f64) {
        self.host.titlebar.act(Event::ToggleEnd { until });
    }

    /// Runs `perform` for a titlebar `action`, bracketing `TitlebarAction::DoubleClick` with
    /// `begin_titlebar_toggle` / `end_titlebar_toggle` so clicks whose native timestamps precede
    /// the end of a blocking toggle (macOS `NSWindow::zoom:`) are dropped.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn run_titlebar_action_with(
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

    /// What [`Cx::chrome_insets`] reports. Native windows set it from their controls on every
    /// resize, full screen included; a change re-runs the view and its memos.
    pub fn set_chrome_insets(&mut self, insets: crate::ChromeInsets) {
        let insets = insets.with_top(insets.top);
        if insets != self.host.titlebar.insets {
            self.host.titlebar.insets = insets;
            self.commit.dirty = true;
        }
    }

    pub fn chrome_insets(&self) -> crate::ChromeInsets {
        self.host.titlebar.insets
    }

    /// Sets the revealed macOS full-screen menu bar and titlebar height in window points reported
    /// by [`Cx::full_screen_top_inset`] and `Cx::chrome_insets().top`. Negative and non-finite
    /// values clamp to `0.0`. A change re-runs the view and its memos.
    pub fn set_full_screen_top_inset(&mut self, points: f32) {
        let next = self.host.titlebar.insets.with_top(points);
        if next != self.host.titlebar.insets {
            self.host.titlebar.insets = next;
            self.commit.dirty = true;
        }
    }

    pub fn full_screen_top_inset(&self) -> f32 {
        self.host.titlebar.insets.top
    }

    /// The caption buttons to draw over the view, and their hover and press state; `None`
    /// draws none. A change re-runs the view.
    pub(crate) fn set_caption(&mut self, caption: Option<crate::titlebar::Caption>) {
        if caption == self.host.titlebar.caption { return; }
        self.host.titlebar.caption = caption;
        self.commit.dirty = true;
    }

    /// Whether own-frame caption buttons default to white symbols (`true`, dark) or black symbols
    /// (`false`, light) given an app-wide `app` scheme: CLI `--theme` wins, then per-window
    /// `ColorScheme`, then `app`, and finally `env.system_dark`.
    #[inline]
    pub(crate) fn caption_dark_with_app(&self, app: crate::ColorScheme) -> bool {
        self.effective_color_scheme_with_app(app).is_dark(self.env.system_dark)
    }

    /// Like [`Self::caption_dark_with_app`], reading the process-wide app scheme.
    #[inline]
    pub(crate) fn caption_dark(&self) -> bool {
        self.caption_dark_with_app(crate::window::app_color_scheme())
    }

    /// Updates the stored per-window [`ColorScheme`](crate::ColorScheme) and marks the view dirty
    /// when own-frame caption buttons are active and their resolved default polarity flips.
    /// Returns `true` when the view was dirtied.
    #[inline]
    pub(crate) fn set_color_scheme(&mut self, scheme: crate::ColorScheme) -> bool {
        let before = self.caption_dark();
        self.host.set_color_scheme(scheme);
        if self.host.titlebar.caption.is_some() && self.caption_dark() != before {
            self.commit.dirty = true;
            return true;
        }
        false
    }

    /// Marks the view dirty when own-frame caption buttons are active so an external scheme change
    /// (such as `AppHandle::set_color_scheme`) repaints default caption symbols immediately.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios"), allow(dead_code))]
    #[inline]
    pub(crate) fn dirty_caption_for_scheme_change(&mut self) -> bool {
        if self.host.titlebar.caption.is_some() {
            self.commit.dirty = true;
            return true;
        }
        false
    }

    /// Stores the window's configured [`crate::ResizeEdges`] policy and borderless flag.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn set_resize_edges_config(&mut self, policy: crate::ResizeEdges, borderless: bool) {
        self.host.titlebar.resize_edges_policy = policy;
        self.host.titlebar.resize_edges_borderless = borderless;
    }

    /// The window's configured [`crate::ResizeEdges`] policy and borderless flag.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    pub(crate) fn resize_edges_config(&self) -> (crate::ResizeEdges, bool) {
        (self.host.titlebar.resize_edges_policy, self.host.titlebar.resize_edges_borderless)
    }

    /// Interior resize bands drawn over the view for Wayland `DecorationMode::Server` windows;
    /// `None` omits the frame wrapper. A change re-runs the view.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn set_server_resize_edges(&mut self, edges: Option<crate::titlebar::linux::Sides>) {
        if edges == self.host.titlebar.server_resize_edges { return; }
        self.host.titlebar.server_resize_edges = edges;
        self.commit.dirty = true;
    }

    /// Sets whether and when a secondary click on a bare `.window_drag()` region opens the
    /// window menu.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn set_window_menu_trigger(&mut self, trigger: WindowMenuTrigger) {
        self.host.titlebar.window_menu_trigger = trigger;
    }

    /// What a run without a window reports and draws for `App::titlebar` on this platform, as
    /// its window would at rest: `Cx::titlebar_inset`, `Cx::chrome_insets` and the caption
    /// buttons. Returns the frame the headless traffic-light checks see.
    pub(crate) fn headless_chrome(&mut self, chrome: crate::Chrome, titlebar: Option<crate::Titlebar>, borderless: bool) -> crate::Chrome {
        self.headless_chrome_with(chrome, titlebar, borderless, crate::labels::rtl())
    }

    fn headless_chrome_with(&mut self, chrome: crate::Chrome, titlebar: Option<crate::Titlebar>, borderless: bool, rtl: bool) -> crate::Chrome {
        let titlebar = titlebar.filter(|_| !borderless);
        self.host.titlebar.headless = titlebar.map(|t| (chrome, t));
        let titlebar = titlebar.map(|t| self.host.titlebar.set.over(t));
        // A borderless window has no title bar and no traffic lights, even under `Chrome::DEFAULT`
        // or explicit `Chrome::traffic_lights`. Headless `--chrome` models macOS traffic lights on
        // every platform, so `App::titlebar` (and `Cx::set_titlebar` / `Cx::titlebar_height`)
        // resolves through `Titlebar::mac_chrome` everywhere.
        let chrome = if borderless {
            crate::Chrome { full_size_content: false, traffic_lights: None, ..chrome }
        } else {
            match titlebar {
                Some(t) if !t.has_controls() => crate::Chrome { full_size_content: false, traffic_lights: None, drag_regions: true },
                Some(t) => t.mac_chrome(chrome),
                None => chrome,
            }
        };
        self.host.titlebar.headless_chrome = chrome;
        let inset = chrome.titlebar_inset();
        self.set_titlebar_inset(inset);
        let caption = titlebar.filter(|_| cfg!(target_os = "windows")).map(|t| {
            let mut caption = crate::titlebar::Caption::new(t.height());
            caption.hidden = !t.has_controls();
            caption.mirrored = rtl;
            caption
        });
        let height = titlebar.filter(|_| cfg!(any(target_os = "macos", target_os = "windows"))).map_or(0.0, |t| t.height());
        let lights = if cfg!(target_os = "macos") { inset } else { 0.0 };
        let buttons = caption.map_or(0.0, |c| c.width(self.env.scale));
        // The traffic lights' room is on the right in a right-to-left app on macOS, as the
        // caption buttons' is on the left on Windows.
        let (leading, trailing) = if rtl { (0.0, lights) } else { (lights, 0.0) };
        let (leading, trailing) = if caption.is_some_and(|c| c.mirrored) { (leading + buttons, trailing) } else { (leading, trailing + buttons) };
        let top = self.host.titlebar.insets.top;
        self.set_chrome_insets(crate::ChromeInsets::new(leading, trailing, height).with_top(top));
        self.set_caption(caption);
        chrome
    }

    /// Takes a `Tx::toggle_maximized`, for the shell to carry out.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_toggle_maximized(&mut self) -> bool {
        std::mem::take(&mut self.host.titlebar.toggle_maximized)
    }

    /// Takes a `Tx::toggle_full_screen` or `Tx::set_full_screen`, for the shell to carry out.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_full_screen_request(&mut self) -> Option<crate::el::FullScreenRequest> {
        self.host.titlebar.full_screen.take()
    }

    /// The window menu a secondary click on a drag region or an unclaimed Alt+Space asked for,
    /// for the shell to open.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_window_menu(&mut self) -> Option<WindowMenu> {
        self.host.titlebar.window_menu.take()
    }

    /// Alt+Space no handler took opens the window menu (`Unhandled::WindowMenu`).
    pub(in crate::runtime) fn request_window_menu(&mut self) {
        self.host.titlebar.window_menu = Some(WindowMenu::Keyboard);
    }

    /// The resolved macOS chrome last computed by `headless_chrome`, updated whenever the view
    /// changes its titlebar (`Cx::set_titlebar`, `Cx::titlebar_height`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn headless_chrome_current(&self) -> crate::Chrome {
        self.host.titlebar.headless_chrome
    }

    /// `Cx::set_titlebar` and `Cx::titlebar_height`, as the last view set them; empty keeps
    /// `App::titlebar`'s.
    pub(crate) fn titlebar_set(&self) -> crate::titlebar::TitlebarSet {
        self.host.titlebar.set
    }

    /// Notes the titlebar a view set. A run without a window draws it at once; a window's shell
    /// resizes its frame and moves the traffic lights (`take_titlebar_changed`).
    pub(in crate::runtime) fn set_titlebar(&mut self, set: crate::titlebar::TitlebarSet) {
        if set == self.host.titlebar.set { return; }
        self.host.titlebar.set = set;
        self.host.titlebar.set_changed = true;
        if let Some((chrome, titlebar)) = self.host.titlebar.headless {
            self.headless_chrome(chrome, Some(titlebar), false);
        }
    }

    /// Whether the titlebar the view set changed since the shell last asked.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn take_titlebar_changed(&mut self) -> bool {
        std::mem::take(&mut self.host.titlebar.set_changed)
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
    pub(in crate::runtime) fn secondary_region_down(&mut self, x: f32, y: f32, captured: bool) {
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
    pub(in crate::runtime) fn secondary_region_up(&mut self, x: f32, y: f32) {
        // A release with no press on a region has nothing to ask for, as `take` returned false.
        if !self.host.titlebar.press.secondary_armed() { return; }
        let region = self.primary_target(x, y).is_some_and(|t| self.bare_drag_region(t));
        self.host.titlebar.act(Event::SecondaryUp { region });
    }

    /// A `.window_drag()` element with nothing of its own to do with a press: a press there
    /// moves the window, and a secondary click opens the window menu.
    pub(in crate::runtime) fn bare_drag_region(&self, t: usize) -> bool {
        let n = &self.tree.nodes[t];
        n.window_drag() == crate::el::WindowDrag::Drag && n.handlers.on_press.is_none() && n.handlers.on_double_press.is_none() && n.handlers.on_drag.is_none()
            && n.handlers.drag_out.is_none() && self.textbox_input(t).is_none()
    }

    /// A `.window_resize(edge)` element with nothing of its own to do with a press: a press
    /// there starts an interactive OS/compositor window resize from `edge`, and hover shows the
    /// matching resize cursor unless overridden.
    pub(in crate::runtime) fn bare_resize_edge(&self, t: usize) -> Option<crate::ResizeEdge> {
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
    #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[inline]
    pub(crate) fn commit_generation(&self) -> u64 {
        self.commit.commits
    }

    /// A `.window_drag()` element that Windows may answer `HTCAPTION` for directly: bare as
    /// [`Self::bare_drag_region`] defines it, with no secondary, middle, hover, pointer-move or
    /// gesture handler of its own that needs client messages over it.
    #[cfg(target_os = "windows")]
    fn win32_bare_drag_region(&self, t: usize) -> bool {
        let n = &self.tree.nodes[t];
        self.bare_drag_region(t)
            && n.handlers.on_secondary_press.is_none()
            && n.handlers.on_middle_press.is_none()
            && n.handlers.on_hover.is_none()
            && n.handlers.on_hover_change.is_none()
            && n.handlers.on_pointer_move.is_none()
            && n.handlers.gestures.is_none()
    }

    /// Committed bare `.window_drag()` hit-test region in top-to-bottom paint order and window
    /// points, empty while any modal is active or when no bare drag region is drawn.
    ///
    /// Keeps only hits overlapping the union bounds of bare drag regions (from the bottommost bare
    /// drag region upward), plus any non-drag tooltip regions above them, so Windows'
    /// `WM_NCHITTEST` stays bounded to controls over the titlebar and keeps interactive children,
    /// selectable text, `.no_window_drag()` elements, overlays and tooltips in `HTCLIENT`.
    #[cfg(target_os = "windows")]
    pub(crate) fn window_drag_hits(&self) -> Vec<DragHit> {
        if self.has_window_modal() { return Vec::new(); }
        let hits = self.hit.hits();
        let mut bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
        let mut min_idx = None;
        for (idx, &(id, r)) in hits.iter().enumerate() {
            let Some(&i) = self.tree.node_index.get(&id) else { continue };
            if self.subtree_exiting(i) || !self.allowed(i) || !self.win32_bare_drag_region(i) { continue; }
            let rect = self.to_window(self.hit_screen_rect(id, r));
            if rect[2] <= rect[0] || rect[3] <= rect[1] { continue; }
            min_idx.get_or_insert(idx);
            bounds[0] = bounds[0].min(rect[0]);
            bounds[1] = bounds[1].min(rect[1]);
            bounds[2] = bounds[2].max(rect[2]);
            bounds[3] = bounds[3].max(rect[3]);
        }
        let Some(min_idx) = min_idx else { return Vec::new() };
        let overlaps_bounds = |r: [f32; 4]| r[0] < bounds[2] && r[2] > bounds[0] && r[1] < bounds[3] && r[3] > bounds[1];
        let help = self.hit.help_hits();
        let mut hi = help.len();
        let mut out = Vec::new();
        for (idx, &(id, r)) in hits.iter().enumerate().skip(min_idx).rev() {
            while hi > 0 && help[hi - 1].2 > idx {
                hi -= 1;
                let (hid, hr, _, link) = help[hi];
                let Some(&j) = self.tree.node_index.get(&hid) else { continue };
                if self.subtree_exiting(j) || !self.allowed(j) || self.win32_bare_drag_region(j) || self.help_text(j, link).is_none() { continue; }
                let rect = self.to_window(self.hit_screen_rect(hid, hr));
                if rect[2] <= rect[0] || rect[3] <= rect[1] || !overlaps_bounds(rect) { continue; }
                out.push(DragHit { rect, drag: false });
            }
            let Some(&i) = self.tree.node_index.get(&id) else { continue };
            if self.subtree_exiting(i) || !self.allowed(i) { continue; }
            let rect = self.to_window(self.hit_screen_rect(id, r));
            if rect[2] <= rect[0] || rect[3] <= rect[1] || !overlaps_bounds(rect) { continue; }
            out.push(DragHit { rect, drag: self.win32_bare_drag_region(i) });
        }
        out
    }
}

#[cfg(test)]
#[path = "titlebar_press_tests.rs"]
mod press_tests;
#[cfg(test)]
#[path = "titlebar_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "titlebar_window_menu_tests.rs"]
mod window_menu_tests;
#[cfg(test)]
#[path = "titlebar_zoom_tests.rs"]
mod zoom_tests;
