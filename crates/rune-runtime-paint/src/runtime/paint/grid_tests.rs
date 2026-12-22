use super::*;

fn sample_inst(x: f32) -> Instance {
    Instance {
        rect: [x, 1.0, 8.0, 16.0],
        radii: [0.0; 4],
        fill: [1.0, 1.0, 1.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: [0.0, 0.0, 200.0, 200.0],
        fade: [0; 4],
    }
}

fn make_drawn(instances: Vec<Instance>, pages: Vec<(u16, u32)>) -> DrawnRow {
    DrawnRow::new(
        1,
        0.0,
        [0.0, 200.0],
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        false,
        false,
        instances,
        pages,
        0,
    )
}

#[test]
fn drawn_row_reuses_buffers_across_invalidations_and_applies_2x_hysteresis() {
    let style = crate::TextStyle::new(14.0, 400.0);
    let row = GridRow::new("hello", Vec::new(), style);

    let mut initial_insts = Vec::with_capacity(16);
    initial_insts.extend((0..16).map(|i| sample_inst(i as f32)));
    let mut initial_pages = Vec::with_capacity(4);
    initial_pages.extend_from_slice(&[(0, 100), (1, 200)]);
    *row.drawn.borrow_mut() = Some(make_drawn(initial_insts, initial_pages));

    let (inst_ptr, inst_cap, pages_ptr, pages_cap) = {
        let d = row.drawn.borrow();
        let d = d.as_ref().unwrap();
        (
            d.instances.as_ptr(),
            d.instances.capacity(),
            d.pages.as_ptr(),
            d.pages.capacity(),
        )
    };
    assert_eq!((inst_cap, pages_cap), (16, 4));

    // Taking and clearing preserves both allocations and leaves the slot empty if uncacheable.
    let (prev_insts, mut prev_pages) = row.drawn.borrow_mut().take().unwrap().into_buffers();
    assert!(row.drawn.borrow().is_none());
    assert!(prev_insts.is_empty() && prev_pages.is_empty());
    assert_eq!(
        (prev_insts.as_ptr(), prev_insts.capacity()),
        (inst_ptr, inst_cap)
    );
    assert_eq!(
        (prev_pages.as_ptr(), prev_pages.capacity()),
        (pages_ptr, pages_cap)
    );

    // Within the 2x hysteresis window (16 <= 12 * 2, 4 <= max(1 * 2, 4)): both pointers stay put.
    let src_12: Vec<Instance> = (0..12).map(|i| sample_inst(100.0 + i as f32)).collect();
    prev_pages.push((2, 50));
    let (insts_12, pages_1) = refill_drawn_buffers(prev_insts, &src_12, prev_pages);
    assert_eq!(
        (insts_12.as_ptr(), insts_12.capacity(), insts_12.len()),
        (inst_ptr, 16, 12)
    );
    assert_eq!(insts_12[11].rect[0], 111.0);
    assert_eq!((pages_1.as_ptr(), pages_1.capacity()), (pages_ptr, 4));
    assert_eq!(pages_1, [(2, 50)]);

    // Exact 2x boundary (cap 16, len 8): still reused without shrinking.
    let (prev_insts, mut prev_pages) = make_drawn(insts_12, pages_1).into_buffers();
    let src_8: Vec<Instance> = (0..8).map(|i| sample_inst(i as f32)).collect();
    prev_pages.push((0, 10));
    let (insts_8, pages_8) = refill_drawn_buffers(prev_insts, &src_8, prev_pages);
    assert_eq!(
        (insts_8.as_ptr(), insts_8.capacity(), insts_8.len()),
        (inst_ptr, 16, 8)
    );
    assert_eq!((pages_8.as_ptr(), pages_8.capacity()), (pages_ptr, 4));

    // Strictly past 2x (cap 16, len 7): shrinks instances down to 7.
    let src_7: Vec<Instance> = (0..7).map(|i| sample_inst(200.0 + i as f32)).collect();
    let (insts_7, _) = refill_drawn_buffers(insts_8, &src_7, pages_8);
    assert_eq!((insts_7.len(), insts_7.capacity()), (7, 7));
    assert_eq!(insts_7[6].rect[0], 206.0);

    // Non-empty shrinks clamp at `DRAWN_MIN_RETAINED_CAP` to avoid 1-item churn.
    let src_1 = [sample_inst(42.0)];
    let mut big_pages = Vec::with_capacity(16);
    big_pages.push((3, 77));
    let (insts_1, pages_small) = refill_drawn_buffers(Vec::with_capacity(16), &src_1, big_pages);
    assert_eq!(
        (insts_1.len(), insts_1.capacity()),
        (1, DRAWN_MIN_RETAINED_CAP)
    );
    assert_eq!(insts_1[0].rect[0], 42.0);
    assert_eq!(
        (pages_small.len(), pages_small.capacity()),
        (1, DRAWN_MIN_RETAINED_CAP)
    );
    assert_eq!(pages_small, [(3, 77)]);

    // Emptied dense row drops all slack capacity back to 0.
    let (insts_empty, pages_empty) =
        refill_drawn_buffers(Vec::with_capacity(32), &[], Vec::with_capacity(16));
    assert_eq!((insts_empty.len(), insts_empty.capacity()), (0, 0));
    assert_eq!((pages_empty.len(), pages_empty.capacity()), (0, 0));
}

#[test]
fn laid_row_shares_rc_cells_and_reports_retained_bytes() {
    let empty_a = empty_laid_cells();
    let empty_b = empty_laid_cells();
    assert!(empty_a.is_empty());
    assert!(Rc::ptr_eq(&empty_a, &empty_b));

    let line = Rc::new(crate::text::BrokenParagraph::default());
    let laid_empty = LaidRow {
        scale: 1.0f32.to_bits(),
        width: 80.0f32.to_bits(),
        epoch: 1,
        flow: crate::el::Flow::Ltr,
        line: Rc::clone(&line),
        cells: empty_a,
    };
    assert_eq!(
        laid_empty.retained_vec_bytes(),
        std::mem::size_of::<LaidRow>()
    );

    let cells: Rc<[Rc<crate::text::BrokenParagraph>]> = Rc::from([
        Rc::new(crate::text::BrokenParagraph::default()),
        Rc::new(crate::text::BrokenParagraph::default()),
    ]);
    let laid_two = LaidRow {
        scale: 1.0f32.to_bits(),
        width: 80.0f32.to_bits(),
        epoch: 1,
        flow: crate::el::Flow::Ltr,
        line: Rc::clone(&line),
        cells: Rc::clone(&cells),
    };
    assert_eq!(
        laid_two.retained_vec_bytes(),
        std::mem::size_of::<LaidRow>()
            + 2 * std::mem::size_of::<Rc<crate::text::BrokenParagraph>>(),
    );
    let view = LaidRowRef {
        line,
        cells: Rc::clone(&laid_two.cells),
        cached: true,
    };
    assert!(view.cached);
    assert!(Rc::ptr_eq(&laid_two.cells, &view.cells));
}

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color { r, g, b, a }
}

fn assert_flat_invariants<T: Copy + PartialEq + std::fmt::Debug>(
    map: &crate::runtime::paint::content::text::glyphs::cold::FlatByteMap<T>,
    valid_count: usize,
) {
    use crate::runtime::paint::content::text::glyphs::cold::{FLAT_LINEAR_MAX, FlatByteMap};
    match map {
        FlatByteMap::Empty => assert_eq!(valid_count, 0),
        FlatByteMap::Inline { len, .. } => {
            assert!(valid_count > 0 && valid_count <= FLAT_LINEAR_MAX);
            assert_eq!(usize::from(*len), valid_count);
        }
        FlatByteMap::Sorted(entries) => {
            assert!(valid_count > FLAT_LINEAR_MAX);
            assert!(!entries.is_empty());
            for (i, &(a, b, v)) in entries.iter().enumerate() {
                assert!(a < b, "non-empty interval invariant violated at {i}: {a}..{b}");
                if i > 0 {
                    let (_, prev_b, prev_v) = entries[i - 1];
                    assert!(prev_b <= a, "sorted/disjoint invariant violated at {i}");
                    assert!(
                        !(prev_b == a && prev_v == v),
                        "adjacent equal-value intervals should coalesce at {i}"
                    );
                }
            }
        }
    }
}

#[test]
fn flat_byte_map_matches_brute_force_last_and_first_wins() {
    use crate::runtime::paint::content::text::glyphs::cold::FlatByteMap;
    let mut seed = 0x51a7_c0de_1234_9876u64;
    for &n in &[0usize, 1, 2, 7, 8, 9, 10, 16, 32, 64] {
        for _trial in 0..40 {
            let max_x = 1 + (next_u64(&mut seed) as usize % 64);
            let vals = 1 + (next_u64(&mut seed) as u32 % 5);
            let mut items = Vec::with_capacity(n);
            let mut valid = 0usize;
            for _ in 0..n {
                let a = next_u64(&mut seed) as usize % max_x;
                let b = next_u64(&mut seed) as usize % max_x;
                let v = next_u64(&mut seed) as u32 % vals;
                if a < b {
                    valid += 1;
                }
                items.push((a, b, v));
            }
            let last_map = FlatByteMap::from_last_wins(items.iter().copied());
            let first_map = FlatByteMap::from_first_wins(items.iter().copied());
            assert_flat_invariants(&last_map, valid);
            assert_flat_invariants(&first_map, valid);
            for q in 0..=max_x {
                let want_last = items
                    .iter()
                    .rev()
                    .find_map(|&(a, b, v)| (a..b).contains(&q).then_some(v));
                let want_first = items
                    .iter()
                    .find_map(|&(a, b, v)| (a..b).contains(&q).then_some(v));
                assert_eq!(last_map.get(q), want_last, "last-wins mismatch at {q}");
                assert_eq!(first_map.get(q), want_first, "first-wins mismatch at {q}");
                assert_eq!(last_map.contains(q), want_last.is_some());
            }
            assert_eq!(last_map.get(usize::MAX), None);
            assert_eq!(first_map.get(usize::MAX), None);
        }
    }
}

#[test]
fn flat_byte_map_edge_cases_and_coalescing() {
    use crate::runtime::paint::content::text::glyphs::cold::FlatByteMap;

    // Only empty/inverted ranges -> Empty.
    let empty = FlatByteMap::from_last_wins([(0, 0, 1u8), (5, 5, 2), (9, 3, 3)]);
    assert!(matches!(empty, FlatByteMap::Empty));
    assert_eq!(empty.get(0), None);
    assert_eq!(empty.get(5), None);

    // Filtered count <= 8 stays inline even when raw input count > 8.
    let mut sparse = Vec::new();
    for i in 0..12 {
        sparse.push((i, i, i));
    }
    sparse.push((2, 6, 99));
    sparse.push((4, 8, 77));
    let inline = FlatByteMap::from_last_wins(sparse.iter().copied());
    assert_flat_invariants(&inline, 2);
    assert!(matches!(inline, FlatByteMap::Inline { len: 2, .. }));
    assert_eq!(inline.get(3), Some(99));
    assert_eq!(inline.get(4), Some(77));
    assert_eq!(inline.get(8), None);

    // Sorted disjoint (> 8) with touching equal values coalesces into one entry.
    let touching: Vec<_> = (0..12).map(|i| (i * 4, (i + 1) * 4, 7u32)).collect();
    let coalesced = FlatByteMap::from_last_wins(touching);
    assert!(matches!(coalesced, FlatByteMap::Sorted(ref v) if v.as_slice() == [(0, 48, 7)]));
    assert_eq!(coalesced.get(0), Some(7));
    assert_eq!(coalesced.get(47), Some(7));
    assert_eq!(coalesced.get(48), None);

    // Nested intervals (12 deep): last-wins vs first-wins.
    let nested: Vec<_> = (0..12).map(|i| (i, 30 - i, i)).collect();
    let nl = FlatByteMap::from_last_wins(nested.iter().copied());
    let nf = FlatByteMap::from_first_wins(nested.iter().copied());
    assert_eq!(nl.get(0), Some(0));
    assert_eq!(nl.get(11), Some(11));
    assert_eq!(nl.get(18), Some(11));
    assert_eq!(nl.get(19), Some(10));
    assert_eq!(nf.get(15), Some(0));

    // Duplicate identical endpoints (12 entries).
    let dup: Vec<_> = (0..12).map(|i| (10, 20, i)).collect();
    assert_eq!(FlatByteMap::from_last_wins(dup.iter().copied()).get(15), Some(11));
    assert_eq!(FlatByteMap::from_first_wins(dup.iter().copied()).get(15), Some(0));

    // Near-usize::MAX endpoints do not overflow.
    let top = FlatByteMap::from_last_wins(
        (0..10).map(|i| (i * 2, i * 2 + 1, i)).chain([(usize::MAX - 2, usize::MAX, 42)]),
    );
    assert_eq!(top.get(usize::MAX - 2), Some(42));
    assert_eq!(top.get(usize::MAX - 1), Some(42));
    assert_eq!(top.get(usize::MAX), None);
}

#[test]
fn highlight_elision_and_span_attr_index_parity() {
    use crate::runtime::paint::build::snapshot::text::atoms::SpanAttrIndex;
    use crate::runtime::paint::content::text::field::byte_in_selected_ink_indexed;
    use crate::runtime::paint::content::text::glyphs::cold::{FlatByteMap, index_highlight_fg};

    let bg = rgba(0.2, 0.2, 0.2, 0.3);
    let mut highlights = Vec::new();
    for i in 0..12usize {
        let mut h = crate::text::TextHighlight::new(i * 3..i * 3 + 10, bg);
        if i % 3 != 0 {
            h = h.color(rgba(i as f32 / 12.0, 0.5, 0.25, 1.0));
        }
        highlights.push(h);
    }
    highlights.push(crate::text::TextHighlight::new(12..25, bg).color(rgba(1.0, 0.0, 0.0, 1.0)));
    highlights.push(crate::text::TextHighlight::new(20..20, bg).color(rgba(0.0, 1.0, 0.0, 1.0)));

    for elided in [None, Some(Elision::new(10, 30, 3))] {
        let idx = index_highlight_fg(&highlights, elided);
        for cbyte in 0..=60 {
            let want = highlights.iter().rev().find_map(|h| {
                let (a, b) = elided.map_or(
                    (h.start as usize, h.end as usize),
                    |e| e.mark(h.start as usize, h.end as usize, false),
                );
                (a..b).contains(&cbyte).then_some(h.fg).flatten()
            });
            assert_eq!(idx.get(cbyte), want, "highlight mismatch at {cbyte}, elided={elided:?}");
        }
    }

    // Sorted disjoint spans stay on the zero-allocation Disjoint fast path.
    let disjoint: Vec<crate::text::Span> = (0..12u32)
        .map(|i| crate::text::Span {
            start: i * 3,
            end: i * 3 + 3,
            color: (i % 2 == 0).then(|| rgba(i as f32 / 12.0, 0.1, 0.9, 1.0)),
            underline: (i % 3 == 0).then(|| rgba(0.0, 0.0, 0.0, 1.0)),
            ..crate::text::Span::default()
        })
        .collect();
    let d_idx = SpanAttrIndex::new(&disjoint);
    assert!(matches!(d_idx, SpanAttrIndex::Disjoint { .. }));
    assert!(d_idx.color_and_underline(0).1);
    assert!(!d_idx.color_and_underline(3).1);
    assert_eq!(d_idx.color_and_underline(36), (None, false));

    // Overlapping spans: layout-affecting underline override vs color-only non-override.
    let red = rgba(1.0, 0.0, 0.0, 1.0);
    let blue = rgba(0.0, 0.0, 1.0, 1.0);
    let ul = rgba(0.0, 0.0, 0.0, 1.0);
    let clear = rgba(0.0, 0.0, 0.0, 0.0);
    let mut mixed = vec![
        crate::text::Span { start: 0, end: 40, color: Some(red), underline: Some(ul), ..Default::default() },
        crate::text::Span { start: 5, end: 15, weight: Some(700.0), ..Default::default() },
        crate::text::Span { start: 18, end: 25, color: Some(blue), ..Default::default() },
        crate::text::Span { start: 28, end: 34, underline: Some(clear), ..Default::default() },
        crate::text::Span { start: 12, end: 12, color: Some(blue), ..Default::default() },
    ];
    for i in 0..8u32 {
        mixed.push(crate::text::Span {
            start: 40 + i,
            end: 44 + i,
            color: (i % 2 == 1).then_some(blue),
            underline: (i % 4 == 0).then_some(ul),
            ..Default::default()
        });
    }
    let m_idx = SpanAttrIndex::new(&mixed);
    for b in 0..=55u32 {
        let want_ul = mixed
            .iter()
            .rev()
            .find(|s| s.start <= b && b < s.end && s.affects_layout())
            .is_some_and(|s| s.underline.is_some_and(|c| c.a > 0.0));
        let want_c = mixed
            .iter()
            .rev()
            .find_map(|s| (s.start <= b && b < s.end).then_some(s.color).flatten());
        assert_eq!(m_idx.color_and_underline(b), (want_c, want_ul), "span mismatch at {b}");
    }

    // Secondary selection indexed helper merges primary and > 8 secondary ranges.
    let sec = FlatByteMap::from_last_wins((0..12).map(|i| (10 + i * 3, 12 + i * 3, ())));
    assert!(byte_in_selected_ink_indexed((1, 4), &sec, 2));
    assert!(!byte_in_selected_ink_indexed((1, 4), &sec, 4));
    assert!(byte_in_selected_ink_indexed((1, 4), &sec, 10));
    assert!(!byte_in_selected_ink_indexed((1, 4), &sec, 12));
}

#[test]
fn byte_deco_index_and_link_index_parity() {
    use crate::runtime::paint::build::snapshot::text::atoms::{
        ByteDecoIndex, LinkIndex, resolve_byte_deco,
    };
    use crate::text::{DecorationStyle, Link, TextDecoration};

    let mut spec = GridRow::new(
        "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ",
        Vec::new(),
        crate::TextStyle::new(14.0, 400.0),
    )
    .line;
    for i in 0..5u32 {
        spec.cold.double_underlines.push((i * 4, i * 4 + 6, None));
        spec.cold.strikes.push((i * 5, i * 5 + 8, None));
        spec.cold.double_strikes.push((i * 5 + 2, i * 5 + 6, None));
        spec.cold.overlines.push((i * 6, i * 6 + 4, None));
    }
    spec.cold.text_decorations = vec![
        TextDecoration::underline(2..20).dotted(),
        TextDecoration::underline(6..14).wavy().color(rgba(0.0, 0.0, 0.0, 0.0)),
        TextDecoration::underline(10..12).dashed(),
        TextDecoration::strikethrough(4..18).dotted(),
        TextDecoration::overline(0..15).double(),
        TextDecoration::overline(5..10).style(DecorationStyle::Wavy),
        TextDecoration::underline(15..25).solid(),
        TextDecoration::underline(22..35).wavy(),
        TextDecoration::underline(30..30).dashed(),
        TextDecoration::strikethrough(20..40).wavy(),
    ];
    let empty_fx = crate::runtime::selection::links::LinkFx(Vec::new());
    for elided in [None, Some(Elision::new(8, 24, 3))] {
        let idx = ByteDecoIndex::from_spec(&spec, elided);
        for span_ul in [false, true] {
            for b in 0..=52 {
                let want = resolve_byte_deco(&spec, elided, &empty_fx, true, b, span_ul);
                assert_eq!(idx.resolve(b, span_ul), want, "deco mismatch at {b}, ul={span_ul}");
            }
        }
    }

    // Grid-style `from_decorations` parity (text_decorations only, no elision).
    let mut grid_spec = GridRow::new("x".repeat(52), Vec::new(), crate::TextStyle::new(14.0, 400.0)).line;
    grid_spec.cold.text_decorations = spec.cold.text_decorations.clone();
    let grid_idx = ByteDecoIndex::from_decorations(&grid_spec.cold.text_decorations);
    for span_ul in [false, true] {
        for b in 0..=52 {
            let want = resolve_byte_deco(&grid_spec, None, &empty_fx, true, b, span_ul);
            assert_eq!(grid_idx.resolve(b, span_ul), want, "grid deco mismatch at {b}, ul={span_ul}");
        }
    }

    // First-wins link index with > 8 links, leading non-link role, empty range, and elision.
    spec.cold
        .links
        .push(Link::new(0..5, "btn").role("button").href("https://example.com/btn"));
    spec.cold
        .links
        .push(Link::new(40..40, "empty").href("https://example.com/empty"));
    for i in 0..10usize {
        spec.cold
            .links
            .push(Link::new(i * 3..i * 3 + 9, format!("l{i}")).href(format!("https://example.com/{i}")));
    }
    let fallback: std::sync::Arc<str> = std::sync::Arc::from("https://example.com/fallback");
    for elided in [None, Some(Elision::new(8, 24, 3))] {
        let link_idx = LinkIndex::from_spec(&spec, elided);
        for b in 0..=52 {
            let want = spec
                .cold
                .links
                .iter()
                .find_map(|l| {
                    let url = crate::runtime::selection::link_menu::link_url(&spec, l)?;
                    let (a, e) = elided.map_or(
                        (l.start as usize, l.end as usize),
                        |el| el.mark(l.start as usize, l.end as usize, true),
                    );
                    (a..e).contains(&b).then_some(url)
                })
                .or_else(|| Some(fallback.to_string()));
            assert_eq!(link_idx.get(b, Some(&fallback)).as_deref(), want.as_deref());
        }
        assert_eq!(link_idx.get(52, None), None);
    }
}
