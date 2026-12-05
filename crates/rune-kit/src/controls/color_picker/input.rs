//! Hex / RGB input switcher state and sync helpers for [`ColorPicker`](super::ColorPicker).

use rune::TextEdit;
use rune::machine::Effects;

use super::Hsv;
use crate::NumberFieldState;

/// Active value input format shown by [`ColorPicker::inputs`](super::ColorPicker::inputs).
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

/// Tracks whether the hex text buffer inside [`ColorInputState`] has been edited since it last
/// synced or committed, so blurring an untouched field does not emit a spurious commit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HexDraft {
    #[default]
    Synced,
    Editing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HexEvent {
    Edited,
    CommitAsked { force: bool },
    Settled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HexEffect {
    Commit,
}

pub(super) fn step_hex(state: &mut HexDraft, event: HexEvent) -> Effects<HexEffect> {
    match event {
        HexEvent::Edited => {
            *state = HexDraft::Editing;
            Effects::none()
        }
        HexEvent::CommitAsked { force } if force || *state == HexDraft::Editing => {
            Effects::one(HexEffect::Commit)
        }
        HexEvent::CommitAsked { .. } => Effects::none(),
        HexEvent::Settled => {
            *state = HexDraft::Synced;
            Effects::none()
        }
    }
}

/// State for [`ColorPicker`](super::ColorPicker)'s built-in Hex / RGB switcher row: owns the
/// active [`ColorFormat`], the hex [`TextEdit`] buffer, and the three `0..=255`
/// [`NumberFieldState`] buffers for red, green, and blue.
///
/// Pass to [`ColorPicker::inputs`](super::ColorPicker::inputs). The picker keeps both formats in
/// sync as the user drags, steps, picks swatches, or edits text; call [`Self::sync`] (or
/// [`ColorPicker::sync_inputs`](super::ColorPicker::sync_inputs)) whenever the application
/// updates the colour externally (for example after an eyedropper pick or undo/redo).
#[derive(Clone, Debug)]
pub struct ColorInputState {
    format: ColorFormat,
    pub(super) hex: TextEdit,
    pub(super) hex_draft: HexDraft,
    pub(super) rgb: [NumberFieldState; 3],
}

impl Default for ColorInputState {
    fn default() -> Self {
        Self::new(Hsv::default())
    }
}

impl ColorInputState {
    /// Creates input state synced to `hsv`, starting in [`ColorFormat::Hex`].
    pub fn new(hsv: Hsv) -> Self {
        let [r, g, b] = hsv.to_srgb8();
        Self {
            format: ColorFormat::Hex,
            hex: TextEdit::new(&hsv.hex()),
            hex_draft: HexDraft::Synced,
            rgb: [
                NumberFieldState::new(Some(f64::from(r))),
                NumberFieldState::new(Some(f64::from(g))),
                NumberFieldState::new(Some(f64::from(b))),
            ],
        }
    }

    /// Sets the initial [`ColorFormat`] when constructing the state.
    pub fn with_format(mut self, format: ColorFormat) -> Self {
        self.format = format;
        self
    }

    /// The currently shown input format.
    pub fn format(&self) -> ColorFormat {
        self.format
    }

    /// Switches the shown input format.
    pub fn set_format(&mut self, format: ColorFormat) {
        self.format = format;
    }

    /// Toggles between [`ColorFormat::Hex`] and [`ColorFormat::Rgb`].
    pub fn toggle_format(&mut self) {
        self.format = self.format.toggle();
    }

    /// The hex field's [`TextEdit`] buffer.
    pub fn hex(&self) -> &TextEdit {
        &self.hex
    }

    /// Mutable access to the hex field's [`TextEdit`] buffer.
    pub fn hex_mut(&mut self) -> &mut TextEdit {
        &mut self.hex
    }

    /// The three `[R, G, B]` [`NumberFieldState`] channel buffers (`0..=255`).
    pub fn rgb(&self) -> &[NumberFieldState; 3] {
        &self.rgb
    }

    /// Mutable access to the three `[R, G, B]` [`NumberFieldState`] channel buffers.
    pub fn rgb_mut(&mut self) -> &mut [NumberFieldState; 3] {
        &mut self.rgb
    }

    /// Syncs both the hex buffer and all three RGB channel states to `hsv`, clearing any pending
    /// hex edit draft.
    pub fn sync(&mut self, hsv: Hsv) {
        self.sync_hex(hsv);
        self.sync_rgb(hsv);
    }

    /// Syncs the hex buffer to `hsv` (leaving equivalent codes such as `#abc` untouched) and
    /// settles the hex draft state.
    pub fn sync_hex(&mut self, hsv: Hsv) {
        sync_hex(&mut self.hex, hsv);
        step_hex(&mut self.hex_draft, HexEvent::Settled);
    }

    /// Syncs the three RGB channel states (`0..=255`) to `hsv`.
    pub fn sync_rgb(&mut self, hsv: Hsv) {
        sync_rgb(&mut self.rgb, hsv);
    }
}

/// Writes `hsv`'s `#rrggbb` code into `edit`, unless it already holds a code for that colour.
pub(super) fn sync_hex(edit: &mut TextEdit, hsv: Hsv) {
    if Hsv::from_hex(&edit.text).map(Hsv::hex) != Some(hsv.hex()) {
        edit.replace_text(hsv.hex());
    }
}

/// Writes `hsv`'s 8-bit sRGB channels (`0..=255`) into `rgb`, skipping channels whose accepted
/// value and text already match cleanly.
pub(super) fn sync_rgb(rgb: &mut [NumberFieldState; 3], hsv: Hsv) {
    for (field, ch) in rgb.iter_mut().zip(hsv.to_srgb8()) {
        let value = f64::from(ch);
        let text = ch.to_string();
        if field.value() != Some(value) || field.text() != text || field.is_invalid() {
            field.set_value_formatted(Some(value), text);
        }
    }
}

pub(super) fn clamp_u8(v: f64) -> u8 {
    if v.is_finite() { v.round().clamp(0.0, 255.0) as u8 } else { 0 }
}
