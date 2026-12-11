use std::rc::Rc;

use parley::editing::{Cursor, Selection};
use parley::layout::Affinity;

use crate::{Ink, Layout, RichLayoutOptions, Span, SpanStyle, TextStyle, TextSystem};

const CELL: &str = "These words wrap at several different widths, including a long_unbroken_label and punctuation.";

fn assert_geometry(a: &Layout<Ink>, b: &Layout<Ink>, text: &str) {
    assert_eq!(a.len(), b.len());
    assert_eq!(a.width().to_bits(), b.width().to_bits());
    assert_eq!(a.full_width().to_bits(), b.full_width().to_bits());
    assert_eq!(a.height().to_bits(), b.height().to_bits());
    for (left, right) in a.lines().zip(b.lines()) {
        assert_eq!(left.text_range(), right.text_range());
        let metrics = |line: parley::Line<'_, Ink>| {
            let m = line.metrics();
            [m.baseline, m.advance, m.offset, m.inline_min_coord].map(f32::to_bits)
        };
        assert_eq!(metrics(left), metrics(right));
    }
    for start in [0, 6, 12] {
        let rects = |layout: &Layout<Ink>| {
            Selection::new(
                Cursor::from_byte_index(layout, start, Affinity::Downstream),
                Cursor::from_byte_index(layout, text.len() - 1, Affinity::Upstream),
            )
            .geometry(layout)
            .into_iter()
            .map(|(r, i)| {
                (
                    i,
                    [
                        r.x0.to_bits(),
                        r.y0.to_bits(),
                        r.x1.to_bits(),
                        r.y1.to_bits(),
                    ],
                )
            })
            .collect::<Vec<_>>()
        };
        let expected = rects(b);
        assert!(!expected.is_empty());
        assert_eq!(rects(a), expected);
    }
}

#[test]
fn intrinsic_pairs_match_fresh_breaks_and_lend_only_to_matching_scale() {
    let font = TextStyle::new(14.0, 400.0);
    let spans = [Span::new(0, 5).bold()];
    let styles = [SpanStyle::new(6, 11).letter_spacing(1.25)];
    for opts in [
        RichLayoutOptions::new(),
        RichLayoutOptions::new()
            .wrap_anywhere()
            .align(parley::Alignment::Center),
    ] {
        let mut ts = TextSystem::default();
        let mut cold = TextSystem::default();
        let layout = |ts: &mut TextSystem, scale, width| {
            ts.layout_rich_styled(CELL, &spans, &styles, font, scale, width, opts)
        };
        let widths =
            |ts: &mut TextSystem| ts.content_widths_styled(CELL, &spans, &styles, font, opts);
        let pair = widths(&mut ts);
        assert_eq!(
            pair.0.to_bits(),
            layout(&mut cold, 1.0, Some(0.0)).width().to_bits()
        );
        assert_eq!(
            pair.1.to_bits(),
            layout(&mut cold, 1.0, None).width().to_bits()
        );
        assert_eq!(widths(&mut ts), pair);
        assert_eq!((ts.shaped, ts.cached_layout_count()), (1, 0));

        let scaled = layout(&mut ts, 1.25, Some(119.25));
        assert_eq!(ts.shaped, 2);
        assert_geometry(&scaled, &layout(&mut cold, 1.25, Some(119.25)), CELL);
        let actual = layout(&mut ts, 1.0, Some(117.25));
        assert_eq!(ts.shaped, 2);
        assert!(ts.layout_id(&actual).is_some());
        assert_geometry(
            &actual,
            &layout(&mut TextSystem::default(), 1.0, Some(117.25)),
            CELL,
        );
        assert_eq!(widths(&mut ts), pair);
        assert_eq!(ts.shaped, 2);
    }
}

#[test]
fn widths_invalidate_for_style_spans_wrap_and_font_epoch() {
    let mut ts = TextSystem::default();
    let font = TextStyle::new(14.0, 400.0);
    let plain = ts.content_widths(CELL, &[], font);
    assert_eq!(ts.content_widths(CELL, &[], font), plain);
    assert_eq!(ts.shaped, 1);
    ts.content_widths(CELL, &[], font.tracking(1.0));
    ts.content_widths(CELL, &[Span::new(0, 5).bold()], font);
    ts.content_widths_with(CELL, &[], font, RichLayoutOptions::new().wrap_anywhere());
    let styled = ts.content_widths_styled(
        CELL,
        &[],
        &[SpanStyle::new(0, 5).letter_spacing(2.0)],
        font,
        RichLayoutOptions::new(),
    );
    assert!(styled.1 > plain.1);
    assert_eq!(ts.shaped, 5);
    ts.drop_shaped();
    assert_eq!(ts.content_widths(CELL, &[], font), plain);
    assert_eq!(ts.shaped, 6);
}

#[test]
fn resize_alternates_released_buffers_without_mutating_mounted_lines_or_selection() {
    let mut ts = TextSystem::default();
    let mut cold = TextSystem::default();
    let font = TextStyle::new(14.0, 400.0);
    let opts = RichLayoutOptions::new().wrap_anywhere();
    let layout = |ts: &mut TextSystem, w| ts.layout_rich_with(CELL, &[], font, 1.25, Some(w), opts);
    let mut mounted = layout(&mut ts, 172.0);
    let mut previous = None;
    let mut old_width = 172.0;
    for width in [171.0, 170.0, 169.0, 168.0, 167.0, 173.0, 174.0] {
        ts.end_commit();
        let id = ts.layout_id(&mounted);
        let next = layout(&mut ts, width);
        assert!(!Rc::ptr_eq(&mounted, &next));
        assert_eq!(ts.layout_id(&mounted), id);
        if let Some((ptr, stamp)) = previous {
            assert_eq!(Rc::as_ptr(&next), ptr);
            assert_ne!(ts.layout_id(&next), stamp);
        }
        cold.drop_shaped();
        assert_geometry(&next, &layout(&mut cold, width), CELL);
        cold.drop_shaped();
        assert_geometry(&mounted, &layout(&mut cold, old_width), CELL);
        assert_eq!((ts.shaped, ts.cached_layout_count()), (1, 2));
        previous = Some((Rc::as_ptr(&mounted), id));
        mounted = next;
        old_width = width;
    }
}

#[test]
fn resize_skips_an_alternate_that_another_node_still_holds() {
    let mut ts = TextSystem::default();
    let font = TextStyle::new(14.0, 400.0);
    let get = |ts: &mut TextSystem, w| ts.layout_rich(CELL, &[], font, 1.0, Some(w));
    let a = get(&mut ts, 130.0);
    let a_id = ts.layout_id(&a);
    ts.end_commit();
    let b = get(&mut ts, 140.0);
    ts.end_commit();
    let c = get(&mut ts, 150.0);
    assert!(!Rc::ptr_eq(&a, &c) && !Rc::ptr_eq(&b, &c));
    assert_eq!(ts.layout_id(&a), a_id);
    assert_geometry(&a, &get(&mut TextSystem::default(), 130.0), CELL);
    assert_eq!(ts.cached_layout_count(), 3);
}

#[test]
fn an_unheld_min_content_probe_moves_to_its_display_width_in_the_same_commit() {
    let mut ts = TextSystem::default();
    let font = TextStyle::new(14.0, 400.0);
    let min = ts.layout_rich(CELL, &[], font, 1.0, Some(0.0));
    let ptr = Rc::as_ptr(&min);
    let stamp = ts.layout_id(&min);
    drop(min);
    let visible = ts.layout_rich(CELL, &[], font, 1.0, Some(160.0));
    assert_eq!(Rc::as_ptr(&visible), ptr);
    assert_ne!(ts.layout_id(&visible), stamp);
    assert_eq!((ts.shaped, ts.cached_layout_count()), (1, 1));
    let reference = TextSystem::default().layout_rich(CELL, &[], font, 1.0, Some(160.0));
    assert_geometry(&visible, &reference, CELL);
}

#[test]
fn rest_drops_intrinsic_probes_even_when_the_display_map_does_not_shrink() {
    let mut ts = TextSystem::default();
    let font = TextStyle::new(14.0, 400.0);
    let mounted = ts.layout_rich("Still visible", &[], font, 1.0, None);
    let pair = ts.content_widths(CELL, &[], font);
    let capacity = ts.layouts.capacity();
    ts.end_commit();
    ts.rest();
    assert_eq!(ts.layouts.capacity(), capacity);
    assert_eq!(ts.cached_layout_count(), 1);
    assert!(Rc::ptr_eq(
        &mounted,
        &ts.layout_rich("Still visible", &[], font, 1.0, None)
    ));
    let before = ts.shaped;
    let _display = ts.layout_rich(CELL, &[], font, 1.0, Some(160.0));
    assert_eq!(ts.shaped, before + 1, "intrinsic layout was retained");
    assert_eq!(ts.content_widths(CELL, &[], font), pair);
    assert_eq!(ts.shaped, before + 2, "intrinsic width pair was retained");
}
