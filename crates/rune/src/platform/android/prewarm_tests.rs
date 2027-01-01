use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use super::prewarm::{DEFAULT_FORMAT, PrewarmSlot, select_android_prewarm_gpu};

struct DropCounter {
    drops: Arc<AtomicUsize>,
}

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn prewarm_slot_idle_take_and_wait_return_immediately() {
    let slot: PrewarmSlot<Arc<u32>, u32> = PrewarmSlot::new();
    slot.wait_gpu();
    let gpu = Arc::new(1);
    assert!(slot.take_renderer(|g| Arc::ptr_eq(g, &gpu), DEFAULT_FORMAT, false).is_none());
}

#[test]
fn prewarm_slot_begin_start_is_idempotent() {
    let slot: PrewarmSlot<Arc<u32>, u32> = PrewarmSlot::new();
    assert!(slot.begin_start());
    assert!(!slot.begin_start(), "second call while building must be a no-op");
    slot.run_worker(|| Some(Arc::new(7)), |_, _| Some(42));
    assert!(!slot.begin_start(), "call after ready must be a no-op");
    slot.discard();
    assert!(!slot.begin_start(), "call after discard must be a no-op");
}

#[test]
fn prewarm_slot_matches_default_format_and_same_gpu_exactly_once() {
    let slot: PrewarmSlot<Arc<u32>, u32> = PrewarmSlot::new();
    let gpu = Arc::new(11);
    assert!(slot.begin_start());
    let g_clone = Arc::clone(&gpu);
    slot.run_worker(move || Some(g_clone), |_, fmt| {
        assert_eq!(fmt, DEFAULT_FORMAT);
        Some(99)
    });

    assert_eq!(
        slot.take_renderer(|g| Arc::ptr_eq(g, &gpu), DEFAULT_FORMAT, false),
        Some(99)
    );
    assert_eq!(Arc::strong_count(&gpu), 1, "slot must not retain an extra Arc<Gpu> after take");
    assert_eq!(
        slot.take_renderer(|g| Arc::ptr_eq(g, &gpu), DEFAULT_FORMAT, false),
        None,
        "prewarmed renderer is consumed once"
    );
}

#[test]
fn prewarm_slot_discards_ready_renderer_on_format_mismatch() {
    let slot: PrewarmSlot<Arc<u32>, DropCounter> = PrewarmSlot::new();
    let gpu = Arc::new(1);
    let drops = Arc::new(AtomicUsize::new(0));
    assert!(slot.begin_start());
    let g = Arc::clone(&gpu);
    let d = Arc::clone(&drops);
    slot.run_worker(move || Some(g), move |_, _| Some(DropCounter { drops: d }));

    let taken = slot.take_renderer(
        |w| Arc::ptr_eq(w, &gpu),
        rune_gpu::TextureFormat::Rgba8UnormSrgb,
        false,
    );
    assert!(taken.is_none());
    assert_eq!(drops.load(Ordering::SeqCst), 1, "mismatched renderer must be dropped cleanly");
    assert!(slot.take_renderer(|w| Arc::ptr_eq(w, &gpu), DEFAULT_FORMAT, false).is_none());
}

#[test]
fn prewarm_slot_discards_ready_renderer_on_gpu_mismatch_and_gpu_loss() {
    let drops = Arc::new(AtomicUsize::new(0));
    let slot1: PrewarmSlot<Arc<u32>, DropCounter> = PrewarmSlot::new();
    let gpu_a = Arc::new(1);
    let gpu_b = Arc::new(2);
    assert!(slot1.begin_start());
    let ga = Arc::clone(&gpu_a);
    let d1 = Arc::clone(&drops);
    slot1.run_worker(move || Some(ga), move |_, _| Some(DropCounter { drops: d1 }));
    assert!(slot1.take_renderer(|w| Arc::ptr_eq(w, &gpu_b), DEFAULT_FORMAT, false).is_none());
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    let slot2: PrewarmSlot<Arc<u32>, DropCounter> = PrewarmSlot::new();
    assert!(slot2.begin_start());
    let ga2 = Arc::clone(&gpu_a);
    let d2 = Arc::clone(&drops);
    slot2.run_worker(move || Some(ga2), move |_, _| Some(DropCounter { drops: d2 }));
    assert!(slot2.take_renderer(|w| Arc::ptr_eq(w, &gpu_a), DEFAULT_FORMAT, true).is_none());
    assert_eq!(drops.load(Ordering::SeqCst), 2);
}

#[test]
fn prewarm_slot_waits_for_inflight_matching_renderer() {
    let slot = Arc::new(PrewarmSlot::<Arc<u32>, u32>::new());
    let gpu = Arc::new(5);
    assert!(slot.begin_start());

    let (building_tx, building_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let worker_slot = Arc::clone(&slot);
    let worker_gpu = Arc::clone(&gpu);
    let worker = std::thread::spawn(move || {
        worker_slot.run_worker(
            move || Some(worker_gpu),
            move |_, _| {
                building_tx.send(()).expect("signal building");
                release_rx.recv_timeout(Duration::from_secs(5)).expect("release");
                Some(777)
            },
        );
    });

    building_rx.recv_timeout(Duration::from_secs(5)).expect("worker entered renderer build");
    let taker_slot = Arc::clone(&slot);
    let taker_gpu = Arc::clone(&gpu);
    let (done_tx, done_rx) = mpsc::channel();
    let taker = std::thread::spawn(move || {
        let got = taker_slot.take_renderer(|w| Arc::ptr_eq(w, &taker_gpu), DEFAULT_FORMAT, false);
        done_tx.send(got).expect("send result");
    });

    release_tx.send(()).expect("allow worker to finish");
    let got = done_rx.recv_timeout(Duration::from_secs(5)).expect("taker finished");
    assert_eq!(got, Some(777));
    worker.join().expect("worker join");
    taker.join().expect("taker join");
}

#[test]
fn prewarm_slot_does_not_block_on_inflight_format_mismatch_and_drops_late_result() {
    let slot = Arc::new(PrewarmSlot::<Arc<u32>, DropCounter>::new());
    let gpu = Arc::new(5);
    let drops = Arc::new(AtomicUsize::new(0));
    assert!(slot.begin_start());

    let (building_tx, building_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let worker_slot = Arc::clone(&slot);
    let worker_gpu = Arc::clone(&gpu);
    let worker_drops = Arc::clone(&drops);
    let worker = std::thread::spawn(move || {
        worker_slot.run_worker(
            move || Some(worker_gpu),
            move |_, _| {
                building_tx.send(()).expect("signal building");
                release_rx.recv_timeout(Duration::from_secs(5)).expect("release");
                Some(DropCounter { drops: worker_drops })
            },
        );
    });

    building_rx.recv_timeout(Duration::from_secs(5)).expect("worker entered renderer build");
    // Must return immediately WITHOUT releasing the worker!
    let got = slot.take_renderer(
        |w| Arc::ptr_eq(w, &gpu),
        rune_gpu::TextureFormat::Bgra8Unorm,
        false,
    );
    assert!(got.is_none());

    release_tx.send(()).expect("release worker");
    worker.join().expect("worker join");
    assert_eq!(drops.load(Ordering::SeqCst), 1, "late cancelled renderer must be dropped");
}

#[test]
fn prewarm_slot_wakes_waiters_when_gpu_or_renderer_panics() {
    // 1. Panic in GPU build wakes `wait_gpu` and `take_renderer`.
    let slot_gpu = Arc::new(PrewarmSlot::<Arc<u32>, u32>::new());
    assert!(slot_gpu.begin_start());
    let sg = Arc::clone(&slot_gpu);
    let w1 = std::thread::spawn(move || {
        sg.run_worker(|| -> Option<Arc<u32>> { panic!("boom gpu") }, |_, _| Some(1));
    });
    slot_gpu.wait_gpu();
    let dummy = Arc::new(0);
    assert!(slot_gpu.take_renderer(|w| Arc::ptr_eq(w, &dummy), DEFAULT_FORMAT, false).is_none());
    w1.join().expect("panic caught inside worker");

    // 2. Panic in renderer build wakes `take_renderer`.
    let slot_r = Arc::new(PrewarmSlot::<Arc<u32>, u32>::new());
    let gpu = Arc::new(9);
    assert!(slot_r.begin_start());
    let sr = Arc::clone(&slot_r);
    let wg = Arc::clone(&gpu);
    let (started_tx, started_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    let w2 = std::thread::spawn(move || {
        sr.run_worker(
            move || Some(wg),
            move |_, _| -> Option<u32> {
                started_tx.send(()).expect("started");
                go_rx.recv_timeout(Duration::from_secs(5)).expect("go");
                panic!("boom renderer");
            },
        );
    });
    started_rx.recv_timeout(Duration::from_secs(5)).expect("entered renderer");
    let tr = Arc::clone(&slot_r);
    let tg = Arc::clone(&gpu);
    let (res_tx, res_rx) = mpsc::channel();
    let taker = std::thread::spawn(move || {
        res_tx
            .send(tr.take_renderer(|w| Arc::ptr_eq(w, &tg), DEFAULT_FORMAT, false))
            .expect("send");
    });
    go_tx.send(()).expect("trigger panic");
    assert_eq!(res_rx.recv_timeout(Duration::from_secs(5)).expect("woke"), None);
    w2.join().expect("panic caught inside worker");
    taker.join().expect("taker join");
}

#[test]
fn prewarm_slot_discard_skips_renderer_build_after_gpu_finishes() {
    let slot = Arc::new(PrewarmSlot::<Arc<u32>, u32>::new());
    assert!(slot.begin_start());
    let renderer_called = Arc::new(AtomicBool::new(false));
    let (in_gpu_tx, in_gpu_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();

    let ws = Arc::clone(&slot);
    let rc = Arc::clone(&renderer_called);
    let worker = std::thread::spawn(move || {
        ws.run_worker(
            move || {
                in_gpu_tx.send(()).expect("in gpu");
                go_rx.recv_timeout(Duration::from_secs(5)).expect("go");
                Some(Arc::new(1))
            },
            move |_, _| {
                rc.store(true, Ordering::SeqCst);
                Some(2)
            },
        );
    });

    in_gpu_rx.recv_timeout(Duration::from_secs(5)).expect("waiting in gpu");
    slot.discard();
    go_tx.send(()).expect("release gpu");
    worker.join().expect("worker join");
    assert!(!renderer_called.load(Ordering::SeqCst), "cancelled prewarm skips renderer compile");
}

#[test]
fn prewarm_slot_spawn_failed_and_build_none_do_not_hang() {
    let s1: PrewarmSlot<Arc<u32>, u32> = PrewarmSlot::new();
    assert!(s1.begin_start());
    s1.spawn_failed();
    s1.wait_gpu();
    let g = Arc::new(1);
    assert!(s1.take_renderer(|w| Arc::ptr_eq(w, &g), DEFAULT_FORMAT, false).is_none());

    let s2: PrewarmSlot<Arc<u32>, u32> = PrewarmSlot::new();
    assert!(s2.begin_start());
    s2.run_worker(|| None, |_, _| Some(1));
    assert!(s2.take_renderer(|w| Arc::ptr_eq(w, &g), DEFAULT_FORMAT, false).is_none());

    let s3: PrewarmSlot<Arc<u32>, u32> = PrewarmSlot::new();
    assert!(s3.begin_start());
    let gc = Arc::clone(&g);
    s3.run_worker(move || Some(gc), |_, _| None);
    assert!(s3.take_renderer(|w| Arc::ptr_eq(w, &g), DEFAULT_FORMAT, false).is_none());
}

#[test]
fn select_android_prewarm_gpu_rejects_invalid_masks_and_falls_back_to_gl() {
    let mut probed = Vec::new();
    let picked = select_android_prewarm_gpu(
        &[
            rune_gpu::Backends::empty(),
            rune_gpu::Backends::VULKAN | rune_gpu::Backends::GL,
            rune_gpu::Backends::VULKAN,
            rune_gpu::Backends::GL,
        ],
        |b| b,
        |_, b| {
            probed.push(b);
            if b == rune_gpu::Backends::VULKAN {
                // Simulate backend mismatch rejection.
                Ok(("wrong", rune_gpu::Backend::Gl))
            } else {
                Ok(("gl-ok", rune_gpu::Backend::Gl))
            }
        },
    );
    assert_eq!(picked, Some("gl-ok"));
    assert_eq!(probed, vec![rune_gpu::Backends::VULKAN, rune_gpu::Backends::GL]);
}

#[test]
fn prewarm_slot_concurrent_begin_start_wins_exactly_once() {
    let threads = 8;
    let slot = Arc::new(PrewarmSlot::<Arc<u32>, u32>::new());
    let barrier = Arc::new(std::sync::Barrier::new(threads));
    let wins = Arc::new(AtomicUsize::new(0));

    let handles: Vec<_> = (0..threads)
        .map(|_| {
            let slot = Arc::clone(&slot);
            let barrier = Arc::clone(&barrier);
            let wins = Arc::clone(&wins);
            std::thread::spawn(move || {
                barrier.wait();
                if slot.begin_start() {
                    wins.fetch_add(1, Ordering::SeqCst);
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("join starter thread");
    }

    assert_eq!(wins.load(Ordering::SeqCst), 1, "only one concurrent prewarm call may win");
    assert!(!slot.begin_start(), "subsequent fast-path call must remain a no-op");
}

#[test]
fn prewarm_slot_discard_before_start_prevents_future_begin_start() {
    let slot: PrewarmSlot<Arc<u32>, u32> = PrewarmSlot::new();
    slot.discard();
    assert!(!slot.begin_start(), "discarded idle slot must never start");
    assert!(!slot.begin_start(), "repeat call after discard must stay false");
}

#[test]
fn android_auto_prewarm_gate_respects_cpu_only_env_and_custom_gpu() {
    use super::prewarm::should_auto_prewarm;
    use crate::CpuFirst;

    let cases = [
        (CpuFirst::Auto, None, false, true),
        (CpuFirst::Gpu, None, false, true),
        (CpuFirst::Off, None, false, true),
        (CpuFirst::Only, None, false, false),
        (CpuFirst::Auto, Some("only"), false, false),
        (CpuFirst::Gpu, Some("only"), false, false),
        (CpuFirst::Off, Some("ONLY"), false, false),
        (CpuFirst::Only, Some("auto"), false, true),
        (CpuFirst::Only, Some("gpu"), false, true),
        (CpuFirst::Only, Some("prefer-gpu"), false, true),
        (CpuFirst::Only, Some("off"), false, true),
        (CpuFirst::Only, Some("0"), false, true),
        (CpuFirst::Only, Some("unrecognized"), false, false),
        (CpuFirst::Auto, Some("unrecognized"), false, true),
        (CpuFirst::Gpu, Some("unrecognized"), false, true),
        (CpuFirst::Auto, None, true, false),
        (CpuFirst::Gpu, None, true, false),
        (CpuFirst::Off, Some("0"), true, false),
        (CpuFirst::Only, Some("auto"), true, false),
        (CpuFirst::Only, Some("gpu"), true, false),
    ];
    for (mode, env, has_gpu, expected) in cases {
        assert_eq!(
            should_auto_prewarm(mode, env, has_gpu),
            expected,
            "mode={mode:?} env={env:?} has_gpu={has_gpu}"
        );
    }

    // Calling `embed::prewarm()` manually before `App::run` keeps worker startup one-shot.
    let slot: PrewarmSlot<Arc<u32>, u32> = PrewarmSlot::new();
    let mut started = 0usize;
    if slot.begin_start() {
        started += 1;
    }
    if should_auto_prewarm(CpuFirst::Auto, None, false) && slot.begin_start() {
        started += 1;
    }
    assert_eq!(started, 1, "App::run auto-prewarm after explicit prewarm must not spawn twice");
}

#[test]
fn android_auto_prewarm_specs_gate_handles_empty_cpu_only_mixed_and_env_override() {
    use super::prewarm::should_auto_prewarm_specs;
    use crate::windows::{AnyWindowSpec, WindowSpec};
    use crate::{App, AppSpec, CpuFirst, el};

    let make_spec = || AppSpec::new("Test", (360.0, 640.0), || (), |_, _| el());
    let win = |key: &str, mode: CpuFirst| -> AnyWindowSpec {
        WindowSpec::new(key, make_spec()).cpu_first(mode).into()
    };

    assert!(!should_auto_prewarm_specs(&[], None), "empty specs must skip prewarm");
    assert!(should_auto_prewarm_specs(&[win("main", CpuFirst::Auto)], None));
    assert!(should_auto_prewarm_specs(&[win("main", CpuFirst::Gpu)], None));
    assert!(should_auto_prewarm_specs(&[win("main", CpuFirst::Off)], None));
    assert!(!should_auto_prewarm_specs(&[win("main", CpuFirst::Only)], None));
    assert!(!should_auto_prewarm_specs(
        &[win("a", CpuFirst::Only), win("b", CpuFirst::Only)],
        None,
    ));
    assert!(should_auto_prewarm_specs(
        &[win("a", CpuFirst::Only), win("b", CpuFirst::Auto)],
        None,
    ));
    assert!(!should_auto_prewarm_specs(
        &[win("a", CpuFirst::Auto), win("b", CpuFirst::Off)],
        Some("only"),
    ));
    assert!(should_auto_prewarm_specs(
        &[win("a", CpuFirst::Only)],
        Some("0"),
    ));
    assert!(should_auto_prewarm_specs(
        &[win("a", CpuFirst::Only)],
        Some("gpu"),
    ));
    assert!(!should_auto_prewarm_specs(
        &[win("a", CpuFirst::Gpu)],
        Some("only"),
    ));

    let from_app_only: AnyWindowSpec =
        WindowSpec::from_app("main", App::new(make_spec()).cpu_first(CpuFirst::Only)).into();
    assert!(!should_auto_prewarm_specs(&[from_app_only], None));
}

#[test]
fn android_attach_recovery_backends_covers_initial_recreate_and_lost_device_policies() {
    use super::prewarm::android_attach_recovery_backends;
    use crate::gpu::backend::ANDROID_SURFACE_BACKENDS as BACKENDS;

    // Vulkan healthy before configure (initial or recreate) -> skip Vulkan, probe GL.
    assert_eq!(
        android_attach_recovery_backends(&BACKENDS, rune_gpu::Backend::Vulkan, false, false),
        &[rune_gpu::Backends::GL],
    );
    assert_eq!(
        android_attach_recovery_backends(&BACKENDS, rune_gpu::Backend::Vulkan, false, true),
        &[rune_gpu::Backends::GL],
    );
    // Unpresented Vulkan GPU already lost (surfaceless prewarm) -> skip Vulkan, probe GL.
    assert_eq!(
        android_attach_recovery_backends(&BACKENDS, rune_gpu::Backend::Vulkan, true, false),
        &[rune_gpu::Backends::GL],
    );
    // Previously presented Vulkan GPU lost in background -> retry Vulkan first, then GL.
    assert_eq!(
        android_attach_recovery_backends(&BACKENDS, rune_gpu::Backend::Vulkan, true, true),
        &[rune_gpu::Backends::VULKAN, rune_gpu::Backends::GL],
    );
    // Previously presented GL GPU lost in background -> recreate GL.
    assert_eq!(
        android_attach_recovery_backends(&BACKENDS, rune_gpu::Backend::Gl, true, true),
        &[rune_gpu::Backends::GL],
    );
    // GL healthy before configure (or unpresented) -> no further backend.
    assert!(android_attach_recovery_backends(&BACKENDS, rune_gpu::Backend::Gl, false, false).is_empty());
    assert!(android_attach_recovery_backends(&BACKENDS, rune_gpu::Backend::Gl, false, true).is_empty());
    assert!(android_attach_recovery_backends(&BACKENDS, rune_gpu::Backend::Gl, true, false).is_empty());
    // Unknown backend -> empty.
    assert!(android_attach_recovery_backends(&BACKENDS, rune_gpu::Backend::Noop, true, true).is_empty());
}

#[test]
fn acquire_android_gpu_and_surface_configured_falls_back_from_prewarmed_vulkan_oom_to_gl() {
    use super::prewarm::{CachedGpuOrigin, acquire_android_gpu_and_surface_configured};
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Tracked {
        label: String,
        backend: rune_gpu::Backend,
        log: Rc<RefCell<Vec<String>>>,
    }
    impl Tracked {
        fn new(log: &Rc<RefCell<Vec<String>>>, label: impl Into<String>, backend: rune_gpu::Backend) -> Self {
            let label = label.into();
            log.borrow_mut().push(format!("create:{label}"));
            Self { label, backend, log: Rc::clone(log) }
        }
    }
    impl Drop for Tracked {
        fn drop(&mut self) {
            self.log.borrow_mut().push(format!("drop:{}", self.label));
        }
    }

    let log = Rc::new(RefCell::new(Vec::new()));
    let vk_gpu = Rc::new(Tracked::new(&log, "prewarm:vk", rune_gpu::Backend::Vulkan));
    let shared_cache: Rc<RefCell<Option<Rc<Tracked>>>> = Rc::new(RefCell::new(Some(Rc::clone(&vk_gpu))));
    let probed = RefCell::new(Vec::new());
    let verified = RefCell::new(Vec::new());

    let acquired = acquire_android_gpu_and_surface_configured(
        Some((vk_gpu, CachedGpuOrigin::SurfacelessPrewarm)),
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |gpu| gpu.backend,
        |_| false,
        |_| Ok(Tracked::new(&log, "surface:cached_vk", rune_gpu::Backend::Vulkan)),
        |_, _| true,
        || {
            log.borrow_mut().push("discard_cached".into());
            shared_cache.borrow_mut().take();
        },
        |backend| {
            probed.borrow_mut().push(backend);
            Tracked::new(&log, format!("instance:{backend:?}"), rune_gpu::Backend::Gl)
        },
        |_, backend| Ok(Tracked::new(&log, format!("surface:{backend:?}"), rune_gpu::Backend::Gl)),
        |_, _, backend| {
            assert_eq!(backend, rune_gpu::Backends::GL, "must skip failed Vulkan and probe GL directly");
            Ok((Rc::new(Tracked::new(&log, "gpu:gl", rune_gpu::Backend::Gl)), rune_gpu::Backend::Gl, true))
        },
        |gpu, _| {
            if gpu.backend == rune_gpu::Backend::Vulkan {
                Err("the GPU device was lost (576x1280, Rgba8Unorm, Auto, Mailbox)".into())
            } else {
                Ok("gles-configured")
            }
        },
        |gpu| verified.borrow_mut().push(gpu.label.clone()),
    )
    .expect("must fall back from prewarmed Vulkan configure OOM to GL");

    assert!(acquired.replaced_gpu);
    assert_eq!(acquired.gpu.backend, rune_gpu::Backend::Gl);
    assert_eq!(acquired.configured, "gles-configured");
    assert_eq!(*probed.borrow(), [rune_gpu::Backends::GL]);
    assert_eq!(*verified.borrow(), ["gpu:gl"], "failed Vulkan GPU must never be stored as verified");
    assert!(shared_cache.borrow().is_none(), "discard_cached must evict the failed Vulkan GPU");

    let events = log.borrow().clone();
    let drop_vk_surf = events.iter().position(|e| e == "drop:surface:cached_vk").expect("cached Vulkan surface dropped");
    let drop_vk_gpu = events.iter().position(|e| e == "drop:prewarm:vk").expect("cached Vulkan GPU dropped");
    let create_gl_inst = events.iter().position(|e| e == "create:instance:Backends(GL)").expect("GL instance created");
    let create_gl_surf = events.iter().position(|e| e == "create:surface:Backends(GL)").expect("GL surface created");
    assert!(drop_vk_surf < drop_vk_gpu, "Vulkan surface must drop before Vulkan GPU teardown: {events:?}");
    assert!(drop_vk_gpu < create_gl_inst, "failed prewarm Vulkan GPU must drop before GL probe: {events:?}");
    assert!(drop_vk_surf < create_gl_surf, "Vulkan surface must drop before EGL attaches: {events:?}");
    drop(acquired);
}

#[test]
fn acquire_android_gpu_and_surface_configured_reuses_healthy_vulkan_and_handles_reattach_recovery() {
    use super::prewarm::{CachedGpuOrigin, acquire_android_gpu_and_surface_configured};

    // 1. Healthy prewarmed Vulkan GPU is reused without probing GL.
    let mut discarded = 0usize;
    let mut probed = Vec::new();
    let mut verified = Vec::new();
    let healthy = acquire_android_gpu_and_surface_configured::<_, _, _, _>(
        Some((("vk-prewarm", rune_gpu::Backend::Vulkan), CachedGpuOrigin::SurfacelessPrewarm)),
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |g| g.1,
        |_| false,
        |_| Ok("vk-surface"),
        |_, _| true,
        || discarded += 1,
        |b| { probed.push(b); b },
        |_, _| Ok("fallback-surface"),
        |_, _, _| Ok((("gl", rune_gpu::Backend::Gl), rune_gpu::Backend::Gl, true)),
        |_, _| Ok("vk-config"),
        |g| verified.push(g.0),
    )
    .expect("healthy prewarmed Vulkan must succeed");
    assert!(!healthy.replaced_gpu);
    assert_eq!(healthy.gpu.0, "vk-prewarm");
    assert_eq!(discarded, 0);
    assert!(probed.is_empty());
    assert_eq!(verified, ["vk-prewarm"]);

    // 2. Surface recreate on live Vulkan GPU whose configure OOMs falls back directly to GL.
    probed.clear();
    verified.clear();
    let recreated = acquire_android_gpu_and_surface_configured::<_, _, _, _>(
        Some((("vk-live", rune_gpu::Backend::Vulkan), CachedGpuOrigin::SurfaceVerified { has_presented: true })),
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |g| g.1,
        |_| false,
        |_| Ok("vk-surface"),
        |_, _| true,
        || discarded += 1,
        |b| { probed.push(b); b },
        |_, _| Ok("gl-surface"),
        |_, _, _| Ok((("gl-fallback", rune_gpu::Backend::Gl), rune_gpu::Backend::Gl, true)),
        |g, _| {
            if g.1 == rune_gpu::Backend::Vulkan {
                Err("out of memory".into())
            } else {
                Ok("gl-config")
            }
        },
        |g| verified.push(g.0),
    )
    .expect("recreate Vulkan configure OOM must fall back to GL");
    assert!(recreated.replaced_gpu);
    assert_eq!(recreated.gpu.0, "gl-fallback");
    assert_eq!(discarded, 1);
    assert_eq!(probed, [rune_gpu::Backends::GL]);
    assert_eq!(verified, ["gl-fallback"]);

    // 3. Previously presented Vulkan GPU lost in background retries fresh Vulkan first;
    // if fresh Vulkan succeeds, stays on Vulkan without probing GL.
    probed.clear();
    let recovered_vk = acquire_android_gpu_and_surface_configured::<_, _, _, _>(
        Some((("vk-lost", rune_gpu::Backend::Vulkan), CachedGpuOrigin::SurfaceVerified { has_presented: true })),
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |g| g.1,
        |g| g.0 == "vk-lost",
        |_| unreachable!("lost cached GPU skips make_surface_for_gpu"),
        |_, _| true,
        || {},
        |b| { probed.push(b); b },
        |_, _| Ok("vk-fresh-surface"),
        |_, _, b| {
            assert_eq!(b, rune_gpu::Backends::VULKAN);
            Ok((("vk-fresh", rune_gpu::Backend::Vulkan), rune_gpu::Backend::Vulkan, true))
        },
        |_, _| Ok("vk-fresh-config"),
        |_| {},
    )
    .expect("background-lost healthy Vulkan must recover on Vulkan");
    assert!(recovered_vk.replaced_gpu);
    assert_eq!(recovered_vk.gpu.0, "vk-fresh");
    assert_eq!(probed, [rune_gpu::Backends::VULKAN]);

    // 4. Previously presented Vulkan GPU lost in background whose fresh Vulkan configure OOMs
    // falls through to GL.
    probed.clear();
    let recovered_gl = acquire_android_gpu_and_surface_configured::<_, _, _, _>(
        Some((("vk-lost", rune_gpu::Backend::Vulkan), CachedGpuOrigin::SurfaceVerified { has_presented: true })),
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |g| g.1,
        |g| g.0 == "vk-lost",
        |_| unreachable!("lost cached GPU skips make_surface_for_gpu"),
        |_, _| true,
        || {},
        |b| { probed.push(b); b },
        |_, b| Ok(if b == rune_gpu::Backends::VULKAN { "vk-s" } else { "gl-s" }),
        |_, _, b| {
            if b == rune_gpu::Backends::VULKAN {
                Ok((("vk-fresh", rune_gpu::Backend::Vulkan), rune_gpu::Backend::Vulkan, true))
            } else {
                Ok((("gl-fresh", rune_gpu::Backend::Gl), rune_gpu::Backend::Gl, true))
            }
        },
        |g, _| {
            if g.1 == rune_gpu::Backend::Vulkan {
                Err("vkCreateSwapchainKHR OOM".into())
            } else {
                Ok("gl-fresh-config")
            }
        },
        |_| {},
    )
    .expect("background-lost Vulkan must fall back to GL if fresh Vulkan configure OOMs");
    assert!(recovered_gl.replaced_gpu);
    assert_eq!(recovered_gl.gpu.0, "gl-fresh");
    assert_eq!(probed, [rune_gpu::Backends::VULKAN, rune_gpu::Backends::GL]);

    // 5. Surfaceless prewarmed Vulkan adapter that does not support the surface re-probes full
    // `[VULKAN, GL]` so a surface-capable Vulkan adapter can still be selected.
    probed.clear();
    let reprobed = acquire_android_gpu_and_surface_configured::<_, _, _, _>(
        Some((("vk-surfaceless", rune_gpu::Backend::Vulkan), CachedGpuOrigin::SurfacelessPrewarm)),
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |g| g.1,
        |_| false,
        |_| Ok("vk-surface"),
        |_, _| false,
        || {},
        |b| { probed.push(b); b },
        |_, _| Ok("vk-surface-2"),
        |_, _, _| Ok((("vk-surface-adapter", rune_gpu::Backend::Vulkan), rune_gpu::Backend::Vulkan, true)),
        |_, _| Ok("vk-config"),
        |_| {},
    )
    .expect("unsupported surfaceless prewarm must re-probe Vulkan before GL");
    assert!(reprobed.replaced_gpu);
    assert_eq!(reprobed.gpu.0, "vk-surface-adapter");
    assert_eq!(probed, [rune_gpu::Backends::VULKAN]);
}

#[test]
fn specs_and_stack_union_compositor_features_and_evict_underfeatured_cached_gpu() {
    use super::prewarm::{CachedGpuOrigin, keep_cached_for_features, specs_compositor_features};
    use crate::compose::{Compositor, Frame};
    use crate::{App, AppSpec, Cx, El, WindowSpec, el};

    struct Wants(rune_gpu::Features);
    impl Compositor<()> for Wants {
        fn features(&self) -> rune_gpu::Features { self.0 }
        fn render(&mut self, f: &mut Frame<'_, ()>) { f.draw_ui(); }
    }
    fn view(_: &(), _: &mut Cx<()>) -> El { el() }

    let a = App::new(AppSpec::new("A", (360.0, 800.0), || (), view))
        .compositor(Wants(rune_gpu::Features::IMMEDIATES));
    let b = App::new(AppSpec::new("B", (360.0, 800.0), || (), view))
        .compositor(Wants(rune_gpu::Features::POLYGON_MODE_LINE));
    let specs: Vec<crate::windows::AnyWindowSpec> = vec![
        WindowSpec::from_app("a", a).into(),
        WindowSpec::from_app("b", b).into(),
    ];
    let expected = rune_gpu::Features::IMMEDIATES | rune_gpu::Features::POLYGON_MODE_LINE;
    assert_eq!(specs_compositor_features(&specs), expected);

    let mut stack = super::stack::PageStack::new(Arc::new(|| {}));
    stack.set_initial(specs);
    assert_eq!(stack.compositor_features(), expected);

    // Healthy cached GPU missing requested features is dropped before discard_cached runs so the
    // caller re-probes the full backend list from Vulkan instead of skipping to GL.
    let drops = Arc::new(AtomicUsize::new(0));
    let mut discarded_after_drop = false;
    let kept = keep_cached_for_features(
        Some((DropCounter { drops: Arc::clone(&drops) }, CachedGpuOrigin::SurfacelessPrewarm)),
        |_| false,
        |_| false,
        || discarded_after_drop = drops.load(Ordering::SeqCst) == 1,
    );
    assert!(kept.is_none());
    assert!(discarded_after_drop);

    // Healthy cached GPU that already serves the features is kept untouched.
    let mut discarded = false;
    let kept = keep_cached_for_features(
        Some(("vk-ok", CachedGpuOrigin::SurfacelessPrewarm)),
        |_| false,
        |_| true,
        || discarded = true,
    );
    assert_eq!(kept, Some(("vk-ok", CachedGpuOrigin::SurfacelessPrewarm)));
    assert!(!discarded);

    // Lost cached GPU is left to device-loss recovery rather than evicted as a feature mismatch.
    let kept = keep_cached_for_features(
        Some(("vk-lost", CachedGpuOrigin::SurfacelessPrewarm)),
        |_| true,
        |_| false,
        || discarded = true,
    );
    assert_eq!(kept, Some(("vk-lost", CachedGpuOrigin::SurfacelessPrewarm)));
    assert!(!discarded);
}

#[test]
fn explicit_android_gpu_reuses_supplied_device_and_reports_incompatibility() {
    use std::cell::Cell;
    use super::prewarm::acquire_explicit_android_gpu_and_surface_configured;

    // Healthy, compatible GPU is reused verbatim with replaced_gpu = false and policy installed.
    let mut policy_installed = false;
    let ok = acquire_explicit_android_gpu_and_surface_configured(
        "caller-vk",
        |_| false,
        |_| Ok("surface-1"),
        |_, _| true,
        |_| ("SwiftShader".to_owned(), rune_gpu::Backend::Vulkan),
        |_| policy_installed = true,
        |_, _| Ok(42u32),
    )
    .expect("compatible explicit GPU must succeed");
    assert_eq!(ok.gpu, "caller-vk");
    assert_eq!(ok.configured, 42);
    assert!(!ok.replaced_gpu);
    assert!(policy_installed);

    // Lost GPU fails before creating a surface or installing error policy.
    let touched = Cell::new(false);
    let err = acquire_explicit_android_gpu_and_surface_configured::<_, &str, ()>(
        "caller-lost",
        |_| true,
        |_| { touched.set(true); Ok("s") },
        |_, _| true,
        |_| ("SwiftShader".to_owned(), rune_gpu::Backend::Vulkan),
        |_| touched.set(true),
        |_, _| Ok(()),
    )
    .err().expect("lost explicit GPU must fail");
    assert!(err.contains("lost"), "unexpected error: {err}");
    assert!(!touched.get());

    // Surface creation failure is surfaced without fallback.
    let err = acquire_explicit_android_gpu_and_surface_configured::<_, &str, ()>(
        "caller-vk",
        |_| false,
        |_| Err("no VK_KHR_android_surface".to_owned()),
        |_, _| true,
        |_| ("SwiftShader".to_owned(), rune_gpu::Backend::Vulkan),
        |_| touched.set(true),
        |_, _| Ok(()),
    )
    .err().expect("surface creation error must fail");
    assert!(err.contains("VK_KHR_android_surface"), "unexpected error: {err}");
    assert!(!touched.get());

    // Unsupported adapter/surface fails before installing policy or configuring.
    let err = acquire_explicit_android_gpu_and_surface_configured::<_, &str, ()>(
        "caller-vk",
        |_| false,
        |_| Ok("s"),
        |_, _| false,
        |_| ("SwiftShader".to_owned(), rune_gpu::Backend::Vulkan),
        |_| touched.set(true),
        |_, _| { touched.set(true); Ok(()) },
    )
    .err().expect("unsupported surface must fail");
    assert!(err.contains("SwiftShader") && err.contains("cannot present"), "unexpected error: {err}");
    assert!(!touched.get());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn android_page_stack_forwards_app_with_gpu_once() {
    use crate::render::Gpu;
    use crate::{App, AppSpec, Cx, El, WindowSpec, el};

    fn view(_: &(), _: &mut Cx<()>) -> El { el() }

    let mut plain = super::stack::PageStack::new(Arc::new(|| {}));
    plain.set_initial(vec![
        WindowSpec::from_app("main", App::new(AppSpec::new("Plain", (360.0, 800.0), || (), view))).into(),
    ]);
    assert!(plain.take_initial_gpu().is_none());

    let Ok(gpu) = Gpu::try_for_display(Gpu::instance(), rune_gpu::Features::empty()) else {
        return;
    };
    let expected_key = gpu.device.key();
    let app = App::new(AppSpec::new("WithGpu", (360.0, 800.0), || (), view)).with_gpu(gpu);
    let mut stack = super::stack::PageStack::new(Arc::new(|| {}));
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
    let taken = stack.take_initial_gpu().expect("PageStack must preserve App::with_gpu");
    assert_eq!(taken.device.key(), expected_key);
    assert!(stack.take_initial_gpu().is_none(), "initial GPU must be consumed once");
}