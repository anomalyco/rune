//! Unit tests for `SpanArena` and `ComposeScratch` reuse and bounded clearing.

use super::*;
use crate::fonts::collection::FamilyId;
use crate::layout::shape_styles::{DIRTY_ARENA, DIRTY_CUTS};

fn assert_spans_eq(got: &[SpanInput<'_>], expected: &[SpanInput<'_>]) {
    assert_eq!(got.len(), expected.len(), "span count mismatch");
    for (i, (a, b)) in got.iter().zip(expected.iter()).enumerate() {
        assert_eq!(a.range, b.range, "range mismatch at {i}");
        assert!(same_span_fields(a, b), "fields mismatch at {i}: {a:?} != {b:?}");
    }
}

#[test]
fn compose_with_scratch_matches_fresh_across_passes() {
    let mut arena = SpanArena::default();
    let mut scratch = ComposeScratch::default();
    let default_span = SpanInput::plain(FamilyStack::new(), 14.0);

    // Pass 1: overlapping spans, features, variations, family stack, and mid-char snap.
    let text1 = "hello café world!";
    let fam = arena.intern_families(FamilyStack::from_slice(&[FamilyId::new(3)]));
    let feats_a = arena.intern_features(InlineFeatures::from_slice(&[Feature::new(*b"tnum", 1)]));
    let feats_b = arena.intern_features(InlineFeatures::from_slice(&[
        Feature::new(*b"ss01", 1),
        Feature::new(*b"liga", 0),
    ]));
    let vars_a = arena.intern_variations(ResolvedVariations::One([Variation::new(*b"opsz", 18.0)]));
    let vars_b = arena.intern_variations(ResolvedVariations::One([Variation::new(*b"wght", 650.0)]));
    arena.push(0..12, Prop::SpanId(1));
    arena.push(2..15, Prop::Weight(FontWeight::new(700.0)));
    arena.push(4..10, Prop::Families(fam));
    arena.push(0..8, Prop::Features(feats_a));
    arena.push(6..14, Prop::Features(feats_b));
    arena.push(3..11, Prop::Variations(vars_a));
    arena.push(9..17, Prop::Variations(vars_b));
    arena.push(10..15, Prop::LetterSpacing(0.5));
    let got1 = arena.compose_with_scratch(&mut scratch, text1, &default_span);
    let exp1 = arena.compose(text1, &default_span);
    assert!(!got1.is_empty());
    assert_spans_eq(&got1, &exp1);
    drop(got1);
    drop(exp1);

    // Pass 2: smaller pass reuses existing capacity without leaking pass-1 entries.
    let cuts_cap = scratch.cuts.capacity();
    let events_cap = scratch.events.capacity();
    assert!(cuts_cap > 0 && events_cap > 0);
    arena.clear();
    arena.push(1..4, Prop::FontStyle(FontStyle::Italic));
    let got2 = arena.compose_with_scratch(&mut scratch, "short", &default_span);
    let exp2 = arena.compose("short", &default_span);
    assert_eq!(got2.len(), 1);
    assert_eq!(got2[0].range, 1..4);
    assert_spans_eq(&got2, &exp2);
    assert_eq!(scratch.cuts.capacity(), cuts_cap);
    assert_eq!(scratch.events.capacity(), events_cap);
    drop(got2);
    drop(exp2);

    // Pass 3: overlapping nested retry overrides with later-push-wins precedence, plus empty.
    arena.clear();
    let f1 = arena.intern_features(InlineFeatures::from_slice(&[Feature::new(*b"kern", 1)]));
    let f2 = arena.intern_features(InlineFeatures::from_slice(&[
        Feature::new(*b"liga", 1),
        Feature::new(*b"clig", 1),
    ]));
    let v1 = arena.intern_variations(ResolvedVariations::One([Variation::new(*b"opsz", 14.0)]));
    let v2 = arena.intern_variations(ResolvedVariations::One([Variation::new(*b"opsz", 24.0)]));
    arena.push(0..16, Prop::Features(f1));
    arena.push(0..16, Prop::Variations(v1));
    arena.push(4..12, Prop::Features(f2));
    arena.push(8..16, Prop::Variations(v2));
    arena.push(0..8, Prop::LineHeight(LineHeight::Absolute(20.0)));
    let got3 = arena.compose_with_scratch(&mut scratch, "0123456789abcdef", &default_span);
    let exp3 = arena.compose("0123456789abcdef", &default_span);
    assert_spans_eq(&got3, &exp3);
    drop(got3);
    drop(exp3);

    assert!(arena.compose_with_scratch(&mut scratch, "", &default_span).is_empty());
    assert!(scratch.cuts.is_empty() && scratch.events.is_empty() && scratch.active.is_empty());
    arena.clear();
    arena.push(100..120, Prop::SynthBold(true));
    assert!(arena.compose_with_scratch(&mut scratch, "abc", &default_span).is_empty());
}

#[test]
fn clear_bounded_drops_entries_and_shrinks_oversized_buffers() {
    const CAP: usize = 256;
    let mut arena = SpanArena::default();
    let mut scratch = ComposeScratch::default();
    let text = "a".repeat(400);
    for i in 0..320usize {
        let mut stack = FamilyStack::new();
        let count = if i == 0 { 10 } else { 1 };
        for k in 0..count {
            stack.push(FamilyId::new(k as u32 + 1));
        }
        let fi = arena.intern_families(stack);
        let fe = arena.intern_features(InlineFeatures::from_slice(&[Feature::new(*b"tnum", 1); 4]));
        let va = arena.intern_variations(ResolvedVariations::Many(vec![
            Variation::new(*b"opsz", 14.0 + i as f32);
            2
        ]));
        arena.push(0..(i + 1), Prop::Families(fi));
        arena.push(i..(i + 2), Prop::Features(fe));
        arena.push(i..(i + 3), Prop::Variations(va));
    }
    let default_span = SpanInput::plain(FamilyStack::new(), 14.0);
    let out = arena.compose_with_scratch(&mut scratch, &text, &default_span);
    assert!(!out.is_empty());
    drop(out);

    assert!(arena.families.capacity() > CAP);
    assert!(arena.features.capacity() > CAP);
    assert!(arena.variations.capacity() > CAP);
    assert!(arena.props.capacity() > CAP);
    assert!(scratch.cuts.capacity() > CAP);
    assert!(scratch.events.capacity() > CAP);
    // Passes with > 32 events use the per-property heap sweep instead of `scratch.active`;
    // reserve past CAP directly so `clear_bounded` is still verified to shrink it.
    assert_eq!(scratch.active.capacity(), 0);
    scratch.active.reserve(CAP + 64);
    assert!(scratch.active.capacity() > CAP);

    let arena_bytes_before = arena.heap_bytes();
    let scratch_bytes_before = scratch.heap_bytes();
    arena.clear_bounded(CAP);
    scratch.clear_bounded(CAP);

    assert!(arena.families.is_empty() && arena.families.capacity() <= CAP);
    assert!(arena.features.is_empty() && arena.features.capacity() <= CAP);
    assert!(arena.variations.is_empty() && arena.variations.capacity() <= CAP);
    assert!(arena.props.is_empty() && arena.props.capacity() <= CAP);
    assert!(scratch.cuts.is_empty() && scratch.cuts.capacity() <= CAP);
    assert!(scratch.events.is_empty() && scratch.events.capacity() <= CAP);
    assert!(scratch.active.is_empty() && scratch.active.capacity() <= CAP);
    assert!(arena.heap_bytes() < arena_bytes_before);
    assert!(scratch.heap_bytes() < scratch_bytes_before);

    let retained_props = arena.props.capacity();
    let retained_cuts = scratch.cuts.capacity();
    arena.clear_bounded(CAP);
    scratch.clear_bounded(CAP);
    assert_eq!(arena.props.capacity(), retained_props);
    assert_eq!(scratch.cuts.capacity(), retained_cuts);
}

#[test]
fn shape_scratch_dirty_arena_and_cuts_clear_bounded() {
    let mut s = ShapeScratch::default();
    s.arena.props.reserve(300);
    s.arena.push(0..4, Prop::SynthBold(true));
    s.compose.cuts.extend(0..300usize);
    for i in 0..300u64 {
        s.engine_boxes.push(EngineInlineBox {
            id: i,
            kind: InlineBoxKind::InFlow,
            index: i as usize,
            width: 8.0,
            height: 8.0,
            baseline: None,
            vertical_align: VerticalAlign::BASELINE,
            keep_with_prev: false,
            keep_with_next: false,
            transparent_break: false,
        });
    }
    s.cuts.extend(0..300usize);
    s.dirty |= DIRTY_ARENA | DIRTY_CUTS;
    s.clear_for_reuse();
    assert_eq!(s.dirty, 0);
    assert!(s.arena.props.is_empty() && s.arena.props.capacity() <= 256);
    assert!(s.compose.cuts.is_empty() && s.compose.cuts.capacity() <= 256);
    assert!(s.engine_boxes.is_empty() && s.engine_boxes.capacity() <= 256);
    assert!(s.cuts.is_empty() && s.cuts.capacity() <= 256);
}

#[test]
fn inline_features_and_variations_avoid_inner_heap_and_spill_past_six() {
    let mut arena = SpanArena::default();
    arena.features.reserve(8);
    arena.variations.reserve(8);
    let feats_cap = arena.features.capacity();
    let vars_cap = arena.variations.capacity();
    let outer_bytes = arena.heap_bytes();

    let six = [
        Feature::new(*b"ss01", 1),
        Feature::new(*b"ss02", 1),
        Feature::new(*b"ss03", 1),
        Feature::new(*b"ss04", 1),
        Feature::new(*b"tnum", 1),
        Feature::new(*b"zero", 1),
    ];
    let i_empty = arena.intern_features(InlineFeatures::from_slice(&[]));
    let i_mono = arena.intern_features(InlineFeatures::from_slice(&LIGATURES_OFF));
    let i_code = arena.intern_features(InlineFeatures::from_slice_with_ligatures(
        &[Feature::new(*b"tnum", 1)],
        true,
    ));
    let i_dedup = arena.intern_features(InlineFeatures::from_slice_with_ligatures(
        &[Feature::new(*b"liga", 0), Feature::new(*b"tnum", 1)],
        true,
    ));
    let i_six = arena.intern_features(InlineFeatures::from_slice(&six));
    let i_ext_six = arena.intern_features(InlineFeatures::from_slice_with_ligatures(&six[..4], true));
    let v_empty = arena.intern_variations(ResolvedVariations::Empty);
    let v_one = arena.intern_variations(ResolvedVariations::One([Variation::new(*b"opsz", 14.0)]));

    assert_eq!(arena.features.capacity(), feats_cap);
    assert_eq!(arena.variations.capacity(), vars_cap);
    assert_eq!(arena.heap_bytes(), outer_bytes);
    assert!(matches!(arena.features[i_empty], InlineFeatures::Empty));
    assert!(matches!(arena.features[i_mono], InlineFeatures::Inline { len: 4, .. }));
    assert_eq!(arena.features[i_mono].as_slice(), LIGATURES_OFF.as_slice());
    assert_eq!(
        arena.features[i_code].as_slice(),
        [Feature::new(*b"liga", 1), Feature::new(*b"clig", 1), Feature::new(*b"tnum", 1)].as_slice(),
    );
    assert_eq!(
        arena.features[i_dedup].as_slice(),
        [Feature::new(*b"clig", 1), Feature::new(*b"liga", 0), Feature::new(*b"tnum", 1)].as_slice(),
    );
    assert!(matches!(arena.features[i_six], InlineFeatures::Inline { len: 6, .. }));
    assert_eq!(arena.features[i_six].as_slice(), six.as_slice());
    assert!(matches!(arena.features[i_ext_six], InlineFeatures::Inline { len: 6, .. }));
    assert!(arena.variations[v_empty].as_slice().is_empty());
    assert_eq!(arena.variations[v_one].as_slice(), [Variation::new(*b"opsz", 14.0)].as_slice());

    // Spilling past 6 features and past 1 variation accounts for inner Vec capacities.
    let extra = Feature::new(*b"cv01", 1);
    let mut spilled = InlineFeatures::from_slice(&six);
    spilled.push(extra);
    let spilled_inner = match &spilled {
        InlineFeatures::Heap(v) => vec_heap_bytes(v),
        other => panic!("expected Heap after 7th feature, got {other:?}"),
    };
    let mut expected_seven = six.to_vec();
    expected_seven.push(extra);
    assert_eq!(spilled.as_slice(), expected_seven.as_slice());
    assert!(matches!(InlineFeatures::from_slice(&expected_seven), InlineFeatures::Heap(_)));
    assert!(matches!(
        InlineFeatures::from_slice_with_ligatures(&six[..5], true),
        InlineFeatures::Heap(_),
    ));

    let i_spilled = arena.intern_features(spilled);
    let many_vars = vec![Variation::new(*b"opsz", 14.0), Variation::new(*b"wght", 600.0)];
    let many_inner = vec_heap_bytes(&many_vars);
    let v_many = arena.intern_variations(ResolvedVariations::Many(many_vars));
    assert_eq!(arena.features.capacity(), feats_cap);
    assert_eq!(arena.variations.capacity(), vars_cap);
    assert_eq!(arena.heap_bytes(), outer_bytes + spilled_inner + many_inner);

    arena.push(0..4, Prop::Features(i_spilled));
    arena.push(0..4, Prop::Variations(v_many));
    let default_span = SpanInput::plain(FamilyStack::new(), 14.0);
    let out = arena.compose("test", &default_span);
    assert_eq!(out[0].features, expected_seven.as_slice());
    assert_eq!(out[0].variations.len(), 2);
    drop(out);

    let props_bytes = vec_heap_bytes(&arena.props);
    arena.clear();
    assert_eq!(arena.heap_bytes(), outer_bytes + props_bytes);
}

#[test]
fn resolve_default_features_borrows_and_inlines_without_alloc() {
    let feats = [Feature::new(*b"tnum", 1)];
    let ligated = [Feature::new(*b"liga", 1), Feature::new(*b"clig", 1), Feature::new(*b"tnum", 1)];
    let five = [
        Feature::new(*b"ss01", 1),
        Feature::new(*b"ss02", 1),
        Feature::new(*b"ss03", 1),
        Feature::new(*b"ss04", 1),
        Feature::new(*b"tnum", 1),
    ];

    let unligated = LIGATURES_OFF;
    let mono = resolve_default_features(true, false, false, &feats, None, None, &unligated, None);
    assert!(matches!(mono, ResolvedDefaultFeatures::Borrowed(_)));
    assert_eq!(mono.as_slice().as_ptr(), unligated.as_ptr());
    assert_eq!(mono.into_boxed_slice().as_ref(), unligated.as_slice());

    let lig = resolve_default_features(false, true, true, &feats, None, Some(&ligated), &LIGATURES_OFF, None);
    assert!(matches!(lig, ResolvedDefaultFeatures::Borrowed(_)));
    assert_eq!(lig.as_slice().as_ptr(), ligated.as_ptr());

    let explicit = resolve_default_features(false, false, true, &feats, None, None, &LIGATURES_OFF, None);
    assert!(matches!(explicit, ResolvedDefaultFeatures::Borrowed(_)));
    assert_eq!(explicit.as_slice().as_ptr(), feats.as_ptr());

    let empty = resolve_default_features(false, false, false, &feats, None, None, &LIGATURES_OFF, None);
    assert!(matches!(empty, ResolvedDefaultFeatures::Empty));
    assert!(empty.into_boxed_slice().is_empty());

    let inline = resolve_default_features(false, true, true, &feats, None, None, &LIGATURES_OFF, None);
    assert!(matches!(inline, ResolvedDefaultFeatures::Inline { len: 3, .. }));
    assert_eq!(inline.as_slice(), ligated.as_slice());
    assert_eq!(inline.into_boxed_slice().as_ref(), ligated.as_slice());

    let spilled = resolve_default_features(false, true, true, &five, None, None, &LIGATURES_OFF, None);
    assert!(matches!(spilled, ResolvedDefaultFeatures::Heap(_)));
    assert_eq!(spilled.as_slice().len(), 7);
    assert_eq!(&spilled.as_slice()[..2], LIGATURES_ON.as_slice());
    assert_eq!(&spilled.as_slice()[2..], five.as_slice());

    let defaults = [(*b"ss01", 1)];
    let fam_inline = resolve_default_features(false, true, false, &[], None, None, &LIGATURES_OFF, Some(&defaults));
    assert!(matches!(fam_inline, ResolvedDefaultFeatures::Inline { len: 3, .. }));
    assert_eq!(
        fam_inline.as_slice(),
        [Feature::new(*b"liga", 1), Feature::new(*b"clig", 1), Feature::new(*b"ss01", 1)].as_slice(),
    );

    let both_lig = [(*b"liga", 1), (*b"clig", 1)];
    let fam_reuse = resolve_default_features(false, true, false, &[], None, None, &LIGATURES_OFF, Some(&both_lig));
    assert!(matches!(fam_reuse, ResolvedDefaultFeatures::Heap(_)));
    assert_eq!(fam_reuse.as_slice(), LIGATURES_ON.as_slice());
}

#[test]
fn family_stack_shared_eq_hash_cow_and_size() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::sync::Arc;

    fn hash_of(s: &FamilyStack) -> u64 {
        let mut h = DefaultHasher::new();
        s.hash(&mut h);
        h.finish()
    }

    assert!(std::mem::size_of::<FamilyStack>() <= 40);

    let small_ids: Vec<FamilyId> = (1..=3).map(FamilyId::new).collect();
    let mut inline = FamilyStack::from_slice(&small_ids);
    inline.set_explicit_len(2);
    let heap_small = FamilyStack::Heap { items: small_ids.clone(), explicit_len: 2 };
    let shared_small = FamilyStack::Shared { items: Arc::from(small_ids), explicit_len: 2 };
    assert_eq!(inline, heap_small);
    assert_eq!(heap_small, shared_small);
    assert_eq!(inline, shared_small);
    assert_eq!(hash_of(&inline), hash_of(&heap_small));
    assert_eq!(hash_of(&heap_small), hash_of(&shared_small));
    assert!(matches!(inline.clone().into_shared(), FamilyStack::Inline { .. }));

    let mut diff_explicit = inline.clone();
    diff_explicit.set_explicit_len(3);
    assert_ne!(shared_small, diff_explicit);

    let big_ids: Vec<FamilyId> = (1..=10).map(FamilyId::new).collect();
    let mut heap_big = FamilyStack::from_slice(&big_ids);
    heap_big.set_explicit_len(4);
    let shared_big = heap_big.clone().into_shared();
    assert!(matches!(shared_big, FamilyStack::Shared { .. }));
    assert_eq!(heap_big, shared_big);
    assert_eq!(hash_of(&heap_big), hash_of(&shared_big));

    let shared_clone = shared_big.clone();
    assert_eq!(shared_clone.as_slice().as_ptr(), shared_big.as_slice().as_ptr());

    let mut cow = shared_big.clone();
    cow.push(FamilyId::new(99));
    assert!(matches!(cow, FamilyStack::Heap { .. }));
    assert_eq!(cow.len(), 11);
    assert_eq!(cow.explicit_len(), 4);
    assert_eq!(shared_clone.len(), 10);

    let mut cow_all = FamilyStack::from_slice(&big_ids).into_shared();
    cow_all.push(FamilyId::new(100));
    assert_eq!(cow_all.explicit_len(), 11);

    let mut arena = SpanArena::default();
    let empty_bytes = arena.heap_bytes();
    let _ = arena.intern_families(shared_big);
    assert!(arena.heap_bytes() >= empty_bytes + 10 * std::mem::size_of::<FamilyId>());
}

#[test]
fn compose_with_scratch_sorted_unsorted_and_shared_families_parity() {
    let make_shared = |base: u32, count: u32| {
        let ids: Vec<FamilyId> = (base..base + count).map(FamilyId::new).collect();
        FamilyStack::from_slice(&ids).into_shared()
    };
    let default_fam = make_shared(1, 10);
    let fam_a = make_shared(20, 9);
    let fam_b = make_shared(40, 11);
    let default_span = SpanInput::plain(default_fam.clone(), 14.0);
    let text = "0123456789abcdef";
    let mut scratch = ComposeScratch::default();

    // Sorted disjoint spans (`cuts_sorted && events_sorted`).
    let mut arena = SpanArena::default();
    let fa = arena.intern_families(fam_a.clone());
    arena.push(0..4, Prop::SpanId(1));
    arena.push(8..12, Prop::Families(fa));
    let out = arena.compose_with_scratch(&mut scratch, text, &default_span);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].range, 0..4);
    assert_eq!(out[0].families.as_slice().as_ptr(), default_fam.as_slice().as_ptr());
    assert_eq!(out[1].range, 8..12);
    assert_eq!(out[1].families.as_slice().as_ptr(), fam_a.as_slice().as_ptr());

    // Same-start multi-prop spans (`!cuts_sorted && events_sorted`) + overlapping override.
    drop(out);
    arena.clear();
    let fa = arena.intern_families(fam_a.clone());
    let fb = arena.intern_families(fam_b.clone());
    arena.push(2..10, Prop::Families(fa));
    arena.push(2..10, Prop::Weight(FontWeight::new(700.0)));
    arena.push(6..14, Prop::Families(fb));
    let out = arena.compose_with_scratch(&mut scratch, text, &default_span);
    assert_eq!(out.len(), 3);
    assert_eq!(out[0].range, 2..6);
    assert_eq!(out[0].families.as_slice().as_ptr(), fam_a.as_slice().as_ptr());
    assert_eq!(out[1].range, 6..10);
    assert_eq!(out[1].families.as_slice().as_ptr(), fam_b.as_slice().as_ptr());
    assert_eq!(out[1].weight, FontWeight::new(700.0));
    assert_eq!(out[2].range, 10..14);
    assert_eq!(out[2].families.as_slice().as_ptr(), fam_b.as_slice().as_ptr());

    // Unsorted overlapping props (`!cuts_sorted && !events_sorted`), verifying later-push wins.
    drop(out);
    arena.clear();
    let fa = arena.intern_families(fam_a.clone());
    let fb = arena.intern_families(fam_b.clone());
    arena.push(10..16, Prop::Families(fa));
    arena.push(0..12, Prop::Families(fb));
    arena.push(4..14, Prop::SpanId(9));
    let out = arena.compose_with_scratch(&mut scratch, text, &default_span);
    assert_eq!(out.len(), 4);
    assert_eq!((out[0].range.clone(), out[0].span_id), (0..4, 0));
    assert_eq!(out[0].families.as_slice().as_ptr(), fam_b.as_slice().as_ptr());
    assert_eq!((out[1].range.clone(), out[1].span_id), (4..12, 9));
    assert_eq!(out[1].families.as_slice().as_ptr(), fam_b.as_slice().as_ptr());
    assert_eq!((out[2].range.clone(), out[2].span_id), (12..14, 9));
    assert_eq!(out[2].families.as_slice().as_ptr(), fam_a.as_slice().as_ptr());
    assert_eq!((out[3].range.clone(), out[3].span_id), (14..16, 0));
    assert_eq!(out[3].families.as_slice().as_ptr(), fam_a.as_slice().as_ptr());
}

#[test]
fn layout_has_notdef_fast_false_and_hidden_size() {
    use crate::engine::{AnalysisMode, BaseDirection, BreakParams, EngineScratch, LineBreakConfig};
    use crate::fonts::blob::FontBlob;
    use crate::layout::shape_styles::layout_has_notdef;

    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
    let mut col = FontCollection::new();
    col.register_fonts(FontBlob::from_static(INTER), None);
    let inter = col.family_id("Inter").expect("Inter registered");
    let mut eng = EngineScratch::new();
    let params = BreakParams::default();

    let clean_span = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    let clean = eng.shape_paragraph(
        "hello",
        &clean_span,
        &[],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        &col,
    );
    assert!(!clean.has_notdef);
    assert!(!layout_has_notdef(&eng.break_paragraph(clean, &params)));

    let visible = eng.shape_paragraph(
        "\u{6F22}",
        &clean_span,
        &[],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        &col,
    );
    assert!(visible.has_notdef);
    assert!(layout_has_notdef(&eng.break_paragraph(visible, &params)));

    let hidden_span = SpanInput::plain(FamilyStack::from_slice(&[inter]), HIDDEN_SIZE);
    let hidden = eng.shape_paragraph(
        "\u{6F22}",
        &hidden_span,
        &[],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        &col,
    );
    assert!(hidden.has_notdef);
    assert!(!layout_has_notdef(&eng.break_paragraph(hidden, &params)));
}

#[test]
fn compose_with_scratch_dedups_consecutive_cuts_and_coalesces_shared_families() {
    let ids: Vec<FamilyId> = (1..=10).map(FamilyId::new).collect();
    let shared_fam = FamilyStack::from_slice(&ids).into_shared();
    let default_span = SpanInput::plain(FamilyStack::new(), 14.0);
    let text = "0123456789abcdef";
    let mut scratch = ComposeScratch::default();

    // Repeated `(s, e)` properties across adjacent and gapped disjoint spans stay sorted/unique.
    let mut arena = SpanArena::default();
    for range in [2..6, 6..10, 12..16] {
        arena.push(range.clone(), Prop::SpanId(range.start as u32));
        arena.push(range.clone(), Prop::FontSize(12.0));
        arena.push(range.clone(), Prop::Weight(FontWeight::new(600.0)));
        arena.push(range, Prop::LineHeight(LineHeight::Absolute(20.0)));
    }
    let got = arena.compose_with_scratch(&mut scratch, text, &default_span);
    assert_spans_eq(&got, &arena.compose(text, &default_span));
    assert!(scratch.cuts.is_empty(), "disjoint groups skip cuts");

    // Empty span between identical `(s, e)` ranges still bypasses cuts cleanly.
    drop(got);
    arena.clear();
    arena.push(2..6, Prop::SpanId(1));
    arena.push(6..6, Prop::SpanId(99));
    arena.push(2..6, Prop::FontSize(11.0));
    let got = arena.compose_with_scratch(&mut scratch, text, &default_span);
    assert_spans_eq(&got, &arena.compose(text, &default_span));
    assert!(scratch.cuts.is_empty(), "identical group skips cuts");

    // Adjacent spans sharing identical resolved fields coalesce and preserve the shared slice ptr.
    drop(got);
    arena.clear();
    let fa = arena.intern_families(shared_fam.clone());
    arena.push(0..4, Prop::Families(fa));
    arena.push(0..4, Prop::SpanId(5));
    arena.push(4..8, Prop::Families(fa));
    arena.push(4..8, Prop::SpanId(5));
    let got = arena.compose_with_scratch(&mut scratch, text, &default_span);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].range, 0..8);
    assert_eq!(got[0].families.as_slice().as_ptr(), shared_fam.as_slice().as_ptr());

    // Out-of-order overlapping spans with duplicate `(s, e)` match fresh compose.
    drop(got);
    arena.clear();
    arena.push(10..14, Prop::SpanId(1));
    arena.push(10..14, Prop::FontSize(10.0));
    arena.push(2..8, Prop::SpanId(2));
    arena.push(2..8, Prop::Weight(FontWeight::new(700.0)));
    arena.push(4..12, Prop::LetterSpacing(0.5));
    let got = arena.compose_with_scratch(&mut scratch, text, &default_span);
    assert_spans_eq(&got, &arena.compose(text, &default_span));
    assert_eq!(scratch.cuts, [0, 2, 4, 8, 10, 12, 14, 16]);
}

#[test]
fn compose_disjoint_unsorted_and_stack_tiers_match_full_sweep() {
    fn compose_via_sweep<'a>(
        arena: &'a SpanArena,
        text: &str,
        default_span: &SpanInput<'a>,
    ) -> Vec<SpanInput<'a>> {
        let len = text.len();
        let mut events: Vec<(usize, usize, usize)> = arena
            .props
            .iter()
            .enumerate()
            .filter_map(|(i, (r, _))| {
                let s = snap_boundary(text, r.start.min(len));
                let e = snap_boundary(text, r.end.min(len));
                (s < e).then_some((s, e, i))
            })
            .collect();
        if events.is_empty() {
            return Vec::new();
        }
        events.sort_unstable_by_key(|&(s, _, i)| (s, i));
        let mut cuts = vec![0, len];
        for &(s, e, _) in &events {
            cuts.push(s);
            cuts.push(e);
        }
        cuts.sort_unstable();
        cuts.dedup();
        let mut active = Vec::new();
        let mut sink = SpanSink::Vec(Vec::new());
        arena.emit_composed(&events, &cuts, &mut active, false, default_span, &mut sink);
        let SpanSink::Vec(v) = sink else { unreachable!() };
        v
    }

    let default_span = SpanInput::plain(FamilyStack::new(), 14.0);
    let mut scratch = ComposeScratch::default();

    // Unsorted identical-or-disjoint groups (e.g. `rest` pushed before `Code`) + tie-breaking.
    let text = "0123456789abcdefghijklmnopqrstuvwxyz";
    let mut arena = SpanArena::default();
    arena.push(10..14, Prop::Weight(FontWeight::new(600.0)));
    arena.push(20..24, Prop::FontStyle(FontStyle::Italic));
    arena.push(10..14, Prop::Weight(FontWeight::new(700.0)));
    arena.push(2..6, Prop::FontSize(12.0));
    arena.push(2..6, Prop::SpanId(3));
    arena.push(14..18, Prop::FontSize(12.0));
    let got = arena.compose_with_scratch(&mut scratch, text, &default_span);
    assert!(scratch.cuts.is_empty());
    assert_spans_eq(&got, &compose_via_sweep(&arena, text, &default_span));

    // Non-ASCII multi-byte UTF-8 with unsorted disjoint ranges and mid-char snapping.
    drop(got);
    arena.clear();
    let utf8 = "αβγδ café Ωψχ";
    arena.push(11..utf8.len(), Prop::Weight(FontWeight::new(600.0)));
    arena.push(1..5, Prop::FontStyle(FontStyle::Italic));
    arena.push(1..5, Prop::SpanId(2));
    let got = arena.compose_with_scratch(&mut scratch, utf8, &default_span);
    assert!(scratch.cuts.is_empty());
    assert_spans_eq(&got, &compose_via_sweep(&arena, utf8, &default_span));

    // Exercise all stack tiers: 0, 1, 4, 5, 12, 13, 17 for both disjoint and overlapping inputs.
    drop(got);
    let long = "a".repeat(128);
    for count in [0usize, 1, 4, 5, 12, 13, 17] {
        arena.clear();
        for k in (0..count).rev() {
            let a = k * 3;
            arena.push(a..a + 2, Prop::SpanId(k as u32 + 1));
            arena.push(a..a + 2, Prop::FontSize(10.0 + k as f32));
        }
        let got = arena.compose_with_scratch(&mut scratch, &long, &default_span);
        assert!(scratch.cuts.is_empty());
        assert_spans_eq(&got, &compose_via_sweep(&arena, &long, &default_span));
        drop(got);

        if count >= 2 {
            arena.push(1..(count * 3 - 1), Prop::LetterSpacing(0.25));
            let got = arena.compose_with_scratch(&mut scratch, &long, &default_span);
            assert!(!scratch.cuts.is_empty());
            assert_spans_eq(&got, &compose_via_sweep(&arena, &long, &default_span));
        }
    }
}
