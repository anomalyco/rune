//! Tests for pass-local reuse of repeated non-empty lines during deferred paragraph fill (#7411).

use std::time::Duration;

use crate::Affinity;

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_input<'a>(content: &'a str, spans: &'a [Span], style: TextStyle) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, spans, style)
    }
}

fn expect_paragraphs(tl: TextLayout) -> Rc<ParagraphLayout> {
    let TextLayout::Paragraphs(pl) = tl else {
        panic!("expected ParagraphLayout");
    };
    pl
}

fn build_doc(lines: &[String]) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            doc.push('\n');
        }
        let s = doc.len();
        doc.push_str(line);
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

fn glyph_bits(l: &BrokenParagraph) -> Vec<u32> {
    let mut out = Vec::new();
    for line in l.lines() {
        for item in line.items() {
            if let crate::PositionedItem::GlyphRun(run) = item {
                out.extend(run.positioned_glyphs().flat_map(|g| [g.id, g.x.to_bits(), g.y.to_bits()]));
            }
        }
    }
    out
}

fn assert_full_parity(actual: &ParagraphLayout, expected: &ParagraphLayout, samples: &[usize], label: &str) {
    assert_eq!(actual.paragraphs.len(), expected.paragraphs.len(), "{label}: paragraph count");
    assert_eq!(actual.height.to_bits(), expected.height.to_bits(), "{label}: height");
    assert_eq!(actual.width.to_bits(), expected.width.to_bits(), "{label}: width");
    assert_eq!(actual.full_width.to_bits(), expected.full_width.to_bits(), "{label}: full_width");
    for (i, (a, b)) in actual.resolved_paragraphs().zip(expected.resolved_paragraphs()).enumerate() {
        assert_eq!((a.start, a.end), (b.start, b.end), "{label}: para {i} range");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: para {i} y");
        assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "{label}: para {i} y_frac");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "{label}: para {i} height");
        assert_eq!(a.widths[0].to_bits(), b.widths[0].to_bits(), "{label}: para {i} width");
        assert_eq!(a.widths[1].to_bits(), b.widths[1].to_bits(), "{label}: para {i} full_width");
        assert_eq!(a.line_offset, b.line_offset, "{label}: para {i} line_offset");
        assert_eq!(a.flow(), b.flow(), "{label}: para {i} flow");
        assert_eq!(a.key, b.key, "{label}: para {i} key");
        assert_eq!(glyph_bits(&a.layout), glyph_bits(&b.layout), "{label}: para {i} glyphs");
    }
    let (fa, fe) = (TextFlow::Paragraphs(actual), TextFlow::Paragraphs(expected));
    for &at in samples {
        for side in [Affinity::Downstream, Affinity::Upstream] {
            let ca = fa.caret(at, side, 1.5);
            let ce = fe.caret(at, side, 1.5);
            assert_eq!(
                (ca.x0.to_bits(), ca.y0.to_bits(), ca.x1.to_bits(), ca.y1.to_bits()),
                (ce.x0.to_bits(), ce.y0.to_bits(), ce.x1.to_bits(), ce.y1.to_bits()),
                "{label}: caret at {at} ({side:?})",
            );
            let ha = fa.hit(ca.x0 + 1.0, (ca.y0 + ca.y1) * 0.5);
            let he = fe.hit(ce.x0 + 1.0, (ce.y0 + ce.y1) * 0.5);
            assert_eq!((ha.index, ha.side, ha.before), (he.index, he.side, he.before), "{label}: hit at {at}");
        }
    }
}

fn pick_non_colliding_pair(style: TextStyle) -> (String, String) {
    let candidates: Vec<String> = (0..12).map(|i| format!("DEBUG tick worker={i}")).collect();
    let (probe_doc, _) = build_doc(&candidates);
    let mut probe_ts = local_text_system();
    let probe = expect_paragraphs(probe_ts.layout_text(
        &TextInput { by_line: true, ..editor_input(&probe_doc, &[], style) },
        false,
        1.0,
        Some(640.0),
        Alignment::Start,
        None,
    ));
    let slot0 = (probe.paragraphs[0].key as usize) & 3;
    let idx1 = (1..candidates.len())
        .find(|&i| ((probe.paragraphs[i].key as usize) & 3) != slot0)
        .expect("at least one candidate hashes to a distinct 4-slot index");
    (candidates[0].clone(), candidates[idx1].clone())
}

#[test]
fn fill_reuses_repeated_groups_interleaved_logs_and_across_split_run_boundaries() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (pat0, pat1) = pick_non_colliding_pair(style);
    let mut lines = Vec::with_capacity(160);
    for i in 0..160usize {
        let s = match i {
            0..4 => format!("head line {i}"),
            4..12 => "INFO heartbeat status=ok".to_owned(),
            12..96 => if i % 2 == 0 { pat0.clone() } else { pat1.clone() },
            96..104 => "WARN retry backoff=50ms".to_owned(),
            _ => format!("tail line {i:03}"),
        };
        lines.push(s);
    }
    let (doc, _) = build_doc(&lines);
    let spec = editor_input(&doc, &[], style);

    for in_place in [false, true] {
        let label = if in_place { "in_place" } else { "shared" };
        let mut ts = local_text_system();
        let mut pl = expect_paragraphs(ts.layout_text(&spec, true, 1.0, Some(640.0), Alignment::Start, None));
        assert!(pl.waiting(), "{label}: 160-line doc must defer interior rows");
        let lh = pl.waiting_ascii().expect("ascii").height;

        // Narrow viewport + reach covering rows 4..104 forces two `split_run` splits (at 64 lines)
        // inside one fill pass while leaving rows 104..136 waiting.
        let shaped_before = ts.shaped;
        let _ = types::take_cache_cost_scans();
        let window = (4.0 * lh + 1.0, 10.0 * lh);
        let reach = 93.5 * lh;
        if in_place {
            let moved = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, window, reach).expect("waiting fill");
            assert!(!moved, "{label}: single-line ASCII fill must not move heights");
        } else {
            let (next, moved) = ts.fill_paragraphs(&pl, Duration::MAX, window, reach).expect("waiting fill");
            assert!(!moved, "{label}: single-line ASCII fill must not move heights");
            pl = next;
        }
        assert!(pl.waiting(), "{label}: rows beyond reach must remain waiting");
        assert_eq!(types::take_cache_cost_scans(), 0, "{label}: incremental fill must stay O(1) for cache_cost");
        assert_eq!(pl.cache_cost_fast(), pl.cache_cost_parts_uncounted().0, "{label}: cache_cost parity after partial fill");

        // 100 repeated rows across 4 distinct patterns must shape far fewer than 100 layouts.
        let shaped_delta = ts.shaped - shaped_before;
        assert!(shaped_delta <= 8, "{label}: expected <= 8 cold shapes for 4 repeated patterns, got {shaped_delta}");

        // Consecutive group of 8 shares one Rc; interleaved 2-pattern logs share across split_run.
        let g1_rc = Rc::clone(&pl.paragraphs[4].layout);
        for i in 4..12 {
            assert!(pl.paragraphs[i].is_shaped() && Rc::ptr_eq(&g1_rc, &pl.paragraphs[i].layout), "{label}: group1 row {i}");
        }
        let even_rc = Rc::clone(&pl.paragraphs[12].layout);
        let odd_rc = Rc::clone(&pl.paragraphs[13].layout);
        assert!(!Rc::ptr_eq(&even_rc, &odd_rc), "{label}: distinct patterns must not alias");
        for i in 12..96 {
            let want = if i % 2 == 0 { &even_rc } else { &odd_rc };
            assert!(pl.paragraphs[i].is_shaped() && Rc::ptr_eq(want, &pl.paragraphs[i].layout), "{label}: interleaved row {i}");
        }
        let g2_rc = Rc::clone(&pl.paragraphs[96].layout);
        for i in 96..104 {
            assert!(pl.paragraphs[i].is_shaped() && Rc::ptr_eq(&g2_rc, &pl.paragraphs[i].layout), "{label}: group2 row {i}");
        }

        // Follow-up fill stays O(1) for cache_cost and drains cleanly.
        let _ = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(!pl.waiting(), "{label}: drain must finish");
        assert_eq!(types::take_cache_cost_scans(), 0, "{label}: drain must stay O(1) for cache_cost");
        assert_eq!(pl.cache_cost(), pl.cache_cost_parts_uncounted().0, "{label}: drained cache_cost");
    }
}

#[test]
fn filled_repeated_lines_match_cold_non_deferred_parity_and_isolate_snapshots() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let mut lines: Vec<String> = (0..120)
        .map(|i| match i {
            0..4 => format!("header {i}"),
            4..12 => "INFO repeated status line".to_owned(),
            12..84 => if i % 2 == 0 { "LOG pattern alpha".to_owned() } else { "LOG pattern beta".to_owned() },
            _ => format!("tail {i:03}"),
        })
        .collect();
    let (doc, ranges) = build_doc(&lines);
    let samples = [0, ranges[4].0, ranges[7].0 + 5, ranges[11].1, ranges[40].0 + 4, ranges[83].1, ranges[119].1];

    // Cold non-deferred reference (`by_line: true` with proportional Inter disables deferral).
    let mut cold_ts = local_text_system();
    let cold_spec = TextInput { by_line: true, ..editor_input(&doc, &[], style) };
    let cold = expect_paragraphs(cold_ts.layout_text(&cold_spec, false, 1.0, Some(640.0), Alignment::Start, None));
    assert!(!cold.waiting(), "proportional by_line reference must be non-deferred");

    // Deferred fill + full parity against cold non-deferred layout.
    let mut ts = local_text_system();
    let mut pl = expect_paragraphs(ts.layout_text(&editor_input(&doc, &[], style), true, 1.0, Some(640.0), Alignment::Start, None));
    assert!(pl.waiting());
    let _ = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert!(!pl.waiting());
    assert!(Rc::ptr_eq(&pl.paragraphs[4].layout, &pl.paragraphs[11].layout));
    assert_full_parity(&pl, &cold, &samples, "drained-vs-cold");

    // Mutate one middle row in a shared group while retaining an earlier snapshot.
    let snap = Rc::clone(&pl);
    let shared_rc = Rc::clone(&snap.paragraphs[4].layout);
    let snap_row7_glyphs = glyph_bits(&snap.paragraphs[7].layout);
    lines[7] = "INFO mutated middle row!".to_owned();
    let (doc_ed, ranges_ed) = build_doc(&lines);
    let samples_ed = [0, ranges_ed[4].0, ranges_ed[7].0 + 5, ranges_ed[8].0 + 2, ranges_ed[119].1];
    let edited = expect_paragraphs(ts.layout_text(
        &editor_input(&doc_ed, &[], style),
        true,
        1.0,
        Some(640.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&snap))),
    ));
    assert!(!Rc::ptr_eq(&edited.paragraphs[7].layout, &shared_rc), "mutated row must get a fresh layout");
    for i in [4, 5, 6, 8, 9, 10, 11] {
        assert!(Rc::ptr_eq(&edited.paragraphs[i].layout, &shared_rc), "untouched sibling {i} keeps shared Rc");
    }
    assert!(Rc::ptr_eq(&snap.paragraphs[7].layout, &shared_rc), "retained snapshot row 7 must stay untouched");
    assert_eq!(glyph_bits(&snap.paragraphs[7].layout), snap_row7_glyphs);
    let cold_ed = expect_paragraphs(cold_ts.layout_text(
        &TextInput { by_line: true, ..editor_input(&doc_ed, &[], style) },
        false,
        1.0,
        Some(640.0),
        Alignment::Start,
        None,
    ));
    assert_full_parity(&edited, &cold_ed, &samples_ed, "edited-vs-cold");

    // Fallback `lay_out_paragraphs` rebuild (>= LAZY_MIN inserted lines) on a fresh TextSystem
    // with partially-filled shared rows must re-seed exact deduplicated `cost_stats` and preserve
    // cached glyph quads for surviving shared siblings when one instance is superseded.
    let mut ts_fb = local_text_system();
    let mut pl_part = expect_paragraphs(ts_fb.layout_text(&editor_input(&doc, &[], style), true, 1.0, Some(640.0), Alignment::Start, None));
    assert!(pl_part.waiting(), "fresh TextSystem layout must start deferred");
    let lh = pl_part.waiting_ascii().expect("ascii").height;
    let _ = ts_fb.fill_paragraphs_in_place(&mut pl_part, Duration::MAX, (4.0 * lh, 24.0 * lh), 0.0);
    assert!(pl_part.waiting() && Rc::ptr_eq(&pl_part.paragraphs[4].layout, &pl_part.paragraphs[11].layout));
    ts_fb.set_glyph_inks(Color::WHITE, &[]);
    let mut quads = Vec::new();
    ts_fb.glyphs_in_band_cached(&pl_part.paragraphs[4].layout, [0.0, 0.0], 1.0, false, f32::NEG_INFINITY..f32::INFINITY, &mut quads);
    assert!(pl_part.paragraphs[4].layout.has_inline_mask_stamp());
    let mut prepended: Vec<String> = (0..10).map(|i| format!("inserted banner {i}")).collect();
    let mut fb_lines = lines.clone();
    fb_lines[4] = "INFO superseded first shared row".to_owned();
    prepended.extend(fb_lines);
    let (doc_big, _) = build_doc(&prepended);
    let rebuilt = expect_paragraphs(ts_fb.layout_text(
        &editor_input(&doc_big, &[], style),
        true,
        1.0,
        Some(640.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl_part.clone())),
    ));
    assert!(rebuilt.waiting());
    assert_eq!(rebuilt.cache_cost_fast(), rebuilt.cache_cost_parts_uncounted().0, "fallback rebuild cost_stats parity");
    assert!(pl_part.paragraphs[4].layout.has_inline_mask_stamp(), "surviving shared siblings keep inline glyph masks");
}

#[test]
fn fill_reuse_excludes_spans_line_layouts_indent_long_wrapped_rtl_and_epoch() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let mono_style = TextStyle::new(14.0, 400.0).family(Family::Mono).lh(20.0);

    // 1. Crossing layout Span excludes the spanned row while unspanned siblings still share.
    let mut ts = local_text_system();
    let lines: Vec<String> = (0..60).map(|_| "same payload text".to_owned()).collect();
    let (doc, ranges) = build_doc(&lines);
    let spans = [Span::new(ranges[10].0, ranges[10].1).size(22.0)];
    let mut pl_sp = expect_paragraphs(ts.layout_text(&editor_input(&doc, &spans, style), true, 1.0, Some(640.0), Alignment::Start, None));
    assert!(pl_sp.waiting());
    let _ = ts.fill_paragraphs_in_place(&mut pl_sp, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert!(!Rc::ptr_eq(&pl_sp.paragraphs[10].layout, &pl_sp.paragraphs[11].layout), "spanned row must not share");
    assert!(Rc::ptr_eq(&pl_sp.paragraphs[11].layout, &pl_sp.paragraphs[12].layout), "unspanned siblings must share");

    // 2. `text_indent`, `line_layouts`, and multi-line wrapping (`l.len() > 1`) during fill.
    let mono_lines: Vec<String> = (0..40).map(|_| "alpha beta gamma delta epsilon".to_owned()).collect();
    let (mono_doc, _) = build_doc(&mono_lines);
    let mono_spec = TextInput { by_line: true, ..editor_input(&mono_doc, &[], mono_style) };
    let pl_mono = expect_paragraphs(ts.layout_text(&mono_spec, false, 1.0, Some(640.0), Alignment::Start, None));
    assert!(pl_mono.waiting() && !pl_mono.paragraphs[0].is_shaped(), "read-only mono by_line defers row 0");

    let mut pl_ind = (*pl_mono).clone();
    pl_ind.text_indent = 24.0;
    pl_ind.keyed = None;
    let (filled_ind, _) = ts.fill_paragraphs(&pl_ind, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).expect("fill indent");
    assert!(!Rc::ptr_eq(&filled_ind.paragraphs[0].layout, &filled_ind.paragraphs[1].layout), "indented row 0 must not share");
    assert!(Rc::ptr_eq(&filled_ind.paragraphs[1].layout, &filled_ind.paragraphs[2].layout), "unindented rows still share");

    let mut pl_ll = (*pl_mono).clone();
    pl_ll.line_layouts = vec![LineLayout::default(), LineLayout { first_line_x: 18.0, wrap_x: 0.0, nowrap: false }].into_boxed_slice();
    pl_ll.keyed = None;
    let (filled_ll, _) = ts.fill_paragraphs(&pl_ll, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).expect("fill line_layouts");
    assert!(!Rc::ptr_eq(&filled_ll.paragraphs[1].layout, &filled_ll.paragraphs[2].layout), "line_layout row must not share");
    assert!(Rc::ptr_eq(&filled_ll.paragraphs[2].layout, &filled_ll.paragraphs[3].layout), "plain rows beyond line_layouts still share");

    let mut pl_wrap = (*pl_mono).clone();
    pl_wrap.max_width = Some(72.0);
    pl_wrap.keyed = None;
    let (filled_wrap, moved) = ts.fill_paragraphs(&pl_wrap, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).expect("fill wrap");
    assert!(moved && filled_wrap.paragraphs[0].layout.len() > 1, "narrow fill must wrap lines");
    assert!(!Rc::ptr_eq(&filled_wrap.paragraphs[0].layout, &filled_wrap.paragraphs[1].layout), "wrapped lines must not share");

    // 3. Lines > 256 bytes do not share.
    let long_line = "x".repeat(280);
    let long_lines: Vec<String> = (0..45).map(|_| long_line.clone()).collect();
    let (long_doc, _) = build_doc(&long_lines);
    let mut pl_long = expect_paragraphs(ts.layout_text(&editor_input(&long_doc, &[], style), true, 1.0, None, Alignment::Start, None));
    assert!(pl_long.waiting());
    let _ = ts.fill_paragraphs_in_place(&mut pl_long, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert!(!Rc::ptr_eq(&pl_long.paragraphs[6].layout, &pl_long.paragraphs[7].layout), "> 256 B lines must not share");

    // 4. Direction flips: identical neutral ASCII lines under LTR vs RTL do not share.
    let mut dir_lines: Vec<String> = (0..50).map(|i| format!("pad {i:02}")).collect();
    dir_lines[5] = "ltr anchor".to_owned();
    dir_lines[6] = "123456".to_owned();
    dir_lines[7] = "123456".to_owned();
    dir_lines[10] = "שלום".to_owned();
    dir_lines[11] = "123456".to_owned();
    dir_lines[12] = "123456".to_owned();
    let (dir_doc, _) = build_doc(&dir_lines);
    let mut pl_dir = expect_paragraphs(ts.layout_text(&editor_input(&dir_doc, &[], style), true, 1.0, Some(640.0), Alignment::Start, None));
    assert!(pl_dir.waiting());
    let _ = ts.fill_paragraphs_in_place(&mut pl_dir, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert_eq!(pl_dir.paragraphs[6].flow(), Flow::Ltr);
    assert_eq!(pl_dir.paragraphs[11].flow(), Flow::Rtl);
    assert!(Rc::ptr_eq(&pl_dir.paragraphs[6].layout, &pl_dir.paragraphs[7].layout), "same-flow LTR neutrals share");
    assert!(Rc::ptr_eq(&pl_dir.paragraphs[11].layout, &pl_dir.paragraphs[12].layout), "same-flow RTL neutrals share");
    assert!(!Rc::ptr_eq(&pl_dir.paragraphs[6].layout, &pl_dir.paragraphs[11].layout), "LTR and RTL neutrals must not share");

    // 5. Font / shaped_epoch change blocks stale fill and forces fresh non-aliased Rc on rebuild.
    let mut pl_ep = expect_paragraphs(ts.layout_text(&editor_input(&doc, &[], style), true, 1.0, Some(640.0), Alignment::Start, None));
    assert!(pl_ep.waiting());
    let lh = pl_ep.waiting_ascii().expect("ascii").height;
    let _ = ts.fill_paragraphs_in_place(&mut pl_ep, Duration::MAX, (4.0 * lh, 12.0 * lh), 0.0);
    let old_shared = Rc::clone(&pl_ep.paragraphs[5].layout);
    ts.drop_shaped();
    assert!(ts.fill_paragraphs(&pl_ep, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).is_none());
    let mut pl_ep2 = expect_paragraphs(ts.layout_text(&editor_input(&doc, &[], style), true, 1.0, Some(640.0), Alignment::Start, None));
    let _ = ts.fill_paragraphs_in_place(&mut pl_ep2, Duration::MAX, (4.0 * lh, 12.0 * lh), 0.0);
    assert!(Rc::ptr_eq(&pl_ep2.paragraphs[5].layout, &pl_ep2.paragraphs[6].layout));
    assert!(!Rc::ptr_eq(&old_shared, &pl_ep2.paragraphs[5].layout), "new epoch must not alias old-epoch Rc");
}

#[test]
fn layout_tracker_charges_shared_fill_layouts_once_and_zeroes_on_evict_clear() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let lines: Vec<String> = (0..120)
        .map(|i| match i {
            4..14 => "GROUP_A repeated telemetry payload".to_owned(),
            14..24 => "GROUP_B repeated telemetry payload".to_owned(),
            24..34 => "GROUP_C repeated telemetry payload".to_owned(),
            34..44 => "GROUP_D repeated telemetry payload".to_owned(),
            _ => format!("unique row {i:03}"),
        })
        .collect();
    let (doc, _) = build_doc(&lines);
    let spec = editor_input(&doc, &[], style);

    let mut ts = local_text_system();
    let mut pl = expect_paragraphs(ts.layout_text(&spec, true, 1.0, Some(640.0), Alignment::Start, None));
    assert!(pl.waiting());
    let lh = pl.waiting_ascii().expect("ascii").height;
    let _ = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (4.0 * lh, 43.5 * lh), 0.0);
    for base in [4usize, 14, 24, 34] {
        let rc = Rc::clone(&pl.paragraphs[base].layout);
        for i in base..base + 10 {
            assert!(Rc::ptr_eq(&rc, &pl.paragraphs[i].layout), "group {base} row {i} must share Rc");
        }
    }

    assert_eq!(ts.layouts.len(), 0);
    let active_after_fill = ts.paragraphs.tracked_active_bytes();
    assert!(active_after_fill > 0, "filled ParagraphLayout must report active tracked bytes");
    assert_eq!(ts.paragraphs.detached_bytes(), 0, "active layout must have 0 detached bytes");

    // Verify shared Rc<BrokenParagraph>s are charged ONCE, not 10x per group.
    let meta_bytes = std::mem::size_of::<ParagraphLayout>()
        + 2 * std::mem::size_of::<usize>()
        + pl.paragraphs.capacity() * std::mem::size_of::<Paragraph>();
    let mut un_dedup_sum = 0usize;
    let mut dedup_sum = 0usize;
    let mut seen = std::collections::HashSet::new();
    for p in pl.paragraphs.iter().filter(|p| p.is_shaped()) {
        let b = crate::layout::cache::layout_heap_bytes(&p.layout);
        un_dedup_sum += b;
        if seen.insert(Rc::as_ptr(&p.layout).addr()) {
            dedup_sum += b;
        }
    }
    assert!(un_dedup_sum > dedup_sum, "shared repeated rows must deduplicate layout_heap_bytes");
    assert_eq!(
        active_after_fill,
        meta_bytes + dedup_sum,
        "tracked_active_bytes must equal meta + deduplicated layout_heap_bytes (raw={un_dedup_sum})",
    );

    // Pinned eviction (`try_release_standalone_paragraph`): folds into 1 detached record.
    ts.last_paragraphs = None;
    ts.paragraphs.clear();
    assert_eq!(ts.paragraphs.tracked_active_bytes(), 0);
    assert_eq!(ts.paragraphs.detached_count(), 1, "standalone layout with shared lines must fold into 1 detached entry");
    assert_eq!(ts.paragraphs.detached_bytes(), active_after_fill);
    drop(pl);
    ts.paragraphs.prune_detached();
    assert_eq!(ts.paragraphs.detached_count(), 0);
    assert_eq!(ts.paragraphs.detached_bytes(), 0);

    // Unpinned eviction (`release_paragraph_layouts`): dropping caller Rc first must leave 0 detached leaks.
    let mut pl2 = expect_paragraphs(ts.layout_text(&spec, true, 1.0, Some(640.0), Alignment::Start, None));
    let _ = ts.fill_paragraphs_in_place(&mut pl2, Duration::MAX, (4.0 * lh, 43.5 * lh), 0.0);
    assert!(Rc::ptr_eq(&pl2.paragraphs[4].layout, &pl2.paragraphs[13].layout));
    drop(pl2);
    ts.last_paragraphs = None;
    ts.paragraphs.clear();
    ts.layouts.clear();
    assert_eq!(ts.paragraphs.tracked_active_bytes(), 0, "active bytes must return to 0 after unpinned clear");
    assert_eq!(ts.paragraphs.detached_bytes(), 0, "shared non-empty layouts must not leak detached bytes on clear");
    assert_eq!(ts.paragraphs.detached_count(), 0, "shared non-empty layouts must not leave phantom detached entries");

    // Independently retained row Rc: evicting and dropping `pl3` must keep `LAYOUTS_GAUGE`
    // charging the retained shared row until that external Rc is dropped.
    let mut pl3 = expect_paragraphs(ts.layout_text(&spec, true, 1.0, Some(640.0), Alignment::Start, None));
    assert!(pl3.waiting());
    let _ = ts.fill_paragraphs_in_place(&mut pl3, Duration::MAX, (4.0 * lh, 43.5 * lh), 0.0);
    let ext_row = Rc::clone(&pl3.paragraphs[4].layout);
    let ext_cost = crate::layout::cache::layout_heap_bytes(&ext_row);
    assert!(ext_cost > 0);
    ts.last_paragraphs = None;
    ts.paragraphs.clear();
    assert_eq!(ts.paragraphs.tracked_active_bytes(), 0);
    drop(pl3);
    ts.paragraphs.prune_detached();
    assert_eq!(ts.paragraphs.detached_count(), 1, "externally retained shared row must stay detached after pl3 drops");
    assert_eq!(ts.paragraphs.detached_bytes(), ext_cost, "detached bytes must match retained shared row");
    assert_eq!(ts.paragraphs.detached_gauge_bytes(), ext_cost);
    if procwatch::gauges_enabled() {
        assert!(crate::layout::cache::LAYOUTS_GAUGE.get() >= ext_cost as i64);
    }
    drop(ext_row);
    ts.paragraphs.prune_detached();
    assert_eq!(ts.paragraphs.detached_count(), 0);
    assert_eq!(ts.paragraphs.detached_bytes(), 0);
    assert_eq!(ts.paragraphs.detached_gauge_bytes(), 0);
}

fn pick_non_colliding_quad(style: TextStyle, scale: f32) -> [String; 4] {
    let candidates: Vec<String> = (0..64)
        .map(|i| format!("WORKER_{i:02} status=healthy pipeline=rebreak batch=steady frame=active ok"))
        .collect();
    let (probe_doc, _) = build_doc(&candidates);
    let mut probe_ts = local_text_system();
    let probe = expect_paragraphs(probe_ts.layout_text(
        &TextInput { by_line: true, ..editor_input(&probe_doc, &[], style) },
        false,
        scale,
        Some(760.0 * scale),
        Alignment::Start,
        None,
    ));
    let mut chosen: [Option<String>; 4] = [None, None, None, None];
    for (i, p) in probe.paragraphs.iter().enumerate() {
        let slot = (p.key as usize) & 3;
        if chosen[slot].is_none() {
            chosen[slot] = Some(candidates[i].clone());
            if chosen.iter().all(Option::is_some) {
                break;
            }
        }
    }
    chosen.map(|c| c.expect("64 candidates must cover all 4 cache slots"))
}

fn assert_lines_and_selection_parity(
    actual: &ParagraphLayout,
    expected: &ParagraphLayout,
    sel_ranges: &[(usize, usize)],
    label: &str,
) {
    for (i, (a, b)) in actual.resolved_paragraphs().zip(expected.resolved_paragraphs()).enumerate() {
        let la: Vec<_> = a.layout.lines().map(|l| l.text_range()).collect();
        let lb: Vec<_> = b.layout.lines().map(|l| l.text_range()).collect();
        assert_eq!(la, lb, "{label}: para {i} line ranges");
    }
    let (fa, fe) = (TextFlow::Paragraphs(actual), TextFlow::Paragraphs(expected));
    for &(s, e) in sel_ranges {
        let ba: Vec<_> = fa
            .range_boxes(s, e, false)
            .into_iter()
            .map(|(bb, base)| (bb.x0.to_bits(), bb.y0.to_bits(), bb.x1.to_bits(), bb.y1.to_bits(), base.to_bits()))
            .collect();
        let be: Vec<_> = fe
            .range_boxes(s, e, false)
            .into_iter()
            .map(|(bb, base)| (bb.x0.to_bits(), bb.y0.to_bits(), bb.x1.to_bits(), bb.y1.to_bits(), base.to_bits()))
            .collect();
        assert_eq!(ba, be, "{label}: selection range_boxes {s}..{e}");
    }
}

#[test]
fn resize_retains_shared_layouts_across_width_sweeps_and_alignment() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let quad = pick_non_colliding_quad(style, 1.0);
    let consec = "CONSECUTIVE status=healthy pipeline=rebreak batch=steady frame=active ok";
    let mut lines = Vec::with_capacity(112);
    for i in 0..112usize {
        let s = match i {
            0..4 => format!("header row {i}"),
            4..12 | 13..21 => consec.to_owned(),
            12 | 21 | 70 => String::new(),
            22..70 => quad[(i - 22) % 4].clone(),
            _ => format!("tail row {i:03}"),
        };
        lines.push(s);
    }
    let (doc, _) = build_doc(&lines);
    let spec = editor_input(&doc, &[], style);

    let mut ts = local_text_system();
    let mut cur = expect_paragraphs(ts.layout_text(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
    assert!(cur.waiting(), "initial wide layout must defer repeated interior lines");
    let _ = ts.fill_paragraphs_in_place(&mut cur, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert!(!cur.waiting(), "drain must finish");

    let orig_snap = Rc::clone(&cur);
    let orig_glyphs: Vec<_> = [4usize, 22, 23, 24, 25]
        .into_iter()
        .map(|i| (orig_snap.paragraphs[i].layout.len(), glyph_bits(&orig_snap.paragraphs[i].layout)))
        .collect();
    assert!(Rc::ptr_eq(&orig_snap.paragraphs[4].layout, &orig_snap.paragraphs[20].layout));
    for t in 0..4usize {
        assert!(Rc::ptr_eq(&orig_snap.paragraphs[22 + t].layout, &orig_snap.paragraphs[66 + t].layout));
    }

    let shaped_after_drain = ts.shaped;
    for width in [759.0f32, 644.0, 388.0, 392.0, 742.0] {
        cur = expect_paragraphs(ts.layout_text(
            &spec,
            true,
            1.0,
            Some(width),
            Alignment::Start,
            Some(&TextLayout::Paragraphs(Rc::clone(&cur))),
        ));
        assert_eq!(ts.shaped, shaped_after_drain, "width {width}: resize must rebreak without cold shaping");
        let consec_rc = Rc::clone(&cur.paragraphs[4].layout);
        assert!(!Rc::ptr_eq(&consec_rc, &orig_snap.paragraphs[4].layout), "width {width}: must detach from orig snapshot");
        for i in (4..12).chain(13..21) {
            assert!(Rc::ptr_eq(&consec_rc, &cur.paragraphs[i].layout), "width {width}: consec row {i}");
        }
        let quad_rcs: [Rc<BrokenParagraph>; 4] = std::array::from_fn(|t| Rc::clone(&cur.paragraphs[22 + t].layout));
        for t in 0..4 {
            assert!(!Rc::ptr_eq(&quad_rcs[t], &orig_snap.paragraphs[22 + t].layout), "width {width}: quad {t} detached");
            for u in (t + 1)..4 {
                assert!(!Rc::ptr_eq(&quad_rcs[t], &quad_rcs[u]), "width {width}: distinct quad templates");
            }
        }
        for i in 22..70 {
            assert!(Rc::ptr_eq(&quad_rcs[(i - 22) % 4], &cur.paragraphs[i].layout), "width {width}: quad row {i}");
        }
        assert!(Rc::ptr_eq(&cur.paragraphs[12].layout, &cur.paragraphs[21].layout), "width {width}: blanks share");
        assert!(Rc::ptr_eq(&cur.paragraphs[12].layout, &cur.paragraphs[70].layout), "width {width}: blanks share");
        if width <= 392.0 {
            assert!(cur.paragraphs[4].layout.len() > 1, "width {width}: consec must wrap");
            assert!(cur.paragraphs[22].layout.len() > 1, "width {width}: quad must wrap");
        } else {
            assert_eq!(cur.paragraphs[4].layout.len(), 1, "width {width}: consec single line");
            assert_eq!(cur.paragraphs[22].layout.len(), 1, "width {width}: quad single line");
        }
    }

    // Alignment sweeps (`Start -> Center -> End`) retain sharing and keep prior snapshot untouched.
    let start_at_644 = expect_paragraphs(ts.layout_text(
        &spec,
        true,
        1.0,
        Some(644.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&cur))),
    ));
    let start_glyphs = glyph_bits(&start_at_644.paragraphs[4].layout);
    let mut aligned = Rc::clone(&start_at_644);
    for align in [Alignment::Center, Alignment::End] {
        aligned = expect_paragraphs(ts.layout_text(
            &spec,
            true,
            1.0,
            Some(644.0),
            align,
            Some(&TextLayout::Paragraphs(Rc::clone(&aligned))),
        ));
        assert_eq!(ts.shaped, shaped_after_drain, "align {align:?}: no cold shaping");
        assert!(!Rc::ptr_eq(&aligned.paragraphs[4].layout, &start_at_644.paragraphs[4].layout));
        for i in (4..12).chain(13..21) {
            assert!(Rc::ptr_eq(&aligned.paragraphs[4].layout, &aligned.paragraphs[i].layout), "align {align:?}: row {i}");
        }
        for i in 22..70 {
            assert!(Rc::ptr_eq(&aligned.paragraphs[22 + (i - 22) % 4].layout, &aligned.paragraphs[i].layout), "align {align:?}: quad {i}");
        }
        assert!(Rc::ptr_eq(&aligned.paragraphs[12].layout, &aligned.paragraphs[70].layout), "align {align:?}: blanks");
    }
    assert_eq!(glyph_bits(&start_at_644.paragraphs[4].layout), start_glyphs, "Start snapshot untouched");
    for (idx, (want_lines, want_glyphs)) in [4usize, 22, 23, 24, 25].into_iter().zip(orig_glyphs) {
        assert_eq!(orig_snap.paragraphs[idx].layout.len(), want_lines, "orig snapshot row {idx} lines untouched");
        assert_eq!(glyph_bits(&orig_snap.paragraphs[idx].layout), want_glyphs, "orig snapshot row {idx} glyphs untouched");
    }
}

#[test]
fn resize_shared_layouts_fractional_scale_and_post_resize_edit_parity() {
    let style = TextStyle::new(14.0, 400.0).lh(19.0);
    for scale in [1.0f32, 1.25, 1.3333334] {
        let quad = pick_non_colliding_quad(style, scale);
        let mut lines: Vec<String> = (0..64)
            .map(|i| match i {
                0..4 => format!("hdr {i}"),
                4..16 => quad[0].clone(),
                16..36 => quad[1 + (i % 2)].clone(),
                _ => format!("tail row {i:03}"),
            })
            .collect();
        let (doc, ranges) = build_doc(&lines);
        let spec = editor_input(&doc, &[], style);
        let (wide_w, wrap_w) = (Some(760.0 * scale), Some(380.0 * scale));

        let mut ts = local_text_system();
        let mut pl = expect_paragraphs(ts.layout_text(&spec, true, scale, wide_w, Alignment::Start, None));
        assert!(pl.waiting(), "scale {scale}: initial wide layout must defer");
        let _ = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(Rc::ptr_eq(&pl.paragraphs[4].layout, &pl.paragraphs[15].layout), "scale {scale}: filled group shares");

        let resized = expect_paragraphs(ts.layout_text(
            &spec,
            true,
            scale,
            wrap_w,
            Alignment::Center,
            Some(&TextLayout::Paragraphs(Rc::clone(&pl))),
        ));
        assert!(resized.paragraphs[4].layout.len() > 1, "scale {scale}: narrowed rows must wrap");
        let zero_frac: Vec<usize> = (4..16).filter(|&i| resized.paragraphs[i].y_frac == 0.0).collect();
        if zero_frac.len() >= 2 {
            for &i in &zero_frac[1..] {
                assert!(Rc::ptr_eq(&resized.paragraphs[zero_frac[0]].layout, &resized.paragraphs[i].layout), "scale {scale}: y_frac==0 row {i} must share");
            }
        }
        if scale == 1.0 {
            assert_eq!(zero_frac.len(), 12, "scale 1.0: all wrapped repeated rows land on integer y and share");
        }

        let mut cold_ts = local_text_system();
        let cold = expect_paragraphs(cold_ts.layout_text(
            &TextInput { by_line: true, ..spec },
            false,
            scale,
            wrap_w,
            Alignment::Center,
            None,
        ));
        let samples = [0, ranges[4].0, ranges[5].0 + 12, ranges[9].0 + 25, ranges[15].1, ranges[22].0 + 10, ranges[63].1];
        let sel_ranges = [
            (ranges[4].0 + 3, ranges[4].1 - 4),
            (ranges[5].0 + 5, ranges[10].0 + 18),
            (ranges[16].0, ranges[25].1),
        ];
        assert_full_parity(&resized, &cold, &samples, &format!("resize-scale-{scale}"));
        assert_lines_and_selection_parity(&resized, &cold, &sel_ranges, &format!("resize-scale-{scale}"));

        // Post-resize middle-row edit detaches only the edited row and matches cold layout bit-for-bit.
        let pre_edit = Rc::clone(&resized);
        let pre_edit_row9 = glyph_bits(&pre_edit.paragraphs[9].layout);
        lines[9] = "MODIFIED middle row after resize with enough text to wrap cleanly here".to_owned();
        let (doc_ed, ranges_ed) = build_doc(&lines);
        let spec_ed = editor_input(&doc_ed, &[], style);
        let edited = expect_paragraphs(ts.layout_text(
            &spec_ed,
            true,
            scale,
            wrap_w,
            Alignment::Center,
            Some(&TextLayout::Paragraphs(Rc::clone(&pre_edit))),
        ));
        assert!(!Rc::ptr_eq(&edited.paragraphs[9].layout, &pre_edit.paragraphs[9].layout));
        assert_eq!(glyph_bits(&pre_edit.paragraphs[9].layout), pre_edit_row9, "scale {scale}: pre-edit snapshot untouched");
        for i in [4usize, 5, 8] {
            assert!(Rc::ptr_eq(&edited.paragraphs[i].layout, &pre_edit.paragraphs[i].layout), "scale {scale}: prefix sibling {i} kept");
        }
        if scale == 1.0 {
            for i in [10usize, 11, 15] {
                assert!(Rc::ptr_eq(&edited.paragraphs[i].layout, &pre_edit.paragraphs[i].layout), "scale 1.0: suffix sibling {i} kept");
            }
        }
        let cold_ed = expect_paragraphs(cold_ts.layout_text(
            &TextInput { by_line: true, ..spec_ed },
            false,
            scale,
            wrap_w,
            Alignment::Center,
            None,
        ));
        let samples_ed = [0, ranges_ed[4].0, ranges_ed[9].0 + 14, ranges_ed[10].0 + 8, ranges_ed[63].1];
        let sel_ed = [(ranges_ed[8].0 + 4, ranges_ed[11].0 + 16), (ranges_ed[9].0, ranges_ed[9].1)];
        assert_full_parity(&edited, &cold_ed, &samples_ed, &format!("post-edit-scale-{scale}"));
        assert_lines_and_selection_parity(&edited, &cold_ed, &sel_ed, &format!("post-edit-scale-{scale}"));
    }
}

#[test]
fn resize_reuse_slot_protection_exclusions_partial_fill_and_gauge_cleanup() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let mono_style = TextStyle::new(14.0, 400.0).family(Family::Mono).lh(20.0);

    // 1. Interleaved unique (`strong_count == 1`) rows never evict the 4 shared rebreak slots.
    let quad = pick_non_colliding_quad(style, 1.0);
    let mut doc_a_lines: Vec<String> = (0..60)
        .map(|i| match i {
            0..4 => format!("hdr {i}"),
            4..24 => quad[(i - 4) % 4].clone(),
            _ => format!("tail {i:03}"),
        })
        .collect();
    let (doc_a, _) = build_doc(&doc_a_lines);
    let mut ts_a = local_text_system();
    let mut pl_a = expect_paragraphs(ts_a.layout_text(&editor_input(&doc_a, &[], style), true, 1.0, Some(760.0), Alignment::Start, None));
    assert!(pl_a.waiting());
    let _ = ts_a.fill_paragraphs_in_place(&mut pl_a, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    let unique_mid: Vec<String> = (0..20)
        .map(|i| format!("UNIQUE_MID_{i:02} alpha beta gamma delta epsilon zeta eta theta"))
        .collect();
    doc_a_lines.splice(12..12, unique_mid);
    let (doc_b, _) = build_doc(&doc_a_lines);
    let spec_b = editor_input(&doc_b, &[], style);
    let mut pl_b = expect_paragraphs(ts_a.layout_text(&spec_b, true, 1.0, Some(760.0), Alignment::Start, Some(&TextLayout::Paragraphs(Rc::clone(&pl_a)))));
    if pl_b.waiting() {
        let _ = ts_a.fill_paragraphs_in_place(&mut pl_b, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    }
    for i in 12..32 {
        assert_eq!(Rc::strong_count(&pl_b.paragraphs[i].layout), 1, "unique middle row {i} must have strong_count == 1");
    }
    for t in 0..4 {
        assert!(Rc::ptr_eq(&pl_b.paragraphs[4 + t].layout, &pl_b.paragraphs[32 + t].layout), "shared template {t} preserved before resize");
    }
    let resized_b = expect_paragraphs(ts_a.layout_text(&spec_b, true, 1.0, Some(388.0), Alignment::Start, Some(&TextLayout::Paragraphs(pl_b))));
    for t in 0..4 {
        assert!(Rc::ptr_eq(&resized_b.paragraphs[4 + t].layout, &resized_b.paragraphs[32 + t].layout), "slot {t} must survive 20 unique rows");
        assert!(Rc::ptr_eq(&resized_b.paragraphs[4 + t].layout, &resized_b.paragraphs[40 + t].layout), "slot {t} tail reuse");
    }

    // 2. Exclusions: `text_indent`, `LineLayout`, `hanging_indent`, `Span`, `Block::Code`/`Quote`, pills, `El::line_widget`.
    let mono_lines: Vec<String> = (0..40).map(|_| "alpha beta gamma delta epsilon zeta eta theta iota".to_owned()).collect();
    let (mono_doc, mono_ranges) = build_doc(&mono_lines);
    let mono_spec = TextInput { by_line: true, ..editor_input(&mono_doc, &[], mono_style) };
    let mut ts_ex = local_text_system();
    let mut base = expect_paragraphs(ts_ex.layout_text(&mono_spec, false, 1.0, Some(640.0), Alignment::Start, None));
    assert!(base.waiting() && !base.paragraphs[0].is_shaped());
    let _ = ts_ex.fill_paragraphs_in_place(&mut base, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert!(Rc::ptr_eq(&base.paragraphs[0].layout, &base.paragraphs[1].layout));

    let r_ind = expect_paragraphs(ts_ex.layout_text(
        &TextInput { text_indent: 24.0, ..mono_spec },
        false,
        1.0,
        Some(400.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&base))),
    ));
    assert!(!Rc::ptr_eq(&r_ind.paragraphs[0].layout, &r_ind.paragraphs[1].layout), "text_indent excludes row 0");
    assert!(Rc::ptr_eq(&r_ind.paragraphs[1].layout, &r_ind.paragraphs[38].layout), "text_indent keeps rows 1..N sharing");

    let lls = [LineLayout::default(), LineLayout { first_line_x: 18.0, wrap_x: 0.0, nowrap: false }];
    let r_ll = expect_paragraphs(ts_ex.layout_text(
        &TextInput { line_layouts: &lls, ..mono_spec },
        false,
        1.0,
        Some(404.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&base))),
    ));
    assert!(!Rc::ptr_eq(&r_ll.paragraphs[1].layout, &r_ll.paragraphs[2].layout), "LineLayout excludes row 1");
    assert!(Rc::ptr_eq(&r_ll.paragraphs[2].layout, &r_ll.paragraphs[38].layout), "plain rows beyond LineLayout share");

    let r_hi = expect_paragraphs(ts_ex.layout_text(
        &TextInput { hanging_indent: HangingIndent::Points(16.0), ..mono_spec },
        false,
        1.0,
        Some(408.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&base))),
    ));
    assert!(!Rc::ptr_eq(&r_hi.paragraphs[2].layout, &r_hi.paragraphs[3].layout), "hanging_indent disables sharing");

    let alias_pair = |pl: &ParagraphLayout, pairs: &[(usize, usize)]| -> Rc<ParagraphLayout> {
        let mut cloned = pl.clone();
        let vec = Rc::make_mut(&mut cloned.paragraphs);
        for &(a, b) in pairs {
            vec[b].layout = Rc::clone(&vec[a].layout);
        }
        Rc::new(cloned)
    };

    let spans = [
        Span::new(mono_ranges[6].0, mono_ranges[6].1).size(20.0),
        Span::new(mono_ranges[7].0, mono_ranges[7].1).size(20.0),
    ];
    let sp_spec = TextInput { by_line: true, ..editor_input(&mono_doc, &spans, style) };
    let sp_prev = alias_pair(&expect_paragraphs(ts_ex.layout_text(&sp_spec, false, 1.0, Some(640.0), Alignment::Start, None)), &[(6, 7), (10, 11)]);
    let sp_res = expect_paragraphs(ts_ex.layout_text(&sp_spec, false, 1.0, Some(412.0), Alignment::Start, Some(&TextLayout::Paragraphs(sp_prev))));
    assert!(!Rc::ptr_eq(&sp_res.paragraphs[6].layout, &sp_res.paragraphs[7].layout), "Span excludes spanned rows");
    assert!(Rc::ptr_eq(&sp_res.paragraphs[10].layout, &sp_res.paragraphs[11].layout), "unspanned rows share");

    let mut blocks = vec![Block::Paragraph; 40];
    blocks[6] = Block::Code;
    blocks[7] = Block::Code;
    blocks[8] = Block::Quote;
    blocks[9] = Block::Quote;
    let blk_spec = TextInput { by_line: true, blocks: &blocks, ..editor_input(&mono_doc, &[], style) };
    let blk_prev = alias_pair(&expect_paragraphs(ts_ex.layout_text(&blk_spec, false, 1.0, Some(640.0), Alignment::Start, None)), &[(6, 7), (8, 9), (10, 11)]);
    let blk_res = expect_paragraphs(ts_ex.layout_text(&blk_spec, false, 1.0, Some(416.0), Alignment::Start, Some(&TextLayout::Paragraphs(blk_prev))));
    assert!(!Rc::ptr_eq(&blk_res.paragraphs[6].layout, &blk_res.paragraphs[7].layout), "Block::Code excluded");
    assert!(!Rc::ptr_eq(&blk_res.paragraphs[8].layout, &blk_res.paragraphs[9].layout), "Block::Quote excluded");
    assert!(Rc::ptr_eq(&blk_res.paragraphs[10].layout, &blk_res.paragraphs[11].layout), "Block::Paragraph shares");

    let pills = [
        PillChip { start: mono_ranges[6].0 as u32, end: (mono_ranges[6].0 + 5) as u32, icon: None, icon_anim_rate: None, icon_playback: None, image: None, bg: None, fg: None, ring: None, radius: None, pad_x: None, margin_x: None, bare: None },
        PillChip { start: mono_ranges[7].0 as u32, end: (mono_ranges[7].0 + 5) as u32, icon: None, icon_anim_rate: None, icon_playback: None, image: None, bg: None, fg: None, ring: None, radius: None, pad_x: None, margin_x: None, bare: None },
    ];
    let pill_spec = TextInput { by_line: true, pills: &pills, ..editor_input(&mono_doc, &[], style) };
    let pill_prev = alias_pair(&expect_paragraphs(ts_ex.layout_text(&pill_spec, false, 1.0, Some(640.0), Alignment::Start, None)), &[(6, 7), (10, 11)]);
    let pill_res = expect_paragraphs(ts_ex.layout_text(&pill_spec, false, 1.0, Some(420.0), Alignment::Start, Some(&TextLayout::Paragraphs(pill_prev))));
    assert!(!Rc::ptr_eq(&pill_res.paragraphs[6].layout, &pill_res.paragraphs[7].layout), "pills exclude pilled rows");
    assert!(!Rc::ptr_eq(&pill_res.paragraphs[10].layout, &pill_res.paragraphs[11].layout), "pills disable pass sharing");

    let widgets = [
        LineWidgetRun { at: mono_ranges[6].0 as u32, height: 16.0, child: 0, auto: false },
        LineWidgetRun { at: mono_ranges[7].0 as u32, height: 16.0, child: 1, auto: false },
    ];
    let w_spec = TextInput { by_line: true, line_widgets: &widgets, ..editor_input(&mono_doc, &[], style) };
    let w_prev = alias_pair(&expect_paragraphs(ts_ex.layout_text(&w_spec, false, 1.0, Some(640.0), Alignment::Start, None)), &[(6, 7), (10, 11)]);
    let w_res = expect_paragraphs(ts_ex.layout_text(&w_spec, false, 1.0, Some(424.0), Alignment::Start, Some(&TextLayout::Paragraphs(w_prev))));
    assert!(!Rc::ptr_eq(&w_res.paragraphs[6].layout, &w_res.paragraphs[7].layout), "line_widget excludes widget rows");
    assert!(Rc::ptr_eq(&w_res.paragraphs[10].layout, &w_res.paragraphs[11].layout), "plain rows without line_widgets share");

    // 3. Partial-fill (`waiting() == true`) resize `cache_cost_fast` parity & clean tracker/gauge release.
    run_partial_fill_resize_gauge_check(false);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let exe = std::env::current_exe().expect("test binary path");
        let child = std::process::Command::new(&exe)
            .args(["paragraphs::fill_reuse_tests::child_partial_fill_resize_layouts_gauge_zero", "--exact", "--nocapture"])
            .env(REBREAK_GAUGE_CHILD_ENV, "1")
            .output()
            .expect("spawn isolated gauge child test");
        let stdout = String::from_utf8_lossy(&child.stdout);
        let stderr = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success() && stdout.contains("1 passed"), "isolated LAYOUTS_GAUGE child failed:\n{stdout}\n{stderr}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
const REBREAK_GAUGE_CHILD_ENV: &str = "RUNE_TEXT_TEST_REBREAK_GAUGE_CHILD";

fn run_partial_fill_resize_gauge_check(isolated_process: bool) {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let part_lines: Vec<String> = (0..120)
        .map(|i| match i {
            0..4 => format!("hdr {i}"),
            4..24 => "PARTIAL_A status=healthy pipeline=rebreak batch=steady frame=active ok".to_owned(),
            24..96 => "PARTIAL_B status=healthy pipeline=rebreak batch=steady frame=active ok".to_owned(),
            _ => format!("tail {i:03}"),
        })
        .collect();
    let (part_doc, _) = build_doc(&part_lines);
    let part_spec = editor_input(&part_doc, &[], style);
    let mut ts_p = local_text_system();
    let mut pl_p = expect_paragraphs(ts_p.layout_text(&part_spec, true, 1.0, Some(760.0), Alignment::Start, None));
    assert!(pl_p.waiting());
    let lh = pl_p.waiting_ascii().expect("ascii").height;
    let _ = ts_p.fill_paragraphs_in_place(&mut pl_p, Duration::MAX, (4.0 * lh, 23.5 * lh), 0.0);
    assert!(pl_p.waiting() && Rc::ptr_eq(&pl_p.paragraphs[4].layout, &pl_p.paragraphs[23].layout));
    let resized_p = expect_paragraphs(ts_p.layout_text(
        &part_spec,
        true,
        1.0,
        Some(644.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(pl_p)),
    ));
    assert!(resized_p.waiting(), "partial-fill resize at 644 must keep waiting tail runs");
    assert!(Rc::ptr_eq(&resized_p.paragraphs[4].layout, &resized_p.paragraphs[23].layout), "partial-fill resize keeps shared rows");
    assert_eq!(resized_p.cache_cost_fast(), resized_p.cache_cost_parts_uncounted().0, "partial-fill resize cache_cost_fast parity");
    if procwatch::gauges_enabled() {
        let active_bytes = ts_p.paragraphs.tracked_active_bytes();
        assert!(active_bytes > 0);
        assert!(crate::layout::cache::LAYOUTS_GAUGE.get() >= active_bytes as i64);
    }
    drop(resized_p);
    ts_p.last_paragraphs = None;
    ts_p.paragraphs.clear();
    ts_p.layouts.clear();
    ts_p.paragraphs.prune_detached();
    assert_eq!(ts_p.paragraphs.tracked_active_bytes(), 0);
    assert_eq!(ts_p.paragraphs.detached_bytes(), 0);
    assert_eq!(ts_p.paragraphs.detached_count(), 0);
    assert_eq!(ts_p.paragraphs.detached_gauge_bytes(), 0);
    if isolated_process && procwatch::gauges_enabled() {
        let empty_map_bytes = (ts_p.paragraphs.map_bytes() + ts_p.layouts.map_bytes()) as i64;
        assert_eq!(crate::layout::cache::LAYOUTS_GAUGE.get(), empty_map_bytes, "only empty cache maps remain before drop");
    }
    drop(ts_p);
    if isolated_process {
        assert_eq!(crate::layout::cache::LAYOUTS_GAUGE.get(), 0, "process-wide LAYOUTS_GAUGE must return to 0 after clear and drop");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn child_partial_fill_resize_layouts_gauge_zero() {
    if std::env::var_os(REBREAK_GAUGE_CHILD_ENV).is_none() {
        return;
    }
    run_partial_fill_resize_gauge_check(true);
}
