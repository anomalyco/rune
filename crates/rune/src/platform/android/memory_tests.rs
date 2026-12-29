//! Unit and integration tests for Android `ComponentCallbacks2.onTrimMemory` / `onLowMemory`:
//! level classification across API < 34 and API 34+, lifecycle state-machine routing,
//! runtime/image/text cache reclamation, `on_rest` / `on_memory_warning` ordering, multi-page
//! stack behavior, detached/uninitialized safety, and Kotlin host wiring.

use std::sync::{Arc, Mutex};

use crate::{App, AppSpec, Pixels, WindowOptions, WindowSpec, col, el, open_window, text};

use super::machine::{Effect, Event, State, Surface, step};
use super::memory::{
    TRIM_MEMORY_BACKGROUND, TRIM_MEMORY_COMPLETE, TRIM_MEMORY_MODERATE,
    TRIM_MEMORY_RUNNING_CRITICAL, TRIM_MEMORY_RUNNING_LOW, TRIM_MEMORY_RUNNING_MODERATE,
    TRIM_MEMORY_UI_HIDDEN, TrimMemoryAction, classify_trim_memory,
};
use super::stack::PageStack;

fn run(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

fn make_stack() -> PageStack {
    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack
}

fn solid_pixels(rgba: [u8; 4]) -> Pixels {
    let p = Pixels::new();
    p.set(8, 8, rgba.repeat(64));
    p
}

#[test]
fn classify_trim_memory_maps_all_android_levels_and_boundaries() {
    // Non-positive and below-RUNNING_MODERATE values are ignored cleanly.
    for level in [i32::MIN, -1, 0, 1, 4] {
        assert_eq!(classify_trim_memory(level), None, "level {level} must be ignored");
    }

    // Mild foreground pressure (pre-API 34): soft cache trim only, no app callbacks.
    for level in [TRIM_MEMORY_RUNNING_MODERATE, 9] {
        let action = classify_trim_memory(level).expect("RUNNING_MODERATE must classify");
        assert_eq!(action, TrimMemoryAction::Soft);
        assert!(!action.release_all());
        assert!(!action.invoke_on_rest());
        assert!(!action.invoke_memory_warning());
    }

    // Elevated foreground pressure (pre-API 34): visible rest + on_rest, no memory warning spam.
    for level in [TRIM_MEMORY_RUNNING_LOW, 14] {
        let action = classify_trim_memory(level).expect("RUNNING_LOW must classify");
        assert_eq!(action, TrimMemoryAction::Rest);
        assert!(!action.release_all());
        assert!(action.invoke_on_rest());
        assert!(!action.invoke_memory_warning());
    }

    // Critical foreground pressure (pre-API 34): full cache trim + on_rest + on_memory_warning.
    for level in [TRIM_MEMORY_RUNNING_CRITICAL, 19] {
        let action = classify_trim_memory(level).expect("RUNNING_CRITICAL must classify");
        assert_eq!(action, TrimMemoryAction::Pressure);
        assert!(action.release_all());
        assert!(action.invoke_on_rest());
        assert!(action.invoke_memory_warning());
    }

    // UI hidden (active on API 34+): full unseen trim + on_rest, no spurious memory warning.
    for level in [TRIM_MEMORY_UI_HIDDEN, 39] {
        let action = classify_trim_memory(level).expect("UI_HIDDEN must classify");
        assert_eq!(action, TrimMemoryAction::UiHidden);
        assert!(action.release_all());
        assert!(action.invoke_on_rest());
        assert!(!action.invoke_memory_warning());
    }

    // Background / system pressure (API 34+ BACKGROUND, pre-API 34 MODERATE / COMPLETE / onLowMemory,
    // and any future higher level): full cache trim + on_rest + on_memory_warning.
    for level in [
        TRIM_MEMORY_BACKGROUND,
        TRIM_MEMORY_MODERATE,
        TRIM_MEMORY_COMPLETE,
        100,
        i32::MAX,
    ] {
        let action = classify_trim_memory(level).expect("background pressure level must classify");
        assert_eq!(action, TrimMemoryAction::Pressure);
        assert!(action.release_all());
        assert!(action.invoke_on_rest());
        assert!(action.invoke_memory_warning());
    }
}

#[test]
fn machine_routes_trim_memory_in_foreground_background_detached_and_ignores_after_destroy() {
    let mut s = State::default();

    // Before Started/SurfaceCreated (detached): emits TrimMemory without scheduling a frame.
    assert_eq!(
        run(&mut s, Event::TrimMemory(TRIM_MEMORY_BACKGROUND)),
        [Effect::TrimMemory(TrimMemoryAction::Pressure)],
    );
    assert!(!s.can_draw());

    // Invalid levels emit nothing.
    assert!(run(&mut s, Event::TrimMemory(0)).is_empty());
    assert!(run(&mut s, Event::TrimMemory(-5)).is_empty());

    // Attach and resume (foreground).
    assert!(!run(&mut s, Event::Resumed).is_empty());
    assert!(!run(
        &mut s,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    )
    .is_empty());
    assert!(s.can_draw());

    // Foreground trim levels emit matching actions without detaching the surface.
    assert_eq!(
        run(&mut s, Event::TrimMemory(TRIM_MEMORY_RUNNING_MODERATE)),
        [Effect::TrimMemory(TrimMemoryAction::Soft)],
    );
    assert_eq!(
        run(&mut s, Event::TrimMemory(TRIM_MEMORY_RUNNING_LOW)),
        [Effect::TrimMemory(TrimMemoryAction::Rest)],
    );
    assert_eq!(
        run(&mut s, Event::TrimMemory(TRIM_MEMORY_RUNNING_CRITICAL)),
        [Effect::TrimMemory(TrimMemoryAction::Pressure)],
    );
    assert!(s.can_draw());

    // User presses Home: Paused -> SurfaceDestroyed -> Stopped.
    assert!(!run(&mut s, Event::Paused).is_empty());
    assert_eq!(run(&mut s, Event::SurfaceDestroyed), [Effect::DetachSurface]);
    assert_eq!(run(&mut s, Event::Stopped), [Effect::SetVisible(false), Effect::BackgroundTick]);
    assert_eq!(s.surface, Surface::Detached);
    assert!(!s.can_draw());

    // Background UI_HIDDEN and BACKGROUND trim cleanly without scheduling frames.
    assert_eq!(
        run(&mut s, Event::TrimMemory(TRIM_MEMORY_UI_HIDDEN)),
        [Effect::TrimMemory(TrimMemoryAction::UiHidden)],
    );
    assert_eq!(
        run(&mut s, Event::TrimMemory(TRIM_MEMORY_BACKGROUND)),
        [Effect::TrimMemory(TrimMemoryAction::Pressure)],
    );
    assert_eq!(
        run(&mut s, Event::TrimMemory(TRIM_MEMORY_COMPLETE)),
        [Effect::TrimMemory(TrimMemoryAction::Pressure)],
    );

    // Destroyed host ignores subsequent TrimMemory calls completely.
    assert_eq!(run(&mut s, Event::Destroy), [Effect::Shutdown]);
    assert!(s.destroyed);
    assert!(run(&mut s, Event::TrimMemory(TRIM_MEMORY_COMPLETE)).is_empty());
    assert!(run(&mut s, Event::TrimMemory(TRIM_MEMORY_UI_HIDDEN)).is_empty());
}

#[test]
fn page_stack_trim_memory_reclaims_caches_and_invokes_hooks_in_order() {
    drop(crate::windows::take_opened());
    let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

    struct CacheState {
        px: Pixels,
        many_lines: bool,
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    let log_init = Arc::clone(&log);
    let app = App::new(AppSpec::new(
        "CacheApp",
        (360.0, 800.0),
        || CacheState {
            px: solid_pixels([255, 0, 0, 255]),
            many_lines: true,
            log: Arc::new(Mutex::new(Vec::new())),
        },
        |s, _| {
            let mut root = col()
                .key("root")
                .size(360.0, 800.0)
                .child(
                    el().key("toggle")
                        .size(40.0, 40.0)
                        .on_press(|s: &mut CacheState| s.many_lines = false),
                )
                .child(el().key("thumb").size(32.0, 32.0).pixels(&s.px));
            if s.many_lines {
                for i in 0..80 {
                    root = root.child(text(format!("Cached paragraph line {i}")).key(format!("l{i}")));
                }
            } else {
                root = root.child(text("Compact view").key("compact"));
            }
            root
        },
    ))
    .init(move || CacheState {
        px: solid_pixels([255, 0, 0, 255]),
        many_lines: true,
        log: log_init,
    })
    .on_rest(|s: &mut CacheState, _| {
        s.log.lock().unwrap().push("on_rest");
        false
    })
    .on_memory_warning(|s: &mut CacheState, _| {
        s.log.lock().unwrap().push("on_memory_warning");
        false
    });

    let mut stack = make_stack();
    stack.set_viewport((360.0, 800.0), 2.0);
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);

    // Draw frame 1 to populate image atlas pages and 80 text layouts, then switch to compact view
    // so those 80 layouts become stale in the text cache.
    stack.step_top_frame(0.0);
    {
        let core = stack.top_runtime_core().expect("runtime initialized");
        assert!(!core.images.pages.is_empty(), "visible frame populated image atlas");
        assert!(core.text.cached_layout_count() >= 80, "visible frame cached text layouts");
    }
    assert!(stack.tap_top("toggle"), "tapping toggle shrinks live text to one line");
    assert!(
        stack.top_runtime_core().unwrap().text.cached_layout_count() >= 80,
        "stale text layouts remain cached before trim_memory",
    );

    // 1. Soft trim (RUNNING_MODERATE): evicts stale text layouts, keeps visible image pages,
    //    and invokes neither on_rest nor on_memory_warning.
    assert!(!stack.trim_memory(TrimMemoryAction::Soft));
    assert!(log.lock().unwrap().is_empty(), "Soft must not invoke on_rest or on_memory_warning");
    {
        let core = stack.top_runtime_core().unwrap();
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        assert!(
            core.text.cached_layout_count() >= 80,
            "desktop Soft trim_unused keeps recent stale text layouts warm within STALE_BYTES: {}",
            core.text.cached_layout_count(),
        );
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        assert!(
            core.text.cached_layout_count() <= 4,
            "Soft trim_unused evicted stale text layouts: {}",
            core.text.cached_layout_count(),
        );
        assert!(!core.images.pages.is_empty(), "Soft preserves visible image pages");
    }

    // 2. Visible rest (RUNNING_LOW): invokes on_rest only, keeps visible image pages.
    assert!(!stack.trim_memory(TrimMemoryAction::Rest));
    assert_eq!(*log.lock().unwrap(), vec!["on_rest"]);
    assert!(
        !stack.top_runtime_core().unwrap().images.pages.is_empty(),
        "Rest (all=false) preserves visible image pages",
    );

    // 3. UI hidden (TRIM_MEMORY_UI_HIDDEN): drops image atlas pages and runs on_rest,
    //    never invokes on_memory_warning.
    log.lock().unwrap().clear();
    stack.set_host_visible(false);
    let stale_after_hide = stack.trim_memory(TrimMemoryAction::UiHidden);
    assert!(stale_after_hide, "drop_images marks runtime dirty for next foreground frame");
    assert_eq!(*log.lock().unwrap(), vec!["on_rest"]);
    assert!(
        stack.top_runtime_core().unwrap().images.pages.is_empty(),
        "UiHidden drops image atlas pages",
    );

    // Returning to foreground and drawing rebuilds image pages cleanly.
    stack.set_host_visible(true);
    stack.step_top_frame(1.0 / 60.0);
    assert!(
        !stack.top_runtime_core().unwrap().images.pages.is_empty(),
        "foreground redraw re-populates image atlas after UiHidden",
    );

    // 4. Genuine memory pressure (RUNNING_CRITICAL / BACKGROUND / COMPLETE):
    //    drops image atlas pages, then runs on_rest BEFORE on_memory_warning.
    log.lock().unwrap().clear();
    let stale_after_pressure = stack.trim_memory(TrimMemoryAction::Pressure);
    assert!(stale_after_pressure);
    assert_eq!(*log.lock().unwrap(), vec!["on_rest", "on_memory_warning"]);
    assert!(
        stack.top_runtime_core().unwrap().images.pages.is_empty(),
        "Pressure drops image atlas pages",
    );
}

#[test]
fn page_stack_trim_memory_is_safe_when_empty_or_uninitialized_and_trims_all_live_pages() {
    drop(crate::windows::take_opened());

    // Empty stack before set_initial: safe no-op.
    let mut empty = make_stack();
    assert!(!empty.trim_memory(TrimMemoryAction::Pressure));
    assert!(!empty.trim_memory(TrimMemoryAction::UiHidden));
    assert!(!empty.trim_memory(TrimMemoryAction::Soft));

    // Multi-page stack with:
    // - root ("main", initialized)
    // - stacked visible page ("detail", initialized)
    // - hidden secondary page ("dormant", never shown -> rt remains None)
    let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

    #[derive(Default)]
    struct PageState {
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    let log_main = Arc::clone(&log);
    let log_detail = Arc::clone(&log);
    let log_dormant = Arc::clone(&log);

    let main_app = App::new(AppSpec::new("Main", (360.0, 800.0), PageState::default, |_, _| {
        el().w_full().h_full()
    }))
    .init(move || PageState { log: log_main })
    .on_rest(|s: &mut PageState, _| {
        s.log.lock().unwrap().push("main:rest");
        false
    })
    .on_memory_warning(|s: &mut PageState, _| {
        s.log.lock().unwrap().push("main:warn");
        false
    });

    let dormant_spec = WindowSpec::new(
        "dormant",
        AppSpec::new("Dormant", (360.0, 800.0), PageState::default, |_, _| el().w_full().h_full()),
    )
    .options({ let mut __o: crate::WindowOptions = Default::default(); __o.visible = false; __o })
    .state(PageState { log: log_dormant })
    .on_rest(|s: &mut PageState, _| {
        s.log.lock().unwrap().push("dormant:rest");
        false
    })
    .on_memory_warning(|s: &mut PageState, _| {
        s.log.lock().unwrap().push("dormant:warn");
        false
    });

    let mut stack = make_stack();
    stack.set_initial(vec![
        WindowSpec::from_app("main", main_app).into(),
        dormant_spec.into(),
    ]);
    stack.step_top_frame(0.0);

    let detail_handle = open_window(
        WindowSpec::new(
            "detail",
            AppSpec::new("Detail", (360.0, 800.0), PageState::default, |_, _| {
                el().w_full().h_full()
            }),
        )
        .state(PageState { log: log_detail })
        .on_rest(|s: &mut PageState, _| {
            s.log.lock().unwrap().push("detail:rest");
            false
        })
        .on_memory_warning(|s: &mut PageState, _| {
            s.log.lock().unwrap().push("detail:warn");
            true
        }),
    );
    assert!(!detail_handle.is_ready());
    assert!(stack.pump());
    stack.step_top_frame(0.0);
    assert!(detail_handle.is_ready());
    assert_eq!(stack.visible_keys(), ["main", "detail"]);

    // Pressure trims both initialized pages (root + detail) and skips the uninitialized dormant
    // page without allocating its runtime; detail's warning returned `true` so stack reports stale.
    let stale = stack.trim_memory(TrimMemoryAction::Pressure);
    assert!(stale, "top page returning true from on_memory_warning marks stack stale");
    assert_eq!(
        *log.lock().unwrap(),
        vec!["main:rest", "main:warn", "detail:rest", "detail:warn"],
    );
}

#[test]
fn kotlin_host_wires_component_callbacks2_and_low_memory_without_duplication() {
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let activity_src = include_str!("../../../android/src/main/java/dev/rune/RuneActivity.kt");

    // RuneActivity disables duplicate auto-registration before setContentView and forwards
    // both onTrimMemory(level) and onLowMemory() guarded by ::runeView.isInitialized.
    let create_pos = activity_src
        .find("runeView = RuneView(this, nativeLibraryName(), hostToken)")
        .expect("RuneActivity creates RuneView");
    let auto_reg_pos = activity_src
        .find("runeView.autoRegisterMemoryCallbacks = false")
        .expect("RuneActivity disables duplicate ComponentCallbacks2 auto-registration");
    let set_content_pos = activity_src
        .find("setContentView(runeView)")
        .expect("RuneActivity sets content view");
    assert!(
        create_pos < auto_reg_pos && auto_reg_pos < set_content_pos,
        "autoRegisterMemoryCallbacks = false must run between RuneView() and setContentView()",
    );
    assert!(
        activity_src.contains("override fun onTrimMemory(level: Int)"),
        "RuneActivity must override onTrimMemory(level: Int)",
    );
    assert!(
        activity_src.contains("runeView.onTrimMemory(level)"),
        "RuneActivity.onTrimMemory must forward to runeView.onTrimMemory(level)",
    );
    assert!(
        activity_src.contains("override fun onLowMemory()"),
        "RuneActivity must override onLowMemory()",
    );
    assert!(
        activity_src.contains("runeView.onLowMemory()"),
        "RuneActivity.onLowMemory must forward to runeView.onLowMemory()",
    );

    // RuneView registers ComponentCallbacks2 for embedded hosts on attach, unregisters on detach
    // and destroy, exposes public Kotlin forwarding entry points, and binds nativeTrimMemory.
    assert!(
        view_src.contains("import android.content.ComponentCallbacks2"),
        "RuneView must import ComponentCallbacks2",
    );
    assert!(
        view_src.contains("registerComponentCallbacks()"),
        "RuneView must register ComponentCallbacks2 when attached",
    );
    assert!(
        view_src.contains("unregisterComponentCallbacks()"),
        "RuneView must unregister ComponentCallbacks2 on detach/destroy",
    );
    assert!(
        view_src.contains("fun onTrimMemory(level: Int)"),
        "RuneView must expose public onTrimMemory(level: Int)",
    );
    assert!(
        view_src.contains("fun onLowMemory()"),
        "RuneView must expose public onLowMemory()",
    );
    assert!(
        view_src.contains("private external fun nativeTrimMemory(level: Int)"),
        "RuneView must declare nativeTrimMemory(level: Int) JNI bridge",
    );
}

#[test]
fn stale_view_trim_memory_is_rejected_across_machine_jni_and_kotlin() {
    // 1. State machine: detached (parked across config change) and destroyed hosts reject all
    //    TrimMemory levels so a stale RuneView can never trim or double-fire on_memory_warning.
    let mut s = State::default();
    assert!(!run(&mut s, Event::Started).is_empty());
    assert!(!run(&mut s, Event::Resumed).is_empty());
    assert!(
        !run(
            &mut s,
            Event::SurfaceCreated {
                width_px: 1080,
                height_px: 2400,
                scale: 3.0,
                dark: true,
            },
        )
        .is_empty()
    );
    assert_eq!(
        run(&mut s, Event::TrimMemory(TRIM_MEMORY_BACKGROUND)),
        [Effect::TrimMemory(TrimMemoryAction::Pressure)],
    );

    let detach_effects = run(&mut s, Event::DetachForConfigChange);
    assert!(detach_effects.contains(&Effect::DetachHost));
    assert!(s.detached);
    assert!(s.is_inactive());

    for level in [
        TRIM_MEMORY_RUNNING_MODERATE,
        TRIM_MEMORY_RUNNING_LOW,
        TRIM_MEMORY_RUNNING_CRITICAL,
        TRIM_MEMORY_UI_HIDDEN,
        TRIM_MEMORY_BACKGROUND,
        TRIM_MEMORY_MODERATE,
        TRIM_MEMORY_COMPLETE,
    ] {
        assert!(
            run(&mut s, Event::TrimMemory(level)).is_empty(),
            "detached host must ignore stale TrimMemory({level})",
        );
    }

    // After a replacement RuneView reattaches, live TrimMemory resumes cleanly; after Destroy,
    // all TrimMemory events are ignored again.
    assert!(run(&mut s, Event::ReattachActivity).is_empty());
    assert!(!s.detached);
    assert_eq!(
        run(&mut s, Event::TrimMemory(TRIM_MEMORY_UI_HIDDEN)),
        [Effect::TrimMemory(TrimMemoryAction::UiHidden)],
    );
    assert_eq!(run(&mut s, Event::Destroy), [Effect::Shutdown]);
    assert!(run(&mut s, Event::TrimMemory(TRIM_MEMORY_COMPLETE)).is_empty());

    // 2. Kotlin RuneView: both immediate and posted main-looper delivery guard against detached,
    //    destroyed, or window-detached views before calling nativeTrimMemory.
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let trim_start = view_src
        .rfind("fun onTrimMemory(level: Int)")
        .expect("RuneView.onTrimMemory");
    let trim_end = view_src[trim_start..]
        .find("fun onLowMemory()")
        .expect("RuneView.onLowMemory");
    let trim_slice = &view_src[trim_start..trim_start + trim_end];
    assert!(
        trim_slice.contains("if (detached || destroyed || !isAttachedToWindow) return"),
        "RuneView.onTrimMemory must guard immediate delivery on detached/destroyed/window attachment",
    );
    let post_start = trim_slice
        .find("mainHandler.post {")
        .expect("RuneView.onTrimMemory mainHandler.post");
    let post_slice = &trim_slice[post_start..];
    let guard_pos = post_slice
        .find("if (detached || destroyed || !isAttachedToWindow) return@post")
        .expect("posted trim runnable must re-check detached/destroyed/window attachment");
    let native_pos = post_slice
        .find("nativeTrimMemory(level)")
        .expect("posted trim runnable must call nativeTrimMemory(level)");
    assert!(
        guard_pos < native_pos,
        "stale-view guard inside mainHandler.post must run before nativeTrimMemory(level)",
    );

    let teardown_start = view_src
        .find("private fun teardownViewCallbacks()")
        .expect("RuneView.teardownViewCallbacks");
    let teardown_end = view_src[teardown_start..]
        .find("fun detachForConfigChange(): Long")
        .expect("RuneView.detachForConfigChange");
    let teardown_slice = &view_src[teardown_start..teardown_start + teardown_end];
    assert!(
        teardown_slice.contains("detached = true")
            && teardown_slice.contains("unregisterComponentCallbacks()")
            && teardown_slice.contains("mainHandler.removeCallbacksAndMessages(null)"),
        "teardownViewCallbacks must mark detached, unregister ComponentCallbacks2, and drop queued posts",
    );

    // 3. Rust JNI bridge & Effect dispatcher: native_trim_memory and dispatch_with_target both
    //    require a non-null JNI view matching the live host.bridge via IsSameObject.
    let jni_src = include_str!("host/jni.rs");
    let native_trim_start = jni_src
        .find("fn native_trim_memory(")
        .expect("host/jni.rs native_trim_memory");
    let native_trim_end = jni_src[native_trim_start..]
        .find("fn native_destroy(")
        .expect("host/jni.rs native_destroy");
    let native_trim_slice = &jni_src[native_trim_start..native_trim_start + native_trim_end];
    assert!(
        native_trim_slice.contains("if this.is_null()")
            && native_trim_slice.contains("!host.state.is_inactive() && host.matches_view(env, this)")
            && native_trim_slice.contains("dispatch(env, this, Event::TrimMemory(level), ptr::null_mut())"),
        "native_trim_memory must reject null or stale views before dispatching Event::TrimMemory",
    );

    let emit_src = include_str!("host/emit.rs");
    let dispatch_start = emit_src
        .find("pub(super) fn dispatch_with_target(")
        .expect("host/emit.rs dispatch_with_target");
    let step_start = emit_src[dispatch_start..]
        .find("let effects = machine::step(&mut host.state, event);")
        .expect("host/emit.rs machine::step");
    let dispatch_guard_slice = &emit_src[dispatch_start..dispatch_start + step_start];
    assert!(
        dispatch_guard_slice.contains("matches!(event, Event::TrimMemory(_)) && view_obj.is_null()")
            && dispatch_guard_slice.contains("!host.matches_view(env, view_obj)"),
        "dispatch_with_target must reject null or mismatched views for Event::TrimMemory before stepping",
    );

    let host_mod_src = include_str!("host/mod.rs");
    let matches_start = host_mod_src
        .find("pub(super) fn matches_view(")
        .expect("host/mod.rs matches_view");
    let matches_end = host_mod_src[matches_start..]
        .find("pub(super) fn take_surface_translucent_sync(")
        .expect("host/mod.rs take_surface_translucent_sync");
    let matches_slice = &host_mod_src[matches_start..matches_start + matches_end];
    assert!(
        matches_slice.contains("self.bridge.lock()")
            && matches_slice.contains("IsSameObject"),
        "Host::matches_view must verify the sending JNI view against self.bridge via IsSameObject",
    );
}

#[test]
fn android_trim_memory_dispatches_compositor_trim_caches_after_init() {
    use crate::compose::{CacheTrim, Compositor, Frame};

    struct TrimComp(Arc<Mutex<Vec<CacheTrim>>>);
    impl Compositor<()> for TrimComp {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            f.draw_ui();
        }
        fn trim_caches(&mut self, trim: CacheTrim) -> bool {
            self.0.lock().unwrap().push(trim);
            true
        }
    }

    let seen = Arc::new(Mutex::new(Vec::new()));
    let dormant_seen = Arc::new(Mutex::new(Vec::new()));
    let app = App::new(AppSpec::new(
        "AndroidTrim",
        (200.0, 200.0),
        || (),
        |_, _| el().size(200.0, 200.0),
    ))
    .compositor(TrimComp(Arc::clone(&seen)));
    let dormant_app = App::new(AppSpec::new(
        "AndroidTrimDormant",
        (200.0, 200.0),
        || (),
        |_, _| el().size(200.0, 200.0),
    ))
    .compositor(TrimComp(Arc::clone(&dormant_seen)));
    let dormant = WindowSpec::from_app("dormant", dormant_app)
        .options({ let mut o: crate::WindowOptions = Default::default(); o.visible = false; o });
    let mut stack = make_stack();
    stack.set_viewport((200.0, 200.0), 1.0);
    stack.set_initial(vec![
        WindowSpec::from_app("main", app).into(),
        dormant.into(),
    ]);

    // `set_initial` activates and initializes the root page, while the hidden secondary page stays
    // uninitialized and must never invoke its compositor hook.
    stack.step_top_frame(0.0);
    assert!(!stack.trim_memory(TrimMemoryAction::Soft));
    assert!(!stack.trim_memory(TrimMemoryAction::Rest));
    assert!(!stack.trim_memory(TrimMemoryAction::UiHidden));
    assert!(!stack.trim_memory(TrimMemoryAction::Pressure));
    assert!(dormant_seen.lock().unwrap().is_empty());
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            CacheTrim::Active,
            CacheTrim::Rest { all: false },
            CacheTrim::Rest { all: true },
            CacheTrim::MemoryWarning { all: true },
        ]
    );
}
