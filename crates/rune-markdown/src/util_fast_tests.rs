//! Exhaustive parity, layout, and boundary tests for the packed Unicode punctuation table.

use core::cmp::Ordering;
use core::mem::size_of_val;

use super::{
    PUNCT_BLOCK_COUNT, PUNCT_BLOCK_OFFS, PUNCT_BLOCK_SIZE, PUNCT_BLOCK_STARTS, PUNCT_DELTAS,
    PUNCT_DELTAS_LEN, PUNCT_FNV1A, PUNCT_MAX, PUNCT_RANGE_COUNT, is_unicode_punctuation,
    read_uleb,
};

const EXPECTED_SCALAR_COUNT: usize = 1_112_064;
const EXPECTED_PUNCT_SCALAR_COUNT: usize = 8617;
const EXPECTED_PUNCT_FNV1A: u64 = 0xFD88_E5E6_D48C_9FD7;
const FNV_OFFSET_BASIS: u64 = 0xCBF2_9CE4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01B3;

/// Independent snapshot of the 335 non-ASCII Unicode 15.1.0 `P` and `S` inclusive ranges
/// (CommonMark 0.31.2 §2.1).
#[rustfmt::skip]
const REF_PUNCT_RANGES: [(u32, u32); 335] = [
    (0x00A1, 0x00A9), (0x00AB, 0x00AC), (0x00AE, 0x00B1), (0x00B4, 0x00B4), (0x00B6, 0x00B8), (0x00BB, 0x00BB), (0x00BF, 0x00BF), (0x00D7, 0x00D7),
    (0x00F7, 0x00F7), (0x02C2, 0x02C5), (0x02D2, 0x02DF), (0x02E5, 0x02EB), (0x02ED, 0x02ED), (0x02EF, 0x02FF), (0x0375, 0x0375), (0x037E, 0x037E),
    (0x0384, 0x0385), (0x0387, 0x0387), (0x03F6, 0x03F6), (0x0482, 0x0482), (0x055A, 0x055F), (0x0589, 0x058A), (0x058D, 0x058F), (0x05BE, 0x05BE),
    (0x05C0, 0x05C0), (0x05C3, 0x05C3), (0x05C6, 0x05C6), (0x05F3, 0x05F4), (0x0606, 0x060F), (0x061B, 0x061B), (0x061D, 0x061F), (0x066A, 0x066D),
    (0x06D4, 0x06D4), (0x06DE, 0x06DE), (0x06E9, 0x06E9), (0x06FD, 0x06FE), (0x0700, 0x070D), (0x07F6, 0x07F9), (0x07FE, 0x07FF), (0x0830, 0x083E),
    (0x085E, 0x085E), (0x0888, 0x0888), (0x0964, 0x0965), (0x0970, 0x0970), (0x09F2, 0x09F3), (0x09FA, 0x09FB), (0x09FD, 0x09FD), (0x0A76, 0x0A76),
    (0x0AF0, 0x0AF1), (0x0B70, 0x0B70), (0x0BF3, 0x0BFA), (0x0C77, 0x0C77), (0x0C7F, 0x0C7F), (0x0C84, 0x0C84), (0x0D4F, 0x0D4F), (0x0D79, 0x0D79),
    (0x0DF4, 0x0DF4), (0x0E3F, 0x0E3F), (0x0E4F, 0x0E4F), (0x0E5A, 0x0E5B), (0x0F01, 0x0F17), (0x0F1A, 0x0F1F), (0x0F34, 0x0F34), (0x0F36, 0x0F36),
    (0x0F38, 0x0F38), (0x0F3A, 0x0F3D), (0x0F85, 0x0F85), (0x0FBE, 0x0FC5), (0x0FC7, 0x0FCC), (0x0FCE, 0x0FDA), (0x104A, 0x104F), (0x109E, 0x109F),
    (0x10FB, 0x10FB), (0x1360, 0x1368), (0x1390, 0x1399), (0x1400, 0x1400), (0x166D, 0x166E), (0x169B, 0x169C), (0x16EB, 0x16ED), (0x1735, 0x1736),
    (0x17D4, 0x17D6), (0x17D8, 0x17DB), (0x1800, 0x180A), (0x1940, 0x1940), (0x1944, 0x1945), (0x19DE, 0x19FF), (0x1A1E, 0x1A1F), (0x1AA0, 0x1AA6),
    (0x1AA8, 0x1AAD), (0x1B5A, 0x1B6A), (0x1B74, 0x1B7E), (0x1BFC, 0x1BFF), (0x1C3B, 0x1C3F), (0x1C7E, 0x1C7F), (0x1CC0, 0x1CC7), (0x1CD3, 0x1CD3),
    (0x1FBD, 0x1FBD), (0x1FBF, 0x1FC1), (0x1FCD, 0x1FCF), (0x1FDD, 0x1FDF), (0x1FED, 0x1FEF), (0x1FFD, 0x1FFE), (0x2010, 0x2027), (0x2030, 0x205E),
    (0x207A, 0x207E), (0x208A, 0x208E), (0x20A0, 0x20C0), (0x2100, 0x2101), (0x2103, 0x2106), (0x2108, 0x2109), (0x2114, 0x2114), (0x2116, 0x2118),
    (0x211E, 0x2123), (0x2125, 0x2125), (0x2127, 0x2127), (0x2129, 0x2129), (0x212E, 0x212E), (0x213A, 0x213B), (0x2140, 0x2144), (0x214A, 0x214D),
    (0x214F, 0x214F), (0x218A, 0x218B), (0x2190, 0x2426), (0x2440, 0x244A), (0x249C, 0x24E9), (0x2500, 0x2775), (0x2794, 0x2B73), (0x2B76, 0x2B95),
    (0x2B97, 0x2BFF), (0x2CE5, 0x2CEA), (0x2CF9, 0x2CFC), (0x2CFE, 0x2CFF), (0x2D70, 0x2D70), (0x2E00, 0x2E2E), (0x2E30, 0x2E5D), (0x2E80, 0x2E99),
    (0x2E9B, 0x2EF3), (0x2F00, 0x2FD5), (0x2FF0, 0x2FFF), (0x3001, 0x3004), (0x3008, 0x3020), (0x3030, 0x3030), (0x3036, 0x3037), (0x303D, 0x303F),
    (0x309B, 0x309C), (0x30A0, 0x30A0), (0x30FB, 0x30FB), (0x3190, 0x3191), (0x3196, 0x319F), (0x31C0, 0x31E3), (0x31EF, 0x31EF), (0x3200, 0x321E),
    (0x322A, 0x3247), (0x3250, 0x3250), (0x3260, 0x327F), (0x328A, 0x32B0), (0x32C0, 0x33FF), (0x4DC0, 0x4DFF), (0xA490, 0xA4C6), (0xA4FE, 0xA4FF),
    (0xA60D, 0xA60F), (0xA673, 0xA673), (0xA67E, 0xA67E), (0xA6F2, 0xA6F7), (0xA700, 0xA716), (0xA720, 0xA721), (0xA789, 0xA78A), (0xA828, 0xA82B),
    (0xA836, 0xA839), (0xA874, 0xA877), (0xA8CE, 0xA8CF), (0xA8F8, 0xA8FA), (0xA8FC, 0xA8FC), (0xA92E, 0xA92F), (0xA95F, 0xA95F), (0xA9C1, 0xA9CD),
    (0xA9DE, 0xA9DF), (0xAA5C, 0xAA5F), (0xAA77, 0xAA79), (0xAADE, 0xAADF), (0xAAF0, 0xAAF1), (0xAB5B, 0xAB5B), (0xAB6A, 0xAB6B), (0xABEB, 0xABEB),
    (0xFB29, 0xFB29), (0xFBB2, 0xFBC2), (0xFD3E, 0xFD4F), (0xFDCF, 0xFDCF), (0xFDFC, 0xFDFF), (0xFE10, 0xFE19), (0xFE30, 0xFE52), (0xFE54, 0xFE66),
    (0xFE68, 0xFE6B), (0xFF01, 0xFF0F), (0xFF1A, 0xFF20), (0xFF3B, 0xFF40), (0xFF5B, 0xFF65), (0xFFE0, 0xFFE6), (0xFFE8, 0xFFEE), (0xFFFC, 0xFFFD),
    (0x10100, 0x10102), (0x10137, 0x1013F), (0x10179, 0x10189), (0x1018C, 0x1018E), (0x10190, 0x1019C), (0x101A0, 0x101A0), (0x101D0, 0x101FC), (0x1039F, 0x1039F),
    (0x103D0, 0x103D0), (0x1056F, 0x1056F), (0x10857, 0x10857), (0x10877, 0x10878), (0x1091F, 0x1091F), (0x1093F, 0x1093F), (0x10A50, 0x10A58), (0x10A7F, 0x10A7F),
    (0x10AC8, 0x10AC8), (0x10AF0, 0x10AF6), (0x10B39, 0x10B3F), (0x10B99, 0x10B9C), (0x10EAD, 0x10EAD), (0x10F55, 0x10F59), (0x10F86, 0x10F89), (0x11047, 0x1104D),
    (0x110BB, 0x110BC), (0x110BE, 0x110C1), (0x11140, 0x11143), (0x11174, 0x11175), (0x111C5, 0x111C8), (0x111CD, 0x111CD), (0x111DB, 0x111DB), (0x111DD, 0x111DF),
    (0x11238, 0x1123D), (0x112A9, 0x112A9), (0x1144B, 0x1144F), (0x1145A, 0x1145B), (0x1145D, 0x1145D), (0x114C6, 0x114C6), (0x115C1, 0x115D7), (0x11641, 0x11643),
    (0x11660, 0x1166C), (0x116B9, 0x116B9), (0x1173C, 0x1173F), (0x1183B, 0x1183B), (0x11944, 0x11946), (0x119E2, 0x119E2), (0x11A3F, 0x11A46), (0x11A9A, 0x11A9C),
    (0x11A9E, 0x11AA2), (0x11B00, 0x11B09), (0x11C41, 0x11C45), (0x11C70, 0x11C71), (0x11EF7, 0x11EF8), (0x11F43, 0x11F4F), (0x11FD5, 0x11FF1), (0x11FFF, 0x11FFF),
    (0x12470, 0x12474), (0x12FF1, 0x12FF2), (0x16A6E, 0x16A6F), (0x16AF5, 0x16AF5), (0x16B37, 0x16B3F), (0x16B44, 0x16B45), (0x16E97, 0x16E9A), (0x16FE2, 0x16FE2),
    (0x1BC9C, 0x1BC9C), (0x1BC9F, 0x1BC9F), (0x1CF50, 0x1CFC3), (0x1D000, 0x1D0F5), (0x1D100, 0x1D126), (0x1D129, 0x1D164), (0x1D16A, 0x1D16C), (0x1D183, 0x1D184),
    (0x1D18C, 0x1D1A9), (0x1D1AE, 0x1D1EA), (0x1D200, 0x1D241), (0x1D245, 0x1D245), (0x1D300, 0x1D356), (0x1D6C1, 0x1D6C1), (0x1D6DB, 0x1D6DB), (0x1D6FB, 0x1D6FB),
    (0x1D715, 0x1D715), (0x1D735, 0x1D735), (0x1D74F, 0x1D74F), (0x1D76F, 0x1D76F), (0x1D789, 0x1D789), (0x1D7A9, 0x1D7A9), (0x1D7C3, 0x1D7C3), (0x1D800, 0x1D9FF),
    (0x1DA37, 0x1DA3A), (0x1DA6D, 0x1DA74), (0x1DA76, 0x1DA83), (0x1DA85, 0x1DA8B), (0x1E14F, 0x1E14F), (0x1E2FF, 0x1E2FF), (0x1E95E, 0x1E95F), (0x1ECAC, 0x1ECAC),
    (0x1ECB0, 0x1ECB0), (0x1ED2E, 0x1ED2E), (0x1EEF0, 0x1EEF1), (0x1F000, 0x1F02B), (0x1F030, 0x1F093), (0x1F0A0, 0x1F0AE), (0x1F0B1, 0x1F0BF), (0x1F0C1, 0x1F0CF),
    (0x1F0D1, 0x1F0F5), (0x1F10D, 0x1F1AD), (0x1F1E6, 0x1F202), (0x1F210, 0x1F23B), (0x1F240, 0x1F248), (0x1F250, 0x1F251), (0x1F260, 0x1F265), (0x1F300, 0x1F6D7),
    (0x1F6DC, 0x1F6EC), (0x1F6F0, 0x1F6FC), (0x1F700, 0x1F776), (0x1F77B, 0x1F7D9), (0x1F7E0, 0x1F7EB), (0x1F7F0, 0x1F7F0), (0x1F800, 0x1F80B), (0x1F810, 0x1F847),
    (0x1F850, 0x1F859), (0x1F860, 0x1F887), (0x1F890, 0x1F8AD), (0x1F8B0, 0x1F8B1), (0x1F900, 0x1FA53), (0x1FA60, 0x1FA6D), (0x1FA70, 0x1FA7C), (0x1FA80, 0x1FA88),
    (0x1FA90, 0x1FABD), (0x1FABF, 0x1FAC5), (0x1FACE, 0x1FADB), (0x1FAE0, 0x1FAE8), (0x1FAF0, 0x1FAF8), (0x1FB00, 0x1FB92), (0x1FB94, 0x1FBCA),
];

fn ref_is_punct(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_punctuation();
    }
    let cp = c as u32;
    REF_PUNCT_RANGES
        .binary_search_by(|&(start, end)| {
            if cp < start {
                Ordering::Greater
            } else if cp > end {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

#[test]
fn packed_table_layout_and_decode_round_trip() {
    assert_eq!(PUNCT_BLOCK_SIZE, 32);
    assert_eq!(PUNCT_RANGE_COUNT, REF_PUNCT_RANGES.len());
    assert_eq!(PUNCT_BLOCK_COUNT, 11);
    assert_eq!(PUNCT_DELTAS_LEN, 735);
    assert_eq!(PUNCT_MAX, 0x1FBCA);
    assert_eq!(PUNCT_BLOCK_OFFS[0], 0);
    assert_eq!(size_of_val(&PUNCT_BLOCK_STARTS), 44);
    assert_eq!(size_of_val(&PUNCT_BLOCK_OFFS), 22);
    assert_eq!(size_of_val(&PUNCT_DELTAS), 735);
    assert_eq!(
        size_of_val(&PUNCT_BLOCK_STARTS)
            + size_of_val(&PUNCT_BLOCK_OFFS)
            + size_of_val(&PUNCT_DELTAS),
        801
    );

    let mut idx = 0usize;
    let mut expected_off = 0usize;
    let mut hash = FNV_OFFSET_BASIS;
    let mut prev_end = 0u32;

    for block in 0..PUNCT_BLOCK_COUNT {
        let start_off = usize::from(PUNCT_BLOCK_OFFS[block]);
        let end_off = if block + 1 < PUNCT_BLOCK_COUNT {
            usize::from(PUNCT_BLOCK_OFFS[block + 1])
        } else {
            PUNCT_DELTAS.len()
        };
        assert_eq!(start_off, expected_off, "block {block} start offset mismatch");
        assert!(start_off < end_off && end_off <= PUNCT_DELTAS.len());

        let head = PUNCT_BLOCK_STARTS[block];
        let Some((span0, mut pos)) = read_uleb(&PUNCT_DELTAS, start_off, end_off) else {
            panic!("truncated block {block} head span");
        };
        let Some(mut end) = head.checked_add(span0) else {
            panic!("overflow in block {block} head span");
        };
        if block > 0 {
            assert!(head > prev_end + 1, "block {block} head not strictly disjoint");
        }
        assert_eq!((head, end), REF_PUNCT_RANGES[idx], "block {block} head mismatch");
        for byte in head.to_le_bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
        }
        for byte in end.to_le_bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
        }
        prev_end = end;
        idx += 1;
        let mut in_block = 1usize;

        while pos < end_off {
            let Some((gap, next)) = read_uleb(&PUNCT_DELTAS, pos, end_off) else {
                panic!("truncated gap in block {block}");
            };
            let Some((span, next)) = read_uleb(&PUNCT_DELTAS, next, end_off) else {
                panic!("truncated span in block {block}");
            };
            pos = next;
            assert!(gap >= 2, "range {idx} not strictly disjoint (gap={gap})");
            let Some(start) = end.checked_add(gap) else {
                panic!("gap overflow at range {idx}");
            };
            let Some(next_end) = start.checked_add(span) else {
                panic!("span overflow at range {idx}");
            };
            assert_eq!((start, next_end), REF_PUNCT_RANGES[idx], "range {idx} mismatch");
            for byte in start.to_le_bytes() {
                hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
            }
            for byte in next_end.to_le_bytes() {
                hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
            }
            end = next_end;
            prev_end = end;
            idx += 1;
            in_block += 1;
        }

        let expected_in_block = if block + 1 < PUNCT_BLOCK_COUNT {
            PUNCT_BLOCK_SIZE
        } else {
            PUNCT_RANGE_COUNT - block * PUNCT_BLOCK_SIZE
        };
        assert_eq!(in_block, expected_in_block, "block {block} entry count mismatch");
        expected_off = end_off;
    }

    assert_eq!(idx, REF_PUNCT_RANGES.len());
    assert_eq!(prev_end, PUNCT_MAX);
    assert_eq!(expected_off, PUNCT_DELTAS_LEN);
    assert_eq!(hash, EXPECTED_PUNCT_FNV1A);
    assert_eq!(PUNCT_FNV1A, EXPECTED_PUNCT_FNV1A);
}

#[test]
fn is_unicode_punctuation_matches_reference_for_all_scalars() {
    let mut seen = 0usize;
    let mut hits = 0usize;
    for ch in '\0'..=char::MAX {
        let expected = ref_is_punct(ch);
        let actual = is_unicode_punctuation(ch);
        assert_eq!(actual, expected, "mismatch at U+{:04X}", ch as u32);
        seen += 1;
        if actual {
            hits += 1;
        }
    }
    assert_eq!(seen, EXPECTED_SCALAR_COUNT);
    assert_eq!(hits, EXPECTED_PUNCT_SCALAR_COUNT);
}

#[test]
fn ascii_global_and_range_boundaries() {
    for byte in 0u8..=127u8 {
        let ch = char::from(byte);
        assert_eq!(is_unicode_punctuation(ch), byte.is_ascii_punctuation());
    }

    for (cp, expected) in [
        (0x0080u32, false),
        (0x00A0u32, false),
        (0x00A1u32, true),
        (0xD7FFu32, false),
        (0xE000u32, false),
        (0x1FBCAu32, true),
        (0x1FBCBu32, false),
        (0x10_FFFFu32, false),
    ] {
        assert_eq!(
            char::from_u32(cp).map(is_unicode_punctuation),
            Some(expected),
            "boundary mismatch at U+{cp:04X}"
        );
    }

    for &(start, end) in &REF_PUNCT_RANGES {
        assert_eq!(char::from_u32(start - 1).map(is_unicode_punctuation), Some(false));
        assert_eq!(char::from_u32(start).map(is_unicode_punctuation), Some(true));
        assert_eq!(char::from_u32(end).map(is_unicode_punctuation), Some(true));
        assert_eq!(char::from_u32(end + 1).map(is_unicode_punctuation), Some(false));
    }

    for block in 0..PUNCT_BLOCK_COUNT {
        let head = PUNCT_BLOCK_STARTS[block];
        assert_eq!(head, REF_PUNCT_RANGES[block * PUNCT_BLOCK_SIZE].0);
        assert_eq!(char::from_u32(head - 1).map(is_unicode_punctuation), Some(false));
        assert_eq!(char::from_u32(head).map(is_unicode_punctuation), Some(true));
        if block > 0 {
            let prev_end = REF_PUNCT_RANGES[block * PUNCT_BLOCK_SIZE - 1].1;
            assert_eq!(char::from_u32(prev_end).map(is_unicode_punctuation), Some(true));
            assert_eq!(char::from_u32(prev_end + 1).map(is_unicode_punctuation), Some(false));
        }
    }
}

#[test]
fn read_uleb_handles_edges_and_rejects_malformed_streams() {
    assert_eq!(read_uleb(&[], 0, 0), None);
    assert_eq!(read_uleb(&[0x05], 1, 1), None);
    assert_eq!(read_uleb(&[0x05], 2, 1), None);
    assert_eq!(read_uleb(&[0x00], 0, 1), Some((0, 1)));
    assert_eq!(read_uleb(&[0x7F], 0, 1), Some((0x7F, 1)));
    assert_eq!(read_uleb(&[0x05], 0, 99), Some((5, 1)));
    assert_eq!(read_uleb(&[0x81, 0x01], 0, 1), None);
    assert_eq!(read_uleb(&[0x81, 0x01], 0, 2), Some((129, 2)));
    assert_eq!(read_uleb(&[0x80], 0, 1), None);
    assert_eq!(read_uleb(&[0x80, 0x80, 0x80], 0, 3), None);
    assert_eq!(read_uleb(&[0xFF, 0xFF, 0xFF, 0x7F], 0, 4), Some((0x0FFF_FFFF, 4)));
    assert_eq!(read_uleb(&[0x80, 0x80, 0x80, 0x80, 0x00], 0, 5), None);
}
