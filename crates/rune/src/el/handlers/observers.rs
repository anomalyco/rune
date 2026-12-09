//! Single-`Rc` type-erased handles and additive `El` setters for scroll/viewport observation
//! (`on_visible_rows`, `on_at_bottom`, `on_far_from_bottom`, `on_far_from_bottom_under`,
//! `on_far_from_bottom_if`, `on_scroll_tail_gap`, `on_screen_layout`), text selection
//! (`on_selection_change`), canvas gestures and extra mouse buttons (`on_rotate`,
//! `on_smart_magnify`, `on_button`), drag-out completion (`on_drag_end`), passive press observation
//! (`on_any_press`), menu bar activation (`on_menu_bar_key`), and spellcheck dictionary selection
//! (`on_spellcheck_languages`).

use std::fmt;
use std::ops::Range;
use std::rc::Rc;

use crate::el::{
    AnyPressFn, AtBottomFn, DragEndFn, El, FarFromBottomBasis, KeyHandler, LanguagesFn,
    LayoutHandler, PointerEvent, ScrollSnapFn, SelectionChangeFn, Tx, VisibleRowsFn,
};
use crate::input::canvas_input::{ButtonFn, GestureArenaFn, GestureArenaSpec, RotateFn, SmartMagnifyFn, TouchFn};
use crate::states::{StateAccess, downcast};
use crate::{ArenaOutput, DragOutcome, GestureArena, PointerButton, RotateEvent, SelectionChange, TouchEvent};

// ── Scroll & viewport observation handles ────────────────────────────────────────────────────

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, Range<usize>) -> bool`.
///
/// Fits [`El::on_visible_rows_handler`]. Return `true` when the callback changed state the view
/// reads (triggering a same-frame rebuild), or `false` when it only updated bookkeeping.
#[derive(Clone)]
pub struct VisibleRowsHandler(pub(crate) VisibleRowsFn);

impl VisibleRowsHandler {
    /// Creates a `VisibleRowsHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, Range<usize>) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, range| f(downcast::<S>(s), range)))
    }

    /// Creates a state-independent `VisibleRowsHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(Range<usize>) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, range| f(range)))
    }

    /// Creates a `VisibleRowsHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, Range<usize>) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, range| f(StateAccess::new(s), range)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, range: Range<usize>) -> bool {
        (self.0)(state.into_inner(), range)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for VisibleRowsHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VisibleRowsHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, bool) -> bool`.
///
/// Fits [`El::on_at_bottom_handler`], [`El::on_far_from_bottom_handler`],
/// [`El::on_far_from_bottom_under_handler`], [`El::on_far_from_bottom_if_handler`], and
/// [`El::on_scroll_tail_gap_handler`]. Return `true` when the report changed state the view reads,
/// or `false` to skip rebuilding the view (matching the `*_if` typed setters).
#[derive(Clone)]
pub struct ScrollBoolHandler(pub(crate) AtBottomFn);

impl ScrollBoolHandler {
    /// Creates a `ScrollBoolHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, bool) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, value| f(downcast::<S>(s), value)))
    }

    /// Creates a state-independent `ScrollBoolHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(bool) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, value| f(value)))
    }

    /// Creates a `ScrollBoolHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, bool) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, value| f(StateAccess::new(s), value)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, value: bool) -> bool {
        (self.0)(state.into_inner(), value)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for ScrollBoolHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScrollBoolHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, Option<&str>) -> bool`.
///
/// Fits [`El::on_scroll_snap_handler`]. Return `true` when the snapped child key changed state the
/// view reads (triggering a rebuild), or `false` to skip rebuilding (matching
/// [`El::on_scroll_snap_if`]).
#[derive(Clone)]
pub struct ScrollSnapHandler(pub(crate) ScrollSnapFn);

impl ScrollSnapHandler {
    /// Creates a `ScrollSnapHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, Option<&str>) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, key| f(downcast::<S>(s), key)))
    }

    /// Creates a state-independent `ScrollSnapHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(Option<&str>) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, key| f(key)))
    }

    /// Creates a `ScrollSnapHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, Option<&str>) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, key| f(StateAccess::new(s), key)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, key: Option<&str>) -> bool {
        (self.0)(state.into_inner(), key)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for ScrollSnapHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScrollSnapHandler").finish_non_exhaustive()
    }
}

// ── Selection, gesture, and misc input handles ───────────────────────────────────────────────

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &SelectionChange, &mut Tx)`.
///
/// Fits [`El::on_selection_change_handler`].
#[derive(Clone)]
pub struct SelectionChangeHandler(pub(crate) SelectionChangeFn);

impl SelectionChangeHandler {
    /// Creates a `SelectionChangeHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &SelectionChange, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, change, tx| f(downcast::<S>(s), change, tx)))
    }

    /// Creates a state-independent `SelectionChangeHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&SelectionChange, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, change, tx| f(change, tx)))
    }

    /// Creates a `SelectionChangeHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &SelectionChange, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, change, tx| f(StateAccess::new(s), change, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, change: &SelectionChange, tx: &mut Tx) {
        (self.0)(state.into_inner(), change, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for SelectionChangeHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SelectionChangeHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, RotateEvent, &mut Tx) -> bool`.
///
/// Fits [`El::on_rotate_handler`].
#[derive(Clone)]
pub struct RotateHandler(pub(crate) RotateFn);

impl RotateHandler {
    /// Creates a `RotateHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, RotateEvent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, event, tx| f(downcast::<S>(s), event, tx)))
    }

    /// Creates a state-independent `RotateHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(RotateEvent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, event, tx| f(event, tx)))
    }

    /// Creates a `RotateHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, RotateEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        Self(Rc::new(move |s, event, tx| f(StateAccess::new(s), event, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, event: RotateEvent, tx: &mut Tx) -> bool {
        (self.0)(state.into_inner(), event, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for RotateHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RotateHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, f32, f32, &mut Tx) -> bool`.
///
/// Fits [`El::on_smart_magnify_handler`].
#[derive(Clone)]
pub struct SmartMagnifyHandler(pub(crate) SmartMagnifyFn);

impl SmartMagnifyHandler {
    /// Creates a `SmartMagnifyHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, f32, f32, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, x, y, tx| f(downcast::<S>(s), x, y, tx)))
    }

    /// Creates a state-independent `SmartMagnifyHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(f32, f32, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, x, y, tx| f(x, y, tx)))
    }

    /// Creates a `SmartMagnifyHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, f32, f32, &mut Tx) -> bool + 'static,
    ) -> Self {
        Self(Rc::new(move |s, x, y, tx| f(StateAccess::new(s), x, y, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, x: f32, y: f32, tx: &mut Tx) -> bool {
        (self.0)(state.into_inner(), x, y, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for SmartMagnifyHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmartMagnifyHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, PointerButton, &mut Tx) -> bool`.
///
/// Fits [`El::on_button_handler`].
#[derive(Clone)]
pub struct ButtonHandler(pub(crate) ButtonFn);

impl ButtonHandler {
    /// Creates a `ButtonHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, PointerButton, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, button, tx| f(downcast::<S>(s), button, tx)))
    }

    /// Creates a state-independent `ButtonHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(PointerButton, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, button, tx| f(button, tx)))
    }

    /// Creates a `ButtonHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, PointerButton, &mut Tx) -> bool + 'static,
    ) -> Self {
        Self(Rc::new(move |s, button, tx| f(StateAccess::new(s), button, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, button: PointerButton, tx: &mut Tx) -> bool {
        (self.0)(state.into_inner(), button, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for ButtonHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ButtonHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, DragOutcome, &mut Tx)`.
///
/// Fits [`El::on_drag_end_handler`].
#[derive(Clone)]
pub struct DragEndHandler(pub(crate) DragEndFn);

impl DragEndHandler {
    /// Creates a `DragEndHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, DragOutcome, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, outcome, tx| f(downcast::<S>(s), outcome, tx)))
    }

    /// Creates a state-independent `DragEndHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(DragOutcome, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, outcome, tx| f(outcome, tx)))
    }

    /// Creates a `DragEndHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, DragOutcome, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, outcome, tx| f(StateAccess::new(s), outcome, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, outcome: DragOutcome, tx: &mut Tx) {
        (self.0)(state.into_inner(), outcome, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for DragEndHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DragEndHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, PointerButton, PointerEvent, &mut Tx)`.
///
/// Fits [`El::on_any_press_handler`].
#[derive(Clone)]
pub struct AnyPressHandler(pub(crate) AnyPressFn);

impl AnyPressHandler {
    /// Creates an `AnyPressHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(
        f: impl Fn(&mut S, PointerButton, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        Self(Rc::new(move |s, button, event, tx| f(downcast::<S>(s), button, event, tx)))
    }

    /// Creates a state-independent `AnyPressHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(PointerButton, PointerEvent, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, button, event, tx| f(button, event, tx)))
    }

    /// Creates an `AnyPressHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, PointerButton, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        Self(Rc::new(move |s, button, event, tx| f(StateAccess::new(s), button, event, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(
        &self,
        state: StateAccess<'_>,
        button: PointerButton,
        event: PointerEvent,
        tx: &mut Tx,
    ) {
        (self.0)(state.into_inner(), button, event, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for AnyPressHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyPressHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, Vec<String>, &mut Tx)`.
///
/// Fits [`El::on_spellcheck_languages_handler`].
#[derive(Clone)]
pub struct SpellcheckLanguagesHandler(pub(crate) LanguagesFn);

impl SpellcheckLanguagesHandler {
    /// Creates a `SpellcheckLanguagesHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, Vec<String>, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, tags, tx| f(downcast::<S>(s), tags, tx)))
    }

    /// Creates a state-independent `SpellcheckLanguagesHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(Vec<String>, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, tags, tx| f(tags, tx)))
    }

    /// Creates a `SpellcheckLanguagesHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, Vec<String>, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, tags, tx| f(StateAccess::new(s), tags, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, tags: Vec<String>, tx: &mut Tx) {
        (self.0)(state.into_inner(), tags, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for SpellcheckLanguagesHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpellcheckLanguagesHandler").finish_non_exhaustive()
    }
}

// ── Additive El setters ──────────────────────────────────────────────────────────────────────

impl El {
    /// [`El::on_visible_rows`] accepting a pre-erased [`VisibleRowsHandler`] without an extra `Rc`
    /// allocation.
    #[track_caller]
    #[inline]
    pub fn on_visible_rows_handler(mut self, handler: VisibleRowsHandler) -> Self {
        self.handlers.on_visible_rows = Some(handler.0);
        #[cfg(debug_assertions)]
        {
            self.handlers.sites.visible_rows = Some(std::panic::Location::caller());
        }
        self
    }

    /// [`El::on_at_bottom`] / [`El::on_at_bottom_if`] accepting a pre-erased [`ScrollBoolHandler`]
    /// without an extra `Rc` allocation.
    ///
    /// Return `true` from `handler` to rebuild the view (matching [`El::on_at_bottom`]), or
    /// `false` to skip rebuilding when no view-visible state changed (matching
    /// [`El::on_at_bottom_if`]).
    #[inline]
    pub fn on_at_bottom_handler(mut self, handler: ScrollBoolHandler) -> Self {
        self.handlers.on_at_bottom = Some(handler.0);
        self
    }

    /// [`El::on_scroll_snap`] / [`El::on_scroll_snap_if`] accepting a pre-erased
    /// [`ScrollSnapHandler`] without an extra `Rc` allocation.
    #[inline]
    pub fn on_scroll_snap_handler(mut self, handler: ScrollSnapHandler) -> Self {
        self.handlers.on_scroll_snap = Some(handler.0);
        self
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
    #[inline]
    pub fn on_far_from_bottom_if_handler(
        mut self,
        min: f32,
        frame: Option<&str>,
        handler: ScrollBoolHandler,
    ) -> Self {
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
    #[inline]
    pub fn on_scroll_tail_gap_handler(mut self, margin: f32, handler: ScrollBoolHandler) -> Self {
        self.handlers.on_far_from_bottom =
            Some((margin.max(0.0), FarFromBottomBasis::Fixed, handler.0));
        self
    }

    /// [`El::on_screen_layout`] accepting a pre-erased [`LayoutHandler`] without an extra `Rc`
    /// allocation.
    ///
    /// Call [`Tx::live_only`] inside `handler` when updating only [`Live`](crate::Live) values so
    /// the view skips rebuilding.
    #[inline]
    pub fn on_screen_layout_handler(mut self, handler: LayoutHandler) -> Self {
        self.handlers.on_screen_layout = Some(handler.0);
        self
    }

    /// [`El::on_selection_change`] accepting a pre-erased [`SelectionChangeHandler`] without an
    /// extra `Rc` allocation.
    #[inline]
    pub fn on_selection_change_handler(mut self, handler: SelectionChangeHandler) -> Self {
        self.handlers.on_selection_change = Some(handler.0);
        self
    }

    /// [`El::on_rotate`] accepting a pre-erased [`RotateHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_rotate_handler(mut self, handler: RotateHandler) -> Self {
        self.handlers.gestures.get_or_insert_with(Default::default).rotate = Some(handler.0);
        self
    }

    /// [`El::on_smart_magnify`] accepting a pre-erased [`SmartMagnifyHandler`] without an extra
    /// `Rc` allocation.
    #[inline]
    pub fn on_smart_magnify_handler(mut self, handler: SmartMagnifyHandler) -> Self {
        self.handlers.gestures.get_or_insert_with(Default::default).smart_magnify = Some(handler.0);
        self
    }

    /// [`El::on_button`] accepting a pre-erased [`ButtonHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_button_handler(mut self, handler: ButtonHandler) -> Self {
        self.handlers.gestures.get_or_insert_with(Default::default).button = Some(handler.0);
        self
    }

    /// [`El::on_touch`] accepting a pre-erased [`TouchHandler`] without an extra `Rc` allocation.
    #[inline]
    pub fn on_touch_handler(mut self, handler: TouchHandler) -> Self {
        self.handlers.gestures.get_or_insert_with(Default::default).touch = Some(handler.0);
        self
    }

    /// [`El::on_gesture_arena`] accepting a pre-erased [`GestureArenaHandler`] without an extra
    /// `Rc` allocation for the output callback.
    #[inline]
    pub fn on_gesture_arena_handler(
        mut self,
        setup: impl Fn(&mut GestureArena) + 'static,
        handler: GestureArenaHandler,
    ) -> Self {
        self.handlers.gestures.get_or_insert_with(Default::default).gesture_arena =
            Some(Box::new(GestureArenaSpec { setup: Rc::new(setup), handler: handler.0 }));
        self
    }

    /// Composable [`El::on_touch_handler`]: zero-allocation move when empty; otherwise runs the
    /// previous handler first, short-circuiting on `true` (retracting declined flags).
    pub fn chain_on_touch_handler(mut self, handler: TouchHandler) -> Self {
        let g = self.handlers.gestures.get_or_insert_with(Default::default);
        chain_touch_fn(&mut g.touch, handler.0);
        self
    }

    /// [`El::on_drag_end`] accepting a pre-erased [`DragEndHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_drag_end_handler(mut self, handler: DragEndHandler) -> Self {
        self.handlers.on_drag_end = Some(handler.0);
        self
    }

    /// [`El::on_any_press`] accepting a pre-erased [`AnyPressHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_any_press_handler(mut self, handler: AnyPressHandler) -> Self {
        self.handlers.on_any_press = Some(handler.0);
        self
    }

    /// [`El::on_menu_bar_key`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_menu_bar_key_handler(mut self, handler: KeyHandler) -> Self {
        self.handlers.menu_bar_key = Some(handler.0);
        self
    }

    /// [`El::on_spellcheck_languages`] accepting a pre-erased [`SpellcheckLanguagesHandler`]
    /// without an extra `Rc` allocation.
    #[inline]
    pub fn on_spellcheck_languages_handler(mut self, handler: SpellcheckLanguagesHandler) -> Self {
        self.handlers.on_spellcheck_languages = Some(handler.0);
        self
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, TouchEvent, &mut Tx) -> bool`.
///
/// Fits [`El::on_touch_handler`] and [`El::chain_on_touch_handler`].
#[derive(Clone)]
pub struct TouchHandler(pub(crate) TouchFn);

impl TouchHandler {
    /// Creates a `TouchHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, TouchEvent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, event, tx| f(downcast::<S>(s), event, tx)))
    }

    /// Creates a state-independent `TouchHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(TouchEvent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, event, tx| f(event, tx)))
    }

    /// Creates a `TouchHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, TouchEvent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, event, tx| f(StateAccess::new(s), event, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, event: TouchEvent, tx: &mut Tx) -> bool {
        (self.0)(state.into_inner(), event, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for TouchHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TouchHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, ArenaOutput, &mut Tx)`.
///
/// Fits [`El::on_gesture_arena_handler`].
#[derive(Clone)]
pub struct GestureArenaHandler(pub(crate) GestureArenaFn);

impl GestureArenaHandler {
    /// Creates a `GestureArenaHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, ArenaOutput, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, output, tx| f(downcast::<S>(s), output, tx)))
    }

    /// Creates a state-independent `GestureArenaHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(ArenaOutput, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, output, tx| f(output, tx)))
    }

    /// Creates a `GestureArenaHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, ArenaOutput, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, output, tx| f(StateAccess::new(s), output, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, output: ArenaOutput, tx: &mut Tx) {
        (self.0)(state.into_inner(), output, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for GestureArenaHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GestureArenaHandler").finish_non_exhaustive()
    }
}

fn chain_touch_fn(slot: &mut Option<TouchFn>, next: TouchFn) {
    *slot = Some(match slot.take() {
        Some(prev) => Rc::new(move |mut s, ev, tx| {
            Tx::took(prev(s.reborrow(), ev, tx), tx) || Tx::took(next(s, ev, tx), tx)
        }),
        None => next,
    });
}

#[cfg(test)]
#[path = "erased_observers_tests.rs"]
mod erased_observers_tests;
