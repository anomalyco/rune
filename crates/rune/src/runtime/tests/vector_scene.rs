use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{
    AnimPlayback, Color, Cx, El, Env, LiveShape, Runtime, Track, Transform2D, Tx, VectorFit,
    VectorGroup, VectorPlayer, VectorScene, VectorShape, canvas_live, canvas_vector,
    canvas_vector_fit,
};

fn demo_scene() -> Arc<VectorScene> {
    Arc::new(
        VectorScene::new(100.0, 100.0).group(
            VectorGroup::new()
                .transform(
                    Track::at(0.0, Transform2D::new().translated([0.0, 0.0]))
                        .linear(1.0, Transform2D::new().translated([40.0, 0.0])),
                )
                .shape(VectorShape::rect([0.0, 0.0, 20.0, 20.0]).fill_color(Color::WHITE)),
        ),
    )
}

struct LiveState {
    builds: Arc<AtomicUsize>,
    live: LiveShape,
}

#[test]
fn canvas_vector_helpers_live_sync_and_size_invariants() {
    assert_eq!(std::mem::size_of::<El>(), 192, "El must remain 192 bytes");
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx must remain <= 400 bytes, got {}",
        std::mem::size_of::<Tx>()
    );

    let scene = demo_scene();

    // 1. canvas_vector and canvas_vector_fit emit geometry into the uber-quad pipeline.
    let mut rt = Runtime::new(
        Arc::clone(&scene),
        |s: &Arc<VectorScene>, _: &mut Cx<Arc<VectorScene>>| {
            canvas_vector(s, 0.5).size(200.0, 200.0)
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    let _anim = rt.frame(0.0);
    assert!(!rt.instances.is_empty(), "canvas_vector should emit rect instance");

    let mut rt_fit = Runtime::new(
        Arc::clone(&scene),
        |s: &Arc<VectorScene>, _: &mut Cx<Arc<VectorScene>>| {
            canvas_vector_fit(Arc::clone(s), 0.0, VectorFit::Contain).size(400.0, 200.0)
        },
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    let _anim_fit = rt_fit.frame(0.0);
    assert!(!rt_fit.instances.is_empty(), "canvas_vector_fit should emit fitted instance");
    // 100x100 contained in 400x200 scales 2x centered at x = 100.
    let q = rt_fit.instances[0];
    assert!((q.rect[0] - 100.0).abs() <= 1.0, "expected centered x≈100, got {}", q.rect[0]);
    assert!((q.rect[2] - 40.0).abs() <= 1.0, "expected scaled width≈40, got {}", q.rect[2]);

    // 2. VectorPlayer + LiveShape updates canvas_live with zero view rebuilds.
    let builds = Arc::new(AtomicUsize::new(0));
    let live = LiveShape::default();
    let mut player = VectorPlayer::new(scene).with_playback(AnimPlayback::play().once());
    let init = player.step_and_sync(0.0, false, true, &live);
    assert!(init.changed);

    let mut rt_live = Runtime::new(
        LiveState { builds: Arc::clone(&builds), live: live.clone() },
        |st: &LiveState, _: &mut Cx<LiveState>| {
            st.builds.fetch_add(1, Ordering::Relaxed);
            canvas_live(&st.live).size(100.0, 100.0)
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    let _a0 = rt_live.frame(0.0);
    let x0 = rt_live.instances[0].rect[0];
    let initial_builds = builds.load(Ordering::Relaxed);

    let step = player.step_and_sync(0.5, false, true, &live);
    assert!(step.changed);
    let _a1 = rt_live.frame(0.5);
    let x1 = rt_live.instances[0].rect[0];
    assert!(x1 > x0 + 15.0, "rect should advance from {x0} to ≈20, got {x1}");
    assert_eq!(builds.load(Ordering::Relaxed), initial_builds, "no view rebuild on live sync");
}