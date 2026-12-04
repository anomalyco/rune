//! Event, gesture, layout-watch and pointer-feedback handlers shared by `El` and `Node` behind
//! `Cold<Handlers>`, so elements without callbacks pay one pointer.
use crate::el::{
    A11yActionFn, AnyPressFn, AtBottomFn, Cursor, DragEndFn, DragFn, DragOutFn, DropSpec, InputKeyFn, LanguagesFn,
    LayoutFn, LayoutTxFn, ModalSpec, PasteFn, PointerFn, PointerMotionFn, PressFn, ScrollOffsetFn, SelectionChangeFn,
    SelectionCopy, VisibleRowsFn, WindowFocusFn,
};
use super::rare::{field_same, same_eq, same_optional_rc};
use std::rc::Rc;

/// One custom accessibility action registered via [`crate::El::a11y_action`].
#[derive(Clone)]
pub(crate) struct CustomA11yAction {
    pub id: String,
    pub label: String,
    pub handler: PressFn,
}

/// Its fields, their empty values and how two of these compare are one table, from
/// which the struct, Empty::EMPTY and Handlers::same all come.
macro_rules! handlers_table {
    ($(
        $(#[$fmeta:meta])*
        $vis:vis $field:ident : $ty:ty = $empty:expr, same: $same:expr $(, cfg: $cfg:meta)?
    );* $(;)?) => {
        #[derive(Clone)]
        pub(crate) struct Handlers {
            $( $(#[$fmeta])* $vis $field: $ty, )*
        }

        impl crate::cold::Empty for Handlers {
            const EMPTY: &'static Self = &Handlers {
                $( $(#[cfg($cfg)])? $field: $empty, )*
            };
        }

        impl Handlers {
            /// Whether two of these are the same, field for field.
            #[inline]
            pub(crate) fn same(&self, other: &Self) -> bool {
                $(
                    $(#[cfg($cfg)])?
                    {
                        if !field_same(&self.$field, &other.$field, $same) { return false; }
                    }
                )*
                true
            }
        }
    };
}

handlers_table! {
    pub on_a11y_action: Option<A11yActionFn> = None, same: same_optional_rc;
    /// `El::a11y_action`: custom accessibility actions (VoiceOver's Actions rotor, AT-SPI
    /// Action interface, web mirror action buttons), boxed so elements without them pay one
    /// pointer inside `Cold<Handlers>`.
    #[allow(clippy::box_collection, reason = "boxed so an element without custom actions pays one pointer, not a Vec's three")]
    pub custom_a11y_actions: Option<Box<Vec<CustomA11yAction>>> = None, same: same_custom_a11y;
    pub on_paste: Option<PasteFn> = None, same: same_on_paste;
    pub on_window_focus: Option<WindowFocusFn> = None, same: same_optional_rc;
    /// `El::on_spellcheck`: the app's spell checking setting and what flips it.
    pub on_spellcheck: Option<(bool, WindowFocusFn)> = None, same: same_spellcheck;
    /// `El::on_spellcheck_languages`: keeps the dictionaries a field's menu chose.
    pub on_spellcheck_languages: Option<LanguagesFn> = None, same: same_optional_rc;
    pub modal: Option<ModalSpec> = None, same: same_none_both;
    /// `El::on_escape`: what closes this open surface (a popover) on Escape.
    pub on_escape: Option<PressFn> = None, same: same_optional_rc;
    /// `El::key_layer`: keyboard layer for an open popup while another element keeps focus.
    pub key_layer: Option<InputKeyFn> = None, same: same_optional_rc;
    /// `El::key_layer_up`: key-up counterpart to `El::key_layer`.
    pub key_layer_up: Option<InputKeyFn> = None, same: same_optional_rc;
    pub on_press: Option<PressFn> = None, same: same_optional_rc;
    pub on_double_press: Option<PressFn> = None, same: same_optional_rc;
    pub on_secondary_press: Option<PointerFn> = None, same: same_optional_rc;
    /// `El::on_middle_press`.
    pub on_middle_press: Option<PressFn> = None, same: same_optional_rc;
    /// `El::on_any_press`: passive window-wide mouse button-down observer.
    pub on_any_press: Option<AnyPressFn> = None, same: same_optional_rc;
    pub on_hover: Option<PressFn> = None, same: same_optional_rc;
    pub on_hover_change: Option<WindowFocusFn> = None, same: same_optional_rc;
    /// `El::on_focus_change`: this element gained (`true`) or lost (`false`) focus.
    pub on_focus_change: Option<WindowFocusFn> = None, same: same_optional_rc;
    /// `El::on_focus_within_change`: focus entered (`true`) or left (`false`) this element or a descendant.
    pub on_focus_within_change: Option<WindowFocusFn> = None, same: same_optional_rc;
    /// Seconds the pointer must stay inside, then outside, before `on_hover_change` hears it.
    pub hover_delay: [f32; 2] = [0.0; 2], same: same_eq;
    /// `El::hover_tracks_bounds`.
    pub hover_tracks_bounds: bool = false, same: same_eq;
    pub on_pointer_move: Option<PointerFn> = None, same: same_optional_rc;
    /// `El::pointer_lock`: declarative relative mouse-look capture.
    pub pointer_lock: Option<PointerMotionFn> = None, same: same_optional_rc;
    /// `on_wheel`, `on_magnify` and the other canvas handlers (`canvas_input.rs`).
    pub gestures: Option<Box<crate::input::canvas_input::CanvasInput>> = None, same: same_gestures;
    pub on_drag: Option<DragFn> = None, same: same_optional_rc;
    pub drag_out: Option<DragOutFn> = None, same: same_optional_rc;
    pub drag_threshold: Option<f32> = None, same: same_eq;
    /// `El::touch_drags_at_once`.
    pub touch_at_once: bool = false, same: same_eq;
    /// `El::touch_drag_axis`: `Some(true)` drags horizontally on touch, `Some(false)` vertically.
    pub touch_drag_axis: Option<bool> = None, same: same_eq;
    /// `El::claims_drag_axis`: `Some(true)` claims horizontal drags from descendants, `Some(false)` vertical.
    pub claims_drag_axis: Option<bool> = None, same: same_eq;
    /// `El::on_edge_drag`: per-edge registrations (boxed so elements without one pay 8 bytes).
    pub edge_drags: Option<Box<EdgeDrags>> = None, same: same_edge_drags;
    /// `El::press_on_down`.
    pub press_on_down: bool = false, same: same_eq;
    pub on_drag_start: Option<PressFn> = None, same: same_optional_rc;
    pub on_drag_end: Option<DragEndFn> = None, same: same_optional_rc;
    pub drop: Option<Box<DropSpec>> = None, same: same_drop_handler;
    pub app_drag: Option<Box<crate::app_drag::AppDragSourceSpec>> = None, same: same_app_drag;
    pub app_drop: Option<Box<crate::app_drag::AppDropSpec>> = None, same: same_app_drop;
    pub on_at_bottom: Option<AtBottomFn> = None, same: same_optional_rc;
    pub on_growth_settled: Option<PressFn> = None, same: same_optional_rc;
    /// `on_far_from_bottom`: its least distance, the key of the frame whose height counts in
    /// place of the viewport's own (`on_far_from_bottom_under`), and its handler.
    pub on_far_from_bottom: Option<(f32, Option<std::rc::Rc<str>>, AtBottomFn)> = None, same: same_far_from_bottom;
    pub on_visible_rows: Option<VisibleRowsFn> = None, same: same_optional_rc;
    pub on_layout: Option<LayoutTxFn> = None, same: same_optional_rc;
    pub on_screen_layout: Option<LayoutFn> = None, same: same_optional_rc;
    pub on_drawn_layout: Option<LayoutTxFn> = None, same: same_optional_rc;
    /// `El::on_visible`: the element came on screen (`true`) or left it.
    pub on_visible: Option<WindowFocusFn> = None, same: same_optional_rc;
    /// `El::on_mount`: runs once when this element mounts, in the same frame before drawing.
    pub on_mount: Option<PressFn> = None, same: same_optional_rc;
    /// `El::drawn_rect_into`: where each frame draws the element.
    pub drawn_rect: Option<crate::Live<[f32; 4]>> = None, same: same_drawn_rect;
    pub on_scroll_offset: Option<ScrollOffsetFn> = None, same: same_optional_rc;
    pub selection_copy: Option<SelectionCopy> = None, same: same_optional_rc;
    pub selection_copy_html: Option<SelectionCopy> = None, same: same_optional_rc;
    pub on_selection_change: Option<SelectionChangeFn> = None, same: same_optional_rc;
    pub cursor: Option<Cursor> = None, same: same_eq;
    /// `El::no_disabled_cursor`: keep the enclosing cursor on a disabled control.
    pub no_disabled_cursor: bool = false, same: same_eq;
    pub press_scale: Option<f32> = None, same: same_eq;
    pub press_offset: Option<[f32; 2]> = None, same: same_eq;

    /// `El::local_only`: `Some(true)` keeps handlers and edits on this element (and descendants
    /// without an explicit override) local to the active shared window / web island.
    pub local_only: Option<bool> = None, same: same_eq;
    /// Debug builds: where the app set the handlers the commit warnings name.
    #[cfg(debug_assertions)]
    pub sites: HandlerSites = HandlerSites { hover: None, hover_change: None, pointer_move: None, pointer_lock: None, layout: None, drawn_layout: None, visible_rows: None }, same: |_, _| true, cfg: debug_assertions;
}

fn same_none_both<T>(a: &Option<T>, b: &Option<T>) -> bool { a.is_none() && b.is_none() }

fn same_custom_a11y(a: &Option<Box<Vec<CustomA11yAction>>>, b: &Option<Box<Vec<CustomA11yAction>>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(xa), Some(xb)) => xa.len() == xb.len()
            && xa.iter().zip(xb.iter()).all(|(x, y)| x.id == y.id && x.label == y.label && Rc::ptr_eq(&x.handler, &y.handler)),
        _ => false,
    }
}

fn same_on_paste(a: &Option<PasteFn>, b: &Option<PasteFn>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(pa), Some(pb)) => pa.rich == pb.rich && Rc::ptr_eq(&pa.call, &pb.call),
        _ => false,
    }
}

fn same_spellcheck(a: &Option<(bool, WindowFocusFn)>, b: &Option<(bool, WindowFocusFn)>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some((on_a, fa)), Some((on_b, fb))) => on_a == on_b && Rc::ptr_eq(fa, fb),
        _ => false,
    }
}

fn same_gestures(
    a: &Option<Box<crate::input::canvas_input::CanvasInput>>,
    b: &Option<Box<crate::input::canvas_input::CanvasInput>>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            let crate::input::canvas_input::CanvasInput { wheel, magnify, rotate, smart_magnify, button, buttons } = &**y;
            x.buttons == *buttons && same_optional_rc(&x.wheel, wheel) && same_optional_rc(&x.magnify, magnify)
                && same_optional_rc(&x.rotate, rotate) && same_optional_rc(&x.smart_magnify, smart_magnify) && same_optional_rc(&x.button, button)
        }
        _ => false,
    }
}

fn same_edge_drags(a: &Option<Box<EdgeDrags>>, b: &Option<Box<EdgeDrags>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(ea), Some(eb)) => ea.same(eb),
        _ => false,
    }
}

fn same_drop_handler(a: &Option<Box<DropSpec>>, b: &Option<Box<DropSpec>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            // Destructured exhaustively: a new DropSpec field must be compared here.
            let DropSpec {
                on_drop,
                on_drop_handles,
                accepts,
                accepts_drag,
                feedback,
                on_hover,
                on_reject,
                on_reject_handles,
                on_reject_hover,
                on_move,
                on_hover_within,
                on_move_within,
            } = x.as_ref();
            same_optional_rc(on_drop, &y.on_drop)
                && same_optional_rc(on_drop_handles, &y.on_drop_handles)
                && same_optional_rc(accepts, &y.accepts)
                && same_optional_rc(accepts_drag, &y.accepts_drag)
                && same_optional_rc(feedback, &y.feedback)
                && same_optional_rc(on_hover, &y.on_hover)
                && same_optional_rc(on_reject, &y.on_reject)
                && same_optional_rc(on_reject_handles, &y.on_reject_handles)
                && same_optional_rc(on_reject_hover, &y.on_reject_hover)
                && same_optional_rc(on_move, &y.on_move)
                && same_optional_rc(on_hover_within, &y.on_hover_within)
                && same_optional_rc(on_move_within, &y.on_move_within)
        }
        _ => false,
    }
}

fn same_app_drag(
    a: &Option<Box<crate::app_drag::AppDragSourceSpec>>,
    b: &Option<Box<crate::app_drag::AppDragSourceSpec>>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            same_optional_rc(&x.payload, &y.payload)
                && x.preview == y.preview
                && same_optional_rc(&x.preview_el, &y.preview_el)
                && same_optional_rc(&x.on_start, &y.on_start)
                && same_optional_rc(&x.on_end, &y.on_end)
        }
        _ => false,
    }
}

fn same_app_drop(
    a: &Option<Box<crate::app_drag::AppDropSpec>>,
    b: &Option<Box<crate::app_drag::AppDropSpec>>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            x.required_type == y.required_type
                && same_optional_rc(&x.accepts, &y.accepts)
                && same_optional_rc(&x.on_hover, &y.on_hover)
                && same_optional_rc(&x.on_drop, &y.on_drop)
        }
        _ => false,
    }
}

fn same_far_from_bottom(
    a: &Option<(f32, Option<Rc<str>>, AtBottomFn)>,
    b: &Option<(f32, Option<Rc<str>>, AtBottomFn)>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some((da, ua, fa)), Some((db, ub, fb))) => da == db && ua == ub && Rc::ptr_eq(fa, fb),
        _ => false,
    }
}

fn same_drawn_rect(a: &Option<crate::Live<[f32; 4]>>, b: &Option<crate::Live<[f32; 4]>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(la), Some(lb)) => std::sync::Arc::ptr_eq(&la.source, &lb.source),
        _ => false,
    }
}

#[cfg(debug_assertions)]
type Site = Option<&'static std::panic::Location<'static>>;

/// Where `on_hover`, `on_hover_change`, `on_pointer_move`, `on_layout`, `on_drawn_layout` and
/// `on_visible_rows` were set.
#[cfg(debug_assertions)]
#[derive(Clone, Copy, Default)]
pub(crate) struct HandlerSites {
    pub hover: Site,
    pub hover_change: Site,
    pub pointer_move: Site,
    pub pointer_lock: Site,
    pub layout: Site,
    pub drawn_layout: Site,
    pub visible_rows: Site,
}

/// Per-edge [`El::on_edge_drag`] registrations, indexed by [`SwipeEdge::index`].
#[derive(Clone, Default)]
pub(crate) struct EdgeDrags(pub [Option<(f32, DragFn)>; 4]);

impl EdgeDrags {
    pub(crate) fn set(&mut self, edge: crate::el::SwipeEdge, width: f32, f: DragFn) {
        self.0[edge.index()] = Some((width, f));
    }

    pub(crate) fn get(&self, edge: crate::el::SwipeEdge) -> Option<&(f32, DragFn)> {
        self.0[edge.index()].as_ref()
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        self.0.iter().zip(other.0.iter()).all(|(a, b)| match (a, b) {
            (None, None) => true,
            (Some((wa, fa)), Some((wb, fb))) => wa == wb && std::rc::Rc::ptr_eq(fa, fb),
            _ => false,
        })
    }
}

impl Handlers {
    #[inline]
    pub(crate) fn has_primary(&self) -> bool {
        self.on_press.is_some()
            || self.on_double_press.is_some()
            || self.on_hover.is_some()
            || self.on_drag.is_some()
            || self.drag_out.is_some()
            || self.app_drag.is_some()
            || self.pointer_lock.is_some()
    }

    #[inline]
    pub(crate) fn takes_hit(&self) -> bool {
        self.on_pointer_move.is_some()
            || self.pointer_lock.is_some()
            || self.on_press.is_some()
            || self.on_double_press.is_some()
            || self.on_secondary_press.is_some()
            || self.on_middle_press.is_some()
            || self.on_hover.is_some()
            || self.on_hover_change.is_some()
            || self.on_drag.is_some()
            || self.drag_out.is_some()
            || self.app_drag.is_some()
            || self.modal.is_some()
            || self.gestures.as_ref().is_some_and(|g| g.takes_gestures())
    }
}
