use rune::runtime::ElementInfo;
use rune::{Cx, El, Env, GrowthSpec, Live, Runtime, col};

use super::classify::{CellKind, classify_cell};
use super::end_first_nudge;
use crate::Kit;
use crate::markdown::table::controls::centre_nudged;
use crate::markdown::{Inline, Markdown, MarkdownStyle, TableBleed, TableShrink};

const REPRO_5X7: &str = "\
| Item | Status | Diff | Area | Summary |
|---|---|---:|---|---|
| example#101 | ready | +1,152 / -87 | layout | Keep column widths monotonic while the surrounding pane widens across breakpoints. |
| example#102 | pass | +6,635 / -69 | parser | Streamline inline span coalescing and avoid redundant scratch buffer allocations. |
| example#103 | ready | +2,145 / -58 | motion | Preserve active horizontal frame springs during in-place live width adjustments. |
| example#104 | draft | +412 / -19 | cache | Advance settled table hysteresis before memo lookup so cached widths stay pure. |
| example#105 | pass | +89 / -14 | text | Raise the short orphan-line threshold slightly to prevent awkward trailing words. |
| example#106 | ready | +320 / -104 | render | Clamp centred nudged boxes inside the parent line cross size on fast shrinks. |
| example#107 | pass | +740 / -212 | table | Keep compact signed diff counters atomic instead of wrapping around the slash. |
";

const MEDIUM_4COL: &str = "\
| Component | Latency | Memory | Notes |
|---|---:|---:|---|
| tokenizer-pipeline-core | 1,420.50 ms | 184.40 MB | Reuses flat token slices across repeated width probes without extra heap churn. |
| profile-breakpoint-pass | 2,850.25 ms | 240.00 MB | Samples bounded breakpoints per column in deterministic order on every pass. |
| monotonic-layout-solver | 940.10 ms | 122.25 MB | Scans a fixed nested candidate grid so chosen card widths never shrink back. |
| scene-frame-sync-stage | 310.75 ms | 86.50 MB | Retargets horizontal edges on the shared spring while landing vertical edges. |
| memo-hysteresis-index | 512.00 ms | 64.10 MB | Advances settled regime hysteresis before cache lookup to stop stale replays. |
";

struct ResizeState {
    src: &'static str,
    style: MarkdownStyle,
    width: f32,
    streaming_motion: bool,
    pane_w: Option<Live<f32>>,
}

fn resize_view(d: &ResizeState, _: &mut Cx<ResizeState>) -> El {
    let mut reply = col().key("reply").w(d.width);
    if let Some(lw) = &d.pane_w {
        reply = reply.live_width(lw);
    }
    col().w_full().h_full().child(
        col().key("stack").w_full().growth(GrowthSpec::default()).child(
            reply.child(
                Markdown::new(d.src)
                    .streaming(false)
                    .streaming_motion(d.streaming_motion)
                    .scroll_wide(true)
                    .selectable(true)
                    .render(&d.style)
                    .key("md"),
            ),
        ),
    )
}

fn base_style(bleed: TableBleed) -> MarkdownStyle {
    let k = Kit::neutral(true);
    MarkdownStyle::from_kit(&k)
        .table_card(&k)
        .table_full_width(false)
        .table_shrink(TableShrink::Optimal)
        .table_bleed(bleed)
        .prose_width(696.0)
        .prose_center(true)
}

fn make_rt(
    src: &'static str,
    base: &MarkdownStyle,
    width: f32,
    streaming_motion: bool,
    pane_w: Option<Live<f32>>,
    scale: f32,
) -> Runtime<ResizeState> {
    Runtime::new(
        ResizeState { src, style: base.clone().text_width(width), width, streaming_motion, pane_w },
        resize_view,
        (1800.0, 1200.0),
        Env::new(true, scale),
    )
}

fn table_el<S>(rt: &Runtime<S>) -> ElementInfo {
    rt.elements().into_iter().find(|e| !e.exiting && e.role == "table").expect("missing role=table")
}

fn by_suffix<S>(rt: &Runtime<S>, suffix: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

fn plain(s: &str) -> Inline {
    Inline { text: s.to_owned(), spans: Vec::new(), links: Vec::new() }
}

/// Returns `Some(true)` for `BleedEnd`, `Some(false)` for `Centered`, and `None` inside `pw`.
fn observed_bleed_end(card: [f32; 4], tw: f32, pw: f32) -> Option<bool> {
    if card[2] <= pw + 4.0 {
        return None;
    }
    let prose_left = (tw - pw) * 0.5;
    let center_left = (tw - card[2]) * 0.5;
    ((prose_left - center_left).abs() > 2.0)
        .then(|| (card[0] - prose_left).abs() < (card[0] - center_left).abs())
}

#[test]
fn optimal_resize_sweep_is_monotonic_and_flips_at_most_once() {
    let cases = [
        ("repro-5x7-end-first", REPRO_5X7, TableBleed::EndFirst),
        ("medium-4col-end-first", MEDIUM_4COL, TableBleed::EndFirst),
        ("repro-5x7-symmetric", REPRO_5X7, TableBleed::Symmetric),
    ];
    for (label, src, bleed) in cases {
        let base = base_style(bleed);
        let mut rt = make_rt(src, &base, 700.0, false, None, 1.0);
        let (mut prev_w, mut prev_h, mut flips) = (0.0f32, f32::INFINITY, 0usize);
        let (mut prev_tier, mut prev_bleed) = (None, None);

        for tw_i in (700..=1700).step_by(4) {
            let tw = tw_i as f32;
            rt.update(|d, tx| {
                tx.instant();
                d.width = tw;
                d.style = base.clone().text_width(tw);
            });
            rt.frame(0.0);
            let card = table_el(&rt).rect;
            assert!(card[0] >= -0.6 && card[0] + card[2] <= tw + 0.6, "{label} tw={tw}: escaped pane {card:?}");
            assert!(card[2] >= prev_w - 0.6, "{label} tw={tw}: width shrank {prev_w} -> {}", card[2]);
            let th = by_suffix(&rt, "/th").rect;
            let c0 = by_suffix(&rt, "/th/c0").rect;
            let c0_txt = by_suffix(&rt, "/th/c0/#0").rect;
            let over = th[2] > card[2] + 0.5;
            let tier = (over, (c0_txt[0] - c0[0]).round() as i32);
            if !over && prev_tier == Some(tier) {
                assert!(card[3] <= prev_h + 0.6, "{label} tw={tw}: height grew {prev_h} -> {}", card[3]);
            }
            if bleed == TableBleed::EndFirst && let Some(cur_b) = observed_bleed_end(card, tw, 696.0) {
                if prev_bleed.is_some_and(|pb| pb != cur_b) {
                    flips += 1;
                }
                prev_bleed = Some(cur_b);
            }
            prev_w = card[2];
            prev_h = card[3];
            prev_tier = Some(tier);
        }
        assert!(flips <= 1, "{label}: expected <= 1 Centered <-> BleedEnd flip, got {flips}");
    }
}

#[test]
fn hug_snap_stays_monotonic_below_prose_width() {
    let narrow = "| Key | Value | Owner | Description |\n|---|---|---|---|\n| alpha | 120 ms | core | Short steady line fitting below snap. |\n";
    let base = base_style(TableBleed::EndFirst);
    let mut rt = make_rt(narrow, &base, 480.0, false, None, 1.0);
    let mut prev_w = 0.0f32;
    for tw_i in (480..=720).step_by(4) {
        let tw = tw_i as f32;
        rt.update(|d, tx| {
            tx.instant();
            d.width = tw;
            d.style = base.clone().text_width(tw);
        });
        rt.frame(0.0);
        let w = table_el(&rt).rect[2];
        assert!(w >= prev_w - 0.6, "HUG_SNAP shrank at tw={tw}: {prev_w} -> {w}");
        prev_w = w;
    }
}

#[test]
fn memo_cached_round_trip_across_hysteresis_band_has_no_stale_replay() {
    let base = base_style(TableBleed::EndFirst);
    let mut probe = make_rt(MEDIUM_4COL, &base, 1600.0, false, None, 1.0);
    probe.frame(0.0);
    let ideal_w = table_el(&probe).rect[2];
    assert!(ideal_w > 740.0 && ideal_w < 1090.0, "expected ideal_w in (740, 1090), got {ideal_w}");

    // `end_wall == ideal_w` at `tw = 2 * ideal_w - 696`.
    let cross = (2.0 * ideal_w - 696.0).round() as i32;
    let lo = ((cross - 64) / 4) * 4;
    let hi = ((cross + 80) / 4) * 4;
    let mut rt = make_rt(MEDIUM_4COL, &base, lo as f32, false, None, 1.0);
    let mut sweep = |widths: &[i32], dir: &str| {
        let (mut prev, mut flips) = (None, 0usize);
        for &tw_i in widths {
            let tw = tw_i as f32;
            rt.update(|d, tx| {
                tx.instant();
                d.width = tw;
                d.style = base.clone().text_width(tw);
            });
            rt.frame(0.0);
            if let Some(cur) = observed_bleed_end(table_el(&rt).rect, tw, 696.0) {
                if prev.is_some_and(|p| p != cur) {
                    flips += 1;
                }
                prev = Some(cur);
            }
        }
        assert!(flips <= 1, "{dir} sweep replayed stale regime ({flips} flips)");
    };
    let up: Vec<i32> = (lo..=hi).step_by(4).collect();
    let down: Vec<i32> = up.iter().copied().rev().collect();
    sweep(&up, "widen");
    sweep(&down, "shrink");
}

#[test]
fn centre_nudged_clamps_border_box_on_one_frame_shrink_and_keeps_key_paths() {
    let measure = |parent_w: f32, card_w: f32, nudge: f32, fixed_w: bool| {
        let mut rt = Runtime::new(
            (parent_w, card_w, nudge, fixed_w),
            |&(pw, cw, n, fw), _| {
                let child = if fw { col().key("box").w(cw).h(20.0) } else { col().key("box").w_full().max_w(cw).h(20.0) };
                col().w(pw).child(centre_nudged(child, n, true))
            },
            (1400.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("box")).unwrap().rect
    };

    let ltr_nudge = end_first_nudge(1200.0, 696.0, 948.0, 0.0, None);
    let r_ltr = measure(1000.0, 948.0, ltr_nudge, false);
    assert!((r_ltr[0] - 52.0).abs() < 0.5 && (r_ltr[0] + r_ltr[2] - 1000.0).abs() < 0.5, "LTR clamp: {r_ltr:?}");
    let r_rtl = measure(1000.0, 948.0, -ltr_nudge, false);
    assert!(r_rtl[0].abs() < 0.5 && (r_rtl[2] - 948.0).abs() < 0.5, "RTL clamp: {r_rtl:?}");
    let hug_nudge = end_first_nudge(1200.0, 696.0, 300.0, 0.0, None);
    let r_hug = measure(500.0, 300.0, hug_nudge, false);
    assert!(r_hug[0].abs() < 0.5 && (r_hug[2] - 300.0).abs() < 0.5, "hug clamp: {r_hug:?}");
    let r_over = measure(800.0, 948.0, ltr_nudge, true);
    assert!(r_over[0].abs() < 0.5, "overflow clamp: {r_over:?}");

    let base = base_style(TableBleed::EndFirst);
    let mut rt = make_rt(MEDIUM_4COL, &base, 1400.0, false, None, 1.0);
    rt.frame(0.0);
    for suffix in ["/scroll", "/th", "/tb", "/tbc", "/th/c1/#0"] {
        let _ = by_suffix(&rt, suffix);
    }
    assert!(table_el(&rt).path.ends_with("/md/b0"), "unexpected wrapper: {}", table_el(&rt).path);
}

#[test]
fn settled_optimal_glides_survives_live_width_and_respects_motion_opt_outs() {
    let base = base_style(TableBleed::EndFirst);
    let dt = 1.0 / 120.0;

    let mut rt = make_rt(MEDIUM_4COL, &base, 700.0, true, Some(Live::new(700.0)), 1.0);
    rt.frame(0.0);
    let w0 = table_el(&rt).rect[2];
    rt.update(|d, _| {
        d.width = 1100.0;
        d.style = base.clone().text_width(1100.0);
        if let Some(lw) = &d.pane_w { lw.set(1100.0); }
    });
    rt.frame(dt);
    let mid_w = table_el(&rt);
    assert!(mid_w.target[2] > w0 + 40.0, "expected widen: {w0} -> {:?}", mid_w.target);
    assert!(mid_w.rect[2] > w0 + 0.5 && mid_w.rect[2] < mid_w.target[2] - 5.0, "width must glide: {mid_w:?}");
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }

    let x0 = table_el(&rt).rect[0];
    rt.update(|d, _| {
        d.width = 1600.0;
        d.style = base.clone().text_width(1600.0);
        if let Some(lw) = &d.pane_w { lw.set(1600.0); }
    });
    rt.frame(dt);
    let mid_x = table_el(&rt);
    assert!(mid_x.target[0] > x0 + 40.0, "expected x move: {x0} -> {:?}", mid_x.target);
    assert!(mid_x.rect[0] > x0 + 0.5 && mid_x.rect[0] < mid_x.target[0] - 10.0, "regime flip must glide: {mid_x:?}");

    let commits_before = rt.stats.commits;
    rt.state.pane_w.as_ref().unwrap().set(1592.0);
    rt.frame(dt);
    assert_eq!(rt.stats.commits, commits_before, "live_width tick must stay commit-free");
    let after_live = table_el(&rt);
    assert!(after_live.rect[0] < after_live.target[0] - 5.0, "live_width killed COL_SPRING: {after_live:?}");

    for (reduced, motion_on) in [(true, true), (false, false)] {
        let mut rt = make_rt(MEDIUM_4COL, &base, 700.0, motion_on, None, 1.0);
        if reduced {
            rt.set_system_reduced_motion(true);
        }
        rt.frame(0.0);
        rt.update(|d, _| {
            d.width = 1600.0;
            d.style = base.clone().text_width(1600.0);
        });
        rt.frame(dt);
        let c = table_el(&rt);
        assert!(
            (c.rect[0] - c.target[0]).abs() < 0.5 && (c.rect[2] - c.target[2]).abs() < 0.5,
            "reduced={reduced} motion={motion_on} must snap: rect={:?} target={:?}",
            c.rect, c.target
        );
    }
}

#[test]
fn diff_stat_cells_stay_atomic_num() {
    for s in ["+1,152 / -87", "+6,635 / -69", "+2,145 / -58"] {
        assert_eq!(classify_cell(&plain(s)), CellKind::Num, "{s:?} should stay CellKind::Num");
    }
    for s in ["644.3 / 1,597.3 / 3,095.6", "162/187 (86.6%)"] {
        assert_eq!(classify_cell(&plain(s)), CellKind::NumList, "{s:?} should stay CellKind::NumList");
    }
}

#[test]
fn settled_optimal_resize_passes_motion_gate_at_120hz() {
    let base = base_style(TableBleed::EndFirst);
    let rt = make_rt(MEDIUM_4COL, &base, 1000.0, true, None, 2.0);
    let mut run = rune::motion_gate::Run::new(rt, 120.0);
    run.idle(0.1);
    run.step();
    for tw in [1200.0, 1500.0, 1100.0] {
        run.act("resize", |rt| {
            rt.update(|d, _| {
                d.width = tw;
                d.style = base.clone().text_width(tw);
            });
        });
        run.play(0.35);
    }
    run.play(0.6);
    assert!(!run.rt.animating, "settled resize must rest at 0 Hz");
    let bad: Vec<_> = rune::motion_gate::check(&run.rec)
        .into_iter()
        .filter(|f| matches!(f.kind, "jump" | "step-snap" | "jerk" | "overshoot" | "jiggle" | "remount" | "never-settles"))
        .collect();
    assert!(bad.is_empty(), "settled optimal resize triggered motion_gate findings: {bad:#?}");
}
