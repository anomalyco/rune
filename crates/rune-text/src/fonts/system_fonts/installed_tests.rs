use super::*;

#[cfg(not(target_arch = "wasm32"))]
fn bundled_font_path(name: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../rune/assets")
        .join(name)
}

#[cfg(not(target_arch = "wasm32"))]
const INTER_REGULAR: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
#[cfg(not(target_arch = "wasm32"))]
const INTER_SEMIBOLD: &[u8] = include_bytes!("../../../../rune/assets/Inter-SemiBold.ttf");
#[cfg(not(target_arch = "wasm32"))]
const PLEX_MONO: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

/// Builds a minimal OpenType `cmap` table with a single Windows Unicode BMP (3, 1) Format 4
/// subtable mapping each `(codepoint, glyph_id)` pair. Caller must pass strictly ascending
/// codepoints `< 0xFFFF`; explicit `glyph_id = 0` entries test `.notdef` filtering.
fn build_cmap_format4(mappings: &[(u16, u16)]) -> Vec<u8> {
    let seg_count = (mappings.len() + 1) as u16;
    let seg_count_x2 = seg_count * 2;
    let entry_selector = seg_count.ilog2() as u16;
    let search_range = 2u16 << entry_selector;
    let range_shift = seg_count_x2 - search_range;
    let sub_len = 16u16 + seg_count * 8;

    let mut out = Vec::with_capacity(12 + usize::from(sub_len));
    // cmap header + 1 encoding record (platform 3, encoding 1, offset 12).
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&3u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&12u32.to_be_bytes());

    // Format 4 header.
    out.extend_from_slice(&4u16.to_be_bytes());
    out.extend_from_slice(&sub_len.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&seg_count_x2.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    for &(cp, _) in mappings {
        out.extend_from_slice(&cp.to_be_bytes());
    }
    out.extend_from_slice(&0xFFFFu16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    for &(cp, _) in mappings {
        out.extend_from_slice(&cp.to_be_bytes());
    }
    out.extend_from_slice(&0xFFFFu16.to_be_bytes());
    for &(cp, gid) in mappings {
        let delta = gid.wrapping_sub(cp) as i16;
        out.extend_from_slice(&delta.to_be_bytes());
    }
    out.extend_from_slice(&1i16.to_be_bytes()); // 0xFFFF + 1 == 0 mod 65536
    for _ in 0..seg_count {
        out.extend_from_slice(&0u16.to_be_bytes()); // idRangeOffset = 0
    }
    out
}

/// Builds a minimal OpenType `cmap` table with a Windows Unicode full-repertoire (3, 10) Format 12
/// subtable mapping each `(codepoint, glyph_id)` pair (strictly ascending).
fn build_cmap_format12(mappings: &[(u32, u32)]) -> Vec<u8> {
    let sub_len = 16u32 + (mappings.len() as u32) * 12;
    let mut out = Vec::with_capacity(12 + sub_len as usize);
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&3u16.to_be_bytes());
    out.extend_from_slice(&10u16.to_be_bytes());
    out.extend_from_slice(&12u32.to_be_bytes());

    out.extend_from_slice(&12u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&sub_len.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&(mappings.len() as u32).to_be_bytes());
    for &(cp, gid) in mappings {
        out.extend_from_slice(&cp.to_be_bytes());
        out.extend_from_slice(&cp.to_be_bytes());
        out.extend_from_slice(&gid.to_be_bytes());
    }
    out
}

/// Minimal `OS/2` version 0 table (78 bytes) carrying `weight`, normal width (5), and `italic`.
fn build_os2(weight: u16, italic: bool) -> Vec<u8> {
    let mut out = vec![0u8; 78];
    out[4..6].copy_from_slice(&weight.to_be_bytes());
    out[6..8].copy_from_slice(&5u16.to_be_bytes()); // usWidthClass = Medium (normal)
    let fs_selection: u16 = if italic { 0x0001 } else { 0x0040 };
    out[62..64].copy_from_slice(&fs_selection.to_be_bytes());
    out
}

/// Minimal `name` table (format 0) with Windows English UTF-16BE Family Name (1) and PostScript
/// Name (6), which `fontique` requires when scanning font data.
fn build_name(family: &str, postscript: &str) -> Vec<u8> {
    let fam_utf16: Vec<u8> = family.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let ps_utf16: Vec<u8> = postscript.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let string_offset = 6u16 + 2 * 12;
    let mut out = Vec::with_capacity(usize::from(string_offset) + fam_utf16.len() + ps_utf16.len());
    out.extend_from_slice(&0u16.to_be_bytes()); // format
    out.extend_from_slice(&2u16.to_be_bytes()); // count
    out.extend_from_slice(&string_offset.to_be_bytes());
    // Name record 1: Family Name (sorted before 6).
    for v in [3u16, 1, 0x0409, 1, fam_utf16.len() as u16, 0] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    // Name record 6: PostScript Name.
    for v in [3u16, 1, 0x0409, 6, ps_utf16.len() as u16, fam_utf16.len() as u16] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out.extend_from_slice(&fam_utf16);
    out.extend_from_slice(&ps_utf16);
    out
}

fn pad4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

/// Builds a standalone SFNT with sorted table directory records.
fn build_sfnt(mut tables: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    tables.sort_by_key(|(tag, _)| *tag);
    let num = tables.len() as u16;
    let entry_selector = num.ilog2() as u16;
    let search_range = 16u16 << entry_selector;
    let range_shift = num * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&[0, 1, 0, 0]);
    out.extend_from_slice(&num.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        pad4(&mut out);
    }
    out
}

/// Builds a TrueType Collection (`ttcf` v1.0) wrapping multiple synthetic faces with absolute
/// file-relative table offsets.
fn build_ttc(mut faces: Vec<Vec<([u8; 4], Vec<u8>)>>) -> Vec<u8> {
    for tables in &mut faces {
        tables.sort_by_key(|(tag, _)| *tag);
    }
    let header_len = 12 + faces.len() * 4;
    let mut face_offsets = Vec::with_capacity(faces.len());
    let mut cursor = header_len;
    for tables in &faces {
        face_offsets.push(cursor as u32);
        cursor += 12 + tables.len() * 16;
    }
    let mut table_offsets: Vec<Vec<u32>> = Vec::with_capacity(faces.len());
    for tables in &faces {
        let mut offs = Vec::with_capacity(tables.len());
        for (_, data) in tables {
            offs.push(cursor as u32);
            cursor += (data.len() + 3) & !3;
        }
        table_offsets.push(offs);
    }

    let mut out = Vec::with_capacity(cursor);
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&(faces.len() as u32).to_be_bytes());
    for off in face_offsets {
        out.extend_from_slice(&off.to_be_bytes());
    }
    for (tables, offs) in faces.iter().zip(&table_offsets) {
        let num = tables.len() as u16;
        let entry_selector = num.ilog2() as u16;
        let search_range = 16u16 << entry_selector;
        let range_shift = num * 16 - search_range;
        out.extend_from_slice(&[0, 1, 0, 0]);
        out.extend_from_slice(&num.to_be_bytes());
        out.extend_from_slice(&search_range.to_be_bytes());
        out.extend_from_slice(&entry_selector.to_be_bytes());
        out.extend_from_slice(&range_shift.to_be_bytes());
        for ((tag, data), &off) in tables.iter().zip(offs) {
            out.extend_from_slice(tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&off.to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        }
    }
    for tables in faces {
        for (_, data) in tables {
            out.extend_from_slice(&data);
            pad4(&mut out);
        }
    }
    out
}

fn ascii_letters() -> Vec<char> {
    ('a'..='z').chain('A'..='Z').collect()
}

#[test]
fn count_mapped_chars_handles_partial_coverage_notdef_zero_and_invalid_fonts() {
    // Reproduces the logo-font scenario from #4538 (`a, c, h, m, o, r, y` mapped to real glyphs),
    // plus an explicit `.notdef` (glyph ID 0) mapping for `'x'` which must count as unmapped.
    let mut mappings = vec![
        ('a' as u16, 1),
        ('c' as u16, 2),
        ('h' as u16, 3),
        ('m' as u16, 4),
        ('o' as u16, 5),
        ('r' as u16, 6),
        ('x' as u16, 0), // explicit .notdef -> unmapped
        ('y' as u16, 7),
    ];
    mappings.sort_by_key(|&(cp, _)| cp);
    let sfnt = build_sfnt(vec![
        (*b"OS/2", build_os2(400, false)),
        (*b"cmap", build_cmap_format4(&mappings)),
        (*b"name", build_name("LogoSeven", "LogoSeven-Regular")),
    ]);

    assert_eq!(count_mapped_chars(&sfnt, 0, &ascii_letters()), Some(7));
    assert_eq!(count_mapped_chars(&sfnt, 0, &['o', 'm', 'a', 'r', 'c', 'h', 'y']), Some(7));
    assert_eq!(count_mapped_chars(&sfnt, 0, &['x']), Some(0), "glyph id 0 must count as unmapped");
    assert_eq!(count_mapped_chars(&sfnt, 0, &['o', 'x', 'y']), Some(2));
    assert_eq!(count_mapped_chars(&sfnt, 0, &['z', 'q', 'A']), Some(0));
    assert_eq!(count_mapped_chars(&sfnt, 0, &[]), Some(0));
    // Duplicate entries are counted per slice element.
    assert_eq!(count_mapped_chars(&sfnt, 0, &['o', 'o', 'x', 'a']), Some(3));
    // Non-TTC index > 0 returns None.
    assert_eq!(count_mapped_chars(&sfnt, 1, &['o']), None);

    // Format 12 supplementary Unicode codepoint + explicit glyph id 0.
    let f12 = build_sfnt(vec![
        (*b"OS/2", build_os2(400, false)),
        (*b"cmap", build_cmap_format12(&[(0x1F600, 10), (0x1F601, 0)])),
        (*b"name", build_name("EmojiTwo", "EmojiTwo-Regular")),
    ]);
    assert_eq!(count_mapped_chars(&f12, 0, &['\u{1F600}', '\u{1F601}', 'a']), Some(1));

    // Font lacking a `cmap` table and corrupt/empty bytes return None.
    let no_cmap = build_sfnt(vec![
        (*b"OS/2", build_os2(400, false)),
        (*b"name", build_name("NoCmap", "NoCmap-Regular")),
    ]);
    assert_eq!(count_mapped_chars(&no_cmap, 0, &[]), None);
    assert_eq!(count_mapped_chars(&no_cmap, 0, &['a']), None);
    assert_eq!(count_mapped_chars(b"", 0, &['a']), None);
    assert_eq!(count_mapped_chars(b"not a font", 0, &[]), None);
}

#[test]
fn count_mapped_chars_respects_ttc_face_index() {
    let ttc = build_ttc(vec![
        vec![
            (*b"OS/2", build_os2(400, false)),
            (*b"cmap", build_cmap_format4(&[('a' as u16, 1), ('b' as u16, 0)])),
            (*b"name", build_name("FaceAlpha", "FaceAlpha-Regular")),
        ],
        vec![
            (*b"OS/2", build_os2(400, false)),
            (*b"cmap", build_cmap_format4(&[('a' as u16, 0), ('b' as u16, 2)])),
            (*b"name", build_name("FaceBeta", "FaceBeta-Regular")),
        ],
    ]);

    assert_eq!(count_mapped_chars(&ttc, 0, &['a']), Some(1));
    assert_eq!(count_mapped_chars(&ttc, 0, &['b']), Some(0));
    assert_eq!(count_mapped_chars(&ttc, 1, &['a']), Some(0));
    assert_eq!(count_mapped_chars(&ttc, 1, &['b']), Some(1));
    assert_eq!(count_mapped_chars(&ttc, 2, &['a']), None);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn collection_coverage_bundled_fonts_non_default_weight_and_partial_cmap() {
    use std::sync::Arc;
    use parley::fontique::{Blob, Collection, CollectionOptions};

    let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: false });
    collection.register_fonts(Blob::new(Arc::new(INTER_REGULAR)), None);
    collection.register_fonts(Blob::new(Arc::new(PLEX_MONO)), None);

    // Partial logo font (`o m a r c h y` + explicit `.notdef` for `'x'`).
    let logo_sfnt = build_sfnt(vec![
        (*b"OS/2", build_os2(400, false)),
        (
            *b"cmap",
            build_cmap_format4(&[
                ('a' as u16, 1),
                ('c' as u16, 2),
                ('h' as u16, 3),
                ('m' as u16, 4),
                ('o' as u16, 5),
                ('r' as u16, 6),
                ('x' as u16, 0),
                ('y' as u16, 7),
            ]),
        ),
        (*b"name", build_name("OmarchyTest", "OmarchyTest-Regular")),
    ]);
    collection.register_fonts(Blob::new(Arc::new(logo_sfnt)), None);

    // Multi-face TTC registered into fontique: face 0 maps `'a'`, face 1 maps `'b'`.
    let ttc = build_ttc(vec![
        vec![
            (*b"OS/2", build_os2(400, false)),
            (*b"cmap", build_cmap_format4(&[('a' as u16, 1)])),
            (*b"name", build_name("TtcFirst", "TtcFirst-Regular")),
        ],
        vec![
            (*b"OS/2", build_os2(400, false)),
            (*b"cmap", build_cmap_format4(&[('b' as u16, 2)])),
            (*b"name", build_name("TtcSecond", "TtcSecond-Regular")),
        ],
    ]);
    collection.register_fonts(Blob::new(Arc::new(ttc)), None);

    let letters = ascii_letters();
    // Case-insensitive lookup and full ASCII coverage on bundled fonts.
    for name in ["Inter", "inter", "INTER"] {
        let face = default_face_in_collection(&mut collection, name).expect("Inter registered");
        assert_eq!(face.count_mapped(&letters), Some(letters.len()));
        assert_eq!(face.count_mapped(&[]), Some(0));
        // Partial Unicode coverage: Inter maps `'a'` and `'…'`, not CJK `'漢'` or emoji `'😀'`.
        assert_eq!(face.count_mapped(&['a', '\u{2026}', '\u{6F22}', '\u{1F600}']), Some(2));
    }
    let plex = default_face_in_collection(&mut collection, "IBM Plex Mono").expect("IBM Plex Mono");
    assert_eq!(plex.count_mapped(&letters), Some(letters.len()));

    // Partial logo font via fontique's precomputed `CharmapIndex` path.
    let logo = default_face_in_collection(&mut collection, "OmarchyTest").expect("OmarchyTest");
    assert_eq!(logo.count_mapped(&letters), Some(7));
    assert_eq!(logo.count_mapped(&['x']), Some(0), "fontique charmap gid 0 must be unmapped");

    // TTC face index inside fontique collection.
    let first = default_face_in_collection(&mut collection, "TtcFirst").expect("TtcFirst");
    let second = default_face_in_collection(&mut collection, "TtcSecond").expect("TtcSecond");
    assert_eq!(first.face_index(), 0);
    assert_eq!(second.face_index(), 1);
    assert_eq!(first.count_mapped(&['a', 'b']), Some(1));
    assert_eq!(second.count_mapped(&['a', 'b']), Some(1));
    assert_eq!(second.count_mapped(&['b']), Some(1));
    assert_eq!(second.count_mapped(&['a']), Some(0));

    // Unknown / empty family names return None.
    assert!(default_face_in_collection(&mut collection, "MissingFamily").is_none());
    assert!(default_face_in_collection(&mut collection, "").is_none());

    // Non-default weight-only family (SemiBold 600, no Regular 400) still resolves cleanly.
    let mut weight_only = Collection::new(CollectionOptions { shared: false, system_fonts: false });
    weight_only.register_fonts(Blob::new(Arc::new(INTER_SEMIBOLD)), None);
    let semi = default_face_in_collection(&mut weight_only, "Inter").expect("SemiBold-only Inter");
    assert_eq!(semi.count_mapped(&letters), Some(letters.len()));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn collection_path_coverage_reuses_shared_blob_cache_and_selects_ttc_regular() {
    use parley::fontique::{Collection, CollectionOptions};

    let inter_path = bundled_font_path("Inter-Regular.ttf");
    let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: false });
    collection.load_fonts_from_paths([inter_path.clone()]);

    let face = default_face_in_collection(&mut collection, "Inter").expect("path-backed Inter");
    assert_eq!(face.count_mapped(&ascii_letters()), Some(52));
    assert!(
        super::super::blobs::try_cached_blob(&inter_path).is_some_and(|b| b.is_some()),
        "path-backed coverage lookup must reuse and populate the shared blob cache"
    );

    // Write a multi-face TTC with Bold (700), Italic (400), Regular (400) for one family, plus an
    // unrelated Regular (400) family at index 0, and verify `select_family_face_from_paths` picks
    // the exact upright Regular matching face (index 3).
    let ttc = build_ttc(vec![
        vec![
            (*b"OS/2", build_os2(400, false)),
            (*b"cmap", build_cmap_format4(&[('z' as u16, 1)])),
            (*b"name", build_name("OtherFam", "OtherFam-Regular")),
        ],
        vec![
            (*b"OS/2", build_os2(700, false)),
            (*b"cmap", build_cmap_format4(&[('b' as u16, 1)])),
            (*b"name", build_name("PickerFam", "PickerFam-Bold")),
        ],
        vec![
            (*b"OS/2", build_os2(400, true)),
            (*b"cmap", build_cmap_format4(&[('i' as u16, 1)])),
            (*b"name", build_name("PickerFam", "PickerFam-Italic")),
        ],
        vec![
            (*b"OS/2", build_os2(400, false)),
            (*b"cmap", build_cmap_format4(&[('r' as u16, 1)])),
            (*b"name", build_name("PickerFam", "PickerFam-Regular")),
        ],
    ]);
    let ttc_path = std::env::temp_dir().join(format!("rune-text-4538-ttc-{}.ttc", std::process::id()));
    std::fs::write(&ttc_path, &ttc).expect("write temp ttc");

    let picked = select_family_face_from_paths("pickerfam", vec![ttc_path.clone()])
        .expect("select matching regular face in TTC");
    assert_eq!(picked.face_index(), 3);
    assert_eq!(picked.count_mapped(&['r']), Some(1));
    assert_eq!(picked.count_mapped(&['z', 'b', 'i']), Some(0));

    // When only non-default weight exists, still falls back gracefully.
    let bold_only_ttc = build_ttc(vec![vec![
        (*b"OS/2", build_os2(700, false)),
        (*b"cmap", build_cmap_format4(&[('w' as u16, 1)])),
        (*b"name", build_name("HeavyOnly", "HeavyOnly-Bold")),
    ]]);
    let bold_path =
        std::env::temp_dir().join(format!("rune-text-4538-bold-{}.ttc", std::process::id()));
    std::fs::write(&bold_path, &bold_only_ttc).expect("write temp bold ttc");
    let heavy = select_family_face_from_paths("HeavyOnly", vec![bold_path.clone()])
        .expect("select bold-only face");
    assert_eq!(heavy.count_mapped(&['w']), Some(1));

    drop(std::fs::remove_file(&ttc_path));
    drop(std::fs::remove_file(&bold_path));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn default_face_cache_enforces_entry_and_byte_bounds_and_skips_memory_blobs() {
    let mut cache = DefaultFaceCache::new(2, 4096);
    cache.insert("a".into(), Some(FamilyFace::from_path(std::path::PathBuf::from("a.ttf"), 0)));
    cache.insert("b".into(), Some(FamilyFace::from_path(std::path::PathBuf::from("b.ttf"), 1)));
    assert_eq!(cache.len(), 2);

    // Third insert evicts oldest ("a").
    cache.insert("c".into(), Some(FamilyFace::from_path(std::path::PathBuf::from("c.ttf"), 2)));
    assert_eq!(cache.len(), 2);
    assert!(cache.get("a").is_none());
    assert_eq!(cache.get("b").flatten().map(|f| f.face_index()), Some(1));
    assert_eq!(cache.get("c").flatten().map(|f| f.face_index()), Some(2));

    // Negative lookups (None) are cached so missing families do not re-query platform registries.
    let mut neg_cache = DefaultFaceCache::new(4, 4096);
    neg_cache.insert("missing".into(), None);
    assert_eq!(neg_cache.len(), 1);
    assert!(matches!(neg_cache.get("missing"), Some(None)));

    // In-memory blobs are never retained in the face cache.
    let mem_face = FamilyFace {
        source: FamilyFaceSource::Memory(parley::fontique::Blob::new(std::sync::Arc::new(vec![1u8, 2, 3]))),
        index: 0,
        charmap_index: None,
    };
    cache.insert("mem".into(), Some(mem_face));
    assert!(cache.get("mem").is_none());
    assert_eq!(cache.len(), 2);

    // Oversized entry exceeding max_bytes is ignored without panicking.
    let mut tiny = DefaultFaceCache::new(8, 8);
    tiny.insert("huge".into(), Some(FamilyFace::from_path(std::path::PathBuf::from("long-path.ttf"), 0)));
    assert_eq!(tiny.len(), 0);
    assert_eq!(tiny.bytes(), 0);
}

#[test]
fn public_family_coverage_and_maps_handle_missing_blank_and_installed_families() {
    assert_eq!(family_coverage("", &['a']), None);
    assert_eq!(family_coverage("   ", &[]), None);
    assert_eq!(family_coverage("Nonexistent Font Family 4538", &['a', 'b']), None);
    assert_eq!(family_coverage("Nonexistent Font Family 4538", &[]), None);
    assert_eq!(family_maps("", 'a'), None);
    assert_eq!(family_maps("Nonexistent Font Family 4538", 'a'), None);

    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    if super::super::system_fonts_enabled() {
        let letters = ascii_letters();
        let families = installed_families();
        if let Some(fam) = families.iter().find(|f| f.coverage(&['a']).is_some()) {
            let expected = fam.coverage(&letters);
            assert_eq!(family_coverage(fam.name(), &letters), expected);
            assert_eq!(fam.coverage(&[]), Some(0));
            assert_eq!(fam.maps('a'), family_maps(fam.name(), 'a'));
            // Safe to call from a worker thread.
            let name = fam.name().to_owned();
            let worker_cov = std::thread::spawn(move || family_coverage(&name, &letters))
                .join()
                .expect("worker thread must not panic");
            assert_eq!(worker_cov, expected);
        }
    }
}
