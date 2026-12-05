//! Localisable visible and accessible strings for [`ColorPicker`](super::ColorPicker).

use std::rc::Rc;

use super::ColorFormat;

pub(super) type LabelsFn = Rc<dyn Fn(ColorPickerLabel) -> Option<String>>;

/// Something [`ColorPicker`](super::ColorPicker) names on screen or for assistive technology.
///
/// Pass a closure to [`ColorPicker::labels`](super::ColorPicker::labels) to translate or rename
/// any variant. Returning `None` (or an empty or whitespace-only string) keeps the default
/// English text so controls never lose their accessible names.
///
/// ```
/// use rune_kit::{ColorFormat, ColorPickerLabel};
///
/// let name = |label: ColorPickerLabel| -> Option<String> {
///     match label {
///         ColorPickerLabel::Hue => Some("Teinte".into()),
///         ColorPickerLabel::Format(ColorFormat::Rgb) => Some("RVB".into()),
///         ColorPickerLabel::HueValue { degrees } => Some(format!("{degrees} deg")),
///         _ => None,
///     }
/// };
/// # assert_eq!(name(ColorPickerLabel::Hue).as_deref(), Some("Teinte"));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ColorPickerLabel {
    /// Accessible name of the saturation/brightness square slider
    /// (English: `"Saturation and brightness"`).
    Square,
    /// Accessible value text of the saturation/brightness square slider
    /// (English: `"Saturation {saturation}%, brightness {brightness}%"`).
    SquareValue {
        /// Rounded saturation percentage (`0..=100`).
        saturation: u8,
        /// Rounded brightness (value) percentage (`0..=100`).
        brightness: u8,
    },
    /// Accessible name of the hue strip slider (English: `"Hue"`).
    Hue,
    /// Accessible value text of the hue strip slider (English: `"{degrees}°"`).
    HueValue {
        /// Rounded hue angle in degrees (`0..=360`).
        degrees: u16,
    },
    /// Accessible name of the hexadecimal input field (English: `"Hex"`).
    Hex,
    /// Placeholder text of the hexadecimal input field (English: `"#rrggbb"`).
    HexPlaceholder,
    /// Visible label of a [`ColorFormat`] on the Hex / RGB switcher button
    /// (English: `"Hex"`, `"RGB"`).
    Format(ColorFormat),
    /// Accessible name and tooltip of the Hex / RGB switcher button when pressing it switches to
    /// the given [`ColorFormat`] (English: `"Switch to Hex"`, `"Switch to RGB"`).
    SwitchFormat(ColorFormat),
    /// Accessible name of the red channel input field (English: `"Red"`).
    Red,
    /// Accessible name of the green channel input field (English: `"Green"`).
    Green,
    /// Accessible name of the blue channel input field (English: `"Blue"`).
    Blue,
    /// Compact visible caption under the red channel input field (English: `"R"`).
    RedShort,
    /// Compact visible caption under the green channel input field (English: `"G"`).
    GreenShort,
    /// Compact visible caption under the blue channel input field (English: `"B"`).
    BlueShort,
    /// Accessible name of the eyedropper toggle button (English: `"Eyedropper"`).
    Eyedropper,
    /// Tooltip and accessible description of the eyedropper toggle button
    /// (English: `"Pick a color"`).
    EyedropperHelp,
    /// Accessible name of the suggested swatches radio group (English: `"Suggested colors"`).
    Swatches,
}

/// Resolves `label` through `namer`, falling back to English when `namer` is absent or returns
/// `None` or a blank string.
pub(super) fn resolve(namer: Option<&LabelsFn>, label: ColorPickerLabel) -> String {
    namer
        .and_then(|f| f(label))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| english(label))
}

pub(super) fn english(label: ColorPickerLabel) -> String {
    match label {
        ColorPickerLabel::Square => "Saturation and brightness".into(),
        ColorPickerLabel::SquareValue { saturation, brightness } => {
            format!("Saturation {saturation}%, brightness {brightness}%")
        }
        ColorPickerLabel::Hue => "Hue".into(),
        ColorPickerLabel::HueValue { degrees } => format!("{degrees}°"),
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
