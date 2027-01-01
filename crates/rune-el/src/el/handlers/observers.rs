//! Single-`Rc` type-erased handles and additive `El` setters for scroll/viewport observation
//! (`on_visible_rows`, `on_at_bottom`, `on_far_from_bottom`, `on_far_from_bottom_under`,
//! `on_far_from_bottom_if`, `on_scroll_tail_gap`, `on_screen_layout`), text selection
//! (`on_selection_change`), canvas gestures and extra mouse buttons (`on_rotate`,
//! `on_smart_magnify`, `on_button`), drag-out completion (`on_drag_end`), passive press observation
//! (`on_any_press`), menu bar activation (`on_menu_bar_key`), and spellcheck dictionary selection
//! (`on_spellcheck_languages`).

use std::ops::Range;
use std::rc::Rc;

use crate::el::{
    AnyPressFn, AtBottomFn, DragActionFn, DragEndFn, El, FarFromBottomBasis, KeyHandler,
    LanguagesFn,
    LayoutHandler, PointerEvent, ScrollSnapFn, SelectionChangeFn, Tx, VisibleRows,
    VisibleRowsDetailFn, VisibleRowsFn,
};
use crate::input::canvas_input::{
    ButtonFn, GestureArenaFn, GestureArenaSetupFn, GestureArenaSpec, RotateFn, SmartMagnifyFn, TouchFn,
};
use crate::{
    ArenaOutput, DragOperation, DragOutcome, GestureArena, PointerButton, RotateEvent,
    SelectionChange, TouchEvent,
};

use super::handles::define_erased_cached_handler;
use super::setters::{chain_menu_bar_key_fn, chain_touch_fn, el_handler_setters};

define_erased_cached_handler! {
    // ── Scroll & viewport observation handles ────────────────────────────────────────────────────

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, Range<usize>) -> bool`.
    ///
    /// Fits [`El::on_visible_rows_handler`] and [`El::on_fully_visible_rows_handler`]. Return
    /// `true` when the callback changed state the view reads (triggering a same-frame rebuild), or
    /// `false` when it only updated bookkeeping.
    "a" VisibleRowsHandler(VisibleRowsFn): fn(range: Range<usize>) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, VisibleRows) -> bool`.
    ///
    /// Fits [`El::on_visible_rows_detail_handler`]. Return `true` when the callback changed state
    /// the view reads (triggering a same-frame rebuild), or `false` when it only updated
    /// bookkeeping.
    "a" VisibleRowsDetailHandler(VisibleRowsDetailFn): fn(visible: VisibleRows) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, bool) -> bool`.
    ///
    /// Fits [`El::on_at_bottom_handler`], [`El::on_far_from_bottom_handler`],
    /// [`El::on_far_from_bottom_under_handler`], [`El::on_far_from_bottom_if_handler`],
    /// [`El::on_scroll_tail_gap_handler`], and [`El::on_near_top_handler`]. Return `true` when the
    /// report changed state the view reads, or `false` to skip rebuilding the view (matching the
    /// `*_if` typed setters).
    "a" ScrollBoolHandler(AtBottomFn): fn(value: bool) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, Option<&str>) -> bool`.
    ///
    /// Fits [`El::on_scroll_snap_handler`]. Return `true` when the snapped child key changed state
    /// the view reads (triggering a rebuild), or `false` to skip rebuilding (matching
    /// [`El::on_scroll_snap_if`]).
    "a" ScrollSnapHandler(ScrollSnapFn): fn(key: Option<&str>) -> bool;

    // ── Selection, gesture, and misc input handles ───────────────────────────────────────────────

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, &SelectionChange, &mut Tx)`.
    ///
    /// Fits [`El::on_selection_change_handler`].
    "a" SelectionChangeHandler(SelectionChangeFn): fn(change: &SelectionChange, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, RotateEvent, &mut Tx) -> bool`.
    ///
    /// Fits [`El::on_rotate_handler`].
    "a" RotateHandler(RotateFn): fn(event: RotateEvent, tx: &mut Tx) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, f32, f32, &mut Tx) -> bool`.
    ///
    /// Fits [`El::on_smart_magnify_handler`].
    "a" SmartMagnifyHandler(SmartMagnifyFn): fn(x: f32, y: f32, tx: &mut Tx) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, PointerButton, &mut Tx) -> bool`.
    ///
    /// Fits [`El::on_button_handler`].
    "a" ButtonHandler(ButtonFn): fn(button: PointerButton, tx: &mut Tx) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, Option<DragOperation>, &mut Tx)`.
    ///
    /// Fits [`El::on_drag_action_handler`].
    "a" DragActionHandler(DragActionFn): fn(action: Option<DragOperation>, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, DragOutcome, &mut Tx)`.
    ///
    /// Fits [`El::on_drag_end_handler`].
    "a" DragEndHandler(DragEndFn): fn(outcome: DragOutcome, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, PointerButton, PointerEvent, &mut Tx)`.
    ///
    /// Fits [`El::on_any_press_handler`].
    "an" AnyPressHandler(AnyPressFn): fn(button: PointerButton, event: PointerEvent, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, Vec<String>, &mut Tx)`.
    ///
    /// Fits [`El::on_spellcheck_languages_handler`].
    "a" SpellcheckLanguagesHandler(LanguagesFn): fn(tags: Vec<String>, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, TouchEvent, &mut Tx) -> bool`.
    ///
    /// Fits [`El::on_touch_handler`] and [`El::chain_on_touch_handler`].
    "a" TouchHandler(TouchFn): fn(event: TouchEvent, tx: &mut Tx) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, ArenaOutput, &mut Tx)`.
    ///
    /// Fits [`El::on_gesture_arena_handler`].
    "a" GestureArenaHandler(GestureArenaFn): fn(output: ArenaOutput, tx: &mut Tx);
}

// ── Additive El setters ──────────────────────────────────────────────────────────────────────

impl El {
    el_handler_setters! {
        /// [`El::on_visible_rows`] accepting a pre-erased [`VisibleRowsHandler`] without an extra `Rc`
        /// allocation.
        [handlers_tracked(visible_rows)] on_visible_rows_handler(handler: VisibleRowsHandler) => on_visible_rows;

        /// [`El::on_fully_visible_rows`] accepting a pre-erased [`VisibleRowsHandler`] without an
        /// extra `Rc` allocation.
        [handlers_tracked(fully_visible_rows)] on_fully_visible_rows_handler(handler: VisibleRowsHandler) => on_fully_visible_rows;

        /// [`El::on_visible_rows_detail`] accepting a pre-erased [`VisibleRowsDetailHandler`] without
        /// an extra `Rc` allocation.
        [handlers_tracked(visible_rows_detail)] on_visible_rows_detail_handler(handler: VisibleRowsDetailHandler) => on_visible_rows_detail;

        /// [`El::on_at_bottom`] / [`El::on_at_bottom_if`] accepting a pre-erased [`ScrollBoolHandler`]
        /// without an extra `Rc` allocation.
        ///
        /// Return `true` from `handler` to rebuild the view (matching [`El::on_at_bottom`]), or
        /// `false` to skip rebuilding when no view-visible state changed (matching
        /// [`El::on_at_bottom_if`]).
        [@iso handlers] on_at_bottom_handler(handler: ScrollBoolHandler) => on_at_bottom;

        /// [`El::on_scroll_snap`] / [`El::on_scroll_snap_if`] accepting a pre-erased
        /// [`ScrollSnapHandler`] without an extra `Rc` allocation.
        [@iso handlers] on_scroll_snap_handler(handler: ScrollSnapHandler) => on_scroll_snap;

        /// [`El::on_screen_layout`] accepting a pre-erased [`LayoutHandler`] without an extra `Rc`
        /// allocation.
        ///
        /// Call [`Tx::live_only`] inside `handler` when updating only [`Live`](crate::Live) values so
        /// the view skips rebuilding.
        [handlers] on_screen_layout_handler(handler: LayoutHandler) => on_screen_layout;

        /// [`El::on_selection_change`] accepting a pre-erased [`SelectionChangeHandler`] without an
        /// extra `Rc` allocation.
        [handlers] on_selection_change_handler(handler: SelectionChangeHandler) => on_selection_change;

        /// [`El::on_rotate`] accepting a pre-erased [`RotateHandler`] without an extra `Rc`
        /// allocation.
        [@iso boxed(gestures)] on_rotate_handler(handler: RotateHandler) => rotate;

        /// [`El::on_smart_magnify`] accepting a pre-erased [`SmartMagnifyHandler`] without an extra
        /// `Rc` allocation.
        [@iso boxed(gestures)] on_smart_magnify_handler(handler: SmartMagnifyHandler) => smart_magnify;

        /// [`El::on_button`] accepting a pre-erased [`ButtonHandler`] without an extra `Rc`
        /// allocation.
        [@iso boxed(gestures)] on_button_handler(handler: ButtonHandler) => button;

        /// [`El::on_touch`] accepting a pre-erased [`TouchHandler`] without an extra `Rc` allocation.
        [@iso boxed(gestures)] on_touch_handler(handler: TouchHandler) => touch;

        /// Composable [`El::on_touch_handler`]: zero-allocation move when empty; otherwise runs the
        /// previous handler first, short-circuiting on `true` (retracting declined flags).
        [@iso chain_boxed(gestures, chain_touch_fn)] chain_on_touch_handler(handler: TouchHandler) => touch;

        /// [`El::on_drag_action`] accepting a pre-erased [`DragActionHandler`] without an extra
        /// `Rc` allocation.
        [handlers] on_drag_action_handler(handler: DragActionHandler) => on_drag_action;

        /// [`El::on_drag_end`] accepting a pre-erased [`DragEndHandler`] without an extra `Rc`
        /// allocation.
        [handlers] on_drag_end_handler(handler: DragEndHandler) => on_drag_end;

        /// [`El::on_any_press`] accepting a pre-erased [`AnyPressHandler`] without an extra `Rc`
        /// allocation.
        [handlers] on_any_press_handler(handler: AnyPressHandler) => on_any_press;

        /// [`El::on_menu_bar_key`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`
        /// allocation.
        [handlers] on_menu_bar_key_handler(handler: KeyHandler) => menu_bar_key;
        /// Composable [`El::on_menu_bar_key_handler`]: zero-allocation move when empty; otherwise
        /// runs the previous handler first, short-circuiting on `true` (retracting declined flags).
        [chain_handlers(chain_menu_bar_key_fn)] chain_on_menu_bar_key_handler(handler: KeyHandler) => menu_bar_key;

        /// [`El::on_menu_shortcut`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`
        /// allocation.
        [handlers] on_menu_shortcut_handler(handler: KeyHandler) => menu_shortcut;

        /// [`El::on_menu_shortcut_fallback`] accepting a pre-erased [`KeyHandler`] without an
        /// extra `Rc` allocation.
        [handlers] on_menu_shortcut_fallback_handler(handler: KeyHandler) => menu_shortcut_fallback;

        /// [`El::on_spellcheck_languages`] accepting a pre-erased [`SpellcheckLanguagesHandler`]
        /// without an extra `Rc` allocation.
        [@iso handlers] on_spellcheck_languages_handler(handler: SpellcheckLanguagesHandler) => on_spellcheck_languages;
    }

    /// [`El::on_far_from_bottom`] accepting a pre-erased [`ScrollBoolHandler`] without an extra
    /// `Rc` allocation.
    #[inline]
    pub fn on_far_from_bottom_handler(self, min: f32, handler: ScrollBoolHandler) -> Self {
        self.on_far_from_bottom_if_handler(min, None, handler)
    }

    /// [`El::on_far_from_bottom_under`] accepting a pre-erased [`ScrollBoolHandler`] without an
    /// extra `Rc` allocation.
    #[inline]
    pub fn on_far_from_bottom_under_handler(
        self,
        min: f32,
        frame: &str,
        handler: ScrollBoolHandler,
    ) -> Self {
        self.on_far_from_bottom_if_handler(min, Some(frame), handler)
    }

    /// [`El::on_far_from_bottom_if`] accepting a pre-erased [`ScrollBoolHandler`] without an extra
    /// `Rc` allocation.
    #[inline(never)]
    pub fn on_far_from_bottom_if_handler(
        mut self,
        min: f32,
        frame: Option<&str>,
        handler: ScrollBoolHandler,
    ) -> Self {
        rune_core::render_used::mark_layer_isolation();
        let basis = frame.map_or(FarFromBottomBasis::Viewport, |k| {
            FarFromBottomBasis::Frame(Rc::from(k))
        });
        self.handlers.on_far_from_bottom = Some((min, basis, handler.0));
        self
    }

    /// [`El::on_scroll_tail_gap`] / [`El::on_scroll_tail_gap_if`] accepting a pre-erased
    /// [`ScrollBoolHandler`] without an extra `Rc` allocation.
    ///
    /// Negative and `NaN` margins clamp to `0.0`. Return `true` from `handler` to rebuild the
    /// view, or `false` to skip rebuilding (matching [`El::on_scroll_tail_gap_if`]).
    #[inline(never)]
    pub fn on_scroll_tail_gap_handler(mut self, margin: f32, handler: ScrollBoolHandler) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.on_far_from_bottom =
            Some((margin.max(0.0), FarFromBottomBasis::Fixed, handler.0));
        self
    }

    /// [`El::on_near_top`] / [`El::on_near_top_if`] accepting a pre-erased [`ScrollBoolHandler`]
    /// without an extra `Rc` allocation.
    ///
    /// Negative and `NaN` thresholds clamp to `0.0`. Return `true` from `handler` to rebuild the
    /// view, or `false` to skip rebuilding (matching [`El::on_near_top_if`]).
    #[inline(never)]
    pub fn on_near_top_handler(mut self, threshold: f32, handler: ScrollBoolHandler) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.on_near_top = Some((threshold.max(0.0), handler.0));
        self
    }

    /// Alias of [`Self::on_near_top_handler`] matching [`Self::on_far_from_bottom_if_handler`].
    #[inline]
    pub fn on_near_top_if_handler(self, threshold: f32, handler: ScrollBoolHandler) -> Self {
        self.on_near_top_handler(threshold, handler)
    }

    /// Passively observes any mouse button going down anywhere in the window without consuming
    /// the press, taking hits, or changing focus or hover (like DOM capture-phase `pointerdown`
    /// or AppKit's `addLocalMonitorForEventsMatchingMask:`).
    ///
    /// Receives the [`crate::PointerButton`] and a [`PointerEvent`] with the press point and
    /// element size in this element's own layout points (`x`, `y`, `w`, `h`) and window points
    /// (`window_x`, `window_y`), with `pressing == true` and [`Tx::button`] set to the pressed
    /// button. Inside or outside is the observer's choice: compare `(p.x, p.y)` against
    /// `(p.w, p.h)` or `(p.window_x, p.window_y)` against its layout rect.
    ///
    /// Only a button-down that starts a new gesture fires observers: a chorded button-down while
    /// another button or pointer capture is held is ignored. Observers run before that press's
    /// normal target actions in reverse tree order (topmost live, allowed, non-exiting observer
    /// first), cannot cancel or redirect the press, and are skipped when inert, exiting, or
    /// behind an open modal (observers inside an active modal still run). A press that ends
    /// middle-click autoscroll still fires them. With none, each press pays one cached bool check.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, PointerButton, PointerEvent, Runtime, col, el};
    /// # struct App { open: bool, clicks: u32 }
    /// # fn view(s: &App, _: &mut Cx<App>) -> El {
    /// #     col().size(200.0, 120.0)
    /// #         .child(el().key("btn").size(80.0, 40.0).on_press(|s: &mut App| s.clicks += 1))
    /// #         .children(s.open.then(|| {
    /// #             el().key("popup").absolute(100.0, 10.0).size(80.0, 60.0)
    /// #                 .on_any_press(|s: &mut App, _btn: PointerButton, p: PointerEvent, _| {
    /// #                     if p.x < 0.0 || p.y < 0.0 || p.x > p.w || p.y > p.h {
    /// #                         s.open = false;
    /// #                     }
    /// #                 })
    /// #         }))
    /// # }
    /// let mut rt = Runtime::new(App { open: true, clicks: 0 }, view, (200.0, 120.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// rt.pointer_down(20.0, 20.0);
    /// rt.pointer_up(20.0, 20.0);
    /// rt.frame(0.0);
    /// assert!(!rt.state.open);
    /// assert_eq!(rt.state.clicks, 1);
    /// ```
    #[inline]
    pub fn on_any_press<S: 'static>(
        self,
        f: impl Fn(&mut S, crate::PointerButton, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        self.on_any_press_handler(AnyPressHandler::new(f))
    }

    /// Receives window-wide menu bar activation keys when this element is mounted and reachable
    /// (not inert or behind an active modal): lone Alt release, plain `F10`, and unconsumed
    /// `Alt+<char>` mnemonic chords. Unlike [`El::key_layer`], this never scopes `Tab` or blocks
    /// other popups' key layers.
    #[inline]
    pub fn on_menu_bar_key<S: 'static>(
        self,
        f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_menu_bar_key_handler(KeyHandler::new(f))
    }

    /// Receives window-wide menu shortcut key presses (non-`keys_first` `MenuItem::key_equivalent`)
    /// when this element is mounted and reachable (not inert or behind an active modal), ahead of
    /// focused controls, text fields, and `App::on_key`. Ignored on key repeat and during IME
    /// composition. Unlike [`El::key_layer`], this never scopes `Tab` or blocks popups.
    #[inline]
    pub fn on_menu_shortcut<S: 'static>(
        self,
        f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_menu_shortcut_handler(KeyHandler::new(f))
    }

    /// Receives window-wide fallback menu shortcut key presses (`MenuItem::keys_first`) when this
    /// element is mounted and reachable and no focused control, text field, modal, keymap, or
    /// `App::on_key` consumed the press. Ignored on key repeat and during IME composition.
    #[inline]
    pub fn on_menu_shortcut_fallback<S: 'static>(
        self,
        f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_menu_shortcut_fallback_handler(KeyHandler::new(f))
    }

    /// [`El::on_gesture_arena`] accepting a pre-erased [`GestureArenaHandler`] without an extra
    /// `Rc` allocation for the output callback.
    #[inline]
    pub fn on_gesture_arena_handler(
        self,
        setup: impl Fn(&mut GestureArena) + 'static,
        handler: GestureArenaHandler,
    ) -> Self {
        self.set_gesture_arena_inner(super::zst_cache::cached_handler_gesture_setup(setup), handler.0)
    }

    /// Like [`El::on_gesture_arena_handler`], invoking `setup` only when `allow(window_pos, touch)`
    /// returns `true` for the initiating `Down` contact so ineligible recognizers never enter the
    /// arena or trigger sole-survivor promotion via `ArenaDecision::Reject`.
    #[doc(hidden)]
    #[inline]
    pub fn on_gesture_arena_handler_when(
        self,
        allow: impl Fn((f32, f32), bool) -> bool + 'static,
        setup: impl Fn(&mut GestureArena) + 'static,
        handler: GestureArenaHandler,
    ) -> Self {
        let setup = <GestureArenaSetupFn as super::zst_cache::CachedHandler>::get_or_init::<
            OnGestureArenaHandlerWhen,
            (),
            _,
        >((allow, setup), |(allow, setup)| -> GestureArenaSetupFn {
            Rc::new(move |arena, pos, touch| {
                if allow(pos, touch) {
                    setup(arena);
                }
            })
        });
        self.set_gesture_arena_inner(setup, handler.0)
    }

    #[inline(never)]
    fn set_gesture_arena_inner(
        mut self,
        setup: GestureArenaSetupFn,
        handler: GestureArenaFn,
    ) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.gestures.get_or_insert_default().gesture_arena =
            Some(Box::new(GestureArenaSpec { setup, handler }));
        self
    }
}

struct OnGestureArenaHandlerWhen;
