//! Additive `El::*_handler` and `El::chain_on_*_handler` setters accepting pre-erased
//! single-`Rc` handler handles directly without double-`Rc` wrapping or extra dynamic dispatch.

use std::rc::Rc;

use crate::el::{
    A11yActionFn, CustomA11yAction, El, InputKeyFn, LayoutTxFn, ModalSpec, PointerFn, PressFn,
    RoleTag, SwipeEdge, Tx, WindowFocusFn,
};
use crate::input::canvas_input::{MagnifyFn, WheelFn};
use crate::input::physical_input::Handler as PhysicalInputFn;

use super::{
    A11yActionHandler, BoolHandler, DragHandler, EditLens, KeyHandler, LayoutHandler,
    MagnifyHandler, PhysicalInputHandler, PointerHandler, StepHandler, TxHandler, ValueHandler,
    WheelHandler, merge_chain_flags, take_chain_flags,
};

fn chain_press_fn(slot: &mut Option<PressFn>, next: PressFn) -> bool {
    match slot.take() {
        Some(prev) => {
            *slot = Some(Rc::new(move |mut s, tx| {
                prev(s.reborrow(), tx);
                let flags = take_chain_flags(tx);
                next(s, tx);
                merge_chain_flags(tx, flags);
            }));
            false
        }
        None => {
            *slot = Some(next);
            true
        }
    }
}

fn chain_bool_fn(slot: &mut Option<WindowFocusFn>, next: WindowFocusFn) {
    *slot = Some(match slot.take() {
        Some(prev) => Rc::new(move |mut s, value, tx| {
            prev(s.reborrow(), value, tx);
            let flags = take_chain_flags(tx);
            next(s, value, tx);
            merge_chain_flags(tx, flags);
        }),
        None => next,
    });
}

fn chain_layout_fn(slot: &mut Option<LayoutTxFn>, next: LayoutTxFn) {
    *slot = Some(match slot.take() {
        Some(prev) => Rc::new(move |mut s, rect, tx| {
            prev(s.reborrow(), rect, tx);
            let flags = take_chain_flags(tx);
            next(s, rect, tx);
            merge_chain_flags(tx, flags);
        }),
        None => next,
    });
}

fn chain_pointer_fn(slot: &mut Option<PointerFn>, next: PointerFn) {
    *slot = Some(match slot.take() {
        Some(prev) => Rc::new(move |mut s, event, tx| {
            prev(s.reborrow(), event, tx);
            let flags = take_chain_flags(tx);
            next(s, event, tx);
            merge_chain_flags(tx, flags);
        }),
        None => next,
    });
}

fn chain_key_bubble_fn(slot: &mut Option<InputKeyFn>, next: InputKeyFn) {
    *slot = Some(match slot.take() {
        Some(prev) => Rc::new(move |mut s, key, tx| {
            Tx::took(prev(s.reborrow(), key, tx), tx) || next(s, key, tx)
        }),
        None => next,
    });
}

fn chain_key_capture_fn(slot: &mut Option<InputKeyFn>, next: InputKeyFn) {
    *slot = Some(match slot.take() {
        Some(prev) => Rc::new(move |mut s, key, tx| {
            Tx::took(next(s.reborrow(), key, tx), tx) || prev(s, key, tx)
        }),
        None => next,
    });
}

fn chain_physical_fn(slot: &mut Option<PhysicalInputFn>, next: PhysicalInputFn) {
    *slot = Some(match slot.take() {
        Some(prev) => Rc::new(move |mut s, ev, tx| {
            Tx::took(prev(s.reborrow(), ev, tx), tx) || Tx::took(next(s, ev, tx), tx)
        }),
        None => next,
    });
}

fn chain_wheel_fn(slot: &mut Option<WheelFn>, next: WheelFn) {
    *slot = Some(match slot.take() {
        Some(prev) => Rc::new(move |mut s, ev, tx| {
            Tx::took(prev(s.reborrow(), ev, tx), tx) || Tx::took(next(s, ev, tx), tx)
        }),
        None => next,
    });
}

fn chain_magnify_fn(slot: &mut Option<MagnifyFn>, next: MagnifyFn) {
    *slot = Some(match slot.take() {
        Some(prev) => Rc::new(move |mut s, ev, tx| {
            Tx::took(prev(s.reborrow(), ev, tx), tx) || Tx::took(next(s, ev, tx), tx)
        }),
        None => next,
    });
}

fn chain_a11y_action_fn(slot: &mut Option<A11yActionFn>, next: A11yActionFn) {
    *slot = Some(match slot.take() {
        Some(prev) => Rc::new(move |mut s, key, action, tx| {
            Tx::took(prev(s.reborrow(), key, action, tx), tx)
                || Tx::took(next(s, key, action, tx), tx)
        }),
        None => next,
    });
}

impl El {
    // ── TxHandler slots ──────────────────────────────────────────────────────────────────────────

    /// [`El::on_press_tx`] accepting a pre-erased [`TxHandler`] without an extra `Rc` allocation.
    ///
    /// Preserves default `"group"` to `"button"` role promotion and activation semantics.
    #[inline]
    pub fn on_press_handler(mut self, handler: TxHandler) -> Self {
        self.set_on_press_handler(handler);
        self
    }

    /// [`El::on_press_handler`] in place.
    #[inline]
    pub fn set_on_press_handler(&mut self, handler: TxHandler) -> &mut Self {
        self.handlers.on_press = Some(handler.0);
        if self.role == RoleTag::GROUP {
            self.role = RoleTag::BUTTON;
        }
        self
    }

    /// [`El::chain_on_press_tx`] accepting a pre-erased [`TxHandler`].
    ///
    /// When no press handler is installed yet, moves `handler`'s `Rc` directly into the slot with
    /// zero allocation and promotes a default `"group"` role to `"button"`. Otherwise chains after
    /// the previously installed handler, reborrowing state and meeting `Tx::live_only` /
    /// `Tx::local_only` flags while leaving the current role intact.
    pub fn chain_on_press_handler(mut self, handler: TxHandler) -> Self {
        let promote = chain_press_fn(&mut self.handlers.on_press, handler.0);
        if promote && self.role == RoleTag::GROUP {
            self.role = RoleTag::BUTTON;
        }
        self
    }

    /// [`El::on_background_press_tx`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_background_press_handler(mut self, handler: TxHandler) -> Self {
        self.handlers.on_press = Some(handler.0);
        self.focusable(false)
    }

    /// [`El::on_double_press_tx`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_double_press_handler(mut self, handler: TxHandler) -> Self {
        self.handlers.on_double_press = Some(handler.0);
        self
    }

    /// [`El::on_middle_press`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_middle_press_handler(mut self, handler: TxHandler) -> Self {
        self.handlers.on_middle_press = Some(handler.0);
        self
    }

    /// [`El::on_hover`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[track_caller]
    #[inline]
    pub fn on_hover_handler(mut self, handler: TxHandler) -> Self {
        self.handlers.on_hover = Some(handler.0);
        #[cfg(debug_assertions)]
        {
            self.handlers.sites.hover = Some(std::panic::Location::caller());
        }
        self
    }

    /// [`El::on_drag_start`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_drag_start_handler(mut self, handler: TxHandler) -> Self {
        self.handlers.on_drag_start = Some(handler.0);
        self
    }

    /// [`El::on_escape`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_escape_handler(mut self, handler: TxHandler) -> Self {
        self.handlers.on_escape = Some(handler.0);
        self
    }

    /// [`El::chain_on_escape`] accepting a pre-erased [`TxHandler`].
    ///
    /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
    /// chains after the previously installed handler, reborrowing state and meeting
    /// `Tx::live_only` / `Tx::local_only` flags.
    pub fn chain_on_escape_handler(mut self, handler: TxHandler) -> Self {
        chain_press_fn(&mut self.handlers.on_escape, handler.0);
        self
    }

    /// [`El::on_mount`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_mount_handler(mut self, handler: TxHandler) -> Self {
        self.handlers.on_mount = Some(handler.0);
        self
    }

    /// [`El::on_growth_settled_tx`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_growth_settled_handler(mut self, handler: TxHandler) -> Self {
        self.handlers.on_growth_settled = Some(handler.0);
        self
    }

    /// [`El::on_focus_lost`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    ///
    /// Note that [`TxHandler::new`] panics on a state type mismatch; use [`TxHandler::try_new`]
    /// (or [`TxHandler::from_erased`] with [`StateAccess::cast`](crate::StateAccess::cast)) if
    /// the handler should silently skip when a playground stage has been dropped or during a
    /// state switch (matching [`El::on_focus_lost`]).
    #[inline]
    pub fn on_focus_lost_handler(mut self, handler: TxHandler) -> Self {
        self.cold_mut().focus.focus_lost = Some(handler.0);
        self
    }

    /// [`El::on_submit`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_submit_handler(mut self, handler: TxHandler) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.submit = Some(handler.0);
        }
        self
    }

    /// [`El::chain_on_submit`] accepting a pre-erased [`TxHandler`].
    ///
    /// No-op when this element is not a [`text_input`](crate::text_input). Moves `handler`'s `Rc`
    /// directly into the slot with zero allocation when empty; otherwise chains after the
    /// previously installed handler, reborrowing state and meeting `Tx::live_only` /
    /// `Tx::local_only` flags.
    pub fn chain_on_submit_handler(mut self, handler: TxHandler) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            chain_press_fn(&mut input.submit, handler.0);
        }
        self
    }

    /// [`El::on_input_change`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_input_change_handler(mut self, handler: TxHandler) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.change = Some(handler.0);
        }
        self
    }

    /// Like [`El::on_input_change_handler`], preserving any previously installed change handler.
    ///
    /// No-op when this element is not a [`text_input`](crate::text_input). Moves `handler`'s `Rc`
    /// directly into the slot with zero allocation when empty; otherwise chains after the
    /// previously installed handler, reborrowing state and meeting `Tx::live_only` /
    /// `Tx::local_only` flags.
    pub fn chain_on_input_change_handler(mut self, handler: TxHandler) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            chain_press_fn(&mut input.change, handler.0);
        }
        self
    }

    /// [`El::on_input_selection`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_input_selection_handler(mut self, handler: TxHandler) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.selection_change = Some(handler.0);
        }
        self
    }

    /// Like [`El::on_input_selection_handler`], preserving any previously installed selection
    /// handler.
    ///
    /// No-op when this element is not a [`text_input`](crate::text_input). Moves `handler`'s `Rc`
    /// directly into the slot with zero allocation when empty; otherwise chains after the
    /// previously installed handler, reborrowing state and meeting `Tx::live_only` /
    /// `Tx::local_only` flags.
    pub fn chain_on_input_selection_handler(mut self, handler: TxHandler) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            chain_press_fn(&mut input.selection_change, handler.0);
        }
        self
    }

    /// [`El::modal_tx`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[inline]
    pub fn modal_handler(mut self, click_outside: bool, dismiss: TxHandler) -> Self {
        self.handlers.modal = Some(ModalSpec {
            outside: click_outside,
            wheel_outside: false,
            secondary_repost: None,
            scope: None,
            dismiss: Some(dismiss.0),
        });
        self
    }

    /// [`El::a11y_action`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    pub fn a11y_action_handler(
        mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        handler: TxHandler,
    ) -> Self {
        let id = id.into();
        let label = label.into();
        if id.is_empty() || label.trim().is_empty() {
            return self;
        }
        let actions = self.handlers.custom_a11y_actions.get_or_insert_with(Default::default);
        if let Some(existing) = actions.iter_mut().find(|a| a.id == id) {
            existing.label = label;
            existing.handler = handler.0;
        } else {
            actions.push(CustomA11yAction { id, label, handler: handler.0 });
        }
        self
    }

    // ── BoolHandler slots ────────────────────────────────────────────────────────────────────────

    /// [`El::on_focus_change`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_focus_change_handler(mut self, handler: BoolHandler) -> Self {
        self.handlers.on_focus_change = Some(handler.0);
        self
    }

    /// [`El::chain_on_focus_change`] accepting a pre-erased [`BoolHandler`].
    ///
    /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty.
    pub fn chain_on_focus_change_handler(mut self, handler: BoolHandler) -> Self {
        chain_bool_fn(&mut self.handlers.on_focus_change, handler.0);
        self
    }

    /// [`El::on_focus_within_change`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_focus_within_change_handler(mut self, handler: BoolHandler) -> Self {
        self.handlers.on_focus_within_change = Some(handler.0);
        self
    }

    /// [`El::chain_on_focus_within_change`] accepting a pre-erased [`BoolHandler`].
    ///
    /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty.
    pub fn chain_on_focus_within_change_handler(mut self, handler: BoolHandler) -> Self {
        chain_bool_fn(&mut self.handlers.on_focus_within_change, handler.0);
        self
    }

    /// [`El::on_hover_change`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
    #[track_caller]
    #[inline]
    pub fn on_hover_change_handler(mut self, handler: BoolHandler) -> Self {
        self.handlers.on_hover_change = Some(handler.0);
        #[cfg(debug_assertions)]
        {
            self.handlers.sites.hover_change = Some(std::panic::Location::caller());
        }
        self
    }

    /// Like [`El::on_hover_change_handler`], preserving any previously installed hover-change
    /// handler.
    ///
    /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
    /// chains after the previously installed handler, reborrowing state and meeting
    /// `Tx::live_only` / `Tx::local_only` flags.
    #[track_caller]
    pub fn chain_on_hover_change_handler(mut self, handler: BoolHandler) -> Self {
        let h = &mut *self.handlers;
        chain_bool_fn(&mut h.on_hover_change, handler.0);
        #[cfg(debug_assertions)]
        if h.sites.hover_change.is_none() {
            h.sites.hover_change = Some(std::panic::Location::caller());
        }
        self
    }

    /// [`El::on_visible`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_visible_handler(mut self, handler: BoolHandler) -> Self {
        self.handlers.on_visible = Some(handler.0);
        self
    }

    /// [`El::on_window_focus`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_window_focus_handler(mut self, handler: BoolHandler) -> Self {
        self.handlers.on_window_focus = Some(handler.0);
        self
    }

    /// [`El::on_step_limit`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_step_limit_handler(mut self, handler: BoolHandler) -> Self {
        self.cold_mut().focus.step_limit = Some(handler.0);
        self
    }

    /// [`El::on_spellcheck`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_spellcheck_handler(mut self, on: bool, handler: BoolHandler) -> Self {
        self.handlers.on_spellcheck = Some((on, handler.0));
        self
    }

    /// [`El::on_drop_hover`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_drop_hover_handler(mut self, handler: BoolHandler) -> Self {
        self.handlers.drop.get_or_insert_default().on_hover = Some(handler.0);
        self
    }

    /// [`El::on_drop_rejected_hover`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_drop_rejected_hover_handler(mut self, handler: BoolHandler) -> Self {
        self.handlers.drop.get_or_insert_default().on_reject_hover = Some(handler.0);
        self
    }

    /// [`El::on_drop_hover_within`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_drop_hover_within_handler(mut self, handler: BoolHandler) -> Self {
        self.handlers.drop.get_or_insert_default().on_hover_within = Some(handler.0);
        self
    }

    // ── KeyHandler slots ─────────────────────────────────────────────────────────────────────────

    /// [`El::on_key`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_key_handler(mut self, handler: KeyHandler) -> Self {
        self.cold_mut().focus.key = Some(handler.0);
        self
    }

    /// [`El::chain_on_key`] accepting a pre-erased [`KeyHandler`].
    ///
    /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
    /// runs the previously installed (inner/base) handler first and short-circuits on `true`.
    pub fn chain_on_key_handler(mut self, handler: KeyHandler) -> Self {
        chain_key_bubble_fn(&mut self.cold_mut().focus.key, handler.0);
        self
    }

    /// [`El::on_key_preview`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_key_preview_handler(mut self, handler: KeyHandler) -> Self {
        self.cold_mut().focus.key_preview = Some(handler.0);
        self
    }

    /// [`El::chain_on_key_preview`] accepting a pre-erased [`KeyHandler`].
    ///
    /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
    /// runs `handler` (outer preview) first and short-circuits on `true`.
    pub fn chain_on_key_preview_handler(mut self, handler: KeyHandler) -> Self {
        chain_key_capture_fn(&mut self.cold_mut().focus.key_preview, handler.0);
        self
    }

    /// [`El::on_key_up`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_key_up_handler(mut self, handler: KeyHandler) -> Self {
        self.cold_mut().focus.key_up = Some(handler.0);
        self
    }

    /// [`El::chain_on_key_up`] accepting a pre-erased [`KeyHandler`].
    ///
    /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
    /// runs the previously installed (inner/base) handler first and short-circuits on `true`.
    pub fn chain_on_key_up_handler(mut self, handler: KeyHandler) -> Self {
        chain_key_bubble_fn(&mut self.cold_mut().focus.key_up, handler.0);
        self
    }

    /// [`El::on_input_key`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_input_key_handler(mut self, handler: KeyHandler) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.key = Some(handler.0);
        }
        self
    }

    /// [`El::chain_on_input_key`] accepting a pre-erased [`KeyHandler`].
    ///
    /// No-op when this element is not a [`text_input`](crate::text_input). Moves `handler`'s `Rc`
    /// directly into the slot with zero allocation when empty; otherwise runs the previously
    /// installed (inner/base) handler first and short-circuits on `true`.
    pub fn chain_on_input_key_handler(mut self, handler: KeyHandler) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            chain_key_bubble_fn(&mut input.key, handler.0);
        }
        self
    }

    /// [`El::key_layer`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`.
    #[inline]
    pub fn key_layer_handler(mut self, handler: KeyHandler) -> Self {
        self.handlers.key_layer = Some(handler.0);
        self
    }

    /// [`El::key_layer_up`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`.
    #[inline]
    pub fn key_layer_up_handler(mut self, handler: KeyHandler) -> Self {
        self.handlers.key_layer_up = Some(handler.0);
        self
    }

    // ── DragHandler slots ────────────────────────────────────────────────────────────────────────

    /// [`El::on_drag`] accepting a pre-erased [`DragHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_drag_handler(mut self, handler: DragHandler) -> Self {
        self.handlers.on_drag = Some(handler.0);
        self
    }

    /// [`El::on_edge_drag`] accepting a pre-erased [`DragHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_edge_drag_handler(mut self, edge: SwipeEdge, width: f32, handler: DragHandler) -> Self {
        let w = if width.is_finite() { width.max(0.0) } else { 0.0 };
        self.handlers
            .edge_drags
            .get_or_insert_with(Default::default)
            .set(edge, w, handler.0);
        self
    }

    // ── LayoutHandler slots ──────────────────────────────────────────────────────────────────────

    /// [`El::on_layout_tx`] accepting a pre-erased [`LayoutHandler`] without an extra `Rc`.
    #[track_caller]
    #[inline]
    pub fn on_layout_handler(mut self, handler: LayoutHandler) -> Self {
        self.handlers.on_layout = Some(handler.0);
        #[cfg(debug_assertions)]
        {
            self.handlers.sites.layout = Some(std::panic::Location::caller());
        }
        self
    }

    /// [`El::chain_on_layout_tx`] accepting a pre-erased [`LayoutHandler`].
    ///
    /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty.
    #[track_caller]
    pub fn chain_on_layout_handler(mut self, handler: LayoutHandler) -> Self {
        let h = &mut *self.handlers;
        chain_layout_fn(&mut h.on_layout, handler.0);
        #[cfg(debug_assertions)]
        if h.sites.layout.is_none() {
            h.sites.layout = Some(std::panic::Location::caller());
        }
        self
    }

    /// [`El::on_drawn_layout_tx`] accepting a pre-erased [`LayoutHandler`] without an extra `Rc`.
    #[track_caller]
    #[inline]
    pub fn on_drawn_layout_handler(mut self, handler: LayoutHandler) -> Self {
        self.handlers.on_drawn_layout = Some(handler.0);
        #[cfg(debug_assertions)]
        {
            self.handlers.sites.drawn_layout = Some(std::panic::Location::caller());
        }
        self
    }

    /// [`El::chain_on_drawn_layout_tx`] accepting a pre-erased [`LayoutHandler`].
    ///
    /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty.
    #[track_caller]
    pub fn chain_on_drawn_layout_handler(mut self, handler: LayoutHandler) -> Self {
        let h = &mut *self.handlers;
        chain_layout_fn(&mut h.on_drawn_layout, handler.0);
        #[cfg(debug_assertions)]
        if h.sites.drawn_layout.is_none() {
            h.sites.drawn_layout = Some(std::panic::Location::caller());
        }
        self
    }

    // ── StepHandler, ValueHandler, and EditLens slots ────────────────────────────────────────────

    /// [`El::on_step`] accepting a pre-erased [`StepHandler`] without an extra `Rc`.
    ///
    /// Preserves automatic focus opt-in (unless `focusable(false)` or `disabled(true)` was set)
    /// and default `"group"` to `"slider"` role promotion.
    #[inline]
    pub fn on_step_handler(mut self, handler: StepHandler) -> Self {
        let focus = &mut self.cold_mut().focus;
        focus.step = Some(handler.0);
        if !focus.opt_out && !focus.disabled {
            focus.enabled = true;
        }
        if self.role == RoleTag::GROUP {
            self.role = RoleTag::SLIDER;
        }
        self
    }

    /// [`El::on_set_value`] accepting a pre-erased [`ValueHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_set_value_handler(mut self, handler: ValueHandler) -> Self {
        self.cold_mut().focus.set_value = Some(handler.0);
        self
    }

    /// [`El::on_edit`] / [`El::on_edit_opt`] accepting a pre-erased [`EditLens`] without an extra `Rc`.
    #[inline]
    pub fn on_edit_handler(mut self, lens: EditLens) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.access = Some(lens.0);
        }
        self
    }

    // ── PointerHandler slots ─────────────────────────────────────────────────────────────────────

    /// [`El::on_pointer_move_local`] accepting a pre-erased [`PointerHandler`] without an extra
    /// `Rc` allocation. Receives the full [`PointerEvent`](crate::PointerEvent) (local and
    /// `.window()` coordinates).
    #[track_caller]
    #[inline]
    pub fn on_pointer_move_local_handler(mut self, handler: PointerHandler) -> Self {
        self.handlers.on_pointer_move = Some(handler.0);
        #[cfg(debug_assertions)]
        {
            self.handlers.sites.pointer_move = Some(std::panic::Location::caller());
        }
        self
    }

    /// Like [`El::on_pointer_move_local_handler`], preserving any previously installed
    /// pointer-move handler. Moves `handler`'s `Rc` with zero allocation when empty; otherwise
    /// runs previous then `handler`, meeting `Tx::live_only` / `Tx::local_only` flags.
    #[track_caller]
    pub fn chain_on_pointer_move_local_handler(mut self, handler: PointerHandler) -> Self {
        let h = &mut *self.handlers;
        chain_pointer_fn(&mut h.on_pointer_move, handler.0);
        #[cfg(debug_assertions)]
        if h.sites.pointer_move.is_none() {
            h.sites.pointer_move = Some(std::panic::Location::caller());
        }
        self
    }

    /// [`El::on_secondary_press_local`] accepting a pre-erased [`PointerHandler`] without an extra
    /// `Rc` allocation. Receives the full [`PointerEvent`](crate::PointerEvent) (local and
    /// `.window()` coordinates).
    #[inline]
    pub fn on_secondary_press_local_handler(mut self, handler: PointerHandler) -> Self {
        self.handlers.on_secondary_press = Some(handler.0);
        self
    }

    /// Like [`El::on_secondary_press_local_handler`], preserving any previously installed
    /// secondary-press handler instead of overwriting it.
    ///
    /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
    /// chains after the previously installed handler, reborrowing state and meeting
    /// `Tx::live_only` / `Tx::local_only` flags.
    pub fn chain_on_secondary_press_local_handler(mut self, handler: PointerHandler) -> Self {
        chain_pointer_fn(&mut self.handlers.on_secondary_press, handler.0);
        self
    }

    /// [`El::on_drop_move`] accepting a pre-erased [`PointerHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_drop_move_handler(mut self, handler: PointerHandler) -> Self {
        self.handlers.drop.get_or_insert_default().on_move = Some(handler.0);
        self
    }

    /// [`El::on_drop_move_within`] accepting a pre-erased [`PointerHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_drop_move_within_handler(mut self, handler: PointerHandler) -> Self {
        self.handlers.drop.get_or_insert_default().on_move_within = Some(handler.0);
        self
    }

    // ── PhysicalInputHandler, WheelHandler, MagnifyHandler, and A11yActionHandler slots ──────────

    /// [`El::on_physical_input`] accepting a pre-erased [`PhysicalInputHandler`] without an extra
    /// `Rc` allocation.
    #[inline]
    pub fn on_physical_input_handler(mut self, handler: PhysicalInputHandler) -> Self {
        self.cold_mut().focus.physical = Some(handler.0);
        self
    }

    /// Composable [`El::on_physical_input_handler`]: zero-allocation move when empty; otherwise
    /// runs the previous handler first, short-circuiting on `true` (retracting declined flags).
    pub fn chain_on_physical_input_handler(mut self, handler: PhysicalInputHandler) -> Self {
        chain_physical_fn(&mut self.cold_mut().focus.physical, handler.0);
        self
    }

    /// [`El::on_wheel`] accepting a pre-erased [`WheelHandler`] without an extra `Rc` allocation.
    #[inline]
    pub fn on_wheel_handler(mut self, handler: WheelHandler) -> Self {
        self.handlers.gestures.get_or_insert_with(Default::default).wheel = Some(handler.0);
        self
    }

    /// Composable [`El::on_wheel_handler`]: zero-allocation move when empty; otherwise runs the
    /// previous handler first, short-circuiting on `true` (retracting declined flags).
    pub fn chain_on_wheel_handler(mut self, handler: WheelHandler) -> Self {
        let g = self.handlers.gestures.get_or_insert_with(Default::default);
        chain_wheel_fn(&mut g.wheel, handler.0);
        self
    }

    /// [`El::on_magnify`] accepting a pre-erased [`MagnifyHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_magnify_handler(mut self, handler: MagnifyHandler) -> Self {
        self.handlers.gestures.get_or_insert_with(Default::default).magnify = Some(handler.0);
        self
    }

    /// Composable [`El::on_magnify_handler`]: zero-allocation move when empty; otherwise runs the
    /// previous handler first, short-circuiting on `true` (retracting declined flags).
    pub fn chain_on_magnify_handler(mut self, handler: MagnifyHandler) -> Self {
        let g = self.handlers.gestures.get_or_insert_with(Default::default);
        chain_magnify_fn(&mut g.magnify, handler.0);
        self
    }

    /// [`El::on_a11y_action`] accepting a pre-erased [`A11yActionHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_a11y_action_handler(mut self, handler: A11yActionHandler) -> Self {
        self.handlers.on_a11y_action = Some(handler.0);
        self
    }

    /// Composable [`El::on_a11y_action_handler`]: zero-allocation move when empty; otherwise runs
    /// the previous handler first, short-circuiting on `true` (retracting declined flags).
    pub fn chain_on_a11y_action_handler(mut self, handler: A11yActionHandler) -> Self {
        chain_a11y_action_fn(&mut self.handlers.on_a11y_action, handler.0);
        self
    }

    /// Receives window-wide menu bar activation keys when this element is mounted and reachable
    /// (not inert or behind an active modal): lone Alt release, plain `F10`, and unconsumed
    /// `Alt+<char>` mnemonic chords. Unlike [`El::key_layer`], this never scopes `Tab` or blocks
    /// other popups' key layers.
    pub fn on_menu_bar_key<S: 'static>(mut self, f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.handlers.menu_bar_key = Some(Rc::new(move |s, key, tx| f(crate::el::downcast::<S>(s), key, tx)));
        self
    }
}
