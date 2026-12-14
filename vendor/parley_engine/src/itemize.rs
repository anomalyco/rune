// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Itemization breaks text into individually-shapeable items.

use core::ops::Range;

use icu_properties::props::Script as IcuScript;
use parlance::{BidiLevel, Script};

use crate::{Analysis, CharInfo, ShapeOptions};

/// Precomputed `Latn` script tag used by the O(1) ASCII LTR itemization fast path.
const LATN_SCRIPT: Script = Script::from_bytes(*b"Latn");

/// A range of text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextRange {
    /// The range of byte offsets.
    pub byte_range: Range<usize>,

    /// The range of character indices.
    pub char_range: Range<usize>,
}

/// A span of text inside an [`Item`] with constant script and bidirectional embedding level.
#[derive(Clone, Debug)]
pub struct Segment {
    /// The text range of this item.
    pub range: TextRange,

    /// The bidi level of characters in this item.
    pub bidi_level: BidiLevel,

    /// The script of characters in this item.
    ///
    /// Characters in the source text that do not have a particular script (i.e., they are one of
    /// [`Script::COMMON`], [`Script::UNKNOWN`] or [`Script::INHERITED`]) get their script from
    /// surrounding context. Currently, these just inherit the script of the preceding characters.
    /// Leading characters without a particular script inherit the script of the first character
    /// *with* a particular script. These heuristics may change in the future. For more, see UAX 24
    /// (<https://www.unicode.org/reports/tr24/>) Section 5.
    pub script: Script,
}

/// A span of text shaped with specific [`ShapeOptions`].
///
/// An [`Item`] represents a sequence of constant [`ShapeOptions`], but cannot always be passed to
/// the shaper as a single unit. Within an item, the script or bidirectional text embedding level
/// may change, which requires further splitting the item into segments of constant script and bidi
/// level (see [`Segment`]).
#[derive(Debug)]
pub struct Item<'a> {
    /// The character offset in the source text which this item ends.
    ///
    /// This must be strictly greater than the previous item's end. For the first item, it must be
    /// greater than 0.
    pub char_end: u32,

    /// The options to shape this item with.
    //
    // TODO: should users instead be allowed to build `options` at the `Segment` level (i.e.,
    // through some callback)? The motivation is for users to have access to the segment's `Script`
    // and be able to set font features based on that. If the entirety of `ShapeOptions` moves
    // there, it would allow users to set, e.g., a font size per segment, even though it's not
    // necessarily an item boundary; and note an item then doesn't mean a whole lot anymore. We
    // could also allow only some options to be per-segment. In any case, we're probably moving
    // towards a future where items reset grapheme segmentation, but segments do not (note Gecko and
    // Blink also reset grapheme segmentation when something like font size changes, but not when
    // the script changes).
    pub options: ShapeOptions<'a>,
    // TODO: we probably should allow users to pass in some data (like we allow passing
    // style_indices elsewhere), which we copy onto `ShapedRun`. That allows users to easily
    // correlate `ShapedRun`s with some data they themselves hold.
    //
    // This is potentially important for better correctness in `parley`: it itemizes based on
    // `nearly_eq` of shaping-relevant styles like font size, i.e., it should then read that item's
    // style to know the font size, even though it may be different for the run.
    // /// Opaque data copied onto every `ShapedRun` produced from this item.
    // pub user_data: u16,
}

/// Produces the items in a text via [`Self::next`]; created by [`Analysis::itemize`].
#[derive(Debug)]
pub(crate) struct Itemizer<'a> {
    /// The full input text slice.
    text: &'a str,
    /// The per-char info remaining to be itemized.
    char_info: &'a [CharInfo],
    /// The per-char bidi level remaining to be itemized, parallel to [`Self::char_info`].
    bidi_levels: &'a [BidiLevel],

    /// The paragraph's base bidi level.
    ///
    /// If [`Self::bidi_levels`] is empty as a special case, this is the bidi level of each
    /// character.
    paragraph_bidi_level: BidiLevel,

    /// The running UTF-8 byte offset of the next unprocessed character.
    current_byte_offset: usize,
    /// The running character offset of the last-processed item.
    current_char_offset: usize,
    /// The running script of the last-processed item.
    current_script: IcuScript,
    /// True when the entire paragraph is LTR with empty `bidi_levels` and pure ASCII bytes.
    all_ascii_ltr: bool,
}

impl Analysis {
    /// Divide the `text` into individually-shapeable segments.
    ///
    /// The `text` passed in must be the same as used for producing the `self` analysis.
    ///
    /// The text is divided into items produced by a predicate passed to [`Itemizer::next`] and
    /// further divided into segments of constant bidi level and script.
    ///
    /// Characters that don't have a particular script have their script resolved based on
    /// surrounding context (see [`Segment::script`]).
    pub(crate) fn itemize<'a>(&'a self, text: &'a str) -> Itemizer<'a> {
        let all_ascii_ltr =
            self.bidi_levels().is_empty() && self.paragraph_level().is_ltr() && text.is_ascii();
        // Every ASCII code point has Unicode script `Latin` (`A-Z`, `a-z`) or `Common`, so an
        // all-ASCII paragraph always resolves `first_real_script` to `IcuScript::Latin` in O(1).
        let first_real_script = if all_ascii_ltr {
            IcuScript::Latin
        } else {
            self.char_info()
                .iter()
                .map(|x| x.script)
                .find(|&script| real_script(script))
                .unwrap_or(IcuScript::Latin)
        };

        Itemizer {
            text,
            char_info: self.char_info(),
            bidi_levels: self.bidi_levels(),
            paragraph_bidi_level: self.paragraph_level(),

            current_byte_offset: 0,
            current_char_offset: 0,
            current_script: first_real_script,
            all_ascii_ltr,
        }
    }
}

impl Itemizer<'_> {
    /// Produce the next segment ending no later than `item_char_end`, using an O(1) fast path when
    /// the paragraph is LTR without bidi level transitions and the item slice is pure ASCII
    /// (`0x20..=0x7E` plus `\r`/`\n`, or an all-ASCII paragraph).
    #[inline]
    pub(crate) fn next_up_to(&mut self, item_char_end: usize) -> Option<Segment> {
        if self.char_info.is_empty() {
            debug_assert!(
                self.current_byte_offset == self.text.len() && self.bidi_levels.is_empty(),
                "`char_info`, `bidi_levels`, and `text` should now all be consumed \
                (though note `bidi_levels` may already have been empty as a special-case)"
            );
            return None;
        }

        if self.bidi_levels.is_empty()
            && self.paragraph_bidi_level.is_ltr()
            && self.current_script == IcuScript::Latin
        {
            let item_len = item_char_end
                .saturating_sub(self.current_char_offset)
                .min(self.char_info.len());
            if item_len > 0
                && let Some(end_byte) = self.current_byte_offset.checked_add(item_len)
                && let Some(slice) = self.text.as_bytes().get(self.current_byte_offset..end_byte)
                && (self.all_ascii_ltr || is_plain_ascii_slice(slice))
            {
                let start_byte = self.current_byte_offset;
                let start_char = self.current_char_offset;
                self.current_byte_offset = end_byte;
                self.current_char_offset = start_char + item_len;
                self.char_info = &self.char_info[item_len..];
                return Some(Segment {
                    range: TextRange {
                        byte_range: start_byte..end_byte,
                        char_range: start_char..self.current_char_offset,
                    },
                    script: LATN_SCRIPT,
                    bidi_level: self.paragraph_bidi_level,
                });
            }
        }

        self.next(
            #[inline(always)]
            |text_range| text_range.char_range.end == item_char_end,
        )
    }

    /// Produce the next segment, if any.
    ///
    /// For consecutive characters where the bidi level and script are unchanging, the `split_after`
    /// predicate is called with the growing item range, and can be used to split on additional
    /// properties like shaping-relevant style changes (e.g., font size) or properties like
    /// language.
    ///
    /// The predicate is given a range encoding the current item and considers whether to split
    /// after that item based on the next character. Iff the predicate returns `true`, the text is
    /// split after that item; i.e., given a range of `start..end`, the predicate controls whether
    /// that item is now finished, or whether it is extended to include the character at `end` (at
    /// which point the item spans `start..end+1`).
    //
    // TODO: currently the items from `split_after` have the same effect as a change in bidi or
    // script. This is not how browsers handle things. In particular, `split_after` should reset
    // grapheme segmentation, whereas bidi and script should produce separately-shaped segments.
    #[inline]
    pub(crate) fn next(
        &mut self,
        mut split_after: impl FnMut(TextRange) -> bool,
    ) -> Option<Segment> {
        if self.char_info.is_empty() {
            // We're already finished.
            debug_assert!(
                self.current_byte_offset == self.text.len() && self.bidi_levels.is_empty(),
                "`char_info`, `bidi_levels`, and `text` should now all be consumed \
                (though note `bidi_levels` may already have been empty as a special-case)"
            );
            return None;
        }

        let mut item_bidi_level = BidiLevel::new(0); // Initialized in the loop.

        let start_byte_offset = self.current_byte_offset;
        let mut char_indices = self.text[start_byte_offset..].char_indices();
        let mut item_char_len = 0;
        loop {
            let byte_offset = start_byte_offset + char_indices.offset();

            let bidi_level = if self.bidi_levels.is_empty() {
                self.paragraph_bidi_level
            } else {
                self.bidi_levels[0]
            };
            let mut script = self.char_info[0].script;

            if !real_script(script) {
                // This is a very simple heuristic, where if a character does not have a "real
                // script," it inherits the script of the preceding character. UAX 24 paragraph
                // 5.1 says this "works well in many cases", but also suggests performing, e.g.,
                // bracket matching (for example, the parentheses in `hello (αβγ)` should ideally
                // both be marked as being `Latin`). At that point, `Itemizer` would probably like
                // to have reusable scratch for the bracket stack.
                script = self.current_script;
            }

            // First iteration of the loop, initialize item properties.
            if item_char_len == 0 {
                item_bidi_level = bidi_level;
                self.current_script = script;
            }

            if bidi_level != item_bidi_level || script != self.current_script {
                break;
            }

            if item_char_len > 0
                && split_after(TextRange {
                    byte_range: start_byte_offset..byte_offset,
                    char_range: self.current_char_offset..self.current_char_offset + item_char_len,
                })
            {
                break;
            }

            char_indices.next().expect("The passed in `text` was not of the same length as the text used to generate `Analysis`");
            self.char_info = &self.char_info[1..];
            if !self.bidi_levels.is_empty() {
                self.bidi_levels = &self.bidi_levels[1..];
            }

            item_char_len += 1;

            if self.char_info.is_empty() {
                // The text is now empty, so we're finished.
                break;
            }
        }

        let start_char_offset = self.current_char_offset;
        self.current_byte_offset = start_byte_offset + char_indices.offset();
        self.current_char_offset += item_char_len;

        Some(Segment {
            range: TextRange {
                byte_range: start_byte_offset..self.current_byte_offset,
                char_range: start_char_offset..self.current_char_offset,
            },
            script: icu_script_to_parlance_script(self.current_script),
            bidi_level: item_bidi_level,
        })
    }
}

#[inline]
fn is_plain_ascii_slice(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|&b| matches!(b, 0x20..=0x7E | b'\r' | b'\n'))
}

fn real_script(script: IcuScript) -> bool {
    script != IcuScript::Common && script != IcuScript::Unknown && script != IcuScript::Inherited
}

/// Convert an ICU script into a [`Script`] via a compact O(1) const ISO 15924 table without
/// linking `icu_properties::PropertyNamesShort::<Script>`'s compiled data provider.
#[inline]
const fn icu_script_to_parlance_script(script: IcuScript) -> Script {
    let tag = match script {
        IcuScript::Common => *b"Zyyy",
        IcuScript::Inherited => *b"Zinh",
        IcuScript::Arabic => *b"Arab",
        IcuScript::Armenian => *b"Armn",
        IcuScript::Bengali => *b"Beng",
        IcuScript::Bopomofo => *b"Bopo",
        IcuScript::Cherokee => *b"Cher",
        IcuScript::Coptic => *b"Copt",
        IcuScript::Cyrillic => *b"Cyrl",
        IcuScript::Deseret => *b"Dsrt",
        IcuScript::Devanagari => *b"Deva",
        IcuScript::Ethiopic => *b"Ethi",
        IcuScript::Georgian => *b"Geor",
        IcuScript::Gothic => *b"Goth",
        IcuScript::Greek => *b"Grek",
        IcuScript::Gujarati => *b"Gujr",
        IcuScript::Gurmukhi => *b"Guru",
        IcuScript::Han => *b"Hani",
        IcuScript::Hangul => *b"Hang",
        IcuScript::Hebrew => *b"Hebr",
        IcuScript::Hiragana => *b"Hira",
        IcuScript::Kannada => *b"Knda",
        IcuScript::Katakana => *b"Kana",
        IcuScript::Khmer => *b"Khmr",
        IcuScript::Lao => *b"Laoo",
        IcuScript::Latin => *b"Latn",
        IcuScript::Malayalam => *b"Mlym",
        IcuScript::Mongolian => *b"Mong",
        IcuScript::Myanmar => *b"Mymr",
        IcuScript::Ogham => *b"Ogam",
        IcuScript::OldItalic => *b"Ital",
        IcuScript::Oriya => *b"Orya",
        IcuScript::Runic => *b"Runr",
        IcuScript::Sinhala => *b"Sinh",
        IcuScript::Syriac => *b"Syrc",
        IcuScript::Tamil => *b"Taml",
        IcuScript::Telugu => *b"Telu",
        IcuScript::Thaana => *b"Thaa",
        IcuScript::Thai => *b"Thai",
        IcuScript::Tibetan => *b"Tibt",
        IcuScript::CanadianAboriginal => *b"Cans",
        IcuScript::Yi => *b"Yiii",
        IcuScript::Tagalog => *b"Tglg",
        IcuScript::Hanunoo => *b"Hano",
        IcuScript::Buhid => *b"Buhd",
        IcuScript::Tagbanwa => *b"Tagb",
        IcuScript::Braille => *b"Brai",
        IcuScript::Cypriot => *b"Cprt",
        IcuScript::Limbu => *b"Limb",
        IcuScript::LinearB => *b"Linb",
        IcuScript::Osmanya => *b"Osma",
        IcuScript::Shavian => *b"Shaw",
        IcuScript::TaiLe => *b"Tale",
        IcuScript::Ugaritic => *b"Ugar",
        IcuScript::KatakanaOrHiragana => *b"Hrkt",
        IcuScript::Buginese => *b"Bugi",
        IcuScript::Glagolitic => *b"Glag",
        IcuScript::Kharoshthi => *b"Khar",
        IcuScript::SylotiNagri => *b"Sylo",
        IcuScript::NewTaiLue => *b"Talu",
        IcuScript::Tifinagh => *b"Tfng",
        IcuScript::OldPersian => *b"Xpeo",
        IcuScript::Balinese => *b"Bali",
        IcuScript::Batak => *b"Batk",
        IcuScript::Blis => *b"Blis",
        IcuScript::Brahmi => *b"Brah",
        IcuScript::Cham => *b"Cham",
        IcuScript::Cirth => *b"Cirt",
        IcuScript::OldChurchSlavonicCyrillic => *b"Cyrs",
        IcuScript::DemoticEgyptian => *b"Egyd",
        IcuScript::HieraticEgyptian => *b"Egyh",
        IcuScript::EgyptianHieroglyphs => *b"Egyp",
        IcuScript::Khutsuri => *b"Geok",
        IcuScript::SimplifiedHan => *b"Hans",
        IcuScript::TraditionalHan => *b"Hant",
        IcuScript::PahawhHmong => *b"Hmng",
        IcuScript::OldHungarian => *b"Hung",
        IcuScript::HarappanIndus => *b"Inds",
        IcuScript::Javanese => *b"Java",
        IcuScript::KayahLi => *b"Kali",
        IcuScript::LatinFraktur => *b"Latf",
        IcuScript::LatinGaelic => *b"Latg",
        IcuScript::Lepcha => *b"Lepc",
        IcuScript::LinearA => *b"Lina",
        IcuScript::Mandaic => *b"Mand",
        IcuScript::MayanHieroglyphs => *b"Maya",
        IcuScript::MeroiticHieroglyphs => *b"Mero",
        IcuScript::Nko => *b"Nkoo",
        IcuScript::OldTurkic => *b"Orkh",
        IcuScript::OldPermic => *b"Perm",
        IcuScript::PhagsPa => *b"Phag",
        IcuScript::Phoenician => *b"Phnx",
        IcuScript::Miao => *b"Plrd",
        IcuScript::Rongorongo => *b"Roro",
        IcuScript::Sarati => *b"Sara",
        IcuScript::EstrangeloSyriac => *b"Syre",
        IcuScript::WesternSyriac => *b"Syrj",
        IcuScript::EasternSyriac => *b"Syrn",
        IcuScript::Tengwar => *b"Teng",
        IcuScript::Vai => *b"Vaii",
        IcuScript::VisibleSpeech => *b"Visp",
        IcuScript::Cuneiform => *b"Xsux",
        IcuScript::UnwrittenLanguages => *b"Zxxx",
        IcuScript::Unknown => *b"Zzzz",
        IcuScript::Carian => *b"Cari",
        IcuScript::Japanese => *b"Jpan",
        IcuScript::TaiTham => *b"Lana",
        IcuScript::Lycian => *b"Lyci",
        IcuScript::Lydian => *b"Lydi",
        IcuScript::OlChiki => *b"Olck",
        IcuScript::Rejang => *b"Rjng",
        IcuScript::Saurashtra => *b"Saur",
        IcuScript::SignWriting => *b"Sgnw",
        IcuScript::Sundanese => *b"Sund",
        IcuScript::Moon => *b"Moon",
        IcuScript::MeeteiMayek => *b"Mtei",
        IcuScript::ImperialAramaic => *b"Armi",
        IcuScript::Avestan => *b"Avst",
        IcuScript::Chakma => *b"Cakm",
        IcuScript::Korean => *b"Kore",
        IcuScript::Kaithi => *b"Kthi",
        IcuScript::Manichaean => *b"Mani",
        IcuScript::InscriptionalPahlavi => *b"Phli",
        IcuScript::PsalterPahlavi => *b"Phlp",
        IcuScript::BookPahlavi => *b"Phlv",
        IcuScript::InscriptionalParthian => *b"Prti",
        IcuScript::Samaritan => *b"Samr",
        IcuScript::TaiViet => *b"Tavt",
        IcuScript::MathematicalNotation => *b"Zmth",
        IcuScript::Symbols => *b"Zsym",
        IcuScript::Bamum => *b"Bamu",
        IcuScript::Lisu => *b"Lisu",
        IcuScript::NakhiGeba => *b"Nkgb",
        IcuScript::OldSouthArabian => *b"Sarb",
        IcuScript::BassaVah => *b"Bass",
        IcuScript::Duployan => *b"Dupl",
        IcuScript::Elbasan => *b"Elba",
        IcuScript::Grantha => *b"Gran",
        IcuScript::Kpelle => *b"Kpel",
        IcuScript::Loma => *b"Loma",
        IcuScript::MendeKikakui => *b"Mend",
        IcuScript::MeroiticCursive => *b"Merc",
        IcuScript::OldNorthArabian => *b"Narb",
        IcuScript::Nabataean => *b"Nbat",
        IcuScript::Palmyrene => *b"Palm",
        IcuScript::Khudawadi => *b"Sind",
        IcuScript::WarangCiti => *b"Wara",
        IcuScript::Afaka => *b"Afak",
        IcuScript::Jurchen => *b"Jurc",
        IcuScript::Mro => *b"Mroo",
        IcuScript::Nushu => *b"Nshu",
        IcuScript::Sharada => *b"Shrd",
        IcuScript::SoraSompeng => *b"Sora",
        IcuScript::Takri => *b"Takr",
        IcuScript::Tangut => *b"Tang",
        IcuScript::Woleai => *b"Wole",
        IcuScript::AnatolianHieroglyphs => *b"Hluw",
        IcuScript::Khojki => *b"Khoj",
        IcuScript::Tirhuta => *b"Tirh",
        IcuScript::CaucasianAlbanian => *b"Aghb",
        IcuScript::Mahajani => *b"Mahj",
        IcuScript::Ahom => *b"Ahom",
        IcuScript::Hatran => *b"Hatr",
        IcuScript::Modi => *b"Modi",
        IcuScript::Multani => *b"Mult",
        IcuScript::PauCinHau => *b"Pauc",
        IcuScript::Siddham => *b"Sidd",
        IcuScript::Adlam => *b"Adlm",
        IcuScript::Bhaiksuki => *b"Bhks",
        IcuScript::Marchen => *b"Marc",
        IcuScript::Newa => *b"Newa",
        IcuScript::Osage => *b"Osge",
        IcuScript::HanWithBopomofo => *b"Hanb",
        IcuScript::Jamo => *b"Jamo",
        IcuScript::SymbolsEmoji => *b"Zsye",
        IcuScript::MasaramGondi => *b"Gonm",
        IcuScript::Soyombo => *b"Soyo",
        IcuScript::ZanabazarSquare => *b"Zanb",
        IcuScript::Dogra => *b"Dogr",
        IcuScript::GunjalaGondi => *b"Gong",
        IcuScript::Makasar => *b"Maka",
        IcuScript::Medefaidrin => *b"Medf",
        IcuScript::HanifiRohingya => *b"Rohg",
        IcuScript::Sogdian => *b"Sogd",
        IcuScript::OldSogdian => *b"Sogo",
        IcuScript::Elymaic => *b"Elym",
        IcuScript::NyiakengPuachueHmong => *b"Hmnp",
        IcuScript::Nandinagari => *b"Nand",
        IcuScript::Wancho => *b"Wcho",
        IcuScript::Chorasmian => *b"Chrs",
        IcuScript::DivesAkuru => *b"Diak",
        IcuScript::KhitanSmallScript => *b"Kits",
        IcuScript::Yezidi => *b"Yezi",
        IcuScript::CyproMinoan => *b"Cpmn",
        IcuScript::OldUyghur => *b"Ougr",
        IcuScript::Tangsa => *b"Tnsa",
        IcuScript::Toto => *b"Toto",
        IcuScript::Vithkuqi => *b"Vith",
        IcuScript::Kawi => *b"Kawi",
        IcuScript::NagMundari => *b"Nagm",
        IcuScript::ArabicNastaliq => *b"Aran",
        IcuScript::Garay => *b"Gara",
        IcuScript::GurungKhema => *b"Gukh",
        IcuScript::KiratRai => *b"Krai",
        IcuScript::OlOnal => *b"Onao",
        IcuScript::Sunuwar => *b"Sunu",
        IcuScript::Todhri => *b"Todr",
        IcuScript::TuluTigalari => *b"Tutg",
        IcuScript::BeriaErfe => *b"Berf",
        IcuScript::Sidetic => *b"Sidt",
        IcuScript::TaiYo => *b"Tayo",
        IcuScript::TolongSiki => *b"Tols",
        IcuScript::TraditionalHanWithLatin => *b"Hntl",
        _ => return Script::UNKNOWN,
    };
    Script::from_bytes(tag)
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    use parlance::Script;

    use crate::{Analysis, AnalysisOptions, Analyzer};

    use super::Segment;

    const LATN: Script = Script::from_bytes(*b"Latn");
    const GREK: Script = Script::from_bytes(*b"Grek");
    const ARAB: Script = Script::from_bytes(*b"Arab");

    fn analyze(text: &str) -> Analysis {
        let mut analyzer = Analyzer::new();
        let mut analysis = Analysis::new();
        let options = AnalysisOptions::default();
        analyzer.analyze(text, &options, &mut analysis);
        analysis
    }

    fn items(text: &str) -> Vec<Segment> {
        let analysis = analyze(text);
        let mut itemizer = analysis.itemize(text);
        core::iter::from_fn(|| itemizer.next(|_| false)).collect()
    }

    #[test]
    fn empty() {
        assert!(items("").is_empty());
    }

    #[test]
    fn mixed_direction() {
        let text = "hello مرحبا";
        let items = items(text);
        assert!(items.len() >= 2);
        assert_eq!(items[0].script, LATN);
        assert!(items[0].bidi_level.is_ltr());
        assert!(
            items
                .iter()
                .any(|item| item.script == ARAB && item.bidi_level.is_rtl())
        );

        // Items tile the text contiguously.
        let mut cursor = 0;
        for item in &items {
            assert_eq!(item.range.byte_range.start, cursor);
            cursor = item.range.byte_range.end;
        }
        assert_eq!(cursor, text.len());
    }

    #[test]
    fn predicate() {
        let text = "abcdef";
        let analysis = analyze(text);
        let mut itemizer = analysis.itemize(text);
        let items: Vec<_> =
            core::iter::from_fn(|| itemizer.next(|range| range.char_range.end == 3)).collect();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].range.byte_range, 0..3);
        assert_eq!(items[0].range.char_range, 0..3);
        assert_eq!(items[1].range.byte_range, 3..6);
        assert_eq!(items[1].range.char_range, 3..6);
    }

    #[test]
    fn neutral_backward() {
        // Latin, a space (`Common`), then Greek.
        let text = "abc αβγ";
        let items = items(text);
        assert_eq!(items.len(), 2);
        // The space attaches to the Latin run.
        assert_eq!(&text[items[0].range.byte_range.clone()], "abc ");
        assert_eq!(items[0].script, LATN);
        assert_eq!(&text[items[1].range.byte_range.clone()], "αβγ");
        assert_eq!(items[1].script, GREK);
    }

    #[test]
    fn icu_script_table_maps_major_and_recent_scripts() {
        use super::icu_script_to_parlance_script;
        use icu_properties::props::Script as IcuScript;

        let cases = [
            (IcuScript::Latin, LATN),
            (IcuScript::Greek, GREK),
            (IcuScript::Arabic, ARAB),
            (IcuScript::Common, Script::COMMON),
            (IcuScript::Inherited, Script::INHERITED),
            (IcuScript::Unknown, Script::UNKNOWN),
            (IcuScript::Blis, Script::from_bytes(*b"Blis")),
            (IcuScript::SymbolsEmoji, Script::from_bytes(*b"Zsye")),
            (
                IcuScript::TraditionalHanWithLatin,
                Script::from_bytes(*b"Hntl"),
            ),
        ];
        for (icu, expected) in cases {
            assert_eq!(
                icu_script_to_parlance_script(icu),
                expected,
                "ISO 15924 script tag mismatch for {icu:?}"
            );
        }
    }
}
