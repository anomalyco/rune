//! Additive `El::*_handler` and `El::chain_on_*_handler` setters accepting pre-erased
//! single-`Rc` handler handles directly without double-`Rc` wrapping or extra dynamic dispatch.

use std::rc::Rc;

use crate::el::{
    A11yActionFn, CustomA11yAction, DragFn, El, InputKeyFn, LayoutTxFn, MagicTapFn, ModalSpec,
    PointerFn, PressFn, RoleTag, SwipeEdge, Tx, WindowFocusFn,
};
use crate::input::canvas_input::{MagnifyFn, TouchFn, WheelFn};
use crate::input::physical_input::Handler as PhysicalInputFn;
use crate::states::StateAccess;

use super::{
    A11yActionHandler, AnimCompleteFn, BackGestureHandler, BoolHandler, DragHandler, EditLens,
    KeyHandler, LayoutHandler, MagicTapHandler, MagnifyHandler, PhysicalInputHandler,
    PointerHandler, PointerLockHandler, SecretEditLens, StepHandler, TxHandler, ValueHandler,
    WheelHandler, merge_chain_flags, take_chain_flags, zst_cache::CachedHandler,
};

#[inline(never)] #[doc(hidden)] pub fn chain_press_fn(slot: &mut Option<PressFn>, next: PressFn) -> bool {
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

macro_rules! define_void_chain_fns {
    ($($(#[$m:meta])* $vis:vis fn $fn_name:ident($FnTy:ty; $($arg:ident),+);)*) => {
        $(
            $(#[$m])* #[inline(never)] $vis fn $fn_name(slot: &mut Option<$FnTy>, next: $FnTy) {
                *slot = Some(match slot.take() {
                    Some(prev) => Rc::new(move |mut s, $($arg,)+ tx| {
                        prev(s.reborrow(), $($arg,)+ tx);
                        let flags = take_chain_flags(tx);
                        next(s, $($arg,)+ tx);
                        merge_chain_flags(tx, flags);
                    }),
                    None => next,
                });
            }
        )*
    };
}

macro_rules! define_took_chain_fns {
    ($($(#[$m:meta])* $vis:vis fn $fn_name:ident($FnTy:ty; $($arg:ident),*);)*) => {
        $(
            $(#[$m])* #[inline(never)] $vis fn $fn_name(slot: &mut Option<$FnTy>, next: $FnTy) {
                *slot = Some(match slot.take() {
                    Some(prev) => Rc::new(move |mut s, $($arg,)* tx| {
                        Tx::took(prev(s.reborrow(), $($arg,)* tx), tx)
                            || Tx::took(next(s, $($arg,)* tx), tx)
                    }),
                    None => next,
                });
            }
        )*
    };
}

define_void_chain_fns! {
    fn chain_bool_fn(WindowFocusFn; value);
    fn chain_drag_fn(DragFn; drag);
    fn chain_layout_fn(LayoutTxFn; rect);
    fn chain_pointer_fn(PointerFn; event);
}

define_took_chain_fns! {
    fn chain_physical_fn(PhysicalInputFn; ev);
    fn chain_wheel_fn(WheelFn; ev);
    fn chain_magnify_fn(MagnifyFn; ev);
    fn chain_a11y_action_fn(A11yActionFn; key, action);
    fn chain_magic_tap_fn(MagicTapFn;);
    pub(super) fn chain_menu_bar_key_fn(InputKeyFn; ev);
    #[doc(hidden)] pub fn chain_touch_fn(TouchFn; ev);
}

#[inline(never)] fn chain_key_bubble_fn(slot: &mut Option<InputKeyFn>, next: InputKeyFn) {
    *slot = Some(match slot.take() {
        Some(prev) => Rc::new(move |mut s, key, tx| {
            Tx::took(prev(s.reborrow(), key, tx), tx) || next(s, key, tx)
        }),
        None => next,
    });
}

#[inline(never)] fn chain_key_capture_fn(slot: &mut Option<InputKeyFn>, next: InputKeyFn) {
    *slot = Some(match slot.take() {
        Some(prev) => Rc::new(move |mut s, key, tx| {
            Tx::took(next(s.reborrow(), key, tx), tx) || prev(s, key, tx)
        }),
        None => next,
    });
}

macro_rules! el_handler_setters {
    (@mark iso) => { rune_core::render_used::mark_layer_isolation() };
    (@one $(#[$m:meta])* [$(@ $iso:ident)? handlers] $f:ident ($p:ident : $H:ty) => $slot:ident) => {
        $(#[$m])* #[inline(never)]
        pub fn $f(mut self, $p: $H) -> Self {
            $(crate::el::handlers::setters::el_handler_setters!(@mark $iso);)?
            self.handlers.$slot = Some($p.0);
            self
        }
    };
    (@one $(#[$m:meta])* [$(@ $iso:ident)? handlers_tracked($site:ident)] $f:ident ($p:ident : $H:ty) => $slot:ident) => {
        $(#[$m])* #[cfg_attr(debug_assertions, track_caller)] #[inline(never)]
        pub fn $f(mut self, $p: $H) -> Self {
            $(crate::el::handlers::setters::el_handler_setters!(@mark $iso);)?
            self.handlers.$slot = Some($p.0);
            #[cfg(debug_assertions)]
            { self.handlers.sites.$site = Some(std::panic::Location::caller()); }
            self
        }
    };
    (@one $(#[$m:meta])* [$(@ $iso:ident)? focus] $f:ident ($p:ident : $H:ty) => $slot:ident) => {
        $(#[$m])* #[inline(never)]
        pub fn $f(mut self, $p: $H) -> Self {
            $(crate::el::handlers::setters::el_handler_setters!(@mark $iso);)?
            self.cold_mut().focus.$slot = Some($p.0);
            self
        }
    };
    (@one $(#[$m:meta])* [$(@ $iso:ident)? input] $f:ident ($p:ident : $H:ty) => $slot:ident) => {
        $(#[$m])* #[inline(never)]
        pub fn $f(mut self, $p: $H) -> Self {
            $(crate::el::handlers::setters::el_handler_setters!(@mark $iso);)?
            if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) { inp.$slot = Some($p.0); }
            self
        }
    };
    (@one $(#[$m:meta])* [$(@ $iso:ident)? boxed($sub:ident)] $f:ident ($p:ident : $H:ty) => $slot:ident) => {
        $(#[$m])* #[inline(never)]
        pub fn $f(mut self, $p: $H) -> Self {
            $(crate::el::handlers::setters::el_handler_setters!(@mark $iso);)?
            self.handlers.$sub.get_or_insert_default().$slot = Some($p.0);
            self
        }
    };
    (@one $(#[$m:meta])* [text_cold($Wrap:ident)] $f:ident ($p:ident : $H:ty) => $slot:ident) => {
        $(#[$m])* #[inline(never)]
        pub fn $f(mut self, $p: $H) -> Self {
            if let Some(t) = &mut self.text { t.cold.$slot = Some($Wrap($p.0)); }
            self
        }
    };
    (@one $(#[$m:meta])* [$(@ $iso:ident)? chain_handlers($cf:path)] $f:ident ($p:ident : $H:ty) => $slot:ident) => {
        $(#[$m])* #[inline(never)]
        pub fn $f(mut self, $p: $H) -> Self {
            $(crate::el::handlers::setters::el_handler_setters!(@mark $iso);)?
            $cf(&mut self.handlers.$slot, $p.0);
            self
        }
    };
    (@one $(#[$m:meta])* [$(@ $iso:ident)? chain_handlers_tracked($site:ident, $cf:path)] $f:ident ($p:ident : $H:ty) => $slot:ident) => {
        $(#[$m])* #[cfg_attr(debug_assertions, track_caller)] #[inline(never)]
        pub fn $f(mut self, $p: $H) -> Self {
            $(crate::el::handlers::setters::el_handler_setters!(@mark $iso);)?
            let h = &mut *self.handlers;
            $cf(&mut h.$slot, $p.0);
            #[cfg(debug_assertions)]
            if h.sites.$site.is_none() { h.sites.$site = Some(std::panic::Location::caller()); }
            self
        }
    };
    (@one $(#[$m:meta])* [$(@ $iso:ident)? chain_focus($cf:path)] $f:ident ($p:ident : $H:ty) => $slot:ident) => {
        $(#[$m])* #[inline(never)]
        pub fn $f(mut self, $p: $H) -> Self {
            $(crate::el::handlers::setters::el_handler_setters!(@mark $iso);)?
            $cf(&mut self.cold_mut().focus.$slot, $p.0);
            self
        }
    };
    (@one $(#[$m:meta])* [$(@ $iso:ident)? chain_input($cf:path)] $f:ident ($p:ident : $H:ty) => $slot:ident) => {
        $(#[$m])* #[inline(never)]
        pub fn $f(mut self, $p: $H) -> Self {
            $(crate::el::handlers::setters::el_handler_setters!(@mark $iso);)?
            if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) { $cf(&mut inp.$slot, $p.0); }
            self
        }
    };
    (@one $(#[$m:meta])* [$(@ $iso:ident)? chain_boxed($sub:ident, $cf:path)] $f:ident ($p:ident : $H:ty) => $slot:ident) => {
        $(#[$m])* #[inline(never)]
        pub fn $f(mut self, $p: $H) -> Self {
            $(crate::el::handlers::setters::el_handler_setters!(@mark $iso);)?
            $cf(&mut self.handlers.$sub.get_or_insert_default().$slot, $p.0);
            self
        }
    };
    ($(
        $(#[$meta:meta])*
        [$($spec:tt)+] $method:ident ($param:ident : $Handler:ty) => $field:ident;
    )*) => {
        $(
            crate::el::handlers::setters::el_handler_setters!(
                @one $(#[$meta])* [$($spec)+] $method ($param : $Handler) => $field
            );
        )*
    };
}

pub(crate) use el_handler_setters;

impl El {
    el_handler_setters! {
        // ── TxHandler slots ──────────────────────────────────────────────────────────────────────

        /// [`El::on_hover`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
        [@iso handlers_tracked(hover)] on_hover_handler(handler: TxHandler) => on_hover;
        /// Like [`El::on_hover_handler`], preserving any previously installed hover handler.
        ///
        /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
        /// chains after the previously installed handler, reborrowing state and meeting
        /// `Tx::live_only` / `Tx::local_only` flags.
        [@iso chain_handlers_tracked(hover, chain_press_fn)] chain_on_hover_handler(handler: TxHandler) => on_hover;
        /// [`El::on_drag_start`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
        [handlers] on_drag_start_handler(handler: TxHandler) => on_drag_start;
        /// [`El::on_escape`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
        [@iso handlers] on_escape_handler(handler: TxHandler) => on_escape;
        /// [`El::chain_on_escape`] accepting a pre-erased [`TxHandler`].
        ///
        /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
        /// chains after the previously installed handler, reborrowing state and meeting
        /// `Tx::live_only` / `Tx::local_only` flags.
        [@iso chain_handlers(chain_press_fn)] chain_on_escape_handler(handler: TxHandler) => on_escape;
        /// [`El::on_mount`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
        [handlers] on_mount_handler(handler: TxHandler) => on_mount;
        /// [`El::on_unmount`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
        [handlers] on_unmount_handler(handler: TxHandler) => on_unmount;
        /// [`El::on_sequence_end`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
        [handlers] on_sequence_end_handler(handler: TxHandler) => on_sequence_end;
        /// [`El::on_growth_settled_tx`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
        [@iso handlers] on_growth_settled_handler(handler: TxHandler) => on_growth_settled;
        /// [`El::on_focus_lost`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
        ///
        /// Note that [`TxHandler::new`] panics on a state type mismatch; use [`TxHandler::try_new`]
        /// (or [`TxHandler::from_erased`] with [`StateAccess::cast`](crate::StateAccess::cast)) if
        /// the handler should silently skip when a playground stage has been dropped or during a
        /// state switch (matching [`El::on_focus_lost`]).
        [focus] on_focus_lost_handler(handler: TxHandler) => focus_lost;
        /// Like [`El::on_focus_lost_handler`], preserving any previously installed focus-lost
        /// handler. Moves `handler`'s `Rc` directly into the slot with zero allocation when empty;
        /// otherwise runs the previously installed handler first and `handler` second, reborrowing
        /// state and meeting [`Tx::live_only`] / [`Tx::local_only`] flags.
        [chain_focus(chain_press_fn)] chain_on_focus_lost_handler(handler: TxHandler) => focus_lost;
        /// [`El::on_submit`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
        [@iso input] on_submit_handler(handler: TxHandler) => submit;
        /// [`El::chain_on_submit`] accepting a pre-erased [`TxHandler`].
        ///
        /// No-op when this element is not a [`text_input`](crate::text_input). Moves `handler`'s `Rc`
        /// directly into the slot with zero allocation when empty; otherwise chains after the
        /// previously installed handler, reborrowing state and meeting `Tx::live_only` /
        /// `Tx::local_only` flags.
        [@iso chain_input(chain_press_fn)] chain_on_submit_handler(handler: TxHandler) => submit;
        /// [`El::on_input_change`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
        [@iso input] on_input_change_handler(handler: TxHandler) => change;
        /// Like [`El::on_input_change_handler`], preserving any previously installed change handler.
        ///
        /// No-op when this element is not a [`text_input`](crate::text_input). Moves `handler`'s `Rc`
        /// directly into the slot with zero allocation when empty; otherwise chains after the
        /// previously installed handler, reborrowing state and meeting `Tx::live_only` /
        /// `Tx::local_only` flags.
        [@iso chain_input(chain_press_fn)] chain_on_input_change_handler(handler: TxHandler) => change;
        /// [`El::on_input_selection`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
        [@iso input] on_input_selection_handler(handler: TxHandler) => selection_change;
        /// Like [`El::on_input_selection_handler`], preserving any previously installed selection
        /// handler.
        ///
        /// No-op when this element is not a [`text_input`](crate::text_input). Moves `handler`'s `Rc`
        /// directly into the slot with zero allocation when empty; otherwise chains after the
        /// previously installed handler, reborrowing state and meeting `Tx::live_only` /
        /// `Tx::local_only` flags.
        [@iso chain_input(chain_press_fn)] chain_on_input_selection_handler(handler: TxHandler) => selection_change;

        // ── BoolHandler slots ────────────────────────────────────────────────────────────────────

        /// [`El::on_focus_change`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
        [@iso handlers] on_focus_change_handler(handler: BoolHandler) => on_focus_change;
        /// [`El::chain_on_focus_change`] accepting a pre-erased [`BoolHandler`].
        ///
        /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty.
        [@iso chain_handlers(chain_bool_fn)] chain_on_focus_change_handler(handler: BoolHandler) => on_focus_change;
        /// [`El::on_focus_within_change`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
        [@iso handlers] on_focus_within_change_handler(handler: BoolHandler) => on_focus_within_change;
        /// [`El::chain_on_focus_within_change`] accepting a pre-erased [`BoolHandler`].
        ///
        /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty.
        [@iso chain_handlers(chain_bool_fn)] chain_on_focus_within_change_handler(handler: BoolHandler) => on_focus_within_change;
        /// [`El::on_hover_change`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
        [@iso handlers_tracked(hover_change)] on_hover_change_handler(handler: BoolHandler) => on_hover_change;
        /// Like [`El::on_hover_change_handler`], preserving any previously installed hover-change
        /// handler.
        ///
        /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
        /// chains after the previously installed handler, reborrowing state and meeting
        /// `Tx::live_only` / `Tx::local_only` flags.
        [@iso chain_handlers_tracked(hover_change, chain_bool_fn)] chain_on_hover_change_handler(handler: BoolHandler) => on_hover_change;
        /// [`El::on_pressing_change`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
        [@iso handlers] on_pressing_change_handler(handler: BoolHandler) => on_pressing_change;
        /// Like [`El::on_pressing_change_handler`], preserving any previously installed
        /// pressing-change handler.
        ///
        /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
        /// chains after the previously installed handler, reborrowing state and meeting
        /// `Tx::live_only` / `Tx::local_only` flags.
        [@iso chain_handlers(chain_bool_fn)] chain_on_pressing_change_handler(handler: BoolHandler) => on_pressing_change;
        /// [`El::on_visible`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
        [handlers] on_visible_handler(handler: BoolHandler) => on_visible;
        /// [`El::on_window_focus`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
        [handlers] on_window_focus_handler(handler: BoolHandler) => on_window_focus;
        /// [`El::on_step_limit`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
        [@iso focus] on_step_limit_handler(handler: BoolHandler) => step_limit;
        /// [`El::on_drop_hover`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
        [boxed(drop)] on_drop_hover_handler(handler: BoolHandler) => on_hover;
        /// [`El::on_drop_rejected_hover`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
        [boxed(drop)] on_drop_rejected_hover_handler(handler: BoolHandler) => on_reject_hover;
        /// [`El::on_drop_hover_within`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
        [boxed(drop)] on_drop_hover_within_handler(handler: BoolHandler) => on_hover_within;

        // ── KeyHandler slots ─────────────────────────────────────────────────────────────────────

        /// [`El::on_key`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`.
        [@iso focus] on_key_handler(handler: KeyHandler) => key;
        /// [`El::chain_on_key`] accepting a pre-erased [`KeyHandler`].
        ///
        /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
        /// runs the previously installed (inner/base) handler first and short-circuits on `true`.
        [@iso chain_focus(chain_key_bubble_fn)] chain_on_key_handler(handler: KeyHandler) => key;
        /// [`El::on_key_preview`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`.
        [@iso focus] on_key_preview_handler(handler: KeyHandler) => key_preview;
        /// [`El::chain_on_key_preview`] accepting a pre-erased [`KeyHandler`].
        ///
        /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
        /// runs `handler` (outer preview) first and short-circuits on `true`.
        [@iso chain_focus(chain_key_capture_fn)] chain_on_key_preview_handler(handler: KeyHandler) => key_preview;
        /// [`El::on_key_up`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`.
        [@iso focus] on_key_up_handler(handler: KeyHandler) => key_up;
        /// [`El::chain_on_key_up`] accepting a pre-erased [`KeyHandler`].
        ///
        /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
        /// runs the previously installed (inner/base) handler first and short-circuits on `true`.
        [@iso chain_focus(chain_key_bubble_fn)] chain_on_key_up_handler(handler: KeyHandler) => key_up;
        /// [`El::on_input_key`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`.
        [@iso input] on_input_key_handler(handler: KeyHandler) => key;
        /// [`El::chain_on_input_key`] accepting a pre-erased [`KeyHandler`].
        ///
        /// No-op when this element is not a [`text_input`](crate::text_input). Moves `handler`'s `Rc`
        /// directly into the slot with zero allocation when empty; otherwise runs the previously
        /// installed (inner/base) handler first and short-circuits on `true`.
        [@iso chain_input(chain_key_bubble_fn)] chain_on_input_key_handler(handler: KeyHandler) => key;
        /// [`El::key_layer`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`.
        [@iso handlers] key_layer_handler(handler: KeyHandler) => key_layer;
        /// [`El::key_layer_up`] accepting a pre-erased [`KeyHandler`] without an extra `Rc`.
        [@iso handlers] key_layer_up_handler(handler: KeyHandler) => key_layer_up;

        // ── DragHandler & LayoutHandler slots ────────────────────────────────────────────────────

        /// [`El::on_drag`] accepting a pre-erased [`DragHandler`] without an extra `Rc`.
        [@iso handlers] on_drag_handler(handler: DragHandler) => on_drag;
        /// Like [`El::on_drag_handler`], preserving any previously installed drag handler.
        ///
        /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
        /// chains after the previously installed handler with the same `&mut Drag` (including
        /// scratch fields), reborrowing state and meeting `Tx::live_only` / `Tx::local_only` flags.
        [@iso chain_handlers(chain_drag_fn)] chain_on_drag_handler(handler: DragHandler) => on_drag;
        /// [`El::on_layout_tx`] accepting a pre-erased [`LayoutHandler`] without an extra `Rc`.
        [handlers_tracked(layout)] on_layout_handler(handler: LayoutHandler) => on_layout;
        /// [`El::chain_on_layout_tx`] accepting a pre-erased [`LayoutHandler`].
        ///
        /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty.
        [chain_handlers_tracked(layout, chain_layout_fn)] chain_on_layout_handler(handler: LayoutHandler) => on_layout;
        /// [`El::on_drawn_layout_tx`] accepting a pre-erased [`LayoutHandler`] without an extra `Rc`.
        [handlers_tracked(drawn_layout)] on_drawn_layout_handler(handler: LayoutHandler) => on_drawn_layout;
        /// [`El::chain_on_drawn_layout_tx`] accepting a pre-erased [`LayoutHandler`].
        ///
        /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty.
        [chain_handlers_tracked(drawn_layout, chain_layout_fn)] chain_on_drawn_layout_handler(handler: LayoutHandler) => on_drawn_layout;

        // ── ValueHandler, EditLens, PointerHandler & Gesture slots ───────────────────────────────

        /// [`El::on_set_value`] accepting a pre-erased [`ValueHandler`] without an extra `Rc`.
        [@iso focus] on_set_value_handler(handler: ValueHandler) => set_value;
        /// [`El::on_edit`] / [`El::on_edit_opt`] accepting a pre-erased [`EditLens`] without an extra `Rc`.
        [input] on_edit_handler(lens: EditLens) => access;
        /// [`El::on_secret_edit`] / [`El::on_secret_edit_opt`] accepting a pre-erased
        /// [`SecretEditLens`] without an extra `Rc`. No-op (without allocating `ElCold`) when this
        /// element is not a [`secret_input`](crate::secret_input) / [`text_input`](crate::text_input).
        [input] on_secret_edit_handler(lens: SecretEditLens) => access;
        /// [`El::on_pointer_move_local`] accepting a pre-erased [`PointerHandler`] without an extra
        /// `Rc` allocation. Receives the full [`PointerEvent`](crate::PointerEvent) (local and
        /// `.window()` coordinates).
        [@iso handlers_tracked(pointer_move)] on_pointer_move_local_handler(handler: PointerHandler) => on_pointer_move;
        /// Like [`El::on_pointer_move_local_handler`], preserving any previously installed
        /// pointer-move handler. Moves `handler`'s `Rc` with zero allocation when empty; otherwise
        /// runs previous then `handler`, meeting `Tx::live_only` / `Tx::local_only` flags.
        [@iso chain_handlers_tracked(pointer_move, chain_pointer_fn)] chain_on_pointer_move_local_handler(handler: PointerHandler) => on_pointer_move;
        /// [`El::on_secondary_press_local`] accepting a pre-erased [`PointerHandler`] without an extra
        /// `Rc` allocation. Receives the full [`PointerEvent`](crate::PointerEvent) (local and
        /// `.window()` coordinates).
        [handlers] on_secondary_press_local_handler(handler: PointerHandler) => on_secondary_press;
        /// Like [`El::on_secondary_press_local_handler`], preserving any previously installed
        /// secondary-press handler instead of overwriting it.
        ///
        /// Moves `handler`'s `Rc` directly into the slot with zero allocation when empty; otherwise
        /// chains after the previously installed handler, reborrowing state and meeting
        /// `Tx::live_only` / `Tx::local_only` flags.
        [chain_handlers(chain_pointer_fn)] chain_on_secondary_press_local_handler(handler: PointerHandler) => on_secondary_press;
        /// [`El::on_drop_move`] accepting a pre-erased [`PointerHandler`] without an extra `Rc`
        /// allocation.
        [boxed(drop)] on_drop_move_handler(handler: PointerHandler) => on_move;
        /// [`El::on_drop_move_within`] accepting a pre-erased [`PointerHandler`] without an extra `Rc`
        /// allocation.
        [boxed(drop)] on_drop_move_within_handler(handler: PointerHandler) => on_move_within;
        /// [`El::on_physical_input`] accepting a pre-erased [`PhysicalInputHandler`] without an extra
        /// `Rc` allocation.
        [focus] on_physical_input_handler(handler: PhysicalInputHandler) => physical;
        /// Composable [`El::on_physical_input_handler`]: zero-allocation move when empty; otherwise
        /// runs the previous handler first, short-circuiting on `true` (retracting declined flags).
        [chain_focus(chain_physical_fn)] chain_on_physical_input_handler(handler: PhysicalInputHandler) => physical;
        /// [`El::on_wheel`] accepting a pre-erased [`WheelHandler`] without an extra `Rc` allocation.
        [@iso boxed(gestures)] on_wheel_handler(handler: WheelHandler) => wheel;
        /// Composable [`El::on_wheel_handler`]: zero-allocation move when empty; otherwise runs the
        /// previous handler first, short-circuiting on `true` (retracting declined flags).
        [@iso chain_boxed(gestures, chain_wheel_fn)] chain_on_wheel_handler(handler: WheelHandler) => wheel;
        /// [`El::on_magnify`] accepting a pre-erased [`MagnifyHandler`] without an extra `Rc`
        /// allocation.
        [@iso boxed(gestures)] on_magnify_handler(handler: MagnifyHandler) => magnify;
        /// Composable [`El::on_magnify_handler`]: zero-allocation move when empty; otherwise runs the
        /// previous handler first, short-circuiting on `true` (retracting declined flags).
        [@iso chain_boxed(gestures, chain_magnify_fn)] chain_on_magnify_handler(handler: MagnifyHandler) => magnify;
        /// [`El::on_a11y_action`] accepting a pre-erased [`A11yActionHandler`] without an extra `Rc`
        /// allocation.
        [@iso handlers] on_a11y_action_handler(handler: A11yActionHandler) => on_a11y_action;
        /// Composable [`El::on_a11y_action_handler`]: zero-allocation move when empty; otherwise runs
        /// the previous handler first, short-circuiting on `true` (retracting declined flags).
        [@iso chain_handlers(chain_a11y_action_fn)] chain_on_a11y_action_handler(handler: A11yActionHandler) => on_a11y_action;
        /// [`El::on_magic_tap`] accepting a pre-erased [`MagicTapHandler`] without an extra `Rc`
        /// allocation.
        [@iso handlers] on_magic_tap_handler(handler: MagicTapHandler) => on_magic_tap;
        /// Composable [`El::on_magic_tap_handler`]: zero-allocation move when empty; otherwise runs
        /// the previous handler first, short-circuiting on `true` (retracting declined flags).
        [@iso chain_handlers(chain_magic_tap_fn)] chain_on_magic_tap_handler(handler: MagicTapHandler) => on_magic_tap;
        /// [`El::on_back_gesture`] accepting a pre-erased [`BackGestureHandler`] without an extra
        /// `Rc` allocation.
        [handlers] on_back_gesture_handler(handler: BackGestureHandler) => on_back_gesture;
        /// [`El::pointer_lock`] accepting a pre-erased [`PointerLockHandler`] without an extra
        /// `Rc` allocation.
        [handlers_tracked(pointer_lock)] pointer_lock_handler(handler: PointerLockHandler) => pointer_lock;
    }

    /// [`El::modal_tx`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[inline(never)]
    pub fn modal_handler(mut self, click_outside: bool, dismiss: TxHandler) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.modal = Some(ModalSpec {
            outside: click_outside,
            escape: true,
            wheel_outside: false,
            wheel_through: false,
            primary_repost: false,
            secondary_repost: None,
            scope: None,
            accessories: Vec::new(),
            dismiss: Some(dismiss.0),
        });
        self
    }

    /// [`El::a11y_action`] accepting a pre-erased [`TxHandler`] without an extra `Rc`.
    #[inline]
    pub fn a11y_action_handler(
        self,
        id: impl Into<String>,
        label: impl Into<String>,
        handler: TxHandler,
    ) -> Self {
        self.a11y_action_handler_inner(id.into(), label.into(), handler)
    }

    #[inline(never)] #[doc(hidden)] pub fn a11y_action_handler_inner(
        mut self,
        id: String,
        label: String,
        handler: TxHandler,
    ) -> Self {
        if id.is_empty() || label.trim().is_empty() {
            return self;
        }
        let actions = self.handlers.custom_a11y_actions.get_or_insert_default();
        if let Some(existing) = actions.iter_mut().find(|a| a.id == id) {
            existing.label = label;
            existing.handler = handler.0;
        } else {
            actions.push(CustomA11yAction {
                id,
                label,
                handler: handler.0,
            });
        }
        self
    }

    /// [`El::on_spellcheck`] accepting a pre-erased [`BoolHandler`] without an extra `Rc`.
    #[inline(never)]
    pub fn on_spellcheck_handler(mut self, on: bool, handler: BoolHandler) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.on_spellcheck = Some((on, handler.0));
        self
    }

    /// [`El::on_edge_drag`] accepting a pre-erased [`DragHandler`] without an extra `Rc`.
    #[inline(never)]
    pub fn on_edge_drag_handler(
        mut self,
        edge: SwipeEdge,
        width: f32,
        handler: DragHandler,
    ) -> Self {
        let w = if width.is_finite() {
            width.max(0.0)
        } else {
            0.0
        };
        self.handlers
            .edge_drags
            .get_or_insert_default()
            .set(edge, w, handler.0);
        self
    }

    /// [`El::on_step`] accepting a pre-erased [`StepHandler`] without an extra `Rc`.
    ///
    /// Preserves automatic focus opt-in (unless `focusable(false)` or `disabled(true)` was set)
    /// and default `"group"` to `"slider"` role promotion.
    #[inline(never)]
    pub fn on_step_handler(mut self, handler: StepHandler) -> Self {
        rune_core::render_used::mark_layer_isolation();
        let focus = &mut self.cold_mut().focus;
        focus.step = Some(handler.0);
        if !focus.opt_out && !focus.disabled {
            focus.enabled = true;
        }
        if self.role.is_group() {
            self.role = RoleTag::SLIDER;
        }
        self
    }

    /// [`El::on_mount`] for a component that doesn't read the app's state, so it works in any app.
    ///
    /// Runs once when this element mounts into the tree, in the same frame before drawing. Call
    /// [`Tx::live_only`] when the handler only updates [`Live`](crate::Live) values or schedules
    /// work without changing what the view renders.
    #[inline]
    pub fn on_mount_any(self, f: impl Fn(&mut Tx) + 'static) -> Self {
        self.on_mount_handler(TxHandler::any(f))
    }

    /// [`El::on_unmount`] for a component that doesn't read the app's state, so it works in any
    /// app.
    ///
    /// Runs once when this element logically unmounts from the live tree (removed or entering an
    /// exit transition), in the same frame before drawing. Call [`Tx::live_only`] when the handler
    /// only updates [`Live`](crate::Live) values or cleans up external resources without changing
    /// what the view renders.
    #[inline]
    pub fn on_unmount_any(self, f: impl Fn(&mut Tx) + 'static) -> Self {
        self.on_unmount_handler(TxHandler::any(f))
    }

    /// Runs `f` when an animation on this element started with
    /// [`AnimExt::completion`](crate::AnimExt::completion) settles (`finished == true`) or is
    /// interrupted, retargeted, or cancelled (`finished == false`).
    ///
    /// Receives `(&mut S, token, finished, &mut Tx)` on the UI thread in the frame's action queue;
    /// state mutations commit and wake follow-up `poll` just like any other handler. Animations
    /// without a completion token (`token == 0`) incur zero overhead, and unmounting this element
    /// drops the handler cleanly.
    #[inline] pub fn on_anim_complete<S: 'static>(
        self,
        f: impl Fn(&mut S, u64, bool, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_anim_complete_inner(<AnimCompleteFn as CachedHandler>::get_or_init::<OnAnimComplete, S, _>(f, |f| -> AnimCompleteFn {
            Rc::new(move |s, token, finished, tx| f(crate::el::downcast::<S>(s), token, finished, tx))
        }))
    }

    /// [`El::on_anim_complete`] delivering the active state via [`StateAccess`] so non-generic
    /// component builders can observe animation completions without naming the app's state type
    /// `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped, or
    /// [`StateAccess::downcast`] when `S` is required.
    #[inline] pub fn on_anim_complete_handler(
        self,
        f: impl Fn(StateAccess<'_>, u64, bool, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_anim_complete_inner(<AnimCompleteFn as CachedHandler>::get_or_init::<OnAnimCompleteHandler, (), _>(f, |f| -> AnimCompleteFn {
            Rc::new(move |s, token, finished, tx| f(StateAccess::new(s), token, finished, tx))
        }))
    }

    /// [`El::on_anim_complete`] for a component that doesn't read the app's state, so it works in
    /// any app.
    #[inline] pub fn on_anim_complete_any(
        self,
        f: impl Fn(u64, bool, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_anim_complete_inner(<AnimCompleteFn as CachedHandler>::get_or_init::<OnAnimCompleteAny, (), _>(f, |f| -> AnimCompleteFn {
            Rc::new(move |_, token, finished, tx| f(token, finished, tx))
        }))
    }

    #[inline(never)]
    fn set_on_anim_complete_inner(mut self, f: AnimCompleteFn) -> Self {
        self.handlers.on_anim_complete = Some(f);
        self
    }

    /// Runs `f` once when this element's one-shot [`El::sequence`] finishes, including when
    /// Reduce Motion or an explicit settle lands it immediately.
    ///
    /// Queued on the frame the sequence reaches its end and delivered on the next frame in the
    /// UI thread's action queue, matching [`El::on_anim_complete`]. Repeating sequences
    /// ([`Sequence::repeating`](rune_motion::Sequence::repeating)) never invoke `f`. Dropping or
    /// replacing the sequence, or removing the element (including during an exit transition),
    /// skips the call; a replacement sequence (or a new element key) reports its own end.
    #[inline] pub fn on_sequence_end<S: 'static>(
        self,
        f: impl Fn(&mut S, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_sequence_end_inner(<PressFn as CachedHandler>::get_or_init::<OnSequenceEnd, S, _>(f, |f| -> PressFn {
            Rc::new(move |s, tx| f(crate::el::downcast::<S>(s), tx))
        }))
    }

    /// [`El::on_sequence_end`] for a component that doesn't read the app's state, so it works in
    /// any app.
    #[inline] pub fn on_sequence_end_any(self, f: impl Fn(&mut Tx) + 'static) -> Self {
        self.on_sequence_end_handler(TxHandler::any(f))
    }

    #[inline(never)]
    fn set_on_sequence_end_inner(mut self, f: PressFn) -> Self {
        self.handlers.on_sequence_end = Some(f);
        self
    }
}

struct OnAnimComplete;
struct OnAnimCompleteHandler;
struct OnAnimCompleteAny;
struct OnSequenceEnd;
