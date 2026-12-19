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
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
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
#[cfg(feature = "json")]
const LOTTIE_SAMPLE_JSON: &str = r#"{
  "v": "5.12.2",
  "nm": "Loader Spinner",
  "fr": 60,
  "ip": 0,
  "op": 60,
  "w": 100,
  "h": 100,
  "layers": [
    {
      "ind": 1,
      "ty": 4,
      "ip": 0,
      "op": 60,
      "ks": {
        "p": {
          "a": 1,
          "k": [
            { "t": 0, "s": [10, 50] },
            { "t": 60, "s": [90, 50] }
          ]
        },
        "a": { "a": 0, "k": [0, 0] },
        "s": { "a": 0, "k": [100, 100] },
        "r": { "a": 0, "k": 0 },
        "o": { "a": 0, "k": 100 }
      },
      "shapes": [
        { "ty": "rc", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [20, 20] }, "r": { "a": 0, "k": 0 } },
        { "ty": "fl", "c": { "a": 0, "k": [1, 1, 1, 1] }, "o": { "a": 0, "k": 100 } }
      ]
    }
  ]
}"#;

#[cfg(feature = "json")]
struct LottieRuntimeState {
    builds: Arc<AtomicUsize>,
    control: crate::LottieControl,
}

#[cfg(feature = "json")]
#[test]
fn lottie_element_a11y_live_playback_reduced_motion_and_size_invariants() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<crate::runtime::Node>() <= 104, "Node must remain <= 104 bytes");
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx must remain <= 400 bytes, got {}",
        std::mem::size_of::<Tx>()
    );

    let anim = Arc::new(crate::LottieAnimation::from_json_str(LOTTIE_SAMPLE_JSON).expect("valid lottie"));
    let ctrl = crate::LottieControl::new(Arc::clone(&anim));
    let _init = ctrl.step(0.0, false, true);

    let builds = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        LottieRuntimeState { builds: Arc::clone(&builds), control: ctrl.clone() },
        |st: &LottieRuntimeState, _: &mut Cx<LottieRuntimeState>| {
            st.builds.fetch_add(1, Ordering::Relaxed);
            crate::lottie_fit(&st.control, VectorFit::Contain)
                .key("spinner")
                .size(200.0, 100.0)
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );

    let _a0 = rt.frame(0.0);
    assert!(!rt.instances.is_empty(), "lottie element should paint geometry");
    let info = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("spinner"))
        .expect("spinner element info");
    assert_eq!(info.role, "image", "lottie element exposes image role");
    assert_eq!(info.label.as_deref(), Some("Loader Spinner"), "defaults accessible name to Lottie nm");

    let x0 = rt.instances[0].rect[0];
    let initial_builds = builds.load(Ordering::Relaxed);

    let step = ctrl.step(0.5, false, true);
    assert!(step.changed);
    let _a1 = rt.frame(0.5);
    let x1 = rt.instances[0].rect[0];
    assert!(x1 > x0 + 30.0, "lottie element advanced x from {x0} to {x1}");
    assert_eq!(builds.load(Ordering::Relaxed), initial_builds, "zero view rebuilds on frame advance");

    // Reduced motion snaps to static frame 0 with no wakeups.
    let rm = ctrl.step(0.75, true, true);
    assert!(!rm.advancing && rm.next_wake_at.is_none());
    let _a2 = rt.frame(0.75);
    let x_rm = rt.instances[0].rect[0];
    assert!((x_rm - x0).abs() <= 1.0, "reduced motion returns to first frame x={x0}, got {x_rm}");

    // Decorative lottie_static with .a11y_hidden() is omitted from accessibility tree.
    let mut rt_deco = Runtime::new(
        Arc::clone(&anim),
        |a: &Arc<crate::LottieAnimation>, _: &mut Cx<Arc<crate::LottieAnimation>>| {
            crate::lottie_static(Arc::clone(a), 0.25, VectorFit::Contain)
                .key("deco")
                .a11y_hidden()
                .size(100.0, 100.0)
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    let _ad = rt_deco.frame(0.0);
    assert!(!rt_deco.instances.is_empty(), "decorative lottie_static still renders");
    let in_a11y = rt_deco
        .accessibility_tree()
        .nodes
        .iter()
        .any(|(_, n)| n.author_id() == Some("deco"));
    assert!(!in_a11y, "a11y_hidden decorative lottie must be excluded from a11y tree");
}

#[cfg(feature = "json")]
#[test]
fn lottie_cache_loads_cached_animation_into_runtime_and_keeps_size_invariants() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<crate::runtime::Node>() <= 104, "Node must remain <= 104 bytes");
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx must remain <= 400 bytes, got {}",
        std::mem::size_of::<Tx>()
    );

    let cache = crate::LottieCache::new(Arc::new(|| {}));
    let first = cache.load_asset("demo/spinner", LOTTIE_SAMPLE_JSON.as_bytes());
    let second = cache.load_asset("demo/spinner", b"cached-hit".as_slice());
    assert_eq!(first.id(), second.id());

    let anim = first.wait().expect("cached lottie load");
    let anim2 = second.wait().expect("second handle");
    assert!(Arc::ptr_eq(&anim, &anim2), "shared parse across handles");

    let ctrl = first.control().expect("control from ready Lottie");
    let _step = ctrl.step(0.0, false, true);

    let mut rt = Runtime::new(
        ctrl,
        |c: &crate::LottieControl, _: &mut Cx<crate::LottieControl>| {
            crate::lottie_fit(c, VectorFit::Contain).size(100.0, 100.0)
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    let _frame = rt.frame(0.0);
    assert!(!rt.instances.is_empty(), "cached Lottie renders through lottie_fit");
}