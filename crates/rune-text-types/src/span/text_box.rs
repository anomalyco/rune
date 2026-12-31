//! Block-edge trimming types (`El::text_box_trim` / `El::text_box_edge`).

/// Which block edges of a text element or text input to trim (`El::text_box_trim`), matching CSS
/// `text-box-trim`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TextBoxTrim {
    /// Keep the full line boxes and half-leading (default).
    #[default]
    None,
    /// Trim the space above the first line to the configured [`TextBoxOver`] edge.
    Start,
    /// Trim the space below the last line to the configured [`TextBoxUnder`] edge.
    End,
    /// Trim both above the first line and below the last line.
    Both,
}

impl TextBoxTrim {
    /// Whether this mode trims the space above the first line.
    #[inline]
    pub const fn trims_start(self) -> bool {
        matches!(self, Self::Start | Self::Both)
    }

    /// Whether this mode trims the space below the last line.
    #[inline]
    pub const fn trims_end(self) -> bool {
        matches!(self, Self::End | Self::Both)
    }
}

/// Metric used for the over (top) edge when [`TextBoxTrim`] trims the first line, matching CSS
/// `text-box-edge`'s over component plus Rune's [`Self::Content`] extension.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TextBoxOver {
    /// The primary font's ascent, removing half-leading above it (default).
    #[default]
    Text,
    /// The primary font's cap height (OS/2 `sCapHeight`, falling back to `0.7 * font_size`).
    Cap,
    /// The primary font's x-height (OS/2 `sxHeight`, falling back to `0.56 * ascent`).
    Ex,
    /// The highest font-metric ascent or in-flow inline box top on the first line (including
    /// larger or baseline-shifted spans), never trimming past the primary font's ascent.
    Content,
}

/// Metric used for the under (bottom) edge when [`TextBoxTrim`] trims the last line, matching CSS
/// `text-box-edge`'s under component plus Rune's [`Self::Content`] extension.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TextBoxUnder {
    /// The primary font's descent, removing half-leading below it (default).
    #[default]
    Text,
    /// The alphabetic baseline, trimming descender space and half-leading below it.
    Alphabetic,
    /// The lowest font-metric descent or in-flow inline box bottom on the last visible line
    /// (including larger or baseline-shifted spans), never trimming past the primary font's
    /// descent.
    Content,
}

/// Over and under font-metric edges paired with [`TextBoxTrim`] (`El::text_box_edge`), matching
/// CSS `text-box-edge` plus [`Self::CONTENT`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextBoxEdge {
    /// Edge above the first line's baseline.
    pub over: TextBoxOver,
    /// Edge below the last line's baseline.
    pub under: TextBoxUnder,
}

impl TextBoxEdge {
    /// Default `text text` edge pair (font ascent and descent, trimming only half-leading).
    pub const TEXT: Self = Self { over: TextBoxOver::Text, under: TextBoxUnder::Text };
    /// `content content` edge pair (keeps taller runs and in-flow inline boxes inside the trimmed
    /// first and last lines while preserving inter-line spacing).
    pub const CONTENT: Self = Self { over: TextBoxOver::Content, under: TextBoxUnder::Content };
    /// `cap alphabetic` edge pair (cap height to alphabetic baseline).
    pub const CAP_ALPHABETIC: Self = Self { over: TextBoxOver::Cap, under: TextBoxUnder::Alphabetic };
    /// `ex alphabetic` edge pair (x-height to alphabetic baseline).
    pub const EX_ALPHABETIC: Self = Self { over: TextBoxOver::Ex, under: TextBoxUnder::Alphabetic };

    /// Creates a `TextBoxEdge` from explicit `over` and `under` metrics.
    #[inline]
    pub const fn new(over: TextBoxOver, under: TextBoxUnder) -> Self {
        Self { over, under }
    }
}
