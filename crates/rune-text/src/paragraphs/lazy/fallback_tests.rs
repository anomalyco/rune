//! Unit, 0-ULP parity, plan-reuse, and buffer-recycling tests for [`AsciiFallbackFace`].

#![forbid(unsafe_code)]

use std::rc::Rc;
use std::sync::Arc;

use rune_font::{
    Direction, Feature, FontRef, ShapePlan, ShaperData, ShaperInstance, Tag, UnicodeBuffer,
    Variation, tags,
};

use crate::engine::ascii_table::AsciiShapeTable;
use crate::fonts::blob::FontBlob;

use super::{
    AsciiFallbackFace, AsciiShapePlan, MAX_RETAINED_BUFFER_CAPACITY, take_fallback_plan_builds,
    take_fallback_shape_calls,
};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const INTER_VAR: &[u8] =
    include_bytes!("../../../../../themes/opencode/assets/fonts/InterVariable.ttf");

fn build_plan(
    font_bytes: &[u8],
    font_size: f32,
    variations: &[Variation],
    features: &[Feature],
) -> AsciiShapePlan {
    let font = FontRef::from_index(font_bytes, 0).expect("valid font");
    let data = ShaperData::new(&font);
    let inst = ShaperInstance::from_variations(&font, variations.iter().copied());
    let shaper = data.shaper(&font).instance(Some(&inst)).build();
    let shape_plan =
        ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, features)
            .expect("shape plan");
    let (table, _) = AsciiShapeTable::build(
        font_bytes,
        0,
        &shaper,
        &shape_plan,
        None,
        features,
        UnicodeBuffer::new(),
    );
    let table = Arc::from(table.expect("eligible AsciiShapeTable"));
    let px_scale = font_size / f32::from(data.units_per_em());
    AsciiShapePlan::new(table, px_scale, 0.0, 0.0, None).expect("AsciiShapePlan")
}

fn fresh_face(font_bytes: &'static [u8], font_size: f32, features: &[Feature]) -> AsciiFallbackFace {
    AsciiFallbackFace::new(
        FontBlob::from_static(font_bytes),
        0,
        font_size,
        features.to_vec().into_boxed_slice(),
    )
}

fn adv_bits(res: Option<(Rc<[f32]>, f32)>) -> Option<(Vec<u32>, u32)> {
    res.map(|(advs, total)| (advs.iter().map(|&v| v.to_bits()).collect(), total.to_bits()))
}

fn atom_bits(res: Option<Rc<[(u32, f32)]>>) -> Option<Vec<(u32, u32)>> {
    res.map(|atoms| atoms.iter().map(|&(end, adv)| (end, adv.to_bits())).collect())
}

fn retained_buf_info(face: &AsciiFallbackFace) -> Option<(usize, usize)> {
    let buf = face.buffer.take()?;
    let info = (buf.len(), buf.capacity());
    face.buffer.set(Some(buf));
    Some(info)
}

#[test]
fn alternating_atoms_with_context_and_advances_match_fresh_zero_ulp_and_reuse_plan() {
    let plan = build_plan(INTER, 14.0, &[], &[]);
    let cached = fresh_face(INTER, 14.0, &[]);
    let guard = usize::from(plan.table.segment_guard());
    let pad = "m".repeat(guard + 2);
    let padded_arrow = format!("{pad} -> {pad}");
    let padded_colon = format!("{pad}:30{pad}");
    let pre_edge = format!(":{pad}");
    let post_edge = format!("{pad}:");
    let mut cached_plan_builds = 0_usize;

    let check_atoms = |slice: &[u8],
                       pre: &[u8],
                       post: &[u8],
                       require_some: bool,
                       label: &str,
                       builds: &mut usize| {
        let want = atom_bits(fresh_face(INTER, 14.0, &[]).shape_ltr_atoms(slice, pre, post, &plan));
        let _ = take_fallback_plan_builds();
        let _ = take_fallback_shape_calls();
        let got = atom_bits(cached.shape_ltr_atoms(slice, pre, post, &plan));
        *builds += take_fallback_plan_builds();
        assert_eq!(take_fallback_shape_calls(), 0, "{label}: atoms must not count as line shape");
        assert_eq!(got, want, "{label}: atom parity mismatch");
        if require_some {
            assert!(got.is_some(), "{label}: expected Some atoms");
        }
        if let Some((len, cap)) = retained_buf_info(&cached) {
            assert_eq!(len, 0, "{label}: recycled buffer must be cleared");
            assert!(cap <= MAX_RETAINED_BUFFER_CAPACITY, "{label}: buffer exceeded cap");
        }
    };

    let check_adv = |bytes: &[u8], expected_shapes: usize, label: &str, builds: &mut usize| {
        let want = adv_bits(fresh_face(INTER, 14.0, &[]).shape_ltr_advances(bytes, &plan, None));
        let _ = take_fallback_plan_builds();
        let _ = take_fallback_shape_calls();
        let got = adv_bits(cached.shape_ltr_advances(bytes, &plan, None));
        *builds += take_fallback_plan_builds();
        assert_eq!(take_fallback_shape_calls(), expected_shapes, "{label}: shape count");
        assert_eq!(got, want, "{label}: advance parity mismatch");
        assert!(got.is_some(), "{label}: expected Some advances");
        let (len, cap) = retained_buf_info(&cached).expect("retained buffer after short advance");
        assert_eq!(len, 0, "{label}: recycled buffer must be cleared");
        assert!(cap >= bytes.len() && cap <= MAX_RETAINED_BUFFER_CAPACITY, "{label}: bad cap {cap}");
    };

    // Exercise boundary pre/post context first (including slices whose guard verification may
    // return `None` after shaping) and immediately follow with context-free advances and atoms so
    // any leaked pre/post context codepoints would diverge from a fresh face.
    check_atoms(
        padded_arrow.as_bytes(),
        b"12345",
        b"67890",
        false,
        "padded_arrow",
        &mut cached_plan_builds,
    );
    check_adv(b"fn 0001 => bar", 1, "adv_arrow_1", &mut cached_plan_builds);
    check_atoms(pre_edge.as_bytes(), b"1", b"", false, "pre_edge_colon", &mut cached_plan_builds);
    check_adv(pre_edge.as_bytes(), 1, "adv_pre_edge_no_ctx", &mut cached_plan_builds);
    check_atoms(post_edge.as_bytes(), b"", b"2", false, "post_edge_colon", &mut cached_plan_builds);
    check_adv(post_edge.as_bytes(), 1, "adv_post_edge_no_ctx", &mut cached_plan_builds);
    check_atoms(
        padded_colon.as_bytes(),
        b"10",
        b"20",
        false,
        "padded_colon",
        &mut cached_plan_builds,
    );
    check_adv(b"10:30", 1, "adv_colon", &mut cached_plan_builds);
    check_adv(b":2", 1, "adv_leading_colon", &mut cached_plan_builds);
    check_adv(b"1:", 1, "adv_trailing_colon", &mut cached_plan_builds);
    check_adv(b"1x2", 1, "adv_mul", &mut cached_plan_builds);
    check_adv(b"office waffle", 1, "adv_liga", &mut cached_plan_builds);
    check_atoms(b"fn 0002 => qux", &[], &[], true, "atoms_empty_ctx", &mut cached_plan_builds);
    check_atoms(b"office", &[], &[], true, "atoms_office", &mut cached_plan_builds);
    check_adv(b"fn 0001 => bar", 0, "adv_arrow_1_cached", &mut cached_plan_builds);

    assert_eq!(
        cached_plan_builds, 1,
        "all alternating atoms and advances for fixed coords must compile exactly one ShapePlan"
    );
}

#[test]
fn buffer_is_reused_for_short_lines_and_dropped_above_capacity_cap() {
    let plan = build_plan(INTER, 14.0, &[], &[]);
    let cached = fresh_face(INTER, 14.0, &[]);
    let first = b"fn 0001 => alpha beta gamma delta";
    let shorter = b"fn 0002 => ok";
    let long = vec![b'a'; MAX_RETAINED_BUFFER_CAPACITY + 64];
    let after = b"fn 0003 => compact";

    let want_long = adv_bits(fresh_face(INTER, 14.0, &[]).shape_ltr_advances(&long, &plan, None));
    let want_after = adv_bits(fresh_face(INTER, 14.0, &[]).shape_ltr_advances(after, &plan, None));

    let _ = take_fallback_plan_builds();
    assert!(cached.shape_ltr_advances(first, &plan, None).is_some());
    assert_eq!(take_fallback_plan_builds(), 1);
    let (len1, cap1) = retained_buf_info(&cached).expect("retained after first");
    assert_eq!(len1, 0);
    assert!(cap1 >= first.len() && cap1 <= MAX_RETAINED_BUFFER_CAPACITY);

    let _ = take_fallback_plan_builds();
    assert!(cached.shape_ltr_advances(shorter, &plan, None).is_some());
    assert_eq!(take_fallback_plan_builds(), 0);
    let (len2, cap2) = retained_buf_info(&cached).expect("retained after shorter");
    assert_eq!(len2, 0);
    assert_eq!(cap2, cap1, "shorter line should reuse the existing UnicodeBuffer allocation");

    let _ = take_fallback_plan_builds();
    let got_long = adv_bits(cached.shape_ltr_advances(&long, &plan, None));
    assert_eq!(take_fallback_plan_builds(), 0, "oversized line must still reuse cached ShapePlan");
    assert_eq!(got_long, want_long);
    assert!(
        retained_buf_info(&cached).is_none(),
        "buffer exceeding MAX_RETAINED_BUFFER_CAPACITY must be dropped"
    );

    let _ = take_fallback_plan_builds();
    let got_after = adv_bits(cached.shape_ltr_advances(after, &plan, None));
    assert_eq!(take_fallback_plan_builds(), 0);
    assert_eq!(got_after, want_after);
    let (len3, cap3) = retained_buf_info(&cached).expect("retained after oversized drop");
    assert_eq!(len3, 0);
    assert!(cap3 >= after.len() && cap3 <= MAX_RETAINED_BUFFER_CAPACITY);
}

#[test]
fn variable_coords_change_rebuilds_cached_plan_and_preserves_parity() {
    let w400 = [Variation { tag: tags::WGHT, value: 400.0 }];
    let w700 = [Variation { tag: tags::WGHT, value: 700.0 }];
    let plan_400 = build_plan(INTER_VAR, 14.0, &w400, &[]);
    let plan_700 = build_plan(INTER_VAR, 14.0, &w700, &[]);
    assert_ne!(
        plan_400.table.normalized_coords(),
        plan_700.table.normalized_coords(),
        "InterVariable wght=400 and wght=700 must yield distinct normalized coords"
    );

    let cached = fresh_face(INTER_VAR, 14.0, &[]);
    let steps: &[(&[u8], &AsciiShapePlan, usize)] = &[
        (b"var 01 => alpha", &plan_400, 1),
        (b"var 02 => beta", &plan_400, 0),
        (b"var 03 => gamma", &plan_700, 1),
        (b"var 04 => delta", &plan_700, 0),
        (b"var 05 => epsilon", &plan_400, 1),
    ];
    for &(line, plan, expected_builds) in steps {
        let want = adv_bits(fresh_face(INTER_VAR, 14.0, &[]).shape_ltr_advances(line, plan, None));
        let _ = take_fallback_plan_builds();
        let got = adv_bits(cached.shape_ltr_advances(line, plan, None));
        assert_eq!(take_fallback_plan_builds(), expected_builds, "line {line:?}");
        assert_eq!(got, want, "parity mismatch for line {line:?}");
    }

    let gamma_400 =
        adv_bits(fresh_face(INTER_VAR, 14.0, &[]).shape_ltr_advances(b"var 03 => gamma", &plan_400, None));
    let gamma_700 =
        adv_bits(fresh_face(INTER_VAR, 14.0, &[]).shape_ltr_advances(b"var 03 => gamma", &plan_700, None));
    assert_ne!(gamma_400, gamma_700, "bold instance should produce distinct advances");

    let stored_coords = cached
        .shape_plan
        .borrow()
        .as_ref()
        .map(|entry| entry.instance.coords().to_vec());
    assert_eq!(stored_coords.as_deref(), Some(plan_400.table.normalized_coords()));
}

#[test]
fn explicit_features_and_reentrant_plan_borrow_match_fresh() {
    let feats = [Feature {
        tag: Tag::new(*b"tnum"),
        value: 1,
        start: 0,
        end: usize::MAX,
    }];
    let plan = build_plan(INTER, 14.0, &[], &feats);
    let cached = fresh_face(INTER, 14.0, &feats);

    let want_a = adv_bits(fresh_face(INTER, 14.0, &feats).shape_ltr_advances(b"12345 -> 67890", &plan, None));
    let want_b = adv_bits(fresh_face(INTER, 14.0, &feats).shape_ltr_advances(b"09876 -> 54321", &plan, None));
    let want_c = adv_bits(fresh_face(INTER, 14.0, &feats).shape_ltr_advances(b"55555 -> 11111", &plan, None));
    let want_d = adv_bits(fresh_face(INTER, 14.0, &feats).shape_ltr_advances(b"66666 -> 22222", &plan, None));

    let _ = take_fallback_plan_builds();
    assert_eq!(adv_bits(cached.shape_ltr_advances(b"12345 -> 67890", &plan, None)), want_a);
    assert_eq!(take_fallback_plan_builds(), 1);

    let _ = take_fallback_plan_builds();
    assert_eq!(adv_bits(cached.shape_ltr_advances(b"09876 -> 54321", &plan, None)), want_b);
    assert_eq!(take_fallback_plan_builds(), 0);

    // Holding a mutable borrow of `shape_plan` simulates re-entrancy and falls back without panic.
    let guard = cached.shape_plan.borrow_mut();
    let _ = take_fallback_plan_builds();
    assert_eq!(adv_bits(cached.shape_ltr_advances(b"55555 -> 11111", &plan, None)), want_c);
    assert_eq!(take_fallback_plan_builds(), 0);
    drop(guard);

    let _ = take_fallback_plan_builds();
    assert_eq!(adv_bits(cached.shape_ltr_advances(b"66666 -> 22222", &plan, None)), want_d);
    assert_eq!(take_fallback_plan_builds(), 0);
}

#[test]
fn budget_and_fallback_shape_calls_remain_exact() {
    let plan = build_plan(INTER, 14.0, &[], &[]);
    let cached = fresh_face(INTER, 14.0, &[]);

    let _ = take_fallback_plan_builds();
    let _ = take_fallback_shape_calls();
    let mut budget = 0_usize;
    assert!(cached.shape_ltr_advances(b"b1 => a", &plan, Some(&mut budget)).is_none());
    assert_eq!(budget, 0);
    assert_eq!(take_fallback_shape_calls(), 0);
    assert_eq!(take_fallback_plan_builds(), 0);

    let mut budget = 2_usize;
    assert!(cached.shape_ltr_advances(b"b1 => a", &plan, Some(&mut budget)).is_some());
    assert_eq!(budget, 1);
    assert_eq!(take_fallback_shape_calls(), 1);
    assert_eq!(take_fallback_plan_builds(), 1);

    // Cache hits still consume caller budget for deterministic selection queries.
    assert!(cached.shape_ltr_advances(b"b1 => a", &plan, Some(&mut budget)).is_some());
    assert_eq!(budget, 0);
    assert_eq!(take_fallback_shape_calls(), 0);
    assert_eq!(take_fallback_plan_builds(), 0);

    assert!(cached.shape_ltr_advances(b"b1 => a", &plan, Some(&mut budget)).is_none());
    assert_eq!(budget, 0);
    assert_eq!(take_fallback_shape_calls(), 0);
    assert_eq!(take_fallback_plan_builds(), 0);

    let mut budget = 2_usize;
    assert!(cached.shape_ltr_advances(b"", &plan, Some(&mut budget)).is_none());
    assert_eq!(budget, 2);
    assert_eq!(take_fallback_shape_calls(), 0);
    assert_eq!(take_fallback_plan_builds(), 0);

    assert!(cached.shape_ltr_advances(b"b2 => b", &plan, Some(&mut budget)).is_some());
    assert_eq!(budget, 1);
    assert_eq!(take_fallback_shape_calls(), 1);
    assert_eq!(take_fallback_plan_builds(), 0);

    assert!(cached.shape_ltr_advances(b"b3 => c", &plan, Some(&mut budget)).is_some());
    assert_eq!(budget, 0);
    assert_eq!(take_fallback_shape_calls(), 1);
    assert_eq!(take_fallback_plan_builds(), 0);
}
