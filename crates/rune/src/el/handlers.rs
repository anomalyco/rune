//! Handlers: queued, run between frames with `&mut S`.

mod drag_drop;
#[cfg(test)]
mod erased_extra_tests;
#[cfg(test)]
mod erased_tests;
mod handles;
#[cfg(test)]
mod handles_tests;
mod into_press;
#[cfg(test)]
mod into_press_tests;
pub(crate) mod keymap;
mod long_press;
mod observers;
mod pointer;
#[cfg(test)]
mod pointer_tests;
mod press_drag;
mod setters;
mod system_context_menu;
mod text;

pub use drag_drop::{
    AcceptsDragHandler, AcceptsPayloadHandler, DragPayloadHandler, DragPreviewHandler,
    DropFileHandlesHandler, DropFilesHandler, DropTextHandler, PayloadDragEndHandler,
    PayloadDragStartHandler, PayloadDropHandler, PayloadHoverHandler,
};
pub use handles::{
    A11yActionHandler, BoolHandler, DragHandler, EditLens, KeyHandler, LayoutHandler,
    MagnifyHandler, PhysicalInputHandler, PointerHandler, StepHandler, TxHandler, ValueHandler,
    WheelHandler,
};
pub use into_press::IntoPressHandler;
pub(crate) use keymap::ActionFn;
pub use keymap::ActionHandler;
pub use observers::{
    AnyPressHandler, ButtonHandler, DragEndHandler, GestureArenaHandler, RotateHandler,
    ScrollBoolHandler, ScrollSnapHandler, SelectionChangeHandler, SmartMagnifyHandler,
    SpellcheckLanguagesHandler, TouchHandler, VisibleRowsDetailHandler, VisibleRowsHandler,
};
pub(crate) use pointer::PointerTelemetry;
#[cfg(any(test, target_os = "ios"))]
pub(crate) use pointer::altitude_azimuth_to_tilt;
#[cfg(any(test, target_os = "android"))]
pub(crate) use pointer::android_tilt_orientation_to_tilt;
pub use pointer::{PointerEvent, PointerKind, PointerMetrics, PointerPress};
pub use system_context_menu::{SystemContextMenuActionHandler, SystemContextMenuBuildHandler};
pub(crate) use system_context_menu::{SystemContextMenuActionFn, SystemContextMenuBuildFn};
pub use text::{
    FieldMenuBuildHandler, FieldMenuPickHandler, InputCopyHandler, InputPasteHandler,
    InputPressHandler, LinkFocusHandler, LinkHandler, LinkHoverHandler, LinkSecondaryHandler, PasteContentHandler,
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
    pub(crate) const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Top, Self::Bottom];

    #[inline]
    pub(crate) const fn index(self) -> usize {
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
    pub(crate) data_xy: [f32; 2],
    /// Four-component scratch kept across one gesture's phases (e.g. starting size and offset).
    pub(crate) data_rect: [f32; 4],
    /// Which click of a run the press is, the same on every phase: 1, then 2 and 3 (and on, as
    /// AppKit's `clickCount`) for presses on this element each within the double-click
    /// interval and 4 pt of the one before. A press that drags past 4 pt ends the run. A text
    /// view selects by words on 2 and lines on 3, and extends by them as the drag moves.
    pub clicks: u32,
    pub(crate) cancelled: bool,
    pub(crate) escaped: bool,
    /// Resolved layout flow of the dragged element (`Flow::Rtl`).
    pub(crate) rtl: bool,
    /// Whether this gesture originated from touch input.
    pub(crate) touch: bool,
    /// The pointer in window points.
    pub(crate) window: [f32; 2],
    /// The pointer in desktop pixels, when a native window hosts the view.
    pub(crate) screen: Option<(i32, i32)>,
    /// The window edge an [`El::on_edge_drag`] swipe started from (`None` for [`El::on_drag`]).
    pub(crate) edge: Option<SwipeEdge>,
    /// The keyboard modifiers held when the press that started this gesture arrived.
    pub(crate) press_mods: crate::Mods,
    /// Pointer velocity in logical window points per second (`[0.0, 0.0]` on `Phase::Down`).
    pub(crate) velocity: [f32; 2],
    /// Event timestamp in seconds on the gesture's steady clock.
    pub(crate) time: f64,
    pub(crate) telemetry: PointerTelemetry,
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
}

/// What a press on an element does to the window (`El::window_drag`, `El::no_window_drag`,
/// `El::window_resize`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WindowDrag {
    /// Nothing of its own: a press goes to what's under it.
    #[default]
    None,
    /// A press moves the window, and a double press zooms it.
    Drag,
    /// A press stays here, inside a `Drag` or `Resize` element, and does nothing to the window.
    NoDrag,
    /// A press starts an OS/compositor-driven window resize from this edge or corner.
    Resize(crate::ResizeEdge),
}

const _: () = assert!(std::mem::size_of::<WindowDrag>() == 1);

/// Save and reset `live_only` / `local_only` between two chained void handlers so each runs
/// with clean flags; finish with [`merge_chain_flags`].
#[inline]
pub(crate) fn take_chain_flags(tx: &mut Tx) -> (bool, bool) {
    let prev_live = std::mem::take(&mut tx.live_only);
    let prev_local = prev_live || std::mem::take(&mut tx.local_only);
    (prev_live, prev_local)
}

/// Meet the previous handler's saved flags with the second handler's flags: `live_only` holds
/// only when both stayed live-only, and `local_only` holds only when both stayed local.
#[inline]
pub(crate) fn merge_chain_flags(tx: &mut Tx, (prev_live, prev_local): (bool, bool)) {
    let next_local = tx.stays_local();
    tx.live_only &= prev_live;
    tx.local_only = !tx.live_only && prev_local && next_local;
}

pub(crate) type A11yActionFn =
    Rc<dyn Fn(crate::states::States<'_>, &str, accesskit::Action, &mut Tx) -> bool>;
pub(crate) type MagicTapFn = Rc<dyn Fn(crate::states::States<'_>, &mut Tx) -> bool>;
pub(crate) type BackGestureFn = Rc<dyn Fn(crate::states::States<'_>, crate::BackGestureEvent, &mut Tx) -> bool>;
pub(crate) type AnimCompleteFn = Rc<dyn Fn(crate::states::States<'_>, u64, bool, &mut Tx)>;
pub(crate) type PressFn = Rc<dyn Fn(crate::states::States<'_>, &mut Tx)>;
pub(crate) type InputKeyFn =
    Rc<dyn Fn(crate::states::States<'_>, &crate::KeyEvent, &mut Tx) -> bool>;
pub(crate) type SetValueFn = Rc<dyn Fn(crate::states::States<'_>, f64, &mut Tx)>;
pub(crate) type StepFn = Rc<dyn Fn(crate::states::States<'_>, i32, &mut Tx)>;
pub(crate) type StepLimitFn = Rc<dyn Fn(crate::states::States<'_>, bool, &mut Tx)>;

pub(crate) type PointerFn = Rc<dyn Fn(crate::states::States<'_>, PointerEvent, &mut Tx)>;
pub(crate) type PointerMotionFn = Rc<dyn Fn(crate::states::States<'_>, [f32; 2], &mut Tx)>;
pub(crate) type AnyPressFn =
    Rc<dyn Fn(crate::states::States<'_>, crate::PointerButton, PointerEvent, &mut Tx)>;
pub(crate) type DragFn = Rc<dyn Fn(crate::states::States<'_>, &mut Drag, &mut Tx)>;
pub(crate) type DragOutFn = Rc<dyn Fn(crate::states::StatesRef<'_>) -> Option<crate::DragItem>>;
pub(crate) type DragEndFn = Rc<dyn Fn(crate::states::States<'_>, crate::DragOutcome, &mut Tx)>;

impl El {
    /// On the root, receive native window activation/deactivation (not text-field focus).
    /// Also works on interactive overlays. Headless hosts may call Runtime::window_focus.
    #[inline]
    pub fn on_window_focus<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_window_focus_handler(BoolHandler::new(f))
    }

    /// Requests declarative pointer lock on this element for relative mouse-look (games, 3D
    /// viewports) on desktop windows and web browsers.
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
    /// - **iOS and native overlays**: unsupported; the element never captures and
    ///   `Cx::pointer_locked()` stays `false`.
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
    #[track_caller]
    pub fn pointer_lock<S: 'static>(
        mut self,
        f: impl Fn(&mut S, [f32; 2], &mut Tx) + 'static,
    ) -> Self {
        self.handlers.pointer_lock =
            Some(Rc::new(move |s, delta, tx| f(downcast::<S>(s), delta, tx)));
        #[cfg(debug_assertions)]
        {
            self.handlers.sites.pointer_lock = Some(std::panic::Location::caller());
        }
        self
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

#[inline]
fn rc_closure_bytes<T: ?Sized>(rc: &Rc<T>) -> usize {
    (2 * std::mem::size_of::<usize>()).saturating_add(std::mem::size_of_val(&**rc))
}

#[inline]
fn opt_rc_closure_bytes<T: ?Sized>(opt: &Option<Rc<T>>) -> usize {
    opt.as_ref().map_or(0, rc_closure_bytes)
}

impl Handlers {
    /// Dynamic heap bytes of inline hot `Rc<dyn Fn...>` closures directly on [`Handlers`]
    /// (excluding [`Handlers::rare`], which may be shared independently via `Cold<HandlersRare>`).
    ///
    /// Intended for `procwatch::Gauge::heap` accounting when `procwatch::gauges_enabled()` is true.
    pub(crate) fn inline_closure_heap_bytes(&self) -> usize {
        opt_rc_closure_bytes(&self.on_press)
            .saturating_add(opt_rc_closure_bytes(&self.on_secondary_press))
            .saturating_add(opt_rc_closure_bytes(&self.on_hover))
            .saturating_add(opt_rc_closure_bytes(&self.on_hover_change))
    }

    /// Number of populated `Rc<dyn Fn...>` closure slots across inline [`Handlers`] and
    /// [`Handlers::rare`], matching the closure slots estimated by `seal_memo_el`.
    pub(crate) fn closure_count(&self) -> usize {
        let inline = usize::from(self.on_press.is_some())
            + usize::from(self.on_secondary_press.is_some())
            + usize::from(self.on_hover.is_some())
            + usize::from(self.on_hover_change.is_some());
        inline.saturating_add(self.rare.get().map_or(0, HandlersRare::closure_count))
    }

    /// Dynamic heap bytes of all `Rc<dyn Fn...>` closures held by [`Handlers`] (including
    /// [`Handlers::rare`] when present), computed via `std::mem::size_of_val(&**rc)` plus each
    /// `Rc` strong/weak control header. Call only when `procwatch::gauges_enabled()` is true.
    pub(crate) fn closure_heap_bytes(&self) -> usize {
        self.inline_closure_heap_bytes()
            .saturating_add(self.rare.get().map_or(0, HandlersRare::closure_heap_bytes))
    }
}

impl HandlersRare {
    /// Number of populated `Rc<dyn Fn...>` closure slots inside [`HandlersRare`].
    pub(crate) fn closure_count(&self) -> usize {
        let mut count = usize::from(self.on_a11y_action.is_some())
            + usize::from(self.on_magic_tap.is_some())
            + usize::from(self.on_paste.is_some())
            + usize::from(self.on_window_focus.is_some())
            + usize::from(self.on_spellcheck.is_some())
            + usize::from(self.on_spellcheck_languages.is_some())
            + usize::from(self.on_escape.is_some())
            + usize::from(self.on_back_gesture.is_some())
            + usize::from(self.key_layer.is_some())
            + usize::from(self.key_layer_up.is_some())
            + usize::from(self.menu_bar_key.is_some())
            + usize::from(self.menu_shortcut.is_some())
            + usize::from(self.menu_shortcut_fallback.is_some())
            + usize::from(self.on_double_press.is_some())
            + usize::from(self.on_middle_press.is_some())
            + usize::from(self.on_any_press.is_some())
            + usize::from(self.on_pressing_change.is_some())
            + usize::from(self.on_focus_change.is_some())
            + usize::from(self.on_focus_within_change.is_some())
            + usize::from(self.on_pointer_move.is_some())
            + usize::from(self.pointer_lock.is_some())
            + usize::from(self.on_drag.is_some())
            + usize::from(self.drag_out.is_some())
            + usize::from(self.on_drag_start.is_some())
            + usize::from(self.on_drag_end.is_some())
            + usize::from(self.on_at_bottom.is_some())
            + usize::from(self.on_scroll_snap.is_some())
            + usize::from(self.on_growth_settled.is_some())
            + usize::from(self.on_anim_complete.is_some())
            + usize::from(self.on_far_from_bottom.is_some())
            + usize::from(self.on_near_top.is_some())
            + usize::from(self.on_visible_rows.is_some())
            + usize::from(self.on_fully_visible_rows.is_some())
            + usize::from(self.on_visible_rows_detail.is_some())
            + usize::from(self.on_layout.is_some())
            + usize::from(self.on_screen_layout.is_some())
            + usize::from(self.on_drawn_layout.is_some())
            + usize::from(self.on_visible.is_some())
            + usize::from(self.on_mount.is_some())
            + usize::from(self.on_scroll_offset.is_some())
            + usize::from(self.selection_copy.is_some())
            + usize::from(self.selection_copy_html.is_some())
            + usize::from(self.virtual_document_copy.is_some())
            + usize::from(self.on_selection_change.is_some());
        if let Some(m) = &self.modal {
            count += usize::from(m.dismiss.is_some());
        }
        if let Some(acts) = self.custom_a11y_actions.as_deref() {
            count += acts.len();
        }
        if let Some(mp) = self.modified_presses.as_deref() {
            count += mp.len();
        }
        if let Some(g) = self.gestures.as_deref() {
            count += usize::from(g.wheel.is_some())
                + usize::from(g.magnify.is_some())
                + usize::from(g.rotate.is_some())
                + usize::from(g.smart_magnify.is_some())
                + usize::from(g.button.is_some())
                + usize::from(g.touch.is_some())
                + if g.gesture_arena.is_some() { 2 } else { 0 };
        }
        if let Some(e) = self.edge_drags.as_deref() {
            count += e.0.iter().filter(|slot| slot.is_some()).count();
        }
        if let Some(lp) = self.long_press.as_deref() {
            count += usize::from(lp.on_press.is_some()) + usize::from(lp.on_drag.is_some());
        }
        if self.system_context_menu.is_some() {
            count += 2;
        }
        if let Some(k) = self.keymap.as_deref() {
            count += k.actions.len();
        }
        if let Some(d) = self.drop.as_deref() {
            count += usize::from(d.on_drop.is_some())
                + usize::from(d.on_drop_handles.is_some())
                + usize::from(d.on_drop_text.is_some())
                + usize::from(d.accepts.is_some())
                + usize::from(d.accepts_drag.is_some())
                + usize::from(d.feedback.is_some())
                + usize::from(d.on_hover.is_some())
                + usize::from(d.on_reject.is_some())
                + usize::from(d.on_reject_handles.is_some())
                + usize::from(d.on_reject_hover.is_some())
                + usize::from(d.on_move.is_some())
                + usize::from(d.on_hover_within.is_some())
                + usize::from(d.on_move_within.is_some());
        }
        if let Some(ad) = self.app_drag.as_deref() {
            count += usize::from(ad.payload.is_some())
                + usize::from(ad.preview_el.is_some())
                + usize::from(ad.on_start.is_some())
                + usize::from(ad.on_end.is_some());
        }
        if let Some(ad) = self.app_drop.as_deref() {
            count += usize::from(ad.accepts.is_some())
                + usize::from(ad.on_hover.is_some())
                + match &ad.drops {
                    crate::app_drag::PayloadDropSlot::None => 0,
                    crate::app_drag::PayloadDropSlot::Untyped(_)
                    | crate::app_drag::PayloadDropSlot::TypedOne(_, _) => 1,
                    crate::app_drag::PayloadDropSlot::TypedMany(list) => list.len(),
                };
        }
        if self.on_intersection.is_some() {
            count += 1;
        }
        count
    }

    /// Dynamic heap bytes of all `Rc<dyn Fn...>` closures held inside [`HandlersRare`].
    pub(crate) fn closure_heap_bytes(&self) -> usize {
        let mut bytes = opt_rc_closure_bytes(&self.on_a11y_action)
            .saturating_add(opt_rc_closure_bytes(&self.on_magic_tap))
            .saturating_add(opt_rc_closure_bytes(&self.on_window_focus))
            .saturating_add(opt_rc_closure_bytes(&self.on_spellcheck_languages))
            .saturating_add(opt_rc_closure_bytes(&self.on_escape))
            .saturating_add(opt_rc_closure_bytes(&self.on_back_gesture))
            .saturating_add(opt_rc_closure_bytes(&self.key_layer))
            .saturating_add(opt_rc_closure_bytes(&self.key_layer_up))
            .saturating_add(opt_rc_closure_bytes(&self.menu_bar_key))
            .saturating_add(opt_rc_closure_bytes(&self.menu_shortcut))
            .saturating_add(opt_rc_closure_bytes(&self.menu_shortcut_fallback))
            .saturating_add(opt_rc_closure_bytes(&self.on_double_press))
            .saturating_add(opt_rc_closure_bytes(&self.on_middle_press))
            .saturating_add(opt_rc_closure_bytes(&self.on_any_press))
            .saturating_add(opt_rc_closure_bytes(&self.on_pressing_change))
            .saturating_add(opt_rc_closure_bytes(&self.on_focus_change))
            .saturating_add(opt_rc_closure_bytes(&self.on_focus_within_change))
            .saturating_add(opt_rc_closure_bytes(&self.on_pointer_move))
            .saturating_add(opt_rc_closure_bytes(&self.pointer_lock))
            .saturating_add(opt_rc_closure_bytes(&self.on_drag))
            .saturating_add(opt_rc_closure_bytes(&self.drag_out))
            .saturating_add(opt_rc_closure_bytes(&self.on_drag_start))
            .saturating_add(opt_rc_closure_bytes(&self.on_drag_end))
            .saturating_add(opt_rc_closure_bytes(&self.on_at_bottom))
            .saturating_add(opt_rc_closure_bytes(&self.on_scroll_snap))
            .saturating_add(opt_rc_closure_bytes(&self.on_growth_settled))
            .saturating_add(opt_rc_closure_bytes(&self.on_anim_complete))
            .saturating_add(opt_rc_closure_bytes(&self.on_visible_rows))
            .saturating_add(opt_rc_closure_bytes(&self.on_fully_visible_rows))
            .saturating_add(opt_rc_closure_bytes(&self.on_visible_rows_detail))
            .saturating_add(opt_rc_closure_bytes(&self.on_layout))
            .saturating_add(opt_rc_closure_bytes(&self.on_screen_layout))
            .saturating_add(opt_rc_closure_bytes(&self.on_drawn_layout))
            .saturating_add(opt_rc_closure_bytes(&self.on_visible))
            .saturating_add(opt_rc_closure_bytes(&self.on_mount))
            .saturating_add(opt_rc_closure_bytes(&self.on_scroll_offset))
            .saturating_add(opt_rc_closure_bytes(&self.selection_copy))
            .saturating_add(opt_rc_closure_bytes(&self.selection_copy_html))
            .saturating_add(opt_rc_closure_bytes(&self.on_selection_change));
        if let Some(p) = &self.on_paste {
            bytes = bytes.saturating_add(rc_closure_bytes(&p.call));
        }
        if let Some((_, f)) = &self.on_spellcheck {
            bytes = bytes.saturating_add(rc_closure_bytes(f));
        }
        if let Some((_, _, f)) = &self.on_far_from_bottom {
            bytes = bytes.saturating_add(rc_closure_bytes(f));
        }
        if let Some((_, f)) = &self.on_near_top {
            bytes = bytes.saturating_add(rc_closure_bytes(f));
        }
        if let Some(v) = &self.virtual_document_copy {
            bytes = bytes.saturating_add(rc_closure_bytes(&v.call));
        }
        if let Some(m) = &self.modal {
            bytes = bytes.saturating_add(opt_rc_closure_bytes(&m.dismiss));
        }
        if let Some(acts) = self.custom_a11y_actions.as_deref() {
            for a in acts {
                bytes = bytes.saturating_add(rc_closure_bytes(&a.handler));
            }
        }
        if let Some(mp) = self.modified_presses.as_deref() {
            for m in mp {
                bytes = bytes.saturating_add(rc_closure_bytes(&m.handler));
            }
        }
        if let Some(g) = self.gestures.as_deref() {
            bytes = bytes
                .saturating_add(opt_rc_closure_bytes(&g.wheel))
                .saturating_add(opt_rc_closure_bytes(&g.magnify))
                .saturating_add(opt_rc_closure_bytes(&g.rotate))
                .saturating_add(opt_rc_closure_bytes(&g.smart_magnify))
                .saturating_add(opt_rc_closure_bytes(&g.button))
                .saturating_add(opt_rc_closure_bytes(&g.touch));
            if let Some(arena) = g.gesture_arena.as_deref() {
                bytes = bytes
                    .saturating_add(rc_closure_bytes(&arena.setup))
                    .saturating_add(rc_closure_bytes(&arena.handler));
            }
        }
        if let Some(e) = self.edge_drags.as_deref() {
            for slot in &e.0 {
                if let Some((_, f)) = slot {
                    bytes = bytes.saturating_add(rc_closure_bytes(f));
                }
            }
        }
        if let Some(lp) = self.long_press.as_deref() {
            bytes = bytes
                .saturating_add(opt_rc_closure_bytes(&lp.on_press))
                .saturating_add(opt_rc_closure_bytes(&lp.on_drag));
        }
        if let Some(scm) = self.system_context_menu.as_deref() {
            bytes = bytes
                .saturating_add(rc_closure_bytes(&scm.build))
                .saturating_add(rc_closure_bytes(&scm.on_action));
        }
        if let Some(k) = self.keymap.as_deref() {
            for a in &k.actions {
                bytes = bytes.saturating_add(rc_closure_bytes(&a.handler));
            }
        }
        if let Some(d) = self.drop.as_deref() {
            bytes = bytes
                .saturating_add(opt_rc_closure_bytes(&d.on_drop))
                .saturating_add(opt_rc_closure_bytes(&d.on_drop_handles))
                .saturating_add(opt_rc_closure_bytes(&d.on_drop_text))
                .saturating_add(opt_rc_closure_bytes(&d.accepts))
                .saturating_add(opt_rc_closure_bytes(&d.accepts_drag))
                .saturating_add(opt_rc_closure_bytes(&d.feedback))
                .saturating_add(opt_rc_closure_bytes(&d.on_hover))
                .saturating_add(opt_rc_closure_bytes(&d.on_reject))
                .saturating_add(opt_rc_closure_bytes(&d.on_reject_handles))
                .saturating_add(opt_rc_closure_bytes(&d.on_reject_hover))
                .saturating_add(opt_rc_closure_bytes(&d.on_move))
                .saturating_add(opt_rc_closure_bytes(&d.on_hover_within))
                .saturating_add(opt_rc_closure_bytes(&d.on_move_within));
        }
        if let Some(ad) = self.app_drag.as_deref() {
            bytes = bytes
                .saturating_add(opt_rc_closure_bytes(&ad.payload))
                .saturating_add(opt_rc_closure_bytes(&ad.preview_el))
                .saturating_add(opt_rc_closure_bytes(&ad.on_start))
                .saturating_add(opt_rc_closure_bytes(&ad.on_end));
        }
        if let Some(ad) = self.app_drop.as_deref() {
            bytes = bytes
                .saturating_add(opt_rc_closure_bytes(&ad.accepts))
                .saturating_add(opt_rc_closure_bytes(&ad.on_hover));
            match &ad.drops {
                crate::app_drag::PayloadDropSlot::None => {}
                crate::app_drag::PayloadDropSlot::Untyped(f)
                | crate::app_drag::PayloadDropSlot::TypedOne(_, f) => {
                    bytes = bytes.saturating_add(rc_closure_bytes(f));
                }
                crate::app_drag::PayloadDropSlot::TypedMany(list) => {
                    for (_, f) in list {
                        bytes = bytes.saturating_add(rc_closure_bytes(f));
                    }
                }
            }
        }
        if let Some(obs) = self.on_intersection.as_deref() {
            bytes = bytes.saturating_add(rc_closure_bytes(&obs.handler));
        }
        bytes
    }
}

#[cfg(test)]
mod closure_heap_tests {
    use super::*;

    #[test]
    fn handlers_closure_heap_bytes_reflects_captured_closure_size() {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let plain = crate::el();
        assert!(plain.handlers.get().is_none());

        let small_el = crate::el().on_press(|_: &mut ()| {});
        let small = small_el.handlers.get().unwrap();
        assert_eq!(small.closure_count(), 1);
        assert_eq!(small.closure_heap_bytes(), rc_hdr);

        let payload = [42u8; 256];
        let big_el = crate::el()
            .on_press(move |_: &mut ()| {
                std::hint::black_box(payload);
            })
            .on_double_press(move |_: &mut ()| {
                std::hint::black_box(payload);
            })
            .on_paste(move |_: &mut (), _: &str, _: &mut Tx| {
                std::hint::black_box(payload);
            });
        let big = big_el.handlers.get().unwrap();
        assert_eq!(big.closure_count(), 3);
        assert!(
            big.inline_closure_heap_bytes() >= rc_hdr + 256,
            "inline on_press capture must be measured: {}",
            big.inline_closure_heap_bytes(),
        );
        assert!(
            big.closure_heap_bytes() >= 3 * (rc_hdr + 256),
            "inline + rare closure captures must be measured: {}",
            big.closure_heap_bytes(),
        );
    }
}
