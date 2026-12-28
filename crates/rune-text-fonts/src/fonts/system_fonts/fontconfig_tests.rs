//! Fontconfig path-cache prewarming tests (Linux and the BSDs).

use crate::fonts::locale::Script;

use super::super::blobs;
use super::super::fontconfig_ffi::{SCRIPT_SAMPLES, script_sample};
use super::{
    COMMON_FALLBACK_SAMPLES, preload_common_fallbacks, push_unique, try_cached_emoji,
    try_cached_fallback_family_files, try_cached_family_files, try_cached_monospace,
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

    for &name in super::super::LINUX_SYMBOL_FAMILIES {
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
