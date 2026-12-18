//! Unit, boundary, exclusion, and 0-ULP differential parity tests for the pass-local ASCII
//! waiting-run upper-bound table (`#9897`).

#![forbid(unsafe_code)]

use std::num::NonZeroU8;
use std::rc::Rc;
use std::sync::Arc;

use crate::engine::ascii_table::{ASCII_COUNT, ASCII_START, UNBOUNDED_ADVANCE};

use super::super::lazy::{
    AsciiPairCache, AsciiRowBound, BreakGroupPlan, FixedWrapCfg, GROUP_MIN_BYTES,
    PAIR_TABLE_MIN_BYTES, ROW_BOUND_MARGIN, ROW_BOUND_MAX_BYTES, ROW_BOUND_MAX_MISSES,
    ROW_BOUND_MAX_SCALE, ROW_BOUND_MIN_SCALE, ROW_BOUND_MIN_SCAN_BYTES, UNSUPPORTED_BOUND,
    WrapCacheCursor, WrapCacheLookup, WrapStage, take_row_bound_builds, take_row_bound_hits,
    take_row_bound_misses, with_row_bound_disabled,
};
use super::super::*;
use super::{
    Found, LineScan, Runs, key_paragraphs, key_paragraphs_with_bounded, take_group_first_hits,
};

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn unique_ascii(style: TextStyle, scale: f32, wrap_anywhere: bool) -> AsciiLine {
    let rc = {
        let mut ts = local_text_system();
        ts.ascii_line_with(style, scale, wrap_anywhere, &[]).expect("ascii line")
    };
    Rc::try_unwrap(rc).ok().expect("unique AsciiLine")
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

fn reset_counters() {
    let _ = (
        take_row_bound_builds(),
        take_row_bound_hits(),
        take_row_bound_misses(),
        take_group_first_hits(),
    );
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

fn varied_ascii_doc(rows: usize) -> String {
    let alphabet = b"  W AV T.L yv0   aortic f land !1234567890  []?/  zMpN ";
    let mut x = 123_456_u64;
    let mut out = String::with_capacity(rows * 64);
    for _ in 0..rows {
        for _ in 0..63 {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            out.push(alphabet[(x >> 32) as usize % alphabet.len()] as char);
        }
        out.push('\n');
    }
    out
}

fn mixed_varied_doc(rows: usize) -> String {
    let alphabet = b"  W AV T.L yv0   aortic f land !1234567890  []?/  zMpN ";
    let mut x = 987_654_u64;
    let mut out = String::with_capacity(rows * 66);
    for i in 0..rows {
        match i % 701 {
            0 => out.push_str(&"W".repeat(48)),
            17 => out.push_str("row fi fl a->b ---> a*b AV To end"),
            33 => out.push_str(&"i".repeat(ROW_BOUND_MAX_BYTES)),
            34 => out.push_str(&"i".repeat(ROW_BOUND_MAX_BYTES + 1)),
            55 => out.push_str("0123456789 .,;:-+"),
            77 => out.push_str("café Ω naive résumé"),
            99 => out.push_str("\tAV To indented"),
            _ => {
                x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let len = 48 + ((x >> 16) as usize % 33);
                for _ in 0..len {
                    x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    out.push(alphabet[(x >> 32) as usize % alphabet.len()] as char);
                }
            }
        }
        if i % 13 == 0 {
            out.push_str("\r\n");
        } else {
            out.push('\n');
        }
    }
    out
}

fn slot(b: u8) -> usize {
    usize::from(b - ASCII_START)
}

fn first_accepted_f32(bound_px: f64) -> f32 {
    let mut cur = (bound_px / ROW_BOUND_MARGIN) as f32;
    while cur > 0.0 && bound_px < ROW_BOUND_MARGIN * f64::from(cur.next_down()) {
        cur = cur.next_down();
    }
    while bound_px >= ROW_BOUND_MARGIN * f64::from(cur) {
        cur = cur.next_up();
    }
    cur
}

fn run_keying_pair(
    spec: &TextInput<'_>,
    ascii: &AsciiLine,
    max_width: Option<f32>,
    fw: Option<FixedWrapCfg>,
    use_pairs: bool,
    reuse_scan: bool,
    label: &str,
) -> (usize, usize, usize) {
    let doc_len = spec.content.len();
    let (mut base_scan, mut base_found) = (None, Vec::new());
    with_row_bound_disabled(|| {
        let pairs = use_pairs.then(AsciiPairCache::default);
        let mut stage = WrapStage::default();
        let runs = Runs {
            ascii,
            max_width,
            edit: true,
            eager: (EAGER_START, EAGER_END),
            fixed_wrap: fw,
            pairs: pairs.as_ref(),
            wrap_stage: fw.is_some().then_some(&mut stage),
            wrap_lookup: None,
        };
        key_paragraphs(spec, &[], 0x9897, true, 0, doc_len, Flow::Ltr, None, Some(runs), &mut base_scan, &mut base_found);
        if reuse_scan {
            base_found.clear();
            let pairs2 = use_pairs.then(AsciiPairCache::default);
            let mut stage2 = WrapStage::default();
            let runs2 = Runs {
                ascii,
                max_width,
                edit: true,
                eager: (EAGER_START, EAGER_END),
                fixed_wrap: fw,
                pairs: pairs2.as_ref(),
                wrap_stage: fw.is_some().then_some(&mut stage2),
                wrap_lookup: None,
            };
            key_paragraphs(spec, &[], 0x9897, true, 0, doc_len, Flow::Ltr, None, Some(runs2), &mut base_scan, &mut base_found);
        }
    });

    let (mut got_scan, mut got_found) = (None, Vec::new());
    reset_counters();
    let pairs = use_pairs.then(AsciiPairCache::default);
    let mut stage = WrapStage::default();
    let runs = Runs {
        ascii,
        max_width,
        edit: true,
        eager: (EAGER_START, EAGER_END),
        fixed_wrap: fw,
        pairs: pairs.as_ref(),
        wrap_stage: fw.is_some().then_some(&mut stage),
        wrap_lookup: None,
    };
    key_paragraphs(spec, &[], 0x9897, true, 0, doc_len, Flow::Ltr, None, Some(runs), &mut got_scan, &mut got_found);
    if reuse_scan {
        got_found.clear();
        reset_counters();
        let pairs2 = use_pairs.then(AsciiPairCache::default);
        let mut stage2 = WrapStage::default();
        let runs2 = Runs {
            ascii,
            max_width,
            edit: true,
            eager: (EAGER_START, EAGER_END),
            fixed_wrap: fw,
            pairs: pairs2.as_ref(),
            wrap_stage: fw.is_some().then_some(&mut stage2),
            wrap_lookup: None,
        };
        key_paragraphs(spec, &[], 0x9897, true, 0, doc_len, Flow::Ltr, None, Some(runs2), &mut got_scan, &mut got_found);
    }
    let stats = (take_row_bound_builds(), take_row_bound_hits(), take_row_bound_misses());
    assert_found_parity(&got_found, &base_found, label);
    assert_scan_parity(&got_scan, &base_scan, label);
    stats
}

#[test]
fn bound_table_entries_reject_unsupported_overflow_and_preserve_max_dominance() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let inter = unique_ascii(style, 1.0, false);
    assert!(AsciiRowBound::from_ascii(&inter, Some(1_000.0)).is_some());

    // Invalid max_width rejected.
    for mw in [None, Some(0.0), Some(-1.0), Some(f32::INFINITY), Some(f32::NAN)] {
        assert!(AsciiRowBound::from_ascii(&inter, mw).is_none(), "mw={mw:?}");
    }

    // Monospace without kerning rejected.
    let mono = unique_ascii(TextStyle::new(13.0, 400.0).mono().lh(18.0), 1.0, false);
    assert!(AsciiRowBound::from_ascii(&mono, Some(1_000.0)).is_none());

    // Plan/line flag rejections.
    let mut bad = unique_ascii(style, 1.0, false);
    bad.all_positive = false;
    assert!(AsciiRowBound::from_ascii(&bad, Some(1_000.0)).is_none());
    bad.all_positive = true;
    bad.has_letter_spacing = true;
    assert!(AsciiRowBound::from_ascii(&bad, Some(1_000.0)).is_none());
    bad.has_letter_spacing = false;
    bad.shape_plan.as_mut().expect("plan").has_kern = false;
    assert!(AsciiRowBound::from_ascii(&bad, Some(1_000.0)).is_none());
    bad.shape_plan.as_mut().expect("plan").has_kern = true;
    for sp_val in [0.25_f32, -0.1, f32::NAN] {
        bad.shape_plan.as_mut().expect("plan").letter_spacing = sp_val;
        assert!(AsciiRowBound::from_ascii(&bad, Some(1_000.0)).is_none());
        bad.shape_plan.as_mut().expect("plan").letter_spacing = 0.0;
        bad.shape_plan.as_mut().expect("plan").word_spacing = sp_val;
        assert!(AsciiRowBound::from_ascii(&bad, Some(1_000.0)).is_none());
        bad.shape_plan.as_mut().expect("plan").word_spacing = 0.0;
    }

    // Scale range 1e-8..=1e4 inclusive.
    for bad_scale in [ROW_BOUND_MIN_SCALE.next_down(), ROW_BOUND_MAX_SCALE.next_up(), 0.0, -1.0, f32::NAN, f32::INFINITY] {
        bad.shape_plan.as_mut().expect("plan").px_scale = bad_scale;
        assert!(AsciiRowBound::from_ascii(&bad, Some(1_000.0)).is_none(), "scale={bad_scale:?}");
    }
    for ok_scale in [ROW_BOUND_MIN_SCALE, ROW_BOUND_MAX_SCALE] {
        bad.shape_plan.as_mut().expect("plan").px_scale = ok_scale;
        assert!(AsciiRowBound::from_ascii(&bad, Some(1_000.0)).is_some(), "scale={ok_scale:?}");
    }

    // Non-printable and non-ASCII bytes are never treated as zero cost.
    let mut rb = AsciiRowBound::from_ascii(&inter, Some(1_000.0)).expect("inter bound");
    for b in 0_u8..0x20 {
        assert_eq!(rb.entry(b), None, "control byte {b:#x} must be unsupported");
    }
    for b in 0x7f_u8..=0xff {
        assert_eq!(rb.entry(b), None, "byte {b:#x} must be unsupported");
    }
    for bad_row in [
        b"".as_slice(),
        b"a\x00b",
        b"a\tb",
        b"a\rb",
        b"a\nb",
        b"a\x1fb",
        b"a\x7fb",
        "café".as_bytes(),
        "a\u{00a0}b".as_bytes(),
    ] {
        assert_eq!(rb.row_units(bad_row), None, "row={bad_row:?}");
        assert!(!rb.try_skip(bad_row, 1e6, Some(2e6)), "row={bad_row:?}");
    }

    // Synthetic table checks: missing max_x_advance, overflow, non-positive advances,
    // negative kern (no shrink), positive kern (added), fallback dominance, unbounded/negative fb.
    let base_table = Arc::clone(&inter.shape_plan.as_ref().expect("plan").table);
    let mut plan_host = unique_ascii(style, 1.0, false);
    plan_host.shape_plan.as_mut().expect("plan").table = Arc::new(base_table.clone_with_overrides(&[], &[]));
    assert!(AsciiRowBound::from_ascii(&plan_host, Some(1_000.0)).is_none(), "missing max_x_advance fails closed");

    let mut fb = [1_000_i32; ASCII_COUNT];
    fb[slot(b'A')] = 900;
    fb[slot(b'B')] = 1_100;
    fb[slot(b'C')] = 1_500;
    fb[slot(b'D')] = UNBOUNDED_ADVANCE;
    fb[slot(b'E')] = -1;
    fb[slot(b'F')] = 0;
    let mut pair_ov = Vec::new();
    for b in [b'A', b'B', b'C', b'F'] {
        for r in 0x20_u8..0x7f {
            pair_ov.push((b, r, 0));
        }
    }
    pair_ov.extend_from_slice(&[(b'A', b'V', -250), (b'B', b'C', 180), (b'B', b'D', -90), (b'C', b'D', 50)]);
    let custom = base_table
        .clone_with_overrides(&[(b'A', 1_000), (b'B', 1_000), (b'C', 1_000), (b'F', 800)], &pair_ov)
        .with_test_max_x_advance(fb);
    let sp = plan_host.shape_plan.as_mut().expect("plan");
    sp.table = Arc::new(custom);
    sp.has_kern = true;
    let synth_rb = AsciiRowBound::from_plan(sp).expect("custom bound");
    assert_eq!(synth_rb.entry(b'A'), Some(1_000), "negative kern must not shrink below base");
    assert_eq!(synth_rb.entry(b'B'), Some(1_180), "positive kern must be included");
    assert_eq!(synth_rb.entry(b'C'), Some(1_500), "fallback max must dominate");
    assert_eq!(synth_rb.entry(b'D'), None, "UNBOUNDED_ADVANCE byte must be unsupported");
    assert_eq!(synth_rb.entry(b'E'), None, "negative fallback bound must be unsupported");
    assert_eq!(synth_rb.entry(b'F'), Some(800), "zero fallback leaves base advance");
    assert_eq!(synth_rb.row_units(b"ABC"), Some(1_000 + 1_180 + 1_500));
    assert_eq!(synth_rb.row_units(b"ABCD"), None);
    assert_eq!(synth_rb.row_units(b"ABE"), None);

    // Row length limit (256 accepted, 257 rejected).
    let row_256 = vec![b'C'; ROW_BOUND_MAX_BYTES];
    let row_257 = vec![b'C'; ROW_BOUND_MAX_BYTES + 1];
    assert_eq!(synth_rb.row_units(&row_256), Some(256 * 1_500));
    assert_eq!(synth_rb.row_units(&row_257), None);

    // Large valid u32 entries sum cleanly in u64 up to 256 bytes.
    let mut big_upper = [UNSUPPORTED_BOUND; 256];
    big_upper[usize::from(b'Z')] = u32::MAX - 1;
    let big_rb = AsciiRowBound::from_raw(big_upper, 1.0);
    assert_eq!(big_rb.row_units(&[b'Z'; ROW_BOUND_MAX_BYTES]), Some(256_u64 * u64::from(u32::MAX - 1)));
    assert_eq!(big_rb.row_units(&[b'Z'; ROW_BOUND_MAX_BYTES + 1]), None);

    // All-unbounded fallback returns None.
    sp.table = Arc::new(base_table.clone_with_overrides(&[], &[]).with_test_max_x_advance([UNBOUNDED_ADVANCE; ASCII_COUNT]));
    assert!(AsciiRowBound::from_plan(sp).is_none());

    // Overflow and non-positive base/pair advances fail closed.
    let ok_fb = [1_000_i32; ASCII_COUNT];
    let bad_cases: &[(&[(u8, i32)], &[(u8, u8, i32)], &str)] = &[
        (&[(b'A', 0)], &[], "zero base"),
        (&[(b'A', -10)], &[], "negative base"),
        (&[(b'A', i32::MAX - 2)], &[(b'A', b'V', 5)], "i32 overflow"),
        (&[(b'A', 500)], &[(b'A', b'V', -500)], "zero pair sum"),
        (&[(b'A', 500)], &[(b'A', b'V', -600)], "negative pair sum"),
    ];
    for &(bases, pairs, msg) in bad_cases {
        sp.table = Arc::new(base_table.clone_with_overrides(bases, pairs).with_test_max_x_advance(ok_fb));
        assert!(AsciiRowBound::from_plan(sp).is_none(), "{msg} must fail closed");
    }
}

#[test]
fn margin_boundary_and_consecutive_miss_bailout() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let sample_lens = [1usize, 2, 17, 63, 128, 255, ROW_BOUND_MAX_BYTES];

    // Real Inter scales plus extreme px_scale boundaries.
    for scale in [1.0_f32, 1.25, 1.333, 2.0] {
        let ascii = unique_ascii(style, scale, false);
        let mut rb = AsciiRowBound::from_ascii(&ascii, Some(1e6)).expect("rb");
        let warm = AsciiPairCache::default();
        warm.add_scan_bytes(PAIR_TABLE_MIN_BYTES);
        for len in sample_lens {
            let pattern = "AV To W fi ";
            let row: String = pattern.chars().cycle().take(len).collect();
            let units = rb.row_units(row.as_bytes()).expect("units");
            let bound_px = (units as f64) * rb.px_scale();
            let first_ok = first_accepted_f32(bound_px);
            let mw = Some((first_ok * 1.03 + 2.0) * 1.25 + 16.0);
            assert!(!rb.try_skip(row.as_bytes(), first_ok.next_down(), mw), "scale={scale} len={len}: below threshold");
            assert!(rb.try_skip(row.as_bytes(), first_ok, mw), "scale={scale} len={len}: at threshold");
            let (_, w_direct) = ascii.one_line_with_pairs(&row, mw, 0.0, false, None).expect("direct");
            let (_, w_cached) = ascii.one_line_with_pairs(&row, mw, 0.0, false, Some(&warm)).expect("cached");
            assert_eq!(w_direct.to_bits(), w_cached.to_bits(), "scale={scale} len={len}: pair reader parity");
            assert!(w_direct < first_ok, "scale={scale} len={len}: actual {w_direct} >= {first_ok}");
        }
    }

    for px_scale in [ROW_BOUND_MIN_SCALE, ROW_BOUND_MAX_SCALE] {
        let mut synth = unique_ascii(style, 1.0, false);
        synth.shape_plan.as_mut().expect("plan").px_scale = px_scale;
        synth.kern = None;
        let mw_cap = Some(f32::MAX / 4.0);
        let mut rb = AsciiRowBound::from_ascii(&synth, mw_cap).expect("extreme rb");
        let warm = AsciiPairCache::default();
        warm.add_scan_bytes(PAIR_TABLE_MIN_BYTES);
        for len in [1usize, 63, ROW_BOUND_MAX_BYTES] {
            let row: String = "AV To W ".chars().cycle().take(len).collect();
            let units = rb.row_units(row.as_bytes()).expect("units");
            let bound_px = (units as f64) * rb.px_scale();
            let first_ok = first_accepted_f32(bound_px);
            let mw = Some((first_ok * 1.03 + 2.0) * 1.5 + 16.0);
            assert!(!rb.try_skip(row.as_bytes(), first_ok.next_down(), mw));
            assert!(rb.try_skip(row.as_bytes(), first_ok, mw));
            let (_, w_direct) = synth.one_line_with_pairs(&row, mw, 0.0, false, None).expect("direct");
            let (_, w_cached) = synth.one_line_with_pairs(&row, mw, 0.0, false, Some(&warm)).expect("cached");
            assert_eq!(w_direct.to_bits(), w_cached.to_bits());
            assert!(w_direct < first_ok, "px_scale={px_scale} len={len}: {w_direct} >= {first_ok}");
        }
    }

    // Unequal two maxima, invalid current_max, and !fits_one_line do not skip or burn misses.
    let inter = unique_ascii(style, 1.0, false);
    let mut slot_rb = AsciiRowBound::from_ascii(&inter, Some(1_000.0));
    reset_counters();
    for bad_widths in [
        [500.0_f32, 501.0],
        [500.0, 500.0_f32.next_up()],
        [0.0, 0.0],
        [-0.0, 0.0],
        [-10.0, -10.0],
        [f32::NAN, f32::NAN],
        [f32::INFINITY, f32::INFINITY],
    ] {
        assert!(!AsciiRowBound::try_skip_slot(&mut slot_rb, b"i", bad_widths, Some(1_000.0)));
    }
    let tight_mw = (500.0_f32 * 1.03 + 2.0).next_down();
    assert!(!AsciiRowBound::try_skip_slot(&mut slot_rb, b"i", [500.0, 500.0], Some(tight_mw)));
    assert_eq!((take_row_bound_hits(), take_row_bound_misses()), (0, 0));
    assert!(slot_rb.is_some());

    // 23 misses + 1 hit resets counter; 24 consecutive misses exhaust and clear slot.
    let rb = slot_rb.as_mut().expect("rb");
    for _ in 0..(ROW_BOUND_MAX_MISSES - 1) {
        assert!(!rb.try_skip(b"WWWWWWWWWW", 1.0, Some(1_000.0)));
        assert!(!rb.is_exhausted());
    }
    assert!(rb.try_skip(b"i", 500.0, Some(1_000.0)));
    assert!(!rb.is_exhausted());
    reset_counters();
    for _ in 0..(ROW_BOUND_MAX_MISSES - 1) {
        assert!(!AsciiRowBound::try_skip_slot(&mut slot_rb, b"WWWWWWWWWW", [1.0, 1.0], Some(1_000.0)));
        assert!(slot_rb.is_some());
    }
    assert!(!AsciiRowBound::try_skip_slot(&mut slot_rb, b"WWWWWWWWWW", [1.0, 1.0], Some(1_000.0)));
    assert!(slot_rb.is_none(), "24th consecutive miss must clear slot");
    assert_eq!(take_row_bound_misses(), usize::from(ROW_BOUND_MAX_MISSES));
    assert!(!AsciiRowBound::try_skip_slot(&mut slot_rb, b"i", [500.0, 500.0], Some(1_000.0)));
    assert_eq!((take_row_bound_hits(), take_row_bound_misses()), (0, 0));
}

#[test]
fn differential_parity_fresh_and_reused_scans_across_scales_and_readers() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let tab = NonZeroU8::new(4).expect("tab");
    let doc = mixed_varied_doc(17_000);
    assert!(doc.len() >= ROW_BOUND_MIN_SCAN_BYTES);
    let spec = TextInput { wrap_anywhere: true, ..editor_input(&doc, style) };

    for (scale, use_pairs, reuse_scan) in [
        (1.0_f32, true, false),
        (1.0, false, false),
        (1.25, true, true),
        (1.333, true, false),
        (1.333, true, true),
        (1.333, false, false),
        (2.0, true, false),
    ] {
        let ascii = unique_ascii(style, scale, true);
        let mw = Some(1_100.0 * scale);
        let fw = FixedWrapCfg::from_ascii(&ascii, style.family, scale, mw, tab, true);
        let label = format!("mixed@{scale}/pairs={use_pairs}/reuse={reuse_scan}");
        let (builds, hits, _) = run_keying_pair(&spec, &ascii, mw, fw, use_pairs, reuse_scan, &label);
        assert_eq!(builds, 1, "{label}: expected one table build");
        assert!(hits > 5_000, "{label}: expected most varied rows skipped, got {hits}");
    }

    // Equal-width document bails out after exactly 24 consecutive misses and preserves parity.
    let eq_doc = format!("{}\n", "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda").repeat(16_600);
    assert!(eq_doc.len() >= ROW_BOUND_MIN_SCAN_BYTES);
    let eq_spec = TextInput { wrap_anywhere: true, ..editor_input(&eq_doc, style) };
    let ascii = unique_ascii(style, 1.333, true);
    let mw = Some(1_100.0 * 1.333);
    let fw = FixedWrapCfg::from_ascii(&ascii, style.family, 1.333, mw, tab, true);
    let (builds, hits, misses) = run_keying_pair(&eq_spec, &ascii, mw, fw, true, false, "equal-width");
    assert_eq!(builds, 1);
    assert_eq!(hits, 0);
    assert_eq!(misses, usize::from(ROW_BOUND_MAX_MISSES));

    // Narrow max_width causing wrapped rows preserves exact 0-ULP parity and fixed_wrap flags.
    let tight_mw = Some(260.0 * 1.333);
    let tight_fw = FixedWrapCfg::from_ascii(&ascii, style.family, 1.333, tight_mw, tab, true);
    let _ = run_keying_pair(&spec, &ascii, tight_mw, tight_fw, true, false, "narrow-wrap");
}

#[test]
fn exclusion_guards_never_build_or_bypass() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let tab = NonZeroU8::new(4).expect("tab");
    let exact_1mib = varied_ascii_doc(16_384);
    assert_eq!(exact_1mib.len(), ROW_BOUND_MIN_SCAN_BYTES);
    let under_1mib = &exact_1mib[..ROW_BOUND_MIN_SCAN_BYTES - 1];
    assert_eq!(under_1mib.len(), ROW_BOUND_MIN_SCAN_BYTES - 1);

    let ascii = unique_ascii(style, 1.333, true);
    let mw = Some(1_100.0 * 1.333);
    let fw = FixedWrapCfg::from_ascii(&ascii, style.family, 1.333, mw, tab, true);

    // Exact 1 MiB activates; 1 MiB - 1 does not.
    let (b_ok, h_ok, _) = run_keying_pair(
        &TextInput { wrap_anywhere: true, ..editor_input(&exact_1mib, style) },
        &ascii,
        mw,
        fw,
        true,
        false,
        "exact-1mib",
    );
    assert!(b_ok == 1 && h_ok > 10_000, "exact 1 MiB must fire: builds={b_ok} hits={h_ok}");
    let (b_under, h_under, _) = run_keying_pair(
        &TextInput { wrap_anywhere: true, ..editor_input(under_1mib, style) },
        &ascii,
        mw,
        fw,
        true,
        false,
        "under-1mib",
    );
    assert_eq!((b_under, h_under), (0, 0), "< 1 MiB must not build");

    #[allow(clippy::too_many_arguments)]
    fn run_once(
        spec: &TextInput<'_>,
        spans: &[Span],
        a: &AsciiLine,
        width: Option<f32>,
        edit: bool,
        allow_bounded: bool,
        require_exact: bool,
        flow: Flow,
        forced: Option<Flow>,
        lookup: Option<WrapCacheLookup<'_>>,
    ) -> (usize, usize) {
        reset_counters();
        let (mut scan, mut found) = (None, Vec::new());
        let runs = Runs {
            ascii: a,
            max_width: width,
            edit,
            eager: (EAGER_START, EAGER_END),
            fixed_wrap: None,
            pairs: None,
            wrap_stage: None,
            wrap_lookup: lookup,
        };
        key_paragraphs_with_bounded(
            spec,
            spans,
            0x9897,
            true,
            0,
            spec.content.len(),
            flow,
            forced,
            Some(runs),
            allow_bounded,
            require_exact,
            &mut scan,
            &mut found,
        );
        (take_row_bound_builds(), take_row_bound_hits())
    }

    let base_spec = TextInput { wrap_anywhere: true, ..editor_input(&exact_1mib, style) };
    let redacted = TextInput { redacted: true, ..base_spec.clone() };
    let redacted_masked = TextInput { redacted: true, masked_display: true, ..base_spec.clone() };
    let by_line = TextInput { by_line: true, ..base_spec.clone() };
    let spec_spans = [Span::new(0, 4).italic()];
    let layout_spans = [Span::new(0, 4).bold()];
    let styled_spec = TextInput { spans: &spec_spans, ..base_spec.clone() };

    assert_eq!(run_once(&redacted, &[], &ascii, mw, true, true, false, Flow::Ltr, None, None), (0, 0), "redacted");
    assert_eq!(run_once(&redacted_masked, &[], &ascii, mw, true, true, false, Flow::Ltr, None, None), (0, 0), "redacted masked");
    assert_eq!(run_once(&by_line, &[], &ascii, mw, true, true, false, Flow::Ltr, None, None), (0, 0), "by_line");
    assert_eq!(run_once(&base_spec, &layout_spans, &ascii, mw, true, true, false, Flow::Ltr, None, None), (0, 0), "layout_spans");
    assert_eq!(run_once(&styled_spec, &[], &ascii, mw, true, true, false, Flow::Ltr, None, None), (0, 0), "spec.spans");
    assert_eq!(run_once(&base_spec, &[], &ascii, mw, true, true, true, Flow::Ltr, None, None), (0, 0), "require_exact_width");
    assert_eq!(run_once(&base_spec, &[], &ascii, mw, true, false, false, Flow::Ltr, None, None), (0, 0), "!allow_bounded");
    assert_eq!(run_once(&base_spec, &[], &ascii, mw, false, true, false, Flow::Ltr, None, None), (0, 0), "!edit");
    assert_eq!(run_once(&base_spec, &[], &ascii, None, true, true, false, Flow::Ltr, None, None), (0, 0), "max_width=None");
    assert_eq!(run_once(&base_spec, &[], &ascii, Some(0.0), true, true, false, Flow::Ltr, None, None), (0, 0), "max_width=0");

    // Non-zero letter/word spacing excluded.
    let mut spaced = unique_ascii(style, 1.333, true);
    spaced.shape_plan.as_mut().expect("plan").letter_spacing = 0.5;
    spaced.has_letter_spacing = true;
    assert_eq!(run_once(&base_spec, &[], &spaced, mw, true, true, false, Flow::Ltr, None, None), (0, 0), "letter_spacing");
    spaced.shape_plan.as_mut().expect("plan").letter_spacing = 0.0;
    spaced.has_letter_spacing = false;
    spaced.shape_plan.as_mut().expect("plan").word_spacing = 1.0;
    assert_eq!(run_once(&base_spec, &[], &spaced, mw, true, true, false, Flow::Ltr, None, None), (0, 0), "word_spacing");

    // RTL flow never hits.
    let (_, rtl_hits) = run_once(&base_spec, &[], &ascii, mw, true, true, false, Flow::Rtl, Some(Flow::Rtl), None);
    assert_eq!(rtl_hits, 0, "RTL must never skip");

    // Wrap lookup path excluded.
    let mut ts = local_text_system();
    let seed_doc = "alpha beta gamma delta epsilon zeta eta theta iota kappa\n".repeat(64);
    let seed_pl = unwrap_pl(ts.layout_text_owned(&editor_input(&seed_doc, style), true, 1.0, Some(760.0), Alignment::Start, None));
    let wc_rc = seed_pl.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("wrap cache");
    let wc = wc_rc.borrow();
    let mut cursor = WrapCacheCursor::default();
    let lookup = WrapCacheLookup::new(&wc, &mut cursor, 0, 0);
    assert_eq!(run_once(&base_spec, &[], &ascii, mw, true, true, false, Flow::Ltr, None, Some(lookup)), (0, 0), "wrap_lookup");

    // Rows that need wrap-group recording (`!wrap_anywhere` + `BreakGroupPlan` + `WrapStage`)
    // must never be bypassed even when `group_first_ok` is disabled by mismatched `fw.max_width`.
    let ascii_1x = unique_ascii(style, 1.0, false);
    let fw_mismatch = FixedWrapCfg::from_ascii(&ascii_1x, style.family, 1.0, Some(1_200.0), tab, false).expect("fw");
    assert!(BreakGroupPlan::from_ascii_cfg(&ascii_1x, fw_mismatch).is_some());
    assert!(exact_1mib.lines().all(|l| l.len() >= GROUP_MIN_BYTES));
    let group_spec = editor_input(&exact_1mib, style);
    let mut stage = WrapStage::with_max_bytes(64 * 1024 * 1024);
    let (mut scan, mut found) = (None, Vec::new());
    reset_counters();
    let runs = Runs {
        ascii: &ascii_1x,
        max_width: Some(1_100.0),
        edit: true,
        eager: (EAGER_START, EAGER_END),
        fixed_wrap: Some(fw_mismatch),
        pairs: None,
        wrap_stage: Some(&mut stage),
        wrap_lookup: None,
    };
    key_paragraphs(&group_spec, &[], 0x9897, true, 0, exact_1mib.len(), Flow::Ltr, None, Some(runs), &mut scan, &mut found);
    assert!(stage.can_stage_groups(), "64 MiB stage budget should remain available");
    assert!(!stage.is_empty(), "wrap groups must still be recorded");
    assert_eq!(take_group_first_hits(), 0, "mismatched fw.max_width disables group_first");
    assert_eq!(take_row_bound_hits(), 0, "rows needing wrap groups must never be bypassed");
}