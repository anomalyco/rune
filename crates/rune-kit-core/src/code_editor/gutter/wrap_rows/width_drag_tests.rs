//! Deterministic parity, measurement-bound, budget-isolation, and fold-aware plan-cache tests
//! for cross-width monotone wrap-row reuse.

use std::rc::Rc;

use rune::TextStyle;
use rune::text::{
    CaretSide, CaretStop, LineEnd, MeasuredLine, MeasuredText, TextMeasureRequest, TextMeasurer, TextSystem,
    TextWidth, VisualCluster,
};

use super::super::plan::{TEST_MAX_PLAN_CACHE_BYTES, plan_cache_slot};
use super::{
    CachedLineMetrics, WRAP_ROWS_BUDGET, line_metrics_per_logical_line, line_metrics_per_logical_line_uncached,
    take_measured_logical_lines,
};
use crate::Kit;
use crate::code_editor::fold::{FoldMap, FoldRange};
use crate::code_editor::gutter::{GutterOptions, GutterPlan, gutter_caches_slot};

fn assert_metrics_eq(got: &CachedLineMetrics, oracle: &CachedLineMetrics, ctx: &str) {
    assert_eq!(got.line_count(), oracle.line_count(), "{ctx}: line_count mismatch");
    assert_eq!(got.total_rows(), oracle.total_rows(), "{ctx}: total_rows mismatch");
    assert_eq!(
        got.default_row_height().to_bits(),
        oracle.default_row_height().to_bits(),
        "{ctx}: default_row_height mismatch ({} vs {})",
        got.default_row_height(),
        oracle.default_row_height(),
    );
    assert_eq!(got.height_overrides().len(), oracle.height_overrides().len(), "{ctx}: overrides len mismatch");
    for (a, b) in got.height_overrides().iter().zip(oracle.height_overrides().iter()) {
        assert_eq!(a.0, b.0, "{ctx}: override idx mismatch");
        assert_eq!(a.1.to_bits(), b.1.to_bits(), "{ctx}: override line_h mismatch at {}", a.0);
        assert_eq!(a.2.to_bits(), b.2.to_bits(), "{ctx}: override first_h mismatch at {}", a.0);
    }
    for i in 0..got.line_count() {
        assert_eq!(got.visual_rows(i), oracle.visual_rows(i), "{ctx}: visual_rows mismatch at {i}");
    }
    assert!(got.same_layout(oracle), "{ctx}: same_layout must hold");
}

fn assert_plans_eq(got: &GutterPlan, oracle: &GutterPlan, ctx: &str) {
    assert_eq!(got.gutter_width.to_bits(), oracle.gutter_width.to_bits(), "{ctx}: gutter_width");
    assert_eq!(got.gutter_text.as_str(), oracle.gutter_text.as_str(), "{ctx}: gutter_text");
    assert_eq!(got.active_num_range, oracle.active_num_range, "{ctx}: active_num_range");
    assert_eq!(got.active_vis, oracle.active_vis, "{ctx}: active_vis");
    assert_eq!(got.active_y.to_bits(), oracle.active_y.to_bits(), "{ctx}: active_y");
    assert_eq!(got.active_h.to_bits(), oracle.active_h.to_bits(), "{ctx}: active_h");
    assert_eq!(got.has_folds, oracle.has_folds, "{ctx}: has_folds");
    assert_eq!(got.fold_markers.len(), oracle.fold_markers.len(), "{ctx}: fold_markers len");
    for (a, b) in got.fold_markers.iter().zip(oracle.fold_markers.iter()) {
        assert_eq!(a.start_line, b.start_line, "{ctx}: marker start_line");
        assert_eq!(a.line_number, b.line_number, "{ctx}: marker line_number");
        assert_eq!(a.collapsed, b.collapsed, "{ctx}: marker collapsed");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{ctx}: marker y");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "{ctx}: marker height");
    }
    assert_eq!(&*got.collapsed_fold_ends, &*oracle.collapsed_fold_ends, "{ctx}: collapsed_fold_ends");
    assert_eq!(got.vis_count, oracle.vis_count, "{ctx}: vis_count");
    assert_eq!(&*got.vis_sources, &*oracle.vis_sources, "{ctx}: vis_sources");
    assert_eq!(got.total_height.to_bits(), oracle.total_height.to_bits(), "{ctx}: total_height");
    assert_eq!(&*got.row_to_source_line, &*oracle.row_to_source_line, "{ctx}: row_to_source_line");
    assert_eq!(got.row_ys.len(), oracle.row_ys.len(), "{ctx}: row_ys len");
    for (a, b) in got.row_ys.iter().zip(oracle.row_ys.iter()) {
        assert_eq!(a.to_bits(), b.to_bits(), "{ctx}: row_ys");
    }
    assert_eq!(got.aligned_lines.len(), oracle.aligned_lines.len(), "{ctx}: aligned_lines len");
    for (a, b) in got.aligned_lines.iter().zip(oracle.aligned_lines.iter()) {
        assert_eq!(a.line_number, b.line_number, "{ctx}: aligned line_number");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "{ctx}: aligned y");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "{ctx}: aligned height");
    }
    assert_eq!(&*got.num_ranges, &*oracle.num_ranges, "{ctx}: num_ranges");
    assert_eq!(got.line_bounds.len(), oracle.line_bounds.len(), "{ctx}: line_bounds len");
    for (a, b) in got.line_bounds.iter().zip(oracle.line_bounds.iter()) {
        assert_eq!(a.0.to_bits(), b.0.to_bits(), "{ctx}: bound y");
        assert_eq!(a.1.to_bits(), b.1.to_bits(), "{ctx}: bound h");
        assert_eq!(a.2.to_bits(), b.2.to_bits(), "{ctx}: bound first_h");
    }
}

fn build_mixed_doc(n: usize, eol: &str) -> String {
    (0..n)
        .map(|i| match i % 12 {
            0 => format!("fn item_{i:03}(alpha: i32, beta: i32, gamma: i32, delta: i32) -> i32 {{ alpha + beta + gamma + delta }}"),
            1 => String::new(),
            2 => format!("\t\tlet tabbed_{i:03} = \"tabbed content that wraps smoothly across fractional resize steps\";"),
            3 if i < 24 => format!("prefix_ascii_{i:03} alpha beta gamma delta 中文混排换行测试内容验证高度一致"),
            4 => format!("unbroken_token_{i:03}_{}", "x".repeat(96)),
            5 => format!("short_{i}"),
            6 => format!("alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi {i}"),
            7 if i < 24 => format!("status_{i:03} ready launch pipeline 🚀✨🔥 alpha beta gamma delta epsilon"),
            8 => format!("very_long_{i:03} {}", "word_segment ".repeat(14)),
            9 => format!("\tx_{i} = {i};"),
            10 => format!("mid_{i:03} one two three four five six seven eight nine ten eleven twelve"),
            _ => format!("ok_{i}"),
        })
        .collect::<Vec<_>>()
        .join(eol)
}

fn count_wrapped(m: &CachedLineMetrics) -> usize {
    (0..m.line_count()).filter(|&i| m.visual_rows(i) > 1).count()
}

fn run_200_step_sweep(
    doc: &str,
    n: usize,
    style: TextStyle,
    wrap_anywhere: bool,
    expect_uniform: bool,
    label: &str,
) {
    take_measured_logical_lines();
    let cold = line_metrics_per_logical_line(doc, n, style, Some(960.0), wrap_anywhere, None);
    let cold_m = take_measured_logical_lines();
    assert_eq!(cold_m, n, "{label}: cold sweep start must measure all lines");
    let oracle_cold = line_metrics_per_logical_line_uncached(doc, n, style, Some(960.0), wrap_anywhere, None);
    take_measured_logical_lines();
    assert_metrics_eq(&cold, &oracle_cold, &format!("{label}: cold 960"));

    let mut floor_w: Option<f32> = None;
    let mut wrapped_at_floor = 0usize;
    let mut unbracketed_steps = 0usize;

    // 200 narrowing steps: 960.0 -> 420.0 in 2.7 pt fractional steps.
    for step in 1..=200usize {
        let w = 960.0_f32 - step as f32 * 2.7_f32;
        take_measured_logical_lines();
        let got = line_metrics_per_logical_line(doc, n, style, Some(w), wrap_anywhere, None);
        let measured = take_measured_logical_lines();
        let oracle = line_metrics_per_logical_line_uncached(doc, n, style, Some(w), wrap_anywhere, None);
        take_measured_logical_lines();
        assert_metrics_eq(&got, &oracle, &format!("{label}: narrow step={step} w={w}"));

        if floor_w.is_none_or(|fw| w < fw) {
            let nf = (w - 128.0).max(w * 0.75).max(32.0);
            let floor_oracle = line_metrics_per_logical_line_uncached(doc, n, style, Some(nf), wrap_anywhere, None);
            take_measured_logical_lines();
            wrapped_at_floor = count_wrapped(&floor_oracle);
            assert!(
                measured <= n + wrapped_at_floor,
                "{label}: unbracketed narrow step={step} w={w} measured {measured} > {}",
                n + wrapped_at_floor,
            );
            floor_w = Some(nf);
            unbracketed_steps += 1;
        } else if expect_uniform {
            assert_eq!(measured, 0, "{label}: uniform bracketed narrow step={step} w={w} must measure 0");
        } else {
            assert!(
                measured <= 2 * wrapped_at_floor,
                "{label}: bracketed narrow step={step} w={w} measured {measured} > 2 * {wrapped_at_floor}",
            );
        }
    }
    assert!(unbracketed_steps <= 6, "{label}: expected <= 6 stepped floor rebuilds, got {unbracketed_steps}");

    // 200 widening steps: 420.0 -> 960.0 in 2.7 pt fractional steps.
    for step in 1..=200usize {
        let w = 420.0_f32 + step as f32 * 2.7_f32;
        take_measured_logical_lines();
        let got = line_metrics_per_logical_line(doc, n, style, Some(w), wrap_anywhere, None);
        let measured = take_measured_logical_lines();
        let oracle = line_metrics_per_logical_line_uncached(doc, n, style, Some(w), wrap_anywhere, None);
        take_measured_logical_lines();
        assert_metrics_eq(&got, &oracle, &format!("{label}: widen step={step} w={w}"));

        if expect_uniform {
            assert_eq!(measured, 0, "{label}: uniform widen step={step} w={w} must measure 0");
        } else {
            assert!(
                measured <= 2 * wrapped_at_floor,
                "{label}: widen step={step} w={w} measured {measured} > 2 * {wrapped_at_floor}",
            );
        }
    }

    // Widening from Some(960.0) to None (unbounded) preserves parity and skips single-row lines.
    take_measured_logical_lines();
    let got_none = line_metrics_per_logical_line(doc, n, style, None, wrap_anywhere, None);
    let m_none = take_measured_logical_lines();
    let oracle_none = line_metrics_per_logical_line_uncached(doc, n, style, None, wrap_anywhere, None);
    take_measured_logical_lines();
    assert_metrics_eq(&got_none, &oracle_none, &format!("{label}: widen to None"));
    if !wrap_anywhere && expect_uniform {
        assert_eq!(m_none, 0, "{label}: uniform widen to None must measure 0");
    } else if !wrap_anywhere {
        assert!(m_none <= 2 * wrapped_at_floor, "{label}: widen to None measured {m_none}");
    }
}

#[test]
fn width_sweep_parity_and_measurement_bounds_across_uniform_and_mixed_docs() {
    for (label, eol, wrap_anywhere, uniform) in [
        ("uniform_lf", "\n", false, true),
        ("mixed_lf_word", "\n", false, false),
        ("mixed_crlf_word", "\r\n", false, false),
        ("mixed_lf_any", "\n", true, false),
        ("mixed_crlf_any", "\r\n", true, false),
    ] {
        std::thread::spawn(move || {
            let k = Kit::neutral(true);
            let style = k.ty.mono;
            let n = if uniform { 120 } else { 48 };
            let doc = if uniform {
                (0..n).map(|i| format!("let v_{i:03} = {i};")).collect::<Vec<_>>().join(eol)
            } else {
                build_mixed_doc(n, eol)
            };
            run_200_step_sweep(&doc, n, style, wrap_anywhere, uniform, label);
            assert!(gutter_caches_slot().borrow().wrap_rows_bytes() <= WRAP_ROWS_BUDGET);
        })
        .join()
        .unwrap();
    }
}

#[test]
fn five_hundred_frame_drag_preserves_warm_siblings_and_tier2_superblock_parity() {
    // 1. Two 10k-line docs (~120 KiB each): dragging doc_a 500 frames never evicts doc_b.
    std::thread::spawn(|| {
        let style = Kit::neutral(true).ty.mono;
        let n = 10_000usize;
        let doc_a = (0..n).map(|i| format!("a_{i:05}")).collect::<Vec<_>>().join("\n");
        let doc_b = (0..n).map(|i| format!("b_{i:05}")).collect::<Vec<_>>().join("\n");

        let _ = line_metrics_per_logical_line(&doc_b, n, style, Some(600.0), false, None);
        let _ = line_metrics_per_logical_line(&doc_a, n, style, Some(960.0), false, None);
        for step in 1..=250usize {
            let w = 960.0_f32 - step as f32 * 2.16_f32;
            let _ = line_metrics_per_logical_line(&doc_a, n, style, Some(w), false, None);
        }
        for step in 1..=250usize {
            let w = 420.0_f32 + step as f32 * 2.16_f32;
            let _ = line_metrics_per_logical_line(&doc_a, n, style, Some(w), false, None);
        }
        let used = gutter_caches_slot().borrow().wrap_rows_bytes();
        assert!(used > 0 && used <= WRAP_ROWS_BUDGET, "wrap_rows bytes {used} > {WRAP_ROWS_BUDGET}");

        take_measured_logical_lines();
        let _ = line_metrics_per_logical_line(&doc_b, n, style, Some(600.0), false, None);
        assert_eq!(take_measured_logical_lines(), 0, "500-frame drag must not evict sibling doc_b");

        // 2. Eight sibling documents fill MAX_DOCS_PER_CONFIG; dragging doc 0 in place keeps all 7 warm.
        let siblings: Vec<String> =
            (0..8).map(|s| (0..40).map(|i| format!("sib_{s}_line_{i:02}")).collect::<Vec<_>>().join("\n")).collect();
        for sib in &siblings {
            let _ = line_metrics_per_logical_line(sib, 40, style, Some(500.0), false, None);
        }
        for step in 1..=60usize {
            let w = 500.0_f32 - step as f32 * 2.5_f32;
            let _ = line_metrics_per_logical_line(&siblings[0], 40, style, Some(w), false, None);
        }
        take_measured_logical_lines();
        for (idx, sib) in siblings.iter().enumerate().skip(1) {
            let _ = line_metrics_per_logical_line(sib, 40, style, Some(500.0), false, None);
            assert_eq!(take_measured_logical_lines(), 0, "sibling {idx} must stay cached across in-place drag");
        }

        // 3. Tier 2 grouped doc (22,000 lines > 21,845 cutoff) with sparse wrapped outliers.
        let t2_n = 22_000usize;
        let mut t2_lines: Vec<String> = (0..t2_n).map(|i| format!("s_{i}")).collect();
        for &idx in &[5usize, 11_000, 21_990] {
            t2_lines[idx] = format!("long_{idx} {}", "token_segment ".repeat(14));
        }
        let t2_doc = t2_lines.join("\n");
        let _ = line_metrics_per_logical_line(&t2_doc, t2_n, style, Some(960.0), false, None);
        let _ = line_metrics_per_logical_line(&t2_doc, t2_n, style, Some(950.0), false, None);
        for &w in &[940.0_f32, 900.0, 860.0, 910.0, 960.0] {
            take_measured_logical_lines();
            let got = line_metrics_per_logical_line(&t2_doc, t2_n, style, Some(w), false, None);
            let measured = take_measured_logical_lines();
            assert!(measured <= 6, "Tier 2 bracketed/widening step w={w} measured {measured} > 6");
            let oracle = line_metrics_per_logical_line_uncached(&t2_doc, t2_n, style, Some(w), false, None);
            take_measured_logical_lines();
            assert_metrics_eq(&got, &oracle, &format!("tier2 w={w}"));
        }
    })
    .join()
    .unwrap();
}

fn make_line(slice: &str, base: usize, end: LineEnd, top: f32, height: f32) -> MeasuredLine {
    let mut x = 0.0f32;
    let mut clusters = Vec::new();
    let mut carets = vec![CaretStop { byte: base, side: CaretSide::Downstream, x: 0.0 }];
    for (rel, ch) in slice.char_indices() {
        let b0 = base + rel;
        let b1 = b0 + ch.len_utf8();
        clusters.push(VisualCluster { bytes: b0..b1, x: x..x + 8.0 });
        x += 8.0;
        carets.push(CaretStop { byte: b1, side: CaretSide::Downstream, x });
    }
    MeasuredLine {
        bytes: base..base + slice.len(),
        end,
        top,
        height,
        baseline: top + 13.5,
        advance: x,
        full_advance: x,
        clusters,
        carets,
    }
}

#[test]
fn non_monotone_widths_custom_measurer_line_starts_and_modal_ties() {
    // 1. Custom TextMeasurer (non-monotone: wraps only when width > 200) bypasses cross-width reuse.
    struct NonMonotoneMeasurer;
    impl TextMeasurer for NonMonotoneMeasurer {
        fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
            let split = matches!(req.width, TextWidth::AtMost(w) if w > 200.0);
            let mut lines = Vec::new();
            let mut y = 0.0f32;
            let mut start = 0usize;
            let bytes = req.display.as_bytes();
            loop {
                let rel_nl = bytes[start..].iter().position(|&b| b == b'\n');
                let end = rel_nl.map_or(bytes.len(), |r| start + r);
                let line_end = if rel_nl.is_some() { LineEnd::HardBreak } else { LineEnd::EndOfText };
                let slice = &req.display[start..end];
                if split && slice == "alpha beta" {
                    lines.push(make_line(&slice[..6], start, LineEnd::SoftWrap, y, 18.0));
                    y += 18.0;
                    lines.push(make_line(&slice[6..], start + 6, line_end, y, 18.0));
                } else {
                    lines.push(make_line(slice, start, line_end, y, 18.0));
                }
                y += 18.0;
                let Some(r) = rel_nl else { break };
                start += r + 1;
            }
            Some(MeasuredText { lines })
        }
    }

    std::thread::spawn(|| {
        let style = Kit::neutral(true).ty.mono;
        let doc = "alpha beta\nshort";
        let mut ts = TextSystem::default().with_measurer(Rc::new(NonMonotoneMeasurer));
        rune::text::lend(&mut ts, || {
            assert!(rune::text::active_measurer().is_some());
            take_measured_logical_lines();
            let m150 = line_metrics_per_logical_line(doc, 2, style, Some(150.0), false, None);
            assert_eq!(m150.visual_rows(0), 1);
            assert_eq!(take_measured_logical_lines(), 2);

            let m300 = line_metrics_per_logical_line(doc, 2, style, Some(300.0), false, None);
            assert_eq!(m300.visual_rows(0), 2, "custom TextMeasurer must not reuse narrower single-row count");
            assert_eq!(take_measured_logical_lines(), 2);

            let m300_hit = line_metrics_per_logical_line(doc, 2, style, Some(300.0), false, None);
            assert_eq!(m300_hit.visual_rows(0), 2);
            assert_eq!(take_measured_logical_lines(), 0, "exact width_bits must still hit under custom measurer");
        });

        // 2. Non-finite, <= 0.0, and <= 32.0 widths match uncached oracle and never cross-reuse.
        let edge_doc = "alpha beta gamma delta epsilon\nshort\n中文 🚀\n";
        let edge_n = 4usize;
        for &w in &[Some(400.0_f32), Some(0.0), Some(-0.0), Some(-12.0), Some(f32::NAN), Some(f32::INFINITY), Some(32.0), Some(16.0), Some(400.0)] {
            let got = line_metrics_per_logical_line(edge_doc, edge_n, style, w, false, None);
            let oracle = line_metrics_per_logical_line_uncached(edge_doc, edge_n, style, w, false, None);
            assert_metrics_eq(&got, &oracle, &format!("edge width={w:?}"));
        }

        // 3. Explicit non-zero-based `line_starts` sub-slice across width drag.
        let sub_doc = "first long line alpha beta gamma delta epsilon\r\nsecond\r\nthird 中文 🚀 long segment tail";
        let rel_starts = [0usize, 48, 56];
        let abs_starts: Vec<usize> = rel_starts.iter().map(|&s| s + 100).collect();
        for &w in &[Some(400.0_f32), Some(180.0), Some(120.0), Some(220.0), Some(400.0), None] {
            let got = line_metrics_per_logical_line(sub_doc, 0, style, w, false, Some(&abs_starts));
            let oracle = line_metrics_per_logical_line_uncached(sub_doc, 0, style, w, false, Some(&rel_starts));
            assert_metrics_eq(&got, &oracle, &format!("line_starts w={w:?}"));
        }

        // 4. Modal `default_row_height` tie-breaking across 30% / 50% / 70% tall-fallback densities.
        for tall_count in [3usize, 5, 7] {
            let lines: Vec<String> = (0..10)
                .map(|i| {
                    if i < tall_count {
                        format!("ascii_lead_{i} alpha beta gamma delta 中文高度回退测试 🚀")
                    } else {
                        format!("plain_ascii_{i} one two three four")
                    }
                })
                .collect();
            let modal_doc = lines.join("\n");
            for &w in &[520.0_f32, 300.0, 180.0, 110.0, 200.0, 340.0, 520.0] {
                let got = line_metrics_per_logical_line(&modal_doc, 10, style, Some(w), false, None);
                let oracle = line_metrics_per_logical_line_uncached(&modal_doc, 10, style, Some(w), false, None);
                assert_metrics_eq(&got, &oracle, &format!("modal tall={tall_count} w={w}"));
            }
        }
    })
    .join()
    .unwrap();
}

#[test]
fn incremental_edit_modal_tie_then_widen_matches_oracle() {
    // 1. Default measurer: 50/50 tie after incremental edit stays exact when widening single-row docs.
    for (seed_tall, edit_idx, replacement) in [(5usize, 1usize, "plain"), (3usize, 3usize, "中文 🚀")] {
        std::thread::spawn(move || {
            let style = Kit::neutral(true).ty.mono;
            let mut lines: Vec<&str> = (0..8).map(|i| if i < seed_tall { "中文 🚀" } else { "plain" }).collect();
            let doc0 = lines.join("\n");
            let _ = line_metrics_per_logical_line(&doc0, lines.len(), style, Some(600.0), false, None);

            lines[edit_idx] = replacement;
            let doc1 = lines.join("\n");
            take_measured_logical_lines();
            let edited = line_metrics_per_logical_line(&doc1, lines.len(), style, Some(600.0), false, None);
            assert_eq!(take_measured_logical_lines(), 1, "seed_tall={seed_tall}: expected single-line splice");
            let oracle_edit = line_metrics_per_logical_line_uncached(&doc1, lines.len(), style, Some(600.0), false, None);
            take_measured_logical_lines();
            assert_metrics_eq(&edited, &oracle_edit, &format!("modal tie edit seed_tall={seed_tall}"));
            assert!(edited.is_uniform_one(), "seed_tall={seed_tall}: expected single-row doc at 600 pt");

            for w in [Some(900.0_f32), None] {
                take_measured_logical_lines();
                let widened = line_metrics_per_logical_line(&doc1, lines.len(), style, w, false, None);
                assert_eq!(take_measured_logical_lines(), 0, "seed_tall={seed_tall} w={w:?}: expected 0 re-measures");
                let oracle_wide = line_metrics_per_logical_line_uncached(&doc1, lines.len(), style, w, false, None);
                take_measured_logical_lines();
                assert_metrics_eq(&widened, &oracle_wide, &format!("modal tie widen seed_tall={seed_tall} w={w:?}"));
            }
        })
        .join()
        .unwrap();
    }

    // 2. Deterministic two-height measurer: verify exact 50/50 tie rebasing on both splice and Tier 2 blocks.
    struct TwoHeightMeasurer {
        short_h: f32,
        tall_h: f32,
    }
    impl TextMeasurer for TwoHeightMeasurer {
        fn layout(&self, req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
            let mut lines = Vec::new();
            let mut y = 0.0f32;
            let mut start = 0usize;
            let bytes = req.display.as_bytes();
            loop {
                let rel_nl = bytes[start..].iter().position(|&b| b == b'\n');
                let end = rel_nl.map_or(bytes.len(), |r| start + r);
                let line_end = if rel_nl.is_some() { LineEnd::HardBreak } else { LineEnd::EndOfText };
                let slice = &req.display[start..end];
                let h = if slice == "T" { self.tall_h } else { self.short_h };
                lines.push(make_line(slice, start, line_end, y, h));
                y += h;
                let Some(r) = rel_nl else { break };
                start += r + 1;
            }
            Some(MeasuredText { lines })
        }
    }

    for (pair_label, one_ulp) in [("wide_gap", false), ("one_ulp", true)] {
        std::thread::spawn(move || {
            let style = Kit::neutral(true).ty.mono;
            let short_h = style.line_px() + 1.0;
            let tall_h = if one_ulp { f32::from_bits(short_h.to_bits() + 1) } else { style.line_px() + 7.0 };
            assert!(tall_h.is_finite() && tall_h > short_h, "{pair_label}: expected tall_h > short_h");
            if one_ulp {
                assert!(tall_h - short_h < 1e-4, "one_ulp: expected sub-1e-4 height delta");
            }
            let mut ts = TextSystem::default().with_measurer(Rc::new(TwoHeightMeasurer { short_h, tall_h }));
            rune::text::lend(&mut ts, || {
                for (path_label, n, seed_tall, edit_idx, expected_measured) in [
                    ("tier1_splice", 8usize, 5usize, 1usize, 1usize),
                    ("tier2_blocks", 22_000, 11_001, 0, 32),
                ] {
                    let label = format!("{pair_label}/{path_label}");
                    let mut lines: Vec<&str> = (0..n).map(|i| if i < seed_tall { "T" } else { "S" }).collect();
                    let doc0 = lines.join("\n");
                    let seeded = line_metrics_per_logical_line(&doc0, n, style, Some(600.0), false, None);
                    assert_eq!(seeded.default_row_height().to_bits(), tall_h.to_bits(), "{label}: seeded majority");
                    assert_eq!(seeded.height_overrides().len(), n - seed_tall, "{label}: seeded overrides");

                    lines[edit_idx] = "S";
                    let doc1 = lines.join("\n");
                    take_measured_logical_lines();
                    let edited = line_metrics_per_logical_line(&doc1, n, style, Some(600.0), false, None);
                    assert_eq!(take_measured_logical_lines(), expected_measured, "{label}: incremental line count");
                    let oracle = line_metrics_per_logical_line_uncached(&doc1, n, style, Some(600.0), false, None);
                    take_measured_logical_lines();
                    assert_eq!(edited.default_row_height().to_bits(), short_h.to_bits(), "{label}: 50/50 tie must rebase");
                    assert_eq!(edited.height_overrides().len(), n / 2, "{label}: rebased overrides");
                    assert_metrics_eq(&edited, &oracle, &label);
                }
            });
        })
        .join()
        .unwrap();
    }
}

#[test]
fn folded_gutter_plan_cache_parity_across_nested_folds_width_drag_and_caret_moves() {
    std::thread::spawn(|| {
        let style = Kit::neutral(true).ty.mono;
        let line_count = 60usize;
        let src = build_mixed_doc(line_count, "\n");
        let fold_configs: Vec<(&str, Vec<FoldRange>)> = vec![
            ("unfolded", vec![]),
            ("nested_expanded", vec![FoldRange::expanded(4, 28), FoldRange::expanded(10, 18), FoldRange::expanded(36, 50)]),
            ("inner_collapsed", vec![FoldRange::expanded(4, 28), FoldRange::collapsed(10, 18), FoldRange::expanded(36, 50)]),
            ("outer_collapsed", vec![FoldRange::collapsed(4, 28), FoldRange::expanded(10, 18), FoldRange::expanded(36, 50)]),
            ("all_collapsed", vec![FoldRange::collapsed(4, 28), FoldRange::collapsed(10, 18), FoldRange::collapsed(36, 50)]),
        ];
        let active_lines = [None, Some(0), Some(4), Some(10), Some(14), Some(20), Some(36), Some(45), Some(59)];

        // `.secure()` with folds never populates `GutterPlanCache` or `wrap_rows`.
        let sec_fm = FoldMap::new(line_count, &fold_configs[4].1);
        let sec_disp = sec_fm.display_text(&src, None);
        let _ = GutterPlan::build_with_folds_secure(
            &src,
            &sec_disp,
            line_count,
            style,
            GutterOptions {
                first_line: 1,
                min_digits: None,
                explicit_width: None,
                active_line: Some(14),
                wrap_width: Some(260.0),
                wrap_pending: false,
                wrap_anywhere: false,
                word_break: rune::WordBreak::Normal,
                line_starts: None,
                format_numbers: true,
            },
            Some(&sec_fm),
            None,
        );
        assert_eq!(plan_cache_slot().borrow().bytes(), 0, "secure folded plan must not populate GutterPlanCache");
        assert_eq!(gutter_caches_slot().borrow().wrap_rows_bytes(), 0, "secure folded plan must not populate wrap_rows");

        for (cfg_label, ranges) in &fold_configs {
            let fm = FoldMap::new(line_count, ranges);
            let fm_opt = fm.has_folds().then_some(&fm);
            let disp = fm_opt.map_or_else(|| src.clone(), |f| f.display_text(&src, None).into_owned());

            for &w in &[Some(480.0_f32), Some(320.0), Some(200.0), Some(140.0), Some(260.0), Some(480.0), None] {
                let mut first_plan: Option<GutterPlan> = None;
                let mut cached_bytes_at_w = 0usize;
                for &active in &active_lines {
                    let opts = GutterOptions {
                        first_line: 1,
                        min_digits: None,
                        explicit_width: None,
                        active_line: active,
                        wrap_width: w,
                        wrap_pending: false,
                        wrap_anywhere: false,
                        word_break: rune::WordBreak::Normal,
                        line_starts: None,
                        format_numbers: true,
                    };
                    let got = GutterPlan::build_with_folds(&src, &disp, line_count, style, opts, fm_opt, None);
                    let oracle = GutterPlan::build_with_folds_secure(&src, &disp, line_count, style, opts, fm_opt, None);
                    assert_plans_eq(&got, &oracle, &format!("{cfg_label} w={w:?} active={active:?}"));
                    for sample_y in [0.0_f32, style.line_px() * 4.5, got.total_height * 0.5, got.total_height + 20.0] {
                        assert_eq!(
                            got.hit_source_line(sample_y, 8.0),
                            oracle.hit_source_line(sample_y, 8.0),
                            "{cfg_label} w={w:?} active={active:?} hit y={sample_y}",
                        );
                    }
                    let bytes_now = plan_cache_slot().borrow().bytes();
                    assert!(bytes_now > 0 && bytes_now <= TEST_MAX_PLAN_CACHE_BYTES, "{cfg_label} bytes={bytes_now}");
                    if let Some(prev) = &first_plan {
                        assert_eq!(bytes_now, cached_bytes_at_w, "{cfg_label} w={w:?}: caret move must hit cache");
                        assert_eq!(got.fold_markers, prev.fold_markers);
                        assert_eq!(got.collapsed_fold_ends, prev.collapsed_fold_ends);
                        assert!(Rc::ptr_eq(&got.vis_sources, &prev.vis_sources));
                    } else {
                        cached_bytes_at_w = bytes_now;
                        first_plan = Some(got);
                    }
                }
            }
        }
    })
    .join()
    .unwrap();
}
