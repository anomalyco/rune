//! Headless `Runtime` tests verifying `LoopSpec::rotation` rotates non-icon elements
//! (vector-shape busy rings, plain boxes, and containers with children) via `prop::ROTATION`,
//! while keeping icon leaves on the `RotationSlot` `loop_step` fast path.

use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::time::Duration;

use super::*;
use crate::el::icon;
use crate::render::KIND_GLYPH;
use crate::{Icon, LoopSpec, PaintCommand, Shape, canvas};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

static SPIN_ARC: Icon = Icon {
    name: "loop-rotation-spin-arc",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

fn busy_ring_shape() -> Shape {
    let arc: Vec<[f32; 2]> = (0..=16)
        .map(|k| {
            let a = k as f32 * TAU * 0.75 / 16.0;
            [12.0 + 9.0 * a.cos(), 12.0 + 9.0 * a.sin()]
        })
        .collect();
    Shape::new().stroke(arc, 2.0, Color::WHITE)
}

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn transform_for_fill_key(snap: &crate::FrameSnapshot, target_key: &str) -> Option<[f32; 6]> {
    let mut stack: Vec<Option<[f32; 6]>> = Vec::new();
    for cmd in &snap.commands {
        match cmd {
            PaintCommand::PushTransform(m) => stack.push(Some(*m)),
            PaintCommand::PushClip(_) | PaintCommand::PushOpacityGroup(_) => stack.push(None),
            PaintCommand::Pop => {
                stack.pop();
            }
            PaintCommand::Fill { key: Some(k), .. } if k.as_ref() == target_key => {
                return stack.iter().rev().find_map(|m| *m);
            }
            _ => {}
        }
    }
    None
}

#[test]
fn non_icon_rotation_loop_turns_shapes_boxes_and_containers_with_base_rotate_and_snapshot() {
    const BASE: f32 = 0.35;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(200.0, 200.0)
            .child(
                canvas(busy_ring_shape())
                    .key("ring")
                    .size(24.0, 24.0)
                    .looping(LoopSpec::rotation(1.0)),
            )
            .child(
                el().key("box")
                    .size(40.0, 40.0)
                    .fill(RED)
                    .looping(LoopSpec::rotation(1.0)),
            )
            .child(
                el().key("container")
                    .size(40.0, 40.0)
                    .rotate(BASE)
                    .looping(LoopSpec::rotation(2.0))
                    .child(el().key("child").size(20.0, 20.0).fill(BLUE)),
            )
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);

    assert!(rt.frame(0.0), "continuous non-icon rotation loops request frames");
    let commits0 = rt.stats.commits;
    assert!(approx(rt.presented_pose("ring").unwrap().rotation(), 0.0, 1e-5));
    assert!(approx(rt.presented_pose("box").unwrap().rotation(), 0.0, 1e-5));
    assert!(approx(rt.presented_pose("container").unwrap().rotation(), BASE, 1e-5));

    // Quarter turn on period 1.0 (ring & box -> +FRAC_PI_2); eighth turn on period 2.0 (container -> BASE + PI/4).
    let snap = rt.frame_snapshot(0.25);
    assert!(snap.animating);
    assert_eq!(rt.stats.commits, commits0, "spinning must not trigger view commits");
    assert!(approx(rt.presented_pose("ring").unwrap().rotation(), FRAC_PI_2, 1e-4));
    assert!(approx(rt.presented_pose("box").unwrap().rotation(), FRAC_PI_2, 1e-4));
    assert!(approx(rt.presented_pose("container").unwrap().rotation(), BASE + FRAC_PI_2 * 0.5, 1e-4));

    let box_tx = transform_for_fill_key(&snap.snapshot, "box")
        .expect("rotated plain box must emit PaintCommand::PushTransform");
    assert!(approx(box_tx[0], 0.0, 1e-3) && approx(box_tx[1], -1.0, 1e-3), "box transform: {box_tx:?}");
    assert!(approx(box_tx[2], 1.0, 1e-3) && approx(box_tx[3], 0.0, 1e-3), "box transform: {box_tx:?}");

    let child_tx = transform_for_fill_key(&snap.snapshot, "child")
        .expect("container child must inherit parent's PaintCommand::PushTransform");
    let expected = BASE + FRAC_PI_2 * 0.5;
    assert!(
        approx(child_tx[0], expected.cos(), 1e-3) && approx(child_tx[1], -expected.sin(), 1e-3),
        "container child transform: {child_tx:?}"
    );

    // Advance additional frames under strict PaintKeep checking: 0 mismatches.
    assert!(rt.frame(0.25));
    assert!(approx(rt.presented_pose("ring").unwrap().rotation(), PI, 1e-4));
    assert!(approx(rt.presented_pose("box").unwrap().rotation(), PI, 1e-4));
    assert!(approx(rt.presented_pose("container").unwrap().rotation(), BASE + FRAC_PI_2, 1e-4));
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn non_icon_rotation_loop_rotates_pointer_hit_testing() {
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        el().size(200.0, 200.0).child(
            el().key("bar")
                .absolute(50.0, 90.0)
                .size(100.0, 20.0)
                .fill(Color::WHITE)
                .looping(LoopSpec::rotation(1.0))
                .on_press(|presses: &mut u32| *presses += 1),
        )
    }

    let mut rt = Runtime::new(0u32, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // At t = 0.0 (horizontal 100x20 centered at (100, 100)): (135, 100) hits, (100, 135) misses.
    rt.pointer_down(100.0, 135.0);
    rt.pointer_up(100.0, 135.0);
    rt.frame(0.0);
    assert_eq!(rt.state, 0, "vertical arm misses unrotated horizontal bar");

    rt.pointer_down(135.0, 100.0);
    rt.pointer_up(135.0, 100.0);
    rt.frame(0.0);
    assert_eq!(rt.state, 1, "horizontal arm hits unrotated bar");

    // Rotate 90 deg CW: bar is now vertical (x in 90..110, y in 50..150).
    rt.frame(0.25);
    assert!(approx(rt.presented_pose("bar").unwrap().rotation(), FRAC_PI_2, 1e-4));

    rt.pointer_down(135.0, 100.0);
    rt.pointer_up(135.0, 100.0);
    rt.frame(0.0);
    assert_eq!(rt.state, 1, "old horizontal arm must miss after 90 deg turn");

    rt.pointer_down(100.0, 135.0);
    rt.pointer_up(100.0, 135.0);
    rt.frame(0.0);
    assert_eq!(rt.state, 2, "rotated vertical arm must hit after 90 deg turn");
}

#[test]
fn unrelated_commit_preserves_spin_and_removing_loop_springs_or_snaps_back() {
    const BASE: f32 = 0.2;

    struct State {
        spinning: bool,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut spinner = el().key("spinner").size(32.0, 32.0).fill(Color::WHITE).rotate(BASE);
        if s.spinning {
            spinner = spinner.looping(LoopSpec::rotation(1.0));
        }
        col()
            .size(120.0, 120.0)
            .child(spinner)
            .child(el().key("other").size(10.0, 10.0).opacity(if s.tick.is_multiple_of(2) { 1.0 } else { 0.5 }))
    }

    // 1. Unrelated commit mid-spin must not snap or start a spring back toward BASE.
    let mut rt = Runtime::new(State { spinning: true, tick: 0 }, view, (120.0, 120.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.frame(0.25);
    assert!(approx(rt.presented_pose("spinner").unwrap().rotation(), BASE + FRAC_PI_2, 1e-4));

    let commits_before = rt.stats.commits;
    rt.update(|s, _| s.tick += 1);
    assert!(rt.frame(0.0));
    assert_eq!(rt.stats.commits, commits_before + 1);
    assert!(
        approx(rt.presented_pose("spinner").unwrap().rotation(), BASE + FRAC_PI_2, 1e-4),
        "unrelated commit must preserve current spin angle"
    );

    // Next frame keeps advancing smoothly from the same phase.
    assert!(rt.frame(0.25));
    assert!(approx(rt.presented_pose("spinner").unwrap().rotation(), BASE + PI, 1e-4));
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // 2. Removing .looping(...) without tx.instant() springs smoothly back to BASE.
    rt.update(|s, _| s.spinning = false);
    assert!(rt.frame(0.0), "dropping loop starts a return spring");
    let right_after = rt.presented_pose("spinner").unwrap().rotation();
    assert!((right_after - BASE).abs() > 1.0, "must not snap immediately on normal commit: {right_after}");

    rt.frame(1.0 / 60.0);
    let mid = rt.presented_pose("spinner").unwrap().rotation();
    assert!(mid > BASE && mid < right_after, "spring must move smoothly toward BASE: {mid} vs {right_after}");

    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
    }
    assert!(approx(rt.presented_pose("spinner").unwrap().rotation(), BASE, 1e-3));

    // 3. Removing .looping(...) under tx.instant() snaps immediately to BASE.
    let mut instant_rt = Runtime::new(State { spinning: true, tick: 0 }, view, (120.0, 120.0), Env::new(true, 1.0));
    instant_rt.frame(0.0);
    instant_rt.frame(0.25);
    assert!(approx(instant_rt.presented_pose("spinner").unwrap().rotation(), BASE + FRAC_PI_2, 1e-4));
    instant_rt.update(|s, tx| {
        tx.instant();
        s.spinning = false;
    });
    assert!(!instant_rt.frame(0.0), "instant removal settles immediately");
    assert!(approx(instant_rt.presented_pose("spinner").unwrap().rotation(), BASE, 1e-5));
}

#[test]
fn reduced_motion_essential_fps_pacing_offscreen_sleep_and_icon_fast_path() {
    // 1. Reduce Motion holds 0.0 rad unless .essential(true) is set.
    fn reduced_view(essential: &bool, _: &mut Cx<bool>) -> El {
        el().size(100.0, 100.0).child(
            el().key("box")
                .size(24.0, 24.0)
                .fill(Color::WHITE)
                .looping(LoopSpec::rotation(1.0).essential(*essential)),
        )
    }

    let mut held = Runtime::new(false, reduced_view, (100.0, 100.0), Env::new(true, 1.0));
    held.set_system_reduced_motion(true);
    assert!(!held.frame(0.0), "non-essential rotation holds under reduced motion");
    assert_eq!(held.wake_deadline(), None);
    assert!(!held.frame(0.25));
    assert!(approx(held.presented_pose("box").unwrap().rotation(), 0.0, 1e-6));

    let mut essential = Runtime::new(true, reduced_view, (100.0, 100.0), Env::new(true, 1.0));
    essential.set_system_reduced_motion(true);
    assert!(essential.frame(0.0), "essential rotation stays active under reduced motion");
    assert!(essential.frame(0.25));
    assert!(approx(essential.presented_pose("box").unwrap().rotation(), FRAC_PI_2, 1e-4));

    // 2. .fps(30.0) arms wake_deadline() at 1/30 s and sleeps between ticks.
    fn paced_view(_: &(), _: &mut Cx<()>) -> El {
        el().size(100.0, 100.0).child(
            el().key("paced")
                .size(24.0, 24.0)
                .fill(Color::WHITE)
                .looping(LoopSpec::rotation(1.0).fps(30.0)),
        )
    }
    let mut paced = Runtime::new((), paced_view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(!paced.frame(0.0), "paced rotation sleeps between 30 Hz timer wakes");
    let dt = paced.wake_deadline().expect("30 Hz wake armed") - paced.clock;
    assert!((dt - 1.0 / 30.0).abs() < 1e-6, "expected 1/30 s wake, got {dt}");
    assert!(!paced.frame(1.0 / 30.0));
    assert!(approx(paced.presented_pose("paced").unwrap().rotation(), TAU / 30.0, 1e-4));

    // 3. Offscreen scrolled-out non-icon rotation loop arms zero wakes and does not animate.
    fn scrolled_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("sc")
            .size(100.0, 100.0)
            .scroll(ScrollSpec::default())
            .child(el().size(100.0, 300.0))
            .child(
                el().key("offscreen")
                    .size(24.0, 24.0)
                    .fill(Color::WHITE)
                    .looping(LoopSpec::rotation(1.0).fps(30.0)),
            )
    }
    let mut offscreen = Runtime::new((), scrolled_view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(!offscreen.frame(0.0), "offscreen non-icon rotation loop must not animate");
    assert_eq!(offscreen.wake_deadline(), None, "offscreen non-icon rotation loop must arm zero wakes");

    // 4. Icon leaf still takes the RotationSlot loop_step fast path without touching prop::ROTATION.
    fn icon_view(_: &(), _: &mut Cx<()>) -> El {
        el().size(80.0, 80.0).child(
            icon(&SPIN_ARC, 16.0)
                .key("spin-icon")
                .color(Color::WHITE)
                .looping(LoopSpec::rotation(1.0).fps(30.0)),
        )
    }
    let mut ic = Runtime::new((), icon_view, (80.0, 80.0), Env::new(true, 1.0));
    ic.wall_start = Some(crate::time::now());
    assert!(!ic.frame(0.0));
    let paint0 = ic.core().paint_count();
    let due = ic.wake_deadline().expect("icon rotation arms 30 Hz wake");
    ic.wall_start = Some(crate::time::now() - Duration::from_secs_f64(due + 0.001));
    let patched = ic.core_mut().loop_step(1.0 / 30.0).expect("icon leaf must keep RotationSlot loop_step fast path");
    assert_eq!(patched.len(), 1, "only the icon glyph instance is patched");
    assert_eq!(ic.core().paint_count(), paint0, "loop_step skips full paint");
    let glyph_turn = ic.instances.iter().find(|q| q.params[1] == KIND_GLYPH).expect("icon glyph").params[0];
    assert!(glyph_turn > 0.0, "icon glyph turned via fast path");
    assert!(approx(ic.presented_pose("spin-icon").unwrap().rotation(), 0.0, 1e-6));
    let icon_id = ic
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("spin-icon"))
        .expect("spin-icon node")
        .id;
    assert!(
        !ic.core().scene.store().has(icon_id, prop::ROTATION),
        "icon rotation must not write prop::ROTATION"
    );
}

#[test]
fn partially_visible_rotating_bar_spins_past_ninety_degrees_while_swept_offscreen_sleeps() {
    use std::f32::consts::FRAC_PI_4;

    fn bar_view((x, base): &(f32, f32), _: &mut Cx<(f32, f32)>) -> El {
        el().size(100.0, 100.0).child(
            el().key("bar")
                .absolute(*x, 40.0)
                .size(100.0, 20.0)
                .fill(Color::WHITE)
                .rotate(*base)
                .looping(LoopSpec::rotation(1.0)),
        )
    }

    // 100x20 bar at x=75 in a 100-wide viewport: center is (125, 50), swept radius ~50.99
    // (swept x in [74.01, 175.99]), so at 90 deg its instantaneous box [115, 135] is outside
    // the viewport yet it must keep scheduling frames and swing back into view at 180 deg.
    let mut partial = Runtime::new((75.0, 0.0), bar_view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(partial.frame(0.0), "partially visible bar starts animating");
    assert!(partial.frame(0.25), "bar at 90 deg must not freeze when swept circle intersects viewport");
    assert!(approx(partial.presented_pose("bar").unwrap().rotation(), FRAC_PI_2, 1e-4));
    assert!(partial.frame(0.25), "bar continues past 90 deg back into view at 180 deg");
    assert!(approx(partial.presented_pose("bar").unwrap().rotation(), PI, 1e-4));
    assert!(partial.frame(0.25), "bar continues through 270 deg");
    assert!(approx(partial.presented_pose("bar").unwrap().rotation(), 3.0 * FRAC_PI_2, 1e-4));

    // 100x20 bar at x=110 (center 160, swept x in [109.01, 210.99]) never enters [0, 100],
    // even at 45 deg, so it sleeps with zero wakes.
    let mut offscreen = Runtime::new((110.0, FRAC_PI_4), bar_view, (100.0, 100.0), Env::new(true, 1.0));
    assert!(!offscreen.frame(0.0), "genuinely offscreen swept circle must not animate");
    assert_eq!(offscreen.wake_deadline(), None, "genuinely offscreen swept circle must arm zero wakes");
}

#[test]
fn unrelated_instant_commit_does_not_snap_already_cooling_non_rotation_loop() {
    struct State {
        pulsing: bool,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut pulse = el().key("pulse").size(40.0, 40.0).fill(Color::WHITE);
        if s.pulsing {
            pulse = pulse.looping(LoopSpec::scale(1.0, 0.0, 0.5, 1.5));
        }
        col()
            .size(120.0, 120.0)
            .child(pulse)
            .child(el().key("other").size(10.0, 10.0).opacity(if s.tick.is_multiple_of(2) { 1.0 } else { 0.5 }))
    }

    let mut rt = Runtime::new(State { pulsing: true, tick: 0 }, view, (120.0, 120.0), Env::new(true, 1.0));
    assert!(rt.frame(0.0));
    assert!(rt.frame(0.5));
    assert!(approx(rt.presented_pose("pulse").unwrap().scale(), 1.5, 1e-3));

    // Drop the scale loop on an animated commit: begins cooling toward 1.0 over 0.18 s.
    rt.update(|s, _| s.pulsing = false);
    assert!(rt.frame(1.0 / 60.0));
    let cooling_before = rt.presented_pose("pulse").unwrap().scale();
    assert!(
        cooling_before > 1.05 && cooling_before < 1.5,
        "scale loop should be mid-cooldown: {cooling_before}"
    );

    // An unrelated tx.instant() commit must leave the already-cooling loop cooling undisturbed.
    rt.update(|s, tx| {
        tx.instant();
        s.tick += 1;
    });
    assert!(rt.frame(0.0), "already-cooling scale loop must keep cooling after unrelated tx.instant()");
    let cooling_after = rt.presented_pose("pulse").unwrap().scale();
    assert!(
        approx(cooling_after, cooling_before, 1e-3) && cooling_after > 1.05,
        "unrelated tx.instant() must not snap cooling scale to 1.0: before={cooling_before}, after={cooling_after}"
    );
}