//! Parity tests for `build_kern_csr` and cached variation-region scalars in `AsciiShapeTable`.

#![forbid(unsafe_code)]

use rune_font::{
    Direction, FontRef, ShapePlan, ShaperData, ShaperInstance, Tag, UnicodeBuffer,
    Variation as FontVariation, tags,
};

use super::{
    ASCII_COUNT, ASCII_START, AsciiShapeTable, FaceAuditCache, KernCsr, PRINTABLE_MASK,
    build_kern_csr, has_byte, round_f32_to_i32, slot_to_byte,
};

const INTER_VAR: &[u8] =
    include_bytes!("../../../../../themes/opencode/assets/fonts/InterVariable.ttf");

fn reference_build_kern_csr(
    advances: &[f32],
    eligible: u128,
    base_x_advance: &[i32; ASCII_COUNT],
) -> Option<KernCsr> {
    let (mut first, mut second) = (0_u128, 0_u128);
    let mut offsets = [0_u16; ASCII_COUNT + 1];
    let (mut right, mut delta) = (Vec::new(), Vec::new());
    for s1 in 0..ASCII_COUNT {
        offsets[s1] = u16::try_from(right.len()).ok()?;
        let b1 = slot_to_byte(s1);
        if !has_byte(eligible, b1) {
            continue;
        }
        let base = base_x_advance[s1];
        for s2 in 0..ASCII_COUNT {
            let b2 = slot_to_byte(s2);
            if !has_byte(eligible, b2) {
                continue;
            }
            let d = round_f32_to_i32(advances[s1 * ASCII_COUNT + s2]).checked_sub(base)?;
            if d != 0 {
                first |= 1_u128 << b1;
                second |= 1_u128 << b2;
                right.push(b2);
                delta.push(d);
            }
        }
    }
    offsets[ASCII_COUNT] = u16::try_from(right.len()).ok()?;
    Some((first, second, offsets, right.into_boxed_slice(), delta.into_boxed_slice()))
}

#[test]
fn build_kern_csr_matches_reference_including_edge_cases() {
    let mut base = [600_i32; ASCII_COUNT];
    let s_a = usize::from(b'A' - ASCII_START);
    let s_v = usize::from(b'V' - ASCII_START);
    let s_x = usize::from(b'X' - ASCII_START);
    let s_z = usize::from(b'Z' - ASCII_START);
    let s_0 = usize::from(b'0' - ASCII_START);
    // Inexact in f32: must still be inspected even when absent from `dirty_rows`.
    base[s_z] = 16_777_217;
    base[s_0] = 0;

    let mut advs = Vec::with_capacity(ASCII_COUNT * ASCII_COUNT);
    for &b in &base {
        advs.resize(advs.len() + ASCII_COUNT, b as f32);
    }
    let mut dirty = 0_u128;
    advs[s_a * ASCII_COUNT + s_v] = 520.5;
    advs[s_a * ASCII_COUNT + s_x] = 500.0; // 'X' is ineligible below
    advs[s_a * ASCII_COUNT + s_0] = f32::NAN; // rounds to 0, delta = -600
    dirty |= 1_u128 << b'A';
    advs[s_0 * ASCII_COUNT + s_a] = -0.0; // equals +0.0, delta = 0
    dirty |= 1_u128 << b'0';

    let eligible = PRINTABLE_MASK & !(1_u128 << b'X');
    let want = reference_build_kern_csr(&advs, eligible, &base);
    let got = build_kern_csr(Some(advs.clone()), dirty, eligible, &base);
    assert_eq!(got, want);

    // Subtraction overflow still fails closed with `None`.
    base[s_a] = i32::MIN;
    advs[s_a * ASCII_COUNT + s_v] = 100.0;
    assert_eq!(build_kern_csr(Some(advs), dirty, eligible, &base), None);
}

#[test]
fn inter_variable_multi_weight_cached_matches_uncached() {
    let font = FontRef::from_index(INTER_VAR, 0).expect("InterVariable");
    let data = ShaperData::new(&font);
    let mut cache = FaceAuditCache::new();
    let mut buf = UnicodeBuffer::new();

    for wght in [400.0_f32, 500.0, 600.0, 700.0] {
        let inst = ShaperInstance::from_variations(
            &font,
            [FontVariation { tag: Tag::new(*b"wght"), value: wght }],
        );
        let shaper = data.shaper(&font).instance(Some(&inst)).build();
        let plan =
            ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[])
                .expect("plan");

        let (cached_res, b1) = AsciiShapeTable::build_deferred(
            INTER_VAR, 0, &shaper, &plan, None, &[], true, Some((1, &mut cache)), buf,
        );
        let (uncached_res, b2) =
            AsciiShapeTable::build(INTER_VAR, 0, &shaper, &plan, None, &[], b1);
        buf = b2;

        let (cached, _) = cached_res.expect("cached table");
        let uncached = uncached_res.expect("uncached table");
        assert_eq!(cached.eligible_mask, uncached.eligible_mask, "wght={wght}");
        assert_eq!(cached.kern_first_mask, uncached.kern_first_mask, "wght={wght}");
        assert_eq!(cached.kern_second_mask, uncached.kern_second_mask, "wght={wght}");
        assert_eq!(cached.base_x_advance, uncached.base_x_advance, "wght={wght}");
        assert_eq!(cached.glyph_id, uncached.glyph_id, "wght={wght}");
        assert_eq!(cached.kern_offsets, uncached.kern_offsets, "wght={wght}");
        assert_eq!(cached.kern_right, uncached.kern_right, "wght={wght}");
        assert_eq!(cached.kern_delta, uncached.kern_delta, "wght={wght}");
        assert_eq!(cached.kern_dense, uncached.kern_dense, "wght={wght}");
    }
    assert!(cache.gpos_hits >= 2, "weights 600 and 700 should hit cached GPOS template");
}
