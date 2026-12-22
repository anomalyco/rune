//! Deterministic unit tests for [`Runtime::step_headless`] (`#7882`): zero atlas rasterization,
//! exact geometry/hit-testing/`clip_rounded` parity with [`Runtime::frame_snapshot`], TUI idle
//! skip and exit/spring landing semantics, same-size `Pixels::set()`, animated SVG wake across
//! `frame_snapshot`, versioned-shape settling, and GPU `PaintKeep` preservation.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::render::Instance;
use crate::time::{SystemTime, UNIX_EPOCH};
use crate::{
    Color, Cx, El, Env, Icon, LiveShape, Pick, Pixels, Runtime, ScrollSpec, SecretInput,
    SecretVisibility, Shape, TextEdit, TextStyle, Transition, Tx, WakeKey, canvas_live, col, el,
    icon, row, secret_input, text, text_input,
};

const DT: f64 = 1.0 / 60.0;

fn elem_geom<S: 'static>(rt: &Runtime<S>) -> Vec<(Option<String>, [f32; 4], [f32; 4], [f32; 4])> {
    rt.elements()
        .into_iter()
        .map(|e| (e.key, e.rect, e.visible, e.inset))
        .collect()
}

fn instance_bytes(list: &[Instance]) -> Vec<u8> {
    bytemuck::cast_slice::<Instance, u8>(list).to_vec()
}

#[test]
fn zero_atlas_rasterization_and_geometry_hit_clip_rounded_parity() {
    struct State {
        edit: TextEdit,
        drawn: Rc<Cell<Option<[f32; 4]>>>,
        visible_events: Rc<Cell<u32>>,
        hovered: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let drawn = Rc::clone(&s.drawn);
        let vis = Rc::clone(&s.visible_events);
        col()
            .key("root")
            .size(320.0, 220.0)
            .fill(Color::BLACK)
            .child(
                // 8 pt border + clip_rounded: child hit_clip must inset by exact border_inset.
                el().key("rounded_card")
                    .size(120.0, 80.0)
                    .fill(Color { r: 0.15, g: 0.15, b: 0.2, a: 1.0 })
                    .border(8.0, Color::WHITE)
                    .clip_rounded(12.0)
                    .on_drawn_layout(move |_: &mut State, r| drawn.set(Some(r)))
                    .on_visible(move |_: &mut State, seen, _| {
                        if seen {
                            vis.set(vis.get() + 1);
                        }
                    })
                    .child(
                        el().key("clipped_btn")
                            .absolute(0.0, 0.0)
                            .size(120.0, 80.0)
                            .fill(Color { r: 0.2, g: 0.5, b: 0.9, a: 1.0 })
                            .on_hover(|st: &mut State| st.hovered = true)
                            .on_press(|_: &mut State| {}),
                    ),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("editor")
                    .size(200.0, 32.0)
                    .fill(Color { r: 0.1, g: 0.1, b: 0.1, a: 1.0 })
                    .on_edit(|st: &mut State| &mut st.edit),
            )
            .child(
                col()
                    .key("scroller")
                    .size(200.0, 60.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().key("row0").size(200.0, 40.0).fill(Color::WHITE))
                    .child(el().key("row1").size(200.0, 40.0).fill(Color::WHITE))
                    .child(el().key("row2").size(200.0, 40.0).fill(Color::WHITE)),
            )
            .child(
                text("Zero-raster headline")
                    .key("headline")
                    .font(TextStyle::new(16.0, 600.0))
                    .color(Color::WHITE),
            )
    }

    let make = || {
        let mut edit = TextEdit::new("hello world");
        edit.focused = true;
        let drawn = Rc::new(Cell::new(None));
        let vis = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            State {
                edit,
                drawn: Rc::clone(&drawn),
                visible_events: Rc::clone(&vis),
                hovered: false,
            },
            view,
            (320.0, 220.0),
            Env::new(true, 2.0),
        );
        rt.window_focus(true);
        (rt, drawn, vis)
    };

    let (mut rt_step, drawn_step, vis_step) = make();
    let (mut rt_snap, drawn_snap, vis_snap) = make();

    assert!(rt_step.step_headless(0.0), "initial step_headless must report changed");
    let _ = rt_snap.frame_snapshot(0.0);

    assert_eq!(rt_step.core().text.atlas.rasterized(), 0, "step_headless must not rasterize glyphs");
    assert!(rt_step.core().instances.is_empty(), "step_headless must emit zero GPU instances");
    assert!(rt_step.core().paint.caret_blink_seen, "focused text_input must mark caret_blink_seen");
    assert_eq!(elem_geom(&rt_step), elem_geom(&rt_snap), "element geometry must match frame_snapshot");
    assert_eq!(rt_step.ime_area(), rt_snap.ime_area(), "ime_area must match frame_snapshot");
    assert!(rt_step.ime_area().is_some(), "focused input must publish ime_area");
    assert_eq!(drawn_step.get(), drawn_snap.get(), "on_drawn_layout must match frame_snapshot on initial frame");
    assert_eq!(vis_step.get(), vis_snap.get(), "on_visible must match frame_snapshot on initial frame");
    // `report_drawn` and `report_visible` enqueue reports at the end of `step_motion` for the next frame.
    assert!(rt_step.step_headless(0.0), "observer delivery step_headless must report changed");
    let _ = rt_snap.frame_snapshot(0.0);
    assert_eq!(rt_step.core().text.atlas.rasterized(), 0, "step_headless must not rasterize glyphs");
    assert!(rt_step.core().instances.is_empty(), "step_headless must emit zero GPU instances");
    assert_eq!(drawn_step.get(), drawn_snap.get(), "on_drawn_layout must match frame_snapshot");
    assert!(drawn_step.get().is_some(), "on_drawn_layout must fire during step_headless");
    assert_eq!(vis_step.get(), vis_snap.get(), "on_visible must match frame_snapshot");
    assert!(vis_step.get() >= 1, "on_visible must fire during step_headless");

    // Interactive hit-testing inside vs on the 8 pt rounded border must match frame_snapshot bit-for-bit.
    let pick = Pick::new().interactive(true);
    for (x, y) in [(3.0, 40.0), (40.0, 3.0), (20.0, 20.0), (60.0, 40.0), (116.0, 40.0)] {
        assert_eq!(
            rt_step.elements_at_with(x, y, pick),
            rt_snap.elements_at_with(x, y, pick),
            "interactive hit-test at ({x}, {y}) must match frame_snapshot"
        );
    }
    assert!(
        rt_step.elements_at_with(3.0, 40.0, pick).is_empty(),
        "point on 8 pt clip_rounded border must not hit clipped child"
    );
    assert_eq!(
        rt_step.elements_at_with(20.0, 20.0, pick).first().and_then(|p| p.key()),
        Some("clipped_btn"),
        "point inside 8 pt border inset must hit clipped_btn"
    );

    // Hover + keep_on_screen advance identically under step_headless with zero rasterization.
    rt_step.pointer_move(24.0, 24.0);
    rt_snap.pointer_move(24.0, 24.0);
    rt_step.update(|_, tx| tx.keep_on_screen("row2"));
    rt_snap.update(|_, tx| tx.keep_on_screen("row2"));
    assert!(rt_step.step_headless(DT));
    let _ = rt_snap.frame_snapshot(DT);
    assert_eq!(rt_step.core().text.atlas.rasterized(), 0);
    assert!(rt_step.core().instances.is_empty());
    assert_eq!(rt_step.state.hovered, rt_snap.state.hovered);
    assert!(rt_step.state.hovered, "hover callback must fire under step_headless");
    assert_eq!(elem_geom(&rt_step), elem_geom(&rt_snap));
}

#[test]
fn secret_input_skips_masked_snapshot_rebuild_pass() {
    struct State {
        secret: SecretInput,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .size(240.0, 80.0)
            .fill(Color::BLACK)
            .child(
                secret_input(&s.secret, TextStyle::new(14.0, 400.0))
                    .key("pw")
                    .size(200.0, 32.0),
            )
    }

    let secret = SecretInput::new("super-secret-value")
        .single_line()
        .with_visibility(SecretVisibility::Revealed);
    let mut rt = Runtime::new(State { secret }, view, (240.0, 80.0), Env::new(true, 1.0));

    assert!(rt.step_headless(0.0));
    assert_eq!(
        rt.core().tree.build_gen,
        1,
        "step_headless must not run rebuild_masked_snapshot() second build pass"
    );
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert!(rt.core().instances.is_empty());
}

#[test]
fn tui_loop_idle_skip_mutation_and_exit_landing_frame() {
    struct State {
        show: bool,
        label: &'static str,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col()
            .key("root")
            .size(240.0, 140.0)
            .fill(Color::BLACK)
            .child(
                text(s.label)
                    .key("lbl")
                    .font(TextStyle::new(14.0, 400.0))
                    .color(Color::WHITE),
            );
        if s.show {
            root = root.child(
                el().key("toast")
                    .size(120.0, 32.0)
                    .fill(Color::WHITE)
                    .transition(Transition::offset(0.0, 16.0)),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State { show: true, label: "idle" },
        view,
        (240.0, 140.0),
        Env::new(true, 1.0),
    );

    // 1. Cold step -> frame_snapshot(0.0) -> quiet step skips build() in O(1).
    assert!(rt.step_headless(0.0));
    let _snap0 = rt.frame_snapshot(0.0);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    let bg_after_snap = rt.core().tree.build_gen;
    let skips0 = rt.core().idle_skip_counts().0;

    assert!(
        !rt.step_headless(DT),
        "quiet step_headless immediately after frame_snapshot(0.0) must return false"
    );
    assert_eq!(rt.core().tree.build_gen, bg_after_snap);
    assert_eq!(rt.core().idle_skip_counts().0, skips0 + 1);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);

    // 2. State mutation (no animation) returns true, then frame_snapshot, then quiet skip.
    rt.update(|s, _| s.label = "updated");
    assert!(rt.step_headless(DT), "state mutation must return true");
    let _snap1 = rt.frame_snapshot(0.0);
    let bg1 = rt.core().tree.build_gen;
    assert!(!rt.step_headless(DT), "quiet step after post-mutation snapshot must return false");
    assert_eq!(rt.core().tree.build_gen, bg1);

    // 3. Exit animation: returns true on every frame INCLUDING the final landing frame where
    //    `animating` flips `true -> false`, then false once at rest.
    rt.update(|s, _| s.show = false);
    assert!(rt.step_headless(DT), "first exit animation frame must return true");
    assert!(rt.core().animating, "exit transition should be animating");

    let mut saw_landing = false;
    for _ in 0..240 {
        let prev_anim = rt.core().animating;
        let changed = rt.step_headless(DT);
        if prev_anim && !rt.core().animating {
            assert!(
                changed,
                "final landing frame (animating true -> false) must still return changed == true"
            );
            saw_landing = true;
            break;
        }
        assert!(changed, "in-flight exit frame must return true");
    }
    assert!(saw_landing, "exit animation must settle within 4 seconds");

    let _snap_landed = rt.frame_snapshot(0.0);
    let bg_landed = rt.core().tree.build_gen;
    assert!(!rt.step_headless(DT), "first quiet step after landed exit snapshot must return false");
    assert_eq!(rt.core().tree.build_gen, bg_landed);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert!(rt.core().instances.is_empty());
}

#[test]
fn gpu_paint_keep_preserved_across_quiet_step_headless_and_rebuilt_after_mutation() {
    struct State {
        count: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .size(220.0, 120.0)
            .fill(Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 })
            .child(
                row()
                    .key("card")
                    .size(180.0, 48.0)
                    .fill(Color { r: 0.2, g: 0.25, b: 0.35, a: 1.0 })
                    .border(2.0, Color::WHITE)
                    .radius(8.0)
                    .child(
                        text(format!("count={}", s.count))
                            .key("lbl")
                            .font(TextStyle::new(14.0, 500.0))
                            .color(Color::WHITE),
                    ),
            )
    }

    let mut rt = Runtime::new(State { count: 0 }, view, (220.0, 120.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(State { count: 0 }, view, (220.0, 120.0), Env::new(true, 1.0));

    assert!(!rt.frame(0.0));
    // Prime `fresh` with the same initial `count = 0` frame so both runtimes share identical
    // glyph-atlas allocation history before comparing rebuilt GPU instances for `count = 42`.
    assert!(!fresh.frame(0.0));
    assert!(!rt.core().instances.is_empty());
    assert!(!rt.core().paint.keep.or_init().off_once);
    assert!(!rt.core().paint.fast.or_init().headless_geom_only);
    let gpu_bytes0 = instance_bytes(&rt.core().instances);
    let bg0 = rt.core().tree.build_gen;
    let skips0 = rt.core().idle_skip_counts().0;

    // Quiet step_headless must skip build(), leave off_once == false and GPU instances intact.
    assert!(!rt.step_headless(DT), "quiet step_headless after GPU frame must return false");
    assert_eq!(rt.core().tree.build_gen, bg0);
    assert_eq!(rt.core().idle_skip_counts().0, skips0 + 1);
    assert!(!rt.core().paint.keep.or_init().off_once, "quiet step_headless must not invalidate PaintKeep");
    assert!(!rt.core().paint.fast.or_init().headless_geom_only);
    assert_eq!(instance_bytes(&rt.core().instances), gpu_bytes0);

    // Subsequent quiet GPU frame must still skip in O(1) with identical instances.
    assert!(!rt.frame(DT));
    assert_eq!(rt.core().tree.build_gen, bg0);
    assert_eq!(rt.core().idle_skip_counts().0, skips0 + 2);
    assert_eq!(instance_bytes(&rt.core().instances), gpu_bytes0);

    // Mutating step_headless runs geometry-only build(), invalidating PaintKeep for GPU recovery.
    rt.update(|s, tx| {
        s.count = 42;
        tx.instant();
    });
    fresh.update(|s, tx| {
        s.count = 42;
        tx.instant();
    });
    assert!(rt.step_headless(DT));
    assert!(rt.core().instances.is_empty());
    assert!(rt.core().paint.keep.or_init().off_once);
    assert!(rt.core().paint.fast.or_init().headless_geom_only);

    // Next GPU frame(0.0) must rebuild bit-identical GPU instances.
    assert!(!rt.frame(0.0));
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    assert!(!fresh.frame(0.0));
    assert!(!rt.core().paint.fast.or_init().headless_geom_only);
    assert!(!rt.core().instances.is_empty());
    assert_eq!(
        instance_bytes(&rt.core().instances),
        instance_bytes(&fresh.core().instances),
        "GPU frame after mutating step_headless must rebuild bit-identical instances"
    );
}

#[test]
fn same_size_pixels_set_triggers_rebuild_after_step_headless_and_frame_snapshot() {
    let red = [255u8, 0, 0, 255].repeat(16);
    let green = [0u8, 255, 0, 255].repeat(16);
    let blue = [0u8, 0, 255, 255].repeat(16);
    let pixels = Pixels::from_rgba(4, 4, red);

    let mut rt = Runtime::new(
        pixels.clone(),
        |px, _| el().key("img").size(32.0, 32.0).pixels(px),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );

    assert!(rt.step_headless(0.0));
    assert!(!rt.step_headless(DT), "unchanged Pixels must idle-skip");

    // Same-size mutation after step_headless must NOT idle-skip.
    pixels.set(4, 4, green);
    let bg_before = rt.core().tree.build_gen;
    assert!(rt.step_headless(DT), "same-size Pixels::set() after step_headless must return true");
    assert!(rt.core().tree.build_gen > bg_before);
    assert!(!rt.step_headless(DT), "steady Pixels must idle-skip again");

    // Same-size mutation after frame_snapshot(0.0) must also NOT idle-skip.
    let _snap = rt.frame_snapshot(0.0);
    assert!(!rt.step_headless(DT), "unchanged Pixels after frame_snapshot must idle-skip");
    pixels.set(4, 4, blue);
    let bg_snap = rt.core().tree.build_gen;
    assert!(rt.step_headless(DT), "same-size Pixels::set() after frame_snapshot must return true");
    assert!(rt.core().tree.build_gen > bg_snap);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert!(rt.core().instances.is_empty());
}

#[test]
fn animated_svg_stays_awake_across_frame_snapshot_without_atlas_rasterization() {
    let svg = r#"<svg viewBox="0 0 16 16"><rect x="2" y="2" width="4" height="4" fill="currentColor"><animate attributeName="opacity" values="0.2;1;0.2" dur="0.4s" repeatCount="1"/></rect></svg>"#;
    let anim = Icon::from_restricted_svg("test/headless-step-anim", svg).expect("valid anim svg");

    let mut rt = Runtime::new(
        anim,
        |ic, _| {
            el().key("root")
                .size(64.0, 64.0)
                .fill(Color::BLACK)
                .child(icon(ic, 24.0).key("spinner").color(Color::WHITE))
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);

    assert!(rt.step_headless(0.0));
    assert!(rt.core().paint.animated_icons_shown());
    assert!(rt.core().paint.animated_icons());
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_none());
    assert_eq!(rt.core().text.atlas.rasterized(), 0);

    // Calling frame_snapshot while the animated SVG is active must preserve wake state and MUST
    // NOT arm idle_stamp (preventing the next step_headless from freezing the animation).
    let snap = rt.frame_snapshot(0.05);
    assert!(snap.animating, "frame_snapshot must report animating for active animated SVG");
    assert!(rt.core().paint.animated_icons());
    assert!(
        rt.core().paint.fast.or_init().idle_stamp.is_none(),
        "idle_stamp must not be armed while animated SVG is active"
    );
    assert!(rt.step_headless(0.05), "step_headless after frame_snapshot must keep advancing SVG");
    assert_eq!(rt.core().text.atlas.rasterized(), 0);

    // Advance past the 0.4s finite clip so the icon settles and step_headless goes quiet.
    let mut settled = false;
    for _ in 0..60 {
        if !rt.step_headless(0.05) {
            settled = true;
            break;
        }
    }
    assert!(settled, "finite animated SVG icon must settle to quiet step_headless == false");
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
}

#[test]
fn versioned_live_shape_settles_and_wakes_on_mutation_under_step_headless() {
    let shape = LiveShape::new(Shape::new().rect([4.0, 4.0, 20.0, 12.0], Color::WHITE));

    let mut rt = Runtime::new(
        shape.clone(),
        |s, _| {
            col()
                .key("root")
                .size(120.0, 60.0)
                .fill(Color::BLACK)
                .child(canvas_live(s).key("chart").size(100.0, 40.0))
        },
        (120.0, 60.0),
        Env::new(true, 1.0),
    );
    let mut fresh = Runtime::new(
        shape.clone(),
        |s, _| {
            col()
                .key("root")
                .size(120.0, 60.0)
                .fill(Color::BLACK)
                .child(canvas_live(s).key("chart").size(100.0, 40.0))
        },
        (120.0, 60.0),
        Env::new(true, 1.0),
    );

    // Cold step_headless -> settles to false on quiet tick (even with versioned LiveShape).
    assert!(rt.step_headless(0.0));
    let bg0 = rt.core().tree.build_gen;
    assert!(!rt.step_headless(DT), "resting LiveShape must settle to changed == false");
    assert_eq!(rt.core().tree.build_gen, bg0);

    // Mutating LiveShape wakes step_headless (changed == true), then settles again.
    shape.update(|buf| buf.rect([12.0, 4.0, 32.0, 12.0], Color::WHITE));
    assert!(rt.step_headless(DT), "mutating LiveShape must return changed == true");
    assert!(rt.core().tree.build_gen > bg0);
    let bg1 = rt.core().tree.build_gen;
    assert!(!rt.step_headless(DT), "LiveShape must settle after observing updated rev");
    assert_eq!(rt.core().tree.build_gen, bg1);
    assert!(rt.core().instances.is_empty());

    // Subsequent GPU frame rebuilds bit-identical GPU instances for the updated LiveShape.
    assert!(!rt.frame(0.0));
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    assert!(!fresh.frame(0.0));
    assert!(!rt.core().instances.is_empty());
    assert_eq!(
        instance_bytes(&rt.core().instances),
        instance_bytes(&fresh.core().instances),
        "GPU frame after LiveShape step_headless must rebuild bit-identical instances"
    );
}

#[test]
fn group_hover_tinted_animated_svg_wakes_under_step_headless() {
    let svg = r#"<svg viewBox="0 0 16 16"><rect x="2" y="2" width="4" height="4" fill="currentColor"><animate attributeName="opacity" values="0.2;1;0.2" dur="0.4s" repeatCount="indefinite"/></rect></svg>"#;
    let anim = Icon::from_restricted_svg("test/headless-group-anim", svg).expect("valid anim svg");

    let mut rt = Runtime::new(
        anim,
        |ic, _| {
            el().key("grp")
                .size(64.0, 64.0)
                .fill(Color::BLACK)
                .hover_group()
                .child(
                    icon(ic, 24.0)
                        .key("spinner")
                        .color(Color::TRANSPARENT)
                        .group_color(Color::WHITE),
                )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);

    // Unhovered: icon alpha is 0, so animated SVG stays inactive.
    assert!(rt.step_headless(0.0));
    assert!(!rt.core().paint.animated_icons_shown());
    assert!(!rt.core().paint.animated_icons());

    // Hovering the hover_group reveals the icon via group_color and must wake the animation.
    rt.pointer_move(20.0, 20.0);
    assert!(rt.step_headless(DT));
    assert!(rt.step_headless(DT));
    assert!(
        rt.core().paint.animated_icons_shown() && rt.core().paint.animated_icons(),
        "group_color-revealed animated SVG must stay awake under step_headless"
    );
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert!(rt.core().instances.is_empty());
}

#[test]
fn poll_zero_wake_keeps_step_headless_true_and_preserves_paint_keep() {
    fn view(n: &u32, _: &mut Cx<u32>) -> El {
        el().key("box").size(10.0 + *n as f32, 10.0).fill(Color::WHITE)
    }

    // Quiet poll (returns false) arming wake_after(ZERO) for 5 turns then stopping.
    let mut rt = Runtime::new(0u32, view, (100.0, 100.0), Env::default());
    rt.poll = Some(|n: &mut u32, _, tx: &mut Tx| {
        if *n < 5 {
            *n += 1;
            tx.wake_after(Duration::ZERO);
        }
        false
    });
    assert!(!rt.frame(0.0), "Runtime::frame reports animating, not pending poll wakes");
    assert_eq!(rt.state, 1);
    assert_eq!(rt.next_wake(), Some(Duration::ZERO));
    let bg0 = rt.core().tree.build_gen;
    let skips0 = rt.core().idle_skip_counts().0;
    let gpu_bytes0 = instance_bytes(&rt.core().instances);
    assert!(!gpu_bytes0.is_empty());
    assert!(!rt.core().paint.keep.or_init().off_once);

    for step in 1..=4 {
        let more = rt.step_headless(DT);
        assert!(more, "step {step} with pending wake_after(ZERO) must return true");
        assert_eq!(rt.next_wake(), Some(Duration::ZERO));
        assert_eq!(rt.core().tree.build_gen, bg0, "quiet wake_after(ZERO) must skip build()");
        assert_eq!(rt.core().idle_skip_counts().0, skips0 + step as u64);
        assert!(
            !rt.core().paint.keep.or_init().off_once,
            "quiet wake_after(ZERO) must keep PaintKeep valid"
        );
        assert_eq!(instance_bytes(&rt.core().instances), gpu_bytes0);
    }
    assert_eq!(rt.state, 5);
    assert!(!rt.step_headless(DT), "step_headless must return false once poll stops asking");
    assert_eq!(rt.next_wake(), None);
    assert!(!rt.step_headless(DT));
    assert_eq!(rt.core().tree.build_gen, bg0);
    assert!(!rt.core().paint.keep.or_init().off_once);

    // Mutating poll (returns true) arming wake_after(ZERO) for 4 turns then stopping.
    let mut dirty_rt = Runtime::new(0u32, view, (100.0, 100.0), Env::default());
    dirty_rt.poll = Some(|n: &mut u32, _, tx: &mut Tx| {
        if *n < 4 {
            *n += 1;
            tx.wake_after(Duration::ZERO);
            true
        } else {
            false
        }
    });
    assert!(!dirty_rt.frame(0.0));
    assert_eq!(dirty_rt.next_wake(), Some(Duration::ZERO));
    let mut prev_bg = dirty_rt.core().tree.build_gen;
    for step in 1..=3 {
        assert!(
            dirty_rt.step_headless(DT),
            "mutating step {step} with wake_after(ZERO) must return true"
        );
        assert_eq!(dirty_rt.next_wake(), Some(Duration::ZERO));
        assert!(dirty_rt.core().tree.build_gen > prev_bg);
        prev_bg = dirty_rt.core().tree.build_gen;
    }
    assert_eq!(dirty_rt.state, 4);
    assert!(!dirty_rt.step_headless(DT), "mutating poll must settle once it stops asking");
    assert_eq!(dirty_rt.next_wake(), None);
}

#[test]
fn step_headless_reports_due_immediate_wakes_and_ignores_future_wakes() {
    #[derive(Clone, Copy)]
    enum Kind {
        WakeAtNow,
        WakeAtPast,
        WakeAfterKeyZero,
        WakeAtWallNow,
        WakeAtWallPast,
        FutureFiveSecs,
    }
    struct State {
        kind: Kind,
        armed: bool,
        wall_base: SystemTime,
    }

    const KEY: WakeKey = WakeKey::new(7);
    // Exact binary-and-nanosecond step (1/64 s = 15_625_000 ns) so wall_base + clock matches
    // wall_now_ns without 1 ns floating-point rounding drift.
    const EXACT_DT: f64 = 0.015625;
    let wall_base = UNIX_EPOCH + Duration::from_secs(1_768_435_200);
    let cases = [
        (Kind::WakeAtNow, true, "wake_at(clock)"),
        (Kind::WakeAtPast, true, "wake_at(< clock)"),
        (Kind::WakeAfterKeyZero, true, "wake_after_key(key, ZERO)"),
        (Kind::WakeAtWallNow, true, "wake_at_wall_time(wall_now)"),
        (Kind::WakeAtWallPast, true, "wake_at_wall_time(< wall_now)"),
        (Kind::FutureFiveSecs, false, "wake_after(5s)"),
    ];

    for (kind, expect_more, label) in cases {
        let mut rt = Runtime::new(
            State { kind, armed: false, wall_base },
            |_, _| el().key("root").size(64.0, 64.0).fill(Color::BLACK),
            (64.0, 64.0),
            Env::default(),
        );
        rt.set_wall_time(wall_base);
        assert!(!rt.frame(0.0));
        assert!(!rt.step_headless(EXACT_DT), "{label}: runtime must rest before arming wake");
        let bg0 = rt.core().tree.build_gen;

        rt.poll = Some(|s: &mut State, clock: f64, tx: &mut Tx| {
            if !s.armed {
                s.armed = true;
                match s.kind {
                    Kind::WakeAtNow => tx.wake_at(clock),
                    Kind::WakeAtPast => tx.wake_at((clock - 0.5).max(0.0)),
                    Kind::WakeAfterKeyZero => tx.wake_after_key(KEY, Duration::ZERO),
                    Kind::WakeAtWallNow => {
                        tx.wake_at_wall_time(s.wall_base + Duration::from_secs_f64(clock));
                    }
                    Kind::WakeAtWallPast => {
                        tx.wake_at_wall_time(s.wall_base - Duration::from_secs(1));
                    }
                    Kind::FutureFiveSecs => tx.wake_after(Duration::from_secs(5)),
                }
            }
            false
        });

        let more = rt.step_headless(EXACT_DT);
        assert_eq!(more, expect_more, "{label}: unexpected step_headless return");
        assert_eq!(rt.core().tree.build_gen, bg0, "{label}: quiet poll wake must skip build()");
        if expect_more {
            assert_eq!(rt.next_wake(), Some(Duration::ZERO), "{label}: expected zero next_wake");
            assert!(!rt.step_headless(EXACT_DT), "{label}: must rest after consuming one-shot wake");
            assert_eq!(rt.next_wake(), None, "{label}: expected None after consuming wake");
        } else {
            assert!(
                rt.next_wake().is_some_and(|d| d > Duration::ZERO),
                "{label}: future wake must stay scheduled with duration > ZERO"
            );
        }
    }
}