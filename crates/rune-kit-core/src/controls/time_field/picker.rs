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

/// Copy-only visual tokens for [`style_picker_button`] so segmented date/time fields never clone
/// [`Kit`] (and its elevation `Vec<Shadow>`s) into the button-renderer closure.
#[derive(Clone, Copy)]
pub(crate) struct PickerButtonTokens {
    btn_side: f32,
    radius: f32,
    icon_size: f32,
    icon_muted: rune::Color,
    icon_faint: rune::Color,
    hover: rune::Color,
    pressed: rune::Color,
    hover_motion: Option<(rune::Anim, rune::Anim)>,
    press_motion: Option<(rune::Anim, rune::Anim)>,
}

impl PickerButtonTokens {
    pub(crate) fn from_kit(k: &Kit, height: f32) -> Self {
        Self {
            btn_side: k.touch_floor((height - 6.0).clamp(k.text_size(18.0), k.text_size(24.0))),
            radius: k.radius.sm,
            icon_size: k.text_size(14.0),
            icon_muted: k.c.icon_muted,
            icon_faint: k.c.icon_faint,
            hover: k.c.hover,
            pressed: k.c.pressed,
            hover_motion: k.motion.hover,
            press_motion: k.motion.press,
        }
    }
}

/// Renders the visual appearance of the trailing calendar popover trigger button (ARIA role,
/// popup attributes, focusability, and press handler are applied by `rune_headless`).
pub(crate) fn style_picker_button(t: PickerButtonTokens, disabled: bool) -> El {
    let icon_color = if disabled { t.icon_faint } else { t.icon_muted };
    let btn = row()
        .size(t.btn_side, t.btn_side)
        .center()
        .radius(t.radius)
        .child(icon(&glyphs::CALENDAR, t.icon_size).color(icon_color));
    if disabled {
        return btn;
    }
    let mut btn = btn.hover(t.hover).press(crate::press_over(t.hover, t.pressed));
    if let Some((enter, exit)) = t.hover_motion {
        btn = btn.token_hover_motion(enter, exit);
    }
    if let Some((down, up)) = t.press_motion {
        btn = btn.token_press_motion(down, up);
    }
    btn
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
