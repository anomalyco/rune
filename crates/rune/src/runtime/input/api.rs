//! Thin `#[inline(always)]` public and crate-internal forwarders on [`Runtime<S>`] delegating
//! to non-generic [`RuntimeCore`] for pointer, keyboard, gesture, touch, scroll, drop, popup,
//! file dialog, titlebar, help, and text selection.

use std::path::PathBuf;

use super::*;
#[cfg(test)]
use crate::file_dialog::DialogOutcome;
use crate::file_dialog::{FileDialogError, FileDialogKind, FileDialogOptions, FileHandle};
#[cfg(any(test, target_arch = "wasm32"))]
use crate::popup_menu::Show;
use crate::popup_menu::{PopupMenu, PopupMenuError};
use crate::{MagnifyEvent, PhysicalInput, PointerButton, RotateEvent, WheelEvent};

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    // ── Pointer & secondary ────────────────────────────────────────────────────────────────────

    #[inline(always)]
    pub fn pointer_move(&mut self, x: f32, y: f32) {
        self.with_scoped_driver(|core, app| core.pointer_move(app, x, y));
    }

    #[inline(always)]
    pub(crate) fn observe_pointer(&mut self, x: f32, y: f32) -> bool {
        self.with_scoped_driver(|core, app| core.observe_pointer(app, x, y))
    }

    #[inline(always)]
    pub(crate) fn pointer_captured(&self) -> bool { self.core().pointer_captured() }
    /// Sets the window's content top-left in physical desktop pixels, or `None` when the host
    /// has no desktop coordinates (headless runs, the web, Wayland).
    ///
    /// Used by native window hosts and by headless tests exercising desktop-pixel coordinates
    /// such as [`Drag::screen_point`](crate::Drag::screen_point) and
    /// [`PayloadDragOutcome::ReleasedOutside`](crate::PayloadDragOutcome::ReleasedOutside).
    /// For global screen-point coordinates reported by
    /// [`El::on_screen_layout`](crate::El::on_screen_layout), see [`Self::set_window_origin`].
    #[inline(always)]
    pub fn set_window_pixels(&mut self, pixels: Option<(i32, i32)>) { self.core_mut().set_window_pixels(pixels); }
    #[inline(always)]
    pub(crate) fn window_moved(&mut self, dx: f32, dy: f32) { self.core_mut().window_moved(dx, dy); }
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
    #[inline(always)]
    pub fn cancel_pointer(&mut self) { self.core_mut().cancel_pointer(); }
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn disarm_drag_out(&mut self) { self.core_mut().disarm_drag_out(); }

    #[inline(always)]
    pub fn pointer_down(&mut self, x: f32, y: f32) {
        self.with_scoped_driver(|core, app| core.pointer_down(app, x, y));
    }

    #[inline(always)]
    pub fn pointer_up(&mut self, x: f32, y: f32) {
        self.with_scoped_driver(|core, app| core.pointer_up(app, x, y));
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn pointer_release_lost(&mut self, x: f32, y: f32) {
        self.with_scoped_driver(|core, app| core.pointer_release_lost(app, x, y));
    }

    #[inline(always)]
    pub fn pointer_leave(&mut self) { self.core_mut().pointer_leave(); }
    #[inline(always)]
    pub fn pressing(&self) -> bool { self.core().pressing() }
    #[inline(always)]
    pub fn pointer(&self) -> Option<(f32, f32)> { self.core().pointer() }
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
    #[inline(always)]
    pub fn pointer_locked(&self) -> bool { self.core().pointer_locked() }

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
    #[inline(always)]
    pub fn pointer_motion(&mut self, dx: f32, dy: f32) { self.core_mut().pointer_motion(dx, dy); }

    /// The programmatic pointer mode currently applied by this runtime
    /// ([`PointerMode`](crate::PointerMode), requested via
    /// [`Tx::set_pointer_mode`](crate::Tx::set_pointer_mode)).
    ///
    /// Always [`PointerMode::FREE`](crate::PointerMode::FREE) in a headless `Runtime`, while
    /// unfocused, or on platforms without programmatic pointer grabs.
    #[inline(always)]
    pub fn pointer_mode(&self) -> crate::PointerMode { self.core().pointer_mode() }

    /// Drains the summed raw relative mouse motion `[dx, dy]` in logical points accumulated while
    /// programmatic pointer mode was grabbed or hidden.
    #[inline(always)]
    pub fn take_raw_pointer_motion(&mut self) -> [f32; 2] { self.core_mut().take_raw_pointer_motion() }

    /// Drains all raw mouse button press and release events accumulated while programmatic pointer
    /// mode was grabbed or hidden, in arrival order.
    #[inline(always)]
    pub fn take_raw_pointer_buttons(&mut self) -> Vec<crate::PointerButtonEvent> {
        self.core_mut().take_raw_pointer_buttons()
    }

    #[inline(always)]
    pub(crate) fn set_pointer_lock_supported(&mut self, supported: bool) { self.core_mut().set_pointer_lock_supported(supported); }
    /// Native overlay regions from the most recent frame, in logical view points (`[x0, y0, x1, y1]`).
    /// Map through [`Self::to_window`] before forwarding to a native surface or OS input shape.
    #[inline(always)]
    pub fn hit_regions(&self) -> &[[f32; 4]] { self.core().hit_regions() }
    #[inline(always)]
    pub fn cursor(&self) -> crate::el::Cursor { self.core().cursor() }
    #[inline(always)]
    pub fn wheel(&mut self, x: f32, y: f32, dy: f32) { self.core_mut().wheel(x, y, dy); }
    /// Whether whole mouse-wheel notches ease smoothly rather than jumping immediately
    /// (default `true`, configured by [`App::wheel_glide`](crate::App::wheel_glide) or
    /// [`OverlaySpec::wheel_glide`](crate::OverlaySpec::wheel_glide)).
    #[inline(always)]
    pub fn wheel_glide(&self) -> bool { self.core().wheel_glide() }
    /// Turns mouse-wheel notch easing on or off for this runtime (default `true`).
    #[inline(always)]
    pub fn set_wheel_glide(&mut self, on: bool) { self.core_mut().set_wheel_glide(on); }
    /// Whether phased trackpad scroll gestures synthesize elastic edge rubber-band and release
    /// momentum coasting (configured by [`App::trackpad_momentum`](crate::App::trackpad_momentum),
    /// [`OverlaySpec::trackpad_momentum`](crate::OverlaySpec::trackpad_momentum), or
    /// [`Tx::set_trackpad_momentum`](crate::Tx::set_trackpad_momentum); defaults to `true` on
    /// native Linux/BSD windows and overlays and `false` on macOS, Windows, web, and headless
    /// runtimes).
    #[inline(always)]
    pub fn trackpad_momentum(&self) -> bool { self.core().trackpad_momentum() }
    /// Turns synthesized trackpad rubber-band and release momentum on or off for this runtime.
    #[inline(always)]
    pub fn set_trackpad_momentum(&mut self, on: bool) { self.core_mut().set_trackpad_momentum(on); }
    /// Easing curve used for whole mouse-wheel notches when wheel glide is enabled
    /// (default [`WheelCurve::Chromium`], configured by
    /// [`App::wheel_curve`](crate::App::wheel_curve) or
    /// [`OverlaySpec::wheel_curve`](crate::OverlaySpec::wheel_curve)).
    #[inline(always)]
    pub fn wheel_curve(&self) -> crate::WheelCurve { self.core().wheel_curve() }
    /// Sets the easing curve used for whole mouse-wheel notches on this runtime.
    #[inline(always)]
    pub fn set_wheel_curve(&mut self, curve: crate::WheelCurve) { self.core_mut().set_wheel_curve(curve); }
    /// Configured window points per mouse-wheel line/notch, or `None` when using the platform
    /// default (Windows `SPI_GETWHEELSCROLLLINES`, 120 pt on Linux, 40 pt on macOS and web).
    #[inline(always)]
    pub fn wheel_line(&self) -> Option<f32> { self.core().wheel_line() }
    /// Overrides how many window points one mouse-wheel line/notch scrolls for this runtime.
    /// Positive finite values override the platform default; `None`, zero, negative, or
    /// non-finite values restore the platform default.
    #[inline(always)]
    pub fn set_wheel_line(&mut self, points: Option<f32>) { self.core_mut().set_wheel_line(points); }
    #[inline(always)]
    pub fn fling(&mut self, x: f32, y: f32, velocity: f32) { self.core_mut().fling(x, y, velocity); }
    #[inline(always)]
    pub fn has_pending_input(&self) -> bool { self.core().has_pending_input() }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn has_input_waiting(&self) -> bool { self.core().has_input_waiting() }

    #[inline(always)]
    pub fn secondary_down(&mut self, x: f32, y: f32) { self.core_mut().secondary_down(x, y); }
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn secondary_claim(&self) -> &'static str { self.core().secondary_claim() }
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn secondary_abandon(&mut self) { self.core_mut().secondary_abandon(); }
    #[inline(always)]
    pub fn secondary_up(&mut self, x: f32, y: f32) {
        self.with_scoped_driver(|core, app| core.secondary_up(app, x, y));
    }

    // ── Gestures, touch & scroll ───────────────────────────────────────────────────────────────

    #[inline(always)]
    pub fn wheel_event(&mut self, ev: WheelEvent) { self.core_mut().wheel_event(ev); }
    #[inline(always)]
    pub fn magnify_event(&mut self, ev: MagnifyEvent) { self.core_mut().magnify_event(ev); }
    #[inline(always)]
    pub fn rotate_event(&mut self, ev: RotateEvent) { self.core_mut().rotate_event(ev); }
    #[inline(always)]
    pub fn smart_magnify(&mut self, x: f32, y: f32) { self.core_mut().smart_magnify(x, y); }
    #[inline(always)]
    pub(crate) fn pinch_wheel(&mut self, x: f32, y: f32, dy: f32, ticks: Option<f32>) -> bool { self.core_mut().pinch_wheel(x, y, dy, ticks) }
    #[inline(always)]
    pub fn button_down(&mut self, x: f32, y: f32, button: PointerButton) {
        self.with_scoped_driver(|core, app| core.button_down(app, x, y, button));
    }
    #[inline(always)]
    pub fn button_up(&mut self, x: f32, y: f32, button: PointerButton) {
        self.with_scoped_driver(|core, app| core.button_up(app, x, y, button));
    }
    #[inline(always)]
    pub fn key_up(&mut self, ev: KeyEvent) -> bool {
        self.with_scoped_driver(|core, app| core.key_up(app, ev))
    }
    #[inline(always)]
    pub(crate) fn hears_wheel(&self) -> bool { self.core().hears_wheel() }
    #[inline(always)]
    pub(crate) fn wants_key_up(&self) -> bool { self.core().wants_key_up() || self.hooks.on_key_up_capture.is_some() }

    #[inline(always)]
    pub fn touch(&mut self, id: u64, phase: TouchPhase, x: f32, y: f32, time: f64) {
        self.with_scoped_driver(|core, app| core.touch(app, id, phase, x, y, time));
    }
    #[inline(always)]
    pub fn touching(&self) -> bool { self.core().touching() }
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
    #[inline(always)]
    pub fn set_touch_long_press(&mut self, secs: f64) { self.core_mut().set_touch_long_press(secs); }
    /// Active touch long-press delay in seconds (defaults to `0.5` s).
    #[inline(always)]
    pub fn touch_long_press(&self) -> f64 { self.core().touch_long_press() }

    #[inline(always)]
    pub fn wheel_xy(&mut self, x: f32, y: f32, dx: f32, dy: f32) { self.core_mut().wheel_xy(x, y, dx, dy); }
    #[inline(always)]
    pub fn wheel_began(&mut self) { self.core_mut().wheel_began(); }
    #[inline(always)]
    pub fn wheel_ended(&mut self) { self.core_mut().wheel_ended(); }
    #[inline(always)]
    pub fn fling_xy(&mut self, x: f32, y: f32, vx: f32, vy: f32) { self.core_mut().fling_xy(x, y, vx, vy); }
    #[cfg(target_os = "windows")]
    #[inline(always)]
    pub(crate) fn windows_wheel_points(&self, delta: winit::event::MouseScrollDelta, shift: bool) -> (f32, f32, bool) {
        self.core().windows_wheel_points(delta, shift)
    }
    #[inline(always)]
    pub fn scroll_at_bottom(&self, key: &str) -> Option<bool> { self.core().scroll_at_bottom(key) }
    /// Whether the vertical scroll viewport keyed `key` (or the nearest one containing it) is
    /// currently following its content's bottom (`stick_bottom` pinned), as of the last frame.
    #[inline(always)]
    pub fn scroll_pinned(&self, key: &str) -> Option<bool> { self.core().scroll_pinned(key) }
    /// Authoritative wide `f64` `(x, y)` scroll offset of the viewport keyed `key` (or the
    /// nearest scroll viewport containing it), preserving precision past `2^24` points.
    #[inline(always)]
    pub fn scroll_offset_f64(&self, key: &str) -> Option<(f64, f64)> { self.core().scroll_offset_f64(key) }
    /// Authoritative wide `f64` `(max_x, max_y)` scroll range of the viewport keyed `key` (or the
    /// nearest scroll viewport containing it), preserving precision past `2^24` points.
    #[inline(always)]
    pub fn scroll_max_f64(&self, key: &str) -> Option<(f64, f64)> { self.core().scroll_max_f64(key) }
    /// Scrolls the focused element's enclosing vertical scroll container (or, when no focused
    /// ancestor is scrolled down, the largest visible scrolled-down vertical scroll container)
    /// back to `y = 0`, gliding smoothly unless reduced motion is active (such as an iOS
    /// status-bar tap). Returns `true` when a container moved or started gliding.
    #[inline(always)]
    pub fn scroll_to_top(&mut self) -> bool {
        self.with_scoped_driver(|core, app| core.scroll_to_top(app))
    }

    // ── Keys, IME, physical & modifiers ────────────────────────────────────────────────────────

    #[inline(always)]
    pub fn key(&mut self, ev: KeyEvent) { self.core_mut().key(ev); }
    #[inline(always)]
    pub fn repeat_key(&mut self, ev: KeyEvent) { self.core_mut().repeat_key(ev); }
    #[inline(always)]
    pub fn ime(&mut self, ev: Ime) { self.core_mut().ime(ev); }
    #[inline(always)]
    pub fn finish_composition(&mut self) { self.core_mut().finish_composition(); }
    #[inline(always)]
    pub fn paste(&mut self, text: impl Into<String>) { self.core_mut().paste(text.into()); }
    #[inline(always)]
    pub fn paste_content(&mut self, content: crate::ClipboardContent) { self.core_mut().paste_content(content); }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn accepts_paste(&self) -> bool { self.core().accepts_paste() }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn paste_target(&self) -> Option<String> { self.core().paste_target() }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn paste_forms(&self, target: Option<&str>) -> crate::clipboard::Forms { self.core().paste_forms(target) }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn paste_result(&mut self, target: Option<String>, content: crate::ClipboardContent) { self.core_mut().paste_result(target, content); }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn paste_result_queued(&mut self, id: u64, content: Option<crate::ClipboardContent>) -> bool { self.core_mut().paste_result_queued(id, content) }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn cancel_pending_pastes(&mut self) { self.core_mut().cancel_pending_pastes(); }
    #[inline(always)]
    pub fn has_secure_focus(&self) -> bool { self.core().has_secure_focus() }
    #[inline(always)]
    pub fn has_focus(&self) -> bool { self.core().has_focus() }

    #[inline(always)]
    pub fn set_modifier_keys(&mut self, enabled: bool) { self.core_mut().set_modifier_keys(enabled); }
    #[inline(always)]
    pub fn modifier_keys(&self) -> bool { self.core().modifier_keys() }
    /// Set the extended modifier and lock state reported by [`Tx::key_modifier_state`](crate::Tx::key_modifier_state).
    #[inline(always)]
    pub fn set_key_modifier_state(&mut self, state: crate::KeyModifierState) { self.core_mut().set_key_modifier_state(state); }
    /// Current extended modifier and lock state reported by [`Tx::key_modifier_state`](crate::Tx::key_modifier_state).
    #[inline(always)]
    pub fn key_modifier_state(&self) -> crate::KeyModifierState { self.core().key_modifier_state() }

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
    #[inline(always)]
    pub fn set_media_keys(&mut self, enabled: bool) { self.core_mut().set_media_keys(enabled); }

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
    #[inline(always)]
    pub fn media_keys(&self) -> bool { self.core().media_keys() }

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
    pub fn key_with(&mut self, event: KeyEvent, physical: crate::PhysicalKeyCode, base: Option<char>) {
        let input = PhysicalInput::Key { key: physical, mods: event.mods, pressed: true, repeat: false, text: None, consumed_mods: Default::default() };
        self.physical_key_input(input, event, base);
    }

    #[inline(always)]
    pub fn physical_input(&mut self, event: PhysicalInput) { self.core_mut().physical_input(event); }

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
    #[inline(always)]
    pub fn physical_key_input(&mut self, event: PhysicalInput, key: KeyEvent, base: Option<char>) {
        self.with_scoped_driver(|core, app| core.physical_key_input(app, event, key, base));
    }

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
    #[inline(always)]
    pub fn physical_key_input_with_fallback(
        &mut self,
        event: PhysicalInput,
        key: KeyEvent,
        base: Option<char>,
        fallback: crate::KeyFallback,
    ) {
        self.with_scoped_driver(|core, app| core.physical_key_input_with_fallback(app, event, key, base, fallback));
    }
    #[cfg_attr(any(target_os = "windows", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn physical_with_fallback(&mut self, event: PhysicalInput, key: Option<KeyEvent>) -> bool {
        self.with_scoped_driver(|core, app| core.physical_with_fallback(app, event, key))
    }
    #[inline(always)]
    pub(crate) fn physical_then(&mut self, event: PhysicalInput, key: Option<KeyEvent>, base: Option<char>, unhandled: Option<Unhandled>) -> bool {
        self.with_scoped_driver(|core, app| core.physical_then(app, event, key, base, unhandled))
    }
    #[inline(always)]
    pub(crate) fn physical_observation(&mut self, event: PhysicalInput) -> bool {
        self.with_scoped_driver(|core, app| core.physical_observation(app, event))
    }

    // ── Drag & drop, drag-out, help, titlebar, popup, file dialog & selection ─────────────────

    #[inline(always)]
    pub fn drag_files(&mut self, paths: Vec<PathBuf>, at: Option<(f32, f32)>) { self.core_mut().drag_files(paths, at); }
    #[inline(always)]
    pub fn drag_files_with(&mut self, paths: Vec<PathBuf>, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations) {
        self.core_mut().drag_files_with(paths, at, mods, allowed);
    }
    #[inline(always)]
    pub fn drag_files_to(&mut self, at: Option<(f32, f32)>) -> bool { self.core_mut().drag_files_to(at) }
    #[inline(always)]
    pub fn drag_files_to_with(&mut self, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations) -> bool {
        self.core_mut().drag_files_to_with(at, mods, allowed)
    }
    #[inline(always)]
    pub fn drag_files_leave(&mut self) { self.core_mut().drag_files_leave(); }
    #[inline(always)]
    pub fn drag_file_handles(&mut self, at: Option<(f32, f32)>) { self.core_mut().drag_file_handles(at); }
    #[inline(always)]
    pub fn drag_file_handles_with(&mut self, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations) {
        self.core_mut().drag_file_handles_with(at, mods, allowed);
    }
    #[inline(always)]
    pub fn drag_text(&mut self, at: Option<(f32, f32)>) { self.core_mut().drag_text(at); }
    #[inline(always)]
    pub fn drag_text_with(&mut self, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations) {
        self.core_mut().drag_text_with(at, mods, allowed);
    }
    #[inline(always)]
    pub fn drop_files(&mut self, paths: Vec<PathBuf>, at: Option<(f32, f32)>) { self.core_mut().drop_files(paths, at); }
    #[inline(always)]
    pub fn drop_files_with(&mut self, paths: Vec<PathBuf>, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations, operation: Option<crate::DragOperation>) {
        self.core_mut().drop_files_with(paths, at, mods, allowed, operation);
    }
    #[inline(always)]
    pub fn drop_file_handles(&mut self, handles: Vec<crate::FileHandle>, at: Option<(f32, f32)>) {
        self.core_mut().drop_file_handles(handles, at);
    }
    #[inline(always)]
    pub fn drop_file_handles_with(&mut self, handles: Vec<crate::FileHandle>, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations, operation: Option<crate::DragOperation>) {
        self.core_mut().drop_file_handles_with(handles, at, mods, allowed, operation);
    }
    #[inline(always)]
    pub fn drop_text(&mut self, text: impl Into<String>, at: Option<(f32, f32)>) {
        self.core_mut().drop_text(text, at);
    }
    #[inline(always)]
    pub fn drop_text_with(&mut self, text: impl Into<String>, at: Option<(f32, f32)>, mods: crate::Mods, allowed: crate::DragOperations, operation: Option<crate::DragOperation>) {
        self.core_mut().drop_text_with(text, at, mods, allowed, operation);
    }
    #[inline(always)]
    pub fn dragging_files(&self) -> bool { self.core().dragging_files() }
    #[inline(always)]
    pub fn drop_hovered(&self) -> Option<String> { self.core().drop_hovered() }
    #[inline(always)]
    pub fn drop_rejected_hovered(&self) -> Option<String> { self.core().drop_rejected_hovered() }
    #[inline(always)]
    pub fn drop_feedback(&self) -> Option<&crate::DropFeedback> { self.core().drop_feedback() }
    /// Whether an in-app typed payload drag session is currently active in this process.
    #[inline(always)]
    pub fn is_app_dragging(&self) -> bool { self.core().is_app_dragging() }
    /// Snapshot of the active in-app typed payload drag session, if any.
    #[inline(always)]
    pub fn active_app_drag(&self) -> Option<crate::ActiveAppDragInfo> { self.core().active_app_drag() }
    /// Key (or path when unkeyed) of the currently hovered in-app drop target in this window.
    #[inline(always)]
    pub fn app_drag_hovered(&self) -> Option<String> { self.core().app_drag_hovered() }
    /// Logical rect `[x, y, w, h]` of the in-app drag preview drawn on the last frame, if any.
    #[inline(always)]
    pub fn app_drag_preview_rect(&self) -> Option<[f32; 4]> { self.core().app_drag_preview_rect() }

    #[inline(always)]
    pub(crate) fn take_drag_out(&mut self) -> Option<crate::drag_out::DragOutStart> { self.core_mut().take_drag_out() }
    #[inline(always)]
    pub(crate) fn drag_end_sink(&self) -> crate::drag_out::DragEnds { self.core().drag_end_sink() }
    #[inline(always)]
    pub(crate) fn drag_ends_pending(&self) -> bool { self.core().drag_ends_pending() }
    #[inline(always)]
    pub(crate) fn set_os_drag(&mut self, supported: bool) { self.core_mut().set_os_drag(supported); }

    #[cfg(target_os = "macos")]
    #[inline(always)]
    pub(crate) fn set_native_help(&mut self, on: bool) { self.core_mut().set_native_help(on); }
    #[inline(always)]
    pub fn help_regions(&self) -> &[([f32; 4], String)] { self.core().help_regions() }
    #[inline(always)]
    pub fn help_tooltip(&self) -> Option<(&str, [f32; 4])> { self.core().help_tooltip() }

    #[inline(always)]
    pub fn set_native_titlebar_band(&mut self, points: f32) { self.core_mut().set_native_titlebar_band(points); }
    #[inline(always)]
    pub fn take_titlebar_action(&mut self) -> Option<TitlebarAction> { self.core_mut().take_titlebar_action() }
    /// A window resize edge requested by the press just delivered on an
    /// [`El::window_resize`](crate::El::window_resize) region. The shell must act on it
    /// before returning from that press event.
    ///
    /// ```no_run
    /// # fn handle(rt: &mut rune::Runtime<()>, window: &winit::window::Window) {
    /// if let Some(edge) = rt.take_resize_action() {
    ///     let _ = window.drag_resize_window(edge.into());
    /// }
    /// # }
    /// ```
    #[inline(always)]
    pub fn take_resize_action(&mut self) -> Option<crate::ResizeEdge> { self.core_mut().take_resize_action() }
    #[inline(always)]
    pub fn set_chrome_insets(&mut self, insets: crate::ChromeInsets) { self.core_mut().set_chrome_insets(insets); }
    #[inline(always)]
    pub fn chrome_insets(&self) -> crate::ChromeInsets { self.core().chrome_insets() }
    /// Sets the revealed macOS full-screen menu bar and titlebar height in window points reported
    /// by [`Cx::full_screen_top_inset`](crate::Cx::full_screen_top_inset) and
    /// `Cx::chrome_insets().top`. Negative and non-finite values clamp to `0.0`. A change
    /// re-runs the view and its memos.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     el().pt(cx.full_screen_top_inset())
    /// }
    /// let mut rt = Runtime::new((), view, (400.0, 200.0), Env::default());
    /// rt.set_full_screen(true);
    /// rt.set_full_screen_top_inset(52.0);
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn set_full_screen_top_inset(&mut self, points: f32) { self.core_mut().set_full_screen_top_inset(points); }
    /// Returns the full-screen top inset in window points last set via
    /// [`Self::set_full_screen_top_inset`] or [`Self::set_chrome_insets`].
    #[inline(always)]
    pub fn full_screen_top_inset(&self) -> f32 { self.core().full_screen_top_inset() }
    /// Sets the safe-area insets `[top, right, bottom, left]` in logical points reported by
    /// [`Cx::safe_area`](crate::Cx::safe_area) and added to [`El::on_edge_drag`](crate::El::on_edge_drag)
    /// bands (for example, forwarding `UIView.safeAreaInsets` from an embedded iOS `LayerHost`
    /// or `WindowInsets` on Android). Negative and non-finite values clamp to `0.0`.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// # fn view(_: &[f32; 4], cx: &mut Cx<[f32; 4]>) -> El { let _ = cx.safe_area(); el() }
    /// let mut rt = Runtime::new([0.0; 4], view, (390.0, 844.0), Env::new(true, 1.0));
    /// rt.set_safe_area([47.0, 0.0, 34.0, 0.0]);
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn set_safe_area(&mut self, insets: [f32; 4]) { self.core_mut().set_safe_area(insets); }
    /// Sets the bottom overlap of an on-screen software keyboard in logical points reported by
    /// [`Cx::keyboard_inset`](crate::Cx::keyboard_inset) (for example, Android
    /// `WindowInsets.Type.ime()` under `adjustNothing` or iOS `keyboardLayoutGuide`).
    ///
    /// Kept separate from [`Self::set_safe_area`] so hardware edge-drag bands
    /// ([`El::on_edge_drag`](crate::El::on_edge_drag)) do not expand by the keyboard height.
    /// When positive, automatic caret reveal scrolls focused fields into the visible band above
    /// the keyboard. Negative and non-finite values clamp to `0.0`.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// # fn view(_: &f32, cx: &mut Cx<f32>) -> El { let _ = cx.keyboard_inset(); el() }
    /// let mut rt = Runtime::new(0.0, view, (390.0, 844.0), Env::new(true, 1.0));
    /// rt.set_keyboard_inset(312.0);
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn set_keyboard_inset(&mut self, points: f32) { self.core_mut().set_keyboard_inset(points); }
    /// Returns the foldable display features currently reported by
    /// [`Cx::display_features`](crate::Cx::display_features).
    #[inline(always)]
    pub fn display_features(&self) -> &[crate::DisplayFeature] { self.core().display_features() }
    /// Sets the foldable display features reported by
    /// [`Cx::display_features`](crate::Cx::display_features) in logical window points. Negative
    /// and non-finite coordinates clamp to `0.0`. Unchanged slices are a no-op; a change re-runs
    /// the view and its memos.
    #[inline(always)]
    pub fn set_display_features(&mut self, features: impl IntoIterator<Item = crate::DisplayFeature>) {
        self.core_mut().set_display_features(features);
    }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn set_caption(&mut self, caption: Option<crate::titlebar::Caption>) { self.core_mut().set_caption(caption); }
    #[cfg(test)]
    pub(crate) fn set_server_resize_edges(&mut self, edges: Option<crate::titlebar::linux::Sides>) { self.core_mut().set_server_resize_edges(edges); }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn set_window_menu_trigger(&mut self, trigger: WindowMenuTrigger) { self.core_mut().set_window_menu_trigger(trigger); }
    #[inline(always)]
    pub(crate) fn headless_chrome(&mut self, chrome: crate::Chrome, titlebar: Option<crate::Titlebar>, borderless: bool) -> crate::Chrome {
        self.core_mut().headless_chrome(chrome, titlebar, borderless)
    }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    pub(crate) fn take_toggle_maximized(&mut self) -> bool { self.core_mut().take_toggle_maximized() }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    pub(crate) fn take_full_screen_request(&mut self) -> Option<crate::el::FullScreenRequest> { self.core_mut().take_full_screen_request() }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    pub(crate) fn take_window_menu(&mut self) -> Option<WindowMenu> { self.core_mut().take_window_menu() }
    #[inline(always)]
    pub(crate) fn titlebar_set(&self) -> crate::titlebar::TitlebarSet { self.core().titlebar_set() }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline(always)]
    pub(crate) fn take_titlebar_changed(&mut self) -> bool { self.core_mut().take_titlebar_changed() }

    #[inline(always)]
    pub fn popup_menu(&self) -> Option<&PopupMenu> { self.core().popup_menu() }
    #[inline(always)]
    pub fn resolve_popup(&mut self, picked: Option<&str>) -> Result<(), PopupMenuError> {
        let out = self.with_scoped_driver(|core, app| core.resolve_popup(app, picked));
        self.drain_headless_shared_windows();
        out
    }
    #[cfg(any(test, target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn take_popup(&mut self) -> Option<Option<Show>> { self.core_mut().take_popup() }
    #[cfg(any(test, target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn popup_waits_for_layout(&self) -> bool { self.core().popup_waits_for_layout() }
    #[inline(always)]
    pub(crate) fn cancel_popups(&mut self) {
        self.with_scoped_driver(|core, app| core.cancel_popups(app));
    }
    #[inline(always)]
    pub(crate) fn open_popup_headless(&mut self) {
        self.with_scoped_driver(|core, app| core.open_popup_headless(app));
    }

    #[inline(always)]
    pub fn file_dialog(&self) -> Option<(FileDialogKind, &FileDialogOptions)> { self.core().file_dialog() }
    /// True when the pending file dialog allows selecting multiple files ([`Tx::open_files`]).
    ///
    /// ```no_run
    /// # fn check(rt: &rune::Runtime<()>) {
    /// assert!(rt.file_dialog_multiple());
    /// # }
    /// ```
    #[inline(always)]
    pub fn file_dialog_multiple(&self) -> bool { self.core().file_dialog_multiple() }
    /// True when the pending file dialog accepts platform-neutral [`FileHandle`]s
    /// ([`Tx::pick_file`], [`Tx::pick_files`], [`Tx::pick_save_file`]).
    #[inline(always)]
    pub fn file_dialog_handles(&self) -> bool { self.core().file_dialog_handles() }
    #[inline(always)]
    pub fn resolve_file_dialog(&mut self, path: Option<PathBuf>) -> Result<(), FileDialogError> {
        self.core_mut().resolve_file_dialog(path)
    }
    /// Answers the pending file dialog with a [`crate::SaveFileChoice`] (path plus optional
    /// zero-based index into [`FileDialogOptions::filters`]), or cancels with `None`. Out-of-range
    /// filter indices are normalized to `None`.
    #[inline(always)]
    pub fn resolve_save_file_dialog(&mut self, choice: Option<crate::SaveFileChoice>) -> Result<(), FileDialogError> {
        self.core_mut().resolve_save_file_dialog(choice)
    }
    /// Answers the open file dialog as if the user chose `paths`, or cancelled with `None`.
    /// For a single-file dialog, the first path (if any) is delivered. Its callback runs on
    /// the next frame. For tests and headless drivers; native dialogs answer themselves.
    ///
    /// ```no_run
    /// # fn answer(rt: &mut rune::Runtime<()>) {
    /// rt.resolve_file_dialog_files(Some(vec!["/a.csv".into(), "/b.csv".into()])).unwrap();
    /// rt.frame(1.0 / 60.0);
    /// # }
    /// ```
    #[inline(always)]
    pub fn resolve_file_dialog_files(&mut self, paths: Option<Vec<PathBuf>>) -> Result<(), FileDialogError> {
        self.core_mut().resolve_file_dialog_files(paths)
    }
    /// Answers the pending file dialog with a single [`FileHandle`], or cancels with `None`.
    #[inline(always)]
    pub fn resolve_file_dialog_handle(&mut self, handle: Option<FileHandle>) -> Result<(), FileDialogError> {
        self.core_mut().resolve_file_dialog_handle(handle)
    }
    /// Answers the pending file dialog with one or more [`FileHandle`]s, or cancels with `None`.
    #[inline(always)]
    pub fn resolve_file_dialog_handles(&mut self, handles: Option<Vec<FileHandle>>) -> Result<(), FileDialogError> {
        self.core_mut().resolve_file_dialog_handles(handles)
    }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn take_file_dialog(&mut self) -> Option<(u64, FileDialogKind, bool, FileDialogOptions)> {
        self.core_mut().take_file_dialog()
    }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn answer_file_dialog(&mut self, id: u64, result: DialogOutcome) {
        self.core_mut().answer_file_dialog(id, result);
    }
    #[inline(always)]
    pub(crate) fn refuse_file_dialog(&mut self, why: &str) { self.core_mut().refuse_file_dialog(why); }

    /// Refuses native dialogs queued by an offscreen gesture. A dialog already shown by the
    /// normal host keeps its owner. Returns whether a dialog, deferred link, or system window
    /// menu was refused.
    pub fn refuse_offscreen_dialogs(&mut self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        let _guard = crate::compose::suppress_offscreen_dialogs();
        self.with_scoped_driver(|core, app| core.refuse_offscreen_requests(app, true))
    }
    #[inline(always)]
    pub(crate) fn cancel_file_dialogs(&mut self) {
        self.with_scoped_driver(|core, app| core.cancel_file_dialogs(app));
    }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn file_dialog_json(&self) -> Option<serde_json::Value> { self.core().file_dialog_json() }

    /// Answers the pending system share sheet request in headless runs and tests.
    #[inline(always)]
    pub fn resolve_share(&mut self, result: crate::ShareResult) -> Result<(), crate::ShareError> {
        self.core_mut().resolve_share(result)
    }
    #[inline(always)]
    pub(crate) fn cancel_shares(&mut self) {
        self.with_scoped_driver(|core, app| core.cancel_shares(app));
    }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn share_json(&self) -> Option<serde_json::Value> { self.core().share_json() }

    #[inline(always)]
    pub fn text_selection(&self) -> Option<(&str, std::ops::Range<usize>)> { self.core().text_selection() }
    #[inline(always)]
    pub fn selected_text(&self) -> Option<String> {
        let (core, app) = self.split();
        core.selected_text(&app)
    }
    #[inline(always)]
    pub fn selection(&self) -> Option<TextSelection> {
        let (core, app) = self.split();
        core.selection(&app)
    }
    /// Logical endpoints of the active selection when both ends lie inside the same virtual list
    /// (`El::virtual_rows` or `El::virtualize`), without building intermediate offscreen rows or
    /// materializing the full selected string.
    #[inline(always)]
    pub fn virtual_document_selection(&self) -> Option<VirtualDocumentCopyRange> {
        self.core().virtual_document_selection()
    }
    #[cfg(any(test, target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn copy_text(&self) -> Option<String> {
        let (core, app) = self.split();
        core.copy_text(&app)
    }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn copy_content(&self) -> Option<(String, Option<String>)> {
        let (core, app) = self.split();
        core.copy_content(&app)
    }
    #[cfg(any(target_os = "ios", test))]
    #[inline(always)]
    pub(crate) fn can_perform_edit_action(&mut self, action: super::field_menu::EditAction) -> bool {
        self.with_scoped_driver(|core, app| core.can_perform_edit_action(app, action))
    }
    #[cfg(any(target_os = "ios", test))]
    #[inline(always)]
    pub(crate) fn perform_edit_action(&mut self, action: super::field_menu::EditAction) -> bool {
        self.with_scoped_driver(|core, app| core.perform_edit_action(app, action))
    }
}
