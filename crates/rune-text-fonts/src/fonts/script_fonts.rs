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

use rune_unicode::{Script as UScript, has_script_extension, script, script_extensions};

use super::FontState;
use super::measure_scope;
use crate::fonts::fallback;

pub use rune_text_types::font_types::{
    ScriptFallbackMap, ScriptTag, build_script_map, parse_script_families,
};

#[derive(Default)]
struct ChosenScripts {
    epoch: u64,
    map: ScriptFallbackMap,
}

rune_core::tls::thread_local! {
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
        measure_scope::note_script_fallbacks(&map);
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
        measure_scope::note_script_fallbacks(&map);
    }
}

pub fn chosen_snapshot() -> (u64, ScriptFallbackMap) {
    CHOSEN_SCRIPTS.with_borrow(|c| (c.epoch, c.map.clone()))
}

#[inline]
pub fn chosen_epoch() -> u64 {
    CHOSEN_SCRIPTS.with_borrow(|c| c.epoch)
}

impl FontState {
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
            measure_scope::note_script_fallbacks(&self.script_fallbacks);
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
            measure_scope::note_script_fallbacks(&self.script_fallbacks);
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
            measure_scope::note_script_fallbacks(&self.script_fallbacks);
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
            measure_scope::note_script_fallbacks(&self.script_fallbacks);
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
    /// `measure::with_text`'s thread-local measurer.
    pub fn apply_script_fallbacks(&mut self, map: &ScriptFallbackMap) {
        if self.script_fallbacks == *map {
            return;
        }
        self.script_fallbacks = map.clone();
        self.drop_shaped();
    }

    /// Whether the thread-local script fallback map ([`set_script_fonts`]) changed since this
    /// text system last followed it.
    pub fn script_fonts_behind(&self) -> bool {
        !self.isolated && chosen_epoch() != self.script_fonts_epoch
    }

    /// Follows any change made via [`set_script_fonts`] / [`choose_script_fallback`] since this
    /// text system last checked; returns `true` when its map changed.
    pub fn follow_script_fonts(&mut self) -> bool {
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
/// Returns the canonical 4-byte ISO 15924 script tag for `script` from `rune-unicode`.
#[inline]
pub const fn script_iso_tag(script: UScript) -> Option<[u8; 4]> {
    Some(script.iso15924_tag())
}

/// Whether `ch` is a Unicode `Common`-script CJK punctuation, symbol, or fullwidth character.
///
/// Explicitly requires `UScript::Common` so `Inherited` combining marks (`U+302A..=U+302D`,
/// `U+3099..=U+309A`) stay attached to their base script. Shared with `rune-text`'s shaper
/// itemization so `script_runs` and segment itemization agree on CJK punctuation.
#[inline]
pub const fn is_cjk_common_char(ch: char, uscript: UScript) -> bool {
    matches!(uscript, UScript::Common)
        && matches!(
            ch as u32,
            0x2E80..=0x2FDF
                | 0x2FF0..=0x303F
                | 0x30A0
                | 0x30FB..=0x30FC
                | 0x3190..=0x319F
                | 0x31C0..=0x31EF
                | 0x3200..=0x33FF
                | 0xFE10..=0xFE1F
                | 0xFE30..=0xFE6F
                | 0xFF01..=0xFF65
                | 0xFFE0..=0xFFEF
        )
}

fn next_strong_script(text: &str, from: usize) -> (usize, Option<UScript>) {
    for (rel, ch) in text[from..].char_indices() {
        let sc = script(ch);
        if !sc.is_neutral() {
            return (from + rel + ch.len_utf8(), Some(sc));
        }
    }
    (text.len(), None)
}

/// Returns the registered ISO 15924 script tag for `ch` when `registered` contains an entry
/// covering `ch`'s primary script (or `b"Zmth"` for math alphanumerics, or `b"Hani"` for
/// `Common`-script CJK punctuation/fullwidth forms).
pub fn char_script_tag(ch: char, registered: &ScriptFallbackMap) -> Option<[u8; 4]> {
    if registered.is_empty() {
        return None;
    }
    if registered.contains_key(b"Zmth") && fallback::is_math_symbol(ch) {
        return Some(*b"Zmth");
    }
    let uscript = script(ch);
    if uscript.is_neutral() {
        return (registered.contains_key(b"Hani") && is_cjk_common_char(ch, uscript))
            .then_some(*b"Hani");
    }
    let tag = script_iso_tag(uscript)?;
    registered.contains_key(&tag).then_some(tag)
}

/// Scans `text` for contiguous UTF-8 byte ranges whose script has registered fallback families in
/// `registered`.
///
/// Follows UAX #24 / HarfBuzz script resolution so combining marks (`Inherited`, e.g. Hebrew
/// niqqud, Arabic harakat, Greek polytonic diacritics, Syriac points), joiners (`ZWNJ`/`ZWJ`),
/// and `Common` characters whose `Script_Extensions` include the active script stay in the same
/// unbroken run as their base letters.
pub fn script_runs(text: &str, registered: &ScriptFallbackMap) -> Vec<(Range<usize>, [u8; 4])> {
    if registered.is_empty() || text.is_empty() {
        return Vec::new();
    }
    if text.is_ascii() && !registered.contains_key(b"Latn") {
        return Vec::new();
    }
    let has_math = registered.contains_key(b"Zmth");

    let mut out: Vec<(Range<usize>, [u8; 4])> = Vec::new();
    let mut active: Option<(UScript, [u8; 4])> = None;
    // Cached `(end_byte, script)` of the next non-neutral char so consecutive CJK punctuation is O(N).
    let mut next_strong: (usize, Option<UScript>) = (0, None);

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
        let uscript = script(ch);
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
                let cjk_common = is_cjk_common_char(ch, UScript::Common);
                if let Some((act_u, act_tag)) = active
                    && act_u != UScript::Common
                    && (has_script_extension(ch, act_u) || (cjk_common && act_u.is_cjk()))
                {
                    push(i..end, act_tag);
                    continue;
                }
                if cjk_common {
                    if i >= next_strong.0 {
                        next_strong = next_strong_script(text, end);
                    }
                    if let Some(sc) = next_strong.1
                        && sc.is_cjk()
                        && let Some(tag) = script_iso_tag(sc).filter(|tag| registered.contains_key(tag))
                    {
                        active = None;
                        push(i..end, tag);
                        continue;
                    }
                }
                // Check Script_Extensions for script-specific punctuation (such as Arabic comma
                // or CJK brackets) when it maps to a registered script.
                let mut matched: Option<(UScript, [u8; 4])> = None;
                for &ext in script_extensions(ch) {
                    if let Some(tag) = script_iso_tag(ext)
                        && registered.contains_key(&tag)
                    {
                        matched = Some((ext, tag));
                        break;
                    }
                }
                if let Some((_, tag)) = matched {
                    push(i..end, tag);
                } else if cjk_common && registered.contains_key(b"Hani") {
                    active = None;
                    push(i..end, *b"Hani");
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
