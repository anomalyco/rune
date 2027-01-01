//! Thin `#[inline(always)]` public and crate-internal forwarders on [`Runtime<S>`] delegating
//! to non-generic [`RuntimeCore`] for pointer, keyboard, gesture, touch, scroll, drop, popup,
//! file dialog, titlebar, help, and text selection.

use super::*;
use crate::{MagnifyEvent, PhysicalInput, PointerButton, RotateEvent, WheelEvent};

macro_rules! forward_runtime {
    (@core $(#[$meta:meta])* $vis:vis fn $name:ident(&self $(, $arg:ident: $ty:ty)*) -> $ret:ty) => {
        $(#[$meta])*
        #[inline(always)]
        $vis fn $name(&self $(, $arg: $ty)*) -> $ret { self.core().$name($($arg),*) }
    };
    (@core_mut $(#[$meta:meta])* $vis:vis fn $name:ident(&mut self $(, $arg:ident: $ty:ty)*) -> $ret:ty) => {
        $(#[$meta])*
        #[inline(always)]
        $vis fn $name(&mut self $(, $arg: $ty)*) -> $ret { self.core_mut().$name($($arg),*) }
    };
    (@core_mut $(#[$meta:meta])* $vis:vis fn $name:ident(&mut self $(, $arg:ident: $ty:ty)*)) => {
        $(#[$meta])*
        #[inline(always)]
        $vis fn $name(&mut self $(, $arg: $ty)*) { self.core_mut().$name($($arg),*); }
    };
    (@driver $(#[$meta:meta])* $vis:vis fn $name:ident(&mut self $(, $arg:ident: $ty:ty)*) -> $ret:ty) => {
        $(#[$meta])*
        #[inline(always)]
        $vis fn $name(&mut self $(, $arg: $ty)*) -> $ret {
            self.with_scoped_driver(|core, app| core.$name(app $(, $arg)*))
        }
    };
    (@driver $(#[$meta:meta])* $vis:vis fn $name:ident(&mut self $(, $arg:ident: $ty:ty)*)) => {
        $(#[$meta])*
        #[inline(always)]
        $vis fn $name(&mut self $(, $arg: $ty)*) {
            self.with_scoped_driver(|core, app| core.$name(app $(, $arg)*));
        }
    };
    (@split $(#[$meta:meta])* $vis:vis fn $name:ident(&self) -> $ret:ty) => {
        $(#[$meta])*
        #[inline(always)]
        $vis fn $name(&self) -> $ret {
            let (core, app) = self.split();
            core.$name(&app)
        }
    };
    ($($(#[$meta:meta])* $kind:ident $(#[$vmeta:meta])* $vis:vis fn $name:ident($($args:tt)*) $(-> $ret:ty)?;)*) => {
        $(forward_runtime!(@$kind $(#[$meta])* $(#[$vmeta])* $vis fn $name($($args)*) $(-> $ret)?);)*
    };
}

#[doc(hidden)] pub mod surfaces;

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    forward_runtime! {

        // ── Pointer & secondary ────────────────────────────────────────────────────────────────────

        driver pub fn pointer_move(&mut self, x: f32, y: f32);
        driver #[doc(hidden)] pub fn observe_pointer(&mut self, x: f32, y: f32) -> bool;
        core #[doc(hidden)] pub fn pointer_captured(&self) -> bool;
        /// Sets the window's content top-left in physical desktop pixels, or `None` when the host
        /// has no desktop coordinates (headless runs, the web, Wayland).
        ///
        /// Used by native window hosts and by headless tests exercising desktop-pixel coordinates
        /// such as [`Drag::screen_point`](crate::Drag::screen_point) and
        /// [`PayloadDragOutcome::ReleasedOutside`](crate::PayloadDragOutcome::ReleasedOutside).
        /// For global screen-point coordinates reported by
        /// [`El::on_screen_layout`](crate::El::on_screen_layout), see [`Self::set_window_origin`].
        core_mut pub fn set_window_pixels(&mut self, pixels: Option<(i32, i32)>);
        core_mut #[doc(hidden)] pub fn window_moved(&mut self, dx: f32, dy: f32);
        /// Cancel any active pointer capture, drag or hover: ends a held drag with a cancelled
        /// [`Phase::Up`] ([`Drag::cancelled`]), clears
        /// press, secondary, tint, touch-hold, drag-out and autoscroll state, and leaves hover.
        ///
        /// ```
        /// # use rune::{Cx, Drag, El, Env, Phase, Runtime, col, el};
        /// # #[derive(Default)] struct S { phases: Vec<(Phase, bool)> }
        /// # fn view(_: &S, _: &mut Cx<S>) -> El {
        /// #     col().size(200.0, 100.0).child(
        /// #         el().key("tile").size(100.0, 60.0)
        /// #             .on_drag(|s: &mut S, d: &mut Drag, _| s.phases.push((d.phase, d.cancelled()))),
        /// #     )
        /// # }
        /// let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0));
        /// rt.frame(0.0);
        /// let (x, y) = rt.find("tile").unwrap();
        /// rt.pointer_down(x, y);
        /// rt.pointer_move(x + 12.0, y);
        /// rt.cancel_pointer();
        /// rt.frame(0.0);
        /// assert!(!rt.pressing());
        /// assert_eq!(rt.state.phases.last(), Some(&(Phase::Up, true)));
        /// ```
        core_mut pub fn cancel_pointer(&mut self);
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        core_mut #[doc(hidden)] pub fn disarm_drag_out(&mut self);
        driver pub fn pointer_down(&mut self, x: f32, y: f32);
        driver pub fn pointer_up(&mut self, x: f32, y: f32);
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        driver #[doc(hidden)] pub fn pointer_release_lost(&mut self, x: f32, y: f32);
        core_mut pub fn pointer_leave(&mut self);
        core pub fn pressing(&self) -> bool;
        core pub fn pointer(&self) -> Option<(f32, f32)>;
        /// Whether an element in this runtime currently holds pointer lock
        /// ([`El::pointer_lock`](crate::El::pointer_lock)).
        ///
        /// ```
        /// # use rune::{Cx, El, Env, Runtime, el};
        /// # fn view(_: &(), _: &mut Cx<()>) -> El {
        /// #     el().key("view").size(200.0, 200.0).pointer_lock(|_: &mut (), _, _| {})
        /// # }
        /// let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
        /// rt.frame(0.0);
        /// assert!(!rt.pointer_locked());
        /// rt.pointer_down(100.0, 100.0);
        /// assert!(rt.pointer_locked());
        /// ```
        core pub fn pointer_locked(&self) -> bool;
        /// Feeds a relative mouse-motion delta `(dx, dy)` in points (right and down positive) while
        /// pointer lock is held. Dropped when nothing holds pointer lock or when the delta is zero
        /// or non-finite; consecutive deltas before a frame coalesce into one handler call.
        ///
        /// ```
        /// # use rune::{Cx, El, Env, Runtime, el};
        /// # fn view_cam(_: &[f32; 2], _: &mut Cx<[f32; 2]>) -> El {
        /// #     el().key("view").size(200.0, 200.0)
        /// #         .pointer_lock(|s: &mut [f32; 2], [dx, dy], _| { s[0] += dx; s[1] += dy; })
        /// # }
        /// let mut rt = Runtime::new([0.0f32; 2], view_cam, (200.0, 200.0), Env::new(true, 1.0));
        /// rt.frame(0.0);
        /// rt.pointer_down(100.0, 100.0);
        /// rt.pointer_motion(12.0, -3.0);
        /// rt.pointer_motion(0.5, 0.0);
        /// rt.frame(0.0);
        /// assert_eq!(rt.state, [12.5, -3.0]);
        /// ```
        core_mut pub fn pointer_motion(&mut self, dx: f32, dy: f32);
        /// The programmatic pointer mode currently applied by this runtime
        /// ([`PointerMode`](crate::PointerMode), requested via
        /// [`Tx::set_pointer_mode`](crate::Tx::set_pointer_mode)).
        ///
        /// Always [`PointerMode::FREE`](crate::PointerMode::FREE) in a headless `Runtime`, while
        /// unfocused, or on platforms without programmatic pointer grabs.
        core pub fn pointer_mode(&self) -> crate::PointerMode;
        /// Drains the summed raw relative mouse motion `[dx, dy]` in logical points accumulated while
        /// programmatic pointer mode was grabbed or hidden.
        core_mut pub fn take_raw_pointer_motion(&mut self) -> [f32; 2];
        /// Drains all raw mouse button press and release events accumulated while programmatic pointer
        /// mode was grabbed or hidden, in arrival order.
        core_mut pub fn take_raw_pointer_buttons(&mut self) -> Vec<crate::PointerButtonEvent>;
        core_mut #[doc(hidden)] pub fn set_pointer_lock_supported(&mut self, supported: bool);
        /// Native overlay regions from the most recent frame, in logical view points (`[x0, y0, x1, y1]`).
        /// Map through [`Self::to_window`] before forwarding to a native surface or OS input shape.
        core pub fn hit_regions(&self) -> &[[f32; 4]];
        core pub fn cursor(&self) -> crate::el::Cursor;
        core_mut pub fn wheel(&mut self, x: f32, y: f32, dy: f32);
        /// Whether whole mouse-wheel notches ease smoothly rather than jumping immediately
        /// (default `true`, configured by [`App::wheel_glide`](crate::App::wheel_glide) or
        /// [`OverlaySpec::wheel_glide`](crate::OverlaySpec::wheel_glide)).
        core pub fn wheel_glide(&self) -> bool;
        /// Turns mouse-wheel notch easing on or off for this runtime (default `true`).
        core_mut pub fn set_wheel_glide(&mut self, on: bool);
        /// Whether phased trackpad scroll gestures synthesize elastic edge rubber-band and release
        /// momentum coasting (configured by [`App::trackpad_momentum`](crate::App::trackpad_momentum),
        /// [`OverlaySpec::trackpad_momentum`](crate::OverlaySpec::trackpad_momentum), or
        /// [`Tx::set_trackpad_momentum`](crate::Tx::set_trackpad_momentum); defaults to `true` on
        /// native Linux/BSD windows and overlays and `false` on macOS, Windows, web, and headless
        /// runtimes).
        core pub fn trackpad_momentum(&self) -> bool;
        /// Turns synthesized trackpad rubber-band and release momentum on or off for this runtime.
        core_mut pub fn set_trackpad_momentum(&mut self, on: bool);
        /// Default [`ScrollPhysics`](crate::ScrollPhysics) configured for this runtime, if any.
        core pub fn scroll_physics(&self) -> Option<crate::SharedScrollPhysics>;
        /// Sets or clears the default [`ScrollPhysics`](crate::ScrollPhysics) for this runtime.
        core_mut pub fn set_scroll_physics(&mut self, physics: Option<crate::SharedScrollPhysics>);
        /// Whether opt-in web trackpad phase inference and elastic edge bounce are active.
        core pub fn web_trackpad_bounce(&self) -> bool;
        /// Enables or disables web trackpad phase inference and elastic edge bounce on this
        /// runtime, installing [`SharedScrollPhysics::web_trackpad`](crate::SharedScrollPhysics::web_trackpad)
        /// when no app-wide [`ScrollPhysics`](crate::ScrollPhysics) is configured.
        core_mut pub fn set_web_trackpad_bounce(&mut self, on: bool);
        /// Default [`KeyScroll`](crate::KeyScroll) configured for this runtime.
        core pub fn key_scroll(&self) -> crate::KeyScroll;
        /// Sets the default [`KeyScroll`](crate::KeyScroll) for this runtime.
        core_mut pub fn set_key_scroll(&mut self, spec: crate::KeyScroll);
        /// Default [`FocusReveal`](crate::FocusReveal) configured for this runtime.
        core pub fn focus_reveal(&self) -> crate::FocusReveal;
        /// Sets the default [`FocusReveal`](crate::FocusReveal) for this runtime.
        core_mut pub fn set_focus_reveal(&mut self, spec: crate::FocusReveal);
        /// Easing curve used for whole mouse-wheel notches when wheel glide is enabled
        /// (default [`WheelCurve::Chromium`], configured by
        /// [`App::wheel_curve`](crate::App::wheel_curve) or
        /// [`OverlaySpec::wheel_curve`](crate::OverlaySpec::wheel_curve)).
        core pub fn wheel_curve(&self) -> crate::WheelCurve;
        /// Sets the easing curve used for whole mouse-wheel notches on this runtime.
        core_mut pub fn set_wheel_curve(&mut self, curve: crate::WheelCurve);
        /// Configured window points per mouse-wheel line/notch, or `None` when using the platform
        /// default (Windows `SPI_GETWHEELSCROLLLINES`, 120 pt on Linux, 40 pt on macOS and web).
        core pub fn wheel_line(&self) -> Option<f32>;
        /// Overrides how many window points one mouse-wheel line/notch scrolls for this runtime.
        /// Positive finite values override the platform default; `None`, zero, negative, or
        /// non-finite values restore the platform default.
        core_mut pub fn set_wheel_line(&mut self, points: Option<f32>);
        /// Multiplier applied to precise trackpad/touchpad scroll deltas (default `1.0`, configured
        /// by [`App::trackpad_scroll_multiplier`](crate::App::trackpad_scroll_multiplier),
        /// [`OverlaySpec::trackpad_scroll_multiplier`](crate::OverlaySpec::trackpad_scroll_multiplier),
        /// or [`Tx::set_trackpad_scroll_multiplier`](crate::Tx::set_trackpad_scroll_multiplier)).
        core pub fn trackpad_scroll_multiplier(&self) -> f32;
        /// Sets the multiplier applied to precise trackpad/touchpad scroll deltas on this runtime.
        /// Positive finite values are kept; zero, negative, or non-finite values restore `1.0`.
        core_mut pub fn set_trackpad_scroll_multiplier(&mut self, multiplier: f32);
        core_mut pub fn fling(&mut self, x: f32, y: f32, velocity: f32);
        core pub fn has_pending_input(&self) -> bool;
        #[cfg(any(test, feature = "test-helpers"))]
        core #[doc(hidden)] pub fn has_input_waiting(&self) -> bool;
        core_mut pub fn secondary_down(&mut self, x: f32, y: f32);
        #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
        core #[doc(hidden)] pub fn secondary_claim(&self) -> &'static str;
        #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
        core_mut #[doc(hidden)] pub fn secondary_abandon(&mut self);
        driver pub fn secondary_up(&mut self, x: f32, y: f32);

        // ── Gestures, touch & scroll ───────────────────────────────────────────────────────────────

        core_mut pub fn wheel_event(&mut self, ev: WheelEvent);
        /// Feeds a wheel event (including explicit [`GesturePhase`](crate::GesturePhase) and
        /// [`WheelEvent::momentum`]) through the web wheel claim and scroll pipeline, returning
        /// `(redraw, claimed)`.
        core_mut pub fn web_wheel_event(&mut self, ev: WheelEvent) -> (bool, bool);
        core_mut pub fn magnify_event(&mut self, ev: MagnifyEvent);
        core_mut pub fn rotate_event(&mut self, ev: RotateEvent);
        core_mut pub fn smart_magnify(&mut self, x: f32, y: f32);
        core_mut #[doc(hidden)] pub fn pinch_wheel(&mut self, x: f32, y: f32, dy: f32, ticks: Option<f32>) -> bool;
        driver pub fn button_down(&mut self, x: f32, y: f32, button: PointerButton);
        driver pub fn button_up(&mut self, x: f32, y: f32, button: PointerButton);
        driver pub fn key_up(&mut self, ev: KeyEvent) -> bool;
        core #[doc(hidden)] pub fn hears_wheel(&self) -> bool;
    }

    #[inline(always)]
    #[doc(hidden)] pub fn wants_key_up(&self) -> bool {
        self.core().wants_key_up() || self.hooks.on_key_up_capture.is_some()
    }
    forward_runtime! {
        driver pub fn touch(&mut self, id: u64, phase: TouchPhase, x: f32, y: f32, time: f64);
        core pub fn touching(&self) -> bool;
        /// Sets how long a still finger must be held (in seconds) before firing a long-press
        /// secondary click (for example Android's `ViewConfiguration.getLongPressTimeout()`).
        /// Positive finite values override the `0.5` s default; zero, negative, or non-finite values
        /// restore the default.
        ///
        /// ```
        /// use rune::{Env, Runtime, el};
        ///
        /// let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::default());
        /// assert_eq!(rt.touch_long_press(), 0.5);
        /// rt.set_touch_long_press(0.4);
        /// assert_eq!(rt.touch_long_press(), 0.4);
        /// rt.set_touch_long_press(0.0);
        /// assert_eq!(rt.touch_long_press(), 0.5);
        /// ```
        core_mut pub fn set_touch_long_press(&mut self, secs: f64);
        /// Active touch long-press delay in seconds (defaults to `0.5` s).
        core pub fn touch_long_press(&self) -> f64;
        core_mut pub fn wheel_xy(&mut self, x: f32, y: f32, dx: f32, dy: f32);
        core_mut pub fn wheel_began(&mut self);
        core_mut pub fn wheel_ended(&mut self);
        core_mut pub fn fling_xy(&mut self, x: f32, y: f32, vx: f32, vy: f32);
        #[cfg(target_os = "windows")]
        core #[doc(hidden)] pub fn windows_wheel_points(&self, delta: crate::runtime::WheelScrollDelta, shift: bool) -> (f32, f32, bool);
        core pub fn scroll_at_bottom(&self, key: &str) -> Option<bool>;
        /// Whether the vertical scroll viewport keyed `key` (or the nearest one containing it) is
        /// currently following its content's bottom (`stick_bottom` pinned), as of the last frame.
        core pub fn scroll_pinned(&self, key: &str) -> Option<bool>;
        /// Authoritative wide `f64` `(x, y)` scroll offset of the viewport keyed `key` (or the
        /// nearest scroll viewport containing it), preserving precision past `2^24` points.
        core pub fn scroll_offset_f64(&self, key: &str) -> Option<(f64, f64)>;
        /// Authoritative wide `f64` `(max_x, max_y)` scroll range of the viewport keyed `key` (or the
        /// nearest scroll viewport containing it), preserving precision past `2^24` points.
        core pub fn scroll_max_f64(&self, key: &str) -> Option<(f64, f64)>;
        /// Scrolls the focused element's enclosing vertical scroll container (or, when no focused
        /// ancestor is scrolled down, the largest visible scrolled-down vertical scroll container)
        /// back to `y = 0`, gliding smoothly unless reduced motion is active (such as an iOS
        /// status-bar tap). Returns `true` when a container moved or started gliding.
        driver pub fn scroll_to_top(&mut self) -> bool;
        /// Dispatches an iOS VoiceOver Magic Tap (two-finger double tap,
        /// `accessibilityPerformMagicTap`) starting from the currently focused element, bubbling
        /// through live, enabled, modal-allowed [`El::on_magic_tap`](crate::El::on_magic_tap)
        /// ancestors and falling back to [`App::on_magic_tap`](crate::App::on_magic_tap).
        ///
        /// Returns `true` only when a handler handled the gesture; returns `false` when unhandled
        /// (so iOS runs its system default) or called re-entrantly. On Android, desktop, and web
        /// this gesture is never sent by the host; tests may call this method directly.
        ///
        /// ```
        /// # use rune::{App, AppSpec, Env, el};
        /// let spec = AppSpec::new("Player", (200.0, 120.0), || false, |_, _| el());
        /// let mut rt = App::new(spec)
        ///     .on_magic_tap(|playing, _| { *playing = !*playing; true })
        ///     .headless_runtime((200.0, 120.0), Env::default());
        /// rt.frame(0.0);
        /// assert!(rt.perform_magic_tap());
        /// assert!(rt.state);
        /// ```
        driver pub fn perform_magic_tap(&mut self) -> bool;
        /// Dispatches a predictive back gesture event (`Started`, `Progressed`, `Cancelled`, or
        /// `Committed`) through live, enabled, modal-allowed
        /// [`El::on_back_gesture`](crate::El::on_back_gesture) handlers topmost-first, falling
        /// back to [`App::on_back_gesture`](crate::App::on_back_gesture).
        ///
        /// Clamps `Progressed::progress` into `0.0..=1.0` and ignores `NaN` progress updates
        /// (returning `false`). Returns `true` only when a handler consumed the event.
        ///
        /// ```
        /// # use rune::{App, AppSpec, BackGestureEvent, BackSwipeEdge, Env, el};
        /// let spec = AppSpec::new("Nav", (360.0, 800.0), || Vec::<BackGestureEvent>::new(), |_, _| el());
        /// let mut rt = App::new(spec)
        ///     .on_back_gesture(|log, ev, _| { log.push(ev); true })
        ///     .headless_runtime((360.0, 800.0), Env::default());
        /// rt.frame(0.0);
        /// assert!(rt.back_gesture(BackGestureEvent::Started { touch_y: 200.0, edge: BackSwipeEdge::Left }));
        /// assert!(rt.back_gesture(BackGestureEvent::Progressed { progress: 0.5, touch_y: 200.0, edge: BackSwipeEdge::Left }));
        /// assert!(rt.back_gesture(BackGestureEvent::Cancelled));
        /// assert_eq!(rt.state.len(), 3);
        /// ```
        driver pub fn back_gesture(&mut self, event: crate::BackGestureEvent) -> bool;
        /// Dispatches a device shake event to [`App::on_shake`](crate::App::on_shake).
        ///
        /// Returns `true` when a handler was registered and ran (and `false` when unset or while
        /// the runtime is showing a caught panic). On iOS and Android the host calls this
        /// automatically when subscribed; desktop and web hosts never send it, and tests may call
        /// it directly.
        driver pub fn shake(&mut self) -> bool;
        /// Dispatches a screenshot-taken event to [`App::on_screenshot`](crate::App::on_screenshot).
        ///
        /// Returns `true` when a handler was registered and ran (and `false` when unset or while
        /// the runtime is showing a caught panic). On iOS and Android 14+ the host calls this
        /// automatically when subscribed; desktop and web hosts never send it, and tests may call
        /// it directly.
        driver pub fn screenshot(&mut self) -> bool;
        #[cfg(any(all(target_os = "ios", feature = "accessibility"), any(test, feature = "test-helpers")))]
        driver #[doc(hidden)] pub fn perform_magic_tap_node(&mut self, target: rune_a11y::NodeId) -> bool;

        // ── Keys, IME, physical & modifiers ────────────────────────────────────────────────────────

        core_mut pub fn key(&mut self, ev: KeyEvent);
        core_mut pub fn repeat_key(&mut self, ev: KeyEvent);
    }

    #[inline]
    pub fn ime(&mut self, ev: Ime) {
        crate::runtime::hooks::register_edit();
        self.core_mut().ime(ev);
    }

    #[inline]
    pub fn finish_composition(&mut self) {
        crate::runtime::hooks::register_edit();
        self.core_mut().finish_composition();
    }

    #[inline(always)]
    pub fn paste(&mut self, text: impl Into<String>) {
        self.core_mut().paste(text.into());
    }
    forward_runtime! {
        core_mut pub fn paste_content(&mut self, content: crate::ClipboardContent);
        #[cfg(any(test, feature = "test-helpers"))]
        core #[doc(hidden)] pub fn accepts_paste(&self) -> bool;
        #[cfg(any(test, feature = "test-helpers"))]
        core #[doc(hidden)] pub fn paste_target(&self) -> Option<String>;
        #[cfg(any(test, feature = "test-helpers"))]
        core #[doc(hidden)] pub fn paste_forms(&self, target: Option<&str>) -> crate::clipboard::Forms;
        #[cfg(any(test, feature = "test-helpers"))]
        core_mut #[doc(hidden)] pub fn paste_result(&mut self, target: Option<String>, content: crate::ClipboardContent);
        #[cfg(any(test, feature = "test-helpers"))]
        core_mut #[doc(hidden)] pub fn paste_result_queued(&mut self, id: u64, content: Option<crate::ClipboardContent>) -> bool;
        #[cfg(any(test, feature = "test-helpers"))]
        core_mut #[doc(hidden)] pub fn cancel_pending_pastes(&mut self);
        /// The active input method's cursor or preedit area in view points
        /// (`[x, y, width, height]`), or `None` when no editable text field (or
        /// [`El::ime_cursor`](crate::El::ime_cursor)) owns the input method, or when the focused
        /// field is secure or inside an [`El::secure`](crate::El::secure) subtree.
        core pub fn ime_area(&self) -> Option<[f32; 4]>;
        /// The active input method's cursor or preedit area in window points
        /// (`[x, y, width, height]`), converted via [`Self::to_window`], or `None` when
        /// [`Self::ime_area`] is `None`.
        core pub fn window_ime_area(&self) -> Option<[f32; 4]>;
        /// Overrides the active [`El::ime_cursor`](crate::El::ime_cursor) cursor area in view
        /// points (`[x, y, width, height]`), or clears the override when `None` (or non-finite).
        ///
        /// Applies only while an [`El::ime_cursor`](crate::El::ime_cursor) element is active and
        /// no built-in `text_input` has focus, stays suppressed on
        /// [`El::secure`](crate::El::secure) focus, clamps negative widths/heights to `0.0`, and
        /// clears automatically when keyboard focus moves.
        core_mut pub fn set_ime_area_override(&mut self, area: Option<[f32; 4]>);
        /// The currently stored IME cursor area override in view points, if any.
        core pub fn ime_area_override(&self) -> Option<[f32; 4]>;
        /// Whether the active [`El::ime_cursor`](crate::El::ime_cursor) asks for Option/Alt to act
        /// as Alt, or `OptionAsAlt::None` when none is active or focused IME is secure.
        core pub fn ime_option_as_alt(&self) -> crate::OptionAsAlt;
        /// Content purpose hint advertised by the active
        /// [`El::ime_cursor`](crate::El::ime_cursor), or `ImePurpose::Normal` when none is active
        /// or focused IME is secure.
        core pub fn ime_purpose(&self) -> crate::ImePurpose;
        /// The focused editable field's text window around its selection for platform input
        /// methods (reconversion and context-aware conversion), or `None` when no editable field
        /// is focused, while a composition is open, or when the focused field is secure or inside
        /// an [`El::secure`](crate::El::secure) subtree.
        core pub fn ime_text(&self) -> Option<crate::edit::ImeText>;
        /// The focused field's open IME composition (preedit) text and optional byte cursor range
        /// within it, or `None` when no composition is open or when the focused field is secure or
        /// inside an [`El::secure`](crate::El::secure) subtree.
        core pub fn focused_preedit(&self) -> Option<(&str, Option<(usize, usize)>)>;
        core pub fn has_secure_focus(&self) -> bool;
        core pub fn has_focus(&self) -> bool;
        core #[doc(hidden)] pub fn focus_claims_menu_keys(&self) -> bool;
        core_mut pub fn set_modifier_keys(&mut self, enabled: bool);
        core pub fn modifier_keys(&self) -> bool;
        core_mut #[doc(hidden)] pub fn seed_held_modifiers(&mut self, keys: &[(crate::PhysicalKeyCode, Option<crate::Modifier>)]);
        core_mut #[doc(hidden)] pub fn unseed_held_modifiers(&mut self, keys: &[(crate::PhysicalKeyCode, Option<crate::Modifier>)]);
        /// Set the extended modifier and lock state reported by [`Tx::key_modifier_state`](crate::Tx::key_modifier_state).
        core_mut pub fn set_key_modifier_state(&mut self, state: crate::KeyModifierState);
        /// Current extended modifier and lock state reported by [`Tx::key_modifier_state`](crate::Tx::key_modifier_state).
        core pub fn key_modifier_state(&self) -> crate::KeyModifierState;
        /// Currently held standard keyboard modifiers (`shift`, `ctrl`, `alt`, `logo`, `cmd`),
        /// updated immediately as physical keyboard and modifier events arrive.
        core pub fn held_mods(&self) -> crate::Mods;
        /// Opt into hardware media transport keys ([`Key::Media`](crate::Key::Media)), matching
        /// [`App::media_keys`](crate::App::media_keys). Off by default so apps without it receive
        /// no media key events.
        ///
        /// ```
        /// # use rune::{Cx, El, Env, Key, KeyEvent, MediaKey, Runtime, el};
        /// # fn view(_: &bool, _: &mut Cx<bool>) -> El { el().size(100.0, 100.0) }
        /// let mut rt = Runtime::new(false, view, (100.0, 100.0), Env::new(true, 1.0));
        /// rt.set_media_keys(true);
        /// rt.on_key = Some(|playing, ev, _| {
        ///     if ev.key == Key::Media(MediaKey::PlayPause) { *playing = !*playing; return true; }
        ///     false
        /// });
        /// rt.frame(0.0);
        /// rt.key(KeyEvent::from(Key::Media(MediaKey::PlayPause)));
        /// rt.frame(0.0);
        /// assert!(rt.state);
        /// ```
        core_mut pub fn set_media_keys(&mut self, enabled: bool);
        /// Whether hardware media transport keys ([`Key::Media`](crate::Key::Media)) are enabled
        /// for this runtime.
        ///
        /// ```
        /// # use rune::{Env, Runtime, el};
        /// let mut rt = Runtime::new((), |_, _| el(), (100.0, 100.0), Env::new(true, 1.0));
        /// assert!(!rt.media_keys());
        /// rt.set_media_keys(true);
        /// assert!(rt.media_keys());
        /// ```
        core pub fn media_keys(&self) -> bool;
    }

    /// Queue a key press carrying its physical key code ([`Tx::physical_key`](crate::Tx::physical_key))
    /// and unmodified layout character ([`Tx::key_base`](crate::Tx::key_base)), as a window host
    /// delivers a key press. Use [`Self::physical_key_input`] to also send auto-repeat or release
    /// physical events.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Key, KeyEvent, Keybind, Mods, PhysicalKeyCode, Runtime, col};
    /// # fn view(_: &bool, _: &mut Cx<bool>) -> El { col().size(100.0, 100.0) }
    /// let mut rt = Runtime::new(false, view, (100.0, 100.0), Env::new(true, 1.0));
    /// rt.on_key = Some(|matched, ev, tx| {
    ///     *matched = Keybind::new("j").matches_tx(ev, tx);
    ///     true
    /// });
    /// rt.frame(0.0);
    /// rt.key_with(
    ///     KeyEvent { key: Key::Text("о".into()), mods: Mods::default() },
    ///     PhysicalKeyCode::KeyJ,
    ///     Some('j'),
    /// );
    /// rt.frame(0.0);
    /// assert!(rt.state);
    /// ```
    #[inline(always)]
    pub fn key_with(
        &mut self,
        event: KeyEvent,
        physical: crate::PhysicalKeyCode,
        base: Option<char>,
    ) {
        let input = PhysicalInput::Key {
            key: physical,
            mods: event.mods,
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Default::default(),
        };
        self.physical_key_input(input, event, base);
    }

    /// Queue a dead-key press together with the IME preedit it starts, matching how macOS offers
    /// an Option dead key (such as Option+E or Option+N on a US layout) to key handlers before
    /// applying its composition.
    ///
    /// When a composition is already open, `preedit` is applied directly and `event` is not
    /// offered to key handlers. Otherwise `event` routes through the normal key handlers with
    /// [`Tx::physical_key`](crate::Tx::physical_key) and [`Tx::key_base`](crate::Tx::key_base)
    /// set: if a handler claims it, `preedit` is dropped and the runtime requests an IME reset so
    /// the host discards its marked text; if none claims it, `preedit` is applied like
    /// [`Self::ime`].
    #[inline]
    pub fn dead_key(
        &mut self,
        event: KeyEvent,
        physical: crate::PhysicalKeyCode,
        base: Option<char>,
        preedit: Ime,
    ) {
        crate::runtime::hooks::register_edit();
        self.core_mut().dead_key(event, Some(physical), base, preedit);
    }
    forward_runtime! {
        core_mut pub fn physical_input(&mut self, event: PhysicalInput);
        /// Queue a physical keyboard event paired with its logical [`KeyEvent`] and unmodified layout
        /// character ([`Tx::key_base`](crate::Tx::key_base)), as a native host delivers presses,
        /// repeats and releases. Focused [`El::on_physical_input`](crate::El::on_physical_input)
        /// handlers see `event` first; if unconsumed, `key` routes to key handlers (or `on_key_up`
        /// when `pressed` is false) with `tx.physical_key()` and `tx.key_base()` set.
        ///
        /// ```
        /// # use rune::{Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode, Runtime, col};
        /// # fn view(_: &bool, _: &mut Cx<bool>) -> El { col().size(100.0, 100.0) }
        /// let mut rt = Runtime::new(false, view, (100.0, 100.0), Env::new(true, 1.0));
        /// rt.on_key = Some(|repeated, _, tx| { *repeated = tx.key_repeat(); true });
        /// rt.frame(0.0);
        /// let mods = Mods::default();
        /// rt.physical_key_input(
        ///     PhysicalInput::Key { key: PhysicalKeyCode::KeyJ, mods, pressed: true, repeat: true, text: None, consumed_mods: Default::default() },
        ///     KeyEvent { key: Key::Text("j".into()), mods },
        ///     Some('j'),
        /// );
        /// rt.frame(0.0);
        /// assert!(rt.state);
        /// ```
        driver pub fn physical_key_input(&mut self, event: PhysicalInput, key: KeyEvent, base: Option<char>);
        /// Like [`Self::physical_key_input`], carrying a pending platform fallback action
        /// ([`Tx::key_fallback`](crate::Tx::key_fallback)) as a window host delivers handed-over
        /// standard window keys (`Close`, `Minimize`), `Alt+Space` (`WindowMenu`), or a
        /// [`MenuItem::keys_first`](crate::MenuItem::keys_first) shortcut (`Menu`).
        ///
        /// When no handler consumes the press and the fallback fires on that press (`Close`,
        /// `Minimize`, and `WindowMenu` fire only on the initial press, not repeats; `Menu` fires on
        /// repeats too), Rune carries out the corresponding runtime fallback action (user close
        /// request, minimize, or window menu request; for `Menu`, `tx.key_fallback()` reports
        /// `Some(KeyFallback::Menu)` and an unconsumed press counts as handled).
        driver pub fn physical_key_input_with_fallback(&mut self, event: PhysicalInput, key: KeyEvent, base: Option<char>, fallback: crate::KeyFallback);
        /// Like [`Self::physical_key_input`], with an optional logical [`KeyEvent`] and a
        /// layout-level logical modifier override (such as
        /// [`Modifier::AltGraph`](crate::Modifier::AltGraph) when physical `AltRight` is mapped to
        /// `ISO_Level3_Shift`).
        ///
        /// Pass `key: None` for standalone modifier presses/releases or
        /// [`PhysicalInput::Modifiers`] observations. Returns `true` when the host needs to
        /// request a frame for this event (and `false` for a no-op observation at rest when no
        /// handler or pending modifier release reacts).
        driver pub fn physical_key_input_with_modifier(&mut self, event: PhysicalInput, key: Option<KeyEvent>, base: Option<char>, logical_modifier: Option<crate::Modifier>) -> bool;
        #[cfg_attr(any(target_os = "windows", target_os = "ios", target_os = "android"), allow(dead_code))]
        driver #[doc(hidden)] pub fn physical_with_fallback(&mut self, event: PhysicalInput, key: Option<KeyEvent>) -> bool;
        driver #[doc(hidden)] pub fn physical_then(&mut self, event: PhysicalInput, key: Option<KeyEvent>, base: Option<char>, unhandled: Option<Unhandled>) -> bool;
        driver #[doc(hidden)] pub fn physical_observation(&mut self, event: PhysicalInput) -> bool;
    }
}

/// Normalizes an app-supplied IME cursor area override (`[x, y, width, height]` in view points),
/// dropping non-finite rectangles and clamping negative widths or heights to `0.0`.
#[inline]
pub(crate) fn sanitize_ime_area_override(area: Option<[f32; 4]>) -> Option<[f32; 4]> {
    let [x, y, w, h] = area?;
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
        return None;
    }
    Some([x, y, w.max(0.0), h.max(0.0)])
}

impl RuntimeCore {
    #[inline]
    pub(crate) fn resolve_ime_area(&self) -> Option<[f32; 4]> {
        if let Some(area) = self.shared_popup_ime_area() {
            return area;
        }
        if self.focused_ime_is_secure() {
            return None;
        }
        if self.ime_area.is_some()
            && self.focused_input().is_none()
            && let Some(area) = self.edit.ime_area_override
        {
            return Some(area);
        }
        self.ime_area
    }

    /// Overrides the active [`El::ime_cursor`](crate::El::ime_cursor) cursor area in view points
    /// (`[x, y, width, height]`), or clears the override when `None` (or non-finite).
    #[inline]
    #[doc(hidden)] pub fn set_ime_area_override(&mut self, area: Option<[f32; 4]>) {
        self.edit.ime_area_override = sanitize_ime_area_override(area);
    }

    /// Returns the currently stored IME cursor area override in view points, if any.
    #[inline]
    #[doc(hidden)] pub fn ime_area_override(&self) -> Option<[f32; 4]> {
        self.edit.ime_area_override
    }

    /// Whether applying `area` would change the stored IME cursor area override.
    #[inline]
    pub(crate) fn ime_area_override_changes(&self, area: Option<[f32; 4]>) -> bool {
        sanitize_ime_area_override(area) != self.edit.ime_area_override
    }
}
