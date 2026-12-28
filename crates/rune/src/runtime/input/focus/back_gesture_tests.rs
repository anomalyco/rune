//! Headless `Runtime` tests for predictive back gesture dispatch (`BackGestureEvent`,
//! `BackSwipeEdge`, `El::on_back_gesture`, `App::on_back_gesture`, `Runtime::back_gesture`).

use crate::{
    App, AppSpec, BackGestureEvent, BackSwipeEdge, Cx, El, Env, Runtime, col, el,
};

#[test]
fn predictive_back_started_progressed_cancelled_and_committed_lifecycles() {
    #[derive(Default)]
    struct Nav {
        log: Vec<BackGestureEvent>,
        progress: f32,
        depth: usize,
    }

    let spec = AppSpec::new(
        "Nav",
        (360.0, 800.0),
        || Nav { log: Vec::new(), progress: 0.0, depth: 2 },
        |s: &Nav, _: &mut Cx<Nav>| {
            col().key("root").w_full().h_full().child(
                el().key("page")
                    .w_full()
                    .h_full()
                    .pl(s.progress * 80.0)
                    .on_back_gesture(|st: &mut Nav, ev, _| {
                        st.log.push(ev);
                        match ev {
                            BackGestureEvent::Started { .. } => {
                                st.progress = 0.0;
                                true
                            }
                            BackGestureEvent::Progressed { progress, .. } => {
                                st.progress = progress;
                                true
                            }
                            BackGestureEvent::Cancelled => {
                                st.progress = 0.0;
                                true
                            }
                            BackGestureEvent::Committed => {
                                st.progress = 0.0;
                                if st.depth > 1 {
                                    st.depth -= 1;
                                    true
                                } else {
                                    false
                                }
                            }
                        }
                    }),
            )
        },
    );

    let mut rt = App::new(spec).headless_runtime((360.0, 800.0), Env::default());
    rt.frame(0.0);

    // 1. Started -> Progressed (0.2 -> 0.8) -> Cancelled leaves depth unchanged and resets progress.
    assert!(rt.back_gesture(BackGestureEvent::Started {
        touch_y: 220.0,
        edge: BackSwipeEdge::Left,
    }));
    assert!(rt.back_gesture(BackGestureEvent::Progressed {
        progress: 0.2,
        touch_y: 224.0,
        edge: BackSwipeEdge::Left,
    }));
    assert_eq!(rt.state.progress, 0.2);
    assert!(rt.back_gesture(BackGestureEvent::Progressed {
        progress: 0.8,
        touch_y: 230.0,
        edge: BackSwipeEdge::Left,
    }));
    assert_eq!(rt.state.progress, 0.8);
    assert!(rt.back_gesture(BackGestureEvent::Cancelled));
    assert_eq!(rt.state.progress, 0.0);
    assert_eq!(rt.state.depth, 2);

    // 2. Started -> Progressed -> Committed pops the in-app page and consumes the commit.
    assert!(rt.back_gesture(BackGestureEvent::Started {
        touch_y: 300.0,
        edge: BackSwipeEdge::Right,
    }));
    assert!(rt.back_gesture(BackGestureEvent::Progressed {
        progress: 0.6,
        touch_y: 310.0,
        edge: BackSwipeEdge::Right,
    }));
    assert_eq!(rt.state.progress, 0.6);
    assert!(rt.back_gesture(BackGestureEvent::Committed));
    assert_eq!(rt.state.progress, 0.0);
    assert_eq!(rt.state.depth, 1);

    // 3. At root (depth == 1), Committed declines (returns false) so host fallback runs.
    assert!(!rt.back_gesture(BackGestureEvent::Committed));
    assert_eq!(rt.state.depth, 1);
    assert_eq!(
        rt.state.log,
        vec![
            BackGestureEvent::Started { touch_y: 220.0, edge: BackSwipeEdge::Left },
            BackGestureEvent::Progressed { progress: 0.2, touch_y: 224.0, edge: BackSwipeEdge::Left },
            BackGestureEvent::Progressed { progress: 0.8, touch_y: 230.0, edge: BackSwipeEdge::Left },
            BackGestureEvent::Cancelled,
            BackGestureEvent::Started { touch_y: 300.0, edge: BackSwipeEdge::Right },
            BackGestureEvent::Progressed { progress: 0.6, touch_y: 310.0, edge: BackSwipeEdge::Right },
            BackGestureEvent::Committed,
            BackGestureEvent::Committed,
        ],
    );
}

#[test]
fn predictive_back_clamps_out_of_range_progress_and_ignores_nan() {
    let spec = AppSpec::new(
        "Clamp",
        (360.0, 800.0),
        Vec::<BackGestureEvent>::new,
        |_, _| el(),
    );
    let mut rt = App::new(spec)
        .on_back_gesture(|log, ev, _| {
            log.push(ev);
            true
        })
        .headless_runtime((360.0, 800.0), Env::default());
    rt.frame(0.0);

    // NaN progress is ignored completely without invoking any handler.
    assert!(!rt.back_gesture(BackGestureEvent::Progressed {
        progress: f32::NAN,
        touch_y: 100.0,
        edge: BackSwipeEdge::Left,
    }));
    assert!(rt.state.is_empty());

    // Negative and > 1.0 progress values clamp cleanly into 0.0..=1.0; non-finite touch_y -> 0.0.
    assert!(rt.back_gesture(BackGestureEvent::Progressed {
        progress: -0.35,
        touch_y: f32::NAN,
        edge: BackSwipeEdge::Left,
    }));
    assert!(rt.back_gesture(BackGestureEvent::Progressed {
        progress: 1.45,
        touch_y: f32::INFINITY,
        edge: BackSwipeEdge::Right,
    }));
    assert!(rt.back_gesture(BackGestureEvent::Started {
        touch_y: f32::NEG_INFINITY,
        edge: BackSwipeEdge::Right,
    }));

    assert_eq!(
        rt.state,
        vec![
            BackGestureEvent::Progressed { progress: 0.0, touch_y: 0.0, edge: BackSwipeEdge::Left },
            BackGestureEvent::Progressed { progress: 1.0, touch_y: 0.0, edge: BackSwipeEdge::Right },
            BackGestureEvent::Started { touch_y: 0.0, edge: BackSwipeEdge::Right },
        ],
    );
}

#[test]
fn predictive_back_routes_topmost_element_first_respects_modal_disabled_and_falls_back_to_app() {
    #[derive(Default)]
    struct State {
        log: Vec<&'static str>,
        top_consumes: bool,
        lower_consumes: bool,
        app_consumes: bool,
        show_modal: bool,
        disable_top: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col()
            .key("root")
            .w_full()
            .h_full()
            .on_back_gesture(|st: &mut State, _, _| {
                st.log.push("lower");
                st.lower_consumes
            })
            .child(
                el().key("top")
                    .size(100.0, 100.0)
                    .disabled(s.disable_top)
                    .on_back_gesture(|st: &mut State, _, _| {
                        st.log.push("top");
                        st.top_consumes
                    }),
            );
        if s.show_modal {
            root = root.child(
                el().key("modal")
                    .size(200.0, 200.0)
                    .modal(true, |_: &mut State| {})
                    .on_back_gesture(|st: &mut State, _, _| {
                        st.log.push("modal");
                        true
                    }),
            );
        }
        root
    }

    let spec = AppSpec::new(
        "Order",
        (360.0, 800.0),
        || State {
            log: Vec::new(),
            top_consumes: true,
            lower_consumes: true,
            app_consumes: true,
            show_modal: false,
            disable_top: false,
        },
        view,
    );
    let mut rt = App::new(spec)
        .on_back_gesture(|st, _, _| {
            st.log.push("app");
            st.app_consumes
        })
        .headless_runtime((360.0, 800.0), Env::default());
    rt.frame(0.0);

    // Topmost element consumes and stops lower + app.
    assert!(rt.back_gesture(BackGestureEvent::Committed));
    assert_eq!(rt.state.log, ["top"]);

    // Top declines -> lower consumes.
    rt.state.log.clear();
    rt.state.top_consumes = false;
    assert!(rt.back_gesture(BackGestureEvent::Committed));
    assert_eq!(rt.state.log, ["top", "lower"]);

    // Top and lower decline -> App::on_back_gesture consumes.
    rt.state.log.clear();
    rt.state.lower_consumes = false;
    assert!(rt.back_gesture(BackGestureEvent::Committed));
    assert_eq!(rt.state.log, ["top", "lower", "app"]);

    // All decline -> returns false.
    rt.state.log.clear();
    rt.state.app_consumes = false;
    assert!(!rt.back_gesture(BackGestureEvent::Committed));
    assert_eq!(rt.state.log, ["top", "lower", "app"]);

    // Disabled top is skipped; modal blocks behind-modal handlers.
    rt.update(|s, _| {
        s.log.clear();
        s.disable_top = true;
        s.lower_consumes = true;
    });
    rt.frame(0.0);
    assert!(rt.back_gesture(BackGestureEvent::Committed));
    assert_eq!(rt.state.log, ["lower"]);

    rt.update(|s, _| {
        s.log.clear();
        s.show_modal = true;
    });
    rt.frame(0.0);
    assert!(rt.back_gesture(BackGestureEvent::Committed));
    assert_eq!(rt.state.log, ["modal"]);
}

#[test]
fn predictive_back_respects_live_only_reentrancy_and_keeps_el_node_sizes_packed() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 B on 64-bit");
        assert!(std::mem::size_of::<crate::runtime::Node>() <= 104,
            "Node must remain <= 104 bytes on 64-bit",
        );
    }

    // Plain button without on_back_gesture must keep HandlersRare unallocated.
    let plain = el().on_press(|_: &mut ()| {});
    assert!(plain.handlers.get().unwrap().rare.is_empty());

    let mut rt = Runtime::new(
        0usize,
        |_, _| {
            el().key("box").on_back_gesture(|count: &mut usize, _, tx| {
                *count += 1;
                tx.live_only();
                true
            })
        },
        (200.0, 200.0),
        Env::default(),
    );
    rt.frame(0.0);
    let gen_before = rt.core().commit_generation();

    // Re-entrancy guard blocks nested dispatch.
    rt.core_mut().kbd.in_back_gesture = true;
    assert!(!rt.back_gesture(BackGestureEvent::Committed));
    assert_eq!(rt.state, 0);
    rt.core_mut().kbd.in_back_gesture = false;

    // live_only skips view rebuild while still updating state and returning true.
    assert!(rt.back_gesture(BackGestureEvent::Progressed {
        progress: 0.5,
        touch_y: 80.0,
        edge: BackSwipeEdge::Left,
    }));
    assert_eq!(rt.state, 1);
    assert!(!rt.core().needs_commit());
    rt.frame(0.0);
    assert_eq!(rt.core().commit_generation(), gen_before);
}

#[test]
fn later_sibling_modal_with_recycled_lower_slot_takes_back_gesture() {
    #[derive(Default)]
    struct State {
        rows: usize,
        sheet: bool,
        picker: bool,
        log: Vec<&'static str>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el().size(400.0, 600.0).child(
            col()
                .key("list")
                .children((0..s.rows).map(|i| el().key(format!("row-{i}")).size(100.0, 20.0))),
        );
        if s.sheet {
            root = root.child(
                el().key("sheet")
                    .absolute(0.0, 0.0)
                    .size(400.0, 400.0)
                    .role("dialog")
                    .label("Sheet")
                    .modal(false, |st: &mut State| st.sheet = false)
                    .on_back_gesture(|st: &mut State, ev, _| {
                        if ev == BackGestureEvent::Committed {
                            st.log.push("sheet");
                            st.sheet = false;
                            return true;
                        }
                        false
                    }),
            );
        }
        if s.picker {
            root = root.child(
                el().key("picker")
                    .absolute(40.0, 40.0)
                    .size(200.0, 200.0)
                    .role("dialog")
                    .label("Picker")
                    .modal(false, |st: &mut State| st.picker = false)
                    .on_back_gesture(|st: &mut State, ev, _| {
                        if ev == BackGestureEvent::Committed {
                            st.log.push("picker");
                            st.picker = false;
                            return true;
                        }
                        false
                    }),
            );
        }
        root
    }

    let settle = |rt: &mut Runtime<State>| {
        for _ in 0..40 {
            rt.frame(0.016);
        }
    };
    let slot_of = |rt: &Runtime<State>, key: &str| {
        rt.core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key:?}"))
    };

    let mut rt = Runtime::new(
        State { rows: 20, ..State::default() },
        view,
        (400.0, 600.0),
        Env::default(),
    );
    settle(&mut rt);
    rt.update(|s, _| s.sheet = true);
    settle(&mut rt);
    rt.update(|s, _| s.rows = 2);
    settle(&mut rt);
    rt.update(|s, _| s.picker = true);
    settle(&mut rt);

    let sheet_slot = slot_of(&rt, "sheet");
    let picker_slot = slot_of(&rt, "picker");
    assert!(
        picker_slot < sheet_slot,
        "expected picker ({picker_slot}) to recycle a lower slot than sheet ({sheet_slot})"
    );
    assert_eq!(rt.core().active_modal(), Some(picker_slot));

    assert!(rt.back_gesture(BackGestureEvent::Committed));
    settle(&mut rt);
    assert_eq!(rt.state.log, ["picker"]);
    assert!(rt.state.sheet && !rt.state.picker);

    assert!(rt.back_gesture(BackGestureEvent::Committed));
    settle(&mut rt);
    assert_eq!(rt.state.log, ["picker", "sheet"]);
    assert!(!rt.state.sheet);
}

#[test]
fn has_back_gesture_handler_tracks_sparse_index_and_matches_fallback() {
    #[derive(Default)]
    struct State {
        rows: usize,
        page_handler: bool,
        page_disabled: bool,
        parent_disabled: bool,
        modal_trap: bool,
        modal_handler: bool,
        extra_handler: bool,
        escape_surface: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut page = el().key("page").size(100.0, 100.0).disabled(s.page_disabled);
        if s.page_handler {
            page = page.on_back_gesture(|_: &mut State, _, _| true);
        }
        let mut root = col()
            .key("root")
            .size(360.0, 800.0)
            .child(
                col()
                    .key("list")
                    .children((0..s.rows).map(|i| el().key(format!("row-{i}")).size(100.0, 16.0))),
            )
            .child(col().key("wrap").disabled(s.parent_disabled).child(page));
        if s.extra_handler {
            root = root.child(
                el().key("extra")
                    .size(80.0, 40.0)
                    .on_back_gesture(|_: &mut State, _, _| true),
            );
        }
        if s.escape_surface {
            root = root.child(
                el().key("popover")
                    .size(80.0, 40.0)
                    .on_escape(|_: &mut State, _| {}),
            );
        }
        if s.modal_trap {
            let mut dialog = el()
                .key("trap")
                .size(200.0, 200.0)
                .modal_trap()
                .modal_escape_dismiss(false);
            if s.modal_handler {
                dialog = dialog.on_back_gesture(|_: &mut State, _, _| true);
            }
            root = root.child(dialog);
        }
        root
    }

    let settle = |rt: &mut Runtime<State>| {
        for _ in 0..40 {
            rt.frame(0.016);
        }
    };
    let slot_of = |rt: &Runtime<State>, key: &str| {
        rt.core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key:?}"))
    };
    let summary_valid = |rt: &Runtime<State>| {
        let c = rt.core();
        c.commit.apply_scratch.prev_summary.matches(
            c.tree.nodes_gen(),
            c.tree.present_count(),
            c.tree.live_len(),
            c.tree.slot_cap(),
            c.tree.storage_ptr(),
        )
    };

    let mut rt = Runtime::new(
        State { rows: 16, ..State::default() },
        view,
        (360.0, 800.0),
        Env::default(),
    );
    settle(&mut rt);
    assert!(summary_valid(&rt));
    assert!(rt.core().commit.apply_scratch.prev_summary.flags.back_gesture_nodes.is_empty());
    assert!(!rt.core().has_back_gesture_handler(false));
    assert!(rt.core().has_back_gesture_handler(true));

    // Toggle handler on in-place on the existing keyed node (incremental delta path).
    rt.update(|s, _| s.page_handler = true);
    rt.frame(0.016);
    assert!(summary_valid(&rt));
    let page_slot = slot_of(&rt, "page");
    assert_eq!(
        rt.core().commit.apply_scratch.prev_summary.flags.back_gesture_nodes,
        vec![page_slot],
    );
    assert!(rt.core().has_back_gesture_handler(false));

    // Disabled node and disabled ancestor both suppress interception while staying indexed.
    rt.update(|s, _| s.page_disabled = true);
    rt.frame(0.016);
    assert!(!rt.core().has_back_gesture_handler(false));

    rt.update(|s, _| {
        s.page_disabled = false;
        s.parent_disabled = true;
    });
    rt.frame(0.016);
    assert!(!rt.core().has_back_gesture_handler(false));

    // Non-escape-dismissible modal blocks a live handler behind it, but allows one inside it.
    rt.update(|s, _| {
        s.parent_disabled = false;
        s.modal_trap = true;
    });
    rt.frame(0.016);
    assert!(!rt.core().has_back_gesture_handler(false));

    rt.update(|s, _| s.modal_handler = true);
    rt.frame(0.016);
    assert!(rt.core().has_back_gesture_handler(false));

    // Close modal first, then shrink rows so a newly mounted handler recycles a lower row slot,
    // and verify the sparse list stays sorted ascending by slot.
    rt.update(|s, _| {
        s.modal_trap = false;
        s.modal_handler = false;
    });
    settle(&mut rt);
    rt.update(|s, _| s.rows = 1);
    settle(&mut rt);
    rt.update(|s, _| s.extra_handler = true);
    settle(&mut rt);
    let page_slot = slot_of(&rt, "page");
    let extra_slot = slot_of(&rt, "extra");
    assert!(extra_slot < page_slot, "expected extra ({extra_slot}) < page ({page_slot})");
    assert!(summary_valid(&rt));
    assert_eq!(
        rt.core().commit.apply_scratch.prev_summary.flags.back_gesture_nodes,
        vec![extra_slot, page_slot],
    );
    assert!(rt.core().has_back_gesture_handler(false));

    // In-place removal of one handler and unmount of the other clears the sparse index.
    rt.update(|s, _| {
        s.page_handler = false;
        s.extra_handler = false;
    });
    settle(&mut rt);
    assert!(summary_valid(&rt));
    assert!(rt.core().commit.apply_scratch.prev_summary.flags.back_gesture_nodes.is_empty());
    assert!(!rt.core().has_back_gesture_handler(false));

    // Fallback scan parity when `prev_summary` and `input_indices` are invalidated.
    rt.core_mut().commit.apply_scratch.prev_summary.invalidate();
    rt.core_mut().tree.input_indices.forget();
    assert!(!rt.core().has_back_gesture_handler(false));

    rt.update(|s, _| s.page_handler = true);
    rt.frame(0.016);
    rt.core_mut().commit.apply_scratch.prev_summary.invalidate();
    assert!(rt.core().has_back_gesture_handler(false));

    rt.update(|s, _| s.modal_trap = true);
    rt.frame(0.016);
    rt.core_mut().commit.apply_scratch.prev_summary.invalidate();
    assert!(!rt.core().has_back_gesture_handler(false));

    rt.update(|s, _| {
        s.modal_trap = false;
        s.page_handler = false;
        s.escape_surface = true;
    });
    rt.frame(0.016);
    assert!(rt.core().has_back_gesture_handler(false));
    rt.core_mut().tree.input_indices.forget();
    assert!(rt.core().has_back_gesture_handler(false));
}