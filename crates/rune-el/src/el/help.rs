//! Tooltip text, rows and keycaps.

use std::borrow::Cow;

use super::El;

/// Parts a help text from each of its [`El::help_keys`] keycaps.
#[doc(hidden)] pub const HELP_KEY: char = '\u{1f}';

/// Parts a help text's rows ([`El::help_row`]).
#[doc(hidden)] pub const HELP_ROW: char = '\u{1e}';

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
#[doc(hidden)] pub struct HelpKeyIcon {
    pub icon: &'static crate::Icon,
    #[doc(hidden)] pub size: Option<f32>,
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
    label: String,
    icon: Option<HelpKeyIcon>,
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
        crate::el::used::mark_icon();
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
        crate::el::used::mark_icon();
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

/// A tooltip attached to a UTF-8 byte range of a [`text`](crate::text()), [`rich`](crate::rich),
/// or [`positioned_text`](crate::positioned_text) element.
///
/// Attach with [`El::text_help`] or [`El::text_helps`]. Range tooltips hit-test through Rune's
/// tooltip layer only, so they never intercept pointer presses, link clicks, drag-selection,
/// keyboard focus, or accessibility tree text. Byte offsets refer to authored UTF-8 bytes and
/// remap automatically across [`El::text_case`], [`El::isolate`], [`El::dir_by_paragraph`], and
/// truncation/clamping elision, and are wiped and cleared when text is concealed or replaced.
///
/// ```
/// use rune::{Side, TextHelp};
///
/// let tip = TextHelp::new(0..5, "Unused variable").side(Side::Top).delay(0.15);
/// assert_eq!(tip.range(), 0..5);
/// assert_eq!(tip.text(), "Unused variable");
/// assert_eq!(tip.preferred_side(), Some(Side::Top));
/// assert_eq!(tip.hover_delay(), Some(0.15));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct TextHelp {
    #[doc(hidden)] pub start: u32,
    pub end: u32,
    #[doc(hidden)] pub text: String,
    pub side: Option<crate::Side>,
    #[doc(hidden)] pub delay: Option<f64>,
}

impl TextHelp {
    /// Creates a tooltip covering authored UTF-8 bytes `range` with `text`.
    /// Empty ranges (`range.start >= range.end`) and empty `text` are ignored when attached.
    pub fn new(range: std::ops::Range<usize>, text: impl Into<String>) -> Self {
        Self {
            start: range.start.min(u32::MAX as usize) as u32,
            end: range.end.min(u32::MAX as usize) as u32,
            text: text.into(),
            side: None,
            delay: None,
        }
    }

    /// Shows this range's tooltip on `side` of its visual box, overriding
    /// [`HelpLook::side`](crate::HelpLook::side).
    pub fn side(mut self, side: crate::Side) -> Self {
        self.side = Some(side);
        self
    }

    /// Seconds the pointer rests on this range before its tooltip opens, overriding
    /// [`HelpLook::delay`](crate::HelpLook::delay) and
    /// [`Runtime::help_delay`](crate::Runtime::help_delay). Negative or non-finite values clamp
    /// to `0.0`.
    pub fn delay(mut self, secs: f64) -> Self {
        self.delay = Some(if secs.is_finite() && secs > 0.0 { secs } else { 0.0 });
        self
    }

    /// The UTF-8 byte range of this tooltip.
    pub fn range(&self) -> std::ops::Range<usize> {
        self.start as usize..self.end as usize
    }

    /// Returns this tooltip with its UTF-8 byte range replaced by `range`.
    pub fn with_range(mut self, range: std::ops::Range<usize>) -> Self {
        self.start = range.start.min(u32::MAX as usize) as u32;
        self.end = range.end.min(u32::MAX as usize) as u32;
        self
    }

    /// The tooltip text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The preferred tooltip placement side, if explicitly set via [`Self::side`].
    pub fn preferred_side(&self) -> Option<crate::Side> {
        self.side
    }

    /// The hover delay in seconds, if explicitly set via [`Self::delay`].
    pub fn hover_delay(&self) -> Option<f64> {
        self.delay
    }
}

/// A help text as words: each row's keycaps after it, a space apart, and its rows a line apart.
#[doc(hidden)] pub fn help_words(help: &str) -> Cow<'_, str> {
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
            if let Some(rare) = self.cold.rare_get_mut_if_some() {
                rare.help_icons.clear();
                rare.help_cut_target = None;
                rare.help_cut_rest = 0;
            }
            let cold = self.cold_mut();
            cold.help = (!text.is_empty()).then(|| text.into_boxed_str());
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
    /// Internal companion to [`Self::help_when_truncated`] for composite controls (such as
    /// `TabStrip`): checks the most visible live text node inside the descendant at exact relative
    /// key path `target` (e.g. `"pill/title"`). When `detail` is `Some` and non-empty, `detail`
    /// always shows, with `title` prepended as the first [`Self::help_row`] while `target` is cut.
    #[doc(hidden)]
    #[inline]
    pub fn help_when_descendant_truncated(
        self,
        target: impl Into<String>,
        title: impl Into<String>,
        detail: Option<&str>,
    ) -> Self {
        self.help_when_descendant_truncated_inner(target.into(), title.into(), detail)
    }

    fn help_when_descendant_truncated_inner(
        self,
        target: String,
        title: String,
        detail: Option<&str>,
    ) -> Self {
        let detail = detail.filter(|d| !d.is_empty());
        if target.is_empty() || title.is_empty() {
            return match detail {
                Some(d) => self.help(d),
                None => self,
            };
        }
        let rest_offset = if detail.is_some() { title.len() + HELP_ROW.len_utf8() } else { 0 };
        let mut e = self.help(title);
        if let Some(d) = detail {
            e = e.help_row(d);
        }
        let cold = e.cold_mut();
        cold.help_cut = true;
        cold.help_cut_target = Some(target);
        cold.help_cut_rest = rest_offset;
        e
    }
    /// Another row under this element's [`El::help`] tooltip, as a web tooltip lists two
    /// commands, each with its own keybind:
    /// `.help("Save").help_keys(["Enter"]).help_row("Send").help_keys(["Ctrl", "Enter"])`. Rows
    /// stack [`HelpLook::row_gap`](crate::HelpLook::row_gap) apart, each its words then its
    /// keycaps, from the tooltip's start edge. Call it after `help`, which replaces every row.
    /// The element tree and assistive technology read the rows a line apart. Without `help`
    /// first, it sets the first row.
    #[inline]
    pub fn help_row(self, text: impl Into<String>) -> Self {
        self.help_row_inner(text.into())
    }

    fn help_row_inner(mut self, text: String) -> Self {
        match self.cold.get_mut_if_some().and_then(|c| c.help.as_mut()) {
            Some(h) => {
                let mut s = String::with_capacity(h.len() + HELP_ROW.len_utf8() + text.len());
                s.push_str(h); s.push(HELP_ROW); s.push_str(&text); *h = s.into_boxed_str();
            }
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
    #[inline]
    pub fn help_keys<K: Into<HelpKey>>(self, keys: impl IntoIterator<Item = K>) -> Self {
        let mut iter = keys.into_iter().map(Into::into);
        self.help_keys_inner(&mut iter)
    }

    fn help_keys_inner(mut self, keys: &mut dyn Iterator<Item = HelpKey>) -> Self {
        if let Some(cold) = self.cold.get_mut_if_some() && let Some(h) = cold.help.as_mut() {
            let mut s = String::from(&**h);
            let mut idx = s.matches(HELP_KEY).count() as u32;
            for k in keys {
                if !k.label.contains([HELP_KEY, HELP_ROW]) {
                    if k.icon.is_none() && k.label.is_empty() {
                        continue;
                    }
                    s.push(HELP_KEY);
                    s.push_str(&k.label);
                } else {
                    let has_text = k.label.chars().any(|c| c != HELP_KEY && c != HELP_ROW);
                    if k.icon.is_none() && !has_text { continue; }
                    s.push(HELP_KEY);
                    if has_text {
                        s.extend(k.label.chars().filter(|&c| c != HELP_KEY && c != HELP_ROW));
                    }
                }
                if let Some(icon) = k.icon {
                    cold.rare.help_icons.push((idx, icon));
                }
                idx += 1;
            }
            *h = s.into_boxed_str();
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
        if !key.is_empty() || self.cold.help_anchor.is_some() {
            self.cold_mut().help_anchor = (!key.is_empty()).then_some(key);
        }
        self
    }
    /// Attaches a tooltip to authored UTF-8 byte `range` of a [`text`](crate::text()),
    /// [`rich`](crate::rich), or [`positioned_text`](crate::positioned_text) element.
    ///
    /// When the pointer rests over `range`, its tooltip anchors to that range's visible visual
    /// box rather than the whole element's box, without blocking clicks, link activation, or
    /// drag-selection, and without altering accessibility text or keyboard focus. Overlapping a
    /// [`Link`](crate::Link) supplies tooltip text while leaving the link clickable; hovering
    /// outside any range falls back to [`El::help`]. Adding multiple overlapping ranges uses
    /// painter's order (later ranges win).
    ///
    /// Empty ranges, empty strings, non-UTF-8 character boundaries, and calls on non-text or
    /// [`text_input`](crate::text_input) elements are ignored without reshaping or allocating
    /// cold text state. Use [`El::text_helps`] with [`TextHelp`] to attach a batch or set
    /// per-range placement or delay.
    #[inline]
    pub fn text_help(self, range: std::ops::Range<usize>, text: impl Into<String>) -> Self {
        self.text_helps([TextHelp::new(range, text)])
    }
    /// Attaches multiple range-scoped [`TextHelp`] tooltips to a [`text`](crate::text()),
    /// [`rich`](crate::rich), or [`positioned_text`](crate::positioned_text) element (see
    /// [`El::text_help`]).
    #[inline]
    pub fn text_helps(self, helps: impl IntoIterator<Item = TextHelp>) -> Self {
        let mut iter = helps.into_iter();
        self.text_helps_inner(&mut iter)
    }

    fn text_helps_inner(mut self, helps: &mut dyn Iterator<Item = TextHelp>) -> Self {
        let Some(t) = self.static_text_mut() else { return self };
        for h in helps {
            let (start, end, ok) = {
                let content = t.content_str();
                let len = content.len();
                let start = (h.start as usize).min(len);
                let end = (h.end as usize).min(len);
                let ok = !h.text.is_empty()
                    && start < end
                    && content.is_char_boundary(start)
                    && content.is_char_boundary(end);
                (start as u32, end as u32, ok)
            };
            if ok {
                t.cold.helps.push(TextHelp { start, end, ..h });
            }
        }
        self
    }
}
