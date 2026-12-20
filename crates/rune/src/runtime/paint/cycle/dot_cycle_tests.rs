//! Cross-platform unit tests for single-element [`DotCycle`] painting, `PaintKeep` copy &
//! clock re-sampling, `loop_step` parity, and macOS Core Animation offload eligibility / fallback.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::{BlendMode, Color, Cx, Cycle, Direction, DotCycle, DotCycleDot, El, Env, Runtime, col, el, row, text};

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
        .filter(|q| q.kind() == Some(crate::render::Kind::Rect) && q.rect[2] > 0.0 && q.rect[2] <= 5.0)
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
        rt.core().paint.keep.or_init().last_kept >= 27,
        "all 9 unchanged rows (27 nodes) must be copied by PaintKeep, got {}",
        rt.core().paint.keep.or_init().last_kept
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
    assert!(rt_verify.core().paint.keep.or_init().last_kept >= 27);
    #[cfg(debug_assertions)]
    assert_eq!(rt_verify.core().paint.keep.or_init().check_mismatches, 0);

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
    assert!(rt_ca.core().paint.keep.or_init().last_kept >= 27);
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
            .position(|q| q.kind() == Some(crate::render::Kind::Rect) && q.rect == [24.0, 24.0, 60.0, 40.0])
            .expect("popover instance");
        let last_dot_idx = rt
            .instances
            .iter()
            .rposition(|q| q.kind() == Some(crate::render::Kind::Rect) && q.rect[2] <= 5.0)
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
    assert!(rt.core().paint.fast.or_init().last_build_tree_order);
    assert!(rt.core().paint.host_dot_cycles().is_empty(), "raised overlay must force GPU fallback");
    assert_eq!(gpu_dot_instances(&rt).len(), 25, "Frame 0 fallback must splice 25 GPU dots");

    // Frame 1 with sibling update + advanced clock must keep PaintKeep sound without panicking or
    // corrupting copies, matching a fresh GPU paint bit-for-bit.
    let mut fresh = Runtime::new(S { label: "v1", cover: true }, view, (160.0, 80.0), Env::new(true, 1.0));
    fresh.frame(0.0);
    rt.update(|s, _| s.label = "v2");
    fresh.update(|s, _| s.label = "v2");
    rt.frame(0.25);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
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

#[test]
fn clear_of_soft_fade_matches_shader_edge_order_and_fails_closed() {
    use super::dot_cycle::clear_of_soft_fade;
    use crate::render::{NO_CLIP, STOP_FADE_BIAS, pack_fade};

    // Clip rect in device pixels: [left, top, right, bottom].
    let clip = [10.0, 20.0, 210.0, 120.0];

    // Zero fade is always clear (even flush on clip edges), and preserves `-0.0` sign bits.
    assert_eq!(
        clear_of_soft_fade([10.0, 20.0, 26.0, 36.0], clip, [0.0; 4], NO_CLIP),
        Some([0; 4])
    );
    assert_eq!(
        clear_of_soft_fade([10.0, 20.0, 26.0, 36.0], clip, [-0.0, 0.0, 0.0, 0.0], NO_CLIP),
        Some(pack_fade([-0.0, 0.0, 0.0, 0.0], NO_CLIP, clip))
    );

    // Exact edge order [left, top, right, bottom] matching `pack_fade` and `clip.wgsl`
    // (`hard = vec4(p - c.xy, c.zw - p)`), with 1 px AA apron padding.
    // Left edge (index 0): fade band is [10, 26]; needs bounds[0] - 1 >= 26 -> bounds[0] >= 27.
    assert!(clear_of_soft_fade([27.0, 20.0, 43.0, 36.0], clip, [16.0, 0.0, 0.0, 0.0], clip).is_some());
    assert!(clear_of_soft_fade([26.0, 20.0, 42.0, 36.0], clip, [16.0, 0.0, 0.0, 0.0], clip).is_none());
    assert!(clear_of_soft_fade([20.0, 20.0, 36.0, 36.0], clip, [16.0, 0.0, 0.0, 0.0], clip).is_none());

    // Top edge (index 1): fade band is [20, 36]; needs bounds[1] - 1 >= 36 -> bounds[1] >= 37.
    assert!(clear_of_soft_fade([10.0, 37.0, 26.0, 53.0], clip, [0.0, 16.0, 0.0, 0.0], clip).is_some());
    assert!(clear_of_soft_fade([10.0, 36.0, 26.0, 52.0], clip, [0.0, 16.0, 0.0, 0.0], clip).is_none());

    // Right edge (index 2): fade band is [194, 210]; needs bounds[2] + 1 <= 194 -> bounds[2] <= 193.
    assert!(clear_of_soft_fade([177.0, 20.0, 193.0, 36.0], clip, [0.0, 0.0, 16.0, 0.0], clip).is_some());
    assert!(clear_of_soft_fade([178.0, 20.0, 194.0, 36.0], clip, [0.0, 0.0, 16.0, 0.0], clip).is_none());

    // Bottom edge (index 3): fade band is [104, 120]; needs bounds[3] + 1 <= 104 -> bounds[3] <= 103.
    assert!(clear_of_soft_fade([10.0, 87.0, 26.0, 103.0], clip, [0.0, 0.0, 0.0, 16.0], clip).is_some());
    assert!(clear_of_soft_fade([10.0, 88.0, 26.0, 104.0], clip, [0.0, 0.0, 0.0, 16.0], clip).is_none());

    // Saturated (`off_u == 127`) and f16-underflowed (`w_shader == 0.0`) active faded edges still
    // enforce full 1 px hard-AA clearance against `clip[edge]`.
    let saturated_origin = [-20.0, clip[1], clip[2], clip[3]];
    assert!(clear_of_soft_fade([11.0, 20.0, 27.0, 36.0], clip, [16.0, 0.0, 0.0, 0.0], saturated_origin).is_some());
    assert!(clear_of_soft_fade([10.0, 20.0, 26.0, 36.0], clip, [16.0, 0.0, 0.0, 0.0], saturated_origin).is_none());
    assert!(clear_of_soft_fade([11.0, 20.0, 27.0, 36.0], clip, [1e-10, 0.0, 0.0, 0.0], clip).is_some());
    assert!(clear_of_soft_fade([10.0, 20.0, 26.0, 36.0], clip, [1e-10, 0.0, 0.0, 0.0], clip).is_none());

    // Negative linear widths (used by horizontal TabStrip `ScrollFade::linear`) and explicit-stop
    // widths (`> STOP_FADE_BIAS`, used by `ScrollFade::stops`).
    let tagged_fade = [-16.0, 0.0, STOP_FADE_BIAS + 16.0, 0.0];
    assert_eq!(
        clear_of_soft_fade([27.0, 20.0, 193.0, 36.0], clip, tagged_fade, clip),
        Some(pack_fade(tagged_fade, clip, clip))
    );
    assert!(clear_of_soft_fade([26.0, 20.0, 42.0, 36.0], clip, tagged_fade, clip).is_none());
    assert!(clear_of_soft_fade([178.0, 20.0, 194.0, 36.0], clip, tagged_fade, clip).is_none());

    // Partial scroll fade (`ScrollFade::strength` at 0.25): `raw_w = -64` starts 48 px outside the
    // left clip edge (`origin[0] = 10 - 48 = -38`), so the active ramp only reaches ~16 px inward
    // rather than 64 px.
    let partial_origin = [-38.0, clip[1], clip[2], clip[3]];
    assert!(clear_of_soft_fade([28.0, 40.0, 44.0, 56.0], clip, [-64.0, 0.0, 0.0, 0.0], partial_origin).is_some());
    assert!(clear_of_soft_fade([26.0, 40.0, 42.0, 56.0], clip, [-64.0, 0.0, 0.0, 0.0], partial_origin).is_none());

    // Axis-only clip (`NO_CLIP` on unfaded vertical axis, real clip on faded horizontal axis).
    let axis_clip = [10.0, NO_CLIP[1], 210.0, NO_CLIP[3]];
    assert!(clear_of_soft_fade([30.0, 5.0, 46.0, 21.0], axis_clip, [-16.0, 0.0, -16.0, 0.0], axis_clip).is_some());

    // Fail closed on non-finite fade/clip/origin, empty clip, or unbounded `NO_CLIP` active edge.
    let interior = [60.0, 50.0, 76.0, 66.0];
    assert!(clear_of_soft_fade(interior, clip, [f32::NAN, 0.0, 0.0, 0.0], clip).is_none());
    assert!(clear_of_soft_fade(interior, clip, [f32::INFINITY, 0.0, 0.0, 0.0], clip).is_none());
    assert!(clear_of_soft_fade(interior, clip, [f32::NEG_INFINITY, 0.0, 0.0, 0.0], clip).is_none());
    assert!(clear_of_soft_fade(interior, [50.0, 20.0, 50.0, 120.0], [16.0, 0.0, 0.0, 0.0], clip).is_none());
    assert!(clear_of_soft_fade(interior, NO_CLIP, [16.0, 0.0, 0.0, 0.0], NO_CLIP).is_none());
    assert!(clear_of_soft_fade(interior, clip, [16.0, 0.0, 0.0, 0.0], NO_CLIP).is_none());
}

#[test]
fn dot_cycle_ca_rejects_truncate_fade_text_and_out_of_rect_dots() {
    fn trunc_view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root").size(120.0, 40.0).child(
            text("Long overflowing label text")
                .key("trunc-spin")
                .size(32.0, 16.0)
                .pixel_snap(false)
                .truncate_fade()
                .dot_cycle(DotCycle { view: 16.0, color: Color::WHITE, fps: 30.0, dots: test_dots(), essential: false }),
        )
    }

    let mut rt = Runtime::new((), trunc_view, (120.0, 40.0), Env::new(true, 1.0));
    rt.core_mut().paint.set_native_dot_cycles(true);
    rt.frame(0.0);
    assert!(rt.core().paint.host_dot_cycles().is_empty(), "truncate_fade text node must not offload to CA");
    assert_eq!(gpu_dot_instances(&rt).len(), 25);
    assert!(rt.wake_deadline().is_some());

    // Dots extending outside `[0, view]` would be cropped by macOS's `p.r`-clipped CA layer.
    static OVERHANG_RIGHT: &[DotCycleDot] = &[DotCycleDot {
        x: 15.0,
        y: 6.0,
        size: 2.0,
        radius: 0.48,
        still: 0.5,
        cycle: Some(Cycle { period: 1.8, phase: 0.0, stops: TEST_STOPS, still: 0.5, fps: 30.0 }),
    }];
    static OVERHANG_LEFT: &[DotCycleDot] = &[DotCycleDot {
        x: -0.5,
        y: 6.0,
        size: 2.0,
        radius: 0.48,
        still: 0.5,
        cycle: Some(Cycle { period: 1.8, phase: 0.0, stops: TEST_STOPS, still: 0.5, fps: 30.0 }),
    }];
    fn overhang_view(dots: &&'static [DotCycleDot], _: &mut Cx<&'static [DotCycleDot]>) -> El {
        el().key("root").size(80.0, 40.0).child(
            el().key("spin")
                .absolute(20.0, 10.0)
                .size(16.0, 16.0)
                .pixel_snap(false)
                .dot_cycle(DotCycle { view: 16.0, color: Color::WHITE, fps: 30.0, dots, essential: false }),
        )
    }
    for dots in [OVERHANG_RIGHT, OVERHANG_LEFT] {
        let mut rt_ov = Runtime::new(dots, overhang_view, (80.0, 40.0), Env::new(true, 1.0));
        rt_ov.core_mut().paint.set_native_dot_cycles(true);
        rt_ov.frame(0.0);
        assert!(rt_ov.core().paint.host_dot_cycles().is_empty(), "out-of-rect dots must not offload to CA");
        assert_eq!(gpu_dot_instances(&rt_ov).len(), 1);
    }
}

#[test]
fn dot_cycle_ca_eligible_inside_clip_fade_interior_and_falls_back_on_each_edge() {
    #[derive(Clone, Copy)]
    struct Pos {
        x: f32,
        y: f32,
    }

    fn view(s: &Pos, _: &mut Cx<Pos>) -> El {
        el().key("root").size(160.0, 140.0).child(
            el().key("host")
                .absolute(0.0, 0.0)
                .size(120.0, 100.0)
                .clip_fade(16.0, 16.0, 16.0, 16.0)
                .child(spinner_el(Color::WHITE, 30.0).key("spin").absolute(s.x, s.y)),
        )
    }

    // Non-faded interior of 120×100 with 16 pt fade on all four edges is [16..104] × [16..84].
    // With a 1 px AA margin on a 16×16 spinner, clear positions satisfy x ∈ [17, 87], y ∈ [17, 67]
    // at 1× (and are strictly clear at 2× as well).
    let cases = [
        ("interior", 40.0, 40.0, true),
        ("clear-left", 17.0, 40.0, true),
        ("touch-left-aa", 16.0, 40.0, false),
        ("inside-left", 8.0, 40.0, false),
        ("clear-top", 40.0, 17.0, true),
        ("touch-top-aa", 40.0, 16.0, false),
        ("clear-right", 87.0, 40.0, true),
        ("touch-right-aa", 88.0, 40.0, false),
        ("clear-bottom", 40.0, 67.0, true),
        ("touch-bottom-aa", 40.0, 68.0, false),
    ];

    for scale in [1.0f32, 2.0] {
        for (name, x, y, expect_ca) in cases {
            let mut rt = Runtime::new(Pos { x, y }, view, (160.0, 140.0), Env::new(true, scale));
            rt.core_mut().paint.set_native_dot_cycles(true);
            rt.frame(0.0);
            if expect_ca {
                assert_eq!(
                    rt.core().paint.host_dot_cycles().len(),
                    1,
                    "scale={scale} {name}: expected CA offload outside 16 pt fade band"
                );
                assert!(gpu_dot_instances(&rt).is_empty(), "scale={scale} {name}: expected 0 GPU dots");
                assert_eq!(rt.wake_deadline(), None, "scale={scale} {name}: CA spinner must arm 0 wakes");
            } else {
                assert!(
                    rt.core().paint.host_dot_cycles().is_empty(),
                    "scale={scale} {name}: expected GPU fallback overlapping fade band"
                );
                assert_eq!(
                    gpu_dot_instances(&rt).len(),
                    25,
                    "scale={scale} {name}: expected 25 GPU dots"
                );
                assert!(rt.wake_deadline().is_some(), "scale={scale} {name}: GPU fallback must arm wake");
            }
        }
    }
}

#[test]
fn dot_cycle_scroll_fade_tab_strip_offloads_interior_and_falls_back_in_fade_ramp() { let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    // 1. Horizontal TabStrip-style linear `scroll_fade`: overflowing strip with a spinner at
    //    content x = 80..96 pt inside a 240×32 viewport (16 pt linear edge fades).
    fn horiz_view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root").size(260.0, 48.0).child(
            row()
                .key("strip")
                .size(240.0, 32.0)
                .scroll_x()
                .scroll_fade(crate::ScrollFade::strength(16.0).linear().full_at(0.1))
                .child(
                    el().key("content")
                        .size(480.0, 32.0)
                        .child(spinner_el(Color::WHITE, 30.0).key("spin").absolute(80.0, 8.0)),
                ),
        )
    }

    let mut rt = Runtime::new((), horiz_view, (260.0, 48.0), Env::new(true, 2.0));
    rt.core_mut().paint.set_native_dot_cycles(true);
    rt.core_mut().set_paint_keep_force_copy(true);

    // At scroll_x = 0: right linear fade is active; spinner at x = 80..96 sits cleanly outside it.
    rt.frame(0.0);
    assert_eq!(rt.core().paint.host_dot_cycles().len(), 1, "x=0: interior tab spinner offloads to CA");
    assert!(gpu_dot_instances(&rt).is_empty());
    assert_eq!(rt.wake_deadline(), None);

    // At scroll_x = 20: both left and right 16 pt linear fades are active; spinner at x = 60..76
    // remains cleanly inside [16, 224] and stays offloaded to CA.
    rt.update(|_, tx| tx.scroll_to_instant("strip", 20.0, 0.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint.host_dot_cycles().len(), 1, "x=20: interior tab spinner stays on CA");
    assert!(gpu_dot_instances(&rt).is_empty());
    assert_eq!(rt.ambient, None); rt.frame(0.05); assert_eq!(rt.wake_deadline(), None);

    // At scroll_x = 70: spinner moves to x = 10..26, overlapping the 16 pt left linear fade ramp;
    // must seamlessly fall back to GPU dots with exact edge fade.
    rt.update(|_, tx| tx.scroll_to_instant("strip", 70.0, 0.0));
    rt.frame(2.0 / 60.0);
    assert!(rt.core().paint.host_dot_cycles().is_empty(), "x=70: spinner in left fade ramp must use GPU");
    assert_eq!(gpu_dot_instances(&rt).len(), 25);
    assert!(rt.ambient.is_some_and(|a| (a - 1.0 / 30.0).abs() < 1e-6), "x=70: GPU fallback must arm 30 Hz ambient");
    rt.frame(0.05); assert!(rt.wake_deadline().is_some(), "x=70: GPU fallback wake must persist past scroll hold");

    // Scrolling back to scroll_x = 20 returns the spinner to the interior and resumes CA offload.
    rt.update(|_, tx| tx.scroll_to_instant("strip", 20.0, 0.0));
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.core().paint.host_dot_cycles().len(), 1, "x=20 again: spinner returns to CA");
    assert!(gpu_dot_instances(&rt).is_empty());
    assert_eq!(rt.ambient, None); rt.frame(0.05); assert_eq!(rt.wake_deadline(), None);

    // 2. Vertical TabStrip-style feather & explicit-stops `scroll_fade`.
    fn vert_view(use_stops: &bool, _: &mut Cx<bool>) -> El {
        let fade = if *use_stops {
            crate::ScrollFade::feather(16.0).stops(&[(0.25, 0.16), (0.5, 0.5), (0.75, 0.84)])
        } else {
            crate::ScrollFade::feather(16.0)
        };
        el().key("root").size(140.0, 140.0).child(
            col()
                .key("vstrip")
                .size(120.0, 120.0)
                .scroll(crate::ScrollSpec::default())
                .scroll_fade(fade)
                .child(
                    el().key("vcontent")
                        .size(120.0, 300.0)
                        .child(spinner_el(Color::WHITE, 30.0).key("vspin").absolute(20.0, 50.0)),
                ),
        )
    }
    for use_stops in [false, true] {
        let mut vrt = Runtime::new(use_stops, vert_view, (140.0, 140.0), Env::new(true, 2.0));
        vrt.core_mut().paint.set_native_dot_cycles(true);
        vrt.frame(0.0);

        // Scroll to y = 20: both top and bottom 16 pt fades active; spinner at y = 30..46 is clear.
        vrt.update(|_, tx| tx.scroll_to_instant("vstrip", 0.0, 20.0));
        vrt.frame(1.0 / 60.0);
        assert_eq!(
            vrt.core().paint.host_dot_cycles().len(),
            1,
            "use_stops={use_stops} y=20: interior vertical spinner offloads to CA"
        );
        assert!(gpu_dot_instances(&vrt).is_empty());
        assert_eq!(vrt.ambient, None); vrt.frame(0.05); assert_eq!(vrt.wake_deadline(), None);

        // Scroll to y = 40: spinner at y = 10..26 enters top 16 pt fade ramp -> GPU fallback.
        vrt.update(|_, tx| tx.scroll_to_instant("vstrip", 0.0, 40.0));
        vrt.frame(2.0 / 60.0);
        assert!(
            vrt.core().paint.host_dot_cycles().is_empty(),
            "use_stops={use_stops} y=40: spinner in top fade ramp must use GPU"
        );
        assert_eq!(gpu_dot_instances(&vrt).len(), 25);
        assert!(vrt.ambient.is_some_and(|a| (a - 1.0 / 30.0).abs() < 1e-6), "use_stops={use_stops} y=40: GPU fallback must arm 30 Hz ambient");
        vrt.frame(0.05); assert!(vrt.wake_deadline().is_some(), "use_stops={use_stops} y=40: GPU fallback wake must persist past scroll hold");
    }

    // 3. Overlap fallback inside a partial-ramp `scroll_fade` (`0 < scroll_x < full_at`, so
    //    `fade_origin != content_clip` and `packed_fade[2] & 0x7f > 0`) preserves exact
    //    `packed_fade` metadata, matching a fresh GPU paint bit-for-bit.
    fn overlapped_partial_scroll_fade_view(cover: &bool, _: &mut Cx<bool>) -> El {
        let mut root = el().key("root").size(260.0, 48.0).child(
            row()
                .key("strip")
                .size(240.0, 32.0)
                .scroll_x()
                .scroll_fade(crate::ScrollFade::strength(16.0).linear().full_at(20.0))
                .child(
                    el().key("content")
                        .size(480.0, 32.0)
                        .child(spinner_el(Color::WHITE, 30.0).key("spin").absolute(80.0, 8.0)),
                ),
        );
        if *cover {
            root = root.child(
                el().key("cover")
                    .absolute(70.0, 4.0)
                    .size(24.0, 24.0)
                    .fill(Color { r: 0.0, g: 0.0, b: 0.0, a: 0.5 }),
            );
        }
        root
    }

    // Uncovered at scroll_x = 5.0 (strength = 0.25 -> off_u > 0): interior spinner offloads to CA.
    let mut ca_partial = Runtime::new(false, overlapped_partial_scroll_fade_view, (260.0, 48.0), Env::new(true, 2.0));
    ca_partial.core_mut().paint.set_native_dot_cycles(true);
    ca_partial.frame(0.0);
    ca_partial.update(|_, tx| tx.scroll_to_instant("strip", 5.0, 0.0));
    ca_partial.frame(1.0 / 60.0);
    assert_eq!(ca_partial.core().paint.host_dot_cycles().len(), 1, "partial-ramp interior spinner offloads to CA");
    assert!(gpu_dot_instances(&ca_partial).is_empty());

    // Covered at scroll_x = 5.0: late overlap fallback splices bit-identical `packed_fade` (with `off_u > 0`).
    let mut ca_fb = Runtime::new(true, overlapped_partial_scroll_fade_view, (260.0, 48.0), Env::new(true, 2.0));
    ca_fb.core_mut().paint.set_native_dot_cycles(true);
    ca_fb.frame(0.0);
    ca_fb.update(|_, tx| tx.scroll_to_instant("strip", 5.0, 0.0));
    ca_fb.frame(1.0 / 60.0);

    let mut gpu_fresh = Runtime::new(true, overlapped_partial_scroll_fade_view, (260.0, 48.0), Env::new(true, 2.0));
    gpu_fresh.frame(0.0);
    gpu_fresh.update(|_, tx| tx.scroll_to_instant("strip", 5.0, 0.0));
    gpu_fresh.core_mut().paint.keep.or_insert().off_once = true;
    gpu_fresh.frame(1.0 / 60.0);

    assert!(ca_fb.core().paint.host_dot_cycles().is_empty());
    let fb_dots = gpu_dot_instances(&ca_fb);
    assert_eq!(fb_dots.len(), 25);
    assert!(
        (fb_dots[0].fade[2] & 0x7f) > 0,
        "partial scroll_fade at scroll_x=5 / full_at=20 must carry non-zero left off_u in fade[2], got {:#x}",
        fb_dots[0].fade[2]
    );
    assert_eq!(
        bytemuck::cast_slice::<crate::render::Instance, u8>(&ca_fb.instances),
        bytemuck::cast_slice::<crate::render::Instance, u8>(&gpu_fresh.instances),
        "overlap fallback under partial scroll_fade must match fresh GPU paint bit-for-bit"
    );
}

#[test]
fn dot_cycle_fps_quantization_skips_substep_resamples_and_preserves_display_rate() {
    let spec_30 = DotCycle {
        view: 16.0,
        color: Color::WHITE,
        fps: 30.0,
        dots: test_dots(),
        essential: false,
    };
    assert_eq!(spec_30.sample_clock(0.0), 0.0);
    assert_eq!(spec_30.sample_clock(1.0 / 165.0), 0.0);
    assert_eq!(spec_30.sample_clock(5.0 / 165.0), 0.0);
    assert_eq!(spec_30.sample_clock(6.0 / 165.0), 1.0 / 30.0);

    for raw_fps in [Cycle::DISPLAY_RATE, -10.0, f32::NAN] {
        let spec_disp = DotCycle { fps: raw_fps, ..spec_30 };
        let t = 1.0 / 165.0;
        assert_eq!(spec_disp.sample_clock(t).to_bits(), t.to_bits());
    }

    struct TickState {
        fps: f32,
        counter: u32,
    }
    fn tick_view(s: &TickState, _: &mut Cx<TickState>) -> El {
        col()
            .key("root")
            .size(160.0, 64.0)
            .child(el().key("spin_wrap").size(24.0, 24.0).child(spinner_el(Color::WHITE, s.fps).key("spin")))
            .child(text(format!("c{}", s.counter)).key("ctr"))
    }

    // 30 Hz spinner driven at 165 Hz: >= 4 of every 5 kept-copy frames keep bit-identical dots.
    let dt_165 = 1.0 / 165.0;
    let mut rt = Runtime::new(
        TickState { fps: 30.0, counter: 0 },
        tick_view,
        (160.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_paint_keep_force_copy(true);
    rt.frame(0.0);
    let mut prev_dots = gpu_dot_instances(&rt);
    let (mut unchanged, mut changed) = (0usize, 0usize);
    for step in 1..=15u32 {
        rt.update(|s, _| s.counter = step);
        rt.frame(dt_165);
        let cur_dots = gpu_dot_instances(&rt);
        assert_eq!(cur_dots.len(), 25);
        if bytemuck::cast_slice::<_, u8>(&cur_dots) == bytemuck::cast_slice::<_, u8>(&prev_dots) {
            unchanged += 1;
        } else {
            changed += 1;
        }
        prev_dots = cur_dots;
    }
    assert!(unchanged >= 12, "30 Hz at 165 Hz must skip >= 12/15 frames, got {unchanged}");
    assert!(changed >= 2, "30 Hz at 165 Hz must advance across step boundaries, got {changed}");

    let final_clock = rt.clock;
    let mut fresh = Runtime::new(
        TickState { fps: 30.0, counter: 15 },
        tick_view,
        (160.0, 64.0),
        Env::new(true, 1.0),
    );
    fresh.frame(final_clock);
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&prev_dots),
        bytemuck::cast_slice::<_, u8>(&gpu_dot_instances(&fresh)),
        "quantized PaintKeep-copied dots must match fresh paint bit-for-bit"
    );

    // Cycle::DISPLAY_RATE spinner at 165 Hz updates on every single frame (never quantized).
    let mut disp = Runtime::new(
        TickState { fps: Cycle::DISPLAY_RATE, counter: 0 },
        tick_view,
        (160.0, 64.0),
        Env::new(true, 1.0),
    );
    disp.core_mut().set_paint_keep_force_copy(true);
    disp.frame(0.0);
    let mut prev_disp = gpu_dot_instances(&disp);
    for step in 1..=6u32 {
        disp.update(|s, _| s.counter = step);
        disp.frame(dt_165);
        let cur = gpu_dot_instances(&disp);
        assert_ne!(
            bytemuck::cast_slice::<_, u8>(&cur),
            bytemuck::cast_slice::<_, u8>(&prev_disp),
            "DISPLAY_RATE spinner must update on every 165 Hz frame (step={step})"
        );
        prev_disp = cur;
    }
}

#[test]
fn single_dot_cycle_under_folded_translucent_parent_preserves_opacity_across_ticks() {
    static ONE_DOT: &[DotCycleDot] = &[DotCycleDot {
        x: 4.0, y: 4.0, size: 4.0, radius: 0.5, still: 0.5,
        cycle: Some(Cycle { period: 1.0, phase: 0.0, stops: TEST_STOPS, still: 0.5, fps: 30.0 }),
    }];
    fn view(counter: &u32, _: &mut Cx<u32>) -> El {
        let dot = el().key("dot").size(16.0, 16.0).pixel_snap(false)
            .dot_cycle(DotCycle { view: 16.0, color: Color::WHITE, fps: 30.0, dots: ONE_DOT, essential: false });
        col().key("root").size(120.0, 64.0)
            .child(el().key("faded").size(20.0, 20.0).layer_opacity(0.5).child(dot))
            .child(text(format!("c{counter}")).key("ctr"))
    }
    let mut rt = Runtime::new(0u32, view, (120.0, 64.0), Env::new(true, 1.0));
    rt.core_mut().set_paint_keep_force_copy(true);
    rt.frame(0.0);
    let d0 = gpu_dot_instances(&rt);
    assert_eq!(d0.len(), 1);
    assert!((d0[0].params[3] - 0.5).abs() < 1e-4, "initial folded opacity must be 0.5, got {}", d0[0].params[3]);

    // Sub-step inside the same 30 Hz quantum keeps the folded dot bit-identical.
    rt.update(|c, _| *c = 1);
    rt.frame(1.0 / 165.0);
    assert_eq!(bytemuck::cast_slice::<_, u8>(&gpu_dot_instances(&rt)), bytemuck::cast_slice::<_, u8>(&d0));

    // Next 30 Hz tick must resample with the folded 0.5 opacity (never snap back to 1.0).
    rt.update(|c, _| *c = 2);
    rt.frame(1.0 / 30.0);
    let d2 = gpu_dot_instances(&rt);
    assert_eq!(d2.len(), 1);
    assert!(d2[0].params[3] < d0[0].params[3] && d2[0].params[3] <= 0.51, "folded dot opacity drifted: {}", d2[0].params[3]);

    let mut fresh = Runtime::new(2u32, view, (120.0, 64.0), Env::new(true, 1.0));
    fresh.frame(rt.clock);
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&d2),
        bytemuck::cast_slice::<_, u8>(&gpu_dot_instances(&fresh)),
        "quantized kept-copy tick under folded layer_opacity must match fresh paint bit-for-bit"
    );
}

#[cfg(feature = "text-edit")]
#[test]
fn caret_blink_offloads_to_ca_and_suppresses_idle_wakes() {
    use crate::platform::caret_blink::CaretBlinkTiming;
    use crate::{TextEdit, TextStyle, text_input};

    const INK: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    struct S { edit: TextEdit, cover: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("field")
            .label("field")
            .size(160.0, 32.0)
            .caret(INK, Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 })
            .caret_blink(true)
            .on_edit(|s: &mut S| &mut s.edit);
        let mut root = el().key("root").size(200.0, 60.0).child(field);
        if s.cover {
            root = root.child(el().key("cover").absolute(0.0, 0.0).size(160.0, 32.0).fill(Color::BLACK));
        }
        root
    }
    let has_red_caret = |rt: &Runtime<S>| {
        rt.instances().iter().any(|q| {
            q.kind() == Some(crate::render::Kind::Rect)
                && (q.fill[0] - 1.0).abs() < 0.02
                && q.fill[1] < 0.02
                && q.fill[2] < 0.02
                && q.fill[3] > 0.5
        })
    };

    let make = |native: bool, cover: bool| {
        let mut edit = TextEdit::new("hello");
        edit.focused = true;
        let mut rt = Runtime::new(S { edit, cover }, view, (200.0, 60.0), Env::new(true, 1.0));
        rt.core_mut().host.window_focused = Some(true);
        rt.core_mut().set_system_caret_blink(Some(CaretBlinkTiming { on: 0.56, off: 0.56 }));
        rt.core_mut().paint.set_native_dot_cycles(true); rt.core_mut().paint.set_native_carets(native);
        rt.frame(0.0);
        rt
    };

    // GPU path: emits caret rect and wakes every 560 ms (10 toggles + 1 initial = 11 frames in 6.0 s).
    let mut gpu = make(false, false);
    assert!(gpu.core().paint.host_carets().is_empty());
    assert!(has_red_caret(&gpu), "GPU path must emit caret rect");
    let (mut gpu_wakes, mut gpu_frames) = (0usize, 1usize);
    while let Some(due) = gpu.wake_deadline() {
        if due > 6.0 { break; }
        let dt = (due - gpu.core().clock).max(1e-4);
        gpu.frame(dt);
        gpu_wakes += 1;
        gpu_frames += 1;
    }
    assert_eq!(gpu_wakes, 10);
    assert_eq!(gpu_frames, 11);

    // CA offload path: promotes to host_carets, omits GPU rect, arms ZERO wakes (1 frame in 6.0 s).
    let mut ca = make(true, false);
    assert_eq!(ca.core().paint.host_carets().len(), 1);
    assert!(!has_red_caret(&ca), "CA-offloaded caret must omit GPU rect");
    let (mut ca_wakes, mut ca_frames) = (0usize, 1usize);
    while let Some(due) = ca.wake_deadline() {
        if due > 6.0 { break; }
        let dt = (due - ca.core().clock).max(1e-4);
        ca.frame(dt);
        ca_wakes += 1;
        ca_frames += 1;
    }
    assert_eq!(ca_wakes, 0);
    assert_eq!(ca_frames, 1);

    // Flipping native_carets off (capture/trace/fullscreen) immediately demotes back to GPU and arms wake.
    ca.core_mut().paint.set_native_carets(false);
    ca.frame(0.1);
    assert!(ca.core().paint.host_carets().is_empty());
    assert!(has_red_caret(&ca));
    assert!(ca.wake_deadline().is_some());

    // Re-enabling native_carets re-promotes with zero wakes.
    ca.core_mut().paint.set_native_carets(true);
    ca.frame(0.1);
    assert_eq!(ca.core().paint.host_carets().len(), 1);
    assert!(!has_red_caret(&ca));
    assert_eq!(ca.wake_deadline(), None);

    // Unfocusing clears host_carets.
    ca.core_mut().host.window_focused = Some(false);
    ca.frame(0.1);
    assert!(ca.core().paint.host_carets().is_empty());

    // Overlapped caret demotes to GPU and arms wake.
    let ov = make(true, true);
    assert!(ov.core().paint.host_carets().is_empty(), "overlapped caret must fall back to GPU");
    assert!(has_red_caret(&ov), "overlapped caret must splice GPU rect");
    assert!(ov.wake_deadline().is_some(), "overlapped caret must arm GPU wake");
}

#[cfg(feature = "text-edit")]
#[test]
fn caret_and_dot_cycle_overlap_preserves_paint_order() {
    use crate::platform::caret_blink::CaretBlinkTiming;
    use crate::{TextEdit, TextStyle, text_input};

    const INK: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    struct S { edit: TextEdit, dot_first: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("field").label("field").absolute(0.0, 0.0).size(160.0, 32.0)
            .caret(INK, Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 })
            .caret_blink(true)
            .on_edit(|s: &mut S| &mut s.edit);
        let spin = spinner_el(Color::WHITE, 30.0).key("spin").absolute(0.0, 0.0);
        let root = el().key("root").size(200.0, 60.0);
        if s.dot_first { root.child(spin).child(field) } else { root.child(field).child(spin) }
    }
    let run = |dot_first: bool| {
        let mut edit = TextEdit::new("");
        edit.focused = true;
        let mut rt = Runtime::new(S { edit, dot_first }, view, (200.0, 60.0), Env::new(true, 1.0));
        rt.core_mut().host.window_focused = Some(true);
        rt.core_mut().set_system_caret_blink(Some(CaretBlinkTiming { on: 0.56, off: 0.56 }));
        rt.core_mut().paint.set_native_dot_cycles(true); rt.core_mut().paint.set_native_carets(true);
        rt.frame(0.0);
        (rt.core().paint.host_dot_cycles().len(), rt.core().paint.host_carets().len())
    };
    // Spinner painted before caret: spinner demotes to GPU so caret stays on CA above it.
    assert_eq!(run(true), (0, 1));
    // Spinner painted after caret: spinner stays on CA, caret demotes to GPU below it.
    assert_eq!(run(false), (1, 0));
}

#[cfg(feature = "text-edit")]
#[test]
fn caret_in_scrolled_viewport_tracks_scroll_and_dot_fallback_across_slot_boundary() {
    use crate::platform::caret_blink::CaretBlinkTiming;
    use crate::{TextEdit, TextStyle, text_input};

    const INK: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    const BG: Color = Color { r: 0.0, g: 0.5, b: 0.0, a: 1.0 };
    struct S { edit: TextEdit }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        // Spinner in base slot 0 overlapped by a cover (forces dot fallback splice), followed by
        // a tall scrollable container (creating a retained/spatial boundary) and an overlapped
        // caret in slot 1 (forces caret fallback splice after the capture boundary).
        el().key("root").size(240.0, 220.0)
            .child(spinner_el(Color::WHITE, 30.0).key("spin").absolute(0.0, 0.0))
            .child(el().key("spin-cover").absolute(0.0, 0.0).size(20.0, 20.0).fill(Color::BLACK))
            .child(
                col().key("scroller").absolute(0.0, 30.0).size(200.0, 80.0).scroll(crate::ScrollSpec::default())
                    .child(el().key("pad").size(180.0, 300.0))
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("field").label("field").absolute(0.0, 120.0).size(160.0, 32.0)
                    .fill(BG)
                    .caret(INK, Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 })
                    .caret_blink(true)
                    .on_edit(|s: &mut S| &mut s.edit)
            )
            .child(el().key("caret-cover").absolute(0.0, 120.0).size(160.0, 32.0).fill(Color::BLACK))
    }
    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(S { edit }, view, (240.0, 220.0), Env::new(true, 1.0));
    rt.core_mut().host.window_focused = Some(true);
    rt.core_mut().set_system_caret_blink(Some(CaretBlinkTiming { on: 0.56, off: 0.56 }));
    rt.core_mut().paint.set_native_dot_cycles(true); rt.core_mut().paint.set_native_carets(true);
    rt.frame(0.0);

    assert!(rt.core().paint.host_dot_cycles().is_empty());
    assert!(rt.core().paint.host_carets().is_empty());
    let bg_idx = rt.instances().iter().position(|q| q.kind() == Some(crate::render::Kind::Rect) && q.fill[1] > 0.15 && q.fill[0] < 0.02);
    let caret_idx = rt.instances().iter().position(|q| q.kind() == Some(crate::render::Kind::Rect) && (q.fill[0] - 1.0).abs() < 0.02 && q.fill[1] < 0.02 && q.fill[2] < 0.02 && q.fill[3] > 0.5);
    let (Some(bi), Some(ci)) = (bg_idx, caret_idx) else {
        panic!("expected both input background and spliced caret rect (bg={bg_idx:?}, caret={caret_idx:?})");
    };
    assert!(ci > bi, "spliced caret ({ci}) must remain after its own background ({bi})");
}

#[cfg(feature = "text-edit")]
#[test]
fn caret_inside_scroll_container_updates_without_drift_and_spatial_stays_on_gpu() {
    use crate::platform::caret_blink::CaretBlinkTiming;
    use crate::{TextEdit, TextStyle, text_input};

    const INK: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    struct S { edit: TextEdit }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().key("root").size(240.0, 160.0).child(
            col().key("scroller").size(200.0, 100.0).scroll(crate::ScrollSpec::default())
                .child(el().key("top").size(180.0, 20.0))
                .child(
                    text_input(&s.edit, TextStyle::new(14.0, 400.0))
                        .key("field").label("field").size(160.0, 32.0)
                        .caret(INK, Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 })
                        .caret_blink(true)
                        .on_edit(|s: &mut S| &mut s.edit)
                )
                .child(el().key("bot").size(180.0, 300.0))
        )
    }
    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(S { edit }, view, (240.0, 160.0), Env::new(true, 1.0));
    rt.core_mut().host.window_focused = Some(true);
    rt.core_mut().set_system_caret_blink(Some(CaretBlinkTiming { on: 0.56, off: 0.56 }));
    rt.core_mut().paint.set_native_carets(true);
    rt.frame(0.0);

    let has_red_gpu = |rt: &Runtime<S>| {
        rt.instances().iter().any(|q| {
            q.kind() == Some(crate::render::Kind::Rect)
                && (q.fill[0] - 1.0).abs() < 0.02
                && q.fill[1] < 0.02
                && q.fill[2] < 0.02
                && q.fill[3] > 0.5
        })
    };
    let before = rt.core().paint.host_carets().first().copied();
    if before.is_none() {
        assert!(has_red_gpu(&rt), "non-offloaded caret must emit GPU rect before scroll");
    }
    rt.update(|_, tx| tx.scroll_to_instant("scroller", 0.0, 15.0));
    rt.frame(0.016);
    if let Some(before) = before {
        if let Some(after) = rt.core().paint.host_carets().first().copied() {
            assert!((after.rect[1] - (before.rect[1] - 15.0)).abs() <= 1.5, "before={before:?} after={after:?}");
        } else {
            assert!(has_red_gpu(&rt), "CA-to-GPU demotion during scroll must emit GPU rect");
            assert!(rt.wake_deadline().is_some(), "CA-to-GPU demotion during scroll must arm wake");
        }
    } else {
        assert!(rt.core().paint.host_carets().is_empty());
        assert!(has_red_gpu(&rt), "GPU caret must remain emitted after scroll");
    }
}

#[cfg(all(feature = "text-edit", feature = "retained-paint"))]
#[test]
fn dot_fallback_in_slot_0_shifts_caret_candidate_in_slot_1() {
    use crate::platform::caret_blink::CaretBlinkTiming;
    use crate::runtime::paint::keep::cycle::dot_cycle::PaintCycleDotCycleCoreExt as _;
    use crate::runtime::paint::state::{CaCaretCandidate, CaDotCandidate};
    use crate::runtime::selection::blink::CaretFingerprint;
    use rune_motion::NodeId;

    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().key("root").size(200.0, 120.0)
                .child(el().key("bg").absolute(0.0, 40.0).size(100.0, 30.0).fill(Color::WHITE))
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let base_len = rt.instances().len();
    assert!(base_len >= 1);
    let core = rt.core_mut();
    core.paint.clear_dot_cycles();
    core.paint.in_paint_build.set(true);
    let dot_seq = core.paint.next_ca_seq();
    let caret_seq = core.paint.next_ca_seq();
    core.paint.ca_dot_candidates.push(CaDotCandidate {
        ca_seq: dot_seq,
        node: 0,
        id: NodeId(10),
        after_instance: 0,
        retained_slot: 0,
        rect: [0.0, 40.0, 16.0, 16.0],
        visible_edges: [0.0, 40.0, 16.0, 56.0],
        content_clip: [0.0, 0.0, 200.0, 120.0],
        packed_fade: [0; 4],
        color: Color::WHITE,
        opacity: 1.0,
        srgb: true,
        continuous: false,
        mirror_x: false,
        mark: 0,
        wakes: false,
        node_time_scale: 1.0,
        spec: DotCycle { view: 16.0, color: Color::WHITE, fps: 30.0, dots: test_dots(), essential: false },
    });
    core.paint.ca_caret_candidates.push(CaCaretCandidate {
        node: 0,
        id: NodeId(20),
        ca_seq: caret_seq,
        ordinal: 0,
        after_instance: base_len,
        retained_slot: 1,
        rect: [10.0, 100.0, 2.0, 16.0],
        visible_edges: [10.0, 100.0, 12.0, 116.0],
        clip: [0.0, 0.0, 200.0, 120.0],
        fade: [0.0; 4],
        color: Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 },
        opacity: 1.0,
        radius: 0.0,
        srgb: true,
        mark: 0,
        blink_alpha: 1.0,
        started: 0.0,
        on_secs: 0.56,
        off_secs: 0.56,
        target: CaretFingerprint {
            node: NodeId(20), anchor: 0, focus: 0, upstream: false, text_len: 0, around_hash: 0, extra_hash: 0,
        },
        timing: CaretBlinkTiming { on: 0.56, off: 0.56 },
        loop_vis: true,
    });
    let mut ambient = None;
    core.resolve_ca_dot_cycles(&mut ambient);
    let inserted = core.instances.len() - base_len;
    assert!(inserted > 0, "overlapped slot-0 dot candidate must splice GPU dots");
    assert_eq!(
        core.paint.ca_caret_candidates[0].after_instance,
        base_len + inserted,
        "slot-1 caret candidate's global after_instance must advance by {inserted}",
    );
    core.resolve_ca_carets();
    assert_eq!(core.paint.host_carets().len(), 1);
    assert!(!core.paint.in_paint_build.get());
}
