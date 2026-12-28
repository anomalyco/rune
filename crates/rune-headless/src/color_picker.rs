//! Headless colour-picker primitives: [`Hsv`] / [`Hsva`] colour conversions (sRGB, 8-bit sRGB,
//! `#rgb`/`#rgba`/`#rrggbb`/`#rrggbbaa`, linear [`Color`](rune::Color)), localisable
//! [`ColorPickerLabel`]s, [`HexDraft`] commit tracking, 2D plane + 1D hue + 1D alpha
//! drag/keyboard math, and the [`ColorPicker`] WAI-ARIA & handler wiring primitive. Zero visual
//! chrome or tokens.

use std::cell::Cell;
use std::rc::Rc;

use rune::machine::Effects;
use rune::{
    BoolHandler, Drag, DragHandler, El, Key, KeyEvent, KeyHandler, Phase, StateAccess, StepHandler,
    TextEdit, Tx, TxHandler, ValueHandler,
};

mod hsv;

pub use hsv::{
    COLOR_STEP, Hsv, Hsva, clamp_channel_u8, clamp_hue, clamp_unit, hue_degrees, pack_sv,
    percent_u8, snap_unit, unpack_sv,
};

/// Active value input format shown by a colour picker's input switcher.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ColorFormat {
    /// A single `#rrggbb` hexadecimal input field (default).
    #[default]
    Hex,
    /// Three integer 8-bit sRGB channel fields (`0..=255`) for red, green, and blue.
    Rgb,
}

impl ColorFormat {
    /// Returns the other format (`Hex` ↔ `Rgb`).
    pub fn toggle(self) -> Self {
        match self {
            Self::Hex => Self::Rgb,
            Self::Rgb => Self::Hex,
        }
    }
}

/// Localisable visible and accessible strings for a colour picker.
///
/// Returning `None` or a blank string from a label closure falls back to the English default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ColorPickerLabel {
    /// Saturation/brightness plane slider name (`"Saturation and brightness"`).
    Square,
    /// Saturation/brightness plane value text (`"Saturation {saturation}%, brightness {brightness}%"`).
    SquareValue { saturation: u8, brightness: u8 },
    /// Hue strip slider name (`"Hue"`).
    Hue,
    /// Hue strip value text (`"{degrees}°"`).
    HueValue { degrees: u16 },
    /// Alpha strip slider name (`"Alpha"`).
    Alpha,
    /// Alpha strip value text (`"{alpha}%"`).
    AlphaValue { alpha: u8 },
    /// Hex input accessible name (`"Hex"`).
    Hex,
    /// Hex input placeholder (`"#rrggbb"`).
    HexPlaceholder,
    /// Visible format label on the Hex / RGB switcher button (`"Hex"`, `"RGB"`).
    Format(ColorFormat),
    /// Accessible name and tooltip for switching to the given format (`"Switch to Hex"` / `"Switch to RGB"`).
    SwitchFormat(ColorFormat),
    /// Red channel accessible name (`"Red"`).
    Red,
    /// Green channel accessible name (`"Green"`).
    Green,
    /// Blue channel accessible name (`"Blue"`).
    Blue,
    /// Compact red caption (`"R"`).
    RedShort,
    /// Compact green caption (`"G"`).
    GreenShort,
    /// Compact blue caption (`"B"`).
    BlueShort,
    /// Eyedropper toggle accessible name (`"Eyedropper"`).
    Eyedropper,
    /// Eyedropper toggle tooltip (`"Pick a color"`).
    EyedropperHelp,
    /// Suggested swatches radio group accessible name (`"Suggested colors"`).
    Swatches,
}

/// Shared label-override closure type for [`ColorPicker`].
pub type ColorLabelsFn = Rc<dyn Fn(ColorPickerLabel) -> Option<String>>;

/// Default English string for `label`.
pub fn default_label(label: ColorPickerLabel) -> String {
    match label {
        ColorPickerLabel::Square => "Saturation and brightness".into(),
        ColorPickerLabel::SquareValue { saturation, brightness } => {
            format!("Saturation {saturation}%, brightness {brightness}%")
        }
        ColorPickerLabel::Hue => "Hue".into(),
        ColorPickerLabel::HueValue { degrees } => format!("{degrees}°"),
        ColorPickerLabel::Alpha => "Alpha".into(),
        ColorPickerLabel::AlphaValue { alpha } => format!("{alpha}%"),
        ColorPickerLabel::Hex => "Hex".into(),
        ColorPickerLabel::HexPlaceholder => "#rrggbb".into(),
        ColorPickerLabel::Format(ColorFormat::Hex) => "Hex".into(),
        ColorPickerLabel::Format(ColorFormat::Rgb) => "RGB".into(),
        ColorPickerLabel::SwitchFormat(ColorFormat::Hex) => "Switch to Hex".into(),
        ColorPickerLabel::SwitchFormat(ColorFormat::Rgb) => "Switch to RGB".into(),
        ColorPickerLabel::Red => "Red".into(),
        ColorPickerLabel::Green => "Green".into(),
        ColorPickerLabel::Blue => "Blue".into(),
        ColorPickerLabel::RedShort => "R".into(),
        ColorPickerLabel::GreenShort => "G".into(),
        ColorPickerLabel::BlueShort => "B".into(),
        ColorPickerLabel::Eyedropper => "Eyedropper".into(),
        ColorPickerLabel::EyedropperHelp => "Pick a color".into(),
        ColorPickerLabel::Swatches => "Suggested colors".into(),
    }
}

/// Resolves `label` through `namer`, falling back to [`default_label`] on `None` or blank text.
pub fn resolve_label(namer: Option<&ColorLabelsFn>, label: ColorPickerLabel) -> String {
    namer.and_then(|f| f(label)).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| default_label(label))
}

/// Tracks whether a hex text buffer has been edited since it last synced or committed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HexDraft {
    #[default]
    Synced,
    Editing,
}

/// Events accepted by [`step_hex`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HexEvent {
    Edited,
    CommitAsked { force: bool },
    Settled,
}

/// Side effects emitted by [`step_hex`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HexEffect {
    Commit,
}

/// Advances a [`HexDraft`] machine for hex-field submit/blur commit deduplication.
pub fn step_hex(state: &mut HexDraft, event: HexEvent) -> Effects<HexEffect> {
    match event {
        HexEvent::Edited => {
            *state = HexDraft::Editing;
            Effects::none()
        }
        HexEvent::CommitAsked { force } if force || *state == HexDraft::Editing => Effects::one(HexEffect::Commit),
        HexEvent::CommitAsked { .. } => Effects::none(),
        HexEvent::Settled => {
            *state = HexDraft::Synced;
            Effects::none()
        }
    }
}

/// Writes `hsv`'s `#rrggbb` code into `edit` unless it already holds an equivalent code (e.g. `#abc`).
pub fn sync_hex(edit: &mut TextEdit, hsv: Hsv) {
    if Hsv::from_hex(&edit.text).map(Hsv::hex) != Some(hsv.hex()) {
        edit.replace_text(hsv.hex());
    }
}

/// Lifecycle phase of a colour-picker emission.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorOutcome {
    /// In-flight pointer drag down or move.
    Live,
    /// Completed interaction: drag release, keyboard/assistive step, or swatch pick.
    Commit,
    /// Drag cancelled via Escape or lost pointer (value restored to drag start).
    Cancel,
}

/// Saturation/brightness at `drag`'s pointer position, keeping `base.h`.
pub fn plane_at(drag: &Drag, base: Hsv) -> Hsv {
    Hsv {
        s: if drag.w > 0.0 { clamp_unit(drag.x / drag.w) } else { 0.0 },
        v: if drag.h > 0.0 { 1.0 - clamp_unit(drag.y / drag.h) } else { 0.0 },
        ..base
    }
}

/// Steps a 2D saturation/brightness plane drag, saving starting `(s, v)` in `drag.data`.
pub fn step_plane_drag(drag: &mut Drag, base: Hsv) -> (Hsv, ColorOutcome) {
    match drag.phase {
        Phase::Down => { drag.data = pack_sv(base.s, base.v); (plane_at(drag, base), ColorOutcome::Live) }
        Phase::Move => (plane_at(drag, base), ColorOutcome::Live),
        Phase::Up if drag.cancelled() => { let (s, v) = unpack_sv(drag.data); (Hsv { s, v, ..base }, ColorOutcome::Cancel) }
        Phase::Up => (plane_at(drag, base), ColorOutcome::Commit),
    }
}

fn sanitize_inset(inset: f32) -> f32 {
    if inset.is_finite() { inset.max(0.0) } else { 0.0 }
}

fn sanitize_step(step: f32, default: f32, max: f32) -> f32 {
    if step.is_finite() && step > 0.0 { step.min(max) } else { default }
}

fn track_unit(drag: &Drag, inset: f32) -> f32 {
    let inset = sanitize_inset(inset);
    let span = drag.w - 2.0 * inset;
    if drag.w.is_finite() && span > 0.0 { clamp_unit((drag.x - inset) / span) } else { 0.0 }
}

fn apply_unit_delta(cur: f32, delta: f32) -> f32 {
    let next = cur + delta;
    let scaled = delta / COLOR_STEP;
    if (scaled - scaled.round()).abs() < 1e-4 { snap_unit(next) } else { clamp_unit(next) }
}

fn apply_hue_delta(cur_h: f32, delta: f32) -> f32 {
    let base = if (delta - delta.round()).abs() < 1e-4 { cur_h.round() } else { cur_h };
    clamp_hue(base + delta)
}

fn step_delta(delta: i32, fine: f32, shift: f32) -> f32 {
    match delta {
        10 => shift,
        -10 => -shift,
        d => d as f32 * fine,
    }
}

/// Handles 2D plane keyboard navigation (`Left`/`Right` saturation, `Up`/`Down` brightness,
/// `Shift` or `PageUp`/`PageDown` for 10% steps). Returns `None` if unhandled or `Cmd`/`Ctrl`/`Alt`.
pub fn step_plane_key(ev: &KeyEvent, cur: Hsv) -> Option<Hsv> {
    step_plane_key_with(ev, cur, COLOR_STEP, COLOR_STEP * 10.0)
}

/// Like [`step_plane_key`], with configurable `step` and `shift_step` (`Shift` + arrow and
/// `PageUp`/`PageDown`) sizes in `0.0..=1.0`. Non-finite or non-positive values use defaults.
pub fn step_plane_key_with(ev: &KeyEvent, cur: Hsv, step: f32, shift_step: f32) -> Option<Hsv> {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
        return None;
    }
    let fine = sanitize_step(step, COLOR_STEP, 1.0);
    let coarse = sanitize_step(shift_step, COLOR_STEP * 10.0, 1.0);
    let active = if ev.mods.shift { coarse } else { fine };
    let (ds, dv) = match ev.key {
        Key::Left => (-active, 0.0),
        Key::Right => (active, 0.0),
        Key::Up => (0.0, active),
        Key::Down => (0.0, -active),
        Key::PageUp => (0.0, coarse),
        Key::PageDown => (0.0, -coarse),
        _ => return None,
    };
    Some(Hsv {
        s: if ds != 0.0 { apply_unit_delta(cur.s, ds) } else { clamp_unit(cur.s) },
        v: if dv != 0.0 { apply_unit_delta(cur.v, dv) } else { clamp_unit(cur.v) },
        ..cur
    })
}

/// Steps saturation by `delta` 1% increments.
pub fn step_plane_saturation(cur: Hsv, delta: i32) -> Hsv {
    Hsv { s: snap_unit(cur.s + delta as f32 * COLOR_STEP), ..cur }
}
/// Sets saturation to `1.0` (`max = true`) or `0.0` (`max = false`).
pub fn plane_saturation_limit(cur: Hsv, max: bool) -> Hsv { Hsv { s: if max { 1.0 } else { 0.0 }, ..cur } }
/// Sets saturation from an assistive percentage in `0.0..=100.0`.
pub fn plane_saturation_percent(cur: Hsv, percent: f64) -> Hsv { Hsv { s: clamp_unit(percent as f32 / 100.0), ..cur } }

/// Hue at `drag`'s horizontal pointer position, keeping `base.s` and `base.v`.
pub fn hue_at(drag: &Drag, base: Hsv) -> Hsv { hue_at_inset(drag, base, 0.0) }

/// Like [`hue_at`], mapping across `[inset, drag.w - inset]` so a thumb kept inside the track ends
/// aligns with the pointer (typically `inset = thumb_diameter / 2.0`).
pub fn hue_at_inset(drag: &Drag, base: Hsv, inset: f32) -> Hsv {
    Hsv { h: track_unit(drag, inset) * 360.0, ..base }
}

/// Steps a 1D hue strip drag, saving starting hue in `drag.data`.
pub fn step_hue_drag(drag: &mut Drag, base: Hsv) -> (Hsv, ColorOutcome) {
    step_hue_drag_inset(drag, base, 0.0)
}

/// Like [`step_hue_drag`], with a per-end horizontal `inset` in points.
pub fn step_hue_drag_inset(drag: &mut Drag, base: Hsv, inset: f32) -> (Hsv, ColorOutcome) {
    match drag.phase {
        Phase::Down => { drag.data = base.h; (hue_at_inset(drag, base, inset), ColorOutcome::Live) }
        Phase::Move => (hue_at_inset(drag, base, inset), ColorOutcome::Live),
        Phase::Up if drag.cancelled() => (Hsv { h: drag.data, ..base }, ColorOutcome::Cancel),
        Phase::Up => (hue_at_inset(drag, base, inset), ColorOutcome::Commit),
    }
}

/// Handles 1D hue keyboard navigation with configurable `step` and `shift_step` (in degrees,
/// `0.0..=360.0`). Non-finite or non-positive values fall back to `1.0` and `10.0`.
pub fn step_hue_key_with(ev: &KeyEvent, cur: Hsv, step: f32, shift_step: f32) -> Option<Hsv> {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
        return None;
    }
    let fine = sanitize_step(step, 1.0, 360.0);
    let coarse = sanitize_step(shift_step, 10.0, 360.0);
    let active = if ev.mods.shift { coarse } else { fine };
    let h = match ev.key {
        Key::Left | Key::Down => apply_hue_delta(cur.h, -active),
        Key::Right | Key::Up => apply_hue_delta(cur.h, active),
        Key::PageUp => apply_hue_delta(cur.h, coarse),
        Key::PageDown => apply_hue_delta(cur.h, -coarse),
        Key::Home => 0.0,
        Key::End => 360.0,
        _ => return None,
    };
    Some(Hsv { h, ..cur })
}

/// Steps hue by `delta` whole degrees, clamped to `0.0..=360.0`.
pub fn step_hue(cur: Hsv, delta: i32) -> Hsv { Hsv { h: clamp_hue(cur.h.round() + delta as f32), ..cur } }
/// Sets hue to `360.0` (`max = true`) or `0.0` (`max = false`).
pub fn hue_limit(cur: Hsv, max: bool) -> Hsv { Hsv { h: if max { 360.0 } else { 0.0 }, ..cur } }
/// Sets hue to `degrees`, clamped to `0.0..=360.0`.
pub fn hue_set(cur: Hsv, degrees: f64) -> Hsv { Hsv { h: clamp_hue(degrees as f32), ..cur } }

/// Straight alpha (`0.0..=1.0`) at `drag`'s horizontal pointer position.
pub fn alpha_at(drag: &Drag) -> f32 { alpha_at_inset(drag, 0.0) }

/// Like [`alpha_at`], mapping across `[inset, drag.w - inset]` so a thumb kept inside the track
/// ends aligns with the pointer (typically `inset = thumb_diameter / 2.0`).
pub fn alpha_at_inset(drag: &Drag, inset: f32) -> f32 { track_unit(drag, inset) }

/// Steps a 1D alpha strip drag, saving starting alpha in `drag.data`.
pub fn step_alpha_drag(drag: &mut Drag, base_alpha: f32) -> (f32, ColorOutcome) {
    step_alpha_drag_inset(drag, base_alpha, 0.0)
}

/// Like [`step_alpha_drag`], with a per-end horizontal `inset` in points.
pub fn step_alpha_drag_inset(drag: &mut Drag, base_alpha: f32, inset: f32) -> (f32, ColorOutcome) {
    match drag.phase {
        Phase::Down => { drag.data = clamp_unit(base_alpha); (alpha_at_inset(drag, inset), ColorOutcome::Live) }
        Phase::Move => (alpha_at_inset(drag, inset), ColorOutcome::Live),
        Phase::Up if drag.cancelled() => (clamp_unit(drag.data), ColorOutcome::Cancel),
        Phase::Up => (alpha_at_inset(drag, inset), ColorOutcome::Commit),
    }
}

/// Handles 1D alpha keyboard navigation (`Left`/`Down` -1%, `Right`/`Up` +1%, `Shift` or
/// `PageUp`/`PageDown` for 10%, `Home` 0%, `End` 100%).
pub fn step_alpha_key(ev: &KeyEvent, cur_alpha: f32) -> Option<f32> {
    step_alpha_key_with(ev, cur_alpha, COLOR_STEP, COLOR_STEP * 10.0)
}

/// Like [`step_alpha_key`], with configurable `step` and `shift_step` sizes in `0.0..=1.0`.
/// Non-finite or non-positive values fall back to `0.01` and `0.10`.
pub fn step_alpha_key_with(ev: &KeyEvent, cur_alpha: f32, step: f32, shift_step: f32) -> Option<f32> {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
        return None;
    }
    let fine = sanitize_step(step, COLOR_STEP, 1.0);
    let coarse = sanitize_step(shift_step, COLOR_STEP * 10.0, 1.0);
    let active = if ev.mods.shift { coarse } else { fine };
    match ev.key {
        Key::Left | Key::Down => Some(apply_unit_delta(cur_alpha, -active)),
        Key::Right | Key::Up => Some(apply_unit_delta(cur_alpha, active)),
        Key::PageUp => Some(apply_unit_delta(cur_alpha, coarse)),
        Key::PageDown => Some(apply_unit_delta(cur_alpha, -coarse)),
        Key::Home => Some(0.0),
        Key::End => Some(1.0),
        _ => None,
    }
}

/// Steps alpha by `delta` 1% increments.
pub fn step_alpha(cur_alpha: f32, delta: i32) -> f32 { snap_unit(cur_alpha + delta as f32 * COLOR_STEP) }
/// Returns `1.0` (`max = true`) or `0.0` (`max = false`).
pub fn alpha_limit(max: bool) -> f32 { if max { 1.0 } else { 0.0 } }
/// Converts an assistive alpha percentage (`0.0..=100.0`) to `0.0..=1.0`.
pub fn alpha_percent(percent: f64) -> f32 { clamp_unit(percent as f32 / 100.0) }

type ValueCb<T> = crate::Notify<T>;
type EventCb<T> = Rc<dyn Fn(StateAccess<'_>, T, ColorOutcome, &mut Tx)>;

struct SliderOps<T> {
    inset: f32,
    fine: f32,
    shift: f32,
    range_step: f64,
    drag: fn(&mut Drag, T, f32) -> (T, ColorOutcome),
    key: fn(&KeyEvent, T, f32, f32) -> Option<T>,
    step: fn(T, i32, f32, f32) -> T,
    limit: fn(T, bool) -> T,
    set: fn(T, f64) -> T,
}

struct ChannelCbs<T> {
    event: Option<EventCb<T>>,
    change: Option<ValueCb<T>>,
    commit: Option<ValueCb<T>>,
    cancel: Option<ValueCb<T>>,
}

impl<T> Default for ChannelCbs<T> {
    fn default() -> Self { Self { event: None, change: None, commit: None, cancel: None } }
}

impl<T: Copy + 'static> ChannelCbs<T> {
    fn has_any(&self) -> bool {
        self.event.is_some() || self.change.is_some() || self.commit.is_some() || self.cancel.is_some()
    }

    fn emitter(&self, live: &Rc<Cell<T>>) -> EventCb<T> {
        let (live, event, change, commit, cancel) = (
            Rc::clone(live),
            self.event.clone(),
            self.change.clone(),
            self.commit.clone(),
            self.cancel.clone(),
        );
        Rc::new(move |mut s, val, outcome, tx| {
            live.set(val);
            if let Some(f) = &event {
                f(s.reborrow(), val, outcome, tx);
            }
            if let Some(f) = &change {
                f(s.reborrow(), val, tx);
            }
            match outcome {
                ColorOutcome::Live => {}
                ColorOutcome::Commit => {
                    if let Some(f) = &commit {
                        f(s.reborrow(), val, tx);
                    }
                }
                ColorOutcome::Cancel => {
                    if let Some(f) = &cancel {
                        f(s.reborrow(), val, tx);
                    }
                }
            }
        })
    }
}

/// Headless colour-picker wiring primitive: attaches WAI-ARIA slider/radiogroup/group semantics,
/// pointer drag with cancel restoration, keyboard stepping, and assistive
/// `Increment`/`Decrement`/`SetValue` handlers to caller-supplied visual elements for the 2D
/// saturation/brightness plane, hue strip, alpha strip, and swatches.
pub struct ColorPicker {
    hsv: Hsv,
    alpha: f32,
    live_hsv: Rc<Cell<Hsv>>,
    live_alpha: Rc<Cell<f32>>,
    disabled: bool,
    track_inset: f32,
    plane_steps: (f32, f32),
    hue_steps: (f32, f32),
    alpha_steps: (f32, f32),
    labels: Option<ColorLabelsFn>,
    hsv_cbs: ChannelCbs<Hsv>,
    alpha_cbs: ChannelCbs<f32>,
    hold: Option<ValueCb<bool>>,
}

impl ColorPicker {
    /// Creates a headless colour picker seeded with normalized `hsv` and opaque alpha (`1.0`).
    pub fn new(hsv: Hsv) -> Self {
        let hsv = Hsv { h: clamp_hue(hsv.h), s: clamp_unit(hsv.s), v: clamp_unit(hsv.v) };
        Self {
            hsv,
            alpha: 1.0,
            live_hsv: Rc::new(Cell::new(hsv)),
            live_alpha: Rc::new(Cell::new(1.0)),
            disabled: false,
            track_inset: 0.0,
            plane_steps: (COLOR_STEP, COLOR_STEP * 10.0),
            hue_steps: (1.0, 10.0),
            alpha_steps: (COLOR_STEP, COLOR_STEP * 10.0),
            labels: None,
            hsv_cbs: ChannelCbs::default(),
            alpha_cbs: ChannelCbs::default(),
            hold: None,
        }
    }

    /// Creates a headless colour picker seeded with normalized [`Hsva`].
    pub fn with_alpha(hsva: Hsva) -> Self { Self::new(hsva.hsv()).alpha(hsva.a) }
    /// Sets the current straight alpha channel (`0.0..=1.0`).
    pub fn alpha(mut self, alpha: f32) -> Self {
        let a = clamp_unit(alpha);
        self.alpha = a;
        self.live_alpha.set(a);
        self
    }
    /// Shares an existing per-frame live [`Hsv`] cell across sibling controls.
    pub fn with_live_hsv(mut self, live: Rc<Cell<Hsv>>) -> Self { self.live_hsv = live; self }
    /// Shares an existing per-frame live alpha cell across sibling controls.
    pub fn with_live_alpha(mut self, live: Rc<Cell<f32>>) -> Self { self.live_alpha = live; self }
    /// Returns a clone of the per-frame live [`Hsv`] cell.
    pub fn live_hsv(&self) -> Rc<Cell<Hsv>> { Rc::clone(&self.live_hsv) }
    /// Returns a clone of the per-frame live alpha cell.
    pub fn live_alpha(&self) -> Rc<Cell<f32>> { Rc::clone(&self.live_alpha) }
    /// Returns the normalized [`Hsv`] this picker was built with.
    pub fn hsv(&self) -> Hsv { self.hsv }
    /// Returns the normalized straight alpha this picker was built with.
    pub fn current_alpha(&self) -> f32 { self.alpha }
    /// Disables all wired parts and drops their interactive handlers.
    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
    /// Sets the per-end horizontal inset (in points, typically `thumb_diameter / 2.0`) used when
    /// mapping pointer drags on [`Self::wire_hue`] and [`Self::wire_alpha`] (default `0.0`).
    /// Non-finite or negative values clamp to `0.0`.
    pub fn track_inset(mut self, inset: f32) -> Self {
        self.track_inset = sanitize_inset(inset);
        self
    }
    /// Sets fine and `Shift`/`PageUp`/`PageDown` keyboard step sizes for [`Self::wire_plane`]
    /// in `0.0..=1.0` (defaults `0.01` and `0.10`). Non-finite or non-positive values keep defaults.
    pub fn plane_steps(mut self, step: f32, shift_step: f32) -> Self {
        self.plane_steps = (sanitize_step(step, COLOR_STEP, 1.0), sanitize_step(shift_step, COLOR_STEP * 10.0, 1.0));
        self
    }
    /// Sets fine and `Shift`/`PageUp`/`PageDown` keyboard step sizes for [`Self::wire_hue`]
    /// in degrees (defaults `1.0` and `10.0`). Non-finite or non-positive values keep defaults.
    pub fn hue_steps(mut self, step: f32, shift_step: f32) -> Self {
        self.hue_steps = (sanitize_step(step, 1.0, 360.0), sanitize_step(shift_step, 10.0, 360.0));
        self
    }
    /// Sets fine and `Shift`/`PageUp`/`PageDown` keyboard step sizes for [`Self::wire_alpha`]
    /// in `0.0..=1.0` (defaults `0.01` and `0.10`). Non-finite or non-positive values keep defaults.
    pub fn alpha_steps(mut self, step: f32, shift_step: f32) -> Self {
        self.alpha_steps = (sanitize_step(step, COLOR_STEP, 1.0), sanitize_step(shift_step, COLOR_STEP * 10.0, 1.0));
        self
    }
    /// Overrides built-in accessible strings (`None` or blank falls back to English).
    pub fn labels(mut self, f: impl Fn(ColorPickerLabel) -> Option<String> + 'static) -> Self {
        self.labels = Some(Rc::new(f));
        self
    }
    /// Installs a pre-wrapped optional label-override closure.
    pub fn labels_rc(mut self, labels: Option<ColorLabelsFn>) -> Self { self.labels = labels; self }
    /// Resolves `label` through the configured override or English default.
    pub fn label_text(&self, label: ColorPickerLabel) -> String { resolve_label(self.labels.as_ref(), label) }

    /// Called on every live, committed, or cancelled-restore [`Hsv`] update.
    pub fn on_change<S: 'static>(mut self, f: impl Fn(&mut S, Hsv, &mut Tx) + 'static) -> Self {
        self.hsv_cbs.change = Some(Rc::new(move |s, v, tx| f(s.downcast::<S>(), v, tx)));
        self
    }
    /// Called once when an [`Hsv`] interaction commits (drag release, key/assistive step, swatch).
    pub fn on_commit<S: 'static>(mut self, f: impl Fn(&mut S, Hsv, &mut Tx) + 'static) -> Self {
        self.hsv_cbs.commit = Some(Rc::new(move |s, v, tx| f(s.downcast::<S>(), v, tx)));
        self
    }
    /// Called when an active plane/hue drag is cancelled (after `on_change` restores start value).
    pub fn on_cancel<S: 'static>(mut self, f: impl Fn(&mut S, Hsv, &mut Tx) + 'static) -> Self {
        self.hsv_cbs.cancel = Some(Rc::new(move |s, v, tx| f(s.downcast::<S>(), v, tx)));
        self
    }
    /// Installs a pre-erased [`crate::Notify<Hsv>`] invoked on every [`Hsv`] update.
    pub fn on_change_handler(mut self, handler: crate::Notify<Hsv>) -> Self { self.hsv_cbs.change = Some(handler); self }
    /// Installs a pre-erased [`crate::Notify<Hsv>`] invoked when an [`Hsv`] interaction commits.
    pub fn on_commit_handler(mut self, handler: crate::Notify<Hsv>) -> Self { self.hsv_cbs.commit = Some(handler); self }
    /// Installs a pre-erased [`crate::Notify<Hsv>`] invoked when an [`Hsv`] drag cancels.
    pub fn on_cancel_handler(mut self, handler: crate::Notify<Hsv>) -> Self { self.hsv_cbs.cancel = Some(handler); self }
    /// Unified pre-erased hook invoked on every [`Hsv`] emission before typed callbacks.
    pub fn on_hsv_event(mut self, f: impl Fn(StateAccess<'_>, Hsv, ColorOutcome, &mut Tx) + 'static) -> Self {
        self.hsv_cbs.event = Some(Rc::new(f));
        self
    }

    /// Called on every live, committed, or cancelled-restore alpha update.
    pub fn on_alpha_change<S: 'static>(mut self, f: impl Fn(&mut S, f32, &mut Tx) + 'static) -> Self {
        self.alpha_cbs.change = Some(Rc::new(move |s, v, tx| f(s.downcast::<S>(), v, tx)));
        self
    }
    /// Called once when an alpha interaction commits.
    pub fn on_alpha_commit<S: 'static>(mut self, f: impl Fn(&mut S, f32, &mut Tx) + 'static) -> Self {
        self.alpha_cbs.commit = Some(Rc::new(move |s, v, tx| f(s.downcast::<S>(), v, tx)));
        self
    }
    /// Called when an active alpha drag is cancelled (after `on_alpha_change` restores start).
    pub fn on_alpha_cancel<S: 'static>(mut self, f: impl Fn(&mut S, f32, &mut Tx) + 'static) -> Self {
        self.alpha_cbs.cancel = Some(Rc::new(move |s, v, tx| f(s.downcast::<S>(), v, tx)));
        self
    }
    /// Installs a pre-erased [`crate::Notify<f32>`] invoked on every alpha update.
    pub fn on_alpha_change_handler(mut self, handler: crate::Notify<f32>) -> Self { self.alpha_cbs.change = Some(handler); self }
    /// Installs a pre-erased [`crate::Notify<f32>`] invoked when an alpha interaction commits.
    pub fn on_alpha_commit_handler(mut self, handler: crate::Notify<f32>) -> Self { self.alpha_cbs.commit = Some(handler); self }
    /// Installs a pre-erased [`crate::Notify<f32>`] invoked when an alpha drag cancels.
    pub fn on_alpha_cancel_handler(mut self, handler: crate::Notify<f32>) -> Self { self.alpha_cbs.cancel = Some(handler); self }
    /// Unified pre-erased hook invoked on every alpha emission before typed callbacks.
    pub fn on_alpha_event(mut self, f: impl Fn(StateAccess<'_>, f32, ColorOutcome, &mut Tx) + 'static) -> Self {
        self.alpha_cbs.event = Some(Rc::new(f));
        self
    }

    /// Called with `true` when a pointer drag begins (`Phase::Down`, before the initial live
    /// emission) and `false` when it ends or cancels (`Phase::Up`, after commit/cancel) on any
    /// enabled, bound plane, hue, or alpha slider.
    pub fn on_hold<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.hold = Some(Rc::new(move |s, held, tx| f(s.downcast::<S>(), held, tx)));
        self
    }
    /// Installs a pre-erased [`crate::Notify<bool>`] invoked when a slider drag starts or ends.
    pub fn on_hold_handler(mut self, handler: crate::Notify<bool>) -> Self {
        self.hold = Some(handler);
        self
    }

    /// Decorates the outer picker container with `role="group"`, optional `label`, and `disabled`.
    pub fn wire_group(&self, root: El, label: Option<&str>) -> El {
        let mut root = root.role("group").disabled(self.disabled);
        if let Some(l) = label {
            root = root.label(l);
        }
        root
    }

    fn wire_slider<T: Copy + 'static>(
        &self,
        content: El,
        meta: (ColorPickerLabel, ColorPickerLabel, f64, f64),
        cbs: &ChannelCbs<T>,
        live: &Rc<Cell<T>>,
        ops: SliderOps<T>,
    ) -> El {
        let (name, value_label, value, max) = meta;
        let e = content.role("slider").label(self.label_text(name))
            .range_value(value, 0.0, max).range_step(ops.range_step).a11y_value(self.label_text(value_label));
        if self.disabled || !cbs.has_any() {
            return e.focusable(!self.disabled).disabled(self.disabled);
        }
        let emit = cbs.emitter(live);
        let (em, lv, on_drag, inset, hold) = (Rc::clone(&emit), Rc::clone(live), ops.drag, ops.inset, self.hold.clone());
        let e = e.on_drag_handler(DragHandler::from_erased(move |mut s, d, tx| {
            let phase = d.phase;
            if matches!(phase, Phase::Move) { tx.instant(); }
            if matches!(phase, Phase::Down) && let Some(f) = &hold {
                f(s.reborrow(), true, tx);
            }
            let (next, outcome) = on_drag(d, lv.get(), inset);
            em(s.reborrow(), next, outcome, tx);
            if matches!(phase, Phase::Up) && let Some(f) = &hold {
                f(s.reborrow(), false, tx);
            }
        }));
        let (em, lv, key_fn, fine, shift) = (Rc::clone(&emit), Rc::clone(live), ops.key, ops.fine, ops.shift);
        let e = e.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
            let Some(next) = key_fn(ev, lv.get(), fine, shift) else { return false };
            em(s, next, ColorOutcome::Commit, tx);
            true
        }));
        let (em, lv, on_step) = (Rc::clone(&emit), Rc::clone(live), ops.step);
        let e = e.on_step_handler(StepHandler::from_erased(move |s, delta, tx| em(s, on_step(lv.get(), delta, fine, shift), ColorOutcome::Commit, tx)));
        let (em, lv, on_limit) = (Rc::clone(&emit), Rc::clone(live), ops.limit);
        let e = e.on_step_limit_handler(BoolHandler::from_erased(move |s, is_max, tx| em(s, on_limit(lv.get(), is_max), ColorOutcome::Commit, tx)));
        let (lv, on_set) = (Rc::clone(live), ops.set);
        e.on_set_value_handler(ValueHandler::from_erased(move |s, target, tx| emit(s, on_set(lv.get(), target), ColorOutcome::Commit, tx)))
    }

    /// Decorates a 2D saturation/brightness plane with `role="slider"` (`0..=100`), combined
    /// value text, and (when enabled and bound) drag, cancel, 2D keyboard, and assistive handlers.
    pub fn wire_plane(&self, content: El) -> El {
        let (s, v) = (percent_u8(self.hsv.s), percent_u8(self.hsv.v));
        let (fine, shift) = self.plane_steps;
        let meta = (ColorPickerLabel::Square, ColorPickerLabel::SquareValue { saturation: s, brightness: v }, f64::from(s), 100.0);
        let ops = SliderOps {
            inset: 0.0,
            fine,
            shift,
            range_step: if fine == COLOR_STEP { 1.0 } else { f64::from(fine * 100.0) },
            drag: |d, base, _| step_plane_drag(d, base),
            key: step_plane_key_with,
            step: |cur, delta, fine, shift| Hsv { s: apply_unit_delta(cur.s, step_delta(delta, fine, shift)), ..cur },
            limit: plane_saturation_limit,
            set: plane_saturation_percent,
        };
        self.wire_slider(content, meta, &self.hsv_cbs, &self.live_hsv, ops)
    }

    /// Decorates a 1D hue strip with `role="slider"` (`0..=360`), degree value text, and (when
    /// enabled and bound) drag, cancel, `Shift+Arrow` and standard keyboard/assistive step,
    /// limit, and `SetValue` handlers.
    pub fn wire_hue(&self, content: El) -> El {
        let degrees = hue_degrees(self.hsv.h);
        let (fine, shift) = self.hue_steps;
        let meta = (ColorPickerLabel::Hue, ColorPickerLabel::HueValue { degrees }, f64::from(degrees), 360.0);
        let ops = SliderOps {
            inset: self.track_inset,
            fine,
            shift,
            range_step: f64::from(fine),
            drag: step_hue_drag_inset,
            key: |ev, cur, fine, shift| if ev.mods.shift { step_hue_key_with(ev, cur, fine, shift) } else { None },
            step: |cur, delta, fine, shift| Hsv { h: apply_hue_delta(cur.h, step_delta(delta, fine, shift)), ..cur },
            limit: hue_limit,
            set: hue_set,
        };
        self.wire_slider(content, meta, &self.hsv_cbs, &self.live_hsv, ops)
    }

    /// Decorates a 1D alpha strip with `role="slider"` (`0..=100`), percentage value text, and
    /// (when enabled and bound) drag, cancel, `Shift+Arrow` keyboard step, standard step,
    /// `Home`/`End` limit, and `SetValue` handlers.
    pub fn wire_alpha(&self, content: El) -> El {
        let alpha = percent_u8(self.alpha);
        let (fine, shift) = self.alpha_steps;
        let meta = (ColorPickerLabel::Alpha, ColorPickerLabel::AlphaValue { alpha }, f64::from(alpha), 100.0);
        let ops = SliderOps {
            inset: self.track_inset,
            fine,
            shift,
            range_step: if fine == COLOR_STEP { 1.0 } else { f64::from(fine * 100.0) },
            drag: step_alpha_drag_inset,
            key: |ev, cur, fine, shift| if ev.mods.shift { step_alpha_key_with(ev, cur, fine, shift) } else { None },
            step: |cur, delta, fine, shift| apply_unit_delta(cur, step_delta(delta, fine, shift)),
            limit: |_, max| alpha_limit(max),
            set: |_, pct| alpha_percent(pct),
        };
        self.wire_slider(content, meta, &self.alpha_cbs, &self.live_alpha, ops)
    }

    /// Decorates a swatches container with `role="radiogroup"`, its resolved label, and `focus_group()`.
    pub fn wire_swatch_group(&self, group: El) -> El {
        group.role("radiogroup").label(self.label_text(ColorPickerLabel::Swatches)).focus_group()
    }

    /// Decorates one swatch radio item (`index` is 0-based within `count`) and attaches press commit.
    pub fn wire_swatch(&self, content: El, swatch: Hsv, index: usize, count: usize) -> El {
        let code = swatch.hex();
        let chosen = code == self.hsv.hex();
        let e = content
            .role("radio")
            .label(code)
            .position_in_set(index + 1, count)
            .focusable(!self.disabled)
            .focus_selected(chosen)
            .checked(chosen)
            .disabled(self.disabled);
        if self.disabled || !self.hsv_cbs.has_any() {
            return e;
        }
        let target = swatch.keep_hue(self.hsv);
        let emit = self.hsv_cbs.emitter(&self.live_hsv);
        e.on_press(TxHandler::from_erased(move |s, tx| emit(s, target, ColorOutcome::Commit, tx)))
    }
}

#[cfg(test)]
#[path = "color_picker_tests.rs"]
mod tests;