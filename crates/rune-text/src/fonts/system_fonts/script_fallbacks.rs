//! Select and register CJK and script fallback families in the text system.

use crate::fonts::{aliases::FamilyAliases, language};
use crate::{Collection, FallbackKey, FamilyId, FontFamilyName, Script, SourceCache, TextSystem};

use super::{css_or_named, slot_resolves};
#[cfg(test)]
use super::{LoadedFiles, load_files};

/// Base BCP 47 retry locales for DirectWrite when a regional tag (such as `pa-Arab-PK` without
/// optional Urdu/Punjabi supplemental fonts) yields no local font file.
///
/// Always ends with `""` (DirectWrite's language-neutral invariant locale) unless already tried,
/// preceded by the canonical base language of any covered `SCRIPT_FONTS` script in `chars`
/// (e.g. `"ar"` for Arabic-script Punjabi).
#[cfg(any(windows, test))]
pub(super) fn fallback_retry_locales(chars: &[char], locale: Option<&str>) -> Vec<&'static str> {
    let mut retries: Vec<&'static str> = Vec::new();
    for sf in crate::fonts::fallback::SCRIPT_FONTS {
        if !chars.iter().any(|&ch| sf.covers(ch)) {
            continue;
        }
        let base = match sf.script {
            b"Arab" => "ar",
            b"Hebr" => "he",
            b"Deva" => "hi",
            b"Beng" => "bn",
            b"Thai" => "th",
            _ => continue,
        };
        if locale.is_none_or(|l| !l.eq_ignore_ascii_case(base)) && !retries.contains(&base) {
            retries.push(base);
        }
    }
    if locale != Some("") {
        retries.push("");
    }
    retries
}

/// Built-in Windows families for each `SCRIPT_FONTS` script, used as a last resort if DirectWrite
/// `MapCharacters` yields no local font file even after neutral-locale retries.
#[cfg(windows)]
pub(super) fn windows_script_default_families(script: &[u8; 4]) -> &'static [&'static str] {
    match script {
        b"Arab" | b"Hebr" => &["Segoe UI", "Arial"],
        b"Deva" | b"Beng" => &["Nirmala UI", "Nirmala Text"],
        b"Thai" => &["Leelawadee UI", "Tahoma"],
        _ => &[],
    }
}
/// Han, kana, hangul, bopomofo and their punctuation and full-width forms.
pub(super) fn is_cjk(ch: char) -> bool {
    matches!(ch as u32,
        0x1100..=0x11FF | 0x2E80..=0x2FDF | 0x2FF0..=0x303F | 0x3040..=0x31FF | 0x3200..=0x4DBF | 0x4E00..=0x9FFF
        | 0xA960..=0xA97F | 0xAC00..=0xD7FF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF)
}

/// Deduplicated family IDs resolved from a single slot CSS list (`sans` or `mono`).
fn slot_family_ids(
    collection: &mut Collection,
    aliases: &FamilyAliases,
    slot: &str,
) -> Vec<FamilyId> {
    let mut ids = Vec::new();
    for f in css_or_named(slot) {
        if let FontFamilyName::Named(name) = f
            && let Some(id) = aliases.resolve_id(collection, &name)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

/// Family IDs present in *both* the sans and mono slots. Only families in both slots are already
/// tried before CJK script fallbacks on every text stack; a CJK family in `sans` alone must stay
/// eligible for `cjk_families` so `Family::Mono` and inline `Span::mono()` runs can fall back to it.
pub(super) fn shared_primary_family_ids(
    collection: &mut Collection,
    aliases: &FamilyAliases,
    sans: &str,
    mono: &str,
) -> Vec<FamilyId> {
    let mut shared = slot_family_ids(collection, aliases, sans);
    let mono_ids = slot_family_ids(collection, aliases, mono);
    // Filters the sans list in place instead of collecting a second `Vec`.
    shared.retain(|id| mono_ids.contains(id));
    shared
}

/// Whether family `id`'s default (or first) face maps any CJK codepoint (`is_cjk`) to a non-zero
/// glyph ID. Used to share CJK-capable `sans` families with `mono` via `cjk_families` without
/// adding Latin-only primary fonts to CJK fallback stacks.
fn family_covers_cjk(
    collection: &mut Collection,
    source_cache: &mut SourceCache,
    id: FamilyId,
) -> bool {
    let Some(font) = collection
        .family(id)
        .and_then(|f| f.default_font().or_else(|| f.fonts().first()).cloned())
    else {
        return false;
    };
    let Some(blob) = font.load(Some(source_cache)) else {
        return false;
    };
    let Ok(face) = skrifa::FontRef::from_index(blob.as_ref(), font.index()) else {
        return false;
    };
    use skrifa::MetadataProvider;
    let cmap = face.charmap();
    if ['一', '的', 'あ', '가', 'ㄅ']
        .into_iter()
        .any(|ch| cmap.map(ch).is_some_and(|gid| gid.to_u32() != 0))
    {
        return true;
    }
    cmap.mappings()
        .any(|(cp, gid)| gid.to_u32() != 0 && char::from_u32(cp).is_some_and(is_cjk))
}

/// The CJK fonts in `files` as fallbacks after the app's, memory-mapped, so a 20 MB CJK
/// collection costs a mapping, not a read. Every CJK fallback so far (`all`) is ordered again
/// for each language, so a Japanese font loaded after a Chinese one still comes first for
/// Japanese text.
#[cfg(test)]
pub(super) fn register_system_cjk(
    collection: &mut Collection,
    aliases: &mut FamilyAliases,
    loaded: &mut LoadedFiles,
    files: Vec<std::path::PathBuf>,
    families: (&str, &str),
    all: &mut Vec<FamilyId>,
) {
    let added = load_files(collection, aliases, loaded, files.into_iter().take(16));
    register_system_cjk_ids(collection, aliases, added, families, all);
}

#[cfg(test)]
pub(in crate::fonts) fn register_system_cjk_ids(
    collection: &mut Collection,
    aliases: &FamilyAliases,
    added: Vec<FamilyId>,
    families: (&str, &str),
    all: &mut Vec<FamilyId>,
) {
    let shared_primary = shared_primary_family_ids(collection, aliases, families.0, families.1);
    let before = all.len();
    for id in added {
        if !shared_primary.contains(&id) && !all.contains(&id) {
            all.push(id);
        }
    }
    if all.len() > before {
        language::register(collection, all);
    }
}

fn append_unique_fallbacks(collection: &mut Collection, key: FallbackKey, ids: &[FamilyId]) {
    let existing: Vec<FamilyId> = collection.fallback_families(key).collect();
    let fresh: Vec<FamilyId> = ids.iter().copied().filter(|id| !existing.contains(id)).collect();
    if !fresh.is_empty() {
        collection.append_fallbacks(key, fresh.into_iter());
    }
}

impl TextSystem {
    /// Registers CJK fallback families for all slots: the app's non-primary families, any
    /// CJK-capable `sans` family absent from `mono` (so `Family::Mono` and inline `Span::mono()`
    /// runs inherit it instead of drawing `.notdef`), and any loaded system CJK families not
    /// already present in both `sans` and `mono`. When a slot still resolves to no family and no
    /// bundled family is registered, includes the app's registered families so a host with no
    /// system fonts falls back to a bundled font instead of measuring as zero. Run where the slots
    /// are set.
    pub(crate) fn sync_cjk_fallbacks(&mut self) {
        let collection = &mut self.font_cx.collection;
        let source_cache = &mut self.font_cx.source_cache;
        let aliases = &self.family_aliases;
        let sans_ids = slot_family_ids(collection, aliases, &self.families.0);
        let mono_ids = slot_family_ids(collection, aliases, &self.families.1);
        fn push_unique(dst: &mut Vec<FamilyId>, id: FamilyId) {
            if !dst.contains(&id) { dst.push(id); }
        }
        let mut next: Vec<FamilyId> = Vec::new();
        for &id in &self.fallbacks.own_families {
            if !sans_ids.contains(&id) && !mono_ids.contains(&id) { push_unique(&mut next, id); }
        }
        for &id in &sans_ids {
            if !mono_ids.contains(&id) && !next.contains(&id) && family_covers_cjk(collection, source_cache, id) {
                next.push(id);
            }
        }
        for &id in &self.fallbacks.system_cjk {
            if !(sans_ids.contains(&id) && mono_ids.contains(&id)) { push_unique(&mut next, id); }
        }
        if (!slot_resolves(collection, aliases, &self.sans) || !slot_resolves(collection, aliases, &self.mono))
            && !self.fallbacks.own_families.iter().any(|id| next.contains(id))
        {
            for &id in &self.fallbacks.own_families { push_unique(&mut next, id); }
        }
        if next != self.fallbacks.cjk_families {
            self.register_cjk_fallbacks(&next);
            self.fallbacks.cjk_families = next;
        }
    }

    /// Registers CJK fallback families on `font_cx.collection`, merging monotonically when the
    /// collection is shared across windows so one window never clears another's CJK fallbacks.
    pub(in crate::fonts) fn register_cjk_fallbacks(&mut self, ids: &[FamilyId]) {
        if let Some(shared) = self.shared_fonts.as_ref() {
            let mut global = shared.cjk_fallbacks.lock().unwrap_or_else(|e| e.into_inner());
            let before = global.len();
            for &id in ids {
                if !global.contains(&id) {
                    global.push(id);
                }
            }
            if global.len() > before {
                language::register(&mut self.font_cx.collection, &global);
            }
        } else {
            language::register(&mut self.font_cx.collection, ids);
        }
    }

    /// Appends deduplicated fallback families for `script` (plus `Latn` for Arabic/Hebrew common
    /// punctuation), serialized across windows sharing a collection.
    pub(in crate::fonts) fn append_script_fallbacks(&mut self, script: &[u8; 4], added: &[FamilyId]) {
        if added.is_empty() {
            return;
        }
        let _guard = self
            .shared_fonts
            .as_ref()
            .map(|shared| shared.script_fallbacks.lock().unwrap_or_else(|e| e.into_inner()));
        // The Arabic comma, semicolon and question mark (and Urdu's full stop) are Common
        // characters: after Latin text they join its run, which looks only at Latin fallbacks.
        if matches!(script, b"Arab" | b"Hebr") {
            append_unique_fallbacks(
                &mut self.font_cx.collection,
                FallbackKey::new(Script::from_bytes(*b"Latn"), None),
                added,
            );
        }
        append_unique_fallbacks(
            &mut self.font_cx.collection,
            FallbackKey::new(Script::from_bytes(*script), None),
            added,
        );
    }
}
#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use parley::fontique::Blob;

    use super::fallback_retry_locales;
    use crate::TextSystem;
    use crate::fonts::fallback;
    use crate::fonts::system_fonts::tests::make_test_font;

    #[test]
    fn pa_arab_pk_retries_base_arabic_then_neutral_locale() {
        assert_eq!(fallback_retry_locales(&['گ', 'ں'], Some("pa-Arab-PK")), vec!["ar", ""]);
        assert_eq!(fallback_retry_locales(&['گ'], Some("ar")), vec![""]);
        assert_eq!(fallback_retry_locales(&['گ'], Some("")), vec!["ar"]);
        assert_eq!(fallback_retry_locales(&['ש'], Some("yi-Hebr")), vec!["he", ""]);
        assert_eq!(fallback_retry_locales(&['ཀ'], Some("dz")), vec![""]);
    }

    #[test]
    fn empty_script_fallback_never_permanently_latches_script_bit() {
        let arab_idx = fallback::SCRIPT_FONTS
            .iter()
            .position(|f| f.script == b"Arab")
            .expect("Arab script entry");
        let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
        assert_eq!(ts.scripts & (1u64 << arab_idx), 0);

        // Failed lookup (zero families returned) must NOT latch the script bit.
        assert!(!ts.register_script_entries(arab_idx, Vec::new()));
        assert_eq!(
            ts.scripts & (1u64 << arab_idx),
            0,
            "empty script load must not permanently latch self.scripts"
        );

        if !crate::system_fonts_enabled() {
            return;
        }
        // Subsequent retry returning a real Arabic font registers and latches the bit.
        let arabic_bytes = make_test_font("TestArabicFallback", &['گ', 'ھ', 'ر', 'ں'], false);
        let entry = (PathBuf::from("test-arabic-fallback.ttf"), Blob::new(Arc::new(arabic_bytes)));
        assert!(ts.register_script_entries(arab_idx, vec![entry]));
        assert_ne!(
            ts.scripts & (1u64 << arab_idx),
            0,
            "successful script load should latch self.scripts"
        );
    }
}
