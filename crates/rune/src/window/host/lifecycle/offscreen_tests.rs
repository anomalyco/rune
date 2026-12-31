use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::offscreen_work;
use crate::window::host::WindowApp;
use crate::window::host::app::TypedWindowApp;
use crate::window::host::lifecycle::{ShellCloseAction, take_shell_action};
use crate::{
    App, AppSpec, Compositor, Env, FileDialogOptions, Frame, Key, KeyEvent, MessageDialog,
    MessageResult, Mods, OffscreenUpdate, PopupItem, PopupMenu, PrintJob, PrintOutcome, Runtime,
    el,
};

#[test]
fn compositor_offscreen_defaults_are_no_ops() {
    struct DefaultComp;
    impl Compositor<()> for DefaultComp {
        fn render(&mut self, _: &mut Frame<'_, ()>) {
            panic!("unexpected surface draw");
        }
    }

    let spec = AppSpec::new("DefaultComp", (200.0, 100.0), || (), |_, _| el());
    let mut app = TypedWindowApp::from_app(App::new(spec).compositor(DefaultComp), Arc::new(|| {}));
    assert!(!app.compositor_offscreen_pending());
    assert_eq!(app.compositor_offscreen_wake(None), None);
    app.compositor_offscreen_wake_finished();

    assert_eq!(
        OffscreenUpdate::default(),
        OffscreenUpdate { redraw: false, used_window_renderer: false }
    );
}

#[test]
fn offscreen_work_short_circuits_without_compositor() {
    let spec = AppSpec::new("NoComp", (200.0, 100.0), || (), |_, _| el());
    let mut app = TypedWindowApp::from_app(App::new(spec), Arc::new(|| {}));
    let mut clipboard = crate::clipboard::Client::default();
    assert!(!app.compositor_offscreen_pending());
    assert_eq!(offscreen_work(&mut app, &mut clipboard, None), None);
    assert!(!crate::compose::offscreen_dialogs_suppressed());
}

#[test]
fn offscreen_key_effects_flush_and_wake_finished_sees_settled_state() {
    let finished_saw_state = Arc::new(AtomicBool::new(false));
    let finished_flag = Arc::clone(&finished_saw_state);

    struct OffscreenCopy {
        pending: bool,
        finished_flag: Arc<AtomicBool>,
    }
    impl Compositor<bool> for OffscreenCopy {
        fn render(&mut self, _: &mut Frame<'_, bool>) {
            panic!("unexpected surface draw");
        }
        fn offscreen_work_pending(&self) -> bool {
            self.pending
        }
        fn offscreen_wake(
            &mut self,
            rt: &mut Runtime<bool>,
            _: Option<(&crate::render::Gpu, &mut crate::render::Renderer)>,
        ) -> Option<OffscreenUpdate> {
            assert!(crate::compose::offscreen_dialogs_suppressed());
            rt.frame(0.0);
            self.pending = false;
            Some(OffscreenUpdate { redraw: false, used_window_renderer: true })
        }
        fn offscreen_wake_finished(&mut self, rt: &Runtime<bool>) {
            assert!(!crate::compose::offscreen_dialogs_suppressed());
            self.finished_flag.store(rt.state, Ordering::SeqCst);
        }
    }

    let mut spec = AppSpec::new("Offscreen copy", (300.0, 100.0), || false, |_, _| el());
    spec.on_key = Some(|copied: &mut bool, _, tx| {
        *copied = true;
        tx.copy("offscreen copy");
        true
    });
    let comp = OffscreenCopy { pending: true, finished_flag };
    let mut app = TypedWindowApp::from_app(App::new(spec).compositor(comp), Arc::new(|| {}));
    let memory = crate::clipboard::memory();
    let mut clipboard = crate::clipboard::Client::default();
    clipboard.use_memory(&memory);
    assert!(app.compositor_offscreen_pending());
    app.rt_mut().key(KeyEvent { key: Key::Text("c".into()), mods: Mods::default() });
    let result = offscreen_work(&mut app, &mut clipboard, None).unwrap();
    assert_eq!(result, OffscreenUpdate { redraw: false, used_window_renderer: true });
    assert!(!app.compositor_offscreen_pending());
    assert_eq!(memory.text().as_deref().map(String::as_str), Some("offscreen copy"));
    assert!(!finished_saw_state.load(Ordering::SeqCst));
    app.compositor_offscreen_wake_finished();
    assert!(finished_saw_state.load(Ordering::SeqCst));
}

#[test]
fn offscreen_guards_are_reentrant_and_unwind_safe() {
    assert!(!crate::compose::offscreen_dialogs_suppressed());
    assert!(!crate::compose::offscreen_refusal_keys_suppressed());
    {
        let _outer = crate::compose::suppress_offscreen_dialogs();
        assert!(crate::compose::offscreen_dialogs_suppressed());
        let panicked = std::panic::catch_unwind(|| {
            let _inner = crate::compose::suppress_offscreen_dialogs();
            let _keys = crate::compose::suppress_offscreen_refusal_keys();
            assert!(crate::compose::offscreen_dialogs_suppressed());
            assert!(crate::compose::offscreen_refusal_keys_suppressed());
            panic!("guard unwind test");
        });
        assert!(panicked.is_err());
        assert!(crate::compose::offscreen_dialogs_suppressed());
        assert!(!crate::compose::offscreen_refusal_keys_suppressed());
    }
    assert!(!crate::compose::offscreen_dialogs_suppressed());
}

#[test]
fn offscreen_popup_refusal_preserves_real_pending_and_showing_popups() {
    type Events = Vec<&'static str>;
    let mut rt = Runtime::new(
        Events::new(),
        |_, _| el().key("anchor").size(40.0, 20.0),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. A real anchored popup waiting for layout survives offscreen refusal while a synthetic
    // popup queued behind it (and a chained synthetic popup from its callback) are refused.
    rt.update(|_, tx| {
        tx.popup_menu(
            PopupMenu::new().item(PopupItem::new("r", "Real")),
            "anchor",
            |ev: &mut Events, picked, _| {
                ev.push(if picked.is_some() { "real-picked" } else { "real-cancelled" });
            },
        );
    });
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| {
            tx.popup_menu(
                PopupMenu::new().item(PopupItem::new("s", "Synth")),
                (10.0, 10.0),
                |ev: &mut Events, picked, tx| {
                    assert!(picked.is_none());
                    ev.push("synth-1-refused");
                    tx.popup_menu(
                        PopupMenu::new().item(PopupItem::new("c", "Chain")),
                        (10.0, 10.0),
                        |ev: &mut Events, picked, _| {
                            assert!(picked.is_none());
                            ev.push("synth-2-refused");
                        },
                    );
                },
            );
        });
    }
    assert!(rt.refuse_offscreen_dialogs());
    assert_eq!(rt.state, ["synth-1-refused", "synth-2-refused"]);
    assert_eq!(
        rt.core().popup_menu().and_then(|m| m.find("r")).map(|i| i.title.as_str()),
        Some("Real")
    );

    // 2. A real popup already showing stays open while a synthetic popup queued behind it is
    // removed and refused so it cannot open once the real popup closes.
    assert!(rt.core_mut().take_popup().is_some());
    assert_eq!(rt.core().popup_json().unwrap()["open"], true);
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| {
            tx.popup_menu(
                PopupMenu::new().item(PopupItem::new("b", "Behind")),
                (20.0, 20.0),
                |ev: &mut Events, picked, _| {
                    assert!(picked.is_none());
                    ev.push("synth-behind-refused");
                },
            );
        });
    }
    assert_eq!(rt.core().popup_json().unwrap()["queued"], 1);
    assert!(rt.refuse_offscreen_dialogs());
    assert_eq!(rt.core().popup_json().unwrap()["queued"], 0);
    assert_eq!(rt.core().popup_json().unwrap()["open"], true);
    assert_eq!(rt.state.last().copied(), Some("synth-behind-refused"));
}

#[test]
fn offscreen_file_dialog_refusal_catches_chained_dialogs_and_keeps_showing_owner() {
    type Events = Vec<&'static str>;
    let mut rt = Runtime::new(Events::new(), |_, _| el(), (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. A waiting file dialog whose error callback queues a second file dialog refuses both now.
    rt.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |ev: &mut Events, res, tx| {
            assert!(res.is_err());
            ev.push("fd-1-err");
            tx.open_file(FileDialogOptions::default(), |ev: &mut Events, res, _| {
                assert!(res.is_err());
                ev.push("fd-2-err");
            });
        });
    });
    assert!(rt.refuse_offscreen_dialogs());
    assert_eq!(rt.state, ["fd-1-err", "fd-2-err"]);
    assert!(rt.core_mut().take_file_dialog().is_none());

    // 2. An already-showing user file dialog keeps its owner.
    rt.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |ev: &mut Events, _, _| {
            ev.push("live-answered");
        });
    });
    assert!(rt.core_mut().take_file_dialog().is_some());
    assert!(!rt.refuse_offscreen_dialogs());
    assert_eq!(rt.state, ["fd-1-err", "fd-2-err"]);
}

#[test]
fn offscreen_guard_suppresses_links_paths_message_dialogs_print_and_window_menu() {
    type Flags = (bool, bool);
    let mut rt = Runtime::new((false, false), |_, _| el(), (200.0, 100.0), Env::new(true, 1.0));
    rt.core_mut().host.open_urls_natively = true;
    rt.core_mut().host.defer_open_urls = true;
    rt.frame(0.0);

    assert!(!crate::compose::offscreen_dialogs_suppressed());
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        assert!(crate::compose::offscreen_dialogs_suppressed());
        assert_eq!(MessageDialog::new("Title").try_show(), MessageResult::Unsupported);
        assert_eq!(
            PrintJob::pdf(b"%PDF-1.4\n%%EOF\n".to_vec()).print().unwrap(),
            PrintOutcome::Unsupported
        );
        rt.update(|_, tx| {
            tx.open_path("relative/example.txt").unwrap();
            tx.reveal_path("relative/example.txt").unwrap();
            tx.open_url_then("https://example.com", |flags: &mut Flags, res, tx| {
                flags.0 = res.is_err();
                tx.open_file(FileDialogOptions::default(), |flags: &mut Flags, fd_res, _| {
                    flags.1 = fd_res.is_err();
                });
            })
            .unwrap();
        });
        assert!(rt.take_path_requests().is_empty());
        // Refused immediately instead of remaining in deferred Wayland queue.
        assert!(rt.core_mut().host.take_pending_open_urls().is_empty());
        assert!(rt.core_mut().host.take_pending_open_paths().is_empty());
        assert!(rt.refuse_offscreen_dialogs());

        // Callback-less open_url still reports refusal from refuse_offscreen_dialogs().
        rt.update(|_, tx| {
            tx.open_url("https://example.com/no-cb").unwrap();
        });
        assert!(rt.refuse_offscreen_dialogs());
        assert!(!rt.refuse_offscreen_dialogs());
    }
    assert!(!crate::compose::offscreen_dialogs_suppressed());
    assert_eq!(rt.state, (true, true));
    assert!(rt.core_mut().take_file_dialog().is_none());

    // A system window menu triggered during an offscreen turn is dropped by refuse_offscreen_dialogs().
    let mut drag_rt = Runtime::new(
        (),
        |_, _| el().window_drag().size(200.0, 40.0),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    drag_rt.set_window_menu_trigger(crate::runtime::WindowMenuTrigger::OnPress);
    drag_rt.frame(0.0);
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        drag_rt.secondary_down(20.0, 20.0);
        drag_rt.frame(0.0);
        assert!(drag_rt.refuse_offscreen_dialogs());
    }
    assert_eq!(drag_rt.take_window_menu(), None);
}

#[test]
fn offscreen_concurrent_and_busy_file_dialogs_never_escape_to_ordinary_frames() {
    type Events = Vec<&'static str>;
    let mut rt = Runtime::new(Events::new(), |_, _| el(), (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Two pickers requested in one offscreen transaction both refuse synchronously under guard.
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| {
            tx.open_file(FileDialogOptions::default(), |ev: &mut Events, res, _| {
                assert!(res.is_err());
                ev.push("first");
            });
            tx.open_file(FileDialogOptions::default(), |ev: &mut Events, res, _| {
                assert!(res.is_err());
                ev.push("second");
            });
        });
        assert!(rt.refuse_offscreen_dialogs());
    }
    assert_eq!(rt.state, ["first", "second"]);

    // 2. While a real picker is already showing, an offscreen picker still refuses synchronously
    // instead of queueing a busy Action::FileDialog for a later ordinary frame.
    rt.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |ev: &mut Events, _, _| {
            ev.push("real-live");
        });
    });
    assert!(rt.core_mut().take_file_dialog().is_some());
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| {
            tx.open_file(FileDialogOptions::default(), |ev: &mut Events, res, _| {
                assert!(res.is_err());
                ev.push("offscreen-while-busy");
            });
        });
        assert!(rt.refuse_offscreen_dialogs());
    }
    assert_eq!(rt.state, ["first", "second", "offscreen-while-busy"]);
    rt.frame(0.0);
    assert_eq!(rt.state, ["first", "second", "offscreen-while-busy"]);
}

#[test]
fn offscreen_alternating_cycle_drops_remaining_synthetic_requests_at_bound() {
    fn queue_popup(tx: &mut crate::Tx) {
        tx.popup_menu(
            PopupMenu::new().item(PopupItem::new("p", "P")),
            (10.0, 10.0),
            |_: &mut (), _, tx| {
                tx.open_url_then("https://example.com", |_: &mut (), _, tx| {
                    queue_popup(tx);
                })
                .unwrap();
            },
        );
    }

    let mut rt = Runtime::new((), |_, _| el(), (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| queue_popup(tx));
        assert!(rt.refuse_offscreen_dialogs());
    }
    assert!(rt.core().popup_menu().is_none());
    assert!(rt.core_mut().take_popup().is_none());
}

#[test]
fn offscreen_popup_never_supersedes_or_opens_in_window_fallback_popup() {
    #[derive(Default)]
    struct State {
        opened: usize,
        real_dismissed: bool,
        synth_dismissed: bool,
    }
    let spec = AppSpec::new(
        "Fallback",
        (200.0, 100.0),
        State::default,
        |_, _| el().key("a").size(40.0, 20.0),
    );
    let mut rt = App::new(spec)
        .on_popup_menu(|s: &mut State, _, _| {
            s.opened += 1;
        })
        .headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt.core_mut().host.force_popup_menu_fallback = true;
    rt.frame(0.0);

    // 1. Guarded frame never promotes a synthetic popup to Showing via fallback.
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| {
            tx.popup_menu(
                PopupMenu::new().item(PopupItem::new("s", "Synth")),
                (10.0, 10.0),
                |s: &mut State, picked, _| {
                    assert!(picked.is_none());
                    s.synth_dismissed = true;
                },
            );
        });
        rt.frame(0.0);
        assert_eq!(rt.state.opened, 0, "synthetic popup must not open fallback during guarded frame");
        assert!(rt.refuse_offscreen_dialogs());
    }
    assert!(rt.state.synth_dismissed);
    assert!(rt.core().popup_menu().is_none());

    // 2. An already-open real fallback popup is not superseded by an offscreen popup.
    rt.update(|_, tx| {
        tx.popup_menu(
            PopupMenu::new().item(PopupItem::new("r", "Real")),
            "a",
            |s: &mut State, _, _| {
                s.real_dismissed = true;
            },
        );
    });
    rt.frame(0.0);
    assert_eq!(rt.state.opened, 1);
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| {
            tx.popup_menu(
                PopupMenu::new().item(PopupItem::new("s2", "Synth2")),
                (10.0, 10.0),
                |_: &mut State, _, _| {},
            );
        });
        rt.frame(0.0);
        assert!(rt.refuse_offscreen_dialogs());
    }
    assert!(!rt.state.real_dismissed, "real open fallback popup must not be superseded");
    assert_eq!(rt.state.opened, 1);
}

#[test]
fn offscreen_refusal_preserves_genuine_deferred_wayland_links_and_honors_panic_recovery() {
    let spec = AppSpec::new("Panic", (200.0, 100.0), || false, |_, _| el());
    let mut rt = App::new(spec)
        .recover_panics(true)
        .on_panic(|seen: &mut bool, _, _| *seen = true)
        .headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt.core_mut().host.open_urls_natively = true;
    rt.core_mut().host.defer_open_urls = true;
    rt.frame(0.0);

    // Genuine deferred Wayland link queued before the offscreen turn stays in pending_open_urls.
    rt.update(|_, tx| {
        tx.open_url("https://real.example").unwrap();
    });
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| {
            tx.open_file(FileDialogOptions::default(), |_: &mut bool, _, _| {
                panic!("offscreen callback boom");
            });
        });
        assert!(rt.refuse_offscreen_dialogs());
    }
    assert!(rt.state, "panicking offscreen refusal callback must enter app panic recovery");
    let kept = rt.core_mut().host.take_pending_open_urls();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].url, "https://real.example");
}

#[test]
fn offscreen_host_refusal_keeps_unshown_real_picker_and_drops_refusal_send_key() {
    #[derive(Default)]
    struct State {
        key_fired: bool,
        offscreen_refused: bool,
        real_answered: bool,
    }
    let mut spec = AppSpec::new("SendKey", (200.0, 100.0), State::default, |_, _| el());
    spec.on_key = Some(|s: &mut State, _, _| {
        s.key_fired = true;
        true
    });
    let mut rt = App::new(spec).headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Genuine unshown picker (e.g., launcher waiting for reveal) is queued outside the guard.
    rt.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |s: &mut State, _, _| {
            s.real_answered = true;
        });
    });

    // 2. An offscreen picker whose refusal callback calls tx.send_key refuses without disturbing
    // the genuine waiting picker or leaking the synthetic key onto the next ordinary frame.
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| {
            tx.open_file(FileDialogOptions::default(), |s: &mut State, res, tx| {
                assert!(res.is_err());
                s.offscreen_refused = true;
                tx.send_key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
            });
        });
        let (core, mut app) = rt.split_mut();
        assert!(core.refuse_offscreen_requests(&mut app, false));
    }
    assert!(rt.state.offscreen_refused);
    assert!(!rt.state.real_answered, "host offscreen refusal must preserve genuine unshown picker");
    rt.frame(0.0);
    assert!(!rt.state.key_fired, "refusal callback send_key must not escape to a later ordinary frame");
    assert!(rt.core_mut().take_file_dialog().is_some(), "genuine waiting picker remains ready to show");
}

#[test]
fn offscreen_nested_element_at_send_key_and_shared_callback_budget_are_bounded() {
    #[derive(Default)]
    struct State {
        key_fired: bool,
        callbacks: usize,
    }
    let mut spec = AppSpec::new(
        "NestedBudget",
        (200.0, 100.0),
        State::default,
        |_, _| el().key("box").size(80.0, 40.0),
    );
    spec.on_key = Some(|s: &mut State, _, _| {
        s.key_fired = true;
        true
    });
    let mut rt = App::new(spec).headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Nested Tx::element_at -> Tx::send_key from inside a refusal callback is dropped.
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| {
            tx.open_file(FileDialogOptions::default(), |_: &mut State, _, tx| {
                tx.element_at(10.0, 10.0, |_: &mut State, _, tx| {
                    tx.send_key(KeyEvent { key: Key::Text("z".into()), mods: Mods::default() });
                });
            });
        });
        assert!(rt.refuse_offscreen_dialogs());
    }
    rt.frame(0.0);
    assert!(!rt.state.key_fired, "nested element_at send_key during refusal must not escape");

    // 2. Shared 64-callback budget caps alternating popup <-> open_url chains and leaves no leftovers.
    fn alternating(tx: &mut crate::Tx) {
        tx.popup_menu(
            PopupMenu::new().item(PopupItem::new("p", "P")),
            (10.0, 10.0),
            |s: &mut State, _, tx| {
                s.callbacks += 1;
                tx.open_url_then("https://example.com", |s: &mut State, _, tx| {
                    s.callbacks += 1;
                    alternating(tx);
                })
                .unwrap();
            },
        );
    }
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| alternating(tx));
        assert!(rt.refuse_offscreen_dialogs());
    }
    assert_eq!(rt.state.callbacks, 64);
    assert!(rt.core().popup_menu().is_none());
    assert!(rt.core_mut().host.take_offscreen_url_refusals().is_empty());

    // 3. Same-type URL chain past 64 drops callback 65+ cleanly without short-circuiting cleanup.
    rt.state.callbacks = 0;
    fn url_chain(tx: &mut crate::Tx) {
        tx.open_url_then("https://example.com", |s: &mut State, _, tx| {
            s.callbacks += 1;
            url_chain(tx);
        })
        .unwrap();
    }
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| url_chain(tx));
        assert!(rt.refuse_offscreen_dialogs());
    }
    assert_eq!(rt.state.callbacks, 64);
    assert!(rt.core_mut().host.take_offscreen_url_refusals().is_empty());
    assert!(!rt.core_mut().host.take_offscreen_urls_refused());
}

#[test]
fn offscreen_on_panic_drops_send_key_and_cancel_popups_recovers_offscreen_teardown_panics() {
    #[derive(Default)]
    struct State {
        panics: usize,
        second_teardown_called: bool,
        key_fired: bool,
    }
    let mut spec = AppSpec::new("TeardownPanic", (200.0, 100.0), State::default, |_, _| el());
    spec.on_key = Some(|s: &mut State, _, _| {
        s.key_fired = true;
        true
    });
    let mut rt = App::new(spec)
        .recover_panics(true)
        .on_panic(|s: &mut State, _, tx| {
            s.panics += 1;
            tx.recover_panic();
            tx.send_key(KeyEvent { key: Key::Text("k".into()), mods: Mods::default() });
        })
        .headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. on_panic triggered during offscreen refusal cannot smuggle send_key onto a later frame.
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| {
            tx.open_file(FileDialogOptions::default(), |_: &mut State, _, _| {
                panic!("refusal panic");
            });
        });
        assert!(rt.refuse_offscreen_dialogs());
    }
    assert_eq!(rt.state.panics, 1);
    rt.frame(0.0);
    assert!(!rt.state.key_fired, "send_key from on_panic during offscreen refusal must be dropped");

    // 2. Cancelling a genuine popup during offscreen teardown that queues two offscreen popups
    // (one panicking, one normal) recovers the panic and still delivers None to the second popup.
    rt.update(|_, tx| {
        tx.popup_menu(
            PopupMenu::new().item(PopupItem::new("g", "Genuine")),
            (10.0, 10.0),
            |_: &mut State, _, tx| {
                tx.popup_menu(
                    PopupMenu::new().item(PopupItem::new("o1", "Offscreen1")),
                    (10.0, 10.0),
                    |_: &mut State, _, _| {
                        panic!("teardown offscreen popup panic");
                    },
                );
                tx.popup_menu(
                    PopupMenu::new().item(PopupItem::new("o2", "Offscreen2")),
                    (10.0, 10.0),
                    |s: &mut State, picked, _| {
                        assert!(picked.is_none());
                        s.second_teardown_called = true;
                    },
                );
            },
        );
    });
    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        let (core, mut app) = rt.split_mut();
        core.cancel_popups(&mut app);
    }
    assert_eq!(rt.state.panics, 2);
    assert!(rt.state.second_teardown_called, "second offscreen teardown popup must still receive None");
    assert!(!crate::compose::offscreen_refusal_keys_suppressed());
}

#[test]
fn offscreen_refusals_drain_before_close_and_quit_actions() {
    #[derive(Default)]
    struct State {
        events: Vec<&'static str>,
        panics: usize,
    }
    let spec = AppSpec::new("OrderBeforeClose", (200.0, 100.0), State::default, |_, _| el());
    let mut rt = App::new(spec)
        .recover_panics(true)
        .on_panic(|s: &mut State, _, tx| {
            s.panics += 1;
            s.events.push("panic-recovered");
            tx.recover_panic();
        })
        .headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    {
        let _guard = crate::compose::suppress_offscreen_dialogs();
        rt.update(|_, tx| {
            tx.popup_menu(
                PopupMenu::new().item(PopupItem::new("p", "P")),
                (10.0, 10.0),
                |s: &mut State, picked, _| {
                    assert!(picked.is_none());
                    s.events.push("popup-refused");
                    panic!("popup refusal panic before quit");
                },
            );
            tx.open_file(FileDialogOptions::default(), |s: &mut State, res, _| {
                assert!(res.is_err());
                s.events.push("file-dialog-refused");
            });
            tx.open_url_then("https://example.com", |s: &mut State, res, _| {
                assert!(res.is_err());
                s.events.push("url-refused");
            })
            .unwrap();
            tx.quit();
        });
        // Mirrors Host::shell_with_native_dialogs(false): refuse before taking close/quit action.
        let (core, mut app) = rt.split_mut();
        assert!(core.refuse_offscreen_requests(&mut app, false));
        assert_eq!(take_shell_action(core), ShellCloseAction::Quit(crate::quit::After::Exit));
    }
    assert_eq!(rt.state.panics, 1);
    assert_eq!(
        rt.state.events,
        ["popup-refused", "panic-recovered", "file-dialog-refused", "url-refused"]
    );
}
