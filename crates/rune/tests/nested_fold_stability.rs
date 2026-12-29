//! Nested fold-glide stability & sticky-lift torture suite modeling a 3-tier session timeline:
//! outer `virtual_rows` + `stick_bottom` + `ContextGroup` (`.fold_glide(0.20s)`) containing inner
//! `rows` (`Thought` `.fold_glide(0.20s)` + `sticky_top` + `keep_on_screen(head)` + optional
//! `Shell` rows) + external `Working` footer below `ContextGroup`.
//!
//! Guards against:
//! 1. External footer (`Working`) jumping or dropping offscreen when nested `hide_above` cuts fail
//!    to propagate to enclosing `shutting_fold()` tracks, or double-cutting when `Thought` is the
//!    final child of `ContextGroup`.
//! 2. Sibling rows (`Shell`) drifting, jittering ±1 px, or lurching at end-of-collapse.
//! 3. `Thought` sticky header upward ejection (`EndTakesOver` / `-lift` sticky_frame corruption)
//!    and 1–2 px clipped body text slivers peeking above `Thought`'s header at any DPI (`1×`–`2×`).

use rune::motion_gate::{self, Run};
use rune::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row, text};

const SCALES: [f32; 4] = [1.0, 1.25, 1.5, 2.0];
const RATES: [f64; 2] = [60.0, 120.0];
const THOUGHT_LINES: usize = 36;

#[derive(Clone, Copy)]
struct SessionTimeline {
    thought_open: bool,
    shell_count: usize,
    extra_body_h: f32,
}

fn thought_fold(open: bool, extra_body_h: f32) -> El {
    let head = row()
        .key("thought-head")
        .w_full()
        .h(28.0)
        .center_y()
        .fill(Color::WHITE)
        .sticky_top(28.0)
        .child(text("Thought").key("thought-title").color(Color::BLACK));
    let mut wrap = col().key("thought-wrap").w_full().pt(6.0).child(head);
    if open {
        let mut body = col().key("thought-body").w_full();
        for i in 0..THOUGHT_LINES {
            body = body.child(
                row()
                    .key(format!("thought-body-{i}"))
                    .w_full()
                    .h(28.0)
                    .center_y()
                    .child(text(format!("Reasoning step {i} inspecting nested folds")).color(Color::WHITE)),
            );
        }
        if extra_body_h > 0.0 {
            body = body.child(el().key("thought-body-extra").w_full().h(extra_body_h));
        }
        wrap = wrap.child(body);
    }
    col()
        .w_full()
        .fold_glide(rune_motion::Spring::new(0.20, 0.0))
        .child(wrap)
}

fn context_group(open: bool, shell_count: usize, extra_body_h: f32) -> El {
    let mut inner = col()
        .key("inner-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .child(thought_fold(open, extra_body_h).key("thought-row"));
    for i in 0..shell_count {
        inner = inner.child(
            row()
                .key(format!("shell-{i}"))
                .w_full()
                .h(32.0)
                .center_y()
                .child(text(format!("Shell command {i}")).key(format!("shell-text-{i}")).color(Color::WHITE)),
        );
    }
    let group_head = row()
        .key("group-head")
        .w_full()
        .h(28.0)
        .center_y()
        .fill(Color::WHITE)
        .sticky_top(0.0)
        .child(text("Context · steps").key("group-title").color(Color::BLACK));
    col()
        .w_full()
        .fold_glide(rune_motion::Spring::new(0.20, 0.0))
        .child(col().key("group-wrap").w_full().child(group_head).child(inner))
}

fn session_view(s: &SessionTimeline, _: &mut Cx<SessionTimeline>) -> El {
    let open = s.thought_open;
    let shell_count = s.shell_count;
    let extra_body_h = s.extra_body_h;
    let keys = ["history", "user", "context-group", "working"];
    let timeline = col()
        .key("timeline")
        .w_full()
        .whole_rows()
        .growth(GrowthSpec::default())
        .virtual_rows(
            keys.len(),
            120.0,
            move |_: &SessionTimeline, i| keys[i].into(),
            move |_: &SessionTimeline, i| match i {
                0 => el().w_full().h(1200.0),
                1 => col()
                    .w_full()
                    .h(68.0)
                    .fill(Color::WHITE)
                    .child(text("Check nested fold animation").key("user-text").color(Color::BLACK)),
                2 => context_group(open, shell_count, extra_body_h),
                _ => row()
                    .w_full()
                    .h(36.0)
                    .center_y()
                    .child(text("Working").key("working-text").color(Color::WHITE)),
            },
        );
    col()
        .key("viewport")
        .size(420.0, 560.0)
        .scroll(ScrollSpec::stick_bottom())
        .child(timeline)
}

fn find_el<'a>(els: &'a [rune::ElementInfo], key: &str) -> &'a rune::ElementInfo {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing live element `{key}`"))
}

fn run_nested_collapse_matrix(label: &str, shell_count: usize) {
    for scale in SCALES {
        let px_tol = 0.5 / scale;
        for fps in RATES {
            let rt = Runtime::new(
                SessionTimeline { thought_open: true, shell_count, extra_body_h: 0.0 },
                session_view,
                (420.0, 560.0),
                Env::new(true, scale),
            );
            let mut run = Run::new(rt, fps);
            run.idle(0.15);
            run.step();

            let base_els = run.rt.elements();
            let base_working = find_el(&base_els, "working");
            let base_working_y = base_working.rect[1];
            assert!(
                base_working.visible[3] >= 36.0 - px_tol,
                "{label} scale={scale} fps={fps}: Working starts visible, got {:?}",
                base_working.visible
            );
            let base_shells: Vec<f32> = (0..shell_count)
                .map(|i| {
                    let sh = find_el(&base_els, &format!("shell-{i}"));
                    assert!(
                        sh.visible[3] >= 32.0 - px_tol,
                        "{label} scale={scale} fps={fps}: shell-{i} starts visible"
                    );
                    sh.rect[1]
                })
                .collect();
            let base_head = find_el(&base_els, "thought-head");
            assert!(
                base_head.stuck > 400.0 && (base_head.rect[1] - 28.0).abs() * scale < 0.5,
                "{label} scale={scale} fps={fps}: Thought header must start deeply stuck at y=28, got {base_head:?}"
            );

            run.act("collapse thought", |rt| {
                rt.update(|s, tx| {
                    s.thought_open = false;
                    tx.keep_on_screen("thought-head");
                });
            });

            let frames = (fps * 0.9).round() as usize;
            let mut prev_head_y = base_head.rect[1];
            let mut settled = false;
            for f in 0..frames {
                let els = run.rt.elements();

                // 1. Working stays pinned with < 0.5 device px drift and never drops offscreen.
                let working = find_el(&els, "working");
                let working_drift_px = (working.rect[1] - base_working_y).abs() * scale;
                assert!(
                    working.visible[3] >= 36.0 - px_tol && working_drift_px < 0.5,
                    "{label} scale={scale} fps={fps} frame={f}: Working jumped from {base_working_y} to {} ({working_drift_px:.2} px), visible={:?}",
                    working.rect[1],
                    working.visible
                );

                // 2. Every Shell row stays within < 0.5 device px (zero drift, jitter, or lurch).
                for (i, &base_y) in base_shells.iter().enumerate() {
                    let sh = find_el(&els, &format!("shell-{i}"));
                    let drift_px = (sh.rect[1] - base_y).abs() * scale;
                    assert!(
                        drift_px < 0.5 && sh.visible[3] >= 32.0 - px_tol,
                        "{label} scale={scale} fps={fps} frame={f}: shell-{i} drifted from {base_y} to {} ({drift_px:.2} px), visible={:?}",
                        sh.rect[1],
                        sh.visible
                    );
                }

                // 3. Thought sticky header stays clamped (no upward ejection) and seals lifted body
                //    within < 0.5 device px even at 2x DPI (closing the 1 px blind spot).
                let head = find_el(&els, "thought-head");
                // `elements().visible` intersects unsnapped `drawn` against the snapped `clip[1]`
                // (which carries up to `0.50 px` resting grid phase `from_corr`).
                let vis_tol = (0.5 + 1e-2) / scale;
                assert!(
                    head.rect[1] >= 28.0 - px_tol
                        && head.rect[1] >= prev_head_y - px_tol
                        && head.visible[3] >= 28.0 - vis_tol,
                    "{label} scale={scale} fps={fps} frame={f}: thought-head ejected/clipped: prev={prev_head_y} cur={} visible={:?}",
                    head.rect[1],
                    head.visible
                );
                prev_head_y = head.rect[1];

                for b in els.iter().filter(|e| {
                    e.key.as_deref().is_some_and(|k| k.starts_with("thought-body-"))
                        && e.visible[3] * scale >= 0.5
                }) {
                    let peek_px = (head.rect[1] - b.visible[1]) * scale;
                    assert!(
                        peek_px < 0.5,
                        "{label} scale={scale} fps={fps} frame={f}: {:?} peeked {peek_px:.2} px above thought-head ({}) at visible={:?}",
                        b.key,
                        head.rect[1],
                        b.visible
                    );
                }

                if !run.rt.animating && f > 5 {
                    settled = true;
                }
                if f + 1 < frames {
                    run.step();
                }
            }
            assert!(settled, "{label} scale={scale} fps={fps}: nested fold collapse did not settle");

            // 4. Full motion_gate check across the entire recording (including `viewport` for scroll-fight).
            let findings = motion_gate::check(&run.rec);
            let bad: Vec<_> = findings
                .iter()
                .filter(|f| {
                    matches!(
                        f.kind,
                        "pixel-jitter"
                            | "pinned-tail-jitter"
                            | "fold-header-overlap"
                            | "scroll-fight"
                            | "jump"
                            | "reversal"
                            | "overshoot"
                            | "excursion"
                            | "ink-overlap"
                    ) && ["viewport", "working", "shell-", "thought-head", "thought-body", "group-head"]
                        .iter()
                        .any(|needle| f.element.contains(needle))
                })
                .collect();
            assert!(
                bad.is_empty(),
                "{label} scale={scale} fps={fps}: motion_gate reported regressions: {bad:#?}"
            );
        }
    }
}

#[test]
fn session_timeline_torture() {
    run_nested_collapse_matrix("with-shells", 4);
}

#[test]
fn session_timeline_final_child_thought_no_double_cut() {
    // Nested Thought as the final child of ContextGroup (0 Shell rows below Thought): both outer
    // ContextGroup and inner Thought satisfy `to <= header_bottom + 0.5`, so only the innermost
    // shutting fold may claim the held header and cut once, propagating once upward.
    run_nested_collapse_matrix("final-child", 0);
}

#[test]
fn session_timeline_nested_fold_passes_paint_keep_strict() {
    for shell_count in [4usize, 0] {
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let mut rt = Runtime::new(
                SessionTimeline { thought_open: true, shell_count, extra_body_h: 0.0 },
                session_view,
                (420.0, 560.0),
                Env::new(true, scale),
            );
            rt.set_paint_keep_strict(true);
            rt.frame(0.0);
            for _ in 0..6 {
                rt.frame(1.0 / 60.0);
                assert_eq!(
                    rt.paint_keep_mismatches(),
                    0,
                    "shells={shell_count} scale={scale}: pre-collapse PaintKeep mismatch"
                );
            }
            rt.update(|s, tx| {
                s.thought_open = false;
                tx.keep_on_screen("thought-head");
            });
            for f in 0..60 {
                rt.frame(if f == 0 { 0.0 } else { 1.0 / 60.0 });
                assert_eq!(
                    rt.paint_keep_mismatches(),
                    0,
                    "shells={shell_count} scale={scale} frame={f}: collapse PaintKeep mismatch"
                );
            }
            assert!(!rt.animating, "shells={shell_count} scale={scale}: settled after collapse");
        }
    }
}

#[test]
fn give_way_fractional_height_125x_no_post_settle_jump() {
    // Stuck-header give_way collapse at 1.25x DPI with fractional device-pixel fold heights
    // (both pinned share=1.0 and partially-scrolled 0 < share < 1.0): guards against
    // follow_keeps injecting moving give_way steps into SnapPhase::AnchorShift and against
    // RigidGlide releasing a 0.5-1.0 px settle shift after GrowTrack::moving() flips false.
    const SCALE: f32 = 1.25;
    for extra_body_h in [1.0_f32, 2.0, 3.0] {
        for scroll_up_pt in [0.0_f32, 40.0] {
            for fps in RATES {
                let mut rt = Runtime::new(
                    SessionTimeline { thought_open: true, shell_count: 4, extra_body_h },
                    session_view,
                    (420.0, 560.0),
                    Env::new(true, SCALE),
                );
                rt.set_font_smoothing(rune::FontSmoothing::WindfoilChromium);
                if scroll_up_pt > 0.0 {
                    rt.frame(0.0);
                    let target_y = 1942.0 + extra_body_h - scroll_up_pt;
                    rt.update(|_, tx| {
                        tx.scroll_to_instant("viewport", 0.0, target_y);
                    });
                    for _ in 0..6 {
                        rt.frame(1.0 / fps);
                    }
                }
                let mut run = Run::new(rt, fps);
                run.idle(0.15);
                run.step();

                let base_els = run.rt.elements();
                let base_head = find_el(&base_els, "thought-head");
                assert!(
                    base_head.stuck > 400.0,
                    "extra={extra_body_h} scroll_up={scroll_up_pt} fps={fps}: thought-head must start deeply stuck, got {base_head:?}"
                );
                let base_working_y = (scroll_up_pt == 0.0).then(|| find_el(&base_els, "working").rect[1]);

                run.act("collapse thought", |rt| {
                    rt.update(|s, tx| {
                        s.thought_open = false;
                        tx.keep_on_screen("thought-head");
                    });
                });

                let max_frames = (fps * 1.2).round() as usize;
                let mut settle_frame = None;
                for f in 0..max_frames {
                    if let Some(base_wy) = base_working_y {
                        let els = run.rt.elements();
                        let working = find_el(&els, "working");
                        let drift_px = (working.rect[1] - base_wy).abs() * SCALE;
                        assert!(
                            drift_px < 0.5,
                            "extra={extra_body_h} fps={fps} frame={f}: pinned Working drifted {drift_px:.2} px"
                        );
                    }
                    if !run.rt.animating && f > 5 {
                        settle_frame = Some(run.rec.frames - 1);
                        break;
                    }
                    run.step();
                }
                let settle_frame = settle_frame.unwrap_or_else(|| {
                    panic!("extra={extra_body_h} scroll_up={scroll_up_pt} fps={fps}: collapse did not settle")
                });
                for _ in 0..30 {
                    run.step();
                }

                let findings = motion_gate::check(&run.rec);
                let bad: Vec<_> = findings
                    .iter()
                    .filter(|f| {
                        matches!(
                            f.kind,
                            "pixel-jitter"
                                | "pinned-tail-jitter"
                                | "fold-header-overlap"
                                | "scroll-fight"
                                | "jump"
                                | "reversal"
                                | "overshoot"
                                | "excursion"
                                | "ink-overlap"
                        ) && ["viewport", "user", "working", "shell-", "thought-head", "thought-body", "group-head"]
                            .iter()
                            .any(|needle| f.element.contains(needle))
                    })
                    .collect();
                assert!(
                    bad.is_empty(),
                    "extra={extra_body_h} scroll_up={scroll_up_pt} fps={fps}: motion_gate reported regressions: {bad:#?}"
                );

                let last_frame = run.rec.frames - 1;
                assert!(settle_frame >= 5, "expected at least 5 active frames before settle_frame={settle_frame}");
                let window_start = settle_frame - 5;

                // Assert strict box_px stability across the active-to-settled window (f_settle-5..=f_settle+30)
                // without silently skipping missing samples.
                for suffix in ["/user", "/group-head", "/thought-head"] {
                    let track = run
                        .rec
                        .tracks
                        .iter()
                        .find(|t| t.path.ends_with(suffix))
                        .unwrap_or_else(|| panic!("missing box track ending with `{suffix}`"));
                    let sp = track
                        .paint_at(settle_frame)
                        .unwrap_or_else(|| panic!("missing paint at settle_frame={settle_frame} for `{suffix}`"));
                    let settle_y = sp.box_px.unwrap_or_else(|| panic!("missing box_px at settle_frame for `{suffix}`"))[1];
                    let settle_exact_y = sp.exact_px.unwrap_or_else(|| panic!("missing exact_px at settle_frame for `{suffix}`"))[1];

                    let mut prev = None::<(f32, f32)>;
                    let mut checked_pre_settle = 0usize;
                    for f in window_start..=last_frame {
                        let p = track
                            .paint_at(f)
                            .unwrap_or_else(|| panic!("missing paint at frame={f} for `{suffix}`"));
                        let y = p.box_px.unwrap_or_else(|| panic!("missing box_px at frame={f} for `{suffix}`"))[1];
                        let ex = p.exact_px.unwrap_or_else(|| panic!("missing exact_px at frame={f} for `{suffix}`"))[1];
                        if let Some((py, pex)) = prev {
                            let step_err = ((y - py) - (ex - pex)).abs();
                            assert!(
                                step_err < 0.10,
                                "extra={extra_body_h} scroll_up={scroll_up_pt} fps={fps} `{suffix}` box step jump at {f}: box {py}->{y}, exact {pex}->{ex} (err={step_err:.3} px)"
                            );
                        }
                        if f < settle_frame {
                            checked_pre_settle += 1;
                            if (ex - settle_exact_y).abs() < 0.05 {
                                assert!(
                                    (y - settle_y).abs() < 0.10,
                                    "extra={extra_body_h} scroll_up={scroll_up_pt} fps={fps} `{suffix}` post-stillness box jump {f}->{settle_frame}: {y} -> {settle_y}"
                                );
                            }
                        } else {
                            assert!(
                                (y - settle_y).abs() < 1e-4,
                                "extra={extra_body_h} scroll_up={scroll_up_pt} fps={fps} `{suffix}` post-settle box jump at {f} (settle={settle_frame}): {settle_y} -> {y}"
                            );
                        }
                        prev = Some((y, ex));
                    }
                    assert_eq!(checked_pre_settle, 5, "expected 5 pre-settle box samples for `{suffix}`");
                }

                // Assert strict glyph bounds AND per-glyph origins across f_settle-5..=f_settle+30
                // on both rows above the fold and pinned-tail rows below the fold.
                for suffix in ["/user-text", "/group-title", "/thought-title", "/shell-text-0", "/working-text"] {
                    let track = run
                        .rec
                        .tracks
                        .iter()
                        .find(|t| t.path.ends_with(suffix))
                        .unwrap_or_else(|| panic!("missing glyph track ending with `{suffix}`"));
                    let sp = track
                        .paint_at(settle_frame)
                        .unwrap_or_else(|| panic!("missing paint at settle_frame={settle_frame} for `{suffix}`"));
                    let sg = sp.glyph_px.as_ref().unwrap_or_else(|| panic!("missing glyph_px at settle_frame for `{suffix}`"));
                    assert!(!sg.origins.is_empty(), "empty glyph origins at settle_frame for `{suffix}`");
                    let settle_y = sg.bounds[1];
                    let settle_exact_y = sp.exact_px.unwrap_or_else(|| panic!("missing exact_px at settle_frame for `{suffix}`"))[1];

                    let mut prev = None::<(f32, f32)>;
                    let mut checked_pre_settle = 0usize;
                    for f in window_start..=last_frame {
                        let p = track
                            .paint_at(f)
                            .unwrap_or_else(|| panic!("missing paint at frame={f} for `{suffix}`"));
                        let g = p.glyph_px.as_ref().unwrap_or_else(|| panic!("missing glyph_px at frame={f} for `{suffix}`"));
                        assert_eq!(g.origins.len(), sg.origins.len(), "glyph count changed at frame={f} for `{suffix}`");
                        let y = g.bounds[1];
                        let ex = p.exact_px.unwrap_or_else(|| panic!("missing exact_px at frame={f} for `{suffix}`"))[1];
                        if let Some((py, pex)) = prev {
                            // Allow up to 0.25 px GLIDE_PHASES=4 bucket rounding during active motion,
                            // while catching any >= 0.50-1.00 px settle pop.
                            let step_err = ((y - py) - (ex - pex)).abs();
                            assert!(
                                step_err < 0.30,
                                "extra={extra_body_h} scroll_up={scroll_up_pt} fps={fps} `{suffix}` glyph step jump at {f}: glyph {py}->{y}, exact {pex}->{ex} (err={step_err:.3} px)"
                            );
                        }
                        if f < settle_frame {
                            checked_pre_settle += 1;
                            if (ex - settle_exact_y).abs() < 0.05 {
                                assert!(
                                    (y - settle_y).abs() < 0.10,
                                    "extra={extra_body_h} scroll_up={scroll_up_pt} fps={fps} `{suffix}` post-stillness glyph bounds jump {f}->{settle_frame}: {y} -> {settle_y}"
                                );
                                for (k, (cur, settled)) in g.origins.iter().zip(sg.origins.iter()).enumerate() {
                                    assert!(
                                        (cur[1] - settled[1]).abs() < 0.10,
                                        "extra={extra_body_h} scroll_up={scroll_up_pt} fps={fps} `{suffix}` glyph[{k}] post-stillness jump {f}->{settle_frame}: {} -> {}",
                                        cur[1],
                                        settled[1]
                                    );
                                }
                            }
                        } else {
                            assert!(
                                (y - settle_y).abs() < 1e-4,
                                "extra={extra_body_h} scroll_up={scroll_up_pt} fps={fps} `{suffix}` post-settle glyph bounds jump at {f}: {settle_y} -> {y}"
                            );
                            for (k, (cur, settled)) in g.origins.iter().zip(sg.origins.iter()).enumerate() {
                                assert!(
                                    (cur[1] - settled[1]).abs() < 1e-4,
                                    "extra={extra_body_h} scroll_up={scroll_up_pt} fps={fps} `{suffix}` glyph[{k}] post-settle jump at {f}: {} -> {}",
                                    cur[1],
                                    settled[1]
                                );
                            }
                        }
                        prev = Some((y, ex));
                    }
                    assert_eq!(checked_pre_settle, 5, "expected 5 pre-settle glyph samples for `{suffix}`");
                }
            }
        }
    }
}

#[test]
fn folding_card_keeps_its_inset_and_only_feathers_hidden_content() {
    use rune::Spring;
    use rune::render::{Instance, Kind, SpatialNode, unpack_fade};

    fn resolve_clip_fade(nodes: &[SpatialNode], i: &Instance) -> ([f32; 4], [f32; 4]) {
        let mut clip = i.clip;
        let mut fade = unpack_fade(i.fade).0;
        let mut sid = usize::from(i.spatial_id());
        if let Some(sn) = (sid != 0).then(|| nodes.get(sid)).flatten() {
            let [dx, dy] = sn.offset;
            clip = [
                (clip[0] + dx).max(sn.clip[0]),
                (clip[1] + dy).max(sn.clip[1]),
                (clip[2] + dx).min(sn.clip[2]),
                (clip[3] + dy).min(sn.clip[3]),
            ];
        }
        for _ in 0..4 {
            let Some(sn) = (sid != 0).then(|| nodes.get(sid)).flatten() else { break };
            let sw = unpack_fade(sn.fade).0;
            for e in 0..4 {
                if sw[e].abs() > fade[e].abs() { fade[e] = sw[e]; }
            }
            sid = ((sn.meta >> 8) & 0xFF) as usize;
        }
        (clip, fade)
    }

    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let content = el().w_full().h(320.0).fill(Color::WHITE);
        let viewport = col().key("viewport").w_full().h(120.0).scroll(ScrollSpec { stick_bottom: false })
            .growth_card(7.0, 0.0).clip_fade(4.0, 0.0, 4.0, 10.0).clip_fade_while_moving().child(content);
        let card = col().key("card").w_full().h(122.0).padding(1.0).radius(6.0).fill(Color::BLACK)
            .growth_card(6.0, 0.0).child(viewport);
        let slot = col().w_full().h(if *open { 162.0 } else { 0.0 }).child(col().w_full().pt(10.0).child(card));
        let row = col().key("fold").w_full().fold_glide(Spring::new(0.2, 0.0)).fold_feather(24.0)
            .clip_soft(0.0).child(el().w_full().h(28.0)).child(slot);
        col().w_full().growth(GrowthSpec::default()).child(row)
    }
    let mut rt = Runtime::new(true, view, (260.0, 320.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let mut moving = [0; 2];
    for (open, ticks) in [(false, 9), (true, 60), (false, 55), (true, 60)] {
        rt.update(move |s, _| *s = open);
        for tick in 0..ticks {
            rt.frame(1.0 / 120.0);
            let rows = rt.elements();
            let at = |key: &str| rows.iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
            let row = at("fold");
            let card = at("card");
            let available = row[3] - 28.0 - 10.0 - 6.0;
            if available < 5.0 { continue; }
            let nodes = rt.spatial_nodes();
            let ink = rt.instances.iter().find(|i| i.kind() == Some(Kind::Rect) && i.fill[0] > 0.95).unwrap();
            let rim = rt.instances.iter().find(|i| i.kind() == Some(Kind::Rect) && i.radii[0] > 0.0).unwrap();
            let (ink_clip, ink_fade) = resolve_clip_fade(nodes, ink);
            let (rim_clip, rim_fade) = resolve_clip_fade(nodes, rim);
            assert_eq!(rim_fade[3], 0.0, "faded rim at {tick}");
            assert!(rim_clip[3] <= 2.0 * (row[1] + row[3]) + 0.5 || available >= 122.0);
            let [left, _, right, bottom_fade] = ink_fade;
            assert_eq!([left, right], [8.0, 8.0]);
            let fade = bottom_fade / 2.0;
            let bottom = (row[1] + row[3] - 6.0).min(card[1] + 122.0);
            assert!((card[1] + card[3] - bottom).abs() <= 0.51, "open={open} tick={tick}: {card:?} vs {row:?}");
            assert!((ink_clip[3] / 2.0 - (bottom - 1.0)).abs() <= 0.51);
            let expected = (122.0 - available).clamp(0.0, 10.0);
            assert!((fade - expected).abs() <= 0.51, "open={open} tick={tick}: {fade} vs {expected}");
            if expected >= 8.0 { moving[usize::from(open)] += 1; }
            if tick == 59 { assert_eq!(fade, 0.0); }
        }
    }
    assert!(moving.iter().all(|&ticks| ticks >= 4), "{moving:?}");
}

#[test]
fn a_new_step_rides_the_group_while_it_is_opening() {
    fn view(count: &usize, _: &mut Cx<usize>) -> El {
        let spring = rune::Spring::new(0.20, 0.0);
        let mut group = col().key("group").w_full().fold_glide(spring)
            .child(el().w_full().h(39.0));
        if *count > 0 {
            let mut steps = col().key("steps").w_full().growth(GrowthSpec::default());
            for i in 0..*count {
                steps = steps.child(col().key(format!("step-{i}")).w_full().fold_glide(spring)
                    .child(el().w_full().h(32.0)));
            }
            group = group.child(steps);
        }
        col().size(360.0, 440.0).scroll(ScrollSpec::stick_bottom()).child(
            col().w_full().growth(GrowthSpec::default())
                .child(group).child(el().key("status").w_full().h(24.0)),
        )
    }

    // A third step arrives 13 ticks into a two-step disclosure. The group
    // must keep opening while the step grows, not reveal it all at once.
    let mut rt = Runtime::new(0, view, (360.0, 440.0), Env::new(true, 2.0));
    rt.set_system_reduced_motion(false);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.update(|count, tx| { *count = 2; tx.animated(); });
    let mut last = 39.0;
    let mut peak = (0.0_f32, 0);
    for tick in 0..100 {
        if tick == 13 {
            rt.update(|count, tx| { *count = 3; tx.animated(); });
        }
        rt.frame(1.0 / 120.0);
        let shown = find_el(&rt.elements(), "status").rect[1];
        assert!(shown >= last - 0.01, "tick {tick}: {last} -> {shown}");
        if shown - last > peak.0 { peak = (shown - last, tick); }
        assert_eq!(rt.paint_keep_mismatches(), 0);
        last = shown;
    }
    assert!((last - 135.0).abs() < 0.01, "group ended at {last}");
    assert!(peak.0 < 8.0, "group jumped {} pt at tick {}", peak.0, peak.1);
}

#[test]
fn shrinking_a_step_inside_an_opening_group_does_not_reveal_the_group() {
    fn view(height: &u32, _: &mut Cx<u32>) -> El {
        let spring = rune::Spring::new(0.20, 0.0);
        let mut group = col().key("group").w_full().fold_glide(spring)
            .child(el().w_full().h(30.0));
        if *height > 0 {
            let step = col().key("step").w_full().fold_glide(spring)
                .child(el().w_full().h(*height as f32));
            group = group.child(col().key("steps").w_full().growth(GrowthSpec::default()).child(step));
        }
        col().size(360.0, 440.0).scroll(ScrollSpec::stick_bottom()).child(
            col().w_full().growth(GrowthSpec::default())
                .child(group).child(el().key("status").w_full().h(24.0)),
        )
    }

    // The step's placeholder is taller than the result. It shrinks by 80 pt
    // while less than 80 pt of the enclosing disclosure has been revealed.
    let mut rt = Runtime::new(0, view, (360.0, 440.0), Env::new(true, 2.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    rt.update(|h, tx| { *h = 160; tx.animated(); });
    for _ in 0..3 { rt.frame(1.0 / 120.0); }
    let before = find_el(&rt.elements(), "status").rect[1];
    assert!((30.0..80.0).contains(&before), "group at {before}");
    rt.update(|h, tx| { *h = 80; tx.animated(); });
    rt.frame(0.0);
    let after = find_el(&rt.elements(), "status").rect[1];
    assert!((after - before).abs() < 0.1, "zero-time group jump: {before} -> {after}");
    for _ in 0..120 { rt.frame(1.0 / 120.0); }
    let end = find_el(&rt.elements(), "status").rect[1];
    assert!((end - 110.0).abs() < 0.1, "group landed at {end}");
}
