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
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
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
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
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
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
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
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
    let symbol = fresh_fallback(&['⏵'], None);
    assert!(!symbol.is_empty(), "symbol fallback should find a system font for ⏵");
    let mixed = fresh_fallback(&['\u{0378}', '\u{FDD0}', '⏵'], None);
    assert_eq!(mixed, symbol, "uncovered chars must not add files beside a real fallback symbol");
}

/// Whether CoreText's Chinese fallback for `locale` on this host is a PingFang face that lacks
/// readable outlines (`hvgl`-only on macOS 15+). Returns `None` when CoreText resolves another
/// family or no font at all.
fn system_chinese_pingfang_is_unsupported(locale: &str) -> Option<bool> {
    let base = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 0.0, None)?;
    let text = CFString::from_str("\u{4E2D}");
    let lang = CFString::from_str(locale);
    let font = base.for_string_with_language(
        &text,
        CFRange::new(0, text.utf16_len() as CFIndex),
        Some(&lang),
    )?;
    // SAFETY: `font` is a live `CTFont` and `kCTFontURLAttribute` is a read-only key.
    let (family, path) =
        unsafe { (font_family_name(&font), path_of(font.copy_attribute(kCTFontURLAttribute))) };
    let fam = family.as_deref().unwrap_or("");
    is_pingfang(fam, path.as_deref()).then(|| is_unsupported_pingfang(&font, fam, path.as_deref()))
}

/// CoreText offers PingFang for Chinese: when PingFang lacks supported outlines, Simplified takes
/// Hiragino Sans GB and Traditional takes Heiti TC; when PingFang exposes supported outlines
/// (`glyf`/`CFF `/`CFF2`/`hvgl`), it is loaded directly.
#[test]
fn chinese_loads_supported_pingfang_or_non_pingfang_fallback() {
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
    if system_chinese_pingfang_is_unsupported("zh-Hans") == Some(false) {
        let single = fresh_fallback(&['\u{4E2D}'], Some("zh-Hans"));
        assert!(single.iter().any(|p| is_pingfang("", Some(p))), "expected PingFang: {single:?}");
        assert_eq!(fresh_fallback(&['\u{4E2D}', '\u{4EEC}', '\u{9F8D}'], Some("zh-Hans")), single);
    } else if let Some(simplified) = installed(&["Hiragino Sans GB.ttc"]) {
        assert_eq!(names(&fresh_fallback(&['\u{4E2D}'], Some("zh-Hans"))), simplified);
        assert_eq!(
            names(&fresh_fallback(&['\u{4E2D}', '\u{4EEC}', '\u{9F8D}'], Some("zh-Hans"))),
            simplified
        );
    }
    if system_chinese_pingfang_is_unsupported("zh-Hant") == Some(false) {
        let trad = fresh_fallback(&['\u{4E2D}'], Some("zh-Hant"));
        assert!(trad.iter().any(|p| is_pingfang("", Some(p))), "expected PingFang: {trad:?}");
    } else if let Some(traditional) = installed(&["STHeiti Light.ttc", "STHeiti Medium.ttc"]) {
        assert_eq!(names(&fresh_fallback(&['\u{4E2D}'], Some("zh-Hant"))), traditional);
    }
}

/// What the first Chinese character found answers the later ones, through one kept state.
#[test]
fn later_chinese_characters_take_the_family_already_found() {
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
    let expected = if system_chinese_pingfang_is_unsupported("zh-Hans") == Some(false) {
        let files = names(&fresh_fallback(&['\u{4E2D}'], Some("zh-Hans")));
        assert!(!files.is_empty(), "expected readable PingFang fallback");
        files
    } else {
        let Some(simplified) = installed(&["Hiragino Sans GB.ttc"]) else { return };
        simplified
    };
    let mut chinese = Chinese::default();
    for ch in ['\u{4E2D}', '\u{4EEC}', '\u{9F8D}'] {
        let got = fallback_family_files_with(
            &[ch],
            Some("zh-Hans"),
            &mut ChineseStore::Local(&mut chinese),
            public_family,
        );
        assert_eq!(names(&got), expected, "{ch}");
    }
}

/// CoreText queries on plain background threads (without a `CFRunLoop`) run inside an Objective-C
/// autorelease pool that drains on both normal return and unwind.
#[test]
fn core_text_queries_drain_autorelease_pool_on_plain_background_thread() {
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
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

/// Synthesizes a minimal valid TrueType SFNT covering a single BMP glyph `ch` whose `name` table
/// has `count = 0` (zero name records), so CoreText's `CTFontCopyFamilyName` /
/// `kCTFontFamilyNameAttribute` returns `NULL`.
fn nameless_sfnt(ch: char) -> Vec<u8> {
    let cp = u16::try_from(u32::from(ch)).expect("test char must be in BMP");
    assert!(cp < 0xFFFF, "test char must not be the cmap sentinel 0xFFFF");

    // `cmap`: Format 4 subtable mapping `cp -> glyph 1`, exposed under both Unicode BMP (0, 3)
    // and Windows BMP (3, 1).
    let id_delta = 1u16.wrapping_sub(cp);
    let mut cmap = Vec::with_capacity(52);
    for v in [0u16, 2, 0, 3] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    cmap.extend_from_slice(&20u32.to_be_bytes());
    for v in [3u16, 1] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    cmap.extend_from_slice(&20u32.to_be_bytes());
    for v in [4u16, 32, 0, 4, 4, 1, 0, cp, 0xFFFF, 0, cp, 0xFFFF, id_delta, 1, 0, 0] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    assert_eq!(cmap.len(), 52);

    // `glyf`: glyph 0 (`.notdef`) is empty; glyph 1 is a 1-contour, 3-point triangle.
    let mut glyf = Vec::with_capacity(32);
    for v in [1i16, 0, 0, 500, 700] {
        glyf.extend_from_slice(&v.to_be_bytes());
    }
    glyf.extend_from_slice(&2u16.to_be_bytes()); // endPtsOfContours[0]
    glyf.extend_from_slice(&0u16.to_be_bytes()); // instructionLength
    glyf.extend_from_slice(&[0x01, 0x01, 0x01]); // flags: all on-curve, 16-bit deltas
    for dx in [0i16, 500, -250] {
        glyf.extend_from_slice(&dx.to_be_bytes());
    }
    for dy in [0i16, 0, 700] {
        glyf.extend_from_slice(&dy.to_be_bytes());
    }
    glyf.resize(32, 0);

    // `loca` (long 32-bit offsets, `indexToLocFormat = 1`): glyph 0 = 0..0, glyph 1 = 0..32.
    let mut loca = Vec::with_capacity(12);
    for off in [0u32, 0, glyf.len() as u32] {
        loca.extend_from_slice(&off.to_be_bytes());
    }

    // `head` (54 bytes; `checkSumAdjustment` at bytes 8..12 is filled after SFNT assembly).
    let mut head = Vec::with_capacity(54);
    head.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // majorVersion=1, minorVersion=0
    head.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // fontRevision=1.0
    head.extend_from_slice(&0u32.to_be_bytes()); // checkSumAdjustment placeholder
    head.extend_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magicNumber
    for v in [0x0003u16, 1000] {
        head.extend_from_slice(&v.to_be_bytes());
    }
    head.extend_from_slice(&[0u8; 16]); // created, modified
    for v in [0i16, 0, 500, 700, 0, 8, 2, 1, 0] {
        head.extend_from_slice(&v.to_be_bytes());
    }
    assert_eq!(head.len(), 54);

    // `hhea` (36 bytes): 2 horizontal metrics.
    let mut hhea = Vec::with_capacity(36);
    hhea.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    for v in [800i16, -200, 0, 600, 0, 100, 500, 1, 0, 0, 0, 0, 0, 0, 0, 2] {
        hhea.extend_from_slice(&v.to_be_bytes());
    }
    assert_eq!(hhea.len(), 36);

    // `hmtx` (8 bytes): advanceWidth=600, lsb=0 for both glyphs.
    let mut hmtx = Vec::with_capacity(8);
    for v in [600u16, 0, 600, 0] {
        hmtx.extend_from_slice(&v.to_be_bytes());
    }

    // `maxp` (32 bytes, version 1.0): 2 glyphs, 3 points, 1 contour, maxZones = 1.
    let mut maxp = vec![0u8; 32];
    maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&2u16.to_be_bytes());
    maxp[6..8].copy_from_slice(&3u16.to_be_bytes());
    maxp[8..10].copy_from_slice(&1u16.to_be_bytes());
    maxp[14..16].copy_from_slice(&1u16.to_be_bytes());

    // `OS/2` (96 bytes, version 4).
    let mut os2 = vec![0u8; 96];
    os2[0..2].copy_from_slice(&4u16.to_be_bytes()); // version
    os2[2..4].copy_from_slice(&600i16.to_be_bytes()); // xAvgCharWidth
    os2[4..6].copy_from_slice(&400u16.to_be_bytes()); // usWeightClass
    os2[6..8].copy_from_slice(&5u16.to_be_bytes()); // usWidthClass
    if (0xE000..=0xF8FF).contains(&cp) {
        os2[46..50].copy_from_slice(&(1u32 << 28).to_be_bytes()); // ulUnicodeRange2: Private Use
    } else if (0x2A00..=0x2AFF).contains(&cp) {
        os2[46..50].copy_from_slice(&(1u32 << 6).to_be_bytes()); // ulUnicodeRange2: Math
    }
    os2[58..62].copy_from_slice(b"TEST"); // achVendID
    os2[62..64].copy_from_slice(&0x0040u16.to_be_bytes()); // fsSelection = REGULAR
    os2[64..66].copy_from_slice(&cp.to_be_bytes()); // usFirstCharIndex
    os2[66..68].copy_from_slice(&cp.to_be_bytes()); // usLastCharIndex
    os2[68..70].copy_from_slice(&800i16.to_be_bytes()); // sTypoAscender
    os2[70..72].copy_from_slice(&(-200i16).to_be_bytes()); // sTypoDescender
    os2[74..76].copy_from_slice(&800u16.to_be_bytes()); // usWinAscent
    os2[76..78].copy_from_slice(&200u16.to_be_bytes()); // usWinDescent
    os2[86..88].copy_from_slice(&500i16.to_be_bytes()); // sxHeight
    os2[88..90].copy_from_slice(&700i16.to_be_bytes()); // sCapHeight
    os2[92..94].copy_from_slice(&0x0020u16.to_be_bytes()); // usBreakChar

    // `name` (6 bytes): format 0, count 0, stringOffset 6 — zero name records.
    let name = vec![0, 0, 0, 0, 0, 6];

    // `post` (32 bytes, version 3.0 — no glyph names).
    let mut post = vec![0u8; 32];
    post[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
    post[8..10].copy_from_slice(&(-100i16).to_be_bytes()); // underlinePosition
    post[10..12].copy_from_slice(&50i16.to_be_bytes()); // underlineThickness

    let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"OS/2", os2),
        (*b"cmap", cmap),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
        (*b"name", name),
        (*b"post", post),
    ];
    tables.sort_by_key(|(tag, _)| *tag);

    let checksum = |bytes: &[u8]| -> u32 {
        let mut sum = 0u32;
        for chunk in bytes.chunks(4) {
            let mut word = [0u8; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            sum = sum.wrapping_add(u32::from_be_bytes(word));
        }
        sum
    };

    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count {
        entry_sel += 1;
    }
    let search_range = (1u16 << entry_sel) * 16;
    let range_shift = count * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    for v in [count, search_range, entry_sel, range_shift] {
        out.extend_from_slice(&v.to_be_bytes());
    }

    let mut offset = 12 + tables.len() * 16;
    let mut head_offset = 0usize;
    for (tag, data) in &tables {
        if tag == b"head" {
            head_offset = offset;
        }
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum(data).to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    let adj = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
    out[head_offset + 8..head_offset + 12].copy_from_slice(&adj.to_be_bytes());
    out
}

/// Writes a temporary `.ttf` file and optionally registers it with CoreText in `Process` scope,
/// unregistering and deleting the file on drop.
struct RegisteredTempFont {
    path: PathBuf,
    url: CfRef<CFURL>,
    registered: bool,
}

impl RegisteredTempFont {
    fn create(bytes: &[u8], register: bool) -> Self {
        Self::create_named(bytes, "rune-text-nameless", register)
    }

    fn create_named(bytes: &[u8], prefix: &str, register: bool) -> Self {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let path = dir.join(format!("{prefix}-{}-{id}.ttf", std::process::id()));
        std::fs::write(&path, bytes).expect("write temporary nameless font");
        let url = CFURL::from_file_system_representation(path.as_os_str().as_encoded_bytes(), false)
            .expect("file URL for temporary nameless font");
        let registered = if register {
            rune_objc::core_text::register_fonts_for_url(
                &url,
                rune_objc::core_text::CTFontManagerScope::Process,
            )
            .is_ok()
        } else {
            false
        };
        Self { path, url, registered }
    }

    fn canonical_path(&self) -> PathBuf {
        std::fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone())
    }
}

impl Drop for RegisteredTempFont {
    fn drop(&mut self) {
        if self.registered {
            drop(rune_objc::core_text::unregister_fonts_for_url(
                &self.url,
                rune_objc::core_text::CTFontManagerScope::Process,
            ));
        }
        drop(std::fs::remove_file(&self.path));
    }
}

/// Finds `count` distinct BMP codepoints not covered by any font currently installed on this Mac
/// (CoreText resolves each to `.LastResort`), preferring assigned BMP codepoints before PUA.
fn find_uncovered_bmp_chars(count: usize) -> Vec<char> {
    const ASSIGNED: &[char] = &[
        '\u{A930}', '\u{1C00}', '\u{AA00}', '\u{A800}', '\u{1A00}', '\u{1900}', '\u{1980}',
        '\u{1B05}', '\u{A840}', '\u{A882}', '\u{ABC0}', '\u{2AF9}',
    ];
    let Some(base) = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 0.0, None) else {
        return Vec::new();
    };
    let is_uncovered = |ch: char| {
        let text = CFString::from_str(ch.encode_utf8(&mut [0; 4]));
        let range = CFRange::new(0, text.utf16_len() as CFIndex);
        let Some(fallback) = base.for_string_with_language(&text, range, None) else {
            return false;
        };
        // SAFETY: `fallback` is a live `CTFont`.
        unsafe { font_family_name(&fallback) }.as_deref().is_some_and(is_last_resort)
    };
    let mut found = Vec::with_capacity(count);
    for ch in ASSIGNED.iter().copied().chain((0xE123u32..=0xE8FFu32).filter_map(char::from_u32)) {
        if is_uncovered(ch) {
            found.push(ch);
            if found.len() == count {
                break;
            }
        }
    }
    found
}

/// Returns the first `CTFontDescriptor` contained in `url`.
fn descriptor_from_url(url: &CFURL) -> CfRef<CTFontDescriptor> {
    let descs =
        create_font_descriptors_from_url(url).expect("descriptors from temporary nameless .ttf");
    // SAFETY: `url` points to a valid `.ttf` file; CoreText documents the returned array as
    // containing `CTFontDescriptor` items.
    unsafe { array_get_cf::<CTFontDescriptor>(&descs, 0, CTFontDescriptor::cf_type_id()) }
        .expect("descriptor from temporary nameless .ttf")
}

/// A fallback font whose `name` table has zero records (`CTFontCopyFamilyName` returns `NULL`)
/// must return `None` from `font_family_name` without panicking, and `stand_in` must accept it
/// when backed by a URL and reject it when URL-less.
#[test]
fn nameless_font_family_name_and_stand_in_do_not_panic() {
    let ch = '\u{E123}';
    let bytes = nameless_sfnt(ch);
    let data = rune_objc::CFData::from_bytes(&bytes);
    let descs = rune_objc::core_text::create_font_descriptors_from_data(&data)
        .expect("descriptors array from nameless SFNT bytes");
    // SAFETY: `data` is a live `CFData` containing a valid SFNT; the returned array holds
    // `CTFontDescriptor` items per CoreText documentation.
    let desc =
        unsafe { array_get_cf::<CTFontDescriptor>(&descs, 0, CTFontDescriptor::cf_type_id()) }
            .expect("descriptor from nameless SFNT bytes");
    let data_font =
        CTFont::with_font_descriptor(&desc, 12.0, None).expect("font from nameless SFNT descriptor");
    // SAFETY: `data_font` is a live `CTFont`.
    assert_eq!(unsafe { font_family_name(&data_font) }, None);
    assert!(covers(&data_font, ch), "nameless in-memory font must cover {ch:?}");

    let temp = RegisteredTempFont::create(&bytes, false);
    let url_desc = descriptor_from_url(&temp.url);
    let url_font =
        CTFont::with_font_descriptor(&url_desc, 12.0, None).expect("font from nameless URL descriptor");
    // SAFETY: `url_font` is a live `CTFont`.
    assert_eq!(unsafe { font_family_name(&url_font) }, None);
    assert!(covers(&url_font, ch), "nameless URL-backed font must cover {ch:?}");

    let text = CFString::from_str(ch.encode_utf8(&mut [0; 4]));
    assert!(
        stand_in(&[CascadeFont { font: url_font, via: None }], ch, &text).is_some(),
        "stand_in must accept a URL-backed nameless font without panicking"
    );
    assert!(
        stand_in(&[CascadeFont { font: data_font, via: None }], ch, &text).is_none(),
        "stand_in must reject a URL-less nameless font without panicking"
    );
}

/// Resolving CoreText fallback onto process-registered nameless `.ttf` fonts (attached to a real
/// system UI base font's `kCTFontCascadeListAttribute`) must not panic, must return each distinct
/// nameless file path once without falsely deduplicating them through `seen`, and must never call
/// `resolve_public` or `matching("")` / `family_paths("")`.
#[test]
fn fallback_family_files_handles_process_registered_nameless_font() {
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
    let chars = find_uncovered_bmp_chars(2);
    if chars.len() < 2 {
        eprintln!("skipping: fewer than 2 uncovered BMP codepoints available");
        return;
    }
    let (ch_a, ch_b) = (chars[0], chars[1]);
    let temp_a = RegisteredTempFont::create(&nameless_sfnt(ch_a), true);
    let temp_b = RegisteredTempFont::create(&nameless_sfnt(ch_b), true);
    assert!(temp_a.registered, "CTFontManagerRegisterFontsForURL must register nameless .ttf A");
    assert!(temp_b.registered, "CTFontManagerRegisterFontsForURL must register nameless .ttf B");

    let desc_a = descriptor_from_url(&temp_a.url);
    let desc_b = descriptor_from_url(&temp_b.url);
    let ui = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 0.0, None)
        .expect("macOS system UI font");
    // SAFETY: attaches live `CTFontDescriptor`s to a copy of the system UI base font's
    // `kCTFontCascadeListAttribute` so `CTFontCreateForStringWithLanguage` deterministically
    // resolves `ch_a` and `ch_b` onto the nameless fonts.
    let cascade_desc = unsafe {
        let cascade = CFArray::from_ptrs(&[desc_a.as_type_ref(), desc_b.as_type_ref()]);
        let attrs = CFDictionary::from_pairs(
            &[kCTFontCascadeListAttribute.cast()],
            &[cascade.as_type_ref()],
        );
        CTFontDescriptor::with_attributes(&attrs).expect("cascade descriptor")
    };
    let base = ui
        .copy_with_attributes(0.0, None, Some(&cascade_desc))
        .expect("base font with custom cascade");

    let mut public_scans = 0usize;
    let mut queried_families: Vec<String> = Vec::new();
    let mut chinese = Chinese::default();
    let files = fallback_family_files_for_base(
        &base,
        &[ch_a, ch_a, ch_b],
        None,
        &mut ChineseStore::Local(&mut chinese),
        |font| {
            public_scans += 1;
            public_family(font)
        },
        |name| {
            queried_families.push(name.to_owned());
            family_paths(name)
        },
    );
    assert_eq!(public_scans, 0, "nameless fallback must load by path without calling resolve_public");
    assert!(
        queried_families.iter().all(|name| !name.is_empty()),
        "nameless fallback must never query matching(\"\"): {queried_families:?}"
    );
    assert!(
        queried_families.is_empty(),
        "nameless fallback must load by path without querying family_paths: {queried_families:?}"
    );
    let canonical_files: Vec<PathBuf> = files
        .iter()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();
    assert_eq!(
        canonical_files,
        vec![temp_a.canonical_path(), temp_b.canonical_path()],
        "fallback must return each distinct nameless font path once without falsely deduplicating them"
    );
}

#[test]
fn pingfang_rejection_tracks_outline_tables_and_skips_non_pingfang_probe() {
    use rune_objc::core_text::{
        CTFontTableTag, has_supported_outline_tags, kCTFontTableCFF, kCTFontTableCFF2,
        kCTFontTableGlyf, kCTFontTableHvgl,
    };

    const CMAP: CTFontTableTag = u32::from_be_bytes(*b"cmap");

    let pingfang_path = Path::new("/System/Library/Fonts/PingFang.ttc");
    let pingfang_ui_path = Path::new(
        "/System/Library/PrivateFrameworks/FontServices.framework/CorePrivate/PingFangUI.ttc",
    );

    for (family, path) in [
        ("PingFang SC", None),
        (".PingFang UI SC", None),
        ("PingFang HK", Some(Path::new("/System/Library/Fonts/Hiragino Sans GB.ttc"))),
        ("Heiti SC", Some(pingfang_path)),
        ("Heiti SC", Some(pingfang_ui_path)),
        ("", Some(pingfang_path)),
    ] {
        for supported in [
            [CMAP, kCTFontTableGlyf].as_slice(),
            [kCTFontTableCFF].as_slice(),
            [CMAP, kCTFontTableCFF2].as_slice(),
            [kCTFontTableHvgl].as_slice(),
            [CMAP, kCTFontTableHvgl].as_slice(),
            [kCTFontTableHvgl, kCTFontTableGlyf].as_slice(),
        ] {
            assert!(
                !is_unsupported_pingfang_with(family, path, || has_supported_outline_tags(
                    supported.iter().copied()
                )),
                "{family:?} ({path:?}) with supported tags {supported:?} must be accepted"
            );
        }
        for unsupported in [[CMAP].as_slice(), [].as_slice()] {
            assert!(
                is_unsupported_pingfang_with(family, path, || has_supported_outline_tags(
                    unsupported.iter().copied()
                )),
                "{family:?} ({path:?}) with unsupported tags {unsupported:?} must be rejected"
            );
        }
    }

    for (family, path) in [
        ("Hiragino Sans GB", None),
        ("Heiti SC", Some(Path::new("/System/Library/Fonts/STHeiti Light.ttc"))),
        ("Other", Some(Path::new("/Fonts/PingFang/Other.ttc"))),
        (".AppleSimplifiedChineseFont", None),
    ] {
        assert!(
            !is_unsupported_pingfang_with(family, path, || {
                panic!("non-PingFang face {family:?} ({path:?}) must not probe outline tables")
            }),
            "{family:?} ({path:?}) must not be rejected as PingFang"
        );
    }
}

#[test]
fn pingfang_named_glyf_font_is_accepted_by_core_text_helpers() {
    use rune_objc::core_text::CTFontTableOptions;

    let ch = '\u{E124}';
    let temp = RegisteredTempFont::create_named(&nameless_sfnt(ch), "PingFangSC-test", false);
    let desc = descriptor_from_url(&temp.url);
    let font =
        CTFont::with_font_descriptor(&desc, 12.0, None).expect("font from PingFang-named .ttf");

    let tables = font
        .copy_available_tables(CTFontTableOptions::NoOptions)
        .expect("available tables for synthetic glyf font");
    assert!(!tables.is_empty());
    assert!(font.has_supported_outlines());
    let path = temp.path.as_path();
    assert!(is_pingfang("", Some(path)));
    assert!(!is_unsupported_pingfang(&font, "PingFang SC", Some(path)));
    assert!(!is_unsupported_pingfang(&font, "", Some(path)));

    let text = CFString::from_str(ch.encode_utf8(&mut [0; 4]));
    assert!(
        stand_in(&[CascadeFont { font, via: None }], ch, &text).is_some(),
        "stand_in must accept a PingFang-named font carrying glyf outlines"
    );
}

#[test]
fn rest_clears_chinese_and_public_family_caches_and_skips_when_locked() {
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
    use std::sync::{Arc, mpsc};

    const REST_CANDIDATES: &[&str] = &["RuneCoreTextRestFixture"];
    const REST_LOCALE: &str = "zh-x-runerest";
    const REST_PATH: &str = "/System/Library/Fonts/RuneCoreTextRestFixture.ttc";

    rest();

    // Isolated helper check: exact capacity/byte reset and non-blocking skip while contended.
    let local = Arc::new(Mutex::new(PublicFamilyCache::new()));
    assert!(local.lock().unwrap().is_empty());
    assert!(take_if_nonempty(local.as_ref(), PublicFamilyCache::is_empty).is_none());
    local.lock().unwrap().insert("/local/a.ttc".into(), Some("A".into()));
    let (locked_tx, locked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let local_bg = Arc::clone(&local);
    let handle = std::thread::spawn(move || {
        let _guard = local_bg.lock().unwrap();
        locked_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    });
    locked_rx.recv().unwrap();
    assert!(take_if_nonempty(local.as_ref(), PublicFamilyCache::is_empty).is_none());
    release_tx.send(()).unwrap();
    handle.join().unwrap();
    let taken = take_if_nonempty(local.as_ref(), PublicFamilyCache::is_empty).expect("must take when unlocked");
    assert_eq!(taken.entries.len(), 1);
    assert!(local.lock().unwrap().is_empty());
    assert_eq!(local.lock().unwrap().bytes, 0);
    assert!(take_if_nonempty(local.as_ref(), PublicFamilyCache::is_empty).is_none());
    drop(taken);

    // Populate both global caches with unique fixture keys (and a retained CTFont cascade when available).
    {
        let mut chinese = CHINESE.lock().unwrap_or_else(|e| e.into_inner());
        chinese.store_family(REST_CANDIDATES, Some(vec![PathBuf::from("Fixture.ttc")]));
        if let Some(font) = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 0.0, None) {
            drop(chinese.store_cascade(Some(REST_LOCALE), vec![CascadeFont { font, via: None }]));
        }
    }
    PUBLIC_FAMILIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(REST_PATH.into(), Some("Fixture".into()));

    // Holding CHINESE on another thread skips it while still clearing PUBLIC_FAMILIES.
    let (locked_tx, locked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let _guard = CHINESE.lock().unwrap_or_else(|e| e.into_inner());
        locked_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    });
    locked_rx.recv().unwrap();
    rest();
    release_tx.send(()).unwrap();
    handle.join().unwrap();
    assert!(CHINESE.lock().unwrap_or_else(|e| e.into_inner()).cached_family(REST_CANDIDATES).is_some());
    assert!(PUBLIC_FAMILIES.lock().unwrap_or_else(|e| e.into_inner()).get(REST_PATH).is_none());

    // Holding PUBLIC_FAMILIES on another thread skips it while still clearing CHINESE.
    PUBLIC_FAMILIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(REST_PATH.into(), Some("Fixture".into()));
    let (locked_tx, locked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let _guard = PUBLIC_FAMILIES.lock().unwrap_or_else(|e| e.into_inner());
        locked_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    });
    locked_rx.recv().unwrap();
    crate::fonts::system_fonts::rest_platform();
    release_tx.send(()).unwrap();
    handle.join().unwrap();
    {
        let chinese = CHINESE.lock().unwrap_or_else(|e| e.into_inner());
        assert!(chinese.cached_family(REST_CANDIDATES).is_none());
        assert!(chinese.cached_cascade(Some(REST_LOCALE)).is_none());
    }
    assert!(PUBLIC_FAMILIES.lock().unwrap_or_else(|e| e.into_inner()).get(REST_PATH).is_some());

    // Uncontended rest_platform clears PUBLIC_FAMILIES; both caches repopulate cleanly afterward.
    crate::fonts::system_fonts::rest_platform();
    assert!(PUBLIC_FAMILIES.lock().unwrap_or_else(|e| e.into_inner()).get(REST_PATH).is_none());
    CHINESE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .store_family(REST_CANDIDATES, Some(vec![PathBuf::from("Fixture.ttc")]));
    PUBLIC_FAMILIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(REST_PATH.into(), Some("Fixture".into()));
    assert!(CHINESE.lock().unwrap_or_else(|e| e.into_inner()).cached_family(REST_CANDIDATES).is_some());
    assert!(PUBLIC_FAMILIES.lock().unwrap_or_else(|e| e.into_inner()).get(REST_PATH).is_some());
    rest();
}

#[cfg(target_os = "macos")]
#[test]
fn sfnt_first_public_family_matches_core_text_descriptors() {
    let candidates = [
        "/System/Library/PrivateFrameworks/FontServices.framework/Resources/Reserved/PingFangUI.ttc",
        "/System/Library/Fonts/CJKSymbolsFallback.ttc",
        "/System/Library/Fonts/AppleSDGothicNeo.ttc",
        "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
        "/System/Library/Fonts/SFNS.ttf",
        "/System/Library/Fonts/SFNSMono.ttf",
        "/System/Library/Fonts/SFArabic.ttf",
        "/System/Library/Fonts/Menlo.ttc",
        "/System/Library/Fonts/Helvetica.ttc",
    ];
    let mut checked = 0usize;
    for raw in candidates {
        let path = Path::new(raw);
        if !path.is_file() {
            continue;
        }
        let blob = super::super::blobs::load_blob(path)
            .unwrap_or_else(|| panic!("load_blob failed for {raw}"));
        let sfnt = crate::fonts::collection::scan::first_public_family_name(blob.as_ref())
            .unwrap_or_else(|| panic!("first_public_family_name failed to parse {raw}"))
            .filter(|n| system_family(n).is_none());
        let url = CFURL::from_file_system_representation(raw.as_bytes(), false)
            .unwrap_or_else(|| panic!("CFURL failed for {raw}"));
        let ct = with_autorelease_pool(|| scan_public_family(&url));
        assert_eq!(sfnt, ct, "SFNT vs CoreText first public family mismatch for {raw}");
        checked += 1;
    }
    assert!(checked > 0, "expected at least one macOS system font to exist");
}
