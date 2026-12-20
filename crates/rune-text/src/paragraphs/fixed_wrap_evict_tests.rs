//! Deterministic parity and eviction tests for fixed-pitch wrapped/tab waiting deferral
//! (`fixed_wrap.rs`, `flow/waiting_wrap.rs`) and `RUN_LINES`-coalesced off-screen eviction
//! (`evict.rs`).

use std::num::NonZeroU8;
use std::rc::Rc;
use std::time::Duration;

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_input<'a>(
    content: &'a str,
    style: TextStyle,
    tab_cols: u8,
    wrap_anywhere: bool,
) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        mono_tab_columns: NonZeroU8::new(tab_cols).expect("non-zero tab width"),
        wrap_anywhere,
        ..TextInput::plain(content, &[], style)
    }
}

fn unwrap_pl(tl: TextLayout) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(p) => p,
        _ => panic!("expected ParagraphLayout"),
    }
}

fn drain_clone(pl: &Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let mut out = Rc::clone(pl);
    if out.waiting() {
        let moved = ts.fill_paragraphs_in_place(&mut out, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(moved.is_some(), "fill_paragraphs_in_place must process waiting layout");
        assert!(!out.waiting(), "drain must settle every waiting paragraph");
    }
    out
}

fn assert_bb_close(a: BoundingBox, b: BoundingBox, x_tol: f32, y_tol: f32, label: &str) {
    assert!(
        (a.x0 - b.x0).abs() <= x_tol && (a.x1 - b.x1).abs() <= x_tol,
        "{label}: x mismatch waiting={a:?} drained={b:?}"
    );
    assert!(
        (a.y0 - b.y0).abs() <= y_tol && (a.y1 - b.y1).abs() <= y_tol,
        "{label}: y mismatch waiting={a:?} drained={b:?}"
    );
}

fn make_wrapped_tab_doc(count: usize, sep: &str) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            doc.push_str(sep);
        }
        let s = doc.len();
        match i % 6 {
            0 => doc.push_str(&format!("\tlet v{i:03} = alpha_beta_gamma + delta_epsilon - zeta;")),
            1 => doc.push_str(&format!("a\tb\t\tc wrap line {i:03} with\ttabs\tafter\tsoftwrap   ")),
            2 => doc.push_str(&format!("hyphen a-1 -2\t-3 foo(bar[baz]) line {i:03}")),
            3 => doc.push_str(&format!("unbreakable_{i:03}_{}", "abcdefghij".repeat(4))),
            4 => doc.push_str(&format!("   leading spaces {i:03} then trailing spaces    ")),
            _ => doc.push_str(&format!("short {i:03}")),
        }
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

#[test]
fn fixed_pitch_wrapped_and_tab_waiting_matches_drained_oracle_across_matrix() {
    let scales = [1.0f32, 1.25, 1.333, 2.0];
    let tabs = [2u8, 4, 8];
    let wrap_modes = [false, true];
    let seps = ["\n", "\r\n"];

    for &scale in &scales {
        for &tab_cols in &tabs {
            for &wrap_anywhere in &wrap_modes {
                for &sep in &seps {
                    let sep_name = if sep == "\n" { "lf" } else { "crlf" };
                    let label = format!("s={scale} t={tab_cols} wa={wrap_anywhere} {sep_name}");
                    let (doc, ranges) = make_wrapped_tab_doc(80, sep);
                    let style = TextStyle::new(13.0, 400.0).mono().lh(18.0);
                    let max_w = Some(150.0 * scale);
                    let spec = editor_input(&doc, style, tab_cols, wrap_anywhere);

                    let mut ts = local_text_system();
                    let pl = unwrap_pl(ts.layout_text(&spec, true, scale, max_w, Alignment::Start, None));
                    assert!(pl.waiting(), "{label}: wrapped mono input must retain waiting runs");
                    assert!(
                        pl.paragraphs.iter().any(|p| !p.is_shaped() && p.is_run()),
                        "{label}: waiting wrapped lines must pack into is_run() records"
                    );
                    assert!(
                        !TextFlow::Paragraphs(&pl).piece_at(ranges[40].0).shaped,
                        "{label}: interior wrapped/tab line must stay unshaped"
                    );

                    // Fill must not move waiting heights.
                    let mut filled_check = Rc::clone(&pl);
                    let mut ts_fill = local_text_system();
                    let moved = ts_fill
                        .fill_paragraphs_in_place(&mut filled_check, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
                        .expect("fill");
                    assert!(!moved, "{label}: filling fixed-pitch waiting wrap must not shift height");
                    assert!(!filled_check.waiting());

                    let drained = drain_clone(&pl);
                    assert!(
                        (pl.height - drained.height).abs() <= 1e-2,
                        "{label}: height mismatch waiting={} drained={}",
                        pl.height,
                        drained.height
                    );
                    assert_eq!(
                        pl.total_visual_lines(),
                        drained.total_visual_lines(),
                        "{label}: visual line count mismatch"
                    );
                    assert!(
                        (pl.width - drained.width).abs() <= 0.05,
                        "{label}: width mismatch waiting={} drained={}",
                        pl.width,
                        drained.width
                    );
                    assert!(
                        (pl.full_width - drained.full_width).abs() <= 0.05,
                        "{label}: full_width mismatch waiting={} drained={}",
                        pl.full_width,
                        drained.full_width
                    );

                    let (wf, df) = (TextFlow::Paragraphs(&pl), TextFlow::Paragraphs(&drained));
                    let mut saw_soft_wrap = false;
                    for &(ls, le) in &ranges[30..36] {
                        let p = wf.piece_at(ls);
                        assert!(!p.shaped, "{label}: test row {ls}..{le} must be waiting");
                        for at in ls..=le {
                            let up_d = df.visual_line(at, Affinity::Upstream);
                            let dn_d = df.visual_line(at, Affinity::Downstream);
                            let is_soft = up_d != dn_d;
                            saw_soft_wrap |= is_soft;
                            if !is_soft && at != ls && at != le && (at - ls) % 7 != 0 {
                                continue;
                            }
                            for side in [Affinity::Upstream, Affinity::Downstream] {
                                assert_eq!(
                                    wf.visual_line(at, side),
                                    df.visual_line(at, side),
                                    "{label} at={at} side={side:?}: visual_line"
                                );
                                assert_bb_close(
                                    wf.caret(at, side, 1.5),
                                    df.caret(at, side, 1.5),
                                    0.05,
                                    1e-2,
                                    &format!("{label} at={at} side={side:?}: caret"),
                                );
                                let (wb0, wb1) = wf.line_bounds(at, side);
                                let (db0, db1) = df.line_bounds(at, side);
                                assert!(
                                    (wb0 - db0).abs() <= 1e-2 && (wb1 - db1).abs() <= 1e-2,
                                    "{label} at={at} side={side:?}: line_bounds ({wb0},{wb1}) vs ({db0},{db1})"
                                );
                                assert_eq!(
                                    wf.line_edge_with_affinity(at, side, false),
                                    df.line_edge_with_affinity(at, side, false),
                                    "{label} at={at} side={side:?}: line_edge start"
                                );
                                assert_eq!(
                                    wf.line_edge_with_affinity(at, side, true),
                                    df.line_edge_with_affinity(at, side, true),
                                    "{label} at={at} side={side:?}: line_edge end"
                                );
                            }
                        }
                        // Exercise range_boxes, line_span, and hit-testing across each sample line.
                        let mid = ls + (le - ls) / 2;
                        let wr = wf.range_boxes_with_lines(ls, mid, false);
                        let dr = df.range_boxes_with_lines(ls, mid, false);
                        assert_eq!(wr.len(), dr.len(), "{label}: range_boxes len for {ls}..{mid}");
                        for (k, (wb, db)) in wr.iter().zip(&dr).enumerate() {
                            assert_eq!(wb.2, db.2, "{label}: range_box line {k}");
                            assert_bb_close(wb.0, db.0, 0.05, 1e-2, &format!("{label}: range_box {k}"));
                        }
                        let (ws, ds) = (wf.line_span(ls, le, 0.0), df.line_span(ls, le, 0.0));
                        match (ws, ds) {
                            (Some((a0, a1)), Some((b0, b1))) => assert!(
                                (a0 - b0).abs() <= 1e-2 && (a1 - b1).abs() <= 1e-2,
                                "{label}: line_span mismatch ({a0},{a1}) vs ({b0},{b1})"
                            ),
                            _ => assert_eq!(ws.is_some(), ds.is_some(), "{label}: line_span presence"),
                        }
                        let cb = df.caret(mid, Affinity::Downstream, 0.0);
                        let y_mid = (cb.y0 + cb.y1) * 0.5;
                        for x in [-4.0, 0.0, cb.x0 + 1.0, 400.0 * scale] {
                            let wh = wf.hit(x, y_mid);
                            let dh = df.hit(x, y_mid);
                            assert_eq!(
                                (wh.index, wh.side),
                                (dh.index, dh.side),
                                "{label} hit({x}, {y_mid})"
                            );
                        }
                    }
                    assert!(saw_soft_wrap, "{label}: fixture must exercise soft-wrap boundaries");

                    // Cross-paragraph move_line_strict across wrapped waiting run.
                    let probe = ranges[33].0 + 4;
                    for down in [true, false] {
                        let wm = wf.move_line_strict(probe, Affinity::Downstream, down, None);
                        let dm = df.move_line_strict(probe, Affinity::Downstream, down, None);
                        assert_eq!(wm.map(|(i, a, _)| (i, a)), dm.map(|(i, a, _)| (i, a)), "{label} move_line down={down}");
                    }

                    // Verify `for_each_waiting_a11y_line` handles every fixed-wrap piece and covers the doc.
                    let mut saw_handled = false;
                    for piece in wf.pieces() {
                        if !piece.shaped {
                            let handled = pl.for_each_waiting_a11y_line(&piece, |_, _, _, _, _, _, _, _| true);
                            assert_eq!(handled, pl.paragraphs[piece.index].is_fixed_wrap(), "{label}: a11y handler mismatch");
                            saw_handled |= handled;
                        }
                    }
                    assert!(saw_handled, "{label}: fixed-wrap waiting piece must stream a11y lines");
                    assert_eq!(a11y_piece_coverage(&pl, &doc, &label), doc.len(), "{label}: a11y line sum must equal content.len()");
                }
            }
        }
    }
}

#[test]
fn readonly_by_line_keeps_wrapped_lines_eager_for_a11y_safety() {
    let (doc, _) = make_wrapped_tab_doc(80, "\n");
    let style = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let spec = TextInput { by_line: true, ..editor_input(&doc, style, 4, false) };
    let mut ts = local_text_system();
    let pl = unwrap_pl(ts.layout_text(&spec, false, 1.0, Some(150.0), Alignment::Start, None));
    assert!(
        pl.paragraphs.iter().any(|p| p.is_shaped() && p.layout.len() > 1),
        "read-only by_line must continue shaping wrapped fixed-pitch lines eagerly"
    );
}

#[test]
fn eviction_reattaches_lazy_coalesces_runs_materializes_shifts_and_keeps_narrow_zero_rescan() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0).mono().lh(20.0);
    let mut doc: String = (0..1_600).map(|i| format!("row {i:08} ok")).collect::<Vec<_>>().join("\n");
    let model = 9_901u64;
    let h0 = keying::fx_hash_bytes(doc.as_bytes());
    ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, 1, h0, None);
    let spec0 = editor_input(&doc, style, 4, false);
    let mut pl = unwrap_pl(ts.layout_text_owned(&spec0, true, 1.0, Some(760.0), Alignment::Start, None));
    assert!(pl.waiting());

    // Fully settle so `pl.lazy` becomes `None`.
    let moved = ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
    assert_eq!(moved, Some(false));
    assert!(!pl.waiting());
    assert_eq!(pl.paragraphs.len(), 1_600);

    // Prepend 2 lines so `Keyed::shifts` is active before eviction.
    let prefix = "prepended 0\nprepended 1\n";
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
    let spec1 = editor_input(&doc, style, 4, false);
    let mut pl = unwrap_pl(ts.layout_text_owned(
        &spec1,
        true,
        1.0,
        Some(760.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl)),
    ));
    assert!(!pl.waiting());
    assert!(pl.shift_span_count() > 0, "prepend must produce pending ShiftTable spans");

    // External Rc holder blocks in-place eviction.
    let held = Rc::clone(&pl);
    let keep_rows = (15_000.0, 15_400.0);
    assert!(!ts.evict_offscreen_paragraphs_in_place(&mut pl, &doc, keep_rows, &[], Duration::MAX));
    drop(held);

    // Now evict everything outside `keep_rows` with zero pinned bytes: > 256 shaped -> async retire queue.
    assert!(ts.evict_offscreen_paragraphs_in_place(&mut pl, &doc, keep_rows, &[], Duration::MAX));
    assert!(pl.waiting(), "eviction must re-attach Rc<Lazy> after settling");
    assert!(ts.has_retired_paragraphs(), "evicting > RETIRE_SYNC_SHAPED_CAP must enqueue retired vec");
    while ts.step_retired_paragraphs(Duration::from_millis(50)) {}
    assert!(!ts.has_retired_paragraphs());
    assert!(
        pl.paragraphs.iter().any(|p| !p.is_shaped() && p.is_run()),
        "evicted rows must coalesce into packed is_run() records"
    );
    assert!(
        pl.paragraphs.len() < 120,
        "1,602 rows with 400 px kept band must coalesce well below 120 records (got {})",
        pl.paragraphs.len()
    );
    assert_eq!(pl.cache_cost_fast(), pl.cache_cost_parts_uncounted().0);
    if let Some(k) = pl.keyed.as_ref() {
        assert_eq!(k.cost_units.get() as usize, pl.cache_cost_parts_uncounted().0);
        assert_eq!((k.width_top2, k.full_width_top2), types::Top2Width::scan_paragraphs_uncounted(&pl.paragraphs));
    }
    assert!(!ParagraphLayout::has_evictable_offscreen(&pl, keep_rows, &[]));

    // Narrowing at the same scale skips all short evicted runs with 0 rescans.
    let _ = layout::take_rebreak_run_rescans();
    let pl_narrow = unwrap_pl(ts.layout_text_owned(
        &spec1,
        true,
        1.0,
        Some(389.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl)),
    ));
    assert_eq!(layout::take_rebreak_run_rescans(), 0, "short coalesced runs must narrow with 0 rescans");
    assert!(pl_narrow.waiting());

    // Draining after eviction matches a cold layout.
    let drained = drain_clone(&pl_narrow);
    let mut ts_cold = local_text_system();
    let cold = drain_clone(&unwrap_pl(ts_cold.layout_text(&spec1, true, 1.0, Some(389.0), Alignment::Start, None)));
    assert_eq!(drained.height.to_bits(), cold.height.to_bits());
    assert_eq!(drained.paragraphs.len(), cold.paragraphs.len());
}

#[test]
fn display_scale_change_rekeys_wrapped_mono_runs_without_shaping_offscreen() {
    let (doc, _) = make_wrapped_tab_doc(1_200, "\n");
    let style = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let spec = editor_input(&doc, style, 4, false);
    let mut ts = local_text_system();

    let pl_2x = unwrap_pl(ts.layout_text_owned(&spec, true, 2.0, Some(220.0 * 2.0), Alignment::Start, None));
    assert!(pl_2x.waiting());

    let shaped_before = ts.shaped;
    let pl_frac = unwrap_pl(ts.layout_text_owned(
        &spec,
        true,
        1.333,
        Some(220.0 * 1.333),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_2x)),
    ));
    let shaped_delta = ts.shaped - shaped_before;
    assert!(pl_frac.waiting(), "scale change 2.0 -> 1.333 must keep off-screen wrapped runs waiting");
    assert!(
        shaped_delta <= 40,
        "scale change must only shape eager edges + AsciiLine probe (shaped {shaped_delta} of 1,200)"
    );
    let drained = drain_clone(&pl_frac);
    assert!((pl_frac.height - drained.height).abs() <= 1e-2);
    assert_eq!(pl_frac.total_visual_lines(), drained.total_visual_lines());
}

fn a11y_piece_coverage(pl: &ParagraphLayout, doc: &str, label: &str) -> usize {
    let mut covered = 0usize;
    let mut prev_end = 0usize;
    for piece in TextFlow::Paragraphs(pl).pieces() {
        if !piece.shaped {
            let mut local_end = piece.start;
            let handled = pl.for_each_waiting_a11y_line(&piece, |s, e, _, sw, _, _, _, _| {
                assert_eq!(s, local_end, "{label}: gap inside waiting piece");
                let br = if sw {
                    0
                } else if doc.as_bytes().get(e..e + 2) == Some(b"\r\n") {
                    2
                } else {
                    usize::from(doc.as_bytes().get(e) == Some(&b'\n'))
                };
                covered += (e - s) + br;
                local_end = e + br;
                true
            });
            if !handled {
                let mut at = piece.start;
                for raw in doc.get(piece.start..piece.end).unwrap_or_default().split('\n') {
                    let words = if at + raw.len() < piece.end { raw.strip_suffix('\r').unwrap_or(raw) } else { raw };
                    let (ls, le) = (at, at + words.len());
                    let br = if doc.as_bytes().get(le..le + 2) == Some(b"\r\n") { 2 } else { usize::from(doc.as_bytes().get(le) == Some(&b'\n')) };
                    assert_eq!(ls, local_end, "{label}: gap inside plain waiting piece");
                    covered += (le - ls) + br;
                    local_end = le + br;
                    at += raw.len() + 1;
                }
            }
            prev_end = local_end;
        } else {
            let br = if doc.as_bytes().get(piece.end..piece.end + 2) == Some(b"\r\n") { 2 } else { usize::from(doc.as_bytes().get(piece.end) == Some(&b'\n')) };
            assert_eq!(piece.start, prev_end, "{label}: gap before shaped piece");
            covered += (piece.end - piece.start) + br;
            prev_end = piece.end + br;
        }
    }
    covered
}

#[test]
fn adding_layout_span_disables_fixed_wrap_without_dropping_rows_or_a11y_coverage() {
    let (doc, _) = make_wrapped_tab_doc(120, "\n");
    let style = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let max_w = Some(150.0);
    let model = 42_077u64;
    let hash = keying::fx_hash_bytes(doc.as_bytes());

    for &owned in &[true, false] {
        let label = if owned { "span-owned" } else { "span-borrowed" };
        let mut ts = local_text_system();
        ParagraphLayout::note_edit_hint(doc.as_ptr().addr(), doc.len(), model, 1, hash, None);
        let spec0 = editor_input(&doc, style, 4, false);
        let pl0 = unwrap_pl(ts.layout_text_owned(&spec0, true, 1.0, max_w, Alignment::Start, None));
        assert!(pl0.waiting(), "{label}: initial doc must be waiting");
        assert!(
            pl0.paragraphs.iter().any(|p| !p.is_shaped() && p.is_fixed_wrap() && p.lines > 1),
            "{label}: initial doc must contain packed fixed-wrap waiting run"
        );

        let spans = [Span::new(0, 5).size(18.0)];
        let spec1 = TextInput { spans: &spans, ..spec0 };
        let pl1 = if owned {
            unwrap_pl(ts.layout_text_owned(&spec1, true, 1.0, max_w, Alignment::Start, Some(TextLayout::Paragraphs(pl0))))
        } else {
            let prev = TextLayout::Paragraphs(pl0);
            unwrap_pl(ts.layout_text(&spec1, true, 1.0, max_w, Alignment::Start, Some(&prev)))
        };
        assert!(
            pl1.paragraphs.iter().all(|p| !p.is_fixed_wrap()),
            "{label}: adding a layout span must not retain stale fixed-wrap waiting runs"
        );
        assert!(
            pl1.lazy.as_deref().is_none_or(|l| !l.has_fixed_wrap_runs),
            "{label}: cleared layout must reset has_fixed_wrap_runs so later edits stay O(1)"
        );
        assert_eq!(a11y_piece_coverage(&pl1, &doc, label), doc.len(), "{label}: pre-drain a11y coverage");

        let mut partial = Rc::clone(&pl1);
        let _ = ts.fill_paragraphs_in_place(&mut partial, Duration::MAX, (0.0, 200.0), 0.0);
        let drained = drain_clone(&partial);
        assert_eq!(drained.paragraphs.len(), 120, "{label}: zero rows may be dropped");
        assert_eq!(a11y_piece_coverage(&drained, &doc, label), doc.len(), "{label}: drained a11y coverage");

        let mut ts_cold = local_text_system();
        let cold = drain_clone(&unwrap_pl(ts_cold.layout_text(&spec1, true, 1.0, max_w, Alignment::Start, None)));
        assert_eq!(drained.height.to_bits(), cold.height.to_bits(), "{label}: height parity");
        assert_eq!(drained.total_visual_lines(), cold.total_visual_lines(), "{label}: visual line parity");
    }
}

#[test]
fn eviction_cursor_settles_on_non_ascii_under_zero_budget_and_missing_ascii_line() {
    let mut ts = local_text_system();
    let style = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let doc: String = (0..1_000).map(|i| format!("café résumé naïve 日本語 {i:04}")).collect::<Vec<_>>().join("\n");
    let spec = editor_input(&doc, style, 4, false);
    let mut pl = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(360.0), Alignment::Start, None));
    assert!(!pl.waiting(), "non-ASCII lines are shaped eagerly");

    let keep_rows = (16_000.0, 16_200.0);
    let mut calls = 0usize;
    while ParagraphLayout::has_evictable_offscreen(&pl, keep_rows, &[]) {
        let evicted = ts.evict_offscreen_paragraphs_in_place(&mut pl, &doc, keep_rows, &[], Duration::ZERO);
        assert!(!evicted, "non-ASCII paragraphs must not be evicted");
        calls += 1;
        assert!(calls <= 32, "monotonic eviction cursor must finish 1,000 non-ASCII lines in <= 32 zero-budget calls");
    }
    assert!(calls >= 1 && calls <= 20, "expected bounded chunked scan (got {calls} calls)");
    assert!(!ParagraphLayout::has_evictable_offscreen(&pl, keep_rows, &[]));
}

#[test]
fn waiting_wrap_running_f64_cursor_matches_drained_across_500_wrapped_lines() {
    let (doc, ranges) = make_wrapped_tab_doc(500, "\n");
    let style = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let scale = 1.333f32;
    let max_w = Some(140.0 * scale);
    let spec = editor_input(&doc, style, 4, false);
    let mut ts = local_text_system();
    let pl = unwrap_pl(ts.layout_text(&spec, true, scale, max_w, Alignment::Start, None));
    let drained = drain_clone(&pl);
    let (wf, df) = (TextFlow::Paragraphs(&pl), TextFlow::Paragraphs(&drained));
    for idx in [10usize, 120, 250, 400, 470] {
        let at = ranges[idx].0;
        assert_bb_close(wf.caret(at, Affinity::Downstream, 1.0), df.caret(at, Affinity::Downstream, 1.0), 0.05, 1e-2, &format!("row {idx}"));
        assert_eq!(wf.visual_line(at, Affinity::Downstream), df.visual_line(at, Affinity::Downstream), "row {idx}");
    }
}

#[test]
fn fixed_wrap_bounded_midword_defer_matches_drained_and_fails_closed() {
    let style = TextStyle::new(13.0, 400.0).lh(17.5);
    let make_code_doc = |count: usize, pad: bool| {
        let mut doc = String::new();
        let mut ranges = Vec::with_capacity(count);
        for i in 0..count {
            if i > 0 {
                doc.push('\n');
            }
            let s = doc.len();
            let mut row = format!("let row_{i:06} = buffer.get(index).map(|x| x + 1);");
            if pad {
                while row.len() < 63 {
                    row.push(' ');
                }
            }
            doc.push_str(&row);
            ranges.push((s, doc.len()));
        }
        (doc, ranges)
    };
    let (padded_doc, padded_ranges) = make_code_doc(160, true);
    let (unpadded_doc, unpadded_ranges) = make_code_doc(160, false);

    // 1. Differential parity across #9973 window widths (both inner width minus 16 pt TextArea
    //    padding and raw pt widths) and scales 1.0 / 1.25 / 1.333, asserting deferral at 128 and
    //    160 pt (1.333x) where `buffer.get(index).map(|x|` breaks mid-word.
    let mut deferred_128 = false;
    let mut deferred_160 = false;
    for (label_doc, doc, ranges) in [
        ("pad", &padded_doc, &padded_ranges),
        ("raw", &unpadded_doc, &unpadded_ranges),
    ] {
        for &scale in &[1.0_f32, 1.25, 1.333] {
            for &win_pt in &[128.0_f32, 156.0, 160.0, 175.0, 1100.0] {
                for &pad_pt in &[0.0_f32, 16.0] {
                    let mw = (win_pt - pad_pt) * scale;
                    let spec = editor_input(doc, style, 4, true);
                    let mut ts = local_text_system();
                    let pl = unwrap_pl(ts.layout_text(&spec, true, scale, Some(mw), Alignment::Start, None));
                    let (ms, me) = ranges[80];
                    let is_def = !pl.piece_at(ms).shaped;
                    if label_doc == "pad" && scale == 1.333 && pad_pt == 16.0 {
                        if win_pt == 128.0 {
                            deferred_128 |= is_def;
                        }
                        if win_pt == 160.0 {
                            deferred_160 |= is_def;
                        }
                    }
                    let drained = drain_clone(&pl);
                    let tag = format!("{label_doc} s={scale} w={win_pt}-{pad_pt}");
                    assert_eq!(pl.total_visual_lines(), drained.total_visual_lines(), "{tag}: lines");
                    assert_eq!(pl.height.to_bits(), drained.height.to_bits(), "{tag}: height");
                    assert!(
                        pl.width >= drained.width,
                        "{tag}: provisional width {} < drained {}",
                        pl.width,
                        drained.width
                    );
                    if is_def {
                        let mut fill_pl = Rc::clone(&pl);
                        let mut fill_ts = local_text_system();
                        assert_ne!(
                            fill_ts.fill_paragraphs_in_place(&mut fill_pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY),
                            Some(true),
                            "{tag}: fill must not move certified height"
                        );
                    }
                    if is_def {
                        let (wf, df) = (TextFlow::Paragraphs(&pl), TextFlow::Paragraphs(&drained));
                        for at in ms..=me {
                            for side in [Affinity::Upstream, Affinity::Downstream] {
                                assert_eq!(wf.visual_line(at, side), df.visual_line(at, side), "{tag} at={at} {side:?}");
                                let (wc, dc) = (wf.caret(at, side, 1.5), df.caret(at, side, 1.5));
                                assert!((wc.x0 - dc.x0).abs() <= 1e-4, "{tag} at={at} {side:?}: {} vs {}", wc.x0, dc.x0);
                                assert_eq!(wc.y0.to_bits(), dc.y0.to_bits(), "{tag} at={at} {side:?}: y0");
                            }
                        }
                        let mut seen_vl = Vec::new();
                        for at in ms..=me {
                            let vl = df.visual_line(at, Affinity::Downstream);
                            if seen_vl.contains(&vl) {
                                continue;
                            }
                            seen_vl.push(vl);
                            let (y0, y1) = wf.line_bounds(at, Affinity::Downstream);
                            let ym = 0.5 * (y0 + y1);
                            let mut x = 0.0_f32;
                            while x <= mw + 16.0 {
                                let (wh, dh) = (wf.hit(x, ym), df.hit(x, ym));
                                assert_eq!((wh.index, wh.side), (dh.index, dh.side), "{tag} vl={vl:?} hit x={x}");
                                x += 4.0;
                            }
                        }
                        let (wb, db) = (wf.range_boxes(ms + 2, me - 2, false), df.range_boxes(ms + 2, me - 2, false));
                        assert_eq!(wb.len(), db.len(), "{tag} range len");
                        for (w, d) in wb.iter().zip(&db) {
                            assert!((w.0.x0 - d.0.x0).abs() <= 1e-4 && (w.0.x1 - d.0.x1).abs() <= 1e-4, "{tag}: {:?} vs {:?}", w.0, d.0);
                            assert_eq!((w.0.y0.to_bits(), w.0.y1.to_bits()), (d.0.y0.to_bits(), d.0.y1.to_bits()));
                        }
                        let piece = pl.piece_at(ms);
                        let mut a11y_lines = Vec::new();
                        let handled = pl.for_each_waiting_a11y_line_with_advances(&piece, |ls, le, pos, _, _, _, _, _, advs| {
                            if ls >= ms && le <= me {
                                a11y_lines.push((ls, le, pos[0], advs.map(|s| s.to_vec())));
                            }
                            true
                        });
                        let expect_fw = pl.is_piece_fixed_wrap(piece.index);
                        assert_eq!(handled, expect_fw, "{tag}: a11y handled matches is_fixed_wrap");
                        if expect_fw {
                            assert_eq!(a11y_lines.first().map(|r| r.0), Some(ms), "{tag}: a11y start");
                            assert_eq!(a11y_lines.last().map(|r| r.1), Some(me), "{tag}: a11y end");
                            let drained_piece = drained.piece_at(ms);
                            assert_eq!(a11y_lines.len(), drained.paragraphs[drained_piece.index].visual_lines(), "{tag}: a11y line count");
                            for (ls, le, x0, advs) in &a11y_lines {
                                let advs = advs.as_deref().expect("!can_shape waiting line must expose shaped advances");
                                assert_eq!(advs.len(), le - ls, "{tag}: a11y adv len for {ls}..{le}");
                                let mut cx = *x0;
                                for (k, &a) in advs.iter().enumerate() {
                                    let dc = df.caret(ls + k, Affinity::Downstream, 1.5);
                                    assert!((cx - dc.x0).abs() <= 1e-4, "{tag}: a11y adv prefix at {} ({cx} vs {})", ls + k, dc.x0);
                                    cx += a;
                                }
                                let dc_end = df.caret(*le, Affinity::Upstream, 1.5);
                                assert!((cx - dc_end.x0).abs() <= 1e-4, "{tag}: a11y adv end at {le} ({cx} vs {})", dc_end.x0);
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(deferred_128, "128 pt (inner 112 pt) at 1.333x must defer offscreen code rows");
    assert!(deferred_160, "160 pt (inner 144 pt) at 1.333x must defer offscreen code rows");

    // 2. Alignments (Start/Center/Right) and exact-width caller (`measure_bounded_line_exact_width`).
    let mut ts = local_text_system();
    let (ms, me) = padded_ranges[80];
    let mw_160 = (160.0 - 16.0) * 1.333;
    for align in [Alignment::Start, Alignment::Center, Alignment::Right] {
        let pl = unwrap_pl(ts.layout_text(&editor_input(&padded_doc, style, 4, true), true, 1.333, Some(mw_160), align, None));
        assert!(!pl.piece_at(ms).shaped, "{align:?}: row 80 must defer");
        let drained = drain_clone(&pl);
        assert_eq!(pl.total_visual_lines(), drained.total_visual_lines(), "{align:?}: lines");
        assert_eq!(pl.height.to_bits(), drained.height.to_bits(), "{align:?}: height");
        let (wf, df) = (TextFlow::Paragraphs(&pl), TextFlow::Paragraphs(&drained));
        for at in ms..=me {
            let (wc, dc) = (wf.caret(at, Affinity::Downstream, 1.5), df.caret(at, Affinity::Downstream, 1.5));
            assert!((wc.x0 - dc.x0).abs() <= 1e-4, "{align:?} at={at}: {} vs {}", wc.x0, dc.x0);
            assert_eq!(wc.y0.to_bits(), dc.y0.to_bits(), "{align:?} at={at}: y0");
        }
    }
    // Fine width sweep verifying `measure_bounded_line` and `measure_bounded_line_exact_width`
    // always agree with cold shaping (including kerning tokens `AVToWa`, ligature `->`, and
    // exact-width 0-ULP `widths` whenever `measure_bounded_line_exact_width` returns `Some`).
    let ascii = ts.ascii_line_with(style, 1.333, true, &[]).expect("inter ascii");
    let samples = [
        "let row_000045 = buffer.get(index).map(|x| x + 1);             ",
        "AVToWa.get(index).map(|x| x + 1);",
        "alpha->beta->gamma->delta + 1);",
        "WWWWWWWWWWWWW A*",
        "W",
    ];
    let mut gbuf = Vec::new();
    let mut msums = lazy::MonoCellSums::default();
    let mut saw_midword_defer = false;
    let mut saw_midword_reject = false;
    for &row in &samples {
        for w_int in (80..=220).step_by(3) {
            let mw = w_int as f32;
            let cfg = lazy::FixedWrapCfg::from_ascii(&ascii, style.family, 1.333, Some(mw), NonZeroU8::new(4).unwrap(), true).expect("cfg");
            let cold_in = TextInput { wrap_anywhere: true, dir: TextDir::Fixed(Flow::Ltr), ..TextInput::plain(row, &[], style) };
            let TextLayout::Single(cold) = ts.layout_text(&cold_in, false, 1.333, Some(mw), Alignment::Start, None) else {
                panic!("expected Single layout");
            };
            if let Some(m) = cfg.measure_bounded_line(&ascii, row, None) {
                saw_midword_defer = true;
                assert_eq!(m.lines as usize, cold.len(), "row={row:?} w={mw}: lines");
                assert!(m.widths[0] >= cold.width() && m.widths[1] >= cold.full_width(), "row={row:?} w={mw}: upper bound");
                if !cfg.can_defer_printable(&ascii, row.as_bytes())
                    && let Some((_, has_g, exact)) = cfg.measure_for_keying(&ascii, row, true, true, false, None, None, &mut gbuf, &mut msums)
                {
                    assert!(!has_g && !exact, "bounded !can_shape row must stay uncached (exact=false)");
                }
            } else if cold.len() >= 2 && (row.starts_with("let row_") || row.contains("A*") || row.contains("->")) {
                saw_midword_reject = true;
            }
            if let Some(me_w) = cfg.measure_bounded_line_exact_width(&ascii, row, None) {
                assert_eq!(me_w.lines as usize, cold.len(), "exact row={row:?} w={mw}: lines");
                assert_eq!(me_w.widths[0].to_bits(), cold.width().to_bits(), "exact row={row:?} w={mw}: width 0-ULP");
                assert_eq!(me_w.widths[1].to_bits(), cold.full_width().to_bits(), "exact row={row:?} w={mw}: full_width 0-ULP");
            }
        }
    }
    assert!(saw_midword_defer && saw_midword_reject, "sweep must exercise both certified defer and fail-closed rejection");

    // 3. Non-ASCII and RTL rows fail closed; `wrap_anywhere = false` on overflowing first word fails closed.
    let cfg_narrow = lazy::FixedWrapCfg::from_ascii(&ascii, style.family, 1.333, Some(100.0), NonZeroU8::new(4).unwrap(), true).expect("cfg");
    assert!(cfg_narrow.measure_bounded_line(&ascii, "café_unbreakable_token + 1)", None).is_none());
    assert!(cfg_narrow.measure_bounded_line(&ascii, "שלום_unbreakable_token + 1)", None).is_none());
    let ascii_nowa = ts.ascii_line_with(style, 1.333, false, &[]).expect("inter ascii nowa");
    let cfg_nowa = lazy::FixedWrapCfg::from_ascii(&ascii_nowa, style.family, 1.333, Some(100.0), NonZeroU8::new(4).unwrap(), false).expect("cfg");
    if let Some(m) = cfg_nowa.measure_bounded_line(&ascii_nowa, "let row_000045 = buffer.get(index).map(|x| x + 1);", None) {
        let cold_in = TextInput { wrap_anywhere: false, dir: TextDir::Fixed(Flow::Ltr), ..TextInput::plain("let row_000045 = buffer.get(index).map(|x| x + 1);", &[], style) };
        let TextLayout::Single(cold) = ts.layout_text(&cold_in, false, 1.333, Some(100.0), Alignment::Start, None) else {
            panic!("expected Single layout");
        };
        assert_eq!(m.lines as usize, cold.len(), "wrap_anywhere=false must still match cold lines");
    }
    // Single-char overflow at tiny width fails closed.
    let cfg_tiny = lazy::FixedWrapCfg::from_ascii(&ascii, style.family, 1.333, Some(2.0), NonZeroU8::new(4).unwrap(), true).expect("cfg");
    assert!(cfg_tiny.measure_bounded_line(&ascii, "W", None).is_none());
    assert!(cfg_tiny.measure_bounded_line(&ascii, "W ", None).is_none());

    // 4. Dirty final-line and non-final-line hanging-whitespace subtraction rounding counterexamples
    //    (must never underestimate real breaker width or falsely pass `measure_bounded_line_exact_width`).
    let avail_144 = 144.0_f32 * 1.333;
    for row in [
        format!("{}{}a 1:{}", "W".repeat(13), " ".repeat(400), " ".repeat(320)),
        format!("{}{}a 1:{}", "W".repeat(5), " ".repeat(400), " ".repeat(320)),
        format!("{}{}a A*{}", "W".repeat(5), " ".repeat(400), " ".repeat(320)),
        format!("{}{}a->b{}", "W".repeat(5), " ".repeat(400), " ".repeat(320)),
        format!("a A*{}end", " ".repeat(400)),
    ] {
        for wa in [false, true] {
            let a = ts.ascii_line_with(style, 1.333, wa, &[]).expect("ascii");
            let cfg = lazy::FixedWrapCfg::from_ascii(&a, style.family, 1.333, Some(avail_144), NonZeroU8::new(4).unwrap(), wa).expect("cfg");
            let cold_in = TextInput { wrap_anywhere: wa, dir: TextDir::Fixed(Flow::Ltr), ..TextInput::plain(&row, &[], style) };
            let TextLayout::Single(cold) = ts.layout_text(&cold_in, false, 1.333, Some(avail_144), Alignment::Start, None) else {
                panic!("expected Single layout");
            };
            if let Some(m) = cfg.measure_bounded_line(&a, &row, None) {
                assert_eq!(m.lines as usize, cold.len(), "hang wa={wa}: lines");
                assert!(cold.width() <= m.widths[0], "hang wa={wa}: cold width {} > bounded {}", cold.width(), m.widths[0]);
                assert!(cold.full_width() <= m.widths[1], "hang wa={wa}: cold full_width {} > bounded {}", cold.full_width(), m.widths[1]);
            }
            if let Some(me_w) = cfg.measure_bounded_line_exact_width(&a, &row, None) {
                assert_eq!(me_w.lines as usize, cold.len(), "hang exact wa={wa}: lines");
                assert_eq!(me_w.widths[0].to_bits(), cold.width().to_bits(), "hang exact wa={wa}: width 0-ULP");
                assert_eq!(me_w.widths[1].to_bits(), cold.full_width().to_bits(), "hang exact wa={wa}: full_width 0-ULP");
            }
        }
    }

    // 5. Full-document selection (> 64 rows, past MAX_RANGE_SHAPED_LINES) stays bit-for-bit identical
    //    to drained layout for both advance-invariant #9973 rows (deferred) and non-invariant `A*`
    //    rows (rejected on mid-word break so they stay eager).
    let (star_doc, star_ranges) = {
        let mut d = String::new();
        let mut r = Vec::with_capacity(140);
        for i in 0..140 {
            if i > 0 { d.push('\n'); }
            let s = d.len();
            d.push_str(&format!("{} A* {i:03}", "W".repeat(13)));
            r.push((s, d.len()));
        }
        (d, r)
    };
    for (label, doc, mid_s, expect_defer) in [
        ("code-160", &padded_doc, padded_ranges[80].0, true),
        ("star-140", &star_doc, star_ranges[80].0, false),
    ] {
        let mut ts_sel = local_text_system();
        let pl = unwrap_pl(ts_sel.layout_text(&editor_input(doc, style, 4, true), true, 1.333, Some(avail_144), Alignment::Start, None));
        assert_eq!(!pl.piece_at(mid_s).shaped, expect_defer, "{label}: deferral state");
        let drained = drain_clone(&pl);
        assert_eq!(pl.width.to_bits(), drained.width.to_bits(), "{label}: width 0-ULP");
        assert_eq!(pl.full_width.to_bits(), drained.full_width.to_bits(), "{label}: full_width 0-ULP");
        let (wf, df) = (TextFlow::Paragraphs(&pl), TextFlow::Paragraphs(&drained));
        let (wb, db) = (wf.range_boxes(0, doc.len(), false), df.range_boxes(0, doc.len(), false));
        assert_eq!(wb.len(), db.len(), "{label}: range_boxes len");
        for (i, (w, d)) in wb.iter().zip(&db).enumerate() {
            assert_eq!(
                (w.0.x0.to_bits(), w.0.x1.to_bits(), w.0.y0.to_bits(), w.0.y1.to_bits()),
                (d.0.x0.to_bits(), d.0.x1.to_bits(), d.0.y0.to_bits(), d.0.y1.to_bits()),
                "{label}: range_boxes[{i}] drift past 63-row budget"
            );
        }
    }
}

#[test]
fn wide_layout_skips_exact_pair_mask_until_narrow_midword_break_needs_it() {
    let style = TextStyle::new(13.0, 400.0).lh(17.5);
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(160);
    for i in 0..160 {
        if i > 0 {
            doc.push('\n');
        }
        let s = doc.len();
        let mut row = format!("let row_{i:06} = buffer.get(index).map(|x| x + 1);");
        while row.len() < 63 {
            row.push(' ');
        }
        doc.push_str(&row);
        ranges.push((s, doc.len()));
    }

    let mut ts = local_text_system();
    let pl_wide = unwrap_pl(ts.layout_text(
        &editor_input(&doc, style, 4, true),
        true,
        1.333,
        Some((1100.0 - 16.0) * 1.333),
        Alignment::Start,
        None,
    ));
    assert_eq!(pl_wide.total_visual_lines(), 160);
    let ascii = ts.ascii_line_with(style, 1.333, true, &[]).expect("inter ascii");
    let sp = ascii.shape_plan.as_ref().expect("shape_plan");
    let table = &sp.table;
    let bounds = sp.advance_bounds().expect("advance_bounds");
    assert!(
        bounds.exact_masks_if_init().is_none(),
        "wide 1100 pt layout must not initialize exact_pair_mask"
    );
    let heap_before = table.heap_bytes();

    // Direct bounded probe at 1100 pt (single-line row) must also leave exact_pair_mask cold.
    let cfg_wide = lazy::FixedWrapCfg::from_ascii(
        &ascii,
        style.family,
        1.333,
        Some(1100.0 * 1.333),
        NonZeroU8::new(4).unwrap(),
        true,
    )
    .expect("wide cfg");
    let row0 = &doc[ranges[0].0..ranges[0].1];
    assert!(cfg_wide.measure_bounded_line(&ascii, row0, None).is_none());
    assert!(bounds.exact_masks_if_init().is_none());
    assert_eq!(table.heap_bytes(), heap_before);

    // Narrow 160 pt (inner 144 pt) mid-word-break layout lazily initializes exact_pair_mask and
    // defers with 0-ULP parity against full shaping.
    let mw_narrow = (160.0 - 16.0) * 1.333;
    let pl_narrow = unwrap_pl(ts.layout_text(
        &editor_input(&doc, style, 4, true),
        true,
        1.333,
        Some(mw_narrow),
        Alignment::Start,
        None,
    ));
    assert!(!pl_narrow.piece_at(ranges[80].0).shaped, "narrow row 80 must defer");
    assert!(
        bounds.exact_masks_if_init().is_some(),
        "narrow mid-word break must initialize exact_pair_mask"
    );
    assert_eq!(
        table.heap_bytes(),
        heap_before + std::mem::size_of::<[u128; 95]>(),
        "heap_bytes must grow by the boxed exact_pair_mask (1,520 bytes) once initialized"
    );
    let drained = drain_clone(&pl_narrow);
    assert_eq!(pl_narrow.total_visual_lines(), drained.total_visual_lines());
    assert_eq!(pl_narrow.height.to_bits(), drained.height.to_bits());
    assert_eq!(pl_narrow.width.to_bits(), drained.width.to_bits());

    // 156 pt (inner 140 pt) also stays bit-for-bit aligned with drained layout.
    let pl_156 = unwrap_pl(ts.layout_text(
        &editor_input(&doc, style, 4, true),
        true,
        1.333,
        Some((156.0 - 16.0) * 1.333),
        Alignment::Start,
        None,
    ));
    let drained_156 = drain_clone(&pl_156);
    assert_eq!(pl_156.total_visual_lines(), drained_156.total_visual_lines());
    assert_eq!(pl_156.height.to_bits(), drained_156.height.to_bits());
}

#[test]
fn readonly_by_line_wrap_anywhere_eligibility_and_200_line_parity() {
    let mono = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let sys_mono = TextStyle { family: Family::SystemMono, ..mono };
    let sans = TextStyle::new(13.0, 400.0).lh(18.0);
    let base = TextInput { by_line: true, ..editor_input("abc", mono, 4, true) };

    let elig = |s: TextInput<'_>, a, d| lazy::FixedWrapCfg::input_eligible(false, &s, a, d);
    assert!(elig(base, Alignment::Start, true));
    assert!(elig(TextInput { style: sys_mono, ..base }, Alignment::Start, true));
    // Proportional, non-by_line, non-Start alignment, non-wrap_anywhere, RTL, pretty,
    // letter-spacing (tracking), redacted, and !can_defer must stay ineligible.
    assert!(!elig(TextInput { style: sans, ..base }, Alignment::Start, true));
    assert!(!elig(TextInput { by_line: false, ..base }, Alignment::Start, true));
    assert!(!elig(base, Alignment::Center, true));
    assert!(!elig(base, Alignment::End, true));
    assert!(!elig(TextInput { wrap_anywhere: false, ..base }, Alignment::Start, true));
    assert!(!elig(TextInput { dir: TextDir::Fixed(Flow::Rtl), ..base }, Alignment::Start, true));
    assert!(!elig(TextInput { pretty: true, ..base }, Alignment::Start, true));
    assert!(!elig(TextInput { style: mono.tracking(0.5), ..base }, Alignment::Start, true));
    assert!(!elig(TextInput { redacted: true, ..base }, Alignment::Start, true));
    assert!(!elig(base, Alignment::Start, false));

    let (doc, _) = make_wrapped_tab_doc(200, "\n");
    let spec = TextInput { by_line: true, ..editor_input(&doc, mono, 4, true) };
    let mut ts = local_text_system();
    let pl = unwrap_pl(ts.layout_text(&spec, false, 1.0, Some(150.0), Alignment::Start, None));
    assert!(pl.waiting(), "200-line wrapped read-only mono by_line must defer");
    assert!(
        pl.paragraphs.iter().any(|p| !p.is_shaped() && p.is_fixed_wrap()),
        "wrapped lines must pack into fixed-wrap waiting records"
    );
    assert_eq!(
        pl.paragraphs.iter().filter(|p| p.is_shaped()).count(),
        1,
        "only the final tail line should shape eagerly on commit"
    );
    assert!(
        pl.lazy.as_deref().is_some_and(|l| l.wrap_cache.is_none()),
        "read-only by_line should not allocate FixedWrapCache"
    );

    let mut ts_fill = local_text_system();
    let mut filled = Rc::clone(&pl);
    let moved = ts_fill.fill_paragraphs_in_place(
        &mut filled,
        Duration::MAX,
        (0.0, f32::INFINITY),
        f32::INFINITY,
    );
    assert_eq!(moved, Some(false), "filling deferred wrapped by_line must not shift height");
    assert!(!filled.waiting());
    assert_eq!(filled.paragraphs.len(), 200);
    assert!(
        (pl.height - filled.height).abs() <= 1e-2,
        "height mismatch waiting={} filled={}",
        pl.height,
        filled.height
    );
    assert_eq!(pl.total_visual_lines(), filled.total_visual_lines());
    assert!(
        (pl.width - filled.width).abs() <= 0.05,
        "width mismatch waiting={} filled={}",
        pl.width,
        filled.width
    );
    assert!(
        (pl.full_width - filled.full_width).abs() <= 0.05,
        "full_width mismatch waiting={} filled={}",
        pl.full_width,
        filled.full_width
    );

    // Width rebreak must also avoid attaching an unreadable FixedWrapCache for read-only by_line.
    let prev_tl = TextLayout::Paragraphs(Rc::clone(&pl));
    let pl_narrow = unwrap_pl(ts.layout_text(
        &spec,
        false,
        1.0,
        Some(110.0),
        Alignment::Start,
        Some(&prev_tl),
    ));
    assert!(pl_narrow.waiting(), "width-rebroken read-only by_line must remain deferred");
    assert!(
        pl_narrow.lazy.as_deref().is_some_and(|l| l.wrap_cache.is_none()),
        "width-rebroken read-only by_line must not attach FixedWrapCache"
    );
    assert_eq!(pl_narrow.total_visual_lines(), drain_clone(&pl_narrow).total_visual_lines());
}
