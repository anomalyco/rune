use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use crate::{App, AppSpec, Env, Runtime, col, text};

#[test]
fn headless_runtimes_keep_async_system_fallbacks_disabled_and_deterministic() {
    let rt = Runtime::new(
        (),
        |_: &(), _| col().child(text("snow \u{2603} han \u{6F22}")),
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    assert!(!rt.text.async_fallbacks_enabled(), "Runtime::new must stay synchronous");

    let spec = AppSpec::new("headless-fonts", (320.0, 120.0), || (), |_: &(), _| col().child(text("han \u{6F22}")));
    let headless = App::new(spec).headless_runtime((320.0, 120.0), Env::new(true, 1.0));
    assert!(!headless.text.async_fallbacks_enabled(), "App::headless_runtime must stay synchronous");
}

#[test]
fn live_runtime_async_system_fallbacks_wake_relayout_and_preserve_waker_on_replace() {
    // Use a unique uncached family name rather than Han/CJK so process-wide Linux fontconfig
    // script caches warmed by earlier tests in the same binary cannot turn Frame 0 into a
    // synchronous cache hit and skip background worker dispatch.
    let mut rt = Runtime::new(
        (),
        |_: &(), _| {
            col().child(text("probe").font(crate::tok::TextStyle {
                family: crate::tok::Family::Named("RuneUncachedAsyncWakerReplaceProbe"),
                ..crate::tok::TextStyle::new(14.0, 400.0)
            }))
        },
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    let old_wakes = Arc::new(AtomicUsize::new(0));
    let ow = old_wakes.clone();
    rt.set_live_waker(Arc::new(move || {
        ow.fetch_add(1, Ordering::SeqCst);
    }));
    rt.core_mut().enable_async_system_fallbacks();
    assert!(rt.text.async_fallbacks_enabled());

    // Replacing the live waker must keep async fallbacks enabled and switch to the new wake lane.
    let (tx, rx) = mpsc::channel();
    rt.set_live_waker(Arc::new(move || {
        tx.send(()).ok();
    }));
    assert!(rt.text.async_fallbacks_enabled());

    // Frame 0: dispatches the uncached installed-family lookup off-thread without blocking.
    rt.frame(0.0);
    assert_eq!(old_wakes.load(Ordering::SeqCst), 0, "replaced waker must not fire");

    // Background worker finishes and wakes the live lane.
    rx.recv_timeout(Duration::from_secs(5))
        .expect("async system fallback worker must wake the live runtime");
    assert!(rt.live_pending(), "wake must mark live lane pending for host redraw");
    assert!(rt.text.async_fallbacks_ready());

    // Frame 1: picks up arrived fallback faces via follow_font_families, relayouts, and settles.
    let commits_before = rt.stats.commits;
    rt.frame(0.0);
    assert!(!rt.text.async_fallbacks_ready());
    assert!(rt.stats.commits >= commits_before);
    assert_eq!(rt.wake_deadline(), None, "settled runtime must leave no idle wake");
}

#[test]
fn ready_async_fallbacks_block_resting_settle_and_notify_replaced_waker() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| col().child(text("probe").font(crate::tok::TextStyle { family: crate::tok::Family::Named("RuneUncachedAsyncWakeProbe"), ..crate::tok::TextStyle::new(14.0, 400.0) })),
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    let (tx, rx) = mpsc::channel();
    rt.set_live_waker(Arc::new(move || {
        tx.send(()).ok();
    }));
    rt.core_mut().enable_async_system_fallbacks();

    // Frame 0: dispatches the uncached installed-family lookup off-thread.
    rt.frame(0.0);
    rx.recv_timeout(Duration::from_secs(5))
        .expect("async system fallback worker must wake the live runtime");
    assert!(rt.text.async_fallbacks_ready());

    // Even if the live wake flag was cleared before settle, ready async fallbacks must prevent the
    // runtime from resting and prevent Presented::settle / unchanged from parking on the stale frame.
    let _ = rt.core_mut().take_live_wake();
    assert!(!rt.core().rests(), "runtime must not rest while async_fallbacks_ready is true");

    let config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8Unorm,
        width: 320,
        height: 120,
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let mut presented = None;
    crate::window::Presented::record(&mut presented, &rt, &config, false);
    assert!(
        !presented.as_ref().unwrap().unchanged(&rt, &config, false, None),
        "resting timer frame must not treat frame as unchanged while async_fallbacks_ready is true"
    );
    let idle = crate::window::Presented::settle_core(&mut presented, rt.core(), &config, false, None, true, false);
    assert!(!idle, "window must not settle idle while async_fallbacks_ready is true");
    assert!(!crate::window::Presented::is_valid(&presented), "window must not record a resting frame while fallbacks await");

    // Replacing the live waker while fallbacks are already ready must notify the new wake lane.
    let replaced_wakes = Arc::new(AtomicUsize::new(0));
    let rw = replaced_wakes.clone();
    rt.set_live_waker(Arc::new(move || {
        rw.fetch_add(1, Ordering::SeqCst);
    }));
    assert_eq!(replaced_wakes.load(Ordering::SeqCst), 1, "replacing waker with ready fallbacks must notify");

    // Frame 1: drains the ready fallback and settles cleanly.
    rt.frame(0.0);
    assert!(!rt.text.async_fallbacks_ready());
    assert!(rt.core().rests());
    let idle_after = crate::window::Presented::settle_core(&mut presented, rt.core(), &config, false, None, true, false);
    assert!(idle_after, "window settles cleanly once async fallbacks have been applied");
}
