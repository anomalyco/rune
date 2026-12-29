use crate::{App, AppSpec, Env, PanicReport, Runtime, Tx, col, el, panic_boundary, text};

fn has_key<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.core()
        .tree
        .iter_nodes()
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
            .iter_nodes()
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
                        let expected = if s.should_panic {
                            before
                        } else {
                            // A non-panicking rebuild keeps `inner-memo` registered on the outer region.
                            (before.0, before.1, before.2, before.3 + 1)
                        };
                        assert_eq!(memo_stack_depths(), expected);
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

    #[test]
    fn non_committing_measure_panic_does_not_persist_into_next_commit() {
        struct State {
            broken: bool,
            version: u32,
            wrapped_builds: Rc<Cell<u32>>,
            fallbacks: Rc<Cell<u32>>,
            notified: usize,
        }
        let spec = AppSpec::new(
            "boundary-speculative",
            (320.0, 200.0),
            || State {
                broken: true,
                version: 0,
                wrapped_builds: Rc::new(Cell::new(0)),
                fallbacks: Rc::new(Cell::new(0)),
                notified: 0,
            },
            |s: &State, _| {
                let broken = s.broken;
                let wb = Rc::clone(&s.wrapped_builds);
                let fb = Rc::clone(&s.fallbacks);
                col().key("root").child(memo("wrapped", s.version, move || {
                    wb.set(wb.get() + 1);
                    col().child(panic_boundary(
                        "card",
                        0u32,
                        || {
                            if broken {
                                panic!("speculative boom");
                            }
                            text("ok").key("card-ok")
                        },
                        |_| {
                            fb.set(fb.get() + 1);
                            text("fb").key("card-fb")
                        },
                    ))
                }))
            },
        );
        let mut rt = App::new(spec)
            .on_panic(|s, _, _| s.notified += 1)
            .headless_runtime((320.0, 200.0), Env::default());

        // Non-committing probe runs the boundary inside `memo("wrapped", 0)` and panics.
        let _ = rt.content_height();
        assert_eq!(rt.state.wrapped_builds.get(), 1);
        assert_eq!(rt.state.fallbacks.get(), 1);
        assert_eq!(rt.state.notified, 0);
        assert!(!rt.core().commit.panic.has_tracked_boundary("card"));
        assert!(rt.panic_report().is_none());

        // Fixing the panic without changing `memo`'s version must NOT reuse the speculative
        // fallback on the next committing render.
        rt.state.broken = false;
        rt.frame(0.0);
        assert_eq!(rt.state.wrapped_builds.get(), 2);
        assert!(has_key(&rt, "card-ok"));
        assert!(!has_key(&rt, "card-fb"));
        assert_eq!(rt.state.notified, 0);

        // Same invariant when probing a fresh memo version after a committed frame.
        rt.state.broken = true;
        rt.state.version = 1;
        let _ = rt.content_height();
        assert_eq!(rt.state.wrapped_builds.get(), 3);
        rt.update(|s, _| s.broken = false);
        rt.frame(0.016);
        assert_eq!(rt.state.wrapped_builds.get(), 4);
        assert!(has_key(&rt, "card-ok"));
        assert!(!has_key(&rt, "card-fb"));
        assert_eq!(rt.state.notified, 0);
    }

    #[test]
    fn boundary_retention_is_bounded_sweeps_unmounted_and_preserves_cached_memo() {
        struct State {
            row_count: usize,
            show_memo: bool,
            memo_broken: bool,
            memo_ver: u32,
            tick: u32,
        }
        let spec = AppSpec::new(
            "boundary-retention",
            (320.0, 200.0),
            || State {
                row_count: 300,
                show_memo: false,
                memo_broken: true,
                memo_ver: 0,
                tick: 0,
            },
            |s: &State, _| {
                let mut root = col().key("root").child(text(format!("{}", s.tick)).key("tick"));
                for i in 0..s.row_count {
                    root = root.child(panic_boundary(
                        format!("row-{i}"),
                        0u32,
                        || -> El { panic!("row boom") },
                        |_| el().key(format!("fb-{i}")),
                    ));
                }
                if s.show_memo {
                    let broken = s.memo_broken;
                    root = root.child(memo("kept-memo", s.memo_ver, move || {
                        col().child(panic_boundary(
                            "memo-card",
                            0u32,
                            || {
                                if broken {
                                    panic!("memo boom");
                                }
                                text("ok").key("memo-ok")
                            },
                            |_| text("fb").key("memo-fb"),
                        ))
                    }));
                }
                root
            },
        );
        let mut rt = App::new(spec).headless_runtime((320.0, 200.0), Env::default());
        rt.frame(0.0);
        assert_eq!(rt.core().commit.panic.tracked_boundary_count(), 256);

        // Unmounting all 300 rows sweeps them on the next full commit; only `memo-card` remains.
        rt.update(|s, _| {
            s.row_count = 0;
            s.show_memo = true;
            s.tick = 1;
        });
        rt.frame(0.016);
        assert_eq!(rt.core().commit.panic.tracked_boundary_count(), 1);
        assert!(rt.core().commit.panic.has_tracked_boundary("memo-card"));

        // A full commit where `kept-memo` is a cache hit (and `rest`) must keep `memo-card`.
        rt.update(|s, _| s.tick = 2);
        rt.frame(0.016);
        assert!(rt.core().commit.panic.has_tracked_boundary("memo-card"));
        rt.rest();
        assert!(rt.core().commit.panic.has_tracked_boundary("memo-card"));

        // Recovering `memo-card` clears it once past `REPEAT_WINDOW_SECS` without needing another
        // rebuild of `kept-memo`.
        rt.state.memo_broken = false;
        rt.recover_panic_at("memo-card");
        rt.frame(0.016);
        assert!(has_key(&rt, "memo-ok"));
        { let core = rt.core_mut(); core.commit.trim_unused(crate::runtime::panic_recovery::REPEAT_WINDOW_SECS + 10.0, &mut core.tree, &mut core.scene); }
        assert_eq!(rt.core().commit.panic.tracked_boundary_count(), 0);

        // Unmounting a tripped memoized boundary sweeps it once `rest` flushes the cold memo.
        rt.update(|s, _| {
            s.memo_broken = true;
            s.memo_ver = 1;
        });
        rt.frame(0.016);
        assert!(rt.core().commit.panic.has_tracked_boundary("memo-card"));
        rt.update(|s, _| s.show_memo = false);
        rt.frame(0.016);
        rt.rest();
        assert_eq!(rt.core().commit.panic.tracked_boundary_count(), 0);
    }

    #[test]
    fn reset_key_hash_reentering_panic_boundary_does_not_borrow_panic() {
        struct ReentrantKey(u32);
        impl std::hash::Hash for ReentrantKey {
            fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                let _ = panic_boundary("inside-hash-ok", 0u32, || el(), |_| el());
                let _ = panic_boundary(
                    "inside-hash-boom",
                    0u32,
                    || -> El { panic!("nested hash boom") },
                    |_| el(),
                );
                self.0.hash(state);
            }
        }
        struct State {
            broken: bool,
            key: u32,
        }
        let spec = AppSpec::new(
            "boundary-reentrant-hash",
            (320.0, 200.0),
            || State { broken: true, key: 1 },
            |s: &State, _| {
                panic_boundary(
                    "card",
                    ReentrantKey(s.key),
                    || {
                        if s.broken {
                            panic!("card boom");
                        }
                        text("ok").key("card-ok")
                    },
                    |_| text("fb").key("card-fb"),
                )
            },
        );
        let mut rt = App::new(spec).headless_runtime((320.0, 200.0), Env::default());
        rt.frame(0.0);
        assert!(has_key(&rt, "card-fb"));

        // Re-running while latched hashes `ReentrantKey` during `before_build`.
        rt.invalidate();
        rt.frame(0.016);
        assert!(has_key(&rt, "card-fb"));

        // Changing `reset_key` resets cleanly without a `RefCell` borrow panic.
        rt.update(|s, _| {
            s.broken = false;
            s.key = 2;
        });
        rt.frame(0.016);
        assert!(has_key(&rt, "card-ok"));
    }

    #[test]
    fn overflowing_boundaries_do_not_evict_active_entries_or_spin_on_panic() {
        const TOTAL: usize = 257;
        struct State {
            row_count: usize,
            memo_overflow: bool,
            overflow_broken: bool,
            view_runs: Cell<u32>,
            tracked_builds: Cell<u32>,
            overflow_builds: Cell<u32>,
            notified: usize,
        }
        let spec = AppSpec::new(
            "boundary-overflow",
            (320.0, 200.0),
            || State {
                row_count: TOTAL,
                memo_overflow: false,
                overflow_broken: true,
                view_runs: Cell::new(0),
                tracked_builds: Cell::new(0),
                overflow_builds: Cell::new(0),
                notified: 0,
            },
            |s: &State, _| {
                s.view_runs.set(s.view_runs.get() + 1);
                let mut root = col().key("root");
                for i in 0..s.row_count {
                    let build = || {
                        panic_boundary(format!("row-{i}"), 0u32, || -> El {
                            if i < 256 {
                                s.tracked_builds.set(s.tracked_builds.get() + 1);
                            } else {
                                s.overflow_builds.set(s.overflow_builds.get() + 1);
                                if !s.overflow_broken { return el().key("ok-256"); }
                            }
                            panic!("row {i} boom");
                        }, |_| el().key(format!("fb-{i}")))
                    };
                    root = root.child(if i == 256 && s.memo_overflow { memo("m-256", 0u32, || col().child(build())) } else { build() });
                }
                root
            },
        );
        let mut rt = App::new(spec)
            .on_panic(|s, _, _| s.notified += 1)
            .headless_runtime((320.0, 200.0), Env::default());

        // Frame 1 latches the first 256 boundaries; the 257th overflows without evicting any
        // active entry and emits one rate-limited overflow `on_panic` notification.
        rt.frame(0.0);
        assert_eq!(rt.state.view_runs.get(), 1);
        assert_eq!(rt.state.tracked_builds.get(), 256);
        assert_eq!(rt.state.overflow_builds.get(), 1);
        assert_eq!(rt.state.notified, TOTAL);
        assert_eq!(rt.core().commit.panic.tracked_boundary_count(), 256);
        assert!(rt.core().commit.panic.has_tracked_boundary("row-0"));
        assert!(rt.core().commit.panic.has_tracked_boundary("row-255"));
        assert!(!rt.core().commit.panic.has_tracked_boundary("row-256"));
        assert!(has_key(&rt, "fb-0"));
        assert!(has_key(&rt, "fb-256"));

        // Frame 2 drains the dirty flag set by Frame 1's `on_panic`: latched entries stay intact
        // and the overflow boundary does not re-queue `on_panic` or re-dirty the window.
        rt.frame(0.016);
        assert_eq!(rt.state.view_runs.get(), 2);
        assert_eq!(rt.state.tracked_builds.get(), 256);
        assert_eq!(rt.state.overflow_builds.get(), 2);
        assert_eq!(rt.state.notified, TOTAL);
        assert!(!rt.core().commit.dirty);
        assert!(rt.core().commit.panic.has_tracked_boundary("row-0"));
        assert!(has_key(&rt, "fb-256"));

        for _ in 0..8 {
            assert!(!rt.frame(0.016));
            assert!(!rt.core().commit.dirty);
        }
        assert_eq!(rt.state.view_runs.get(), 2);
        assert_eq!(rt.state.tracked_builds.get(), 256);
        assert_eq!(rt.state.notified, TOTAL);

        // An explicit rebuild while still overflowing keeps `on_panic` suppressed.
        rt.invalidate();
        rt.frame(0.016);
        assert_eq!(rt.state.view_runs.get(), 3);
        assert_eq!(rt.state.tracked_builds.get(), 256);
        assert_eq!(rt.state.overflow_builds.get(), 3);
        assert_eq!(rt.state.notified, TOTAL);
        assert!(!rt.core().commit.dirty);
        assert!(!rt.frame(0.016));

        // Dropping below capacity and recovering a boundary each reset the overflow gate.
        rt.update(|s, _| s.row_count = 255);
        rt.frame(0.016);
        assert_eq!(rt.core().commit.panic.tracked_boundary_count(), 255);
        assert!(!rt.core().commit.dirty);

        rt.update(|s, _| s.row_count = TOTAL);
        rt.frame(0.016);
        assert_eq!(rt.core().commit.panic.tracked_boundary_count(), 256);
        assert_eq!(rt.state.notified, TOTAL + 2);
        rt.frame(0.016);
        assert_eq!(rt.state.notified, TOTAL + 2);
        assert!(!rt.core().commit.dirty);
        assert!(!rt.frame(0.016));

        rt.recover_panic_at("row-0");
        rt.frame(0.016);
        assert_eq!(rt.state.notified, TOTAL + 4);
        rt.frame(0.016);
        assert_eq!(rt.state.notified, TOTAL + 4);
        assert!(!rt.core().commit.dirty);
        assert!(!rt.frame(0.016));

        // A memoized 257th overflow fallback stays cached at cap until recovery invalidates it.
        rt.update(|s, _| s.memo_overflow = true);
        rt.frame(0.016);
        let base = rt.state.overflow_builds.get();
        rt.invalidate();
        rt.frame(0.016);
        assert!(has_key(&rt, "fb-256") && rt.state.overflow_builds.get() == base);
        assert!(!rt.core().commit.dirty && !rt.frame(0.016));
        rt.recover_panic_at("row-256");
        rt.frame(0.016);
        assert_eq!(rt.state.overflow_builds.get(), base + 1);
        assert_eq!(rt.state.notified, TOTAL + 4);
        rt.invalidate();
        rt.frame(0.016);
        assert_eq!(rt.state.overflow_builds.get(), base + 1);
        rt.state.overflow_broken = false;
        rt.recover_panic_at("row-0");
        rt.frame(0.016);
        assert!(has_key(&rt, "ok-256") && rt.state.overflow_builds.get() == base + 2);
    }

    #[test]
    fn unwind_restores_enclosing_reads_and_replayed_state() {
        use crate::KeyboardShift;
        use crate::memo::reads::Read;

        struct State {
            base_policy: Option<KeyboardShift>,
            in_memo: bool,
            outer_ver: u32,
        }
        let spec = AppSpec::new(
            "boundary-reads-rollback",
            (320.0, 200.0),
            || State {
                base_policy: Some(KeyboardShift::Enabled),
                in_memo: true,
                outer_ver: 0,
            },
            |s: &State, cx: &mut Cx<State>| {
                let base_policy = s.base_policy;
                let ver = s.outer_ver;
                if !s.in_memo {
                    if let Some(policy) = base_policy {
                        cx.keyboard_shift(policy);
                    }
                    let child = panic_boundary(
                        "bad-direct",
                        ver,
                        || -> El {
                            cx.keyboard_shift(KeyboardShift::Disabled);
                            panic!("direct keyboard_shift leak boom");
                        },
                        |_| text("fb").key("fb"),
                    );
                    return col().key("root").child(child);
                }
                col().key("root").child(memo("outer", ver, || {
                    if let Some(policy) = base_policy {
                        cx.keyboard_shift(policy);
                    }
                    let child = panic_boundary(
                        "bad",
                        ver,
                        || -> El {
                            cx.keyboard_shift(KeyboardShift::Disabled);
                            let _ = crate::memo::window_size();
                            panic!("reads leak boom");
                        },
                        |_| text("fb").key("fb"),
                    );
                    crate::memo::SCOPES.with_borrow(|scopes| {
                        let scope = scopes.last().expect("active memo scope");
                        assert_eq!(scope.replayed.keyboard_shift, base_policy);
                        assert!(!scope.replayed.window_size.width);
                        assert!(!scope.replayed.window_size.height);
                        let reads = scope.reads.last().expect("enclosing memo reads");
                        assert!(!reads.cx.iter().any(|r| matches!(
                            r,
                            Read::KeyboardShift(KeyboardShift::Disabled) | Read::WindowSize(_)
                        )));
                        if let Some(policy) = base_policy {
                            assert!(reads.cx.iter().any(|r| {
                                matches!(r, Read::KeyboardShift(p) if *p == policy)
                            }));
                        } else {
                            assert!(!reads.cx.iter().any(|r| matches!(r, Read::KeyboardShift(_))));
                        }
                    });
                    col().child(child)
                }))
            },
        );
        let mut rt = App::new(spec).headless_runtime((320.0, 200.0), Env::default());
        rt.frame(0.0);
        assert!(has_key(&rt, "fb"));
        assert_eq!(rt.core().commit.defaults.keyboard_shift, KeyboardShift::Enabled);
        assert!(!rt.core().app_handles_keyboard());
        assert!(!rt.core().commit.window_size_read().width);
        assert!(!rt.core().commit.window_size_read().height);

        // Cached replay of `outer` must preserve `Enabled` and no leaked `WindowSize` read.
        rt.invalidate();
        rt.frame(0.016);
        assert_eq!(rt.core().commit.defaults.keyboard_shift, KeyboardShift::Enabled);
        assert!(!rt.core().app_handles_keyboard());
        assert!(!rt.core().commit.window_size_read().width);
        assert!(!rt.core().commit.window_size_read().height);

        // Without a prior policy, a panicked subtree's `Cx::keyboard_shift(Disabled)` must not leak
        // through `cx.defaults.keyboard_shift` on either the initial build or cached replay.
        rt.update(|s, _| {
            s.base_policy = None;
            s.outer_ver = 1;
        });
        rt.frame(0.016);
        assert_eq!(rt.core().commit.defaults.keyboard_shift, KeyboardShift::Auto);
        assert!(!rt.core().app_handles_keyboard());
        rt.invalidate();
        rt.frame(0.016);
        assert_eq!(rt.core().commit.defaults.keyboard_shift, KeyboardShift::Auto);
        assert!(!rt.core().app_handles_keyboard());

        // Same invariant directly in `view` (outside any `memo`).
        for (base_policy, expected, ver) in [
            (None, KeyboardShift::Auto, 2u32),
            (Some(KeyboardShift::Enabled), KeyboardShift::Enabled, 3u32),
        ] {
            rt.update(|s, _| {
                s.in_memo = false;
                s.base_policy = base_policy;
                s.outer_ver = ver;
            });
            rt.frame(0.016);
            assert!(has_key(&rt, "fb"));
            assert_eq!(rt.core().commit.defaults.keyboard_shift, expected);
            assert!(!rt.core().app_handles_keyboard());
        }
    }
}
