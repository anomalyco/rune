//! Modal, escape and key-layer builders on [`El`].

use std::rc::Rc;

use super::ModalSpec;
use crate::el::{BackGestureHandler, El, InputKeyFn, PressFn, Tx};

impl El {
    #[inline(never)]
    fn set_modal_inner(mut self, click_outside: bool, dismiss: Option<PressFn>) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.handlers.modal = Some(ModalSpec {
            outside: click_outside,
            escape: true,
            wheel_outside: false,
            wheel_through: false,
            primary_repost: false,
            secondary_repost: None,
            scope: None,
            accessories: Vec::new(),
            dismiss,
        });
        self
    }

    #[inline(never)]
    fn set_escape_inner(mut self, handler: PressFn) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.handlers.on_escape = Some(handler);
        self
    }

    #[inline(never)]
    fn chain_escape_inner(mut self, next: PressFn) -> Self {
        rune_core::render_used::mark_layer_isolation(); let h = &mut *self.handlers;
        h.on_escape = Some(match h.on_escape.take() {
            Some(prev) => Rc::new(move |mut s, tx| {
                prev(s.reborrow(), tx);
                let flags = crate::el::handlers::take_chain_flags(tx);
                next(s, tx);
                crate::el::handlers::merge_chain_flags(tx, flags);
            }),
            None => next,
        });
        self
    }

    #[inline(never)]
    fn set_key_layer_inner(mut self, handler: InputKeyFn) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.handlers.key_layer = Some(handler);
        self
    }

    #[inline(never)]
    fn set_key_layer_up_inner(mut self, handler: InputKeyFn) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.handlers.key_layer_up = Some(handler);
        self
    }

    #[inline(never)]
    fn set_modal_scope_inner(mut self, key: String) -> Self {
        if let Some(m) = self.modal_mut() {
            m.scope = (!key.is_empty()).then_some(key);
        }
        self
    }
    #[inline(never)]
    fn add_modal_accessory_inner(mut self, key: String) -> Self {
        if !key.is_empty()
            && let Some(m) = self.modal_mut()
            && !m.accessories.iter().any(|k| k == &key)
        {
            m.accessories.push(key);
        }
        self
    }
    /// Trap focus and make the background inert while mounted. Escape requests dismissal.
    ///
    /// Accessibility follows WAI-ARIA 1.2 and Chromium: only `dialog` and `alertdialog` modals
    /// (including a plain `group` box, which resolves to `dialog` when modal) report the `modal`
    /// state and hide everything outside them from assistive technology. An anchored modal whose
    /// role is a popup role (`menu`, `listbox`, `tree`, `grid`, or `treegrid`) omits the
    /// `modal` state and keeps its anchor trigger (and any enclosing outer modal holding that
    /// trigger) in the accessibility tree and web mirror—readable with its `expanded`,
    /// `has_popup`, and `controls` states, and inert to assistive actions—while pointer and
    /// keyboard input stay blocked outside the modal.
    pub fn modal<S: 'static>(self, click_outside: bool, dismiss: impl Fn(&mut S) + 'static) -> Self {
        self.set_modal_inner(click_outside, Some(crate::el::handlers::zst_cache::cached_modal::<S, _>(dismiss)))
    }
    /// [`El::modal`] whose dismissal gets the change's [`Tx`]: a dialog that closes at once
    /// (`tx.instant()`), say.
    pub fn modal_tx<S: 'static>(self, click_outside: bool, dismiss: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.set_modal_inner(click_outside, Some(crate::el::handlers::zst_cache::cached_modal_tx::<S, _>(dismiss)))
    }
    /// Trap focus and make the background inert while mounted, with no Escape or outside-click
    /// dismissal (as HTML's `<dialog closedby="none">`): the modal's own controls close it.
    pub fn modal_trap(self) -> Self {
        self.set_modal_inner(false, None)
    }
    /// Escape closes this open surface, wherever focus is, as a web popover's light dismiss:
    /// `f` runs for an unmodified Escape, once per press, that the focused element's own key
    /// handlers (`on_key_preview`, `on_key`, `on_input_key`) passed on, before a focused field's
    /// blur, a modal's dismissal or the window's `on_key`, unless an input method is composing.
    /// The topmost such surface hears it; one behind an open modal doesn't (the modal's Escape
    /// comes first), one inside it does. Focus inside goes back to the trigger
    /// ([`El::focus_return`]). rune-kit's `Popover` gives its content one from its close callback.
    pub fn on_escape<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.set_escape_inner(crate::el::handlers::zst_cache::cached_on_escape::<S, _>(f))
    }
    /// Receives predictive back gesture events (`Started`, `Progressed`, `Cancelled`, `Committed`)
    /// on Android 14+ (`OnBackAnimationCallback`, with `Committed` fallback on older Android
    /// versions) and in headless tests via [`Runtime::back_gesture`](crate::Runtime::back_gesture).
    ///
    /// Live, enabled, modal-allowed elements hear back gestures topmost-first (matching
    /// [`El::on_escape`] stacking order), before [`App::on_back_gesture`](crate::App::on_back_gesture).
    /// Return `true` to consume the event (stopping lower handlers and, on
    /// [`BackGestureEvent::Committed`](crate::BackGestureEvent::Committed), preventing fallback to
    /// `Key::Escape`, page pop, or system back); return `false` to decline.
    ///
    /// ```
    /// # use rune::{BackGestureEvent, BackSwipeEdge, Env, Runtime, el};
    /// let mut rt = Runtime::new(
    ///     0.0f32,
    ///     |_, _| el().key("page").on_back_gesture(|p: &mut f32, ev, _| {
    ///         match ev {
    ///             BackGestureEvent::Progressed { progress, .. } => { *p = progress; true }
    ///             BackGestureEvent::Cancelled => { *p = 0.0; true }
    ///             BackGestureEvent::Started { .. } | BackGestureEvent::Committed => true,
    ///         }
    ///     }),
    ///     (200.0, 200.0),
    ///     Env::default(),
    /// );
    /// rt.frame(0.0);
    /// assert!(rt.back_gesture(BackGestureEvent::Progressed {
    ///     progress: 0.4,
    ///     touch_y: 100.0,
    ///     edge: BackSwipeEdge::Left,
    /// }));
    /// assert_eq!(rt.state, 0.4);
    /// ```
    #[inline]
    pub fn on_back_gesture<S: 'static>(
        self,
        f: impl Fn(&mut S, crate::BackGestureEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_back_gesture_handler(BackGestureHandler::new(f))
    }
    /// Like [`El::on_escape`], but preserves any previously installed escape handler on this
    /// element instead of overwriting it.
    ///
    /// When no handler is installed yet, behaves identically to [`El::on_escape`] with zero extra
    /// `Rc` indirection. When a handler is already installed, runs the previously installed handler
    /// first and `f` second, reborrowing state across both layers and meeting [`Tx::live_only`] /
    /// [`Tx::local_only`] flags.
    pub fn chain_on_escape<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.chain_escape_inner(crate::el::handlers::zst_cache::cached_chain_on_escape::<S, _>(f))
    }
    /// Keyboard layer for an open popup while another element keeps focus.
    ///
    /// At most one key layer is active: the last mounted, non-exiting, input-reachable element in
    /// tree order (layers inside an [`El::inert`] subtree or behind an active modal are inactive).
    /// When focus is outside the active layer, key-down events route to `f` first (before
    /// [`El::on_key_preview`], [`El::on_key`], text editing, button Space/Return, Tab and scroll):
    /// returning `true` consumes the key, while `false` falls through to normal focused routing.
    /// When focus is inside the layer, normal focused routing runs inside the layer with `f` at
    /// the layer boundary. Does not make this element focusable or a Tab stop.
    pub fn key_layer<S: 'static>(self, f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.set_key_layer_inner(crate::el::handlers::zst_cache::cached_key_layer::<S, _>(f))
    }
    /// Key-up counterpart to [`El::key_layer`]: receives key releases first when focus is outside
    /// the active key layer, or at the layer boundary after handlers inside the layer when focus
    /// is inside it. Returning `true` consumes the release; `false` falls through.
    pub fn key_layer_up<S: 'static>(self, f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.set_key_layer_up_inner(crate::el::handlers::zst_cache::cached_key_layer_up::<S, _>(f))
    }
    #[inline]
    fn modal_mut(&mut self) -> Option<&mut ModalSpec> {
        if !self.handlers.get().is_some_and(|h| h.rare_get().is_some_and(|r| r.modal.is_some())) {
            return None;
        }
        self.handlers
            .get_mut_if_some()
            .and_then(|h| h.rare_mut_if_some())
            .and_then(|r| r.modal.as_mut())
    }
    pub fn modal_click_outside(mut self, enabled: bool) -> Self {
        if let Some(m) = self.modal_mut() { m.outside = enabled; }
        self
    }
    /// Whether pressing `Escape` is intercepted by this modal to request dismissal (`true` by
    /// default).
    ///
    /// When `false`, the modal keeps its focus trap, background isolation, and optional
    /// outside-click dismissal while leaving `Escape` to fall through to window-level fallback
    /// bindings and the app's `on_key` handler.
    pub fn modal_escape_dismiss(mut self, enabled: bool) -> Self {
        if let Some(m) = self.modal_mut() { m.escape = enabled; }
        self
    }
    /// Dismiss this modal on a non-momentum wheel event outside its scope and route that wheel
    /// to what lies beneath once the modal closes (as AppKit's `NSPopoverBehaviorTransient` and
    /// GTK's `GtkPopover` do).
    ///
    /// Off by default: outside wheels are swallowed while the modal is open. Only applies to a
    /// dismissible modal ([`El::modal`] or [`El::modal_tx`]); ignored on [`El::modal_trap`] and
    /// non-modals. If the dismissal callback leaves the modal open or replaces it with another
    /// modal, the reposted wheel is dropped.
    ///
    /// ```
    /// use rune::{El, col};
    ///
    /// struct App { open: bool }
    /// let _popover: El = col()
    ///     .role("dialog")
    ///     .label("Options")
    ///     .modal(true, |s: &mut App| s.open = false)
    ///     .modal_wheel_outside(true);
    /// ```
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self {
        if let Some(m) = self.modal_mut() {
            m.wheel_outside = enabled;
            if enabled { m.wheel_through = false; }
        }
        self
    }
    /// Let a wheel or trackpad scroll (including momentum) outside this modal scroll what lies
    /// beneath it while the modal stays open (`false` by default).
    ///
    /// Unlike [`El::modal_wheel_outside`], the modal does not dismiss, its dismiss callback does
    /// not run, and it keeps focus and its focus trap. Wheels over the modal's own surface stay
    /// inside the modal and never scroll content beneath it. Content behind an outer modal stays
    /// blocked unless that modal also enables `modal_wheel_through`, and [`El::inert`] subtrees
    /// stay blocked. Outside presses behave unchanged. Applies to [`El::modal`], [`El::modal_tx`],
    /// and [`El::modal_trap`]; ignored on non-modals. Enabling this clears
    /// [`El::modal_wheel_outside`] (and vice versa).
    pub fn modal_wheel_through(mut self, enabled: bool) -> Self {
        if let Some(m) = self.modal_mut() {
            m.wheel_through = enabled;
            if enabled { m.wheel_outside = false; }
        }
        self
    }
    /// Whether a primary press outside this dismissible modal also reposts to what lies beneath
    /// once the modal closes (`false` by default).
    ///
    /// Only applies when outside clicks can dismiss the modal ([`El::modal`] or [`El::modal_tx`]
    /// with `click_outside == true`); ignored on [`El::modal_trap`], `click_outside == false`, and
    /// non-modals. If the dismissal callback leaves the modal open or opens a different modal, the
    /// reposted press is dropped. A press on the modal's own [`El::anchored`] target only
    /// dismisses the modal so a toggle trigger does not close and immediately reopen it.
    pub fn modal_primary_repost(mut self, repost: bool) -> Self {
        if let Some(m) = self.modal_mut() { m.primary_repost = repost; }
        self
    }
    /// Lets this element (when focused, or when a descendant inside the same active modal is
    /// focused) receive menu shortcuts before OS and in-window menu accelerators run (`false` by
    /// default).
    ///
    /// Useful for terminal emulators and modal editors that bind chords such as `Ctrl+W`,
    /// `Ctrl+N`, or `Cmd+K` without inhibiting shortcuts across the whole window. Returning `true`
    /// from [`El::on_physical_input`] or [`El::on_key`] claims the key; returning `false` lets
    /// normal routing continue and falls back to the menu (with
    /// [`Tx::key_fallback`](crate::Tx::key_fallback) reporting `Some(KeyFallback::Menu)` for
    /// native menu accelerators). Call [`Tx::defer_to_menu`](crate::Tx::defer_to_menu) and return
    /// `false` to release an unclaimed key straight to the menu ahead of outer `El::on_key` and
    /// `App::on_key` handlers.
    #[inline]
    pub fn claims_menu_keys(mut self, enabled: bool) -> Self {
        if self.cold.focus.claims_menu_keys != enabled {
            self.cold_mut().focus.claims_menu_keys = enabled;
        }
        self
    }
    /// Override whether a secondary press (right-click) outside this dismissible modal reposts
    /// to what lies beneath once the modal closes.
    ///
    /// When unset (the default), Rune follows Chrome's per-OS policy: menu modals (`role("menu")`
    /// on the modal or a direct child) dismiss and repost on Windows, and dismiss and swallow on
    /// macOS, Linux and web; non-menu modals dismiss and swallow everywhere. Setting `true` opts
    /// into dismiss-and-repost on every platform (for single-click context-menu retargeting on
    /// Linux, macOS and web); setting `false` suppresses reposting even on Windows.
    ///
    /// Only applies when outside clicks can dismiss the modal ([`El::modal`] or [`El::modal_tx`]
    /// with `click_outside == true`); ignored on [`El::modal_trap`], `click_outside == false` and
    /// non-modals. If the dismissal callback leaves the modal open or replaces it with another
    /// modal, the reposted press is dropped.
    ///
    /// ```
    /// use rune::{El, col};
    ///
    /// struct App { open: bool }
    /// let _menu: El = col()
    ///     .role("menu")
    ///     .modal(true, |s: &mut App| s.open = false)
    ///     .modal_secondary_repost(true);
    /// ```
    pub fn modal_secondary_repost(mut self, repost: bool) -> Self {
        if let Some(m) = self.modal_mut() {
            m.secondary_repost = Some(repost);
        } else if repost || self.handlers.secondary_repost { self.handlers.secondary_repost = repost; }
        self
    }
    /// Scope this modal's isolation to the container keyed `host` (nearest enclosing ancestor of
    /// the modal or its anchor first, then any live match). Only content inside `host` outside
    /// this modal becomes inert (pointer, hover, keyboard, `key_layer`, and accessibility);
    /// controls outside `host` stay live, while Tab traps inside the modal once focus is in it.
    /// An enclosing whole-window modal still takes precedence. Empty or unresolved `host` falls
    /// back to whole-window isolation. Ignored on non-modals.
    pub fn modal_scope(self, host: impl Into<String>) -> Self {
        if self.handlers.get().is_none_or(|h| h.rare_get().is_none_or(|r| r.modal.is_none())) {
            return self;
        }
        self.set_modal_scope_inner(host.into())
    }
    /// Keeps the element keyed `key`, its descendants, and non-modal overlays anchored to or
    /// portaled from it live while this modal is open, without dismissing it (for example a tab
    /// strip, titlebar, or IME/formatting toolbar). Chainable to allow multiple accessories.
    ///
    /// Unlike [`El::modal_exempt`], which applies globally across every active modal, an accessory
    /// only exempts `key` from modal layers that declare it: any other active modal whose isolation
    /// covers that element (such as an inner blocking [`El::modal_trap`] or an enclosing
    /// whole-window modal) without also listing `key` still blocks it.
    ///
    /// Pointer, hover, cursor, window drag/resize, and accessibility follow [`El::modal_exempt`]
    /// semantics, while initial modal focus and `Tab`/`Shift+Tab` stay trapped inside the modal.
    /// Pointer focus and IME preservation follow explicit [`El::preserve_focus_on_press`] and
    /// [`El::keeps_text_selection`] on the accessory subtree. Ignored on non-modals or empty keys.
    pub fn modal_accessory(self, key: impl Into<String>) -> Self {
        if self.handlers.get().is_none_or(|h| h.rare_get().is_none_or(|r| r.modal.is_none())) {
            return self;
        }
        self.add_modal_accessory_inner(key.into())
    }
    /// Keeps this element, its descendants, and non-modal overlays anchored to or portaled from it
    /// live outside active modal isolation (default `false`), for custom window chrome such as
    /// titlebar drag bands and caption buttons.
    ///
    /// Exempt subtrees stay reachable for pointer events, hover, cursor resolution, window drag
    /// and resize (including [`El::window_drag`], [`El::window_drag_only`], and
    /// [`El::window_resize`], while respecting [`El::no_window_drag`] and [`El::inert`]), and
    /// accessibility across whole-window and scoped modals without dismissing those modals. `Tab`
    /// cycling and initial modal focus stay trapped inside the modal and exclude exempt chrome.
    ///
    /// Paint and hit order remain governed by the element tree: place exempt chrome above any
    /// modal scrim so it receives hits in front of the scrim.
    pub fn modal_exempt(mut self, exempt: bool) -> Self {
        if exempt || self.cold.modal_exempt {
            self.cold_mut().modal_exempt = exempt;
        }
        self
    }
}
