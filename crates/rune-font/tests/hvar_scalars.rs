//! Parity tests for precomputed `ItemVariationStore` and `Hvar` region scalars.

#![forbid(unsafe_code)]

mod common;

use rune_font::{F2Dot14, GlyphId, Hvar, ItemVariationStore};

fn pu16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn pi16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn pu32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn pi32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_be_bytes());
}

/// Builds a 2-axis `ItemVariationStore` with 3 regions and two `ItemVariationData` subtables:
/// - `outer = 0`: short/byte deltas (`word_count = 1`, `region_idx_count = 4`, last index OOB = 99)
/// - `outer = 1`: `LONG_WORDS` (`i32` wide + `i16` narrow, `word_count = 2`, `region_idx_count = 3`)
fn build_multi_axis_ivs() -> Vec<u8> {
    let mut rl = Vec::new();
    pu16(&mut rl, 2); // axis_count
    pu16(&mut rl, 3); // region_count
    // Region 0: axis 0 [0, 1, 1], axis 1 unused [0, 0, 0]
    for v in [0i16, 16384, 16384, 0, 0, 0] {
        pi16(&mut rl, v);
    }
    // Region 1: axis 0 [-1, -0.5, 0], axis 1 [0, 0.5, 1]
    for v in [-16384i16, -8192, 0, 0, 8192, 16384] {
        pi16(&mut rl, v);
    }
    // Region 2: axis 0 [0, 0.75, 1], axis 1 [-1, -1, 0]
    for v in [0i16, 12288, 16384, -16384, -16384, 0] {
        pi16(&mut rl, v);
    }

    // Subtable 0: 2 items, word_count = 1 (i16), 3 narrow (i8), regions [0, 1, 2, 99]
    let mut sub0 = Vec::new();
    for v in [2u16, 1, 4, 0, 1, 2, 99] {
        pu16(&mut sub0, v);
    }
    // item 0
    pi16(&mut sub0, -320);
    sub0.extend_from_slice(&[45i8 as u8, -19i8 as u8, 127i8 as u8]);
    // item 1 (zeros + negative zero-scalar edge case)
    pi16(&mut sub0, 0);
    sub0.extend_from_slice(&[-7i8 as u8, 0, -1i8 as u8]);

    // Subtable 1: 1 item, LONG_WORDS | 2 (2x i32, 1x i16), regions [2, 0, 1]
    let mut sub1 = Vec::new();
    for v in [1u16, 0x8002, 3, 2, 0, 1] {
        pu16(&mut sub1, v);
    }
    pi32(&mut sub1, 100_003);
    pi32(&mut sub1, -50_001);
    pi16(&mut sub1, 1234);

    let mut out = Vec::new();
    pu16(&mut out, 1); // format
    pu32(&mut out, 16); // region_list_off
    pu16(&mut out, 2); // data_count
    let s0_off = 16 + rl.len();
    let s1_off = s0_off + sub0.len();
    pu32(&mut out, s0_off as u32);
    pu32(&mut out, s1_off as u32);
    out.extend_from_slice(&rl);
    out.extend_from_slice(&sub0);
    out.extend_from_slice(&sub1);
    out
}

fn build_zero_region_ivs() -> Vec<u8> {
    let mut out = Vec::new();
    pu16(&mut out, 1); // format
    pu32(&mut out, 12); // region_list_off
    pu16(&mut out, 1); // data_count
    pu32(&mut out, 16); // sub0_off
    pu16(&mut out, 1); // axis_count
    pu16(&mut out, 0); // region_count
    // sub0: 1 item, 0 words, 1 narrow referencing OOB region 0
    for v in [1u16, 0, 1, 0] {
        pu16(&mut out, v);
    }
    out.push(42);
    out
}

#[test]
fn cached_region_scalars_match_compute_delta_bit_for_bit() {
    let raw = build_multi_axis_ivs();
    let ivs = ItemVariationStore::parse(&raw).expect("valid IVS");
    assert_eq!(ivs.region_count(), 3);

    let coord_sets: &[&[F2Dot14]] = &[
        &[],
        &[F2Dot14::from_raw(0), F2Dot14::from_raw(0)],
        &[F2Dot14::from_raw(4096)],
        &[F2Dot14::from_raw(12345), F2Dot14::from_raw(-9876)],
        &[F2Dot14::from_raw(-6000), F2Dot14::from_raw(5000)],
        &[F2Dot14::from_raw(16384), F2Dot14::from_raw(-16384)],
    ];
    for &coords in coord_sets {
        let scalars = ivs.all_region_scalars(coords).expect("scalars");
        assert_eq!(scalars.len(), if coords.is_empty() { 0 } else { 3 });
        for outer in 0..=2 {
            for inner in 0..=2 {
                let want = ivs.compute_delta(outer, inner, coords);
                let got = ivs.compute_delta_with_scalars(outer, inner, &scalars);
                assert_eq!(
                    got.to_bits(),
                    want.to_bits(),
                    "mismatch at coords={coords:?} ({outer}, {inner}): got {got}, want {want}"
                );
            }
        }
    }
}

#[test]
fn zero_region_store_and_hvar_scalars_match() {
    let zero_raw = build_zero_region_ivs();
    let zero_ivs = ItemVariationStore::parse(&zero_raw).expect("valid zero-region IVS");
    assert_eq!(zero_ivs.region_count(), 0);
    let coords = [F2Dot14::from_raw(8192)];
    let scalars = zero_ivs.all_region_scalars(&coords).expect("scalars");
    assert!(scalars.is_empty());
    assert_eq!(zero_ivs.compute_delta_with_scalars(0, 0, &scalars).to_bits(), 0.0f32.to_bits());
    assert_eq!(zero_ivs.compute_delta(0, 0, &coords).to_bits(), 0.0f32.to_bits());

    // Wrap `common::build_ivs` in a minimal HVAR v1.0 header with identity mapping (adv_off = 0).
    let ivs_raw = common::build_ivs(&[100, -55, 0], &[(20, -40)]);
    let mut hvar_raw = Vec::new();
    pu16(&mut hvar_raw, 1); // major
    pu16(&mut hvar_raw, 0); // minor
    pu32(&mut hvar_raw, 20); // ivs_off
    pu32(&mut hvar_raw, 0); // adv_off
    pu32(&mut hvar_raw, 0); // lsb_off
    pu32(&mut hvar_raw, 0); // rsb_off
    hvar_raw.extend_from_slice(&ivs_raw);

    let hvar = Hvar::parse(&hvar_raw).expect("valid HVAR");
    assert_eq!(hvar.region_count(), 2);
    let hcoords = [F2Dot14::from_raw(12288)];
    let hscalars = hvar.all_region_scalars(&hcoords).expect("hvar scalars");
    for gid in 0..4u16 {
        let g = GlyphId::new(gid);
        assert_eq!(
            hvar.advance_delta_with_scalars(g, &hscalars).to_bits(),
            hvar.advance_delta(g, &hcoords).to_bits(),
        );
    }
}
