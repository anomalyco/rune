use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::{TypedWindowApp, WindowApp};
use crate::compose::CompositorHooks;
use crate::app::shared_runtime::HostRuntime;
use crate::{App, AppSpec, Compositor, Cx, El, Frame, OffscreenUpdate, Runtime, SharedWindowSpec, el};

fn unit_view(_: &u32, _: &mut Cx<u32>) -> El {
    el().size(64.0, 48.0)
}

fn noop_waker() -> crate::runtime::Waker {
    Arc::new(|| {})
}

struct ProbeCompositor {
    pending: bool,
    wakes: Arc<AtomicUsize>,
    finished: Arc<AtomicUsize>,
    saw_value: Arc<AtomicUsize>,
}

impl Compositor<u32> for ProbeCompositor {
    fn render(&mut self, _: &mut Frame<'_, u32>) {}

    fn offscreen_work_pending(&self) -> bool {
        self.pending
    }

    fn offscreen_wake(
        &mut self,
        rt: &mut Runtime<u32>,
        _: Option<(&crate::render::Gpu, &mut crate::render::Renderer)>,
    ) -> Option<OffscreenUpdate> {
        self.wakes.fetch_add(1, Ordering::SeqCst);
        rt.state += 10;
        self.pending = false;
        Some(OffscreenUpdate { redraw: true, used_window_renderer: false })
    }

    fn offscreen_wake_finished(&mut self, rt: &Runtime<u32>) {
        self.finished.fetch_add(1, Ordering::SeqCst);
        self.saw_value.store(rt.state as usize, Ordering::SeqCst);
    }
}

#[test]
fn standard_app_leaves_compositor_hook_absent_and_stays_owned() {
    let spec = AppSpec::new("Plain", (200.0, 120.0), || 5u32, unit_view);
    let mut app = TypedWindowApp::from_app(App::new(spec), noop_waker());

    assert!(app.comp.is_none());
    assert!(matches!(app.rt, HostRuntime::Owned(_)));

    let dyn_app: &mut dyn WindowApp = &mut app;
    assert!(!dyn_app.has_compositor());
    assert!(!dyn_app.compositor_offscreen_pending());
    assert_eq!(dyn_app.compositor_offscreen_wake(None), None);
    dyn_app.compositor_offscreen_wake_finished();
    assert!(!dyn_app.has_pending_shared_windows());
    assert!(dyn_app.take_pending_shared_windows().is_empty());
    assert!(matches!(app.rt, HostRuntime::Owned(_)));
}

#[test]
fn app_compositor_populates_dispatch_hooks_and_runs_offscreen_callbacks() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicUsize::new(0));
    let saw_value = Arc::new(AtomicUsize::new(0));

    let comp = ProbeCompositor {
        pending: true,
        wakes: Arc::clone(&wakes),
        finished: Arc::clone(&finished),
        saw_value: Arc::clone(&saw_value),
    };
    let spec = AppSpec::new("Composed", (200.0, 120.0), || 7u32, unit_view);
    let mut app = TypedWindowApp::from_app(App::new(spec).compositor(comp), noop_waker());

    let hooks_present = app
        .comp
        .as_deref()
        .is_some_and(|c| c.__rune_compositor_hooks().downcast_ref::<CompositorHooks<u32>>().is_some());
    assert!(hooks_present, "App::compositor must populate CompositorHooks<S>");

    let dyn_app: &mut dyn WindowApp = &mut app;
    assert!(dyn_app.has_compositor());
    assert!(dyn_app.compositor_offscreen_pending());
    assert_eq!(
        dyn_app.compositor_offscreen_wake(None),
        Some(OffscreenUpdate { redraw: true, used_window_renderer: false })
    );
    assert!(!dyn_app.compositor_offscreen_pending());
    dyn_app.compositor_offscreen_wake_finished();

    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(finished.load(Ordering::SeqCst), 1);
    assert_eq!(saw_value.load(Ordering::SeqCst), 17);
}

#[test]
fn shared_window_spec_activates_shared_state_and_compositor_hooks() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicUsize::new(0));
    let saw_value = Arc::new(AtomicUsize::new(0));

    let comp = ProbeCompositor {
        pending: true,
        wakes: Arc::clone(&wakes),
        finished: Arc::clone(&finished),
        saw_value: Arc::clone(&saw_value),
    };

    let spec = AppSpec::new("Primary", (200.0, 120.0), || 3u32, unit_view);
    let mut app = App::new(spec);
    let _handle = app.shared_window(
        SharedWindowSpec::new("inspector", "Inspector", (140.0, 90.0), unit_view).compositor(comp),
    );
    let shared_state = app.shared_state.clone().expect("App::shared_window initializes SharedState");
    let (sec_spec, _sec_handle) = app
        .windows
        .pop()
        .expect("secondary window registered")
        .into_shared_spec::<u32>()
        .ok()
        .expect("matching SharedWindowSpec<u32>");

    let primary = TypedWindowApp::from_app(app, noop_waker());
    assert!(matches!(primary.rt, HostRuntime::Shared(_)));
    assert!(!primary.has_compositor());

    let mut secondary =
        TypedWindowApp::from_shared_spec(sec_spec, Rc::clone(&shared_state), noop_waker());
    assert!(matches!(secondary.rt, HostRuntime::Shared(_)));
    assert!(secondary.has_compositor());
    let hooks_present = secondary
        .comp
        .as_deref()
        .is_some_and(|c| c.__rune_compositor_hooks().downcast_ref::<CompositorHooks<u32>>().is_some());
    assert!(hooks_present, "SharedWindowSpec::compositor must populate CompositorHooks<S>");

    let dyn_sec: &mut dyn WindowApp = &mut secondary;
    assert_eq!(
        dyn_sec.compositor_offscreen_wake(None),
        Some(OffscreenUpdate { redraw: true, used_window_renderer: false })
    );
    dyn_sec.compositor_offscreen_wake_finished();

    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(finished.load(Ordering::SeqCst), 1);
    assert_eq!(saw_value.load(Ordering::SeqCst), 13);
    assert_eq!(*shared_state.borrow(), 13, "shared secondary mutation updates primary SharedState");
}

#[test]
fn outlined_turn_scope_panic_recovery_catches_enter_panic_and_still_leaves() {
    static LEFT_WITH_MAIN: AtomicBool = AtomicBool::new(false);
    LEFT_WITH_MAIN.store(false, Ordering::SeqCst);

    fn enter(_: &mut u32, _: Option<&str>) {
        panic!("turn scope enter boom");
    }
    fn leave(_: &mut u32, key: Option<&str>) {
        if key == Some("main") {
            LEFT_WITH_MAIN.store(true, Ordering::SeqCst);
        }
    }

    let spec = AppSpec::new("PanicScope", (160.0, 100.0), || 0u32, unit_view);
    let app = App::new(spec)
        .recover_panics(true)
        .turn_scope_with_key(enter, leave);
    let mut win = TypedWindowApp::from_app(app, noop_waker());

    let dyn_win: &mut dyn WindowApp = &mut win;
    assert!(dyn_win.enter_turn());
    assert!(dyn_win.rt().panic_report().is_some(), "enter_turn panic must be caught into PanicReport");
    dyn_win.leave_turn();
    assert!(LEFT_WITH_MAIN.load(Ordering::SeqCst), "leave_turn must run with the captured window key");
}

#[test]
fn compositor_trim_caches_dispatches_across_active_rest_and_memory_warning() {
    use std::sync::Mutex;

    use crate::CacheTrim;

    let seen: Arc<Mutex<Vec<(&'static str, Option<CacheTrim>)>>> = Arc::new(Mutex::new(Vec::new()));
    let drop_flag = Arc::new(AtomicBool::new(false));

    struct NoopComp;
    impl Compositor<()> for NoopComp {
        fn render(&mut self, _: &mut Frame<'_, ()>) {}
    }
    let mut noop = NoopComp;
    assert!(!noop.trim_caches(CacheTrim::Active));

    struct TrimComp {
        seen: Arc<Mutex<Vec<(&'static str, Option<CacheTrim>)>>>,
        drop_flag: Arc<AtomicBool>,
    }
    impl Compositor<Arc<Mutex<Vec<(&'static str, Option<CacheTrim>)>>>> for TrimComp {
        fn render(
            &mut self,
            _: &mut Frame<'_, Arc<Mutex<Vec<(&'static str, Option<CacheTrim>)>>>>,
        ) {
        }

        fn trim_caches(&mut self, trim: CacheTrim) -> bool {
            self.seen.lock().unwrap().push(("compositor", Some(trim)));
            self.drop_flag.load(Ordering::SeqCst)
        }
    }

    // Without a compositor, trim_compositor_caches is a no-op returning false.
    let mut plain = TypedWindowApp::from_app(
        App::new(AppSpec::new("PlainTrim", (120.0, 80.0), || 0u32, unit_view)),
        noop_waker(),
    );
    assert!(!plain.trim_compositor_caches(CacheTrim::MemoryWarning { all: true }));

    let seen_init = Arc::clone(&seen);
    let app = App::new(AppSpec::without_init(
        "TrimComp",
        (120.0, 80.0),
        |_: &Arc<Mutex<Vec<(&'static str, Option<CacheTrim>)>>>, _| el().size(120.0, 80.0),
    ))
    .init(move || seen_init)
    .on_active_trim(|log, _| {
        log.lock().unwrap().push(("on_active_trim", None));
        false
    })
    .on_rest(|log, _| {
        log.lock().unwrap().push(("on_rest", None));
        false
    })
    .on_memory_warning(|log, _| {
        log.lock().unwrap().push(("on_memory_warning", None));
        false
    })
    .compositor(TrimComp {
        seen: Arc::clone(&seen),
        drop_flag: Arc::clone(&drop_flag),
    });
    let mut win = TypedWindowApp::from_app(app, noop_waker());

    // Return value propagates whether GPU resources were dropped without dirtying the view.
    assert!(!win.trim_compositor_caches(CacheTrim::Active));
    drop_flag.store(true, Ordering::SeqCst);
    assert!(win.trim_compositor_caches(CacheTrim::Active));
    seen.lock().unwrap().clear();

    // Dispatches even when no frame has been rendered; dropping GPU resources does not mark stale.
    assert!(!super::trim_unused_app(&mut win));
    assert!(!super::give_back_app(&mut win, false, false));
    assert!(!super::give_back_app(&mut win, true, false));
    assert!(!super::memory_warning_app(&mut win, false, false));
    assert!(!super::memory_warning_app(&mut win, true, false));

    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            ("on_active_trim", None),
            ("compositor", Some(CacheTrim::Active)),
            ("on_rest", None),
            ("compositor", Some(CacheTrim::Rest { all: false })),
            ("on_rest", None),
            ("compositor", Some(CacheTrim::Rest { all: true })),
            ("on_rest", None),
            ("on_memory_warning", None),
            ("compositor", Some(CacheTrim::MemoryWarning { all: false })),
            ("on_rest", None),
            ("on_memory_warning", None),
            ("compositor", Some(CacheTrim::MemoryWarning { all: true })),
        ]
    );
}
