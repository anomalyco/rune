//! Tests for lazy width-change re-deferral of large already-shaped paragraph layouts (`#7351`).

#![forbid(unsafe_code)]

use std::rc::Rc;
use std::time::Duration;

use crate::Affinity;
use crate::layout::cache::{Entry, STALE_BYTES};

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

pub(super) fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, INTER_SEMI, PLEX], ("Inter", "IBM Plex Mono"))
}

pub(super) fn editor_input<'a>(
    content: &'a str,
    spans: &'a [Span],
    style: TextStyle,
) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, spans, style)
    }
}

pub(super) fn expect_pl(tl: TextLayout, label: &str) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(pl) => pl,
        _ => panic!("{label}: expected ParagraphLayout"),
    }
}

pub(super) fn build_doc(
    count: usize,
    sep: &str,
    make_line: impl Fn(usize) -> String,
) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            doc.push_str(sep);
        }
        let s = doc.len();
        doc.push_str(&make_line(i));
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

pub(super) fn settle_in_place(ts: &mut TextSystem, pl: &mut Rc<ParagraphLayout>, label: &str) {
    if pl.waiting() {
        let filled =
            ts.fill_paragraphs_in_place(pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(
            filled.is_some(),
            "{label}: fill_paragraphs_in_place must process waiting rows"
        );
        assert!(!pl.waiting(), "{label}: drain must settle all waiting rows");
    }
}

pub(super) fn glyph_bits(l: &BrokenParagraph) -> Vec<u32> {
    let mut out = Vec::new();
    for line in l.lines() {
        for item in line.items() {
            if let PositionedItem::GlyphRun(run) = item {
                out.extend(
                    run.positioned_glyphs()
                        .flat_map(|g| [g.id, g.x.to_bits(), g.y.to_bits()]),
                );
            }
        }
    }
    out
}

pub(super) fn assert_bb_eq(a: BoundingBox, b: BoundingBox, exact_y: bool, x_tol: f32, label: &str) {
    if x_tol == 0.0 {
        assert_eq!(a.x0.to_bits(), b.x0.to_bits(), "{label}: x0 {a:?} vs {b:?}");
        assert_eq!(a.x1.to_bits(), b.x1.to_bits(), "{label}: x1 {a:?} vs {b:?}");
    } else {
        assert!(
            (a.x0 - b.x0).abs() <= x_tol && (a.x1 - b.x1).abs() <= x_tol,
            "{label}: x {a:?} vs {b:?}"
        );
    }
    if exact_y {
        assert_eq!(a.y0.to_bits(), b.y0.to_bits(), "{label}: y0 {a:?} vs {b:?}");
        assert_eq!(a.y1.to_bits(), b.y1.to_bits(), "{label}: y1 {a:?} vs {b:?}");
    } else {
        assert!(
            (a.y0 - b.y0).abs() <= 1e-2 && (a.y1 - b.y1).abs() <= 1e-2,
            "{label}: y {a:?} vs {b:?}"
        );
    }
}

#[test]
fn settled_twenty_thousand_rows_defer_on_width_change_and_preserve_snapshot() {
    const N: usize = 20_500;
    const MID: usize = 10_000;
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (doc, ranges) = build_doc(N, "\n", |i| {
        format!("row {i:05} amber lantern orchard quiet harbor")
    });
    let spec = editor_input(&doc, &[], style);
    let (ms, me) = ranges[MID];

    let mut cold_ts = local_text_system();
    let mut cold_narrow = expect_pl(
        cold_ts.layout_text(&spec, true, 1.0, Some(180.0), Alignment::Start, None),
        "cold-180",
    );
    cold_ts.prepare_byte(&mut cold_narrow, ms);
    let cold_mid_piece = cold_narrow.piece_at(ms);
    assert!(cold_mid_piece.shaped);
    let cold_mid_glyphs = glyph_bits(cold_mid_piece.layout);
    let cold_wide = expect_pl(
        cold_ts.layout_text(&spec, true, 1.0, Some(740.0), Alignment::Start, None),
        "cold-740",
    );

    for use_owned in [false, true] {
        let mode = if use_owned { "owned" } else { "borrowed" };
        let mut ts = local_text_system();
        let mut pl0 = expect_pl(
            ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None),
            "init-760",
        );
        settle_in_place(&mut ts, &mut pl0, mode);
        assert_eq!(pl0.paragraphs.len(), N);

        let snap = (!use_owned).then(|| Rc::clone(&pl0));
        let snap_mid_ptr = Rc::as_ptr(&pl0.paragraphs[MID].layout);
        let snap_mid_glyphs = glyph_bits(&pl0.paragraphs[MID].layout);
        let snap_mid_max_w = pl0.paragraphs[MID].layout.layout_max_advance();

        let shaped_before = ts.shaped;
        let _ = layout::take_shaped_rebreaks();
        let mut pl1 = if use_owned {
            expect_pl(
                ts.layout_text_owned(
                    &spec,
                    true,
                    1.0,
                    Some(180.0),
                    Alignment::Start,
                    Some(TextLayout::Paragraphs(pl0)),
                ),
                "owned-180",
            )
        } else {
            expect_pl(
                ts.layout_text(
                    &spec,
                    true,
                    1.0,
                    Some(180.0),
                    Alignment::Start,
                    Some(&TextLayout::Paragraphs(pl0)),
                ),
                "borrowed-180",
            )
        };
        let rebreaks = layout::take_shaped_rebreaks();
        assert_eq!(
            ts.shaped, shaped_before,
            "{mode}: resize must not cold-shape"
        );
        assert!(
            rebreaks <= EAGER_START + EAGER_END,
            "{mode}: expected <= {} shaped rebreaks, got {rebreaks}",
            EAGER_START + EAGER_END,
        );
        assert!(
            pl1.waiting(),
            "{mode}: resized 20,500-row layout must defer interior rows"
        );
        assert!(
            pl1.paragraphs.len() < 128,
            "{mode}: expected compact packed runs, got {} records",
            pl1.paragraphs.len(),
        );
        assert_eq!(
            pl1.paragraphs.iter().filter(|p| p.is_shaped()).count(),
            EAGER_START + EAGER_END,
            "{mode}: only eager edge rows should stay shaped",
        );
        assert!(pl1.piece_at(ranges[0].0).shaped && pl1.piece_at(ranges[N - 1].0).shaped);
        assert!(
            !pl1.piece_at(ms).shaped,
            "{mode}: interior row {MID} must be deferred"
        );
        assert_eq!(pl1.cache_cost_fast(), pl1.cache_cost_parts_uncounted().0);
        assert_eq!(
            pl1.height.to_bits(),
            cold_narrow.height.to_bits(),
            "{mode}: pre-fill height"
        );
        assert_eq!(
            pl1.total_visual_lines(),
            cold_narrow.total_visual_lines(),
            "{mode}: pre-fill visual lines",
        );

        if let Some(snap) = snap {
            let sp = &snap.paragraphs[MID];
            assert_eq!(Rc::as_ptr(&sp.layout), snap_mid_ptr);
            assert_eq!(
                Rc::strong_count(&sp.layout),
                1,
                "borrowed resize must not clone/alias interior Rc"
            );
            assert_eq!(
                sp.layout.layout_max_advance().to_bits(),
                snap_mid_max_w.to_bits()
            );
            assert_eq!(glyph_bits(&sp.layout), snap_mid_glyphs);
        }

        // Pre-fill caret, hit-test, and selection parity on deferred interior row MID.
        let (wf, cf) = (
            TextFlow::Paragraphs(&pl1),
            TextFlow::Paragraphs(&cold_narrow),
        );
        for at in [ms, ms + 6, ms + 18, me] {
            for side in [Affinity::Upstream, Affinity::Downstream] {
                assert_eq!(
                    wf.visual_line(at, side),
                    cf.visual_line(at, side),
                    "{mode}: vline {at}"
                );
                assert_bb_eq(
                    wf.caret(at, side, 2.0),
                    cf.caret(at, side, 2.0),
                    true,
                    0.0,
                    &format!("{mode}: caret {at}"),
                );
            }
        }
        let (y0, y1) = wf.line_bounds(ms, Affinity::Downstream);
        for x in [0.0_f32, 24.0, 72.0, 140.0, 200.0] {
            let (wh, dh) = (wf.hit(x, 0.5 * (y0 + y1)), cf.hit(x, 0.5 * (y0 + y1)));
            assert_eq!(
                (wh.index, wh.side, wh.before),
                (dh.index, dh.side, dh.before),
                "{mode}: hit x={x}"
            );
        }
        let (wb, db) = (
            wf.range_boxes(ms + 2, me - 3, false),
            cf.range_boxes(ms + 2, me - 3, false),
        );
        assert_eq!(wb.len(), db.len(), "{mode}: range_boxes len");
        for (a, b) in wb.iter().zip(&db) {
            assert_bb_eq(a.0, b.0, true, 0.0, mode);
        }
        let (wi, di) = (
            wf.inline_range_boxes(ms + 2, me - 3),
            cf.inline_range_boxes(ms + 2, me - 3),
        );
        assert_eq!(wi.len(), di.len(), "{mode}: inline_range_boxes len");
        for (a, b) in wi.iter().zip(&di) {
            assert_bb_eq(*a, *b, true, 0.0, mode);
        }

        // Bounded fill around a visible mid-document band materializes only that band with zero drift.
        let moved = ts.fill_paragraphs_in_place(&mut pl1, Duration::MAX, (y0, y0 + 200.0), 0.0);
        assert_ne!(
            moved,
            Some(true),
            "{mode}: visible fill must not shift heights"
        );
        assert!(
            pl1.piece_at(ms).shaped,
            "{mode}: visible row {MID} must shape on fill"
        );
        assert!(!pl1.piece_at(ranges[5_000].0).shaped && !pl1.piece_at(ranges[15_000].0).shaped);
        assert_eq!(
            glyph_bits(pl1.piece_at(ms).layout),
            cold_mid_glyphs,
            "{mode}: filled glyphs"
        );
        assert_eq!(pl1.height.to_bits(), cold_narrow.height.to_bits());

        // Widening to a new width after visible fill rebreaks only eager + filled rows with 0 cold shapes.
        let shaped_before_widen = ts.shaped;
        let _ = layout::take_shaped_rebreaks();
        let pl2 = expect_pl(
            ts.layout_text_owned(
                &spec,
                true,
                1.0,
                Some(740.0),
                Alignment::Start,
                Some(TextLayout::Paragraphs(pl1)),
            ),
            "widen-740",
        );
        assert_eq!(
            ts.shaped, shaped_before_widen,
            "{mode}: widen must not cold-shape"
        );
        assert!(
            layout::take_shaped_rebreaks() < 96,
            "{mode}: widen must not rebreak deferred runs"
        );
        assert!(pl2.waiting());
        assert_eq!(
            pl2.height.to_bits(),
            cold_wide.height.to_bits(),
            "{mode}: widen height"
        );
        assert_eq!(pl2.total_visual_lines(), cold_wide.total_visual_lines());
        ts.flush_retired_paragraphs();
    }
}

#[test]
fn deferred_shaped_rebreak_populates_wrap_cache_for_followup_resizes() {
    const N: usize = 2_560;
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (doc, _) = build_doc(N, "\n", |i| {
        format!(
            "clean {i:04} amber lantern orchard quiet harbor copper meadow signal drift pebble willow"
        )
    });
    let spec = editor_input(&doc, &[], style);

    let mut ts = local_text_system();
    let mut pl0 = expect_pl(
        ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None),
        "init",
    );
    settle_in_place(&mut ts, &mut pl0, "settle");

    let shaped0 = ts.shaped;
    let _ = layout::take_shaped_rebreaks();
    let pl1 = expect_pl(
        ts.layout_text_owned(
            &spec,
            true,
            1.0,
            Some(389.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl0)),
        ),
        "narrow-389",
    );
    assert_eq!(ts.shaped, shaped0);
    assert!(layout::take_shaped_rebreaks() <= EAGER_START + EAGER_END);
    assert!(pl1.waiting());

    // Follow-up narrow serves every packed waiting run straight from `FixedWrapCache` with 0 rescans.
    let _ = layout::take_rebreak_run_rescans();
    let pl2 = expect_pl(
        ts.layout_text_owned(
            &spec,
            true,
            1.0,
            Some(360.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl1)),
        ),
        "narrow-360",
    );
    assert_eq!(ts.shaped, shaped0);
    assert_eq!(
        layout::take_rebreak_run_rescans(),
        0,
        "follow-up narrow must hit FixedWrapCache"
    );
    assert!(pl2.waiting());

    let mut cold_ts = local_text_system();
    let cold_360 = expect_pl(
        cold_ts.layout_text(&spec, true, 1.0, Some(360.0), Alignment::Start, None),
        "cold-360",
    );
    assert_eq!(pl2.height.to_bits(), cold_360.height.to_bits());
    assert_eq!(pl2.total_visual_lines(), cold_360.total_visual_lines());

    // Widening to unconstrained `None` also succeeds with 0 cold shapes and exact height.
    let pl3 = expect_pl(
        ts.layout_text_owned(
            &spec,
            true,
            1.0,
            None,
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl2)),
        ),
        "unbounded",
    );
    assert_eq!(ts.shaped, shaped0);
    assert!(pl3.waiting());
    assert_eq!(pl3.total_visual_lines(), N);
    assert_eq!(pl3.height.to_bits(), (N as f32 * 20.0).to_bits());
}

#[test]
fn contextual_arrow_rows_defer_at_certified_width_and_fail_closed_at_ambiguous_width() {
    const N: usize = 2_560;
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 2.0_f32;
    let arrow = "x -> y words words more plain words here and";
    let (doc, ranges) = build_doc(N, "\n", |_| arrow.to_owned());
    let spec = editor_input(&doc, &[], style);
    let mid = ranges[1_200].0;

    let owned = |ts: &mut TextSystem,
                 sp: &TextInput<'_>,
                 sc: f32,
                 w: f32,
                 prev: Option<Rc<ParagraphLayout>>,
                 tag: &str| {
        expect_pl(
            ts.layout_text_owned(
                sp,
                true,
                sc,
                Some(w),
                Alignment::Start,
                prev.map(TextLayout::Paragraphs),
            ),
            tag,
        )
    };
    let check_dims = |a: &ParagraphLayout, b: &ParagraphLayout, tag: &str| {
        assert_eq!(
            (a.width.to_bits(), a.full_width.to_bits()),
            (b.width.to_bits(), b.full_width.to_bits()),
            "{tag}: width"
        );
        assert_eq!(
            (a.height.to_bits(), a.total_visual_lines()),
            (b.height.to_bits(), b.total_visual_lines()),
            "{tag}: v"
        );
    };
    let mut cold_ts = local_text_system();
    let mut cold_360 = owned(&mut cold_ts, &spec, scale, 360.0, None, "cold-360");
    settle_in_place(&mut cold_ts, &mut cold_360, "cold-360");
    let mut cold_1600 = owned(&mut cold_ts, &spec, scale, 1_600.0, None, "cold-1600");
    settle_in_place(&mut cold_ts, &mut cold_1600, "cold-1600");

    // 1. Contextual `->` rows have non-exact single-line upper bounds, so settled 2000 -> 1600 and
    //    2000 -> 360 both fail closed (0 cold shapes) with exact `width`/`full_width` parity.
    let mut ts = local_text_system();
    let mut pl0 = owned(&mut ts, &spec, scale, 2_000.0, None, "init-2000");
    settle_in_place(&mut ts, &mut pl0, "settle-arrow");
    let shaped0 = ts.shaped;
    let ascii = ts.ascii_line_with(style, scale, false, &[]).expect("ascii");
    assert!(
        ascii
            .one_line_with_pairs(arrow, Some(1_600.0), 0.0, true, None)
            .is_some()
    );
    assert!(
        ascii
            .one_line_with_pairs_exact(arrow, Some(1_600.0), 0.0, true, None)
            .is_none()
    );

    let pl_1600 = owned(
        &mut ts,
        &spec,
        scale,
        1_600.0,
        Some(Rc::clone(&pl0)),
        "n-1600",
    );
    assert_eq!(
        ts.shaped, shaped0,
        "single-line contextual rebreak must not cold-shape"
    );
    assert!(pl_1600.piece_at(mid).shaped);
    check_dims(&pl_1600, &cold_1600, "narrow-1600");

    let pl_360 = owned(
        &mut ts,
        &spec,
        scale,
        360.0,
        Some(Rc::clone(&pl0)),
        "n-360-s",
    );
    assert_eq!(
        ts.shaped, shaped0,
        "non-exact width rebreak must not cold-shape"
    );
    assert!(pl_360.piece_at(mid).shaped);
    check_dims(&pl_360, &cold_360, "narrow-360-settled");

    // Waiting-to-waiting 1600 -> 360 (never shaped yet) stays deferred to match an isolated fresh
    // cold layout at 360 px (#9630), then matches settled `cold_360` bit-for-bit after fill.
    let mut ts_w = local_text_system();
    let pl_1600_w = owned(&mut ts_w, &spec, scale, 1_600.0, None, "init-1600-w");
    assert!(pl_1600_w.waiting() && !pl_1600_w.piece_at(mid).shaped);
    let mut pl_360_w = owned(&mut ts_w, &spec, scale, 360.0, Some(pl_1600_w), "n-360-w");
    assert!(pl_360_w.waiting() && !pl_360_w.piece_at(mid).shaped);
    let mut cold_w_ts = local_text_system();
    let cold_360_w = owned(&mut cold_w_ts, &spec, scale, 360.0, None, "cold-360-w");
    assert_eq!(
        pl_360_w.paragraphs.iter().filter(|p| p.is_shaped()).count(),
        cold_360_w
            .paragraphs
            .iter()
            .filter(|p| p.is_shaped())
            .count(),
        "narrow-360-waiting: shaped count"
    );
    check_dims(&pl_360_w, &cold_360_w, "narrow-360-waiting-cold");
    settle_in_place(&mut ts_w, &mut pl_360_w, "settle-360-w");
    check_dims(&pl_360_w, &cold_360, "narrow-360-waiting");

    // 2. Ambiguous widths (331 px, 400 px) fail closed and reuse existing shaped layouts.
    for amb_w in [331.0_f32, 400.0] {
        let pl_amb = owned(&mut ts, &spec, scale, amb_w, Some(Rc::clone(&pl0)), "amb");
        assert_eq!(
            ts.shaped, shaped0,
            "w={amb_w}: must rebreak, not cold-shape"
        );
        assert!(
            pl_amb.piece_at(mid).shaped,
            "w={amb_w}: ambiguous row must stay shaped"
        );
        let cold_amb = owned(&mut cold_ts, &spec, scale, amb_w, None, "cold-amb");
        check_dims(&pl_amb, &cold_amb, "amb");
    }

    // 3. Unique contextual rows with non-exact widest line fail closed with exact width parity.
    let (u_doc, u_ranges) = build_doc(N, "\n", |i| {
        format!("x {i:04} -> y words words more plain words -> z")
    });
    let u_spec = editor_input(&u_doc, &[], style);
    let mut ts_u = local_text_system();
    let mut u0 = owned(&mut ts_u, &u_spec, scale, 1_600.0, None, "u-init");
    settle_in_place(&mut ts_u, &mut u0, "u-settle");
    let u_shaped0 = ts_u.shaped;
    let u1 = owned(&mut ts_u, &u_spec, scale, 435.0, Some(u0), "u-435");
    assert_eq!(ts_u.shaped, u_shaped0);
    let mut cold_u = owned(&mut cold_ts, &u_spec, scale, 435.0, None, "cold-u");
    settle_in_place(&mut cold_ts, &mut cold_u, "cold-u");
    check_dims(&u1, &cold_u, "u-435");
    assert!(u1.piece_at(u_ranges[1_200].0).shaped);

    // 4. Contextual row whose clean wrapped line strictly dominates `->` defers with exact width.
    let dom = "a->b mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm";
    let (d_doc, d_ranges) = build_doc(N, "\n", |_| dom.to_owned());
    let d_spec = editor_input(&d_doc, &[], style);
    let mut ts_d = local_text_system();
    let mut d0 = owned(&mut ts_d, &d_spec, 1.0, 1_600.0, None, "d-init");
    settle_in_place(&mut ts_d, &mut d0, "d-settle");
    let d_shaped0 = ts_d.shaped;
    let d1 = owned(&mut ts_d, &d_spec, 1.0, 300.0, Some(d0), "d-300");
    assert_eq!(ts_d.shaped, d_shaped0);
    assert!(d1.waiting() && !d1.piece_at(d_ranges[1_200].0).shaped);
    let mut cold_d = owned(&mut cold_ts, &d_spec, 1.0, 300.0, None, "cold-d");
    settle_in_place(&mut cold_ts, &mut cold_d, "cold-d");
    check_dims(&d1, &cold_d, "d-300");
}

#[test]
fn mixed_unicode_rtl_blanks_crlf_shifts_and_fractional_scale_parity() {
    const N: usize = 2_200;
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let mut model = 73_510_100u64;

    for (scale, align) in [
        (1.0_f32, Alignment::Start),
        (1.0_f32, Alignment::Center),
        (1.0_f32, Alignment::Right),
        (1.333_f32, Alignment::Start),
    ] {
        keying::clear_edit_hints();
        model += 1;
        let exact_y = (20.0 * scale).fract() == 0.0;
        let label = format!("s={scale}/{align:?}");
        let (mut doc, _) = build_doc(N, "\r\n", |i| match i {
            500 => "שלום עולם".to_owned(),
            501 => "1234567890".to_owned(),
            502 => "0987654321".to_owned(),
            1_000 | 1_001 => String::new(),
            1_500 => "café résumé naïve 日本語 1500".to_owned(),
            _ => format!("clean {i:04} amber lantern orchard quiet harbor"),
        });
        doc.push_str("\r\n");

        let mut ts = local_text_system();
        let h0 = keying::fx_hash_bytes(doc.as_bytes());
        ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, 1, h0, None);
        let spec0 = editor_input(&doc, &[], style);
        let mut pl0 = expect_pl(
            ts.layout_text_owned(&spec0, true, scale, Some(760.0 * scale), align, None),
            &label,
        );
        settle_in_place(&mut ts, &mut pl0, &label);

        // Prepend a line to activate `Keyed::shifts` before resizing.
        let prefix = "prepended line zero\r\n";
        doc.insert_str(0, prefix);
        let h1 = keying::fx_hash_bytes(doc.as_bytes());
        ParagraphLayout::note_edit_hint(
            doc.as_ptr().addr(),
            doc.len(),
            model,
            2,
            h1,
            Some((1, 2, h0, h1, 0, 0, prefix.len() as u32)),
        );
        let spec1 = editor_input(&doc, &[], style);
        let pl_shifted = expect_pl(
            ts.layout_text_owned(
                &spec1,
                true,
                scale,
                Some(760.0 * scale),
                align,
                Some(TextLayout::Paragraphs(pl0)),
            ),
            &label,
        );
        if exact_y {
            assert!(
                pl_shifted.shift_span_count() > 0,
                "{label}: expected active ShiftTable"
            );
        }

        let shaped0 = ts.shaped;
        let _ = layout::take_shaped_rebreaks();
        let pl1 = expect_pl(
            ts.layout_text_owned(
                &spec1,
                true,
                scale,
                Some(260.0 * scale),
                align,
                Some(TextLayout::Paragraphs(pl_shifted)),
            ),
            &label,
        );
        assert_eq!(
            ts.shaped, shaped0,
            "{label}: mixed resize must not cold-shape"
        );
        assert!(
            layout::take_shaped_rebreaks() < N / 4,
            "{label}: most rows must defer"
        );
        assert!(
            pl1.waiting(),
            "{label}: mixed resize must defer clean ASCII rows"
        );

        let rtl_byte = doc.find("שלום עולם").expect("rtl");
        let dig_byte = doc.find("1234567890").expect("digits");
        let uni_byte = doc.find("café résumé").expect("unicode");
        let clean_byte = doc.find("clean 0200 ").expect("clean");
        assert_eq!(pl1.piece_at(rtl_byte).flow, Flow::Rtl, "{label}: RTL flow");
        assert_eq!(
            pl1.piece_at(dig_byte).flow,
            Flow::Rtl,
            "{label}: neutral digits after RTL keep RTL"
        );
        assert!(
            pl1.piece_at(uni_byte).shaped,
            "{label}: non-ASCII row stays shaped"
        );
        assert!(
            !pl1.piece_at(clean_byte).shaped,
            "{label}: clean ASCII row defers"
        );

        let mut cold_ts = local_text_system();
        let mut cold = expect_pl(
            cold_ts.layout_text(&spec1, true, scale, Some(260.0 * scale), align, None),
            &label,
        );
        settle_in_place(&mut cold_ts, &mut cold, &label);
        assert_eq!(
            pl1.total_visual_lines(),
            cold.total_visual_lines(),
            "{label}: visual lines"
        );
        if exact_y {
            assert_eq!(
                pl1.height.to_bits(),
                cold.height.to_bits(),
                "{label}: pre-fill height"
            );
        } else {
            assert!(
                (pl1.height - cold.height).abs() <= 1e-2,
                "{label}: frac height"
            );
        }
        let (wf, cf) = (TextFlow::Paragraphs(&pl1), TextFlow::Paragraphs(&cold));
        for at in [
            0,
            clean_byte,
            clean_byte + 12,
            rtl_byte,
            dig_byte,
            uni_byte,
            doc.len(),
        ] {
            assert_bb_eq(
                wf.caret(at, Affinity::Downstream, 2.0),
                cf.caret(at, Affinity::Downstream, 2.0),
                exact_y,
                1e-3,
                &format!("{label}: caret {at}"),
            );
        }

        let mut drained = Rc::clone(&pl1);
        settle_in_place(&mut ts, &mut drained, &label);
        assert_eq!(
            drained.paragraphs.len(),
            cold.paragraphs.len(),
            "{label}: drained count"
        );
        assert_eq!(
            drained.height.to_bits(),
            cold.height.to_bits(),
            "{label}: drained height"
        );
        for idx in [0, 1, 201, 501, 502, 503, 1_001, 1_501, N, N + 1] {
            let a = drained.paragraph(idx).expect("drained row");
            let b = cold.paragraph(idx).expect("cold row");
            assert_eq!(
                (a.start, a.end),
                (b.start, b.end),
                "{label}: row {idx} range"
            );
            assert_eq!(a.flow(), b.flow(), "{label}: row {idx} flow");
            assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: row {idx} y");
            assert_eq!(
                a.height.to_bits(),
                b.height.to_bits(),
                "{label}: row {idx} height"
            );
            assert_eq!(
                glyph_bits(&a.layout),
                glyph_bits(&b.layout),
                "{label}: row {idx} glyphs"
            );
        }
    }
    keying::clear_edit_hints();
}

#[test]
fn threshold_guard_rails_stay_settled_and_owned_retirement_zeroes_tracking() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);

    // 1. Below `DEFER_SHAPED_REBREAK_MIN` stays settled.
    let (small_doc, _) = build_doc(512, "\n", |i| format!("small {i:04} amber lantern"));
    assert!(512 < layout::DEFER_SHAPED_REBREAK_MIN);
    let small_spec = editor_input(&small_doc, &[], style);
    let mut ts_small = local_text_system();
    let mut s0 = expect_pl(
        ts_small.layout_text_owned(&small_spec, true, 1.0, Some(760.0), Alignment::Start, None),
        "small-init",
    );
    settle_in_place(&mut ts_small, &mut s0, "small-settle");
    let s1 = expect_pl(
        ts_small.layout_text_owned(
            &small_spec,
            true,
            1.0,
            Some(300.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(s0)),
        ),
        "small-300",
    );
    assert!(
        !s1.waiting() && s1.paragraphs.len() == 512,
        "below-threshold doc must stay settled"
    );

    // 2. Guard rails on 2,200 settled rows keep them settled.
    const N: usize = 2_200;
    let (doc, _) = build_doc(N, "\n", |i| format!("guard {i:04} amber lantern orchard"));
    let base = editor_input(&doc, &[], style);
    let bold = [Span::new(0, 5).bold()];

    // (a) Same-width alignment change.
    {
        let mut ts = local_text_system();
        let mut p0 = expect_pl(
            ts.layout_text_owned(&base, true, 1.0, Some(760.0), Alignment::Start, None),
            "a0",
        );
        settle_in_place(&mut ts, &mut p0, "a0");
        let p1 = expect_pl(
            ts.layout_text_owned(
                &base,
                true,
                1.0,
                Some(760.0),
                Alignment::Center,
                Some(TextLayout::Paragraphs(p0)),
            ),
            "a1",
        );
        assert!(
            !p1.waiting(),
            "same-width alignment change must stay settled"
        );
    }
    // (b) Hanging indent.
    {
        let mut ts = local_text_system();
        let sp = TextInput {
            hanging_indent: HangingIndent::Points(24.0),
            ..base
        };
        let mut p0 = expect_pl(
            ts.layout_text_owned(&sp, true, 1.0, Some(760.0), Alignment::Start, None),
            "h0",
        );
        settle_in_place(&mut ts, &mut p0, "h0");
        let p1 = expect_pl(
            ts.layout_text_owned(
                &sp,
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                Some(TextLayout::Paragraphs(p0)),
            ),
            "h1",
        );
        assert!(!p1.waiting(), "hanging_indent must stay settled");
    }
    // (c) Non-empty layout span.
    {
        let mut ts = local_text_system();
        let sp = editor_input(&doc, &bold, style);
        let mut p0 = expect_pl(
            ts.layout_text_owned(&sp, true, 1.0, Some(760.0), Alignment::Start, None),
            "s0",
        );
        settle_in_place(&mut ts, &mut p0, "s0");
        let p1 = expect_pl(
            ts.layout_text_owned(
                &sp,
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                Some(TextLayout::Paragraphs(p0)),
            ),
            "s1",
        );
        assert!(!p1.waiting(), "layout_spans must stay settled");
    }
    // (d) Redacted input.
    {
        let mut ts = local_text_system();
        let sp = TextInput {
            redacted: true,
            ..base
        };
        let mut p0 = expect_pl(
            ts.layout_text_owned(&sp, true, 1.0, Some(760.0), Alignment::Start, None),
            "r0",
        );
        settle_in_place(&mut ts, &mut p0, "r0");
        let p1 = expect_pl(
            ts.layout_text_owned(
                &sp,
                true,
                1.0,
                Some(300.0),
                Alignment::Start,
                Some(TextLayout::Paragraphs(p0)),
            ),
            "r1",
        );
        assert!(!p1.waiting(), "redacted input must stay settled");
    }
    // (e) Min-content probe (`Some(0.0)`).
    {
        let mut ts = local_text_system();
        let mut p0 = expect_pl(
            ts.layout_text_owned(&base, true, 1.0, Some(760.0), Alignment::Start, None),
            "m0",
        );
        settle_in_place(&mut ts, &mut p0, "m0");
        let p1 = expect_pl(
            ts.layout_text_owned(
                &base,
                true,
                1.0,
                Some(0.0),
                Alignment::Start,
                Some(TextLayout::Paragraphs(p0)),
            ),
            "m1",
        );
        assert!(!p1.waiting(), "min-content probe must stay settled");
    }

    // 3. Forced `RebreakSource::Owned` transfer retires the old 2,200-record vec and zeroes tracking.
    let mut ts = local_text_system();
    let mut p0 = expect_pl(
        ts.layout_text_owned(&base, true, 1.0, Some(760.0), Alignment::Start, None),
        "t0",
    );
    settle_in_place(&mut ts, &mut p0, "t0");
    let key0 = *ts.paragraphs.keys().next().expect("cached entry");
    let whole0 = p0.whole;
    let g0 = ts.generation;
    ts.paragraphs.insert(
        key0,
        Entry::new(Rc::clone(&p0), g0, 1, whole0)
            .with_min_cost(STALE_BYTES + (1 << 20))
            .with_promoted(true),
    );
    ts.end_commit();
    let p1 = expect_pl(
        ts.layout_text_owned(
            &base,
            true,
            1.0,
            Some(300.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(p0)),
        ),
        "t1",
    );
    assert!(p1.waiting());
    assert!(
        ts.has_retired_paragraphs(),
        "owned deferred resize must retire old 2,200-record vec asynchronously"
    );
    ts.flush_retired_paragraphs();
    assert!(!ts.has_retired_paragraphs());
    drop(p1);
    ts.last_paragraphs = None;
    ts.paragraphs.clear();
    ts.layouts.clear();
    ts.paragraphs.prune_detached();
    assert_eq!(ts.paragraphs.tracked_active_bytes(), 0);
    assert_eq!(ts.paragraphs.detached_bytes(), 0);
    assert_eq!(ts.paragraphs.detached_count(), 0);
    assert_eq!(ts.paragraphs.detached_gauge_bytes(), 0);
    assert_eq!(ts.layouts.retired_gauge_bytes(), 0);
}
