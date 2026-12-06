//! Headless colour-picker primitives: [`Hsv`] / [`Hsva`] colour conversions (sRGB, 8-bit sRGB,
//! `#rgb`/`#rgba`/`#rrggbb`/`#rrggbbaa`, linear [`Color`]), localisable [`ColorPickerLabel`]s,
//! [`HexDraft`] commit tracking, 2D plane + 1D hue + 1D alpha drag/keyboard math, and the
//! [`ColorPicker`] WAI-ARIA & handler wiring primitive. Zero visual chrome or tokens.

use std::cell::Cell;
use std::rc::Rc;

use rune::color::{srgb_decode, srgb_encode};
use rune::machine::Effects;
use rune::{
    BoolHandler, Color, Drag, DragHandler, El, Key, KeyEvent, KeyHandler, Phase, StateAccess,
    StepHandler, TextEdit, Tx, TxHandler, ValueHandler,
};

/// One keyboard or assistive step of the saturation/brightness plane and alpha strip (1%).
pub const COLOR_STEP: f32 = 0.01;

/// Clamps `x` to `0.0..=1.0`, mapping `NaN` to `0.0`.
pub fn clamp_unit(x: f32) -> f32 { if x.is_nan() { 0.0 } else { x.clamp(0.0, 1.0) } }
/// Clamps `h` to `0.0..=360.0`, mapping `NaN` to `0.0`.
pub fn clamp_hue(h: f32) -> f32 { if h.is_nan() { 0.0 } else { h.clamp(0.0, 360.0) } }
/// Rounds `x` to the keyboard's 1% (`0.01`) grid within `0.0..=1.0`.
pub fn snap_unit(x: f32) -> f32 { clamp_unit((x / COLOR_STEP).round() * COLOR_STEP) }
/// Converts a unit value (`0.0..=1.0`) to a rounded percentage (`0..=100`).
pub fn percent_u8(x: f32) -> u8 { (clamp_unit(x) * 100.0).round() as u8 }
/// Converts a hue (`0.0..=360.0`) to rounded whole degrees (`0..=360`).
pub fn hue_degrees(h: f32) -> u16 { clamp_hue(h).round() as u16 }
/// Rounds and clamps a floating-point 8-bit channel value to `0..=255` (non-finite -> `0`).
pub fn clamp_channel_u8(v: f64) -> u8 { if v.is_finite() { v.round().clamp(0.0, 255.0) as u8 } else { 0 } }

/// Packs a drag's starting `(s, v)` into one `f32` (`Drag::data`): 12 bits each, exact under `2^24`.
pub fn pack_sv(s: f32, v: f32) -> f32 {
    let q = |x: f32| (clamp_unit(x) * 4095.0).round();
    q(s) * 4096.0 + q(v)
}

/// Unpacks `(saturation, value)` previously stored by [`pack_sv`].
pub fn unpack_sv(data: f32) -> (f32, f32) {
    let n = data.max(0.0) as u32;
    ((n / 4096) as f32 / 4095.0, (n % 4096) as f32 / 4095.0)
}

fn parse_hex(code: &str, allow_alpha: bool) -> Option<[u8; 4]> {
    let t = code.trim();
    let h = t.strip_prefix('#').unwrap_or(t);
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let digit = |i: usize| u8::from_str_radix(&h[i..i + 1], 16).ok();
    let pair = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    match h.len() {
        3 => Some([digit(0)? * 17, digit(1)? * 17, digit(2)? * 17, 255]),
        4 if allow_alpha => Some([digit(0)? * 17, digit(1)? * 17, digit(2)? * 17, digit(3)? * 17]),
        6 => Some([pair(0)?, pair(2)?, pair(4)?, 255]),
        8 if allow_alpha => Some([pair(0)?, pair(2)?, pair(4)?, pair(6)?]),
        _ => None,
    }
}

/// A colour as hue (degrees, `0.0..=360.0`), saturation and value (`0.0..=1.0`) of its
/// sRGB-encoded channels, with exact `#rrggbb` round-trips.
///
/// ```
/// use rune_headless::Hsv;
///
/// let accent = Hsv::from_hex("#3366ff").unwrap();
/// assert_eq!(accent.hex(), "#3366ff");
/// assert_eq!(Hsv::from_color(accent.to_color()).hex(), "#3366ff");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Hsv {
    /// Hue in degrees: `0.0` red, `120.0` green, `240.0` blue, `360.0` red again.
    pub h: f32,
    /// Saturation, `0.0` (gray) to `1.0` (pure hue).
    pub s: f32,
    /// Value (brightness), `0.0` (black) to `1.0`.
    pub v: f32,
}

impl Hsv {
    /// `h` wraps into `0.0..360.0`; `s` and `v` clamp to `0.0..=1.0`. `NaN` becomes `0.0`.
    pub fn new(h: f32, s: f32, v: f32) -> Hsv {
        let h = if h.is_finite() { h.rem_euclid(360.0) } else { 0.0 };
        Hsv { h, s: clamp_unit(s), v: clamp_unit(v) }
    }

    /// From sRGB-encoded channels in `0.0..=1.0`. Grays get hue `0.0`, black saturation `0.0`.
    pub fn from_srgb(rgb: [f32; 3]) -> Hsv {
        let [r, g, b] = rgb.map(|c| f64::from(clamp_unit(c)));
        let max = r.max(g).max(b);
        let d = max - r.min(g).min(b);
        let s = if max > 0.0 { d / max } else { 0.0 };
        let h = if d <= 0.0 {
            0.0
        } else if max == r {
            60.0 * ((g - b) / d).rem_euclid(6.0)
        } else if max == g {
            60.0 * ((b - r) / d + 2.0)
        } else {
            60.0 * ((r - g) / d + 4.0)
        };
        Hsv { h: h as f32, s: s as f32, v: max as f32 }
    }

    /// The sRGB-encoded channels in `0.0..=1.0`.
    pub fn to_srgb(self) -> [f32; 3] {
        let h = if self.h.is_finite() { f64::from(self.h).rem_euclid(360.0) / 60.0 } else { 0.0 };
        let (s, v) = (f64::from(clamp_unit(self.s)), f64::from(clamp_unit(self.v)));
        let c = v * s;
        let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
        let m = v - c;
        let (r, g, b) = match h as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        [r + m, g + m, b + m].map(|c| c.clamp(0.0, 1.0) as f32)
    }

    /// From 8-bit sRGB channels.
    pub fn from_srgb8(rgb: [u8; 3]) -> Hsv { Hsv::from_srgb(rgb.map(|c| f32::from(c) / 255.0)) }
    /// Nearest 8-bit sRGB channels (exact for values produced by [`Self::from_srgb8`]).
    pub fn to_srgb8(self) -> [u8; 3] { self.to_srgb().map(|c| (c * 255.0).round() as u8) }

    /// `#rgb` or `#rrggbb` (`#` optional, case-insensitive, outer spaces ignored). Rejects alpha.
    pub fn from_hex(code: &str) -> Option<Hsv> {
        let [r, g, b, _] = parse_hex(code, false)?;
        Some(Hsv::from_srgb8([r, g, b]))
    }

    /// Lowercase `#rrggbb` code.
    pub fn hex(self) -> String {
        let [r, g, b] = self.to_srgb8();
        format!("#{r:02x}{g:02x}{b:02x}")
    }

    /// From a linear [`Color`]; alpha is dropped.
    pub fn from_color(c: Color) -> Hsv { Hsv::from_srgb([c.r, c.g, c.b].map(|x| srgb_encode(clamp_unit(x)))) }
    /// Opaque linear [`Color`].
    pub fn to_color(self) -> Color {
        let [r, g, b] = self.to_srgb().map(srgb_decode);
        Color { r, g, b, a: 1.0 }
    }
    /// Pairs this [`Hsv`] with straight alpha `a` (clamped to `0.0..=1.0`).
    pub fn with_alpha(self, a: f32) -> Hsva { Hsva::from_hsv(self, a) }

    /// `self` with `from`'s hue on grays/black and `from`'s saturation on black.
    pub fn keep_hue(self, from: Hsv) -> Hsv {
        let mut out = self;
        if self.s <= 0.0 || self.v <= 0.0 {
            out.h = from.h;
        }
        if self.v <= 0.0 {
            out.s = from.s;
        }
        out
    }
}

impl From<Hsv> for Color { fn from(c: Hsv) -> Color { c.to_color() } }
impl From<Color> for Hsv { fn from(c: Color) -> Hsv { Hsv::from_color(c) } }

/// [`Hsv`] paired with straight alpha (`0.0` transparent to `1.0` opaque), with exact `#rrggbbaa`
/// round-trips.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hsva {
    /// Hue in degrees (`0.0..=360.0`).
    pub h: f32,
    /// Saturation (`0.0..=1.0`).
    pub s: f32,
    /// Value / brightness (`0.0..=1.0`).
    pub v: f32,
    /// Straight alpha (`0.0..=1.0`).
    pub a: f32,
}

impl Default for Hsva {
    fn default() -> Self { Self { h: 0.0, s: 0.0, v: 0.0, a: 1.0 } }
}

impl Hsva {
    /// `h` wraps into `0.0..360.0`; `s`, `v`, and `a` clamp to `0.0..=1.0`. `NaN` becomes `0.0`.
    pub fn new(h: f32, s: f32, v: f32, a: f32) -> Self {
        let hsv = Hsv::new(h, s, v);
        Self { h: hsv.h, s: hsv.s, v: hsv.v, a: clamp_unit(a) }
    }
    /// Builds an [`Hsva`] from [`Hsv`] and straight alpha `a` (clamped to `0.0..=1.0`).
    pub fn from_hsv(hsv: Hsv, a: f32) -> Self {
        Self { h: clamp_hue(hsv.h), s: clamp_unit(hsv.s), v: clamp_unit(hsv.v), a: clamp_unit(a) }
    }
    /// Returns the opaque [`Hsv`] channels, dropping alpha.
    pub fn hsv(self) -> Hsv { Hsv { h: self.h, s: self.s, v: self.v } }
    /// From sRGB-encoded RGB plus straight alpha (`0.0..=1.0`).
    pub fn from_srgba(rgba: [f32; 4]) -> Self {
        let hsv = Hsv::from_srgb([rgba[0], rgba[1], rgba[2]]);
        Self { h: hsv.h, s: hsv.s, v: hsv.v, a: clamp_unit(rgba[3]) }
    }
    /// To sRGB-encoded RGB plus straight alpha (`0.0..=1.0`).
    pub fn to_srgba(self) -> [f32; 4] {
        let [r, g, b] = self.hsv().to_srgb();
        [r, g, b, clamp_unit(self.a)]
    }
    /// From 8-bit sRGB channels plus 8-bit alpha.
    pub fn from_srgba8(rgba: [u8; 4]) -> Self { Self::from_srgba(rgba.map(|c| f32::from(c) / 255.0)) }
    /// Nearest 8-bit sRGB channels plus 8-bit alpha.
    pub fn to_srgba8(self) -> [u8; 4] { self.to_srgba().map(|c| (c * 255.0).round() as u8) }
    /// Parses `#rgb`, `#rgba`, `#rrggbb`, or `#rrggbbaa` (`#` optional, case-insensitive).
    pub fn from_hex(code: &str) -> Option<Self> { Some(Self::from_srgba8(parse_hex(code, true)?)) }
    /// Lowercase `#rrggbbaa` code.
    pub fn hex(self) -> String {
        let [r, g, b, a] = self.to_srgba8();
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
    /// Lowercase `#rrggbb` code, omitting alpha.
    pub fn hex_rgb(self) -> String { self.hsv().hex() }
    /// From a linear [`Color`], preserving straight alpha.
    pub fn from_color(c: Color) -> Self { Self::from_hsv(Hsv::from_color(c), c.a) }
    /// Linear [`Color`] preserving straight alpha.
    pub fn to_color(self) -> Color { Color { a: clamp_unit(self.a), ..self.hsv().to_color() } }
    /// Preserves `from`'s hue on grays/black and saturation on black, keeping `self.a`.
    pub fn keep_hue(self, from: Self) -> Self {
        let hsv = self.hsv().keep_hue(from.hsv());
        Self { h: hsv.h, s: hsv.s, v: hsv.v, a: self.a }
    }
}

impl From<Hsv> for Hsva { fn from(hsv: Hsv) -> Self { Self::from_hsv(hsv, 1.0) } }
impl From<Hsva> for Color { fn from(c: Hsva) -> Self { c.to_color() } }
impl From<Color> for Hsva { fn from(c: Color) -> Self { Self::from_color(c) } }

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

/// Handles 2D plane keyboard navigation (`Left`/`Right` saturation, `Up`/`Down` brightness,
/// `Shift` or `PageUp`/`PageDown` for 10% steps). Returns `None` if unhandled or `Cmd`/`Ctrl`/`Alt`.
pub fn step_plane_key(ev: &KeyEvent, cur: Hsv) -> Option<Hsv> {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
        return None;
    }
    let step = if ev.mods.shift { COLOR_STEP * 10.0 } else { COLOR_STEP };
    let (ds, dv) = match ev.key {
        Key::Left => (-step, 0.0),
        Key::Right => (step, 0.0),
        Key::Up => (0.0, step),
        Key::Down => (0.0, -step),
        Key::PageUp => (0.0, COLOR_STEP * 10.0),
        Key::PageDown => (0.0, -COLOR_STEP * 10.0),
        _ => return None,
    };
    Some(Hsv { s: snap_unit(cur.s + ds), v: snap_unit(cur.v + dv), ..cur })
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
pub fn hue_at(drag: &Drag, base: Hsv) -> Hsv {
    Hsv { h: if drag.w > 0.0 { clamp_unit(drag.x / drag.w) * 360.0 } else { 0.0 }, ..base }
}

/// Steps a 1D hue strip drag, saving starting hue in `drag.data`.
pub fn step_hue_drag(drag: &mut Drag, base: Hsv) -> (Hsv, ColorOutcome) {
    match drag.phase {
        Phase::Down => { drag.data = base.h; (hue_at(drag, base), ColorOutcome::Live) }
        Phase::Move => (hue_at(drag, base), ColorOutcome::Live),
        Phase::Up if drag.cancelled() => (Hsv { h: drag.data, ..base }, ColorOutcome::Cancel),
        Phase::Up => (hue_at(drag, base), ColorOutcome::Commit),
    }
}

/// Steps hue by `delta` whole degrees, clamped to `0.0..=360.0`.
pub fn step_hue(cur: Hsv, delta: i32) -> Hsv { Hsv { h: clamp_hue(cur.h.round() + delta as f32), ..cur } }
/// Sets hue to `360.0` (`max = true`) or `0.0` (`max = false`).
pub fn hue_limit(cur: Hsv, max: bool) -> Hsv { Hsv { h: if max { 360.0 } else { 0.0 }, ..cur } }
/// Sets hue to `degrees`, clamped to `0.0..=360.0`.
pub fn hue_set(cur: Hsv, degrees: f64) -> Hsv { Hsv { h: clamp_hue(degrees as f32), ..cur } }

/// Straight alpha (`0.0..=1.0`) at `drag`'s horizontal pointer position.
pub fn alpha_at(drag: &Drag) -> f32 { if drag.w > 0.0 { clamp_unit(drag.x / drag.w) } else { 0.0 } }

/// Steps a 1D alpha strip drag, saving starting alpha in `drag.data`.
pub fn step_alpha_drag(drag: &mut Drag, base_alpha: f32) -> (f32, ColorOutcome) {
    match drag.phase {
        Phase::Down => { drag.data = clamp_unit(base_alpha); (alpha_at(drag), ColorOutcome::Live) }
        Phase::Move => (alpha_at(drag), ColorOutcome::Live),
        Phase::Up if drag.cancelled() => (clamp_unit(drag.data), ColorOutcome::Cancel),
        Phase::Up => (alpha_at(drag), ColorOutcome::Commit),
    }
}

/// Handles 1D alpha keyboard navigation (`Left`/`Down` -1%, `Right`/`Up` +1%, `Shift` or
/// `PageUp`/`PageDown` for 10%, `Home` 0%, `End` 100%).
pub fn step_alpha_key(ev: &KeyEvent, cur_alpha: f32) -> Option<f32> {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
        return None;
    }
    let step = if ev.mods.shift { COLOR_STEP * 10.0 } else { COLOR_STEP };
    match ev.key {
        Key::Left | Key::Down => Some(snap_unit(cur_alpha - step)),
        Key::Right | Key::Up => Some(snap_unit(cur_alpha + step)),
        Key::PageUp => Some(snap_unit(cur_alpha + COLOR_STEP * 10.0)),
        Key::PageDown => Some(snap_unit(cur_alpha - COLOR_STEP * 10.0)),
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
    drag: fn(&mut Drag, T) -> (T, ColorOutcome),
    key: Option<fn(&KeyEvent, T) -> Option<T>>,
    step: fn(T, i32) -> T,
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
    labels: Option<ColorLabelsFn>,
    hsv_cbs: ChannelCbs<Hsv>,
    alpha_cbs: ChannelCbs<f32>,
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
            labels: None,
            hsv_cbs: ChannelCbs::default(),
            alpha_cbs: ChannelCbs::default(),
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
            .range_value(value, 0.0, max).range_step(1.0).a11y_value(self.label_text(value_label));
        if self.disabled || !cbs.has_any() {
            return e.focusable(!self.disabled).disabled(self.disabled);
        }
        let emit = cbs.emitter(live);
        let (em, lv, on_drag) = (Rc::clone(&emit), Rc::clone(live), ops.drag);
        let mut e = e.on_drag_handler(DragHandler::from_erased(move |s, d, tx| {
            if matches!(d.phase, Phase::Move) { tx.instant(); }
            let (next, outcome) = on_drag(d, lv.get());
            em(s, next, outcome, tx);
        }));
        if let Some(key_fn) = ops.key {
            let (em, lv) = (Rc::clone(&emit), Rc::clone(live));
            e = e.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                let Some(next) = key_fn(ev, lv.get()) else { return false };
                em(s, next, ColorOutcome::Commit, tx);
                true
            }));
        }
        let (em, lv, on_step) = (Rc::clone(&emit), Rc::clone(live), ops.step);
        let e = e.on_step_handler(StepHandler::from_erased(move |s, delta, tx| em(s, on_step(lv.get(), delta), ColorOutcome::Commit, tx)));
        let (em, lv, on_limit) = (Rc::clone(&emit), Rc::clone(live), ops.limit);
        let e = e.on_step_limit_handler(BoolHandler::from_erased(move |s, is_max, tx| em(s, on_limit(lv.get(), is_max), ColorOutcome::Commit, tx)));
        let (lv, on_set) = (Rc::clone(live), ops.set);
        e.on_set_value_handler(ValueHandler::from_erased(move |s, target, tx| emit(s, on_set(lv.get(), target), ColorOutcome::Commit, tx)))
    }

    /// Decorates a 2D saturation/brightness plane with `role="slider"` (`0..=100`), combined
    /// value text, and (when enabled and bound) drag, cancel, 2D keyboard, and assistive handlers.
    pub fn wire_plane(&self, content: El) -> El {
        let (s, v) = (percent_u8(self.hsv.s), percent_u8(self.hsv.v));
        let meta = (ColorPickerLabel::Square, ColorPickerLabel::SquareValue { saturation: s, brightness: v }, f64::from(s), 100.0);
        let ops = SliderOps { drag: step_plane_drag, key: Some(step_plane_key), step: step_plane_saturation, limit: plane_saturation_limit, set: plane_saturation_percent };
        self.wire_slider(content, meta, &self.hsv_cbs, &self.live_hsv, ops)
    }

    /// Decorates a 1D hue strip with `role="slider"` (`0..=360`), degree value text, and (when
    /// enabled and bound) drag, cancel, keyboard/assistive step, limit, and `SetValue` handlers.
    pub fn wire_hue(&self, content: El) -> El {
        let degrees = hue_degrees(self.hsv.h);
        let meta = (ColorPickerLabel::Hue, ColorPickerLabel::HueValue { degrees }, f64::from(degrees), 360.0);
        let ops = SliderOps { drag: step_hue_drag, key: None, step: step_hue, limit: hue_limit, set: hue_set };
        self.wire_slider(content, meta, &self.hsv_cbs, &self.live_hsv, ops)
    }

    /// Decorates a 1D alpha strip with `role="slider"` (`0..=100`), percentage value text, and
    /// (when enabled and bound) drag, cancel, `Shift+Arrow` 10% keyboard step, standard step,
    /// `Home`/`End` limit, and `SetValue` handlers.
    pub fn wire_alpha(&self, content: El) -> El {
        let alpha = percent_u8(self.alpha);
        let meta = (ColorPickerLabel::Alpha, ColorPickerLabel::AlphaValue { alpha }, f64::from(alpha), 100.0);
        let ops = SliderOps {
            drag: step_alpha_drag,
            key: Some(|ev, cur| if ev.mods.shift { step_alpha_key(ev, cur) } else { None }),
            step: step_alpha,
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
        e.on_press_handler(TxHandler::from_erased(move |s, tx| emit(s, target, ColorOutcome::Commit, tx)))
    }
}

#[cfg(test)]
#[path = "color_picker_tests.rs"]
mod tests;