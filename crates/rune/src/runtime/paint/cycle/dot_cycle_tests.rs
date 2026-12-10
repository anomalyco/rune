//! Cross-platform unit tests for single-element [`DotCycle`] painting, `PaintKeep` copy &
//! clock re-sampling, `loop_step` parity, and macOS Core Animation offload eligibility / fallback.

use crate::{BlendMode, Color, Cx, Cycle, Direction, DotCycle, DotCycleDot, El, Env, Runtime, col, el, row, text};
use crate::render::KIND_RECT;

const TEST_STOPS: &[(f32, f32)] = &[
    (0.0, 1.0),
    (0.25, 0.7),
    (0.5, 0.2),
    (0.75, 0.5),
    (1.0, 1.0),
];

/// Compact 5×5 dot-cycle grid (24 animated dots + 1 steady centre dot), mirroring Soft Radar's
/// topology without depending on `rune-kit`.
fn test_dots() -> &'static [DotCycleDot] {
    static DOTS: std::sync::OnceLock<Vec<DotCycleDot>> = std::sync::OnceLock::new();
    DOTS.get_or_init(|| {
        let mut out = Vec::with_capacity(25);
        for idx in 0..25usize {
            let gx = (idx % 5) as i32 - 2;
            let gy = (idx / 5) as i32 - 2;
            let x = 8.0 + gx as f32 * 3.0 - 1.0;
            let y = 8.0 + gy as f32 * 3.0 - 1.0;
            let steady = gx == 0 && gy == 0;
            let phase = (idx as f32) / 25.0;
            out.push(DotCycleDot {
                x,
                y,
                size: 2.0,
                radius: 0.48,
                still: if steady { 0.64 } else { 0.35 },
                cycle: (!steady).then_some(Cycle {
                    period: 1.8,
                    phase,
                    stops: TEST_STOPS,
                    still: 0.35,
                    fps: 30.0,
                }),
            });
        }
        out
    })
}

fn spinner_el(color: Color, fps: f32) -> El {
    el().size(16.0, 16.0)
        .pixel_snap(false)
        .dot_cycle(DotCycle { view: 16.0, color, fps, dots: test_dots(), essential: false })
}

fn gpu_dot_instances<S: 'static>(rt: &Runtime<S>) -> Vec<crate::render::Instance> {
    rt.instances
        .iter()
        .copied()
        .filter(|q| q.params[1] == KIND_RECT && q.rect[2] > 0.0 && q.rect[2] <= 5.0)
        .collect()
}

#[test]
fn paint_keep_copies_unchanged_rows_with_dot_cycle_spinners_and_resamples_dots() {
    struct ListState {
        labels: Vec<String>,
    }

    fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
        let mut stack = col().key("list").w(240.0).gap(4.0);
        for (idx, label) in s.labels.iter().enumerate() {
            stack = stack.child(
                row()
                    .key(format!("row-{idx}"))
                    .h(24.0)
                    .gap(8.0)
                    .child(spinner_el(Color::WHITE, 30.0).key("spin"))
                    .child(text(label.clone()).key("label")),
            );
        }
        stack
    }

    let make_state = || ListState {
        labels: (0..10).map(|i| format!("Row {i}")).collect(),
    };

    // 1. GPU path with actual PaintKeep copy (`force_copy = true`): mutating 1 of 10 rows copies
    //    all 9 unchanged rows (3 nodes each = 27 nodes) and resamples their 25 dots at clock=0.25.
    let mut rt = Runtime::new(make_state(), list_view, (280.0, 320.0), Env::new(true, 1.0));
    rt.core_mut().set_paint_keep_force_copy(true);
    rt.frame(0.0);
    let dots_t0 = gpu_dot_instances(&rt);
    assert_eq!(dots_t0.len(), 250, "10 single-element spinners × 25 GPU dots");

    rt.update(|s, _| s.labels[4] = "Row 4 updated".into());
    rt.frame(0.25);
    assert!(
        rt.core().paint.keep.last_kept >= 27,
        "all 9 unchanged rows (27 nodes) must be copied by PaintKeep, got {}",
        rt.core().paint.keep.last_kept
    );
    let dots_t25 = gpu_dot_instances(&rt);
    assert_eq!(dots_t25.len(), 250);
    assert_ne!(
        bytemuck::cast_slice::<_, u8>(&dots_t0),
        bytemuck::cast_slice::<_, u8>(&dots_t25),
        "copied GPU dot instances must resample at clock=0.25"
    );

    // Compare copied frame against a fresh repaint at the exact same clock (0.25).
    let mut fresh = Runtime::new(make_state(), list_view, (280.0, 320.0), Env::new(true, 1.0));
    fresh.update(|s, _| s.labels[4] = "Row 4 updated".into());
    fresh.frame(0.25);
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&dots_t25),
        bytemuck::cast_slice::<_, u8>(&gpu_dot_instances(&fresh)),
        "PaintKeep-copied dot-cycle instances must be bit-identical to a fresh paint"
    );

    // 2. Debug verify mode (`force_copy = false`): advancing clock must trigger 0 keep mismatches.
    let mut rt_verify = Runtime::new(make_state(), list_view, (280.0, 320.0), Env::new(true, 1.0));
    rt_verify.frame(0.0);
    rt_verify.update(|s, _| s.labels[4] = "Row 4 updated".into());
    rt_verify.frame(0.25);
    assert!(rt_verify.core().paint.keep.last_kept >= 27);
    #[cfg(debug_assertions)]
    assert_eq!(rt_verify.core().paint.keep.check_mismatches, 0);

    // 3. Core Animation offload path (`native_dot_cycles = true`): all 9 unchanged rows copy cleanly,
    //    all 10 spinners remain offloaded with 0 GPU dot instances and 0 loop wakes.
    let mut rt_ca = Runtime::new(make_state(), list_view, (280.0, 320.0), Env::new(true, 1.0));
    rt_ca.core_mut().paint.set_native_dot_cycles(true);
    rt_ca.core_mut().set_paint_keep_force_copy(true);
    rt_ca.frame(0.0);
    assert_eq!(rt_ca.core().paint.host_dot_cycles().len(), 10);
    assert!(gpu_dot_instances(&rt_ca).is_empty());
    assert_eq!(rt_ca.wake_deadline(), None);

    rt_ca.update(|s, _| s.labels[4] = "Row 4 updated".into());
    rt_ca.frame(0.25);
    assert!(rt_ca.core().paint.keep.last_kept >= 27);
    assert_eq!(rt_ca.core().paint.host_dot_cycles().len(), 10);
    assert!(gpu_dot_instances(&rt_ca).is_empty());
    assert_eq!(rt_ca.wake_deadline(), None);
}

#[test]
fn dot_cycle_gpu_steps_in_place_and_matches_ordinary_frame() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(80.0, 80.0).child(spinner_el(Color::WHITE, 30.0).key("s"))
    }
    let mut rt = Runtime::new((), view, (80.0, 80.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0));
    let due = rt.wake_deadline().expect("30 Hz GPU dot cycle arms wake");
    let dt = due - rt.clock;

    // Checked loop step compares predicted dot instances against an ordinary frame.
    let err = rt.core_mut().loop_step_checked(dt).unwrap_err();
    assert_eq!(err, "checked against an ordinary frame");
    rt.frame(dt);
    let (differ, worst) = rt.core_mut().loop_checked().expect("checked");
    assert_eq!(differ, 0, "dot_cycle loop_step must match ordinary paint (worst={worst})");
}

#[derive(Clone, Copy, Debug)]
enum Case {
    Eligible,
    NonOverlappingSibling,
    OverlappingSibling,
    OverlappingModal,
    ReducedMotion,
    WindowTimeScaleZero,
    NodeTimeScaleZero,
    LinearBlending,
    FadingParent,
    FadingSelf,
    LayerOpacitySelf,
    DimSelf,
    CachedParent,
    BlurredParent,
    RotatedParent,
    ScaledParent,
    ScaleXyParent,
    SkewXyParent,
    SlantedSelf,
    MaskedParent,
    SoftFadeClipParent,
    RoundedClipParent,
    BrightnessParent,
    GrayscaleParent,
    BlendModeParent,
    HeadlessDisabled,
}

#[test]
fn dot_cycle_ca_eligibility_and_fallback_matrix() {
    #[derive(Clone, Copy)]
    struct S {
        case: Case,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        if matches!(s.case, Case::ReducedMotion) {
            cx.reduced_motion(true);
        }
        if matches!(s.case, Case::WindowTimeScaleZero) {
            cx.time_scale(0.0);
        }
        let ink = Color { r: 0.9, g: 0.9, b: 0.95, a: 0.8 };
        let mut spin = spinner_el(ink, 30.0).key("spin");
        match s.case {
            Case::NodeTimeScaleZero => spin = spin.time_scale(0.0),
            Case::FadingSelf => spin = spin.opacity(0.6),
            Case::LayerOpacitySelf => spin = spin.layer_opacity(0.6),
            Case::DimSelf => spin = spin.dim(0.6),
            Case::SlantedSelf => spin = spin.slant(0.25),
            _ => {}
        }
        let mut host = el().key("host").absolute(20.0, 20.0).size(40.0, 40.0).child(spin);
        host = match s.case {
            Case::FadingParent => host.opacity(0.75),
            Case::CachedParent => host.cache(),
            Case::BlurredParent => host.blur(2.0),
            Case::RotatedParent => host.rotate(0.4),
            Case::ScaledParent => host.scale(1.5),
            Case::ScaleXyParent => host.scale_xy(1.2, 1.0),
            Case::SkewXyParent => host.skew_xy(0.2, 0.0),
            Case::MaskedParent => host.mask_fade_x(4.0, 4.0),
            Case::SoftFadeClipParent => host.clip_fade(4.0, 4.0, 4.0, 4.0),
            Case::RoundedClipParent => host.clip_rounded(6.0),
            Case::BrightnessParent => host.brightness(0.8),
            Case::GrayscaleParent => host.grayscale(1.0),
            Case::BlendModeParent => host.blend_mode(BlendMode::Multiply),
            _ => host,
        };
        let mut root = el().key("root").size(200.0, 120.0).child(host);
        match s.case {
            Case::NonOverlappingSibling => {
                root = root.child(
                    el().key("side")
                        .absolute(100.0, 20.0)
                        .size(60.0, 40.0)
                        .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }),
                );
            }
            Case::OverlappingSibling => {
                root = root.child(
                    el().key("popover")
                        .absolute(24.0, 24.0)
                        .size(60.0, 40.0)
                        .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }),
                );
            }
            Case::OverlappingModal => {
                root = root.child(
                    el().key("modal")
                        .absolute(0.0, 0.0)
                        .size(200.0, 120.0)
                        .fill(Color { r: 0.0, g: 0.0, b: 0.0, a: 0.5 })
                        .modal_trap(),
                );
            }
            _ => {}
        }
        root
    }

    let run = |case: Case| -> Runtime<S> {
        let mut rt = Runtime::new(S { case }, view, (200.0, 120.0), Env::new(true, 1.0));
        if !matches!(case, Case::HeadlessDisabled) {
            rt.core_mut().paint.set_native_dot_cycles(true);
        }
        if matches!(case, Case::LinearBlending) {
            rt.set_srgb_blend(false);
        }
        rt.frame(0.0);
        rt
    };

    // Eligible and non-overlapping sibling offload to CA with 0 GPU dot instances and 0 wakes.
    for case in [Case::Eligible, Case::NonOverlappingSibling] {
        let rt = run(case);
        assert_eq!(rt.core().paint.host_dot_cycles().len(), 1, "{case:?}: expected 1 CA draw");
        assert!(gpu_dot_instances(&rt).is_empty(), "{case:?}: expected 0 GPU dot instances");
        assert_eq!(rt.wake_deadline(), None, "{case:?}: CA spinner must arm 0 loop wakes");
        assert!(!rt.animating, "{case:?}: CA spinner must leave window idle");
        assert_eq!(rt.ambient, None, "{case:?}: CA spinner must leave ambient unset");
    }

    // Overlapping sibling/popover falls back to GPU and splices dots strictly BEFORE the popover.
    {
        let rt = run(Case::OverlappingSibling);
        assert!(rt.core().paint.host_dot_cycles().is_empty(), "overlapping sibling must fall back");
        let dots = gpu_dot_instances(&rt);
        assert_eq!(dots.len(), 25, "overlapped spinner must paint 25 GPU dots");
        assert!(rt.wake_deadline().is_some(), "overlapped spinner must arm GPU wake");
        let pop_idx = rt
            .instances
            .iter()
            .position(|q| q.params[1] == KIND_RECT && q.rect == [24.0, 24.0, 60.0, 40.0])
            .expect("popover instance");
        let last_dot_idx = rt
            .instances
            .iter()
            .rposition(|q| q.params[1] == KIND_RECT && q.rect[2] <= 5.0)
            .expect("dot instance");
        assert!(
            last_dot_idx < pop_idx,
            "spliced GPU dots (last={last_dot_idx}) must render behind overlapping popover ({pop_idx})"
        );
    }

    // All other disqualifiers strictly fall back to Rune GPU dot instances.
    let fallbacks = [
        Case::OverlappingModal,
        Case::ReducedMotion,
        Case::WindowTimeScaleZero,
        Case::NodeTimeScaleZero,
        Case::LinearBlending,
        Case::FadingParent,
        Case::FadingSelf,
        Case::LayerOpacitySelf,
        Case::DimSelf,
        Case::CachedParent,
        Case::BlurredParent,
        Case::RotatedParent,
        Case::ScaledParent,
        Case::ScaleXyParent,
        Case::SkewXyParent,
        Case::SlantedSelf,
        Case::MaskedParent,
        Case::SoftFadeClipParent,
        Case::RoundedClipParent,
        Case::BrightnessParent,
        Case::GrayscaleParent,
        Case::BlendModeParent,
        Case::HeadlessDisabled,
    ];
    for case in fallbacks {
        let rt = run(case);
        assert!(
            rt.core().paint.host_dot_cycles().is_empty(),
            "{case:?}: must not offload to CA"
        );
        assert_eq!(
            gpu_dot_instances(&rt).len(),
            25,
            "{case:?}: must fall back to 25 Rune GPU dot instances"
        );
    }
}

#[test]
fn dot_cycle_rtl_hidpi_and_clip_rect() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root").size(100.0, 60.0).child(
            el().key("clip")
                .dir(Direction::Rtl)
                .absolute(10.0, 10.0)
                .size(40.0, 10.0)
                .clip_soft(0.0)
                .child(spinner_el(Color::WHITE, 30.0).key("spin")),
        )
    }
    let mut rt = Runtime::new((), view, (100.0, 60.0), Env::new(true, 2.0));
    rt.core_mut().paint.set_native_dot_cycles(true);
    rt.frame(0.0);

    let draws = rt.core().paint.host_dot_cycles();
    assert_eq!(draws.len(), 1);
    let draw = &draws[0];
    assert!(draw.mirror_x, "RTL parent must set mirror_x");
    let (rect_pt, clip_pt) = draw.points(2.0);
    // Clipped vertically to 10 pt height while full spinner box remains 16×16 pt.
    assert!((rect_pt[2] - 16.0).abs() < 1e-4 && (rect_pt[3] - 16.0).abs() < 1e-4);
    assert!((clip_pt[3] - 10.0).abs() < 1e-4);
}

#[test]
fn dot_cycle_inside_cache_advances_live_on_subsequent_frames() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().key("cached")
            .size(40.0, 40.0)
            .cache()
            .child(spinner_el(Color::WHITE, 30.0).key("spin"))
    }
    let mut rt = Runtime::new((), view, (80.0, 80.0), Env::new(true, 1.0));
    rt.core_mut().paint.set_native_dot_cycles(true);
    rt.frame(0.0);
    assert!(rt.core().paint.host_dot_cycles().is_empty(), "cached DotCycle must stay on GPU");
    let dots_f0 = gpu_dot_instances(&rt);
    assert_eq!(dots_f0.len(), 25, "Frame 0 inside El::cache() must emit 25 GPU dots");
    assert!(rt.wake_deadline().is_some(), "Frame 0 must arm GPU wake");

    // Frame 1+: El::cache() must stay live so the spinner advances instead of freezing Frame 0.
    rt.frame(0.25);
    assert!(rt.core().paint.host_dot_cycles().is_empty());
    let dots_f1 = gpu_dot_instances(&rt);
    assert_eq!(dots_f1.len(), 25, "Frame 1 inside El::cache() must emit 25 live GPU dots");
    assert!(rt.wake_deadline().is_some(), "Frame 1 must keep arming GPU wake");
    assert!(
        dots_f0.iter().zip(&dots_f1).any(|(a, b)| (a.params[3] - b.params[3]).abs() > 1e-3),
        "cached DotCycle opacities must advance on Frame 1 instead of freezing at Frame 0"
    );
}

#[test]
fn dot_cycle_raised_modal_fallback_keeps_paint_keep_sound() {
    struct S {
        label: &'static str,
        cover: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        // Raised overlay sits BEFORE the spinner in tree order so `tree_order == true` paints it
        // AFTER the spinner in z-order, triggering CA overlap-fallback splice while `PaintKeep`
        // recorded out-of-tree-order ranges.
        let mut raised_host = el().key("raised-host").size(160.0, 80.0);
        if s.cover {
            raised_host = raised_host.child(
                el().key("raised-modal")
                    .absolute(0.0, 0.0)
                    .size(160.0, 80.0)
                    .fill(Color { r: 0.0, g: 0.0, b: 0.0, a: 0.5 })
                    .raise(),
            );
        }
        let spin_row = row()
            .key("spin-row")
            .absolute(10.0, 10.0)
            .size(120.0, 24.0)
            .gap(8.0)
            .child(spinner_el(Color::WHITE, 30.0).key("spin"))
            .child(text(s.label).key("label"));
        let trailing = el()
            .key("trailing")
            .absolute(10.0, 44.0)
            .size(80.0, 20.0)
            .fill(Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 });
        el().key("root")
            .size(160.0, 80.0)
            .child(raised_host)
            .child(spin_row)
            .child(trailing)
    }

    let mut rt = Runtime::new(S { label: "v1", cover: true }, view, (160.0, 80.0), Env::new(true, 1.0));
    rt.core_mut().paint.set_native_dot_cycles(true);
    rt.core_mut().set_paint_keep_force_copy(true);
    rt.frame(0.0);

    assert!(rt.core().tree.has_raise);
    assert!(rt.core().paint.fast.last_build_tree_order);
    assert!(rt.core().paint.host_dot_cycles().is_empty(), "raised overlay must force GPU fallback");
    assert_eq!(gpu_dot_instances(&rt).len(), 25, "Frame 0 fallback must splice 25 GPU dots");

    // Frame 1 with sibling update + advanced clock must keep PaintKeep sound without panicking or
    // corrupting copies, matching a fresh GPU paint bit-for-bit.
    let mut fresh = Runtime::new(S { label: "v1", cover: true }, view, (160.0, 80.0), Env::new(true, 1.0));
    fresh.frame(0.0);
    rt.update(|s, _| s.label = "v2");
    fresh.update(|s, _| s.label = "v2");
    rt.frame(0.25);
    fresh.core_mut().paint.keep.off_once = true;
    fresh.frame(0.25);

    assert!(rt.core().paint.host_dot_cycles().is_empty());
    assert_eq!(gpu_dot_instances(&rt).len(), 25);
    assert_eq!(
        bytemuck::cast_slice::<crate::render::Instance, u8>(&rt.instances),
        bytemuck::cast_slice::<crate::render::Instance, u8>(&fresh.instances),
        "Frame 1 after raised-overlay CA fallback must match fresh GPU paint bit-for-bit"
    );

    // Frame 2: dismissing the raised overlay restores clean CA offload with zero GPU dots.
    rt.update(|s, _| s.cover = false);
    rt.frame(0.5);
    assert_eq!(rt.core().paint.host_dot_cycles().len(), 1);
    assert!(gpu_dot_instances(&rt).is_empty());
}

#[test]
fn essential_dot_cycle_keeps_its_core_animation_offload_under_reduced_motion() {
    fn view(essential: &bool, cx: &mut Cx<bool>) -> El {
        cx.reduced_motion(true);
        el().size(80.0, 80.0).child(spinner_el(Color::WHITE, 30.0).dot_cycle(DotCycle {
            view: 16.0, color: Color::WHITE, fps: 30.0, dots: test_dots(), essential: *essential,
        }).key("s"))
    }
    for essential in [false, true] {
        let mut rt = Runtime::new(essential, view, (80.0, 80.0), Env::new(true, 1.0));
        rt.core_mut().paint.set_native_dot_cycles(true);
        assert!(!rt.frame(0.0));
        let hosted = rt.core().paint.host_dot_cycles();
        assert_eq!(hosted.len(), usize::from(essential), "essential={essential}: only a running cycle is offloaded");
        assert!(hosted.iter().all(|d| d.spec.essential));
        // Held, the dots draw on the GPU at their still opacities; offloaded, none do. Neither wakes.
        let dots = gpu_dot_instances(&rt);
        assert_eq!(dots.len(), if essential { 0 } else { 25 });
        assert!(dots.iter().all(|q| q.params[3] == 0.35 || q.params[3] == 0.64), "held dots rest at `still`");
        assert_eq!(rt.wake_deadline(), None);
    }
}
