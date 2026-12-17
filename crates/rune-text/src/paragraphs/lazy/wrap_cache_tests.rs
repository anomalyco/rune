//! Deterministic 0-ULP boundary, drag-skip, fractional-scale, fail-closed, eviction/split/splice,
//! RTL-bailout, and memory-accounting tests for `FixedWrapCache` (`Part of #7351`).

#![forbid(unsafe_code)]

use std::num::NonZeroU8;
use std::ops::ControlFlow;
use std::rc::Rc;
use std::time::Duration;

use crate::layout::cache::{CACHES_GAUGE, Entry};

use super::super::*;
use super::{
    FixedWrapCache, FixedWrapCfg, FixedWrapMetrics, WrapCacheCursor, WrapCacheStamp, WrapStage,
    take_wrap_cache_row_hits,
    take_wrap_cache_row_misses, take_wrap_cache_run_digest_hits, take_wrap_cache_run_rehashes,
    try_rebreak_fixed_wrap_run,
};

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

fn build_doc(count: usize, sep: &str, make_line: impl Fn(usize) -> String) -> String {
    let mut doc = String::new();
    for i in 0..count {
        if i > 0 {
            doc.push_str(sep);
        }
        doc.push_str(&make_line(i));
    }
    doc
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

fn collect_visual_lines(cfg: FixedWrapCfg, ascii: &AsciiLine, line: &str, has_tab: bool) -> Vec<(usize, usize, u32, u32, bool)> {
    let mut out = Vec::new();
    if let ControlFlow::Continue(()) = cfg.for_each_visual_line(ascii, line.as_bytes(), has_tab, None, |vl| {
        out.push((vl.start, vl.end, vl.advance.to_bits(), vl.hanging.to_bits(), vl.soft_wrap_end));
        ControlFlow::<()>::Continue(())
    }) {}
    out
}

#[test]
fn ulp_boundary_sweep_matches_fresh_measure_and_visual_lines() {
    let mut ts = local_text_system();
    let styles = [
        ("inter", TextStyle::new(14.0, 400.0).lh(20.0), false),
        ("mono", TextStyle::new(13.0, 400.0).mono().lh(18.0), true),
    ];
    let common_lines = [
        "AV To Wa amber lantern orchard quiet harbor copper meadow",
        "alpha   beta     gamma delta epsilon",
        "    indented line with several short words here",
        "trailing spaces   ",
        "   ",
        "supercalifragilisticexpialidocious",
        "supercalifragilisticexpialidocious tail word",
        "foo-bar-baz qux/quux, alpha.beta; gamma:delta",
        "a b c d e f g h i j k l m n o p",
    ];
    let mono_lines = [
        "\talpha\t\tbeta\tgamma delta epsilon",
        "ab\tcd\tef gh ij kl mn op qr st",
        "one\ttwo   ",
    ];
    let tab = NonZeroU8::new(4).unwrap();
    let widths = [24.0_f32, 48.0, 72.0, 96.0, 128.0, 180.0, 240.0, 360.0];
    let (mut prop_probes, mut mono_probes) = (0usize, 0usize);

    for (name, style, is_mono) in styles {
        for scale in [1.0_f32, 1.333] {
            for wrap_anywhere in [false, true] {
                let ascii = ts.ascii_line_with(style, scale, wrap_anywhere, &[]).expect("ascii");
                assert!(ascii.all_positive, "{name}: expected all_positive");
                let extra: &[&str] = if is_mono { &mono_lines } else { &[] };
                for &line in common_lines.iter().chain(extra.iter()) {
                    for &w in &widths {
                        let cfg = FixedWrapCfg::from_ascii(&ascii, style.family, scale, Some(w), tab, wrap_anywhere)
                            .expect("fw cfg");
                        let Some(m) = cfg.measure_line(&ascii, line, false) else {
                            assert!(!is_mono, "mono line must measure: {line:?}");
                            continue;
                        };
                        if !m.w_lo.is_finite() {
                            assert_eq!(m.w_lo, f32::INFINITY);
                            assert_eq!(m.w_hi, 0.0);
                            continue;
                        }
                        assert!(m.w_lo <= w && w < m.w_hi, "{name} s={scale} wa={wrap_anywhere} w={w} line={line:?}: [{}, {})", m.w_lo, m.w_hi);
                        let base_vl = collect_visual_lines(cfg, &ascii, line, m.has_tab);
                        let mut probes = vec![m.w_lo, m.w_lo.next_up(), w.next_down(), w, w.next_up()];
                        if m.w_hi.is_finite() {
                            probes.push(m.w_hi.next_down());
                            probes.push(m.w_lo + (m.w_hi - m.w_lo) * 0.5);
                        } else {
                            probes.push(w * 2.0 + 128.0);
                        }
                        for p in probes {
                            if !(p.is_finite() && p > 0.0 && p >= m.w_lo && p < m.w_hi) {
                                continue;
                            }
                            let cfg_p = FixedWrapCfg::from_ascii(&ascii, style.family, scale, Some(p), tab, wrap_anywhere).unwrap();
                            let mp = cfg_p.measure_line(&ascii, line, false).expect("probe measure");
                            assert_eq!(mp.lines, m.lines, "{name} s={scale} wa={wrap_anywhere} w={w} p={p} line={line:?}");
                            assert_eq!(mp.widths[0].to_bits(), m.widths[0].to_bits(), "{name} width p={p} line={line:?}");
                            assert_eq!(mp.widths[1].to_bits(), m.widths[1].to_bits(), "{name} full_width p={p} line={line:?}");
                            assert_eq!(mp.height.to_bits(), m.height.to_bits(), "{name} height p={p} line={line:?}");
                            assert_eq!(collect_visual_lines(cfg_p, &ascii, line, mp.has_tab), base_vl, "{name} vl p={p} line={line:?}");
                            if is_mono { mono_probes += 1; } else { prop_probes += 1; }
                        }
                    }
                }
            }
        }
    }
    assert!(prop_probes > 200 && mono_probes > 200, "expected substantial probe coverage (prop={prop_probes}, mono={mono_probes})");

    // Overhanging trailing whitespace must fail closed with empty interval (INFINITY, 0.0).
    let mono = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let ascii = ts.ascii_line_with(mono, 1.0, false, &[]).expect("mono ascii");
    let cell = ascii.advance[(b'h' - 0x20) as usize];
    let overhang_w = cell * 6.5;
    let cfg = FixedWrapCfg::from_ascii(&ascii, mono.family, 1.0, Some(overhang_w), tab, false).unwrap();
    let m = cfg.measure_line(&ascii, "hello   ", false).unwrap();
    assert_eq!((m.w_lo, m.w_hi), (f32::INFINITY, 0.0), "overhanging trailing ws must fail closed");

    // Pre-lines digest continuation matches `run_key_words` to 0 bits.
    let sample = "alpha beta\ngamma delta\nepsilon zeta";
    for flow in [Flow::Ltr, Flow::Rtl] {
        let (k1, pre) = keying::run_key_with_digest(sample, 12, 12 + sample.len(), 0x1234_5678, flow, 3, &[], true);
        let pre = pre.expect("span-free digest");
        assert_eq!(k1, keying::finish_plain_run_key(pre, 3));
        for n in [1u32, 2, 7, 512, 4096] {
            assert_eq!(
                keying::finish_plain_run_key(pre, n),
                keying::run_key_words(sample, 12, 12 + sample.len(), 0x1234_5678, flow, n, &[], true),
            );
        }
    }
}

#[test]
fn small_width_drag_skips_94_percent_with_zero_rescans_and_rehashes() {
    let total_rows = EAGER_START + RUN_LINES + EAGER_END;
    let doc = build_doc(total_rows, "\n", |i| {
        let pad = "a".repeat((i % 19) + 1);
        let tail = "word ".repeat((i % 5) + 4);
        format!("{pad} row {i:04} AV To alpha beta gamma delta epsilon zeta eta theta iota {tail}end")
    });
    for (name, style) in [
        ("inter", TextStyle::new(14.0, 400.0).lh(20.0)),
        ("mono", TextStyle::new(13.0, 400.0).mono().lh(18.0)),
    ] {
        let spec = editor_input(&doc, style);
        let mut ts = local_text_system();
        let mut pl = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(320.0), Alignment::Start, None));
        assert!(pl.waiting(), "{name}: expected waiting layout");
        assert!(pl.lazy.as_deref().is_some_and(|l| l.wrap_cache.is_some()), "{name}: expected wrap_cache");
        assert_eq!(
            pl.paragraphs.iter().filter(|p| !p.is_shaped() && p.is_run() && p.is_fixed_wrap()).count(),
            1,
            "{name}: expected single 512-row fixed_wrap run",
        );

        let (mut total_hits, mut total_misses, mut total_digests) = (0usize, 0usize, 0usize);
        let steps = 40usize;
        for step in 1..=steps {
            let w = 320.0 - (step as f32) * 0.5;
            let _ = (
                layout::take_rebreak_run_rescans(),
                take_wrap_cache_row_hits(),
                take_wrap_cache_row_misses(),
                take_wrap_cache_run_digest_hits(),
                take_wrap_cache_run_rehashes(),
            );
            pl = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(w), Alignment::Start, Some(TextLayout::Paragraphs(pl))));
            assert_eq!(layout::take_rebreak_run_rescans(), 0, "{name} step {step}: 0 rescans");
            assert_eq!(take_wrap_cache_run_rehashes(), 0, "{name} step {step}: 0 run-key rehashes");
            total_hits += take_wrap_cache_row_hits();
            total_misses += take_wrap_cache_row_misses();
            total_digests += take_wrap_cache_run_digest_hits();
            if step == 20 || step == steps {
                let mut cold_ts = local_text_system();
                let cold = unwrap_pl(cold_ts.layout_text(&spec, true, 1.0, Some(w), Alignment::Start, None));
                assert_layout_bits_eq(&pl, &cold, &format!("{name}-step-{step}"));
            }
        }
        let total = total_hits + total_misses;
        assert_eq!(total, steps * RUN_LINES, "{name}: every row accounted for");
        assert!(total_misses > 0, "{name}: expected some rows to cross break boundaries");
        assert!(total_digests > 0, "{name}: expected run-key digest hits on line-count changes");
        assert!(
            total_hits * 100 >= 94 * total,
            "{name}: skip rate {:.2}% below 94% (hits={total_hits}, misses={total_misses})",
            (total_hits as f64) * 100.0 / (total as f64),
        );
    }
}

#[test]
fn fractional_scales_alignments_and_widening_subrun_splits_match_cold() {
    let count = EAGER_START + 132 + EAGER_END;
    for (sep_name, sep) in [("lf", "\n"), ("crlf", "\r\n")] {
        let doc = build_doc(count, sep, |i| {
            if i % 2 == 0 {
                format!("med {i:03} alpha beta gamma delta")
            } else {
                format!("long {i:03} AV To alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi")
            }
        });
        let style = TextStyle::new(14.0, 400.0).lh(19.3);
        let spec = editor_input(&doc, style);
        for scale in [1.0_f32, 1.333, 1.75] {
            if sep == "\r\n" && scale == 1.75 {
                continue;
            }
            let mut ts = local_text_system();
            let pl_narrow = unwrap_pl(ts.layout_text_owned(&spec, true, scale, Some(150.0 * scale), Alignment::Start, None));
            assert!(pl_narrow.waiting());
            let _ = (layout::take_rebreak_run_rescans(), take_wrap_cache_row_hits(), take_wrap_cache_row_misses());
            let pl_wide = unwrap_pl(ts.layout_text_owned(&spec, true, scale, Some(380.0 * scale), Alignment::Start, Some(TextLayout::Paragraphs(pl_narrow))));
            assert_eq!(layout::take_rebreak_run_rescans(), 0, "{sep_name} s={scale}: fractional scale must rebreak with 0 rescans");
            assert!(take_wrap_cache_row_hits() + take_wrap_cache_row_misses() > 0);
            let run_count = pl_wide.paragraphs.iter().filter(|p| !p.is_shaped() && p.is_run()).count();
            assert!(run_count >= 10, "{sep_name} s={scale}: widening must split alternating wrapped/unwrapped subruns (got {run_count})");

            let mut cold_ts = local_text_system();
            let cold_wide = unwrap_pl(cold_ts.layout_text(&spec, true, scale, Some(380.0 * scale), Alignment::Start, None));
            assert_layout_bits_eq(&pl_wide, &cold_wide, &format!("{sep_name}-s{scale}-wide"));

            let mut cur = pl_wide;
            for align in [Alignment::Center, Alignment::End] {
                cur = unwrap_pl(ts.layout_text_owned(&spec, true, scale, Some(379.5 * scale), align, Some(TextLayout::Paragraphs(cur))));
                let cold_a = unwrap_pl(cold_ts.layout_text(&spec, true, scale, Some(379.5 * scale), align, None));
                assert_layout_bits_eq(&cur, &cold_a, &format!("{sep_name}-s{scale}-{align:?}"));
            }
            if sep == "\n" && scale == 1.333 {
                let drained = drain_clone(&cur);
                let cold_dr = drain_clone(&unwrap_pl(cold_ts.layout_text(&spec, true, scale, Some(379.5 * scale), Alignment::End, None)));
                assert_eq!(drained.height.to_bits(), cold_dr.height.to_bits());
                assert_eq!(drained.total_visual_lines(), cold_dr.total_visual_lines());
            }
        }
    }
}

#[test]
fn tracked_mono_tabs_and_negative_tracking_fail_closed() {
    let mut ts = local_text_system();
    let tracked_mono = TextStyle::new(13.0, 400.0).mono().lh(18.0).tracking(0.5);
    let ascii_tm = ts.ascii_line_with(tracked_mono, 1.0, false, &[]).expect("tracked mono");
    assert!(ascii_tm.has_letter_spacing);
    let cfg_tab4 = FixedWrapCfg::from_ascii(&ascii_tm, tracked_mono.family, 1.0, Some(160.0), NonZeroU8::new(4).unwrap(), false).expect("cfg tab4");
    assert!(cfg_tab4.measure_line(&ascii_tm, "\talpha\tbeta", false).is_none(), "tracked mono tab_columns > 1 must reject tabs");
    assert!(cfg_tab4.measure_line(&ascii_tm, "alpha beta gamma", false).is_some(), "tab-free tracked mono remains eligible");
    let cfg_tab1 = FixedWrapCfg::from_ascii(&ascii_tm, tracked_mono.family, 1.0, Some(160.0), NonZeroU8::new(1).unwrap(), false).expect("cfg tab1");
    assert!(cfg_tab1.measure_line(&ascii_tm, "\talpha\tbeta", false).is_some(), "tab_columns == 1 allows tabs");

    let tab_doc = build_doc(64, "\n", |i| format!("\titem {i:02}\talpha beta gamma delta epsilon"));
    let spec_tm = TextInput { mono_tab_columns: NonZeroU8::new(4).unwrap(), ..editor_input(&tab_doc, tracked_mono) };
    let pl_tm = unwrap_pl(ts.layout_text(&spec_tm, true, 1.0, Some(160.0), Alignment::Start, None));
    assert!(pl_tm.paragraphs.iter().all(|p| !p.is_fixed_wrap()), "tracked mono tabbed lines must not defer as fixed_wrap");
    let mut cold_ts = local_text_system();
    let cold_tm = unwrap_pl(cold_ts.layout_text(&spec_tm, true, 1.0, Some(160.0), Alignment::Start, None));
    assert_layout_bits_eq(&pl_tm, &cold_tm, "tracked-mono-tabs");

    let neg_mono = TextStyle::new(13.0, 400.0).mono().lh(18.0).tracking(-20.0);
    if let Some(ascii_nm) = ts.ascii_line_with(neg_mono, 1.0, false, &[]) {
        assert!(!ascii_nm.all_positive, "extreme negative tracking must clear all_positive");
        assert!(FixedWrapCfg::from_ascii(&ascii_nm, neg_mono.family, 1.0, Some(160.0), NonZeroU8::new(4).unwrap(), false).is_none());
    }
    let plain_doc = build_doc(64, "\n", |i| format!("row {i:02} alpha beta gamma delta epsilon zeta"));
    let pl_nm = unwrap_pl(ts.layout_text(&editor_input(&plain_doc, neg_mono), true, 1.0, Some(160.0), Alignment::Start, None));
    assert!(pl_nm.paragraphs.iter().all(|p| !p.is_fixed_wrap()), "negative mono tracking must fail closed");

    let neg_prop = TextStyle::new(14.0, 400.0).lh(20.0).tracking(-3.5);
    let pl_np = unwrap_pl(ts.layout_text(&editor_input(&plain_doc, neg_prop), true, 1.0, Some(160.0), Alignment::Start, None));
    assert!(pl_np.paragraphs.iter().all(|p| !p.is_fixed_wrap()), "negative prop tracking must fail closed");
}

#[test]
fn evict_split_o1_splice_and_snapshot_immutability() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let doc = build_doc(260, "\n", |i| {
        format!("row {i:03} AV To amber lantern orchard quiet harbor copper meadow signal drift")
    });
    let spec = editor_input(&doc, style);

    // 1. Drain completely, then evict off-screen: wrap_cache repopulates and serves resize.
    let mut ts = local_text_system();
    let mut pl = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
    assert!(ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY).is_some());
    assert!(!pl.waiting() && pl.lazy.is_none());
    assert!(ts.evict_offscreen_paragraphs_in_place(&mut pl, &doc, (0.0, 200.0), &[], Duration::MAX));
    {
        let wc = pl.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("evict populates wrap_cache");
        assert!(wc.borrow().row_count() > 100);
        assert!(wc.borrow().run_count() >= 1);
    }
    let _ = (layout::take_rebreak_run_rescans(), take_wrap_cache_row_hits(), take_wrap_cache_row_misses());
    let pl_ev_res = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(219.5), Alignment::Start, Some(TextLayout::Paragraphs(pl))));
    assert_eq!(layout::take_rebreak_run_rescans(), 0, "post-evict resize must hit wrap_cache with 0 rescans");
    assert!(take_wrap_cache_row_hits() + take_wrap_cache_row_misses() > 100);
    let mut cold_ts = local_text_system();
    let cold_ev = unwrap_pl(cold_ts.layout_text(&spec, true, 1.0, Some(219.5), Alignment::Start, None));
    assert_eq!(pl_ev_res.height.to_bits(), cold_ev.height.to_bits());
    assert_eq!(pl_ev_res.total_visual_lines(), cold_ev.total_visual_lines());

    // 2. Partial middle fill splits a packed fixed_wrap run and stores both subrun digests.
    let mut ts_sp = local_text_system();
    let doc_sp = build_doc(300, "\n", |i| {
        format!("row {i:03} AV To amber lantern orchard quiet harbor copper meadow signal drift")
    });
    let spec_sp = editor_input(&doc_sp, style);
    let mut pl_sp = unwrap_pl(ts_sp.layout_text_owned(&spec_sp, true, 1.0, Some(220.0), Alignment::Start, None));
    let mid_y = pl_sp.height * 0.5;
    assert!(ts_sp.fill_paragraphs_in_place(&mut pl_sp, Duration::MAX, (mid_y, mid_y + 20.0), 0.0).is_some());
    let single_waiting = pl_sp.paragraphs.iter().filter(|p| !p.is_shaped() && !p.is_run()).count();
    {
        let wc = pl_sp.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("split keeps wrap_cache");
        assert!(wc.borrow().run_count() >= 2, "split must record subrun digests");
    }
    let _ = layout::take_rebreak_run_rescans();
    let pl_sp_res = unwrap_pl(ts_sp.layout_text_owned(&spec_sp, true, 1.0, Some(219.5), Alignment::Start, Some(TextLayout::Paragraphs(pl_sp))));
    assert_eq!(layout::take_rebreak_run_rescans(), single_waiting, "only unpacked single-line waiting rows may rescan");
    let cold_sp = unwrap_pl(cold_ts.layout_text(&spec_sp, true, 1.0, Some(219.5), Alignment::Start, None));
    assert_eq!(pl_sp_res.height.to_bits(), cold_sp.height.to_bits());
    assert_eq!(pl_sp_res.total_visual_lines(), cold_sp.total_visual_lines());

    // 3. O(1) splice with coalesced shift span + snapshot immutability under CoW.
    let mut ts_ed = local_text_system();
    let mut live_doc = doc.clone();
    let pl0 = unwrap_pl(ts_ed.layout_text_owned(&editor_input(&live_doc, style), true, 1.0, Some(220.0), Alignment::Start, None));
    let snap = Rc::clone(&pl0);
    let snap_wc = Rc::clone(snap.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("snap wc"));
    let snap_rows = snap_wc.borrow().row_snapshot();
    assert!(!snap_rows.is_empty());

    live_doc.insert_str(0, "XYZ");
    let mut cur = unwrap_pl(ts_ed.layout_text_owned(&editor_input(&live_doc, style), true, 1.0, Some(220.0), Alignment::Start, Some(TextLayout::Paragraphs(pl0))));
    let cur_ptr = Rc::as_ptr(cur.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("cow wc"));
    assert_ne!(cur_ptr, Rc::as_ptr(&snap_wc), "shared snapshot edit must CoW wrap_cache");
    assert_eq!(snap_wc.borrow().row_snapshot(), snap_rows, "snapshot wrap_cache must stay immutable");
    drop(snap_wc);
    drop(snap);

    for _ in 0..40 {
        live_doc.insert(0, 'q');
        cur = unwrap_pl(ts_ed.layout_text_owned(&editor_input(&live_doc, style), true, 1.0, Some(220.0), Alignment::Start, Some(TextLayout::Paragraphs(cur))));
    }
    {
        let wc = cur.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("in-place wc");
        assert_eq!(Rc::as_ptr(wc), cur_ptr, "unique-owner splices must mutate wrap_cache in place");
        assert!(wc.borrow().shift_count() <= 1, "same-site typing must coalesce shift spans");
        let shifted: Vec<_> = snap_rows.iter().map(|&(s, l, n)| (s + 43, l, n)).collect();
        assert_eq!(wc.borrow().row_snapshot(), shifted);
    }
    let _ = layout::take_rebreak_run_rescans();
    let cur_res = unwrap_pl(ts_ed.layout_text_owned(&editor_input(&live_doc, style), true, 1.0, Some(219.5), Alignment::Start, Some(TextLayout::Paragraphs(cur))));
    assert_eq!(layout::take_rebreak_run_rescans(), 0, "post-splice resize must hit shifted wrap_cache with 0 rescans");
    let cold_ed = unwrap_pl(cold_ts.layout_text(&editor_input(&live_doc, style), true, 1.0, Some(219.5), Alignment::Start, None));
    assert_layout_bits_eq(&cur_res, &cold_ed, "post-splice-resize");
}

#[test]
fn rtl_flip_before_neutral_ascii_row_bails_out() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let make = |first: &str| {
        build_doc(120, "\n", |i| {
            if i == 0 {
                first.to_string()
            } else {
                "12345 67890 12345 67890 12345 67890 12345 67890 12345 67890".to_string()
            }
        })
    };
    let doc_ltr = make("abc");
    let doc_rtl = make("שלום");
    let mut ts = local_text_system();
    let pl_ltr = unwrap_pl(ts.layout_text(&editor_input(&doc_ltr, style), true, 1.0, Some(160.0), Alignment::Start, None));
    let fw_run = pl_ltr
        .resolved_paragraphs()
        .find(|p| !p.is_shaped() && p.is_run() && p.is_fixed_wrap())
        .expect("neutral ASCII rows under LTR must pack as fixed_wrap");
    let wc = Rc::clone(pl_ltr.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("wc"));
    let ascii = Rc::clone(&pl_ltr.lazy.as_deref().expect("lazy").ascii);
    let style_key = pl_ltr.keyed.as_ref().expect("keyed").style_key;
    let fw = FixedWrapCfg::from_ascii(&ascii, style.family, 1.0, Some(150.0), NonZeroU8::new(4).unwrap(), false).unwrap();
    let stamp = WrapCacheStamp::from_ascii_cfg(doc_ltr.len(), style_key, ts.text_epoch(), ts.font_state.family_features_hash, &ascii, fw);

    // Direct RTL entering/forced bail-out must return false without pushing to `out`.
    for (entering, forced) in [(Flow::Rtl, None), (Flow::Ltr, Some(Flow::Rtl))] {
        let mut cursor = WrapCacheCursor::default();
        let mut stage = WrapStage::default();
        let mut out = Vec::new();
        let ok = try_rebreak_fixed_wrap_run(
            &wc.borrow(), &stamp, &mut cursor, &ascii, fw, &doc_ltr,
            fw_run.start_byte(), fw_run.end_byte(), 0, fw_run.lines, fw_run.key,
            entering, forced, style_key, None, &mut stage, &mut out,
        );
        assert!(!ok, "RTL entering={entering:?} forced={forced:?} must bail out");
        assert!(out.is_empty());
        assert!(stage.is_empty());
    }
    drop(wc);

    // End-to-end RTL flip + simultaneous resize matches cold layout.
    let pl_rtl = unwrap_pl(ts.layout_text(&editor_input(&doc_rtl, style), true, 1.0, Some(150.0), Alignment::Start, Some(&TextLayout::Paragraphs(pl_ltr))));
    let mut cold_ts = local_text_system();
    let cold_rtl = unwrap_pl(cold_ts.layout_text(&editor_input(&doc_rtl, style), true, 1.0, Some(150.0), Alignment::Start, None));
    assert_eq!(pl_rtl.height.to_bits(), cold_rtl.height.to_bits());
    assert_eq!(pl_rtl.total_visual_lines(), cold_rtl.total_visual_lines());
    assert!(pl_rtl.paragraphs.iter().all(|p| !p.is_fixed_wrap()), "RTL neutral lines must not stay fixed_wrap");
    assert!(pl_rtl.paragraphs.iter().all(|p| p.flow() == Flow::Rtl), "neutral lines must inherit RTL flow");
}

#[test]
fn heap_bytes_cap_gauge_dedup_and_idle_rest_trim() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let doc = build_doc(300, "\n", |i| {
        format!("row {i:03} AV To amber lantern orchard quiet harbor copper meadow signal drift")
    });
    let spec = editor_input(&doc, style);
    let mut ts = local_text_system();
    let mut pl = unwrap_pl(ts.layout_text(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
    let wc = Rc::clone(pl.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("wc"));
    let base_bytes = wc.borrow().heap_bytes();
    assert!(base_bytes > 0);
    assert_eq!(wc.borrow().gauge_bytes(), base_bytes);
    assert_eq!(ts.paragraphs.wrap_cache_heap_bytes(), base_bytes);
    assert!(ts.private_cache_bytes() >= base_bytes as u64);
    if procwatch::gauges_enabled() {
        assert!(CACHES_GAUGE.get() >= base_bytes as i64);
    }

    // Pointer-deduplication across two cached ParagraphLayouts sharing one wrap_cache Rc.
    let shared_pl = Rc::new(pl.with_span_proof(pl.disjoint_spans, pl.span_proof));
    ts.paragraphs.insert(0xdead_beef_cafe, Entry::new(shared_pl, 0, 1, pl.whole));
    assert_eq!(ts.paragraphs.wrap_cache_heap_bytes(), base_bytes, "shared wrap_cache must deduplicate");
    assert!(ts.paragraphs.remove(&0xdead_beef_cafe).is_some());

    // Slack trimming via trim_idle_paragraph_layout + idempotency.
    wc.borrow_mut().reserve_slack_for_test(4096);
    let inflated = wc.borrow().heap_bytes();
    assert!(inflated > base_bytes);
    assert_eq!(wc.borrow().gauge_bytes(), inflated);
    drop(wc);
    assert!(ts.trim_idle_paragraph_layout(&mut pl), "trim must reclaim wrap_cache slack");
    {
        let wc = pl.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("wc");
        assert!(wc.borrow().heap_bytes() < inflated);
        assert_eq!(wc.borrow().gauge_bytes(), wc.borrow().heap_bytes());
    }
    assert!(!ts.trim_idle_paragraph_layout(&mut pl), "second trim must be a no-op");

    // Hard cap enforcement.
    {
        let wc = pl.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("wc");
        wc.borrow_mut().enforce_cap_for_test(2048);
        assert!(wc.borrow().heap_bytes() <= 2048);
        assert_eq!(wc.borrow().gauge_bytes(), wc.borrow().heap_bytes());
    }

    // Dropping the layout releases all wrap_cache bytes.
    drop(pl);
    ts.last_paragraphs = None;
    ts.paragraphs.clear();
    assert_eq!(ts.paragraphs.wrap_cache_heap_bytes(), 0);

    // Unpinned IdleRest trim on a fresh TextSystem.
    let mut ts2 = local_text_system();
    let pl2 = unwrap_pl(ts2.layout_text(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
    if let Some(wc2) = pl2.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()) {
        wc2.borrow_mut().reserve_slack_for_test(2048);
    }
    let before_rest = ts2.paragraphs.wrap_cache_heap_bytes();
    drop(pl2);
    ts2.end_commit();
    let _ = ts2.rest();
    let after_rest = ts2.paragraphs.wrap_cache_heap_bytes();
    assert!(after_rest <= before_rest);
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!(after_rest, 0, "web/mobile IdleRest must clear unpinned wrap_cache");
}

#[test]
fn stage_and_merge_stay_bounded_under_small_cap_for_100k_tab_rows() {
    let mut ts = local_text_system();
    let mono = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let ascii = ts.ascii_line_with(mono, 1.0, false, &[]).expect("mono ascii");
    let cfg = FixedWrapCfg::from_ascii(&ascii, mono.family, 1.0, Some(160.0), NonZeroU8::new(4).unwrap(), false).unwrap();
    let stamp = WrapCacheStamp::from_ascii_cfg(1_000_000, 0x55aa, 1, 0, &ascii, cfg);
    let cap = 4096usize;
    let box_bytes = super::wrap_cache::rc_box_bytes();
    let max_rows = (cap - box_bytes) / 24;
    let m = FixedWrapMetrics { height: 18.0, widths: [16.0, 16.0], lines: 1, has_tab: true, w_lo: 16.0, w_hi: f32::INFINITY };

    let mut stage = WrapStage::with_max_bytes(cap);
    for i in 0..100_000usize {
        stage.push_row(i * 2, 1, m, false, false);
        if i % 512 == 511 {
            stage.push_run((i - 511) * 2, i * 2 + 1, i as u64);
        }
    }
    assert!(stage.row_len() > 0 && stage.row_len() <= max_rows, "stage rows must stay capped (got {})", stage.row_len());
    assert!(box_bytes + stage.allocated_bytes() <= cap, "stage allocation must stay <= cap");

    let mut cache = FixedWrapCache::empty_with_stamp(stamp);
    cache.merge_staged(stage);
    assert!(cache.heap_bytes() <= cap, "merged cache heap_bytes {} > {cap}", cache.heap_bytes());
    assert_eq!(cache.gauge_bytes(), cache.heap_bytes());
    assert!(cache.row_count() <= max_rows);

    let mut stage2 = WrapStage::with_max_bytes(cap);
    for i in 0..100_000usize {
        stage2.push_row(300_000 + i * 2, 1, m, false, false);
    }
    assert!(box_bytes + stage2.allocated_bytes() <= cap);
    cache.merge_staged(stage2);
    assert!(cache.heap_bytes() <= cap, "second merge heap_bytes {} > {cap}", cache.heap_bytes());
    assert_eq!(cache.gauge_bytes(), cache.heap_bytes());
    assert!(cache.row_count() <= max_rows);

    // Merging a larger stage under a tighter explicit cap also bounds merged allocation.
    let mut stage3 = WrapStage::with_max_bytes(64 * 1024);
    for i in 0..2_000usize {
        stage3.push_row(600_000 + i * 2, 1, m, false, false);
    }
    cache.merge_staged_with_cap(stage3, cap);
    assert!(cache.heap_bytes() <= cap, "tight-cap merge heap_bytes {} > {cap}", cache.heap_bytes());
    assert_eq!(cache.gauge_bytes(), cache.heap_bytes());
    assert!(cache.row_count() <= max_rows);

    // Full-of-rows cache must never transiently allocate runs past max_bytes (0-byte remainder).
    let cap_exact = box_bytes + max_rows * 24;
    let mut full_rows_stage = WrapStage::with_max_bytes(cap_exact);
    for i in 0..max_rows {
        full_rows_stage.push_row(i * 2, 1, m, false, false);
    }
    let mut full_cache = FixedWrapCache::empty_with_stamp(stamp);
    full_cache.merge_staged_with_cap(full_rows_stage, cap_exact);
    assert_eq!(full_cache.row_count(), max_rows);
    assert_eq!(full_cache.row_capacity(), max_rows);
    assert_eq!(full_cache.run_capacity(), 0);
    assert_eq!(full_cache.heap_bytes(), cap_exact);

    let make_runs = |count: usize, limit: usize| {
        let mut s = WrapStage::with_max_bytes(limit);
        for i in 0..count {
            s.push_run(i * 4, i * 4 + 3, i as u64);
        }
        s
    };
    full_cache.merge_staged_with_cap(make_runs(64, 64 * 1024), cap_exact);
    assert_eq!(full_cache.run_count(), 0, "full-of-rows cache must not insert digests past cap");
    assert_eq!(full_cache.run_capacity(), 0, "full-of-rows cache must keep runs capacity 0");
    assert_eq!(full_cache.heap_bytes(), cap_exact);
    assert_eq!(full_cache.gauge_bytes(), cap_exact);

    // Exact 16-byte remainder fits exactly 1 run digest with no geometric doubling.
    let cap_plus_one = cap_exact + 16;
    full_cache.merge_staged_with_cap(make_runs(64, 64 * 1024), cap_plus_one);
    assert_eq!(full_cache.run_count(), 1);
    assert_eq!(full_cache.run_capacity(), 1);
    assert_eq!(full_cache.heap_bytes(), cap_plus_one);
    assert_eq!(full_cache.gauge_bytes(), cap_plus_one);

    // Edit-splice path also respects existing row capacity before reserving new runs.
    let full_rc = Rc::new(std::cell::RefCell::new(full_cache));
    let mut edit_runs = WrapStage::with_max_bytes(cap_plus_one);
    for i in 0..16usize {
        edit_runs.push_run(i * 4, i * 4 + 3, 100 + i as u64);
    }
    let updated = super::finish_layout_wrap_cache(Some(full_rc), Some((stamp, stamp)), Some((0, 64, 64)), edit_runs)
        .expect("updated cache");
    assert!(updated.borrow().heap_bytes() <= cap_plus_one);
    assert_eq!(updated.borrow().run_count(), 0);
    assert!(updated.borrow().run_capacity() <= 1);

    // Nonzero edit delta (+1 byte) on a cache full of rows with shifts.capacity() == 0 must
    // materialize shifts in place with zero allocation and shift downstream row offsets accurately.
    let mut nz_stage = WrapStage::with_max_bytes(cap_exact);
    for i in 0..max_rows {
        nz_stage.push_row(2 + i * 2, 1, m, false, false);
    }
    let mut nz_cache = FixedWrapCache::empty_with_stamp(stamp);
    nz_cache.merge_staged_with_cap(nz_stage, cap_exact);
    let before_snap = nz_cache.row_snapshot();
    assert_eq!(before_snap.len(), max_rows);
    assert_eq!(nz_cache.shift_capacity(), 0);
    assert_eq!(nz_cache.heap_bytes(), cap_exact);

    let nz_rc = Rc::new(std::cell::RefCell::new(nz_cache));
    let stamp_after = WrapCacheStamp::from_ascii_cfg(1_000_001, 0x55aa, 1, 0, &ascii, cfg);
    let nz_updated = super::finish_layout_wrap_cache(
        Some(nz_rc),
        Some((stamp, stamp_after)),
        Some((0, 0, 1)),
        WrapStage::with_max_bytes(cap_exact),
    )
    .expect("updated nonzero-delta cache");
    {
        let c = nz_updated.borrow();
        assert_eq!(c.shift_capacity(), 0, "full-of-rows nonzero edit must not allocate WrapShiftSpan");
        assert_eq!(c.shift_count(), 0);
        assert_eq!(c.run_capacity(), 0);
        assert!(c.heap_bytes() <= cap_exact, "heap_bytes {} > {cap_exact}", c.heap_bytes());
        assert_eq!(c.gauge_bytes(), c.heap_bytes());
        let expected: Vec<_> = before_snap.iter().map(|&(s, l, n)| (s + 1, l, n)).collect();
        assert_eq!(c.row_snapshot(), expected, "downstream row offsets must shift by +1 in place");
    }
}

#[test]
fn shared_outer_lazy_blocks_in_place_split_and_idle_trim() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let doc = build_doc(300, "\n", |i| {
        format!("row {i:03} AV To amber lantern orchard quiet harbor copper meadow signal drift")
    });
    let spec = editor_input(&doc, style);

    let mut ts = local_text_system();
    let mut pl = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
    let snap = Rc::clone(&pl);
    let (snap_wc_ptr, snap_runs_before, snap_rows_before) = {
        let wc = snap.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("wc");
        assert_eq!(Rc::strong_count(wc), 1, "inner wrap_cache Rc must start with strong_count == 1");
        (Rc::as_ptr(wc), wc.borrow().run_count(), wc.borrow().row_snapshot())
    };
    let mid_y = pl.height * 0.5;
    assert!(ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (mid_y, mid_y + 20.0), 0.0).is_some());
    assert!(pl.paragraphs.len() > snap.paragraphs.len(), "fill must split the packed run");
    {
        let wc_after = snap.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("snap wc");
        assert_eq!(Rc::as_ptr(wc_after), snap_wc_ptr);
        assert_eq!(wc_after.borrow().run_count(), snap_runs_before, "shared outer Rc<Lazy> must prevent in-place split mutation");
        assert_eq!(wc_after.borrow().row_snapshot(), snap_rows_before);
    }

    // Distinct ParagraphLayout sharing the same outer Rc<Lazy> (inner wc strong_count == 1) blocks idle trim.
    let mut ts2 = local_text_system();
    let pl_a = unwrap_pl(ts2.layout_text(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
    let mut pl_c = Rc::new((*pl_a).clone());
    {
        let lz = pl_c.lazy.as_ref().expect("lazy");
        let wc = lz.wrap_cache.as_ref().expect("wc");
        assert_eq!(Rc::strong_count(lz), 2);
        assert_eq!(Rc::strong_count(wc), 1);
        wc.borrow_mut().reserve_slack_for_test(2048);
    }
    assert!(!ts2.trim_idle_paragraph_layout(&mut pl_c), "shared outer Rc<Lazy> must block trim_idle_paragraph_layout");
    drop(pl_a);
    ts2.last_paragraphs = None;
    ts2.paragraphs.clear();
    assert!(ts2.trim_idle_paragraph_layout(&mut pl_c), "dropping sibling Rc<Lazy> must unblock idle trim");
}

#[test]
fn shared_cache_only_wrap_cache_trims_and_empty_rc_box_is_accounted() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let doc = build_doc(300, "\n", |i| {
        format!("row {i:03} AV To amber lantern orchard quiet harbor copper meadow signal drift")
    });
    let spec = editor_input(&doc, style);

    // 1. Two cached ParagraphLayouts sharing one wrap_cache Rc (distinct Rc<Lazy>): blocked while
    // externally pinned, trimmed once both owners are cache-only.
    let mut ts = local_text_system();
    let pl = unwrap_pl(ts.layout_text(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
    let pl_other = Rc::new(pl.with_span_proof(pl.disjoint_spans, pl.span_proof));
    ts.paragraphs.insert(0xfeed_face_0001, Entry::new(pl_other, ts.generation, 1, pl.whole));
    let inflated = {
        let wc = pl.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("wc");
        assert_eq!(Rc::strong_count(wc), 2);
        wc.borrow_mut().reserve_slack_for_test(4096);
        let bytes = wc.borrow().heap_bytes();
        assert_eq!(wc.borrow().gauge_bytes(), bytes);
        bytes
    };
    ts.last_paragraphs = None;
    assert_eq!(ts.paragraphs.wrap_cache_heap_bytes(), inflated);

    // While `pl` is externally held, `trim_idle_unpinned` must not mutate the shared cache.
    ts.paragraphs.trim_idle_unpinned();
    assert_eq!(ts.paragraphs.wrap_cache_heap_bytes(), inflated, "externally pinned sibling must block unpinned trim");

    // Once `pl` is dropped, both cached entries are cache-only -> shared wrap_cache trims cleanly.
    drop(pl);
    ts.paragraphs.trim_idle_unpinned();
    let after = ts.paragraphs.wrap_cache_heap_bytes();
    assert!(after < inflated, "shared cache-only wrap_cache must trim (before={inflated}, after={after})");
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!(after, 0, "web/mobile unpinned trim must drop shared empty wrap_cache Rc to None");
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        let e = ts.paragraphs.get(&0xfeed_face_0001).expect("cached entry");
        let wc = e.value.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("wc");
        assert_eq!(wc.borrow().gauge_bytes(), after);
    }

    // 2. Two cached ParagraphLayouts sharing the exact same outer Rc<Lazy> (inner wc strong_count == 1).
    let mut ts_lz = local_text_system();
    let pl_lz = unwrap_pl(ts_lz.layout_text(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
    let pl_lz2 = Rc::new((*pl_lz).clone());
    ts_lz.paragraphs.insert(0xfeed_face_0002, Entry::new(pl_lz2, ts_lz.generation, 1, pl_lz.whole));
    let inflated_lz = {
        let wc = pl_lz.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("wc");
        wc.borrow_mut().reserve_slack_for_test(4096);
        wc.borrow().heap_bytes()
    };
    ts_lz.last_paragraphs = None;
    drop(pl_lz);
    ts_lz.paragraphs.trim_idle_unpinned();
    assert!(ts_lz.paragraphs.wrap_cache_heap_bytes() < inflated_lz, "cache-only shared outer Rc<Lazy> must trim");

    // 3. Empty live Rc<RefCell<FixedWrapCache>> reports exact Rc box bytes; trim drops it to None (0 B).
    let mut ts_e = local_text_system();
    let mut pl_e = unwrap_pl(ts_e.layout_text(&spec, true, 1.0, Some(220.0), Alignment::Start, None));
    ts_e.last_paragraphs = None;
    ts_e.paragraphs.clear();
    let box_bytes = super::wrap_cache::rc_box_bytes();
    assert!(box_bytes > 0);
    {
        let wc_e = pl_e.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("wc");
        wc_e.borrow_mut().clear_for_test();
        assert_eq!(wc_e.borrow().heap_bytes(), box_bytes, "empty live Rc<RefCell<FixedWrapCache>> must charge Rc box bytes");
        assert_eq!(wc_e.borrow().gauge_bytes(), box_bytes);
    }
    assert!(ts_e.trim_idle_paragraph_layout(&mut pl_e), "trim must release empty wrap_cache Rc to None");
    assert!(!pl_e.has_wrap_cache());
    pl_e.visit_wrap_cache_allocs(|_, _| panic!("empty layout must not visit wrap_cache allocs"));
}

#[test]
fn held_clone_24_run_drag_matches_sole_owner_with_zero_rescans_and_immutable_snapshots() {
    let isolated = std::env::var_os("NEXTEST_RUN_ID").is_some()
        || std::env::var_os("RUNE_WRAP_GAUGE_CHILD").is_some();
    let (runs, deferred) = (24usize, 24 * RUN_LINES);
    let total_rows = EAGER_START + deferred + EAGER_END;
    assert_eq!((total_rows, deferred), (12_316, 12_288));
    let doc = build_doc(total_rows, "\n", |i| {
        let pad = "a".repeat((i % 19) + 1);
        let tail = "word ".repeat((i % 5) + 4);
        format!("{pad} row {i:04} AV To alpha beta gamma delta epsilon zeta eta theta iota {tail}end")
    });
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let spec = editor_input(&doc, style);
    let (steps, cap) = (8usize, super::wrap_cache::FIXED_WRAP_CACHE_MAX_BYTES);
    let wc_of = |pl: &ParagraphLayout| Rc::clone(pl.lazy.as_deref().and_then(|l| l.wrap_cache.as_ref()).expect("wrap_cache"));
    let take_counts = || {
        (layout::take_rebreak_run_rescans(), take_wrap_cache_run_rehashes(), take_wrap_cache_row_hits(), take_wrap_cache_row_misses(), take_wrap_cache_run_digest_hits())
    };
    let mut cold_ts = local_text_system();
    let cold_319 = unwrap_pl(cold_ts.layout_text(&spec, true, 1.0, Some(319.0), Alignment::Start, None));
    let cold_316 = unwrap_pl(cold_ts.layout_text(&spec, true, 1.0, Some(316.0), Alignment::Start, None));

    // Run A: sole owner across widths 319.5 ..= 316.0 (never cloned during the drag).
    let mut ts_a = local_text_system();
    let mut pl_a = unwrap_pl(ts_a.layout_text_owned(&spec, true, 1.0, Some(320.0), Alignment::Start, None));
    assert_eq!(wc_of(&pl_a).borrow().row_count(), deferred);
    assert_eq!(pl_a.paragraphs.iter().filter(|p| !p.is_shaped() && p.is_run() && p.is_fixed_wrap()).count(), runs);
    let drained0_ref = drain_clone(&pl_a);
    let mut ref_counts = Vec::with_capacity(steps);
    for step in 1..=steps {
        let w = 320.0 - (step as f32) * 0.5;
        let _ = take_counts();
        pl_a = unwrap_pl(ts_a.layout_text_owned(&spec, true, 1.0, Some(w), Alignment::Start, Some(TextLayout::Paragraphs(pl_a))));
        let (rescans, rehashes, hits, misses, digests) = take_counts();
        assert_eq!((rescans, rehashes, hits + misses), (0, 0, deferred), "run A step {step}");
        { let wc = wc_of(&pl_a); let c = wc.borrow(); assert!(c.gauge_bytes() == c.heap_bytes() && c.heap_bytes() <= cap, "run A step {step}"); }
        if step == 2 { assert_layout_bits_eq(&pl_a, &cold_319, "runA-319"); }
        if step == steps { assert_layout_bits_eq(&pl_a, &cold_316, "runA-316"); }
        ref_counts.push((hits, misses, digests));
    }
    drop(pl_a); ts_a.last_paragraphs = None; ts_a.paragraphs.clear();
    assert_eq!(ts_a.paragraphs.wrap_cache_heap_bytes(), 0);

    // Run B: transient held clone across each layout call (previously triggered the 256 KiB cliff).
    let mut ts_b = local_text_system();
    let mut pl_b = unwrap_pl(ts_b.layout_text_owned(&spec, true, 1.0, Some(320.0), Alignment::Start, None));
    for step in 1..=steps {
        let w = 320.0 - (step as f32) * 0.5;
        let held = Rc::clone(&pl_b);
        let _ = take_counts();
        pl_b = unwrap_pl(ts_b.layout_text_owned(&spec, true, 1.0, Some(w), Alignment::Start, Some(TextLayout::Paragraphs(pl_b))));
        let (rescans, rehashes, hits, misses, digests) = take_counts();
        assert_eq!((rescans, rehashes), (0, 0), "run B step {step}");
        assert_eq!((hits, misses, digests), ref_counts[step - 1], "run B step {step}");
        { let wc = wc_of(&pl_b); let c = wc.borrow(); assert!(c.gauge_bytes() == c.heap_bytes() && c.heap_bytes() <= cap, "run B step {step}"); }
        drop(held);
        if step == 2 { assert_layout_bits_eq(&pl_b, &cold_319, "runB-319"); }
        if step == steps { assert_layout_bits_eq(&pl_b, &cold_316, "runB-316"); }
    }
    drop(pl_b); ts_b.last_paragraphs = None; ts_b.paragraphs.clear();
    assert_eq!(ts_b.paragraphs.wrap_cache_heap_bytes(), 0);

    // Run C: retain initial + all 8 snapshots, then apply an edit at byte 0 and step to 315.5.
    let mut ts_c = local_text_system();
    let mut pl_c = unwrap_pl(ts_c.layout_text_owned(&spec, true, 1.0, Some(320.0), Alignment::Start, None));
    let capture = |pl: &Rc<ParagraphLayout>| {
        let wc = wc_of(pl);
        let c = wc.borrow();
        assert!(c.gauge_bytes() == c.heap_bytes() && c.heap_bytes() <= cap);
        (Rc::clone(pl), Rc::as_ptr(&wc), c.heap_bytes(), c.run_count(), c.full_row_snapshot())
    };
    let mut snaps = vec![capture(&pl_c)];
    let mut snap_wcs = vec![wc_of(&pl_c)];
    for step in 1..=steps {
        let w = 320.0 - (step as f32) * 0.5;
        let _ = take_counts();
        pl_c = unwrap_pl(ts_c.layout_text_owned(&spec, true, 1.0, Some(w), Alignment::Start, Some(TextLayout::Paragraphs(pl_c))));
        let (rescans, rehashes, hits, misses, digests) = take_counts();
        assert_eq!((rescans, rehashes), (0, 0), "run C step {step}");
        assert_eq!((hits, misses, digests), ref_counts[step - 1], "run C step {step}");
        let wc = wc_of(&pl_c);
        snaps.push(capture(&pl_c));
        snap_wcs.push(Rc::clone(&wc));
        let dedup = FixedWrapCache::dedup_gauge_bytes(&snap_wcs.iter().collect::<Vec<_>>());
        assert_eq!(ts_c.paragraphs.wrap_cache_heap_bytes(), dedup, "run C step {step} dedup");
        if step == 1 {
            let (s0, s1) = (snap_wcs[0].borrow(), wc.borrow());
            let (shared, g_total, g_shared) = (s0.shared_chunk_count(&s1), s0.group_block_count(), s0.shared_group_block_count(&s1));
            assert!(shared > (768 * 3) / 4, "step 1 shared chunks {shared} <= 576");
            assert_eq!((g_total, g_shared), (768, 768), "step 1 must share 100% of GroupBlocks");
            assert!(dedup.saturating_sub(snaps[0].2) <= 100 * 1024, "step 1 dedup delta {} > 100 KiB", dedup.saturating_sub(snaps[0].2));
        }
        if step == 2 { assert_layout_bits_eq(&pl_c, &cold_319, "runC-319"); }
        if step == steps { assert_layout_bits_eq(&pl_c, &cold_316, "runC-316"); }
    }

    let mut edited = doc.clone();
    edited.insert_str(0, "XYZ");
    let edit_spec = editor_input(&edited, style);
    let _ = take_counts();
    pl_c = unwrap_pl(ts_c.layout_text_owned(&edit_spec, true, 1.0, Some(316.0), Alignment::Start, Some(TextLayout::Paragraphs(pl_c))));
    assert_eq!(layout::take_rebreak_run_rescans(), 0, "post-drag edit");
    {
        let wc = wc_of(&pl_c);
        assert_eq!(snap_wcs.last().unwrap().borrow().shared_chunk_count(&wc.borrow()), 768);
        assert!(wc.borrow().shift_count() >= 1);
        snaps.push(capture(&pl_c));
        snap_wcs.push(wc);
    }
    let _ = take_counts();
    pl_c = unwrap_pl(ts_c.layout_text_owned(&edit_spec, true, 1.0, Some(315.5), Alignment::Start, Some(TextLayout::Paragraphs(pl_c))));
    let (rescans, rehashes, hits, misses, _) = take_counts();
    assert_eq!((rescans, rehashes, hits + misses), (0, 0, deferred), "post-drag 315.5");
    {
        let wc = wc_of(&pl_c);
        assert!(wc.borrow().gauge_bytes() == wc.borrow().heap_bytes() && wc.borrow().heap_bytes() <= cap);
        snap_wcs.push(wc);
    }
    let cold_315 = unwrap_pl(cold_ts.layout_text(&edit_spec, true, 1.0, Some(315.5), Alignment::Start, None));
    assert_layout_bits_eq(&pl_c, &cold_315, "post-drag-315.5");

    let final_dedup = FixedWrapCache::dedup_gauge_bytes(&snap_wcs.iter().collect::<Vec<_>>());
    assert_eq!(ts_c.paragraphs.wrap_cache_heap_bytes(), final_dedup);
    assert_eq!(snap_wcs[0].borrow().lineage_live_bytes(), Some(final_dedup));
    let lineage_weak = snap_wcs[0].borrow().lineage_weak().expect("chunked lineage");
    // Evicting snap 0 while held externally excludes its exclusive bytes from cache accounting only.
    let key0 = ts_c.paragraphs.iter().find_map(|(&k, e)| Rc::ptr_eq(&e.value, &snaps[0].0).then_some(k)).expect("snap0 key");
    drop(ts_c.paragraphs.remove(&key0).expect("evict snap0"));
    let cached_dedup = FixedWrapCache::dedup_gauge_bytes(&snap_wcs[1..].iter().collect::<Vec<_>>());
    assert!(cached_dedup < final_dedup && ts_c.paragraphs.wrap_cache_heap_bytes() == cached_dedup);
    assert_eq!(snap_wcs[0].borrow().lineage_live_bytes(), Some(final_dedup));

    for (idx, (pl, ptr, bytes, run_cnt, rows)) in snaps.iter().enumerate() {
        let wc = wc_of(pl);
        assert_eq!(Rc::as_ptr(&wc), *ptr, "snap {idx} ptr changed");
        let c = wc.borrow();
        assert_eq!((c.heap_bytes(), c.gauge_bytes(), c.run_count()), (*bytes, *bytes, *run_cnt), "snap {idx} meta");
        assert_eq!(c.full_row_snapshot(), *rows, "snap {idx} rows changed");
    }
    let drained0 = drain_clone(&snaps[0].0);
    assert_layout_bits_eq(&drained0, &drained0_ref, "snap0-drain");

    let g_before = CACHES_GAUGE.get();
    drop(snap_wcs); drop(snaps); drop(pl_c);
    ts_c.last_paragraphs = None;
    let keys: Vec<u64> = ts_c.paragraphs.iter().map(|(&k, _)| k).collect();
    for k in keys { assert!(ts_c.paragraphs.remove(&k).is_some()); }
    let g_after = CACHES_GAUGE.get();
    ts_c.paragraphs.clear();
    assert_eq!(ts_c.paragraphs.wrap_cache_heap_bytes(), 0);
    assert!(lineage_weak.upgrade().is_none(), "WrapLineage must drop after teardown");
    if isolated && procwatch::gauges_enabled() {
        assert_eq!(g_before - g_after, final_dedup as i64, "CACHES_GAUGE teardown delta");
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !isolated && procwatch::gauges_enabled() {
        let out = std::process::Command::new(std::env::current_exe().expect("exe"))
            .args(["paragraphs::lazy::wrap_cache_tests::held_clone_24_run_drag_matches_sole_owner_with_zero_rescans_and_immutable_snapshots", "--exact"])
            .env("RUNE_WRAP_GAUGE_CHILD", "1")
            .output()
            .expect("spawn gauge child");
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"), "{}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn chunk_threshold_stays_flat_on_512_replacements_and_downgrades_on_shrink() {
    let mut ts = local_text_system();
    let mono = TextStyle::new(13.0, 400.0).mono().lh(18.0);
    let ascii = ts.ascii_line_with(mono, 1.0, false, &[]).expect("mono ascii");
    let cfg = FixedWrapCfg::from_ascii(&ascii, mono.family, 1.0, Some(160.0), NonZeroU8::new(4).unwrap(), false).unwrap();
    let stamp = WrapCacheStamp::from_ascii_cfg(100_000, 0x1234, 1, 0, &ascii, cfg);
    let m = FixedWrapMetrics { height: 18.0, widths: [16.0, 16.0], lines: 1, has_tab: false, w_lo: 16.0, w_hi: f32::INFINITY };
    let cap = 256 * 1024usize;
    let make = |range: std::ops::Range<usize>, w_lo: f32| {
        let mut s = WrapStage::with_max_bytes(cap);
        let mm = FixedWrapMetrics { w_lo, ..m };
        for i in range { s.push_row(i * 4, 2, mm, true, false); }
        s
    };
    let mut cache = FixedWrapCache::empty_with_stamp(stamp);
    cache.merge_staged_with_cap(make(0..512, 16.0), cap);
    assert!(!cache.is_chunked() && cache.row_count() == 512);
    cache.merge_staged_with_cap(make(0..65, 20.0), cap);
    assert!(!cache.is_chunked() && cache.row_count() == 512 && cache.gauge_bytes() == cache.heap_bytes());
    cache.merge_staged_with_cap(make(512..600, 16.0), cap);
    assert!(cache.is_chunked() && cache.row_count() == 600);
    let rc = Rc::new(std::cell::RefCell::new(cache));
    let shr = super::finish_layout_wrap_cache(Some(rc), Some((stamp, stamp)), Some((500 * 4, 600 * 4, 600 * 4)), WrapStage::with_max_bytes(cap)).unwrap();
    { let c = shr.borrow(); assert!(!c.is_chunked() && c.row_count() == 500 && c.row_capacity() == 500 && c.gauge_bytes() == c.heap_bytes()); }
    shr.borrow_mut().merge_staged_with_cap(make(500..600, 16.0), cap);
    assert!(shr.borrow().is_chunked());
    let mut collapse = WrapStage::with_max_bytes(cap);
    collapse.push_row(100, 2400, m, true, false);
    shr.borrow_mut().merge_staged_with_cap(collapse, cap);
    assert!(!shr.borrow().is_chunked() && shr.borrow().row_count() == 26 && shr.borrow().gauge_bytes() == shr.borrow().heap_bytes());
    shr.borrow_mut().merge_staged_with_cap(make(0..600, 16.0), cap);
    assert!(shr.borrow().is_chunked());
    shr.borrow_mut().enforce_cap_for_test(4096);
    assert!(!shr.borrow().is_chunked() && shr.borrow().heap_bytes() <= 4096 && shr.borrow().gauge_bytes() == shr.borrow().heap_bytes());
}
