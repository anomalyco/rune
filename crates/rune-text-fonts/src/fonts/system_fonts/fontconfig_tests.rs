//! Fontconfig path-cache prewarming tests (Linux and the BSDs).

use super::super::blobs;
use super::{
    COMMON_FALLBACK_SAMPLES, preload_common_fallbacks, push_unique, try_cached_emoji,
    try_cached_fallback_family_files, try_cached_family_files, try_cached_monospace,
};

#[test]
fn preload_common_fallbacks_warms_path_caches_without_mapping_blobs() {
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
