//! Tooltip text, rows and keycaps.

use std::borrow::Cow;

use super::El;

/// Parts a help text from each of its [`El::help_keys`] keycaps.
pub(crate) const HELP_KEY: char = '\u{1f}';

/// Parts a help text's rows ([`El::help_row`]).
pub(crate) const HELP_ROW: char = '\u{1e}';

/// Built-in Command (`⌘`) keycap icon.
static CMD_ICON: crate::Icon = crate::Icon {
    name: "rune-help-cmd",
    view: 16.0,
    body: r#"<path d="M6 4A2 2 0 1 0 4 6H12A2 2 0 1 0 10 4V12A2 2 0 1 0 12 10H4A2 2 0 1 0 6 12Z" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Built-in Shift (`⇧`) keycap icon.
static SHIFT_ICON: crate::Icon = crate::Icon {
    name: "rune-help-shift",
    view: 16.0,
    body: r#"<path d="M8 2.5L2.5 8.5H5.5V13.5H10.5V8.5H13.5Z" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Built-in Option (`⌥`) keycap icon.
static OPTION_ICON: crate::Icon = crate::Icon {
    name: "rune-help-option",
    view: 16.0,
    body: r#"<path d="M2 4H5.5L10.5 12H14M9.5 4H14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Built-in Control (`⌃`) keycap icon.
static CTRL_ICON: crate::Icon = crate::Icon {
    name: "rune-help-ctrl",
    view: 16.0,
    body: r#"<path d="M3 10.5L8 5L13 10.5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// An icon stored for one keycap in [`El::help_keys`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct HelpKeyIcon {
    pub(crate) icon: &'static crate::Icon,
    pub(crate) size: Option<f32>,
}

impl PartialEq for HelpKeyIcon {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.icon, other.icon) && self.size.map(f32::to_bits) == other.size.map(f32::to_bits)
    }
}

impl Eq for HelpKeyIcon {}

/// One keycap in an [`El::help_keys`] tooltip row: either a text label (`"K"`, `"Enter"`) or
/// an [`Icon`](crate::Icon) drawn inside the keycap with a text label for the element tree,
/// native tooltips, and assistive technology.
///
/// String types (`&str`, `String`, `Cow<'_, str>`, `char`) convert into text keycaps via
/// `From`, so `.help_keys(["⌘", "K"])` and `.help_keys(shortcut.keycaps())` work directly.
///
/// ```
/// use rune::{HelpKey, el};
///
/// let button = el()
///     .help("Command palette")
///     .help_keys([HelpKey::cmd(), HelpKey::text("K")]);
/// # let _ = button;
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelpKey {
    pub(crate) label: String,
    pub(crate) icon: Option<HelpKeyIcon>,
}

impl HelpKey {
    /// A text keycap drawn as `label` in the tooltip's keycap font.
    pub fn text(label: impl Into<String>) -> Self {
        Self { label: label.into(), icon: None }
    }

    /// An icon keycap drawing `icon` inside the keycap (tinted in the keycap's ink, or in its
    /// own colours for a multi-colour SVG) and reading `label` in the element tree, native
    /// tooltips, and assistive technology.
    pub fn icon(icon: &'static crate::Icon, label: impl Into<String>) -> Self {
        Self { label: label.into(), icon: Some(HelpKeyIcon { icon, size: None }) }
    }

    /// A Command (`⌘`) keycap drawn with Rune's built-in vector icon and labelled `"⌘"`.
    pub fn cmd() -> Self {
        Self::icon(&CMD_ICON, "⌘")
    }

    /// A Shift (`⇧`) keycap drawn with Rune's built-in vector icon and labelled `"⇧"`.
    pub fn shift() -> Self {
        Self::icon(&SHIFT_ICON, "⇧")
    }

    /// An Option (`⌥`) keycap drawn with Rune's built-in vector icon and labelled `"⌥"`.
    pub fn option() -> Self {
        Self::icon(&OPTION_ICON, "⌥")
    }

    /// A Control (`⌃`) keycap drawn with Rune's built-in vector icon and labelled `"⌃"`.
    pub fn ctrl() -> Self {
        Self::icon(&CTRL_ICON, "⌃")
    }

    /// Replaces the text label read by the element tree, native tooltips, and assistive
    /// technology (for example `HelpKey::cmd().label("Command")`).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Sets this icon keycap's icon side in points, overriding
    /// [`HelpLook::keycap_icon_size`](crate::HelpLook::keycap_icon_size) and the default
    /// (`font.size.min(height)`). No-op on a text-only keycap.
    pub fn size(mut self, points: f32) -> Self {
        if let Some(ic) = &mut self.icon {
            ic.size = Some(if points.is_finite() { points.max(0.0) } else { 0.0 });
        }
        self
    }

    /// Built-in vector icon for the modifier glyphs `"⌘"`, `"⇧"`, `"⌥"`, and `"⌃"`, for use
    /// with [`HelpLook::keycap_icon`](crate::HelpLook::keycap_icon) so string keycaps from
    /// `Shortcut::keycaps()` or string arrays draw as font-independent icons.
    pub fn modifier_icon(label: &str) -> Option<&'static crate::Icon> {
        match label {
            "⌘" => Some(&CMD_ICON),
            "⇧" => Some(&SHIFT_ICON),
            "⌥" => Some(&OPTION_ICON),
            "⌃" => Some(&CTRL_ICON),
            _ => None,
        }
    }
}

impl From<&str> for HelpKey {
    fn from(s: &str) -> Self { Self::text(s) }
}

impl From<&mut str> for HelpKey {
    fn from(s: &mut str) -> Self { Self::text(&*s) }
}

impl From<String> for HelpKey {
    fn from(s: String) -> Self { Self::text(s) }
}

impl From<&String> for HelpKey {
    fn from(s: &String) -> Self { Self::text(s) }
}

impl From<Box<str>> for HelpKey {
    fn from(s: Box<str>) -> Self { Self::text(s) }
}

impl From<Cow<'_, str>> for HelpKey {
    fn from(s: Cow<'_, str>) -> Self { Self::text(s) }
}

impl From<char> for HelpKey {
    fn from(c: char) -> Self { Self::text(c.to_string()) }
}

/// A tooltip's rows, as `El::help`, `El::help_row` and `El::help_keys` author them: each
/// row's words, then its keycaps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HelpText {
    rows: Vec<HelpRow>,
}

/// One tooltip row: its words, then the keycaps drawn after them. It is the pair itself so a
/// node keeps its rows by moving this vec, never reallocating them.
pub(crate) type HelpRow = (String, Vec<HelpKey>);

impl HelpText {
    /// The help a single string authors: a HELP_ROW starts a row and a HELP_KEY a keycap,
    /// the one-string encoding read once here so nothing downstream splits it again.
    pub(crate) fn new(text: String) -> Self {
        if text.contains([HELP_KEY, HELP_ROW]) {
            Self { rows: parse_rows(&text) }
        } else {
            Self { rows: vec![(text, Vec::new())] }
        }
    }

    /// Its rows, first row first.
    pub(crate) fn rows(&self) -> &[HelpRow] {
        &self.rows
    }

    /// Takes its rows, moving them out without reallocating.
    pub(crate) fn into_rows(self) -> Vec<HelpRow> {
        self.rows
    }

    /// Starts another row under the last, with text (which may itself encode more rows).
    fn push_row(&mut self, text: String) {
        if text.contains([HELP_KEY, HELP_ROW]) {
            self.rows.extend(parse_rows(&text));
        } else {
            self.rows.push((text, Vec::new()));
        }
    }

    /// Gives the last row (the first, on a help with no rows yet) keys. A separator inside a
    /// keycap label is structure, not glyphs, so it is stripped; a keycap left with neither a
    /// label nor an icon is skipped, as the one-string encoding always did.
    fn extend_keys(&mut self, keys: impl IntoIterator<Item = HelpKey>) {
        if self.rows.is_empty() {
            self.rows.push((String::new(), Vec::new()));
        }
        let last = self.rows.len() - 1;
        let row = &mut self.rows[last];
        for key in keys {
            let label: String = if key.label.contains([HELP_KEY, HELP_ROW]) {
                key.label.chars().filter(|&c| c != HELP_KEY && c != HELP_ROW).collect()
            } else {
                key.label
            };
            if key.icon.is_none() && label.is_empty() {
                continue;
            }
            row.1.push(HelpKey { label, icon: key.icon });
        }
    }
}

/// The rows one help string encodes: a HELP_ROW starts a row, and a HELP_KEY in it starts a
/// keycap whose label is the text up to the next separator.
fn parse_rows(text: &str) -> Vec<HelpRow> {
    text.split(HELP_ROW)
        .map(|row| {
            let mut parts = row.split(HELP_KEY);
            let words = parts.next().unwrap_or_default().to_owned();
            let keys = parts.filter(|key| !key.is_empty()).map(|key| HelpKey::text(key)).collect();
            (words, keys)
        })
        .collect()
}

/// A help text as words: each row's keycaps after it, a space apart, and its rows a line apart.
/// Links and inline icons still keep their tooltips as this one string.
pub(crate) fn help_words(help: &str) -> Cow<'_, str> {
    if !help.contains([HELP_KEY, HELP_ROW]) {
        return help.into();
    }
    let mut out = String::with_capacity(help.len());
    for (ri, row) in help.split(HELP_ROW).enumerate() {
        if ri > 0 {
            out.push('\n');
        }
        let mut parts = row.split(HELP_KEY);
        let words = parts.next().unwrap_or_default();
        out.push_str(words);
        let mut wrote = !words.is_empty();
        for key in parts {
            if key.is_empty() {
                continue;
            }
            if wrote {
                out.push(' ');
            }
            out.push_str(key);
            wrote = true;
        }
    }
    out.into()
}

impl El {
    /// A tooltip shown after the system's hover delay while the pointer rests on this element,
    /// as SwiftUI's `.help`. A press, scroll, key or the pointer leaving hides it; it takes no
    /// input itself. On macOS it is AppKit's own tooltip; elsewhere Rune draws it. The element
    /// tree (`Runtime::elements`, `--tree`) carries it as the element's help text.
    #[inline]
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.set_help(text);
        self
    }
    /// [`El::help`] in place.
    pub fn set_help(&mut self, text: impl Into<String>) -> &mut Self {
        let text = text.into();
        if !text.is_empty() || !self.cold.is_empty() {
            let cold = self.cold_mut();
            cold.help = (!text.is_empty()).then(|| Box::new(HelpText::new(text)));
            cold.help_cut = false;
        }
        self
    }
    /// [`El::help`] that shows only while this text is cut short ([`truncate`](Self::truncate), `max_lines`
    /// or `truncate_fade`), as AppKit's expansion tooltips show a table cell's whole text.
    pub fn help_when_truncated(self, text: impl Into<String>) -> Self {
        let mut e = self.help(text);
        e.cold_mut().help_cut = true;
        e
    }
    /// Another row under this element's [`El::help`] tooltip, as a web tooltip lists two
    /// commands, each with its own keybind:
    /// `.help("Save").help_keys(["Enter"]).help_row("Send").help_keys(["Ctrl", "Enter"])`. Rows
    /// stack [`HelpLook::row_gap`](crate::HelpLook::row_gap) apart, each its words then its
    /// keycaps, from the tooltip's start edge. Call it after `help`, which replaces every row.
    /// The element tree and assistive technology read the rows a line apart. Without `help`
    /// first, it sets the first row.
    pub fn help_row(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        match self.cold.get_mut_if_some().and_then(|c| c.help.as_mut()) {
            Some(h) => h.push_row(text),
            None => {
                self.set_help(text);
            }
        }
        self
    }
    /// Keycaps drawn after this element's [`El::help`] text, as a web tooltip shows its
    /// command's keybind: `.help("Toggle review").help_keys(["Ctrl", "Shift", "R"])`, or with
    /// icons via [`HelpKey`]: `.help("Search").help_keys([HelpKey::cmd(), HelpKey::text("K")])`.
    /// Call it after `help`, which replaces them, or after a [`El::help_row`], for that row's
    /// keys. The element tree and assistive technology read them after the text, a space apart.
    pub fn help_keys<K: Into<HelpKey>>(mut self, keys: impl IntoIterator<Item = K>) -> Self {
        if let Some(cold) = self.cold.get_mut_if_some() && let Some(h) = cold.help.as_mut() {
            h.extend_keys(keys.into_iter().map(Into::into));
        }
        self
    }
    /// Shows this element's [`El::help`] tooltip above it, 4 points clear, and below only when
    /// there's no room above, as a web page's `placement="top"` tooltip sits over its button.
    /// Short for `help_side(Side::Top)`.
    pub fn help_above(self) -> Self {
        self.help_side(crate::Side::Top)
    }
    /// Keeps the tooltip showing whatever the pointer does while `open` is true, as a
    /// `Tooltip forceOpen` does: a Copy button's "Copied" for a moment after the press, even
    /// though a press hides a tooltip. Only one shows at a time; with several, the first drawn.
    pub fn help_open(mut self, open: bool) -> Self {
        if open || !self.cold.is_empty() { self.cold_mut().help_open = open; }
        self
    }
    /// Shows this element's [`El::help`] tooltip on `side` of it, overriding
    /// [`HelpLook::side`](crate::HelpLook::side), as a web page's `placement` does: under it
    /// ([`HelpLook::gap`](crate::HelpLook::gap)'s first gap clear, the default), or above it, or
    /// left or right of it (its second gap clear), on the opposite side when there's no room on
    /// `side`. A tooltip under or above it is centred across it; one left or right of it, centred
    /// down it (`placement="right"`). Each stays inside the window.
    pub fn help_side(mut self, side: crate::Side) -> Self {
        self.cold_mut().help_side = Some(side);
        self
    }
    /// Seconds the pointer rests on this element before its [`El::help`] tooltip shows,
    /// overriding [`HelpLook::delay`](crate::HelpLook::delay) and
    /// [`Runtime::help_delay`](crate::Runtime::help_delay) for this element. Negative or
    /// non-finite values clamp to `0.0`.
    pub fn help_delay(mut self, secs: f64) -> Self {
        let secs = if secs.is_finite() && secs > 0.0 { secs } else { 0.0 };
        self.cold_mut().help_delay = Some(secs);
        self
    }
    /// Places this element's [`El::help`] tooltip against the element keyed `key` (a key or
    /// key path such as `"row-3/face"`, matched as [`Runtime::find`](crate::Runtime::find) and
    /// [`PopupAnchor::Key`](crate::PopupAnchor::Key) match), with the same side, flip and clamp
    /// rules. Hover hit-testing, wait timing and dismissal remain on this element, so a larger
    /// hit target can anchor its tooltip tightly against a smaller drawn face.
    ///
    /// Matches a live element inside this element's own subtree first (so repeated rows can use
    /// a local key such as `"face"`), then anywhere in the window. Falls back to this element's
    /// own drawn box when `key` is empty, missing, exiting, unmounted, or not drawn. The native
    /// macOS tooltip path continues to use this element's own rect for its hover region.
    pub fn help_anchor(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        if !key.is_empty() || !self.cold.is_empty() {
            self.cold_mut().help_anchor = (!key.is_empty()).then_some(key);
        }
        self
    }
}
