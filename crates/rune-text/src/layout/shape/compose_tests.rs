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
    let feats_a = arena.intern_features(vec![Feature::new(*b"tnum", 1)]);
    let feats_b = arena.intern_features(vec![Feature::new(*b"ss01", 1), Feature::new(*b"liga", 0)]);
    let vars_a = arena.intern_variations(vec![Variation::new(*b"opsz", 18.0)]);
    let vars_b = arena.intern_variations(vec![Variation::new(*b"wght", 650.0)]);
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
    let f1 = arena.intern_features(vec![Feature::new(*b"kern", 1)]);
    let f2 = arena.intern_features(vec![Feature::new(*b"liga", 1), Feature::new(*b"clig", 1)]);
    let v1 = arena.intern_variations(vec![Variation::new(*b"opsz", 14.0)]);
    let v2 = arena.intern_variations(vec![Variation::new(*b"opsz", 24.0)]);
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
        let fe = arena.intern_features(vec![Feature::new(*b"tnum", 1); 4]);
        let va = arena.intern_variations(vec![Variation::new(*b"opsz", 14.0 + i as f32); 2]);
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
