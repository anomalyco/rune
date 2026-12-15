//! Per-script fallback font registration and Unicode script-run routing.
//!
//! Apps can map ISO 15924 script tags (such as `*b"Hebr"`, `*b"Arab"`, `*b"Deva"`, `*b"Hani"`,
//! `*b"Hira"`, `*b"Grek"`, `*b"Syrc"`, `*b"Ethi"`, or `*b"Zmth"`) to bundled or installed font
//! families. During shaping, a script's registered fallback families are tried **after** the run's
//! own families and **before** monospace-script, symbol, math, and OS system fallbacks, keeping
//! Latin/body text untouched while giving pointed, vocalized, CJK, or math runs the exact face the
//! app chose.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Range;

use icu_properties::CodePointMapData;
use icu_properties::props::Script as UScript;
use icu_properties::script::ScriptWithExtensions;
use parley::fontique::Script;

use crate::{TextSystem, fonts::fallback, measure};

/// Normalized ISO 15924 4-byte script tag (Title Case ASCII, such as `*b"Hebr"`, `*b"Arab"`,
/// `*b"Hani"`, `*b"Deva"`, `*b"Grek"`, `*b"Syrc"`, `*b"Ethi"`, or `*b"Zmth"`).
///
/// Accepts `[u8; 4]`, `&[u8; 4]`, or [`parley::fontique::Script`] via `From` / `Into`.
///
/// ```
/// use rune_text::ScriptTag;
///
/// assert_eq!(ScriptTag::from(*b"hebr").as_bytes(), *b"Hebr");
/// assert_eq!(ScriptTag::parse("ARAB"), Some(ScriptTag::new(*b"Arab")));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScriptTag([u8; 4]);

impl ScriptTag {
    /// Builds a normalized ISO 15924 tag from 4 ASCII bytes (first uppercase, rest lowercase).
    pub const fn new(bytes: [u8; 4]) -> Self {
        Self([
            bytes[0].to_ascii_uppercase(),
            bytes[1].to_ascii_lowercase(),
            bytes[2].to_ascii_lowercase(),
            bytes[3].to_ascii_lowercase(),
        ])
    }

    /// Parses a 4-letter ASCII ISO 15924 script tag (case-insensitive), returning `None` for
    /// any other length or non-ASCII-alphabetic bytes.
    pub fn parse(tag: &str) -> Option<Self> {
        let bytes: [u8; 4] = tag.as_bytes().try_into().ok()?;
        if !bytes.iter().all(u8::is_ascii_alphabetic) {
            return None;
        }
        Some(Self::new(bytes))
    }

    /// The canonical 4-byte ISO 15924 tag.
    pub const fn as_bytes(self) -> [u8; 4] {
        self.0
    }

    /// Converts to [`parley::fontique::Script`].
    pub fn to_script(self) -> Script {
        Script::from_bytes(self.0)
    }
}

impl From<[u8; 4]> for ScriptTag {
    fn from(bytes: [u8; 4]) -> Self {
        Self::new(bytes)
    }
}

impl From<&[u8; 4]> for ScriptTag {
    fn from(bytes: &[u8; 4]) -> Self {
        Self::new(*bytes)
    }
}

impl From<Script> for ScriptTag {
    fn from(script: Script) -> Self {
        Self::new(script.to_bytes())
    }
}

impl From<super::locale::Script> for ScriptTag {
    fn from(script: super::locale::Script) -> Self {
        Self::new(script.to_bytes())
    }
}

/// Canonical per-script fallback map: ISO 15924 4-byte tag -> ordered, deduplicated family names.
#[doc(hidden)]
pub type ScriptFallbackMap = BTreeMap<[u8; 4], Vec<String>>;

/// Parses a single family name or comma-separated CSS family list into deduplicated non-empty
/// family names (supporting spaces, digits, or leading dots without requiring CSS quotes).
#[doc(hidden)]
pub fn parse_script_families(list: &str) -> Vec<String> {
    let mut out = Vec::new();
    for entry in super::system_fonts::emoji_family_list(list) {
        if let parley::FontFamilyName::Named(name) = entry {
            let trimmed = name.trim();
            if !trimmed.is_empty() && !out.iter().any(|s: &String| s == trimmed) {
                out.push(trimmed.to_owned());
            }
        }
    }
    out
}

/// Builds a normalized [`ScriptFallbackMap`] from `(script, family_or_css_list)` pairs.
/// Duplicate script entries append their families in order (deduplicated); empty family strings
/// are ignored.
#[doc(hidden)]
pub fn build_script_map<S, F>(entries: impl IntoIterator<Item = (S, F)>) -> ScriptFallbackMap
where
    S: Into<ScriptTag>,
    F: AsRef<str>,
{
    let mut map = ScriptFallbackMap::new();
    for (script, family) in entries {
        let names = parse_script_families(family.as_ref());
        if names.is_empty() {
            continue;
        }
        let slot = map.entry(script.into().as_bytes()).or_default();
        for name in names {
            if !slot.contains(&name) {
                slot.push(name);
            }
        }
    }
    map
}

#[derive(Default)]
struct ChosenScripts {
    epoch: u64,
    map: ScriptFallbackMap,
}

thread_local! {
    /// Per-thread script fallback font map chosen via [`set_script_fonts`],
    /// `Tx::set_script_fallback`, or `Runtime::set_script_fallback`. Windows, overlays, and
    /// [`TextSystem`]s on this thread follow on their next layout while parallel test threads stay
    /// isolated.
    static CHOSEN_SCRIPTS: RefCell<ChosenScripts> = const { RefCell::new(ChosenScripts { epoch: 0, map: BTreeMap::new() }) };
}

/// Sets the per-script fallback fonts for every text system on this thread (and updates
/// [`crate::measure`] and [`crate::font_epoch`]).
///
/// Each entry maps an ISO 15924 script tag (such as `*b"Hebr"`, `*b"Arab"`, `*b"Deva"`,
/// `*b"Hani"`, `*b"Grek"`, `*b"Syrc"`, `*b"Ethi"`, or `*b"Zmth"`) to a family name or
/// comma-separated CSS family list. Registered script families are tried **after** a run's own
/// families and **before** monospace-script, symbol, math, and OS system fallbacks, so Latin and
/// primary body text keep their own font.
///
/// Passing an empty iterator clears all registered script fallbacks.
///
/// ```
/// rune_text::set_script_fonts([(b"Hebr", "SBL Hebrew"), (b"Arab", "Scheherazade New")]);
/// rune_text::clear_script_fonts();
/// ```
pub fn set_script_fonts<S, F>(entries: impl IntoIterator<Item = (S, F)>)
where
    S: Into<ScriptTag>,
    F: AsRef<str>,
{
    choose_script_fallbacks(build_script_map(entries));
}

/// Clears all per-script fallback fonts previously set via [`set_script_fonts`] on this thread.
pub fn clear_script_fonts() {
    choose_script_fallbacks(ScriptFallbackMap::new());
}

/// Updates or clears a single script's fallback family list in the thread-local script map.
#[doc(hidden)]
pub fn choose_script_fallback(script: ScriptTag, family: Option<&str>) {
    let key = script.as_bytes();
    let names = family.map(parse_script_families).unwrap_or_default();
    let updated = CHOSEN_SCRIPTS.with_borrow_mut(|chosen| {
        let changed = if names.is_empty() {
            chosen.map.remove(&key).is_some()
        } else if chosen.map.get(&key).is_some_and(|cur| *cur == names) {
            false
        } else {
            chosen.map.insert(key, names);
            true
        };
        if changed {
            chosen.epoch += 1;
            super::families::bump_global_font_epoch();
            Some(chosen.map.clone())
        } else {
            None
        }
    });
    if let Some(map) = updated {
        measure::note_script_fallbacks(&map);
    }
}

/// Replaces the thread-local per-script fallback map when it differs from the current one.
#[doc(hidden)]
pub fn choose_script_fallbacks(map: ScriptFallbackMap) {
    let updated = CHOSEN_SCRIPTS.with_borrow_mut(|chosen| {
        if chosen.map == map {
            return None;
        }
        chosen.epoch += 1;
        chosen.map = map;
        super::families::bump_global_font_epoch();
        Some(chosen.map.clone())
    });
    if let Some(map) = updated {
        measure::note_script_fallbacks(&map);
    }
}

pub(crate) fn chosen_snapshot() -> (u64, ScriptFallbackMap) {
    CHOSEN_SCRIPTS.with_borrow(|c| (c.epoch, c.map.clone()))
}

#[inline]
pub(crate) fn chosen_epoch() -> u64 {
    CHOSEN_SCRIPTS.with_borrow(|c| c.epoch)
}

impl TextSystem {
    /// Sets (or clears, when `family` is empty/whitespace) the fallback font family (or
    /// comma-separated CSS family list) for ISO 15924 `script` on this text system.
    ///
    /// Registered script fallback families are tried **after** a run's own families and **before**
    /// monospace-script, symbol, math, and OS system fallbacks. Drops shaped layouts and updates
    /// [`crate::measure`] / [`crate::font_epoch`] only when the mapping changes; returns `false`
    /// when unchanged.
    ///
    /// ```
    /// use rune_text::TextSystem;
    ///
    /// let mut text = TextSystem::default();
    /// assert!(text.set_script_fallback(*b"Hebr", "SBL Hebrew"));
    /// assert!(!text.set_script_fallback(*b"Hebr", "SBL Hebrew"));
    /// assert_eq!(text.script_fallback(*b"Hebr"), &["SBL Hebrew"]);
    /// ```
    #[inline]
    pub fn set_script_fallback(&mut self, script: impl Into<ScriptTag>, family: impl AsRef<str>) -> bool {
        self.set_script_fallback_inner(script.into().as_bytes(), family.as_ref())
    }

    fn set_script_fallback_inner(&mut self, key: [u8; 4], family: &str) -> bool {
        let names = parse_script_families(family);
        let changed = if names.is_empty() {
            self.script_fallbacks.remove(&key).is_some()
        } else if self.script_fallbacks.get(&key).is_some_and(|cur| *cur == names) {
            false
        } else {
            self.script_fallbacks.insert(key, names);
            true
        };
        if !changed {
            return false;
        }
        if !self.isolated {
            measure::note_script_fallbacks(&self.script_fallbacks);
        }
        self.drop_shaped();
        true
    }

    /// Appends `family` (or comma-separated CSS family list, deduplicated) to the fallback list
    /// for ISO 15924 `script` on this text system without removing earlier fallbacks for that
    /// script. Returns `true` if any new family was added.
    #[inline]
    pub fn add_script_fallback(&mut self, script: impl Into<ScriptTag>, family: impl AsRef<str>) -> bool {
        self.add_script_fallback_inner(script.into().as_bytes(), family.as_ref())
    }

    fn add_script_fallback_inner(&mut self, key: [u8; 4], family: &str) -> bool {
        let names = parse_script_families(family);
        if names.is_empty() {
            return false;
        }
        let slot = self.script_fallbacks.entry(key).or_default();
        let before = slot.len();
        for name in names {
            if !slot.contains(&name) {
                slot.push(name);
            }
        }
        if slot.len() == before {
            return false;
        }
        if !self.isolated {
            measure::note_script_fallbacks(&self.script_fallbacks);
        }
        self.drop_shaped();
        true
    }

    /// Removes any registered fallback families for `script` on this text system. Returns
    /// `true` if an entry was removed.
    #[inline]
    pub fn clear_script_fallback(&mut self, script: impl Into<ScriptTag>) -> bool {
        self.clear_script_fallback_inner(script.into().as_bytes())
    }

    fn clear_script_fallback_inner(&mut self, key: [u8; 4]) -> bool {
        if self.script_fallbacks.remove(&key).is_none() {
            return false;
        }
        if !self.isolated {
            measure::note_script_fallbacks(&self.script_fallbacks);
        }
        self.drop_shaped();
        true
    }

    /// Replaces this text system's entire per-script fallback map with `entries`. Returns
    /// `true` iff the map changed.
    pub fn set_script_fallbacks<S, F>(&mut self, entries: impl IntoIterator<Item = (S, F)>) -> bool
    where
        S: Into<ScriptTag>,
        F: AsRef<str>,
    {
        let next = build_script_map(entries);
        if self.script_fallbacks == next {
            return false;
        }
        self.script_fallbacks = next;
        if !self.isolated {
            measure::note_script_fallbacks(&self.script_fallbacks);
        }
        self.drop_shaped();
        true
    }

    /// Registered fallback family names for `script` on this text system (empty if none).
    pub fn script_fallback(&self, script: impl Into<ScriptTag>) -> &[String] {
        self.script_fallbacks
            .get(&script.into().as_bytes())
            .map_or(&[], Vec::as_slice)
    }

    /// All registered per-script fallback mappings on this text system.
    #[doc(hidden)]
    pub fn script_fallbacks_map(&self) -> &ScriptFallbackMap {
        &self.script_fallbacks
    }

    /// Updates this text system's script fallback map without touching measurement state, for
    /// [`measure::with_text`]'s thread-local measurer.
    pub(crate) fn apply_script_fallbacks(&mut self, map: &ScriptFallbackMap) {
        if self.script_fallbacks == *map {
            return;
        }
        self.script_fallbacks = map.clone();
        self.drop_shaped();
    }

    /// Whether the thread-local script fallback map ([`set_script_fonts`]) changed since this
    /// text system last followed it.
    pub(crate) fn script_fonts_behind(&self) -> bool {
        !self.isolated && chosen_epoch() != self.script_fonts_epoch
    }

    /// Follows any change made via [`set_script_fonts`] / [`choose_script_fallback`] since this
    /// text system last checked; returns `true` when its map changed.
    pub(crate) fn follow_script_fonts(&mut self) -> bool {
        if self.isolated {
            return false;
        }
        let epoch = chosen_epoch();
        if epoch == self.script_fonts_epoch {
            return false;
        }
        let (epoch, map) = chosen_snapshot();
        self.script_fonts_epoch = epoch;
        if self.script_fallbacks == map {
            return false;
        }
        self.script_fallbacks = map;
        self.drop_shaped();
        true
    }
}

/// Maps an ICU4X `Script` value to its canonical 4-byte ISO 15924 tag without linking
/// `icu_properties::PropertyNamesShort::<Script>`'s compiled data provider.
///
/// The contiguous `0..=212` `UScript` discriminants lower to an 852-byte static lookup table
/// (`< 1 KB`) with O(1) lookup and zero heap allocation.
pub(crate) const fn script_iso_tag(script: UScript) -> Option<[u8; 4]> {
    Some(match script {
        UScript::Common => *b"Zyyy",
        UScript::Inherited => *b"Zinh",
        UScript::Arabic => *b"Arab",
        UScript::Armenian => *b"Armn",
        UScript::Bengali => *b"Beng",
        UScript::Bopomofo => *b"Bopo",
        UScript::Cherokee => *b"Cher",
        UScript::Coptic => *b"Copt",
        UScript::Cyrillic => *b"Cyrl",
        UScript::Deseret => *b"Dsrt",
        UScript::Devanagari => *b"Deva",
        UScript::Ethiopic => *b"Ethi",
        UScript::Georgian => *b"Geor",
        UScript::Gothic => *b"Goth",
        UScript::Greek => *b"Grek",
        UScript::Gujarati => *b"Gujr",
        UScript::Gurmukhi => *b"Guru",
        UScript::Han => *b"Hani",
        UScript::Hangul => *b"Hang",
        UScript::Hebrew => *b"Hebr",
        UScript::Hiragana => *b"Hira",
        UScript::Kannada => *b"Knda",
        UScript::Katakana => *b"Kana",
        UScript::Khmer => *b"Khmr",
        UScript::Lao => *b"Laoo",
        UScript::Latin => *b"Latn",
        UScript::Malayalam => *b"Mlym",
        UScript::Mongolian => *b"Mong",
        UScript::Myanmar => *b"Mymr",
        UScript::Ogham => *b"Ogam",
        UScript::OldItalic => *b"Ital",
        UScript::Oriya => *b"Orya",
        UScript::Runic => *b"Runr",
        UScript::Sinhala => *b"Sinh",
        UScript::Syriac => *b"Syrc",
        UScript::Tamil => *b"Taml",
        UScript::Telugu => *b"Telu",
        UScript::Thaana => *b"Thaa",
        UScript::Thai => *b"Thai",
        UScript::Tibetan => *b"Tibt",
        UScript::CanadianAboriginal => *b"Cans",
        UScript::Yi => *b"Yiii",
        UScript::Tagalog => *b"Tglg",
        UScript::Hanunoo => *b"Hano",
        UScript::Buhid => *b"Buhd",
        UScript::Tagbanwa => *b"Tagb",
        UScript::Braille => *b"Brai",
        UScript::Cypriot => *b"Cprt",
        UScript::Limbu => *b"Limb",
        UScript::LinearB => *b"Linb",
        UScript::Osmanya => *b"Osma",
        UScript::Shavian => *b"Shaw",
        UScript::TaiLe => *b"Tale",
        UScript::Ugaritic => *b"Ugar",
        UScript::KatakanaOrHiragana => *b"Hrkt",
        UScript::Buginese => *b"Bugi",
        UScript::Glagolitic => *b"Glag",
        UScript::Kharoshthi => *b"Khar",
        UScript::SylotiNagri => *b"Sylo",
        UScript::NewTaiLue => *b"Talu",
        UScript::Tifinagh => *b"Tfng",
        UScript::OldPersian => *b"Xpeo",
        UScript::Balinese => *b"Bali",
        UScript::Batak => *b"Batk",
        UScript::Blis => *b"Blis",
        UScript::Brahmi => *b"Brah",
        UScript::Cham => *b"Cham",
        UScript::Cirth => *b"Cirt",
        UScript::OldChurchSlavonicCyrillic => *b"Cyrs",
        UScript::DemoticEgyptian => *b"Egyd",
        UScript::HieraticEgyptian => *b"Egyh",
        UScript::EgyptianHieroglyphs => *b"Egyp",
        UScript::Khutsuri => *b"Geok",
        UScript::SimplifiedHan => *b"Hans",
        UScript::TraditionalHan => *b"Hant",
        UScript::PahawhHmong => *b"Hmng",
        UScript::OldHungarian => *b"Hung",
        UScript::HarappanIndus => *b"Inds",
        UScript::Javanese => *b"Java",
        UScript::KayahLi => *b"Kali",
        UScript::LatinFraktur => *b"Latf",
        UScript::LatinGaelic => *b"Latg",
        UScript::Lepcha => *b"Lepc",
        UScript::LinearA => *b"Lina",
        UScript::Mandaic => *b"Mand",
        UScript::MayanHieroglyphs => *b"Maya",
        UScript::MeroiticHieroglyphs => *b"Mero",
        UScript::Nko => *b"Nkoo",
        UScript::OldTurkic => *b"Orkh",
        UScript::OldPermic => *b"Perm",
        UScript::PhagsPa => *b"Phag",
        UScript::Phoenician => *b"Phnx",
        UScript::Miao => *b"Plrd",
        UScript::Rongorongo => *b"Roro",
        UScript::Sarati => *b"Sara",
        UScript::EstrangeloSyriac => *b"Syre",
        UScript::WesternSyriac => *b"Syrj",
        UScript::EasternSyriac => *b"Syrn",
        UScript::Tengwar => *b"Teng",
        UScript::Vai => *b"Vaii",
        UScript::VisibleSpeech => *b"Visp",
        UScript::Cuneiform => *b"Xsux",
        UScript::UnwrittenLanguages => *b"Zxxx",
        UScript::Unknown => *b"Zzzz",
        UScript::Carian => *b"Cari",
        UScript::Japanese => *b"Jpan",
        UScript::TaiTham => *b"Lana",
        UScript::Lycian => *b"Lyci",
        UScript::Lydian => *b"Lydi",
        UScript::OlChiki => *b"Olck",
        UScript::Rejang => *b"Rjng",
        UScript::Saurashtra => *b"Saur",
        UScript::SignWriting => *b"Sgnw",
        UScript::Sundanese => *b"Sund",
        UScript::Moon => *b"Moon",
        UScript::MeeteiMayek => *b"Mtei",
        UScript::ImperialAramaic => *b"Armi",
        UScript::Avestan => *b"Avst",
        UScript::Chakma => *b"Cakm",
        UScript::Korean => *b"Kore",
        UScript::Kaithi => *b"Kthi",
        UScript::Manichaean => *b"Mani",
        UScript::InscriptionalPahlavi => *b"Phli",
        UScript::PsalterPahlavi => *b"Phlp",
        UScript::BookPahlavi => *b"Phlv",
        UScript::InscriptionalParthian => *b"Prti",
        UScript::Samaritan => *b"Samr",
        UScript::TaiViet => *b"Tavt",
        UScript::MathematicalNotation => *b"Zmth",
        UScript::Symbols => *b"Zsym",
        UScript::Bamum => *b"Bamu",
        UScript::Lisu => *b"Lisu",
        UScript::NakhiGeba => *b"Nkgb",
        UScript::OldSouthArabian => *b"Sarb",
        UScript::BassaVah => *b"Bass",
        UScript::Duployan => *b"Dupl",
        UScript::Elbasan => *b"Elba",
        UScript::Grantha => *b"Gran",
        UScript::Kpelle => *b"Kpel",
        UScript::Loma => *b"Loma",
        UScript::MendeKikakui => *b"Mend",
        UScript::MeroiticCursive => *b"Merc",
        UScript::OldNorthArabian => *b"Narb",
        UScript::Nabataean => *b"Nbat",
        UScript::Palmyrene => *b"Palm",
        UScript::Khudawadi => *b"Sind",
        UScript::WarangCiti => *b"Wara",
        UScript::Afaka => *b"Afak",
        UScript::Jurchen => *b"Jurc",
        UScript::Mro => *b"Mroo",
        UScript::Nushu => *b"Nshu",
        UScript::Sharada => *b"Shrd",
        UScript::SoraSompeng => *b"Sora",
        UScript::Takri => *b"Takr",
        UScript::Tangut => *b"Tang",
        UScript::Woleai => *b"Wole",
        UScript::AnatolianHieroglyphs => *b"Hluw",
        UScript::Khojki => *b"Khoj",
        UScript::Tirhuta => *b"Tirh",
        UScript::CaucasianAlbanian => *b"Aghb",
        UScript::Mahajani => *b"Mahj",
        UScript::Ahom => *b"Ahom",
        UScript::Hatran => *b"Hatr",
        UScript::Modi => *b"Modi",
        UScript::Multani => *b"Mult",
        UScript::PauCinHau => *b"Pauc",
        UScript::Siddham => *b"Sidd",
        UScript::Adlam => *b"Adlm",
        UScript::Bhaiksuki => *b"Bhks",
        UScript::Marchen => *b"Marc",
        UScript::Newa => *b"Newa",
        UScript::Osage => *b"Osge",
        UScript::HanWithBopomofo => *b"Hanb",
        UScript::Jamo => *b"Jamo",
        UScript::SymbolsEmoji => *b"Zsye",
        UScript::MasaramGondi => *b"Gonm",
        UScript::Soyombo => *b"Soyo",
        UScript::ZanabazarSquare => *b"Zanb",
        UScript::Dogra => *b"Dogr",
        UScript::GunjalaGondi => *b"Gong",
        UScript::Makasar => *b"Maka",
        UScript::Medefaidrin => *b"Medf",
        UScript::HanifiRohingya => *b"Rohg",
        UScript::Sogdian => *b"Sogd",
        UScript::OldSogdian => *b"Sogo",
        UScript::Elymaic => *b"Elym",
        UScript::NyiakengPuachueHmong => *b"Hmnp",
        UScript::Nandinagari => *b"Nand",
        UScript::Wancho => *b"Wcho",
        UScript::Chorasmian => *b"Chrs",
        UScript::DivesAkuru => *b"Diak",
        UScript::KhitanSmallScript => *b"Kits",
        UScript::Yezidi => *b"Yezi",
        UScript::CyproMinoan => *b"Cpmn",
        UScript::OldUyghur => *b"Ougr",
        UScript::Tangsa => *b"Tnsa",
        UScript::Toto => *b"Toto",
        UScript::Vithkuqi => *b"Vith",
        UScript::Kawi => *b"Kawi",
        UScript::NagMundari => *b"Nagm",
        UScript::ArabicNastaliq => *b"Aran",
        UScript::Garay => *b"Gara",
        UScript::GurungKhema => *b"Gukh",
        UScript::KiratRai => *b"Krai",
        UScript::OlOnal => *b"Onao",
        UScript::Sunuwar => *b"Sunu",
        UScript::Todhri => *b"Todr",
        UScript::TuluTigalari => *b"Tutg",
        UScript::BeriaErfe => *b"Berf",
        UScript::Sidetic => *b"Sidt",
        UScript::TaiYo => *b"Tayo",
        UScript::TolongSiki => *b"Tols",
        UScript::TraditionalHanWithLatin => *b"Hntl",
        _ => return None,
    })
}

/// Returns the registered ISO 15924 script tag for `ch` when `registered` contains an entry
/// covering `ch`'s primary script (or `b"Zmth"` for math alphanumerics).
pub(crate) fn char_script_tag(ch: char, registered: &ScriptFallbackMap) -> Option<[u8; 4]> {
    if registered.is_empty() {
        return None;
    }
    if registered.contains_key(b"Zmth") && fallback::is_math_symbol(ch) {
        return Some(*b"Zmth");
    }
    let script = CodePointMapData::<UScript>::new().get(ch);
    if matches!(script, UScript::Common | UScript::Inherited | UScript::Unknown) {
        return None;
    }
    let tag = script_iso_tag(script)?;
    registered.contains_key(&tag).then_some(tag)
}

/// Scans `text` for contiguous UTF-8 byte ranges whose script has registered fallback families in
/// `registered`.
///
/// Follows UAX #24 / HarfBuzz script resolution so combining marks (`Inherited`, e.g. Hebrew
/// niqqud, Arabic harakat, Greek polytonic diacritics, Syriac points), joiners (`ZWNJ`/`ZWJ`),
/// and `Common` characters whose `Script_Extensions` include the active script stay in the same
/// unbroken run as their base letters.
pub(crate) fn script_runs(text: &str, registered: &ScriptFallbackMap) -> Vec<(Range<usize>, [u8; 4])> {
    if registered.is_empty() || text.is_empty() {
        return Vec::new();
    }
    if text.is_ascii() && !registered.contains_key(b"Latn") {
        return Vec::new();
    }
    let script_map = CodePointMapData::<UScript>::new();
    let swe = ScriptWithExtensions::new();
    let has_math = registered.contains_key(b"Zmth");

    let mut out: Vec<(Range<usize>, [u8; 4])> = Vec::new();
    let mut active: Option<(UScript, [u8; 4])> = None;

    let mut push = |range: Range<usize>, tag: [u8; 4]| match out.last_mut() {
        Some((last, t)) if *t == tag && last.end == range.start => last.end = range.end,
        _ => out.push((range, tag)),
    };

    for (i, ch) in text.char_indices() {
        let end = i + ch.len_utf8();
        if has_math && fallback::is_math_symbol(ch) {
            active = Some((UScript::Common, *b"Zmth"));
            push(i..end, *b"Zmth");
            continue;
        }
        let uscript = script_map.get(ch);
        match uscript {
            UScript::Inherited => {
                if let Some((_, tag)) = active {
                    push(i..end, tag);
                }
            }
            UScript::Common => {
                if matches!(ch, '\u{200C}' | '\u{200D}') {
                    if let Some((_, tag)) = active {
                        push(i..end, tag);
                    }
                    continue;
                }
                if let Some((act_u, act_tag)) = active
                    && act_u != UScript::Common
                    && swe.has_script(ch, act_u)
                {
                    push(i..end, act_tag);
                    continue;
                }
                // Check Script_Extensions for script-specific punctuation (such as Arabic comma
                // or CJK brackets) when it maps to a registered script.
                let exts = swe.get_script_extensions_val(ch);
                let mut matched: Option<(UScript, [u8; 4])> = None;
                for ext in exts.iter() {
                    if let Some(tag) = script_iso_tag(ext)
                        && registered.contains_key(&tag)
                    {
                        matched = Some((ext, tag));
                        break;
                    }
                }
                if let Some((_, tag)) = matched {
                    push(i..end, tag);
                } else {
                    active = None;
                }
            }
            UScript::Unknown => {
                active = None;
            }
            other => {
                if let Some(tag) = script_iso_tag(other)
                    && registered.contains_key(&tag)
                {
                    active = Some((other, tag));
                    push(i..end, tag);
                } else {
                    active = None;
                }
            }
        }
    }
    out
}

#[cfg(test)]
#[path = "script_fonts_tests.rs"]
mod tests;
