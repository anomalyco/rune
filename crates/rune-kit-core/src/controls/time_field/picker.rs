//! Shared styled calendar trigger button and [`Popover`] wrapper for [`DateField`](crate::DateField)
//! and [`DateTimeField`](super::DateTimeField), backed by [`rune_headless::DatePickerPopover`].

use std::any::Any;
use std::rc::Rc;

use rune::{El, Tx, icon, row};
use rune_headless::DatePickerPopover;

use crate::controls::date_picker::DatePicker;
use crate::{Kit, Popover, glyphs};

/// Type-erased binder attaching a headless close handler onto a styled [`crate::Popover`].
pub(crate) type BindPopover =
    Box<dyn FnOnce(Popover, Rc<dyn Fn(&mut (dyn Any + 'static), &mut Tx)>) -> Popover>;

/// Creates a [`BindPopover`] capturing the concrete application state type `S`.
pub(crate) fn bind_popover_for<S: 'static>() -> BindPopover {
    Box::new(|p, close| p.on_close_tx(move |s: &mut S, tx: &mut Tx| close(s, tx)))
}

/// Renders the visual appearance of the trailing calendar popover trigger button (ARIA role,
/// popup attributes, focusability, and press handler are applied by `rune_headless`).
pub(crate) fn style_picker_button(k: &Kit, height: f32, disabled: bool) -> El {
    let btn_side = k.touch_floor((height - 6.0).clamp(k.text_size(18.0), k.text_size(24.0)));
    let icon_color = if disabled { k.c.icon_faint } else { k.c.icon_muted };
    let btn = row()
        .size(btn_side, btn_side)
        .center()
        .radius(k.radius.sm)
        .child(icon(&glyphs::CALENDAR, k.text_size(14.0)).color(icon_color));
    if disabled { btn } else { k.interactive(btn) }
}

/// Wraps a styled `field_el` in a styled [`Popover`] driven by `spec` from `rune_headless`.
pub(crate) fn wrap_styled_picker_popover(
    k: &Kit,
    field_el: El,
    mut spec: DatePickerPopover,
    bind_popover: Option<BindPopover>,
    full_width: bool,
    layer: &mut Vec<El>,
) -> El {
    let mut popover = Popover::new(spec.popover_key())
        .trigger(field_el)
        .label(spec.label().to_owned())
        .placement(spec.placement())
        .padding(8.0)
        .open(spec.is_open());
    if let (Some(bind_pop), Some(close)) = (bind_popover, spec.close_handler()) {
        popover = bind_pop(popover, close);
    }
    if let Some(picker) = spec.take_picker() {
        popover = popover.child(DatePicker::from_headless(picker).build(k));
    }
    let out = popover.build(k, layer);
    if full_width { out.w_full() } else { out }
}
