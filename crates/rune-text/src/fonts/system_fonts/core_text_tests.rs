//! What CoreText resolves on macOS: the system font's families by file, hidden-family
//! deduplication, LastResort skipping, and Chinese fallback resolution. A Mac without a font
//! skips what is said about it.

use super::*;

fn fresh_fallback(chars: &[char], locale: Option<&str>) -> Vec<PathBuf> {
    let mut chinese = Chinese::default();
    fallback_family_files_with(chars, locale, &mut ChineseStore::Local(&mut chinese), public_family)
}

fn names(files: &[PathBuf]) -> Vec<String> {
    files.iter().map(|p| p.to_string_lossy().into_owned()).collect()
}

/// Those of `files` (names in `/System/Library/Fonts`) this Mac has, as paths, or `None` to
/// skip when it lacks the first.
fn installed(files: &[&str]) -> Option<Vec<String>> {
    let paths: Vec<String> = files
        .iter()
        .map(|f| format!("/System/Library/Fonts/{f}"))
        .filter(|p| std::path::Path::new(p).exists())
        .collect();
    if !paths.first().is_some_and(|p| p.ends_with(files[0])) {
        eprintln!("skipping: no {}", files[0]);
        return None;
    }
    Some(paths)
}

#[test]
fn the_system_font_comes_from_the_ui_fonts_files_under_each_of_its_names() {
    let Some(ui) = installed(&["SFNS.ttf", "SFNSItalic.ttf"]) else { return };
    for name in ["System Font", ".SF NS", ".SF UI"] {
        assert_eq!(names(&family_files(&[name])), ui, "{name}");
    }
}

#[test]
fn sf_mono_and_sf_rounded_are_the_files_beside_the_ui_fonts() {
    if let Some(mono) = installed(&["SFNSMono.ttf", "SFNSMonoItalic.ttf"]) {
        assert_eq!(names(&family_files(&[".SF NS Mono"])), mono);
        // Both platforms' names in one list load the files once.
        assert_eq!(names(&family_files(&[".SF NS Mono", ".SF UI Mono"])), mono);
    }
    if let Some(rounded) = installed(&["SFNSRounded.ttf"]) {
        assert_eq!(names(&family_files(&[".SF NS Rounded"])), rounded);
        assert_eq!(names(&family_files(&[".SF UI Rounded"])), rounded);
    }
}

#[test]
fn a_public_family_is_still_matched_by_name() {
    for (family, file) in [("Menlo", "Menlo.ttc"), ("Apple Symbols", "Apple Symbols.ttf")] {
        let Some(files) = installed(&[file]) else { continue };
        assert_eq!(names(&family_files(&[family])), files, "{family}");
    }
}

#[test]
fn a_hidden_name_that_is_not_the_system_fonts_has_no_files() {
    for name in [".SF Arabic", ".SF Compact", ".PingFang UI SC", ".Hiragino Kaku Gothic Interface", ".LastResort"] {
        assert!(family_files(&[name]).is_empty(), "{name}");
    }
}

/// Characters the macOS system UI font (`.AppleSystemUIFont`) already covers must skip
/// `public_family` so `SFNS.ttf`'s descriptors are never read and discarded.
#[test]
fn system_font_chars_skip_public_family_scan() {
    let cyrillic: Vec<char> = "абвгдежзийклмноп".chars().collect();
    let mut scans = 0usize;
    let mut chinese = Chinese::default();
    let files = fallback_family_files_with(&cyrillic, None, &mut ChineseStore::Local(&mut chinese), |font| {
        scans += 1;
        public_family(font)
    });
    assert!(files.is_empty(), "system-font chars should add no fallback files: {files:?}");
    assert_eq!(scans, 0, "system-font chars must not call public_family");
}

/// Multiple characters from the same hidden fallback family (e.g. Japanese
/// `.Hiragino Kaku Gothic Interface`) resolve its public family at most once per call.
#[test]
fn hidden_fallback_family_deduplicates_public_family_scan() {
    let japanese: Vec<char> = "あいうえおかきくけこ".chars().collect();
    let mut scans = 0usize;
    let mut chinese = Chinese::default();
    let files = fallback_family_files_with(&japanese, Some("ja"), &mut ChineseStore::Local(&mut chinese), |font| {
        scans += 1;
        public_family(font)
    });
    assert!(!files.is_empty(), "Japanese fallback should find system font files");
    assert!(scans <= 1, "expected at most 1 public_family scan for one hidden family, got {scans}");
    assert_eq!(files, fresh_fallback(&['あ'], Some("ja")));
}

/// `PublicFamilyCache` caches `Some` and `None` lookups while enforcing both its entry and
/// byte caps and ignoring duplicate or oversized entries.
#[test]
fn public_family_cache_bounds_entries_and_bytes() {
    let mut cache = PublicFamilyCache::new();
    cache.insert("/System/Library/Fonts/a.ttc".into(), Some("Hiragino Sans".into()));
    cache.insert("/System/Library/Fonts/b.ttf".into(), None);
    assert_eq!(cache.get("/System/Library/Fonts/a.ttc"), Some(Some("Hiragino Sans".into())));
    assert_eq!(cache.get("/System/Library/Fonts/b.ttf"), Some(None));
    assert_eq!(cache.get("/System/Library/Fonts/missing.ttf"), None);

    // Duplicate keys do not grow entries or bytes.
    let bytes_before = cache.bytes;
    let len_before = cache.entries.len();
    cache.insert("/System/Library/Fonts/a.ttc".into(), Some("Hiragino Sans".into()));
    assert_eq!(cache.entries.len(), len_before);
    assert_eq!(cache.bytes, bytes_before);

    // Oversized entries are skipped without evicting existing ones.
    let huge = "x".repeat(MAX_PUBLIC_FAMILY_BYTES + 1);
    cache.insert(huge.clone(), Some("Too Big".into()));
    assert_eq!(cache.get(&huge), None);
    assert_eq!(cache.entries.len(), len_before);

    // Entry cap evicts the oldest entries first.
    for i in 0..(MAX_PUBLIC_FAMILY_ENTRIES + 10) {
        cache.insert(format!("/f/{i}.ttf"), Some(format!("Family {i}")));
        assert!(cache.entries.len() <= MAX_PUBLIC_FAMILY_ENTRIES);
        assert!(cache.bytes <= MAX_PUBLIC_FAMILY_BYTES);
    }
    assert_eq!(cache.get("/System/Library/Fonts/a.ttc"), None);

    // Byte cap evicts older entries even when entry count is below the entry cap.
    let mut byte_cache = PublicFamilyCache::new();
    let big_val = "v".repeat(2048);
    for i in 0..20 {
        byte_cache.insert(format!("/big/{i}.ttc"), Some(big_val.clone()));
        assert!(byte_cache.entries.len() <= MAX_PUBLIC_FAMILY_ENTRIES);
        assert!(byte_cache.bytes <= MAX_PUBLIC_FAMILY_BYTES);
    }
    assert!(byte_cache.entries.len() < 20);
    assert_eq!(byte_cache.get("/big/0.ttc"), None);
    assert_eq!(byte_cache.get("/big/19.ttc"), Some(Some(big_val)));
}

/// Unassigned code points and noncharacters have no covering font: CoreText answers with
/// `.LastResort`, which `fallback_family_files` must skip without adding `LastResort.otf` or
/// scanning its descriptors.
#[test]
fn uncovered_chars_skip_last_resort() {
    let uncovered = ['\u{0378}', '\u{FDD0}'];
    let mut scans = 0usize;
    let mut chinese = Chinese::default();
    let files = fallback_family_files_with(&uncovered, None, &mut ChineseStore::Local(&mut chinese), |font| {
        scans += 1;
        public_family(font)
    });
    assert!(files.is_empty(), "uncovered chars must not add LastResort or other fallback files: {files:?}");
    assert_eq!(scans, 0, "LastResort must be skipped before calling public_family");
}

/// Real fallback symbols (such as `⏵`) still resolve their font files even when mixed with an
/// uncovered code point, without pulling LastResort along.
#[test]
fn symbol_resolves_without_last_resort_beside_uncovered_char() {
    let symbol = fresh_fallback(&['⏵'], None);
    assert!(!symbol.is_empty(), "symbol fallback should find a system font for ⏵");
    let mixed = fresh_fallback(&['\u{0378}', '\u{FDD0}', '⏵'], None);
    assert_eq!(mixed, symbol, "uncovered chars must not add files beside a real fallback symbol");
}

/// CoreText offers PingFang for Chinese, which Rune can't draw: Simplified takes Hiragino Sans
/// GB and Traditional Heiti TC, once however many characters ask.
#[test]
fn chinese_loads_a_family_that_is_not_pingfang() {
    if let Some(simplified) = installed(&["Hiragino Sans GB.ttc"]) {
        assert_eq!(names(&fresh_fallback(&['\u{4E2D}'], Some("zh-Hans"))), simplified);
        assert_eq!(names(&fresh_fallback(&['\u{4E2D}', '\u{4EEC}', '\u{9F8D}'], Some("zh-Hans"))), simplified);
    }
    if let Some(traditional) = installed(&["STHeiti Light.ttc", "STHeiti Medium.ttc"]) {
        assert_eq!(names(&fresh_fallback(&['\u{4E2D}'], Some("zh-Hant"))), traditional);
    }
}

/// What the first Chinese character found answers the later ones, through one kept state.
#[test]
fn later_chinese_characters_take_the_family_already_found() {
    let Some(simplified) = installed(&["Hiragino Sans GB.ttc"]) else { return };
    let mut chinese = Chinese::default();
    for ch in ['\u{4E2D}', '\u{4EEC}', '\u{9F8D}'] {
        let got = fallback_family_files_with(&[ch], Some("zh-Hans"), &mut ChineseStore::Local(&mut chinese), public_family);
        assert_eq!(names(&got), simplified, "{ch}");
    }
}

/// CoreText queries on plain background threads (without a `CFRunLoop`) run inside an Objective-C
/// autorelease pool that drains on both normal return and unwind.
#[test]
fn core_text_queries_drain_autorelease_pool_on_plain_background_thread() {
    std::thread::Builder::new()
        .name("core-text-pool-test".into())
        .spawn(|| {
            let _ = primary_mono_file(&["Menlo"]);
            let _ = family_files(&["Menlo"]);
            let _ = fallback_family_files(&['⏵'], None);
            let caught = std::panic::catch_unwind(|| {
                with_autorelease_pool::<()>(|| {
                    panic!("simulated unwind inside autorelease pool");
                });
            });
            assert!(caught.is_err());
        })
        .expect("spawn test thread")
        .join()
        .expect("background CoreText thread must exit cleanly");
}
