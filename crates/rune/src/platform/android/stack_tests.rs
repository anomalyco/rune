//! End-to-end host tests for the Android in-activity page stack (`open_window`, `App::window`,
//! `WindowHandle` non-winit routing, Escape-first Back navigation, `on_close_request`,
//! `on_close`, `Tx::close_window`, and environment sync across pages).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::tok::type_;
use crate::{
    App, AppSpec, CloseResponse, ColorScheme, Key, KeyEvent, Mods, TextEdit, TouchPhase, Tx,
    WindowHandle, WindowOptions, WindowSpec, col, el, open_window, text_input,
};

use super::stack::{BackOutcome, PageStack};

fn make_unstarted_stack() -> (PageStack, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let stack = PageStack::new(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));
    (stack, wakes)
}

fn make_stack() -> (PageStack, Arc<AtomicUsize>) {
    let (mut stack, wakes) = make_unstarted_stack();
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    (stack, wakes)
}

fn clear_thread_opened() {
    let _ = crate::windows::take_opened();
}

#[test]
fn open_window_pushes_page_over_root_and_back_pops_running_on_close() {
    clear_thread_opened();
    let events: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let prefs_handle_slot: Arc<Mutex<Option<WindowHandle>>> = Arc::new(Mutex::new(None));

    #[derive(Default)]
    struct MainState {
        events: Arc<Mutex<Vec<&'static str>>>,
        prefs_handle: Arc<Mutex<Option<WindowHandle>>>,
    }
    #[derive(Default)]
    struct PrefsState {
        events: Arc<Mutex<Vec<&'static str>>>,
    }

    let ev_main = Arc::clone(&events);
    let handle_slot = Arc::clone(&prefs_handle_slot);
    let main_app = App::new(AppSpec::new(
        "Main",
        (360.0, 800.0),
        MainState::default,
        |_, _| {
            col().w_full().h_full().child(
                el().key("gear")
                    .size(48.0, 48.0)
                    .focusable(true)
                    .on_press(|s: &mut MainState| {
                        let ev_close = Arc::clone(&s.events);
                        let ev_created = Arc::clone(&s.events);
                        let ev_window = Arc::clone(&s.events);
                        let ev_released = Arc::clone(&s.events);
                        let ev_ready = Arc::clone(&s.events);
                        let spec = WindowSpec::new(
                            "prefs",
                            AppSpec::new(
                                "Preferences",
                                (360.0, 800.0),
                                PrefsState::default,
                                |_, _| col().w_full().h_full().child(el().key("prefs_body").size(100.0, 40.0)),
                            ),
                        )
                        .state(PrefsState { events: ev_close })
                        .on_created(move |_| ev_created.lock().unwrap().push("prefs:created"))
                        .on_window(move |_| ev_window.lock().unwrap().push("prefs:window"))
                        .on_window_released(move |_| ev_released.lock().unwrap().push("prefs:released"))
                        .on_ready(move |_| ev_ready.lock().unwrap().push("prefs:ready"))
                        .on_close(|p: &mut PrefsState, _| {
                            p.events.lock().unwrap().push("prefs:close");
                        });
                        let handle = open_window(spec);
                        *s.prefs_handle.lock().unwrap() = Some(handle);
                    }),
            )
        },
    ))
    .init(move || MainState { events: ev_main, prefs_handle: handle_slot })
    .on_visibility(|s: &mut MainState, visible, _| {
        s.events
            .lock()
            .unwrap()
            .push(if visible { "main:visible" } else { "main:hidden" });
    });

    let (mut stack, _) = make_stack();
    stack.set_viewport((360.0, 800.0), 3.0);
    stack.set_initial(vec![WindowSpec::from_app("main", main_app).into()]);
    stack.step_top_frame(0.0);
    assert_eq!(stack.visible_keys(), ["main"]);

    // Tap the gear button -> open_window pushes Preferences full-screen over Main.
    assert!(stack.tap_top("gear"));
    assert_eq!(stack.visible_keys(), ["main", "prefs"]);
    let prefs_handle = prefs_handle_slot.lock().unwrap().clone().expect("prefs handle recorded");
    assert!(!prefs_handle.is_ready(), "not ready before first frame");
    assert_eq!(prefs_handle.scale(), Some(3.0));

    // First frame on Preferences sets ready and fires on_ready.
    stack.step_top_frame(1.0 / 60.0);
    assert!(prefs_handle.is_ready());

    // Back pops Preferences, runs on_close, drops it, and returns to Main.
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert_eq!(stack.visible_keys(), ["main"]);
    assert!(!stack.has_live_key("prefs"), "non-keep_running page is dropped on pop");
    assert!(!prefs_handle.is_ready());
    assert_eq!(prefs_handle.scale(), None);

    assert_eq!(
        *events.lock().unwrap(),
        vec![
            "main:hidden",
            "prefs:created",
            "prefs:window",
            "prefs:ready",
            "prefs:close",
            "prefs:released",
            "main:visible",
        ],
    );

    // Re-tapping gear opens a fresh Preferences page cleanly (old key was freed).
    assert!(stack.tap_top("gear"));
    assert_eq!(stack.visible_keys(), ["main", "prefs"]);
}

#[test]
fn back_on_page_runs_escape_first_then_on_close_request_then_pops() {
    clear_thread_opened();
    let close_req_count = Arc::new(AtomicUsize::new(0));
    let close_count = Arc::new(AtomicUsize::new(0));
    let dirty = Arc::new(AtomicBool::new(true));

    struct Prefs {
        note: TextEdit,
        dirty: Arc<AtomicBool>,
        close_req_count: Arc<AtomicUsize>,
        close_count: Arc<AtomicUsize>,
        confirm_shown: bool,
    }
    impl Default for Prefs {
        fn default() -> Self {
            Self {
                note: TextEdit::new(""),
                dirty: Arc::new(AtomicBool::new(false)),
                close_req_count: Arc::new(AtomicUsize::new(0)),
                close_count: Arc::new(AtomicUsize::new(0)),
                confirm_shown: false,
            }
        }
    }

    let main_app = App::new(AppSpec::new("Main", (360.0, 800.0), || (), |_, _| el().w_full().h_full()));
    let (mut stack, _) = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", main_app).into()]);
    stack.step_top_frame(0.0);

    let _handle = open_window(
        WindowSpec::new(
            "prefs",
            AppSpec::new(
                "Preferences",
                (360.0, 800.0),
                Prefs::default,
                |s, _| {
                    col().w_full().h_full().child(
                        text_input(&s.note, type_::BODY)
                            .key("note")
                            .size(240.0, 44.0)
                            .on_edit(|s: &mut Prefs| &mut s.note),
                    )
                },
            ),
        )
        .state(Prefs {
            note: TextEdit::new("draft"),
            dirty: Arc::clone(&dirty),
            close_req_count: Arc::clone(&close_req_count),
            close_count: Arc::clone(&close_count),
            confirm_shown: false,
        })
        .on_close_request(|s: &mut Prefs, _| {
            s.close_req_count.fetch_add(1, Ordering::Relaxed);
            if s.dirty.load(Ordering::Relaxed) {
                s.confirm_shown = true;
                CloseResponse::Defer
            } else {
                CloseResponse::Close
            }
        })
        .on_close(|s: &mut Prefs, _| {
            s.close_count.fetch_add(1, Ordering::Relaxed);
        }),
    );
    assert!(stack.pump());
    stack.step_top_frame(0.0);
    assert_eq!(stack.visible_keys(), ["main", "prefs"]);

    // Focus the text input on the stacked page.
    assert!(stack.tap_top("note"));
    assert!(stack.top_has_focus());

    // Back #1: Key::Escape blurs the focused text input and is consumed -> stays on prefs,
    // without calling on_close_request or on_close.
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert!(!stack.top_has_focus());
    assert_eq!(stack.visible_keys(), ["main", "prefs"]);
    assert_eq!(close_req_count.load(Ordering::Relaxed), 0);
    assert_eq!(close_count.load(Ordering::Relaxed), 0);

    // Back #2: Escape is NOT consumed -> consults on_close_request -> returns Defer -> stays.
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert_eq!(stack.visible_keys(), ["main", "prefs"]);
    assert_eq!(close_req_count.load(Ordering::Relaxed), 1);
    assert_eq!(close_count.load(Ordering::Relaxed), 0);

    // Back #3: dirty cleared -> on_close_request returns Close -> runs on_close and pops.
    dirty.store(false, Ordering::Relaxed);
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert_eq!(stack.visible_keys(), ["main"]);
    assert_eq!(close_req_count.load(Ordering::Relaxed), 2);
    assert_eq!(close_count.load(Ordering::Relaxed), 1);

    // Back #4: on root with nothing consuming Escape -> Unhandled (activity goes back).
    assert_eq!(stack.handle_back(), BackOutcome::Unhandled);
}

#[test]
fn back_on_root_leaves_activity_when_focused_button_does_not_consume_escape() {
    clear_thread_opened();
    struct RootState {
        modal_open: bool,
        note: TextEdit,
    }
    let main_app = App::new(AppSpec::new(
        "Root",
        (360.0, 800.0),
        || RootState { modal_open: false, note: TextEdit::new("") },
        |s, _| {
            let mut root = col()
                .w_full()
                .h_full()
                .child(
                    el().key("btn")
                        .size(120.0, 44.0)
                        .focusable(true)
                        .on_press(|_: &mut RootState| {}),
                )
                .child(
                    el().key("open_modal")
                        .size(120.0, 44.0)
                        .focusable(true)
                        .on_press(|s: &mut RootState| s.modal_open = true),
                )
                .child(
                    text_input(&s.note, type_::BODY)
                        .key("field")
                        .size(200.0, 44.0)
                        .on_edit(|s: &mut RootState| &mut s.note),
                );
            if s.modal_open {
                root = root.child(
                    el().key("dialog")
                        .size(200.0, 120.0)
                        .modal(false, |s: &mut RootState| s.modal_open = false),
                );
            }
            root
        },
    ));

    let (mut stack, _) = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", main_app).into()]);
    stack.step_top_frame(0.0);

    // Tapping a plain button gives it focus, but Escape is NOT consumed -> Back leaves activity (#2690).
    assert!(stack.tap_top("btn"));
    assert!(stack.top_has_focus());
    assert_eq!(stack.handle_back(), BackOutcome::Unhandled);

    // Tapping a text input: Escape blurs it -> consumed; next Back leaves activity.
    assert!(stack.tap_top("field"));
    assert!(stack.top_has_focus());
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert!(!stack.top_has_focus());
    assert_eq!(stack.handle_back(), BackOutcome::Unhandled);

    // Opening a modal: Escape dismisses modal -> consumed; next Back leaves activity.
    assert!(stack.tap_top("open_modal"));
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert_eq!(stack.handle_back(), BackOutcome::Unhandled);
}

#[test]
fn window_handle_close_focus_hide_open_and_tx_close_window_work() {
    clear_thread_opened();
    let close_req_a = Arc::new(AtomicUsize::new(0));
    let close_a = Arc::new(AtomicUsize::new(0));
    let close_b = Arc::new(AtomicUsize::new(0));

    #[derive(Default)]
    struct PageA {
        req: Arc<AtomicUsize>,
        closed: Arc<AtomicUsize>,
    }
    #[derive(Default)]
    struct PageB {
        closed: Arc<AtomicUsize>,
    }

    let main_app = App::new(AppSpec::new("Main", (360.0, 800.0), || (), |_, _| el().w_full().h_full()));
    let (mut stack, wakes) = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", main_app).into()]);
    stack.step_top_frame(0.0);

    let handle_a = open_window(
        WindowSpec::new(
            "a",
            AppSpec::new("A", (360.0, 800.0), PageA::default, |_, _| el().w_full().h_full()),
        )
        .state(PageA { req: Arc::clone(&close_req_a), closed: Arc::clone(&close_a) })
        .on_close_request(|s: &mut PageA, _| {
            s.req.fetch_add(1, Ordering::Relaxed);
            CloseResponse::Defer
        })
        .on_close(|s: &mut PageA, _| {
            s.closed.fetch_add(1, Ordering::Relaxed);
        }),
    );

    let handle_b = open_window(
        WindowSpec::new(
            "b",
            AppSpec::new(
                "B",
                (360.0, 800.0),
                PageB::default,
                |_, _| {
                    col().w_full().h_full().child(
                        el().key("done")
                            .size(100.0, 44.0)
                            .on_press(|_: &mut PageB, tx: &mut Tx| tx.close_window()),
                    )
                },
            ),
        )
        .state(PageB { closed: Arc::clone(&close_b) })
        .on_close(|s: &mut PageB, _| {
            s.closed.fetch_add(1, Ordering::Relaxed);
        }),
    );

    assert!(stack.pump());
    assert_eq!(stack.visible_keys(), ["main", "a", "b"]);

    // focus() brings an already-visible buried page to the top and wakes the host.
    let wakes_before = wakes.load(Ordering::Relaxed);
    handle_a.focus();
    assert!(wakes.load(Ordering::Relaxed) > wakes_before);
    assert!(stack.pump());
    assert_eq!(stack.visible_keys(), ["main", "b", "a"]);

    // hide() removes from visible stack without running on_close.
    handle_a.hide();
    assert!(stack.pump());
    assert_eq!(stack.visible_keys(), ["main", "b"]);
    assert_eq!(close_a.load(Ordering::Relaxed), 0);
    // focus() on a hidden page does not reopen it; open() does.
    handle_a.focus();
    assert!(!stack.pump());
    assert_eq!(stack.visible_keys(), ["main", "b"]);
    handle_a.open();
    assert!(stack.pump());
    assert_eq!(stack.visible_keys(), ["main", "b", "a"]);

    // Programmatic WindowHandle::close() bypasses on_close_request, runs on_close, and drops.
    handle_a.close();
    assert!(stack.pump());
    assert_eq!(stack.visible_keys(), ["main", "b"]);
    assert_eq!(close_req_a.load(Ordering::Relaxed), 0, "WindowHandle::close bypasses on_close_request");
    assert_eq!(close_a.load(Ordering::Relaxed), 1);
    assert!(!stack.has_live_key("a"));

    // Tx::close_window() inside a handler on page B closes B and runs on_close.
    assert!(stack.tap_top("done"));
    assert_eq!(stack.visible_keys(), ["main"]);
    assert_eq!(close_b.load(Ordering::Relaxed), 1);
    assert!(!stack.has_live_key("b"));
    // Stale handle close after drop is a harmless no-op.
    handle_b.close();
    assert!(!stack.pump());
}

#[test]
fn pre_bind_window_handle_close_queued_before_pump_applies_once_bound() {
    clear_thread_opened();
    let closed = Arc::new(AtomicUsize::new(0));
    let main_app = App::new(AppSpec::new("Main", (360.0, 800.0), || (), |_, _| el().w_full().h_full()));
    let (mut stack, _) = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", main_app).into()]);

    let handle = open_window(
        WindowSpec::new("ephemeral", AppSpec::new("E", (360.0, 800.0), Arc::<AtomicUsize>::default, |_, _| el()))
            .state(Arc::clone(&closed))
            .on_close(|c: &mut Arc<AtomicUsize>, _| { c.fetch_add(1, Ordering::Relaxed); }),
    );
    // Called immediately before the host binds the handle.
    handle.close();
    assert!(stack.pump());
    assert_eq!(stack.visible_keys(), ["main"]);
    assert!(!stack.has_live_key("ephemeral"));
    assert_eq!(closed.load(Ordering::Relaxed), 1);
}

#[test]
fn app_window_secondary_retains_state_across_close_and_reopen() {
    clear_thread_opened();
    let close_count = Arc::new(AtomicUsize::new(0));
    let seen_counter = Arc::new(AtomicUsize::new(0));

    #[derive(Default)]
    struct Prefs {
        count: usize,
        closes: Arc<AtomicUsize>,
        seen: Arc<AtomicUsize>,
    }

    let mut main_app = App::new(AppSpec::new("Main", (360.0, 800.0), || (), |_, _| el().w_full().h_full()));
    let (prefs_app, prefs_win) = main_app.window(
        WindowSpec::new(
            "prefs",
            AppSpec::new("Prefs", (360.0, 800.0), Prefs::default, |_, _| el().w_full().h_full()),
        )
        .state(Prefs { count: 0, closes: Arc::clone(&close_count), seen: Arc::clone(&seen_counter) })
        .options({ let mut __o: crate::WindowOptions = Default::default(); __o.visible = false; __o })
        .on_close(|p: &mut Prefs, _| {
            p.closes.fetch_add(1, Ordering::Relaxed);
            p.seen.store(p.count, Ordering::Relaxed);
        }),
    );

    let (mut stack, _) = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", main_app).into()]);
    assert_eq!(stack.visible_keys(), ["main"]);
    assert!(stack.has_live_key("prefs"), "secondary window registered hidden");

    // Open via WindowHandle and update state via AppHandle.
    prefs_win.open();
    prefs_app.update(|p, _| p.count = 42);
    assert!(stack.pump());
    assert_eq!(stack.visible_keys(), ["main", "prefs"]);

    // Back closes it, runs on_close, but retains it because App::window sets keep_running.
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert_eq!(stack.visible_keys(), ["main"]);
    assert!(stack.has_live_key("prefs"));
    assert_eq!(close_count.load(Ordering::Relaxed), 1);
    assert_eq!(seen_counter.load(Ordering::Relaxed), 42);

    // Closing again while already hidden does not double-run on_close.
    prefs_win.close();
    assert!(!stack.pump());
    assert_eq!(close_count.load(Ordering::Relaxed), 1);

    // Reopen via AppHandle preserves state (count is still 42, incremented to 43).
    prefs_app.open();
    prefs_app.update(|p, _| p.count += 1);
    assert!(stack.pump());
    assert_eq!(stack.visible_keys(), ["main", "prefs"]);
    prefs_app.close();
    assert!(stack.pump());
    assert_eq!(close_count.load(Ordering::Relaxed), 2);
    assert_eq!(seen_counter.load(Ordering::Relaxed), 43);
}

#[test]
fn duplicate_open_window_key_is_ignored_and_env_syncs_across_pages() {
    clear_thread_opened();
    let main_app = App::new(AppSpec::new("Main", (360.0, 800.0), || (), |_, _| el().w_full().h_full()));
    let (mut stack, _) = make_stack();
    stack.set_viewport((360.0, 800.0), 3.0);
    stack.set_dark(true);
    stack.set_initial(vec![WindowSpec::from_app("main", main_app).into()]);

    let _h1 = open_window(
        WindowSpec::new("prefs", AppSpec::new("P1", (360.0, 800.0), || (), |_, _| el()))
            .color_scheme(ColorScheme::Light),
    );
    let _h2 = open_window(WindowSpec::new("prefs", AppSpec::new("P2", (360.0, 800.0), || (), |_, _| el())));
    assert!(stack.pump());
    assert_eq!(stack.depth(), 2);
    assert_eq!(stack.top_key(), Some("prefs"));
    // ColorScheme::Light overrides system dark mode.
    assert!(!stack.top_runtime_core().unwrap().env.system_dark);

    // Rotation and inset updates happen while prefs is on top.
    stack.set_viewport((800.0, 360.0), 3.0);
    stack.set_safe_area([0.0, 0.0, 16.0, 32.0]);
    stack.set_keyboard_inset(240.0);
    stack.set_dark(false);

    // Popping prefs syncs the updated viewport, insets, and system dark mode onto Main.
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert_eq!(stack.top_key(), Some("main"));
    let core = stack.top_runtime_core().unwrap();
    assert_eq!(core.viewport, (800.0, 360.0));
    assert_eq!(core.safe_area(), [0.0, 0.0, 16.0, 32.0]);
    assert_eq!(core.keyboard_inset(), 240.0);
    assert!(!core.env.system_dark);
}

#[test]
fn shutdown_runs_on_close_top_to_bottom_and_clears_ready() {
    clear_thread_opened();
    let order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

    let o_main = Arc::clone(&order);
    let main_app = App::new(AppSpec::new("Main", (360.0, 800.0), Arc::<Mutex<Vec<&'static str>>>::default, |_, _| el()))
        .init(move || o_main)
        .on_close(|o: &mut Arc<Mutex<Vec<&'static str>>>, _| o.lock().unwrap().push("main"));

    let (mut stack, _) = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", main_app).into()]);

    let h_a = open_window(
        WindowSpec::new("a", AppSpec::new("A", (360.0, 800.0), Arc::<Mutex<Vec<&'static str>>>::default, |_, _| el()))
            .state(Arc::clone(&order))
            .on_close(|o: &mut Arc<Mutex<Vec<&'static str>>>, _| o.lock().unwrap().push("a")),
    );
    let h_b = open_window(
        WindowSpec::new("b", AppSpec::new("B", (360.0, 800.0), Arc::<Mutex<Vec<&'static str>>>::default, |_, _| el()))
            .state(Arc::clone(&order))
            .on_close(|o: &mut Arc<Mutex<Vec<&'static str>>>, _| o.lock().unwrap().push("b")),
    );
    assert!(stack.pump());
    stack.step_top_frame(0.0);
    assert!(h_b.is_ready());
    let _ = h_a;

    stack.shutdown();
    assert_eq!(stack.depth(), 0);
    assert!(!h_b.is_ready());
    assert_eq!(*order.lock().unwrap(), vec!["b", "a", "main"]);
}

#[test]
fn on_key_escape_handler_returning_true_stays_on_page_while_false_pops() {
    clear_thread_opened();
    struct Panel {
        panel_open: bool,
    }
    let main_app = App::new(AppSpec::new("Main", (360.0, 800.0), || (), |_, _| el().w_full().h_full()));
    let (mut stack, _) = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", main_app).into()]);

    let mut inspector_spec = AppSpec::new("Inspector", (360.0, 800.0), || Panel { panel_open: true }, |_, _| el());
    inspector_spec.on_key = Some(|s: &mut Panel, ev: &KeyEvent, _| {
        if ev.key == Key::Escape && s.panel_open {
            s.panel_open = false;
            return true;
        }
        false
    });
    let _h = open_window(WindowSpec::new("inspector", inspector_spec));
    assert!(stack.pump());
    stack.step_top_frame(0.0);
    assert_eq!(stack.visible_keys(), ["main", "inspector"]);

    // First Back: Escape consumed by on_key to close inner panel -> stays on inspector.
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert_eq!(stack.visible_keys(), ["main", "inspector"]);

    // Second Back: on_key returns false -> Escape unconsumed -> pops inspector.
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    assert_eq!(stack.visible_keys(), ["main"]);

    // Third Back: on root with no handler -> Unhandled (activity goes back).
    stack.send_key_top(KeyEvent { key: Key::Tab, mods: Mods::default() });
    assert_eq!(stack.handle_back(), BackOutcome::Unhandled);
}

#[test]
fn touch_input_routes_only_to_top_page_not_covered_root() {
    clear_thread_opened();
    let root_taps = Arc::new(AtomicUsize::new(0));
    let prefs_taps = Arc::new(AtomicUsize::new(0));

    let main_app = App::new(AppSpec::new(
        "Main",
        (360.0, 800.0),
        Arc::<AtomicUsize>::default,
        |_, _| {
            col().w_full().h_full().child(
                el().key("target")
                    .size(200.0, 200.0)
                    .on_press(|c: &mut Arc<AtomicUsize>| { c.fetch_add(1, Ordering::Relaxed); }),
            )
        },
    ))
    .init({ let c = Arc::clone(&root_taps); move || c });

    let (mut stack, _) = make_stack();
    stack.set_viewport((360.0, 800.0), 3.0);
    stack.set_touch_long_press(Some(0.4));
    stack.set_initial(vec![WindowSpec::from_app("main", main_app).into()]);
    stack.step_top_frame(0.0);

    let _h = open_window(
        WindowSpec::new(
            "prefs",
            AppSpec::new(
                "Prefs",
                (360.0, 800.0),
                Arc::<AtomicUsize>::default,
                |_, _| {
                    col().w_full().h_full().child(
                        el().key("target")
                            .size(200.0, 200.0)
                            .on_press(|c: &mut Arc<AtomicUsize>| { c.fetch_add(1, Ordering::Relaxed); }),
                    )
                },
            ),
        )
        .state(Arc::clone(&prefs_taps)),
    );
    assert!(stack.pump());
    stack.step_top_frame(0.0);

    // Send a touch tap at (50, 50): only the top page receives it.
    stack.touch(1, TouchPhase::Started, 50.0, 50.0, 0.1);
    stack.step_top_frame(1.0 / 60.0);
    stack.touch(1, TouchPhase::Ended, 50.0, 50.0, 0.15);
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(prefs_taps.load(Ordering::Relaxed), 1);
    assert_eq!(root_taps.load(Ordering::Relaxed), 0);

    // Pop prefs, send touch tap at (50, 50): now root receives it.
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    stack.step_top_frame(0.0);
    stack.touch(2, TouchPhase::Started, 50.0, 50.0, 0.2);
    stack.step_top_frame(1.0 / 60.0);
    stack.touch(2, TouchPhase::Ended, 50.0, 50.0, 0.25);
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(root_taps.load(Ordering::Relaxed), 1);
}

#[test]
fn window_options_transparent_propagates_to_runtime_and_page_stack() {
    clear_thread_opened();

    // Default Android page stays opaque.
    let opaque_app = App::new(AppSpec::new("Opaque", (360.0, 800.0), || (), |_, _| el().w_full().h_full()));
    let (mut stack, _) = make_stack();
    stack.set_viewport((360.0, 800.0), 3.0);
    stack.set_initial(vec![WindowSpec::from_app("main", opaque_app).into()]);
    stack.step_top_frame(0.0);
    assert!(!stack.top_transparent(), "Android pages default to opaque");
    let root_core = stack.top_runtime_core().expect("root runtime");
    assert!(!root_core.transparent);
    assert_eq!(root_core.clear_color()[3], 1.0, "opaque Android runtime clears with alpha 1");

    // Pushing a transparent WindowSpec switches top transparency and clears to transparent black.
    let _overlay = open_window(
        WindowSpec::new(
            "overlay",
            AppSpec::new("Overlay", (360.0, 800.0), || (), |_, _| el().w_full().h_full()),
        )
        .options({ let mut __o: crate::WindowOptions = Default::default(); __o.transparent = true; __o }),
    );
    assert!(stack.pump());
    stack.step_top_frame(0.0);
    assert!(stack.top_transparent(), "transparent WindowSpec updates stack top_transparent");
    let overlay_core = stack.top_runtime_core().expect("overlay runtime");
    assert!(overlay_core.transparent);
    assert_eq!(overlay_core.clear_color(), [0.0; 4], "transparent Android page clears to transparent black");

    // Popping the transparent page restores opaque root state.
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    stack.step_top_frame(0.0);
    assert!(!stack.top_transparent());
    let restored_core = stack.top_runtime_core().expect("restored root runtime");
    assert!(!restored_core.transparent);
    assert_eq!(restored_core.clear_color()[3], 1.0);

    // Root App configured with App::window_options(transparent: true) starts transparent immediately.
    let transparent_app = App::new(AppSpec::new("Hud", (360.0, 800.0), || (), |_, _| el().w_full().h_full()))
        .window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.transparent = true; __o });
    let (mut hud_stack, _) = make_stack();
    hud_stack.set_viewport((360.0, 800.0), 3.0);
    hud_stack.set_initial(vec![WindowSpec::from_app("hud", transparent_app).into()]);
    assert!(hud_stack.top_transparent(), "App::window_options(transparent: true) is visible before first frame");
    hud_stack.step_top_frame(0.0);
    let hud_core = hud_stack.top_runtime_core().expect("hud runtime");
    assert!(hud_core.transparent);
    assert_eq!(hud_core.clear_color(), [0.0; 4]);
}

#[test]
fn display_features_sync_to_top_page_and_clear() {
    let (mut stack, _) = make_stack();
    stack.set_viewport((800.0, 700.0), 2.0);
    let app = App::new(AppSpec::new("Fold", (800.0, 700.0), || (), |_, _| el().w_full().h_full()));
    stack.set_initial(vec![WindowSpec::from_app("root", app).into()]);
    let fold = crate::DisplayFeature::fold(
        [400.0, 0.0, 0.0, 700.0],
        crate::DisplayFeatureOrientation::Vertical,
        crate::DisplayFeatureState::HalfOpened,
    );
    stack.set_display_features(vec![fold]);
    stack.step_top_frame(0.0);
    assert_eq!(stack.top_runtime_core().unwrap().display_features(), &[fold]);

    stack.set_display_features(Vec::new());
    stack.step_top_frame(1.0 / 60.0);
    assert!(stack.top_runtime_core().unwrap().display_features().is_empty());
}

fn drive_lifecycle(
    machine: &mut super::machine::State,
    stack: &mut PageStack,
    event: super::machine::Event,
) -> Vec<super::machine::Effect> {
    use super::machine::{Effect, step};
    let effects: Vec<Effect> = step(machine, event).into_iter().collect();
    for effect in &effects {
        match *effect {
            Effect::AttachSurface { viewport, scale } => stack.set_viewport(viewport, scale),
            Effect::SetDark(dark) => stack.set_dark(dark),
            Effect::SetVisible(visible) => stack.set_host_visible(visible),
            Effect::SetActive(active) => stack.set_host_focused(active),
            _ => {}
        }
    }
    effects
}

#[test]
fn lifecycle_reaches_on_focus_el_window_focus_and_on_visibility_once_per_transition() {
    use super::machine::{Effect, Event, State};
    let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    #[derive(Default)]
    struct S {
        log: Arc<Mutex<Vec<String>>>,
        resume_count: u32,
        drawn_count: u32,
    }
    let log_init = Arc::clone(&log);
    let app = App::new(AppSpec::new(
        "Life",
        (360.0, 800.0),
        S::default,
        |s: &S, _| {
            el().w_full()
                .h_full()
                .key(format!("r{}", s.resume_count))
                .on_window_focus(|s: &mut S, focused, _| {
                    s.drawn_count = s.resume_count;
                    s.log.lock().unwrap().push(format!("el:focus({focused})"));
                })
        },
    ))
    .init(move || S { log: log_init, resume_count: 0, drawn_count: 0 })
    .on_focus(|s: &mut S, focused, _| {
        if focused {
            s.resume_count += 1;
        }
        s.log.lock().unwrap().push(format!("app:focus({focused})"));
    })
    .on_visibility(|s: &mut S, visible, _| {
        s.log.lock().unwrap().push(format!("app:vis({visible})"));
    });

    let mut machine = State::default();
    let (mut stack, _) = make_unstarted_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
    assert!(log.lock().unwrap().is_empty(), "onCreate must not fire on_focus before onResume");

    // Cold launch: Started -> Resumed -> SurfaceCreated -> first frame.
    drive_lifecycle(&mut machine, &mut stack, Event::Started);
    assert!(log.lock().unwrap().is_empty(), "onStart alone must not fire on_focus or pre-frame on_visibility");
    drive_lifecycle(&mut machine, &mut stack, Event::Resumed);
    assert_eq!(*log.lock().unwrap(), ["app:focus(true)"]);
    // Duplicate Resumed and SurfaceCreated must never double-fire on_focus(true).
    drive_lifecycle(&mut machine, &mut stack, Event::Resumed);
    let created = drive_lifecycle(
        &mut machine,
        &mut stack,
        Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true },
    );
    assert!(created.contains(&Effect::ScheduleFrame));
    drive_lifecycle(&mut machine, &mut stack, Event::Frame);
    stack.step_top_frame(0.0);
    drive_lifecycle(
        &mut machine,
        &mut stack,
        Event::FrameDone { drew: true, animating: false, wake_after_secs: None, editor: None, ime_restart: false, field_tap: false },
    );
    assert_eq!(*log.lock().unwrap(), ["app:focus(true)", "el:focus(true)"]);
    log.lock().unwrap().clear();

    // Pause -> Resume (transient dialog / split-screen focus): focus toggles, visibility silent, frame woken.
    drive_lifecycle(&mut machine, &mut stack, Event::Paused);
    assert_eq!(*log.lock().unwrap(), ["app:focus(false)"]);
    let resumed = drive_lifecycle(&mut machine, &mut stack, Event::Resumed);
    assert!(resumed.contains(&Effect::ScheduleFrame), "resume must wake a frame for on_focus(true) mutations");
    drive_lifecycle(&mut machine, &mut stack, Event::Frame);
    stack.step_top_frame(1.0 / 60.0);
    drive_lifecycle(
        &mut machine,
        &mut stack,
        Event::FrameDone { drew: true, animating: false, wake_after_secs: None, editor: None, ime_restart: false, field_tap: false },
    );
    assert_eq!(
        *log.lock().unwrap(),
        ["app:focus(false)", "app:focus(true)", "el:focus(false)", "el:focus(true)"],
    );
    log.lock().unwrap().clear();

    // Home round-trip: Pause -> SurfaceDestroyed -> Stop -> Start (split-screen check) -> Resume -> SurfaceCreated.
    drive_lifecycle(&mut machine, &mut stack, Event::Paused);
    drive_lifecycle(&mut machine, &mut stack, Event::SurfaceDestroyed);
    drive_lifecycle(&mut machine, &mut stack, Event::Stopped);
    drive_lifecycle(&mut machine, &mut stack, Event::Stopped);
    assert_eq!(*log.lock().unwrap(), ["app:focus(false)", "app:vis(false)"]);
    log.lock().unwrap().clear();

    drive_lifecycle(&mut machine, &mut stack, Event::Started);
    assert_eq!(*log.lock().unwrap(), ["app:vis(true)"], "split-screen Started shows without focusing");
    drive_lifecycle(&mut machine, &mut stack, Event::Resumed);
    assert_eq!(*log.lock().unwrap(), ["app:vis(true)", "app:focus(true)"]);
    let reattached = drive_lifecycle(
        &mut machine,
        &mut stack,
        Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true },
    );
    assert!(reattached.contains(&Effect::ScheduleFrame));
    assert_eq!(*log.lock().unwrap(), ["app:vis(true)", "app:focus(true)"]);
}

#[test]
fn page_push_and_pop_respect_host_visibility_and_focus_without_notifying_buried_pages() {
    clear_thread_opened();
    let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    #[derive(Default)]
    struct P {
        log: Arc<Mutex<Vec<&'static str>>>,
        f_on: &'static str,
        f_off: &'static str,
        v_on: &'static str,
        v_off: &'static str,
    }

    let make_spec = |key: &'static str,
                     f_on: &'static str,
                     f_off: &'static str,
                     v_on: &'static str,
                     v_off: &'static str,
                     log: Arc<Mutex<Vec<&'static str>>>| {
        let app = App::new(AppSpec::new(key, (360.0, 800.0), P::default, |_, _| el().w_full().h_full()))
            .init(move || P { log, f_on, f_off, v_on, v_off })
            .on_focus(|s: &mut P, on, _| s.log.lock().unwrap().push(if on { s.f_on } else { s.f_off }))
            .on_visibility(|s: &mut P, on, _| s.log.lock().unwrap().push(if on { s.v_on } else { s.v_off }));
        WindowSpec::from_app(key, app)
    };

    // Unstarted stack with root + initially visible secondary: root gets no spurious blur.
    let (mut stack, _) = make_unstarted_stack();
    stack.set_initial(vec![
        make_spec("root", "r:f+", "r:f-", "r:v+", "r:v-", Arc::clone(&log)).into(),
        make_spec("top", "t:f+", "t:f-", "t:v+", "t:v-", Arc::clone(&log)).into(),
    ]);
    assert!(log.lock().unwrap().is_empty());

    // Start + Resume notifies only top page, never buried root.
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack.step_top_frame(0.0);
    assert_eq!(*log.lock().unwrap(), ["t:f+"]);
    log.lock().unwrap().clear();

    // Pause -> Stop -> Start -> Resume while top is above root: buried root stays silent.
    stack.set_host_focused(false);
    stack.set_host_visible(false);
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    assert_eq!(*log.lock().unwrap(), ["t:f-", "t:v-", "t:v+", "t:f+"]);
    log.lock().unwrap().clear();

    // Pop top while resumed -> root becomes visible & focused (commit root once so on_visibility runs later).
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(*log.lock().unwrap(), ["t:f-", "t:v-", "r:f+"]);
    log.lock().unwrap().clear();

    // Pause (split-screen: visible, unfocused), push page A: root hides (no dup blur), A stays unfocused.
    stack.set_host_focused(false);
    let h_a = open_window(make_spec("a", "a:f+", "a:f-", "a:v+", "a:v-", Arc::clone(&log)));
    assert!(stack.pump());
    assert_eq!(*log.lock().unwrap(), ["r:f-", "r:v-"]);
    log.lock().unwrap().clear();

    // Pop A while paused: root becomes visible again without focusing; later resume focuses root once.
    h_a.close();
    assert!(stack.pump());
    assert_eq!(*log.lock().unwrap(), ["r:v+"]);
    stack.set_host_focused(true);
    assert_eq!(*log.lock().unwrap(), ["r:v+", "r:f+"]);
    log.lock().unwrap().clear();

    // Pause + Stop, push & pop page B while stopped: neither visibility nor focus fires until Start/Resume.
    stack.set_host_focused(false);
    stack.set_host_visible(false);
    log.lock().unwrap().clear();
    let h_b = open_window(make_spec("b", "b:f+", "b:f-", "b:v+", "b:v-", Arc::clone(&log)));
    assert!(stack.pump());
    h_b.close();
    assert!(stack.pump());
    assert!(log.lock().unwrap().is_empty());
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    assert_eq!(*log.lock().unwrap(), ["r:v+", "r:f+"]);
}

#[test]
fn accent_and_reduced_transparency_sync_into_top_page_runtime() {
    clear_thread_opened();
    let default_env = super::page::StackEnv::default();
    assert_eq!(default_env.accent, crate::SystemAccent::DEFAULT);
    assert!(!default_env.reduced_transparency);

    let app = App::new(AppSpec::new("Main", (360.0, 800.0), || (), |_, _| el().w_full().h_full()));
    let (mut stack, _) = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
    assert_eq!(stack.top_runtime_core().unwrap().system_accent(), crate::SystemAccent::DEFAULT);
    assert!(!stack.top_runtime_core().unwrap().host.system_reduced_transparency());

    let custom = crate::platform::accent::android_accent_from_argb(
        Some(0xff1a_73e8),
        Some(0x661a_73e8),
    );
    stack.set_accent(custom);
    stack.set_reduced_transparency(true);
    let core = stack.top_runtime_core().unwrap();
    assert_eq!(core.system_accent(), custom);
    assert!(core.host.system_reduced_transparency());
}

#[test]
fn touch_controls_defaults_true_and_syncs_tv_mode_without_stomping_touch() {
    clear_thread_opened();
    assert!(super::page::StackEnv::default().touch_controls);
    let app = App::new(AppSpec::new("TV", (960.0, 540.0), || (), |_, _| el().w_full().h_full()));
    let (mut stack, _) = make_stack();
    stack.set_touch_controls(false);
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
    assert!(!stack.top_runtime_core().unwrap().touch_controls());

    // Actual touch event flips modality dynamically; unrelated dark-mode sync preserves it.
    stack.touch(1, TouchPhase::Started, 20.0, 20.0, 0.0);
    assert!(stack.top_runtime_core().unwrap().touch_controls());
    stack.set_dark(false);
    assert!(stack.top_runtime_core().unwrap().touch_controls());
}
