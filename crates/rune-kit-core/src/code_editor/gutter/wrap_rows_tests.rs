use std::cell::RefCell;
use std::rc::Rc;

use rune::text::{RichLayoutOptions, measure_lines_with};
use rune::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, el};

use super::wrap_rows::take_measured_logical_lines;
use super::{GutterOptions, GutterPlan, visual_rows_per_logical_line};
use crate::code_editor::fold::{FoldMap, FoldRange};
use crate::{CodeEditor, Kit};

/// Reference oracle matching full-document `measure_lines_with` row counting.
fn reference_rows(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: f32,
    wrap_anywhere: bool,
    line_starts: Option<&[usize]>,
) -> Vec<usize> {
    let line_starts = line_starts.filter(|s| !s.is_empty());
    let line_count = line_starts.map_or(line_count, <[usize]>::len).max(1);
    if display_text.is_empty() {
        return vec![1usize; line_count];
    }
    let options = if wrap_anywhere { RichLayoutOptions::new().wrap_anywhere() } else { RichLayoutOptions::default() };
    let lines = measure_lines_with(display_text, style, Some(wrap_width), options);
    let mut counts = vec![0usize; line_count];
    if !lines.is_empty() {
        let bytes = display_text.as_bytes();
        if let Some(starts) = line_starts {
            let base = starts[0];
            let last_rel = starts[starts.len() - 1].saturating_sub(base);
            let trailing_nl = bytes.last() == Some(&b'\n');
            let mut logical = 0usize;
            for (range, _) in lines {
                let start = range.start.min(bytes.len());
                if range.is_empty() && start == bytes.len() && trailing_nl && last_rel < bytes.len() {
                    continue;
                }
                while logical + 1 < starts.len() && starts[logical + 1].saturating_sub(base) <= start {
                    logical += 1;
                }
                counts[logical] += 1;
            }
        } else {
            let mut cursor = 0usize;
            let mut logical = 0usize;
            for (range, _) in lines {
                let start = range.start.min(bytes.len());
                while cursor < start {
                    if bytes[cursor] == b'\n' {
                        logical += 1;
                    }
                    cursor += 1;
                }
                if let Some(slot) = counts.get_mut(logical) {
                    *slot += 1;
                }
            }
        }
    }
    for c in &mut counts {
        if *c == 0 {
            *c = 1;
        }
    }
    counts
}

fn build_fixture(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| match i % 7 {
            0 => format!("fn item_{i:03}(alpha: i32, beta: i32, gamma: i32) -> i32 {{ alpha + beta + gamma }}"),
            1 => String::new(),
            2 => format!("\t\tlet tabbed_{i:03} = \"wide tabbed content that wraps cleanly across narrow widths\";"),
            3 => format!("// 中文测试行 {i:03} 很长的中文字符内容用于验证软换行计数一致性"),
            4 => format!("unbroken_token_{i:03}_{}", "x".repeat(48)),
            5 => format!("short_{i}"),
            _ => format!("alpha beta gamma delta epsilon zeta eta theta iota kappa lambda {i}"),
        })
        .collect()
}

#[test]
fn incremental_visual_rows_matches_full_measure_and_remeasures_only_changed_lines() {
    std::thread::spawn(|| {
    let k = Kit::neutral(true);
    let style = k.ty.mono;
    let width = 180.0;
    let mut lines = build_fixture(320);

    // 1. Cold load measures all 320 lines and matches full-document reference identically.
    let doc0 = lines.join("\n");
    take_measured_logical_lines();
    let got0 = visual_rows_per_logical_line(&doc0, lines.len(), style, width, false, None);
    let cold_measured = take_measured_logical_lines();
    assert_eq!(cold_measured, lines.len(), "cold load measures all logical lines");
    assert_eq!(&*got0, &reference_rows(&doc0, lines.len(), style, width, false, None));

    // 2. Identical query (caret/selection move): 0 lines measured.
    let got_same = visual_rows_per_logical_line(&doc0, lines.len(), style, width, false, None);
    assert_eq!(take_measured_logical_lines(), 0, "unchanged text must measure 0 logical lines");
    assert_eq!(&*got_same, &*got0);

    // 3. Single-character edit in middle line (line 160): measures <= 1 logical line.
    lines[160].push_str(" extra words that force additional wrapping on this line");
    let doc1 = lines.join("\n");
    let got1 = visual_rows_per_logical_line(&doc1, lines.len(), style, width, false, None);
    let m1 = take_measured_logical_lines();
    assert!(m1 <= 1, "single-line character edit must measure <= 1 line, measured {m1}");
    assert_eq!(&*got1, &reference_rows(&doc1, lines.len(), style, width, false, None));

    // 4. Newline insert splitting wrapped line 160 into two lines: measures <= 2 logical lines.
    let tail = lines[160].split_off(24);
    lines.insert(161, tail);
    let doc2 = lines.join("\n");
    let got2 = visual_rows_per_logical_line(&doc2, lines.len(), style, width, false, None);
    let m2 = take_measured_logical_lines();
    assert!(m2 <= 2, "newline split must measure <= 2 lines, measured {m2}");
    assert_eq!(&*got2, &reference_rows(&doc2, lines.len(), style, width, false, None));

    // 5. Newline delete joining lines 160 and 161 back together: measures <= 1 logical line.
    let joined_tail = lines.remove(161);
    lines[160].push_str(&joined_tail);
    let doc3 = lines.join("\n");
    let got3 = visual_rows_per_logical_line(&doc3, lines.len(), style, width, false, None);
    let m3 = take_measured_logical_lines();
    assert!(m3 <= 1, "newline join must measure <= 1 line, measured {m3}");
    assert_eq!(&*got3, &reference_rows(&doc3, lines.len(), style, width, false, None));

    // 6. Edit on first line (0) and last line (len - 1): each measures <= 1 logical line.
    lines[0].push_str(" tail0");
    let doc_head = lines.join("\n");
    let got_head = visual_rows_per_logical_line(&doc_head, lines.len(), style, width, false, None);
    assert!(take_measured_logical_lines() <= 1, "line 0 edit must measure <= 1 line");
    assert_eq!(&*got_head, &reference_rows(&doc_head, lines.len(), style, width, false, None));

    let last_idx = lines.len() - 1;
    lines[last_idx].push_str(" tail_end");
    let doc_tail = lines.join("\n");
    let got_tail = visual_rows_per_logical_line(&doc_tail, lines.len(), style, width, false, None);
    assert!(take_measured_logical_lines() <= 1, "last line edit must measure <= 1 line");
    assert_eq!(&*got_tail, &reference_rows(&doc_tail, lines.len(), style, width, false, None));

    // 7. Empty trailing line added via trailing '\n': measures 0 lines (empty line needs no Parley call).
    let doc_trailing = format!("{doc_tail}\n");
    let got_trailing = visual_rows_per_logical_line(&doc_trailing, lines.len() + 1, style, width, false, None);
    assert!(take_measured_logical_lines() <= 1, "trailing empty line must measure <= 1 line");
    assert_eq!(&*got_trailing, &reference_rows(&doc_trailing, lines.len() + 1, style, width, false, None));

    // 8. Width resize invalidates cleanly and matches full reference at new width.
    let narrow_w = 95.0;
    let got_narrow = visual_rows_per_logical_line(&doc_tail, lines.len(), style, narrow_w, false, None);
    let m_narrow = take_measured_logical_lines();
    assert!(
        m_narrow > 0 && m_narrow <= 2 * lines.len(),
        "unbracketed narrow measures stepped floor + wrapped candidates (got {m_narrow})",
    );
    assert_eq!(&*got_narrow, &reference_rows(&doc_tail, lines.len(), style, narrow_w, false, None));

    // 9. `wrap_anywhere` toggle invalidates cleanly and matches full reference.
    let got_any = visual_rows_per_logical_line(&doc_tail, lines.len(), style, width, true, None);
    assert_eq!(take_measured_logical_lines(), lines.len(), "wrap_anywhere toggle re-measures all lines");
    assert_eq!(&*got_any, &reference_rows(&doc_tail, lines.len(), style, width, true, None));

    // 10. Font/style change invalidates cleanly and matches full reference.
    let big_style = TextStyle::new(style.size + 4.0, style.weight).mono();
    let got_big = visual_rows_per_logical_line(&doc_tail, lines.len(), big_style, width, false, None);
    assert_eq!(take_measured_logical_lines(), lines.len(), "style change re-measures all lines");
    assert_eq!(&*got_big, &reference_rows(&doc_tail, lines.len(), big_style, width, false, None));

    // 11. Fold collapse & expand reuse cached prefix/suffix rows without full re-measurement.
    let expanded_doc = doc_tail.clone();
    let warmed = visual_rows_per_logical_line(&expanded_doc, lines.len(), style, width, false, None);
    assert_eq!(warmed.len(), lines.len());
    take_measured_logical_lines();
    let collapsed = FoldMap::new(lines.len(), &[FoldRange::collapsed(40, 120)]);
    let collapsed_display = collapsed.display_text(&expanded_doc, None);
    let vis_count = collapsed.visible_source_lines().len();
    let got_fold = visual_rows_per_logical_line(&collapsed_display, vis_count, style, width, false, None);
    assert_eq!(take_measured_logical_lines(), 0, "collapsing a fold must measure 0 logical lines");
    assert_eq!(&*got_fold, &reference_rows(&collapsed_display, vis_count, style, width, false, None));
    let got_unfold = visual_rows_per_logical_line(&expanded_doc, lines.len(), style, width, false, None);
    assert_eq!(take_measured_logical_lines(), 0, "re-expanding a fold hits retained cache with 0 lines measured");
    assert_eq!(&*got_unfold, &reference_rows(&expanded_doc, lines.len(), style, width, false, None));

    // 12. Multi-chunk isolation: two unrelated chunks at the same config do not thrash each other.
    let chunk_a = (0..40).map(|i| format!("chunk_a line {i} alpha beta gamma delta")).collect::<Vec<_>>().join("\n");
    let chunk_b = (0..40).map(|i| format!("chunk_b line {i} omega sigma tau upsilon")).collect::<Vec<_>>().join("\n");
    let ra1 = visual_rows_per_logical_line(&chunk_a, 40, style, width, false, None);
    let rb1 = visual_rows_per_logical_line(&chunk_b, 40, style, width, false, None);
    take_measured_logical_lines();
    let ra2 = visual_rows_per_logical_line(&chunk_a, 40, style, width, false, None);
    let rb2 = visual_rows_per_logical_line(&chunk_b, 40, style, width, false, None);
    assert_eq!(take_measured_logical_lines(), 0, "interleaved chunks must both hit cache");
    assert_eq!(&*ra1, &*ra2);
    assert_eq!(&*rb1, &*rb2);
    })
    .join()
    .unwrap();
}

#[test]
fn gutter_plan_with_folds_and_code_editor_gutter_stay_aligned() {
    let k = Kit::neutral(true);
    let style = k.ty.mono;
    let lines = build_fixture(120);
    let source = lines.join("\n");
    let fold_map = FoldMap::new(lines.len(), &[FoldRange::collapsed(10, 30)]);
    let display = fold_map.display_text(&source, None);

    let plan = GutterPlan::build_with_folds(
        &source,
        &display,
        lines.len(),
        style,
        GutterOptions {
            first_line: 1,
            min_digits: None,
            explicit_width: None,
            active_line: Some(35),
            wrap_width: Some(160.0),
            wrap_pending: false,
            wrap_anywhere: false,
            word_break: rune::WordBreak::Normal,
            line_starts: None,
            format_numbers: true,
        },
        Some(&fold_map),
        None,
    );
    let ref_rows = reference_rows(&display, fold_map.visible_source_lines().len(), style, 160.0, false, None);
    let expected_total_rows: usize = ref_rows.iter().sum();
    assert_eq!(plan.gutter_text.matches('\n').count() + 1, expected_total_rows);

    // Mount CodeEditor in both nowrap and wrap modes: gutter height aligns with code pane.
    for wrap in [false, true] {
        struct App {
            code: TextEdit,
            wrap: bool,
        }
        fn view(s: &App, _: &mut Cx<App>) -> El {
            let k = Kit::neutral(true);
            CodeEditor::new(&s.code)
                .wrap(s.wrap)
                .height(220.0)
                .on_edit(|s: &mut App| &mut s.code)
                .build(&k)
        }
        let mut rt = Runtime::new(
            App { code: TextEdit::new(&source), wrap },
            view,
            (420.0, 260.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(2.0 / 60.0);
        let els = rt.elements();
        let gutter = els.iter().find(|e| e.key.as_deref() == Some("gutter-numbers")).expect("gutter-numbers");
        let input = els.iter().find(|e| e.key.as_deref() == Some("input")).expect("input");
        assert!(
            (gutter.rect[3] - input.rect[3]).abs() <= 2.0,
            "wrap={wrap}: gutter height {} must match code input height {}",
            gutter.rect[3],
            input.rect[3],
        );
    }
}

#[test]
fn sub_half_point_width_straddling_word_break_never_shares_stale_bucket() {
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style = k.ty.mono;
        let line = "alpha beta gamma delta epsilon";
        let options = RichLayoutOptions::default();

        let mut lo = 10.0f32;
        let mut hi = 600.0f32;
        assert!(measure_lines_with(line, style, Some(lo), options).len() >= 2);
        assert_eq!(measure_lines_with(line, style, Some(hi), options).len(), 1);
        for _ in 0..32 {
            let mid = 0.5 * (lo + hi);
            if measure_lines_with(line, style, Some(mid), options).len() >= 2 {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        assert!(hi - lo < 0.5, "straddling widths must be within 0.5 pt (lo={lo}, hi={hi})");

        let doc = format!("{line}\nshort");
        let rows_narrow = visual_rows_per_logical_line(&doc, 2, style, lo, false, None);
        let rows_wide = visual_rows_per_logical_line(&doc, 2, style, hi, false, None);
        let rows_narrow_again = visual_rows_per_logical_line(&doc, 2, style, lo, false, None);

        assert_eq!(&*rows_narrow, &reference_rows(&doc, 2, style, lo, false, None));
        assert_eq!(&*rows_wide, &reference_rows(&doc, 2, style, hi, false, None));
        assert_eq!(&*rows_narrow_again, &*rows_narrow);
        assert!(rows_narrow[0] >= 2, "narrow width {lo} must wrap, got {rows_narrow:?}");
        assert_eq!(rows_wide[0], 1, "wide width {hi} must stay on 1 row, got {rows_wide:?}");

        // GutterCaches::update_wrap_width tracks sub-0.5 pt changes without dirtying identical widths.
        let mut caches = super::GutterCaches::new();
        assert!(caches.update_wrap_width(7, hi));
        assert!(!caches.update_wrap_width(7, hi), "identical width must not dirty");
        assert!(
            caches.update_wrap_width(7, lo),
            "sub-0.5 pt width change straddling word break must update cached wrap width",
        );
        assert_eq!(caches.wrap_width(7), Some(lo));
        assert!(!caches.update_wrap_width(7, lo), "repeated narrow width must not dirty");

        // A mounted CodeEditor with fixed .rows(4) resized by <= 0.5 pt across the word-break
        // threshold must update its gutter row count even when editor height and position stay fixed.
        let lo_mount = (lo - 0.1).max(1.0);
        let hi_mount = hi + 0.1;
        assert!(hi_mount - lo_mount < 0.5, "mounted straddle must stay within 0.5 pt");
        let expected_narrow_rows = visual_rows_per_logical_line(&doc, 2, style, lo_mount, false, None);
        let expected_narrow_visual_rows: usize = expected_narrow_rows.iter().sum();
        assert!(
            expected_narrow_rows[0] >= 2 && expected_narrow_visual_rows <= 4,
            "two-line doc must wrap within 4 fixed rows at {lo_mount}, got {expected_narrow_rows:?}",
        );

        struct ResizeApp {
            code: TextEdit,
            container_w: f32,
        }
        fn resize_view(s: &ResizeApp, _: &mut Cx<ResizeApp>) -> El {
            let k = Kit::neutral(true);
            col().child(
                col().w(s.container_w).child(
                    CodeEditor::new(&s.code)
                        .label("Code")
                        .plain()
                        .wrap(true)
                        .rows(4)
                        .on_edit(|s: &mut ResizeApp| &mut s.code)
                        .build(&k),
                ),
            )
        }
        fn settle<S: 'static>(rt: &mut Runtime<S>, t: &mut f64) {
            for _ in 0..3 {
                rt.frame(*t);
                *t += 1.0 / 60.0;
            }
        }

        let probe_w = hi + 120.0;
        let mut rt = Runtime::new(
            ResizeApp { code: TextEdit::new(&doc), container_w: probe_w },
            resize_view,
            (hi + 200.0, 260.0),
            Env::new(true, 1.0),
        );
        let mut t = 0.0;
        settle(&mut rt, &mut t);
        let input_w0 = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("input"))
            .expect("input")
            .rect[2];
        let chrome_w = probe_w - input_w0;

        rt.update(|s, tx| {
            s.container_w = chrome_w + hi_mount;
            tx.instant();
        });
        settle(&mut rt, &mut t);
        let els_wide = rt.elements();
        let gutter_wide = els_wide.iter().find(|e| e.key.as_deref() == Some("gutter-numbers")).expect("gutter-numbers");
        let input_wide = els_wide.iter().find(|e| e.key.as_deref() == Some("input")).expect("input");
        assert_eq!(gutter_wide.text.as_deref(), Some("1\n2"));
        assert_eq!(gutter_wide.text.as_deref().unwrap_or("").split('\n').count(), 2);

        rt.update(|s, tx| {
            s.container_w = chrome_w + lo_mount;
            tx.instant();
        });
        settle(&mut rt, &mut t);
        let els_narrow = rt.elements();
        let gutter_narrow =
            els_narrow.iter().find(|e| e.key.as_deref() == Some("gutter-numbers")).expect("gutter-numbers");
        let input_narrow = els_narrow.iter().find(|e| e.key.as_deref() == Some("input")).expect("input");
        let width_delta = (input_wide.rect[2] - input_narrow.rect[2]).abs();
        assert!(
            width_delta > 0.0 && width_delta <= 0.5,
            "mounted resize must be sub-0.5 pt: {} -> {} (delta={width_delta})",
            input_wide.rect[2],
            input_narrow.rect[2],
        );
        assert!(
            (input_narrow.rect[3] - input_wide.rect[3]).abs() < 1e-3,
            "fixed .rows(4) editor height must stay unchanged: {} -> {}",
            input_wide.rect[3],
            input_narrow.rect[3],
        );
        assert!(
            (input_narrow.rect[0] - input_wide.rect[0]).abs() < 1e-3
                && (input_narrow.rect[1] - input_wide.rect[1]).abs() < 1e-3,
            "editor position must stay unchanged: {:?} -> {:?}",
            &input_wide.rect[..2],
            &input_narrow.rect[..2],
        );
        let narrow_text = gutter_narrow.text.as_deref().unwrap_or("");
        assert!(
            narrow_text.starts_with("1\n\n") && narrow_text.ends_with("\n2"),
            "sub-0.5 pt narrow resize must update gutter continuation rows, got {narrow_text:?}",
        );
        assert_eq!(
            narrow_text.split('\n').count(),
            expected_narrow_visual_rows,
            "gutter visual row count must match wrapped line count",
        );
        assert!(
            gutter_narrow.rect[3] > gutter_wide.rect[3],
            "gutter-numbers height must grow for continuation row: {} -> {}",
            gutter_wide.rect[3],
            gutter_narrow.rect[3],
        );

        rt.update(|s, tx| {
            s.container_w = chrome_w + hi_mount;
            tx.instant();
        });
        settle(&mut rt, &mut t);
        let els_wide_again = rt.elements();
        let gutter_wide_again =
            els_wide_again.iter().find(|e| e.key.as_deref() == Some("gutter-numbers")).expect("gutter-numbers");
        let input_wide_again = els_wide_again.iter().find(|e| e.key.as_deref() == Some("input")).expect("input");
        assert!(
            (input_wide_again.rect[3] - input_wide.rect[3]).abs() < 1e-3,
            "fixed .rows(4) editor height must remain unchanged after widening back: {} -> {}",
            input_wide.rect[3],
            input_wide_again.rect[3],
        );
        assert_eq!(gutter_wide_again.text.as_deref(), Some("1\n2"));
    })
    .join()
    .unwrap();
}

#[test]
fn wrap_rows_cache_enforces_budget_across_configs_and_invalidates_on_font_epoch() {
    std::thread::spawn(|| {
        // 1. Cross-config budget cap holds even when many widths are populated inside one commit.
        struct BudgetApp {
            doc: String,
            slot: Rc<RefCell<Option<Rc<RefCell<super::GutterCaches>>>>>,
        }
        fn view(s: &BudgetApp, _: &mut Cx<BudgetApp>) -> El {
            let k = Kit::neutral(true);
            for i in 0..8usize {
                let w = 120.0 + i as f32;
                let rows = visual_rows_per_logical_line(&s.doc, 4000, k.ty.mono, w, false, None);
                assert_eq!(rows.len(), 4000);
            }
            *s.slot.borrow_mut() = Some(super::gutter_caches_slot());
            el()
        }
        let doc = std::iter::repeat_n("a", 4000).collect::<Vec<_>>().join("\n");
        let cap = Rc::new(RefCell::new(None));
        let mut rt = Runtime::new(
            BudgetApp { doc, slot: Rc::clone(&cap) },
            view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let slot = cap.borrow().clone().expect("gutter cache slot");
        let used = slot.borrow().wrap_rows_bytes();
        assert!(used > 0, "expected wrap_rows cache to hold recent config");
        assert!(
            used <= super::wrap_rows::WRAP_ROWS_BUDGET,
            "wrap_rows cache exceeded WRAP_ROWS_BUDGET across configs: {used} > {}",
            super::wrap_rows::WRAP_ROWS_BUDGET,
        );
        drop(rt);

        // 2. Advancing font_epoch invalidates cached wrap_rows entries for the same config.
        let k = Kit::neutral(true);
        let style = k.ty.mono;
        let sample = build_fixture(12).join("\n");
        let r0 = visual_rows_per_logical_line(&sample, 12, style, 160.0, false, None);
        take_measured_logical_lines();
        let hit = visual_rows_per_logical_line(&sample, 12, style, 160.0, false, None);
        assert_eq!(take_measured_logical_lines(), 0, "same font_epoch hits cache");
        assert_eq!(&*hit, &*r0);

        let _fonts = rune::text::with_families("Inter", "IBM Plex Mono");
        let r1 = visual_rows_per_logical_line(&sample, 12, style, 160.0, false, None);
        assert_eq!(
            take_measured_logical_lines(),
            12,
            "advancing font_epoch must re-measure instead of returning stale rows",
        );
        assert_eq!(&*r1, &reference_rows(&sample, 12, style, 160.0, false, None));
        assert_eq!(r0.len(), r1.len());
    })
    .join()
    .unwrap();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn wrap_metrics_key_advances_on_sibling_shared_font_while_unresolved() {
    use std::path::PathBuf;
    use std::sync::Arc;

    use rune::Family;
    use rune::text::{FontBlob, TextSystem, lend, measure, metrics_stamp, system_fonts_enabled};

    use super::wrap_rows::wrap_metrics_key;

    if !system_fonts_enabled() {
        return;
    }
    std::thread::spawn(|| {
        static INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
        const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

        let mut w1 = TextSystem::new(&[INTER], ("Inter", "Inter"));
        let mut w2 = TextSystem::new(&[INTER], ("Inter", "Inter"));
        assert!(w1.shares_fonts() && w2.shares_fonts());
        w2.set_async_fallback_waker(Some(Arc::new(|| {})));
        w2.set_defer_async_fallbacks_for_test(true);

        let pending_style =
            TextStyle { family: Family::Named("RuneWrapPendingSiblingProbe"), ..TextStyle::new(14.0, 400.0) };
        assert!(lend(&mut w2, || measure("abc", &[], pending_style, None)).0 > 0.0);
        assert_eq!(lend(&mut w2, metrics_stamp), None);
        let k0 = lend(&mut w2, wrap_metrics_key).expect("unresolved wrap_metrics_key");
        assert!(!k0.1);
        assert_eq!(lend(&mut w2, wrap_metrics_key), Some(k0));

        w1.push_installed_family_for_test(
            "RuneWrapSiblingArrivedProbe".to_owned(),
            vec![(PathBuf::from("rune-wrap-sibling-arrived-probe.ttf"), FontBlob::from_static(PLEX))],
        );
        assert!(w1.follow_async_fallbacks());
        assert_eq!(lend(&mut w2, metrics_stamp), None);
        let k1 = lend(&mut w2, wrap_metrics_key).expect("updated unresolved wrap_metrics_key");
        assert!(!k1.1);
        assert_ne!(k1.0, k0.0, "sibling shared fallback arrival must advance unresolved wrap_metrics_key");
    })
    .join()
    .unwrap();
}
