//! Deterministic 0-ULP break-group width retention, cross-width resize, edit-splice invalidation,
//! stamp-rejection, and shared-budget CoW/gauge accounting tests (`Part of #7351`).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::num::NonZeroU8;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::engine::ascii_table::{AsciiShapeTable, take_pair_delta_lookups};
use crate::layout::cache::CACHES_GAUGE;

use super::super::super::*;
use super::super::{
    AsciiFastBreak, AsciiLine, AsciiPairCache, AsciiShapePlan, FixedWrapCfg, FixedWrapMetrics,
    PAIR_TABLE_MIN_BYTES, PROP_WRAP_MAX_BYTES, take_unit_pair_table_builds,
};
use super::{
    BreakGroupPlan, FIXED_WRAP_CACHE_MAX_BYTES, FixedWrapCache, GROUP_MIN_BYTES, MonoCellSums,
    WrapCacheStamp, WrapStage, encode_break_groups, finish_layout_wrap_cache, measure_break_groups,
    rc_box_bytes, take_wrap_cache_group_hits, take_wrap_cache_merge_peak_bytes,
    take_wrap_cache_row_hits, take_wrap_cache_row_misses, take_wrap_cache_run_digest_hits,
    take_wrap_cache_run_rehashes,
};

const INTER: &[u8] = include_bytes!("../../../../../rune/assets/Inter-Regular.ttf");
const INTER_MED: &[u8] = include_bytes!("../../../../../rune/assets/Inter-Medium.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_input(content: &str, style: TextStyle) -> TextInput<'_> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, &[], style)
    }
}

fn unwrap_pl(tl: TextLayout) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(p) => p,
        _ => panic!("expected ParagraphLayout"),
    }
}

fn wc_of(pl: &ParagraphLayout) -> Rc<RefCell<FixedWrapCache>> {
    Rc::clone(pl.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("wrap_cache"))
}

fn build_doc(count: usize, make_line: impl Fn(usize) -> String) -> String {
    let mut doc = String::new();
    for i in 0..count {
        if i > 0 { doc.push('\n'); }
        doc.push_str(&make_line(i));
    }
    doc
}

fn long_row(i: usize) -> String {
    format!("row {i:04} AV To alpha beta gamma delta epsilon zeta eta theta iota kappa lambda")
}

fn drain_clone(pl: &Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let mut out = Rc::clone(pl);
    if out.waiting() {
        assert!(ts.fill_paragraphs_in_place(&mut out, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).is_some());
        assert!(!out.waiting(), "drain must settle every waiting paragraph");
    }
    out
}

fn assert_layout_bits_eq(got: &ParagraphLayout, want: &ParagraphLayout, label: &str) {
    assert_eq!(got.height.to_bits(), want.height.to_bits(), "{label}: height ({} vs {})", got.height, want.height);
    assert_eq!(got.width.to_bits(), want.width.to_bits(), "{label}: width ({} vs {})", got.width, want.width);
    assert_eq!(got.total_visual_lines(), want.total_visual_lines(), "{label}: visual lines");
    assert_eq!(got.paragraphs.len(), want.paragraphs.len(), "{label}: paragraph count");
    for (idx, (g, w)) in got.resolved_paragraphs().zip(want.resolved_paragraphs()).enumerate() {
        assert_eq!(
            (g.start, g.end, g.lines, g.key, g.flow(), g.is_shaped(), g.is_run(), g.is_fixed_wrap(), g.height.to_bits(), g.widths[0].to_bits(), g.widths[1].to_bits()),
            (w.start, w.end, w.lines, w.key, w.flow(), w.is_shaped(), w.is_run(), w.is_fixed_wrap(), w.height.to_bits(), w.widths[0].to_bits(), w.widths[1].to_bits()),
            "{label}: paragraph {idx} mismatch",
        );
    }
}

fn assert_metrics_bits_eq(got: FixedWrapMetrics, want: FixedWrapMetrics, label: &str) {
    assert_eq!(got.lines, want.lines, "{label}: lines");
    assert_eq!(got.has_tab, want.has_tab, "{label}: has_tab");
    assert_eq!(got.height.to_bits(), want.height.to_bits(), "{label}: height");
    assert_eq!(got.widths[0].to_bits(), want.widths[0].to_bits(), "{label}: width");
    assert_eq!(got.widths[1].to_bits(), want.widths[1].to_bits(), "{label}: full_width");
    assert_eq!(got.w_lo.to_bits(), want.w_lo.to_bits(), "{label}: w_lo");
    assert_eq!(got.w_hi.to_bits(), want.w_hi.to_bits(), "{label}: w_hi");
}

#[test]
fn break_groups_match_full_uncached_layout_0_ulp_across_styles_scales_and_edge_tokens() {
    let mut ts = local_text_system();
    let tab = NonZeroU8::new(4).unwrap();
    let exact_47 = "a".repeat(GROUP_MIN_BYTES - 1);
    let exact_48 = "alpha beta gamma delta epsilon zeta eta theta ab";
    assert_eq!(exact_48.len(), GROUP_MIN_BYTES);
    let escape_word = format!("{} tail word alpha beta gamma delta epsilon", "W".repeat(20));
    let overflow_word = "W".repeat(60);
    let max_1023 = format!("{}bb", "a ".repeat(1022));
    let over_1024 = "a ".repeat(1024);
    let over_prop = "ab ".repeat((PROP_WRAP_MAX_BYTES / 3) + 2);
    let all_spaces = " ".repeat(64);

    let cases: &[&str] = &[
        exact_48,
        " leading single space alpha beta gamma delta epsilon zeta eta",
        "    four leading spaces alpha beta gamma delta epsilon zeta eta",
        "alpha   beta     gamma delta epsilon zeta eta theta iota kappa",
        "trailing spaces alpha beta gamma delta epsilon zeta eta     ",
        &all_spaces,
        "foo-bar-baz a-1 -1 x?(y) [z] <w> alpha.beta, gamma:delta; end!",
        "AV To Wa Ta Yo We LT P. F, amber lantern orchard quiet harbor!",
        &escape_word,
        &long_row(42),
    ];
    let widths = [24.0_f32, 48.0, 72.0, 96.0, 128.0, 180.0, 240.0, 320.0, 387.0, 512.0, 760.0];

    // Non-dyadic proportional scale (1.333) fails closed; proportional wrap_anywhere is eligible (#9674).
    let inter14 = TextStyle::new(14.0, 400.0).lh(20.0);
    let a_1333 = ts.ascii_line_with(inter14, 1.333, false, &[]).expect("inter 1.333");
    let fw_1333 = FixedWrapCfg::from_ascii(&a_1333, inter14.family, 1.333, Some(300.0), tab, false).unwrap();
    assert!(BreakGroupPlan::from_ascii_cfg(&a_1333, fw_1333).is_none(), "non-dyadic scale must fail closed");

    let a_wa = ts.ascii_line_with(inter14, 1.0, true, &[]).expect("inter wa");
    let fw_wa = FixedWrapCfg::from_ascii(&a_wa, inter14.family, 1.0, Some(300.0), tab, true).unwrap();
    assert!(matches!(BreakGroupPlan::from_ascii_cfg(&a_wa, fw_wa), Some(BreakGroupPlan::Proportional { wrap_anywhere: true, .. })), "proportional wrap_anywhere must enable break groups");

    let configs: &[(&str, TextStyle, bool, &[f32])] = &[
        ("inter14", inter14, false, &[1.0, 1.25, 1.5, 1.75, 2.0]),
        ("inter16", TextStyle::new(16.0, 400.0).lh(22.0), false, &[1.0, 2.0]),
        ("mono13", TextStyle::new(13.0, 400.0).mono().lh(18.0), true, &[1.0, 1.25, 1.333, 1.5, 1.75, 2.0]),
    ];

    let mut mono_sums = MonoCellSums::default();
    let mut buf = Vec::new();
    for &(name, style, is_mono, scales) in configs {
        for &scale in scales {
            let ascii: Rc<AsciiLine> = ts.ascii_line_with(style, scale, false, &[]).expect("ascii");
            let fw0 = FixedWrapCfg::from_ascii(&ascii, style.family, scale, Some(300.0 * scale), tab, false).unwrap();
            let plan = BreakGroupPlan::from_ascii_cfg(&ascii, fw0).unwrap_or_else(|| panic!("{name}@{scale}: expected plan"));
            if is_mono {
                assert!(matches!(plan, BreakGroupPlan::FixedCell { .. }));
            } else {
                assert!(matches!(plan, BreakGroupPlan::Proportional { .. }));
            }

            // Boundary rejections.
            assert!(!encode_break_groups(plan, fw0, &ascii, exact_47.as_bytes(), Flow::Ltr, false, false, None, &mut buf));
            assert!(buf.is_empty());
            assert!(!encode_break_groups(plan, fw0, &ascii, exact_48.as_bytes(), Flow::Rtl, false, false, None, &mut buf));
            assert!(!encode_break_groups(plan, fw0, &ascii, exact_48.as_bytes(), Flow::Ltr, true, false, None, &mut buf));
            assert!(!encode_break_groups(plan, fw0, &ascii, format!("\t{exact_48}").as_bytes(), Flow::Ltr, false, false, None, &mut buf));
            assert!(!encode_break_groups(plan, fw0, &ascii, format!("é{exact_48}").as_bytes(), Flow::Ltr, false, false, None, &mut buf));
            assert!(!encode_break_groups(plan, fw0, &ascii, over_1024.as_bytes(), Flow::Ltr, false, false, None, &mut buf));
            if !is_mono {
                assert!(!encode_break_groups(plan, fw0, &ascii, overflow_word.as_bytes(), Flow::Ltr, false, false, None, &mut buf));
                assert!(!encode_break_groups(plan, fw0, &ascii, over_prop.as_bytes(), Flow::Ltr, false, false, None, &mut buf));
            } else {
                assert!(encode_break_groups(plan, fw0, &ascii, max_1023.as_bytes(), Flow::Ltr, false, false, None, &mut buf));
                assert_eq!(buf.len(), 1023);
                assert!(encode_break_groups(plan, fw0, &ascii, " leading single space alpha beta gamma delta epsilon".as_bytes(), Flow::Ltr, false, false, None, &mut buf));
                assert_eq!(buf[0], 0x8000, "single leading space must encode as 1-word 0x8000");
            }

            // 0-ULP parity across every eligible case and width.
            let mut checked = 0usize;
            for &line in cases {
                if !is_mono && !fw0.can_defer_printable(&ascii, line.as_bytes()) { continue; }
                assert!(encode_break_groups(plan, fw0, &ascii, line.as_bytes(), Flow::Ltr, false, false, None, &mut buf), "{name}@{scale}: encode {line:?}");
                if !is_mono && line == escape_word { assert!(buf.contains(&0), "{name}@{scale}: >0x7FFF word must use 3-word escape"); }
                checked += 1;
                for &w in &widths {
                    let mw = w * scale;
                    let fw = FixedWrapCfg::from_ascii(&ascii, style.family, scale, Some(mw), tab, false).unwrap();
                    let want = fw.measure_validated_bytes(&ascii, line.as_bytes(), false, None);
                    let got = measure_break_groups(plan, &buf, mw, ascii.height, &mut mono_sums)
                        .unwrap_or_else(|| panic!("{name}@{scale} w={mw}: measure failed for {line:?}"));
                    assert_metrics_bits_eq(got, want, &format!("{name}@{scale} w={mw} {line:?}"));
                }
            }
            assert!(checked >= 8, "{name}@{scale}: expected >= 8 eligible cases (got {checked})");

            // Synthetic malformed / edge token checks.
            assert!(measure_break_groups(plan, &[], 100.0, ascii.height, &mut mono_sums).is_none());
            assert!(measure_break_groups(plan, &[0, 0, 0], 100.0, ascii.height, &mut mono_sums).is_none());
            assert!(measure_break_groups(plan, &[0, 5], 100.0, ascii.height, &mut mono_sums).is_none());
            assert!(measure_break_groups(plan, &[0x8000], 0.0, ascii.height, &mut mono_sums).is_none());
            if let BreakGroupPlan::Proportional { max_exact_units, .. } = plan {
                let over_chunks = (max_exact_units / 0x7FFF) as usize + 2;
                let huge = vec![0x7FFF_u16; over_chunks];
                assert!(measure_break_groups(plan, &huge, f32::MAX / 4.0, ascii.height, &mut mono_sums).is_none());
            }
        }
    }

    // End-to-end 0-ULP layout parity across styles & scales.
    let doc = build_doc(EAGER_START + 160 + EAGER_END, |i| cases[i % cases.len()].to_string());
    for &(name, style, _, scales) in configs {
        for &scale in scales.iter().take(2) {
            let spec = editor_input(&doc, style);
            let mut inc_ts = local_text_system();
            let mut cold_ts = local_text_system();
            let pl0 = unwrap_pl(inc_ts.layout_text_owned(&spec, true, scale, Some(760.0 * scale), Alignment::Start, None));
            let pl1 = unwrap_pl(inc_ts.layout_text_owned(&spec, true, scale, Some(311.0 * scale), Alignment::Start, Some(TextLayout::Paragraphs(pl0))));
            let cold = unwrap_pl(cold_ts.layout_text(&spec, true, scale, Some(311.0 * scale), Alignment::Start, None));
            let shaped_inc = pl1.paragraphs.iter().filter(|p| p.is_shaped()).count();
            let shaped_cold = cold.paragraphs.iter().filter(|p| p.is_shaped()).count();
            assert_eq!(shaped_inc, shaped_cold, "e2e-{name}@{scale}: resize shaped {shaped_inc} vs cold {shaped_cold}");
            if name == "inter14" && scale == 1.0 { assert_eq!(shaped_inc, EAGER_START + EAGER_END); }
            assert_layout_bits_eq(&pl1, &cold, &format!("e2e-{name}@{scale}"));
            let (d_inc, d_cold) = (drain_clone(&pl1), drain_clone(&cold));
            assert_layout_bits_eq(&d_inc, &d_cold, &format!("e2e-drain-{name}@{scale}"));
        }
    }
}

#[test]
fn resize_760_to_387_to_760_hits_break_groups_across_single_line_and_wrapped_runs_with_zero_rescans() {
    let deferred = 256usize;
    let doc = build_doc(EAGER_START + deferred + EAGER_END, long_row);
    for (name, style, scale) in [
        ("inter-1x", TextStyle::new(14.0, 400.0).lh(20.0), 1.0_f32),
        ("inter-1.5x", TextStyle::new(14.0, 400.0).lh(20.0), 1.5_f32),
        ("mono-1x", TextStyle::new(13.0, 400.0).mono().lh(18.0), 1.0_f32),
        ("mono-1.333x", TextStyle::new(13.0, 400.0).mono().lh(18.0), 1.333_f32),
    ] {
        let (w_wide, w_narrow) = (760.0 * scale, 387.0 * scale);
        let spec = editor_input(&doc, style);
        let mut ts = local_text_system();
        let mut cold_ts = local_text_system();

        let pl0 = unwrap_pl(ts.layout_text_owned(&spec, true, scale, Some(w_wide), Alignment::Start, None));
        assert!(pl0.paragraphs.iter().any(|p| !p.is_shaped() && p.is_run() && !p.is_fixed_wrap()), "{name}: expected 1-line run at 760");
        assert!(pl0.paragraphs.iter().all(|p| !p.is_fixed_wrap()), "{name}: no wrapped runs at 760");
        assert_eq!(wc_of(&pl0).borrow().row_count(), deferred, "{name}: 1-line >=48B rows must stage");
        assert!(wc_of(&pl0).borrow().row_has_groups_at(0), "{name}: expected stored break groups");

        assert_eq!(wc_of(&pl0).borrow().run_count(), 1, "{name}: fully cached 1-line run must retain pre-lines digest");
        let _ = (layout::take_rebreak_run_rescans(), take_wrap_cache_row_hits(), take_wrap_cache_row_misses(), take_wrap_cache_group_hits(), take_wrap_cache_run_digest_hits(), take_wrap_cache_run_rehashes());
        let pl1 = unwrap_pl(ts.layout_text_owned(&spec, true, scale, Some(w_narrow), Alignment::Start, Some(TextLayout::Paragraphs(pl0))));
        let (rescans1, misses1, ghits1, dhits1, rehashes1) = (layout::take_rebreak_run_rescans(), take_wrap_cache_row_misses(), take_wrap_cache_group_hits(), take_wrap_cache_run_digest_hits(), take_wrap_cache_run_rehashes());
        assert_eq!((rescans1, rehashes1, dhits1), (0, 0, 1), "{name}: 760->387 must have 0 rescans, 0 rehashes, 1 digest hit");
        assert_eq!((misses1, ghits1), (deferred, deferred), "{name}: 760->387 must hit break groups for every row");
        assert!(pl1.paragraphs.iter().any(|p| !p.is_shaped() && p.is_run() && p.is_fixed_wrap()), "{name}: expected wrapped run at 387");
        let cold_n = unwrap_pl(cold_ts.layout_text(&spec, true, scale, Some(w_narrow), Alignment::Start, None));
        assert_layout_bits_eq(&pl1, &cold_n, &format!("{name}-760-387"));

        // Clear layout cache so 387->760 is guaranteed to execute rebreak rather than hit pl0.
        ts.last_paragraphs = None;
        ts.paragraphs.clear();
        let _ = (layout::take_rebreak_run_rescans(), take_wrap_cache_row_hits(), take_wrap_cache_row_misses(), take_wrap_cache_group_hits(), take_wrap_cache_run_digest_hits(), take_wrap_cache_run_rehashes());
        let pl2 = unwrap_pl(ts.layout_text_owned(&spec, true, scale, Some(w_wide), Alignment::Start, Some(TextLayout::Paragraphs(pl1))));
        let (rescans2, misses2, ghits2, dhits2, rehashes2) = (layout::take_rebreak_run_rescans(), take_wrap_cache_row_misses(), take_wrap_cache_group_hits(), take_wrap_cache_run_digest_hits(), take_wrap_cache_run_rehashes());
        assert_eq!((rescans2, rehashes2, dhits2), (0, 0, 1), "{name}: 387->760 must have 0 rescans, 0 rehashes, 1 digest hit");
        assert_eq!((misses2, ghits2), (deferred, deferred), "{name}: 387->760 must hit break groups for every row");
        assert!(pl2.paragraphs.iter().all(|p| !p.is_fixed_wrap()), "{name}: return to 760 restores 1-line runs");
        let cold_w = unwrap_pl(cold_ts.layout_text(&spec, true, scale, Some(w_wide), Alignment::Start, None));
        assert_layout_bits_eq(&pl2, &cold_w, &format!("{name}-387-760"));
    }

    // Mixed run (short <48B + long >=48B) exercises `WrapCacheLookup` inside `key_paragraphs`.
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let mixed = build_doc(EAGER_START + 200 + EAGER_END, |i| if i % 2 == 0 { format!("short {i:03}") } else { long_row(i) });
    let spec_m = editor_input(&mixed, style);
    let mut ts_m = local_text_system();
    let pl_m0 = unwrap_pl(ts_m.layout_text_owned(&spec_m, true, 1.0, Some(760.0), Alignment::Start, None));
    assert_eq!(wc_of(&pl_m0).borrow().row_count(), 100);
    let _ = take_wrap_cache_group_hits();
    let pl_m1 = unwrap_pl(ts_m.layout_text_owned(&spec_m, true, 1.0, Some(387.0), Alignment::Start, Some(TextLayout::Paragraphs(pl_m0))));
    assert_eq!(take_wrap_cache_group_hits(), 100, "mixed 1-line run must serve all 100 long rows via WrapCacheLookup");
    let mut cold_ts = local_text_system();
    let cold_m1 = unwrap_pl(cold_ts.layout_text(&spec_m, true, 1.0, Some(387.0), Alignment::Start, None));
    assert_layout_bits_eq(&pl_m1, &cold_m1, "mixed-760-387");
}

#[test]
fn edit_splice_invalidates_only_touched_row_shifts_surviving_groups_and_serves_return_resize() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let deferred = 600usize;
    let total = EAGER_START + deferred + EAGER_END;
    let mut lines: Vec<String> = (0..total).map(long_row).collect();
    let doc0 = lines.join("\n");

    let mut ts = local_text_system();
    let pl0 = unwrap_pl(ts.layout_text_owned(&editor_input(&doc0, style), true, 1.0, Some(760.0), Alignment::Start, None));
    let pl1 = unwrap_pl(ts.layout_text_owned(&editor_input(&doc0, style), true, 1.0, Some(387.0), Alignment::Start, Some(TextLayout::Paragraphs(pl0))));
    let snap = Rc::clone(&pl1);
    let snap_wc = wc_of(&snap);
    let snap_rows = snap_wc.borrow().full_row_snapshot();
    assert!(snap_wc.borrow().is_chunked());
    let expected_blocks = deferred.div_ceil(16);
    assert_eq!(snap_wc.borrow().group_block_count(), expected_blocks);

    // 1. Edit middle deferred row 300 inside the unsplit 512-row packed run (changing length so tail
    // rows shift). Line-aligned edit invalidation preserves all 600 cached rows and keeps the 18
    // untouched prefix GroupBlocks shared; the splice keeps all `deferred - 1` untouched rows
    // waiting (without re-shaping the leading/trailing eager windows), so return resize hits break
    // groups on every waiting source row.
    let touched = EAGER_START + 296;
    lines[touched] = lines[touched].replace("alpha", "alpha-edited-extra");
    let doc1 = lines.join("\n");
    let pl_ed = unwrap_pl(ts.layout_text_owned(&editor_input(&doc1, style), true, 1.0, Some(387.0), Alignment::Start, Some(TextLayout::Paragraphs(pl1))));
    assert_eq!(snap_wc.borrow().full_row_snapshot(), snap_rows, "snapshot must remain immutable");
    {
        let ed_wc = wc_of(&pl_ed);
        let c = ed_wc.borrow();
        assert_eq!(c.row_count(), deferred, "surviving leading/trailing eager rows must remain cached");
        assert!(c.row_has_groups_at(0) && c.row_has_groups_at(RUN_LINES - 1), "leading/trailing rows keep break groups");
        assert!(snap_wc.borrow().shared_group_block_count(&c) >= 18, "untouched prefix GroupBlocks must stay shared");
        assert_eq!(c.gauge_bytes(), c.heap_bytes());
    }

    let waiting_rows: usize = pl_ed
        .resolved_paragraphs()
        .filter(|p| !p.is_shaped())
        .map(|p| doc1.as_bytes()[p.start_byte()..p.end_byte()].iter().filter(|&&b| b == b'\n').count() + 1)
        .sum();
    assert_eq!(waiting_rows, deferred - 1, "only the edited middle row should leave the waiting set");
    let _ = (layout::take_rebreak_run_rescans(), take_wrap_cache_group_hits());
    let pl_ret = unwrap_pl(ts.layout_text_owned(&editor_input(&doc1, style), true, 1.0, Some(760.0), Alignment::Start, Some(TextLayout::Paragraphs(pl_ed))));
    assert_eq!(layout::take_rebreak_run_rescans(), 0);
    assert_eq!(take_wrap_cache_group_hits(), waiting_rows, "every remaining waiting row must serve return resize from break groups");
    let mut cold_ts = local_text_system();
    let cold_ret = unwrap_pl(cold_ts.layout_text(&editor_input(&doc1, style), true, 1.0, Some(760.0), Alignment::Start, None));
    assert_eq!(pl_ret.height.to_bits(), cold_ret.height.to_bits());
    assert_eq!(pl_ret.total_visual_lines(), cold_ret.total_visual_lines());
    assert_layout_bits_eq(&drain_clone(&pl_ret), &drain_clone(&cold_ret), "middle-edit-return-760");

    // 2. Edit row 300 after filling only that visible row (fast O(1) edit splice): replaces the
    // touched row in place (all 600 cached rows retained), keeps 18 prefix GroupBlocks shared, and
    // serves all 599 surviving waiting rows from break groups on return resize.
    let mut ts_f = local_text_system();
    let mut pl_f = unwrap_pl(ts_f.layout_text_owned(&editor_input(&doc0, style), true, 1.0, Some(387.0), Alignment::Start, None));
    assert_eq!(pl_f.total_visual_lines(), total * 2);
    let mid_y = (touched as f32 + 0.5) * (pl_f.height / total as f32);
    assert!(ts_f.fill_paragraphs_in_place(&mut pl_f, Duration::MAX, (mid_y, mid_y), 0.0).is_some());
    let snap_f = Rc::clone(&pl_f);
    let snap_f_wc = wc_of(&snap_f);
    let pl_f_ed = unwrap_pl(ts_f.layout_text_owned(&editor_input(&doc1, style), true, 1.0, Some(387.0), Alignment::Start, Some(TextLayout::Paragraphs(pl_f))));
    {
        let ed_wc = wc_of(&pl_f_ed);
        let c = ed_wc.borrow();
        assert_eq!(c.row_count(), deferred, "in-place replacement should retain all cached rows on fast splice");
        assert!(snap_f_wc.borrow().shared_group_block_count(&c) >= 18, "untouched prefix GroupBlocks must stay shared");
        assert_eq!(c.gauge_bytes(), c.heap_bytes());
    }
    let single_waiting = pl_f_ed.paragraphs.iter().filter(|p| !p.is_shaped() && !p.is_run()).count();
    assert!(single_waiting > 0, "expected unpacked single-line waiting neighbors");
    let _ = (layout::take_rebreak_run_rescans(), take_wrap_cache_group_hits());
    let pl_f_ret = unwrap_pl(ts_f.layout_text_owned(&editor_input(&doc1, style), true, 1.0, Some(760.0), Alignment::Start, Some(TextLayout::Paragraphs(pl_f_ed))));
    assert_eq!(layout::take_rebreak_run_rescans(), single_waiting);
    assert_eq!(take_wrap_cache_group_hits(), deferred - 1, "all 599 surviving waiting rows must hit break groups");
    assert_eq!(pl_f_ret.height.to_bits(), cold_ret.height.to_bits());
    assert_eq!(pl_f_ret.total_visual_lines(), cold_ret.total_visual_lines());

    // Eager byte-0 insert keeps 100% of GroupBlocks shared via shift span.
    let mut ts2 = local_text_system();
    let pl_a = unwrap_pl(ts2.layout_text_owned(&editor_input(&doc0, style), true, 1.0, Some(387.0), Alignment::Start, None));
    let snap_a = Rc::clone(&pl_a);
    let mut doc_b = doc0.clone();
    doc_b.insert_str(0, "XYZ");
    let pl_b = unwrap_pl(ts2.layout_text_owned(&editor_input(&doc_b, style), true, 1.0, Some(387.0), Alignment::Start, Some(TextLayout::Paragraphs(pl_a))));
    {
        let (wa, wb) = (wc_of(&snap_a), wc_of(&pl_b));
        assert!(wb.borrow().shift_count() >= 1);
        assert_eq!(wa.borrow().shared_group_block_count(&wb.borrow()), expected_blocks);
    }
    let _ = (layout::take_rebreak_run_rescans(), take_wrap_cache_group_hits());
    let pl_c = unwrap_pl(ts2.layout_text_owned(&editor_input(&doc_b, style), true, 1.0, Some(760.0), Alignment::Start, Some(TextLayout::Paragraphs(pl_b))));
    assert_eq!(layout::take_rebreak_run_rescans(), 0);
    assert_eq!(take_wrap_cache_group_hits(), deferred);
    let cold_c = unwrap_pl(cold_ts.layout_text(&editor_input(&doc_b, style), true, 1.0, Some(760.0), Alignment::Start, None));
    assert_layout_bits_eq(&pl_c, &cold_c, "byte0-shift-return-760");
}

#[test]
fn invalidation_rejects_dpr_font_size_letter_spacing_tab_cols_wrap_anywhere_and_rtl_flip() {
    let mut ts = local_text_system();
    let base_style = TextStyle::new(14.0, 400.0).lh(20.0);
    let tab4 = NonZeroU8::new(4).unwrap();
    let tab8 = NonZeroU8::new(8).unwrap();
    let a_base = ts.ascii_line_with(base_style, 1.0, false, &[]).unwrap();
    let fw_base = FixedWrapCfg::from_ascii(&a_base, base_style.family, 1.0, Some(300.0), tab4, false).unwrap();
    let s_base = WrapCacheStamp::from_ascii_cfg(1000, 0x11, 1, 0, &a_base, fw_base);

    let a_dpr = ts.ascii_line_with(base_style, 1.5, false, &[]).unwrap();
    let fw_dpr = FixedWrapCfg::from_ascii(&a_dpr, base_style.family, 1.5, Some(450.0), tab4, false).unwrap();
    assert_ne!(s_base, WrapCacheStamp::from_ascii_cfg(1000, 0x11, 1, 0, &a_dpr, fw_dpr), "DPR change");

    let big_style = TextStyle::new(16.0, 400.0).lh(22.0);
    let a_big = ts.ascii_line_with(big_style, 1.0, false, &[]).unwrap();
    let fw_big = FixedWrapCfg::from_ascii(&a_big, big_style.family, 1.0, Some(300.0), tab4, false).unwrap();
    assert_ne!(s_base, WrapCacheStamp::from_ascii_cfg(1000, 0x11, 1, 0, &a_big, fw_big), "font size change");

    let tracked = base_style.tracking(0.5);
    let a_trk = ts.ascii_line_with(tracked, 1.0, false, &[]).unwrap();
    let fw_trk = FixedWrapCfg::from_ascii(&a_trk, tracked.family, 1.0, Some(300.0), tab4, false).unwrap();
    assert!(BreakGroupPlan::from_ascii_cfg(&a_trk, fw_trk).is_none());
    assert_ne!(s_base, WrapCacheStamp::from_ascii_cfg(1000, 0x11, 1, 0, &a_trk, fw_trk), "letter spacing change");

    let fw_tab8 = FixedWrapCfg::from_ascii(&a_base, base_style.family, 1.0, Some(300.0), tab8, false).unwrap();
    assert_ne!(s_base, WrapCacheStamp::from_ascii_cfg(1000, 0x11, 1, 0, &a_base, fw_tab8), "tab_columns change");

    let a_wa = ts.ascii_line_with(base_style, 1.0, true, &[]).unwrap();
    let fw_wa = FixedWrapCfg::from_ascii(&a_wa, base_style.family, 1.0, Some(300.0), tab4, true).unwrap();
    assert_ne!(s_base, WrapCacheStamp::from_ascii_cfg(1000, 0x11, 1, 0, &a_wa, fw_wa), "wrap_anywhere change");
    assert_ne!(s_base, WrapCacheStamp::from_ascii_cfg(1001, 0x11, 1, 0, &a_base, fw_base), "doc_len change");
    assert_ne!(s_base, WrapCacheStamp::from_ascii_cfg(1000, 0x11, 2, 0, &a_base, fw_base), "epoch change");
    assert_ne!(s_base, WrapCacheStamp::from_ascii_cfg(1000, 0x11, 1, 1, &a_base, fw_base), "features hash change");

    // End-to-end parameter flips and RTL flip before neutral >=48B ASCII lines must not reuse stale groups.
    let doc = build_doc(EAGER_START + 120 + EAGER_END, long_row);
    let mut cold_ts = local_text_system();
    let base_pl = unwrap_pl(ts.layout_text(&editor_input(&doc, base_style), true, 1.0, Some(760.0), Alignment::Start, None));
    for (label, style, scale, tc, wa, w) in [
        ("dpr", base_style, 1.5, tab4, false, 580.0),
        ("size", big_style, 1.0, tab4, false, 387.0),
        ("tracking", tracked, 1.0, tab4, false, 387.0),
        ("tab_cols", base_style, 1.0, tab8, false, 387.0),
        ("wrap_anywhere", base_style, 1.0, tab4, true, 387.0),
    ] {
        let spec = TextInput { mono_tab_columns: tc, wrap_anywhere: wa, ..editor_input(&doc, style) };
        let _ = take_wrap_cache_group_hits();
        let next = unwrap_pl(ts.layout_text(&spec, true, scale, Some(w), Alignment::Start, Some(&TextLayout::Paragraphs(Rc::clone(&base_pl)))));
        assert_eq!(take_wrap_cache_group_hits(), 0, "{label}: stale groups must be rejected");
        let cold = unwrap_pl(cold_ts.layout_text(&spec, true, scale, Some(w), Alignment::Start, None));
        assert_layout_bits_eq(&drain_clone(&next), &drain_clone(&cold), label);
    }

    let make_neutral = |head: &str| build_doc(120, |i| {
        if i == 0 { head.to_string() } else { "12345 67890 12345 67890 12345 67890 12345 67890 12345 67890 12345".to_string() }
    });
    let (doc_ltr, doc_rtl) = (make_neutral("abc"), make_neutral("שלום"));
    let pl_ltr = unwrap_pl(ts.layout_text(&editor_input(&doc_ltr, base_style), true, 1.0, Some(760.0), Alignment::Start, None));
    let _ = take_wrap_cache_group_hits();
    let pl_rtl = unwrap_pl(ts.layout_text(&editor_input(&doc_rtl, base_style), true, 1.0, Some(220.0), Alignment::Start, Some(&TextLayout::Paragraphs(pl_ltr))));
    assert_eq!(take_wrap_cache_group_hits(), 0, "RTL flip must reject break groups");
    let cold_rtl = unwrap_pl(cold_ts.layout_text(&editor_input(&doc_rtl, base_style), true, 1.0, Some(220.0), Alignment::Start, None));
    assert_eq!(pl_rtl.height.to_bits(), cold_rtl.height.to_bits());
    assert_eq!(pl_rtl.total_visual_lines(), cold_rtl.total_visual_lines());
    assert!(pl_rtl.paragraphs.iter().all(|p| !p.is_fixed_wrap() && p.flow() == Flow::Rtl));
}

#[test]
fn shared_cap_cow_chunks_gauge_and_clear_caches_stay_byte_exact() {
    let isolated = std::env::var_os("NEXTEST_RUN_ID").is_some()
        || std::env::var_os("RUNE_WRAP_GROUP_GAUGE_CHILD").is_some();
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).unwrap();
    let fw = FixedWrapCfg::from_ascii(&ascii, style.family, 1.0, Some(387.0), NonZeroU8::new(4).unwrap(), false).unwrap();
    let stamp = WrapCacheStamp::from_ascii_cfg(200_000, 0x99, 1, 0, &ascii, fw);
    let m = FixedWrapMetrics { height: 20.0, widths: [200.0, 200.0], lines: 1, has_tab: false, w_lo: 200.0, w_hi: f32::INFINITY };
    let words = [0x8100_u16; 24];

    // 1. Tight flat and chunked caps keep `staging + scratch + built <= cap` continuously across
    // staging, normalization, and merge (never resetting the peak counter after staging).
    for cap in [4096usize, 64 * 1024, 96 * 1024] {
        let _ = take_wrap_cache_merge_peak_bytes();
        let mut stage = WrapStage::with_max_bytes(cap);
        for i in 0..4_000usize {
            stage.push_row_with_groups(i * 64, 60, m, true, false, &words);
        }
        let pre_norm = rc_box_bytes() + stage.allocated_bytes();
        assert!(pre_norm <= cap, "stage exceeded cap {cap}: {pre_norm}");
        let rc = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, stage).expect("cache");
        let peak = take_wrap_cache_merge_peak_bytes();
        assert!(peak >= pre_norm && peak <= cap, "cap {cap}: transient peak {peak} outside {pre_norm}..={cap}");
        let c = rc.borrow();
        assert!(c.heap_bytes() <= cap, "cache {} > {cap}", c.heap_bytes());
        assert_eq!(c.gauge_bytes(), c.heap_bytes(), "cap {cap}: gauge != heap");
        if cap == 96 * 1024 {
            assert!(c.is_chunked() && c.row_count() > 512 && c.group_block_count() > 0);
        }
    }
    // Slab-staged <= 512 rows merging into Flat under 64 KiB also keep combined peak <= cap.
    {
        let cap = 64 * 1024;
        let wide_words = [0x8100_u16; 120];
        let _ = take_wrap_cache_merge_peak_bytes();
        let mut stage = WrapStage::with_max_bytes(cap);
        for i in 0..450usize {
            stage.push_row_with_groups(i * 64, 60, m, true, false, &wide_words);
        }
        let pre_norm = rc_box_bytes() + stage.allocated_bytes();
        assert!(pre_norm <= cap, "slab->flat pre-norm {pre_norm} > {cap}");
        let rc = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, stage).expect("flat-from-slabs");
        let peak = take_wrap_cache_merge_peak_bytes();
        assert!(peak >= pre_norm && peak <= cap, "slab->flat peak {peak} outside {pre_norm}..={cap}");
        let c = rc.borrow();
        assert!(!c.is_chunked() && c.heap_bytes() <= cap && c.gauge_bytes() == c.heap_bytes());
    }
    // Unsorted (reverse + duplicate-start) stages stay strictly `<= cap` through staging,
    // normalization, and merge across flat, slab-with-groups, and interval-only slab paths.
    for cap in [4096usize, 64 * 1024, 96 * 1024] {
        let _ = take_wrap_cache_merge_peak_bytes();
        let mut stage = WrapStage::with_max_bytes(cap);
        stage.push_row_with_groups(3_999 * 64, 60, m, true, false, &words);
        for i in (0..4_000usize).rev() {
            stage.push_row_with_groups(i * 64, 60, m, true, false, &words);
        }
        let pre_norm = rc_box_bytes() + stage.allocated_bytes();
        assert!(pre_norm <= cap, "unsorted stage cap {cap}: {pre_norm}");
        let rc = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, stage).expect("unsorted");
        let peak = take_wrap_cache_merge_peak_bytes();
        assert!(peak >= pre_norm && peak <= cap, "unsorted cap {cap}: peak {peak} outside {pre_norm}..={cap}");
        let c = rc.borrow();
        let snap = c.row_snapshot();
        assert!(snap.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0), "unsorted cap {cap}: must be sorted/disjoint");
        assert!(c.heap_bytes() <= cap && c.gauge_bytes() == c.heap_bytes(), "unsorted cap {cap}: heap {}", c.heap_bytes());
    }
    {
        let cap = 64 * 1024;
        let _ = take_wrap_cache_merge_peak_bytes();
        let mut stage = WrapStage::with_max_bytes(cap);
        for i in (0..4_000usize).rev() {
            stage.push_row(i * 64, 60, m, true, false);
        }
        let pre_norm = rc_box_bytes() + stage.allocated_bytes();
        assert!(pre_norm <= cap, "unsorted-plain pre-norm {pre_norm} > {cap}");
        let rc = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, stage).expect("unsorted-plain");
        let peak = take_wrap_cache_merge_peak_bytes();
        assert!(peak >= pre_norm && peak <= cap, "unsorted-plain peak {peak} outside {pre_norm}..={cap}");
        let c = rc.borrow();
        let snap = c.row_snapshot();
        assert!(snap.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0));
        assert!(c.heap_bytes() <= cap && c.gauge_bytes() == c.heap_bytes());
    }
    // Non-empty merges deduct `existing_live` from the staging budget and enforce
    // `existing_live + stage_live + scratch + new_built <= cap` continuously across staging,
    // unsorted normalization, and merge (flat, flat-to-chunked, chunked-to-chunked, saturated,
    // and interval-only paths).
    for (cap, first_n, second_start, with_groups, reverse_second) in [
        (4096usize, 40usize, 500usize, true, false),
        (4096, 20, 500, true, true),
        (64 * 1024, 360, 1_000, true, false),
        (64 * 1024, 360, 1_000, true, true),
        (96 * 1024, 600, 1_500, true, false),
        (96 * 1024, 4_000, 2_000, true, false),
        (96 * 1024, 4_000, 5_000, false, false),
    ] {
        let mut s1 = WrapStage::with_max_bytes(cap);
        for i in 0..first_n {
            if with_groups { s1.push_row_with_groups(i * 64, 60, m, true, false, &words); }
            else { s1.push_row(i * 64, 60, m, true, false); }
        }
        let rc1 = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, s1).expect("base");
        let existing_live = rc1.borrow().heap_bytes();
        let _ = take_wrap_cache_merge_peak_bytes();
        let mut s2 = WrapStage::with_existing_bytes(cap, existing_live);
        for off in 0..first_n {
            let i = second_start + if reverse_second { first_n - 1 - off } else { off };
            if with_groups { s2.push_row_with_groups(i * 64, 60, m, true, false, &words); }
            else { s2.push_row(i * 64, 60, m, true, false); }
        }
        let pre_norm = existing_live + s2.allocated_bytes();
        assert!(pre_norm <= cap, "non-empty cap {cap} n={first_n} g={with_groups} rev={reverse_second}: pre-norm {pre_norm} > {cap}");
        if first_n < 4_000 {
            assert!(s2.row_len() > 0, "non-empty cap {cap} n={first_n} g={with_groups} rev={reverse_second}: expected staged rows");
        }
        let rc2 = finish_layout_wrap_cache(Some(rc1), Some((stamp, stamp)), None, s2).expect("merged");
        let peak = take_wrap_cache_merge_peak_bytes();
        assert!(peak >= pre_norm && peak <= cap, "non-empty cap {cap} n={first_n} g={with_groups} rev={reverse_second}: peak {peak} outside {pre_norm}..={cap}");
        let c = rc2.borrow();
        let snap = c.row_snapshot();
        assert!(snap.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0), "non-empty cap {cap}: must be sorted/disjoint");
        assert!(c.heap_bytes() <= cap && c.gauge_bytes() == c.heap_bytes(), "non-empty cap {cap}: heap {}", c.heap_bytes());
    }
    // Unsorted run-digest normalization and non-empty run-digest merges stay strictly `<= cap`
    // both when tight headroom requires in-place merging and when a combined `Vec` fits.
    {
        let cap = 4096usize;
        let base_rows = (cap - rc_box_bytes() - 32 * 16) / 24;
        let mut s1 = WrapStage::with_max_bytes(cap);
        for i in 0..16usize { s1.push_run(i * 100, i * 100 + 40, i as u64); }
        for r in 0..base_rows { s1.push_row(r * 64, 2, m, false, false); }
        let rc1 = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, s1).expect("run-base");
        let existing_live = rc1.borrow().heap_bytes();
        let _ = take_wrap_cache_merge_peak_bytes();
        let mut s2 = WrapStage::with_existing_bytes(cap, existing_live);
        for i in (0..16usize).rev() { s2.push_run(i * 100 + 50, i * 100 + 90, 100 + i as u64); }
        let pre_norm = existing_live + s2.allocated_bytes();
        assert!(s2.allocated_bytes() > 0 && pre_norm <= cap, "run-tight pre-norm {pre_norm} > {cap}");
        let rc2 = finish_layout_wrap_cache(Some(rc1), Some((stamp, stamp)), None, s2).expect("run-tight");
        let peak = take_wrap_cache_merge_peak_bytes();
        assert!(peak >= pre_norm && peak <= cap, "run-tight peak {peak} outside {pre_norm}..={cap}");
        let c = rc2.borrow();
        assert_eq!(c.run_count(), 16);
        assert_eq!(c.lookup_run_digest(&stamp, 0, 40), Some(0));
        assert_eq!(c.lookup_run_digest(&stamp, 50, 90), Some(100));
        assert!(c.heap_bytes() <= cap && c.gauge_bytes() == c.heap_bytes());
    }
    {
        let cap = 4096usize;
        let mut s1 = WrapStage::with_max_bytes(cap);
        for i in 0..16usize { s1.push_run(i * 100, i * 100 + 40, i as u64); }
        for r in 0..32usize { s1.push_row(r * 64, 2, m, false, false); }
        let rc1 = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, s1).expect("run-grow-base");
        let existing_live = rc1.borrow().heap_bytes();
        let _ = take_wrap_cache_merge_peak_bytes();
        let mut s2 = WrapStage::with_existing_bytes(cap, existing_live);
        for i in (0..8usize).rev() { s2.push_run(i * 100 + 50, i * 100 + 90, 100 + i as u64); }
        s2.push_run(50, 90, 999);
        let pre_norm = existing_live + s2.allocated_bytes();
        assert!(s2.allocated_bytes() > 0 && pre_norm <= cap, "run-grow pre-norm {pre_norm} > {cap}");
        let rc2 = finish_layout_wrap_cache(Some(rc1), Some((stamp, stamp)), None, s2).expect("run-grow");
        let peak = take_wrap_cache_merge_peak_bytes();
        assert!(peak > pre_norm && peak <= cap, "run-grow peak {peak} outside ({pre_norm}, {cap}]");
        let c = rc2.borrow();
        assert_eq!(c.run_count(), 24);
        assert_eq!(c.lookup_run_digest(&stamp, 50, 90), Some(999));
        assert!(c.heap_bytes() <= cap && c.gauge_bytes() == c.heap_bytes());
    }

    // 2. Chunked cap enforcement sheds tail GroupBlocks first, then downgrades cleanly to Flat.
    let mut big_stage = WrapStage::with_max_bytes(FIXED_WRAP_CACHE_MAX_BYTES);
    for i in 0..1024usize {
        big_stage.push_row_with_groups(i * 64, 60, m, true, false, &words);
    }
    let big_rc = finish_layout_wrap_cache(None, Some((stamp, stamp)), None, big_stage).expect("big");
    assert!(big_rc.borrow().is_chunked());
    assert_eq!(big_rc.borrow().group_block_count(), 64);
    big_rc.borrow_mut().enforce_cap_for_test(64 * 1024);
    assert!(big_rc.borrow().is_chunked() && big_rc.borrow().row_count() == 1024);
    assert!(big_rc.borrow().group_block_count() > 0 && big_rc.borrow().group_block_count() < 64);
    assert!(big_rc.borrow().heap_bytes() <= 64 * 1024);
    assert_eq!(big_rc.borrow().gauge_bytes(), big_rc.borrow().heap_bytes());
    big_rc.borrow_mut().enforce_cap_for_test(8 * 1024);
    assert!(!big_rc.borrow().is_chunked());
    assert!(big_rc.borrow().heap_bytes() <= 8 * 1024);
    assert_eq!(big_rc.borrow().gauge_bytes(), big_rc.borrow().heap_bytes());
    big_rc.borrow_mut().clear_for_test();
    assert_eq!(big_rc.borrow().heap_bytes(), rc_box_bytes());
    assert_eq!(big_rc.borrow().gauge_bytes(), rc_box_bytes());

    // 3. End-to-end chunked CoW resize shares 100% of GroupBlocks and deduplicates gauge/tracker bytes.
    let deferred = 2 * RUN_LINES;
    let doc = build_doc(EAGER_START + deferred + EAGER_END, long_row);
    let spec = editor_input(&doc, style);
    let mut ts_c = local_text_system();
    let pl0 = unwrap_pl(ts_c.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
    let snap0 = Rc::clone(&pl0);
    let rows0 = wc_of(&snap0).borrow().full_row_snapshot();
    let pl1 = unwrap_pl(ts_c.layout_text_owned(&spec, true, 1.0, Some(387.0), Alignment::Start, Some(TextLayout::Paragraphs(pl0))));
    let snap1 = Rc::clone(&pl1);
    let pl2 = unwrap_pl(ts_c.layout_text_owned(&spec, true, 1.0, Some(750.0), Alignment::Start, Some(TextLayout::Paragraphs(pl1))));

    let (w0, w1, w2) = (wc_of(&snap0), wc_of(&snap1), wc_of(&pl2));
    assert_eq!(w0.borrow().full_row_snapshot(), rows0, "snap0 must stay immutable");
    assert_eq!(w0.borrow().group_block_count(), 64);
    assert_eq!(w0.borrow().shared_group_block_count(&w1.borrow()), 64, "760->387 must share all GroupBlocks");
    assert_eq!(w0.borrow().shared_group_block_count(&w2.borrow()), 64, "387->750 must share all GroupBlocks");
    let final_dedup = FixedWrapCache::dedup_gauge_bytes(&[&w0, &w1, &w2]);
    assert_eq!(ts_c.paragraphs.wrap_cache_heap_bytes(), final_dedup);
    assert_eq!(w0.borrow().lineage_live_bytes(), Some(final_dedup));
    let lineage_weak = w0.borrow().lineage_weak().expect("lineage");

    let g_before = CACHES_GAUGE.get();
    drop((w0, w1, w2, snap0, snap1, pl2));
    ts_c.last_paragraphs = None;
    let keys: Vec<u64> = ts_c.paragraphs.iter().map(|(&k, _)| k).collect();
    for k in keys { assert!(ts_c.paragraphs.remove(&k).is_some()); }
    let g_after = CACHES_GAUGE.get();
    ts_c.paragraphs.clear();
    ts_c.engine_scratch.reset();
    assert_eq!(ts_c.paragraphs.wrap_cache_heap_bytes(), 0);
    assert!(lineage_weak.upgrade().is_none(), "WrapLineage must drop after cache clear");
    if isolated && procwatch::gauges_enabled() {
        assert_eq!(g_before - g_after, final_dedup as i64, "CACHES_GAUGE teardown delta");
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !isolated && procwatch::gauges_enabled() {
        let out = std::process::Command::new(std::env::current_exe().expect("exe"))
            .args(["paragraphs::lazy::wrap_cache::groups_tests::shared_cap_cow_chunks_gauge_and_clear_caches_stay_byte_exact", "--exact"])
            .env("RUNE_WRAP_GROUP_GAUGE_CHILD", "1")
            .output()
            .expect("spawn gauge child");
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"), "{}", String::from_utf8_lossy(&out.stderr));
    }
}

fn warm_unit_cache(bytes: usize) -> AsciiPairCache {
    let cache = AsciiPairCache::default();
    cache.add_scan_bytes(bytes);
    cache
}

fn with_shape_table(base: &AsciiLine, table: Arc<AsciiShapeTable>) -> AsciiLine {
    let sp = base.shape_plan.as_ref().expect("base shape_plan");
    let has_kern = table.has_any_kerning();
    AsciiLine {
        advance: base.advance, widest: base.widest, height: base.height,
        line_height: base.line_height, over: base.over, empty_line_height: base.empty_line_height,
        box_bounds: base.box_bounds, caret_bounds: base.caret_bounds, kern: None,
        shape_plan: Some(AsciiShapePlan { table, px_scale: sp.px_scale, letter_spacing: 0.0, word_spacing: 0.0, has_kern, face: None, latin1: std::cell::OnceCell::new() }),
        fast_break: AsciiFastBreak::Ineligible, fixed_pitch: base.fixed_pitch,
        all_positive: base.all_positive, has_letter_spacing: base.has_letter_spacing, ltr_substitutions_keep_advances: false, extents: base.extents, span_cells: Default::default(),
        empty: Rc::clone(&base.empty),
    }
}

#[test]
fn unit_pair_table_exhaustive_matrix_and_encode_token_parity() {
    let mut ts = TextSystem::new_local(&[INTER, INTER_MED, INTER_SEMI, PLEX], ("Inter", "IBM Plex Mono"));
    let tab = NonZeroU8::new(4).unwrap();
    let escape_word = format!("{} tail word alpha beta gamma delta epsilon", "W".repeat(20));
    let row0 = long_row(7);
    let cases: &[&str] = &[
        "alpha beta gamma delta epsilon zeta eta theta ab",
        "AV To Wa Ta Yo We LT P. F, amber lantern orchard quiet harbor!",
        " leading single space AV To alpha beta gamma delta epsilon zeta",
        "trailing spaces Wa Ta alpha beta gamma delta epsilon zeta    ",
        &escape_word,
        &row0,
    ];
    let mut tables_1x = Vec::new();
    let mut want_matrix = Vec::with_capacity(95 * 95);
    let mut want_buf = Vec::new();
    let mut got_buf = Vec::new();

    for (name, weight) in [("regular", 400.0), ("medium", 500.0), ("semibold", 600.0)] {
        let style = TextStyle::new(14.0, weight).lh(20.0);
        for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            let ascii = ts.ascii_line_with(style, scale, false, &[]).expect("inter ascii");
            let sp = ascii.shape_plan.as_ref().expect("shape_plan");
            assert!(sp.has_kern, "{name}@{scale}: expected kerning");
            if scale == 1.0 { tables_1x.push(Arc::clone(&sp.table)); }
            let fw = FixedWrapCfg::from_ascii(&ascii, style.family, scale, Some(300.0 * scale), tab, false).unwrap();
            let plan = BreakGroupPlan::from_ascii_cfg(&ascii, fw).unwrap();

            want_matrix.clear();
            for b1 in 0x20u8..0x7f {
                let base = sp.table.base_x_advance(b1);
                for b2 in 0x20u8..0x7f {
                    want_matrix.push(base.checked_add(sp.table.pair_delta(b1, b2)).unwrap_or(0));
                }
            }
            let eligible: Vec<(&str, Vec<u16>)> = cases.iter().copied()
                .filter(|line| fw.can_defer_printable(&ascii, line.as_bytes()))
                .map(|line| {
                    assert!(encode_break_groups(plan, fw, &ascii, line.as_bytes(), Flow::Ltr, false, false, None, &mut want_buf));
                    (line, want_buf.clone())
                })
                .collect();
            assert!(eligible.len() >= 4, "{name}@{scale}: expected >= 4 eligible cases");

            let cache = warm_unit_cache(PAIR_TABLE_MIN_BYTES);
            let _ = (take_unit_pair_table_builds(), take_pair_delta_lookups());
            for (line, want) in &eligible {
                for validated in [false, true] {
                    assert!(encode_break_groups(plan, fw, &ascii, line.as_bytes(), Flow::Ltr, false, validated, Some(&cache), &mut got_buf));
                    assert_eq!(&got_buf, want, "{name}@{scale} validated={validated}: {line:?}");
                }
            }
            assert_eq!(take_unit_pair_table_builds(), 1, "{name}@{scale}: expected 1 unit table build");
            assert_eq!(take_pair_delta_lookups(), 0, "{name}@{scale}: expected 0 pair_delta lookups");
            for (idx, &want) in want_matrix.iter().enumerate() {
                let (b1, b2) = (0x20 + (idx / 95) as u8, 0x20 + (idx % 95) as u8);
                assert_eq!(cache.cached_unit_pair(b1, b2), Some(want), "{name}@{scale} ({b1:#x},{b2:#x})");
            }
        }
    }
    assert!(!Arc::ptr_eq(&tables_1x[0], &tables_1x[1]) && !Arc::ptr_eq(&tables_1x[1], &tables_1x[2]) && !Arc::ptr_eq(&tables_1x[0], &tables_1x[2]));
}

#[test]
fn unit_pair_table_bypass_and_rejection_controls() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let tab = NonZeroU8::new(4).unwrap();
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("inter ascii");
    let fw = FixedWrapCfg::from_ascii(&ascii, style.family, 1.0, Some(760.0), tab, false).unwrap();
    let plan = BreakGroupPlan::from_ascii_cfg(&ascii, fw).unwrap();
    let exact_48 = "alpha beta gamma delta epsilon zeta eta theta ab";
    let arrow = format!("a->b {exact_48}");
    assert!(!fw.can_defer_printable(&ascii, arrow.as_bytes()), "Inter must reject a->b");
    let mut buf = Vec::new();

    // Below threshold must bypass.
    let cold_cache = warm_unit_cache(PAIR_TABLE_MIN_BYTES - 1);
    let _ = take_unit_pair_table_builds();
    assert!(encode_break_groups(plan, fw, &ascii, exact_48.as_bytes(), Flow::Ltr, false, false, Some(&cold_cache), &mut buf));
    assert_eq!(take_unit_pair_table_builds(), 0, "< PAIR_TABLE_MIN_BYTES must bypass");

    // Rejected rows must never materialize the unit table, including non-ASCII/tab when validated=true.
    let reject_cache = warm_unit_cache(PAIR_TABLE_MIN_BYTES);
    let _ = take_unit_pair_table_builds();
    let short_47 = "a".repeat(GROUP_MIN_BYTES - 1);
    let non_ascii = format!("é{exact_48}");
    let with_tab = format!("\t{exact_48}");
    assert!(!encode_break_groups(plan, fw, &ascii, short_47.as_bytes(), Flow::Ltr, false, false, Some(&reject_cache), &mut buf));
    assert!(!encode_break_groups(plan, fw, &ascii, exact_48.as_bytes(), Flow::Rtl, false, false, Some(&reject_cache), &mut buf));
    assert!(!encode_break_groups(plan, fw, &ascii, exact_48.as_bytes(), Flow::Ltr, true, false, Some(&reject_cache), &mut buf));
    assert!(!encode_break_groups(plan, fw, &ascii, arrow.as_bytes(), Flow::Ltr, false, false, Some(&reject_cache), &mut buf));
    for bad in [&non_ascii, &with_tab] {
        for validated in [false, true] {
            assert!(!encode_break_groups(plan, fw, &ascii, bad.as_bytes(), Flow::Ltr, false, validated, Some(&reject_cache), &mut buf));
        }
    }
    assert_eq!(take_unit_pair_table_builds(), 0, "rejected rows must not allocate unit table");
    assert!(encode_break_groups(plan, fw, &ascii, exact_48.as_bytes(), Flow::Ltr, false, false, Some(&reject_cache), &mut buf));
    assert_eq!(take_unit_pair_table_builds(), 1, "first accepted row must materialize unit table");

    // End-to-end layout_text bypass controls.
    let small_doc = build_doc(200, long_row);
    assert!(small_doc.len() < PAIR_TABLE_MIN_BYTES);
    let big_doc = build_doc(900, long_row);
    assert!(big_doc.len() >= 64 * 1024);
    let short_doc = build_doc(1_200, |i| format!("AV short {i:04} alpha beta ok"));
    assert!(short_doc.len() >= PAIR_TABLE_MIN_BYTES);
    let eager_doc = build_doc(EAGER_START + EAGER_END, |i| format!("AV {i:02} {}", "To Wa ".repeat(400)));
    assert!(eager_doc.len() >= 64 * 1024);
    let mono_style = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let non_ascii_doc = build_doc(100, |i| format!("AV {} {i:02}", "café Ω ".repeat(90)));
    let tab_doc = build_doc(100, |i| format!("\tAV {} {i:02}", "To Wa ".repeat(120)));
    let arrow_doc = build_doc(1_000, |i| format!("row {i:04} a->b alpha beta gamma delta epsilon zeta eta theta iota kappa"));
    assert!(non_ascii_doc.len() >= 64 * 1024 && tab_doc.len() >= 64 * 1024 && arrow_doc.len() >= 64 * 1024);

    let cases_e2e: &[(&str, &str, TextStyle, f32, Option<f32>, TextDir)] = &[
        ("<32KiB", &small_doc, style, 1.0, Some(760.0), TextDir::Plaintext(Some(Flow::Ltr))),
        ("mono", &big_doc, mono_style, 1.0, Some(760.0), TextDir::Plaintext(Some(Flow::Ltr))),
        ("scale-1.333", &big_doc, style, 1.333, Some(760.0), TextDir::Plaintext(Some(Flow::Ltr))),
        ("min-content", &big_doc, style, 1.0, Some(0.0), TextDir::Plaintext(Some(Flow::Ltr))),
        ("<48B-only", &short_doc, style, 1.0, Some(760.0), TextDir::Plaintext(Some(Flow::Ltr))),
        ("<=28-eager", &eager_doc, style, 1.0, Some(760.0), TextDir::Plaintext(Some(Flow::Ltr))),
        ("rtl", &big_doc, style, 1.0, Some(760.0), TextDir::Fixed(Flow::Rtl)),
        ("non-ascii", &non_ascii_doc, style, 1.0, Some(760.0), TextDir::Plaintext(Some(Flow::Ltr))),
        ("tab", &tab_doc, style, 1.0, Some(760.0), TextDir::Plaintext(Some(Flow::Ltr))),
        ("a->b", &arrow_doc, style, 1.0, Some(760.0), TextDir::Plaintext(Some(Flow::Ltr))),
    ];
    for &(label, doc, st, scale, mw, dir) in cases_e2e {
        let mut ts_case = local_text_system();
        let spec = TextInput { dir, ..editor_input(doc, st) };
        let _ = take_unit_pair_table_builds();
        let _ = ts_case.layout_text(&spec, true, scale, mw, Alignment::Start, None);
        assert_eq!(take_unit_pair_table_builds(), 0, "{label} must bypass unit pair table");
    }

    // Prewarmed Some(0.0) min-content probe must stay bypassed even with wrap_stage present.
    for wrap_anywhere in [false, true] {
        let ascii_wa = ts.ascii_line_with(style, 1.0, wrap_anywhere, &[]).expect("inter ascii");
        let prewarmed = warm_unit_cache(PAIR_TABLE_MIN_BYTES);
        let fw_ok = FixedWrapCfg::from_ascii(&ascii_wa, style.family, 1.0, Some(760.0), tab, wrap_anywhere);
        let mut stage = WrapStage::default();
        let (mut scan, mut found) = (None, Vec::new());
        let spec_min = TextInput { wrap_anywhere, ..editor_input(&big_doc, style) };
        let runs = keying::Runs { ascii: &ascii_wa, max_width: Some(0.0), edit: true, eager: (EAGER_START, EAGER_END), fixed_wrap: fw_ok, pairs: Some(&prewarmed), wrap_stage: fw_ok.is_some().then_some(&mut stage), wrap_lookup: None };
        let _ = take_unit_pair_table_builds();
        keying::key_paragraphs(&spec_min, &[], 0x55aa, true, 0, big_doc.len(), Flow::Ltr, None, Some(runs), &mut scan, &mut found);
        assert_eq!(take_unit_pair_table_builds(), 0, "prewarmed Some(0.0) (wrap_anywhere={wrap_anywhere}) must bypass");
    }
}

#[test]
fn unit_pair_table_mismatch_fallback_and_synthetic_overflow_parity() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let tab = NonZeroU8::new(4).unwrap();
    let ascii_a = ts.ascii_line_with(style, 1.0, false, &[]).expect("inter ascii");
    let sp_a = ascii_a.shape_plan.as_ref().expect("shape_plan");
    let fw_a = FixedWrapCfg::from_ascii(&ascii_a, style.family, 1.0, Some(760.0), tab, false).unwrap();
    let plan_a = BreakGroupPlan::from_ascii_cfg(&ascii_a, fw_a).unwrap();
    let clean = "alpha beta gamma delta epsilon zeta eta theta ab";
    let with_av = "AV alpha beta gamma delta epsilon zeta eta theta ab";

    // Mismatched Arc<AsciiShapeTable> falls back to pair_delta without rebuilding or mixing entries.
    let cache = warm_unit_cache(PAIR_TABLE_MIN_BYTES);
    let mut want_a = Vec::new();
    let mut got_a = Vec::new();
    assert!(encode_break_groups(plan_a, fw_a, &ascii_a, with_av.as_bytes(), Flow::Ltr, false, false, None, &mut want_a));
    assert!(encode_break_groups(plan_a, fw_a, &ascii_a, with_av.as_bytes(), Flow::Ltr, false, false, Some(&cache), &mut got_a));
    assert_eq!(got_a, want_a);

    let orig_av = sp_a.table.pair_delta(b'A', b'V');
    let alt_av = if orig_av == 123 { 124 } else { 123 };
    let ascii_b = with_shape_table(&ascii_a, Arc::new(sp_a.table.clone_with_overrides(&[], &[(b'A', b'V', alt_av)])));
    let sp_b = ascii_b.shape_plan.as_ref().unwrap();
    let fw_b = FixedWrapCfg::from_ascii(&ascii_b, style.family, 1.0, Some(760.0), tab, false).unwrap();
    let plan_b = BreakGroupPlan::from_ascii_cfg(&ascii_b, fw_b).unwrap();
    assert!(cache.unit_table(sp_b, with_av.as_bytes(), true).is_none());
    let mut want_b = Vec::new();
    let mut got_b = Vec::new();
    assert!(encode_break_groups(plan_b, fw_b, &ascii_b, with_av.as_bytes(), Flow::Ltr, false, false, None, &mut want_b));
    let _ = (take_unit_pair_table_builds(), take_pair_delta_lookups());
    assert!(encode_break_groups(plan_b, fw_b, &ascii_b, with_av.as_bytes(), Flow::Ltr, false, false, Some(&cache), &mut got_b));
    assert_eq!(take_unit_pair_table_builds(), 0, "mismatch must not rebuild cached table");
    assert!(take_pair_delta_lookups() > 0, "mismatch must fall back to pair_delta");
    assert_eq!(got_b, want_b);
    assert_ne!(got_b, want_a);

    // Zero, negative, and overflowed pair advances fail closed identically to the uncached path.
    let base_a = sp_a.table.base_x_advance(b'A');
    let synth_cases: &[(&str, &[(u8, i32)], &[(u8, u8, i32)], i32)] = &[
        ("zero", &[], &[(b'A', b'V', -base_a)], 0),
        ("negative", &[], &[(b'A', b'V', -base_a - 1)], -1),
        ("overflow", &[(b'A', i32::MAX)], &[(b'A', b'V', 1)], 0),
    ];
    for &(label, base_ov, pair_ov, expected_entry) in synth_cases {
        let ascii_s = with_shape_table(&ascii_a, Arc::new(sp_a.table.clone_with_overrides(base_ov, pair_ov)));
        let fw_s = FixedWrapCfg::from_ascii(&ascii_s, style.family, 1.0, Some(760.0), tab, false).unwrap();
        let plan_s = BreakGroupPlan::from_ascii_cfg(&ascii_s, fw_s).unwrap();
        let cache_s = warm_unit_cache(PAIR_TABLE_MIN_BYTES);
        assert!(encode_break_groups(plan_s, fw_s, &ascii_s, clean.as_bytes(), Flow::Ltr, false, false, None, &mut want_b), "{label}: clean uncached");
        let _ = (take_unit_pair_table_builds(), take_pair_delta_lookups());
        assert!(encode_break_groups(plan_s, fw_s, &ascii_s, clean.as_bytes(), Flow::Ltr, false, false, Some(&cache_s), &mut got_b), "{label}: clean cached");
        assert_eq!(got_b, want_b, "{label}: clean parity");
        assert_eq!((take_unit_pair_table_builds(), take_pair_delta_lookups()), (1, 0), "{label}: clean counters");
        assert_eq!(cache_s.cached_unit_pair(b'A', b'V'), Some(expected_entry), "{label}: cached entry");

        assert!(!encode_break_groups(plan_s, fw_s, &ascii_s, with_av.as_bytes(), Flow::Ltr, false, false, None, &mut want_b), "{label}: AV uncached must fail closed");
        assert!(want_b.is_empty(), "{label}: uncached buf cleared");
        let _ = take_pair_delta_lookups();
        assert!(!encode_break_groups(plan_s, fw_s, &ascii_s, with_av.as_bytes(), Flow::Ltr, false, false, Some(&cache_s), &mut got_b), "{label}: AV cached must fail closed");
        assert!(got_b.is_empty(), "{label}: cached buf cleared");
        assert_eq!(take_pair_delta_lookups(), 0, "{label}: cached reject must avoid pair_delta");

        let cold_s = warm_unit_cache(PAIR_TABLE_MIN_BYTES);
        assert!(!encode_break_groups(plan_s, fw_s, &ascii_s, with_av.as_bytes(), Flow::Ltr, false, false, Some(&cold_s), &mut got_b), "{label}: cold AV cached must fail closed");
        assert!(got_b.is_empty());
    }
}

#[test]
fn unit_pair_table_first_layout_six_width_resize_and_teardown() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 2.0_f32;
    let doc = build_doc(EAGER_START + 640 + EAGER_END, long_row);
    assert!(doc.len() >= PAIR_TABLE_MIN_BYTES);
    let spec = editor_input(&doc, style);
    let widths = [760.0_f32, 388.0, 760.0, 386.0, 758.0, 384.0, 760.0];
    let mut ts = local_text_system();
    let mut cold_ts = local_text_system();

    let _ = (take_unit_pair_table_builds(), take_wrap_cache_merge_peak_bytes());
    let mut pl = unwrap_pl(ts.layout_text_owned(&spec, true, scale, Some(widths[0] * scale), Alignment::Start, None));
    assert_eq!(take_unit_pair_table_builds(), 1, "first layout must build unit table once");
    assert!(take_wrap_cache_merge_peak_bytes() <= FIXED_WRAP_CACHE_MAX_BYTES, "first layout merge peak");
    let cold0 = unwrap_pl(cold_ts.layout_text(&spec, true, scale, Some(widths[0] * scale), Alignment::Start, None));
    assert_layout_bits_eq(&pl, &cold0, "unit-pair-init-760");

    for (step, &w) in widths[1..].iter().enumerate() {
        ts.last_paragraphs = None;
        ts.paragraphs.clear();
        let _ = (take_unit_pair_table_builds(), take_wrap_cache_merge_peak_bytes(), layout::take_rebreak_run_rescans());
        pl = unwrap_pl(ts.layout_text_owned(&spec, true, scale, Some(w * scale), Alignment::Start, Some(TextLayout::Paragraphs(pl))));
        assert_eq!(take_unit_pair_table_builds(), 0, "resize step {step} (w={w}) must not rebuild unit table");
        assert_eq!(layout::take_rebreak_run_rescans(), 0, "resize step {step} (w={w}) must have 0 rescans");
        assert!(take_wrap_cache_merge_peak_bytes() <= FIXED_WRAP_CACHE_MAX_BYTES, "resize step {step} merge peak");
        let cold = unwrap_pl(cold_ts.layout_text(&spec, true, scale, Some(w * scale), Alignment::Start, None));
        assert_layout_bits_eq(&pl, &cold, &format!("unit-pair-resize-{step}-{w}"));
    }

    let lineage_weak = wc_of(&pl).borrow().lineage_weak().expect("lineage");
    drop(pl);
    ts.end_commit();
    let _ = ts.rest();
    ts.last_paragraphs = None;
    let keys: Vec<u64> = ts.paragraphs.iter().map(|(&k, _)| k).collect();
    let live_before = ts.paragraphs.wrap_cache_heap_bytes();
    let g_before = CACHES_GAUGE.get();
    for k in keys { assert!(ts.paragraphs.remove(&k).is_some()); }
    let g_after = CACHES_GAUGE.get();
    ts.paragraphs.clear();
    ts.engine_scratch.reset();
    assert_eq!(ts.paragraphs.wrap_cache_heap_bytes(), 0);
    assert!(lineage_weak.upgrade().is_none(), "WrapLineage must drop after cache clear");
    if std::env::var_os("NEXTEST_RUN_ID").is_some() && procwatch::gauges_enabled() {
        assert_eq!(g_before - g_after, live_before as i64, "CACHES_GAUGE teardown delta");
    }
}

#[test]
fn printable_break_table_matches_every_printable_context() {
    use super::super::fixed_wrap::is_soft_wrap_before;
    use super::groups::pair_break;
    for a in 0x20..0x7f_u8 {
        for b in 0x20..0x7f_u8 {
            let pair = [a, b];
            assert_eq!(pair_break(&pair, 1), is_soft_wrap_before(&pair, 1), "{pair:?}");
            for c in 0x20..0x7f_u8 {
                let triple = [c, a, b];
                assert_eq!(pair_break(&triple, 2), is_soft_wrap_before(&triple, 2), "{triple:?}");
            }
        }
    }
}
