//! Pressable inline link byte ranges ([`Link`]) and state overrides ([`LinkPaint`]).

use rune_core::color::Color;

/// A pressable byte range of a text element: a link, an @mention, a file chip. Attach with
/// `El::link` and handle with `El::on_link`. Its resting
/// look is whatever [`Span`]s cover it; [`LinkPaint`]s add the hover, pressed and focus looks.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    #[doc(hidden)]
    pub start: u32,
    #[doc(hidden)]
    pub end: u32,
    #[doc(hidden)]
    pub id: String,
    #[doc(hidden)]
    pub href: Option<String>,
    #[doc(hidden)]
    pub role: &'static str,
    #[doc(hidden)]
    pub label: Option<String>,
    #[doc(hidden)]
    pub hover: LinkPaint,
    #[doc(hidden)]
    pub pressed: Option<LinkPaint>,
    #[doc(hidden)]
    pub focused: Option<LinkPaint>,
    #[doc(hidden)]
    pub help: Option<String>,
}

impl Link {
    /// Bytes `range` of the text, reported to `on_link` as `id`. Its role is "link".
    pub fn new(range: std::ops::Range<usize>, id: impl Into<String>) -> Link {
        Link {
            start: range.start as u32,
            end: range.end as u32,
            id: id.into(),
            href: None,
            role: "link",
            label: None,
            hover: LinkPaint::default(),
            pressed: None,
            focused: None,
            help: None,
        }
    }
    /// Real address behind this link (such as an `http:`, `https:` or `mailto:` URL) when `id`
    /// is an internal key rather than a URL. Used by Rune's default link context menu
    /// (`Copy Link`) and accessibility metadata; an empty string sets none.
    ///
    /// ```
    /// use rune_text::Link;
    ///
    /// let link = Link::new(0..4, "doc-42").href("https://example.com/42");
    /// assert_eq!(link.href.as_deref(), Some("https://example.com/42"));
    /// ```
    pub fn href(mut self, url: impl Into<String>) -> Self {
        let url = url.into();
        self.href = (!url.is_empty()).then_some(url);
        self
    }
    /// Accessibility role, such as "button" for a file chip.
    pub fn role(mut self, role: &'static str) -> Self {
        self.role = role;
        self
    }
    /// Accessible name; the range's text by default.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }
    /// The look while the pointer is over it.
    pub fn hover(mut self, paint: LinkPaint) -> Self {
        self.hover = paint;
        self
    }
    /// The look while it is held down; the hover look by default.
    pub fn pressed(mut self, paint: LinkPaint) -> Self {
        self.pressed = Some(paint);
        self
    }
    /// The look while it has keyboard focus; the hover look by default, or an underline in
    /// its text colour when that is empty.
    pub fn focused(mut self, paint: LinkPaint) -> Self {
        self.focused = Some(paint);
        self
    }
    /// A tooltip for this link alone, as `El::help` is for an element:
    /// shown after the hover delay while the pointer rests on the link's glyphs, and hidden
    /// by a press, scroll, key or the pointer leaving them. An empty string sets none.
    pub fn help(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        self.help = (!text.is_empty()).then_some(text);
        self
    }
}

/// A link's look in one state, painted over its resting span style without reshaping. Unset
/// parts keep the span's own.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LinkPaint {
    #[doc(hidden)]
    pub color: Option<Color>,
    #[doc(hidden)]
    pub bg: Option<Color>,
    #[doc(hidden)]
    pub ring: Option<(Color, f32)>,
    #[doc(hidden)]
    pub underline: Option<Color>,
}

impl LinkPaint {
    pub fn new() -> LinkPaint {
        LinkPaint::default()
    }
    /// Glyph colour.
    pub fn color(mut self, c: Color) -> Self {
        self.color = Some(c);
        self
    }
    /// A rounded background behind each line of the range.
    pub fn bg(mut self, c: Color) -> Self {
        self.bg = Some(c);
        self
    }
    /// An inset `c` border ring `width` points wide inside the rounded background on each line.
    pub fn ring(mut self, c: Color, width: f32) -> Self {
        self.ring = (width > 0.0 && width.is_finite()).then_some((c, width));
        self
    }
    pub fn underline(mut self, c: Color) -> Self {
        self.underline = Some(c);
        self
    }
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.color.is_none() && self.bg.is_none() && self.ring.is_none() && self.underline.is_none()
    }
}
