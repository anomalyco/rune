//! Pointer, cursor, window drag, IME and hover handlers, and path-bound handlers.

use super::*;

impl El {
    /// The pointer's shape while it is over this element or a descendant that sets none.
    /// Applies when the pointer is over a hit target (a pressable, draggable, hoverable or
    /// text element) at, inside, or beneath this live, visible element—or over a live, visible
    /// disabled control—without needing an extra pointer handler.
    pub fn cursor(mut self, cursor: Cursor) -> Self {
        self.handlers.cursor = Some(cursor);
        // The app's own cursor, which `El::selection_enabled(false)` leaves alone.
        if let Some(t) = &mut self.text && t.flags.has(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR) { t.flags.set(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR, false); }
        self
    }
    /// Opt a disabled control (and its descendants) out of
    /// [`Cx::disabled_cursor`](crate::Cx::disabled_cursor) and
    /// [`Cx::press_cursor`](crate::Cx::press_cursor)'s disabled-control arrow stop, so the cursor
    /// of what it sits in—including an enclosing row's `Cx::press_cursor`—shows through. An
    /// explicit [`El::cursor`] set on the control itself still wins.
    ///
    /// ```
    /// # use rune::{Cursor, Cx, El, Env, Runtime, el, row};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     cx.press_cursor(Cursor::Pointer);
    ///     cx.disabled_cursor(Cursor::NotAllowed);
    ///     row().size(120.0, 40.0).on_press(|_: &mut ()| {})
    ///         .child(el().role("checkbox").size(40.0, 40.0).disabled(true).no_disabled_cursor())
    /// }
    /// # let mut rt = Runtime::new((), view, (120.0, 40.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # rt.pointer_move(20.0, 20.0);
    /// # assert_eq!(rt.cursor(), Cursor::Pointer);
    /// ```
    pub fn no_disabled_cursor(mut self) -> Self {
        self.handlers.no_disabled_cursor = true;
        self
    }
    /// Pressing this element moves the window (or a window-backed overlay; pair with `.hit()`
    /// under `OverlayInput::Regions`), and on ordinary non-panel windows a double press zooms or
    /// minimises it as the system's titlebar setting says (overlays and macOS non-activating
    /// panels ignore the double press). Use [`El::window_drag_only`] when a double press must not
    /// zoom or minimise the window. Hit targets inside it keep their presses.
    pub fn window_drag(mut self) -> Self {
        self.flags.set_window_drag(WindowDrag::Drag);
        self
    }
    /// Pressing this element moves the window (or a window-backed overlay; pair with `.hit()`
    /// under `OverlayInput::Regions`), without zooming or minimising it on a double press.
    /// Secondary-click window menus and hit targets inside it behave just as with
    /// [`El::window_drag`].
    pub fn window_drag_only(mut self) -> Self {
        self.flags.set_window_drag(WindowDrag::DragOnly);
        self.cold_mut().window_drag_cold = WindowDrag::DragOnly;
        self
    }
    /// Like [`El::window_drag`], except Windows answers `HTCLIENT` instead of native `HTCAPTION`
    /// so pointer drags wait for the system `SM_CXDRAG` / `SM_CYDRAG` threshold before moving the
    /// window.
    ///
    /// Double-press zoom or minimise, secondary-click window menus, touch slop, hit targets inside
    /// the region, and macOS, Linux, and web behaviour match [`El::window_drag`]. Use this on
    /// dense toolbars or main titlebars where a slight miss near a button must not grab the window
    /// immediately on Windows; keep [`El::window_drag`] when native `HTCAPTION` hit-testing is
    /// wanted.
    pub fn window_drag_thresholded(mut self) -> Self {
        self.flags.set_window_drag(WindowDrag::Thresholded);
        self.cold_mut().window_drag_cold = WindowDrag::Thresholded;
        self
    }
    /// A part of a `.window_drag()` or `.window_drag_only()` band that keeps its presses: a press,
    /// double press or secondary click on it, or on a bare child of it, neither moves, zooms nor
    /// opens the menu of the window. Controls (`on_press`, `on_drag`, focusable elements, text
    /// fields) already keep theirs; this is for the parts between them, such as the gaps of a
    /// toolbar group. Like any hit target, it takes presses from what lies under it.
    pub fn no_window_drag(mut self) -> Self {
        self.flags.set_window_drag(WindowDrag::NoDrag);
        self
    }
    /// Pressing this element starts an interactive OS/compositor-driven window resize from
    /// `edge` (Win32 sizing borders, X11 `_NET_WM_MOVERESIZE`, Wayland `xdg_toplevel.resize`),
    /// for borderless windows that draw their own frame.
    ///
    /// While hovered, the element shows the matching resize cursor (`Cursor::ResizeNs`,
    /// `Cursor::ResizeEw`, `Cursor::ResizeNwse`, or `Cursor::ResizeNesw`) unless an explicit
    /// [`El::cursor`] is set on it. Interactive children, [`El::no_window_drag`], inert
    /// subtrees, and active modals block the resize just as they block [`El::window_drag`].
    /// Ignored on macOS, on the web, in overlays, and in headless runs (custom hosts and
    /// headless tests observe the edge via
    /// [`Runtime::take_resize_action`](crate::Runtime::take_resize_action)).
    ///
    /// ```
    /// # use rune::{ResizeEdge, el};
    /// # let _ =
    /// el().pin(None, None, Some(0.0), Some(0.0))
    ///     .size(12.0, 12.0)
    ///     .window_resize(ResizeEdge::SouthEast)
    /// # ;
    /// ```
    pub fn window_resize(mut self, edge: crate::ResizeEdge) -> Self {
        self.flags.set_window_drag(WindowDrag::Resize(edge));
        self.cold_mut().window_drag_cold = WindowDrag::Resize(edge);
        self
    }
    /// The caret of an editor the app draws itself rather than with `text_input`: while this
    /// element is drawn and no text field has focus, the window turns its input method on (dead
    /// keys, CJK, the emoji picker, dictation), places the candidate window at this element's
    /// drawn rect, and hands what it composes to [`App::on_ime`](crate::App::on_ime). Put it on
    /// the caret you draw, only while the editor has the keyboard. A focused field's caret wins,
    /// and a focused secure field keeps the input method off.
    ///
    /// To coexist with focusable toolbar controls when the editor hears keys through unfocused
    /// `AppSpec::on_key`, call [`Cx::keyboard_focus_only`](crate::Cx::keyboard_focus_only) on each
    /// run of `view` (or [`El::keyboard_focus_only`] per control; opt controls that should still
    /// take focus on click back in with [`El::focus_on_press`]). Pointer clicks then run
    /// `on_press` without taking focus while `Tab`, modal focus,
    /// [`Tx::focus`](crate::Tx::focus) and assistive technology still reach the toolbar; call
    /// [`Tx::blur`](crate::Tx::blur) from a toolbar control's `on_press` (or on `Escape`) when a
    /// keyboard-navigated press should hand typing back to the unfocused editor immediately.
    /// Alternatively, make the editor surface itself [`El::focusable`] with [`El::on_key`] and
    /// mark toolbar controls [`El::preserve_focus_on_press`].
    pub fn ime_cursor(mut self) -> Self {
        crate::el::used::mark_edit();
        self.flags.set(ElFlags::IME_CURSOR, true);
        self
    }
    /// With [`Self::ime_cursor`]: on macOS and iOS (with a hardware keyboard), while this caret has
    /// the input method, Option is the Alt key. A key pressed with it arrives as the key it's on
    /// with `mods.alt` (`Tx::key_base` its character) instead of the character the layout makes
    /// with Option, and the input method composes nothing for it (winit's `OptionAsAlt::Both`): a
    /// terminal's Option-as-Meta. It changes nothing elsewhere, nor while `on` is false.
    ///
    /// To treat only the left or only the right Option key as Alt while leaving the other free for
    /// layout characters, use [`Self::ime_option_as_alt_mode`].
    pub fn ime_option_as_alt(self, on: bool) -> Self {
        self.ime_option_as_alt_mode(crate::OptionAsAlt::from(on))
    }
    /// With [`Self::ime_cursor`]: on macOS and iOS (with a hardware keyboard), choose which Option
    /// key acts as Alt while this caret has the input method (winit's `OptionAsAlt`: `None`,
    /// `OnlyLeft`, `OnlyRight`, `Both`).
    ///
    /// Any key pressed with a selected Option key arrives as the key it is on with `mods.alt`
    /// (`Tx::key_base` its character) instead of the character the keyboard layout composes, and
    /// the input method composes nothing for it. An unselected Option key keeps composing the
    /// layout's characters (for example, right Option on a German layout still types `[` and `@`
    /// while [`OptionAsAlt::Left`] is active). Ignored off macOS and iOS, ignored while `mode` is
    /// [`OptionAsAlt::None`], and reset to `None` whenever a text field or another caret takes the
    /// input method.
    ///
    /// ```
    /// use rune::{OptionAsAlt, el};
    ///
    /// let caret = el().ime_cursor().ime_option_as_alt_mode(OptionAsAlt::Left);
    /// # let _ = caret;
    /// ```
    pub fn ime_option_as_alt_mode(mut self, mode: crate::OptionAsAlt) -> Self {
        if mode != crate::OptionAsAlt::None || self.cold.option_as_alt != crate::OptionAsAlt::None {
            self.cold_mut().option_as_alt = mode;
        }
        self
    }
    /// With [`Self::ime_cursor`]: advertise the input method's content purpose while this caret
    /// holds the input method (winit's `ImePurpose`: `Normal`, `Password`, `Terminal`).
    ///
    /// On Wayland (`zwp_text_input_v3`), this publishes the matching `content_type` so compositors
    /// and virtual keyboards adapt their behaviour—for example,
    /// [`ImePurpose::Terminal`] lets KDE Plasma Keyboard suppress its
    /// hold-key accent overlay so key repeat works while IME composition stays available. Ignored
    /// where the platform does not support IME purpose, defaults to
    /// [`ImePurpose::Normal`], and resets to `Normal` whenever a text
    /// field or another caret takes the input method.
    ///
    /// ```
    /// use rune::{ImePurpose, el};
    ///
    /// let caret = el().ime_cursor().ime_purpose(ImePurpose::Terminal);
    /// # let _ = caret;
    /// ```
    pub fn ime_purpose(mut self, purpose: crate::ImePurpose) -> Self {
        if purpose != crate::ImePurpose::Normal || self.cold.ime_purpose != crate::ImePurpose::Normal {
            self.cold_mut().ime_purpose = purpose;
        }
        self
    }
    /// Ask the platform input method not to learn from or store text typed into this
    /// [`text_input`](crate::text_input) or [`Self::ime_cursor`] caret, without masking the text
    /// like [`Self::secure`].
    ///
    /// Useful for visible, non-password fields such as private-window searches, private chats,
    /// recovery phrases, and one-time codes. Off by default (`false`), and always treated as on
    /// for [`Self::secure`] fields (including fields inside a secure subtree) and
    /// [`ImePurpose::Password`](crate::ImePurpose::Password) carets.
    ///
    /// This is a request, not a guarantee: individual input methods may ignore it.
    ///
    /// - **Android** (API 26+): sets `EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING` without
    ///   changing `inputType`.
    /// - **Wayland** (windows using `zwp_text_input_v3`): adds `content_hint.sensitive_data` while
    ///   keeping the field's `content_purpose` and leaving `hidden_text` unset. Layer-shell
    ///   overlays do not yet forward this hint.
    /// - **iOS, macOS, Windows, X11, and web**: currently a no-op because public UIKit, AppKit,
    ///   and HTML expose no non-masking no-learning hint, and Windows uses IMM32 rather than TSF
    ///   input scopes. Pair with [`Self::autocorrect`], [`Self::autofill`], or
    ///   [`Self::writing_tools`] when you also want to suppress suggestions, autofill, or Writing
    ///   Tools.
    ///
    /// ```
    /// # use rune::{TextEdit, TextStyle, text_input};
    /// # let edit = TextEdit::default();
    /// let _ = text_input(&edit, TextStyle::new(14.0, 400.0))
    ///     .single_line()
    ///     .private_input(true);
    /// ```
    pub fn private_input(mut self, on: bool) -> Self {
        if let Some(input) = self
            .cold
            .get_mut_if_some()
            .and_then(|c| c.input.as_deref_mut())
        {
            input.private_input = on;
        }
        if on || self.cold.private_input {
            self.cold_mut().private_input = on;
        }
        self
    }
    /// Mark the drawn, ancestor-clipped rectangle as native overlay input. Does not add a handler.
    pub fn hit(mut self) -> Self {
        self.vis_flags.set(VisualFlags::HIT, true);
        self
    }

    /// Expand this element's pointer hit-test target outward by `points` on all four sides without
    /// changing layout, paint, or AccessKit `node.bounds()`.
    ///
    /// Non-finite and negative values are clamped to `0.0`, and passing `0.0` does not allocate
    /// cold handler storage when unset. The expanded rect is still clipped by ancestor clips and
    /// scrollports, and is counted by `a11y_audit`'s `SmallTarget` check. When two elements'
    /// hit-slop regions overlap, the topmost target in paint order wins (later sibling over earlier
    /// sibling, child over parent, and raised layers above lower layers).
    pub fn hit_slop(self, points: f32) -> Self {
        self.hit_slop_edges(points, points, points, points)
    }

    /// Expand this element's pointer hit-test target outward by `x` points horizontally and `y`
    /// points vertically without changing layout, paint, or AccessKit `node.bounds()`.
    ///
    /// See [`El::hit_slop`] for clamping, clipping, audit, and overlap rules.
    pub fn hit_slop_xy(self, x: f32, y: f32) -> Self {
        self.hit_slop_edges(y, x, y, x)
    }

    /// Expand this element's pointer hit-test target outward by `(top, right, bottom, left)`
    /// points without changing layout, paint, or AccessKit `node.bounds()`.
    ///
    /// See [`El::hit_slop`] for clamping, clipping, audit, and overlap rules.
    pub fn hit_slop_edges(mut self, top: f32, right: f32, bottom: f32, left: f32) -> Self {
        #[inline]
        fn norm(v: f32) -> f32 {
            if v.is_finite() && v > 0.0 { v } else { 0.0 }
        }
        let edges = [norm(top), norm(right), norm(bottom), norm(left)];
        if edges == [0.0; 4] {
            if self.handlers.get().and_then(|h| h.rare_get()).is_some_and(|r| r.hit_slop != [0.0; 4])
                && let Some(r) = self.handlers.get_mut_if_some().and_then(|h| h.rare_mut_if_some())
            {
                r.hit_slop = [0.0; 4];
            }
            return self;
        }
        self.handlers.hit_slop = edges;
        self
    }

    /// Wheel, trackpad scroll, and canvas pinch/rotate hit-testing skips this element and falls
    /// through to whatever lies beneath it (mirroring [`El::hover_passes_below`]), while hover,
    /// secondary/extra mouse buttons, middle-click autoscroll, and edge drags remain blocked for
    /// hit elements (e.g. via [`El::hit`]), and primary clicks remain blocked when this element
    /// takes primary input (e.g. via [`El::on_press`] or [`El::on_hover`]).
    ///
    /// Useful for floating toolbars, HUDs, inspector overlays, and non-dismissing backdrops that
    /// should stop clicks and hover without swallowing scrolling over whichever scroll viewport or
    /// canvas sits underneath (including stacked `wheel_passes_below` overlays). Unlike
    /// [`El::wheel_dismiss_below`], the element stays mounted; unlike [`El::wheel_scrolls`], no
    /// target viewport key needs to be hardcoded.
    ///
    /// This setting applies to the element itself: decorative non-hit children already pass wheels
    /// through, while interactive, raised, anchored, or sticky descendants that register their own
    /// wheel hit target block scrolling unless they also call `wheel_passes_below()`. Does not
    /// bypass active [`El::modal`] isolation.
    pub fn wheel_passes_below(mut self) -> Self {
        self.handlers.wheel_passes_below = true;
        self
    }

    /// Observe the pointer moving over this element, in window points, without making a native
    /// overlay input region. [`El::on_pointer_move_local`] gives the element's own points.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_pointer_move<S: 'static>(mut self, f: impl Fn(&mut S, PointerPress) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.on_pointer_move = Some(crate::el::handlers::zst_cache::cached_on_pointer_move::<S, _>(f));
        #[cfg(debug_assertions)]
        { self.handlers.sites.pointer_move = Some(std::panic::Location::caller()); }
        self
    }
    /// [`El::on_pointer_move`] with the point in this element's own layout points as well as
    /// the window's (see [`PointerEvent`]), and a [`Tx`]: a canvas tracks the pointer in its own
    /// coordinates at any zoom, and a handler that only moves a [`Live`](crate::Live) value
    /// (a crosshair) says so with [`Tx::live_only`].
    ///
    /// ```
    /// # use rune::{Live, el};
    /// # struct Canvas { crosshair: Live<[f32; 2]> }
    /// # let _ = el()
    /// .on_pointer_move_local(|s: &mut Canvas, p, tx| {
    ///     s.crosshair.set([p.x, p.y]);
    ///     tx.live_only();
    /// })
    /// # ;
    /// ```
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_pointer_move_local<S: 'static>(mut self, f: impl Fn(&mut S, PointerEvent, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.on_pointer_move = Some(crate::el::handlers::zst_cache::cached_on_pointer_move_local::<S, _>(f));
        #[cfg(debug_assertions)]
        { self.handlers.sites.pointer_move = Some(std::panic::Location::caller()); }
        self
    }
    /// [`El::on_pointer_move_local`] for a component that doesn't read the app's state (a scroll
    /// bar that widens under the pointer), so it works in any app.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_pointer_move_any(mut self, f: impl Fn(PointerEvent, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.on_pointer_move = Some(crate::el::handlers::zst_cache::cached_on_pointer_move_any(f));
        #[cfg(debug_assertions)]
        { self.handlers.sites.pointer_move = Some(std::panic::Location::caller()); }
        self
    }

    /// Called once when the pointer enters this hit target, not on animation frames.
    ///
    /// Registers the element as a pointer hit target. While another element holds pointer capture
    /// (for example during an active `on_drag` or held press), unrelated `on_hover` targets do not
    /// fire until capture releases (pure [`El::press_on_down`] triggers without drag handlers, such
    /// as menubar triggers, keep hover open for press-and-slide). For press-and-scrub gestures
    /// across segments (such as a chart scrubber), drive motion via [`El::on_drag`].
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_hover<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.on_hover = Some(crate::el::handlers::zst_cache::cached_on_hover::<S, _>(f));
        #[cfg(debug_assertions)]
        { self.handlers.sites.hover = Some(std::panic::Location::caller()); }
        self
    }

    /// Called with `true` when the pointer enters this element's visible rect and `false` when
    /// it leaves, descendants included (moving onto a child button is not a leave). It is not a
    /// hit target, so it never takes presses or hover from its children. A held press keeps the
    /// pointer inside until it releases.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_hover_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.on_hover_change = Some(crate::el::handlers::zst_cache::cached_on_hover_change::<S, _>(f));
        #[cfg(debug_assertions)]
        { self.handlers.sites.hover_change = Some(std::panic::Location::caller()); }
        self
    }
    /// [`El::on_hover_change`] for a component that doesn't read the app's state.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_hover_change_any(mut self, f: impl Fn(bool, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.on_hover_change = Some(crate::el::handlers::zst_cache::cached_on_hover_change_any(f));
        #[cfg(debug_assertions)]
        { self.handlers.sites.hover_change = Some(std::panic::Location::caller()); }
        self
    }
    /// Passively observes Rune's press ownership on this element: called with `true` once when a
    /// press begins on this element and `false` once when that press ends through release,
    /// cancellation, loss of ownership (such as touch scroll takeover or ancestor drag claim),
    /// disabling, or unmount.
    ///
    /// Strictly passive: does not register a hit target, consume input, promote a drag, or alter
    /// tap/scroll arbitration or when [`El::on_press`] fires. Disabled controls never begin a
    /// press.
    pub fn on_pressing_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.on_pressing_change = Some(crate::el::handlers::zst_cache::cached_on_pressing_change::<S, _>(f));
        self
    }
    /// [`El::on_pressing_change`] for a component that doesn't read the app's state.
    pub fn on_pressing_change_any(mut self, f: impl Fn(bool, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.on_pressing_change = Some(crate::el::handlers::zst_cache::cached_on_pressing_change_any(f));
        self
    }
    /// Delay [`Self::on_hover_change`]: `true` arrives once the pointer has rested inside for
    /// `enter`, and `false` once it has stayed out for `leave`. A pass shorter than the delay
    /// reports nothing. A press cancels the wait; a held button blocks it except after moving off
    /// a pure [`Self::press_on_down`] trigger (such as a menu bar title). Blur ends a shown hover
    /// and cancels a wait; the pointer's next move over the window, still unfocused, starts the
    /// wait again, so tooltips and hover cards open in a window behind another. A sidebar that
    /// peeks open when the pointer rests at the window's edge uses `hover_delays(40 ms, 0)`.
    pub fn hover_delays(mut self, enter: std::time::Duration, leave: std::time::Duration) -> Self {
        let d = [enter.as_secs_f32(), leave.as_secs_f32()];
        if d != [0.0; 2] || self.handlers.hover_delay != [0.0; 2] {
            self.handlers.hover_delay = d;
        }
        self
    }

    /// Track whether the pointer is still inside this element's hit bounds and inside the window
    /// during a held press, rather than holding [`Self::on_hover_change`] active until release.
    /// Moving a held press outside this element's clipped (and `press_scale`- /
    /// `press_offset`-compensated) bounds, or receiving a host pointer-leave while captured,
    /// fires `on_hover_change(false)` and retargets hover/press paint tracks off; moving back
    /// inside before release fires `on_hover_change(true)` and restores them without ending
    /// pointer capture or interrupting drags.
    ///
    /// Off by default so ancestors and drag containers keep Rune's drag-friendly retention.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, col, el};
    /// # #[derive(Default)] struct S { inside: Vec<bool> }
    /// # fn view(_: &S, _: &mut Cx<S>) -> El {
    /// col().size(200.0, 100.0).child(
    ///     el().key("btn").size(80.0, 40.0)
    ///         .hover_tracks_bounds()
    ///         .on_press(|_: &mut S| {})
    ///         .on_hover_change(|s: &mut S, inside, _| s.inside.push(inside)),
    /// )
    /// # }
    /// # let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # rt.pointer_move(20.0, 20.0);
    /// # rt.pointer_down(20.0, 20.0);
    /// # rt.frame(0.0);
    /// # rt.pointer_move(150.0, 20.0);
    /// # rt.frame(0.0);
    /// # rt.pointer_move(20.0, 20.0);
    /// # rt.frame(0.0);
    /// # assert_eq!(rt.state.inside, [true, false, true]);
    /// ```
    pub fn hover_tracks_bounds(mut self) -> Self {
        self.handlers.hover_tracks_bounds = true;
        self
    }

    /// Makes [`Self::on_pressing_change`] report `false` while a held pointer press drags outside
    /// this element's bounds (or leaves the window) and `true` again if it re-enters before
    /// release, without attaching a drag handler (so [`Self::on_press`] still fires on release
    /// inside past `CLICK_SLOP`).
    ///
    /// Without this flag, [`Self::on_pressing_change`] tracks press ownership only (`true` on down,
    /// `false` on release, cancellation, ownership loss, or unmount).
    pub fn pressing_tracks_bounds(mut self) -> Self {
        self.set_pressing_tracks_bounds();
        self
    }

    #[doc(hidden)]
    pub fn wrap_scroll_area(mut self, fallback_site: (&'static str, u32, u32)) -> (String, String, Self, Self) {
        let key = self.key.to_string_opt().unwrap_or_else(|| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            fallback_site.hash(&mut h);
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let v = h.finish();
            let h32 = (v ^ (v >> 32)) as u32;
            let mut k = String::with_capacity(15);
            k.push_str("scroll-");
            for shift in [28, 24, 20, 16, 12, 8, 4, 0] {
                k.push(HEX[((h32 >> shift) & 0xf) as usize] as char);
            }
            self.key.set_text(k.clone());
            k
        });
        let mut area = String::with_capacity(key.len() + "-scroll-area".len());
        area.push_str(&key);
        area.push_str("-scroll-area");
        let mut outer = col().key(area.clone());
        outer.style = self.style.take_box_placement();
        if let Some(c) = self.cold.get_mut_if_some() {
            let (transition, fit, above, above_boundary) = if let Some(r) = c.rare.get_mut_if_some() {
                (r.transition.take(), std::mem::take(&mut r.aspect_fit), r.above.take(), r.above_boundary.take())
            } else {
                (None, 0.0, None, None)
            };
            if transition.is_some() || fit > 0.0 || above.is_some() || above_boundary.is_some() {
                let r = &mut *outer.cold_mut().rare;
                r.transition = transition;
                r.aspect_fit = fit;
                r.above = above;
                r.above_boundary = above_boundary;
            }
        }
        outer.vis.cold_mut().clip_to_content = true;
        (area, key, outer, self)
    }

    /// Runs `f` during flattening once this element's full tree path is known, merging any
    /// handlers and overlay children `f` adds into the flattened node. Multiple calls chain in
    /// order. For components like `rune-kit`'s `ScrollBar` whose state and targets scope by tree
    /// path even though elements build bottom-up before ancestors' keys attach.
    #[doc(hidden)]
    pub fn bind_path(mut self, f: impl Fn(&str, &mut PathBind) + 'static) -> Self {
        let cold = self.cold_mut();
        cold.on_path = Some(match cold.on_path.take() {
            Some(prev) => Rc::new(move |path, bind| {
                prev(path, bind);
                f(path, bind);
            }),
            None => Rc::new(f),
        });
        self
    }
}
