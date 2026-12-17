#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use super::*;
use crate::el::row;
use crate::render::KIND_LAYER;
use crate::runtime::commit::memo_reuse;
use crate::runtime::motion::props::{P_GROUP_SCALE, P_HOVER, P_HOVER_SCALE, P_PRESS_SCALE};
use crate::{Anim, Color, Curve, Key, KeyEvent, Live, Mods, Tx};

const DT: f64 = 1.0 / 120.0;

fn info<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
}

fn id_of<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key}"))
        .id
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..120 {
        rt.frame(DT);
    }
}

fn tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
}

fn inst_bits(inst: &crate::render::Instance) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4], [u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    (
        inst.rect.map(f32::to_bits),
        inst.radii.map(f32::to_bits),
        inst.fill.map(f32::to_bits),
        inst.border.map(f32::to_bits),
        inst.params.map(f32::to_bits),
        inst.uv.map(f32::to_bits),
        inst.clip.map(f32::to_bits),
        inst.fade,
    )
}

fn assert_instances_eq<S: 'static>(a: &Runtime<S>, b: &Runtime<S>, label: &str) {
    assert_eq!(a.instances.len(), b.instances.len(), "{label}: instance count differs");
    for (idx, (ia, ib)) in a.instances.iter().zip(&b.instances).enumerate() {
        assert_eq!(inst_bits(ia), inst_bits(ib), "{label}: instance {idx} differs");
    }
    assert_eq!(a.core().hit.hits, b.core().hit.hits, "{label}: hits differ");
}

#[test]
fn hover_scale_grows_on_input_frame_zero_commits_and_springs_back() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .size(300.0, 120.0)
            .child(
                el().key("tile")
                    .size(100.0, 100.0)
                    .fill(Color::BLACK)
                    .hover_fill(Color::WHITE)
                    .hover_group()
                    .hover_scale(1.015)
                    .child(el().key("dot").size(20.0, 20.0).fill(Color::WHITE).group_opacity(0.0, 1.0)),
            )
            .child(el().key("neighbour").size(100.0, 100.0).fill(Color::BLACK))
    }

    let mut rt = Runtime::new((), view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let commits0 = rt.stats.commits;
    let rest_tile = info(&rt, "tile");
    let rest_nb = info(&rt, "neighbour");
    assert_eq!(rest_tile.scale, 1.0);
    assert!(!rt.scene.store().has(id_of(&rt, "tile"), P_HOVER_SCALE), "unhovered tile allocates no track");

    // Pointer arrives: scale starts growing on frame N alongside hover_fill & group_opacity, with zero view commits.
    rt.pointer_move(50.0, 50.0);
    rt.frame(DT);
    assert_eq!(rt.stats.commits, commits0, "hover_scale must trigger zero view commits");
    let frame_n = info(&rt, "tile");
    assert!(frame_n.scale > 1.0 && frame_n.scale < 1.015, "starts springing on frame N: {}", frame_n.scale);
    assert!(frame_n.rect[2] > rest_tile.rect[2], "drawn rect widens on frame N: {:?}", frame_n.rect);
    assert!(frame_n.moving, "ElementInfo::moving is true while hover_scale animates");
    assert_eq!(info(&rt, "dot").opacity, 1.0, "group_opacity activates on the same frame N");
    assert_eq!(info(&rt, "neighbour").rect, rest_nb.rect, "neighbour does not move");
    assert!(
        rt.core().touched_tracks().iter().any(|(p, name, active)| p.ends_with("tile") && *name == "hover-scale" && *active),
        "trace touched_tracks attributes active hover-scale track to tile"
    );

    // Settles at 1.015 about the centre and sleeps.
    settle(&mut rt);
    let grown = info(&rt, "tile");
    assert!((grown.scale - 1.015).abs() < 1e-4, "settled scale {}", grown.scale);
    assert_eq!(grown.target, rest_tile.target, "layout keeps resting target");
    assert!((grown.rect[0] - (-0.75)).abs() < 0.05 && (grown.rect[2] - 101.5).abs() < 0.05, "centred: {:?}", grown.rect);
    assert!((info(&rt, "dot").scale - 1.015).abs() < 1e-4, "child inherits hover_scale");
    assert!(!rt.animating, "sleeps once settled");
    assert_eq!(rt.stats.commits, commits0);

    // Pointer leaves: springs back to 1.0 and sleeps, still zero commits.
    rt.pointer_move(250.0, 50.0);
    rt.frame(DT);
    let leaving = info(&rt, "tile").scale;
    assert!(leaving > 1.0 && leaving < 1.015, "leaving springs smoothly: {leaving}");
    settle(&mut rt);
    assert!((info(&rt, "tile").scale - 1.0).abs() < 1e-4, "returns to 1.0");
    assert!(!rt.animating, "sleeps at rest");
    assert_eq!(rt.stats.commits, commits0);
}

#[test]
fn hover_scale_respects_origin_and_hover_motion_precedence() {
    #[derive(Clone, Copy)]
    enum Mode { Instant, Timed, Inherited, TokenOverridden }

    fn view(mode: &Mode, _: &mut Cx<Mode>) -> El {
        let slow = Curve::linear(0.2);
        let base = el().key("tile").size(100.0, 100.0).origin(0.0, 0.0).fill(Color::WHITE).hover_scale(1.2);
        let inner = match *mode {
            Mode::Instant => base.hover_motion(Anim::INSTANT, Anim::INSTANT),
            Mode::Timed => base.hover_motion(slow, Curve::linear(0.4)),
            Mode::Inherited => base,
            Mode::TokenOverridden => base.token_hover_motion(slow, slow),
        };
        let root = col().size(200.0, 200.0).child(inner);
        match *mode {
            Mode::Inherited => root.hover_motion_within(slow, slow),
            Mode::TokenOverridden => root.hover_motion_within(Anim::INSTANT, Anim::INSTANT),
            _ => root,
        }
    }

    // Instant snaps on frame 0 and pivots about top-left origin (0, 0).
    let mut inst = Runtime::new(Mode::Instant, view, (200.0, 200.0), Env::new(true, 1.0));
    inst.frame(0.0);
    inst.pointer_move(50.0, 50.0);
    inst.frame(0.0);
    let r = info(&inst, "tile");
    assert!((r.scale - 1.2).abs() < 1e-4);
    assert!(r.rect[0].abs() < 1e-3 && r.rect[1].abs() < 1e-3 && (r.rect[2] - 120.0).abs() < 0.05, "origin(0,0): {:?}", r.rect);
    inst.pointer_move(180.0, 50.0);
    inst.frame(0.0);
    assert!((info(&inst, "tile").scale - 1.0).abs() < 1e-4);

    // Timed linear enter (0.2s) and exit (0.4s).
    let mut timed = Runtime::new(Mode::Timed, view, (200.0, 200.0), Env::new(true, 1.0));
    timed.frame(0.0);
    timed.pointer_move(50.0, 50.0);
    timed.frame(0.0);
    timed.frame(0.1);
    assert!((info(&timed, "tile").scale - 1.1).abs() < 0.015, "enter midpoint: {}", info(&timed, "tile").scale);
    timed.frame(0.15);
    assert!((info(&timed, "tile").scale - 1.2).abs() < 1e-4);
    timed.pointer_move(180.0, 50.0);
    timed.frame(0.0);
    timed.frame(0.2);
    assert!((info(&timed, "tile").scale - 1.1).abs() < 0.015, "exit midpoint: {}", info(&timed, "tile").scale);

    // hover_motion_within inherits and overrides token_hover_motion.
    let mut inh = Runtime::new(Mode::Inherited, view, (200.0, 200.0), Env::new(true, 1.0));
    inh.frame(0.0);
    inh.pointer_move(50.0, 50.0);
    inh.frame(0.0);
    inh.frame(0.1);
    assert!((info(&inh, "tile").scale - 1.1).abs() < 0.015, "inherited midpoint: {}", info(&inh, "tile").scale);

    let mut tok = Runtime::new(Mode::TokenOverridden, view, (200.0, 200.0), Env::new(true, 1.0));
    tok.frame(0.0);
    tok.pointer_move(50.0, 50.0);
    tok.frame(0.0);
    assert!((info(&tok, "tile").scale - 1.2).abs() < 1e-4, "hover_motion_within overrides token_hover_motion");
}

#[test]
fn hover_scale_lights_on_visible_keyboard_focus_only() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .size(260.0, 100.0)
            .child(
                el().key("a")
                    .size(100.0, 60.0)
                    .focusable(true)
                    .hover_scale(1.05)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|_: &mut ()| {}),
            )
            .child(el().key("b").size(100.0, 60.0).focusable(true).on_press(|_: &mut ()| {}))
    }

    let mut rt = Runtime::new((), view, (260.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let commits0 = rt.stats.commits;

    // Tab moves visible keyboard focus to `a` (even with no pointer inside window).
    tab(&mut rt);
    rt.frame(DT);
    assert!((info(&rt, "a").scale - 1.05).abs() < 1e-4, "keyboard focus grows hover_scale");
    assert_eq!(rt.stats.commits, commits0, "Tab focus move needs zero commits");

    // Tab to `b` releases `a`'s hover_scale back to 1.0.
    tab(&mut rt);
    rt.frame(DT);
    assert!((info(&rt, "a").scale - 1.0).abs() < 1e-4, "blur resets hover_scale");
    assert_eq!(rt.stats.commits, commits0, "second Tab focus move needs zero commits");

    // Pointer click focuses `a` without keyboard-visible modality; moving pointer away returns to 1.0.
    rt.pointer_move(50.0, 30.0);
    rt.pointer_down(50.0, 30.0);
    rt.pointer_up(50.0, 30.0);
    rt.frame(DT);
    assert!((info(&rt, "a").scale - 1.05).abs() < 1e-4);
    let commits_after_click = rt.stats.commits;
    rt.pointer_move(240.0, 30.0);
    rt.frame(DT);
    assert!((info(&rt, "a").scale - 1.0).abs() < 1e-4, "pointer focus alone does not hold hover_scale");
    assert_eq!(rt.stats.commits, commits_after_click, "pointer hover leave needs zero commits");
}

#[test]
fn group_scale_follows_hover_group_focus_shared_alone_and_group_motion() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let linear = Curve::linear(0.2);
        col()
            .size(320.0, 260.0)
            .child(
                row()
                    .key("card")
                    .size(240.0, 60.0)
                    .hover_group()
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(el().key("photo").size(60.0, 60.0).fill(Color::WHITE).group_scale(1.04))
                    .child(el().key("slow-badge").size(40.0, 40.0).fill(Color::WHITE).group_scale(1.2).group_motion(linear, linear))
                    .child(el().key("inner-btn").label("Inner").size(40.0, 40.0).focusable(true).on_press(|_: &mut ()| {}))
                    .child(el().key("solo").size(40.0, 40.0).hover_alone()),
            )
            .child(
                row()
                    .key("ptr-card")
                    .size(240.0, 60.0)
                    .hover_group_pointer()
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(
                        el().key("toggle")
                            .label("Toggle")
                            .size(60.0, 60.0)
                            .focusable(true)
                            .on_press(|_: &mut ()| {})
                            .child(el().key("chev").size(20.0, 20.0).group_scale(1.1).group_focus_within("toggle")),
                    )
                    .child(el().key("ptr-img").size(60.0, 60.0).group_scale(1.08)),
            )
            .child(
                row()
                    .size(240.0, 60.0)
                    .child(el().key("peer-a").size(100.0, 60.0).hover_group_shared("pair").hover_motion(Anim::INSTANT, Anim::INSTANT))
                    .child(
                        el().key("peer-b")
                            .size(100.0, 60.0)
                            .hover_group_shared("pair")
                            .hover_motion(Anim::INSTANT, Anim::INSTANT)
                            .child(el().key("peer-child").size(40.0, 40.0).group_scale(1.06)),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let commits0 = rt.stats.commits;

    // Hover empty right side of `card` (not directly over `photo` or `slow-badge`).
    rt.pointer_move(220.0, 30.0);
    rt.frame(0.0);
    assert!((info(&rt, "photo").scale - 1.04).abs() < 1e-4, "photo follows card's instant hover_motion");
    rt.frame(0.1);
    assert!((info(&rt, "slow-badge").scale - 1.1).abs() < 0.015, "slow-badge uses its own group_motion");
    assert_eq!(rt.stats.commits, commits0, "group_scale needs zero commits");
    assert!(
        rt.core().touched_tracks().iter().any(|(p, name, _)| p.ends_with("slow-badge") && *name == "group-scale"),
        "trace records group-scale track"
    );

    // Moving onto `hover_alone` child shadows `card` and restores `photo` to 1.0.
    rt.pointer_move(160.0, 20.0);
    rt.frame(0.0);
    assert!((info(&rt, "photo").scale - 1.0).abs() < 1e-4, "hover_alone suppresses ancestor group_scale");
    assert_eq!(rt.stats.commits, commits0, "hover_alone needs zero commits");

    // Keyboard focus inside `card` lights `photo`.
    rt.pointer_move(300.0, 250.0);
    tab(&mut rt);
    rt.frame(0.0);
    assert_eq!(rt.focused_key().as_deref(), Some("inner-btn"));
    assert!((info(&rt, "photo").scale - 1.04).abs() < 1e-4, "keyboard focus in hover_group lights group_scale");
    assert_eq!(rt.stats.commits, commits0, "first Tab focus move needs zero commits");

    // Tab into `toggle` inside `hover_group_pointer`: `chev` (group_focus_within) lights, `ptr-img` does not.
    tab(&mut rt);
    rt.frame(0.0);
    assert_eq!(rt.focused_key().as_deref(), Some("toggle"));
    assert!((info(&rt, "photo").scale - 1.0).abs() < 1e-4);
    assert!((info(&rt, "chev").scale - 1.1).abs() < 1e-4, "group_focus_within lights group_scale");
    assert!((info(&rt, "ptr-img").scale - 1.0).abs() < 1e-4, "hover_group_pointer ignores keyboard focus");
    assert_eq!(rt.stats.commits, commits0, "second Tab focus move needs zero commits");

    // Shared hover group: hovering `peer-a` scales `peer-b`'s `peer-child`.
    rt.pointer_move(50.0, 150.0);
    rt.frame(0.0);
    assert!((info(&rt, "peer-child").scale - 1.06).abs() < 1e-4, "hover_group_shared drives group_scale");
    assert_eq!(rt.stats.commits, commits0, "hover_group_shared needs zero commits");
}

#[test]
fn hover_scale_composes_with_press_scale_base_scale_live_scale_and_group_scale() {
    struct S { live: Live<f32> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        row()
            .size(400.0, 200.0)
            .child(
                el().key("tile")
                    .size(100.0, 100.0)
                    .hover_scale(1.015)
                    .press_scale(0.97)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|_: &mut S| {}),
            )
            .child(
                el().key("combo-group")
                    .size(100.0, 100.0)
                    .hover_group()
                    .hover_scale(1.1)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(
                        el().key("combo-child")
                            .size(50.0, 50.0)
                            .scale(1.5)
                            .live_scale(&s.live)
                            .group_scale(1.2)
                            .hover_scale(1.05)
                            .hover_motion(Anim::INSTANT, Anim::INSTANT),
                    ),
            )
    }

    let mut rt = Runtime::new(S { live: Live::new(0.8) }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Hover `tile`: 1.015. Press while hovered: 1.015 * 0.97. Release while hovered: springs back to 1.015.
    rt.pointer_move(50.0, 50.0);
    rt.frame(0.0);
    assert!((info(&rt, "tile").scale - 1.015).abs() < 1e-4);
    rt.pointer_down(50.0, 50.0);
    settle(&mut rt);
    let pressed = info(&rt, "tile").scale;
    assert!((pressed - 1.015 * 0.97).abs() < 1e-4, "hover * press = {}, got {pressed}", 1.015 * 0.97);
    rt.pointer_up(50.0, 50.0);
    rt.frame(DT);
    let mid = info(&rt, "tile").scale;
    assert!(mid > pressed && mid < 1.015, "release springs back toward 1.015: {mid}");
    settle(&mut rt);
    assert!((info(&rt, "tile").scale - 1.015).abs() < 1e-4, "settles back to hover_scale 1.015");

    // Hover `combo-child`: parent 1.1 * child (static 1.5 * live 0.8 * group 1.2 * hover 1.05).
    rt.pointer_move(125.0, 25.0);
    rt.frame(0.0);
    let expected = 1.1 * 1.5 * 0.8 * 1.2 * 1.05;
    let got = info(&rt, "combo-child").scale;
    assert!((got - expected).abs() < 1e-3, "expected {expected}, got {got}");
}

#[test]
fn hover_and_hit_zones_stay_at_resting_rect_without_edge_flicker() {
    #[derive(Default)]
    struct S { a_clicks: u32, b_clicks: u32, child_clicks: u32 }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(300.0, 300.0)
            .child(
                // Handler-less grow and shrink tiles (exercising `node_contains`).
                row()
                    .size(200.0, 100.0)
                    .child(el().key("grow").size(100.0, 100.0).hover_scale(1.2).hover_motion(Anim::INSTANT, Anim::INSTANT))
                    .child(el().key("shrink").size(100.0, 100.0).hover_scale(0.8).hover_motion(Anim::INSTANT, Anim::INSTANT)),
            )
            .child(
                // Interactive adjacent tiles (exercising `register_node_hits` + child unscaling).
                row()
                    .size(200.0, 100.0)
                    .child(
                        el().key("btn-a")
                            .size(100.0, 100.0)
                            .raise()
                            .hover_scale(1.2)
                            .hover_motion(Anim::INSTANT, Anim::INSTANT)
                            .on_press(|s: &mut S| s.a_clicks += 1)
                            .child(
                                el().key("btn-a-child")
                                    .size(100.0, 100.0)
                                    .on_press(|s: &mut S| s.child_clicks += 1),
                            ),
                    )
                    .child(
                        el().key("btn-b")
                            .size(100.0, 100.0)
                            .hover_scale(1.2)
                            .hover_motion(Anim::INSTANT, Anim::INSTANT)
                            .on_press(|s: &mut S| s.b_clicks += 1),
                    ),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Grow tile [0..100]: enter near right edge -> drawn widens to [-10..110].
    rt.pointer_move(98.0, 50.0);
    rt.frame(0.0);
    assert!((info(&rt, "grow").scale - 1.2).abs() < 1e-4);
    assert!((info(&rt, "grow").rect[2] - 120.0).abs() < 0.05);

    // Move to x=103 (inside grown [-10..110], outside resting [0..100]): `grow` leaves, `shrink` enters!
    rt.pointer_move(103.0, 50.0);
    for step in 0..5 {
        rt.frame(DT);
        assert!((info(&rt, "grow").scale - 1.0).abs() < 1e-4, "step {step}: grow stays off outside resting rect");
        // x=103 is inside `shrink` resting [100..200], OUTSIDE shrunk [110..190]: must NOT flicker!
        assert!((info(&rt, "shrink").scale - 0.8).abs() < 1e-4, "step {step}: shrink stays hovered at resting edge");
    }

    // Raised interactive tile `btn-a` [0..100] with full-size child button grows to [-10..110].
    rt.pointer_move(95.0, 150.0);
    rt.frame(0.0);
    assert!((info(&rt, "btn-a").scale - 1.2).abs() < 1e-4);

    // Clicking at x=104 (overgrown by `btn-a` and `btn-a-child`) must hit `btn-b`, not `btn-a`!
    rt.pointer_move(104.0, 150.0);
    rt.frame(0.0);
    assert!((info(&rt, "btn-a").scale - 1.0).abs() < 1e-4, "btn-a leaves right past resting edge");
    assert!((info(&rt, "btn-b").scale - 1.2).abs() < 1e-4, "btn-b enters right past resting edge");
    rt.pointer_down(104.0, 150.0);
    rt.pointer_up(104.0, 150.0);
    rt.frame(0.0);
    assert_eq!((rt.state.a_clicks, rt.state.child_clicks, rt.state.b_clicks), (0, 0, 1));
}

#[test]
fn disabled_inert_non_finite_reduced_motion_and_dropped_capabilities() {
    struct S {
        hover_k: f32,
        group_k: f32,
        disabled: bool,
        aria_disabled: bool,
        inert: bool,
        reduced: bool,
        drop_caps: bool,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.reduced_motion(s.reduced);
        let mut child = el().key("child").size(40.0, 40.0).fill(Color::WHITE);
        let mut tile = el().key("tile").size(100.0, 100.0).fill(Color::WHITE);
        if !s.drop_caps {
            child = child.group_scale(s.group_k);
            tile = tile.hover_group().hover_scale(s.hover_k).hover_motion(Anim::INSTANT, Anim::INSTANT);
        }
        if s.disabled { tile = tile.disabled(true); }
        if s.aria_disabled { tile = tile.aria_disabled(true); }
        if s.inert { tile = tile.inert(); }
        col().size(200.0, 200.0).child(tile.child(child))
    }

    // 1. Non-finite, non-positive, and 1.0 inputs remove hover_scale / group_scale without allocating VisualCold.
    for bad in [1.0, 0.0, -0.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let a = el().hover_scale(bad);
        let b = el().group_scale(bad);
        assert!(a.vis.cold.is_empty(), "hover_scale({bad}) must not allocate VisualCold");
        assert!(b.vis.cold.is_empty(), "group_scale({bad}) must not allocate VisualCold");
        assert!(el().hover_scale(1.1).hover_scale(bad).vis.hover_scale.is_none());
        assert!(el().group_scale(1.1).group_scale(bad).vis.group_scale.is_none());
    }

    let mut rt = Runtime::new(
        S { hover_k: 1.05, group_k: 1.1, disabled: false, aria_disabled: false, inert: false, reduced: false, drop_caps: false },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let tile_id = id_of(&rt, "tile");
    let child_id = id_of(&rt, "child");

    // Hover active at baseline.
    rt.pointer_move(50.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.scene.get(tile_id, P_HOVER_SCALE), Some(1.05));
    assert_eq!(rt.scene.get(child_id, P_GROUP_SCALE), Some(1.1));

    // Disabled (including ancestor disabled for child) drops both to 1.0.
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    assert_eq!(rt.scene.get(tile_id, P_HOVER_SCALE), Some(1.0), "disabled suppresses hover_scale");
    assert_eq!(rt.scene.get(child_id, P_GROUP_SCALE), Some(1.0), "ancestor disabled suppresses group_scale");

    // aria_disabled suppresses both.
    rt.update(|s, _| { s.disabled = false; s.aria_disabled = true; });
    rt.frame(0.0);
    assert_eq!(rt.scene.get(tile_id, P_HOVER_SCALE), Some(1.0), "aria_disabled suppresses hover_scale");
    assert_eq!(rt.scene.get(child_id, P_GROUP_SCALE), Some(1.0), "aria_disabled suppresses group_scale");

    // inert suppresses both.
    rt.update(|s, _| { s.aria_disabled = false; s.inert = true; });
    rt.frame(0.0);
    assert_eq!(rt.scene.get(tile_id, P_HOVER_SCALE), Some(1.0), "inert suppresses hover_scale");
    assert_eq!(rt.scene.get(child_id, P_GROUP_SCALE), Some(1.0), "inert suppresses group_scale");

    // Re-enable -> returns to scaled; toggle Reduce Motion -> snaps to 1.0 immediately.
    rt.update(|s, _| s.inert = false);
    rt.frame(0.0);
    assert_eq!(rt.scene.get(tile_id, P_HOVER_SCALE), Some(1.05));
    rt.update(|s, _| s.reduced = true);
    rt.frame(0.0);
    assert_eq!(rt.scene.get(tile_id, P_HOVER_SCALE), Some(1.0), "Reduce Motion turns hover_scale off");
    assert_eq!(rt.scene.get(child_id, P_GROUP_SCALE), Some(1.0), "Reduce Motion turns group_scale off");
    assert_eq!(rt.scene.get(tile_id, P_HOVER), Some(1.0), "hover_group track itself stays active under Reduce Motion");

    // Dropping capabilities mid-hover resets tracks to 1.0 and drains active_tracks.
    rt.update(|s, _| s.reduced = false);
    rt.frame(0.0);
    assert!(!rt.pointer.active_tracks_empty());
    rt.update(|s, _| s.drop_caps = true);
    rt.frame(0.0);
    assert_eq!(rt.scene.get(tile_id, P_HOVER_SCALE), Some(1.0), "dropped hover_scale resets track");
    assert_eq!(rt.scene.get(child_id, P_GROUP_SCALE), Some(1.0), "dropped group_scale resets track");
    assert!(rt.pointer.active_tracks_empty(), "active_tracks drains when capabilities drop");
}

#[test]
fn reduced_motion_stays_at_rest_for_default_and_timed_curves() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(200.0, 200.0)
            .child(
                el().key("def")
                    .size(100.0, 80.0)
                    .hover_group()
                    .hover_scale(1.04)
                    .child(el().key("def-g").size(40.0, 40.0).group_scale(1.06)),
            )
            .child(
                el().key("timed")
                    .size(100.0, 80.0)
                    .hover_scale(1.08)
                    .hover_motion(Curve::linear(0.2), Curve::linear(0.2)),
            )
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.pointer_move(50.0, 40.0);
    settle(&mut rt);
    assert_eq!(info(&rt, "def").scale, 1.0);
    assert_eq!(info(&rt, "def-g").scale, 1.0);
    rt.pointer_move(50.0, 120.0);
    settle(&mut rt);
    assert_eq!(info(&rt, "timed").scale, 1.0);
}

#[test]
fn cache_invalidation_paint_keep_observe_pointer_memo_and_size_invariants() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .size(320.0, 120.0)
            .child(
                el().key("cached")
                    .size(100.0, 100.0)
                    .cache()
                    .child(
                        el().key("inner")
                            .size(80.0, 80.0)
                            .fill(Color::WHITE)
                            .hover_scale(1.05)
                            .hover_motion(Anim::INSTANT, Anim::INSTANT),
                    ),
            )
            .child(el().key("sib").size(100.0, 100.0).fill(Color::BLACK))
            .child(
                el().key("only-hover")
                    .size(100.0, 100.0)
                    .fill(Color::BLACK)
                    .hover_scale(1.03)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT),
            )
    }

    let mut copy = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), view, (320.0, 120.0), Env::new(true, 1.0));
    copy.frame(0.0);
    fresh.frame(0.0);

    let cache_sig = |rt: &Runtime<()>| -> [u32; 4] {
        rt.instances
            .iter()
            .find(|i| i.params[1] == KIND_LAYER && i.params[3] == 1.0)
            .expect("cached layer marker")
            .uv
            .map(f32::to_bits)
    };
    let sig_rest = cache_sig(&copy);

    // observe_pointer requests repaint on enter/leave, not interior moves.
    assert!(copy.observe_pointer(250.0, 50.0), "entering hover_scale-only element repaints");
    copy.frame(0.0);
    assert!(!copy.observe_pointer(260.0, 50.0), "interior move inside hover_scale-only element skips repaint");
    assert!(copy.observe_pointer(310.0, 110.0), "leaving hover_scale-only element repaints");
    copy.frame(0.0);

    // .cache() invalidates on instant hover_scale and PaintKeep matches fresh paint bit-exactly.
    copy.pointer_move(40.0, 40.0);
    fresh.pointer_move(40.0, 40.0);
    fresh.core_mut().paint.keep_mut().off_once = true;
    copy.frame(0.0);
    fresh.frame(0.0);
    let sig_lit = cache_sig(&copy);
    assert_ne!(sig_lit, sig_rest, ".cache() invalidates when instant hover_scale changes");
    assert_instances_eq(&copy, &fresh, "hover_scale enter PaintKeep parity");

    copy.pointer_move(310.0, 110.0);
    fresh.pointer_move(310.0, 110.0);
    fresh.core_mut().paint.keep_mut().off_once = true;
    copy.frame(0.0);
    fresh.frame(0.0);
    assert_ne!(cache_sig(&copy), sig_lit, ".cache() updates signature when instant hover_scale leaves");
    assert_instances_eq(&copy, &fresh, "hover_scale leave PaintKeep parity");

    // memo_reuse::same_visual distinguishes hover_scale and group_scale.
    let plain = el();
    assert!(memo_reuse::same_visual(&el().hover_scale(1.02).vis, &el().hover_scale(1.02).vis));
    assert!(!memo_reuse::same_visual(&plain.vis, &el().hover_scale(1.02).vis));
    assert!(!memo_reuse::same_visual(&el().hover_scale(1.02).vis, &el().hover_scale(1.05).vis));
    assert!(memo_reuse::same_visual(&el().group_scale(1.03).vis, &el().group_scale(1.03).vis));
    assert!(!memo_reuse::same_visual(&plain.vis, &el().group_scale(1.03).vis));
    assert!(!memo_reuse::same_visual(&el().group_scale(1.03).vis, &el().group_scale(1.06).vis));

    // Layout sizes and P_PRESS_SCALE constant untouched.
    assert_eq!(P_PRESS_SCALE.id.0, 79);
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn plain_tab_moves_perform_zero_commits_while_callbacks_and_inputs_commit() {
    use crate::{TextEdit, TextStyle, text_input};

    struct S {
        focus_hits: u32,
        field: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        row()
            .size(480.0, 80.0)
            .child(
                el().key("plain-a")
                    .label("Plain A")
                    .size(80.0, 40.0)
                    .focusable(true)
                    .on_press(|_: &mut S| {}),
            )
            .child(
                el().key("plain-b")
                    .label("Plain B")
                    .size(80.0, 40.0)
                    .focusable(true)
                    .on_press(|_: &mut S| {}),
            )
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(120.0, 40.0)
                    .on_edit(|s: &mut S| &mut s.field),
            )
            .child(
                el().key("plain-c")
                    .label("Plain C")
                    .size(80.0, 40.0)
                    .focusable(true)
                    .on_press(|_: &mut S| {}),
            )
            .child(
                el().key("tracked")
                    .label("Tracked")
                    .size(80.0, 40.0)
                    .focusable(true)
                    .on_focus_change(|s: &mut S, focused, _| {
                        if focused {
                            s.focus_hits += 1;
                        }
                    }),
            )
    }

    let mut rt = Runtime::new(
        S { focus_hits: 0, field: TextEdit::new("hi") },
        view,
        (480.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let commits0 = rt.stats.commits;

    tab(&mut rt);
    rt.frame(0.0);
    assert_eq!(rt.focused_key().as_deref(), Some("plain-a"));
    assert_eq!(rt.stats.commits, commits0, "plain Tab onto first stop performs 0 commits");

    tab(&mut rt);
    rt.frame(0.0);
    assert_eq!(rt.focused_key().as_deref(), Some("plain-b"));
    assert_eq!(rt.stats.commits, commits0, "plain Tab between stops performs 0 commits");

    tab(&mut rt);
    rt.frame(0.0);
    assert_eq!(rt.focused_key().as_deref(), Some("field"));
    assert!(rt.state.field.focused, "Tab into TextEdit sets TextEdit::focused");
    assert_eq!(rt.stats.commits, commits0 + 1, "Tab into app-owned TextEdit commits once");

    tab(&mut rt);
    rt.frame(0.0);
    assert_eq!(rt.focused_key().as_deref(), Some("plain-c"));
    assert!(!rt.state.field.focused, "Tab out of TextEdit clears TextEdit::focused");
    assert_eq!(rt.stats.commits, commits0 + 2, "Tab out of app-owned TextEdit commits once");

    tab(&mut rt);
    rt.frame(0.0);
    assert_eq!(rt.focused_key().as_deref(), Some("tracked"));
    assert_eq!(rt.state.focus_hits, 1);
    assert_eq!(rt.stats.commits, commits0 + 3, "Tab into state-mutating on_focus_change commits once");
}