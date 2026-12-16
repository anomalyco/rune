//! Core Unicode 17.0.0 enumerated properties and packed 8-byte [`CharProps`].

use crate::Script;
use crate::tables::{NONCHARACTER_RAW, PLANE14_IGNORABLE_RAW, PRIVATE_USE_RAW, UNASSIGNED_RAW};

/// Unicode `General_Category` (UAX #44).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
#[allow(missing_docs)]
pub enum GeneralCategory {
    #[default]
    Unassigned = 0,
    UppercaseLetter = 1,
    LowercaseLetter = 2,
    TitlecaseLetter = 3,
    ModifierLetter = 4,
    OtherLetter = 5,
    NonspacingMark = 6,
    EnclosingMark = 7,
    SpacingMark = 8,
    DecimalNumber = 9,
    LetterNumber = 10,
    OtherNumber = 11,
    SpaceSeparator = 12,
    LineSeparator = 13,
    ParagraphSeparator = 14,
    Control = 15,
    Format = 16,
    PrivateUse = 17,
    Surrogate = 18,
    DashPunctuation = 19,
    OpenPunctuation = 20,
    ClosePunctuation = 21,
    ConnectorPunctuation = 22,
    OtherPunctuation = 23,
    MathSymbol = 24,
    CurrencySymbol = 25,
    ModifierSymbol = 26,
    OtherSymbol = 27,
    InitialPunctuation = 28,
    FinalPunctuation = 29,
}

impl GeneralCategory {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Unassigned, 1 => Self::UppercaseLetter, 2 => Self::LowercaseLetter,
            3 => Self::TitlecaseLetter, 4 => Self::ModifierLetter, 5 => Self::OtherLetter,
            6 => Self::NonspacingMark, 7 => Self::EnclosingMark, 8 => Self::SpacingMark,
            9 => Self::DecimalNumber, 10 => Self::LetterNumber, 11 => Self::OtherNumber,
            12 => Self::SpaceSeparator, 13 => Self::LineSeparator, 14 => Self::ParagraphSeparator,
            15 => Self::Control, 16 => Self::Format, 17 => Self::PrivateUse,
            18 => Self::Surrogate, 19 => Self::DashPunctuation, 20 => Self::OpenPunctuation,
            21 => Self::ClosePunctuation, 22 => Self::ConnectorPunctuation,
            23 => Self::OtherPunctuation, 24 => Self::MathSymbol, 25 => Self::CurrencySymbol,
            26 => Self::ModifierSymbol, 27 => Self::OtherSymbol, 28 => Self::InitialPunctuation,
            29 => Self::FinalPunctuation,
            _ => Self::Unassigned,
        }
    }

    /// Returns `true` for `NonspacingMark` (`Mn`), `SpacingMark` (`Mc`), or `EnclosingMark` (`Me`).
    #[inline(always)]
    pub const fn is_mark(self) -> bool {
        matches!(self, Self::NonspacingMark | Self::SpacingMark | Self::EnclosingMark)
    }
}

/// Unicode `East_Asian_Width` (UAX #11).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
#[allow(missing_docs)]
pub enum EastAsianWidth {
    #[default]
    Neutral = 0,
    Ambiguous = 1,
    Halfwidth = 2,
    Fullwidth = 3,
    Narrow = 4,
    Wide = 5,
}

impl EastAsianWidth {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Ambiguous, 2 => Self::Halfwidth, 3 => Self::Fullwidth,
            4 => Self::Narrow, 5 => Self::Wide,
            _ => Self::Neutral,
        }
    }

    /// Returns `true` for UAX #14 `$EastAsian` (`Fullwidth | Wide | Halfwidth`).
    #[inline(always)]
    pub const fn is_east_asian(self) -> bool {
        matches!(self, Self::Fullwidth | Self::Wide | Self::Halfwidth)
    }
}

/// Unicode `Bidi_Class` (UAX #9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
#[allow(missing_docs)]
pub enum BidiClass {
    #[default]
    LeftToRight = 0,
    RightToLeft = 1,
    EuropeanNumber = 2,
    EuropeanSeparator = 3,
    EuropeanTerminator = 4,
    ArabicNumber = 5,
    CommonSeparator = 6,
    ParagraphSeparator = 7,
    SegmentSeparator = 8,
    WhiteSpace = 9,
    OtherNeutral = 10,
    LeftToRightEmbedding = 11,
    LeftToRightOverride = 12,
    ArabicLetter = 13,
    RightToLeftEmbedding = 14,
    RightToLeftOverride = 15,
    PopDirectionalFormat = 16,
    NonspacingMark = 17,
    BoundaryNeutral = 18,
    FirstStrongIsolate = 19,
    LeftToRightIsolate = 20,
    RightToLeftIsolate = 21,
    PopDirectionalIsolate = 22,
}

impl BidiClass {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::LeftToRight, 1 => Self::RightToLeft, 2 => Self::EuropeanNumber,
            3 => Self::EuropeanSeparator, 4 => Self::EuropeanTerminator, 5 => Self::ArabicNumber,
            6 => Self::CommonSeparator, 7 => Self::ParagraphSeparator, 8 => Self::SegmentSeparator,
            9 => Self::WhiteSpace, 10 => Self::OtherNeutral, 11 => Self::LeftToRightEmbedding,
            12 => Self::LeftToRightOverride, 13 => Self::ArabicLetter,
            14 => Self::RightToLeftEmbedding, 15 => Self::RightToLeftOverride,
            16 => Self::PopDirectionalFormat, 17 => Self::NonspacingMark,
            18 => Self::BoundaryNeutral, 19 => Self::FirstStrongIsolate,
            20 => Self::LeftToRightIsolate, 21 => Self::RightToLeftIsolate,
            22 => Self::PopDirectionalIsolate,
            _ => Self::LeftToRight,
        }
    }
}

/// Unicode `Indic_Conjunct_Break` (`InCB`, UAX #29 GB9c).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
#[allow(missing_docs)]
pub enum IndicConjunctBreak {
    #[default]
    None = 0,
    Consonant = 1,
    Extend = 2,
    Linker = 3,
}

impl IndicConjunctBreak {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Consonant, 2 => Self::Extend, 3 => Self::Linker,
            _ => Self::None,
        }
    }
}

/// Unicode `Grapheme_Cluster_Break` (UAX #29).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
#[allow(missing_docs)]
pub enum GraphemeClusterBreak {
    #[default]
    Other = 0,
    Control = 1,
    CR = 2,
    Extend = 3,
    L = 4,
    LF = 5,
    LV = 6,
    LVT = 7,
    T = 8,
    V = 9,
    SpacingMark = 10,
    Prepend = 11,
    RegionalIndicator = 12,
    EBase = 13,
    EBaseGAZ = 14,
    EModifier = 15,
    GlueAfterZwj = 16,
    ZWJ = 17,
}

impl GraphemeClusterBreak {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Control, 2 => Self::CR, 3 => Self::Extend, 4 => Self::L,
            5 => Self::LF, 6 => Self::LV, 7 => Self::LVT, 8 => Self::T, 9 => Self::V,
            10 => Self::SpacingMark, 11 => Self::Prepend, 12 => Self::RegionalIndicator,
            13 => Self::EBase, 14 => Self::EBaseGAZ, 15 => Self::EModifier,
            16 => Self::GlueAfterZwj, 17 => Self::ZWJ,
            _ => Self::Other,
        }
    }
}

/// Unicode `Word_Break` (UAX #29).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
#[allow(missing_docs)]
pub enum WordBreak {
    #[default]
    Other = 0,
    ALetter = 1,
    Format = 2,
    Katakana = 3,
    MidLetter = 4,
    MidNum = 5,
    Numeric = 6,
    ExtendNumLet = 7,
    CR = 8,
    Extend = 9,
    LF = 10,
    MidNumLet = 11,
    Newline = 12,
    RegionalIndicator = 13,
    HebrewLetter = 14,
    SingleQuote = 15,
    DoubleQuote = 16,
    EBase = 17,
    EBaseGAZ = 18,
    EModifier = 19,
    GlueAfterZwj = 20,
    ZWJ = 21,
    WSegSpace = 22,
}

impl WordBreak {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::ALetter, 2 => Self::Format, 3 => Self::Katakana, 4 => Self::MidLetter,
            5 => Self::MidNum, 6 => Self::Numeric, 7 => Self::ExtendNumLet, 8 => Self::CR,
            9 => Self::Extend, 10 => Self::LF, 11 => Self::MidNumLet, 12 => Self::Newline,
            13 => Self::RegionalIndicator, 14 => Self::HebrewLetter, 15 => Self::SingleQuote,
            16 => Self::DoubleQuote, 17 => Self::EBase, 18 => Self::EBaseGAZ,
            19 => Self::EModifier, 20 => Self::GlueAfterZwj, 21 => Self::ZWJ,
            22 => Self::WSegSpace,
            _ => Self::Other,
        }
    }
}

/// Unicode 17.0.0 `Line_Break` (UAX #14, including `UnambiguousHyphen` / `HH`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
#[allow(missing_docs)]
pub enum LineBreakClass {
    #[default]
    Unknown = 0,
    Ambiguous = 1,
    Alphabetic = 2,
    BreakBoth = 3,
    BreakAfter = 4,
    BreakBefore = 5,
    MandatoryBreak = 6,
    ContingentBreak = 7,
    ClosePunctuation = 8,
    CombiningMark = 9,
    CarriageReturn = 10,
    Exclamation = 11,
    Glue = 12,
    Hyphen = 13,
    Ideographic = 14,
    Inseparable = 15,
    InfixNumeric = 16,
    LineFeed = 17,
    Nonstarter = 18,
    Numeric = 19,
    OpenPunctuation = 20,
    PostfixNumeric = 21,
    PrefixNumeric = 22,
    Quotation = 23,
    ComplexContext = 24,
    Surrogate = 25,
    Space = 26,
    BreakSymbols = 27,
    ZWSpace = 28,
    NextLine = 29,
    WordJoiner = 30,
    H2 = 31,
    H3 = 32,
    JL = 33,
    JT = 34,
    JV = 35,
    CloseParenthesis = 36,
    ConditionalJapaneseStarter = 37,
    HebrewLetter = 38,
    RegionalIndicator = 39,
    EBase = 40,
    EModifier = 41,
    ZWJ = 42,
    Aksara = 43,
    AksaraPrebase = 44,
    AksaraStart = 45,
    ViramaFinal = 46,
    Virama = 47,
    UnambiguousHyphen = 48,
}

#[allow(non_upper_case_globals, missing_docs)]
impl LineBreakClass {
    pub const XX: Self = Self::Unknown;
    pub const AI: Self = Self::Ambiguous;
    pub const AL: Self = Self::Alphabetic;
    pub const B2: Self = Self::BreakBoth;
    pub const BA: Self = Self::BreakAfter;
    pub const BB: Self = Self::BreakBefore;
    pub const BK: Self = Self::MandatoryBreak;
    pub const CB: Self = Self::ContingentBreak;
    pub const CL: Self = Self::ClosePunctuation;
    pub const CM: Self = Self::CombiningMark;
    pub const CR: Self = Self::CarriageReturn;
    pub const EX: Self = Self::Exclamation;
    pub const GL: Self = Self::Glue;
    pub const HY: Self = Self::Hyphen;
    pub const ID: Self = Self::Ideographic;
    pub const IN: Self = Self::Inseparable;
    pub const IS: Self = Self::InfixNumeric;
    pub const LF: Self = Self::LineFeed;
    pub const NS: Self = Self::Nonstarter;
    pub const NU: Self = Self::Numeric;
    pub const OP: Self = Self::OpenPunctuation;
    pub const PO: Self = Self::PostfixNumeric;
    pub const PR: Self = Self::PrefixNumeric;
    pub const QU: Self = Self::Quotation;
    pub const SA: Self = Self::ComplexContext;
    pub const SG: Self = Self::Surrogate;
    pub const SP: Self = Self::Space;
    pub const SY: Self = Self::BreakSymbols;
    pub const ZW: Self = Self::ZWSpace;
    pub const NL: Self = Self::NextLine;
    pub const WJ: Self = Self::WordJoiner;
    pub const CP: Self = Self::CloseParenthesis;
    pub const CJ: Self = Self::ConditionalJapaneseStarter;
    pub const HL: Self = Self::HebrewLetter;
    pub const RI: Self = Self::RegionalIndicator;
    pub const EB: Self = Self::EBase;
    pub const EM: Self = Self::EModifier;
    pub const AK: Self = Self::Aksara;
    pub const AP: Self = Self::AksaraPrebase;
    pub const AS: Self = Self::AksaraStart;
    pub const VF: Self = Self::ViramaFinal;
    pub const VI: Self = Self::Virama;
    pub const HH: Self = Self::UnambiguousHyphen;

    #[inline(always)]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Ambiguous, 2 => Self::Alphabetic, 3 => Self::BreakBoth,
            4 => Self::BreakAfter, 5 => Self::BreakBefore, 6 => Self::MandatoryBreak,
            7 => Self::ContingentBreak, 8 => Self::ClosePunctuation, 9 => Self::CombiningMark,
            10 => Self::CarriageReturn, 11 => Self::Exclamation, 12 => Self::Glue,
            13 => Self::Hyphen, 14 => Self::Ideographic, 15 => Self::Inseparable,
            16 => Self::InfixNumeric, 17 => Self::LineFeed, 18 => Self::Nonstarter,
            19 => Self::Numeric, 20 => Self::OpenPunctuation, 21 => Self::PostfixNumeric,
            22 => Self::PrefixNumeric, 23 => Self::Quotation, 24 => Self::ComplexContext,
            25 => Self::Surrogate, 26 => Self::Space, 27 => Self::BreakSymbols,
            28 => Self::ZWSpace, 29 => Self::NextLine, 30 => Self::WordJoiner,
            31 => Self::H2, 32 => Self::H3, 33 => Self::JL, 34 => Self::JT, 35 => Self::JV,
            36 => Self::CloseParenthesis, 37 => Self::ConditionalJapaneseStarter,
            38 => Self::HebrewLetter, 39 => Self::RegionalIndicator, 40 => Self::EBase,
            41 => Self::EModifier, 42 => Self::ZWJ, 43 => Self::Aksara,
            44 => Self::AksaraPrebase, 45 => Self::AksaraStart, 46 => Self::ViramaFinal,
            47 => Self::Virama, 48 => Self::UnambiguousHyphen,
            _ => Self::Unknown,
        }
    }
}

/// All 15 per-scalar Unicode properties packed into one 8-byte aligned word.
///
/// Bit layout:
/// - `0..8`: `Script` (`0..=212`)
/// - `8..13`: `GeneralCategory` (`0..=29`)
/// - `13..16`: `EastAsianWidth` (`0..=5`)
/// - `16..21`: `BidiClass` (`0..=22`)
/// - `21..23`: `IndicConjunctBreak` (`0..=3`)
/// - `23`: `bidi_mirrored`
/// - `24..29`: `GraphemeClusterBreak` (`0..=17`)
/// - `29..34`: `WordBreak` (`0..=22`)
/// - `34..40`: `LineBreakClass` (`0..=48`)
/// - `40..47`: `Emoji`, `Emoji_Presentation`, `Emoji_Modifier`, `Emoji_Modifier_Base`,
///   `Extended_Pictographic`, `Variation_Selector`, `Regional_Indicator`
/// - `47..51`: `XID_Start`, `XID_Continue`, `ID_Start`, `ID_Continue`
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CharProps(u64);

#[allow(missing_docs)]
impl CharProps {
    pub const UNASSIGNED: Self = Self(UNASSIGNED_RAW);
    pub const NONCHARACTER: Self = Self(NONCHARACTER_RAW);
    pub const PLANE14_IGNORABLE: Self = Self(PLANE14_IGNORABLE_RAW);
    pub const PRIVATE_USE: Self = Self(PRIVATE_USE_RAW);

    #[inline(always)]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    #[inline(always)]
    pub const fn to_raw(self) -> u64 {
        self.0
    }

    #[inline(always)]
    pub const fn script(self) -> Script {
        Script::from_u8((self.0 & 0xFF) as u8)
    }

    #[inline(always)]
    pub const fn general_category(self) -> GeneralCategory {
        GeneralCategory::from_u8(((self.0 >> 8) & 0x1F) as u8)
    }

    #[inline(always)]
    pub const fn east_asian_width(self) -> EastAsianWidth {
        EastAsianWidth::from_u8(((self.0 >> 13) & 0x07) as u8)
    }

    #[inline(always)]
    pub const fn bidi_class(self) -> BidiClass {
        BidiClass::from_u8(((self.0 >> 16) & 0x1F) as u8)
    }

    #[inline(always)]
    pub const fn indic_conjunct_break(self) -> IndicConjunctBreak {
        IndicConjunctBreak::from_u8(((self.0 >> 21) & 0x03) as u8)
    }

    #[inline(always)]
    pub const fn is_bidi_mirrored(self) -> bool {
        ((self.0 >> 23) & 1) != 0
    }

    #[inline(always)]
    pub const fn grapheme_cluster_break(self) -> GraphemeClusterBreak {
        GraphemeClusterBreak::from_u8(((self.0 >> 24) & 0x1F) as u8)
    }

    #[inline(always)]
    pub const fn word_break(self) -> WordBreak {
        WordBreak::from_u8(((self.0 >> 29) & 0x1F) as u8)
    }

    #[inline(always)]
    pub const fn line_break_class(self) -> LineBreakClass {
        LineBreakClass::from_u8(((self.0 >> 34) & 0x3F) as u8)
    }

    #[inline(always)]
    pub const fn is_emoji(self) -> bool {
        ((self.0 >> 40) & 1) != 0
    }

    #[inline(always)]
    pub const fn is_emoji_presentation(self) -> bool {
        ((self.0 >> 41) & 1) != 0
    }

    #[inline(always)]
    pub const fn is_emoji_modifier(self) -> bool {
        ((self.0 >> 42) & 1) != 0
    }

    #[inline(always)]
    pub const fn is_emoji_modifier_base(self) -> bool {
        ((self.0 >> 43) & 1) != 0
    }

    #[inline(always)]
    pub const fn is_extended_pictographic(self) -> bool {
        ((self.0 >> 44) & 1) != 0
    }

    #[inline(always)]
    pub const fn is_variation_selector(self) -> bool {
        ((self.0 >> 45) & 1) != 0
    }

    #[inline(always)]
    pub const fn is_regional_indicator(self) -> bool {
        ((self.0 >> 46) & 1) != 0
    }

    #[inline(always)]
    pub const fn is_xid_start(self) -> bool {
        ((self.0 >> 47) & 1) != 0
    }

    #[inline(always)]
    pub const fn is_xid_continue(self) -> bool {
        ((self.0 >> 48) & 1) != 0
    }

    #[inline(always)]
    pub const fn is_id_start(self) -> bool {
        ((self.0 >> 49) & 1) != 0
    }

    #[inline(always)]
    pub const fn is_id_continue(self) -> bool {
        ((self.0 >> 50) & 1) != 0
    }
}
