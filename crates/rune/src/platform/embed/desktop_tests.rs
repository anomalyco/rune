use std::ffi::c_void;
use std::num::{NonZeroIsize, NonZeroU32};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::frame::clock::FrameClock;
use crate::frame::host_step::Acquire;
use crate::platform::embed_frame::{
    EmbedSurface, EmbedSurfaceHealth, EmbedViewport, run_embed_frame, sanitize_embed_viewport,
    step_and_flush,
};
use crate::raw_window_handle::{
    AndroidDisplayHandle, AndroidNdkWindowHandle, AppKitDisplayHandle, AppKitWindowHandle,
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
    WebDisplayHandle, WebWindowHandle, Win32WindowHandle, WindowsDisplayHandle, XcbDisplayHandle,
    XcbWindowHandle, XlibDisplayHandle, XlibWindowHandle,
};
use crate::runtime::{AppDriver, Env, Runtime, RuntimeCore};
use crate::time::Instant;
use crate::{AppSpec, Cx, El, PopupItem, PopupMenu, PopupMenuRequest, Tx, el};

use super::{
    DesktopHandleKind, DesktopPlatform, LayerHost, acquire_or_create_gpu, physical_to_logical,
    validate_handles_for,
};

fn dummy_ptr(addr: usize) -> NonNull<c_void> {
    NonNull::new(std::ptr::without_provenance_mut(addr)).expect("non-zero test address")
}

fn win_display() -> RawDisplayHandle {
    RawDisplayHandle::Windows(WindowsDisplayHandle::new())
}

fn win32_window(with_hinstance: bool) -> RawWindowHandle {
    let mut h = Win32WindowHandle::new(NonZeroIsize::new(0x1234).unwrap());
    if with_hinstance {
        h.hinstance = NonZeroIsize::new(0x5678);
    }
    RawWindowHandle::Win32(h)
}

fn xlib_display(ptr: Option<NonNull<c_void>>) -> RawDisplayHandle {
    RawDisplayHandle::Xlib(XlibDisplayHandle::new(ptr, 0))
}

fn xlib_window(id: std::ffi::c_ulong) -> RawWindowHandle {
    RawWindowHandle::Xlib(XlibWindowHandle::new(id))
}

fn xcb_display(ptr: Option<NonNull<c_void>>) -> RawDisplayHandle {
    RawDisplayHandle::Xcb(XcbDisplayHandle::new(ptr, 0))
}

fn xcb_window(id: u32) -> RawWindowHandle {
    RawWindowHandle::Xcb(XcbWindowHandle::new(NonZeroU32::new(id).unwrap()))
}

fn wayland_display() -> RawDisplayHandle {
    RawDisplayHandle::Wayland(WaylandDisplayHandle::new(dummy_ptr(0x2000)))
}

fn wayland_window() -> RawWindowHandle {
    RawWindowHandle::Wayland(WaylandWindowHandle::new(dummy_ptr(0x3000)))
}

#[test]
fn validate_windows_handles_accepts_win32_with_or_without_hinstance() {
    assert_eq!(
        validate_handles_for(DesktopPlatform::Windows, win_display(), win32_window(false)),
        Ok(DesktopHandleKind::Win32),
    );
    assert_eq!(
        validate_handles_for(DesktopPlatform::Windows, win_display(), win32_window(true)),
        Ok(DesktopHandleKind::Win32),
    );
}

#[test]
fn validate_windows_handles_rejects_mismatched_and_non_win32_handles() {
    let cases = [
        (xlib_display(Some(dummy_ptr(0x10))), xlib_window(1)),
        (xcb_display(Some(dummy_ptr(0x10))), xcb_window(1)),
        (wayland_display(), wayland_window()),
        (win_display(), xlib_window(1)),
        (xlib_display(Some(dummy_ptr(0x10))), win32_window(false)),
        (
            RawDisplayHandle::AppKit(AppKitDisplayHandle::new()),
            RawWindowHandle::AppKit(AppKitWindowHandle::new(dummy_ptr(0x40))),
        ),
        (
            RawDisplayHandle::Android(AndroidDisplayHandle::new()),
            RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(dummy_ptr(0x50))),
        ),
        (
            RawDisplayHandle::Web(WebDisplayHandle::new()),
            RawWindowHandle::Web(WebWindowHandle::new(1)),
        ),
    ];
    for (display, window) in cases {
        let err = validate_handles_for(DesktopPlatform::Windows, display, window)
            .expect_err("non-Win32 pair must be rejected on Windows");
        assert!(err.contains("Windows"), "error should mention Windows: {err}");
    }
}

#[test]
fn validate_unix_handles_accepts_xlib_xcb_and_wayland_and_rejects_null_or_zero() {
    assert_eq!(
        validate_handles_for(DesktopPlatform::Unix, xlib_display(Some(dummy_ptr(0x10))), xlib_window(42)),
        Ok(DesktopHandleKind::Xlib),
    );
    assert_eq!(
        validate_handles_for(DesktopPlatform::Unix, xcb_display(Some(dummy_ptr(0x20))), xcb_window(42)),
        Ok(DesktopHandleKind::Xcb),
    );
    assert_eq!(
        validate_handles_for(DesktopPlatform::Unix, wayland_display(), wayland_window()),
        Ok(DesktopHandleKind::Wayland),
    );

    let err = validate_handles_for(DesktopPlatform::Unix, xlib_display(None), xlib_window(42))
        .expect_err("null Xlib Display* must fail before wgpu-hal .expect()");
    assert!(err.contains("null Display"), "{err}");

    let err = validate_handles_for(DesktopPlatform::Unix, xlib_display(Some(dummy_ptr(0x10))), xlib_window(0))
        .expect_err("zero Xlib window ID must fail");
    assert!(err.contains("window ID is 0"), "{err}");

    let err = validate_handles_for(DesktopPlatform::Unix, xcb_display(None), xcb_window(42))
        .expect_err("null Xcb connection must fail before wgpu-hal .expect()");
    assert!(err.contains("null xcb_connection_t"), "{err}");
}

#[test]
fn validate_unix_handles_rejects_cross_protocol_and_other_os_pairs() {
    let cases = [
        (xlib_display(Some(dummy_ptr(0x10))), xcb_window(1)),
        (xcb_display(Some(dummy_ptr(0x10))), xlib_window(1)),
        (xlib_display(Some(dummy_ptr(0x10))), wayland_window()),
        (wayland_display(), xlib_window(1)),
        (xcb_display(Some(dummy_ptr(0x10))), wayland_window()),
        (wayland_display(), xcb_window(1)),
        (win_display(), win32_window(true)),
        (
            RawDisplayHandle::AppKit(AppKitDisplayHandle::new()),
            RawWindowHandle::AppKit(AppKitWindowHandle::new(dummy_ptr(0x40))),
        ),
    ];
    for (display, window) in cases {
        let err = validate_handles_for(DesktopPlatform::Unix, display, window)
            .expect_err("mismatched handle pair must be rejected on Unix");
        assert!(err.contains("Unix"), "error should mention Unix: {err}");
    }
}

#[test]
fn from_window_handle_rejects_invalid_handles_before_gpu_or_window_access() {
    let spec = AppSpec::new("embed-invalid", (200.0, 120.0), || (), |_: &(), _: &mut Cx<()>| el());
    let wake = Arc::new(|| {});
    let (display, window) = (
        RawDisplayHandle::Web(WebDisplayHandle::new()),
        RawWindowHandle::Web(WebWindowHandle::new(7)),
    );
    // SAFETY: invalid Web handles are rejected synchronously by `validate_desktop_handles`
    // before touching any platform API or wgpu surface creation.
    let res = unsafe {
        LayerHost::from_window_handle(display, window, &spec, (), (200.0, 120.0), 1.0, true, wake)
    };
    assert!(res.is_err(), "mismatched Web handle must return Err without panicking");
}

#[test]
fn sanitize_embed_viewport_handles_hidpi_clamping_and_non_finite_inputs() {
    assert_eq!(
        sanitize_embed_viewport((480.0, 320.0), 1.5, 8192),
        EmbedViewport { px: (720, 480), logical: (480.0, 320.0), scale: 1.5, suspended: false },
    );
    assert_eq!(
        sanitize_embed_viewport((300.0, 200.0), 1.25, 8192),
        EmbedViewport { px: (375, 250), logical: (300.0, 200.0), scale: 1.25, suspended: false },
    );
    // Fractional rounding and logical round-trip stay consistent with pixel dimensions.
    let frac = sanitize_embed_viewport((101.0, 51.0), 1.75, 8192);
    assert_eq!(frac.px, (177, 89));
    assert!(!frac.suspended);
    assert_eq!(frac.logical, physical_to_logical((177.0, 89.0), 1.75));

    // Sub-1.0, zero, negative, and non-finite scales clamp to 1.0.
    for bad_scale in [0.5, 0.0, -2.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let vp = sanitize_embed_viewport((120.0, 80.0), bad_scale, 4096);
        assert_eq!(vp.scale, 1.0, "bad scale {bad_scale:?} should sanitize to 1.0");
        assert_eq!(vp.px, (120, 80));
        assert!(!vp.suspended);
        assert_eq!(physical_to_logical((120.0, 80.0), bad_scale), (120.0, 80.0));
    }

    // Zero, negative, and non-finite viewports suspend while clamping swapchain dimensions to >= 1.
    for bad_vp in [
        (0.0, 100.0),
        (100.0, 0.0),
        (-10.0, 100.0),
        (f32::NAN, 100.0),
        (100.0, f32::NAN),
        (f32::INFINITY, 100.0),
        (100.0, f32::NEG_INFINITY),
    ] {
        let vp = sanitize_embed_viewport(bad_vp, 2.0, 4096);
        assert!(vp.suspended, "viewport {bad_vp:?} must suspend");
        assert!(vp.px.0 >= 1 && vp.px.1 >= 1, "swapchain pixels must stay non-zero: {vp:?}");
    }

    // Huge dimensions clamp cleanly to `max_dim`; `max_dim == 0` floors to 1.
    let clamped = sanitize_embed_viewport((f32::MAX, 50_000.0), 2.0, 4096);
    assert_eq!(clamped.px, (4096, 4096));
    assert_eq!(clamped.logical, (2048.0, 2048.0));
    assert!(!clamped.suspended);

    let tiny_limit = sanitize_embed_viewport((100.0, 100.0), 2.0, 0);
    assert_eq!(tiny_limit.px, (1, 1));
}

struct FakeGpu {
    id: usize,
    lost: AtomicBool,
    dropped_while_unlocked: Option<Arc<Mutex<Option<Arc<FakeGpu>>>>>,
    drop_count: Arc<AtomicUsize>,
}

impl Drop for FakeGpu {
    fn drop(&mut self) {
        self.drop_count.fetch_add(1, Ordering::SeqCst);
        if let Some(cache) = &self.dropped_while_unlocked {
            assert!(
                cache.try_lock().is_ok(),
                "evicted desktop GPU must be dropped outside the cache mutex",
            );
        }
    }
}

#[test]
fn shared_gpu_cache_reuses_evicts_lost_and_drops_outside_lock() {
    let cache: Arc<Mutex<Option<Arc<FakeGpu>>>> = Arc::new(Mutex::new(None));
    let drops = Arc::new(AtomicUsize::new(0));
    let next_id = AtomicUsize::new(1);
    let make_gpu = || {
        Arc::new(FakeGpu {
            id: next_id.fetch_add(1, Ordering::SeqCst),
            lost: AtomicBool::new(false),
            dropped_while_unlocked: Some(Arc::clone(&cache)),
            drop_count: Arc::clone(&drops),
        })
    };

    // 1. Cold cache creates GPU #1.
    let (g1, s1) = acquire_or_create_gpu(
        &cache,
        |g| g.lost.load(Ordering::SeqCst),
        |_| Ok(99usize),
        |_, _| true,
        || Ok((make_gpu(), 1usize)),
    )
    .unwrap();
    assert_eq!((g1.id, s1), (1, 1));

    // 2. Second editor reuses the exact same Arc<FakeGpu>.
    let (g2, s2) = acquire_or_create_gpu(
        &cache,
        |g| g.lost.load(Ordering::SeqCst),
        |g| Ok(g.id * 10),
        |_, _| true,
        || panic!("should reuse cached GPU"),
    )
    .unwrap();
    assert!(Arc::ptr_eq(&g1, &g2));
    assert_eq!(s2, 10);

    // 3. Incompatible surface falls through to fresh GPU #2 while g1/g2 stay alive.
    let (g3, s3) = acquire_or_create_gpu(
        &cache,
        |g| g.lost.load(Ordering::SeqCst),
        |_| Ok(123usize),
        |_, _| false,
        || Ok((make_gpu(), 2usize)),
    )
    .unwrap();
    assert_eq!((g3.id, s3), (2, 2));
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(g1);
    drop(g2);
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    // 4. Surface creation error on cached GPU also falls through to fresh GPU #3.
    let (g4, s4) = acquire_or_create_gpu(
        &cache,
        |g| g.lost.load(Ordering::SeqCst),
        |_| Err("stale display instance".to_owned()),
        |_, _| true,
        || Ok((make_gpu(), 3usize)),
    )
    .unwrap();
    assert_eq!((g4.id, s4), (3, 3));
    drop(g3);
    assert_eq!(drops.load(Ordering::SeqCst), 2);

    // 5. Lost cached GPU is evicted and dropped outside the mutex when creating GPU #4.
    g4.lost.store(true, Ordering::SeqCst);
    drop(g4); // Now cache holds the only strong ref to GPU #3.
    let (g5, _) = acquire_or_create_gpu(
        &cache,
        |g| g.lost.load(Ordering::SeqCst),
        |_| panic!("must not try reusing a lost GPU"),
        |_, _| true,
        || Ok((make_gpu(), 4usize)),
    )
    .unwrap();
    assert_eq!(g5.id, 4);
    assert_eq!(drops.load(Ordering::SeqCst), 3);

    // 6. Fresh probe failure surfaces error cleanly without losing recovery capability.
    g5.lost.store(true, Ordering::SeqCst);
    let err = acquire_or_create_gpu(
        &cache,
        |g| g.lost.load(Ordering::SeqCst),
        |_| Ok(0usize),
        |_, _| true,
        || Err("no adapter".to_owned()),
    )
    .err()
    .expect("fresh failure should propagate");
    assert_eq!(err, "no adapter");
    assert!(cache.lock().unwrap().is_none());
    drop(g5);
    assert_eq!(drops.load(Ordering::SeqCst), 4);
}

#[test]
fn shared_gpu_cache_recovers_from_poisoned_mutex() {
    let cache: Mutex<Option<Arc<usize>>> = Mutex::new(None);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = cache.lock().unwrap();
        panic!("intentional poison");
    })).is_err());
    let (gpu, surf) = acquire_or_create_gpu(
        &cache,
        |_| false,
        |_| Ok(0usize),
        |_, _| true,
        || Ok((Arc::new(77usize), 88usize)),
    )
    .unwrap();
    assert_eq!((*gpu, surf), (77, 88));
}

#[test]
fn shared_gpu_cache_replaces_device_missing_requested_compositor_features() {
    use crate::render::translucency::device_serves_features;
    use rune_gpu::Features;

    let adapter = Features::IMMEDIATES | Features::TIMESTAMP_QUERY;
    let cache: Mutex<Option<Arc<Features>>> = Mutex::new(None);
    let (plain, _) = acquire_or_create_gpu(
        &cache,
        |_| false,
        |_| Ok(1usize),
        |dev, _| device_serves_features(*dev, adapter, Features::empty()),
        || Ok((Arc::new(Features::empty()), 1usize)),
    )
    .unwrap();
    assert_eq!(*plain, Features::empty());

    // A later embedded host requesting IMMEDIATES must replace the under-featured cached device.
    let (upgraded, _) = acquire_or_create_gpu(
        &cache,
        |_| false,
        |_| Ok(2usize),
        |dev, _| device_serves_features(*dev, adapter, Features::IMMEDIATES),
        || Ok((Arc::new(Features::IMMEDIATES), 2usize)),
    )
    .unwrap();
    assert_eq!(*upgraded, Features::IMMEDIATES);
    assert!(!Arc::ptr_eq(&plain, &upgraded));

    // Subsequent hosts wanting no extra features reuse the upgraded device.
    let (reused, _) = acquire_or_create_gpu(
        &cache,
        |_| false,
        |_| Ok(3usize),
        |dev, _| device_serves_features(*dev, adapter, Features::empty()),
        || panic!("upgraded cached GPU should be reused"),
    )
    .unwrap();
    assert!(Arc::ptr_eq(&upgraded, &reused));
}

#[test]
fn runtime_set_on_popup_menu_routes_and_clears_without_app() {
    #[derive(Default)]
    struct S {
        opened: Vec<PopupMenuRequest>,
        picks: Vec<Option<String>>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("anchor").size(120.0, 32.0).on_press(|_: &mut S, tx: &mut Tx| {
            let menu = PopupMenu::new()
                .item(PopupItem::new("eq", "EQ"))
                .item(PopupItem::new("comp", "Compressor"));
            tx.popup_menu(menu, "anchor", |s: &mut S, picked, _| {
                s.picks.push(picked.map(str::to_owned));
            });
        })
    }

    let start = crate::time::now();
    let frame_step = Duration::from_millis(16);
    let spec = AppSpec::new("embed-popup", (200.0, 100.0), S::default, view);
    let mut rt = crate::app::runtime_for(&spec, S::default(), (200.0, 100.0), Env::new(true, 1.0), Arc::new(|| {}));
    rt.wall_start = Some(start);
    rt.set_in_window_popup_menus(true);
    rt.set_on_popup_menu(Some(|s: &mut S, req, _| s.opened.push(req)));
    let mut clock = FrameClock::new(start);

    {
        let (core, mut app) = rt.split_mut();
        step_and_flush(&mut clock, core, &mut app, start, false);
    }
    rt.pointer_down(20.0, 16.0);
    rt.pointer_up(20.0, 16.0);
    {
        let (core, mut app) = rt.split_mut();
        step_and_flush(&mut clock, core, &mut app, start + frame_step, false);
    }
    assert_eq!(rt.state.opened.len(), 1, "set_on_popup_menu must receive PopupMenuRequest");
    assert!(rt.state.picks.is_empty(), "open popup must remain pending until resolved");

    // Resolve and clear hook: subsequent popup must cancel immediately with None.
    rt.update(|_, tx| tx.resolve_popup_menu(Some("comp")));
    {
        let (core, mut app) = rt.split_mut();
        step_and_flush(&mut clock, core, &mut app, start + frame_step * 2, false);
    }
    assert_eq!(rt.state.picks, [Some("comp".to_owned())]);

    rt.set_on_popup_menu(None);
    rt.pointer_down(20.0, 16.0);
    rt.pointer_up(20.0, 16.0);
    {
        let (core, mut app) = rt.split_mut();
        step_and_flush(&mut clock, core, &mut app, start + frame_step * 3, false);
    }
    assert_eq!(rt.state.opened.len(), 1, "cleared hook must not fire again");
    assert_eq!(rt.state.picks, [Some("comp".to_owned()), None]);
}

#[test]
fn detached_embed_lifecycle_is_idempotent_and_skips_acquire() {
    struct DetachedHost {
        attached: bool,
        acquires: usize,
        clock: FrameClock,
        health: EmbedSurfaceHealth,
        rt: Runtime<()>,
    }

    impl DetachedHost {
        fn detach(&mut self) {
            self.attached = false;
        }
    }

    impl EmbedSurface for DetachedHost {
        type Drawable = ();
        type Prepared = ();
        fn suspended(&self) -> bool { !self.attached }
        fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth { &mut self.health }
        fn renderer_srgb_blend(&self) -> bool { true }
        fn rt_srgb_blend(&self) -> bool { true }
        fn reblend(&mut self) -> bool { true }
        fn acquire(&mut self) -> Acquire<()> {
            self.acquires += 1;
            Acquire::Ready(())
        }
        fn prepare(&mut self, _: ()) {}
        fn compositor_animating(&self) -> bool { false }
        fn render(&mut self, _: &mut (), _: f64, _: f64) -> bool { false }
        fn submit_and_present(&mut self, _: ()) -> Instant { crate::time::now() }
        fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
            (&mut self.clock, self.rt.core_mut())
        }
        fn with_driver<R>(&mut self, f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
            let (rt, mut app) = self.rt.split_mut();
            f(&mut self.clock, rt, &mut app)
        }
    }

    let now = crate::time::now();
    let mut rt = Runtime::new((), |_: &(), _: &mut Cx<()>| el(), (100.0, 80.0), Env::default());
    rt.wall_start = Some(now);
    let mut host = DetachedHost {
        attached: true,
        acquires: 0,
        clock: FrameClock::new(now),
        health: EmbedSurfaceHealth::default(),
        rt,
    };
    let first = run_embed_frame(&mut host);
    assert!(first.drew);
    assert_eq!(host.acquires, 1);

    // Repeated detach is idempotent and suppresses frame acquisition completely.
    host.detach();
    host.detach();
    let second = run_embed_frame(&mut host);
    assert!(!second.drew);
    assert_eq!(host.acquires, 1);
}
#[test]
fn from_window_handle_app_rejects_mismatched_handles_without_running_init() {
    let init_ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&init_ran);
    let spec = AppSpec::new("bad-desktop-embed", (200.0, 120.0), || (), |_: &(), _| el());
    let app = crate::App::new_with(spec, move || {
        flag.store(true, Ordering::SeqCst);
    })
    .recover_panics(true);

    let bad_display = RawDisplayHandle::AppKit(AppKitDisplayHandle::new());
    let bad_window = RawWindowHandle::AppKit(AppKitWindowHandle::new(dummy_ptr(0x1000)));
    // SAFETY: mismatched non-desktop handles are rejected before `wgpu` surface creation.
    let res = unsafe {
        LayerHost::from_window_handle_app_with_options(
            bad_display,
            bad_window,
            app,
            (200.0, 120.0),
            1.0,
            true,
            Arc::new(|| {}),
            super::LayerHostOptions::default().transparent(true),
        )
    };
    assert!(matches!(res, Err(super::EmbedError::Surface(_))));
    assert!(!init_ran.load(Ordering::SeqCst), "invalid window handles must fail before App::init");
}

#[test]
fn embed_frame_path_survives_view_panic_and_delivers_report_with_context_and_location() {
    use std::cell::Cell;

    struct EmbedPanicState {
        broken: bool,
        panic_line: Cell<u32>,
        reports: Vec<(crate::PanicPhase, String, Option<String>, Option<String>)>,
    }

    fn view(s: &EmbedPanicState, _: &mut Cx<EmbedPanicState>) -> El {
        if s.broken {
            s.panic_line.set(line!() + 1);
            panic!("desktop embed view boom");
        }
        el().key("desktop-embed-ok").size(120.0, 80.0)
    }

    struct MockEmbedHost<S: 'static> {
        clock: FrameClock,
        health: EmbedSurfaceHealth,
        rt: Runtime<S>,
    }

    impl<S: 'static> EmbedSurface for MockEmbedHost<S> {
        type Drawable = ();
        type Prepared = ();
        fn suspended(&self) -> bool { false }
        fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth { &mut self.health }
        fn renderer_srgb_blend(&self) -> bool { true }
        fn rt_srgb_blend(&self) -> bool { true }
        fn reblend(&mut self) -> bool { true }
        fn acquire(&mut self) -> Acquire<()> { Acquire::Ready(()) }
        fn prepare(&mut self, _: ()) {}
        fn compositor_animating(&self) -> bool { false }
        fn render(&mut self, _: &mut (), _: f64, _: f64) -> bool { false }
        fn submit_and_present(&mut self, _: ()) -> Instant { crate::time::now() }
        fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
            (&mut self.clock, self.rt.core_mut())
        }
        fn with_driver<R>(&mut self, f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
            let (rt, mut app) = self.rt.split_mut();
            f(&mut self.clock, rt, &mut app)
        }
    }

    let spec = AppSpec::new(
        "desktop-embed-panic",
        (120.0, 80.0),
        || EmbedPanicState {
            broken: true,
            panic_line: Cell::new(0),
            reports: Vec::new(),
        },
        view,
    );
    let mut rt = crate::App::new(spec)
        .capture_panic_location(true)
        .on_panic(|s: &mut EmbedPanicState, report, _tx| {
            s.reports.push((
                report.phase(),
                report.message().to_owned(),
                report.context().map(str::to_owned),
                report.location().map(str::to_owned),
            ));
        })
        .headless_runtime((120.0, 80.0), Env::default());
    let now = crate::time::now();
    rt.wall_start = Some(now);
    rt.set_window_key(Some("embed-desktop"));

    let mut host = MockEmbedHost {
        clock: FrameClock::new(now),
        health: EmbedSurfaceHealth::default(),
        rt,
    };

    let first = run_embed_frame(&mut host);
    assert!(first.drew, "embedded frame pass must survive view panic and present fallback");
    assert_eq!(host.rt.state.reports.len(), 1);
    let (phase, msg, ctx, loc) = &host.rt.state.reports[0];
    assert_eq!(*phase, crate::PanicPhase::View);
    assert_eq!(msg, "desktop embed view boom");
    assert_eq!(ctx.as_deref(), Some("window=embed-desktop"));
    let loc = loc.as_deref().expect("opt-in location must be present");
    assert!(
        loc.contains("desktop_tests.rs:") && loc.contains(&format!(":{}:", host.rt.state.panic_line.get())),
        "unexpected desktop embed panic location {loc:?}"
    );

    // Recover and confirm healthy embed frame resumes.
    host.rt.state.broken = false;
    host.rt.recover_panic();
    let second = run_embed_frame(&mut host);
    assert!(second.drew);
    assert!(host.rt.panic_report().is_none());

    // Public pacing re-export is reachable from `rune::embed::pacing` on desktop too.
    let mut pacer = crate::embed::pacing::Pacer::new();
    assert_eq!(pacer.state(), crate::embed::pacing::State::Paused);
    let _ = pacer.step(crate::embed::pacing::Event::Invalidate);
    assert_eq!(pacer.state(), crate::embed::pacing::State::Invalidated);
}

/// Pre-surface stack-usage regression for `LayerHost::from_window_handle_app` with a 256 KiB
/// state `S` on a 1 MB thread stack: mismatched handles fail fast before `wgpu` surface creation
/// or `App::init`, proving the entry frames and `Result<LayerHost<S>, EmbedError>` stay compact
/// regardless of `S`. Full `App::new` + `into_parts` + `runtime_for_configured` launch on a 1 MB
/// stack is verified separately in `runtime::size_tests`.
#[cfg(debug_assertions)]
#[test]
fn from_window_handle_app_large_state_fits_on_1_mb_stack() {
    struct BigState {
        _bytes: [u8; 256 * 1024],
    }

    let handle = std::thread::Builder::new()
        .name("rune-desktop-1mb-stack".into())
        .stack_size(1024 * 1024)
        .spawn(|| {
            #[cfg(target_pointer_width = "64")]
            assert!(
                std::mem::size_of::<LayerHost<BigState>>() <= 256,
                "LayerHost<BigState> must stay compact"
            );
            let spec = AppSpec::new(
                "desktop-embed-large-state",
                (200.0, 120.0),
                || BigState { _bytes: [3; 256 * 1024] },
                |_: &BigState, _: &mut Cx<BigState>| el(),
            );
            let app = crate::App::new(spec);
            let bad_display = RawDisplayHandle::AppKit(AppKitDisplayHandle::new());
            let bad_window = RawWindowHandle::AppKit(AppKitWindowHandle::new(dummy_ptr(0x1000)));
            // SAFETY: mismatched non-desktop handles are rejected before `wgpu` surface creation.
            let res = unsafe {
                LayerHost::from_window_handle_app(
                    bad_display,
                    bad_window,
                    app,
                    (200.0, 120.0),
                    1.0,
                    true,
                    Arc::new(|| {}),
                )
            };
            assert!(matches!(res, Err(super::EmbedError::Surface(_))));
        })
        .expect("spawn 1 MB stack thread");
    handle.join().expect("large-state desktop LayerHost call must not overflow 1 MB stack");
}
