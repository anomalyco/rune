//! Tests for pooled `BoxDecoScratch`, deferred single-hit `SpanBoxLine` indexing,
//! `SpanBoxLine::new_from_pool`, capacity caps, re-entrancy, and TLS trim/rest hooks.

use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use super::*;
use crate::Alignment;
use crate::layout::rich::TextInput;

const BG: Color = Color { r: 0.2, g: 0.25, b: 0.35, a: 1.0 };
const RING: Color = Color { r: 0.5, g: 0.7, b: 1.0, a: 1.0 };

#[derive(Debug, PartialEq, Eq)]
struct DecoBits {
    rect: [u32; 4],
    color: [u32; 4],
    radius: u32,
    ring: Option<([u32; 4], u32)>,
    ring_sides: Option<[u32; 4]>,
    corners: Option<[u32; 4]>,
    pattern: Option<[u32; 5]>,
    byte: u32,
    start_byte: u32,
    end_byte: u32,
    line_index: u32,
    kind: PaintedDecoKind,
}

fn color_bits(c: Color) -> [u32; 4] { [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()] }

fn deco_bits(d: &PaintedDeco) -> DecoBits {
    DecoBits {
        rect: d.rect.map(f32::to_bits),
        color: color_bits(d.color),
        radius: d.radius.to_bits(),
        ring: d.ring.map(|(c, w)| (color_bits(c), w.to_bits())),
        ring_sides: d.ring_sides.map(|s| s.map(f32::to_bits)),
        corners: d.corners.map(|c| c.map(f32::to_bits)),
        pattern: d.pattern.map(|p| [p.mode, p.thickness, p.period, p.aux, p.phase].map(f32::to_bits)),
        byte: d.byte,
        start_byte: d.start_byte,
        end_byte: d.end_byte,
        line_index: d.line_index,
        kind: d.kind,
    }
}

fn scan_bits(sc: &FragmentScan) -> (Option<(u32, u32)>, Option<(u32, u32)>, (u32, u32), usize, usize, Option<(u32, usize, bool)>, Option<(u32, usize)>) {
    let (y0, y1) = if sc.min_y <= sc.max_y { (sc.min_y, sc.max_y) } else { (sc.any_min_y, sc.any_max_y) };
    (
        sc.lead_box.map(|(x, w)| (x.to_bits(), w.to_bits())),
        sc.trail_box.map(|(x, w)| (x.to_bits(), w.to_bits())),
        (y0.to_bits(), y1.to_bits()),
        sc.frag_start,
        sc.frag_end,
        sc.left_cl.map(|(x, _, b0, rtl, _)| (x.to_bits(), b0, rtl)),
        sc.right_cl.map(|(x, _, b0, _)| (x.to_bits(), b0)),
    )
}

fn layout_boxes(
    ts: &mut TextSystem,
    content: &str,
    span_boxes: &[SpanBoxRun],
    style: TextStyle,
    scale: f32,
    max_width: Option<f32>,
    dir: TextDir,
) -> Rc<BrokenParagraph> {
    let input = TextInput {
        content, spans: &[], blocks: &[], code_block: crate::CodeBlockLayout::DEFAULT,
        pills: &[], span_boxes, inline_boxes: &[], line_widgets: &[], no_wrap_ranges: &[],
        span_styles: &[], element_features: &[], mono_tab_columns: crate::DEFAULT_MONO_TAB_COLUMNS,
        line_height_mode: crate::LineHeightMode::Relative, text_indent: 0.0,
        hanging_indent: crate::HangingIndent::None, line_layouts: &[], style, shape_key: None,
        wrap_anywhere: false, pretty: false, total_fit: false, redacted: false,
        masked_display: false, word_break: crate::WordBreak::Normal, wrap_trailing_spaces: false, text_box_trim: crate::TextBoxTrim::None, text_box_edge: crate::TextBoxEdge::TEXT, balance: false, word_spacing: 0.0, font_width: crate::FontWidth::NORMAL, font_synthesis: crate::FontSynthesis::ALL, by_line: false, by_paragraph: false, dir, language: None,
    };
    ts.layout_for_spec(&input, scale, max_width, Alignment::Start)
}

fn build_grid(lines: usize, per_line: usize, chip: SpanBox) -> (String, Vec<SpanBoxRun>) {
    let (mut src, mut runs) = (String::new(), Vec::with_capacity(lines * per_line));
    for li in 0..lines {
        if li > 0 { src.push('\n'); }
        for ci in 0..per_line {
            if ci > 0 { src.push(' '); }
            let a = src.len() as u32;
            src.push_str(&format!("c{ci:02}"));
            runs.push(SpanBoxRun { start: a, end: src.len() as u32, style: chip });
        }
    }
    (src, runs)
}

fn empty_line(ib: SmallVec<(u64, f32, f32), 4>, sr: usize, cl: usize, gr: usize, za: usize) -> SpanBoxLine {
    SpanBoxLine {
        inline_boxes: SpanBoxInlineBoxes::from_entries(ib),
        shaped_runs: Vec::with_capacity(sr),
        clusters: Vec::with_capacity(cl),
        scan_gen: 0,
        glyph_runs: IntervalIndex::new(
            Vec::with_capacity(gr), true,
            |a: &SpanBoxGlyphRun, b: &SpanBoxGlyphRun| a.x0.total_cmp(&b.x0),
            f32::NEG_INFINITY, f32::max,
        ),
        zero_adv_runs: Vec::with_capacity(za),
    }
}

fn assert_zero_retained(label: &str) {
    scratch::with_box_deco_scratch(|s| {
        let (lens, caps, spilled) = s.box_cache.stats();
        assert_eq!((lens, caps[0], caps[1], spilled), ([0, 0, 0], 0, 0, false), "{label}: box_cache");
        assert_eq!((s.rects.capacity(), s.intervals.capacity()), (0, 0), "{label}: geom");
        assert_eq!((s.line_dense.capacity(), s.line_sparse.capacity()), (0, 0), "{label}: lines");
        assert_eq!((s.first_hit_dense.capacity(), s.first_hit_sparse.capacity()), (0, 0), "{label}: first_hit");
        let fv = &s.free_vecs;
        assert_eq!((fv.inline_boxes.capacity(), fv.shaped_runs.capacity(), fv.clusters.capacity(), fv.glyph_runs.capacity(), fv.zero_adv_runs.capacity()), (0, 0, 0, 0, 0), "{label}: free_vecs");
    });
    run_thread_rest_hooks();
}

#[test]
fn span_box_parity_across_densities_wrapping_and_mixed_bidi() {
    run_thread_rest_hooks();
    let mut ts = TextSystem::default();
    let (style, scale, origin) = (TextStyle::new(14.0, 400.0).lh(20.0), 2.0_f32, [3.5_f32, 7.25_f32]);
    let chip = SpanBox::new().bg(BG).border(RING, 1.0).corners([4.0; 4]).pad_x(6.0, 6.0);
    let wrap = SpanBox::new().bg(BG).border(RING, 1.0).corners([2.0, 5.0, 6.0, 3.0]);

    for (lines, per_line, label) in [(10, 1, "1-per-line"), (10, 2, "2-per-line"), (2, 20, "20-per-line")] {
        let (src, runs) = build_grid(lines, per_line, chip);
        let layout = layout_boxes(&mut ts, &src, &runs, style, scale, None, TextDir::Fixed(Flow::Ltr));
        assert_eq!(layout.len(), lines, "{label}");
        run_thread_rest_hooks();
        let (mut cold, mut warm, mut sub) = (Vec::new(), Vec::new(), Vec::new());
        span_box_decorations(&layout, &runs, style.size, scale, origin, &mut cold);
        span_box_decorations(&layout, &runs, style.size, scale, origin, &mut warm);
        assert_eq!(cold.len(), lines * per_line, "{label}");
        assert_eq!(warm.iter().map(deco_bits).collect::<Vec<_>>(), cold.iter().map(deco_bits).collect::<Vec<_>>(), "{label}");
        let win = 1..lines.min(5);
        span_box_decorations_in_lines(&layout, win.clone(), &runs, style.size, scale, origin, &mut sub);
        let want: Vec<DecoBits> = cold.iter().filter(|d| win.contains(&(d.line_index as usize))).map(deco_bits).collect();
        assert_eq!(sub.iter().map(deco_bits).collect::<Vec<_>>(), want, "{label} window");
    }

    let wrapped_src = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar";
    let wrapped_runs = [
        SpanBoxRun { start: 0, end: wrapped_src.len() as u32, style: wrap },
        SpanBoxRun { start: 6, end: 48, style: chip },
        SpanBoxRun { start: 30, end: 72, style: wrap },
        SpanBoxRun { start: 10, end: 10, style: chip },
        SpanBoxRun { start: 15, end: 12, style: chip },
        SpanBoxRun { start: 0, end: 5, style: SpanBox::new() },
    ];
    let bidi_src = "from:ada مرحبا بالعالم tag:beta שלום עולם key:gamma";
    let find = |s: &str, needle: &str| {
        let a = s.find(needle).expect("needle present") as u32;
        (a, a + needle.len() as u32)
    };
    let (b0, b1, b2, b3) = (find(bidi_src, "from:ada"), find(bidi_src, "مرحبا"), find(bidi_src, "tag:beta"), find(bidi_src, "שלום"));
    let bidi_runs = [
        SpanBoxRun { start: b0.0, end: b0.1, style: chip },
        SpanBoxRun { start: b1.0, end: b1.1, style: chip },
        SpanBoxRun { start: b0.0, end: b2.1, style: wrap },
        SpanBoxRun { start: b2.0, end: b3.1, style: wrap },
    ];
    let cases: [(&str, &[SpanBoxRun], Option<f32>, &str); 3] = [
        (wrapped_src, &wrapped_runs, Some(140.0), "wrapped"),
        (bidi_src, &bidi_runs, None, "bidi-wide"),
        (bidi_src, &bidi_runs, Some(160.0), "bidi-wrapped"),
    ];
    for (src, runs, max_w, label) in cases {
        for dir in [TextDir::Fixed(Flow::Ltr), TextDir::Fixed(Flow::Rtl)] {
            let layout = layout_boxes(&mut ts, src, runs, style, scale, max_w, dir);
            run_thread_rest_hooks();
            let (mut full, mut warm) = (Vec::new(), Vec::new());
            span_box_decorations(&layout, runs, style.size, scale, origin, &mut full);
            span_box_decorations(&layout, runs, style.size, scale, origin, &mut warm);
            assert_eq!(warm.iter().map(deco_bits).collect::<Vec<_>>(), full.iter().map(deco_bits).collect::<Vec<_>>(), "{label} {dir:?}");
            for (idx, sb) in runs.iter().enumerate() {
                if !sb.style.is_painted() || sb.start >= sb.end { continue; }
                let (a, b) = (sb.start as usize, sb.end as usize);
                let ids = (SPAN_BOX | (idx as u64) << 1, SPAN_BOX | (idx as u64) << 1 | 1);
                let (mut s_cold, mut s_warm) = (Vec::new(), Vec::new());
                run_thread_rest_hooks();
                span_box_decorations(&layout, std::slice::from_ref(sb), style.size, scale, origin, &mut s_cold);
                span_box_decorations(&layout, std::slice::from_ref(sb), style.size, scale, origin, &mut s_warm);
                assert_eq!(s_warm.iter().map(deco_bits).collect::<Vec<_>>(), s_cold.iter().map(deco_bits).collect::<Vec<_>>(), "{label} {dir:?} single {idx}");
                let mut dirty = scratch::SpanBoxLinePool::default();
                dirty.clusters.push(vec![SpanBoxCluster { start: 999, end: 1000, max_end: 1000, cx: 1.0, adv: 2.0, order: 7, is_ws: true }]);
                dirty.inline_boxes.push(vec![(SPAN_BOX, 1.0, 2.0); 5]);
                for (bb, li) in range_boxes(&layout, a, b, false) {
                    let line = layout.get(li).expect("line exists");
                    let direct = scan_span_box_line(&line, ids, a..b, (bb.x0, bb.x1));
                    let fresh = SpanBoxLine::new(&line).scan(ids, a..b, (bb.x0, bb.x1));
                    let pooled = SpanBoxLine::new_from_pool(&line, &mut dirty).scan(ids, a..b, (bb.x0, bb.x1));
                    assert_eq!(scan_bits(&pooled), scan_bits(&direct), "{label} {dir:?} run {idx} line {li}");
                    assert_eq!(scan_bits(&fresh), scan_bits(&direct), "{label} {dir:?} run {idx} line {li}");
                }
            }
        }
    }
    run_thread_rest_hooks();
}

#[test]
fn deferred_single_hit_indexing_and_visit_bounds() {
    run_thread_rest_hooks();
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let chip = SpanBox::new().bg(BG).border(RING, 1.0).pad_x(4.0, 4.0);

    // Dense 1-per-line: zero SpanBoxLine materializations and visits <= eager build+scan.
    let (src, runs) = build_grid(10, 1, chip);
    let layout = layout_boxes(&mut ts, &src, &runs, style, 2.0, None, TextDir::Fixed(Flow::Ltr));
    take_span_box_cluster_visits();
    crate::layout::decorations::take_span_box_run_visits();
    let mut out = Vec::new();
    span_box_decorations(&layout, &runs, style.size, 2.0, [0.0, 0.0], &mut out);
    let fast_cl = take_span_box_cluster_visits();
    let fast_runs = crate::layout::decorations::take_span_box_run_visits();
    assert_eq!(out.len(), 10);
    scratch::with_box_deco_scratch(|s| {
        assert_eq!(s.line_dense.capacity(), 0);
        assert!(s.free_vecs.shaped_runs.is_empty() && s.free_vecs.clusters.is_empty() && s.free_vecs.glyph_runs.is_empty());
        assert!(s.free_vecs.zero_adv_runs.is_empty() && s.free_vecs.inline_boxes.is_empty());
        assert!(s.first_hit_dense.is_empty() && s.first_hit_dense.capacity() >= 10);
    });
    let (mut eager_cl, mut eager_runs) = (0_usize, 0_usize);
    for (i, sb) in runs.iter().enumerate() {
        let (a, b) = (sb.start as usize, sb.end as usize);
        let ids = (SPAN_BOX | (i as u64) << 1, SPAN_BOX | (i as u64) << 1 | 1);
        for (bb, li) in range_boxes(&layout, a, b, false) {
            let line = layout.get(li).expect("line exists");
            take_span_box_cluster_visits();
            crate::layout::decorations::take_span_box_run_visits();
            SpanBoxLine::new(&line).scan(ids, a..b, (bb.x0, bb.x1));
            eager_cl += take_span_box_cluster_visits();
            eager_runs += crate::layout::decorations::take_span_box_run_visits();
        }
    }
    assert!(fast_cl <= eager_cl && fast_runs <= eager_runs, "fast=({fast_cl},{fast_runs}) eager=({eager_cl},{eager_runs})");

    // Sparse 1-per-line (> DENSE_LINE_CACHE_LIMIT): also zero SpanBoxLine materializations.
    run_thread_rest_hooks();
    let (sparse_src, sparse_runs) = build_grid(DENSE_LINE_CACHE_LIMIT + 6, 1, chip);
    let sparse_layout = layout_boxes(&mut ts, &sparse_src, &sparse_runs, style, 2.0, None, TextDir::Fixed(Flow::Ltr));
    out.clear();
    span_box_decorations(&sparse_layout, &sparse_runs, style.size, 2.0, [0.0, 0.0], &mut out);
    assert_eq!(out.len(), DENSE_LINE_CACHE_LIMIT + 6);
    scratch::with_box_deco_scratch(|s| {
        assert!(s.line_sparse.is_empty() && s.line_dense.iter().all(Option::is_none));
        assert!(s.free_vecs.shaped_runs.is_empty() && s.free_vecs.clusters.is_empty() && s.free_vecs.glyph_runs.is_empty());
        assert!(s.free_vecs.zero_adv_runs.is_empty() && s.free_vecs.inline_boxes.is_empty());
        assert!(s.first_hit_sparse.is_empty() && s.first_hit_sparse.capacity() >= 1);
        assert!(s.first_hit_sparse.capacity() <= crate::hash_usable_cap(scratch::MAX_MAP_ENTRIES));
    });

    // Direct state machine: 1st hit defers, 2nd materializes, 3rd hits cache, multi_frag is eager.
    let (line0, line1) = (layout.get(0).expect("line 0"), layout.get(1).expect("line 1"));
    for (vis, a_idx, b_idx) in [(0..8, 2_usize, 3_usize), (0..80, 70_usize, 71_usize), (0..4, 10_usize, 11_usize)] {
        scratch::with_box_deco_scratch(|s| {
            s.prepare(vis);
            assert!(s.line_for_scan(a_idx, &line0, false).is_none());
            assert!(s.line_sparse.is_empty() && s.line_dense.iter().all(Option::is_none));
            s.line_for_scan(a_idx, &line0, false).expect("2nd hit").scan_gen = 123;
            assert_eq!(s.line_for_scan(a_idx, &line0, false).expect("3rd hit").scan_gen, 123);
            s.line_for_scan(b_idx, &line1, true).expect("eager multi_frag").scan_gen = 456;
            assert_eq!(s.line_for_scan(b_idx, &line1, false).expect("reuse after eager").scan_gen, 456);
        });
    }
    run_thread_rest_hooks();
}

#[test]
fn pooled_vec_reuse_and_steady_state_caps() {
    run_thread_rest_hooks();
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let chip = SpanBox::new().bg(BG).border(RING, 1.0).pad_x(4.0, 4.0);

    // 20-per-line spills SmallVec inline_boxes (> 4) while keeping clusters <= MAX_VEC_CAP.
    let (src20, runs20) = build_grid(2, 20, chip);
    let lay20 = layout_boxes(&mut ts, &src20, &runs20, style, 2.0, None, TextDir::Fixed(Flow::Ltr));
    let mut out = Vec::new();
    span_box_decorations(&lay20, &runs20, style.size, 2.0, [0.0, 0.0], &mut out);
    assert_eq!(out.len(), 40);
    let (rects_cap, counts) = scratch::with_box_deco_scratch(|s| {
        let fv = &s.free_vecs;
        assert!(s.rects.is_empty() && s.rects.capacity() >= 1);
        assert!(fv.shaped_runs.len() >= 2 && fv.clusters.len() >= 2 && fv.glyph_runs.len() >= 2 && fv.inline_boxes.len() >= 2);
        assert!(fv.clusters.iter().all(|v| v.is_empty() && v.capacity() > 0 && v.capacity() <= scratch::MAX_VEC_CAP));
        (s.rects.capacity(), [fv.shaped_runs.len(), fv.clusters.len(), fv.glyph_runs.len(), fv.inline_boxes.len()])
    });
    out.clear();
    span_box_decorations(&lay20, &runs20, style.size, 2.0, [0.0, 0.0], &mut out);
    scratch::with_box_deco_scratch(|s| {
        let fv = &s.free_vecs;
        assert!(s.rects.capacity() >= rects_cap && s.rects.capacity() <= scratch::MAX_VEC_CAP);
        assert_eq!([fv.shaped_runs.len(), fv.clusters.len(), fv.glyph_runs.len(), fv.inline_boxes.len()], counts);
    });

    // Direct new_from_pool preserves pre-allocated backing capacity across all 5 buffers.
    let line = lay20.get(0).expect("line 0");
    let mut pool = scratch::SpanBoxLinePool::default();
    pool.inline_boxes.push(Vec::with_capacity(64));
    pool.shaped_runs.push(Vec::with_capacity(64));
    pool.clusters.push(Vec::with_capacity(128));
    pool.glyph_runs.push(Vec::with_capacity(64));
    pool.zero_adv_runs.push(Vec::with_capacity(16));
    let built = SpanBoxLine::new_from_pool(&line, &mut pool);
    assert!(built.inline_boxes.0.capacity() >= 64 && built.shaped_runs.capacity() >= 64);
    assert!(built.clusters.capacity() >= 128 && built.zero_adv_runs.capacity() >= 16);
    assert!(built.glyph_runs.into_entries().capacity() >= 64);

    // Oversized buffers, zero-cap entries, and > MAX_FREE_LINE_VECS are capped on guard drop.
    scratch::with_box_deco_scratch(|s| {
        s.rects.reserve(scratch::MAX_VEC_CAP + 512);
        s.intervals.reserve(scratch::MAX_VEC_CAP + 512);
        s.line_dense.reserve(scratch::MAX_VEC_CAP + 256);
        s.first_hit_dense.reserve(scratch::MAX_VEC_CAP + 256);
        s.line_sparse.reserve(scratch::MAX_MAP_ENTRIES * 8);
        s.first_hit_sparse.reserve(scratch::MAX_MAP_ENTRIES * 8);
        s.free_vecs.clusters.clear();
        s.free_vecs.clusters.push(Vec::new());
        s.free_vecs.clusters.push(Vec::with_capacity(scratch::MAX_VEC_CAP + 32));
        for _ in 0..(scratch::MAX_FREE_LINE_VECS + 12) { s.free_vecs.clusters.push(Vec::with_capacity(8)); }
        s.free_vecs.shaped_runs.clear();
        s.free_vecs.inline_boxes.clear();
        for i in 0..(scratch::MAX_FREE_LINE_VECS + 10) {
            let ib = match i {
                0 => SmallVec::from_vec(vec![(1, 0.0, 1.0); 5]),
                1 => SmallVec::from_vec(Vec::with_capacity(scratch::MAX_VEC_CAP + 16)),
                _ => SmallVec::new(),
            };
            s.line_sparse.insert(i, empty_line(ib, 4, 8, 4, 0));
        }
    });
    let usable = crate::hash_usable_cap(scratch::MAX_MAP_ENTRIES);
    scratch::with_box_deco_scratch(|s| {
        assert!(s.rects.is_empty() && s.rects.capacity() <= scratch::MAX_VEC_CAP);
        assert!(s.intervals.is_empty() && s.intervals.capacity() <= scratch::MAX_VEC_CAP);
        assert!(s.line_dense.is_empty() && s.line_dense.capacity() <= scratch::MAX_VEC_CAP);
        assert!(s.first_hit_dense.is_empty() && s.first_hit_dense.capacity() <= scratch::MAX_VEC_CAP);
        assert!(s.line_sparse.is_empty() && s.line_sparse.capacity() <= usable);
        assert!(s.first_hit_sparse.is_empty() && s.first_hit_sparse.capacity() <= usable);
        assert_eq!(s.free_vecs.clusters.len(), scratch::MAX_FREE_LINE_VECS);
        assert!(s.free_vecs.clusters.capacity() <= scratch::MAX_FREE_LINE_VECS);
        assert!(s.free_vecs.clusters.iter().all(|v| v.is_empty() && v.capacity() > 0 && v.capacity() <= scratch::MAX_VEC_CAP));
        assert_eq!(s.free_vecs.shaped_runs.len(), scratch::MAX_FREE_LINE_VECS);
        assert!(s.free_vecs.shaped_runs.capacity() <= scratch::MAX_FREE_LINE_VECS);
        assert_eq!(s.free_vecs.inline_boxes.len(), 1);
        assert!(s.free_vecs.inline_boxes[0].is_empty() && s.free_vecs.inline_boxes[0].capacity() >= 5);
    });
    run_thread_rest_hooks();
}

#[test]
fn tls_reentrancy_and_hooks_release_all_capacity() {
    run_thread_rest_hooks();
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (src, runs) = build_grid(4, 2, SpanBox::new().bg(BG).pad_x(2.0, 2.0));
    let layout = layout_boxes(&mut ts, &src, &runs, style, 2.0, None, TextDir::Fixed(Flow::Ltr));

    let mut out = Vec::new();
    scratch::with_box_deco_scratch(|outer| {
        outer.intervals.push((1.0, 2.0, 3.0, 4.0));
        scratch::with_box_deco_scratch(|inner| { assert!(inner.intervals.is_empty()); inner.intervals.reserve(32); });
        span_box_decorations(&layout, &runs, style.size, 2.0, [0.0, 0.0], &mut out);
        assert_eq!(outer.intervals.len(), 1);
    });
    assert_eq!(out.len(), 8);

    scratch::with_box_deco_scratch(|s| { s.intervals.reserve(24); });
    run_thread_trim_hooks();
    assert_zero_retained("after trim hook");

    out.clear();
    span_box_decorations(&layout, &runs, style.size, 2.0, [0.0, 0.0], &mut out);
    run_thread_rest_hooks();
    assert_zero_retained("after rest hook");

    scratch::with_box_deco_scratch(|s| { s.intervals.reserve(40); run_thread_trim_hooks(); });
    assert_zero_retained("after in-flight trim hook");
    scratch::with_box_deco_scratch(|s| { s.intervals.reserve(40); run_thread_rest_hooks(); });
    assert_zero_retained("after in-flight rest hook");

    scratch::with_box_deco_scratch(|outer| {
        outer.intervals.reserve(4);
        run_thread_rest_hooks();
        scratch::with_box_deco_scratch(|inner| { inner.intervals.reserve(64); });
    });
    scratch::with_box_deco_scratch(|s| { assert!(s.intervals.is_empty() && s.intervals.capacity() >= 64); });

    run_thread_rest_hooks();
}

#[cfg(panic = "unwind")]
#[test]
fn box_deco_scratch_panic_clears_and_returns_slot() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    run_thread_rest_hooks();
    let res = catch_unwind(AssertUnwindSafe(|| {
        scratch::with_box_deco_scratch(|s| { s.intervals.push((0.0, 1.0, 2.0, 3.0)); panic!("intentional unwind"); });
    }));
    assert!(res.is_err());
    scratch::with_box_deco_scratch(|s| { assert!(s.intervals.is_empty() && s.intervals.capacity() >= 1); });
    run_thread_rest_hooks();
}
