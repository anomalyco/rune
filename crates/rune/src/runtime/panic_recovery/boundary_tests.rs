use crate::{App, AppSpec, Env, PanicReport, Runtime, Tx, col, el, panic_boundary, text};

fn has_key<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.core()
        .tree
        .nodes
        .iter()
        .any(|n| n.key.as_deref() == Some(key) && !rt.core().is_exiting(n.id))
}

#[test]
fn non_panicking_boundary_passes_through_preserves_keys_and_keeps_size_budgets() {
    assert!(std::mem::size_of::<Tx>() <= 400);
    assert!(std::mem::size_of::<PanicReport>() <= 32);
    assert!(std::mem::size_of::<super::PanicRecovery>() <= 40);

    struct State {
        builds: std::cell::Cell<u32>,
        fallbacks: std::cell::Cell<u32>,
    }
    let spec = AppSpec::new(
        "boundary-ok",
        (320.0, 200.0),
        || State {
            builds: std::cell::Cell::new(0),
            fallbacks: std::cell::Cell::new(0),
        },
        |s: &State, _| {
            col()
                .key("root")
                .child(panic_boundary(
                    "auto-keyed",
                    1u32,
                    || {
                        s.builds.set(s.builds.get() + 1);
                        text("hello")
                    },
                    |_| {
                        s.fallbacks.set(s.fallbacks.get() + 1);
                        text("fallback")
                    },
                ))
                .child(panic_boundary(
                    "outer-key",
                    1u32,
                    || el().key("explicit-child"),
                    |_| el().key("explicit-fb"),
                ))
        },
    );
    let mut rt = App::new(spec).headless_runtime((320.0, 200.0), Env::default());
    rt.frame(0.0);

    assert_eq!(rt.state.builds.get(), 1);
    assert_eq!(rt.state.fallbacks.get(), 0);
    assert!(rt.panic_report().is_none());
    assert!(has_key(&rt, "auto-keyed"));
    assert!(has_key(&rt, "explicit-child"));
    assert!(!has_key(&rt, "explicit-fb"));

    // Recovering a key that has never panicked is a no-op and does not dirty a clean runtime.
    assert!(!rt.core().commit.dirty);
    rt.recover_panic_at("nonexistent");
    rt.recover_panic_at("");
    assert!(!rt.core().commit.dirty);
    assert!(!rt.frame(0.016));
    assert_eq!(rt.state.builds.get(), 1);
}

#[cfg(panic = "unwind")]
mod unwind {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::has_key;
    use crate::{
        App, AppSpec, Cx, El, Env, PanicPhase, Provided, Runtime, Tracked, Tx, col, el, memo,
        panic_boundary, provided, region, text,
    };

    fn text_of<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<String> {
        rt.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .and_then(|n| n.text().map(|t| t.content.to_string()))
    }

    fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("expected element {key:?} in tree"));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
    }

    fn memo_stack_depths() -> (usize, usize, usize, usize) {
        crate::memo::SCOPES.with_borrow(|scopes| {
            scopes.last().map_or((0, 0, 0, 0), |s| {
                (
                    s.path.len(),
                    s.nested.len(),
                    s.reads.len(),
                    s.nested.last().map_or(0, Vec::len),
                )
            })
        })
    }

    #[test]
    fn panicking_child_renders_fallback_while_sibling_keeps_rendering_and_reports_context() {
        let before_hook_attempts =
            crate::runtime::panic_recovery::hook_install_attempts_on_this_thread();

        struct State {
            builds: Cell<u32>,
            saw_recovery_scope: Cell<bool>,
            notified: Vec<(PanicPhase, String, Option<String>, Option<String>, u32, bool)>,
        }

        let spec = AppSpec::new(
            "boundary-isolate",
            (400.0, 240.0),
            || State {
                builds: Cell::new(0),
                saw_recovery_scope: Cell::new(false),
                notified: Vec::new(),
            },
            |s: &State, _| {
                col()
                    .key("root")
                    .child(text("before").key("sibling-before"))
                    .child(panic_boundary(
                        "broken-card",
                        0u32,
                        || {
                            s.builds.set(s.builds.get() + 1);
                            s.saw_recovery_scope
                                .set(crate::runtime::panic_recovery::in_recovery_scope());
                            panic!("card view boom");
                        },
                        |report| text(report.details()).key("card-fallback"),
                    ))
                    .child(text("after").key("sibling-after"))
            },
        );
        let mut rt = App::new(spec)
            .on_panic(|s, report, _| {
                s.notified.push((
                    report.phase(),
                    report.message().to_owned(),
                    report.context().map(str::to_owned),
                    report.location().map(str::to_owned),
                    report.count(),
                    report.is_repeat(),
                ));
            })
            .headless_runtime((400.0, 240.0), Env::default());
        rt.set_window_key(Some("workspace"));
        rt.frame(0.0);

        assert!(rt.panic_report().is_none(), "window must stay healthy when boundary catches");
        assert!(rt.state.saw_recovery_scope.get());
        assert!(!crate::runtime::panic_recovery::in_recovery_scope());
        assert!(has_key(&rt, "sibling-before"));
        assert!(has_key(&rt, "sibling-after"));
        assert!(has_key(&rt, "card-fallback"));
        assert_eq!(
            text_of(&rt, "card-fallback").as_deref(),
            Some("[view] card view boom (window=workspace, element=broken-card)")
        );
        assert_eq!(rt.state.builds.get(), 1);
        assert_eq!(rt.state.notified.len(), 1);
        assert_eq!(
            rt.state.notified[0],
            (
                PanicPhase::View,
                "card view boom".into(),
                Some("window=workspace, element=broken-card".into()),
                None,
                1,
                false,
            )
        );
        assert_eq!(
            crate::runtime::panic_recovery::hook_install_attempts_on_this_thread(),
            before_hook_attempts,
            "panic_boundary without capture_panic_location must not install std::panic::set_hook"
        );

        // Subsequent rebuilds keep the boundary latched without re-running `build` or `on_panic`.
        rt.invalidate();
        rt.frame(0.016);
        assert_eq!(rt.state.builds.get(), 1);
        assert_eq!(rt.state.notified.len(), 1);
        assert!(has_key(&rt, "card-fallback"));

        // Standalone invocation outside a runtime also catches and tags `element=<key>`.
        let direct = panic_boundary(
            "standalone",
            (),
            || -> El { panic!("direct boom") },
            |r| {
                assert_eq!(r.phase(), PanicPhase::View);
                assert_eq!(r.message(), "direct boom");
                assert_eq!(r.context(), Some("element=standalone"));
                assert_eq!(r.location(), None);
                el().key("direct-fb")
            },
        );
        assert_eq!(direct.key.as_deref(), Some("direct-fb"));
    }

    #[test]
    fn recover_panic_at_via_tx_runtime_and_reset_key_change() {
        struct State {
            broken: bool,
            reset_key: u32,
            builds: Cell<u32>,
        }
        // Intentionally omit `.recover_panics(true)` to confirm explicit boundaries catch on
        // their own without window-level panic recovery enabled.
        let spec = AppSpec::new(
            "boundary-recover",
            (400.0, 240.0),
            || State {
                broken: true,
                reset_key: 0,
                builds: Cell::new(0),
            },
            |s: &State, _| {
                col().key("root").child(panic_boundary(
                    "card",
                    s.reset_key,
                    || {
                        s.builds.set(s.builds.get() + 1);
                        if s.broken {
                            panic!("card failed");
                        }
                        text("recovered").key("card-ok")
                    },
                    |_| {
                        el().key("retry-btn")
                            .size(100.0, 40.0)
                            .on_press(|_: &mut State, tx: &mut Tx| tx.recover_panic_at("card"))
                            .child(text("Retry"))
                    },
                ))
            },
        );
        let mut rt = App::new(spec).headless_runtime((400.0, 240.0), Env::default());
        rt.frame(0.0);
        assert!(has_key(&rt, "retry-btn"));
        assert_eq!(rt.state.builds.get(), 1);

        // 1. Recover via `Tx::recover_panic_at` from a fallback button handler.
        rt.state.broken = false;
        click_key(&mut rt, "retry-btn");
        assert!(has_key(&rt, "card-ok"));
        assert!(!has_key(&rt, "retry-btn"));
        assert_eq!(rt.state.builds.get(), 2);

        // 2. Trip again and recover via `Runtime::recover_panic_at`.
        rt.update(|s, _| s.broken = true);
        rt.frame(0.016);
        assert!(has_key(&rt, "retry-btn"));
        rt.state.broken = false;
        rt.recover_panic_at("card");
        rt.frame(0.016);
        assert!(has_key(&rt, "card-ok"));
        assert_eq!(rt.state.builds.get(), 4);

        // 3. Trip again and recover automatically when `reset_key` changes.
        rt.update(|s, _| s.broken = true);
        rt.frame(0.016);
        assert!(has_key(&rt, "retry-btn"));
        rt.update(|s, _| {
            s.broken = false;
            s.reset_key = 1;
        });
        rt.frame(0.016);
        assert!(has_key(&rt, "card-ok"));
    }

    #[test]
    fn on_panic_auto_recover_at_stops_on_repeat_panic() {
        struct State {
            seen: Vec<(u32, bool)>,
        }
        let spec = AppSpec::new(
            "boundary-repeat",
            (320.0, 200.0),
            || State { seen: Vec::new() },
            |_: &State, _| {
                panic_boundary(
                    "looping",
                    0u32,
                    || -> El { panic!("still broken") },
                    |r| text(format!("fb-{}", r.count())).key("fb"),
                )
            },
        );
        let mut rt = App::new(spec)
            .on_panic(|s, report, tx| {
                s.seen.push((report.count(), report.is_repeat()));
                tx.recover_panic_at("looping");
            })
            .headless_runtime((320.0, 200.0), Env::default());

        rt.frame(0.0);
        assert_eq!(rt.state.seen, vec![(1, false)]);
        rt.frame(0.1);
        assert_eq!(rt.state.seen, vec![(1, false), (2, true)]);
        rt.frame(0.1);
        assert_eq!(rt.state.seen, vec![(1, false), (2, true)]);
        assert_eq!(text_of(&rt, "fb").as_deref(), Some("fb-2"));
    }

    #[test]
    fn unwind_restores_memo_region_and_provided_tls_state() {
        struct State {
            outer: Provided<u32>,
            inner: Provided<u32>,
            tick: Tracked<u32>,
            sibling_memo_builds: Rc<Cell<u32>>,
            should_panic: bool,
        }
        let spec = AppSpec::new(
            "boundary-tls",
            (320.0, 200.0),
            || State {
                outer: Provided::new(10),
                inner: Provided::new(20),
                tick: Tracked::new(0),
                sibling_memo_builds: Rc::new(Cell::new(0)),
                should_panic: true,
            },
            |s: &State, cx: &mut Cx<State>| {
                cx.provide(&s.outer, |cx| {
                    region("outer-region", || {
                        let tick = *s.tick;
                        assert!(rune_core::tracked::is_recording());
                        let before = memo_stack_depths();
                        let child = panic_boundary(
                            "bad-nested",
                            tick,
                            || {
                                cx.provide(&s.inner, |_| {
                                    col().child(memo("inner-memo", 0u32, || {
                                        col().child(region("inner-region", || -> El {
                                            if s.should_panic {
                                                panic!("deep unwind");
                                            }
                                            col().child(text("ok").key("inner-ok"))
                                        }))
                                    }))
                                })
                            },
                            |_| text("fb").key("inner-fb"),
                        );
                        assert_eq!(memo_stack_depths(), before);
                        assert!(rune_core::tracked::is_recording());
                        assert_eq!(cx.provided::<u32>().map(|p| *p), Some(10));
                        assert_eq!(provided::<u32>().map(|p| *p), Some(10));
                        let counter = Rc::clone(&s.sibling_memo_builds);
                        let sib = memo("sibling-memo", 0u32, move || {
                            counter.set(counter.get() + 1);
                            col().child(text("sib").key("sib-ok"))
                        });
                        col().child(child).child(sib)
                    })
                })
            },
        );
        let mut rt = App::new(spec).headless_runtime((320.0, 200.0), Env::default());
        rt.frame(0.0);
        assert!(has_key(&rt, "inner-fb"));
        assert!(has_key(&rt, "sib-ok"));
        assert_eq!(rt.state.sibling_memo_builds.get(), 1);
        assert!(provided::<u32>().is_none());
        assert!(!rune_core::tracked::is_recording());
        assert_eq!(memo_stack_depths(), (0, 0, 0, 0));

        // Rebuild outer region after fixing the panic: sibling memo was stored under the clean
        // outer scope and stays a cache hit.
        rt.update(|s, _| {
            s.should_panic = false;
            *s.tick = 1;
        });
        rt.frame(0.016);
        assert!(has_key(&rt, "inner-ok"));
        assert_eq!(rt.state.sibling_memo_builds.get(), 1);
    }

    #[test]
    fn recover_panic_at_invalidates_enclosing_memo_without_evicting_sibling() {
        struct State {
            broken: bool,
            wrapped_builds: Rc<Cell<u32>>,
            sibling_builds: Rc<Cell<u32>>,
        }
        let spec = AppSpec::new(
            "boundary-memo-inv",
            (320.0, 200.0),
            || State {
                broken: true,
                wrapped_builds: Rc::new(Cell::new(0)),
                sibling_builds: Rc::new(Cell::new(0)),
            },
            |s: &State, _| {
                let wb = Rc::clone(&s.wrapped_builds);
                let sb = Rc::clone(&s.sibling_builds);
                let broken = s.broken;
                col()
                    .key("root")
                    .child(memo("wrapped", 0u32, move || {
                        wb.set(wb.get() + 1);
                        col().child(panic_boundary(
                            "card",
                            0u32,
                            || {
                                if broken {
                                    panic!("memoized boom");
                                }
                                text("ok").key("card-ok")
                            },
                            |_| text("fb").key("card-fb"),
                        ))
                    }))
                    .child(memo("sibling", 0u32, move || {
                        sb.set(sb.get() + 1);
                        col().child(text("sib").key("sib-ok"))
                    }))
            },
        );
        let mut rt = App::new(spec).headless_runtime((320.0, 200.0), Env::default());
        rt.frame(0.0);
        assert!(has_key(&rt, "card-fb"));
        assert_eq!(rt.state.wrapped_builds.get(), 1);
        assert_eq!(rt.state.sibling_builds.get(), 1);

        rt.state.broken = false;
        rt.recover_panic_at("card");
        rt.frame(0.016);
        assert!(has_key(&rt, "card-ok"));
        assert_eq!(rt.state.wrapped_builds.get(), 2);
        assert_eq!(rt.state.sibling_builds.get(), 1, "sibling memo must remain cached");
    }

    #[test]
    fn handler_panic_stays_per_window_and_opt_in_location_is_captured() {
        struct State {
            view_broken: bool,
            panic_line: Cell<u32>,
            captured_loc: Option<String>,
        }
        let spec = AppSpec::new(
            "boundary-handler-and-loc",
            (400.0, 240.0),
            || State {
                view_broken: true,
                panic_line: Cell::new(0),
                captured_loc: None,
            },
            |s: &State, _| {
                panic_boundary(
                    "card",
                    0u32,
                    || {
                        if s.view_broken {
                            s.panic_line.set(line!() + 1);
                            panic!("located boundary boom");
                        }
                        el().key("boom-btn")
                            .size(100.0, 40.0)
                            .on_press(|_: &mut State| panic!("handler boom"))
                    },
                    |_| text("fb").key("card-fb"),
                )
            },
        );
        let mut rt = App::new(spec)
            .recover_panics(true)
            .capture_panic_location(true)
            .on_panic(|s, report, _| {
                s.captured_loc = report.location().map(str::to_owned);
            })
            .headless_runtime((400.0, 240.0), Env::default());
        rt.frame(0.0);

        assert!(has_key(&rt, "card-fb"));
        assert!(rt.panic_report().is_none());
        let loc = rt.state.captured_loc.as_deref().expect("captured panic location");
        assert!(
            loc.contains("boundary_tests.rs:")
                && loc.contains(&format!(":{}:", rt.state.panic_line.get())),
            "unexpected location {loc:?}"
        );

        // Recover boundary, then trigger an `&mut S` handler panic inside it: must route to the
        // window-level recovery boundary, not the view-only `panic_boundary`.
        rt.state.view_broken = false;
        rt.recover_panic_at("card");
        rt.frame(0.016);
        assert!(has_key(&rt, "boom-btn"));

        click_key(&mut rt, "boom-btn");
        let report = rt.panic_report().expect("handler panic must stay per-window");
        assert_eq!(report.phase(), PanicPhase::Handler);
        assert_eq!(report.message(), "handler boom");
    }
}
