//! Hex / RGB input switcher state and sync helpers for [`ColorPicker`](super::ColorPicker).

use rune::TextEdit;
pub(super) use rune_headless::color_picker::{
    HexDraft, HexEvent, clamp_channel_u8 as clamp_u8, step_hex, sync_hex,
};
pub use rune_headless::ColorFormat;

use super::Hsv;
use crate::NumberFieldState;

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

fn fmt_u8(n: u8, buf: &mut [u8; 3]) -> &str {
    let start = if n >= 100 {
        buf[0] = b'0' + n / 100;
        buf[1] = b'0' + (n / 10) % 10;
        buf[2] = b'0' + n % 10;
        0
    } else if n >= 10 {
        buf[1] = b'0' + n / 10;
        buf[2] = b'0' + n % 10;
        1
    } else {
        buf[2] = b'0' + n;
        2
    };
    std::str::from_utf8(&buf[start..]).expect("ASCII digits")
}

/// Writes `hsv`'s 8-bit sRGB channels (`0..=255`) into `rgb`, skipping channels whose accepted
/// value and text already match cleanly.
pub(super) fn sync_rgb(rgb: &mut [NumberFieldState; 3], hsv: Hsv) {
    let mut buf = [0u8; 3];
    for (field, ch) in rgb.iter_mut().zip(hsv.to_srgb8()) {
        let value = f64::from(ch);
        let text = fmt_u8(ch, &mut buf);
        if field.value() != Some(value) || field.text() != text || field.is_invalid() {
            field.set_value_formatted(Some(value), text.to_owned());
        }
    }
}