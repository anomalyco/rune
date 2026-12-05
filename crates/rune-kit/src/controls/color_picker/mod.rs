//! `ColorPicker`: a saturation and brightness square, a hue strip, hex or Hex/RGB switcher fields,
//! suggested swatches, an eyedropper toggle, an optional footer slot, and localisable labels, all
//! working in [`Hsv`].

mod bind;
mod hsv;
mod input;
mod labels;
mod wiring;

use std::cell::Cell;
use std::f32::consts::FRAC_PI_2;
use std::rc::Rc;

use rune::{Color, El, Shadow, TextEdit, TextStyle, Tx, col, el, row, text};

use self::bind::{
    Bind, ChangeFn, Erased, InputsLensFn, LensFn, erase_inputs_lens, erase_lens, state,
    typed,
};
pub use self::hsv::Hsv;
use self::hsv::unit;
pub use self::input::{ColorFormat, ColorInputState};
pub use self::labels::ColorPickerLabel;
use self::labels::{LabelsFn, resolve};
use self::wiring::Wiring;
use crate::{
    Button, ButtonVariant, IconButton, IconButtonVariant, Kit, NumberField, NumberFieldState,
    State, TextInput, glyphs,
};

type ButtonFn = Box<dyn FnOnce(IconButton) -> IconButton>;
type EditFn = Box<dyn FnOnce(TextInput) -> TextInput>;

struct HexField {
    edit: TextEdit,
    lens: LensFn,
    bind_edit: EditFn,
}

struct InputsField {
    state: ColorInputState,
    lens: InputsLensFn,
}

/// A colour picker: drag or arrow through a square of every saturation (across) and brightness
/// (up) of the current hue, drag or step a hue strip under it, type a hex code (or toggle between
/// Hex and 8-bit RGB inputs via [`Self::inputs`]), press a suggested swatch, toggle an eyedropper
/// whose picking the app does itself, or append custom rows via [`Self::footer`].
///
/// Escape or a lost pointer during a drag puts back the colour it started from and notifies
/// [`Self::on_cancel`] without firing [`Self::on_commit`]. The hue strip restores the starting
/// hue exactly; the square restores saturation and brightness to 1/4095 (they share the drag's
/// one `f32` of scratch), so at a rounding edge the hex code can come back one step off.
///
/// The picker works in [`Hsv`] so that dragging through grays and black keeps the hue and
/// saturation the square shows. Live updates go to [`Self::on_change`]; completed interactions
/// (drag release, keyboard/assistive steps, swatch picks, and committed hex/RGB edits) also fire
/// [`Self::on_commit`].
///
/// For assistive technology the square is a slider whose number is the saturation and whose
/// value text names both saturation and brightness (Up and Down move the brightness), the
/// strip is a slider in degrees, the RGB channel fields are spinbuttons, and the swatches are a
/// radio group. Override any visible or accessible string with [`Self::labels`].
///
/// ```
/// # use rune::TextEdit;
/// # use rune_kit::{ColorPicker, Hsv, Kit};
/// struct App { accent: Hsv, accent_hex: TextEdit, picking: bool }
/// # let s = App { accent: Hsv::from_hex("#3366ff").unwrap(), accent_hex: TextEdit::new("#3366ff"), picking: false };
/// # let kit = Kit::neutral(true);
/// let suggested = ["#e5484d", "#30a46c", "#0090ff"].map(|c| Hsv::from_hex(c).unwrap());
/// let el = ColorPicker::new(s.accent)
///     .label("Accent color")
///     .size(240.0, 150.0)
///     .swatches(suggested)
///     .on_change(|s: &mut App, hsv, _tx| s.accent = hsv)
///     .on_commit(|s: &mut App, hsv, _tx| s.accent = hsv)
///     .hex_field(&s.accent_hex, |s: &mut App| &mut s.accent_hex)
///     .eyedropper(s.picking, |s: &mut App, _tx| s.picking = !s.picking)
///     .build(&kit);
/// # let _ = el;
/// ```
pub struct ColorPicker {
    hsv: Hsv,
    label: Option<String>,
    width: f32,
    height: f32,
    swatches: Vec<Hsv>,
    footer: Vec<El>,
    disabled: bool,
    change: Option<ChangeFn>,
    commit: Option<ChangeFn>,
    cancel: Option<ChangeFn>,
    hex: Option<HexField>,
    inputs: Option<InputsField>,
    eyedropper: Option<(bool, ButtonFn)>,
    labels: Option<LabelsFn>,
    bind: Option<Rc<dyn Bind>>,
}

/// One keyboard or assistive step of the square and strip: 1% saturation or brightness, 1°.
const STEP: f32 = 0.01;
const STRIP_H: f32 = 12.0;
const THUMB: f32 = 14.0;
const SWATCH: f32 = 20.0;
const ROW_H: f32 = 28.0;

impl ColorPicker {
    /// A picker showing `hsv`, 240 points wide with a 150 point square.
    pub fn new(hsv: Hsv) -> ColorPicker {
        ColorPicker {
            hsv,
            label: None,
            width: 240.0,
            height: 150.0,
            swatches: Vec::new(),
            footer: Vec::new(),
            disabled: false,
            change: None,
            commit: None,
            cancel: None,
            hex: None,
            inputs: None,
            eyedropper: None,
            labels: None,
            bind: None,
        }
    }

    /// The visible label over the picker, and the accessible name of its group.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Overrides the picker's built-in visible and accessible strings (square/hue names and
    /// formatted value text, hex/RGB channel and format labels, eyedropper name/tooltip, and
    /// suggested swatches label). Returning `None` or a blank string keeps the English default.
    pub fn labels(mut self, f: impl Fn(ColorPickerLabel) -> Option<String> + 'static) -> Self {
        self.labels = Some(Rc::new(f));
        self
    }

    /// The picker's width and the square's height, in points (at least 48 each).
    pub fn size(mut self, width: f32, height: f32) -> Self {
        let pts = |x: f32, d: f32| if x.is_finite() { x.max(48.0) } else { d };
        self.width = pts(width, 240.0);
        self.height = pts(height, 150.0);
        self
    }

    /// Suggested colours, drawn as a row of swatches (a radio group) under the tools row. The
    /// one whose code matches the current colour shows as chosen.
    pub fn swatches(mut self, swatches: impl IntoIterator<Item = Hsv>) -> Self {
        self.swatches = swatches.into_iter().collect();
        self
    }

    /// Appends a custom row beneath the picker's built-in rows (after the swatches, or after the
    /// tools row / hue strip when there are no swatches), matching [`crate::Sidebar::footer`].
    /// Call more than once to stack additional rows (such as HSL or alpha controls).
    pub fn footer(mut self, row_el: El) -> Self {
        self.footer.push(row_el);
        self
    }

    /// Dims the picker and strips its handlers.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Called with the new colour whenever the user changes it: on every drag move (the
    /// square's and strip's live values), each key step, a swatch press, and valid hex or RGB
    /// edits in [`Self::hex_field`] / [`Self::inputs`].
    pub fn on_change<S: 'static>(mut self, f: impl Fn(&mut S, Hsv, &mut Tx) + 'static) -> Self {
        self.change = Some(Rc::new(move |s: &mut Erased, hsv, tx: &mut Tx| f(state::<S>(s), hsv, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called once when the user commits a colour change: on pointer drag release (not on
    /// cancelled drags), each keyboard or assistive step/limit/set-value on the square or hue
    /// strip, a swatch press, and a committed hex or RGB edit (Return, blur after editing, or
    /// RGB channel stepping / assistive `SetValue`).
    ///
    /// [`Self::on_change`] still receives live updates (including the final drag release value,
    /// immediately before `on_commit`).
    pub fn on_commit<S: 'static>(mut self, f: impl Fn(&mut S, Hsv, &mut Tx) + 'static) -> Self {
        self.commit = Some(Rc::new(move |s: &mut Erased, hsv, tx: &mut Tx| f(state::<S>(s), hsv, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called when an active pointer drag on the square or hue strip is cancelled (Escape or a
    /// lost pointer), after restoring the starting colour through [`Self::on_change`] and syncing
    /// input fields. [`Self::on_commit`] is not called on cancel.
    pub fn on_cancel<S: 'static>(mut self, f: impl Fn(&mut S, Hsv, &mut Tx) + 'static) -> Self {
        self.cancel = Some(Rc::new(move |s: &mut Erased, hsv, tx: &mut Tx| f(state::<S>(s), hsv, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// A hex code field, editing `edit` through `lens`. A whole `#rgb` or `#rrggbb` code
    /// typed there changes the colour; Return (or blur when the text differs from the current
    /// canonical code) writes it back as `#rrggbb` and commits it, or puts back the current code
    /// if what was typed isn't one. The picker's own changes (square, strip, swatches) rewrite
    /// the field. When the app changes the colour itself (an eyedropper's pick, an undo), it
    /// calls [`ColorPicker::sync_hex`] so the field follows.
    ///
    /// For a built-in Hex / RGB switcher with full draft-tracked blur commits, use
    /// [`Self::inputs`]. Calling `hex_field` replaces any prior [`Self::inputs`].
    pub fn hex_field<S: 'static>(
        mut self,
        edit: &TextEdit,
        lens: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static,
    ) -> Self {
        let lens = Rc::new(lens);
        let typed_lens = Rc::clone(&lens);
        let bind_edit: EditFn = Box::new(move |t: TextInput| t.on_edit(move |s: &mut S| typed_lens(s)));
        self.hex = Some(HexField { edit: edit.clone(), lens: erase_lens::<S>(move |s| lens(s)), bind_edit });
        self.inputs = None;
        self.bind = Some(typed::<S>());
        self
    }

    /// A built-in Hex / RGB switcher row backed by [`ColorInputState`] through `lens`. Shows a
    /// compact toggle button beside either the `#rrggbb` hex field or three integer `0..=255`
    /// sRGB channel spinbuttons (`R`, `G`, `B`), keeping both representations synchronized on
    /// every edit and picker gesture.
    ///
    /// When the app changes the colour itself (an eyedropper's pick, an undo), call
    /// [`ColorInputState::sync`] (or [`ColorPicker::sync_inputs`]). Calling `inputs` replaces
    /// any prior [`Self::hex_field`].
    pub fn inputs<S: 'static>(
        mut self,
        input_state: &ColorInputState,
        lens: impl for<'a> Fn(&'a mut S) -> &'a mut ColorInputState + 'static,
    ) -> Self {
        self.inputs = Some(InputsField {
            state: input_state.clone(),
            lens: erase_inputs_lens::<S>(lens),
        });
        self.hex = None;
        self.bind = Some(typed::<S>());
        self
    }

    /// An eyedropper toggle button beside the value fields, shown pressed while `active`. `f`
    /// runs on its press: the app decides what picking means (a press on an image or a canvas it
    /// draws), sets the colour it picks in its own state, and calls [`ColorPicker::sync_hex`] or
    /// [`ColorPicker::sync_inputs`] if it has value fields.
    pub fn eyedropper<S: 'static>(mut self, active: bool, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.eyedropper = Some((active, Box::new(move |b: IconButton| b.on_press_tx(f))));
        self
    }

    /// Writes `hsv`'s `#rrggbb` code into a hex field's `edit`, unless it already holds a code
    /// for that colour (so a typed `#abc` stays as typed).
    pub fn sync_hex(edit: &mut TextEdit, hsv: Hsv) {
        input::sync_hex(edit, hsv);
    }

    /// Writes `hsv`'s 8-bit sRGB channels (`0..=255`) into `rgb`, skipping channels whose
    /// accepted value and text already match cleanly.
    pub fn sync_rgb(rgb: &mut [NumberFieldState; 3], hsv: Hsv) {
        input::sync_rgb(rgb, hsv);
    }

    /// Syncs both the hex buffer and RGB channel states inside `input_state` to `hsv`.
    pub fn sync_inputs(input_state: &mut ColorInputState, hsv: Hsv) {
        input_state.sync(hsv);
    }

    /// Builds the picker with the kit's tokens.
    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let (w, h) = (self.width, self.height);
        let hsv = Hsv { h: clamp_hue(self.hsv.h), s: unit(self.hsv.s), v: unit(self.hsv.v) };
        let labels = self.labels.as_ref();
        let live = self.bind.as_ref().filter(|_| !self.disabled).map(|b| Wiring {
            bind: Rc::clone(b),
            live: Rc::new(Cell::new(hsv)),
            change: self.change.clone(),
            commit: self.commit.clone(),
            cancel: self.cancel.clone(),
            lens: self.hex.as_ref().map(|x| Rc::clone(&x.lens)),
            inputs_lens: self.inputs.as_ref().map(|x| Rc::clone(&x.lens)),
        });

        let thumb = |key: &str, x: f32, y: f32| {
            el().key(key.to_owned())
                .size(THUMB, THUMB)
                .absolute(x - THUMB * 0.5, y - THUMB * 0.5)
                .radius(THUMB * 0.5)
                .fill(hsv.to_color())
                .border(2.0, Color::WHITE)
                .box_shadow(Shadow { blur: 2.0, color: Color::BLACK.alpha(0.45), ..Shadow::default() })
                .a11y_hidden()
        };
        let layer =
            |key: &str| el().key(key.to_owned()).size(w, h).absolute(0.0, 0.0).radius(k.radius.sm).a11y_hidden();
        let pure = Hsv { h: hsv.h, s: 1.0, v: 1.0 }.to_color();
        let (sat_pct, val_pct) = (pct(hsv.s), pct(hsv.v));
        let mut square = el()
            .key("square")
            .role("slider")
            .label(resolve(labels, ColorPickerLabel::Square))
            .range_value(f64::from(sat_pct), 0.0, 100.0)
            .range_step(1.0)
            .a11y_value(resolve(
                labels,
                ColorPickerLabel::SquareValue { saturation: sat_pct, brightness: val_pct },
            ))
            .size(w, h)
            .radius(k.radius.sm)
            .fill(pure)
            .child(layer("whites").linear_gradient(FRAC_PI_2, [(0.0, Color::WHITE), (1.0, Color::WHITE.alpha(0.0))]))
            .child(layer("blacks").gradient(Color::BLACK.alpha(0.0), Color::BLACK))
            .child(thumb("square-thumb", hsv.s * w, (1.0 - hsv.v) * h));
        square = k.focus_ring(square, 2.0, 2.0);

        let hue_stops: Vec<(f32, Color)> =
            (0..=6).map(|i| (i as f32 / 6.0, Hsv { h: i as f32 * 60.0, s: 1.0, v: 1.0 }.to_color())).collect();
        let degrees = hue_deg(hsv.h);
        let mut hue = el()
            .key("hue")
            .role("slider")
            .label(resolve(labels, ColorPickerLabel::Hue))
            .range_value(f64::from(degrees), 0.0, 360.0)
            .range_step(1.0)
            .a11y_value(resolve(labels, ColorPickerLabel::HueValue { degrees }))
            .size(w, STRIP_H)
            .radius(STRIP_H * 0.5)
            .linear_gradient(FRAC_PI_2, hue_stops)
            .child(thumb("hue-thumb", hsv.h / 360.0 * w, STRIP_H * 0.5).fill(pure));
        hue = k.focus_ring(hue, 2.0, 2.0);

        if let Some(wire) = &live {
            square = wire.square(square);
            hue = wire.hue(hue);
        } else {
            square = square.focusable(!self.disabled).disabled(self.disabled);
            hue = hue.focusable(!self.disabled).disabled(self.disabled);
        }

        let mut root = col().role("group").gap(10.0).w(w).items_start();
        if let Some(l) = &self.label {
            root = root.label(l.clone()).child(
                text(l.clone())
                    .key("label")
                    .font(TextStyle { line_height: 16.0, ..k.ty.small })
                    .color(if self.disabled { c.text_muted } else { c.text_base })
                    .a11y_hidden(),
            );
        }
        root = root.child(square).child(el().key("hue-pad").w(w).py((THUMB - STRIP_H) * 0.5).child(hue));

        if let Some(tools) = build_tools(
            k,
            w,
            hsv,
            self.disabled,
            labels,
            live.as_ref(),
            self.inputs,
            self.hex,
            self.eyedropper,
        ) {
            root = root.child(tools);
        }

        if !self.swatches.is_empty() {
            let n = self.swatches.len();
            let current = hsv.hex();
            let mut group = row()
                .key("swatches")
                .role("radiogroup")
                .label(resolve(labels, ColorPickerLabel::Swatches))
                .focus_group()
                .gap(6.0)
                .w(w)
                .flex_wrap();
            for (i, sw) in self.swatches.into_iter().enumerate() {
                let code = sw.hex();
                let chosen = code == current;
                let mut e = el()
                    .key(format!("swatch{i}"))
                    .role("radio")
                    .label(code)
                    .size(SWATCH, SWATCH)
                    .radius(k.radius.sm)
                    .fill(sw.to_color())
                    .border(1.0, c.border_weak)
                    .position_in_set(i + 1, n)
                    .focusable(!self.disabled)
                    .focus_selected(chosen)
                    .checked(chosen)
                    .disabled(self.disabled);
                if chosen {
                    e = e.outline(2.0, 2.0, c.border_strong);
                }
                e = k.focus_ring(e, 2.0, 2.0);
                if let Some(wire) = &live {
                    e = wire.swatch(e, sw.keep_hue(hsv));
                }
                group = group.child(e);
            }
            root = root.child(group);
        }

        if !self.footer.is_empty() {
            root = root.child(col().key("footer").w(w).gap(8.0).items_start().children(self.footer));
        }

        k.disabled_dim(root.disabled(self.disabled), self.disabled)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_tools(
    k: &Kit,
    w: f32,
    hsv: Hsv,
    disabled: bool,
    labels: Option<&LabelsFn>,
    live: Option<&Wiring>,
    inputs: Option<InputsField>,
    hex: Option<HexField>,
    eyedropper: Option<(bool, ButtonFn)>,
) -> Option<El> {
    if inputs.is_none() && hex.is_none() && eyedropper.is_none() {
        return None;
    }
    let c = &k.c;
    let preview = el()
        .key("preview")
        .size(ROW_H, ROW_H)
        .radius(k.radius.sm)
        .fill(hsv.to_color())
        .border(1.0, c.border_weak)
        .a11y_hidden();

    let mut tools = if let Some(inputs) = inputs {
        let mut r = row().key("tools").w(w).gap(6.0).items_start().child(preview);
        let current_fmt = inputs.state.format();
        match current_fmt {
            ColorFormat::Hex => {
                let mut field = TextInput::new(inputs.state.hex())
                    .label(resolve(labels, ColorPickerLabel::Hex))
                    .placeholder(resolve(labels, ColorPickerLabel::HexPlaceholder))
                    .height(ROW_H)
                    .width(None)
                    .disabled(disabled);
                if let Some(wire) = live {
                    field = wire.inputs_hex(field, Rc::clone(&inputs.lens));
                }
                r = r.child(field.build(k).key("hex").grow(1.0).min_w(0.0));
            }
            ColorFormat::Rgb => {
                let channels = [
                    (0, "rgb-r", "rgb-r-field", "rgb-r-label", ColorPickerLabel::Red, ColorPickerLabel::RedShort),
                    (1, "rgb-g", "rgb-g-field", "rgb-g-label", ColorPickerLabel::Green, ColorPickerLabel::GreenShort),
                    (2, "rgb-b", "rgb-b-field", "rgb-b-label", ColorPickerLabel::Blue, ColorPickerLabel::BlueShort),
                ];
                let mut rgb_row = row().key("rgb").grow(1.0).min_w(0.0).gap(4.0).items_start();
                for (idx, col_key, field_key, lbl_key, name_lbl, short_lbl) in channels {
                    let mut nf = NumberField::new(&inputs.state.rgb()[idx])
                        .label(resolve(labels, name_lbl))
                        .range(0.0..=255.0)
                        .step(1.0)
                        .page_step(10.0)
                        .integer()
                        .allow_empty(false)
                        .height(ROW_H)
                        .width(None)
                        .disabled(disabled);
                    if let Some(wire) = live {
                        nf = wire.rgb_channel(nf, Rc::clone(&inputs.lens), idx);
                    }
                    let caption = text(resolve(labels, short_lbl))
                        .key(lbl_key)
                        .font(TextStyle { line_height: 12.0, ..k.ty.small })
                        .color(if disabled { c.text_faint } else { c.text_muted })
                        .a11y_hidden();
                    rgb_row = rgb_row.child(
                        col()
                            .key(col_key)
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(2.0)
                            .items_center()
                            .child(nf.build(k).key(field_key))
                            .child(caption),
                    );
                }
                r = r.child(rgb_row);
            }
        }
        let next_fmt = current_fmt.toggle();
        let visible_fmt = resolve(labels, ColorPickerLabel::Format(current_fmt));
        let switch_fmt = resolve(labels, ColorPickerLabel::SwitchFormat(next_fmt));
        let switch_tip = switch_fmt.clone();
        let fmt_font = k.ty.small_medium;
        let mut toggle = Button::new(switch_fmt)
            .variant(ButtonVariant::Ghost)
            .control_size(crate::ControlSize::Large)
            .label_with(move |_font, ink| text(visible_fmt).key("format-text").font(fmt_font).color(ink))
            .disabled(disabled);
        if let Some(wire) = live {
            toggle = wire.format_toggle(toggle, Rc::clone(&inputs.lens));
        }
        r.child(toggle.build(k).key("format").px(6.0).h(ROW_H).help(switch_tip))
    } else {
        let mut r = row().key("tools").w(w).h(ROW_H).gap(8.0).center_y().child(preview);
        let button_w = if eyedropper.is_some() { ROW_H + 8.0 } else { 0.0 };
        if let Some(hex) = hex {
            let mut field = TextInput::new(&hex.edit)
                .label(resolve(labels, ColorPickerLabel::Hex))
                .placeholder(resolve(labels, ColorPickerLabel::HexPlaceholder))
                .height(ROW_H)
                .width(Some((w - ROW_H - 8.0 - button_w).max(48.0)))
                .disabled(disabled);
            if let Some(wire) = live {
                field = (hex.bind_edit)(field);
                field = wire.hex(field, Rc::clone(&hex.lens));
            }
            r = r.child(field.build(k).key("hex"));
        }
        r
    };

    if let Some((active, bind_press)) = eyedropper {
        let mut b = IconButton::new(&glyphs::EYEDROPPER)
            .variant(IconButtonVariant::Ghost)
            .control_size(crate::ControlSize::Large)
            .label(resolve(labels, ColorPickerLabel::Eyedropper))
            .help(resolve(labels, ColorPickerLabel::EyedropperHelp));
        if active && !disabled {
            b = b.state(State::Pressed);
        }
        b = b.disabled(disabled);
        if !disabled {
            b = bind_press(b);
        }
        tools = tools.child(b.build(k).key("eyedropper").checked(active));
    }

    Some(tools)
}

fn clamp_hue(h: f32) -> f32 {
    if h.is_nan() { 0.0 } else { h.clamp(0.0, 360.0) }
}

fn pct(x: f32) -> u8 {
    (unit(x) * 100.0).round() as u8
}

fn hue_deg(h: f32) -> u16 {
    clamp_hue(h).round() as u16
}

/// Rounds to the keyboard's 1% grid.
fn snap(x: f32) -> f32 {
    unit((x / STEP).round() * STEP)
}

/// A drag's starting saturation and value in its one `f32` of scratch: 12 bits each, an
/// integer under 2^24 so it is exact.
fn pack(s: f32, v: f32) -> f32 {
    let q = |x: f32| (unit(x) * 4095.0).round();
    q(s) * 4096.0 + q(v)
}

fn unpack(data: f32) -> (f32, f32) {
    let n = data.max(0.0) as u32;
    ((n / 4096) as f32 / 4095.0, (n % 4096) as f32 / 4095.0)
}

#[cfg(test)]
mod tests;
