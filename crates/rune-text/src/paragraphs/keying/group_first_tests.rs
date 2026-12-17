//! Differential 0-ULP parity and counter tests for group-first ASCII measurement in
//! [`super::key_paragraphs`] (`#9220`).

#![forbid(unsafe_code)]

use std::num::NonZeroU8;
use std::rc::Rc;
use std::time::Duration;

use super::super::lazy::{
    AsciiPairCache, BreakGroupPlan, FixedWrapCfg, GROUP_MIN_BYTES, PAIR_TABLE_MIN_BYTES,
    PROP_WRAP_MAX_BYTES, WrapStage, take_pair_table_builds, take_unit_pair_table_builds,
};
use super::super::*;
use super::{LineScan, Runs, key_paragraphs, take_group_first_hits};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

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

fn drain_clone(pl: &Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let mut out = Rc::clone(pl);
    if out.waiting() {
        assert!(ts.fill_paragraphs_in_place(&mut out, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).is_some());
        assert!(!out.waiting(), "drain must settle every waiting paragraph");
    }
    out
}

fn build_doc(count: usize, sep: &str, make_line: impl Fn(usize) -> String) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::with_capacity(count * 64);
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 { doc.push_str(sep); }
        let s = doc.len();
        doc.push_str(&make_line(i));
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

fn long_row(i: usize) -> String {
    format!("row {i:04} AV To alpha beta gamma delta epsilon zeta eta theta iota kappa lambda")
}

fn reset_counters() {
    let _ = (take_group_first_hits(), take_pair_table_builds(), take_unit_pair_table_builds());
}

fn assert_found_parity(a: &[Found], b: &[Found], label: &str) {
    assert_eq!(a.len(), b.len(), "{label}: found len");
    for (i, (fa, fb)) in a.iter().zip(b).enumerate() {
        assert_eq!((fa.0, fa.1, fa.2, fa.3), (fb.0, fb.1, fb.2, fb.3), "{label}: found {i} head");
        assert_eq!(fa.4, fb.4, "{label}: found {i} isolates");
        match (fa.5, fb.5) {
            (Some(ra), Some(rb)) => {
                assert_eq!(ra.height.to_bits(), rb.height.to_bits(), "{label}: found {i} height");
                assert_eq!(ra.widths[0].to_bits(), rb.widths[0].to_bits(), "{label}: found {i} w0");
                assert_eq!(ra.widths[1].to_bits(), rb.widths[1].to_bits(), "{label}: found {i} w1");
                assert_eq!((ra.lines, ra.fixed_wrap), (rb.lines, rb.fixed_wrap), "{label}: found {i} meta");
            }
            (None, None) => {}
            _ => panic!("{label}: found {i} run mismatch"),
        }
    }
}

fn assert_scan_parity(a: &Option<LineScan>, b: &Option<LineScan>, label: &str) {
    match (a, b) {
        (Some(sa), Some(sb)) => {
            assert_eq!(sa.ends, sb.ends, "{label}: scan ends");
            assert_eq!(sa.flags, sb.flags, "{label}: scan flags");
        }
        (None, None) => {}
        _ => panic!("{label}: scan presence mismatch"),
    }
}

fn assert_line_offsets(pl: &ParagraphLayout, label: &str) {
    let mut off = 0u32;
    for (i, p) in pl.resolved_paragraphs().enumerate() {
        assert_eq!(p.line_offset, off, "{label}: para {i} line_offset");
        let vlines = u32::try_from(p.visual_lines()).expect("visual_lines overflow");
        assert!(vlines >= 1, "{label}: para {i} visual_lines");
        off = off.checked_add(vlines).expect("line_offset overflow");
    }
    assert_eq!(off as usize, pl.total_visual_lines(), "{label}: total_visual_lines");
}

fn assert_pending_matches_drained(pending: &ParagraphLayout, drained: &ParagraphLayout, samples: &[usize], label: &str) {
    assert_line_offsets(pending, label);
    assert_line_offsets(drained, label);
    assert_eq!(pending.total_visual_lines(), drained.total_visual_lines(), "{label}: total_visual_lines");
    assert_eq!(pending.height.to_bits(), drained.height.to_bits(), "{label}: height");
    let drained_by_start: Vec<_> = drained.resolved_paragraphs().collect();
    for pp in pending.resolved_paragraphs() {
        let dp = drained_by_start.iter().find(|d| d.start == pp.start).expect("matching drained start");
        assert_eq!(pp.line_offset, dp.line_offset, "{label}: start {} line_offset", pp.start);
        assert_eq!(pp.y.to_bits(), dp.y.to_bits(), "{label}: start {} y", pp.start);
    }
    let (fp, fd) = (TextFlow::Paragraphs(pending), TextFlow::Paragraphs(drained));
    for &at in samples {
        let cp = fp.caret(at, crate::Affinity::Downstream, 2.0);
        let cd = fd.caret(at, crate::Affinity::Downstream, 2.0);
        assert_eq!(
            (cp.x0.to_bits(), cp.y0.to_bits(), cp.x1.to_bits(), cp.y1.to_bits()),
            (cd.x0.to_bits(), cd.y0.to_bits(), cd.x1.to_bits(), cd.y1.to_bits()),
            "{label}: caret at {at}",
        );
        let hp = fp.hit((cp.x0 + cp.x1) * 0.5, (cp.y0 + cp.y1) * 0.5);
        let hd = fd.hit((cd.x0 + cd.x1) * 0.5, (cd.y0 + cd.y1) * 0.5);
        assert_eq!((hp.index, hp.side, hp.before), (hd.index, hd.side, hd.before), "{label}: hit at {at}");
    }
}

#[allow(clippy::too_many_arguments)]
fn compare_staged_vs_unstaged(
    spec: &TextInput<'_>,
    ascii: &AsciiLine,
    max_width: Option<f32>,
    fw: Option<FixedWrapCfg>,
    start_flow: Flow,
    forced: Option<Flow>,
    stage_override: Option<WrapStage>,
    warm_pairs: bool,
    label: &str,
) -> (Vec<Found>, usize, usize, usize, Option<bool>) {
    let doc = spec.content;
    let base_pairs = warm_pairs.then(AsciiPairCache::default);
    let (mut base_scan, mut base_found) = (None, Vec::new());
    let base_runs = Runs {
        ascii,
        max_width,
        edit: true,
        eager: (EAGER_START, EAGER_END),
        fixed_wrap: fw,
        pairs: base_pairs.as_ref(),
        wrap_stage: None,
        wrap_lookup: None,
    };
    key_paragraphs(spec, &[], 0x9220, true, 0, doc.len(), start_flow, forced, Some(base_runs), &mut base_scan, &mut base_found);

    let staged_pairs = warm_pairs.then(AsciiPairCache::default);
    let mut stage = stage_override.unwrap_or_default();
    let (mut got_scan, mut got_found) = (None, Vec::new());
    let staged_runs = Runs {
        ascii,
        max_width,
        edit: true,
        eager: (EAGER_START, EAGER_END),
        fixed_wrap: fw,
        pairs: staged_pairs.as_ref(),
        wrap_stage: fw.is_some().then_some(&mut stage),
        wrap_lookup: None,
    };
    reset_counters();
    key_paragraphs(spec, &[], 0x9220, true, 0, doc.len(), start_flow, forced, Some(staged_runs), &mut got_scan, &mut got_found);
    let hits = take_group_first_hits();
    let pair_builds = take_pair_table_builds();
    let unit_builds = take_unit_pair_table_builds();
    assert_found_parity(&got_found, &base_found, label);
    assert_scan_parity(&got_scan, &base_scan, label);
    (got_found, hits, pair_builds, unit_builds, fw.map(|_| stage.can_stage_groups()))
}

#[test]
fn group_first_bypasses_pair_table_on_eligible_proportional_doc() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let deferred = 640usize;
    let (doc, ranges) = build_doc(EAGER_START + deferred + EAGER_END, "\n", long_row);
    assert!(doc.len() >= PAIR_TABLE_MIN_BYTES);
    let spec = editor_input(&doc, style);

    let mut ts = local_text_system();
    reset_counters();
    let pending = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
    assert_eq!(take_group_first_hits(), deferred, "every deferred eligible row must take group-first");
    assert_eq!(take_unit_pair_table_builds(), 1, "must build integer unit pair table once");
    assert_eq!(take_pair_table_builds(), 0, "must bypass f32 AsciiPairTable on all-eligible doc");
    assert!(pending.waiting());

    let drained = drain_clone(&pending);
    let samples = [ranges[0].0, ranges[EAGER_START].0, ranges[EAGER_START].0 + 12, ranges[EAGER_START + 300].0, ranges[EAGER_START + deferred].0];
    assert_pending_matches_drained(&pending, &drained, &samples, "eligible-1x");
}

#[test]
fn group_first_threshold_trailing_spaces_all_spaces_and_floor_shortcut() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let tab = NonZeroU8::new(4).unwrap();
    let mut ts = local_text_system();
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("inter ascii");

    let no_trail = "alpha beta gamma delta epsilon zeta eta theta iota";
    let with_trail = "alpha beta gamma delta epsilon zeta eta theta     ";
    let all_spaces = " ".repeat(GROUP_MIN_BYTES + 2);
    assert!(no_trail.len() >= GROUP_MIN_BYTES && with_trail.len() == no_trail.len());

    for (name, line, expect_hits) in [("no-trail", no_trail, true), ("with-trail", with_trail, true), ("all-spaces", all_spaces.as_str(), false)] {
        let (_, w) = ascii.one_line(line, None, 0.0, false).expect("one_line");
        let thresh = w * 1.03 + 2.0;
        let (doc, _) = build_doc(EAGER_START + 4 + EAGER_END, "\n", |_| line.to_string());
        let spec = editor_input(&doc, style);

        for mw in [
            w.next_down(),
            w,
            w.next_up(),
            thresh.next_down().next_down(),
            thresh.next_down(),
            thresh,
            thresh.next_up(),
            thresh.next_up().next_up(),
        ] {
            let fw = FixedWrapCfg::from_ascii(&ascii, style.family, 1.0, Some(mw), tab, false).expect("fw");
            let label = format!("{name}@mw={mw:?}");
            let (found, hits, _, _, _) = compare_staged_vs_unstaged(&spec, &ascii, Some(mw), Some(fw), Flow::Ltr, None, None, false, &label);
            if expect_hits {
                assert_eq!(hits, 4, "{label}: expected group-first hit on all 4 deferred rows");
            }
            if mw == thresh {
                assert!(!found[EAGER_START].5.expect("run").fixed_wrap, "{label}: exact threshold must fit one line");
            } else if mw == thresh.next_down() {
                assert!(found[EAGER_START].5.expect("run").fixed_wrap, "{label}: 1 ULP below threshold must mark fixed_wrap");
            }
        }
    }

    // Upper-bound shortcut (`bound <= floor && fits_one_line(bound, max_width)`).
    let w_char = ascii.one_line("W", None, 0.0, false).expect("W").1;
    let wide_reps = (((GROUP_MIN_BYTES as f32 * ascii.widest) / w_char).ceil() as usize + 8).min(PROP_WRAP_MAX_BYTES);
    let wide_line = "W".repeat(wide_reps);
    let narrow_line = "i".repeat(GROUP_MIN_BYTES);
    let (_, wide_w) = ascii.one_line(&wide_line, None, 0.0, false).expect("wide_w");
    assert!((narrow_line.len() as f32) * ascii.widest <= wide_w, "narrow bound must sit below wide floor");
    let mw = (wide_w * 1.03 + 2.0) * 2.0;
    let (doc, _) = build_doc(EAGER_START + 8 + EAGER_END, "\n", |i| if i % 2 == 0 { wide_line.clone() } else { narrow_line.clone() });
    let spec = editor_input(&doc, style);
    let fw = FixedWrapCfg::from_ascii(&ascii, style.family, 1.0, Some(mw), tab, false).expect("fw");
    let (_, hits, _, _, _) = compare_staged_vs_unstaged(&spec, &ascii, Some(mw), Some(fw), Flow::Ltr, None, None, false, "floor-shortcut");
    assert!(hits > 0, "floor-shortcut doc must still exercise group-first");
}

#[test]
fn group_first_mixed_corpus_crlf_fractional_scales_and_budget_exhaustion() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let tab = NonZeroU8::new(4).unwrap();
    let mut ts = local_text_system();

    let over_max = format!("{} end", "word ".repeat(PROP_WRAP_MAX_BYTES / 5 + 2));
    assert!(over_max.len() > PROP_WRAP_MAX_BYTES);
    let mixed_rows = [
        long_row(0),
        "row 0001 AV To alpha beta gamma delta epsilon zeta eta theta iota    ".to_string(),
        " ".repeat(GROUP_MIN_BYTES + 4),
        "short line".to_string(),
        "a".repeat(GROUP_MIN_BYTES - 1),
        format!("row a->b {}", "alpha beta gamma ".repeat(4)),
        format!("café Ω résumé {}", "alpha beta gamma ".repeat(4)),
        format!("\trow tabbed {}", "alpha beta gamma ".repeat(4)),
        format!("{} overflow tail", "alpha beta gamma delta epsilon ".repeat(5)),
        over_max,
        "שלום עולם".to_string(),
        String::new(),
    ];

    for sep in ["\n", "\r\n"] {
        let (doc, _) = build_doc(EAGER_START + 96 + EAGER_END, sep, |i| mixed_rows[i % mixed_rows.len()].clone());
        let spec = editor_input(&doc, style);
        for &(scale, expect_plan) in &[(1.0_f32, true), (1.25_f32, true), (1.333_f32, false)] {
            let ascii = ts.ascii_line_with(style, scale, false, &[]).expect("ascii");
            for &logical_w in &[260.0_f32, 680.0_f32] {
                let mw = logical_w * scale;
                let fw = FixedWrapCfg::from_ascii(&ascii, style.family, scale, Some(mw), tab, false).expect("fw");
                assert_eq!(BreakGroupPlan::from_ascii_cfg(&ascii, fw).is_some(), expect_plan, "scale={scale}");
                let label = format!("mixed sep={sep:?} scale={scale} w={logical_w}");
                let (_, hits, _, _, _) = compare_staged_vs_unstaged(&spec, &ascii, Some(mw), Some(fw), Flow::Ltr, None, None, true, &label);
                if expect_plan {
                    assert!(hits > 0, "{label}: expected group-first hits");
                } else {
                    assert_eq!(hits, 0, "{label}: non-exact scale must bypass group-first");
                }
            }
        }
    }

    // Pending vs. drained parity at exact-integer scaled line heights (1.0 -> 20 px, 1.25 -> 25 px).
    for sep in ["\n", "\r\n"] {
        let (doc, ranges) = build_doc(EAGER_START + 80 + EAGER_END, sep, long_row);
        let spec = editor_input(&doc, style);
        let samples = [ranges[0].0, ranges[EAGER_START].0, ranges[EAGER_START].0 + 10, ranges[EAGER_START + 40].0, ranges[EAGER_START + 80].0];
        for scale in [1.0_f32, 1.25_f32] {
            for logical_w in [260.0_f32, 680.0_f32] {
                let mut ts_run = local_text_system();
                reset_counters();
                let pending = unwrap_pl(ts_run.layout_text_owned(&spec, true, scale, Some(logical_w * scale), Alignment::Start, None));
                assert_eq!(take_group_first_hits(), 80, "sep={sep:?} scale={scale} w={logical_w}");
                let drained = drain_clone(&pending);
                assert_pending_matches_drained(&pending, &drained, &samples, &format!("drain sep={sep:?} scale={scale} w={logical_w}"));
            }
        }
    }

    // Staging-budget exhaustion: zero budget skips completely; small budget exhausts mid-pass.
    let (doc, _) = build_doc(EAGER_START + 300 + EAGER_END, "\n", long_row);
    let spec = editor_input(&doc, style);
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("ascii");
    let fw = FixedWrapCfg::from_ascii(&ascii, style.family, 1.0, Some(680.0), tab, false).expect("fw");
    let (_, hits0, _, _, can0) = compare_staged_vs_unstaged(&spec, &ascii, Some(680.0), Some(fw), Flow::Ltr, None, Some(WrapStage::with_max_bytes(0)), true, "budget-0");
    assert_eq!((hits0, can0), (0, Some(false)));

    // Use `max_bytes >= 64 KiB` (`CHUNK_MIN_BUDGET`) with 4 KiB remaining headroom so `WrapStage`
    // enters `SlabStage`, where `can_stage_groups` tracks charged slabs monotonically across flushes
    // (each 16-row flush charges >= 448 B, so 300 rows = 18+ slabs cleanly exhausts 4 KiB).
    let slab_stage = WrapStage::with_existing_bytes(64 * 1024, 64 * 1024 - 4_096);
    assert!(slab_stage.can_stage_groups(), "4 KiB slab headroom must initially allow group staging");
    let (_, hits_mid, _, _, can_mid) = compare_staged_vs_unstaged(&spec, &ascii, Some(680.0), Some(fw), Flow::Ltr, None, Some(slab_stage), true, "budget-slab-4k");
    assert!(hits_mid > 0 && hits_mid < 300, "expected partial group-first before budget exhaustion, got {hits_mid}");
    assert_eq!(can_mid, Some(false), "4 KiB slab stage budget must exhaust mid-pass");
}

#[test]
fn group_first_bypass_and_rejection_controls() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let mono_style = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let tab = NonZeroU8::new(4).unwrap();
    let mut ts = local_text_system();

    let (big_doc, _) = build_doc(EAGER_START + 900 + EAGER_END, "\n", long_row);
    let (short_doc, _) = build_doc(EAGER_START + 900 + EAGER_END, "\n", |i| format!("AV short {i:04} alpha beta ok"));
    let (arrow_doc, _) = build_doc(EAGER_START + 900 + EAGER_END, "\n", |i| format!("row {i:04} a->b alpha beta gamma delta epsilon zeta eta theta iota"));
    let (non_ascii_doc, _) = build_doc(EAGER_START + 400 + EAGER_END, "\n", |i| format!("AV {} {i:02}", "café Ω ".repeat(16)));
    let (tab_doc, _) = build_doc(EAGER_START + 400 + EAGER_END, "\n", |i| format!("\tAV {} {i:02}", "To Wa ".repeat(16)));
    assert!(big_doc.len() >= PAIR_TABLE_MIN_BYTES && arrow_doc.len() >= PAIR_TABLE_MIN_BYTES);
    assert!(non_ascii_doc.len() >= PAIR_TABLE_MIN_BYTES && tab_doc.len() >= PAIR_TABLE_MIN_BYTES);

    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("inter");
    let fw_760 = FixedWrapCfg::from_ascii(&ascii, style.family, 1.0, Some(760.0), tab, false).expect("fw");
    assert!(!fw_760.can_defer_printable(&ascii, "row 0000 a->b alpha beta gamma delta epsilon zeta eta theta iota".as_bytes()));

    let cases: &[(&str, &str, TextStyle, f32, Option<f32>, Option<f32>, Flow, Option<Flow>, bool)] = &[
        ("<48B-only", &short_doc, style, 1.0, Some(760.0), Some(760.0), Flow::Ltr, None, false),
        ("arrow-reject", &arrow_doc, style, 1.0, Some(760.0), Some(760.0), Flow::Ltr, None, true),
        ("non-ascii", &non_ascii_doc, style, 1.0, Some(760.0), Some(760.0), Flow::Ltr, None, true),
        ("tab", &tab_doc, style, 1.0, Some(760.0), Some(760.0), Flow::Ltr, None, true),
        ("rtl", &big_doc, style, 1.0, Some(760.0), Some(760.0), Flow::Rtl, Some(Flow::Rtl), true),
        ("mono", &big_doc, mono_style, 1.0, Some(760.0), Some(760.0), Flow::Ltr, None, true),
        ("scale-1.333", &big_doc, style, 1.333, Some(760.0), Some(760.0), Flow::Ltr, None, true),
        ("min-content-mismatch", &big_doc, style, 1.0, Some(0.0), Some(760.0), Flow::Ltr, None, true),
        ("width-mismatch", &big_doc, style, 1.0, Some(680.0), Some(760.0), Flow::Ltr, None, false),
    ];
    for &(label, doc, st, scale, runs_mw, fw_mw, start_flow, forced, check_zero_unit) in cases {
        let a = ts.ascii_line_with(st, scale, false, &[]).expect("ascii");
        let fw = fw_mw.and_then(|w| FixedWrapCfg::from_ascii(&a, st.family, scale, Some(w), tab, false));
        let spec = editor_input(doc, st);
        let (_, hits, _, unit_builds, _) = compare_staged_vs_unstaged(&spec, &a, runs_mw, fw, start_flow, forced, None, true, label);
        assert_eq!(hits, 0, "{label}: must bypass group-first");
        if check_zero_unit {
            assert_eq!(unit_builds, 0, "{label}: must not build unit pair table");
        }
    }

    // Mismatched `Some(0.0)` with `wrap_anywhere = true` must also bypass.
    let ascii_wa = ts.ascii_line_with(style, 1.0, true, &[]).expect("inter wa");
    let fw_wa = FixedWrapCfg::from_ascii(&ascii_wa, style.family, 1.0, Some(760.0), tab, true);
    let spec_wa = TextInput { wrap_anywhere: true, ..editor_input(&big_doc, style) };
    let (_, hits_wa, _, unit_wa, _) = compare_staged_vs_unstaged(&spec_wa, &ascii_wa, Some(0.0), fw_wa, Flow::Ltr, None, None, true, "min-content-wa");
    assert_eq!((hits_wa, unit_wa), (0, 0));
}

#[test]
fn group_first_preserves_floor_shortcut_under_positive_kerning() {
    use std::sync::Arc;

    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let tab = NonZeroU8::new(4).unwrap();
    let ascii_rc = {
        let mut ts = local_text_system();
        ts.ascii_line_with(style, 1.0, false, &[]).expect("inter ascii")
    };
    let mut synth = Rc::try_unwrap(ascii_rc).ok().expect("unique ascii");
    {
        let sp = synth.shape_plan.as_mut().expect("shape_plan");
        sp.table = Arc::new(sp.table.clone_with_overrides(&[], &[(b'A', b'V', 8_192)]));
        sp.has_kern = sp.table.has_any_kerning();
    }
    synth.kern = None;

    let line = "AV ".repeat(16);
    assert_eq!(line.len(), GROUP_MIN_BYTES);
    let bound = line.len() as f32 * synth.widest;
    let kerned_w = synth.one_line(&line, None, 0.0, false).expect("kerned_w").1;

    let unit_w = synth.one_line("WW ", None, 0.0, false).expect("WW ").1;
    let reps = ((bound / unit_w).ceil() as usize + 2).max(GROUP_MIN_BYTES / 3);
    let floor_line = "WW ".repeat(reps);
    let floor_w = synth.one_line(&floor_line, None, 0.0, false).expect("floor_w").1;
    let mw = floor_w * 1.03 + 2.0;
    assert!(bound <= floor_w && AsciiLine::fits_one_line(bound, Some(mw)), "bound must trigger floor shortcut");
    assert!(kerned_w > mw, "positive kerning ({kerned_w}) must exceed max_width ({mw})");

    let fw = FixedWrapCfg::from_ascii(&synth, style.family, 1.0, Some(mw), tab, false).expect("fw");
    assert!(BreakGroupPlan::from_ascii_cfg(&synth, fw).is_some(), "synthetic table must stay on exact proportional plan");

    // Without a preceding wider line (`floor == 0`), the kerned line wraps onto multiple lines.
    let (alone_doc, _) = build_doc(EAGER_START + 1 + EAGER_END, "\n", |_| line.clone());
    let alone_spec = editor_input(&alone_doc, style);
    let (alone_found, alone_hits, _, _, _) =
        compare_staged_vs_unstaged(&alone_spec, &synth, Some(mw), Some(fw), Flow::Ltr, None, None, false, "pos-kern-alone");
    let alone_run = alone_found[EAGER_START].5.expect("wrapped run");
    assert!(alone_run.fixed_wrap && alone_run.lines >= 2, "kerned line must wrap when floor == 0");
    assert_eq!(alone_hits, 1);

    // After `floor_line` sets `floor = floor_w >= bound`, group-first must match the pre-measurement
    // shortcut in `one_line_with_pairs` and keep the kerned row as a single un-wrapped line.
    let (pair_doc, _) = build_doc(EAGER_START + 2 + EAGER_END, "\n", |i| {
        if i == EAGER_START + 1 { line.clone() } else { floor_line.clone() }
    });
    let pair_spec = editor_input(&pair_doc, style);
    let (pair_found, pair_hits, _, _, _) =
        compare_staged_vs_unstaged(&pair_spec, &synth, Some(mw), Some(fw), Flow::Ltr, None, None, false, "pos-kern-floor");
    let pair_run = pair_found[EAGER_START].5.expect("combined 1-line run");
    assert!(!pair_run.fixed_wrap, "floor shortcut must keep positive-kerned row unwrapped");
    assert_eq!(pair_run.lines, 2, "floor_line + shortcut kerned line must report 2 visual lines");
    assert_eq!(pair_run.widths[0].to_bits(), floor_w.to_bits());
    assert_eq!(pair_run.widths[1].to_bits(), floor_w.to_bits());
    assert_eq!(pair_hits, 2);
}