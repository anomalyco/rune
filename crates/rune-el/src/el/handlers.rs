//! Handlers: queued, run between frames with `&mut S`.

mod closure_bytes;
#[doc(hidden)] pub mod drag_drop;
mod handles;
mod into_press;
#[cfg(test)]
mod into_press_tests;
#[doc(hidden)] pub mod keymap;
mod long_press;
#[doc(hidden)] pub mod observers;
mod pointer;
#[cfg(test)]
mod pointer_tests;
mod press_drag;
mod selection_menu;
mod setters;
#[cfg(test)]
mod setters_tests;
mod system_context_menu;
#[doc(hidden)] pub mod text;

pub use drag_drop::{
    AcceptsDragHandler, AcceptsPayloadHandler, DragPayloadHandler, DragPreviewHandler,
    DropFileHandlesHandler, DropFilesHandler, DropTextHandler, PayloadDragEndHandler,
    PayloadDragStartHandler, PayloadDropHandler, PayloadHoverHandler,
};
pub use handles::{
    A11yActionHandler, BackGestureHandler, BoolHandler, DragHandler, EditLens, KeyHandler,
    LayoutHandler, MagicTapHandler, MagnifyHandler, PhysicalInputHandler, PointerHandler,
    PointerLockHandler, SecretEditLens, StepHandler, TxHandler, ValueHandler, WheelHandler,
};
pub use into_press::IntoPressHandler;
#[doc(hidden)] pub use keymap::ActionFn;
pub use keymap::ActionHandler;
pub use observers::{
    AnyPressHandler, ButtonHandler, DragActionHandler, DragEndHandler, GestureArenaHandler,
    RotateHandler,
    ScrollBoolHandler, ScrollSnapHandler, SelectionChangeHandler, SmartMagnifyHandler,
    SpellcheckLanguagesHandler, TouchHandler, VisibleRowsDetailHandler, VisibleRowsHandler,
};
#[doc(hidden)] pub use pointer::PointerTelemetry;
#[cfg(any(any(test, feature = "test-helpers"), target_os = "ios"))]
#[doc(hidden)] pub use pointer::altitude_azimuth_to_tilt;
#[cfg(any(any(test, feature = "test-helpers"), target_os = "android"))]
#[doc(hidden)] pub use pointer::android_tilt_orientation_to_tilt;
pub use pointer::{PointerEvent, PointerKind, PointerMetrics, PointerPress};
pub use selection_menu::{SelectionMenuBuildHandler, SelectionMenuPickHandler};
#[doc(hidden)] pub use selection_menu::{SelectionMenuBuildFn, SelectionMenuPickFn};
pub use system_context_menu::{SystemContextMenuActionHandler, SystemContextMenuBuildHandler};
#[doc(hidden)] pub use system_context_menu::{SystemContextMenuActionFn, SystemContextMenuBuildFn};
pub use text::{
    FieldMenuBuildHandler, FieldMenuPickHandler, InputCopyHandler, InputPasteHandler,
    HoverOffsetHandler, InputPressHandler, LinkFocusHandler, LinkHandler, LinkHoverHandler, LinkSecondaryHandler, PasteContentHandler,
    PasteHandler, PillPressHandler,
};

use super::*;

/// The window edge an [`El::on_edge_drag`] swipe starts from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SwipeEdge {
    Left,
    Right,
    Top,
    Bottom,
}

impl SwipeEdge {
    #[doc(hidden)] pub const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Top, Self::Bottom];

    #[inline]
    #[doc(hidden)] pub const fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Right => 1,
            Self::Top => 2,
            Self::Bottom => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Down,
    Move,
    Up,
}

/// A pointer gesture on an element. `x`, `y`, `start_x`, `start_y`, `w` and `h` are in the
/// element's own layout points: from its top-left as drawn (after scrolling and live
/// offsets), divided by any scale it draws at, so they hold on a zoomed canvas.
#[derive(Clone, Copy, Debug)]
pub struct Drag {
    pub phase: Phase,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub start_x: f32,
    pub start_y: f32,
    /// Pointer travel since the press, in window points (independent of the element moving).
    pub dx: f32,
    pub dy: f32,
    /// Scratch kept across one gesture's phases (e.g. a grab offset).
    pub data: f32,
    /// Two-component scratch kept across one gesture's phases (e.g. a 2D grab offset).
    #[doc(hidden)] pub data_xy: [f32; 2],
    /// Four-component scratch kept across one gesture's phases (e.g. starting size and offset).
    #[doc(hidden)] pub data_rect: [f32; 4],
    /// Which click of a run the press is, the same on every phase: 1, then 2 and 3 (and on, as
    /// AppKit's `clickCount`) for presses on this element each within the double-click
    /// interval and 4 pt of the one before. A press that drags past 4 pt ends the run. A text
    /// view selects by words on 2 and lines on 3, and extends by them as the drag moves.
    pub clicks: u32,
    #[doc(hidden)] pub cancelled: bool,
    pub escaped: bool,
    /// Resolved layout flow of the dragged element (`Flow::Rtl`).
    #[doc(hidden)] pub rtl: bool,
    /// Whether this gesture originated from touch input.
    #[doc(hidden)] pub touch: bool,
    /// The pointer in window points.
    #[doc(hidden)] pub window: [f32; 2],
    /// The pointer in desktop pixels, when a native window hosts the view.
    #[doc(hidden)] pub screen: Option<(i32, i32)>,
    /// The window edge an [`El::on_edge_drag`] swipe started from (`None` for [`El::on_drag`]).
    #[doc(hidden)] pub edge: Option<SwipeEdge>,
    /// The keyboard modifiers held when the press that started this gesture arrived.
    #[doc(hidden)] pub press_mods: crate::Mods,
    /// Pointer velocity in logical window points per second (`[0.0, 0.0]` on `Phase::Down`).
    #[doc(hidden)] pub velocity: [f32; 2],
    /// Event timestamp in seconds on the gesture's steady clock.
    #[doc(hidden)] pub time: f64,
    /// Monotonic per-window frame identifier of the frame dispatching this drag callback.
    #[doc(hidden)] pub frame_id: u64,
    pub telemetry: PointerTelemetry,
}

impl Drag {
    /// On `Phase::Up`: the gesture ended without a drop (Escape, the window lost focus, or the
    /// pointer was taken away). Put back whatever the drag moved. Use [`Drag::escaped`] to
    /// distinguish an Escape cancellation from one the system or another interaction took away.
    pub fn cancelled(&self) -> bool {
        self.cancelled
    }

    /// On `Phase::Up`: Escape cancelled the gesture. [`Drag::cancelled`] is true as well. A
    /// gesture cancelled any other way (focus loss, a lost or cancelled touch, a modal, a
    /// second press, a scroll or drag-axis claim, `cancel_pointer`) is not escaped, so a view
    /// that closes on Escape can tell them apart: the Escape itself never reaches a key handler.
    pub fn escaped(&self) -> bool {
        self.escaped
    }

    /// Whether this gesture originated from touch input (including [`El::on_edge_drag`] swipes
    /// and touch presses claimed by [`El::claims_drag_axis`]). Returns `false` for mouse drags.
    pub fn touch(&self) -> bool {
        self.touch
    }

    /// Which window edge started this gesture inside [`El::on_edge_drag`], or `None` inside
    /// [`El::on_drag`].
    ///
    /// ```
    /// # use rune::{Cx, Drag, El, Env, Runtime, SwipeEdge, TouchPhase, col};
    /// # fn view(_: &Option<SwipeEdge>, _: &mut Cx<Option<SwipeEdge>>) -> El {
    /// #     col().size(200.0, 200.0).on_edge_drag(SwipeEdge::Left, 20.0, |s: &mut Option<SwipeEdge>, d: &mut Drag, _| {
    /// #         *s = d.edge();
    /// #     })
    /// # }
    /// let mut rt = Runtime::new(None, view, (200.0, 200.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// rt.touch(1, TouchPhase::Started, 5.0, 100.0, 0.0);
    /// rt.touch(1, TouchPhase::Moved, 40.0, 100.0, 0.02);
    /// rt.touch(1, TouchPhase::Ended, 40.0, 100.0, 0.04);
    /// rt.frame(1.0 / 60.0);
    /// assert_eq!(rt.state, Some(SwipeEdge::Left));
    /// ```
    pub fn edge(&self) -> Option<SwipeEdge> {
        self.edge
    }

    /// The resolved layout direction of the dragged element (`Direction::Ltr` or
    /// `Direction::Rtl`), matching [`El::dir`](crate::El::dir) inherited from ancestors.
    /// `x` and `start_x` remain physical coordinates from the element's left edge; in
    /// `Direction::Rtl`, logical start is `w - x`.
    ///
    /// ```no_run
    /// # use rune::{Direction, Drag, El, el};
    /// let _: El = el().on_drag(|_: &mut (), d: &mut Drag, _| {
    ///     let logical_x = if d.direction() == Direction::Rtl { d.w - d.x } else { d.x };
    ///     let _ = logical_x;
    /// });
    /// ```
    pub fn direction(&self) -> crate::Direction {
        if self.rtl {
            crate::Direction::Rtl
        } else {
            crate::Direction::Ltr
        }
    }

    /// The pointer in window points from the window's top-left, whatever scale the element
    /// draws at.
    pub fn window_point(&self) -> [f32; 2] {
        self.window
    }

    /// The pointer in physical desktop pixels, the space `WindowOptions::position` and
    /// `WindowHandle::set_position` take: for opening a window under the pointer, as a tab
    /// dragged out of its strip does. `None` without a native window (headless runs, the web)
    /// and where the system hides window positions (Wayland).
    pub fn screen_point(&self) -> Option<(i32, i32)> {
        self.screen
    }

    /// Two-component scratch kept across one gesture's phases (as [`Drag::data`] keeps one
    /// `f32`, for a 2D grab offset or starting position). Starts at `[0.0, 0.0]` on
    /// `Phase::Down`.
    pub fn data_xy(&self) -> [f32; 2] {
        self.data_xy
    }

    /// Stores two-component scratch for the remaining phases of this gesture.
    pub fn set_data_xy(&mut self, value: [f32; 2]) {
        self.data_xy = value;
    }

    /// Four-component scratch kept across one gesture's phases (as [`Drag::data_xy`] keeps two
    /// `f32`s, for a starting size and offset or rectangle). Starts at `[0.0; 4]` on
    /// `Phase::Down`.
    pub fn data_rect(&self) -> [f32; 4] {
        self.data_rect
    }

    /// Stores four-component scratch for the remaining phases of this gesture.
    pub fn set_data_rect(&mut self, value: [f32; 4]) {
        self.data_rect = value;
    }

    /// The keyboard modifiers held when the press that started this gesture arrived.
    ///
    /// Captured at press time and carried unchanged across `Phase::Down`, `Phase::Move`
    /// (including [`Tx::drag_repeat_after`] repeats and drag-edge scroll moves), and `Phase::Up`
    /// (including cancelled/escaped endings and [`El::claims_drag_axis`] handoffs), so a
    /// `PhysicalInput::Modifiers` change arriving later in the same frame batch or mid-drag does
    /// not overwrite them. Use [`Tx::mods`] for the live modifiers held as the handler runs.
    ///
    /// ```
    /// # use rune::{Cx, Drag, El, Env, Mods, Phase, PhysicalInput, Runtime, el};
    /// # fn view(_: &Option<Mods>, _: &mut Cx<Option<Mods>>) -> El {
    /// #     el().size(100.0, 100.0).on_drag(|s: &mut Option<Mods>, d: &mut Drag, _| {
    /// #         if d.phase == Phase::Down { *s = Some(d.press_mods()); }
    /// #     })
    /// # }
    /// let mut rt = Runtime::new(None, view, (100.0, 100.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// let shift = Mods { shift: true, ..Mods::default() };
    /// rt.physical_input(PhysicalInput::Modifiers(shift));
    /// rt.pointer_down(50.0, 50.0);
    /// rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    /// rt.frame(0.0);
    /// assert_eq!(rt.state, Some(shift));
    /// ```
    #[inline]
    pub fn press_mods(&self) -> crate::Mods {
        self.press_mods
    }

    /// Pointer velocity in logical window points per second (`+x` right, `+y` down).
    /// Returns `[0.0, 0.0]` on `Phase::Down`, cancelled `Phase::Up`, or after a stationary pause.
    #[inline]
    pub fn velocity(&self) -> [f32; 2] {
        self.velocity
    }

    /// Timestamp of this drag event in seconds on a steady clock.
    ///
    /// For touch drags (`El::on_drag` with [`Drag::touch`] and [`El::on_edge_drag`]), carries the
    /// finite `time` passed to [`Runtime::touch`](crate::Runtime::touch) (on live hosts, the
    /// platform touch timestamp; headless, the caller's explicit seconds), with timer-driven
    /// follow-ups ([`Tx::drag_repeat_after`], drag-edge auto-scroll, or non-touch cancellations)
    /// extrapolated forward on the same epoch. For mouse drags, uses the window clock in seconds
    /// ([`Tx::clock`](crate::Tx::clock)'s epoch: on macOS the `NSEvent` timestamp mapped onto
    /// `wall_start`, elsewhere arrival time, and headless the virtual clock). Several events
    /// queued before one frame each keep their own timestamp.
    #[inline]
    pub fn time(&self) -> f64 {
        self.time
    }

    /// Monotonic per-window frame identifier of the [`Runtime::frame`](crate::Runtime::frame)
    /// dispatching this drag callback, matching [`Tx::frame_id`](crate::Tx::frame_id).
    ///
    /// Every drag callback (`Phase::Down`, coalesced `Phase::Move` updates, `Phase::Up`,
    /// repeats, edge drags, and long-press drags) running inside the same `Runtime::frame`
    /// reports the same `frame_id()`, advancing strictly monotonically on each subsequent frame.
    #[inline]
    pub fn frame_id(&self) -> u64 {
        self.frame_id
    }
}

/// What a press on an element does to the window (`El::window_drag`, `El::window_drag_only`,
/// `El::window_drag_thresholded`, `El::no_window_drag`, `El::window_resize`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum WindowDrag {
    /// Nothing of its own: a press goes to what's under it.
    #[default]
    None,
    /// A press moves the window, and a double press zooms or minimises it.
    Drag,
    /// A press moves the window, and a double press does not zoom or minimise it.
    DragOnly,
    /// Like `Drag`, except Windows keeps the region in `HTCLIENT` so mouse drags wait for the
    /// client-area `SM_CXDRAG` / `SM_CYDRAG` threshold instead of answering `HTCAPTION` at once.
    Thresholded,
    /// A press stays here, inside a `Drag`, `DragOnly`, `Thresholded`, or `Resize` element, and does nothing to the window.
    NoDrag,
    /// A press starts an OS/compositor-driven window resize from this edge or corner.
    Resize(crate::ResizeEdge),
}

impl WindowDrag {
    /// Whether this element moves the window on press (`El::window_drag`,
    /// `El::window_drag_only`, or `El::window_drag_thresholded`).
    #[inline(always)]
    #[doc(hidden)] pub const fn is_drag(self) -> bool {
        matches!(self, Self::Drag | Self::DragOnly | Self::Thresholded)
    }

    /// Whether a double press on this element zooms or minimises the window
    /// (`El::window_drag` or `El::window_drag_thresholded`).
    #[inline(always)]
    #[doc(hidden)] pub const fn allows_double_click(self) -> bool {
        matches!(self, Self::Drag | Self::Thresholded)
    }
}

const _: () = assert!(std::mem::size_of::<WindowDrag>() == 1);

/// Save and reset `live_only` / `local_only` / `retained_only` between two chained void handlers
/// so each runs with clean flags; finish with [`merge_chain_flags`] or [`restore_chain_flags`].
#[inline]
#[doc(hidden)] pub fn take_chain_flags(tx: &mut Tx) -> (bool, bool, bool) {
    let prev_live = std::mem::take(&mut tx.live_only);
    let prev_local = std::mem::take(&mut tx.local_only);
    let prev_retained = tx.take_cold(|cold| &mut cold.retained_only);
    (prev_live, prev_live || prev_local, !prev_live && prev_retained)
}

/// Meet the previous handler's saved flags with the second handler's flags: `live_only` holds
/// only when both stayed live-only, `local_only` holds only when both stayed local, and
/// `retained_only` holds only when both stayed retained-only (and neither was live-only).
#[inline]
#[doc(hidden)] pub fn merge_chain_flags(
    tx: &mut Tx,
    (prev_live, prev_local, prev_retained): (bool, bool, bool),
) {
    let next_live = tx.live_only;
    let next_local = tx.stays_local();
    let next_retained = !next_live && tx.cold().is_some_and(|c| c.retained_only);
    tx.live_only = prev_live && next_live;
    tx.local_only = !tx.live_only && prev_local && next_local;
    if !tx.live_only && prev_retained && next_retained {
        tx.cold_mut().retained_only = true;
    } else if let Some(cold) = tx.cold.as_deref_mut() {
        cold.retained_only = false;
    }
}

/// Restore flags previously saved by [`take_chain_flags`] when no second handler ran.
#[inline]
#[doc(hidden)] pub fn restore_chain_flags(
    tx: &mut Tx,
    (prev_live, prev_local, prev_retained): (bool, bool, bool),
) {
    tx.live_only = prev_live;
    tx.local_only = !prev_live && prev_local;
    if prev_retained && !prev_live {
        tx.cold_mut().retained_only = true;
    } else if let Some(cold) = tx.cold.as_deref_mut() {
        cold.retained_only = false;
    }
}

#[doc(hidden)] pub type A11yActionFn =
    Rc<dyn Fn(crate::states::States<'_>, &str, crate::a11y::Action, &mut Tx) -> bool>;
#[doc(hidden)] pub type A11yTextActionFn =
    Rc<dyn Fn(crate::states::States<'_>, crate::a11y::A11yTextAction, &mut Tx) -> bool>;
#[doc(hidden)] pub type MagicTapFn = Rc<dyn Fn(crate::states::States<'_>, &mut Tx) -> bool>;
pub type BackGestureFn = Rc<dyn Fn(crate::states::States<'_>, crate::BackGestureEvent, &mut Tx) -> bool>;
#[doc(hidden)] pub type AnimCompleteFn = Rc<dyn Fn(crate::states::States<'_>, u64, bool, &mut Tx)>;
pub type PressFn = Rc<dyn Fn(crate::states::States<'_>, &mut Tx)>;
#[doc(hidden)] pub type InputKeyFn =
    Rc<dyn Fn(crate::states::States<'_>, &crate::KeyEvent, &mut Tx) -> bool>;
#[doc(hidden)] pub type SetValueFn = Rc<dyn Fn(crate::states::States<'_>, f64, &mut Tx)>;
pub type StepFn = Rc<dyn Fn(crate::states::States<'_>, i32, &mut Tx)>;
#[doc(hidden)] pub type StepLimitFn = Rc<dyn Fn(crate::states::States<'_>, bool, &mut Tx)>;

#[doc(hidden)] pub type PointerFn = Rc<dyn Fn(crate::states::States<'_>, PointerEvent, &mut Tx)>;
pub type PointerMotionFn = Rc<dyn Fn(crate::states::States<'_>, [f32; 2], &mut Tx)>;
#[doc(hidden)] pub type AnyPressFn =
    Rc<dyn Fn(crate::states::States<'_>, crate::PointerButton, PointerEvent, &mut Tx)>;
#[doc(hidden)] pub type DragFn = Rc<dyn Fn(crate::states::States<'_>, &mut Drag, &mut Tx)>;
pub type DragOutFn = Rc<dyn Fn(crate::states::StatesRef<'_>) -> Option<crate::DragItem>>;
#[doc(hidden)] pub type DragActionFn = Rc<dyn Fn(crate::states::States<'_>, Option<crate::DragOperation>, &mut Tx)>;
#[doc(hidden)] pub type DragEndFn = Rc<dyn Fn(crate::states::States<'_>, crate::DragOutcome, &mut Tx)>;

impl El {
    /// On the root, receive native window activation/deactivation (not text-field focus).
    /// Also works on interactive overlays. Headless hosts may call Runtime::window_focus.
    #[inline]
    pub fn on_window_focus<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_window_focus_handler(BoolHandler::new(f))
    }

    /// Requests declarative pointer lock on this element for relative mouse-look (games, 3D
    /// viewports) on desktop windows, web browsers, and Android (API 26+).
    ///
    /// A primary mouse press whose primary target is this element captures the pointer (a press
    /// on a child control that handles primary input or on a covering element does not). While
    /// captured, the OS cursor is hidden whenever the window has focus, `pointer_move` and
    /// `pointer_leave` are ignored so the runtime pointer stays at the capturing press point,
    /// and relative mouse motion arrives as coalesced `[dx, dy]` deltas in logical points (right
    /// and down positive). Pressing Escape (after any drag cancel), losing window/tab focus,
    /// covering the element with a modal, disabling/marking it inert, or removing `pointer_lock`
    /// releases the capture. Call [`Tx::live_only`] when updating only [`Live`](crate::Live)
    /// camera values to skip view rebuilds.
    ///
    /// Platform behaviour:
    /// - **Windows**: grabs with `CursorGrabMode::Locked` (1×1 clip), falling back to `Confined`;
    ///   raw device motion (`WM_INPUT`) is divided by `scale_factor()`. If both modes fail, the
    ///   error is logged to stderr and raw device motion still arrives.
    /// - **macOS**: grabs with `CursorGrabMode::Locked` (`CGAssociateMouseAndMouseCursorPosition`);
    ///   `NSEvent` deltas are already in logical points.
    /// - **Wayland**: grabs with `CursorGrabMode::Locked` (`zwp_pointer_constraints_v1`), falling
    ///   back to `Confined`; `zwp_relative_pointer_v1` deltas are already in logical surface units.
    /// - **X11**: `Locked` is unsupported so it falls back to `CursorGrabMode::Confined`
    ///   (`xcb_grab_pointer`); XInput2 `RawMotion` counts are divided by `scale_factor()`.
    /// - **Web**: inside the primary press user gesture, calls plain `canvas.requestPointerLock()`
    ///   synchronously so the first click never depends on an asynchronous retry; once
    ///   `pointerlockchange` confirms the lock, upgrades in place to `{ unadjustedMovement: true }`
    ///   where supported (caching `NotSupportedError` so the plain lock stays intact and later
    ///   locks skip the upgrade).
    ///   [`Cx::pointer_locked`](crate::Cx::pointer_locked) stays `false` until the browser grants
    ///   lock (`pointerlockchange`), relative deltas come from `PointerEvent.movementX`/`movementY`
    ///   in CSS pixels (logical points, independent of `Cx::zoom`), and browser-driven exits
    ///   (Escape, which the browser handles without delivering a key event, or tab switch) end the
    ///   capture via `pointerlockchange`. If the browser refuses (no gesture, Chrome's post-Escape
    ///   cooldown, unfocused document, or `pointerlockerror`), `Cx::pointer_locked()` stays
    ///   `false`, normal pointer input continues without getting stuck, and a later press can try
    ///   again.
    /// - **Android (API 26+)**: requests capture asynchronously with
    ///   `View.requestPointerCapture()` (focusing the view if needed);
    ///   [`Cx::pointer_locked`](crate::Cx::pointer_locked) stays `false` until
    ///   `onPointerCaptureChange(true)`. Relative deltas (including batched historical samples)
    ///   come from `onCapturedPointerEvent` (`getX`/`getY` for `SOURCE_MOUSE_RELATIVE`,
    ///   `AXIS_RELATIVE_X`/`AXIS_RELATIVE_Y` for `SOURCE_TOUCHPAD`) divided by display density,
    ///   while captured mouse buttons and scroll wheel events stay pinned to the press point.
    ///   `onPointerCaptureChange(false)` or losing window focus ends the capture; on API < 26 or
    ///   when the window lacks focus, capture is unsupported/refused and `Cx::pointer_locked()`
    ///   stays `false`.
    /// - **iOS, Android API < 26, and native overlays**: unsupported; the element never captures
    ///   and `Cx::pointer_locked()` stays `false`.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Key, KeyEvent, Runtime, el};
    /// # #[derive(Default)] struct Cam { yaw: f32, pitch: f32 }
    /// # fn view(_: &Cam, _: &mut Cx<Cam>) -> El {
    /// #     el().key("viewport").size(200.0, 200.0)
    /// #         .pointer_lock(|s: &mut Cam, [dx, dy], _| { s.yaw += dx; s.pitch += dy; })
    /// # }
    /// let mut rt = Runtime::new(Cam::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// rt.pointer_down(100.0, 100.0);
    /// rt.pointer_motion(12.0, -3.0);
    /// rt.frame(0.0);
    /// assert!(rt.pointer_locked());
    /// assert_eq!((rt.state.yaw, rt.state.pitch), (12.0, -3.0));
    /// rt.key(KeyEvent::from(Key::Escape));
    /// assert!(!rt.pointer_locked());
    /// ```
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    pub fn pointer_lock<S: 'static>(
        self,
        f: impl Fn(&mut S, [f32; 2], &mut Tx) + 'static,
    ) -> Self {
        self.pointer_lock_handler(PointerLockHandler::new(f))
    }

    /// Marks this element's handlers and text edits as local to the active window in shared-state
    /// windows ([`App::shared_window`](crate::App::shared_window), [`Tx::open_shared_window`])
    /// and sibling web islands ([`WebIsland`](crate::WebIsland)).
    ///
    /// When `true`, running a handler or edit bound to this element—or to a descendant that does
    /// not override it with `local_only(false)`—commits this window's own view normally without
    /// bumping the shared revision or waking peer windows. This lets `Tx`-less handlers such as
    /// [`El::on_edit`], [`El::on_press`], [`El::on_hover`], and [`El::on_double_press`] (as well
    /// as typing, caret moves, pastes, and IME edits in a [`text_input`](crate::text_input)) stay
    /// local to the active window just like calling [`Tx::local_only`].
    ///
    /// Pass `false` on a descendant inside a `local_only(true)` subtree to restore shared-window
    /// invalidation for that control.
    pub fn local_only(mut self, local_only: bool) -> Self {
        self.handlers.local_only = Some(local_only);
        if let Some(input) = self
            .cold
            .get_mut_if_some()
            .and_then(|c| c.input.as_deref_mut())
        {
            input.local_only = local_only;
        }
        self
    }
}

pub(crate) mod zst_cache;
#[cfg(test)]
mod zst_cache_tests;
