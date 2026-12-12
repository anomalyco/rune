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
}

fn thought_fold(open: bool) -> El {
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
        wrap = wrap.child(body);
    }
    col()
        .w_full()
        .fold_glide(rune_motion::Spring::new(0.20, 0.0))
        .child(wrap)
}

fn context_group(open: bool, shell_count: usize) -> El {
    let mut inner = col()
        .key("inner-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .child(thought_fold(open).key("thought-row"));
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
                    .child(text("Check nested fold animation").color(Color::BLACK)),
                2 => context_group(open, shell_count),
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
                SessionTimeline { thought_open: true, shell_count },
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
                SessionTimeline { thought_open: true, shell_count },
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