//! Fast parity and TLS lifecycle tests for `FlowGeomScratch` and `TextFlow` range boxes.

#![forbid(unsafe_code)]

use std::rc::Rc;

use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};
use rune_core::tok::TextStyle;

use crate::{
    Alignment, ColumnLayout, CustomTextLayout, LineEnd, MeasuredLine, MeasuredText, TextColumns,
    TextDir, TextInput, TextLayout, TextSystem, VisualCluster,
};

use super::*;

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn assert_static<T: 'static>() {}

fn local_ts() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn bb_bits(bb: BoundingBox) -> [u32; 4] {
    [bb.x0.to_bits(), bb.y0.to_bits(), bb.x1.to_bits(), bb.y1.to_bits()]
}

fn pair_bits(v: &[(BoundingBox, f32)]) -> Vec<([u32; 4], u32)> {
    v.iter().map(|&(bb, base)| (bb_bits(bb), base.to_bits())).collect()
}

fn stats() -> Option<[(usize, usize); 5]> {
    FLOW_GEOM_SCRATCH.with(|cell| {
        cell.borrow().as_ref().map(|s| [
            (s.line_tops.len(), s.line_tops.capacity()),
            (s.line_indices.len(), s.line_indices.capacity()),
            (s.boxes.len(), s.boxes.capacity()),
            (s.waiting_boxes.len(), s.waiting_boxes.capacity()),
            (s.intervals.len(), s.intervals.capacity()),
        ])
    })
}

fn rest_epoch() -> u64 { FLOW_REST_EPOCH.with(Cell::get) }

fn assert_flow_parity(flow: TextFlow<'_>, ranges: &[(usize, usize)]) {
    for &(a, b) in ranges {
        for pill in [false, true] {
            let with_lines = flow.range_boxes_with_lines(a, b, pill);
            let want: Vec<_> = with_lines.iter().map(|&(bb, base, _)| (bb_bits(bb), base.to_bits())).collect();
            let got = pair_bits(&flow.range_boxes(a, b, pill));
            assert_eq!(got, want, "range_boxes parity {a}..{b} pill={pill}");
        }
        let inline_cold: Vec<_> = flow.inline_range_boxes(a, b).into_iter().map(bb_bits).collect();
        let inline_warm: Vec<_> = flow.inline_range_boxes(a, b).into_iter().map(bb_bits).collect();
        assert_eq!(inline_cold, inline_warm, "inline_range_boxes parity {a}..{b}");
    }
}

fn run_flow_geom_tests() {
    assert_static::<FlowGeomScratch>();
    run_thread_rest_hooks();
    assert!(stats().is_none());

    // Direct `clamp_paragraph_line_overlaps` parity between `(BoundingBox, f32, usize)` and `(BoundingBox, f32)`.
    let mut triples = vec![
        (BoundingBox::new(0.0, 0.0, 40.0, 18.0), 12.0, 0usize),
        (BoundingBox::new(45.0, 1.0, 80.0, 19.0), 12.0, 0usize),
        (BoundingBox::new(0.0, 14.0, 50.0, 32.0), 26.0, 1usize),
        (BoundingBox::new(0.0, 29.0, 60.0, 46.0), 40.0, 2usize),
    ];
    let mut pairs: Vec<(BoundingBox, f32)> = triples.iter().map(|&(bb, b, _)| (bb, b)).collect();
    let indices: Vec<usize> = triples.iter().map(|&(_, _, li)| li).collect();
    let tops = [0.0, 0.0, 16.5, f64::NAN];
    clamp_paragraph_line_overlaps(&mut triples, &tops, &[]);
    clamp_paragraph_line_overlaps(&mut pairs, &tops, &indices);
    let want_triples: Vec<_> = triples.iter().map(|&(bb, b, _)| (bb_bits(bb), b.to_bits())).collect();
    assert_eq!(pair_bits(&pairs), want_triples);

    // `TextFlow::Custom` dispatches before touching TLS, even under active borrow contention.
    let custom = CustomTextLayout::new(
        MeasuredText {
            lines: vec![MeasuredLine {
                bytes: 0..4, end: LineEnd::EndOfText, top: 0.0, height: 20.0, baseline: 14.0,
                advance: 40.0, full_advance: 40.0,
                clusters: vec![VisualCluster { bytes: 0..4, x: 0.0..40.0 }],
                carets: Vec::new(),
            }],
        },
        1.5,
    );
    let cflow = TextFlow::Custom(&custom);
    let c_lines = cflow.range_boxes_with_lines(0, 4, false);
    assert_eq!(pair_bits(&cflow.range_boxes(0, 4, false)), c_lines.iter().map(|&(bb, b, _)| (bb_bits(bb), b.to_bits())).collect::<Vec<_>>());
    assert_eq!(cflow.inline_range_boxes(0, 4).len(), 1);
    assert!(stats().is_none(), "Custom must never touch FlowGeomScratch");
    FLOW_GEOM_SCRATCH.with(|cell| {
        let _held = cell.borrow_mut();
        assert_eq!(cflow.range_boxes(0, 4, true).len(), 1);
        assert_eq!(cflow.inline_range_boxes(0, 4).len(), 1);
    });

    // Parity across Single, Columns, tight-leading multi-paragraph, and waiting paragraphs.
    let mut ts = local_ts();
    let prose = "Alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi.";
    let bp = ts.layout_rich(prose, &[], TextStyle::new(14.0, 400.0).lh(20.0), 1.5, Some(180.0));
    assert_flow_parity(TextFlow::Single(&bp), &[(0, 0), (8, 4), (0, 5), (6, 40), (0, prose.len())]);
    let cl = ColumnLayout::build(Rc::clone(&bp), TextColumns::new(2, 16.0), 1.0, Some(300.0), None);
    assert_flow_parity(TextFlow::Columns(&cl), &[(0, 0), (10, 2), (0, prose.len())]);

    let tight_doc = "First overlapping line\n\nSecond overlapping line\nThird line here";
    let tight_spec = TextInput {
        by_paragraph: true, dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(tight_doc, &[], TextStyle::new(16.0, 400.0).lh(12.0))
    };
    let TextLayout::Paragraphs(tight_pl) = ts.layout_text_owned(&tight_spec, true, 1.0, Some(160.0), Alignment::Start, None) else {
        panic!("expected ParagraphLayout");
    };
    assert_flow_parity(TextFlow::Paragraphs(&tight_pl), &[(0, 0), (5, 2), (0, 23), (10, 48), (0, tight_doc.len())]);

    let mut waiting_doc = String::new();
    for i in 0..80usize {
        if i > 0 { waiting_doc.push('\n'); }
        waiting_doc.push_str(&format!("line {i:02} sample text"));
    }
    let wait_spec = TextInput {
        by_paragraph: true, dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(&waiting_doc, &[], TextStyle::new(14.0, 400.0).lh(18.0))
    };
    let TextLayout::Paragraphs(wait_pl) = ts.layout_text_owned(&wait_spec, true, 1.0, Some(260.0), Alignment::Start, None) else {
        panic!("expected waiting ParagraphLayout");
    };
    assert!(wait_pl.waiting(), "expected waiting paragraphs in 80-line doc");
    assert_flow_parity(TextFlow::Paragraphs(&wait_pl), &[(0, waiting_doc.len()), (100, 600)]);
    let warm = stats().expect("scratch populated after paragraph queries");
    assert!(warm[0].1 > 0 && warm[1].1 > 0 && warm[2].1 > 0 && warm[3].1 > 0);
    assert!(warm.iter().all(|&(len, _)| len == 0));

    // Reserve above `MAX_VEC_CAP`, check park cap, trim cap (`64`), idempotence, and rest (`0 B`).
    with_flow_geom_scratch(|s| {
        s.line_tops.reserve(MAX_VEC_CAP + 64);
        s.line_indices.reserve(MAX_VEC_CAP + 64);
        s.boxes.reserve(MAX_VEC_CAP + 64);
        s.waiting_boxes.reserve(MAX_VEC_CAP + 64);
        s.intervals.reserve(MAX_VEC_CAP + 64);
    });
    let capped = stats().expect("capped scratch");
    assert!(capped.iter().all(|&(len, cap)| len == 0 && cap > TRIM_VEC_CAP && cap <= MAX_VEC_CAP));

    let ep = rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(rest_epoch(), ep.wrapping_add(1));
    let trimmed = stats().expect("trimmed stays parked");
    assert!(trimmed.iter().all(|&(len, cap)| len == 0 && cap > 0 && cap <= TRIM_VEC_CAP));
    run_thread_trim_hooks();
    assert_eq!(stats(), Some(trimmed));

    let ep = rest_epoch();
    run_thread_rest_hooks();
    assert_eq!(rest_epoch(), ep.wrapping_add(1));
    assert!(stats().is_none());

    // Empty invocation keeps slot `None`; in-flight trim/rest drops stale scratch.
    with_flow_geom_scratch(|s| assert!(s.line_tops.is_empty()));
    assert!(stats().is_none());
    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        with_flow_geom_scratch(|s| { s.line_tops.push(1.0); hook(); });
        assert!(stats().is_none());
    }

    // Re-entrancy isolates nested scratch and contention skips cleanly.
    with_flow_geom_scratch(|outer| {
        outer.line_tops.push(42.0);
        with_flow_geom_scratch(|inner| {
            assert!(inner.line_tops.is_empty());
            inner.line_tops.push(7.0);
        });
        assert_eq!(outer.line_tops, vec![42.0]);
    });
    FLOW_GEOM_SCRATCH.with(|cell| {
        let _held = cell.borrow_mut();
        with_flow_geom_scratch(|s| { s.line_tops.push(3.0); });
    });

    #[cfg(panic = "unwind")]
    {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        run_thread_rest_hooks();
        let res = catch_unwind(AssertUnwindSafe(|| {
            with_flow_geom_scratch(|s| {
                s.line_tops.push(1.0);
                panic!("flow geom scratch unwind");
            });
        }));
        assert!(res.is_err());
        assert!(stats().is_none(), "unwind must discard scratch");
    }
    run_thread_rest_hooks();
    assert!(stats().is_none());
}

#[test]
fn flow_geom_scratch_parity_and_lifecycle() {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(run_flow_geom_tests).join().expect("thread joined");
    #[cfg(target_arch = "wasm32")]
    run_flow_geom_tests();
}
