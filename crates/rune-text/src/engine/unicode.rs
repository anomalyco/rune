//! Constant `icu_properties` maps, 3-bit [`Whitespace`] classification, ISO 15924 script
//! conversion, and compact UTS #51 emoji sequence DFA (replacing `parley_data` + `parley_emoji`).

#![forbid(unsafe_code)]

use icu_properties::props::{
    BidiClass, BidiMirroringGlyph, Emoji, EmojiModifier, EmojiModifierBase, EmojiPresentation,
    ExtendedPictographic, GeneralCategory, GraphemeClusterBreak, RegionalIndicator,
    Script as IcuScript, VariationSelector,
};
use icu_properties::{CodePointMapData, CodePointSetData, PropertyNamesShort};

use crate::fonts::locale::Script;

/// 3-bit whitespace class matching CSS Text 4 and Unicode `White_Space`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Whitespace {
    #[default]
    None = 0,
    Space = 1,
    NoBreakSpace = 2,
    IdeographicSpace = 3,
    OtherSpaceSeparator = 4,
    Tab = 5,
    Newline = 6,
    ControlWhitespace = 7,
}

impl Whitespace {
    #[inline]
    pub const fn from_char(c: char) -> Self {
        match c {
            ' ' => Self::Space,
            '\u{00A0}' => Self::NoBreakSpace,
            '\u{3000}' => Self::IdeographicSpace,
            '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' => {
                Self::OtherSpaceSeparator
            }
            '\t' => Self::Tab,
            '\n' | '\r' | '\u{2028}' | '\u{2029}' => Self::Newline,
            '\u{000B}' | '\u{000C}' | '\u{0085}' => Self::ControlWhitespace,
            _ => Self::None,
        }
    }

    #[inline]
    pub const fn from_bits(bits: u8) -> Self {
        match bits & 0b111 {
            1 => Self::Space,
            2 => Self::NoBreakSpace,
            3 => Self::IdeographicSpace,
            4 => Self::OtherSpaceSeparator,
            5 => Self::Tab,
            6 => Self::Newline,
            7 => Self::ControlWhitespace,
            _ => Self::None,
        }
    }

    #[inline]
    pub const fn to_bits(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn is_space_or_nbsp(self) -> bool {
        matches!(self, Self::Space | Self::NoBreakSpace)
    }

    #[inline]
    pub const fn is_whitespace(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Zero-cost borrowed handle to compiled `icu_properties` tables.
#[derive(Clone, Copy)]
pub struct UnicodeData {
    script: icu_properties::CodePointMapDataBorrowed<'static, IcuScript>,
    gc: icu_properties::CodePointMapDataBorrowed<'static, GeneralCategory>,
    bidi: icu_properties::CodePointMapDataBorrowed<'static, BidiClass>,
    bracket: icu_properties::CodePointMapDataBorrowed<'static, BidiMirroringGlyph>,
    gcb: icu_properties::CodePointMapDataBorrowed<'static, GraphemeClusterBreak>,
    emoji: icu_properties::CodePointSetDataBorrowed<'static>,
    emoji_pres: icu_properties::CodePointSetDataBorrowed<'static>,
    emoji_mod: icu_properties::CodePointSetDataBorrowed<'static>,
    emoji_mod_base: icu_properties::CodePointSetDataBorrowed<'static>,
    ext_pict: icu_properties::CodePointSetDataBorrowed<'static>,
    var_sel: icu_properties::CodePointSetDataBorrowed<'static>,
    reg_ind: icu_properties::CodePointSetDataBorrowed<'static>,
}

impl Default for UnicodeData {
    fn default() -> Self {
        Self::new()
    }
}

impl UnicodeData {
    #[inline]
    pub const fn new() -> Self {
        Self {
            script: CodePointMapData::<IcuScript>::new(),
            gc: CodePointMapData::<GeneralCategory>::new(),
            bidi: CodePointMapData::<BidiClass>::new(),
            bracket: CodePointMapData::<BidiMirroringGlyph>::new(),
            gcb: CodePointMapData::<GraphemeClusterBreak>::new(),
            emoji: CodePointSetData::new::<Emoji>(),
            emoji_pres: CodePointSetData::new::<EmojiPresentation>(),
            emoji_mod: CodePointSetData::new::<EmojiModifier>(),
            emoji_mod_base: CodePointSetData::new::<EmojiModifierBase>(),
            ext_pict: CodePointSetData::new::<ExtendedPictographic>(),
            var_sel: CodePointSetData::new::<VariationSelector>(),
            reg_ind: CodePointSetData::new::<RegionalIndicator>(),
        }
    }

    #[inline]
    pub fn script(&self, ch: char) -> IcuScript {
        self.script.get(ch)
    }

    #[inline]
    pub fn general_category(&self, ch: char) -> GeneralCategory {
        self.gc.get(ch)
    }

    #[inline]
    pub fn bidi_class(&self, ch: char) -> BidiClass {
        self.bidi.get(ch)
    }

    #[inline]
    pub fn bracket(&self, ch: char) -> BidiMirroringGlyph {
        self.bracket.get(ch)
    }

    #[inline]
    pub fn grapheme_cluster_break(&self, ch: char) -> GraphemeClusterBreak {
        self.gcb.get(ch)
    }

    #[inline]
    pub fn is_emoji(&self, ch: char) -> bool {
        self.emoji.contains(ch)
    }

    #[inline]
    pub fn is_emoji_presentation(&self, ch: char) -> bool {
        self.emoji_pres.contains(ch)
    }

    #[inline]
    pub fn is_emoji_modifier(&self, ch: char) -> bool {
        self.emoji_mod.contains(ch)
    }

    #[inline]
    pub fn is_emoji_modifier_base(&self, ch: char) -> bool {
        self.emoji_mod_base.contains(ch)
    }

    #[inline]
    pub fn is_emoji_or_pictograph(&self, ch: char) -> bool {
        self.emoji.contains(ch) || self.ext_pict.contains(ch)
    }

    #[inline]
    pub fn is_variation_selector(&self, ch: char) -> bool {
        self.var_sel.contains(ch)
    }

    #[inline]
    pub fn is_region_indicator(&self, ch: char) -> bool {
        self.reg_ind.contains(ch)
    }

    #[inline]
    pub fn emoji_category(&self, ch: char) -> EmojiSegmentationCategory {
        EmojiSegmentationCategory::from_codepoint(
            ch as u32,
            self.is_emoji(ch),
            self.is_emoji_presentation(ch),
            self.is_emoji_modifier(ch),
            self.is_emoji_modifier_base(ch),
            self.is_region_indicator(ch),
        )
    }
}

/// Converts an `icu_properties::props::Script` to a 4-byte ISO 15924 [`Script`] tag.
#[inline]
pub fn script_to_iso15924(script: IcuScript) -> Script {
    if script == IcuScript::Latin {
        return Script::from_bytes(*b"Latn");
    }
    if script == IcuScript::Common {
        return Script::from_bytes(*b"Zyyy");
    }
    if script == IcuScript::Inherited {
        return Script::from_bytes(*b"Zinh");
    }
    let names = PropertyNamesShort::<IcuScript>::new();
    if let Some(short) = names.get(script) {
        let bytes = short.as_bytes();
        if bytes.len() == 4 {
            return Script::from_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        }
    }
    Script::from_bytes(*b"Zzzz")
}

/// Converts an ISO 15924 [`Script`] to a `harfrust::Script`.
#[inline]
pub fn script_to_harfrust(script: Script) -> harfrust::Script {
    harfrust::Script::from_iso15924_tag(harfrust::Tag::new(&script.to_bytes()))
        .unwrap_or(harfrust::script::UNKNOWN)
}

/// Whether `script` is Common (`Zyyy`), Inherited (`Zinh`), or Unknown (`Zzzz`).
#[inline]
pub const fn is_neutral_script(script: IcuScript) -> bool {
    matches!(script, IcuScript::Common | IcuScript::Inherited | IcuScript::Unknown)
}

/// Whether `script` is a CJK script (`Han`, `Hiragana`, `Katakana`, `Hangul`, or `Bopomofo`).
#[inline]
pub const fn is_cjk_script(script: IcuScript) -> bool {
    matches!(
        script,
        IcuScript::Han
            | IcuScript::Hiragana
            | IcuScript::Katakana
            | IcuScript::Hangul
            | IcuScript::Bopomofo
    )
}

/// Whether `ch` is a Unicode `Common`-script CJK punctuation, symbol, or fullwidth character.
///
/// Explicitly requires `IcuScript::Common` so `Inherited` combining marks (`U+302A..=U+302D`,
/// `U+3099..=U+309A`) stay attached to their base script.
#[inline]
pub const fn is_cjk_common_char(ch: char, script: IcuScript) -> bool {
    matches!(script, IcuScript::Common)
        && matches!(
            ch as u32,
            0x2E80..=0x2FDF
                | 0x2FF0..=0x303F
                | 0x30A0
                | 0x30FB..=0x30FC
                | 0x3190..=0x319F
                | 0x31C0..=0x31EF
                | 0x3200..=0x33FF
                | 0xFE30..=0xFE4F
                | 0xFF01..=0xFF65
                | 0xFFE0..=0xFFEF
        )
}

/// Whether a character contributes to font coverage / shaping (matching `parley_engine`).
#[inline]
pub const fn contributes_to_shaping(gc: GeneralCategory, script: IcuScript) -> bool {
    !matches!(
        gc,
        GeneralCategory::Format
            | GeneralCategory::Control
            | GeneralCategory::LineSeparator
            | GeneralCategory::ParagraphSeparator
            | GeneralCategory::Surrogate
            | GeneralCategory::Unassigned
    ) || matches!(script, IcuScript::Arabic | IcuScript::Syriac | IcuScript::Mongolian)
}

/// Whether a character should prefer composed normalization during cluster coverage matching.
#[inline]
pub const fn should_force_normalize(
    ch: char,
    gcb: GraphemeClusterBreak,
    is_variation_selector: bool,
) -> bool {
    if matches!(gcb, GraphemeClusterBreak::Extend)
        && (ch as u32) != 0x200C
        && !is_variation_selector
    {
        true
    } else {
        matches!(gcb, GraphemeClusterBreak::SpacingMark)
    }
}

/// Invisible zero-width Unicode formatting controls excluded from `letter_spacing`.
#[inline]
pub const fn is_zero_width_format_control(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{200B}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

// ---------------------------------------------------------------------------------------------
// Compact UTS #51 Emoji Sequence DFA (13 states × 14 categories = 182 bytes)
// ---------------------------------------------------------------------------------------------

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmojiSegmentationCategory {
    Emoji = 0,
    EmojiPresentation = 1,
    EmojiModifier = 2,
    EmojiModifierBase = 3,
    KeycapBase = 4,
    KeycapEnd = 5,
    TagBase = 6,
    TagSpec = 7,
    TagEnd = 8,
    RegionalIndicator = 9,
    Vs15 = 10,
    Vs16 = 11,
    Zwj = 12,
    Other = 13,
}

impl EmojiSegmentationCategory {
    #[inline]
    pub const fn from_codepoint(
        cp: u32,
        is_emoji: bool,
        is_emoji_presentation: bool,
        is_emoji_modifier: bool,
        is_emoji_modifier_base: bool,
        is_regional_indicator: bool,
    ) -> Self {
        match cp {
            0x30..=0x39 | 0x23 | 0x2A => Self::KeycapBase,
            0x200D => Self::Zwj,
            0x20E3 => Self::KeycapEnd,
            0xFE0E => Self::Vs15,
            0xFE0F => Self::Vs16,
            0x1F3F4 => Self::TagBase,
            0xE0030..=0xE0039 | 0xE0061..=0xE007A => Self::TagSpec,
            0xE007F => Self::TagEnd,
            _ => {
                if is_regional_indicator {
                    Self::RegionalIndicator
                } else if is_emoji_modifier_base {
                    Self::EmojiModifierBase
                } else if is_emoji_modifier {
                    Self::EmojiModifier
                } else if is_emoji_presentation {
                    Self::EmojiPresentation
                } else if is_emoji {
                    Self::Emoji
                } else {
                    Self::Other
                }
            }
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EmojiPresentationStyle {
    #[default]
    Default = 0,
    Text = 1,
    Emoji = 2,
}

impl EmojiPresentationStyle {
    #[inline]
    pub const fn is_emoji(self) -> bool {
        matches!(self, Self::Emoji)
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EmojiState {
    Reject = 0,
    Start = 1,
    Terminal = 2,
    Emoji = 3,
    EmojiModifierBase = 4,
    OptionalZwj = 5,
    KeycapVs = 6,
    TagBase = 7,
    RegionalIndicator = 8,
    TagSpec = 9,
    TagEmpty = 10,
    KeycapBase = 11,
    Zwj = 12,
}

impl EmojiState {
    #[inline]
    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Start,
            2 => Self::Terminal,
            3 => Self::Emoji,
            4 => Self::EmojiModifierBase,
            5 => Self::OptionalZwj,
            6 => Self::KeycapVs,
            7 => Self::TagBase,
            8 => Self::RegionalIndicator,
            9 => Self::TagSpec,
            10 => Self::TagEmpty,
            11 => Self::KeycapBase,
            12 => Self::Zwj,
            _ => Self::Reject,
        }
    }
}

const N_STATES: usize = 13;
const N_CATEGORIES: usize = 14;

static DFA_TRANS: [[u8; N_CATEGORIES]; N_STATES] = {
    use EmojiSegmentationCategory as C;
    use EmojiState as S;
    let mut t = [[S::Reject as u8; N_CATEGORIES]; N_STATES];
    macro_rules! add {
        ($s:expr, $c:expr, $n:expr) => {
            t[$s as usize][$c as usize] = $n as u8
        };
    }
    add!(S::Start, C::Emoji, S::Emoji);
    add!(S::Start, C::EmojiPresentation, S::Emoji);
    add!(S::Emoji, C::Vs15, S::Terminal);
    add!(S::Emoji, C::Vs16, S::OptionalZwj);
    add!(S::Emoji, C::Zwj, S::Zwj);

    add!(S::Start, C::EmojiModifierBase, S::EmojiModifierBase);
    add!(S::EmojiModifierBase, C::Vs15, S::Terminal);
    add!(S::EmojiModifierBase, C::Vs16, S::OptionalZwj);
    add!(S::EmojiModifierBase, C::Zwj, S::Zwj);
    add!(S::EmojiModifierBase, C::EmojiModifier, S::OptionalZwj);
    add!(S::Start, C::EmojiModifier, S::Terminal);

    add!(S::Start, C::RegionalIndicator, S::RegionalIndicator);
    add!(S::RegionalIndicator, C::RegionalIndicator, S::Terminal);

    add!(S::Start, C::TagBase, S::TagBase);
    add!(S::TagBase, C::Vs15, S::Terminal);
    add!(S::TagBase, C::Vs16, S::OptionalZwj);
    add!(S::TagBase, C::TagSpec, S::TagSpec);
    add!(S::TagBase, C::TagEnd, S::TagEmpty);
    add!(S::TagBase, C::Zwj, S::Zwj);
    add!(S::TagSpec, C::TagSpec, S::TagSpec);
    add!(S::TagSpec, C::TagEnd, S::Terminal);

    add!(S::Start, C::KeycapBase, S::KeycapBase);
    add!(S::KeycapBase, C::KeycapEnd, S::Terminal);
    add!(S::KeycapBase, C::Vs15, S::KeycapVs);
    add!(S::KeycapBase, C::Vs16, S::KeycapVs);
    add!(S::KeycapVs, C::KeycapEnd, S::Terminal);

    add!(S::OptionalZwj, C::Zwj, S::Zwj);
    add!(S::Zwj, C::Emoji, S::Emoji);
    add!(S::Zwj, C::EmojiPresentation, S::Emoji);
    add!(S::Zwj, C::EmojiModifierBase, S::EmojiModifierBase);
    t
};

/// UTS #51 emoji sequence recognizer determining cluster presentation style.
#[derive(Clone, Copy, Debug)]
pub struct EmojiDFA {
    state: EmojiState,
    states_seen: u16,
    cats_seen: u16,
}

impl Default for EmojiDFA {
    fn default() -> Self {
        Self::new()
    }
}

impl EmojiDFA {
    #[inline]
    pub const fn new() -> Self {
        Self { state: EmojiState::Start, states_seen: 0, cats_seen: 0 }
    }

    #[inline]
    pub fn step(&mut self, cat: EmojiSegmentationCategory) {
        if matches!(self.state, EmojiState::Reject) {
            return;
        }
        let next = EmojiState::from_u8(DFA_TRANS[self.state as usize][cat as usize]);
        self.state = next;
        if matches!(next, EmojiState::Reject) {
            return;
        }
        self.states_seen |= 1 << (next as u8);
        self.cats_seen |= 1 << (cat as u8);
    }

    #[inline]
    const fn is_accepting(self) -> bool {
        matches!(
            self.state,
            EmojiState::Terminal
                | EmojiState::Emoji
                | EmojiState::EmojiModifierBase
                | EmojiState::OptionalZwj
                | EmojiState::KeycapVs
                | EmojiState::TagBase
                | EmojiState::RegionalIndicator
        )
    }

    #[inline]
    const fn has_state(self, s: EmojiState) -> bool {
        (self.states_seen & (1 << (s as u8))) != 0
    }

    #[inline]
    const fn has_cat(self, c: EmojiSegmentationCategory) -> bool {
        (self.cats_seen & (1 << (c as u8))) != 0
    }

    /// Resolves the UTS #51 presentation style of the scanned cluster.
    #[inline]
    pub const fn presentation_style(self, leading_emoji_pres: bool) -> EmojiPresentationStyle {
        use EmojiSegmentationCategory as C;
        if matches!(self.state, EmojiState::Reject) {
            return if leading_emoji_pres {
                EmojiPresentationStyle::Emoji
            } else {
                EmojiPresentationStyle::Text
            };
        }
        if self.has_cat(C::Vs15) {
            return EmojiPresentationStyle::Text;
        }
        if self.has_cat(C::Vs16) {
            return EmojiPresentationStyle::Emoji;
        }
        // Only treat compound sequences (ZWJ, tag, flag, modifier, keycap) as emoji when the DFA
        // ended in an accepting state (e.g., an incomplete trailing ZWJ ends in `EmojiState::Zwj`).
        let is_compound = self.is_accepting()
            && (self.has_cat(C::Zwj)
                || (self.has_cat(C::TagBase) && self.has_cat(C::TagEnd))
                || (self.has_state(EmojiState::RegionalIndicator)
                    && self.has_state(EmojiState::Terminal))
                || (self.has_cat(C::EmojiModifierBase) && self.has_cat(C::EmojiModifier))
                || self.has_cat(C::KeycapEnd));
        if is_compound || leading_emoji_pres {
            EmojiPresentationStyle::Emoji
        } else {
            EmojiPresentationStyle::Text
        }
    }
}