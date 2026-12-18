//! Host-side tests for Android system-bar color scheme propagation (`App::color_scheme`,
//! `WindowSpec::color_scheme`, `Tx::set_color_scheme`, `WindowHandle::set_color_scheme`, and
//! `AppHandle::set_color_scheme`) and the Kotlin / JNI bridge contract.

use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};

use crate::{App, AppSpec, ColorScheme, Tx, WindowHandle, WindowSpec, col, el, open_window};

use super::machine::{Effect, Event, State, step};
use super::stack::{BackOutcome, PageStack};

fn make_stack() -> PageStack {
    let wakes = Arc::new(AtomicUsize::new(0));
    let mut stack = PageStack::new(Arc::new(move || {
        wakes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack
}

fn drive(machine: &mut State, stack: &mut PageStack, event: Event) {
    for effect in step(machine, event) {
        match effect {
            Effect::AttachSurface { viewport, scale }
            | Effect::ResizeSurface { viewport, scale } => stack.set_viewport(viewport, scale),
            Effect::SetDark(dark) => stack.set_dark(dark),
            Effect::SetVisible(visible) => stack.set_host_visible(visible),
            Effect::SetActive(active) => stack.set_host_focused(active),
            _ => {}
        }
    }
}

#[test]
fn android_color_scheme_tracks_initial_tx_handle_app_handle_stack_and_lifecycle() {
    let _ = crate::windows::take_opened();

    // Default stack starts at System.
    let mut default_stack = make_stack();
    default_stack.set_initial(vec![
        WindowSpec::new(
            "def",
            AppSpec::new("Def", (360.0, 800.0), || (), |_, _| el()),
        )
        .into(),
    ]);
    assert_eq!(default_stack.top_color_scheme(), ColorScheme::System);

    let win_slot: Arc<Mutex<Option<WindowHandle>>> = Arc::new(Mutex::new(None));
    let win_capture = Arc::clone(&win_slot);
    let main_app =
        App::new(AppSpec::new(
            "Main",
            (360.0, 800.0),
            || (),
            |_, _| {
                col()
                    .w_full()
                    .h_full()
                    .child(el().key("to_light").size(100.0, 40.0).on_press(
                        |_: &mut (), tx: &mut Tx| tx.set_color_scheme(ColorScheme::Light),
                    ))
                    .child(el().key("to_system").size(100.0, 40.0).on_press(
                        |_: &mut (), tx: &mut Tx| tx.set_color_scheme(ColorScheme::System),
                    ))
            },
        ))
        .color_scheme(ColorScheme::Dark);
    let app_handle = main_app.handle();

    let mut stack = make_stack();
    let mut machine = State::default();
    stack.set_viewport((360.0, 800.0), 3.0);
    stack.set_dark(false);
    stack.set_initial(vec![
        WindowSpec::from_app("main", main_app)
            .on_created(move |h| *win_capture.lock().unwrap() = Some(h))
            .into(),
    ]);

    // App::color_scheme(Dark) applies immediately before the first frame, even in light OS mode.
    assert_eq!(stack.top_color_scheme(), ColorScheme::Dark);
    let _ = stack.step_top_frame(0.0);
    assert!(stack.top_runtime_core().unwrap().env.system_dark);

    // Tx::set_color_scheme(Light) overrides dark OS mode.
    stack.set_dark(true);
    assert!(stack.tap_top("to_light"));
    assert_eq!(stack.top_color_scheme(), ColorScheme::Light);
    assert!(!stack.top_runtime_core().unwrap().env.system_dark);

    // Tx::set_color_scheme(System) clears the override and follows OS dark mode.
    assert!(stack.tap_top("to_system"));
    assert_eq!(stack.top_color_scheme(), ColorScheme::System);
    assert!(stack.top_runtime_core().unwrap().env.system_dark);
    stack.set_dark(false);
    assert!(!stack.top_runtime_core().unwrap().env.system_dark);

    // WindowHandle::set_color_scheme updates top_color_scheme and clears any stale pending Tx value.
    let win_handle = win_slot.lock().unwrap().clone().expect("window handle");
    win_handle.set_color_scheme(ColorScheme::Dark);
    assert!(stack.pump());
    assert_eq!(stack.top_color_scheme(), ColorScheme::Dark);
    assert!(stack.top_runtime_core().unwrap().env.system_dark);

    // AppHandle::set_color_scheme preserves an explicit per-window override.
    app_handle.set_color_scheme(ColorScheme::Light);
    assert!(stack.pump());
    assert_eq!(stack.top_color_scheme(), ColorScheme::Dark);
    assert!(stack.top_runtime_core().unwrap().env.system_dark);

    // A System page resolves against app_color_scheme (ignoring OS dark) and can override or reset.
    stack.set_dark(true);
    assert!(stack.top_runtime_core().unwrap().env.system_dark);
    let sub_sys = open_window(WindowSpec::new(
        "sub_sys",
        AppSpec::new("SubSys", (360.0, 800.0), || (), |_, _| el()),
    ));
    assert!(stack.pump());
    assert_eq!(stack.top_color_scheme(), ColorScheme::Light);
    assert!(!stack.top_runtime_core().unwrap().env.system_dark);

    app_handle.set_color_scheme(ColorScheme::Dark);
    assert!(stack.pump());
    assert_eq!(stack.top_color_scheme(), ColorScheme::Dark);
    assert!(stack.top_runtime_core().unwrap().env.system_dark);

    sub_sys.set_color_scheme(ColorScheme::Light);
    assert!(stack.pump());
    assert_eq!(stack.top_color_scheme(), ColorScheme::Light);
    assert!(!stack.top_runtime_core().unwrap().env.system_dark);

    sub_sys.set_color_scheme(ColorScheme::System);
    assert!(stack.pump());
    assert_eq!(stack.top_color_scheme(), ColorScheme::Dark);
    assert!(stack.top_runtime_core().unwrap().env.system_dark);
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert_eq!(stack.top_color_scheme(), ColorScheme::Dark);

    // Resetting the root page back to System inherits the app-wide scheme.
    app_handle.set_color_scheme(ColorScheme::Light);
    assert!(stack.pump());
    assert_eq!(stack.top_color_scheme(), ColorScheme::Dark);
    win_handle.set_color_scheme(ColorScheme::System);
    assert!(stack.pump());
    assert_eq!(stack.top_color_scheme(), ColorScheme::Light);
    assert!(!stack.top_runtime_core().unwrap().env.system_dark);
    stack.set_dark(false);

    // Pushing a stacked page switches top_color_scheme; popping restores the root page's scheme.
    let _sub = open_window(
        WindowSpec::new(
            "sub",
            AppSpec::new("Sub", (360.0, 800.0), || (), |_, _| el()),
        )
        .color_scheme(ColorScheme::Dark),
    );
    assert!(stack.pump());
    assert_eq!(stack.top_color_scheme(), ColorScheme::Dark);
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert_eq!(stack.top_color_scheme(), ColorScheme::Light);

    // Scheme persists across background / surface detach / reattach lifecycle.
    drive(&mut machine, &mut stack, Event::Started);
    drive(&mut machine, &mut stack, Event::Resumed);
    drive(
        &mut machine,
        &mut stack,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    drive(&mut machine, &mut stack, Event::Paused);
    drive(&mut machine, &mut stack, Event::SurfaceDestroyed);
    drive(&mut machine, &mut stack, Event::Stopped);
    assert_eq!(stack.top_color_scheme(), ColorScheme::Light);
    drive(&mut machine, &mut stack, Event::Started);
    drive(&mut machine, &mut stack, Event::Resumed);
    drive(
        &mut machine,
        &mut stack,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    assert_eq!(stack.top_color_scheme(), ColorScheme::Light);
}

#[test]
fn android_color_scheme_jni_and_kotlin_bridge_contract() {
    // Raw u8 encoding must stay in lockstep with RuneView.COLOR_SCHEME_* constants.
    assert_eq!(ColorScheme::System.to_u8(), 0);
    assert_eq!(ColorScheme::Light.to_u8(), 1);
    assert_eq!(ColorScheme::Dark.to_u8(), 2);

    let activity_src = include_str!("../../../android/src/main/java/dev/rune/RuneActivity.kt");
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let host_mod_src = include_str!("host/mod.rs");
    let emit_src = include_str!("host/emit.rs");
    let jni_src = include_str!("host/jni.rs");

    assert!(host_mod_src.contains(r#"get_method(c"setColorScheme", c"(I)V")"#));
    assert!(host_mod_src.contains("pub(super) fn take_color_scheme_sync"));
    assert!(host_mod_src.contains("self.stack.sync_tx_color_scheme()"));
    let reset_start = host_mod_src
        .find("pub(super) fn reset_view_state_for_reattach")
        .expect("reset_view_state_for_reattach");
    let reset_end = host_mod_src[reset_start..]
        .find("pub(super) fn take_exclude_from_capture_sync")
        .expect("reset_view_state_for_reattach end");
    assert!(
        host_mod_src[reset_start..reset_start + reset_end].contains("self.color_scheme = None;")
    );

    assert!(emit_src.contains("host.take_color_scheme_sync(env)"));
    assert!(emit_src.contains("super::apply_int_sync(env, pending_color_scheme)"));
    assert!(jni_src.contains("host.take_color_scheme_sync(env)"));
    assert!(jni_src.contains("super::apply_int_sync(env, pending_color_scheme)"));
    let reattach_start = jni_src
        .find(r#"unsafe extern "system" fn native_reattach"#)
        .expect("native_reattach");
    let reattach_end = jni_src[reattach_start..]
        .find(r#"unsafe extern "system" fn native_open_url"#)
        .expect("native_reattach end");
    let reattach_slice = &jni_src[reattach_start..reattach_start + reattach_end];
    assert!(
        reattach_slice
            .find("host.reset_view_state_for_reattach()")
            .unwrap()
            < reattach_slice
                .find("host.take_color_scheme_sync(env)")
                .unwrap(),
    );

    assert!(view_src.contains("fun setColorScheme(scheme: Int)"));
    assert!(view_src.contains("mainHandler.post { setColorScheme(scheme) }"));
    assert!(view_src.contains("const val COLOR_SCHEME_SYSTEM: Int = 0"));
    assert!(view_src.contains("const val COLOR_SCHEME_LIGHT: Int = 1"));
    assert!(view_src.contains("const val COLOR_SCHEME_DARK: Int = 2"));
    assert!(view_src.contains("APPEARANCE_LIGHT_STATUS_BARS"));
    assert!(view_src.contains("APPEARANCE_LIGHT_NAVIGATION_BARS"));
    assert!(view_src.contains("SYSTEM_UI_FLAG_LIGHT_STATUS_BAR"));
    assert!(view_src.contains("SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR"));
    assert!(activity_src.contains("RuneView.applySystemBarAppearance("));
    assert!(activity_src.contains("colorScheme = retainedScheme"));
}

#[test]
fn android_system_bar_appearance_initializes_decor_view_before_insets_controller() {
    let activity_src = include_str!("../../../android/src/main/java/dev/rune/RuneActivity.kt");
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");

    // 1. RuneActivity.onCreate must install the content view (both plain and splash branches)
    // before calling RuneView.applySystemBarAppearance so PhoneWindow.mDecor is initialized.
    let on_create_start = activity_src
        .find("override fun onCreate(")
        .expect("RuneActivity.onCreate");
    let on_create = &activity_src[on_create_start..];
    let plain_content = on_create
        .find("setContentView(runeView)")
        .expect("setContentView(runeView)");
    let splash_content = on_create
        .find("setContentView(RuneSplash.wrapWithSplash(this, runeView, splashView))")
        .expect("setContentView(RuneSplash.wrapWithSplash(...))");
    let apply_call = on_create
        .find("RuneView.applySystemBarAppearance(")
        .expect("RuneView.applySystemBarAppearance(");
    assert!(
        plain_content < apply_call && splash_content < apply_call,
        "RuneActivity.onCreate must call setContentView before RuneView.applySystemBarAppearance",
    );

    // 2. Api30SystemBars.apply must read window.decorView before window.insetsController so
    // synchronous setColorScheme calls during RuneView init (before setContentView) cannot
    // hit PhoneWindow.getInsetsController() NPE on a null mDecor.
    let helper_start = view_src
        .find("private object Api30SystemBars")
        .expect("Api30SystemBars");
    let helper_end = view_src[helper_start..]
        .find("companion object")
        .expect("Api30SystemBars end");
    let helper = &view_src[helper_start..helper_start + helper_end];
    let decor_pos = helper
        .find("val decor = window.decorView")
        .expect("Api30SystemBars must read window.decorView");
    let controller_pos = helper
        .find("val controller = window.insetsController")
        .expect("Api30SystemBars must read window.insetsController");
    assert!(
        decor_pos < controller_pos,
        "Api30SystemBars.apply must read window.decorView before window.insetsController",
    );
}
