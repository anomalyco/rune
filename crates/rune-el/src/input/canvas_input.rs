//! Input a canvas app needs beyond presses and scrolling: wheel deltas an element takes before
//! any scroll view does, trackpad pinch, rotation and smart magnify, the middle and other mouse
//! buttons, and key releases. Runtime dispatch is in `runtime/input/gesture.rs`.
use std::rc::Rc;

use crate::{El, KeyEvent, Mods, Tx};

macro_rules! gesture_event_builders {
    (
        $ty:ident, $noun:literal, $zero:literal;
        $($(#[$meta:meta])* $field:ident: $fty:ty;)*
    ) => {
        pub fn at(mut self, x: f32, y: f32) -> Self { self.x = x; self.y = y; self }
        pub fn phase(mut self, phase: GesturePhase) -> Self { self.phase = phase; self }
        #[doc = concat!(
            "Marks this ", $noun, "'s terminal event as system-cancelled (`",
            stringify!($ty), "::cancelled`) rather than a normal user lift.\n\n",
            "```\nuse rune::{GesturePhase, ", stringify!($ty), "};\n\n",
            "let ev = ", stringify!($ty), "::new(", $zero, ").phase(GesturePhase::Ended).cancelled(true);\n",
            "assert!(ev.cancelled);\n",
            "assert!(!", stringify!($ty), "::new(", $zero, ").phase(GesturePhase::Ended).cancelled);\n```"
        )]
        pub fn cancelled(mut self, cancelled: bool) -> Self { self.cancelled = cancelled; self }
        $(
            $(#[$meta])*
            pub fn $field(mut self, $field: $fty) -> Self { self.$field = $field; self }
        )*
    };
}

macro_rules! canvas_handlers {
    (@state $(#[$meta:meta])* $name:ident -> $field:ident: $ev:ty) => {
        $(#[$meta])*
        pub fn $name<S: 'static>(mut self, f: impl Fn(&mut S, $ev, &mut Tx) -> bool + 'static) -> Self {
            struct Tag;
            self.canvas_input().$field = Some(crate::el::handlers::zst_cache::cached_canvas_state::<Tag, S, $ev, _>(f));
            self
        }
    };
    (@any $(#[$meta:meta])* $name:ident -> $field:ident: $ev:ty) => {
        $(#[$meta])*
        pub fn $name(mut self, f: impl Fn($ev, &mut Tx) -> bool + 'static) -> Self {
            struct Tag;
            self.canvas_input().$field = Some(crate::el::handlers::zst_cache::cached_canvas_any::<Tag, $ev, _>(f));
            self
        }
    };
    ($($(#[$meta:meta])* $kind:ident $name:ident -> $field:ident: $ev:ty;)*) => {
        $(canvas_handlers!(@$kind $(#[$meta])* $name -> $field: $ev);)*
    };
}

/// Per-call wheel routing override requested inside an [`El::on_wheel`] handler via
/// [`Tx::forward_wheel_to`] or [`Tx::release_wheel_owner`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WheelRoute {
    /// Hand the current wheel event and gesture ownership to the nearest-scope viewport named here.
    ForwardTo(String),
    /// Drop `WheelOwner::Handler` and re-dispatch against the live hit chain under the pointer.
    Release,
}

/// Where a wheel or trackpad gesture is. A mouse wheel, which reports no phases, is always
/// `Moved`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GesturePhase {
    /// The fingers touched down (or momentum began).
    Began,
    #[default]
    Moved,
    /// The fingers lifted or the system cancelled the gesture. Its delta is often zero.
    ///
    /// When the system cancelled the gesture rather than the fingers lifting, `cancelled` is
    /// `true` on [`WheelEvent::cancelled`], [`MagnifyEvent::cancelled`], or
    /// [`RotateEvent::cancelled`].
    Ended,
}

/// A wheel or trackpad scroll an [`El::on_wheel`] handler sees.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WheelEvent {
    /// Points to move content by, positive moving it right and down (the fingers' direction
    /// with natural scrolling).
    pub dx: f32,
    pub dy: f32,
    /// The pointer in the handling element's own layout points: from its top-left as drawn,
    /// divided by any scale it draws at (a canvas camera's `live_scale`).
    pub x: f32,
    pub y: f32,
    pub mods: Mods,
    pub phase: GesturePhase,
    /// The system cancelled the gesture rather than the user lifting their fingers (paired with
    /// [`GesturePhase::Ended`]). Defaults to `false`.
    pub cancelled: bool,
    /// The content is coasting after the fingers lifted (macOS momentum).
    pub momentum: bool,
    momentum_known: bool,
    /// Point-precise deltas (a trackpad or a free-spinning wheel), rather than the line steps of
    /// a notched mouse wheel, which an app may want to smooth.
    pub precise: bool,
    /// Mouse-wheel notch (including fractional steps from high-resolution or OS-accelerated wheels
    /// when identified) on platforms whose browsers ease them (`Runtime::set_wheel_glide`).
    pub notch: bool,
    /// It came from a two-finger touchscreen pan rather than a mouse wheel or trackpad scroll.
    /// Touch pan deltas reach [`El::on_wheel`] handlers only (locked to the `Began` owner) and
    /// never fall through to scroll views.
    pub touch: bool,
    /// Raw vertical wheel line-delta notches (positive moving content down), independent of OS
    /// scroll-lines scaling and preserved under Shift-to-horizontal re-routing and page-scroll
    /// modes (Windows `WHEEL_PAGESCROLL`). For browser `DOM_DELTA_PAGE` events ([`Self::page`]
    /// is `true`), holds the raw vertical page count. `None` for point-precise deltas (trackpads,
    /// `DOM_DELTA_PIXEL`, touch pans).
    pub ticks: Option<f32>,
    /// Raw horizontal wheel line-delta notches (positive moving content right), independent of OS
    /// scroll-chars scaling (`SPI_GETWHEELSCROLLCHARS`) and distinct from Shift-routed vertical
    /// deltas (`0.0` for vertical-only wheels). For browser `DOM_DELTA_PAGE` events
    /// ([`Self::page`] is `true`), holds the raw horizontal page count. `None` for point-precise
    /// deltas (trackpads, `DOM_DELTA_PIXEL` without a unique notch count, touch pans).
    pub ticks_x: Option<f32>,
    /// Pre-shift vertical delta in view points when Shift re-routed a vertical wheel delta into
    /// [`Self::dx`]; `None` when no Shift re-routing occurred (fall back to [`Self::dy`]). Always
    /// in view points—never mixed with raw notch counts—and computed along the vertical axis for
    /// page-scroll events (viewport or scroller height rather than width).
    pub unrouted_dy: Option<f32>,
    /// It came from a page-granularity wheel event (Windows
    /// `SPI_GETWHEELSCROLLLINES == WHEEL_PAGESCROLL` or browser `WheelEvent.DOM_DELTA_PAGE`).
    pub page: bool,
    /// Whether the OS inverted this event's deltas from the device's physical movement (natural
    /// scrolling): `NSEvent.isDirectionInvertedFromDevice` on macOS, Safari's
    /// `webkitDirectionInvertedFromDevice` on the web, and `None` where the platform does not say.
    pub inverted: Option<bool>,
    /// Timestamp of this wheel event in seconds on a steady clock, or `None` when constructed
    /// without an explicit timestamp before dispatch.
    ///
    /// On dispatch, `None` (or a non-finite value) is populated automatically: from the window
    /// clock in seconds ([`Tx::clock`](crate::Tx::clock)'s epoch: on macOS the `NSEvent` timestamp
    /// mapped onto `wall_start`, elsewhere arrival time, and headless the virtual clock), or for
    /// two-finger touch pans (`Self::touch == true`) from the active
    /// [`Runtime::touch`](crate::Runtime::touch) `time`. An explicit finite value set with
    /// [`Self::time()`] is preserved verbatim so coalesced headless events keep their own times.
    pub time: Option<f64>,
}

impl WheelEvent {
    /// A delta of (dx, dy) points. Hand it to [`crate::Runtime::wheel_event`] with
    /// [`WheelEvent::at`] in window points.
    pub fn new(dx: f32, dy: f32) -> Self { Self { dx, dy, ..Self::default() } }
    /// Marks this event as post-lift coasting momentum (`WheelEvent::momentum`), such as macOS
    /// trackpad inertia, overriding timing-based momentum inference for both `true` and `false`.
    ///
    /// ```
    /// use rune::{GesturePhase, WheelEvent};
    ///
    /// let ev = WheelEvent::new(0.0, -4.0).phase(GesturePhase::Moved).momentum(true);
    /// assert!(ev.momentum);
    /// assert!(!WheelEvent::new(0.0, -4.0).momentum);
    /// ```
    pub fn momentum(mut self, momentum: bool) -> Self { self.momentum = momentum; self.momentum_known = true; self }
    #[doc(hidden)] #[inline] pub fn explicit_momentum(self) -> Option<bool> { (self.momentum_known || self.momentum).then_some(self.momentum) }
    gesture_event_builders! {
        WheelEvent, "gesture", "0.0, 0.0";
        mods: Mods;
        precise: bool;
        notch: bool;
        /// Marks this event as a two-finger touchscreen pan delta (`WheelEvent::touch`).
        ///
        /// ```
        /// use rune::WheelEvent;
        ///
        /// let ev = WheelEvent::new(12.0, -8.0).touch(true);
        /// assert!(ev.touch);
        /// assert!(!WheelEvent::new(12.0, -8.0).touch);
        /// ```
        touch: bool;
        /// Sets raw vertical line-delta notches (`WheelEvent::ticks`).
        ///
        /// ```
        /// use rune::WheelEvent;
        ///
        /// let ev = WheelEvent::new(-100.0, 0.0).ticks(Some(-1.0));
        /// assert_eq!(ev.ticks, Some(-1.0));
        /// assert_eq!(WheelEvent::new(0.0, -12.0).ticks, None);
        /// ```
        ticks: Option<f32>;
        /// Sets raw horizontal line-delta notches (`WheelEvent::ticks_x`).
        ///
        /// ```
        /// use rune::WheelEvent;
        ///
        /// let ev = WheelEvent::new(-100.0, 0.0).ticks_x(Some(-1.0));
        /// assert_eq!(ev.ticks_x, Some(-1.0));
        /// assert_eq!(WheelEvent::new(-12.0, 0.0).ticks_x, None);
        /// ```
        ticks_x: Option<f32>;
        /// Sets the pre-shift vertical delta in view points (`WheelEvent::unrouted_dy`).
        ///
        /// ```
        /// use rune::WheelEvent;
        ///
        /// let ev = WheelEvent::new(-100.0, 0.0).unrouted_dy(Some(-100.0));
        /// assert_eq!(ev.unrouted_dy, Some(-100.0));
        /// assert_eq!(ev.unrouted_dy.unwrap_or(ev.dy), -100.0);
        /// assert_eq!(WheelEvent::new(0.0, -12.0).unrouted_dy, None);
        /// ```
        unrouted_dy: Option<f32>;
        /// Marks this event as page-granularity scrolling (`WheelEvent::page`), such as Windows
        /// `WHEEL_PAGESCROLL` or browser `DOM_DELTA_PAGE`.
        ///
        /// ```
        /// use rune::WheelEvent;
        ///
        /// let ev = WheelEvent::new(0.0, -350.0).page(true).ticks(Some(-1.0));
        /// assert!(ev.page);
        /// assert!(!WheelEvent::new(0.0, -100.0).page);
        /// ```
        page: bool;
        /// Sets whether the OS inverted this event's deltas from the device's movement
        /// (`WheelEvent::inverted`, i.e. natural scrolling).
        inverted: Option<bool>;
        /// Sets the event timestamp in seconds on a steady clock (`WheelEvent::time`).
        ///
        /// Leave `None` (the default) for the runtime to stamp the event on dispatch from the active
        /// input clock (or active touch timestamp when `Self::touch` is `true`). Pass `Some(t)`
        /// with a finite `t` to preserve an explicit timestamp across coalesced headless events.
        ///
        /// ```
        /// use rune::WheelEvent;
        ///
        /// let ev = WheelEvent::new(0.0, -12.0).time(Some(0.016));
        /// assert_eq!(ev.time, Some(0.016));
        /// assert_eq!(WheelEvent::new(0.0, -12.0).time, None);
        /// ```
        time: Option<f64>;
    }
}

/// A pinch an [`El::on_magnify`] handler sees.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MagnifyEvent {
    /// The change in magnification: scale by `1.0 + delta`. Positive zooms in.
    pub delta: f32,
    /// The pointer in the handling element's own layout points: from its top-left as drawn,
    /// divided by any scale it draws at (a canvas camera's `live_scale`).
    pub x: f32,
    pub y: f32,
    pub phase: GesturePhase,
    /// The system cancelled the pinch rather than the user lifting their fingers (paired with
    /// [`GesturePhase::Ended`]). Defaults to `false`.
    pub cancelled: bool,
    /// It came from Ctrl + wheel (a mouse wheel, or a two-finger scroll with Ctrl held), not a
    /// pinch gesture. For line-delta wheel notches, `delta` is `1.2^ticks - 1` (+0.2 per forward
    /// notch, independent of OS scroll-lines settings, matching Chromium); for pixel-precise
    /// deltas, `delta` is `dy / 200`.
    pub wheel: bool,
    /// Raw vertical wheel line-delta notches (positive zooms in) when [`Self::wheel`] came from a
    /// notched mouse wheel (`delta = 1.2^ticks - 1`); `None` for pixel-precise Ctrl + scroll and
    /// native trackpad/touchscreen pinches.
    pub ticks: Option<f32>,
}

impl MagnifyEvent {
    /// A pinch of `delta`. Hand it to [`crate::Runtime::magnify_event`] with
    /// [`MagnifyEvent::at`] in window points.
    pub fn new(delta: f32) -> Self { Self { delta, ..Self::default() } }
    gesture_event_builders! {
        MagnifyEvent, "pinch", "0.0";
        /// Marks this event as coming from Ctrl + wheel (`MagnifyEvent::wheel`) rather than a
        /// trackpad or touchscreen pinch gesture.
        ///
        /// ```
        /// use rune::MagnifyEvent;
        ///
        /// let ev = MagnifyEvent::new(0.2).wheel(true);
        /// assert!(ev.wheel);
        /// assert!(!MagnifyEvent::new(0.2).wheel);
        /// ```
        wheel: bool;
        /// Sets raw vertical line-delta notches (`MagnifyEvent::ticks`).
        ///
        /// ```
        /// use rune::MagnifyEvent;
        ///
        /// let ev = MagnifyEvent::new(0.2).wheel(true).ticks(Some(1.0));
        /// assert_eq!(ev.ticks, Some(1.0));
        /// assert_eq!(MagnifyEvent::new(0.2).ticks, None);
        /// ```
        ticks: Option<f32>;
    }
}

/// A two-finger rotation an [`El::on_rotate`] handler sees.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RotateEvent {
    /// Degrees turned since the last event, positive counterclockwise.
    pub degrees: f32,
    pub x: f32,
    pub y: f32,
    pub phase: GesturePhase,
    /// The system cancelled the rotation rather than the user lifting their fingers (paired with
    /// [`GesturePhase::Ended`]). Defaults to `false`.
    pub cancelled: bool,
}

impl RotateEvent {
    pub fn new(degrees: f32) -> Self { Self { degrees, ..Self::default() } }
    gesture_event_builders! { RotateEvent, "rotation", "0.0"; }
}

/// A raw per-finger touch contact delivered to [`El::on_touch`], [`El::on_touch_any`], and
/// [`El::on_touch_handler`].
///
/// Coordinates (`x`, `y`, `start_x`, `start_y`) and layout size (`w`, `h`) are in the handling
/// element's own layout points—from its top-left as drawn, mapped through ancestor scale,
/// scroll, `live_offset`, `live_scale`, and rotation transforms (`to_local` /
/// `unturned_box_and_point`). `window_x` and `window_y` give the same contact in window points.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchEvent {
    /// Platform finger identifier, stable from [`TouchPhase::Started`](crate::TouchPhase::Started)
    /// through [`TouchPhase::Ended`](crate::TouchPhase::Ended) or
    /// [`TouchPhase::Cancelled`](crate::TouchPhase::Cancelled).
    pub id: u64,
    /// Lifecycle phase of this contact.
    pub phase: crate::TouchPhase,
    /// Current contact X in the handling element's own layout points (may be outside `0..=w`
    /// while implicitly captured after `Started`).
    pub x: f32,
    /// Current contact Y in the handling element's own layout points (may be outside `0..=h`
    /// while implicitly captured after `Started`).
    pub y: f32,
    /// The element's laid-out width in its own layout points (matching [`Drag::w`](crate::Drag::w)).
    pub w: f32,
    /// The element's laid-out height in its own layout points (matching [`Drag::h`](crate::Drag::h)).
    pub h: f32,
    /// Contact X when this finger started, in the handling element's own layout points.
    pub start_x: f32,
    /// Contact Y when this finger started, in the handling element's own layout points.
    pub start_y: f32,
    /// Current contact X in window points.
    pub window_x: f32,
    /// Current contact Y in window points.
    pub window_y: f32,
    /// Event timestamp in seconds on the host or runtime steady clock.
    pub time: f64,
    /// Pointer device class, identifier, and optional W3C Pointer Events Level 3 telemetry.
    #[doc(hidden)] pub telemetry: crate::el::PointerTelemetry,
}

impl TouchEvent {
    #[doc(hidden)] pub const fn from_parts(id: u64, phase: crate::TouchPhase, x: f32, y: f32, w: f32, h: f32, start_x: f32, start_y: f32, window_x: f32, window_y: f32, time: f64, telemetry: crate::el::PointerTelemetry) -> Self { Self { id, phase, x, y, w, h, start_x, start_y, window_x, window_y, time, telemetry } }
    /// Creates a zeroed `TouchEvent` for `id` and `phase` (useful for synthesizing events when
    /// calling [`TouchHandler::call`](crate::TouchHandler::call) in tests).
    #[inline]
    pub fn new(id: u64, phase: crate::TouchPhase) -> Self {
        Self {
            id, phase, x: 0.0, y: 0.0, w: 0.0, h: 0.0, start_x: 0.0, start_y: 0.0,
            window_x: 0.0, window_y: 0.0, time: 0.0,
            telemetry: crate::el::PointerTelemetry::touch(id, None),
        }
    }

    #[inline]
    fn with_telemetry(mut self, update: impl FnOnce(&mut crate::el::PointerTelemetry)) -> Self {
        update(&mut self.telemetry);
        self.telemetry = self.telemetry.sanitized();
        self
    }

    /// The contact position in window points (matching
    /// [`PointerEvent::window`](crate::PointerEvent::window)).
    #[inline]
    pub fn window(&self) -> crate::PointerPress { crate::PointerPress { x: self.window_x, y: self.window_y } }

    /// The input device class that produced this event (`Touch`, `Pen`, or `Mouse`).
    #[inline]
    pub fn pointer_kind(&self) -> crate::PointerKind { self.telemetry.kind }

    /// Stable host-assigned pointer identifier (defaults to [`TouchEvent::id`] when synthesized
    /// via [`TouchEvent::new`] or delivered without separate host telemetry).
    #[inline]
    pub fn pointer_id(&self) -> u64 { self.telemetry.id }

    /// Optional W3C Pointer Events Level 3 stylus/touch telemetry (`None` when the host reports
    /// no extra measurements).
    #[inline]
    pub fn metrics(&self) -> Option<crate::PointerMetrics> { self.telemetry.metrics }

    /// Sets the input device class on this event, sanitizing telemetry (stripping metrics for
    /// [`PointerKind::Mouse`](crate::PointerKind::Mouse)).
    #[inline]
    pub fn with_pointer_kind(self, kind: crate::PointerKind) -> Self { self.with_telemetry(|t| t.kind = kind) }

    /// Sets optional W3C Pointer Events Level 3 telemetry on this event (sanitized; stripped when
    /// [`Self::pointer_kind`] is [`PointerKind::Mouse`](crate::PointerKind::Mouse)).
    #[inline]
    pub fn with_metrics(self, metrics: Option<crate::PointerMetrics>) -> Self { self.with_telemetry(|t| t.metrics = metrics) }
}

/// A mouse button. Only `Primary` reaches `on_press` and `on_drag` unless an element opts in to
/// others with [`El::pointer_buttons`]. `Secondary` opens `on_secondary_press` on a click within
/// the 4 pt click slop, and also drives `on_drag` when opted in with [`El::pointer_buttons`].
/// Non-primary, non-secondary buttons also bubble through [`El::on_button`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PointerButton {
    #[default]
    Primary,
    Secondary,
    Middle,
    Back,
    Forward,
    /// Any other button, by the platform's number for it.
    Other(u16),
}

impl PointerButton {
    /// Its bit in [`CanvasInput::buttons`]; none for the primary button.
    #[doc(hidden)] pub fn bit(self) -> u8 {
        match self {
            Self::Primary => 0,
            Self::Middle => 1,
            Self::Back => 2,
            Self::Forward => 4,
            Self::Other(_) => 8,
            Self::Secondary => 16,
        }
    }
}

#[doc(hidden)] pub type WheelFn = Rc<dyn Fn(crate::states::States<'_>, WheelEvent, &mut Tx) -> bool>;
pub type MagnifyFn = Rc<dyn Fn(crate::states::States<'_>, MagnifyEvent, &mut Tx) -> bool>;
#[doc(hidden)] pub type RotateFn = Rc<dyn Fn(crate::states::States<'_>, RotateEvent, &mut Tx) -> bool>;
pub type SmartMagnifyFn = Rc<dyn Fn(crate::states::States<'_>, f32, f32, &mut Tx) -> bool>;
#[doc(hidden)] pub type ButtonFn = Rc<dyn Fn(crate::states::States<'_>, PointerButton, &mut Tx) -> bool>;
pub type TouchFn = Rc<dyn Fn(crate::states::States<'_>, TouchEvent, &mut Tx) -> bool>;
#[doc(hidden)] pub type GestureArenaSetupFn = Rc<dyn Fn(&mut crate::GestureArena, (f32, f32), bool)>;
pub type GestureArenaFn = Rc<dyn Fn(crate::states::States<'_>, crate::ArenaOutput, &mut Tx)>;

/// Opt-in [`crate::GestureArena`] recognizer setup and output callback attached via
/// [`El::on_gesture_arena`], [`El::on_gesture_arena_any`], or [`El::on_gesture_arena_handler`].
#[derive(Clone)]
#[doc(hidden)] pub struct GestureArenaSpec {
    pub setup: GestureArenaSetupFn,
    pub handler: GestureArenaFn,
}

/// An element's canvas handlers, boxed: few elements have any.
#[derive(Clone, Default)]
#[doc(hidden)] pub struct CanvasInput {
    pub wheel: Option<WheelFn>,
    pub magnify: Option<MagnifyFn>,
    pub rotate: Option<RotateFn>,
    pub smart_magnify: Option<SmartMagnifyFn>,
    pub button: Option<ButtonFn>,
    pub touch: Option<TouchFn>,
    pub gesture_arena: Option<Box<GestureArenaSpec>>,
    /// [`PointerButton::bit`]s of the buttons besides the primary that press and drag it.
    pub buttons: u8,
}

impl CanvasInput {
    /// It takes a gesture or extra mouse button, so it registers a hit rect for gesture chaining.
    #[doc(hidden)] pub fn takes_gestures(&self) -> bool { self.takes_pointer_gestures() || self.button.is_some() }

    /// Wheel, touch, trackpad, or arena gestures that need pointer events on the canvas (excluding
    /// `on_button`, which does not interfere with primary presses or web page text selection).
    #[doc(hidden)] pub fn takes_pointer_gestures(&self) -> bool {
        self.wheel.is_some()
            || self.magnify.is_some()
            || self.rotate.is_some()
            || self.smart_magnify.is_some()
            || self.touch.is_some()
            || self.gesture_arena.is_some()
    }
}

impl El {
    fn canvas_input(&mut self) -> &mut CanvasInput { rune_core::render_used::mark_layer_isolation(); self.handlers.gestures.get_or_insert_with(Default::default) }

    fn set_gesture_arena(mut self, setup: impl Fn(&mut crate::GestureArena) + 'static, handler: GestureArenaFn) -> Self {
        self.canvas_input().gesture_arena = Some(Box::new(GestureArenaSpec { setup: crate::el::handlers::zst_cache::cached_canvas_gesture_setup(setup), handler }));
        self
    }

    canvas_handlers! {
        /// Wheel and trackpad scrolls over this element, before any scroll view around or under
        /// the pointer moves: return true to take the delta, false to pass it on to outer
        /// handlers and let it scroll as usual. The innermost handler under the pointer hears it
        /// first, bubbling through every ancestor past scroll views as a DOM `wheel` event does.
        /// Once a handler takes a gesture's delta it gets the rest of that gesture, its momentum
        /// included, wherever the pointer goes, until it declines or the gesture ends (or modifiers
        /// change on an unphased wheel). Call [`Tx::forward_wheel_to`] to hand the event and gesture
        /// ownership to a named scroll viewport, or [`Tx::release_wheel_owner`] to drop ownership and
        /// re-dispatch against the live hit chain under the pointer (including siblings and overlays).
        ///
        /// A canvas pans with plain deltas and zooms with ⌘ (`mods.cmd`) or pinch
        /// ([`El::on_magnify`]). Touchpad pinches arrive as phased magnify events on macOS and
        /// Wayland, and as Ctrl + wheel elsewhere (which also goes to `on_magnify` when an element
        /// here has one). On a touchscreen, two-finger midpoint
        /// movement also reaches `on_wheel` with `WheelEvent::touch == true` and `precise == true`
        /// (handler-only, locked to the `Began` owner, never falling through to scroll views),
        /// emitted before [`El::on_magnify`] and [`El::on_rotate`] on the same move so pan and zoom
        /// keep both fingers pinned to their world points.
        ///
        /// Consumed continuous [`GesturePhase::Moved`] updates
        /// (`(WheelEvent::precise || WheelEvent::touch) && !WheelEvent::notch`) snap layout commits
        /// by default (matching [`El::on_drag`] `Move`); call [`Tx::animated`] to animate on a
        /// spring. Discrete notched steps (`WheelEvent::notch`) and `Began` / `Ended` phases
        /// animate by default unless the handler calls [`Tx::instant`], and declining (`false`)
        /// never alters commit motion.
        ///
        /// ```no_run
        /// # use rune::{El, MagnifyEvent, RotateEvent, WheelEvent, el};
        /// # struct Chart;
        /// # impl Chart {
        /// #     fn pan_by(&mut self, _: f32, _: f32) {}
        /// #     fn zoom_by(&mut self, _: f32) {}
        /// #     fn zoom_at(&mut self, _: f32, _: [f32; 2]) {}
        /// #     fn rotate_by(&mut self, _: f32, _: [f32; 2]) {}
        /// # }
        /// let _: El = el()
        ///     .on_wheel(|s: &mut Chart, e: WheelEvent, tx| {
        ///         if e.touch || e.precise { s.pan_by(e.dx, e.dy); } else { s.zoom_by(e.dy); }
        ///         tx.live_only(); true
        ///     })
        ///     .on_magnify(|s: &mut Chart, e: MagnifyEvent, tx| { s.zoom_at(1.0 + e.delta, [e.x, e.y]); tx.live_only(); true })
        ///     .on_rotate(|s: &mut Chart, e: RotateEvent, tx| { s.rotate_by(e.degrees, [e.x, e.y]); tx.live_only(); true });
        /// ```
        state on_wheel -> wheel: WheelEvent;
        /// [`El::on_wheel`] for a component that doesn't read the app's state, so it works in any
        /// app.
        ///
        /// Receives the [`WheelEvent`] in this element's own layout points and a [`Tx`]. Return `true`
        /// to consume the delta (and own the rest of a phased gesture, including momentum), or `false`
        /// to let outer handlers and native scroll views handle it. Also receives two-finger
        /// touchscreen midpoint pan deltas (`WheelEvent::touch == true`).
        ///
        /// ```
        /// use rune::{El, Live, Tx, WheelEvent, el};
        ///
        /// let paused = Live::new(0.0_f32);
        /// let p = paused.clone();
        /// let _strip: El = el()
        ///     .size(200.0, 60.0)
        ///     .on_wheel_any(move |ev: WheelEvent, tx: &mut Tx| {
        ///         if ev.dx != 0.0 {
        ///             p.set(1.0);
        ///             tx.live_only();
        ///         }
        ///         false
        ///     });
        /// ```
        any on_wheel_any -> wheel: WheelEvent;
        /// Trackpad and touchscreen two-finger pinches over this element: return `true` to take one.
        /// The innermost handler under the pointer (or fingers' midpoint) hears it first. Phased
        /// non-wheel pinches (`Began` / `Moved` / `Ended` from macOS trackpads and touchscreens, with
        /// `MagnifyEvent::wheel == false`) lock the accepting `Began` handler until `Ended` even if
        /// the pointer or midpoint drifts outside its bounds. Ctrl + wheel also reaches `on_magnify`
        /// (with `MagnifyEvent::wheel == true`), setting [`MagnifyEvent::ticks`] to `Some(t)` with
        /// `1.2^t - 1` for line-delta notches and `None` with `dy / 200` for pixel-precise deltas.
        ///
        /// Consumed continuous pinch [`GesturePhase::Moved`] updates (`!MagnifyEvent::wheel`) snap
        /// layout commits by default (matching [`El::on_drag`] `Move`); call [`Tx::animated`] to
        /// animate on a spring. Ctrl + wheel zooms (`MagnifyEvent::wheel`) and `Began` / `Ended`
        /// phases animate by default unless the handler calls [`Tx::instant`], and declining
        /// (`false`) never alters commit motion.
        ///
        /// ```
        /// # use rune::{Cx, El, Env, MagnifyEvent, Runtime, TouchPhase, el};
        /// # fn view(_: &f32, _: &mut Cx<f32>) -> El {
        /// #     el().size(200.0, 200.0).on_magnify(|zoom: &mut f32, e: MagnifyEvent, tx| {
        /// #         *zoom *= 1.0 + e.delta;
        /// #         tx.live_only();
        /// #         true
        /// #     })
        /// # }
        /// let mut rt = Runtime::new(1.0f32, view, (200.0, 200.0), Env::new(true, 1.0));
        /// rt.frame(0.0);
        /// rt.touch(1, TouchPhase::Started, 60.0, 100.0, 0.0);
        /// rt.touch(2, TouchPhase::Started, 140.0, 100.0, 0.01);
        /// rt.touch(2, TouchPhase::Moved, 180.0, 100.0, 0.02);
        /// rt.touch(2, TouchPhase::Ended, 180.0, 100.0, 0.03);
        /// rt.touch(1, TouchPhase::Ended, 60.0, 100.0, 0.04);
        /// rt.frame(1.0 / 60.0);
        /// assert!(rt.state > 1.0);
        /// ```
        state on_magnify -> magnify: MagnifyEvent;
        /// [`El::on_magnify`] for a component that doesn't read the app's state, so it works in any
        /// app.
        ///
        /// Receives the [`MagnifyEvent`] in this element's own layout points and a [`Tx`]. Return
        /// `true` to consume the pinch (locking a phased trackpad or touchscreen pinch until `Ended`),
        /// or `false` to pass it to outer handlers. Also receives Ctrl + wheel zooms
        /// (`MagnifyEvent::wheel == true`).
        ///
        /// ```
        /// use rune::{El, Live, MagnifyEvent, Tx, el};
        ///
        /// let zoom = Live::new(1.0_f32);
        /// let z = zoom.clone();
        /// let _canvas: El = el()
        ///     .size(200.0, 200.0)
        ///     .on_magnify_any(move |ev: MagnifyEvent, tx: &mut Tx| {
        ///         z.set((z.get() * (1.0 + ev.delta)).clamp(0.25, 4.0));
        ///         tx.live_only();
        ///         true
        ///     });
        /// ```
        any on_magnify_any -> magnify: MagnifyEvent;
        /// Two-finger trackpad (macOS) and touchscreen rotation over this element: return `true` to
        /// take it. Degrees are positive counterclockwise. Phased rotations (`Began` / `Moved` /
        /// `Ended`) lock the accepting `Began` handler until `Ended` even if the pointer or midpoint
        /// leaves its bounds; touchscreen rotation activates after an 8° angular slop with at least
        /// 16 pt between the fingers (slop subtracted on activation).
        ///
        /// Consumed [`GesturePhase::Moved`] updates snap layout commits by default (matching
        /// [`El::on_drag`] `Move`); call [`Tx::animated`] to animate on a spring. `Began` /
        /// `Ended` phases animate by default unless the handler calls [`Tx::instant`], and
        /// declining (`false`) never alters commit motion.
        ///
        /// ```
        /// # use rune::{Cx, El, Env, GesturePhase, RotateEvent, Runtime, TouchPhase, el};
        /// # fn view(_: &f32, _: &mut Cx<f32>) -> El {
        /// #     el().size(200.0, 200.0).on_rotate(|angle: &mut f32, e: RotateEvent, tx| {
        /// #         if e.phase == GesturePhase::Moved { *angle += e.degrees; tx.live_only(); }
        /// #         true
        /// #     })
        /// # }
        /// let mut rt = Runtime::new(0.0f32, view, (200.0, 200.0), Env::new(true, 1.0));
        /// rt.frame(0.0);
        /// rt.touch(1, TouchPhase::Started, 100.0, 100.0, 0.0);
        /// rt.touch(2, TouchPhase::Started, 180.0, 100.0, 0.01);
        /// rt.touch(2, TouchPhase::Moved, 156.57, 43.43, 0.02); // 45 deg CCW
        /// rt.touch(2, TouchPhase::Ended, 156.57, 43.43, 0.03);
        /// rt.touch(1, TouchPhase::Ended, 100.0, 100.0, 0.04);
        /// rt.frame(1.0 / 60.0);
        /// assert!(rt.state > 30.0);
        /// ```
        state on_rotate -> rotate: RotateEvent;
    }

    /// A two-finger double tap over this element (macOS smart magnify), with the pointer in
    /// its own layout points (as [`WheelEvent::x`] and `y`): return true to take it.
    pub fn on_smart_magnify<S: 'static>(mut self, f: impl Fn(&mut S, f32, f32, &mut Tx) -> bool + 'static) -> Self {
        self.canvas_input().smart_magnify = Some(crate::el::handlers::zst_cache::cached_on_smart_magnify::<S, _>(f));
        self
    }

    /// Mouse buttons besides the primary that press and drag this element: its `on_press` and
    /// `on_drag` hear `Middle`, `Back`, `Forward` and `Other`, and [`Tx::button`] says which.
    /// Including [`PointerButton::Secondary`] lets a right-button drag drive `on_drag` (with
    /// [`Tx::button`] returning `Secondary`): a right-click that stays within the 4 pt click slop
    /// still opens `on_secondary_press` (on this element or a child), while a right-drag past the
    /// slop suppresses context menus and does not invoke `on_press`.
    ///
    /// ```no_run
    /// # use rune::{Drag, El, PointerButton, el};
    /// # struct Canvas { pan: [f32; 2] }
    /// let _: El = el()
    ///     .pointer_buttons([PointerButton::Secondary])
    ///     .on_drag(|c: &mut Canvas, d: &mut Drag, tx| {
    ///         if tx.button() == PointerButton::Secondary {
    ///             c.pan = [d.dx, d.dy];
    ///         }
    ///     });
    /// ```
    pub fn pointer_buttons(mut self, buttons: impl IntoIterator<Item = PointerButton>) -> Self {
        let bits = buttons.into_iter().fold(0, |bits, b| bits | b.bit());
        self.canvas_input().buttons |= bits;
        self
    }

    canvas_handlers! {
        /// Extra mouse buttons (`Middle`, `Back`, `Forward`, `Other(n)`) pressed over this element,
        /// without making the element a primary press target: return `true` to consume the button, or
        /// `false` to bubble it to outer `on_button` handlers up to the root or open modal.
        ///
        /// Runs on button down when no element under the pointer claimed the button via
        /// [`El::pointer_buttons`], a middle-clicked link, or [`El::on_middle_press`]. For
        /// [`PointerButton::Middle`], platform autoscroll starts only if every handler returns `false`.
        /// Primary and secondary buttons never reach `on_button`, and registering it does not affect
        /// primary clicks, empty-click focus blur, titlebar double-clicks, press cursors, or text
        /// selection.
        ///
        /// ```no_run
        /// # use rune::{El, PointerButton, el};
        /// # struct App { page: i32 }
        /// let _: El = el().on_button(|app: &mut App, button, _| match button {
        ///     PointerButton::Back => { app.page -= 1; true }
        ///     PointerButton::Forward => { app.page += 1; true }
        ///     _ => false,
        /// });
        /// ```
        state on_button -> button: PointerButton;
        /// Raw per-finger multi-touch contact stream without a two-finger ceiling: supports arbitrary
        /// simultaneous contacts (3, 5, 10+ fingers) across one element or across sibling elements.
        ///
        /// On [`TouchPhase::Started`](crate::TouchPhase::Started), this handler bubbles innermost-first
        /// under the contact (respecting open modals, [`El::inert`], and exiting subtrees). Return
        /// `true` to claim that finger `id` until [`TouchPhase::Ended`](crate::TouchPhase::Ended) or
        /// [`TouchPhase::Cancelled`](crate::TouchPhase::Cancelled): the claiming element keeps
        /// implicit capture even if the finger moves outside its bounds, receives coordinates mapped
        /// through ancestor scale/rotation/scroll transforms, and suppresses built-in tap, drag,
        /// scroll, long-press, edge-drag, and two-finger gesture recognition for that finger alone.
        /// Return `false` on `Started` to bubble to outer `on_touch` handlers and fall through to
        /// built-in touch handling. Other unclaimed fingers continue driving normal gestures
        /// independently.
        ///
        /// Window blur, [`Runtime::cancel_pointer`](crate::Runtime::cancel_pointer),
        /// [`Tx::cancel_pointer`], unmount, exiting transitions, turning inert, modal occlusion, or
        /// removing this handler during a commit deliver `TouchPhase::Cancelled` once and release the
        /// contact. Call [`Tx::live_only`] when updating only [`Live`](crate::Live) values so the view
        /// skips rebuilding. When composing handlers with [`El::chain_on_touch_handler`], return
        /// `true` on subsequent phases as well to short-circuit chained handlers.
        ///
        /// ```
        /// # use rune::{Cx, El, Env, Runtime, TouchEvent, TouchPhase, el};
        /// # fn view(_: &Vec<(u64, TouchPhase)>, _: &mut Cx<Vec<(u64, TouchPhase)>>) -> El {
        /// #     el().size(200.0, 200.0).on_touch(|log: &mut Vec<(u64, TouchPhase)>, e: TouchEvent, _| {
        /// #         log.push((e.id, e.phase));
        /// #         true
        /// #     })
        /// # }
        /// let mut rt = Runtime::new(Vec::new(), view, (200.0, 200.0), Env::new(true, 1.0));
        /// rt.frame(0.0);
        /// for id in 1..=3 {
        ///     rt.touch(id, TouchPhase::Started, id as f32 * 40.0, 50.0, 0.0);
        /// }
        /// rt.frame(1.0 / 60.0);
        /// assert_eq!(rt.state.len(), 3);
        /// ```
        state on_touch -> touch: TouchEvent;
        /// [`El::on_touch`] for a component that doesn't read the app's state, so it works in any app.
        ///
        /// Return `true` on [`TouchPhase::Started`](crate::TouchPhase::Started) to claim that finger
        /// until `Ended` or `Cancelled`, or `false` to bubble and fall through to built-in touch
        /// gestures.
        ///
        /// ```
        /// use rune::{El, Live, TouchEvent, Tx, el};
        ///
        /// let last_x = Live::new(0.0_f32);
        /// let lx = last_x.clone();
        /// let _pad: El = el()
        ///     .size(200.0, 200.0)
        ///     .on_touch_any(move |ev: TouchEvent, tx: &mut Tx| {
        ///         lx.set(ev.x);
        ///         tx.live_only();
        ///         true
        ///     });
        /// ```
        any on_touch_any -> touch: TouchEvent;
    }

    /// Opts this element into composable [`crate::GestureArena`] gesture disambiguation across the
    /// allowed, enabled hit chain (fed by both primary mouse/pen presses and multi-touch contacts).
    ///
    /// When a gesture begins over this element, `setup` registers this element's
    /// [`crate::ArenaMember`] recognizers (and optional [`crate::GestureArena::allow_simultaneous`]
    /// pairs) into one shared per-gesture arena in innermost-first order. While the arena stays
    /// open, legacy dispatch continues alongside it (so e.g. a tap/double-tap child inside a
    /// scroll view still lets drags scroll); once an arena member accepts, legacy gesture state
    /// cancels cleanly. `f` receives only this element's own [`crate::ArenaOutput`]s with
    /// [`crate::RecognizerOutput`] positions (`pos` / `mid`) mapped into this element's local
    /// layout points.
    pub fn on_gesture_arena<S: 'static>(
        self,
        setup: impl Fn(&mut crate::GestureArena) + 'static,
        f: impl Fn(&mut S, crate::ArenaOutput, &mut Tx) + 'static,
    ) -> Self {
        self.set_gesture_arena(setup, crate::el::handlers::zst_cache::cached_on_gesture_arena::<S, _>(f))
    }

    /// [`El::on_gesture_arena`] for a component that doesn't read the app's state, so it works in
    /// any app.
    pub fn on_gesture_arena_any(
        self,
        setup: impl Fn(&mut crate::GestureArena) + 'static,
        f: impl Fn(crate::ArenaOutput, &mut Tx) + 'static,
    ) -> Self {
        self.set_gesture_arena(setup, crate::el::handlers::zst_cache::cached_on_gesture_arena_any(f))
    }

    /// Key releases. A release goes to the focused element's handler, then each ancestor's up
    /// to the root; with nothing focused, to the root's (or an open modal's), so a handler on a
    /// window's root hears every release nothing else took. Return true to take it. The key is
    /// logical, as `on_key` sees it: Space is `Key::Text(" ")`. A canvas that pans while Space
    /// is held starts on Space's press in `on_key` and stops here.
    pub fn on_key_up<S: 'static>(mut self, f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.cold_mut().focus.key_up = Some(crate::el::handlers::zst_cache::cached_on_key_up::<S, _>(f));
        self
    }
}

impl Tx {
    /// In `on_press` and `on_drag`, the button that drove it, which is
    /// [`PointerButton::Primary`] unless the element opted in to others with
    /// [`El::pointer_buttons`] (including `Secondary` for `on_drag`); in `on_link`, `Middle` for
    /// a middle click on the link; in [`El::on_middle_press`], `Middle`; in [`El::on_button`],
    /// the extra button that was pressed; in [`El::on_any_press`], the button that went down.
    /// Other handlers see `Primary`.
    pub fn button(&self) -> PointerButton { self.button }
}
