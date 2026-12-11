//! Host-side tests for Android `Activity.onSaveInstanceState` / `savedInstanceState` restoration:
//! per-page `App::on_save_state` / `App::on_restore_state` serialization, `PageStack` visible
//! page-stack preservation across process death, pre-handler buffering for both root and dynamic
//! pages, 256 KiB Binder payload cap enforcement, empty-state no-op handling, Kotlin/JNI bridge
//! wiring, and `El`/`Node` size invariants.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::app::saved_state::{
    MAX_SAVED_STATE_BYTES, clear_pending, decode_bundle, stage_pending_bytes, take_pending_bundle,
};
use crate::runtime::Node;
use crate::{App, AppSpec, Cx, El, WindowOptions, WindowSpec, col, el, open_window};

use super::stack::PageStack;

fn make_stack() -> PageStack {
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let mut stack = PageStack::new(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack
}

fn clear_thread_opened() {
    let stale = crate::windows::take_opened();
    drop(stale);
}

#[test]
fn page_stack_save_and_cold_restart_restores_app_state_and_visible_stack_before_frame_one() {
    clear_thread_opened();
    clear_pending();

    #[derive(Default)]
    struct RootState {
        order: Rc<RefCell<Vec<&'static str>>>,
        section: String,
    }
    #[derive(Default)]
    struct SettingsState {
        order: Rc<RefCell<Vec<&'static str>>>,
        option: String,
    }

    // 1. Live session: user opens pre-registered `"settings"` page and mutates state on both pages.
    let mut live = make_stack();

    let mut main_app = App::new(AppSpec::new(
        "Main",
        (360.0, 800.0),
        || RootState {
            order: Rc::new(RefCell::new(Vec::new())),
            section: "inbox".to_owned(),
        },
        |_, _| {
            col().w_full().h_full().child(
                el().key("go_settings")
                    .size(48.0, 48.0)
                    .on_press(|s: &mut RootState| {
                        s.section = "archive".to_owned();
                    }),
            )
        },
    ))
    .on_save_state(|s| s.section.as_bytes().to_vec());

    let settings_spec = WindowSpec::new(
        "settings",
        AppSpec::new(
            "Settings",
            (360.0, 800.0),
            || SettingsState {
                order: Rc::new(RefCell::new(Vec::new())),
                option: "compact".to_owned(),
            },
            |_, _| {
                col().w_full().h_full().child(
                    el().key("toggle_opt")
                        .size(48.0, 48.0)
                        .on_press(|s: &mut SettingsState| {
                            s.option = "comfortable".to_owned();
                        }),
                )
            },
        ),
    )
    .options(WindowOptions::default().visible(false))
    .on_save_state(|s| s.option.as_bytes().to_vec());
    let (_settings_app, settings_win) = main_app.window(settings_spec);

    live.set_initial(vec![WindowSpec::from_app("main", main_app).into()]);
    assert_eq!(live.visible_keys(), vec!["main"]);
    assert!(live.tap_top("go_settings"));

    settings_win.show();
    let pumped = live.pump();
    assert!(pumped);
    assert_eq!(live.visible_keys(), vec!["main", "settings"]);
    assert!(live.tap_top("toggle_opt"));

    // Simulate Activity.onSaveInstanceState() -> serialize bytes, then shutdown (process death).
    let saved_bundle_bytes = live.save_state().expect("save_state must emit bundle bytes");
    assert!(saved_bundle_bytes.len() <= MAX_SAVED_STATE_BYTES);
    live.shutdown();

    // 2. Cold restart: stage bytes before App creation (as RuneActivity.onCreate does), verify
    //    both pages restore before `setup` and frame 1, and `"settings"` returns to top of stack.
    assert!(stage_pending_bytes(Some(&saved_bundle_bytes)));

    let root_order = Rc::new(RefCell::new(Vec::new()));
    let root_init_order = Rc::clone(&root_order);
    let root_restore_order = Rc::clone(&root_order);
    let settings_order = Rc::new(RefCell::new(Vec::new()));
    let settings_init_order = Rc::clone(&settings_order);
    let settings_restore_order = Rc::clone(&settings_order);

    let mut root_spec = AppSpec::new(
        "Main",
        (360.0, 800.0),
        RootState::default,
        |s: &RootState, _cx: &mut Cx<RootState>| {
            s.order.borrow_mut().push("view");
            assert_eq!(s.section, "archive", "root view must see restored state");
            el()
        },
    );
    root_spec.setup = Some(|s: &mut RootState, _wake| {
        s.order.borrow_mut().push("setup");
        assert_eq!(s.section, "archive", "root setup must see restored state");
    });

    let mut settings_app_spec = AppSpec::new(
        "Settings",
        (360.0, 800.0),
        SettingsState::default,
        |s: &SettingsState, _cx: &mut Cx<SettingsState>| {
            s.order.borrow_mut().push("view");
            assert_eq!(s.option, "comfortable", "settings view must see restored state");
            el()
        },
    );
    settings_app_spec.setup = Some(|s: &mut SettingsState, _wake| {
        s.order.borrow_mut().push("setup");
        assert_eq!(s.option, "comfortable", "settings setup must see restored state");
    });

    let mut restarted_main = App::new(root_spec)
        .init(move || {
            root_init_order.borrow_mut().push("init");
            RootState {
                order: Rc::clone(&root_init_order),
                section: "inbox".to_owned(),
            }
        })
        .on_restore_state(move |s, bytes| {
            root_restore_order.borrow_mut().push("restore");
            s.section = String::from_utf8(bytes.to_vec()).expect("utf8");
        });
    assert_eq!(
        restarted_main.initial_saved_state(),
        Some(b"archive".as_slice()),
        "direct read via initial_saved_state must match root saved bytes",
    );

    let restarted_settings = WindowSpec::from_app(
        "settings",
        App::new(settings_app_spec)
            .init(move || {
                settings_init_order.borrow_mut().push("init");
                SettingsState {
                    order: Rc::clone(&settings_init_order),
                    option: "compact".to_owned(),
                }
            })
            .on_restore_state(move |s, bytes| {
                settings_restore_order.borrow_mut().push("restore");
                s.option = String::from_utf8(bytes.to_vec()).expect("utf8");
            }),
    )
    .options(WindowOptions::default().visible(false));
    assert_eq!(
        restarted_settings.initial_saved_state(),
        Some(b"comfortable".as_slice()),
        "secondary WindowSpec initial_saved_state must match its own key",
    );
    let handle = restarted_main.window(restarted_settings);
    drop(handle);

    let mut restarted = make_stack();
    let bundle = take_pending_bundle();
    restarted.set_initial_with_saved_state(
        vec![WindowSpec::from_app("main", restarted_main).into()],
        bundle,
    );
    assert_eq!(restarted.visible_keys(), vec!["main", "settings"]);
    assert_eq!(restarted.top_key(), Some("settings"));

    let _ = restarted.step_top_frame(0.0);
    assert_eq!(*root_order.borrow(), vec!["init", "restore", "setup"]);
    assert_eq!(*settings_order.borrow(), vec!["init", "restore", "setup", "view"]);
    restarted.shutdown();
    clear_pending();
}

#[test]
fn dynamic_page_opened_during_restore_receives_buffered_saved_bytes_before_frame_one() {
    clear_thread_opened();
    clear_pending();

    let mut live = make_stack();
    let main_app = App::new(AppSpec::new("Main", (360.0, 800.0), || (), |_, _| el()))
        .on_save_state(|_| b"open_detail".to_vec());
    live.set_initial(vec![WindowSpec::from_app("main", main_app).into()]);

    let detail_spec = WindowSpec::new(
        "detail",
        AppSpec::new("Detail", (360.0, 800.0), || "item-42".to_owned(), |_, _| el()),
    )
    .on_save_state(|s| s.as_bytes().to_vec());
    let detail_handle = open_window(detail_spec);
    drop(detail_handle);
    assert!(live.pump());
    assert_eq!(live.visible_keys(), vec!["main", "detail"]);

    let saved = live.save_state().expect("saves main + dynamic detail");
    live.shutdown();

    // Cold restart: root's `on_restore_state` re-opens `"detail"`, which automatically receives
    // its buffered `"item-42"` payload before its first view builds.
    #[derive(Default)]
    struct DetailState {
        value: String,
        seen: Rc<RefCell<String>>,
    }
    let detail_seen = Rc::new(RefCell::new(String::new()));
    let detail_seen_view = Rc::clone(&detail_seen);

    let restarted_main = App::new(AppSpec::new("Main", (360.0, 800.0), || (), |_, _| el()))
        .on_restore_state(move |_, bytes| {
            if bytes == b"open_detail" {
                let seen_for_view = Rc::clone(&detail_seen_view);
                let spec = WindowSpec::from_app(
                    "detail",
                    App::new(AppSpec::new(
                        "Detail",
                        (360.0, 800.0),
                        DetailState::default,
                        |s: &DetailState, _| {
                            *s.seen.borrow_mut() = s.value.clone();
                            el()
                        },
                    ))
                    .init(move || DetailState {
                        value: String::new(),
                        seen: Rc::clone(&seen_for_view),
                    })
                    .on_restore_state(|s, payload| {
                        s.value = String::from_utf8(payload.to_vec()).expect("utf8");
                    }),
                );
                let h = open_window(spec);
                drop(h);
            }
        });

    let mut restarted = make_stack();
    let bundle = decode_bundle(&saved);
    restarted.set_initial_with_saved_state(
        vec![WindowSpec::from_app("main", restarted_main).into()],
        bundle,
    );
    assert_eq!(restarted.visible_keys(), vec!["main", "detail"]);
    let _ = restarted.step_top_frame(0.0);
    assert_eq!(*detail_seen.borrow(), "item-42");
    restarted.shutdown();
    clear_thread_opened();
}

#[test]
fn page_stack_rejects_oversized_save_and_treats_empty_state_as_no_op() {
    clear_thread_opened();
    clear_pending();

    // 1. Single root page with no save hook -> save_state returns None.
    let mut empty_stack = make_stack();
    let plain = App::new(AppSpec::new("Plain", (360.0, 800.0), || (), |_, _| el()));
    empty_stack.set_initial(vec![WindowSpec::from_app("main", plain).into()]);
    assert_eq!(empty_stack.save_state(), None);
    empty_stack.shutdown();

    // 2. Hook returning empty Vec -> save_state returns None.
    let mut empty_cb_stack = make_stack();
    let empty_cb = App::new(AppSpec::new("Empty", (360.0, 800.0), || (), |_, _| el()))
        .on_save_state(|_| Vec::new());
    empty_cb_stack.set_initial(vec![WindowSpec::from_app("main", empty_cb).into()]);
    assert_eq!(empty_cb_stack.save_state(), None);
    empty_cb_stack.shutdown();

    // 3. Single page returning > 256 KiB -> cleanly rejected as None without panic.
    let mut oversized_stack = make_stack();
    let oversized = App::new(AppSpec::new("Big", (360.0, 800.0), || (), |_, _| el()))
        .on_save_state(|_| vec![0x7F; MAX_SAVED_STATE_BYTES + 1]);
    oversized_stack.set_initial(vec![WindowSpec::from_app("main", oversized).into()]);
    assert_eq!(oversized_stack.save_state(), None);
    oversized_stack.shutdown();

    // 4. Two pages each <= 256 KiB whose combined envelope exceeds 256 KiB -> cleanly rejected.
    let mut combined_stack = make_stack();
    let mut root = App::new(AppSpec::new("Root", (360.0, 800.0), || (), |_, _| el()))
        .on_save_state(|_| vec![0x11; 150 * 1024]);
    let second = WindowSpec::new(
        "second",
        AppSpec::new("Second", (360.0, 800.0), || (), |_, _| el()),
    )
    .on_save_state(|_| vec![0x22; 150 * 1024]);
    let h = root.window(second);
    drop(h);
    combined_stack.set_initial(vec![WindowSpec::from_app("main", root).into()]);
    assert_eq!(combined_stack.save_state(), None);
    combined_stack.shutdown();
}

#[test]
fn page_stack_save_aborts_early_once_aggregate_cap_is_exceeded() {
    clear_thread_opened();
    clear_pending();

    // 1. Three pages where page 1 + page 2 exceed 256 KiB -> page 3's save hook is never invoked.
    let first_calls = Arc::new(AtomicUsize::new(0));
    let second_calls = Arc::new(AtomicUsize::new(0));
    let third_calls = Arc::new(AtomicUsize::new(0));
    let first_cb = Arc::clone(&first_calls);
    let second_cb = Arc::clone(&second_calls);
    let third_cb = Arc::clone(&third_calls);

    let mut stack = make_stack();
    let mut root = App::new(AppSpec::new("Root", (360.0, 800.0), || (), |_, _| el()))
        .on_save_state(move |_| {
            first_cb.fetch_add(1, Ordering::Relaxed);
            vec![0x11; 150 * 1024]
        });
    let second = WindowSpec::new(
        "second",
        AppSpec::new("Second", (360.0, 800.0), || (), |_, _| el()),
    )
    .on_save_state(move |_| {
        second_cb.fetch_add(1, Ordering::Relaxed);
        vec![0x22; 150 * 1024]
    });
    let third = WindowSpec::new(
        "third",
        AppSpec::new("Third", (360.0, 800.0), || (), |_, _| el()),
    )
    .on_save_state(move |_| {
        third_cb.fetch_add(1, Ordering::Relaxed);
        vec![0x33; 16 * 1024]
    });
    let h2 = root.window(second);
    let h3 = root.window(third);
    drop((h2, h3));

    stack.set_initial(vec![WindowSpec::from_app("main", root).into()]);
    assert_eq!(stack.save_state(), None);
    assert_eq!(first_calls.load(Ordering::Relaxed), 1);
    assert_eq!(second_calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        third_calls.load(Ordering::Relaxed),
        0,
        "collection must abort as soon as the running total exceeds MAX_SAVED_STATE_BYTES",
    );
    stack.shutdown();

    // 2. Single page returning exact MAX_SAVED_STATE_BYTES exceeds cap once envelope framing is
    //    counted -> aborts immediately without invoking later pages' save hooks.
    let later_calls = Arc::new(AtomicUsize::new(0));
    let later_cb = Arc::clone(&later_calls);

    let mut boundary_stack = make_stack();
    let mut boundary_root = App::new(AppSpec::new("Root", (360.0, 800.0), || (), |_, _| el()))
        .on_save_state(|_| vec![0x44; MAX_SAVED_STATE_BYTES]);
    let boundary_second = WindowSpec::new(
        "second",
        AppSpec::new("Second", (360.0, 800.0), || (), |_, _| el()),
    )
    .on_save_state(move |_| {
        later_cb.fetch_add(1, Ordering::Relaxed);
        b"should-not-run".to_vec()
    });
    let h = boundary_root.window(boundary_second);
    drop(h);

    boundary_stack.set_initial(vec![WindowSpec::from_app("main", boundary_root).into()]);
    assert_eq!(boundary_stack.save_state(), None);
    assert_eq!(
        later_calls.load(Ordering::Relaxed),
        0,
        "envelope framing overhead must trigger early abort before later pages serialize",
    );
    boundary_stack.shutdown();
}

#[test]
fn late_apply_saved_bundle_delivers_to_live_page_stack() {
    clear_thread_opened();
    clear_pending();

    #[derive(Default)]
    struct LateState {
        value: String,
        seen: Rc<RefCell<String>>,
    }
    let seen = Rc::new(RefCell::new(String::new()));
    let seen_cb = Rc::clone(&seen);

    let main_app = App::new(AppSpec::new(
        "Late",
        (360.0, 800.0),
        LateState::default,
        |s: &LateState, _| {
            *s.seen.borrow_mut() = s.value.clone();
            el()
        },
    ))
    .init(move || LateState {
        value: String::new(),
        seen: Rc::clone(&seen_cb),
    })
    .on_restore_state(|s, bytes| {
        s.value = String::from_utf8(bytes.to_vec()).expect("utf8");
    });

    let mut stack = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", main_app).into()]);
    let _ = stack.step_top_frame(0.0);
    assert_eq!(*seen.borrow(), "");

    let raw_bundle = decode_bundle(b"late-restored").expect("raw bytes decode");
    assert!(stack.apply_saved_bundle(raw_bundle));
    let _ = stack.step_top_frame(0.0);
    assert_eq!(*seen.borrow(), "late-restored");
    stack.shutdown();
}

#[test]
fn kotlin_and_jni_bridge_wire_saved_state_with_cap_and_config_change_guard() {
    let activity_src = include_str!("../../../android/src/main/java/dev/rune/RuneActivity.kt");
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let host_mod_src = include_str!("host/mod.rs");
    let host_jni_src = include_str!("host/jni.rs");
    let host_saved_src = include_str!("host/saved_state.rs");

    // RuneActivity stages savedInstanceState unconditionally BEFORE constructing RuneView so a
    // failed nativeReattach still falls back to the Bundle, and writes capped bytes in
    // onSaveInstanceState.
    let stage_pos = activity_src
        .find("RuneView.stageSavedState(savedInstanceState?.getByteArray(KEY_SAVED_STATE))")
        .expect("RuneActivity must stage savedInstanceState without pre-discarding on hostToken");
    let view_ctor_pos = activity_src
        .find("runeView = RuneView(this, nativeLibraryName(), hostToken)")
        .expect("RuneActivity constructs RuneView");
    assert!(
        stage_pos < view_ctor_pos,
        "RuneView.stageSavedState must run before RuneView construction",
    );
    assert!(
        !activity_src.contains("if (hostToken == 0L) savedInstanceState?.getByteArray(KEY_SAVED_STATE) else null"),
        "RuneActivity must not discard savedInstanceState before nativeReattach is attempted",
    );
    assert!(
        activity_src.contains("override fun onSaveInstanceState(outState: Bundle)")
            && activity_src.contains("runeView.saveInstanceState()")
            && activity_src.contains("bytes.size <= RuneView.MAX_SAVED_STATE_BYTES")
            && activity_src.contains("outState.putByteArray(KEY_SAVED_STATE, bytes)")
            && activity_src.contains("const val KEY_SAVED_STATE: String = \"dev.rune.saved_state\""),
        "RuneActivity must wire onSaveInstanceState and savedInstanceState restoration with size cap",
    );

    // RuneView attempts nativeReattach first, discarding pendingSavedState only when reattach
    // succeeds, and delivers nativeRestoreState BEFORE nativeInit on cold start or failed
    // reattach; it also enforces MAX_SAVED_STATE_BYTES and declares both JNI fns.
    let init_start = view_src.find("init {").expect("RuneView init block");
    let init_end = view_src[init_start..]
        .find("override fun onAttachedToWindow()")
        .expect("RuneView onAttachedToWindow");
    let init_body = &view_src[init_start..init_start + init_end];
    let reattach_pos = init_body
        .find("if (retainedHostToken != 0L && nativeReattach(retainedHostToken))")
        .expect("nativeReattach guard in RuneView.init");
    let restore_pos = init_body
        .find("nativeRestoreState(")
        .expect("nativeRestoreState in RuneView.init");
    let native_init_pos = init_body
        .find("nativeInit(initialLocales)")
        .expect("nativeInit in RuneView.init");
    assert!(
        reattach_pos < restore_pos && restore_pos < native_init_pos,
        "RuneView.init must attempt nativeReattach before falling back to nativeRestoreState and nativeInit",
    );
    assert!(
        view_src.contains("const val MAX_SAVED_STATE_BYTES: Int = 256 * 1024")
            && view_src.contains("fun stageSavedState(bytes: ByteArray?)")
            && view_src.contains("fun saveInstanceState(): ByteArray?")
            && view_src.contains("fun restoreSavedState(bytes: ByteArray?)")
            && view_src.contains("private external fun nativeSaveState(): ByteArray?")
            && view_src.contains("private external fun nativeRestoreState(bytes: ByteArray?)"),
        "RuneView must expose saved-state helpers, 256 KiB cap, and JNI declarations",
    );

    // Rust JNI host registers saved_state methods, uses jni_guard + capped reads, and installs
    // pending saved state on startup.
    assert!(
        host_mod_src.contains("mod saved_state;")
            && host_mod_src.contains("take_pending_bundle()")
            && host_mod_src.contains("set_initial_with_saved_state(specs, bundle)")
            && host_jni_src.contains("methods.extend(super::saved_state::native_methods());")
            && host_saved_src.contains("c\"nativeSaveState\"")
            && host_saved_src.contains("c\"()[B\"")
            && host_saved_src.contains("c\"nativeRestoreState\"")
            && host_saved_src.contains("c\"([B)V\"")
            && host_saved_src.contains("from_jbyte_array_capped(env, data, MAX_SAVED_STATE_BYTES)")
            && host_saved_src.contains("jni_guard("),
        "Android Rust JNI host must register and guard nativeSaveState / nativeRestoreState",
    );
}

#[test]
fn android_saved_state_preserves_el_and_node_size_invariants() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
        assert_eq!(std::mem::size_of::<Node>(), 144, "Node must remain strictly 144 bytes");
    }
    assert!(std::mem::size_of::<El>() <= 160);
    assert!(std::mem::size_of::<Node>() <= 144);
}