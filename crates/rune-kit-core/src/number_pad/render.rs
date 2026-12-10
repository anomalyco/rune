//! Visual resolution, layout rows, key rendering, and interaction wiring for [`super::NumberPad`].

use std::rc::Rc;

use rune::{
    Anim, Color, Cursor, Direction, Drag, DragHandler, Easing, El, GridTrack, Icon, Key,
    KeyEvent, KeyHandler, Phase, Shadow, Spring, StateAccess, TextStyle, Tx, TxHandler, col, el,
    icon, row, text,
};

use crate::{ButtonSkin, ButtonVariant, ControlSize, Kit, State};

use super::entry::{PadKey, key_event_to_pad_key};
use super::state::{BackspaceHold, NumberPadHoldConfig, NumberPadState};
use super::{PadActionPlacement, PadAppearance};

/// Default press scale factor (`0.97`, matching a subtle tactile sink without shifting layout).
pub(super) const DEFAULT_PRESS_SCALE: f32 = 0.97;
/// Default gap between adjacent keys in logical points.
pub(super) const DEFAULT_GAP: f32 = 8.0;

const PRESS_DOWN: Anim = Anim::new(rune::Curve::tween(0.15, Easing::EASE_OUT));
const PRESS_UP: Anim = Anim::new(rune::Curve::Spring(Spring::new(0.18, 0.0)));

/// Built-in delete-left (`⌫`) glyph for the Backspace key.
static BACKSPACE_ICON: Icon = Icon {
    name: "kit-number-pad-backspace",
    view: 20.0,
    body: r#"<path d="M7.4 4.5H16.2C17.0 4.5 17.6 5.1 17.6 5.9V14.1C17.6 14.9 17.0 15.5 16.2 15.5H7.4L2.8 10L7.4 4.5Z" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/><path d="M10.2 7.8L14.2 12.2M14.2 7.8L10.2 12.2" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/>"#,
};

type NavRow = Vec<Option<(PadKey, String)>>;

pub(super) type HoldLens =
    Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut NumberPadState>>;
pub(super) type KeyDispatchFn = Rc<dyn Fn(StateAccess<'_>, PadKey, &mut Tx)>;

pub(super) struct ActionSpec {
    pub icon: Option<&'static Icon>,
    pub label: String,
    pub variant: Option<ButtonVariant>,
    pub placement: PadActionPlacement,
}

pub(super) struct KeyLabels {
    pub decimal: Option<String>,
    pub sign: Option<String>,
    pub backspace: Option<String>,
    pub clear: Option<String>,
}

pub(super) struct RenderSpec {
    pub prefix: String,
    pub pad_label: String,
    pub appearance: PadAppearance,
    pub size: ControlSize,
    pub key_height: Option<f32>,
    pub gap: f32,
    pub radius: Option<f32>,
    pub show_letters: bool,
    pub show_decimal: bool,
    pub decimal_separator: String,
    pub show_negative: bool,
    pub show_clear: bool,
    pub show_backspace: bool,
    pub action: Option<ActionSpec>,
    pub labels: KeyLabels,
    pub focusable_keys: bool,
    pub press_scale: f32,
    pub hold_config: NumberPadHoldConfig,
    pub hold_lens: Option<HoldLens>,
    pub pad_state: State,
    pub disabled_mask: [bool; 10],
    pub disabled_fn: Option<Box<dyn Fn(PadKey) -> bool>>,
    pub key_states: Vec<(PadKey, State)>,
    pub dispatch: KeyDispatchFn,
    pub is_stateless_noop: bool,
}

#[derive(Clone, Debug)]
struct ResolvedRows {
    bottom_left: Option<PadKey>,
    bottom_right: Option<PadKey>,
    extra_row: Vec<PadKey>,
    action_in_extra_row: bool,
}

pub(super) fn build_pad(spec: RenderSpec, k: &Kit) -> El {
    let rows = resolve_rows(&spec);
    let metrics = pad_metrics(k, spec.size, spec.key_height, spec.radius);
    let gap = spec.gap.max(0.0);

    let main_cells: [Option<PadKey>; 12] = [
        Some(PadKey::Digit(1)),
        Some(PadKey::Digit(2)),
        Some(PadKey::Digit(3)),
        Some(PadKey::Digit(4)),
        Some(PadKey::Digit(5)),
        Some(PadKey::Digit(6)),
        Some(PadKey::Digit(7)),
        Some(PadKey::Digit(8)),
        Some(PadKey::Digit(9)),
        rows.bottom_left,
        Some(PadKey::Digit(0)),
        rows.bottom_right,
    ];

    let mut enabled_grid: Vec<NavRow> = Vec::with_capacity(5);
    let mut main_grid = el()
        .key([spec.prefix.as_str(), "-grid"].concat())
        .w_full()
        .grid_columns(&[GridTrack::new(0.0, 1.0); 3])
        .gaps(gap, gap);

    for chunk in main_cells.chunks(3) {
        let mut nav_row = Vec::with_capacity(3);
        for &slot in chunk {
            match slot {
                Some(key) => {
                    let is_disabled = key_is_disabled(&spec, key);
                    let elem_key = [spec.prefix.as_str(), "-", key.key_suffix()].concat();
                    nav_row.push((!is_disabled).then(|| (key, elem_key.clone())));
                    main_grid = main_grid.child(build_key(
                        &spec,
                        k,
                        key,
                        elem_key,
                        is_disabled,
                        false,
                        &metrics,
                    ));
                }
                None => {
                    nav_row.push(None);
                    main_grid = main_grid.child(el().h(metrics.height).a11y_hidden());
                }
            }
        }
        enabled_grid.push(nav_row);
    }

    let mut root = col()
        .key(spec.prefix.clone())
        .w_full()
        .gap(gap)
        .dir(Direction::Ltr)
        .role("group")
        .role_description_static("keypad")
        .label(spec.pad_label.clone())
        .child(main_grid);

    if !rows.extra_row.is_empty() {
        let tracks = vec![GridTrack::new(0.0, 1.0); rows.extra_row.len()];
        let mut extra_el = el()
            .key([spec.prefix.as_str(), "-extra"].concat())
            .w_full()
            .grid_columns(&tracks)
            .gaps(gap, gap);
        let mut nav_row = Vec::with_capacity(rows.extra_row.len());
        for &key in &rows.extra_row {
            let is_disabled = key_is_disabled(&spec, key);
            let elem_key = [spec.prefix.as_str(), "-", key.key_suffix()].concat();
            nav_row.push((!is_disabled).then(|| (key, elem_key.clone())));
            extra_el = extra_el.child(build_key(
                &spec,
                k,
                key,
                elem_key,
                is_disabled,
                key == PadKey::Action && rows.action_in_extra_row,
                &metrics,
            ));
        }
        enabled_grid.push(nav_row);
        root = root.child(extra_el);
    }

    if spec.pad_state == State::Disabled {
        return root.disabled(true);
    }

    let enabled_keys = collect_enabled_keys(&enabled_grid);
    let sep = spec.decimal_separator;
    let dispatch = spec.dispatch;
    let focusable_keys = spec.focusable_keys;
    let is_stateless_noop = spec.is_stateless_noop;

    root.on_key_handler(KeyHandler::from_erased(move |state, ev: &KeyEvent, tx: &mut Tx| {
        if focusable_keys && handle_arrow_nav(&enabled_grid, ev, tx) {
            return true;
        }
        let Some(pad_key) = key_event_to_pad_key(ev, &sep) else {
            return false;
        };
        // Avoid double-firing Enter when a focused button handles Return itself.
        if pad_key == PadKey::Action && focusable_keys && tx.focused().is_some() {
            return false;
        }
        if !enabled_keys.contains(&pad_key) {
            return false;
        }
        if is_stateless_noop {
            tx.live_only();
            return true;
        }
        dispatch(state, pad_key, tx);
        true
    }))
}

fn collect_enabled_keys(grid: &[NavRow]) -> Vec<PadKey> {
    let mut out = Vec::with_capacity(16);
    for r in grid {
        for (k, _) in r.iter().flatten() {
            out.push(*k);
        }
    }
    out
}

fn handle_arrow_nav(
    grid: &[NavRow],
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo {
        return false;
    }
    let (dr, dc): (isize, isize) = match ev.key {
        Key::Left => (0, -1),
        Key::Right => (0, 1),
        Key::Up => (-1, 0),
        Key::Down => (1, 0),
        _ => return false,
    };
    let Some(focused) = tx.focused() else {
        return false;
    };
    let mut pos = None;
    for (ri, r) in grid.iter().enumerate() {
        for (ci, cell) in r.iter().enumerate() {
            if let Some((_, k)) = cell
                && k.as_str() == focused
            {
                pos = Some((ri as isize, ci as isize));
            }
        }
    }
    let Some((mut r, mut c)) = pos else {
        return false;
    };
    let rows = grid.len() as isize;
    for _ in 0..(rows * 4) {
        r += dr;
        c += dc;
        if r < 0 || r >= rows {
            return false;
        }
        let row_len = grid[r as usize].len() as isize;
        if row_len == 0 {
            continue;
        }
        if dr != 0 {
            let clamped = c.clamp(0, row_len - 1) as usize;
            if let Some((_, target)) = &grid[r as usize][clamped] {
                tx.focus(target.clone(), true);
                return true;
            }
            if let Some((_, target)) = grid[r as usize].iter().flatten().next() {
                tx.focus(target.clone(), true);
                return true;
            }
        } else {
            if c < 0 || c >= row_len {
                return false;
            }
            if let Some((_, target)) = &grid[r as usize][c as usize] {
                tx.focus(target.clone(), true);
                return true;
            }
        }
    }
    false
}

fn resolve_rows(spec: &RenderSpec) -> ResolvedRows {
    let mut utilities = [PadKey::Decimal; 3];
    let mut util_len = 0usize;
    if spec.show_decimal {
        utilities[util_len] = PadKey::Decimal;
        util_len += 1;
    }
    if spec.show_negative {
        utilities[util_len] = PadKey::Sign;
        util_len += 1;
    }
    if spec.show_clear {
        utilities[util_len] = PadKey::Clear;
        util_len += 1;
    }
    let utils = &utilities[..util_len];

    let mut extras: Vec<PadKey> = Vec::new();
    let mut bottom_left = None;
    let mut bottom_right = spec.show_backspace.then_some(PadKey::Backspace);
    let mut action_in_extra_row = false;

    if let Some(action) = &spec.action {
        match action.placement {
            PadActionPlacement::BottomLeft => {
                bottom_left = Some(PadKey::Action);
                extras.extend_from_slice(utils);
            }
            PadActionPlacement::BottomRight => {
                if let Some(bs) = bottom_right.take() {
                    bottom_left = Some(bs);
                    extras.extend_from_slice(utils);
                } else if let Some((&first, rest)) = utils.split_first() {
                    bottom_left = Some(first);
                    extras.extend_from_slice(rest);
                }
                bottom_right = Some(PadKey::Action);
            }
            PadActionPlacement::BottomRow => {
                let rest = if let Some((&first, rest)) = utils.split_first() {
                    bottom_left = Some(first);
                    rest
                } else {
                    &[]
                };
                extras.reserve(rest.len() + 1);
                extras.extend_from_slice(rest);
                extras.push(PadKey::Action);
                action_in_extra_row = true;
            }
            PadActionPlacement::Auto => {
                if let Some((&first, rest)) = utils.split_first() {
                    bottom_left = Some(first);
                    extras.reserve(rest.len() + 1);
                    extras.extend_from_slice(rest);
                    extras.push(PadKey::Action);
                    action_in_extra_row = true;
                } else {
                    bottom_left = Some(PadKey::Action);
                }
            }
        }
    } else if let Some((&first, rest)) = utils.split_first() {
        bottom_left = Some(first);
        extras.extend_from_slice(rest);
    }

    ResolvedRows { bottom_left, bottom_right, extra_row: extras, action_in_extra_row }
}

fn key_is_disabled(spec: &RenderSpec, key: PadKey) -> bool {
    if spec.pad_state == State::Disabled {
        return true;
    }
    if let Some(d) = key.as_digit()
        && spec.disabled_mask[usize::from(d)]
    {
        return true;
    }
    if spec.disabled_fn.as_ref().is_some_and(|f| f(key)) {
        return true;
    }
    spec.key_states.iter().rev().find(|(k, _)| *k == key).is_some_and(|(_, st)| *st == State::Disabled)
}

fn resolved_key_state(spec: &RenderSpec, key: PadKey, disabled: bool) -> State {
    if disabled {
        return State::Disabled;
    }
    if let Some((_, st)) = spec.key_states.iter().rev().find(|(k, _)| *k == key) {
        return *st;
    }
    spec.pad_state
}

struct PadMetrics {
    height: f32,
    radius: f32,
    digit_font: TextStyle,
    sub_font: TextStyle,
    action_font: TextStyle,
    icon_size: f32,
}

fn pad_metrics(
    k: &Kit,
    size: ControlSize,
    key_height: Option<f32>,
    radius: Option<f32>,
) -> PadMetrics {
    let (base_h, base_digit, base_sub, base_icon, default_r) = match size {
        ControlSize::Mini => (32.0, 14.0, 8.0, 14.0, k.radius.sm),
        ControlSize::Small => (38.0, 16.0, 9.0, 16.0, k.radius.md),
        ControlSize::Regular => (44.0, 18.0, 9.5, 18.0, k.radius.md),
        ControlSize::Large => (52.0, 21.0, 10.0, 20.0, k.radius.lg),
        ControlSize::ExtraLarge => (60.0, 24.0, 11.0, 22.0, k.radius.lg),
    };
    let height = key_height.filter(|h| h.is_finite() && *h > 0.0).unwrap_or_else(|| k.text_size(base_h));
    let digit_size = k.text_size(base_digit);
    let sub_size = k.text_size(base_sub);
    let digit_font = tabular(TextStyle {
        size: digit_size,
        line_height: digit_size * 1.15,
        weight: 500.0,
        ..k.ty.ui_medium
    });
    let sub_font = TextStyle {
        size: sub_size,
        line_height: sub_size * 1.15,
        tracking: 0.8,
        weight: 500.0,
        ..k.ty.small_medium
    };
    let action_font = k.text(k.ty.ui_medium);
    PadMetrics {
        height,
        radius: radius.filter(|r| r.is_finite() && *r >= 0.0).unwrap_or(default_r),
        digit_font,
        sub_font,
        action_font,
        icon_size: k.text_size(base_icon),
    }
}

fn tabular(t: TextStyle) -> TextStyle {
    if t.features.is_empty() { t.features("'tnum' 1") } else { t }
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

fn build_key(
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