use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;

use crate::{Color, Cx, El, Env, Runtime, el};

fn chart(rev: &Rc<Cell<u64>>, _: &mut Cx<Rc<Cell<u64>>>) -> El {
    let phase = Rc::clone(rev);
    let leaf = el()
        .key("chart")
        .size(80.0, 20.0)
        .shape_with_rev(Rc::clone(rev), move |[_, h], _, shape| {
            shape.rect([0.0, 0.0, 8.0 + phase.get() as f32, h], Color::WHITE)
        });
    crate::col().key("root").child(leaf)
}

#[test]
fn ordinary_draw_without_pointer_motion_reuses_paint() {
    let mut rt = Runtime::new(
        Rc::new(Cell::new(0)),
        chart,
        (80.0, 20.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let paint = rt.core().paint_count();
    rt.frame(0.016);
    assert_eq!(rt.core().paint_count(), paint);
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, 1);
}

#[test]
fn ordinary_draw_splices_a_passive_chart_revision() {
    let rev = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(Rc::clone(&rev), chart, (80.0, 20.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let build = rt.core().tree.build_gen;
    rev.set(12);
    rt.frame(0.016);
    assert_eq!(rt.core().tree.build_gen, build);
    assert!(!rt.core().has_dirty_versioned_shape());
    assert_eq!(rt.core().cache_counts().paint_misses, 1);
    let mut fresh = Runtime::new(rev, chart, (80.0, 20.0), Env::new(true, 1.0));
    fresh.frame(0.0);
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&rt.core().instances),
        bytemuck::cast_slice::<_, u8>(&fresh.core().instances)
    );
}

#[cfg(feature = "media")]
#[test]
fn push_driven_native_surface_unblocks_idle_skip_active_shape_loop_step_and_upload_prefix() {
    use crate::native_surface::{NativeSurface, SurfaceFit, synthetic};
    use crate::render::upload::{BLOCK, same};
    use crate::{Cycle, LiveShape, LiveText, Shape, TextStyle, canvas_live, col, row, text};

    const BG: Color = Color {
        r: 0.1,
        g: 0.12,
        b: 0.16,
        a: 1.0,
    };
    const BAR: Color = Color {
        r: 0.25,
        g: 0.7,
        b: 0.45,
        a: 1.0,
    };
    const SPINNER_STOPS: &[(f32, f32)] = &[(0.0, 0.3), (0.5, 1.0), (1.0, 0.3)];

    struct Scene {
        surface: NativeSurface,
        ls: LiveShape,
        tail: LiveText,
    }

    fn view(st: &Scene, _: &mut Cx<Scene>) -> El {
        let mut prefix = col().key("prefix").w_full().gap(1.0);
        for idx in 0..40usize {
            prefix = prefix.child(
                row()
                    .key(format!("r-{idx}"))
                    .w_full()
                    .h(4.0)
                    .gap(2.0)
                    .fill(BG)
                    .child(el().key(format!("a-{idx}")).size(6.0, 3.0).fill(BAR))
                    .child(
                        el().key(format!("b-{idx}"))
                            .size(8.0, 3.0)
                            .fill(Color::WHITE),
                    ),
            );
        }
        col()
            .key("root")
            .size(320.0, 360.0)
            .fill(Color::BLACK)
            .child(prefix)
            .child(
                el().key("browser")
                    .size(160.0, 80.0)
                    .native_surface(&st.surface, SurfaceFit::Fit),
            )
            .child(canvas_live(&st.ls).key("live-shape").size(80.0, 20.0))
            .child(
                text("seed")
                    .key("tail")
                    .size(200.0, 18.0)
                    .font(TextStyle::new(11.0, 400.0))
                    .color(Color::WHITE)
                    .live_text(&st.tail),
            )
    }

    let surf = NativeSurface::new();
    surf.push_bytes(synthetic(8, 8, 1), 1).unwrap();
    let ls = LiveShape::new(Shape::new().rect([0.0, 0.0, 12.0, 16.0], BAR));
    let tail = LiveText::new("v0");
    let mut rt = Runtime::new(
        Scene {
            surface: surf.clone(),
            ls: ls.clone(),
            tail: tail.clone(),
        },
        view,
        (320.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);
    rt.frame(0.0);
    assert_eq!(rt.surfaces.len(), 1);
    assert!(!rt.core().has_pull_video_surface());

    // 1. Quiet frame hits try_skip_idle_build without re-running RuntimeCore::build().
    let paints0 = rt.core().paint_count();
    let build0 = rt.core().tree.build_gen;
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint_count(), paints0);
    assert_eq!(rt.core().tree.build_gen, build0);
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, 1);

    // 2. Active LiveShape bump hits try_splice_active_shapes without full build().
    assert!(ls.set(Shape::new().rect([0.0, 0.0, 24.0, 16.0], BAR)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().tree.build_gen, build0);
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);

    // 3. Tail update runs full build() and emits a certified UploadPrefixProof covering the prefix.
    let prev = rt.instances.clone();
    tail.set("v1 updated tail text");
    rt.frame(1.0 / 60.0);
    let proof = rt
        .core()
        .upload_prefix_proof(false)
        .expect("push-driven NativeSurface must emit UploadPrefixProof");
    assert!(
        proof.prefix_len >= BLOCK,
        "expected prefix_len >= {BLOCK} with NativeSurface mounted, got {}",
        proof.prefix_len
    );
    assert!(same(
        &rt.instances[..proof.prefix_len],
        &prev[..proof.prefix_len]
    ));

    // 4. Sibling spinner alongside a push-driven NativeSurface runs on loop_step.
    fn spinner_view(s: &NativeSurface, _: &mut Cx<NativeSurface>) -> El {
        col()
            .key("root")
            .size(200.0, 100.0)
            .fill(Color::BLACK)
            .child(
                el().key("surf")
                    .size(80.0, 60.0)
                    .native_surface(s, SurfaceFit::Fit),
            )
            .child(
                el().key("dot")
                    .size(16.0, 16.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .cycle(Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: SPINNER_STOPS,
                        still: 0.5,
                        fps: Cycle::DISPLAY_RATE,
                    }),
            )
    }
    let mut spin_rt = Runtime::new(surf, spinner_view, (200.0, 100.0), Env::new(true, 1.0));
    spin_rt.set_live_visible(true);
    spin_rt.set_system_reduced_motion(false);
    spin_rt.core_mut().wall_start = Some(crate::time::now());
    spin_rt.frame(0.0);
    let spin_paints = spin_rt.core().paint_count();
    let patched = spin_rt
        .core_mut()
        .loop_step(1.0 / 60.0)
        .expect("push-driven NativeSurface must allow loop_step");
    assert!(!patched.is_empty());
    assert_eq!(spin_rt.core().paint_count(), spin_paints);
    assert_eq!(spin_rt.surfaces.len(), 1);
}

#[cfg(feature = "media")]
#[test]
fn pull_video_surface_stays_gated_for_idle_skip_and_loop_step() {
    use crate::{Cycle, Player, SurfaceFit, col};

    const SPINNER_STOPS: &[(f32, f32)] = &[(0.0, 0.3), (0.5, 1.0), (1.0, 0.3)];

    fn video_view(p: &Player, _: &mut Cx<Player>) -> El {
        col()
            .key("root")
            .size(200.0, 100.0)
            .fill(Color::BLACK)
            .child(el().key("clip").size(80.0, 60.0).video(p, SurfaceFit::Fit))
    }

    let mut rt = Runtime::new(
        Player::file("missing.mp4"),
        video_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);
    rt.frame(0.0);
    assert!(rt.core().has_pull_video_surface());
    let paints0 = rt.core().paint_count();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.core().paint.fast.or_init().idle_build_skips,
        0,
        "pull-driven video surface must not skip idle build"
    );
    assert!(rt.core().paint_count() > paints0);

    fn video_spinner_view(p: &Player, _: &mut Cx<Player>) -> El {
        col()
            .key("root")
            .size(200.0, 100.0)
            .fill(Color::BLACK)
            .child(el().key("clip").size(80.0, 60.0).video(p, SurfaceFit::Fit))
            .child(
                el().key("dot")
                    .size(16.0, 16.0)
                    .fill(Color::WHITE)
                    .a11y_hidden()
                    .cycle(Cycle {
                        period: 1.0,
                        phase: 0.0,
                        stops: SPINNER_STOPS,
                        still: 0.5,
                        fps: Cycle::DISPLAY_RATE,
                    }),
            )
    }

    let mut spin_rt = Runtime::new(
        Player::file("missing.mp4"),
        video_spinner_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    spin_rt.set_live_visible(true);
    spin_rt.set_system_reduced_motion(false);
    spin_rt.core_mut().wall_start = Some(crate::time::now());
    spin_rt.frame(0.0);
    if spin_rt.core().needs_commit() {
        spin_rt.frame(1.0 / 60.0);
    }
    assert!(spin_rt.core().has_pull_video_surface());
    let err = spin_rt
        .core_mut()
        .loop_step(1.0 / 60.0)
        .expect_err("pull-driven video surface must stay gated out of loop_step");
    assert!(
        matches!(err, "a native surface" | "a live value"),
        "unexpected pull-video loop_step error: {err}"
    );
}
