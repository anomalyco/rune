//! Engine-facing POD layout, bidi-level, alignment, metric, feature, and inline-box types.

/// Horizontal alignment of lines within a paragraph container.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Alignment {
    #[default]
    Start = 0,
    End = 1,
    Left = 2,
    Center = 3,
    Right = 4,
    Justify = 5,
}

/// Fine-tuning options for [`Alignment`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AlignmentOptions {
    pub align_when_overflowing: bool,
    pub last_line_alignment: Option<Alignment>,
}

/// Paragraph base writing direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BaseDirection {
    #[default]
    Auto = 0,
    Ltr = 1,
    Rtl = 2,
}

/// UAX #9 bidirectional embedding level (`0..=125`; even = LTR, odd = RTL).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct BidiLevel(u8);

impl BidiLevel {
    pub const MAX: Self = Self(125);

    #[inline]
    pub const fn new(level: u8) -> Self {
        Self(level)
    }

    #[inline]
    pub const fn to_u8(self) -> u8 {
        self.0
    }

    #[inline]
    pub const fn is_ltr(self) -> bool {
        (self.0 & 1) == 0
    }

    #[inline]
    pub const fn is_rtl(self) -> bool {
        (self.0 & 1) != 0
    }
}

/// Axis-aligned rectangle in layout coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BoundingBox {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl BoundingBox {
    #[inline]
    pub const fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    #[inline]
    pub fn width(self) -> f32 {
        self.x1 - self.x0
    }

    #[inline]
    pub fn height(self) -> f32 {
        self.y1 - self.y0
    }
}

/// Reason a broken line terminated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BreakReason {
    #[default]
    None = 0,
    Regular = 1,
    Explicit = 2,
    Emergency = 3,
}

impl BreakReason {
    #[inline]
    pub const fn from_bits(bits: u8) -> Self {
        match bits & 0b11 {
            1 => Self::Regular,
            2 => Self::Explicit,
            3 => Self::Emergency,
            _ => Self::None,
        }
    }
}

/// OpenType font feature tag + value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Feature {
    pub tag: [u8; 4],
    pub value: u16,
}

impl Feature {
    #[inline]
    pub const fn new(tag: [u8; 4], value: u16) -> Self {
        Self { tag, value }
    }
}

/// OpenType variable font axis tag + user-space coordinate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Variation {
    pub tag: [u8; 4],
    pub value: f32,
}

impl Variation {
    #[inline]
    pub const fn new(tag: [u8; 4], value: f32) -> Self {
        Self { tag, value }
    }
}

/// CSS `line-height` specification.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    FontSizeRelative(f32),
    Absolute(f32),
    MetricsRelative(f32),
}

impl Default for LineHeight {
    fn default() -> Self {
        Self::MetricsRelative(1.0)
    }
}

impl LineHeight {
    /// Resolves to layout pixels identically to `parley::LineHeight::resolve`.
    #[inline]
    pub fn resolve(self, font_size: f32, metrics: &FontMetrics, quantize: bool) -> f32 {
        match self {
            Self::Absolute(px) => px,
            Self::FontSizeRelative(factor) => factor * font_size,
            Self::MetricsRelative(factor) if quantize => {
                (metrics.ascent.round() + metrics.descent.round() + metrics.leading.round()) * factor
            }
            Self::MetricsRelative(factor) => {
                (metrics.ascent + metrics.descent + metrics.leading) * factor
            }
        }
    }
}

/// CSS `alignment-baseline` component of `vertical-align`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlignmentBaseline {
    #[default]
    Baseline,
    TextTop,
    TextBottom,
    Middle,
}

/// CSS `baseline-shift` component of `vertical-align`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum BaselineShift {
    #[default]
    Zero,
    Length(f32),
    Sub,
    Super,
    Top,
    Bottom,
}

/// CSS `vertical-align` specification for a span or inline box.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VerticalAlign {
    pub alignment: AlignmentBaseline,
    pub shift: BaselineShift,
}

impl VerticalAlign {
    pub const BASELINE: Self = Self { alignment: AlignmentBaseline::Baseline, shift: BaselineShift::Zero };
    pub const MIDDLE: Self = Self { alignment: AlignmentBaseline::Middle, shift: BaselineShift::Zero };
    pub const TEXT_TOP: Self = Self { alignment: AlignmentBaseline::TextTop, shift: BaselineShift::Zero };
    pub const TEXT_BOTTOM: Self = Self { alignment: AlignmentBaseline::TextBottom, shift: BaselineShift::Zero };
    pub const TOP: Self = Self { alignment: AlignmentBaseline::Baseline, shift: BaselineShift::Top };
    pub const BOTTOM: Self = Self { alignment: AlignmentBaseline::Baseline, shift: BaselineShift::Bottom };

    #[inline]
    pub const fn length(px: f32) -> Self {
        Self { alignment: AlignmentBaseline::Baseline, shift: BaselineShift::Length(px) }
    }

    #[inline]
    pub const fn is_line_relative(self) -> bool {
        matches!(self.shift, BaselineShift::Top | BaselineShift::Bottom)
    }
}

/// Scaled typographic metrics for one font face at one size and variation location.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FontMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub leading: f32,
    pub underline_offset: f32,
    pub underline_size: f32,
    pub strikethrough_offset: f32,
    pub strikethrough_size: f32,
    pub cap_height: Option<f32>,
    pub x_height: Option<f32>,
}

impl FontMetrics {
    /// Default fallback metrics when no font face is available.
    #[inline]
    pub const fn fallback(font_size: f32) -> Self {
        Self {
            ascent: font_size * 0.8,
            descent: font_size * 0.2,
            leading: 0.0,
            underline_offset: 0.0,
            underline_size: 0.0,
            strikethrough_offset: 0.0,
            strikethrough_size: 0.0,
            cap_height: None,
            x_height: None,
        }
    }

}

/// Positioning behavior of an [`InlineBox`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InlineBoxKind {
    #[default]
    InFlow,
    OutOfFlow,
}

/// Atomic inline box embedded at a UTF-8 byte offset within a paragraph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineBox {
    pub id: u64,
    pub index: usize,
    pub width: f32,
    pub height: f32,
    pub baseline: Option<f32>,
    pub kind: InlineBoxKind,
    pub vertical_align: VerticalAlign,
    pub keep_with_prev: bool,
    pub keep_with_next: bool,
    pub transparent_break: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<InlineBox>() == 48);

impl InlineBox {
    #[inline]
    pub const fn new(id: u64, index: usize, width: f32, height: f32) -> Self {
        Self {
            id,
            index,
            width,
            height,
            baseline: None,
            kind: InlineBoxKind::InFlow,
            vertical_align: VerticalAlign {
                alignment: AlignmentBaseline::Baseline,
                shift: BaselineShift::Zero,
            },
            keep_with_prev: false,
            keep_with_next: false,
            transparent_break: false,
        }
    }

    /// True when this box is a zero-width, break-transparent in-flow box (with or without
    /// keep-with flags), so it never splits shaping segments and is placed against unbroken runs.
    #[inline]
    #[doc(hidden)]
    pub const fn is_transparent_overlay(self) -> bool {
        matches!(self.kind, InlineBoxKind::InFlow)
            && self.transparent_break
            && self.width == 0.0
    }
}
