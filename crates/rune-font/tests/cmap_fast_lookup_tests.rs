//! Integration tests for pre-validated primary `cmap` subtable dispatch, `O(1)` cached ASCII runs,
//! compact `Cmap` layout, and parity against `Cmap::map_subtable`.

use core::fmt::Debug;
use core::mem::size_of;

use rune_font::{Cmap, GlyphId, PrimaryEncoding, VariationGlyph};

fn pu16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn pu24(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&[(value >> 16) as u8, (value >> 8) as u8, value as u8]);
}

fn pu32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn build_cmap(entries: &[(u16, u16, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    pu16(&mut out, 0);
    pu16(&mut out, entries.len() as u16);
    let mut offset: u32 = 4u32 + (entries.len() as u32) * 8u32;
    for &(platform, encoding, sub) in entries {
        pu16(&mut out, platform);
        pu16(&mut out, encoding);
        pu32(&mut out, offset);
        offset = offset.checked_add(sub.len() as u32).unwrap();
    }
    for &(_, _, sub) in entries {
        out.extend_from_slice(sub);
    }
    out
}

fn build_format_0(mappings: &[(u8, u8)]) -> Vec<u8> {
    let mut sub = vec![0u8; 262];
    sub[2..4].copy_from_slice(&262u16.to_be_bytes());
    for &(cp, gid) in mappings {
        sub[6 + usize::from(cp)] = gid;
    }
    sub
}

fn build_format_4(segments: &[(u16, u16, u16, Option<&[u16]>)]) -> Vec<u8> {
    let seg_count = segments.len();
    let mut glyph_array = Vec::new();
    let mut range_offsets = Vec::with_capacity(seg_count);
    for (idx, &(_, _, _, glyphs)) in segments.iter().enumerate() {
        if let Some(entries) = glyphs {
            let dist = (seg_count - idx + glyph_array.len()) * 2;
            range_offsets.push(dist as u16);
            glyph_array.extend_from_slice(entries);
        } else {
            range_offsets.push(0);
        }
    }
    let length = 16 + seg_count * 8 + glyph_array.len() * 2;
    let mut sub = Vec::with_capacity(length);
    pu16(&mut sub, 4);
    pu16(&mut sub, length as u16);
    pu16(&mut sub, 0);
    pu16(&mut sub, (seg_count * 2) as u16);
    pu16(&mut sub, 0);
    pu16(&mut sub, 0);
    pu16(&mut sub, 0);
    for &(_, end_code, _, _) in segments {
        pu16(&mut sub, end_code);
    }
    pu16(&mut sub, 0);
    for &(start_code, _, _, _) in segments {
        pu16(&mut sub, start_code);
    }
    for &(_, _, id_delta, _) in segments {
        pu16(&mut sub, id_delta);
    }
    for range_off in range_offsets {
        pu16(&mut sub, range_off);
    }
    for gid in glyph_array {
        pu16(&mut sub, gid);
    }
    sub
}

fn build_format_6(
    first_code: u16,
    entry_count: u16,
    declared_len: u16,
    entries: &[u16],
) -> Vec<u8> {
    let mut sub = Vec::new();
    pu16(&mut sub, 6);
    pu16(&mut sub, declared_len);
    pu16(&mut sub, 0);
    pu16(&mut sub, first_code);
    pu16(&mut sub, entry_count);
    for &gid in entries {
        pu16(&mut sub, gid);
    }
    sub
}

fn build_format_10(
    start_code: u32,
    num_chars: u32,
    declared_len: u32,
    entries: &[u16],
) -> Vec<u8> {
    let mut sub = Vec::new();
    pu16(&mut sub, 10);
    pu16(&mut sub, 0);
    pu32(&mut sub, declared_len);
    pu32(&mut sub, 0);
    pu32(&mut sub, start_code);
    pu32(&mut sub, num_chars);
    for &gid in entries {
        pu16(&mut sub, gid);
    }
    sub
}

fn build_segmented_32(format: u16, groups: &[(u32, u32, u32)]) -> Vec<u8> {
    let length: u32 = 16u32 + (groups.len() as u32) * 12u32;
    let mut sub = Vec::with_capacity(length as usize);
    pu16(&mut sub, format);
    pu16(&mut sub, 0);
    pu32(&mut sub, length);
    pu32(&mut sub, 0);
    pu32(&mut sub, groups.len() as u32);
    for &(start, end, start_gid) in groups {
        pu32(&mut sub, start);
        pu32(&mut sub, end);
        pu32(&mut sub, start_gid);
    }
    sub
}

fn assert_unicode_parity(platform: u16, encoding: u16, sub: &[u8]) {
    let table = build_cmap(&[(platform, encoding, sub)]);
    let cmap = Cmap::parse(&table).unwrap();
    for cp in 0u32..=0xFFFFu32 {
        assert_eq!(
            cmap.map_codepoint(cp),
            Cmap::map_subtable(sub, cp),
            "U+{cp:04X}",
        );
    }
    for cp in (0x10000u32..=0x10_FFFFu32).step_by(257) {
        assert_eq!(
            cmap.map_codepoint(cp),
            Cmap::map_subtable(sub, cp),
            "U+{cp:06X}",
        );
    }
    for cp in [0x10_FFFFu32, 0x11_0000u32, u32::MAX] {
        assert_eq!(
            cmap.map_codepoint(cp),
            Cmap::map_subtable(sub, cp),
            "U+{cp:08X}",
        );
    }
}

fn assert_cmap_traits<T: Clone + Copy + Debug>(_: &T) {}

#[test]
fn cmap_layout_traits_and_sentinel_offsets() {
    assert!(size_of::<Cmap<'_>>() <= 56);
    assert!(size_of::<Option<Cmap<'_>>>() <= 56);

    let empty = build_cmap(&[]);
    let cmap = Cmap::parse(&empty).unwrap();
    assert_cmap_traits(&cmap);
    assert_eq!(cmap.primary_subtable_index(0), None);
    for cp in [0u32, 0x20u32, 0x41u32, 0x7Fu32, 0xFFu32, u32::MAX] {
        assert_eq!(cmap.map_codepoint(cp), None);
    }

    // Offset sentinel `u32::MAX` is ignored without panic or false primary selection.
    let mut raw_max = Vec::new();
    pu16(&mut raw_max, 0);
    pu16(&mut raw_max, 1);
    pu16(&mut raw_max, 3);
    pu16(&mut raw_max, 1);
    pu32(&mut raw_max, u32::MAX);
    let max_cmap = Cmap::parse(&raw_max).unwrap();
    assert_eq!(max_cmap.primary_subtable_index(0), None);
    assert_eq!(max_cmap.map_codepoint(0x41), None);
}

#[test]
fn format_0_and_format_4_delta_and_split_ascii_parity() {
    let f0 = build_format_0(&[(0x00, 1), (b' ', 3), (b'A', 36), (0x7F, 99), (0xFF, 250)]);
    assert_unicode_parity(0, 0, &f0);

    let neg_delta: u16 = 3u16.wrapping_sub(0x0020);
    let f4_delta = build_format_4(&[
        (0x0020, 0x007E, neg_delta, None),
        (0x00A0, 0x00FF, 0x0200, None),
        (0xFFFF, 0xFFFF, 1, None),
    ]);
    assert_unicode_parity(3, 1, &f4_delta);

    // Split ASCII segments: 'A' caches 0x41..=0x5A while ' '..='9' goes through PrimaryFast.
    let f4_split = build_format_4(&[
        (0x0020, 0x0039, 10, None),
        (0x0041, 0x005A, 0xFFD0, None),
        (0x0061, 0x007A, 200, None),
        (0xFFFF, 0xFFFF, 1, None),
    ]);
    assert_unicode_parity(3, 1, &f4_split);

    // No 'A' present: fallback probe 0x20 caches 0x20..=0x39; 0xFF never falsely matches.
    let f4_space = build_format_4(&[
        (0x0020, 0x0039, 5, None),
        (0x0100, 0x0110, 0xFFF0, None),
        (0xFFFF, 0xFFFF, 1, None),
    ]);
    assert_unicode_parity(3, 1, &f4_space);
    let table = build_cmap(&[(3, 1, &f4_space)]);
    let cmap = Cmap::parse(&table).unwrap();
    assert_eq!(cmap.map_codepoint(0xFF), None);

    // Non-ASCII table leaves `AsciiFast::None`; 0xFF and 0x00 remain unmapped.
    let f4_no_ascii = build_format_4(&[(0x0391, 0x03A9, 12, None), (0xFFFF, 0xFFFF, 1, None)]);
    assert_unicode_parity(3, 1, &f4_no_ascii);

    // Full 0x00..=0x7F ASCII segment clamps cleanly before 0x80 and 0xFF.
    let f4_full_ascii = build_format_4(&[(0x0000, 0x007F, 7, None), (0xFFFF, 0xFFFF, 1, None)]);
    assert_unicode_parity(3, 1, &f4_full_ascii);
}

#[test]
fn format_4_glyph_array_notdef_clamped_start_and_truncation() {
    let glyphs: [u16; 6] = [10, 0, 0xFFFE, 42, 0, 99];
    let f4_arr = build_format_4(&[
        (0x0040, 0x0045, 5, Some(glyphs.as_slice())),
        (0xFFFF, 0xFFFF, 1, None),
    ]);
    assert_unicode_parity(3, 1, &f4_arr);
    let t_arr = build_cmap(&[(3, 1, &f4_arr)]);
    let c_arr = Cmap::parse(&t_arr).unwrap();
    assert_eq!(c_arr.map_codepoint(0x40), Some(GlyphId(15)));
    assert_eq!(c_arr.map_codepoint(0x41), Some(GlyphId::NOTDEF));
    assert_eq!(c_arr.map_codepoint(0x42), Some(GlyphId(3)));
    assert_eq!(c_arr.map_codepoint(0x44), Some(GlyphId::NOTDEF));

    // Overlapping start shifts the cached glyphIdArray base by `run_start - start_code`.
    let overlap_glyphs: Vec<u16> = (0u16..33u16)
        .map(|i| if i.is_multiple_of(7) { 0 } else { 100 + i })
        .collect();
    let f4_overlap = build_format_4(&[
        (0x0020, 0x0030, 50, None),
        (0x0025, 0x0045, 2, Some(overlap_glyphs.as_slice())),
        (0xFFFF, 0xFFFF, 1, None),
    ]);
    assert_unicode_parity(3, 1, &f4_overlap);

    // Unsorted end codes stay consistent with `Cmap::map_subtable`'s binary-search path.
    let f4_unsorted = build_format_4(&[
        (0x0025, 0x007F, 2, None),
        (0x0000, 0x0030, 99, None),
        (0x0000, 0x007F, 1, None),
    ]);
    assert_unicode_parity(3, 1, &f4_unsorted);

    // Truncated glyphIdArray with trailing bytes after `declared_len` must not over-read.
    let mut f4_trunc = f4_arr;
    let shorter: u16 = (f4_trunc.len() as u16) - 4u16;
    f4_trunc[2..4].copy_from_slice(&shorter.to_be_bytes());
    let mut table = build_cmap(&[(3, 1, &f4_trunc)]);
    table.extend_from_slice(&[0x12, 0x34, 0x56, 0x78]);
    let cmap = Cmap::parse(&table).unwrap();
    for cp in 0x003Eu32..=0x0048u32 {
        assert_eq!(
            cmap.map_codepoint(cp),
            Cmap::map_subtable(&f4_trunc, cp),
            "U+{cp:04X}",
        );
    }
    assert_eq!(cmap.map_codepoint(0x45), None);
}

#[test]
fn format_6_and_format_10_truncation_and_bmp_boundary() {
    let f6_full = build_format_6(0x0041, 3, 16, &[11, 22, 33]);
    assert_unicode_parity(0, 3, &f6_full);

    // Declared length covers 2 entries even though `entry_count == 10` and trailing bytes exist.
    let f6_trunc = build_format_6(0x0041, 10, 14, &[7, 8, 9, 10]);
    assert_unicode_parity(0, 3, &f6_trunc);
    let f6_odd = build_format_6(0x0041, 10, 13, &[7, 8]);
    assert_unicode_parity(0, 3, &f6_odd);

    // Format 6 rejects `codepoint > 0xFFFF` even when `first_code + entry_count` spans `0x10000`.
    let f6_edge = build_format_6(0xFFFF, 2, 14, &[55, 66]);
    let t_edge = build_cmap(&[(0, 3, &f6_edge)]);
    let c_edge = Cmap::parse(&t_edge).unwrap();
    assert_eq!(c_edge.map_codepoint(0xFFFF), Some(GlyphId(55)));
    assert_eq!(c_edge.map_codepoint(0x10000), None);

    let f10_full = build_format_10(0x1F600, 2, 24, &[77, 88]);
    let t10 = build_cmap(&[(3, 10, &f10_full)]);
    let c10 = Cmap::parse(&t10).unwrap();
    for cp in [0x1F5FFu32, 0x1F600u32, 0x1F601u32, 0x1F602u32, u32::MAX] {
        assert_eq!(c10.map_codepoint(cp), Cmap::map_subtable(&f10_full, cp));
    }

    let f10_trunc = build_format_10(0x0041, 10, 24, &[1, 2, 3, 4]);
    assert_unicode_parity(3, 10, &f10_trunc);
    let f10_odd = build_format_10(0x0041, 10, 23, &[1, 2]);
    assert_unicode_parity(3, 10, &f10_odd);
}

#[test]
fn format_12_and_format_13_overflow_and_parity() {
    let f12 = build_segmented_32(
        12,
        &[
            (0x0020, 0x007E, 3),
            (0x00A0, 0x00FF, 120),
            (0x1F600, 0x1F64F, 500),
        ],
    );
    assert_unicode_parity(3, 10, &f12);

    // Space-only fallback probe in Format 12 + overlapping start clamping.
    let f12_space = build_segmented_32(12, &[(0x0020, 0x0039, 10), (0x0100, 0x0105, 50)]);
    assert_unicode_parity(0, 4, &f12_space);
    let f12_overlap = build_segmented_32(12, &[(0x0020, 0x0030, 10), (0x0025, 0x0050, 200)]);
    assert_unicode_parity(0, 4, &f12_overlap);

    // Exact `u16::MAX` fit vs crossing `u16::MAX` mid-ASCII run.
    let exact_start: u32 = u32::from(u16::MAX) - 0x5Eu32;
    let f12_exact = build_segmented_32(12, &[(0x0020, 0x007E, exact_start)]);
    assert_unicode_parity(3, 10, &f12_exact);

    let f12_cross = build_segmented_32(12, &[(0x0020, 0x007E, 65500)]);
    assert_unicode_parity(3, 10, &f12_cross);
    let t_cross = build_cmap(&[(3, 10, &f12_cross)]);
    let c_cross = Cmap::parse(&t_cross).unwrap();
    assert_eq!(c_cross.map_codepoint(0x43), Some(GlyphId(u16::MAX)));
    assert_eq!(c_cross.map_codepoint(0x44), None);

    let f12_u32_max = build_segmented_32(12, &[(0x0020, 0x007E, u32::MAX)]);
    assert_unicode_parity(3, 10, &f12_u32_max);

    // Format 13 maps every code point in a group to the constant `start_gid`.
    let f13 = build_segmented_32(13, &[(0x0020, 0x007E, 55), (0x0100, 0x0105, 70000)]);
    assert_unicode_parity(0, 6, &f13);
    let t13 = build_cmap(&[(0, 6, &f13)]);
    let c13 = Cmap::parse(&t13).unwrap();
    assert_eq!(c13.map_codepoint(0x20), Some(GlyphId(55)));
    assert_eq!(c13.map_codepoint(0x41), Some(GlyphId(55)));
    assert_eq!(c13.map_codepoint(0x0100), None);
}

#[test]
fn uvs_windows_symbol_mac_roman_and_malformed_inner_headers() {
    let f4 = build_format_4(&[(0x0041, 0x0043, 10, None), (0xFFFF, 0xFFFF, 1, None)]);
    let mut f14 = Vec::new();
    pu16(&mut f14, 14);
    pu32(&mut f14, 38);
    pu32(&mut f14, 1);
    pu24(&mut f14, 0xFE0E);
    pu32(&mut f14, 21);
    pu32(&mut f14, 29);
    pu32(&mut f14, 1);
    pu24(&mut f14, 0x0041);
    f14.push(1);
    pu32(&mut f14, 1);
    pu24(&mut f14, 0x0043);
    pu16(&mut f14, 99);
    let uvs_table = build_cmap(&[(0, 5, &f14), (3, 1, &f4)]);
    let uvs_cmap = Cmap::parse(&uvs_table).unwrap();
    assert_eq!(
        uvs_cmap.map_variant('A', '\u{FE0E}'),
        Some(VariationGlyph::UseDefault),
    );
    assert_eq!(
        uvs_cmap.map_variant('C', '\u{FE0E}'),
        Some(VariationGlyph::Found(GlyphId(99))),
    );
    assert_eq!(uvs_cmap.map_variant('D', '\u{FE0E}'), None);

    // Windows symbol (3, 0): NOTDEF direct hit falls back to 0xF000+cp when mapped, else NOTDEF.
    let f4_sym = build_format_4(&[
        (0x0042, 0x0042, 0u16.wrapping_sub(0x0042), None),
        (0x0043, 0x0043, 0, None),
        (0x0044, 0x0044, 0u16.wrapping_sub(0x0044), None),
        (0xF041, 0xF041, 100u16.wrapping_sub(0xF041), None),
        (0xF042, 0xF042, 101u16.wrapping_sub(0xF042), None),
        (0xF100, 0xF100, 102u16.wrapping_sub(0xF100), None),
        (0xFFFF, 0xFFFF, 1, None),
    ]);
    let sym_table = build_cmap(&[(3, 0, &f4_sym)]);
    let sym_cmap = Cmap::parse(&sym_table).unwrap();
    assert_eq!(sym_cmap.map_codepoint(0x41), Some(GlyphId(100)));
    assert_eq!(sym_cmap.map_codepoint(0x42), Some(GlyphId(101)));
    assert_eq!(sym_cmap.map_codepoint(0x43), Some(GlyphId(0x43)));
    assert_eq!(sym_cmap.map_codepoint(0x44), Some(GlyphId::NOTDEF));
    assert_eq!(sym_cmap.map_codepoint(0x100), None);

    // MacRoman (1, 0) backed by Format 4 disables ASCII shortcut and remaps Unicode via MacRoman.
    let f4_mac = build_format_4(&[
        (0x0041, 0x0041, 5, None),
        (0x008E, 0x008E, 15u16.wrapping_sub(0x008E), None),
        (0xFFFF, 0xFFFF, 1, None),
    ]);
    let mac_table = build_cmap(&[(1, 0, &f4_mac)]);
    let mac_cmap = Cmap::parse(&mac_table).unwrap();
    assert_eq!(mac_cmap.map('A'), Some(GlyphId(0x46)));
    assert_eq!(mac_cmap.map('\u{00E9}'), Some(GlyphId(15)));
    assert_eq!(mac_cmap.map('\u{008E}'), None);

    // Malformed inner Format 4 headers stay `Ok(Cmap)` with preserved `primary_subtable_index`.
    for (seg_count_x2, len) in [(0u16, 16u16), (3u16, 32u16), (10u16, 32u16)] {
        let mut bad = vec![0u8; usize::from(len)];
        bad[0..2].copy_from_slice(&4u16.to_be_bytes());
        bad[2..4].copy_from_slice(&len.to_be_bytes());
        bad[6..8].copy_from_slice(&seg_count_x2.to_be_bytes());
        let fallback_f0 = build_format_0(&[(b'A', 7)]);
        let table = build_cmap(&[(3, 1, &bad), (1, 0, &fallback_f0)]);
        let cmap = Cmap::parse(&table).unwrap();
        let expected_off: u32 = 4u32 + 16u32;
        assert_eq!(
            cmap.primary_subtable_index(100),
            Some((100 + expected_off, PrimaryEncoding::Unicode)),
        );
        let first_rec = cmap.records().next().unwrap();
        assert_eq!(
            &cmap.subtable_data(&first_rec).unwrap()[..bad.len()],
            bad.as_slice(),
        );
        assert_eq!(cmap.map_codepoint(0x41), None);
        assert_eq!(cmap.map_codepoint(0x20), None);
        assert_eq!(cmap.map_codepoint(0xFF), None);
    }

    // Malformed inner Format 12 (`num_groups * 12` exceeds declared length) stays `Ok(Cmap)`.
    let mut bad12 = vec![0u8; 16];
    bad12[0..2].copy_from_slice(&12u16.to_be_bytes());
    bad12[4..8].copy_from_slice(&16u32.to_be_bytes());
    bad12[12..16].copy_from_slice(&10u32.to_be_bytes());
    let table12 = build_cmap(&[(3, 10, &bad12)]);
    let cmap12 = Cmap::parse(&table12).unwrap();
    assert_eq!(
        cmap12.primary_subtable_index(0),
        Some((12, PrimaryEncoding::Unicode)),
    );
    assert_eq!(cmap12.map_codepoint(0x41), None);
}
