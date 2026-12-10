//! Render a single pad key and wire its press and backspace-hold interactions.

use super::{PadMetrics, RenderSpec};
use crate::number_pad::PadAppearance;
use crate::number_pad::entry::PadKey;
use crate::number_pad::state::BackspaceHold;
use crate::{ButtonSkin, ButtonVariant, Kit, State};
use rune::{
    Anim, Color, Cursor, Drag, DragHandler, Easing, El, Icon, Phase, Shadow, Spring, Tx, TxHandler,
    col, icon, row, text,
};

const PRESS_DOWN: Anim = Anim::new(rune::Curve::tween(0.15, Easing::EASE_OUT));
const PRESS_UP: Anim = Anim::new(rune::Curve::Spring(Spring::new(0.18, 0.0)));

/// Built-in delete-left (`⌫`) glyph for the Backspace key.
static BACKSPACE_ICON: Icon = Icon {
    name: "kit-number-pad-backspace",
    view: 20.0,
    body: r#"<path d="M7.4 4.5H16.2C17.0 4.5 17.6 5.1 17.6 5.9V14.1C17.6 14.9 17.0 15.5 16.2 15.5H7.4L2.8 10L7.4 4.5Z" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/><path d="M10.2 7.8L14.2 12.2M14.2 7.8L10.2 12.2" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/>"#,
};

fn resolved_key_state(spec: &RenderSpec, key: PadKey, disabled: bool) -> State {
    if disabled {
        return State::Disabled;
    }
    if let Some((_, st)) = spec.key_states.iter().rev().find(|(k, _)| *k == key) {
        return *st;
    }
    spec.pad_state
}

struct KeySkin {
    fill: Color,
    hover: Color,
    pressed: Color,
    ink: Color,
    sub_ink: Color,
    shadows: Vec<Shadow>,
    ring: Option<(f32, Color)>,
    border: Option<(f32, Color)>,
    sheen: Option<[Color; 2]>,
    disabled_alpha: f32,
}

fn resolve_key_skin(
    k: &Kit,
    appearance: PadAppearance,
    key: PadKey,
    action_variant: Option<ButtonVariant>,
    action_in_extra_row: bool,
) -> KeySkin {
    let high_contrast = k.is_increased_contrast() || k.forced.is_some();
    let hc_border = k.forced.map_or(k.c.border_strong, |_| k.c.text_base);

    if key == PadKey::Action {
        let variant = action_variant.unwrap_or(if action_in_extra_row {
            ButtonVariant::Submit
        } else {
            ButtonVariant::Neutral
        });
        let s = ButtonSkin::for_variant(k, variant);
        return KeySkin {
            fill: if high_contrast && s.fill.a < 0.99 { k.c.bg_button_neutral } else { s.fill },
            hover: s.hover,
            pressed: s.pressed,
            ink: s.ink,
            sub_ink: k.c.text_muted,
            shadows: s.shadows,
            ring: s.ring,
            border: high_contrast.then_some((1.0, hc_border)),
            sheen: s.sheen,
            disabled_alpha: s.disabled_opacity,
        };
    }

    let is_utility = matches!(key, PadKey::Backspace | PadKey::Clear | PadKey::Decimal | PadKey::Sign);
    let base_ink = if high_contrast { k.c.text_strong } else { k.c.text_base };
    let sub_ink = if high_contrast { k.c.text_base } else { k.c.text_muted };

    match appearance {
        PadAppearance::Plain => {
            if is_utility && !high_contrast {
                KeySkin {
                    fill: k.c.layer_02,
                    hover: k.c.hover,
                    pressed: k.c.pressed,
                    ink: base_ink,
                    sub_ink,
                    shadows: Vec::new(),
                    ring: Some((0.5, k.c.border_muted)),
                    border: None,
                    sheen: None,
                    disabled_alpha: 0.45,
                }
            } else {
                let s = ButtonSkin::for_variant(k, ButtonVariant::Neutral);
                KeySkin {
                    fill: if high_contrast { k.c.bg_button_neutral } else { s.fill },
                    hover: s.hover,
                    pressed: s.pressed,
                    ink: base_ink,
                    sub_ink,
                    shadows: if high_contrast { Vec::new() } else { s.shadows },
                    ring: s.ring,
                    border: high_contrast.then_some((1.0, hc_border)),
                    sheen: s.sheen,
                    disabled_alpha: 0.45,
                }
            }
        }
        PadAppearance::Tinted => KeySkin {
            fill: if high_contrast { k.c.bg_button_neutral } else { k.c.layer_02 },
            hover: k.c.hover,
            pressed: k.c.pressed,
            ink: base_ink,
            sub_ink,
            shadows: Vec::new(),
            ring: (!high_contrast).then_some((0.5, k.c.border_muted)),
            border: high_contrast.then_some((1.0, hc_border)),
            sheen: None,
            disabled_alpha: 0.45,
        },
        PadAppearance::Minimal => KeySkin {
            fill: if high_contrast { k.c.bg_button_neutral } else { Color::TRANSPARENT },
            hover: k.c.hover,
            pressed: k.c.pressed,
            ink: base_ink,
            sub_ink,
            shadows: Vec::new(),
            ring: None,
            border: high_contrast.then_some((1.0, hc_border)),
            sheen: None,
            disabled_alpha: 0.4,
        },
    }
}

fn accessible_key_label(spec: &RenderSpec, key: PadKey) -> String {
    match key {
        PadKey::Digit(_) => key.default_label().to_owned(),
        PadKey::Decimal => spec.labels.decimal.clone().unwrap_or_else(|| {
            if spec.decimal_separator == "." {
                "Decimal point".to_owned()
            } else {
                "Decimal separator".to_owned()
            }
        }),
        PadKey::Sign => spec
            .labels
            .sign
            .clone()
            .unwrap_or_else(|| key.default_label().to_owned()),
        PadKey::Backspace => spec
            .labels
            .backspace
            .clone()
            .unwrap_or_else(|| key.default_label().to_owned()),
        PadKey::Clear => spec
            .labels
            .clear
            .clone()
            .unwrap_or_else(|| key.default_label().to_owned()),
        PadKey::Action => spec
            .action
            .as_ref()
            .map(|a| a.label.clone())
            .unwrap_or_else(|| key.default_label().to_owned()),
    }
}

pub(super) fn build_key(
    spec: &RenderSpec,
    k: &Kit,
    key: PadKey,
    elem_key: String,
    disabled: bool,
    action_in_extra_row: bool,
    metrics: &PadMetrics,
) -> El {
    let state = resolved_key_state(spec, key, disabled);
    let interactive = !disabled;
    let action_variant = spec.action.as_ref().and_then(|a| a.variant);
    let skin = resolve_key_skin(k, spec.appearance, key, action_variant, action_in_extra_row);
    let a11y_label = accessible_key_label(spec, key);

    let mut e = col()
        .key(elem_key)
        .w_full()
        .h(metrics.height)
        .center()
        .radius(metrics.radius);

    e = k.focus_ring_state(
        e.focusable(spec.focusable_keys && interactive),
        2.0,
        2.0,
        state == State::Focus && interactive,
    );
    e = k.elevate(
        k.surface_state(e, state, skin.fill, skin.hover, skin.pressed, interactive),
        &skin.shadows,
    );
    if let Some([top, bottom]) = skin.sheen {
        e = e.gradient(top, bottom);
    }
    if let Some((w, c)) = skin.ring {
        e = e.box_shadow(Shadow { spread: w, color: c, inset: true, ..Shadow::default() });
    }
    if let Some((w, c)) = skin.border {
        e = e.border(w, c);
    }

    let content = build_key_content(spec, key, &skin, metrics);
    e = e.child(content);

    let scale = if spec.press_scale.is_finite() && spec.press_scale > 0.0 {
        spec.press_scale
    } else {
        1.0
    };
    if state == State::Pressed && scale != 1.0 {
        e = e.scale(scale);
    } else if state == State::Rest && interactive && scale != 1.0 {
        e = e.press_scale(scale).press_motion(PRESS_DOWN, PRESS_UP);
    }

    e = k.disabled_dim_alpha(e, disabled, skin.disabled_alpha);
    e = e
        .role("button")
        .label(a11y_label)
        .disabled(disabled)
        .preserve_focus_on_press(true);

    if disabled {
        return e;
    }

    e = e.cursor(Cursor::Pointer);
    if spec.focusable_keys {
        e = e.press_on_return();
    }

    let dispatch = spec.dispatch.clone();
    let is_stateless_noop = spec.is_stateless_noop;

    if key == PadKey::Backspace
        && spec.hold_config.mode != BackspaceHold::Off
        && let Some(hold_lens) = spec.hold_lens.clone()
    {
        let cfg = spec.hold_config;
        let drag_lens = hold_lens.clone();
        e = e.on_drag_handler(DragHandler::from_erased(move |state, d: &mut Drag, tx: &mut Tx| {
            if let Some(pad_state) = drag_lens(state) {
                let inside = d.x >= 0.0 && d.y >= 0.0 && d.x <= d.w && d.y <= d.h;
                match d.phase {
                    Phase::Down => pad_state.begin_backspace_tx(cfg, tx),
                    Phase::Move if !inside => pad_state.cancel(),
                    Phase::Move => {}
                    Phase::Up if d.cancelled() || !inside => pad_state.cancel(),
                    Phase::Up => pad_state.end_backspace(),
                }
            }
            tx.live_only();
        }));
        e = e.on_press(TxHandler::from_erased(move |mut state, tx: &mut Tx| {
            if let Some(pad_state) = hold_lens(state.reborrow())
                && pad_state.take_suppress_press()
            {
                tx.live_only();
                return;
            }
            if is_stateless_noop {
                tx.live_only();
                return;
            }
            dispatch(state, key, tx);
        }));
    } else if is_stateless_noop {
        e = e.on_press(TxHandler::any(|tx| tx.live_only()));
    } else {
        e = e.on_press(TxHandler::from_erased(move |state, tx: &mut Tx| {
            dispatch(state, key, tx);
        }));
    }

    e
}

fn build_key_content(spec: &RenderSpec, key: PadKey, skin: &KeySkin, m: &PadMetrics) -> El {
    match key {
        PadKey::Digit(_) => {
            let label = key.digit_str().unwrap_or("");
            let digit_el = text(label).font(m.digit_font).color(skin.ink).unselectable().a11y_hidden();
            if spec.show_letters
                && let Some(letters) = key.letters()
            {
                col()
                    .center()
                    .gap(1.0)
                    .a11y_hidden()
                    .child(digit_el)
                    .child(
                        text(letters)
                            .font(m.sub_font)
                            .color(skin.sub_ink)
                            .unselectable()
                            .a11y_hidden(),
                    )
            } else {
                digit_el
            }
        }
        PadKey::Decimal => text(spec.decimal_separator.clone())
            .font(m.digit_font)
            .color(skin.ink)
            .unselectable()
            .a11y_hidden(),
        PadKey::Sign => text("\u{2212}")
            .font(m.digit_font)
            .color(skin.ink)
            .unselectable()
            .a11y_hidden(),
        PadKey::Backspace => icon(&BACKSPACE_ICON, m.icon_size).color(skin.ink).a11y_hidden(),
        PadKey::Clear => text("C")
            .font(m.action_font)
            .color(skin.ink)
            .unselectable()
            .a11y_hidden(),
        PadKey::Action => {
            let mut r = row().center().gap(6.0).a11y_hidden();
            if let Some(action) = &spec.action {
                if let Some(ic) = action.icon {
                    r = r.child(icon(ic, m.icon_size * 0.85).color(skin.ink).a11y_hidden());
                }
                if !action.label.is_empty() {
                    r = r.child(
                        text(action.label.clone())
                            .font(m.action_font)
                            .color(skin.ink)
                            .unselectable()
                            .a11y_hidden(),
                    );
                }
            }
            r
        }
    }
}
