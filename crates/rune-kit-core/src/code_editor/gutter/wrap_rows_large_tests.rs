use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, El, Env, Runtime, TextStyle, el};

use super::compact::{VisualRowCounts, choose_block_lines};
use super::measure::height_bits;
use super::{
    CachedLineMetrics, WRAP_ROWS_BUDGET, line_metrics_per_logical_line, line_metrics_per_logical_line_uncached,
    take_measured_logical_lines, wrap_rows_scratch_slot,
};
use crate::Kit;
use crate::code_editor::fold::{FoldMap, FoldRange};
use crate::code_editor::gutter::{GutterCaches, GutterOptions, GutterPlan, LineNumberGutter, gutter_caches_slot};
use crate::syntax::SYNTAX_GAUGE;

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
    assert_eq!(
        got.height_overrides().len(),
        oracle.height_overrides().len(),
        "{ctx}: height_overrides len mismatch",
    );
    for (a, b) in got.height_overrides().iter().zip(oracle.height_overrides().iter()) {
        assert_eq!(a.0, b.0, "{ctx}: override index mismatch");
        assert_eq!(a.1.to_bits(), b.1.to_bits(), "{ctx}: override line_height mismatch at {}", a.0);
        assert_eq!(a.2.to_bits(), b.2.to_bits(), "{ctx}: override first_subrow_height mismatch at {}", a.0);
    }
    for i in 0..got.line_count() {
        assert_eq!(got.visual_rows(i), oracle.visual_rows(i), "{ctx}: visual_rows mismatch at line {i}");
    }
    assert!(got.same_layout(oracle), "{ctx}: same_layout must be true");
}

fn make_short_lines(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("l{i}")).collect()
}

fn make_wrapped_lines(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| match i % 16 {
            0 => format!("fn wrap_{i}(alpha: i32, beta: i32, gamma: i32, delta: i32) -> i32 {{ alpha + beta }}"),
            5 => format!("unbroken_tok_{i}_{}", "w".repeat(36)),
            11 => String::new(),
            _ => format!("s{i}"),
        })
        .collect()
}

#[test]
fn large_docs_stay_within_budget_and_remeasure_at_most_one_block() {
    // Isolate each document size on a fresh thread so cold loads never reuse an earlier size's cache.
    for &n in &[32_762usize, 32_763, 50_000, 170_300] {
        std::thread::spawn(move || {
            let k = Kit::neutral(true);
            let style = k.ty.mono;
            let mut lines = make_short_lines(n);
            let doc0 = lines.join("\n");
            take_measured_logical_lines();
            let got0 = line_metrics_per_logical_line(&doc0, lines.len(), style, None, false, None);
            let cold = take_measured_logical_lines();
            assert_eq!(cold, n, "n={n}: cold load must measure all lines");
            let oracle0 = line_metrics_per_logical_line_uncached(&doc0, lines.len(), style, None, false, None);
            take_measured_logical_lines();
            assert_metrics_eq(&got0, &oracle0, &format!("cold n={n}"));
            assert!(got0.is_uniform_one(), "n={n}: short nowrap doc must use UniformOne");

            let used = gutter_caches_slot().borrow().wrap_rows_bytes();
            assert!(used > 0 && used <= WRAP_ROWS_BUDGET, "n={n}: cache bytes {used} must be in (0, {WRAP_ROWS_BUDGET}]");

            // Identical query (caret move): 0 lines measured.
            let got_same = line_metrics_per_logical_line(&doc0, lines.len(), style, None, false, None);
            assert_eq!(take_measured_logical_lines(), 0, "n={n}: identical query must measure 0 lines");
            assert!(got_same.same_layout(&got0));

            // Single-character edit in middle: <= 32 lines measured.
            let mid = n / 2;
            lines[mid].push('z');
            let doc1 = lines.join("\n");
            let got1 = line_metrics_per_logical_line(&doc1, lines.len(), style, None, false, None);
            let m1 = take_measured_logical_lines();
            assert!(m1 <= 32, "n={n}: single-char edit measured {m1} > 32 lines");
            assert_eq!(got1.line_count(), n);
            assert_eq!(got1.total_rows(), n);
            assert!(got1.is_uniform_one());

            let used_after = gutter_caches_slot().borrow().wrap_rows_bytes();
            assert!(
                used_after <= WRAP_ROWS_BUDGET,
                "n={n}: post-edit cache bytes {used_after} exceeded {WRAP_ROWS_BUDGET}",
            );
        })
        .join()
        .unwrap();
    }

    // Adaptive block fingerprint table stays <= 96 KiB even past 1,000,000 lines.
    let bs_1m = choose_block_lines(1_000_000).expect("1M lines uses Tier 2");
    assert!(bs_1m >= 128 && bs_1m.is_power_of_two());
    assert!(1_000_000usize.div_ceil(bs_1m as usize) * 12 <= 96 * 1024);
}

#[test]
fn large_grouped_block_size_crossing_32_to_64_and_64_to_32_stays_incremental() {
    std::thread::spawn(|| {
        assert_eq!(choose_block_lines(262_144), Some(32));
        assert_eq!(choose_block_lines(262_145), Some(64));
        let k = Kit::neutral(true);
        let style = k.ty.mono;

        let mut lines: Vec<String> = vec!["a".to_string(); 262_144];
        let doc_32 = lines.join("\n");
        take_measured_logical_lines();
        let got0 = line_metrics_per_logical_line(&doc_32, lines.len(), style, None, false, None);
        assert_eq!(take_measured_logical_lines(), 262_144);
        assert!(got0.is_uniform_one());

        // Cross 32 -> 64 (Enter) and 64 -> 32 (Backspace + edit) near start, mid, and end.
        for &pos in &[5usize, 131_072, 262_140] {
            lines.insert(pos + 1, "b".to_string());
            let doc_64 = lines.join("\n");
            let got_up = line_metrics_per_logical_line(&doc_64, lines.len(), style, None, false, None);
            let m_up = take_measured_logical_lines();
            assert!(
                (1..=128).contains(&m_up),
                "262,144 -> 262,145 (32 -> 64) at {pos} measured {m_up} lines (expected 1..=128)",
            );
            assert_eq!(got_up.line_count(), 262_145);
            assert!(got_up.is_uniform_one());
            assert!(gutter_caches_slot().borrow().wrap_rows_bytes() <= WRAP_ROWS_BUDGET);

            lines.remove(pos + 1);
            lines[pos].push('c');
            let doc_back = lines.join("\n");
            let got_dn = line_metrics_per_logical_line(&doc_back, lines.len(), style, None, false, None);
            let m_dn = take_measured_logical_lines();
            assert!(
                (1..=128).contains(&m_dn),
                "262,145 -> 262,144 (64 -> 32) at {pos} measured {m_dn} lines (expected 1..=128)",
            );
            assert_eq!(got_dn.line_count(), 262_144);
            assert!(got_dn.is_uniform_one());
            assert!(gutter_caches_slot().borrow().wrap_rows_bytes() <= WRAP_ROWS_BUDGET);
        }
    })
    .join()
    .unwrap();
}

#[test]
fn large_soft_wrap_and_wrap_anywhere_edits_match_uncached_oracle() {
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style = k.ty.mono;
        let width = Some(180.0);

        for wrap_anywhere in [false, true] {
            let mut lines = make_wrapped_lines(33_000);
            let doc0 = lines.join("\n");
            take_measured_logical_lines();
            let got0 = line_metrics_per_logical_line(&doc0, lines.len(), style, width, wrap_anywhere, None);
            assert_eq!(take_measured_logical_lines(), lines.len());
            let oracle0 = line_metrics_per_logical_line_uncached(&doc0, lines.len(), style, width, wrap_anywhere, None);
            take_measured_logical_lines();
            assert_metrics_eq(&got0, &oracle0, &format!("wrap_anywhere={wrap_anywhere} cold"));

            // Edit a short line into a long multi-row wrapped line and back.
            lines[16_500] = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi".to_string();
            let doc1 = lines.join("\n");
            let got1 = line_metrics_per_logical_line(&doc1, lines.len(), style, width, wrap_anywhere, None);
            let m1 = take_measured_logical_lines();
            assert!(m1 <= 32, "wrap_anywhere={wrap_anywhere}: single edit measured {m1} > 32");
            let oracle1 = line_metrics_per_logical_line_uncached(&doc1, lines.len(), style, width, wrap_anywhere, None);
            take_measured_logical_lines();
            assert_metrics_eq(&got1, &oracle1, &format!("wrap_anywhere={wrap_anywhere} edit"));
            assert!(got1.visual_rows(16_500) >= 2);

            let used = gutter_caches_slot().borrow().wrap_rows_bytes();
            assert!(used > 0 && used <= WRAP_ROWS_BUDGET, "wrap cache bytes {used} > {WRAP_ROWS_BUDGET}");
        }
    })
    .join()
    .unwrap();
}

#[test]
fn large_enter_backspace_paste_undo_and_folds_match_uncached_oracle() {
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style = k.ty.mono;
        let width = Some(180.0);
        let mut lines = make_wrapped_lines(33_500);
        let doc0 = lines.join("\n");
        let _ = line_metrics_per_logical_line(&doc0, lines.len(), style, width, false, None);
        take_measured_logical_lines();

        // Enter split & Backspace join near line 5, middle, and end.
        for &target in &[5usize, 16_750, 33_495] {
            lines.insert(target + 1, format!("inserted tail at {target} alpha beta gamma delta epsilon"));
            let doc_ins = lines.join("\n");
            let got_ins = line_metrics_per_logical_line(&doc_ins, lines.len(), style, width, false, None);
            let m_ins = take_measured_logical_lines();
            assert!(m_ins <= 64, "Enter at {target} measured {m_ins} > 64 lines");
            let oracle_ins = line_metrics_per_logical_line_uncached(&doc_ins, lines.len(), style, width, false, None);
            take_measured_logical_lines();
            assert_metrics_eq(&got_ins, &oracle_ins, &format!("Enter at {target}"));

            let joined = lines.remove(target + 1);
            lines[target].push_str(&joined);
            let doc_join = lines.join("\n");
            let got_join = line_metrics_per_logical_line(&doc_join, lines.len(), style, width, false, None);
            let m_join = take_measured_logical_lines();
            assert!(m_join <= 64, "Backspace at {target} measured {m_join} > 64 lines");
            let oracle_join = line_metrics_per_logical_line_uncached(&doc_join, lines.len(), style, width, false, None);
            take_measured_logical_lines();
            assert_metrics_eq(&got_join, &oracle_join, &format!("Backspace at {target}"));
        }

        // Multi-line paste (10 lines) + undo back to pre-paste state.
        let pre_paste = lines.join("\n");
        let _ = line_metrics_per_logical_line(&pre_paste, lines.len(), style, width, false, None);
        take_measured_logical_lines();
        let paste_at = 10_000;
        let pasted: Vec<String> = (0..10)
            .map(|i| format!("pasted line {i} with enough words to wrap across multiple gutter rows"))
            .collect();
        lines.splice(paste_at..paste_at, pasted);
        let doc_paste = lines.join("\n");
        let got_paste = line_metrics_per_logical_line(&doc_paste, lines.len(), style, width, false, None);
        let m_paste = take_measured_logical_lines();
        assert!(m_paste <= 64, "10-line paste measured {m_paste} > 64 lines");
        let oracle_paste = line_metrics_per_logical_line_uncached(&doc_paste, lines.len(), style, width, false, None);
        take_measured_logical_lines();
        assert_metrics_eq(&got_paste, &oracle_paste, "multi-line paste");

        lines.drain(paste_at..paste_at + 10);
        let doc_undo = lines.join("\n");
        assert_eq!(doc_undo, pre_paste);
        let got_undo = line_metrics_per_logical_line(&doc_undo, lines.len(), style, width, false, None);
        let m_undo = take_measured_logical_lines();
        assert!(m_undo <= 64, "undo of 10-line paste measured {m_undo} > 64 lines");
        let oracle_undo = line_metrics_per_logical_line_uncached(&doc_undo, lines.len(), style, width, false, None);
        take_measured_logical_lines();
        assert_metrics_eq(&got_undo, &oracle_undo, "undo paste");

        // Fold collapse & expand above 32,763 lines.
        let expanded_src = lines.join("\n");
        let got_exp0 = line_metrics_per_logical_line(&expanded_src, lines.len(), style, width, false, None);
        take_measured_logical_lines();
        let fold_map = FoldMap::new(lines.len(), &[FoldRange::collapsed(5_000, 5_120)]);
        let collapsed_disp = fold_map.display_text(&expanded_src, None);
        let vis_count = fold_map.visible_source_lines().len();
        let got_fold = line_metrics_per_logical_line(&collapsed_disp, vis_count, style, width, false, None);
        let m_fold = take_measured_logical_lines();
        assert!(m_fold <= 64, "fold collapse measured {m_fold} > 64 lines");
        let oracle_fold = line_metrics_per_logical_line_uncached(&collapsed_disp, vis_count, style, width, false, None);
        take_measured_logical_lines();
        assert_metrics_eq(&got_fold, &oracle_fold, "fold collapse");

        let got_unfold = line_metrics_per_logical_line(&expanded_src, lines.len(), style, width, false, None);
        assert_eq!(take_measured_logical_lines(), 0, "re-expanding retained large fold must measure 0 lines");
        assert!(got_unfold.same_layout(&got_exp0));
    })
    .join()
    .unwrap();
}

#[test]
fn large_cjk_height_overrides_and_dense_rebasing_match_uncached_oracle() {
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style = k.ty.mono;
        let mut lines = make_short_lines(33_000);
        // Seed a few CJK lines so default_row_height stays Latin while CJK lines record overrides.
        for idx in [10usize, 10_000, 25_000] {
            lines[idx] = format!("中文混合行 {idx} 高度覆盖验证");
        }
        let doc0 = lines.join("\n");
        let got0 = line_metrics_per_logical_line(&doc0, lines.len(), style, None, false, None);
        take_measured_logical_lines();
        let oracle0 = line_metrics_per_logical_line_uncached(&doc0, lines.len(), style, None, false, None);
        take_measured_logical_lines();
        assert_metrics_eq(&got0, &oracle0, "sparse CJK cold");

        // Single edit adding a CJK line at 15,000 updates overrides incrementally.
        lines[15_000] = "新增中文行 15000".to_string();
        let doc1 = lines.join("\n");
        let got1 = line_metrics_per_logical_line(&doc1, lines.len(), style, None, false, None);
        assert!(take_measured_logical_lines() <= 32);
        let oracle1 = line_metrics_per_logical_line_uncached(&doc1, lines.len(), style, None, false, None);
        take_measured_logical_lines();
        assert_metrics_eq(&got1, &oracle1, "sparse CJK incremental edit");

        // Replace >50% of lines with CJK to exercise dense override rebasing above 32,763 lines.
        for line in lines.iter_mut().take(20_000) {
            *line = "中文高度重基准测试".to_string();
        }
        let doc2 = lines.join("\n");
        let got2 = line_metrics_per_logical_line(&doc2, lines.len(), style, None, false, None);
        take_measured_logical_lines();
        let oracle2 = line_metrics_per_logical_line_uncached(&doc2, lines.len(), style, None, false, None);
        take_measured_logical_lines();
        assert_metrics_eq(&got2, &oracle2, "dense CJK rebased");
        assert!(
            got2.height_overrides().len() <= lines.len() / 2,
            "dense overrides must rebase to modal height: {} > {}",
            got2.height_overrides().len(),
            lines.len() / 2,
        );
    })
    .join()
    .unwrap();
}

#[test]
fn tier_crossing_multicaret_concurrent_editors_secure_and_rest_trim() {
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style = k.ty.mono;

        // 1a. PerLine -> Grouped tier crossing (~21,845 lines = 256 KiB).
        let mut tier_lines = make_short_lines(21_800);
        let d_t1 = tier_lines.join("\n");
        let _ = line_metrics_per_logical_line(&d_t1, tier_lines.len(), style, None, false, None);
        take_measured_logical_lines();

        let added: Vec<String> = (0..120).map(|i| format!("cross_{i}")).collect();
        tier_lines.splice(10_000..10_000, added);
        let d_t2 = tier_lines.join("\n");
        let got_t2 = line_metrics_per_logical_line(&d_t2, tier_lines.len(), style, None, false, None);
        let m_up = take_measured_logical_lines();
        assert!((1..=200).contains(&m_up), "PerLine -> Grouped crossing measured {m_up} (expected 1..=200)");
        let oracle_t2 = line_metrics_per_logical_line_uncached(&d_t2, tier_lines.len(), style, None, false, None);
        take_measured_logical_lines();
        assert_metrics_eq(&got_t2, &oracle_t2, "PerLine -> Grouped");

        // 1b. Real Grouped -> PerLine reverse crossing on a fresh thread (no retained PerLine entry
        // and with an edit so exact-identity cache hit is impossible).
        std::thread::spawn(|| {
            let k = Kit::neutral(true);
            let style = k.ty.mono;
            let mut rev_lines = make_short_lines(21_920);
            let d_gr = rev_lines.join("\n");
            let _ = line_metrics_per_logical_line(&d_gr, rev_lines.len(), style, None, false, None);
            assert_eq!(take_measured_logical_lines(), 21_920);

            rev_lines.drain(10_000..10_120);
            rev_lines[10_000].push_str("_mutated");
            let d_pl = rev_lines.join("\n");
            let got_pl = line_metrics_per_logical_line(&d_pl, rev_lines.len(), style, None, false, None);
            let m_dn = take_measured_logical_lines();
            assert!(
                (1..=64).contains(&m_dn),
                "Grouped -> PerLine reverse crossing measured {m_dn} (expected 1..=64)",
            );
            let oracle_pl = line_metrics_per_logical_line_uncached(&d_pl, rev_lines.len(), style, None, false, None);
            take_measured_logical_lines();
            assert_metrics_eq(&got_pl, &oracle_pl, "Grouped -> PerLine");
        })
        .join()
        .unwrap();

        // 2. Multi-caret simultaneous edits at opposite ends of a 50,000-line file.
        let mut mc_lines = make_short_lines(50_000);
        let mc0 = mc_lines.join("\n");
        let _ = line_metrics_per_logical_line(&mc0, mc_lines.len(), style, Some(180.0), false, None);
        take_measured_logical_lines();

        mc_lines[0] = "top caret edit alpha beta gamma delta epsilon zeta eta theta iota kappa".to_string();
        mc_lines[49_999] = "bottom caret edit alpha beta gamma delta epsilon zeta eta theta iota".to_string();
        let mc1 = mc_lines.join("\n");
        let got_mc = line_metrics_per_logical_line(&mc1, mc_lines.len(), style, Some(180.0), false, None);
        let m_mc = take_measured_logical_lines();
        assert!(m_mc <= 64, "opposite-end multi-caret edit measured {m_mc} > 64 lines");
        let oracle_mc = line_metrics_per_logical_line_uncached(&mc1, mc_lines.len(), style, Some(180.0), false, None);
        take_measured_logical_lines();
        assert_metrics_eq(&got_mc, &oracle_mc, "multi-caret 50k");
        assert!(got_mc.visual_rows(0) >= 2 && got_mc.visual_rows(49_999) >= 2);

        // 3. Multiple concurrent large editors share the cache without thrashing.
        let doc_a = (0..40_000).map(|i| format!("ed_a_{i}")).collect::<Vec<_>>().join("\n");
        let doc_b = (0..40_000).map(|i| format!("ed_b_{i}")).collect::<Vec<_>>().join("\n");
        let _ = line_metrics_per_logical_line(&doc_a, 40_000, style, None, false, None);
        let _ = line_metrics_per_logical_line(&doc_b, 40_000, style, None, false, None);
        take_measured_logical_lines();
        let _ = line_metrics_per_logical_line(&doc_a, 40_000, style, None, false, None);
        let _ = line_metrics_per_logical_line(&doc_b, 40_000, style, None, false, None);
        assert_eq!(take_measured_logical_lines(), 0, "two 40k editors must both hit cache without thrashing");
        assert!(gutter_caches_slot().borrow().wrap_rows_bytes() <= WRAP_ROWS_BUDGET);
    })
    .join()
    .unwrap();

    // 4. `.secure()` uncached bypass never touches wrap_rows cache; rt.rest() & trim_unused() zero bytes & gauge.
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style = k.ty.mono;
        let secret = make_short_lines(34_000).join("\n");
        let sec_plan = GutterPlan::build_with_folds_secure(
            &secret,
            &secret,
            34_000,
            style,
            GutterOptions {
                first_line: 1,
                min_digits: None,
                explicit_width: None,
                active_line: Some(10),
                wrap_width: None,
                wrap_pending: false,
                wrap_anywhere: false,
                word_break: rune::WordBreak::Normal,
                line_starts: None,
                format_numbers: true,
            },
            None,
            None,
        );
        assert_eq!(sec_plan.uniform_rows.map(|(c, _)| c), Some(34_000));
        assert_eq!(gutter_caches_slot().borrow().wrap_rows_bytes(), 0, ".secure() must never populate wrap_rows");

        struct App {
            show: bool,
            doc: String,
            slot: Rc<RefCell<Option<Rc<RefCell<GutterCaches>>>>>,
            scratch: Rc<RefCell<Option<Rc<RefCell<super::WrapRowsScratch>>>>>,
        }
        fn view(s: &App, _: &mut Cx<App>) -> El {
            let out = if s.show {
                LineNumberGutter::new(&s.doc).wrap_width(Some(180.0)).build(&Kit::neutral(true))
            } else {
                el()
            };
            *s.slot.borrow_mut() = Some(gutter_caches_slot());
            *s.scratch.borrow_mut() = Some(wrap_rows_scratch_slot());
            out
        }
        let cap = Rc::new(RefCell::new(None));
        let scratch_cap = Rc::new(RefCell::new(None));
        let doc = make_short_lines(33_000).join("\n");
        let mut rt = Runtime::new(
            App { show: true, doc, slot: Rc::clone(&cap), scratch: Rc::clone(&scratch_cap) },
            view,
            (240.0, 160.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let slot = cap.borrow().clone().expect("gutter cache slot");
        let scratch_slot = scratch_cap.borrow().clone().expect("wrap_rows scratch slot");
        let live_bytes = slot.borrow().wrap_rows_bytes();
        let live_gauge = slot.borrow().wrap_rows.gauge_bytes();
        assert!(live_bytes > 0 && live_bytes <= WRAP_ROWS_BUDGET);
        assert!(live_gauge >= live_bytes && SYNTAX_GAUGE.get() >= live_gauge as i64);

        // trim_unused past stale commit window clears wrap_rows & its SYNTAX_GAUGE payload lease.
        slot.borrow_mut().trim_unused(u64::MAX / 2);
        assert_eq!(slot.borrow().wrap_rows_bytes(), 0, "stale trim_unused must zero wrap_rows_bytes");
        assert_eq!(
            slot.borrow().wrap_rows.gauge_payload_bytes(),
            0,
            "stale trim_unused must release SYNTAX_GAUGE payload lease",
        );

        // Re-populate, hide, and rt.rest() zeroes wrap_rows, SYNTAX_GAUGE lease, and scratch capacity.
        rt.update(|s, _| s.show = true);
        rt.frame(1.0 / 60.0);
        assert!(slot.borrow().wrap_rows_bytes() > 0);
        rt.update(|s, _| s.show = false);
        rt.frame(2.0 / 60.0);
        rt.rest();
        assert_eq!(slot.borrow().wrap_rows_bytes(), 0, "rt.rest() must zero wrap_rows_bytes");
        assert_eq!(slot.borrow().wrap_rows.gauge_bytes(), 0, "rt.rest() must release SYNTAX_GAUGE lease");
        assert_eq!(scratch_slot.borrow().hashes.capacity(), 0, "rt.rest() must shrink scratch");
    })
    .join()
    .unwrap();
}

#[test]
fn gutter_plan_uniform_fast_path_matches_general_path_across_digit_boundaries() {
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style: TextStyle = k.ty.mono;
        let line_count = 1_020usize;
        let doc = make_short_lines(line_count).join("\n");
        // An expanded fold forces the non-uniform path while keeping identical visible lines & text.
        let expanded_fold = FoldMap::new(line_count, &[FoldRange::expanded(0, 5)]);

        for &first_line in &[1usize, 9, 98, 999] {
            for &active_line in &[0usize, 1, 2, 8, 9, 10, 99, 100, 999, 1_019] {
                let opts = GutterOptions {
                    first_line,
                    min_digits: None,
                    explicit_width: None,
                    active_line: Some(active_line),
                    wrap_width: None,
                    wrap_pending: false,
                    wrap_anywhere: false,
                    word_break: rune::WordBreak::Normal,
                    line_starts: None,
                    format_numbers: true,
                };
                let fast = GutterPlan::build_with_folds(&doc, &doc, line_count, style, opts, None, None);
                let general = GutterPlan::build_with_folds(
                    &doc,
                    &doc,
                    line_count,
                    style,
                    opts,
                    Some(&expanded_fold),
                    None,
                );

                assert!(fast.uniform_rows.is_some(), "first_line={first_line}: expected uniform fast path");
                assert!(fast.row_to_source_line.is_empty(), "uniform plan must leave row_to_source_line empty");
                assert!(fast.row_ys.is_empty(), "uniform plan must leave row_ys empty");
                assert!(general.uniform_rows.is_none());

                assert_eq!(fast.gutter_text.as_str(), general.gutter_text.as_str(), "first={first_line} active={active_line}");
                assert_eq!(fast.active_num_range, general.active_num_range, "first={first_line} active={active_line}");
                assert_eq!(
                    &fast.gutter_text[fast.active_num_range.clone()],
                    (first_line + active_line).to_string().as_str(),
                );
                assert_eq!(fast.active_y.to_bits(), general.active_y.to_bits());
                assert_eq!(fast.active_h.to_bits(), general.active_h.to_bits());
                assert_eq!(fast.total_height.to_bits(), general.total_height.to_bits());

                let pad_y = 6.0f32;
                let row_h = fast.uniform_rows.unwrap().1;
                for &probe_line in &[0usize, 1, 9, 100, 511, 1_018, 1_019] {
                    let exact_y = pad_y + (probe_line as f64 * f64::from(row_h)) as f32;
                    for &y in &[exact_y - 0.01, exact_y, exact_y + 0.01, exact_y + row_h * 0.5] {
                        assert_eq!(
                            fast.hit_source_line(y, pad_y),
                            general.hit_source_line(y, pad_y),
                            "hit_source_line mismatch at first={first_line} probe={probe_line} y={y}",
                        );
                    }
                }
                for &edge_y in &[-50.0f32, 0.0, pad_y, pad_y + fast.total_height + 500.0, f32::NAN, f32::INFINITY] {
                    assert_eq!(
                        fast.hit_source_line(edge_y, pad_y),
                        general.hit_source_line(edge_y, pad_y),
                        "edge hit_source_line mismatch at y={edge_y}",
                    );
                }
            }
        }

        // Verify VisualRowCounts compact transitions (UniformOne -> Sparse -> Packed -> UniformOne).
        let u = VisualRowCounts::from_rows_fn(100, |_| 1);
        assert!(u.is_uniform_one() && u.estimated_bytes() == 0 && u.total_rows() == 100);
        let sp = u.patch_spans(&[(5, &[3, 1, 2])]);
        assert!(!sp.is_uniform_one() && sp.total_rows() == 103 && sp.get(5) == 3 && sp.get(7) == 2);
        let pk = VisualRowCounts::from_rows_fn(16, |i| if i == 0 { 300 } else { 2 });
        assert_eq!(pk.get(0), 300);
        assert_eq!(pk.get(15), 2);
        assert_eq!(pk.total_rows(), 300 + 30);
        let back_u = pk.splice_range(0, 0, 16, &[1u32; 16]);
        assert!(back_u.is_uniform_one() && back_u.estimated_bytes() == 0);
    })
    .join()
    .unwrap();
}

fn oracle_from_measure_line_metrics(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    line_starts: Option<&[usize]>,
) -> CachedLineMetrics {
    use std::collections::HashMap;
    let line_starts = line_starts.filter(|s| !s.is_empty());
    let line_count = line_starts.map_or(line_count, <[usize]>::len).max(1);
    let line_px = style.line_px();
    if display_text.is_empty() {
        return CachedLineMetrics::empty_uniform(line_count, line_px);
    }
    let opts = super::measure::layout_options(wrap_width, wrap_anywhere, rune::WordBreak::Normal);
    let lines = rune::text::measure_line_metrics_with(display_text, style, wrap_width, opts);
    let mut per_line: Vec<Vec<f32>> = vec![Vec::new(); line_count];
    let bytes = display_text.as_bytes();
    if let Some(starts) = line_starts {
        let base = starts[0];
        let last_rel = starts[starts.len() - 1].saturating_sub(base);
        let trailing_nl = bytes.last() == Some(&b'\n');
        let mut logical = 0usize;
        for line in lines {
            let start = line.range.start.min(bytes.len());
            if line.range.is_empty() && start == bytes.len() && trailing_nl && last_rel < bytes.len() {
                continue;
            }
            while logical + 1 < starts.len() && starts[logical + 1].saturating_sub(base) <= start {
                logical += 1;
            }
            let h = if line.line_height.is_finite() && line.line_height > 0.0 {
                line.line_height
            } else {
                line_px
            };
            per_line[logical].push(h);
        }
    } else {
        let mut cursor = 0usize;
        let mut logical = 0usize;
        for line in lines {
            let start = line.range.start.min(bytes.len());
            while cursor < start {
                if bytes[cursor] == b'\n' {
                    logical += 1;
                }
                cursor += 1;
            }
            if let Some(slot) = per_line.get_mut(logical) {
                let h = if line.line_height.is_finite() && line.line_height > 0.0 {
                    line.line_height
                } else {
                    line_px
                };
                slot.push(h);
            }
        }
    }
    let mut rows_vec = Vec::with_capacity(line_count);
    let mut first_hs = Vec::with_capacity(line_count);
    let mut line_hs = Vec::with_capacity(line_count);
    for s in &per_line {
        if s.is_empty() {
            rows_vec.push(1u32);
            first_hs.push(line_px);
            line_hs.push(line_px);
        } else {
            let sum: f64 = s.iter().map(|&h| f64::from(h)).sum();
            let lh = sum as f32;
            rows_vec.push(s.len() as u32);
            first_hs.push(s[0]);
            line_hs.push(if lh.is_finite() && lh > 0.0 { lh } else { line_px });
        }
    }
    let mut counts: HashMap<u32, usize> = HashMap::new();
    for &h in &first_hs {
        if h.is_finite() && h > 0.0 {
            *counts.entry(height_bits(h)).or_insert(0) += 1;
        }
    }
    let fb = height_bits(line_px);
    let default_h = counts
        .into_iter()
        .max_by(|&(ba, ca), &(bb, cb)| ca.cmp(&cb).then_with(|| (ba == fb).cmp(&(bb == fb))).then_with(|| bb.cmp(&ba)))
        .map_or(line_px, |(bits, _)| f32::from_bits(bits));
    let rows = VisualRowCounts::from_rows_fn(line_count, |i| rows_vec[i]);
    let mut overrides = Vec::new();
    for i in 0..line_count {
        let vis = rows_vec[i];
        let expected_lh = (f64::from(vis) * f64::from(default_h)) as f32;
        if height_bits(line_hs[i]) != height_bits(expected_lh) || height_bits(first_hs[i]) != height_bits(default_h) {
            overrides.push((i as u32, line_hs[i], first_hs[i]));
        }
    }
    CachedLineMetrics::from_parts(rows, default_h, overrides.into())
}

#[test]
fn streaming_full_measure_matches_measure_line_metrics_across_edge_cases() {
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style = k.ty.mono;

        // 1. > 64 KiB multi-chunk document with FoldMap.
        let src_lines: Vec<String> = (0..1_800)
            .map(|i| format!("fn multi_chunk_line_{i:04}(alpha: usize, beta: usize) {{ alpha + beta }}"))
            .collect();
        let src = src_lines.join("\n");
        assert!(src.len() > 65_536);
        let fold_map = FoldMap::new(src_lines.len(), &[FoldRange::collapsed(200, 450), FoldRange::collapsed(900, 1_100)]);
        let folded_disp = fold_map.display_text(&src, None);
        let vis_lines = fold_map.visible_source_lines().len();
        for width in [None, Some(220.0)] {
            let got = line_metrics_per_logical_line(&folded_disp, vis_lines, style, width, false, None);
            let oracle = oracle_from_measure_line_metrics(&folded_disp, vis_lines, style, width, false, None);
            assert_metrics_eq(&got, &oracle, &format!("folded >64KiB width={width:?}"));
            let sec = line_metrics_per_logical_line_uncached(&folded_disp, vis_lines, style, width, false, None);
            assert_metrics_eq(&sec, &oracle, &format!("folded secure width={width:?}"));
        }

        // 2. Explicit line_starts including mid-UTF-8-codepoint fallback (`!scan_ok`).
        let utf8_doc = format!("é_first_line\n{}\né_last_line\n", "regular_code_line_payload\n".repeat(1_000));
        let mut valid_starts = vec![0usize];
        for (idx, b) in utf8_doc.bytes().enumerate() {
            if b == b'\n' {
                valid_starts.push(idx + 1);
            }
        }
        let got_valid = line_metrics_per_logical_line(&utf8_doc, valid_starts.len(), style, Some(180.0), false, Some(&valid_starts));
        let oracle_valid = oracle_from_measure_line_metrics(&utf8_doc, valid_starts.len(), style, Some(180.0), false, Some(&valid_starts));
        assert_metrics_eq(&got_valid, &oracle_valid, "explicit valid line_starts");

        // Force `!scan_ok` by pointing starts[1] inside the 2-byte 'é' (byte 1).
        let bad_starts = vec![0usize, 1, valid_starts[1], valid_starts[2]];
        let got_bad = line_metrics_per_logical_line(&utf8_doc, bad_starts.len(), style, None, false, Some(&bad_starts));
        let oracle_bad = oracle_from_measure_line_metrics(&utf8_doc, bad_starts.len(), style, None, false, Some(&bad_starts));
        assert_metrics_eq(&got_bad, &oracle_bad, "mid-UTF-8 line_starts !scan_ok");

        // 3. CRLF + trailing empty lines spanning > 64 KiB.
        let crlf_doc = format!("{}\r\n\r\n", (0..2_200).map(|i| format!("crlf_row_{i:04}_content_abcdefghij")).collect::<Vec<_>>().join("\r\n"));
        assert!(crlf_doc.len() > 65_536);
        let crlf_lines = crlf_doc.bytes().filter(|&b| b == b'\n').count() + 1;
        let got_crlf = line_metrics_per_logical_line(&crlf_doc, crlf_lines, style, None, false, None);
        let oracle_crlf = oracle_from_measure_line_metrics(&crlf_doc, crlf_lines, style, None, false, None);
        assert_metrics_eq(&got_crlf, &oracle_crlf, "CRLF trailing empty >64KiB");

        // 4. Line-0 CJK outlier rebasing (`base_h != modal_h` at finish()).
        let mut outlier_lines = Vec::with_capacity(1_500);
        outlier_lines.push("首行中文异常高度测试 0".to_string());
        for i in 1..1_500 {
            outlier_lines.push(format!("ascii_majority_line_{i:04}_body"));
        }
        let outlier_doc = outlier_lines.join("\n");
        let got_out = line_metrics_per_logical_line(&outlier_doc, outlier_lines.len(), style, None, false, None);
        let oracle_out = oracle_from_measure_line_metrics(&outlier_doc, outlier_lines.len(), style, None, false, None);
        assert_metrics_eq(&got_out, &oracle_out, "line-0 CJK outlier rebasing");
        let got_out_sec = line_metrics_per_logical_line_uncached(&outlier_doc, outlier_lines.len(), style, Some(160.0), false, None);
        let oracle_out_sec = oracle_from_measure_line_metrics(&outlier_doc, outlier_lines.len(), style, Some(160.0), false, None);
        assert_metrics_eq(&got_out_sec, &oracle_out_sec, "line-0 CJK outlier wrapped secure");

        // 5. > 32 KiB single lines (unwrapped and wrapped, cached and secure).
        let huge_single = "token_0123456789 ".repeat(2_200);
        assert!(huge_single.len() > 32_768);
        for (width, wrap_any) in [(None, false), (Some(240.0), false), (Some(240.0), true)] {
            let got = line_metrics_per_logical_line(&huge_single, 1, style, width, wrap_any, None);
            let sec = line_metrics_per_logical_line_uncached(&huge_single, 1, style, width, wrap_any, None);
            let oracle = oracle_from_measure_line_metrics(&huge_single, 1, style, width, wrap_any, None);
            assert_metrics_eq(&got, &oracle, &format!(">32KiB single width={width:?} any={wrap_any}"));
            assert_metrics_eq(&sec, &oracle, &format!(">32KiB single secure width={width:?} any={wrap_any}"));
        }
    })
    .join()
    .unwrap();
}