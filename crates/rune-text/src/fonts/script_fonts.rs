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

use icu_properties::props::Script as UScript;
use icu_properties::script::ScriptWithExtensions;
use icu_properties::{CodePointMapData, PropertyNamesShort, PropertyNamesShortBorrowed};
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
        Some(chosen.map.clone())
    });
    if let Some(map) = updated {
        measure::note_script_fallbacks(&map);
    }
}

pub(crate) fn chosen_snapshot() -> (u64, ScriptFallbackMap) {
    CHOSEN_SCRIPTS.with_borrow(|c| (c.epoch, c.map.clone()))
}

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

/// Converts an ICU4X `Script` value to its 4-byte ISO 15924 tag.
fn uscript_to_tag(script: UScript, names: PropertyNamesShortBorrowed<'_, UScript>) -> Option<[u8; 4]> {
    let tag = names.get_locale_script(script)?;
    <[u8; 4]>::try_from(tag.as_str().as_bytes()).ok()
}

/// Returns the registered ISO 15924 script tag for `ch` when `registered` contains an entry
/// covering `ch`'s primary script (or `b"Zmth"` for math alphanumerics).
pub(crate) fn char_script_tag(ch: char, registered: &ScriptFallbackMap) -> Option<[u8; 4]> {
    if registered.is_empty() {
        return None;
    }
    if registered.contains_key(b"Zmth") && fallback::is_math_alphanumeric(ch) {
        return Some(*b"Zmth");
    }
    let script = CodePointMapData::<UScript>::new().get(ch);
    if matches!(script, UScript::Common | UScript::Inherited | UScript::Unknown) {
        return None;
    }
    let names = PropertyNamesShort::<UScript>::new();
    let tag = uscript_to_tag(script, names)?;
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
    let names = PropertyNamesShort::<UScript>::new();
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
        if has_math && fallback::is_math_alphanumeric(ch) {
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
                    if let Some(tag) = uscript_to_tag(ext, names)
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
                if let Some(tag) = uscript_to_tag(other, names)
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
