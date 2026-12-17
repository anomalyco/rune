//! Host-side tests for Android capture exclusion (`App::exclude_from_capture`,
//! `WindowSpec::exclude_from_capture`, and `WindowHandle::set_exclude_from_capture`),
//! multi-page aggregation across `open_window` / `App::window`, retention across
//! hide/reopen and surface detach/reattach lifecycles, and Kotlin / JNI bridge contracts.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::{App, AppSpec, WindowHandle, WindowOptions, WindowSpec, el, open_window};

use super::machine::{Effect, Event, State, step};
use super::stack::{BackOutcome, PageStack};

fn make_stack() -> (PageStack, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let mut stack = PageStack::new(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    (stack, wakes)
}

fn plain_spec(key: &'static str) -> WindowSpec<()> {
    WindowSpec::new(
        key,
        AppSpec::new(key, (360.0, 800.0), || (), |_, _| el().w_full().h_full()),
    )
}

fn drive(machine: &mut State, stack: &mut PageStack, event: Event) -> Vec<Effect> {
    let effects: Vec<Effect> = step(machine, event).into_iter().collect();
    for effect in &effects {
        match *effect {
            Effect::AttachSurface { viewport, scale }
            | Effect::ResizeSurface { viewport, scale } => stack.set_viewport(viewport, scale),
            Effect::SetDark(dark) => stack.set_dark(dark),
            Effect::SetVisible(visible) => stack.set_host_visible(visible),
            Effect::SetActive(active) => stack.set_host_focused(active),
            _ => {}
        }
    }
    effects
}

#[test]
fn initial_exclude_from_capture_applies_before_first_frame_and_defaults_false() {
    drop(crate::windows::take_opened());

    // Default app leaves capture exclusion off.
    let (mut default_stack, _) = make_stack();
    default_stack.set_initial(vec![plain_spec("main").into()]);
    assert!(
        !default_stack.exclude_from_capture(),
        "Android pages must default to exclude_from_capture = false",
    );

    // Explicit App::exclude_from_capture(false) stays off.
    let explicit_false = App::new(AppSpec::new(
        "Public",
        (360.0, 800.0),
        || (),
        |_, _| el().w_full().h_full(),
    ))
    .exclude_from_capture(false);
    let (mut false_stack, _) = make_stack();
    false_stack.set_initial(vec![WindowSpec::from_app("main", explicit_false).into()]);
    assert!(!false_stack.exclude_from_capture());

    // App::exclude_from_capture(true) takes effect immediately before any frame draws.
    let private_app = App::new(AppSpec::new(
        "Private",
        (360.0, 800.0),
        || (),
        |_, _| el().w_full().h_full(),
    ))
    .exclude_from_capture(true);
    let (mut private_stack, _) = make_stack();
    private_stack.set_initial(vec![WindowSpec::from_app("main", private_app).into()]);
    assert!(
        private_stack.exclude_from_capture(),
        "App::exclude_from_capture(true) must apply before the first frame",
    );

    // WindowSpec::exclude_from_capture(true) also applies before the first frame.
    let (mut spec_stack, _) = make_stack();
    spec_stack.set_initial(vec![plain_spec("vault").exclude_from_capture(true).into()]);
    assert!(spec_stack.exclude_from_capture());

    // on_created calling WindowHandle::set_exclude_from_capture(true) applies during set_initial's
    // startup pump before the first frame.
    let (mut created_stack, _) = make_stack();
    let spec = plain_spec("created").on_created(|handle| handle.set_exclude_from_capture(true));
    created_stack.set_initial(vec![spec.into()]);
    assert!(
        created_stack.exclude_from_capture(),
        "WindowHandle::set_exclude_from_capture(true) in on_created must apply before first frame",
    );
    assert!(!created_stack.pump());
}

#[test]
fn runtime_window_handle_toggles_exclude_from_capture_and_wakes_host() {
    drop(crate::windows::take_opened());
    let handle_slot: Arc<Mutex<Option<WindowHandle>>> = Arc::new(Mutex::new(None));
    let capture = Arc::clone(&handle_slot);

    let (mut stack, wakes) = make_stack();
    let spec = plain_spec("main").on_created(move |h| {
        *capture.lock().unwrap() = Some(h);
    });
    stack.set_initial(vec![spec.into()]);
    stack.step_top_frame(0.0);
    assert!(!stack.exclude_from_capture());

    let handle = handle_slot
        .lock()
        .unwrap()
        .clone()
        .expect("root WindowHandle captured");
    let before_wakes = wakes.load(Ordering::Relaxed);

    // Toggle on at runtime.
    handle.set_exclude_from_capture(true);
    assert!(
        wakes.load(Ordering::Relaxed) > before_wakes,
        "set_exclude_from_capture must wake the Android host",
    );
    assert!(stack.pump());
    assert!(stack.exclude_from_capture());

    // Redundant true does not report a visible change.
    handle.set_exclude_from_capture(true);
    assert!(!stack.pump());
    assert!(stack.exclude_from_capture());

    // Toggle off at runtime without recreating the page.
    handle.set_exclude_from_capture(false);
    assert!(stack.pump());
    assert!(!stack.exclude_from_capture());

    // Toggle back on.
    handle.set_exclude_from_capture(true);
    assert!(stack.pump());
    assert!(stack.exclude_from_capture());
}

#[test]
fn in_activity_pages_aggregate_visible_exclude_from_capture_and_retain_across_hide_reopen() {
    drop(crate::windows::take_opened());

    // Root is public; pushing a secure page enables capture exclusion while visible.
    let (mut stack, _) = make_stack();
    stack.set_initial(vec![plain_spec("root").into()]);
    assert!(!stack.exclude_from_capture());

    let secret_handle = open_window(plain_spec("secret").exclude_from_capture(true));
    assert!(stack.pump());
    assert!(
        stack.exclude_from_capture(),
        "visible stacked page with exclude_from_capture(true) must secure the activity window",
    );

    // Popping the secure page via Back clears exclusion back to false.
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert!(!stack.exclude_from_capture());
    drop(secret_handle);

    // Hidden keep_running page with exclude_from_capture(true) does not secure the window until shown.
    let hidden_app = App::new(AppSpec::new(
        "hidden-secret",
        (360.0, 800.0),
        || (),
        |_, _| el().w_full().h_full(),
    ))
    .keep_running()
    .exclude_from_capture(true);
    let hidden_handle = open_window(
        WindowSpec::from_app("hidden-secret", hidden_app)
            .options(WindowOptions::default().visible(false)),
    );
    assert!(!stack.pump());
    assert!(
        !stack.exclude_from_capture(),
        "hidden page must not enable FLAG_SECURE before it becomes visible",
    );

    hidden_handle.show();
    assert!(stack.pump());
    assert!(stack.exclude_from_capture());

    // Hiding it clears exclusion; toggling while hidden is retained for the next show.
    hidden_handle.hide();
    assert!(stack.pump());
    assert!(!stack.exclude_from_capture());

    hidden_handle.set_exclude_from_capture(false);
    assert!(!stack.pump());
    hidden_handle.show();
    assert!(stack.pump());
    assert!(
        !stack.exclude_from_capture(),
        "set_exclude_from_capture(false) while hidden must take effect on next show",
    );

    hidden_handle.set_exclude_from_capture(true);
    assert!(stack.pump());
    assert!(stack.exclude_from_capture());

    // Closing a keep_running page clears exclusion while hidden and restores it when reopened.
    hidden_handle.close();
    assert!(stack.pump());
    assert!(!stack.exclude_from_capture());

    hidden_handle.open();
    assert!(stack.pump());
    assert!(
        stack.exclude_from_capture(),
        "reopening a keep_running page must restore its retained exclude_from_capture state",
    );

    // When the root itself is secure, pushing a non-secure page above it keeps the activity
    // window secure while the root remains in the visible stack.
    let (mut root_secure_stack, _) = make_stack();
    root_secure_stack.set_initial(vec![plain_spec("root").exclude_from_capture(true).into()]);
    assert!(root_secure_stack.exclude_from_capture());

    let overlay_handle = open_window(plain_spec("sheet"));
    assert!(root_secure_stack.pump());
    assert!(
        root_secure_stack.exclude_from_capture(),
        "secure root page keeps activity window excluded while stacked page is visible",
    );
    overlay_handle.close();
    assert!(root_secure_stack.pump());
    assert!(root_secure_stack.exclude_from_capture());
}

#[test]
fn exclude_from_capture_survives_surface_detach_and_reattach_lifecycle() {
    drop(crate::windows::take_opened());
    let handle_slot: Arc<Mutex<Option<WindowHandle>>> = Arc::new(Mutex::new(None));
    let capture = Arc::clone(&handle_slot);

    let mut machine = State::default();
    let mut stack = PageStack::new(Arc::new(|| {}));
    let spec = plain_spec("main")
        .exclude_from_capture(true)
        .on_created(move |h| {
            *capture.lock().unwrap() = Some(h);
        });
    stack.set_initial(vec![spec.into()]);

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
    assert!(stack.exclude_from_capture());

    // Background / surface detach preserves capture exclusion.
    drive(&mut machine, &mut stack, Event::Paused);
    drive(&mut machine, &mut stack, Event::SurfaceDestroyed);
    drive(&mut machine, &mut stack, Event::Stopped);
    assert!(stack.exclude_from_capture());

    // Return to foreground / surface reattach preserves it.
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
    assert!(stack.exclude_from_capture());

    // Toggling off while detached takes effect across the next reattach.
    let handle = handle_slot
        .lock()
        .unwrap()
        .clone()
        .expect("root WindowHandle captured");
    drive(&mut machine, &mut stack, Event::Paused);
    drive(&mut machine, &mut stack, Event::SurfaceDestroyed);
    handle.set_exclude_from_capture(false);
    assert!(stack.pump());
    assert!(!stack.exclude_from_capture());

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
    assert!(!stack.exclude_from_capture());
}

#[test]
fn kotlin_and_jni_bridge_wire_flag_secure_and_surface_view_set_secure() {
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let bridge_src = include_str!("bridge.rs");
    let jni_src = include_str!("host/jni.rs");
    let emit_src = include_str!("host/emit.rs");
    let host_mod_src = include_str!("host/mod.rs");

    // Kotlin host exposes setExcludeFromCapture(Boolean), updates FLAG_SECURE + SurfaceView.setSecure,
    // dispatches to mainHandler when called off the UI thread, and re-applies on window attach.
    assert!(
        view_src.contains("fun setExcludeFromCapture(exclude: Boolean)"),
        "RuneView must expose setExcludeFromCapture(Boolean)",
    );
    assert!(
        view_src.contains("mainHandler.post { setExcludeFromCapture(exclude) }"),
        "setExcludeFromCapture must marshal off-UI-thread callers to mainHandler",
    );
    assert!(
        view_src.contains("private var runeAppliedFlagSecure = false")
            && view_src.contains("(window.attributes.flags and WindowManager.LayoutParams.FLAG_SECURE) == 0")
            && view_src.contains("window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)")
            && view_src.contains("else if (runeAppliedFlagSecure)")
            && view_src.contains("window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)"),
        "RuneView must add FLAG_SECURE only when unset and clear it only when Rune added it",
    );
    assert!(
        view_src.contains("setSecure(exclude)"),
        "RuneView (SurfaceView) must update SurfaceView.setSecure alongside Window.FLAG_SECURE",
    );

    let attach_start = view_src
        .find("override fun onAttachedToWindow()")
        .expect("RuneView.onAttachedToWindow");
    let attach_end = view_src[attach_start..]
        .find("override fun onDetachedFromWindow()")
        .expect("RuneView.onDetachedFromWindow");
    let attach_slice = &view_src[attach_start..attach_start + attach_end];
    assert!(
        attach_slice.contains("applyExcludeFromCapture()"),
        "RuneView.onAttachedToWindow must re-apply capture exclusion when attached/reattached",
    );

    // Rust JNI bridge resolves setExcludeFromCapture(Z)V and syncs in native_init + dispatch_with_target.
    assert!(
        host_mod_src.contains("get_method(c\"setExcludeFromCapture\", c\"(Z)V\")"),
        "host/mod.rs must bind RuneView.setExcludeFromCapture(Z)V",
    );
    assert!(
        jni_src.contains("host.take_exclude_from_capture_sync(env)"),
        "host/jni.rs native_init must sync initial exclude_from_capture before the first frame",
    );
    assert!(
        emit_src.contains("host.take_exclude_from_capture_sync(env)"),
        "host/emit.rs must sync runtime exclude_from_capture transitions after releasing HOST",
    );
    assert!(
        host_mod_src.contains("pub(super) fn take_exclude_from_capture_sync"),
        "host/mod.rs must provide take_exclude_from_capture_sync",
    );

    // DetachHost resets exclude_from_capture and native_reattach re-syncs it cleanly with #6143.
    let detach_start = host_mod_src
        .find("pub(super) fn take_bridge_for_detach")
        .expect("Host::take_bridge_for_detach");
    let reset_start = host_mod_src[detach_start..]
        .find("pub(super) fn reset_view_state_for_reattach")
        .map(|offset| detach_start + offset)
        .expect("Host::reset_view_state_for_reattach");
    let reset_end = host_mod_src[reset_start..]
        .find("pub(super) fn take_exclude_from_capture_sync")
        .expect("Host::reset_view_state_for_reattach end");
    assert!(
        host_mod_src[detach_start..reset_start].contains("self.reset_view_state_for_reattach()"),
        "take_bridge_for_detach must call reset_view_state_for_reattach on DetachHost",
    );
    assert!(
        host_mod_src[reset_start..reset_start + reset_end]
            .contains("self.exclude_from_capture = false;"),
        "reset_view_state_for_reattach must reset self.exclude_from_capture",
    );
    let reattach_start = jni_src
        .find(r#"unsafe extern "system" fn native_reattach"#)
        .expect("native_reattach");
    let reattach_end = jni_src[reattach_start..]
        .find(r#"unsafe extern "system" fn native_open_url"#)
        .expect("native_reattach end");
    let reattach_slice = &jni_src[reattach_start..reattach_start + reattach_end];
    let reset_pos = reattach_slice
        .find("host.reset_view_state_for_reattach()")
        .expect("native_reattach must call host.reset_view_state_for_reattach()");
    let sync_pos = reattach_slice
        .find("host.take_exclude_from_capture_sync(env)")
        .expect("native_reattach must call host.take_exclude_from_capture_sync(env)");
    assert!(
        reset_pos < sync_pos,
        "native_reattach must reset view state before re-syncing exclude_from_capture before the recreated surface draws",
    );

    // Effect::DrawFrame pumps and defers drawing when a secure page just became visible before
    // FLAG_SECURE / SurfaceView.setSecure(true) are active.
    let draw_start = emit_src.find("Effect::DrawFrame =>").expect("Effect::DrawFrame");
    let draw_call = emit_src[draw_start..]
        .find("host.stack.draw_top(")
        .expect("host.stack.draw_top in Effect::DrawFrame");
    let pre_draw_slice = &emit_src[draw_start..draw_start + draw_call];
    assert!(
        pre_draw_slice.contains("host.stack.pump()")
            && pre_draw_slice.contains("host.stack.exclude_from_capture()")
            && pre_draw_slice.contains("!host.exclude_from_capture")
            && pre_draw_slice.contains("host.take_exclude_from_capture_sync(env)")
            && pre_draw_slice.contains("Event::Wake"),
        "Effect::DrawFrame must sync exclude_from_capture and defer the frame before draw_top",
    );

    // Capture exclusion is only latched after Kotlin setExcludeFromCapture returns without throwing.
    assert!(
        bridge_src.contains("pub(super) unsafe fn set_exclude_from_capture(")
            && bridge_src.contains("!jni_clear_exception(env)"),
        "bridge::set_exclude_from_capture must return bool and clear/detect Java exceptions",
    );
    let take_start = host_mod_src
        .find("pub(super) fn take_exclude_from_capture_sync")
        .expect("Host::take_exclude_from_capture_sync");
    let take_end = host_mod_src[take_start..]
        .find("fn release_native_window")
        .expect("Host::take_exclude_from_capture_sync end");
    assert!(
        !host_mod_src[take_start..take_start + take_end]
            .contains("self.exclude_from_capture = want;"),
        "take_exclude_from_capture_sync must not latch exclude_from_capture before Kotlin succeeds",
    );
    let apply_start = host_mod_src
        .find("unsafe fn apply_exclude_from_capture")
        .expect("apply_exclude_from_capture");
    let apply_end = host_mod_src[apply_start..]
        .find(r#"#[cfg(feature = "accessibility")]"#)
        .expect("apply_exclude_from_capture end");
    let apply_slice = &host_mod_src[apply_start..apply_start + apply_end];
    assert!(
        apply_slice.contains("bridge::set_exclude_from_capture(")
            && apply_slice.contains("host.exclude_from_capture = exclude;"),
        "apply_exclude_from_capture must latch exclude_from_capture only after bridge confirms success",
    );
    assert!(
        emit_src.contains("apply_exclude_from_capture(env, sync)")
            && jni_src.contains("apply_exclude_from_capture(env, sync)"),
        "host/emit.rs and host/jni.rs must route capture exclusion through apply_exclude_from_capture",
    );
}
