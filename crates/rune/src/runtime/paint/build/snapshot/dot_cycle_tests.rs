//! Deterministic unit tests for [`El::dot_cycle`](crate::El::dot_cycle) in
//! [`Runtime::frame_snapshot`].

use super::secure_redaction_tests::{INTER, assert_zero_leak, snapshot_to_json};
use crate::color_matrix::ColorMatrix;
use crate::text::{FontConfig, TextSystem};
use crate::{
    Color, Cx, Cycle, Direction, DotCycle, DotCycleDot, El, Env, FrameSnapshot, PaintCommand,
    RoundedBox, Runtime, Spring, TextEdit, TextStyle, Transition, col, el, row, text_input,
};

const RAMP_STOPS: &[(f32, f32)] = &[
    (0.0, 0.2),
    (0.5, 1.0),
    (1.0, 0.2),
];

const ZERO_START_STOPS: &[(f32, f32)] = &[
    (0.0, 0.0),
    (0.5, 1.0),
    (1.0, 0.0),
];

const MIXED_DOTS: &[DotCycleDot] = &[
    DotCycleDot {
        x: 2.0,
        y: 3.0,
        size: 4.0,
        radius: 1.0,
        still: 0.4,
        cycle: Some(Cycle {
            period: 1.0,
            phase: 0.0,
            stops: RAMP_STOPS,
            still: 0.4,
            fps: 30.0,
        }),
    },
    DotCycleDot {
        x: 10.0,
        y: 4.0,
        size: 2.0,
        radius: 0.5,
        still: 0.8,
        cycle: None,
    },
    // Culled because `still = 0.0004 <= 0.0005`.
    DotCycleDot {
        x: 12.0,
        y: 12.0,
        size: 2.0,
        radius: 0.5,
        still: 0.0004,
        cycle: None,
    },
];

const SINGLE_ANIM_DOT: &[DotCycleDot] = &[DotCycleDot {
    x: 2.0,
    y: 4.0,
    size: 4.0,
    radius: 1.0,
    still: 0.35,
    cycle: Some(Cycle {
        period: 1.0,
        phase: 0.0,
        stops: RAMP_STOPS,
        still: 0.35,
        fps: 30.0,
    }),
}];

const DISPLAY_RATE_DOT: &[DotCycleDot] = &[DotCycleDot {
    x: 2.0,
    y: 4.0,
    size: 4.0,
    radius: 1.0,
    still: 0.35,
    cycle: Some(Cycle {
        period: 1.0,
        phase: 0.0,
        stops: RAMP_STOPS,
        still: 0.35,
        fps: Cycle::DISPLAY_RATE,
    }),
}];

const ZERO_START_DOT: &[DotCycleDot] = &[DotCycleDot {
    x: 4.0,
    y: 4.0,
    size: 4.0,
    radius: 1.0,
    still: 0.0,
    cycle: Some(Cycle {
        period: 1.0,
        phase: 0.0,
        stops: ZERO_START_STOPS,
        still: 0.0,
        fps: 30.0,
    }),
}];

const SQUARE_STEADY_DOT: &[DotCycleDot] = &[DotCycleDot {
    x: 4.0,
    y: 4.0,
    size: 4.0,
    radius: 0.0,
    still: 0.8,
    cycle: None,
}];

const OVERFLOW_DOT: &[DotCycleDot] = &[DotCycleDot {
    x: -2.0,
    y: 4.0,
    size: 4.0,
    radius: 0.5,
    still: 1.0,
    cycle: None,
}];

fn assert_balanced(snap: &FrameSnapshot) {
    let mut depth: i32 = 0;
    for (idx, cmd) in snap.commands.iter().enumerate() {
        match cmd {
            PaintCommand::PushTransform(_)
            | PaintCommand::PushClip(_)
            | PaintCommand::PushOpacityGroup(_) => depth += 1,
            PaintCommand::Pop => {
                depth -= 1;
                assert!(depth >= 0, "unmatched Pop at command index {idx}");
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "unclosed Push* commands remaining: depth={depth}");
}

fn dot_fills(snap: &FrameSnapshot) -> Vec<(Option<usize>, Option<&str>, RoundedBox, Color)> {
    snap.commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::Fill { element_index, key, role: "dot_cycle", shape, color, .. } => {
                Some((*element_index, key.as_deref(), *shape, *color))
            }
            _ => None,
        })
        .collect()
}

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn approx_rect(a: [f32; 4], b: [f32; 4], eps: f32) -> bool {
    (0..4).all(|k| approx(a[k], b[k], eps))
}

#[test]
fn dot_cycle_geometry_quantization_scale_nonsquare_painter_order_culling_and_element_index() {
    const BG: Color = Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 };
    const INK: Color = Color { r: 0.8, g: 0.4, b: 0.2, a: 1.0 };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(120.0, 80.0)
            // Zero-sized sibling precedes `spin` in `tree.nodes`; later unmounted from `scene`
            // to exercise genuine `element_index` remapping past an unpresented node.
            .child(el().key("gone").size(0.0, 0.0))
            .child(
                el().key("spin")
                    .size(32.0, 16.0)
                    .pixel_snap(false)
                    .fill(BG)
                    .dot_cycle(DotCycle {
                        view: 16.0,
                        color: INK,
                        fps: 30.0,
                        dots: MIXED_DOTS,
                        essential: false,
                    }),
            )
    }

    for scale in [1.0f32, 2.0f32] {
        let mut rt = Runtime::new((), view, (120.0, 80.0), Env::new(true, scale));
        let f0 = rt.frame_snapshot(0.0);
        let snap0 = &f0.snapshot;
        assert_balanced(snap0);
        assert!(snap0.diagnostics.is_empty(), "scale={scale}: unexpected diagnostics: {:?}", snap0.diagnostics);
        assert_eq!(rt.core().instances.len(), 0);
        assert_eq!(rt.core().text.atlas.rasterized(), 0);

        // Painter order: `"surface"` before `"dot_cycle"` for the same element.
        let roles: Vec<&str> = snap0
            .commands
            .iter()
            .filter_map(|cmd| match cmd {
                PaintCommand::Fill { key: Some(k), role, .. } if k.as_ref() == "spin" => Some(*role),
                _ => None,
            })
            .collect();
        assert_eq!(roles, vec!["surface", "dot_cycle", "dot_cycle"], "scale={scale}: 3rd dot must cull");

        let dots0 = dot_fills(snap0);
        assert_eq!(dots0.len(), 2);

        // Non-square scaling: ux = 32/16 = 2.0, uy = 16/16 = 1.0, ur = min(ux, uy) = 1.0.
        assert!(approx_rect(dots0[0].2.rect, [4.0, 3.0, 8.0, 4.0], 1e-4), "scale={scale} dot0={:?}", dots0[0].2.rect);
        assert!(approx(dots0[0].2.radii[0], 1.0, 1e-4), "scale={scale} dot0 r={:?}", dots0[0].2.radii);
        assert!(approx(dots0[0].3.a, 0.2, 1e-3), "scale={scale} t=0 alpha={}", dots0[0].3.a);

        assert!(approx_rect(dots0[1].2.rect, [20.0, 4.0, 4.0, 2.0], 1e-4), "scale={scale} dot1={:?}", dots0[1].2.rect);
        assert!(approx(dots0[1].2.radii[0], 0.5, 1e-4));
        assert!(approx(dots0[1].3.a, 0.8, 1e-3));

        // 30 Hz clock quantization: `0.01s < 1/30s` stays at t=0.0; `0.05s >= 1/30s` steps.
        let f1 = rt.frame_snapshot(0.01);
        let dots1 = dot_fills(&f1.snapshot);
        assert_eq!(dots1[0].3, dots0[0].3, "scale={scale}: 0.01s must quantize to same 30 Hz bucket");

        let f2 = rt.frame_snapshot(0.04); // clock = 0.05 -> quantized to 1/30 s
        let dots2 = dot_fills(&f2.snapshot);
        assert!(
            dots2[0].3.a > dots0[0].3.a + 0.01,
            "scale={scale}: 0.05s must advance past 30 Hz step ({} vs {})",
            dots2[0].3.a,
            dots0[0].3.a
        );

        // Unmount the preceding sibling from `scene` so `tree.nodes` retains a truly unpresented
        // node (`scene.presented(gone_id).is_none()`) and `element_index` must remap.
        let gone_id = rt
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("gone"))
            .expect("gone tree node")
            .id;
        rt.core_mut().scene.unmount(gone_id);
        let _ = rt.core_mut().scene.frame();
        assert!(rt.core().scene.presented(gone_id).is_none());

        let f_remap = rt.frame_snapshot(0.05);
        let dots_remap = dot_fills(&f_remap.snapshot);
        let spin_tree_idx = rt
            .core()
            .tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some("spin"))
            .expect("spin tree node");
        let els = rt.elements();
        assert_eq!(
            els.len() + 1,
            rt.core().tree.nodes.len(),
            "scale={scale}: unmounted preceding sibling must be omitted from elements()"
        );
        let idx = dots_remap[0].0.expect("dot_cycle must carry element_index");
        assert_ne!(idx, spin_tree_idx, "scale={scale}: element_index must remap past unpresented sibling");
        assert_eq!(els[idx].key.as_deref(), Some("spin"));
        assert_eq!(dots_remap[1].0, Some(idx));
    }
}

#[test]
fn dot_cycle_wake_and_animating_parity() {
    // 1. Display-rate dot cycle sets `animating = true` with no timer wake (matches `Runtime::frame`).
    fn display_view(_: &(), _: &mut Cx<()>) -> El {
        el().size(16.0, 16.0).dot_cycle(DotCycle {
            view: 16.0,
            color: Color::WHITE,
            fps: Cycle::DISPLAY_RATE,
            dots: DISPLAY_RATE_DOT,
            essential: false,
        })
    }
    let mut rt_snap = Runtime::new((), display_view, (80.0, 80.0), Env::new(true, 1.0));
    let mut rt_gpu = Runtime::new((), display_view, (80.0, 80.0), Env::new(true, 1.0));
    let snap_out = rt_snap.frame_snapshot(0.0);
    let gpu_anim = rt_gpu.frame(0.0);
    assert!(snap_out.animating);
    assert_eq!(snap_out.animating, gpu_anim);
    assert_eq!(rt_snap.wake_deadline(), rt_gpu.wake_deadline());
    assert_eq!(rt_snap.wake_deadline(), None);

    // 2. Paced 30 Hz dot cycle arms timer wake and ambient interval (even when dots cull at t=0).
    fn zero_start_view(_: &(), _: &mut Cx<()>) -> El {
        el().size(16.0, 16.0).dot_cycle(DotCycle {
            view: 16.0,
            color: Color::WHITE,
            fps: 30.0,
            dots: ZERO_START_DOT,
            essential: false,
        })
    }
    let mut rt_zero = Runtime::new((), zero_start_view, (80.0, 80.0), Env::new(true, 1.0));
    let mut rt_zero_gpu = Runtime::new((), zero_start_view, (80.0, 80.0), Env::new(true, 1.0));
    let z_snap = rt_zero.frame_snapshot(0.0);
    let z_gpu = rt_zero_gpu.frame(0.0);
    assert!(dot_fills(&z_snap.snapshot).is_empty(), "alpha=0 stop must be culled");
    assert_eq!(z_snap.animating, z_gpu);
    assert!(!z_snap.animating);
    let due = rt_zero.wake_deadline().expect("all-zero stop must still arm 30 Hz wake");
    assert!((due - 1.0 / 30.0).abs() < 1e-4, "expected 1/30 s wake, got {due}");
    assert_eq!(rt_zero.wake_deadline(), rt_zero_gpu.wake_deadline());
    assert_eq!(rt_zero.core().ambient, rt_zero_gpu.core().ambient);

    // 3. `time_scale(0.0)` suppresses both display-rate animating and paced 30 Hz timer wakes.
    fn paused_view(paced: &bool, _: &mut Cx<bool>) -> El {
        el().size(16.0, 16.0).time_scale(0.0).dot_cycle(DotCycle {
            view: 16.0,
            color: Color::WHITE,
            fps: if *paced { 30.0 } else { Cycle::DISPLAY_RATE },
            dots: if *paced { SINGLE_ANIM_DOT } else { DISPLAY_RATE_DOT },
            essential: false,
        })
    }
    for paced in [false, true] {
        let mut rt_paused = Runtime::new(paced, paused_view, (80.0, 80.0), Env::new(true, 1.0));
        let mut rt_paused_gpu = Runtime::new(paced, paused_view, (80.0, 80.0), Env::new(true, 1.0));
        let paused = rt_paused.frame_snapshot(0.0);
        let gpu_paused = rt_paused_gpu.frame(0.0);
        assert!(!paused.animating, "paced={paced}: paused node must not animate");
        assert_eq!(paused.animating, gpu_paused);
        assert_eq!(rt_paused.wake_deadline(), None, "paced={paced}: paused node must arm 0 timer wakes");
        assert_eq!(rt_paused_gpu.wake_deadline(), None, "paced={paced}: GPU paused node must arm 0 timer wakes");
        assert_eq!(rt_paused.core().ambient, None);
    }

    // 4. Offscreen, hidden, and sub-1/255 base opacity suppress wakes cleanly.
    #[derive(Clone, Copy)]
    enum QuietCase {
        Offscreen,
        Hidden,
        SubStepOpacity,
    }
    fn quiet_view(case: &QuietCase, _: &mut Cx<QuietCase>) -> El {
        let spin = el().size(16.0, 16.0).dot_cycle(DotCycle {
            view: 16.0,
            color: Color::WHITE,
            fps: 30.0,
            dots: SINGLE_ANIM_DOT,
            essential: false,
        });
        match *case {
            QuietCase::Offscreen => el().size(40.0, 40.0).clip_x().child(spin.offset(200.0, 0.0)),
            QuietCase::Hidden => el().size(40.0, 40.0).child(spin.hidden(true)),
            QuietCase::SubStepOpacity => el().size(40.0, 40.0).child(spin.opacity(0.001)),
        }
    }
    for case in [QuietCase::Offscreen, QuietCase::Hidden, QuietCase::SubStepOpacity] {
        let mut rt = Runtime::new(case, quiet_view, (80.0, 80.0), Env::new(true, 1.0));
        let out = rt.frame_snapshot(0.0);
        assert!(!out.animating);
        assert_eq!(rt.wake_deadline(), None);
    }
}

#[test]
fn dot_cycle_reduced_motion_held_vs_essential() {
    fn view(essential: &bool, cx: &mut Cx<bool>) -> El {
        cx.reduced_motion(true);
        el().size(16.0, 16.0).dot_cycle(DotCycle {
            view: 16.0,
            color: Color::WHITE,
            fps: 30.0,
            dots: SINGLE_ANIM_DOT,
            essential: *essential,
        })
    }

    // `essential: false` holds at `still` (0.35) and arms no wake.
    let mut rt_held = Runtime::new(false, view, (80.0, 80.0), Env::new(true, 1.0));
    let h0 = rt_held.frame_snapshot(0.0);
    let hd0 = dot_fills(&h0.snapshot);
    assert_eq!(hd0.len(), 1);
    assert!(approx(hd0[0].3.a, 0.35, 1e-3), "held alpha={}", hd0[0].3.a);
    assert!(!h0.animating);
    assert_eq!(rt_held.wake_deadline(), None);
    let h1 = rt_held.frame_snapshot(0.5);
    assert_eq!(dot_fills(&h1.snapshot)[0].3, hd0[0].3, "held dot must stay frozen");

    // `essential: true` keeps cycling and arming wakes under reduced motion.
    let mut rt_ess = Runtime::new(true, view, (80.0, 80.0), Env::new(true, 1.0));
    let e0 = rt_ess.frame_snapshot(0.0);
    let ed0 = dot_fills(&e0.snapshot);
    assert!(approx(ed0[0].3.a, 0.2, 1e-3), "essential t=0 alpha={}", ed0[0].3.a);
    assert!(rt_ess.wake_deadline().is_some(), "essential dot cycle must keep arming wakes");
    let e1 = rt_ess.frame_snapshot(0.5);
    let ed1 = dot_fills(&e1.snapshot);
    assert!(approx(ed1[0].3.a, 1.0, 1e-3), "essential t=0.5 alpha={}", ed1[0].3.a);
}

#[test]
fn dot_cycle_rtl_opacity_filters_continuous_corners_and_native_recovery() {
    // 1. RTL mirroring: dot at x=2, size=4 inside view=16 mirrors to x = 16 - 2 - 4 = 10.
    fn rtl_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(80.0, 80.0)
            .items_start()
            .child(el().size(16.0, 16.0).dir(Direction::Rtl).dot_cycle(DotCycle {
                view: 16.0,
                color: Color::WHITE,
                fps: 30.0,
                dots: SINGLE_ANIM_DOT,
                essential: false,
            }))
    }
    let mut rt_rtl = Runtime::new((), rtl_view, (80.0, 80.0), Env::new(true, 1.0));
    let rtl_snap = rt_rtl.frame_snapshot(0.0).snapshot;
    let rtl_dots = dot_fills(&rtl_snap);
    assert_eq!(rtl_dots.len(), 1);
    assert!(approx_rect(rtl_dots[0].2.rect, [10.0, 4.0, 4.0, 4.0], 1e-4), "rtl={:?}", rtl_dots[0].2.rect);

    // 2. `.opacity(0.5)` scales dot alpha directly; `.layer_opacity(0.5)` on an isolated layer
    //    wraps with `PushOpacityGroup(0.5)` and leaves inner dot alpha unattenuated.
    fn opacity_view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .size(80.0, 40.0)
            .child(
                el().key("direct")
                    .size(16.0, 16.0)
                    .opacity(0.5)
                    .dot_cycle(DotCycle {
                        view: 16.0,
                        color: Color::WHITE,
                        fps: 30.0,
                        dots: SINGLE_ANIM_DOT,
                        essential: false,
                    }),
            )
            .child(
                el().key("isolated")
                    .size(16.0, 16.0)
                    .fill(Color::BLACK)
                    .layer_opacity(0.5)
                    .dot_cycle(DotCycle {
                        view: 16.0,
                        color: Color::WHITE,
                        fps: 30.0,
                        dots: SINGLE_ANIM_DOT,
                        essential: false,
                    }),
            )
    }
    let mut rt_op = Runtime::new((), opacity_view, (80.0, 40.0), Env::new(true, 1.0));
    let op_snap = rt_op.frame_snapshot(0.0).snapshot;
    assert_balanced(&op_snap);
    assert!(
        op_snap.commands.iter().any(|c| matches!(c, PaintCommand::PushOpacityGroup(a) if approx(*a, 0.5, 1e-3))),
        "isolated layer_opacity must emit PushOpacityGroup(0.5)"
    );
    let op_dots = dot_fills(&op_snap);
    let direct = op_dots.iter().find(|d| d.1 == Some("direct")).expect("direct dot");
    let isolated = op_dots.iter().find(|d| d.1 == Some("isolated")).expect("isolated dot");
    assert!(approx(direct.3.a, 0.1, 1e-3), "direct opacity=0.5 * 0.2 = 0.1, got {}", direct.3.a);
    assert!(approx(isolated.3.a, 0.2, 1e-3), "isolated inner alpha stays 0.2, got {}", isolated.3.a);

    // 3. `.brightness(0.5)` and `.color_matrix(ColorMatrix::grayscale(1.0))` modulate dot colours.
    fn filter_view(_: &(), _: &mut Cx<()>) -> El {
        el().size(16.0, 16.0)
            .brightness(0.5)
            .color_matrix(ColorMatrix::grayscale(1.0))
            .dot_cycle(DotCycle {
                view: 16.0,
                color: Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 },
                fps: 30.0,
                dots: SINGLE_ANIM_DOT,
                essential: false,
            })
    }
    let mut rt_flt = Runtime::new((), filter_view, (80.0, 80.0), Env::new(true, 1.0));
    let flt_snap = rt_flt.frame_snapshot(0.0).snapshot;
    assert!(flt_snap.diagnostics.is_empty(), "unexpected diagnostics: {:?}", flt_snap.diagnostics);
    let c = dot_fills(&flt_snap)[0].3;
    assert!(approx(c.r, c.g, 1e-3) && approx(c.g, c.b, 1e-3), "grayscale must equalize RGB: {c:?}");
    assert!(c.r > 0.0 && c.r < 0.25, "brightness(0.5)+grayscale red luma expected small > 0: {c:?}");

    // 4. `.continuous_corners()` emits at most ONE diagnostic (and 0 for square dots).
    fn cc_view(_: &(), _: &mut Cx<()>) -> El {
        let rounded_spec = DotCycle {
            view: 16.0,
            color: Color::WHITE,
            fps: 30.0,
            dots: SINGLE_ANIM_DOT,
            essential: false,
        };
        let square_spec = DotCycle {
            view: 16.0,
            color: Color::WHITE,
            fps: 30.0,
            dots: SQUARE_STEADY_DOT,
            essential: false,
        };
        row()
            .size(120.0, 40.0)
            .child(el().key("bare").size(16.0, 16.0).continuous_corners().dot_cycle(rounded_spec))
            .child(el().key("rad").size(16.0, 16.0).radius(4.0).continuous_corners().dot_cycle(rounded_spec))
            .child(el().key("clip").size(16.0, 16.0).clip_rounded(4.0).continuous_corners().dot_cycle(rounded_spec))
            .child(el().key("sq").size(16.0, 16.0).continuous_corners().dot_cycle(square_spec))
    }
    let mut rt_cc = Runtime::new((), cc_view, (120.0, 40.0), Env::new(true, 1.0));
    let cc_snap = rt_cc.frame_snapshot(0.0).snapshot;
    let cc_keys: Vec<&str> = cc_snap
        .diagnostics
        .iter()
        .filter(|d| d.feature == "continuous_corners")
        .filter_map(|d| d.element_key.as_deref())
        .collect();
    assert_eq!(cc_keys, vec!["bare", "rad", "clip"], "exact 1 diagnostic per rounded node, 0 for square");

    // 5. `set_native_dot_cycles(true)`: snapshot emits semantic dots; subsequent `rt.frame`
    //    recovers Core Animation offload cleanly.
    fn ca_view(_: &(), _: &mut Cx<()>) -> El {
        el().size(16.0, 16.0).dot_cycle(DotCycle {
            view: 16.0,
            color: Color::WHITE,
            fps: 30.0,
            dots: SINGLE_ANIM_DOT,
            essential: false,
        })
    }
    let mut rt_ca = Runtime::new((), ca_view, (80.0, 80.0), Env::new(true, 1.0));
    rt_ca.core_mut().paint.set_native_dot_cycles(true);
    let ca_snap = rt_ca.frame_snapshot(0.0).snapshot;
    assert_eq!(dot_fills(&ca_snap).len(), 1, "snapshot must emit dots even with native offload enabled");
    assert!(rt_ca.core().paint.host_dot_cycles().is_empty());

    rt_ca.frame(0.05);
    assert_eq!(rt_ca.core().paint.host_dot_cycles().len(), 1, "next normal frame must recover CA offload");
    assert_eq!(rt_ca.wake_deadline(), None, "offloaded CA frame must arm 0 wakes");
}

#[test]
fn dot_cycle_sibling_revealed_secure_masked_snapshot_isolation() {
    const SHORT_SECRET: &str = "iii";
    const LONG_SECRET: &str = "nineteen-char-pass!";

    struct State {
        field: TextEdit,
    }

    fn row_view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        row()
            .size(320.0, 60.0)
            .items_start()
            .child(
                text_input(&s.field, style)
                    .key("pw")
                    .single_line()
                    .secure()
                    .revealed(true)
                    .on_edit(|st: &mut State| &mut st.field),
            )
            .child(
                el().key("spin")
                    .size(16.0, 16.0)
                    .pixel_snap(false)
                    .dot_cycle(DotCycle {
                        view: 16.0,
                        color: Color::WHITE,
                        fps: 30.0,
                        dots: SINGLE_ANIM_DOT,
                        essential: false,
                    }),
            )
    }

    let make = |secret: &str| {
        let ts = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).system_fonts(false));
        let field = TextEdit::new(secret).secure().revealed(true);
        Runtime::with_text(State { field }, row_view, (320.0, 60.0), Env::new(true, 1.0), ts)
    };

    let mut rt_short = make(SHORT_SECRET);
    let mut rt_long = make(LONG_SECRET);

    let out_short = rt_short.frame_snapshot(0.0);
    let out_long = rt_long.frame_snapshot(0.0);
    assert_balanced(&out_short.snapshot);
    assert_balanced(&out_long.snapshot);
    assert_zero_leak(&out_short.snapshot, &[], &[SHORT_SECRET]);
    assert_zero_leak(&out_long.snapshot, &[], &[LONG_SECRET, "nineteen", "pass!"]);

    // Masked pass must emit identical sibling dot_cycle positions for short vs long secrets.
    let short_dots = dot_fills(&out_short.snapshot);
    let long_dots = dot_fills(&out_long.snapshot);
    assert_eq!(short_dots.len(), 1);
    assert_eq!(short_dots, long_dots);
    assert_eq!(snapshot_to_json(&out_short.snapshot), snapshot_to_json(&out_long.snapshot));

    // Masked pass must NOT clobber or leak `dot_cycle_ambient` and must keep Pass 1's wake.
    assert!(rt_short.wake_deadline().is_some(), "Pass 1 wake must survive masked rebuild");
    assert_eq!(rt_short.wake_deadline(), rt_long.wake_deadline());
    assert_eq!(rt_short.core().paint.dot_cycle_ambient, None);
}

#[test]
fn dot_cycle_collapsing_container_overflow_pushes_balanced_clip() {
    struct State {
        rows: Vec<&'static str>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w(200.0).children(s.rows.iter().map(|k| {
            let mut item = el()
                .key(*k)
                .w(200.0)
                .h(44.0)
                .motion(Spring::new(0.4, 0.0))
                .transition(Transition::opacity().hold_layout());
            if *k == "b" {
                item = item.dot_cycle(DotCycle {
                    view: 16.0,
                    color: Color::WHITE,
                    fps: 30.0,
                    dots: OVERFLOW_DOT,
                    essential: false,
                });
            }
            item
        }))
    }

    let mut rt = Runtime::new(
        State { rows: vec!["a", "b", "c"] },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, _| s.rows.retain(|k| *k != "b"));
    for _ in 0..5 {
        rt.frame(1.0 / 60.0);
    }
    let out = rt.frame_snapshot(1.0 / 60.0);
    let snap = &out.snapshot;
    assert_balanced(snap);

    let (b_rect, _) = rt.presented("b").expect("collapsing row b still exiting");
    assert!(b_rect[3] > 0.0 && b_rect[3] < 35.0, "b should be actively collapsing, got h={}", b_rect[3]);

    let dot_pos = snap
        .commands
        .iter()
        .position(|c| matches!(c, PaintCommand::Fill { key: Some(k), role: "dot_cycle", .. } if k.as_ref() == "b"))
        .expect("collapsing b must emit overflowing dot_cycle Fill");
    assert!(dot_pos >= 1, "overflowing dot_cycle must be preceded by PushClip");
    match &snap.commands[dot_pos - 1] {
        PaintCommand::PushClip(clip_box) => {
            assert_eq!(clip_box.radii, [0.0; 4]);
            assert!(
                approx_rect(clip_box.rect, b_rect, 1.0),
                "PushClip rect {:?} must match collapsing rect {:?}",
                clip_box.rect,
                b_rect
            );
        }
        other => panic!("expected PushClip before overflowing collapsing dot_cycle, got {other:?}"),
    }
    assert_eq!(
        snap.commands.get(dot_pos + 1),
        Some(&PaintCommand::Pop),
        "PushClip around overflowing dot_cycle must close with Pop"
    );
}
