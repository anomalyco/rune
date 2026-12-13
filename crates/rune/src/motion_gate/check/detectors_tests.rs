use std::sync::Arc;

use crate::MotionIntent;
use crate::color::Color;

use super::paint::{C_FILL, GlyphProbe, Paint};
use super::{
    ActionContract, AlphaWitness, AnchorExemption, AnchorWitness, EXITING, EdgePortSpec,
    ExclusiveInkSpec, ExpectedEffect, FoldWitness, FrameMeta, GROWING, INK, LIVE, PoseSample,
    RECORDING_VERSION, RasterSeamSpec, Recording, RevealGateSpec, RevealPredicate, ScrollSample,
    Snap, Track, VIRTUAL, ViewportWitness, check, check_json, dump, semantic_id_of,
};

fn make_snap(rect: [f32; 4], vis: [f32; 4], eff_op: f32, flags: u8) -> Snap {
    Snap {
        rect,
        vis,
        raw_ink: Some(rect),
        clip: vis,
        op: eff_op,
        eff_op,
        scale: 1.0,
        flags: flags | INK,
        ..Snap::default()
    }
}

fn add_track(rec: &mut Recording, path: &str, parent: Option<usize>, frames: Vec<(usize, Snap)>) -> usize {
    let idx = rec.tracks.len();
    rec.index.insert(path.to_owned(), idx);
    let last_live = frames
        .iter()
        .rev()
        .find(|(_, s)| s.effective_op() > 0.02 && s.vis[2] * s.vis[3] >= 1.0)
        .copied();
    rec.tracks.push(Track {
        path: path.to_owned(),
        semantic_id: semantic_id_of(path, None, None, None),
        parent,
        role: "group",
        frames,
        last_live,
        ..Track::default()
    });
    idx
}

fn kinds(rec: &Recording) -> Vec<&'static str> {
    check(rec).into_iter().map(|f| f.kind).collect()
}

#[test]
fn anchor_break_and_lost_visible_anchor_catch_zero_clip_prepend_tear_despite_instant_live_virtual_loads_and_parent_cuts() {
    let n = 16;
    let mut rec = Recording::new((820.0, 680.0), 120.0);
    rec.frames = n;
    rec.start = 1;
    for k in 0..n {
        rec.frame_meta.push(FrameMeta {
            timestamp_s: k as f64 / 120.0,
            scale: 2.0,
            ..FrameMeta::default()
        });
        rec.scroll_tracks.push(vec![ScrollSample {
            path: "vp".into(),
            offset_y: 120.0,
            raw_offset_y: 120.0,
            max_y: if k < 11 { 400.0 } else { 990.46 },
            pinned: false,
            viewport_h: 600.0,
            viewport_rect: [0.0, 24.0, 820.0, 600.0],
            ..ScrollSample::default()
        }]);
        rec.instant.push(k == 11);
    }
    rec.loads.push(11);

    let vp = add_track(
        &mut rec,
        "vp",
        None,
        (0..n).map(|k| (k, make_snap([0.0, 24.0, 820.0, 600.0], [0.0, 24.0, 820.0, 600.0], 1.0, 0))).collect(),
    );
    let step_frames: Vec<(usize, Snap)> = (0..n)
        .map(|k| {
            if k < 11 {
                (k, make_snap([16.0, 66.0, 320.0, 24.0], [16.0, 66.0, 320.0, 16.0], 1.0, LIVE | VIRTUAL))
            } else {
                // +590.46 pt uncompensated prepend tear with clip collapsing 16 -> 0 pt.
                (k, make_snap([16.0, 656.46, 320.0, 24.0], [16.0, 656.46, 320.0, 0.0], 1.0, LIVE | VIRTUAL))
            }
        })
        .collect();
    let ti = add_track(&mut rec, "vp/group/step-27", Some(vp), step_frames);
    rec.tracks[ti].paint = (0..n)
        .map(|_| {
            Some(Paint {
                intent: MotionIntent::CUT.bits(),
                own_intent: MotionIntent::CUT.bits(),
                instant: true,
                ..Paint::default()
            })
        })
        .collect();

    rec.watch_anchor(AnchorWitness::new("first-inner-title", "step-27").in_viewport("vp"));
    let findings = check(&rec);
    assert!(
        findings.iter().any(|f| f.kind == "lost-visible-anchor" && f.frame == 11),
        "expected lost-visible-anchor @11: {findings:?}"
    );
    assert!(
        findings.iter().any(|f| f.kind == "anchor-break" && f.frame == 11 && f.detail.contains("+590.460")),
        "expected +590.460 pt anchor-break @11: {findings:?}"
    );

    // Clean compensated prepend (+590.46 pt content + +590.46 pt applied keep) across a `#1` -> `#16`
    // positional path rekey matched via logical successor text stays completely silent.
    let mut clean = Recording::new((820.0, 680.0), 120.0);
    clean.frames = n;
    clean.start = 1;
    for k in 0..n {
        let off = if k < 11 { 120.0 } else { 710.46 };
        clean.scroll_tracks.push(vec![ScrollSample {
            path: "vp".into(),
            offset_y: off,
            raw_offset_y: off,
            max_y: if k < 11 { 400.0 } else { 990.46 },
            committed_keep_y: if k == 11 { 590.46 } else { 0.0 },
            viewport_h: 600.0,
            viewport_rect: [0.0, 24.0, 820.0, 600.0],
            ..ScrollSample::default()
        }]);
    }
    let old_t = add_track(
        &mut clean,
        "vp/group/#1/title",
        None,
        (0..11).map(|k| (k, make_snap([16.0, 66.0, 320.0, 24.0], [16.0, 66.0, 320.0, 24.0], 1.0, 0))).collect(),
    );
    clean.tracks[old_t].text = Some("Step 27".into());
    let new_t = add_track(
        &mut clean,
        "vp/group/#16/title",
        None,
        (11..n).map(|k| (k, make_snap([16.0, 66.0, 320.0, 24.0], [16.0, 66.0, 320.0, 24.0], 1.0, 0))).collect(),
    );
    clean.tracks[new_t].text = Some("Step 27".into());
    clean.watch_anchor(AnchorWitness::new("first-inner-title", "title").in_viewport("vp"));
    let clean_f: Vec<_> = check(&clean)
        .into_iter()
        .filter(|f| matches!(f.kind, "anchor-break" | "lost-visible-anchor"))
        .collect();
    assert!(clean_f.is_empty(), "compensated prepend across rekey must be clean: {clean_f:?}");

    // Scoped `AnchorExemption` covers only the declared event/frame/delta and does not mask a later +4 pt split.
    let mut scoped = Recording::new((820.0, 680.0), 120.0);
    scoped.frames = 14;
    scoped.start = 1;
    scoped.inputs.push((6, "scroll-to-mid".into()));
    let ys: Vec<f32> = (0..14)
        .map(|k| if k < 6 { 66.0 } else if k < 10 { 329.0 } else { 333.0 })
        .collect();
    add_track(
        &mut scoped,
        "vp/step-19",
        None,
        ys.into_iter()
            .enumerate()
            .map(|(k, y)| (k, make_snap([16.0, y, 300.0, 24.0], [16.0, y, 300.0, 24.0], 1.0, 0)))
            .collect(),
    );
    scoped
        .watch_anchor(AnchorWitness::new("step-19", "vp/step-19").in_viewport("vp"))
        .exempt_anchor(AnchorExemption::new("vp", "scroll-to-mid", (6, 6), Some(263.0)));
    let ab: Vec<_> = check(&scoped).into_iter().filter(|f| f.kind == "anchor-break").collect();
    assert_eq!(ab.len(), 1, "expected only the unexempted +4 pt split @10: {ab:?}");
    assert_eq!(ab[0].frame, 10);
}

#[test]
fn fold_sweep_sticky_impact_and_finish_snap_catch_empty_body_hard_contact_and_curve_departure() {
    // 1. `fold-sweep`: 400-row collapsing fold empties its 340 pt open visible slice at frame 7.
    let n = 10;
    let mut rec = Recording::new((800.0, 600.0), 120.0);
    rec.frames = n;
    rec.start = 1;
    let fold_frames = (0..n)
        .map(|k| {
            let h = if k < 6 { 8000.0 } else { 8000.0 - (k - 5) as f32 * 40.0 };
            let vis_h = if k < 6 { 480.0 } else { 480.0 - (k - 5) as f32 * 20.0 };
            (k, make_snap([0.0, 24.0, 600.0, h], [0.0, 24.0, 600.0, vis_h], 1.0, GROWING))
        })
        .collect();
    let fold_id = add_track(&mut rec, "turn/fold", None, fold_frames);
    // Sticky header rises and hits y=24 hard at frame 4 (-21.37 pt -> 0.0 pt).
    let hdr_ys = [110.0, 88.0, 66.74, 45.37, 24.0, 24.0, 24.0, 24.0, 24.0, 24.0];
    add_track(
        &mut rec,
        "turn/fold/header",
        Some(fold_id),
        hdr_ys
            .into_iter()
            .enumerate()
            .map(|(k, y)| (k, make_snap([0.0, y, 600.0, 28.0], [0.0, y, 600.0, 28.0], 1.0, 0)))
            .collect(),
    );
    // Inner cohort row visible through frame 5, leaps -380.51 pt at frame 6 (partially visible at y=69.49),
    // then leaps -905.26 pt offscreen at frame 7 leaving the open fold body completely empty.
    let row_frames = (0..n)
        .map(|k| {
            let (y, vh) = if k < 6 {
                (450.0, 24.0)
            } else if k == 6 {
                (69.49, 24.0)
            } else {
                (-835.77, 0.0)
            };
            (k, make_snap([0.0, y, 600.0, 24.0], [0.0, y.max(0.0), 600.0, vh], 1.0, 0))
        })
        .collect();
    add_track(&mut rec, "turn/fold/rows/step-28", Some(fold_id), row_frames);

    rec.watch_fold(FoldWitness::new("turn/fold", "rows/step-28").with_header("turn/fold/header"));
    let findings = check(&rec);
    assert!(
        findings.iter().any(|f| f.kind == "sticky-impact" && f.frame == 4 && f.detail.contains("-21.37")),
        "expected sticky-impact @4: {findings:?}"
    );
    assert!(
        findings.iter().any(|f| f.kind == "fold-sweep" && f.frame == 6),
        "expected excess cohort sweep fold-sweep @6: {findings:?}"
    );
    assert!(
        findings.iter().any(|f| f.kind == "fold-sweep" && f.frame == 7 && f.detail.contains("emptied")),
        "expected empty-body fold-sweep @7: {findings:?}"
    );

    // 2. `finish-snap`: final step > 2 pt into rest, and velocity-curve departure > 0.5 pt.
    let mut snap_rec = Recording::new((400.0, 300.0), 120.0);
    snap_rec.frames = 10;
    snap_rec.start = 1;
    let ys = [100.0, 100.0, 92.0, 85.0, 79.0, 75.6, 72.0, 72.0, 72.0, 72.0]; // 75.6 -> 72.0 = -3.6 pt to rest
    let card = add_track(
        &mut snap_rec,
        "card",
        None,
        ys.into_iter()
            .enumerate()
            .map(|(k, y)| (k, make_snap([0.0, y, 200.0, 40.0], [0.0, y, 200.0, 40.0], 1.0, 0)))
            .collect(),
    );
    snap_rec.tracks[card].poses = (0..10)
        .map(|k| {
            Some(PoseSample {
                target: [0.0, 72.0, 200.0, 40.0],
                velocity: [0.0, if (2..=6).contains(&k) { -120.0 } else { 0.0 }, 0.0, 0.0],
                spring_id: if (2..=6).contains(&k) { 7 } else { 0 },
                ..PoseSample::default()
            })
        })
        .collect();
    snap_rec.watch_anchor(AnchorWitness::new("card", "card"));
    assert!(kinds(&snap_rec).contains(&"finish-snap"), "{:?}", check(&snap_rec));

    // Smooth eased landing stays clean.
    let mut smooth = Recording::new((400.0, 300.0), 120.0);
    smooth.frames = 10;
    smooth.start = 1;
    let smooth_ys = [80.0, 80.0, 77.0, 74.8, 73.3, 72.4, 72.05, 72.0, 72.0, 72.0];
    add_track(
        &mut smooth,
        "card",
        None,
        smooth_ys
            .into_iter()
            .enumerate()
            .map(|(k, y)| (k, make_snap([0.0, y, 200.0, 40.0], [0.0, y, 200.0, 40.0], 1.0, 0)))
            .collect(),
    );
    smooth.watch_fold(FoldWitness::new("unused", "unused").with_header("card"));
    let bad: Vec<_> = check(&smooth)
        .into_iter()
        .filter(|f| matches!(f.kind, "sticky-impact" | "finish-snap" | "fold-sweep"))
        .collect();
    assert!(bad.is_empty(), "eased landing must pass cleanly: {bad:?}");
}

#[test]
fn viewport_phase_and_thumb_phase_catch_same_tick_stale_thumb_and_pinned_drift() {
    // Same-tick `max_y` + `committed_keep_y` update at frame 5: thumb painted with stale pre-keep
    // `offset_y` on frame 5, then corrected on frame 6 (one-frame stale keep projection).
    let n = 10;
    let mut rec = Recording::new((820.0, 680.0), 120.0);
    rec.frames = n;
    rec.start = 1;
    let rail = [810.0, 2.0, 8.0, 596.0];
    for k in 0..n {
        rec.frame_meta.push(FrameMeta { timestamp_s: k as f64 / 120.0, scale: 2.0, ..FrameMeta::default() });
        let (off, max_y, keep) = if k < 5 {
            (400.0, 800.0, 0.0)
        } else if k == 5 {
            (800.0, 1200.0, 400.0)
        } else {
            (800.0, 1200.0, 0.0)
        };
        let shown = 600.0_f32;
        let len = (rail[3] * shown / (shown + max_y)).max(24.0);
        // Bug on frame 5: projects thumb using stale pre-keep offset 400.0 against new max 1200.0!
        let proj_off = if k == 5 { 400.0 } else { off };
        let thumb_y = rail[1] + (rail[3] - len) * (proj_off / max_y);
        rec.scroll_tracks.push(vec![ScrollSample {
            path: "vp".into(),
            offset_y: off,
            raw_offset_y: off,
            max_y,
            pinned: false,
            viewport_h: shown,
            viewport_rect: [0.0, 0.0, 820.0, shown],
            committed_keep_y: keep,
            painted_track: Some(rail),
            painted_thumb: Some([812.0, thumb_y, 4.0, len]),
            ..ScrollSample::default()
        }]);
    }
    rec.watch_viewport(ViewportWitness::new("vp"));
    let findings = check(&rec);
    let tp: Vec<_> = findings.iter().filter(|f| f.kind == "thumb-phase").collect();
    assert_eq!(tp.len(), 1, "expected 1-frame stale thumb projection @5: {findings:?}");
    assert_eq!(tp[0].frame, 5);

    // Fix frame 5 to use post-keep offset 800.0 -> 0 findings; introduce pinned residual -> `viewport-phase`.
    let len5 = (rail[3] * 600.0 / 1800.0).max(24.0);
    rec.scroll_tracks[5][0].painted_thumb = Some([812.0, rail[1] + (rail[3] - len5) * (800.0 / 1200.0), 4.0, len5]);
    assert!(!kinds(&rec).contains(&"thumb-phase"), "{:?}", check(&rec));
    assert!(!kinds(&rec).contains(&"viewport-phase"), "{:?}", check(&rec));

    rec.scroll_tracks[7][0].pinned = true;
    rec.scroll_tracks[7][0].offset_y = 1198.2; // 1.8 pt short of max_y=1200.0
    assert!(
        check(&rec).iter().any(|f| f.kind == "viewport-phase" && f.frame == 7),
        "expected pinned residual viewport-phase @7"
    );
}

#[test]
fn exit_resurrection_alpha_kick_and_ink_gap_catch_faint_reopen_sub_half_kicks_and_rekey_blackouts() {
    // 1. Universal `exit-resurrection` at faint eff_op = 0.162 (< 0.25 `faint` threshold): 1.04 -> 24.0 pt.
    let mut ex = Recording::new((400.0, 300.0), 120.0);
    ex.frames = 8;
    ex.start = 1;
    let vis_hs = [24.0, 24.0, 14.0, 6.0, 1.04, 24.0, 0.5, 0.0];
    let ops = [0.6, 0.5, 0.35, 0.22, 0.18, 0.162, 0.08, 0.01];
    add_track(
        &mut ex,
        "footer/pending",
        None,
        (0..8)
            .map(|k| {
                (
                    k,
                    make_snap(
                        [0.0, 200.0, 300.0, 24.0],
                        [0.0, 200.0, 300.0, vis_hs[k]],
                        ops[k],
                        EXITING,
                    ),
                )
            })
            .collect(),
    );
    assert!(
        check(&ex).iter().any(|f| f.kind == "exit-resurrection" && f.frame == 5),
        "expected exit-resurrection @5 even below faint=0.25: {:?}",
        check(&ex)
    );

    // 2. `alpha-kick` catches .054 and .025 early rest-fade clears, honors own_intent CUT only (not ancestor CUT).
    let make_arrow_fade = |alphas: &[f32], ancestor_cut: bool, own_cut: bool| {
        let mut r = Recording::new((200.0, 100.0), 120.0);
        r.frames = alphas.len();
        r.start = 1;
        let ti = add_track(
            &mut r,
            "turn/header/arrow",
            None,
            alphas
                .iter()
                .enumerate()
                .map(|(k, &a)| (k, make_snap([10.0, 10.0, 16.0, 16.0], [10.0, 10.0, 16.0, 16.0], a, 0)))
                .collect(),
        );
        r.tracks[ti].paint = (0..alphas.len())
            .map(|_| {
                Some(Paint {
                    intent: if ancestor_cut || own_cut { MotionIntent::CUT.bits() } else { 0 },
                    own_intent: if own_cut { MotionIntent::CUT.bits() } else { 0 },
                    ..Paint::default()
                })
            })
            .collect();
        r.watch_alpha(AlphaWitness::new("arrow"));
        r
    };
    let kick_054 = make_arrow_fade(&[0.918, 0.925, 0.932, 0.939, 1.0, 1.0], true, false);
    assert!(
        check(&kick_054).iter().any(|f| f.kind == "alpha-kick" && f.frame == 4),
        "ancestor CUT must not silence .054 alpha-kick: {:?}",
        check(&kick_054)
    );
    let kick_025 = make_arrow_fade(&[0.959, 0.963, 0.967, 0.971, 1.0, 1.0], false, false);
    assert!(
        check(&kick_025).iter().any(|f| f.kind == "alpha-kick" && f.frame == 4),
        "expected .025 alpha-kick @4: {:?}",
        check(&kick_025)
    );
    let cut_exempt = make_arrow_fade(&[0.959, 0.963, 0.967, 0.971, 1.0, 1.0], false, true);
    assert!(
        !kinds(&cut_exempt).contains(&"alpha-kick"),
        "explicit own_intent CUT on the named layer must exempt alpha-kick"
    );
    let smooth_fade = make_arrow_fade(&[0.918, 0.926, 0.933, 0.940, 0.946, 0.952], false, false);
    assert!(!kinds(&smooth_fade).contains(&"alpha-kick"), "{:?}", check(&smooth_fade));

    // 3. `ink-gap` catches unkeyed sibling index shift (`1.0 -> 0.014 -> fade back in`).
    let mut gap = Recording::new((400.0, 200.0), 120.0);
    gap.frames = 10;
    gap.start = 1;
    add_track(
        &mut gap,
        "queue/#1/left-label",
        None,
        (0..5).map(|k| (k, make_snap([20.0, 80.0, 200.0, 20.0], [20.0, 80.0, 200.0, 20.0], 1.0, 0))).collect(),
    );
    add_track(
        &mut gap,
        "queue/#0/left-label",
        None,
        (5..10)
            .map(|k| {
                let op = 0.014 + (k - 5) as f32 * 0.08;
                (k, make_snap([20.0, 80.0, 200.0, 20.0], [20.0, 80.0, 200.0, 20.0], op, 0))
            })
            .collect(),
    );
    gap.watch_alpha(AlphaWitness::new("left-label"));
    assert!(
        check(&gap).iter().any(|f| f.kind == "ink-gap" && f.frame == 5),
        "expected ink-gap blackout @5: {:?}",
        check(&gap)
    );
}

#[test]
fn exclusive_ink_and_premature_reveal_enforce_ownership_and_dependent_predicates() {
    // 1. Spatially separated tray prompt + flight prompt both legible, plus missing promised destination.
    let mut dup = Recording::new((800.0, 600.0), 120.0);
    dup.frames = 10;
    dup.start = 1;
    add_track(
        &mut dup,
        "tray/prompt",
        None,
        (0..8).map(|k| (k, make_snap([40.0, 492.48, 300.0, 28.0], [40.0, 492.48, 300.0, 28.0], if k < 3 { 1.0 } else { 0.624 }, 0))).collect(),
    );
    add_track(
        &mut dup,
        "flight/prompt",
        None,
        (3..8).map(|k| (k, make_snap([40.0, 507.27 - (k - 3) as f32 * 12.0, 300.0, 28.0], [40.0, 507.27 - (k - 3) as f32 * 12.0, 300.0, 28.0], 1.0, 0))).collect(),
    );
    dup.declare_exclusive_ink(
        ExclusiveInkSpec::new("queued-prompt", ["tray/prompt", "flight/prompt", "timeline/bubble"])
            .promise_destination(9, "timeline/bubble"),
    );
    let ex_findings: Vec<_> = check(&dup).into_iter().filter(|f| f.kind == "exclusive-ink").collect();
    assert_eq!(ex_findings.len(), 2, "expected duplicate owners @3 and missing destination @9: {ex_findings:?}");
    assert_eq!(ex_findings[0].frame, 3);
    assert_eq!(ex_findings[1].frame, 9);

    // Coincident conserved crossfade passes when `allow_coincident_crossfade(true)` is declared.
    let mut xfade = Recording::new((800.0, 600.0), 120.0);
    xfade.frames = 6;
    xfade.start = 1;
    add_track(
        &mut xfade,
        "counter/old",
        None,
        (0..6).map(|k| (k, make_snap([20.0, 20.0, 60.0, 20.0], [20.0, 20.0, 60.0, 20.0], 1.0 - k as f32 * 0.2, 0))).collect(),
    );
    add_track(
        &mut xfade,
        "counter/new",
        None,
        (0..6).map(|k| (k, make_snap([20.2, 20.0, 60.0, 20.0], [20.2, 20.0, 60.0, 20.0], k as f32 * 0.2, 0))).collect(),
    );
    xfade.declare_exclusive_ink(
        ExclusiveInkSpec::new("counter", ["counter/old", "counter/new"]).allow_coincident_crossfade(true),
    );
    assert!(!kinds(&xfade).contains(&"exclusive-ink"), "{:?}", check(&xfade));

    // 2. `premature-reveal`: Copy rises to 1.0 while Working is at 0.225 and reply still has 659.79 pt to grow.
    let mut prem = Recording::new((800.0, 800.0), 120.0);
    prem.frames = 8;
    prem.start = 1;
    add_track(
        &mut prem,
        "tail/working",
        None,
        (0..5).map(|k| (k, make_snap([20.0, 500.0, 120.0, 20.0], [20.0, 500.0, 120.0, 20.0], if k < 3 { 1.0 } else { 0.225 }, 0))).collect(),
    );
    add_track(
        &mut prem,
        "turn/reply",
        None,
        (0..8)
            .map(|k| {
                let h = if k < 6 { 120.0 + k as f32 * 20.0 } else { 779.79 };
                (k, make_snap([20.0, 40.0, 600.0, h], [20.0, 40.0, 600.0, h.min(700.0)], 1.0, GROWING))
            })
            .collect(),
    );
    add_track(
        &mut prem,
        "footer/copy",
        None,
        (3..8).map(|k| (k, make_snap([20.0, 720.0, 48.0, 20.0], [20.0, 720.0, 48.0, 20.0], 1.0, 0))).collect(),
    );
    prem.require_reveal_after(RevealGateSpec::new(
        "footer/copy",
        vec![
            RevealPredicate::Retired { selector: "tail/working".into(), max_op: 0.01 },
            RevealPredicate::AtRest { selector: "turn/reply".into(), tol_pt: 1.0 },
        ],
    ));
    assert!(
        check(&prem).iter().any(|f| f.kind == "premature-reveal" && f.frame == 3),
        "expected premature-reveal @3: {:?}",
        check(&prem)
    );
}

#[test]
fn raster_seam_and_detached_edge_catch_wrap_collapse_rgba_luma_pop_and_port_detachment() {
    // 1. `raster-seam` premature table-cell wrap collapse (h 108 -> 36 while w 98.08 -> 104.17 toward 309.54)
    // and RGBA reference frame luma jump (49 -> 253 over >= 8 source pixels).
    let mut seam = Recording::new((400.0, 300.0), 120.0);
    seam.frames = 6;
    seam.start = 1;
    let cell = add_track(
        &mut seam,
        "table/r2/c2",
        None,
        (0..6)
            .map(|k| {
                let (w, h) = match k {
                    0 | 1 => (98.08, 108.0),
                    2 => (104.17, 36.0),
                    3 => (180.0, 36.0),
                    _ => (309.54, 36.0),
                };
                (k, make_snap([20.0, 40.0, w, h], [20.0, 40.0, w, h], 1.0, 0))
            })
            .collect(),
    );
    seam.tracks[cell].poses = (0..6)
        .map(|_| Some(PoseSample { target: [20.0, 40.0, 309.54, 36.0], spring_id: 3, ..PoseSample::default() }))
        .collect();
    seam.tracks[cell].paint = (0..6)
        .map(|k| {
            let origins: Vec<[f32; 2]> = if k < 2 {
                vec![[24.0, 50.0], [24.0, 74.0], [24.0, 98.0]]
            } else {
                vec![[24.0, 50.0]]
            };
            Some(Paint {
                colors: {
                    let mut c = [Color::TRANSPARENT; 6];
                    c[C_FILL] = Color::WHITE;
                    c
                },
                glyph_px: Some(GlyphProbe { bounds: [24.0, 44.0, 80.0, 60.0], origins: Arc::from(origins) }),
                ..Paint::default()
            })
        })
        .collect();

    // Also attach 40x30 RGBA frames with a 49 -> 253 luma pop inside `note` at frame 4.
    add_track(
        &mut seam,
        "table/note",
        None,
        (0..6).map(|k| (k, make_snap([0.0, 160.0, 120.0, 60.0], [0.0, 160.0, 120.0, 60.0], 1.0, 0))).collect(),
    );
    for k in 0..6 {
        let val = if k < 4 { 49u8 } else { 253u8 };
        let rgba = vec![val; 40 * 30 * 4];
        seam.frames = k + 1;
        seam.push_rgba_pixels(40, 30, &rgba);
    }
    seam.frames = 6;
    seam.watch_raster_seam(RasterSeamSpec::new("table/r2/c2"))
        .watch_raster_seam(RasterSeamSpec::new("table/note"));
    let rs: Vec<_> = check(&seam).into_iter().filter(|f| f.kind == "raster-seam").collect();
    assert!(rs.iter().any(|f| f.frame == 2 && f.element.contains("c2")), "expected wrap-collapse raster-seam @2: {rs:?}");
    assert!(rs.iter().any(|f| f.frame == 4 && f.element.contains("note")), "expected luma-pop raster-seam @4: {rs:?}");

    // Offline JSON replay preserves `luma_frames` losslessly even when `grids` is empty.
    assert!(seam.grids.is_empty(), "seam relies on luma_frames rather than grids");
    let seam_json = seam.to_json();
    let offline_rs: Vec<_> = check_json(&seam_json)
        .expect("round-trip luma_frames JSON")
        .into_iter()
        .filter(|f| f.kind == "raster-seam")
        .map(|f| (f.kind, f.element, f.frame, f.detail))
        .collect();
    let online_rs: Vec<_> = rs
        .into_iter()
        .map(|f| (f.kind, f.element, f.frame, f.detail))
        .collect();
    assert_eq!(online_rs, offline_rs, "luma_frames offline JSON replay must match live verdict");

    // 2. `detached-edge`: connector endpoint sits 33.39 pt (66.78 px at 2x) above moving node D.
    let mut graph = Recording::new((500.0, 400.0), 120.0);
    graph.frames = 5;
    graph.start = 1;
    for k in 0..5 {
        graph.frame_meta.push(FrameMeta { timestamp_s: k as f64 / 120.0, scale: 2.0, ..FrameMeta::default() });
    }
    add_track(
        &mut graph,
        "diagram/node-b",
        None,
        (0..5).map(|k| (k, make_snap([180.0, 40.0, 80.0, 36.0], [180.0, 40.0, 80.0, 36.0], 1.0, 0))).collect(),
    );
    add_track(
        &mut graph,
        "diagram/node-d",
        None,
        (0..5).map(|k| (k, make_snap([180.0, 213.39, 80.0, 36.0], [180.0, 213.39, 80.0, 36.0], 1.0, 0))).collect(),
    );
    add_track(
        &mut graph,
        "diagram/edge-bd",
        None,
        (0..5).map(|k| (k, make_snap([218.0, 76.0, 4.0, if k == 3 { 104.0 } else { 137.39 }], [218.0, 76.0, 4.0, 140.0], 1.0, 0))).collect(),
    );
    for k in 0..5 {
        let end_y = if k == 3 { 180.0 } else { 213.39 };
        graph.set_track_endpoints(k, "diagram/edge-bd", [220.0, 76.0, 220.0, end_y]);
    }
    graph.watch_edge_ports(EdgePortSpec::new("edge-bd", "node-b", "node-d"));
    assert!(
        check(&graph).iter().any(|f| f.kind == "detached-edge" && f.frame == 3),
        "expected detached-edge @3: {:?}",
        check(&graph)
    );
}

#[test]
fn missing_effect_frame_deadline_wake_after_drain_and_lossless_offline_json_replay() {
    let total = 132;
    let mut rec = Recording::new((640.0, 480.0), 120.0);
    rec.frames = total;
    rec.start = 1;
    rec.semantic_end = Some(12);
    rec.drain_ticks = 120;
    rec.frame_budget_ms = Some(8.333);

    for k in 0..total {
        let in_work = k < 12;
        // Frame 0 setup takes 22 ms (ignored by active post-setup budget); active frame 6 spikes to 11.4 ms;
        // post-drain tick 40 leaks a pending poll timer deadline!
        let cpu_ms = if k == 0 { 22.0 } else if k == 6 { 11.4 } else { 2.1 };
        rec.frame_cpu_ms.push(cpu_ms);
        rec.awake.push(in_work);
        rec.frame_meta.push(FrameMeta {
            timestamp_s: k as f64 / 120.0,
            scale: 2.0,
            script_step: (k == 4).then(|| "press-execute".into()),
            wake_sources: u16::from(in_work),
            wake_reason: if k == 40 { Some("poll-timer".into()) } else { None },
            wake_deadline_s: if k == 40 { Some(1.25) } else { None },
            has_pending_wakes: k == 40,
            animating: in_work,
            commit_why: u16::from(k == 4),
        });
    }
    add_track(
        &mut rec,
        "tour/execute",
        None,
        (0..total).map(|k| (k, make_snap([16.0, 40.0, 500.0, 28.0], [16.0, 40.0, 500.0, 28.0], 1.0, 0))).collect(),
    );
    rec.expect_action(ActionContract::new(
        "press-execute",
        4,
        6,
        ExpectedEffect::GeometryDelta { selector: "tour/execute".into(), min_delta_pt: 12.0 },
    ));

    let online = check(&rec);
    assert!(online.iter().any(|f| f.kind == "missing-effect" && f.frame == 4), "{online:?}");
    assert!(online.iter().any(|f| f.kind == "frame-deadline" && f.frame == 6), "{online:?}");
    assert!(online.iter().any(|f| f.kind == "wake-after-drain" && f.frame == 40), "{online:?}");

    // High-precision `dump` includes frame wake metadata and 3-decimal unrounded track bounds.
    let dumped = dump(&rec, "", 38, 42);
    assert!(dumped.contains("deadline=1.2500s") && dumped.contains("16.000"), "{dumped}");

    // Lossless versioned JSON export + offline `check_json` replay yields identical findings!
    let json = rec.to_json();
    assert!(json.contains(&format!("\"version\":{RECORDING_VERSION}")));
    let offline = check_json(&json).expect("valid v2 recording JSON");
    let sig = |fs: &[super::Finding]| -> Vec<(&'static str, String, usize, String)> {
        fs.iter().map(|f| (f.kind, f.element.clone(), f.frame, f.detail.clone())).collect()
    };
    assert_eq!(sig(&online), sig(&offline), "offline JSON replay must be bit-for-bit identical");

    // Clean control: action expands Execute by +105 pt, post-setup active frames stay <= 3.0 ms,
    // and all 120 post-drain ticks have zero wakes/deadlines/commits.
    for k in 5..total {
        rec.tracks[0].frames[k].1.rect[3] = 133.0;
        rec.tracks[0].frames[k].1.vis[3] = 133.0;
    }
    rec.frame_cpu_ms[6] = 3.2;
    rec.frame_meta[40].wake_reason = None;
    rec.frame_meta[40].wake_deadline_s = None;
    rec.frame_meta[40].has_pending_wakes = false;
    let clean_kinds: Vec<_> = check(&rec)
        .into_iter()
        .filter(|f| matches!(f.kind, "missing-effect" | "frame-deadline" | "wake-after-drain"))
        .collect();
    assert!(clean_kinds.is_empty(), "clean drain + budget + action must pass: {clean_kinds:?}");
}

#[test]
fn selector_and_viewport_boundaries_reject_substring_prefixes_and_external_anchors_and_catch_uncompensated_keeps() {
    // 1. `"node-1"` must not match `"diagram/node-10"`.
    let mut rec = Recording::new((400.0, 300.0), 120.0);
    rec.frames = 6;
    rec.start = 1;
    add_track(
        &mut rec,
        "diagram/node-10",
        None,
        (0..6)
            .map(|k| {
                let y = if k < 3 { 20.0 } else { 120.0 };
                (k, make_snap([20.0, y, 80.0, 24.0], [20.0, y, 80.0, 24.0], 1.0, 0))
            })
            .collect(),
    );
    rec.watch_anchor(AnchorWitness::new("only-node-1", "node-1"));
    assert!(
        !kinds(&rec).contains(&"anchor-break"),
        "selector 'node-1' must not match 'diagram/node-10': {:?}",
        check(&rec)
    );

    // 2. Stationary header/toolbar anchors outside `#0/vp` (including prefix cousin `#0/vp-header/title`)
    // must never bind to `#0/vp` even when `scroll_tracks` has only 1 viewport.
    let mut page = Recording::new((500.0, 400.0), 120.0);
    for k in 0..6 {
        let off = k as f32 * 25.0;
        page.frames = k + 1;
        page.scroll_samples(vec![ScrollSample {
            path: "#0/vp".into(),
            offset_y: off,
            raw_offset_y: off,
            max_y: 600.0,
            user_scrolling: k > 0,
            viewport_h: 320.0,
            viewport_rect: [0.0, 48.0, 500.0, 320.0],
            ..ScrollSample::default()
        }]);
    }
    add_track(
        &mut page,
        "#0/toolbar/title",
        None,
        (0..6).map(|k| (k, make_snap([16.0, 12.0, 160.0, 20.0], [16.0, 12.0, 160.0, 20.0], 1.0, 0))).collect(),
    );
    add_track(
        &mut page,
        "#0/vp-header/title",
        None,
        (0..6).map(|k| (k, make_snap([16.0, 28.0, 160.0, 18.0], [16.0, 28.0, 160.0, 18.0], 1.0, 0))).collect(),
    );
    page.watch_anchor(AnchorWitness::new("toolbar", "toolbar/title"))
        .watch_anchor(AnchorWitness::new("vp-header", "vp-header/title"));
    assert!(
        !kinds(&page).contains(&"anchor-break"),
        "external stationary anchors must not inherit viewport scroll: {:?}",
        check(&page)
    );

    // 3. Uncompensated/partial keep on an unpinned viewport (`committed_keep_y == 0` while `offset_y`
    // and `max_y` shift in the same direction without scroll motion) is caught by `viewport-phase`.
    let mut partial = Recording::new((500.0, 400.0), 120.0);
    partial.start = 1;
    for k in 0..6 {
        partial.frames = k + 1;
        let (off, max_y) = if k < 3 { (120.0, 500.0) } else { (145.0, 580.0) };
        partial.scroll_samples(vec![ScrollSample {
            path: "#0/vp".into(),
            offset_y: off,
            raw_offset_y: off,
            max_y,
            pinned: false,
            user_scrolling: false,
            committed_keep_y: 0.0,
            viewport_h: 320.0,
            viewport_rect: [0.0, 48.0, 500.0, 320.0],
            ..ScrollSample::default()
        }]);
    }
    partial.watch_viewport(ViewportWitness::new("vp"));
    assert!(
        check(&partial).iter().any(|f| f.kind == "viewport-phase" && f.frame == 3),
        "uncompensated offset jump without keep must trigger viewport-phase: {:?}",
        check(&partial)
    );
}

#[test]
fn scoped_anchor_ignores_sibling_motion_and_cannot_rekey_into_a_sibling() {
    let mut rec = Recording::new((500.0, 400.0), 120.0);
    rec.frames = 4;
    for k in 0..4 {
        rec.scroll_tracks.push(vec![
            ScrollSample {
                input_delta_y: if k == 0 { 0.0 } else { 10.0 },
                ..ScrollSample::basic("#0/left", k as f32 * 10.0, 100.0, false)
            },
            ScrollSample::basic("#0/right", 0.0, 100.0, false),
        ]);
    }
    let title = |y| {
        let rect = [16.0, y, 100.0, 20.0];
        make_snap(rect, rect, 1.0, 0)
    };
    add_track(&mut rec, "#0/left/title", None, vec![(0, title(80.0)), (1, title(70.0))]);
    add_track(&mut rec, "#0/right/title", None, vec![(2, title(60.0)), (3, title(90.0))]);
    add_track(&mut rec, "#0/left-header/title", None, (0..4).map(|k| (k, title(12.0))).collect());
    rec.watch_anchor(AnchorWitness::new("reader", "title").in_viewport("left"));
    let findings: Vec<_> = check(&rec)
        .into_iter()
        .filter(|f| matches!(f.kind, "anchor-break" | "lost-visible-anchor"))
        .map(|f| (f.kind, f.frame))
        .collect();
    assert_eq!(findings, [("lost-visible-anchor", 2)]);
}

#[test]
fn unpinned_shrink_clamps_after_input_and_keep_but_still_detects_drift() {
    let mut rec = Recording::new((500.0, 400.0), 120.0);
    for (offset_y, max_y, input_delta_y, committed_keep_y) in [
        (200.0, 300.0, 0.0, 0.0),
        (150.0, 150.0, 0.0, 0.0),
        (100.0, 100.0, -30.0, 10.0),
        (60.0, 90.0, -20.0, -20.0),
    ] {
        rec.frames += 1;
        rec.scroll_samples(vec![ScrollSample {
            input_delta_y,
            committed_keep_y,
            ..ScrollSample::basic("vp", offset_y, max_y, false)
        }]);
    }
    rec.watch_viewport(ViewportWitness::new("vp"));
    assert!(!kinds(&rec).contains(&"viewport-phase"), "{:?}", check(&rec));
    rec.scroll_tracks[2][0].offset_y = 95.0;
    assert!(check(&rec).iter().any(|f| f.kind == "viewport-phase" && f.frame == 2));
}

#[test]
fn malformed_json_non_finite_hz_and_zero_tick_drain_are_hardened() {
    // 1. Overflow / mismatched `grid_pool` and `luma_pool` dimensions fail cleanly with `Err`.
    for bad_json in [
        r#"{"version":2,"size":[100,100],"hz":60,"frames":1,"grid_pool":[{"w":18446744073709551615,"h":4,"lab":[]}],"tracks":[]}"#,
        r#"{"version":2,"size":[100,100],"hz":60,"frames":1,"grid_pool":[{"w":100000,"h":100000,"lab":[]}],"tracks":[]}"#,
        r#"{"version":2,"size":[100,100],"hz":60,"frames":1,"luma_pool":[{"w":4294967295,"h":4294967295,"luma":""}],"tracks":[]}"#,
        r#"{"version":2,"size":[100,100],"hz":60,"frames":1,"luma_pool":[{"w":8,"h":8,"luma":"00ff"}],"tracks":[]}"#,
        // OOB parent, negative parent, self-cycle, and 2-hop cycle.
        r#"{"version":2,"size":[100,100],"hz":60,"frames":1,"tracks":[{"path":"a","parent":3,"frames":[]}]}"#,
        r#"{"version":2,"size":[100,100],"hz":60,"frames":1,"tracks":[{"path":"a","parent":-1,"frames":[]}]}"#,
        r#"{"version":2,"size":[100,100],"hz":60,"frames":1,"tracks":[{"path":"a","parent":0,"frames":[]}]}"#,
        r#"{"version":2,"size":[100,100],"hz":60,"frames":1,"tracks":[{"path":"a","parent":1,"frames":[]},{"path":"b","parent":0,"frames":[]}]}"#,
    ] {
        assert!(
            check_json(bad_json).is_err(),
            "malformed JSON must return Err without panicking: {bad_json}"
        );
    }

    // 2. Non-finite/invalid `hz` (`NaN`, `+inf`, `-inf`, `0`, `-120`) and `drain_ticks == 0` never panic or false-fire.
    for hz in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -120.0] {
        let mut rec = Recording::new((320.0, 240.0), hz);
        rec.frames = 6;
        rec.start = 1;
        rec.inputs.push((2, "tap".into()));
        rec.quiet_from = Some(2);
        rec.semantic_end = Some(6);
        rec.drain_ticks = 0;
        add_track(
            &mut rec,
            "card/label",
            None,
            (0..6).map(|k| (k, make_snap([10.0, 10.0, 80.0, 20.0], [10.0, 10.0, 80.0, 20.0], 1.0, 0))).collect(),
        );
        rec.watch_alpha(AlphaWitness::new("label"))
            .watch_raster_seam(RasterSeamSpec::new("label"));
        assert!((rec.dt_at(1) - 1.0 / 60.0).abs() < 1e-9);
        let findings = check(&rec);
        assert!(
            !findings.iter().any(|f| f.kind == "wake-after-drain"),
            "drain_ticks=0 must not fire wake-after-drain (hz={hz}): {findings:?}"
        );
        let roundtrip = check_json(&rec.to_json()).expect("round-trip non-finite hz JSON");
        assert_eq!(findings.len(), roundtrip.len());
    }
}
