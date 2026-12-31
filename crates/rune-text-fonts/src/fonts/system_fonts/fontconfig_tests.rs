//! Fontconfig path-cache prewarming tests (Linux and the BSDs).

use crate::fonts::locale::Script;

use super::super::blobs;
use std::path::{Path, PathBuf};

use super::super::fontconfig_ffi::charset::{MAX_CHAR_FALLBACK_FILES, prioritize_family_paths};
use super::super::fontconfig_ffi::{SCRIPT_SAMPLES, script_sample};
use super::{
    COMMON_FALLBACK_SAMPLES, PathCache, all_files, char_cache, is_char_fallback_eligible,
    missing_char_family_files, preload_common_fallbacks, push_unique, try_cached_emoji,
    try_cached_fallback_family_files, try_cached_family_files, try_cached_missing_char_family_files,
    try_cached_monospace,
};

#[test]
fn preload_common_fallbacks_warms_path_caches_without_mapping_blobs() {
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
    if !super::super::system_fonts_enabled() {
        return;
    }

    let before = blobs::test_load_calls();
    preload_common_fallbacks();
    assert_eq!(
        blobs::test_load_calls(),
        before,
        "preload_common_fallbacks must not call blobs::load_blob or blobs::preload_paths",
    );

    let mut resolved = Vec::new();

    for &name in super::super::LINUX_SYMBOL_FAMILIES.iter().chain(super::super::LINUX_EMOJI_FAMILIES) {
        let files = try_cached_family_files(&[name])
            .unwrap_or_else(|| panic!("family_cache missing {name} after prewarm"));
        push_unique(&mut resolved, files);
    }
    for &name in super::super::SYSTEM_MONO_FAMILIES {
        let files = try_cached_family_files(&[name])
            .unwrap_or_else(|| panic!("family_cache missing {name} after prewarm"));
        push_unique(&mut resolved, files);
    }
    for (sample, locale) in COMMON_FALLBACK_SAMPLES {
        let files = try_cached_fallback_family_files(&[sample], locale).unwrap_or_else(|| {
            panic!("script_cache missing ({sample:?}, {locale:?}) after prewarm")
        });
        push_unique(&mut resolved, files);
    }
    assert_eq!(
        try_cached_fallback_family_files(&['（'], None),
        try_cached_fallback_family_files(&['\u{6F22}'], None),
        "standalone fullwidth punctuation must reuse the prewarmed Hani fallback cache entry",
    );
    assert_eq!(
        try_cached_fallback_family_files(&['︙'], Some("ja")),
        try_cached_fallback_family_files(&['\u{6F22}'], Some("ja")),
        "standalone vertical CJK punctuation must reuse the locale-scoped Hani fallback cache entry",
    );
    let emoji_entry = try_cached_emoji().expect("EMOJI_CACHE must be initialized after prewarm");
    if let Some((_, files)) = emoji_entry {
        push_unique(&mut resolved, files);
    }
    let mono_entry = try_cached_monospace().expect("MONO_CACHE must be initialized after prewarm");
    if let Some((_, files)) = mono_entry {
        push_unique(&mut resolved, files);
    }

    // Verify the first resolved path still loads lazily through `blobs::load_blob`.
    if let Some(first) = resolved.first() {
        let loaded = blobs::load_blob(first);
        assert_eq!(
            blobs::test_load_calls(),
            before + 1,
            "lazy load_blob must increment the thread-local blob load counter once",
        );
        if let Some(blob) = loaded {
            assert!(!blob.as_ref().is_empty());
            let cached = blobs::try_cached_blob(first)
                .expect("lazy load must populate blob cache")
                .expect("lazy load must cache the loaded blob");
            assert_eq!(cached.id(), blob.id());
        }
    }
}

#[test]
fn packed_script_samples_round_trip_every_entry_and_reject_unknown_tags() {
    assert_eq!(SCRIPT_SAMPLES.len(), 161);
    for win in SCRIPT_SAMPLES.windows(2) {
        assert!(win[0].0 < win[1].0, "tags must be strictly sorted: {:?} >= {:?}", win[0].0, win[1].0);
    }
    let mut total_bytes = 0usize;
    for &(tag, expected) in SCRIPT_SAMPLES {
        assert!(!expected.is_empty(), "empty sample for {:?}", std::str::from_utf8(&tag));
        assert_eq!(
            script_sample(Script::from_bytes(tag)),
            Some(expected),
            "packed lookup mismatch for {:?}",
            std::str::from_utf8(&tag),
        );
        total_bytes += expected.len();
    }
    assert_eq!(total_bytes, 2_584);
    assert!(total_bytes <= usize::from(u16::MAX));
    for (tag, expected) in [
        (*b"Adlm", "𞤀𞤁𞤂𞤃"),
        (*b"Bali", "\u{1b00}\u{1b01}\u{1b02}\u{1b03}ᬄᬅ"),
        (*b"Hang", "가"),
        (*b"Latn", "abcdefgABCDEFG"),
        (*b"Ogam", "\u{1680}ᚁᚂᚃ"),
        (*b"Zanb", "𑨀\u{11a01}\u{11a02}𑨋"),
    ] {
        assert_eq!(script_sample(Script::from_bytes(tag)), Some(expected));
    }
    for unknown in [*b"\0\0\0\0", *b"AAAA", *b"Arac", *b"Zzzz", *b"zzzz"] {
        assert_eq!(script_sample(Script::from_bytes(unknown)), None);
    }
}

fn file_covers_char(path: &Path, ch: char) -> bool {
    let Ok(data) = std::fs::read(path) else {
        return false;
    };
    let Ok(count) = rune_font::face_count(&data) else {
        return false;
    };
    (0..count).any(|i| {
        rune_font::FontRef::from_index(&data, i)
            .ok()
            .and_then(|face| face.cmap().ok())
            .is_some_and(|cmap| cmap.map(ch).is_some_and(|gid| gid != rune_font::GlyphId::NOTDEF))
    })
}

#[test]
fn prioritize_family_paths_keeps_matched_first_and_enforces_limit() {
    let all: Vec<PathBuf> = (0..20).map(|i| PathBuf::from(format!("/fonts/f{i}.ttf"))).collect();
    let matched = Path::new("/fonts/f19.ttf");
    let got = prioritize_family_paths(&all, Some(matched), MAX_CHAR_FALLBACK_FILES);
    assert_eq!(got.len(), MAX_CHAR_FALLBACK_FILES);
    assert_eq!(got[0], matched);
    assert_eq!(got[1], PathBuf::from("/fonts/f0.ttf"));
    assert_eq!(got.iter().filter(|p| p.as_path() == matched).count(), 1);

    assert!(prioritize_family_paths(&all, Some(matched), 0).is_empty());

    let dup = vec![
        PathBuf::from("/fonts/a.ttf"),
        PathBuf::from("/fonts/a.ttf"),
        PathBuf::from("/fonts/b.ttf"),
    ];
    assert_eq!(
        prioritize_family_paths(&dup, Some(Path::new("/fonts/other.ttf")), 4),
        vec![PathBuf::from("/fonts/a.ttf"), PathBuf::from("/fonts/b.ttf")],
    );
}

#[test]
fn char_path_cache_retains_negative_hits_and_evicts_within_bounds() {
    let mut cache: PathCache<char> = PathCache::new(2, 64);
    assert_eq!(cache.get(&'\u{0378}'), None);
    cache.insert('\u{0378}', Vec::new());
    assert_eq!(cache.get(&'\u{0378}'), Some(Vec::new()));

    cache.insert('\u{2E1C}', vec![PathBuf::from("/fonts/a.ttf")]);
    cache.insert('\u{2E1D}', vec![PathBuf::from("/fonts/b.ttf")]);
    assert_eq!(cache.get(&'\u{0378}'), None, "oldest entry must evict past max_entries");
    assert_eq!(cache.get(&'\u{2E1C}'), Some(vec![PathBuf::from("/fonts/a.ttf")]));
    assert_eq!(cache.get(&'\u{2E1D}'), Some(vec![PathBuf::from("/fonts/b.ttf")]));

    // Byte budget evicts earlier entries even when entry count is below the cap.
    let mut byte_cache: PathCache<char> = PathCache::new(8, 20);
    byte_cache.insert('α', vec![PathBuf::from("/fonts/12345.ttf")]); // 16 bytes
    byte_cache.insert('β', vec![PathBuf::from("/fonts/67890.ttf")]); // 16 bytes
    assert_eq!(byte_cache.get(&'α'), None);
    assert_eq!(byte_cache.get(&'β'), Some(vec![PathBuf::from("/fonts/67890.ttf")]));
}

#[test]
fn missing_char_fallback_skips_ineligible_and_caches_unassigned_miss() {
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
    for ch in ['a', ' ', '\n', '\0', '\u{200B}', '\u{FE0F}', '\u{E000}'] {
        assert!(!is_char_fallback_eligible(ch), "{ch:?} must not trigger per-char lookup");
    }
    assert!(is_char_fallback_eligible('\u{2E1C}'));
    assert!(is_char_fallback_eligible('\u{1D25}'));

    assert_eq!(try_cached_missing_char_family_files(&[], None), Some(Vec::new()));
    assert_eq!(
        try_cached_missing_char_family_files(&['\0', '\n', '\u{200B}', '\u{FE0F}', '\u{E000}'], None),
        Some(Vec::new()),
    );
    assert!(missing_char_family_files(&[], None).is_empty());
    assert!(missing_char_family_files(&['\u{E000}'], None).is_empty());
    assert_eq!(
        char_cache().lock().unwrap_or_else(|e| e.into_inner()).get(&'\u{E000}'),
        None,
    );

    if !super::super::system_fonts_enabled() {
        return;
    }
    // U+0378 is an unassigned code point; lookup must not map font blobs and must cache the miss.
    let before = blobs::test_load_calls();
    let unassigned = missing_char_family_files(&['\u{0378}'], None);
    assert_eq!(blobs::test_load_calls(), before, "missing-char lookup must not map font blobs");
    assert_eq!(
        try_cached_missing_char_family_files(&['\u{0378}'], None),
        Some(unassigned),
        "unassigned code point lookup must be cached (including when empty)",
    );
}

#[test]
fn missing_char_fallback_finds_installed_common_and_rare_latin_fonts() {
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
    if !super::super::system_fonts_enabled() {
        return;
    }
    let Some(installed) = all_files() else {
        return;
    };
    let probes = ['\u{2E1C}', '\u{2E1D}', '\u{1D25}', '\u{2603}', '\u{2192}', '\u{2605}'];
    let before = blobs::test_load_calls();
    let _batch = missing_char_family_files(&probes, None);
    assert_eq!(blobs::test_load_calls(), before, "missing-char lookup must not map font blobs");

    for ch in probes {
        let cached = try_cached_missing_char_family_files(&[ch], None)
            .unwrap_or_else(|| panic!("U+{:04X} must be cached after batch lookup", ch as u32));
        let any_installed = installed.iter().any(|path| file_covers_char(path, ch));
        if any_installed {
            assert!(
                cached.iter().any(|path| file_covers_char(path, ch)),
                "U+{:04X} is covered by an installed font, but missing_char_family_files returned {cached:?}",
                ch as u32,
            );
        }
    }
}

#[test]
fn myanmar_fallback_prefers_mym2_otlayout_and_my_lang() {
    use super::super::fontconfig_ffi::{
        capability_has_otlayout, default_script_lang, preferred_otlayout_tag,
        select_fallback_candidate,
    };

    let mymr = Script::from_bytes(*b"Mymr");
    let arab = Script::from_bytes(*b"Arab");
    let latn = Script::from_bytes(*b"Latn");

    assert_eq!(default_script_lang(mymr), Some("my"));
    assert_eq!(default_script_lang(latn), None);
    assert_eq!(preferred_otlayout_tag(mymr), Some("mym2"));
    assert_eq!(preferred_otlayout_tag(arab), Some("arab"));
    assert_eq!(preferred_otlayout_tag(latn), None);

    let sample = script_sample(mymr).expect("Mymr sample");
    let sample_len = sample.chars().count() as u32;
    assert_eq!(sample_len, 8);

    // GNU Unifont (`otlayout:DFLT otlayout:thai`) and Zawgyi (`otlayout:DFLT`) lack `mym2`.
    let unifont_has = capability_has_otlayout("otlayout:DFLT otlayout:thai", "mym2");
    let zawgyi_has = capability_has_otlayout("otlayout:DFLT", "mym2");
    let noto_has = capability_has_otlayout("otlayout:mym2", "mym2");
    assert!(!unifont_has && !zawgyi_has && noto_has);

    assert_eq!(
        select_fallback_candidate(
            [
                (Some(0), unifont_has, sample_len),
                (Some(1), zawgyi_has, sample_len),
                (Some(2), noto_has, sample_len),
            ],
            sample_len,
            true,
        ),
        Some(2),
    );
}

#[test]
fn fontconfig_unique_paths_and_prioritize_dedup_by_inode() {
    use super::super::fontconfig_ffi::{FcFaceEntry, FcFamilyEntry, FontconfigSystem};

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            drop(std::fs::remove_dir_all(&self.0));
        }
    }

    let dir = std::env::temp_dir().join(format!("rune-fc-inode-dedup-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&dir));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let tmp = TempDir(dir);

    let orig = tmp.0.join("a.ttc");
    let hard = tmp.0.join("b.ttc");
    let sym = tmp.0.join("c.ttc");
    let copy = tmp.0.join("d.ttc");
    let missing = tmp.0.join("missing.ttf");
    std::fs::write(&orig, b"ttc-bytes").expect("write orig");
    std::fs::hard_link(&orig, &hard).expect("hard link");
    std::os::unix::fs::symlink(&orig, &sym).expect("symlink");
    std::fs::write(&copy, b"ttc-bytes").expect("write copy");

    let face = |path: &Path, index: u32, weight: f32| FcFaceEntry {
        path: path.to_path_buf(),
        index,
        weight,
        weight_range: None,
        slant: 0,
        spacing: None,
    };
    let entry = FcFamilyEntry {
        name: String::from("Test Family"),
        faces: vec![
            face(&orig, 0, 700.0),
            face(&orig, 1, 400.0),
            face(&hard, 0, 700.0),
            face(&hard, 1, 400.0),
            face(&sym, 0, 700.0),
            face(&copy, 0, 400.0),
            face(&missing, 0, 400.0),
        ],
    };

    assert_eq!(
        FontconfigSystem::unique_paths(&entry),
        vec![orig.clone(), copy, missing],
    );
    assert!(entry.faces.iter().any(|f| f.index == 0));
    assert!(entry.faces.iter().any(|f| f.index == 1));

    // When FcFontSort matches a hardlink or symlink alias of a path past MAX_CHAR_FALLBACK_FILES,
    // the kept canonical path is promoted to index 0 instead of being truncated away.
    let mut many: Vec<PathBuf> =
        (0..19).map(|i| PathBuf::from(format!("/nonexistent/f{i}.ttf"))).collect();
    many.push(orig.clone());
    for alias in [&hard, &sym] {
        let got = prioritize_family_paths(&many, Some(alias.as_path()), MAX_CHAR_FALLBACK_FILES);
        assert_eq!(got.len(), MAX_CHAR_FALLBACK_FILES);
        assert_eq!(got[0], orig);
        assert_eq!(got.iter().filter(|p| p.as_path() == orig.as_path()).count(), 1);
    }
}
