//! Regression tests for proportional `wrap_anywhere` break-group caching, lazy wide opening,
//! `w_lo` lower-bound safety, and overwide-word emergency-break fallback (`#9674`).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::num::NonZeroU8;
use std::rc::Rc;
use std::time::Duration;

use super::super::super::*;
use super::super::{AsciiLine, FixedWrapCfg, take_unit_pair_table_builds};
use super::{
    BreakGroupPlan, FIXED_WRAP_CACHE_MAX_BYTES, FixedWrapCache, GROUP_MIN_BYTES, MonoCellSums,
    WrapCacheStamp, encode_break_groups, measure_break_groups, take_wrap_cache_group_hits,
    take_wrap_cache_row_misses, take_wrap_cache_run_digest_hits, take_wrap_cache_run_rehashes,
};

const INTER: &[u8] = include_bytes!("../../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../../rune/assets/IBMPlexMono-Regular.ttf");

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

fn unwrap_pl(tl: TextLayout) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(p) => p,
        _ => panic!("expected ParagraphLayout"),
    }
}

fn wc_of(pl: &ParagraphLayout) -> Rc<RefCell<FixedWrapCache>> {
    Rc::clone(
        pl.lazy
            .as_deref()
            .and_then(|l| l.wrap_cache.as_ref())
            .expect("wrap_cache"),
    )
}

fn build_doc(count: usize, make_line: impl Fn(usize) -> String) -> String {
    let mut doc = String::new();
    for i in 0..count {
        if i > 0 {
            doc.push('\n');
        }
        doc.push_str(&make_line(i));
    }
    doc
}

fn row_48(i: usize) -> String {
    let mut s = format!("row {i:05} amber lantern orchard quiet harbor maple ridge");
    s.truncate(GROUP_MIN_BYTES);
    assert_eq!(s.len(), GROUP_MIN_BYTES);
    s
}

fn drain_clone(pl: &Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let mut out = Rc::clone(pl);
    if out.waiting() {
        assert!(
            ts.fill_paragraphs_in_place(
                &mut out,
                Duration::MAX,
                (0.0, f32::INFINITY),
                f32::INFINITY
            )
            .is_some()
        );
        assert!(!out.waiting(), "drain must settle every waiting paragraph");
    }
    out
}

fn assert_layout_bits_eq(got: &ParagraphLayout, want: &ParagraphLayout, label: &str) {
    assert_eq!(
        got.height.to_bits(),
        want.height.to_bits(),
        "{label}: height ({} vs {})",
        got.height,
        want.height
    );
    assert_eq!(
        got.width.to_bits(),
        want.width.to_bits(),
        "{label}: width ({} vs {})",
        got.width,
        want.width
    );
    assert_eq!(
        got.total_visual_lines(),
        want.total_visual_lines(),
        "{label}: visual lines"
    );
    assert_eq!(
        got.paragraphs.len(),
        want.paragraphs.len(),
        "{label}: paragraph count"
    );
    for (idx, (g, w)) in got
        .resolved_paragraphs()
        .zip(want.resolved_paragraphs())
        .enumerate()
    {
        assert_eq!(
            (
                g.start,
                g.end,
                g.lines,
                g.key,
                g.flow(),
                g.is_shaped(),
                g.is_run(),
                g.is_fixed_wrap(),
                g.height.to_bits(),
                g.widths[0].to_bits(),
                g.widths[1].to_bits(),
            ),
            (
                w.start,
                w.end,
                w.lines,
                w.key,
                w.flow(),
                w.is_shaped(),
                w.is_run(),
                w.is_fixed_wrap(),
                w.height.to_bits(),
                w.widths[0].to_bits(),
                w.widths[1].to_bits(),
            ),
            "{label}: paragraph {idx} mismatch",
        );
    }
}

#[test]
fn wrap_anywhere_keeps_wide_open_lazy_hits_groups_across_word_breaks_and_falls_back_when_overwide()
{
    let deferred = 128usize;
    let doc = build_doc(EAGER_START + deferred + EAGER_END, row_48);
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let spec = editor_input(&doc, style, true);

    for scale in [1.0_f32, 1.5_f32] {
        let mut ts = local_text_system();
        let mut cold_ts = local_text_system();

        // 1. Wide opening at 760 stays lazy (no wrap-cache rows or groups built on 1-line open).
        let _ = take_unit_pair_table_builds();
        let pl0 = unwrap_pl(ts.layout_text_owned(
            &spec,
            true,
            scale,
            Some(760.0 * scale),
            Alignment::Start,
            None,
        ));
        assert!(pl0.paragraphs.iter().all(|p| !p.is_fixed_wrap()));
        assert!(
            pl0.lazy
                .as_deref()
                .and_then(|l| l.wrap_cache.as_ref())
                .is_none_or(|wc| wc.borrow().row_count() == 0),
            "scale={scale}: wide wrap_anywhere open must stay lazy"
        );
        assert_eq!(take_unit_pair_table_builds(), 0);

        // 2. First wrap (760 -> 240) populates compact break groups for all 128 deferred 48B rows.
        let pl1 = unwrap_pl(ts.layout_text_owned(
            &spec,
            true,
            scale,
            Some(240.0 * scale),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl0)),
        ));
        assert!(
            pl1.paragraphs
                .iter()
                .any(|p| !p.is_shaped() && p.is_run() && p.is_fixed_wrap())
        );
        assert_eq!(wc_of(&pl1).borrow().row_count(), deferred);
        assert!(wc_of(&pl1).borrow().row_has_groups_at(0));
        let cold_240 = unwrap_pl(cold_ts.layout_text(
            &spec,
            true,
            scale,
            Some(240.0 * scale),
            Alignment::Start,
            None,
        ));
        assert_layout_bits_eq(&pl1, &cold_240, &format!("s={scale}-240"));

        // 3. Subsequent narrow across word breaks (240 -> 128) changes visual line count so
        //    `flush_subrun` exercises the run-digest hit path instead of direct key reuse, and
        //    answers all 128 misses via groups while keeping a held snapshot untouched.
        let snap = Rc::clone(&pl1);
        let snap_h = snap.height.to_bits();
        let snap_lines = snap.total_visual_lines();
        let _ = (
            layout::take_rebreak_run_rescans(),
            take_wrap_cache_row_misses(),
            take_wrap_cache_group_hits(),
            take_wrap_cache_run_digest_hits(),
            take_wrap_cache_run_rehashes(),
        );
        let pl2 = unwrap_pl(ts.layout_text_owned(
            &spec,
            true,
            scale,
            Some(128.0 * scale),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl1)),
        ));
        assert_eq!(
            (
                layout::take_rebreak_run_rescans(),
                take_wrap_cache_run_rehashes(),
                take_wrap_cache_run_digest_hits(),
            ),
            (0, 0, 1),
            "s={scale}: 240->128 must avoid rescans and rehashes"
        );
        assert_eq!(
            (take_wrap_cache_row_misses(), take_wrap_cache_group_hits()),
            (deferred, deferred),
            "s={scale}: 240->128 must answer every interval miss via break groups"
        );
        assert_eq!(
            (snap.height.to_bits(), snap.total_visual_lines()),
            (snap_h, snap_lines)
        );
        let cold_128 = unwrap_pl(cold_ts.layout_text(
            &spec,
            true,
            scale,
            Some(128.0 * scale),
            Alignment::Start,
            None,
        ));
        assert_layout_bits_eq(&pl2, &cold_128, &format!("s={scale}-128"));
        assert_layout_bits_eq(
            &drain_clone(&pl2),
            &drain_clone(&cold_128),
            &format!("s={scale}-128-drain"),
        );

        // 4. Narrowing to 46 matches cold; narrowing to 30 (below widest word) falls back cleanly
        //    with 0 group hits while keeping cached groups for subsequent widening.
        let pl_46 = unwrap_pl(ts.layout_text_owned(
            &spec,
            true,
            scale,
            Some(46.0 * scale),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl2)),
        ));
        let cold_46 = unwrap_pl(cold_ts.layout_text(
            &spec,
            true,
            scale,
            Some(46.0 * scale),
            Alignment::Start,
            None,
        ));
        assert_layout_bits_eq(&pl_46, &cold_46, &format!("s={scale}-46"));

        let _ = (
            layout::take_rebreak_run_rescans(),
            take_wrap_cache_group_hits(),
        );
        let pl3 = unwrap_pl(ts.layout_text_owned(
            &spec,
            true,
            scale,
            Some(30.0 * scale),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl_46)),
        ));
        assert_eq!(layout::take_rebreak_run_rescans(), 0);
        assert_eq!(
            take_wrap_cache_group_hits(),
            0,
            "s={scale}: overwide words at 30px must fail closed to byte measurement"
        );
        assert!(wc_of(&pl3).borrow().row_has_groups_at(0));
        let cold_30 = unwrap_pl(cold_ts.layout_text(
            &spec,
            true,
            scale,
            Some(30.0 * scale),
            Alignment::Start,
            None,
        ));
        assert_layout_bits_eq(&pl3, &cold_30, &format!("s={scale}-30"));
        assert_layout_bits_eq(
            &drain_clone(&pl3),
            &drain_clone(&cold_30),
            &format!("s={scale}-30-drain"),
        );

        // 5. Widening back to 200 and 760 reuses retained break groups with 0 rescans.
        ts.last_paragraphs = None;
        ts.paragraphs.clear();
        let _ = (
            layout::take_rebreak_run_rescans(),
            take_wrap_cache_row_misses(),
            take_wrap_cache_group_hits(),
        );
        let pl4 = unwrap_pl(ts.layout_text_owned(
            &spec,
            true,
            scale,
            Some(200.0 * scale),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl3)),
        ));
        assert_eq!(layout::take_rebreak_run_rescans(), 0);
        assert_eq!(
            (take_wrap_cache_row_misses(), take_wrap_cache_group_hits()),
            (deferred, deferred)
        );
        let cold_200 = unwrap_pl(cold_ts.layout_text(
            &spec,
            true,
            scale,
            Some(200.0 * scale),
            Alignment::Start,
            None,
        ));
        assert_layout_bits_eq(&pl4, &cold_200, &format!("s={scale}-200"));

        ts.last_paragraphs = None;
        ts.paragraphs.clear();
        let _ = (
            layout::take_rebreak_run_rescans(),
            take_wrap_cache_group_hits(),
        );
        let pl5 = unwrap_pl(ts.layout_text_owned(
            &spec,
            true,
            scale,
            Some(760.0 * scale),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl4)),
        ));
        assert_eq!(layout::take_rebreak_run_rescans(), 0);
        assert_eq!(take_wrap_cache_group_hits(), deferred);
        assert!(pl5.paragraphs.iter().all(|p| !p.is_fixed_wrap()));
        let cold_760 = unwrap_pl(cold_ts.layout_text(
            &spec,
            true,
            scale,
            Some(760.0 * scale),
            Alignment::Start,
            None,
        ));
        assert_layout_bits_eq(&pl5, &cold_760, &format!("s={scale}-760"));
        assert!(wc_of(&pl5).borrow().gauge_bytes() <= FIXED_WRAP_CACHE_MAX_BYTES);
    }

    // 47-byte rows stay below GROUP_MIN_BYTES and do not store break groups.
    let doc_47 = build_doc(EAGER_START + 32 + EAGER_END, |i| {
        let mut s = row_48(i);
        s.truncate(GROUP_MIN_BYTES - 1);
        s
    });
    let mut ts_47 = local_text_system();
    let pl_47 = unwrap_pl(ts_47.layout_text_owned(
        &editor_input(&doc_47, style, true),
        true,
        1.0,
        Some(180.0),
        Alignment::Start,
        None,
    ));
    assert!(
        pl_47
            .lazy
            .as_deref()
            .and_then(|l| l.wrap_cache.as_ref())
            .is_none_or(|wc| wc.borrow().row_count() == 0 || !wc.borrow().row_has_groups_at(0))
    );
}

#[test]
fn wrap_anywhere_break_groups_match_uncached_0_ulp_and_enforce_word_width_w_lo() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let mono = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let tab = NonZeroU8::new(4).unwrap();

    // Monospace wrap_anywhere stays None; proportional wrap_anywhere produces a distinct plan/stamp
    // and rejects mismatched plan/cfg wrap_anywhere in encode_break_groups.
    let a_mono: Rc<AsciiLine> = ts.ascii_line_with(mono, 1.0, true, &[]).unwrap();
    let fw_mono =
        FixedWrapCfg::from_ascii(&a_mono, mono.family, 1.0, Some(300.0), tab, true).unwrap();
    assert!(BreakGroupPlan::from_ascii_cfg(&a_mono, fw_mono).is_none());

    let a_no = ts.ascii_line_with(style, 1.0, false, &[]).unwrap();
    let a_wa = ts.ascii_line_with(style, 1.0, true, &[]).unwrap();
    let fw_no =
        FixedWrapCfg::from_ascii(&a_no, style.family, 1.0, Some(300.0), tab, false).unwrap();
    let fw_wa = FixedWrapCfg::from_ascii(&a_wa, style.family, 1.0, Some(300.0), tab, true).unwrap();
    let plan_no = BreakGroupPlan::from_ascii_cfg(&a_no, fw_no).unwrap();
    let plan_wa = BreakGroupPlan::from_ascii_cfg(&a_wa, fw_wa).unwrap();
    assert_ne!(
        WrapCacheStamp::from_ascii_cfg(100, 1, 1, 0, &a_no, fw_no),
        WrapCacheStamp::from_ascii_cfg(100, 1, 1, 0, &a_wa, fw_wa)
    );
    let r48 = row_48(0);
    let mut buf = Vec::new();
    assert!(!encode_break_groups(
        plan_no,
        fw_wa,
        &a_wa,
        r48.as_bytes(),
        Flow::Ltr,
        false,
        false,
        None,
        &mut buf
    ));
    assert!(!encode_break_groups(
        plan_wa,
        fw_no,
        &a_no,
        r48.as_bytes(),
        Flow::Ltr,
        false,
        false,
        None,
        &mut buf
    ));

    let all_spaces = " ".repeat(GROUP_MIN_BYTES + 2);
    let single_word = "a".repeat(GROUP_MIN_BYTES);
    let lines = [
        r48.as_str(),
        "    four leading spaces alpha beta gamma delta epsilon zeta eta",
        "alpha   beta     gamma delta epsilon zeta eta theta iota kappa",
        "trailing spaces alpha beta gamma delta epsilon zeta eta     ",
        all_spaces.as_str(),
        single_word.as_str(),
        "foo-bar-baz red-green blue-yellow alpha.beta, gamma:delta; end!",
        "AV To Wa Ta Yo We LT P. F, amber lantern orchard quiet harbor!",
    ];
    let widths = [
        16.0_f32, 24.0, 32.0, 46.0, 64.0, 96.0, 128.0, 180.0, 240.0, 320.0, 512.0, 760.0,
    ];
    let mut mono_sums = MonoCellSums::default();

    for line in lines {
        assert!(
            encode_break_groups(
                plan_wa,
                fw_wa,
                &a_wa,
                line.as_bytes(),
                Flow::Ltr,
                false,
                false,
                None,
                &mut buf
            ),
            "encode {line:?}"
        );
        for mw in widths {
            if let Some(got) = measure_break_groups(plan_wa, &buf, mw, a_wa.height, &mut mono_sums)
            {
                let fw_w = FixedWrapCfg::from_ascii(&a_wa, style.family, 1.0, Some(mw), tab, true)
                    .unwrap();
                let want = fw_w.measure_line(&a_wa, line, false).unwrap();
                assert_eq!(got.lines, want.lines, "mw={mw} line={line:?}");
                assert_eq!(
                    got.height.to_bits(),
                    want.height.to_bits(),
                    "mw={mw} line={line:?}"
                );
                assert_eq!(
                    got.widths[0].to_bits(),
                    want.widths[0].to_bits(),
                    "mw={mw} line={line:?}"
                );
                assert_eq!(
                    got.widths[1].to_bits(),
                    want.widths[1].to_bits(),
                    "mw={mw} line={line:?}"
                );
                if got.w_lo <= got.w_hi {
                    assert!(
                        got.w_lo <= mw && mw < got.w_hi,
                        "mw={mw} not in [{}, {})",
                        got.w_lo,
                        got.w_hi
                    );
                    for probe in [
                        got.w_lo.is_finite().then_some(got.w_lo),
                        got.w_hi.is_finite().then(|| got.w_hi.next_down()),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if probe > 0.0 {
                            let fw_p = FixedWrapCfg::from_ascii(
                                &a_wa,
                                style.family,
                                1.0,
                                Some(probe),
                                tab,
                                true,
                            )
                            .unwrap();
                            let mp = fw_p.measure_line(&a_wa, line, false).unwrap();
                            assert_eq!(mp.lines, got.lines, "probe={probe} line={line:?}");
                            assert_eq!(
                                mp.widths[0].to_bits(),
                                got.widths[0].to_bits(),
                                "probe={probe} line={line:?}"
                            );
                            assert_eq!(
                                mp.widths[1].to_bits(),
                                got.widths[1].to_bits(),
                                "probe={probe} line={line:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    // 1 ULP below a single unbreakable word's width must return None (so cached w_lo cannot hide an emergency break).
    assert!(encode_break_groups(
        plan_wa,
        fw_wa,
        &a_wa,
        single_word.as_bytes(),
        Flow::Ltr,
        false,
        false,
        None,
        &mut buf
    ));
    let wide = measure_break_groups(plan_wa, &buf, 760.0, a_wa.height, &mut mono_sums).unwrap();
    assert_eq!(wide.lines, 1);
    assert_eq!(wide.w_lo.to_bits(), wide.widths[0].to_bits());
    assert!(
        measure_break_groups(
            plan_wa,
            &buf,
            wide.w_lo.next_down(),
            a_wa.height,
            &mut mono_sums
        )
        .is_none()
    );
    assert!(measure_break_groups(plan_wa, &buf, 100.0, a_wa.height, &mut mono_sums).is_none());
}
