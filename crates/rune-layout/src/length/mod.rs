//! Compact CSS length values, grid track sizing definitions, and placement tokens.

mod grid;
mod helpers;

pub use grid::*;
pub use helpers::*;

/// Tagged 64-bit length primitive (4-byte value + 1-byte tag, padded to 8 bytes; zero `calc` pointers).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompactLength {
    value: f32,
    tag: u8,
}

impl CompactLength {
    pub const LENGTH_TAG: u8 = 0;
    pub const PERCENT_TAG: u8 = 1;
    pub const AUTO_TAG: u8 = 2;
    pub const MIN_CONTENT_TAG: u8 = 3;
    pub const MAX_CONTENT_TAG: u8 = 4;
    pub const FIT_CONTENT_PX_TAG: u8 = 5;
    pub const FIT_CONTENT_PERCENT_TAG: u8 = 6;
    pub const FIT_CONTENT_KEYWORD_TAG: u8 = 7;
    pub const STRETCH_TAG: u8 = 8;
    pub const CONTENT_TAG: u8 = 9;
    pub const FR_TAG: u8 = 10;

    pub const ZERO: Self = Self::length(0.0);
    pub const AUTO: Self = Self { value: 0.0, tag: Self::AUTO_TAG };
    pub const MIN_CONTENT: Self = Self { value: 0.0, tag: Self::MIN_CONTENT_TAG };
    pub const MAX_CONTENT: Self = Self { value: 0.0, tag: Self::MAX_CONTENT_TAG };
    pub const FIT_CONTENT: Self = Self { value: 0.0, tag: Self::FIT_CONTENT_KEYWORD_TAG };
    pub const STRETCH: Self = Self { value: 0.0, tag: Self::STRETCH_TAG };
    pub const CONTENT: Self = Self { value: 0.0, tag: Self::CONTENT_TAG };

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn length(value: f32) -> Self {
        Self { value, tag: Self::LENGTH_TAG }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn percent(value: f32) -> Self {
        Self { value, tag: Self::PERCENT_TAG }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn fr(value: f32) -> Self {
        Self { value, tag: Self::FR_TAG }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn fit_content_px(value: f32) -> Self {
        Self { value, tag: Self::FIT_CONTENT_PX_TAG }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn fit_content_percent(value: f32) -> Self {
        Self { value, tag: Self::FIT_CONTENT_PERCENT_TAG }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn from_raw(value: f32, tag: u8) -> Self {
        Self { value, tag }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn tag(self) -> u8 {
        self.tag
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn value(self) -> f32 {
        self.value
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_length(self) -> bool {
        self.tag == Self::LENGTH_TAG
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_percent(self) -> bool {
        self.tag == Self::PERCENT_TAG
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn uses_percentage(self) -> bool {
        self.tag == Self::PERCENT_TAG || self.tag == Self::FIT_CONTENT_PERCENT_TAG
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_auto(self) -> bool {
        self.tag == Self::AUTO_TAG
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_fr(self) -> bool {
        self.tag == Self::FR_TAG
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_fit_content(self) -> bool {
        matches!(
            self.tag,
            Self::FIT_CONTENT_PX_TAG | Self::FIT_CONTENT_PERCENT_TAG | Self::FIT_CONTENT_KEYWORD_TAG
        )
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_min_content(self) -> bool {
        self.tag == Self::MIN_CONTENT_TAG
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_max_content(self) -> bool {
        self.tag == Self::MAX_CONTENT_TAG
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_stretch(self) -> bool {
        self.tag == Self::STRETCH_TAG
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_content(self) -> bool {
        self.tag == Self::CONTENT_TAG
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_intrinsic(self) -> bool {
        matches!(
            self.tag,
            Self::AUTO_TAG
                | Self::MIN_CONTENT_TAG
                | Self::MAX_CONTENT_TAG
                | Self::FIT_CONTENT_PX_TAG
                | Self::FIT_CONTENT_PERCENT_TAG
                | Self::FIT_CONTENT_KEYWORD_TAG
        )
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_sizing_keyword(self) -> bool {
        matches!(
            self.tag,
            Self::MIN_CONTENT_TAG
                | Self::MAX_CONTENT_TAG
                | Self::FIT_CONTENT_PX_TAG
                | Self::FIT_CONTENT_PERCENT_TAG
                | Self::FIT_CONTENT_KEYWORD_TAG
                | Self::STRETCH_TAG
        )
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn resolve_to_option(self, context: Option<f32>) -> Option<f32> {
        match self.tag {
            Self::LENGTH_TAG => Some(self.value),
            Self::PERCENT_TAG => context.map(|c| self.value * c),
            _ => None,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn resolve_or_zero(self, context: Option<f32>) -> f32 {
        self.resolve_to_option(context).unwrap_or(0.0)
    }
}

/// CSS `<length-percentage>` (`Length` or `Percent`).
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(transparent)]
pub struct LengthPercentage(CompactLength);

/// Short alias for [`LengthPercentage`].
pub type Lp = LengthPercentage;

impl Default for LengthPercentage {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn default() -> Self {
        Self::ZERO
    }
}

impl LengthPercentage {
    pub const ZERO: Self = Self(CompactLength::ZERO);

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn length(v: f32) -> Self {
        Self(CompactLength::length(v))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn percent(v: f32) -> Self {
        Self(CompactLength::percent(v))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn from_raw(raw: CompactLength) -> Self {
        Self(raw)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn into_raw(self) -> CompactLength {
        self.0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn tag(self) -> u8 {
        self.0.tag
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn value(self) -> f32 {
        self.0.value
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn resolve_to_option(self, context: Option<f32>) -> Option<f32> {
        self.0.resolve_to_option(context)
    }
}

/// CSS `<length-percentage> | auto` (plus intrinsic sizing keywords for `min-size`/`max-size`).
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(transparent)]
pub struct LengthPercentageAuto(CompactLength);

/// Short alias for [`LengthPercentageAuto`].
pub type Lpa = LengthPercentageAuto;

/// Expanded view of [`LengthPercentageAuto`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExpandedLengthPercentageAuto {
    Length(f32),
    Percent(f32),
    Auto,
    MinContent,
    MaxContent,
    FitContent,
    FitContentPx(f32),
    FitContentPercent(f32),
    Stretch,
}

impl Default for LengthPercentageAuto {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn default() -> Self {
        Self::AUTO
    }
}

impl From<LengthPercentage> for LengthPercentageAuto {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from(v: LengthPercentage) -> Self {
        Self(v.0)
    }
}

impl LengthPercentageAuto {
    pub const ZERO: Self = Self(CompactLength::ZERO);
    pub const AUTO: Self = Self(CompactLength::AUTO);

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn length(v: f32) -> Self {
        Self(CompactLength::length(v))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn percent(v: f32) -> Self {
        Self(CompactLength::percent(v))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn auto() -> Self {
        Self::AUTO
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn from_raw(raw: CompactLength) -> Self {
        Self(raw)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn into_raw(self) -> CompactLength {
        self.0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn tag(self) -> u8 {
        self.0.tag
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn value(self) -> f32 {
        self.0.value
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_auto(self) -> bool {
        self.0.is_auto()
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn expand(self) -> ExpandedLengthPercentageAuto {
        match self.0.tag {
            CompactLength::LENGTH_TAG => ExpandedLengthPercentageAuto::Length(self.0.value),
            CompactLength::PERCENT_TAG => ExpandedLengthPercentageAuto::Percent(self.0.value),
            CompactLength::MIN_CONTENT_TAG => ExpandedLengthPercentageAuto::MinContent,
            CompactLength::MAX_CONTENT_TAG => ExpandedLengthPercentageAuto::MaxContent,
            CompactLength::FIT_CONTENT_PX_TAG => {
                ExpandedLengthPercentageAuto::FitContentPx(self.0.value)
            }
            CompactLength::FIT_CONTENT_PERCENT_TAG => {
                ExpandedLengthPercentageAuto::FitContentPercent(self.0.value)
            }
            CompactLength::FIT_CONTENT_KEYWORD_TAG => ExpandedLengthPercentageAuto::FitContent,
            CompactLength::STRETCH_TAG => ExpandedLengthPercentageAuto::Stretch,
            _ => ExpandedLengthPercentageAuto::Auto,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn resolve_to_option(self, context: Option<f32>) -> Option<f32> {
        self.0.resolve_to_option(context)
    }
}

/// CSS `<dimension>` (`Length`, `Percent`, `Auto`, intrinsic sizing keywords, `Stretch`, `Content`).
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(transparent)]
pub struct Dimension(CompactLength);

/// Short alias for [`Dimension`].
pub type Dim = Dimension;

/// Expanded view of [`Dimension`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExpandedDimension {
    Length(f32),
    Percent(f32),
    Auto,
    MinContent,
    MaxContent,
    FitContent,
    FitContentPx(f32),
    FitContentPercent(f32),
    Stretch,
    Content,
}

impl Default for Dimension {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn default() -> Self {
        Self::AUTO
    }
}

impl From<LengthPercentage> for Dimension {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from(v: LengthPercentage) -> Self {
        Self(v.0)
    }
}

impl From<LengthPercentageAuto> for Dimension {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from(v: LengthPercentageAuto) -> Self {
        Self(v.0)
    }
}

impl Dimension {
    pub const ZERO: Self = Self(CompactLength::ZERO);
    pub const AUTO: Self = Self(CompactLength::AUTO);
    pub const MIN_CONTENT: Self = Self(CompactLength::MIN_CONTENT);
    pub const MAX_CONTENT: Self = Self(CompactLength::MAX_CONTENT);
    pub const FIT_CONTENT: Self = Self(CompactLength::FIT_CONTENT);
    pub const STRETCH: Self = Self(CompactLength::STRETCH);
    pub const CONTENT: Self = Self(CompactLength::CONTENT);

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn length(v: f32) -> Self {
        Self(CompactLength::length(v))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn percent(v: f32) -> Self {
        Self(CompactLength::percent(v))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn auto() -> Self {
        Self::AUTO
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn min_content() -> Self {
        Self::MIN_CONTENT
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn max_content() -> Self {
        Self::MAX_CONTENT
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn fit_content() -> Self {
        Self::FIT_CONTENT
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn fit_content_px(v: f32) -> Self {
        Self(CompactLength::fit_content_px(v))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn fit_content_percent(v: f32) -> Self {
        Self(CompactLength::fit_content_percent(v))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn stretch() -> Self {
        Self::STRETCH
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn content() -> Self {
        Self::CONTENT
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn from_raw(raw: CompactLength) -> Self {
        Self(raw)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn into_raw(self) -> CompactLength {
        self.0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn tag(self) -> u8 {
        self.0.tag
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn value(self) -> f32 {
        self.0.value
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_auto(self) -> bool {
        self.0.is_auto()
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_stretch(self) -> bool {
        self.0.is_stretch()
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_content(self) -> bool {
        self.0.is_content()
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_sizing_keyword(self) -> bool {
        self.0.is_sizing_keyword()
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn expand(self) -> ExpandedDimension {
        match self.0.tag {
            CompactLength::LENGTH_TAG => ExpandedDimension::Length(self.0.value),
            CompactLength::PERCENT_TAG => ExpandedDimension::Percent(self.0.value),
            CompactLength::MIN_CONTENT_TAG => ExpandedDimension::MinContent,
            CompactLength::MAX_CONTENT_TAG => ExpandedDimension::MaxContent,
            CompactLength::FIT_CONTENT_PX_TAG => ExpandedDimension::FitContentPx(self.0.value),
            CompactLength::FIT_CONTENT_PERCENT_TAG => {
                ExpandedDimension::FitContentPercent(self.0.value)
            }
            CompactLength::FIT_CONTENT_KEYWORD_TAG => ExpandedDimension::FitContent,
            CompactLength::STRETCH_TAG => ExpandedDimension::Stretch,
            CompactLength::CONTENT_TAG => ExpandedDimension::Content,
            _ => ExpandedDimension::Auto,
        }
    }
}
