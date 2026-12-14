//! Tests for pass-local reuse of repeated non-empty lines during deferred paragraph fill (#7411).

use std::time::Duration;

use parley::layout::Affinity;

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

fn glyph_bits(l: &Layout<Ink>) -> Vec<u32> {
    let mut out = Vec::new();
    for line in l.lines() {
        for item in line.items() {
            if let parley::PositionedLayoutItem::GlyphRun(run) = item {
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
    for (i, (a, b)) in actual.paragraphs.iter().zip(expected.paragraphs.iter()).enumerate() {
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
            let ha = fa.hit(ca.x0 as f32 + 1.0, ((ca.y0 + ca.y1) * 0.5) as f32);
            let he = fe.hit(ce.x0 as f32 + 1.0, ((ce.y0 + ce.y1) * 0.5) as f32);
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
    assert_eq!(ts_fb.glyph_cache.len(), 1);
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
        Some(&TextLayout::Paragraphs(pl_part)),
    ));
    assert!(rebuilt.waiting());
    assert_eq!(rebuilt.cache_cost_fast(), rebuilt.cache_cost_parts_uncounted().0, "fallback rebuild cost_stats parity");
    assert_eq!(ts_fb.glyph_cache.len(), 1, "retire_superseded must not evict glyph quads of surviving shared siblings");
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

    // Verify shared Rc<Layout<Ink>>s are charged ONCE, not 10x per group.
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
