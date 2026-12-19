//! Differential 0-ULP parity and bypass tests for single-pass overflow-only `wrap_anywhere`
//! waiting-run re-keying (`#9738`).

#![forbid(unsafe_code)]

use std::num::NonZeroU8;
use std::rc::Rc;
use std::sync::Arc;

use super::super::lazy::{
    AsciiLine, AsciiPairCache, BreakGroupPlan, FixedWrapCfg, PAIR_TABLE_MIN_BYTES,
    PROP_WRAP_MAX_BYTES, WrapCacheLookup, WrapStage, take_pair_table_builds,
};
use super::super::*;
use super::{Found, Runs, key_paragraphs_with_bounded};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn editor_input(content: &str, style: TextStyle, wrap_anywhere: bool) -> TextInput<'_> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        wrap_anywhere,
        ..TextInput::plain(content, &[], style)
    }
}

fn assert_found_parity(a: &[Found], b: &[Found], label: &str) {
    assert_eq!(a.len(), b.len(), "{label}: found len");
    for (i, (fa, fb)) in a.iter().zip(b).enumerate() {
        assert_eq!(
            (fa.0, fa.1, fa.2, fa.3),
            (fb.0, fb.1, fb.2, fb.3),
            "{label}: found {i} head"
        );
        assert_eq!(fa.4, fb.4, "{label}: found {i} isolates");
        match (fa.5, fb.5) {
            (Some(ra), Some(rb)) => {
                assert_eq!(
                    ra.height.to_bits(),
                    rb.height.to_bits(),
                    "{label}: found {i} height"
                );
                assert_eq!(
                    ra.widths[0].to_bits(),
                    rb.widths[0].to_bits(),
                    "{label}: found {i} w0"
                );
                assert_eq!(
                    ra.widths[1].to_bits(),
                    rb.widths[1].to_bits(),
                    "{label}: found {i} w1"
                );
                assert_eq!(
                    (ra.lines, ra.fixed_wrap),
                    (rb.lines, rb.fixed_wrap),
                    "{label}: found {i} meta"
                );
            }
            (None, None) => {}
            _ => panic!("{label}: found {i} run mismatch"),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compare_rekey(
    spec: &TextInput<'_>,
    ascii: &AsciiLine,
    edit: bool,
    max_width: Option<f32>,
    fw: Option<FixedWrapCfg>,
    start_flow: Flow,
    forced: Option<Flow>,
    allow_bounded: bool,
    require_exact_width: bool,
    initial_scan_bytes: usize,
    label: &str,
) -> (Vec<Found>, usize, bool) {
    let doc = spec.content;
    let (mut base_stage, mut base_scan, mut base_found) = (WrapStage::default(), None, Vec::new());
    let base_runs = Runs {
        ascii,
        max_width,
        edit,
        eager: (0, 0),
        fixed_wrap: fw,
        pairs: None,
        wrap_stage: Some(&mut base_stage),
        wrap_lookup: None,
    };
    key_paragraphs_with_bounded(
        spec,
        &[],
        0x9738,
        true,
        0,
        doc.len(),
        start_flow,
        forced,
        Some(base_runs),
        allow_bounded,
        require_exact_width,
        &mut base_scan,
        &mut base_found,
    );

    let pairs = AsciiPairCache::default();
    pairs.add_scan_bytes(initial_scan_bytes);
    let (mut got_stage, mut got_scan, mut got_found) = (WrapStage::default(), None, Vec::new());
    let got_runs = Runs {
        ascii,
        max_width,
        edit,
        eager: (0, 0),
        fixed_wrap: fw,
        pairs: Some(&pairs),
        wrap_stage: Some(&mut got_stage),
        wrap_lookup: None,
    };
    let _ = WrapCacheLookup::take_overflow_keying_hits();
    key_paragraphs_with_bounded(
        spec,
        &[],
        0x9738,
        true,
        0,
        doc.len(),
        start_flow,
        forced,
        Some(got_runs),
        allow_bounded,
        require_exact_width,
        &mut got_scan,
        &mut got_found,
    );
    let hits = WrapCacheLookup::take_overflow_keying_hits();
    assert_found_parity(&got_found, &base_found, label);
    assert_eq!(
        got_stage.is_empty(),
        base_stage.is_empty(),
        "{label}: stage empty parity"
    );
    (got_found, hits, got_stage.is_empty())
}

#[test]
fn overflow_first_keying_matches_baseline_on_first_narrowing_and_thresholds() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let tab = NonZeroU8::new(4).unwrap();
    let mut ts = local_text_system();

    let over_max = format!("{} end", "word ".repeat(PROP_WRAP_MAX_BYTES / 5 + 2));
    let mixed_rows = [
        "0000000 lantern orchard morning bright green park maple tree da".to_string(),
        "alpha beta gamma delta epsilon zeta eta theta         ".to_string(),
        " ".repeat(48),
        "    four leading spaces alpha beta gamma delta epsilon".to_string(),
        "a".repeat(23),
        "a".repeat(24),
        "W".repeat(128),
        "W".repeat(129),
        "row 0001 a->b alpha beta gamma delta epsilon zeta eta theta".to_string(),
        "café Ω alpha beta gamma delta epsilon zeta eta theta".to_string(),
        "\trow tabbed alpha beta gamma delta epsilon zeta eta theta".to_string(),
        "foo-bar-baz a-1 -1 0-1 -2 x?(y) [z] <w> alpha.beta, end!".to_string(),
        over_max,
        "שלום עולם".to_string(),
        String::new(),
    ];

    for sep in ["\n", "\r\n"] {
        let mut doc = String::new();
        for i in 0..90 {
            if i > 0 {
                doc.push_str(sep);
            }
            doc.push_str(&mixed_rows[i % mixed_rows.len()]);
        }
        let spec = editor_input(&doc, style, true);
        for &scale in &[1.1_f32, 1.333] {
            let ascii = ts.ascii_line_with(style, scale, true, &[]).expect("ascii");
            for &logical_w in &[40.0_f32, 220.0, 340.0, 760.0] {
                let mw = logical_w * scale;
                let fw = FixedWrapCfg::from_ascii(&ascii, style.family, scale, Some(mw), tab, true)
                    .expect("fw");
                assert!(BreakGroupPlan::from_ascii_cfg(&ascii, fw).is_none());
                for require_exact_width in [false, true] {
                    let label = format!(
                        "mixed sep={sep:?} s={scale} w={logical_w} exact={require_exact_width}"
                    );
                    let (_, hits, _) = compare_rekey(
                        &spec,
                        &ascii,
                        false,
                        Some(mw),
                        Some(fw),
                        Flow::Ltr,
                        None,
                        true,
                        require_exact_width,
                        PAIR_TABLE_MIN_BYTES,
                        &label,
                    );
                    assert!(hits > 0, "{label}: expected overflow-first keying hits");
                }
            }
        }
    }

    // Exact 3% + 2 px threshold and staging contract, including trailing spaces where full width
    // triggers wrapping while trimmed width would still fit.
    let ascii = ts.ascii_line_with(style, 1.333, true, &[]).expect("ascii");
    let no_trail = "alpha beta gamma delta epsilon zeta eta theta iota";
    let with_trail = "alpha beta gamma delta epsilon zeta eta theta         ";
    let all_spaces = " ".repeat(48);
    let (_, w_trim) = ascii
        .one_line(with_trail.trim_end(), None, 0.0, false)
        .expect("trim");
    let trim_thresh = w_trim * 1.03 + 2.0;

    for (name, line) in [
        ("no-trail", no_trail),
        ("with-trail", with_trail),
        ("all-spaces", all_spaces.as_str()),
    ] {
        let (_, w_full) = ascii.one_line(line, None, 0.0, false).expect("full");
        let thresh = w_full * 1.03 + 2.0;
        let spec = editor_input(line, style, true);
        for mw in [
            w_full.next_down(),
            w_full,
            w_full.next_up(),
            trim_thresh,
            thresh.next_down(),
            thresh,
            thresh.next_up(),
        ] {
            let fw = FixedWrapCfg::from_ascii(&ascii, style.family, 1.333, Some(mw), tab, true)
                .expect("fw");
            let label = format!("{name}@mw={mw:?}");
            let (found, hits, stage_empty) = compare_rekey(
                &spec,
                &ascii,
                false,
                Some(mw),
                Some(fw),
                Flow::Ltr,
                None,
                true,
                false,
                PAIR_TABLE_MIN_BYTES,
                &label,
            );
            assert_eq!(
                hits, 1,
                "{label}: single row must hit overflow-first keying"
            );
            let run = found[0].5.expect("waiting run");
            if mw == thresh {
                assert!(
                    !run.fixed_wrap,
                    "{label}: exact threshold must fit one line"
                );
                assert!(stage_empty, "{label}: fitting 1-line row must not stage");
            } else if mw == thresh.next_down() || (name == "with-trail" && mw == trim_thresh) {
                assert!(
                    run.fixed_wrap,
                    "{label}: below full-width threshold must wrap"
                );
                assert!(!stage_empty, "{label}: wrapping row must stage");
            }
        }
    }
}

#[test]
fn overflow_first_keying_bypasses_controls_and_preserves_floor_shortcut() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let mono_style = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let tab = NonZeroU8::new(4).unwrap();
    let mut ts = local_text_system();

    let clean = "0000000 lantern orchard morning bright green park maple tree da";
    let multi_clean = [clean; LAZY_MIN + 2].join("\n");
    let arrow = "row 0000 a->b alpha beta gamma delta epsilon zeta eta theta";
    let non_ascii = format!("café {} alpha", "beta ".repeat(8));
    let tabbed = format!("\talpha {} beta", "gamma ".repeat(6));

    // Direct `!can_shape` rejection must return None without allocating the pair table.
    let a1333 = ts.ascii_line_with(style, 1.333, true, &[]).expect("ascii");
    let fw1333 =
        FixedWrapCfg::from_ascii(&a1333, style.family, 1.333, Some(300.0), tab, true).expect("fw");
    let fresh = AsciiPairCache::default();
    fresh.add_scan_bytes(PAIR_TABLE_MIN_BYTES);
    let _ = take_pair_table_builds();
    assert!(
        WrapCacheLookup::measure_overflow_for_keying(
            fw1333,
            &a1333,
            arrow.as_bytes(),
            0.0,
            Some(&fresh)
        )
        .is_none()
    );
    assert_eq!(
        take_pair_table_builds(),
        0,
        "!can_shape must not build pair table"
    );

    let cases: &[(
        &str,
        &str,
        TextStyle,
        f32,
        bool,
        bool,
        Option<f32>,
        Option<f32>,
        Option<Flow>,
        usize,
        bool,
    )] = &[
        (
            "edit-true",
            multi_clean.as_str(),
            style,
            1.333,
            true,
            true,
            Some(300.0),
            Some(300.0),
            None,
            PAIR_TABLE_MIN_BYTES,
            false,
        ),
        (
            "no-wrap-anywhere",
            clean,
            style,
            1.333,
            false,
            false,
            Some(300.0),
            Some(300.0),
            None,
            PAIR_TABLE_MIN_BYTES,
            false,
        ),
        (
            "scale-1.0-group-plan",
            clean,
            style,
            1.0,
            true,
            false,
            Some(300.0),
            Some(300.0),
            None,
            PAIR_TABLE_MIN_BYTES,
            false,
        ),
        (
            "scale-1.25-group-plan",
            clean,
            style,
            1.25,
            true,
            false,
            Some(300.0),
            Some(300.0),
            None,
            PAIR_TABLE_MIN_BYTES,
            false,
        ),
        (
            "rtl",
            clean,
            style,
            1.333,
            true,
            false,
            Some(300.0),
            Some(300.0),
            Some(Flow::Rtl),
            PAIR_TABLE_MIN_BYTES,
            false,
        ),
        (
            "mono",
            clean,
            mono_style,
            1.333,
            true,
            false,
            Some(300.0),
            Some(300.0),
            None,
            PAIR_TABLE_MIN_BYTES,
            false,
        ),
        (
            "width-mismatch",
            clean,
            style,
            1.333,
            true,
            false,
            Some(280.0),
            Some(300.0),
            None,
            PAIR_TABLE_MIN_BYTES,
            false,
        ),
        (
            "min-content",
            clean,
            style,
            1.333,
            true,
            false,
            Some(0.0),
            Some(300.0),
            None,
            PAIR_TABLE_MIN_BYTES,
            true,
        ),
        (
            "cold-cache",
            clean,
            style,
            1.333,
            true,
            false,
            Some(300.0),
            Some(300.0),
            None,
            PAIR_TABLE_MIN_BYTES - 1024,
            true,
        ),
        (
            "non-ascii",
            non_ascii.as_str(),
            style,
            1.333,
            true,
            false,
            Some(300.0),
            Some(300.0),
            None,
            PAIR_TABLE_MIN_BYTES,
            true,
        ),
        (
            "tab",
            tabbed.as_str(),
            style,
            1.333,
            true,
            false,
            Some(300.0),
            Some(300.0),
            None,
            PAIR_TABLE_MIN_BYTES,
            true,
        ),
        (
            "arrow-reject",
            arrow,
            style,
            1.333,
            true,
            false,
            Some(300.0),
            Some(300.0),
            None,
            PAIR_TABLE_MIN_BYTES,
            false,
        ),
    ];
    for &(label, doc, st, scale, wa, edit, runs_mw, fw_mw, forced, init_bytes, check_zero_builds) in
        cases
    {
        let a = ts.ascii_line_with(st, scale, wa, &[]).expect("ascii");
        let fw =
            fw_mw.and_then(|w| FixedWrapCfg::from_ascii(&a, st.family, scale, Some(w), tab, wa));
        let spec = editor_input(doc, st, wa);
        let _ = take_pair_table_builds();
        let (_, hits, _) = compare_rekey(
            &spec,
            &a,
            edit,
            runs_mw,
            fw,
            forced.unwrap_or(Flow::Ltr),
            forced,
            true,
            false,
            init_bytes,
            label,
        );
        assert_eq!(hits, 0, "{label}: must bypass overflow-first keying");
        if check_zero_builds {
            assert_eq!(
                take_pair_table_builds(),
                0,
                "{label}: must not build pair table"
            );
        }
    }

    // Positive-kerning `bound <= floor` shortcut must match `one_line_with_pairs` 0-ULP instead of
    // wrapping the kerned row prematurely.
    let ascii_rc = {
        let mut ts_synth = local_text_system();
        ts_synth
            .ascii_line_with(style, 1.333, true, &[])
            .expect("inter ascii")
    };
    let mut synth = Rc::try_unwrap(ascii_rc).ok().expect("unique ascii");
    {
        let sp = synth.shape_plan.as_mut().expect("shape_plan");
        sp.table = Arc::new(sp.table.clone_with_overrides(&[], &[(b'A', b'V', 8_192)]));
        sp.has_kern = sp.table.has_any_kerning();
    }
    synth.kern = None;

    let line = "AV ".repeat(16);
    let bound = line.len() as f32 * synth.widest;
    let kerned_w = synth.one_line(&line, None, 0.0, false).expect("kerned_w").1;
    let unit_w = synth.one_line("WW ", None, 0.0, false).expect("WW ").1;
    let reps = ((bound / unit_w).ceil() as usize + 2).max(16);
    let floor_line = "WW ".repeat(reps);
    let floor_w = synth
        .one_line(&floor_line, None, 0.0, false)
        .expect("floor_w")
        .1;
    let mw = floor_w * 1.03 + 2.0;
    assert!(bound <= floor_w && AsciiLine::fits_one_line(bound, Some(mw)));
    assert!(kerned_w > mw);

    let fw =
        FixedWrapCfg::from_ascii(&synth, style.family, 1.333, Some(mw), tab, true).expect("fw");
    assert!(BreakGroupPlan::from_ascii_cfg(&synth, fw).is_none());

    let alone_spec = editor_input(&line, style, true);
    let (alone_found, alone_hits, _) = compare_rekey(
        &alone_spec,
        &synth,
        false,
        Some(mw),
        Some(fw),
        Flow::Ltr,
        None,
        true,
        false,
        PAIR_TABLE_MIN_BYTES,
        "pos-kern-alone",
    );
    let alone_run = alone_found[0].5.expect("wrapped run");
    assert!(alone_run.fixed_wrap && alone_run.lines >= 2);
    assert_eq!(alone_hits, 1);

    let pair_doc = format!("{floor_line}\n{line}");
    let pair_spec = editor_input(&pair_doc, style, true);
    let (pair_found, _, _) = compare_rekey(
        &pair_spec,
        &synth,
        false,
        Some(mw),
        Some(fw),
        Flow::Ltr,
        None,
        true,
        false,
        PAIR_TABLE_MIN_BYTES,
        "pos-kern-floor",
    );
    let pair_run = pair_found[0].5.expect("combined 1-line run");
    assert!(!pair_run.fixed_wrap && pair_run.lines == 2);
    assert_eq!(pair_run.widths[0].to_bits(), floor_w.to_bits());
    assert_eq!(pair_run.widths[1].to_bits(), floor_w.to_bits());
}
