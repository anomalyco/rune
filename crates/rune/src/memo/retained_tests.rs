use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::memo::retained::{MountEffect, MountEvent, MountPhase, step_mount};
use crate::rewind::Rewind;
use crate::{
    Color, Cx, El, Env, Provided, RetainedFallbackReason, RetainedRegion, Runtime, Selector,
    TextEdit, TextStyle, Tracked, Transition, Tx, col, el, memo, region, row,
    text, text_input,
};

fn find_el<'a>(els: &'a [crate::ElementInfo], key: &str) -> Option<&'a crate::ElementInfo> {
    els.iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

#[test]
fn mount_phase_state_machine_is_explicit_and_idempotent() {
    let mut phase = MountPhase::default();
    assert_eq!(phase, MountPhase::Unmounted { last_gen: 0 });

    // Repeat unmount from unmounted is a harmless no-op.
    let eff: Vec<_> = step_mount(&mut phase, MountEvent::Unmount).into_iter().collect();
    assert!(eff.is_empty());
    assert_eq!(phase, MountPhase::Unmounted { last_gen: 0 });

    // First mount allocates odd generation 1.
    let eff: Vec<_> = step_mount(&mut phase, MountEvent::MountNewPath).into_iter().collect();
    assert_eq!(eff, vec![MountEffect::AttachSink { generation: 1 }]);
    assert_eq!(phase, MountPhase::Mounted { generation: 1 });

    // Same-path remount keeps generation 1 and emits no disconnect/attach.
    let eff: Vec<_> = step_mount(&mut phase, MountEvent::MountSamePath).into_iter().collect();
    assert!(eff.is_empty());
    assert_eq!(phase, MountPhase::Mounted { generation: 1 });

    // Moving to a new path disconnects generation 1 (even 2) and attaches odd 3.
    let eff: Vec<_> = step_mount(&mut phase, MountEvent::MountNewPath).into_iter().collect();
    assert_eq!(
        eff,
        vec![
            MountEffect::Disconnect { dead_gen: 2 },
            MountEffect::AttachSink { generation: 3 },
        ]
    );
    assert_eq!(phase, MountPhase::Mounted { generation: 3 });

    // Logical unmount moves to even 4; repeat unmount is a no-op.
    let eff: Vec<_> = step_mount(&mut phase, MountEvent::Unmount).into_iter().collect();
    assert_eq!(eff, vec![MountEffect::Disconnect { dead_gen: 4 }]);
    let eff: Vec<_> = step_mount(&mut phase, MountEvent::Unmount).into_iter().collect();
    assert!(eff.is_empty());

    // Remount allocates fresh odd generation 5 (never reuses 1 or 3).
    let eff: Vec<_> = step_mount(&mut phase, MountEvent::MountNewPath).into_iter().collect();
    assert_eq!(eff, vec![MountEffect::AttachSink { generation: 5 }]);
    assert_eq!(phase, MountPhase::Mounted { generation: 5 });
}

#[test]
fn selector_inside_rune_region_cuts_off_and_refreshes_dynamic_edges() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    let flag = Rc::new(Tracked::new(Cell::new(true)));
    let left = Rc::new(Tracked::new(Cell::new(10u32)));
    let right = Rc::new(Tracked::new(Cell::new(10u32)));

    let f = Rc::clone(&flag);
    let l = Rc::clone(&left);
    let r = Rc::clone(&right);
    let sel = Selector::computed_named("region-branch", move || {
        if f.get() { l.get() } else { r.get() }
    });

    let mut cache = super::MemoCache::default();
    let run = |cache: super::MemoCache| {
        let guard = super::derived_tests::scope(cache);
        let built = region("sel-region-cutoff", || {
            let v = sel.read();
            el().w(*v as f32)
        });
        (guard.finish().0, built)
    };

    let (next, _) = run(cache);
    cache = next;
    assert_eq!(cache.builds, 1);
    assert_eq!(sel.evaluations(), 1);

    // Equal branch switch: selector recomputes once, updates edges to `{flag, right}`, cuts off
    // `region` rebuild (`cache.builds` stays 1) with zero stale-region warnings.
    flag.set(false);
    Tracked::touch(&flag);
    let (next, _) = run(cache);
    cache = next;
    assert_eq!(cache.builds, 1, "equal Selector cutoff must skip enclosing rune::region rebuild");
    assert_eq!(sel.evaluations(), 2);
    assert_eq!(sel.cutoffs(), 1);
    assert_eq!(sel.revision(), 1);

    // Mutate dropped `left` branch: neither selector nor region re-runs.
    left.set(999);
    Tracked::touch(&left);
    let (next, _) = run(cache);
    cache = next;
    assert_eq!(cache.builds, 1);
    assert_eq!(sel.evaluations(), 2);

    // Mutate active `right` branch: selector advances revision and region rebuilds.
    right.set(42);
    Tracked::touch(&right);
    let (next, _) = run(cache);
    cache = next;
    assert_eq!(cache.builds, 2, "active branch change must rebuild enclosing rune::region");
    assert_eq!(sel.evaluations(), 3);
    assert_eq!(sel.revision(), 2);
    assert!(!super::region_warnings().iter().any(|w| w.contains("sel-region-cutoff")));
}

#[derive(Clone)]
enum StatusShape {
    Idle,
    Running { step: u32, badges: Vec<&'static str> },
    Error { code: u16, detail: &'static str },
}

struct SessionFixture {
    status: StatusShape,
    status_region: RetainedRegion,
    messages: Vec<String>,
    root_views: Arc<AtomicUsize>,
    timeline_builds: Arc<AtomicUsize>,
    status_builds: Arc<AtomicUsize>,
}

fn session_view(s: &SessionFixture, _cx: &mut Cx<SessionFixture>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    let status_counter = Arc::clone(&s.status_builds);
    let status_bar = s
        .status_region
        .view("status", move |s: &SessionFixture, _cx: &mut Cx<SessionFixture>| {
            status_counter.fetch_add(1, Ordering::Relaxed);
            match &s.status {
                StatusShape::Idle => row()
                    .key("shape-idle")
                    .size(600.0, 32.0)
                    .child(text("Idle").key("status-label")),
                StatusShape::Running { step, badges } => {
                    let mut r = row()
                        .key("shape-running")
                        .size(600.0, 32.0)
                        .child(el().key("dot").size(8.0, 8.0).fill(Color::WHITE))
                        .child(text(format!("Step {step}")).key("status-step"));
                    for &b in badges {
                        r = r.child(
                            el().key(format!("badge-{b}"))
                                .size(48.0, 20.0)
                                .fill(Color::WHITE)
                                .child(text(b)),
                        );
                    }
                    r
                }
                StatusShape::Error { code, detail } => row()
                    .key("shape-error")
                    .size(600.0, 32.0)
                    .child(text(format!("ERR {code}")).key("err-code"))
                    .child(text(*detail).key("err-detail")),
            }
        })
        .size(600.0, 32.0);

    let timeline_counter = Arc::clone(&s.timeline_builds);
    let timeline = memo("timeline", s.messages.len(), || {
        timeline_counter.fetch_add(1, Ordering::Relaxed);
        let mut c = col().size(600.0, 568.0);
        for (i, msg) in s.messages.iter().enumerate() {
            c = c.child(text(msg.as_str()).key(format!("msg-{i}")).size(600.0, 18.0));
        }
        c
    });

    col()
        .size(600.0, 600.0)
        .child(status_bar)
        .child(timeline)
}

#[test]
fn retained_region_isolated_shape_changing_updates_skip_root_and_timeline() {
    let root_views = Arc::new(AtomicUsize::new(0));
    let timeline_builds = Arc::new(AtomicUsize::new(0));
    let status_builds = Arc::new(AtomicUsize::new(0));
    let state = SessionFixture {
        status: StatusShape::Idle,
        status_region: RetainedRegion::new(),
        messages: (0..200).map(|i| format!("Timeline message #{i}")).collect(),
        root_views: Arc::clone(&root_views),
        timeline_builds: Arc::clone(&timeline_builds),
        status_builds: Arc::clone(&status_builds),
    };
    let mut rt = Runtime::new(state, session_view, (600.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);

    assert_eq!(root_views.load(Ordering::Relaxed), 1);
    assert_eq!(timeline_builds.load(Ordering::Relaxed), 1);
    assert_eq!(status_builds.load(Ordering::Relaxed), 1);
    assert!(rt.state.status_region.is_mounted());
    assert_eq!(rt.state.status_region.generation(), 1);
    assert_eq!(rt.retained_stats().mounted, 1);
    assert_eq!(rt.retained_stats().live_subscriptions, 1);

    // Shape 1 -> Shape 2 (plain text -> indicator dot + text + 3 badge pills: beyond LiveText!).
    let stale = rt.update_retained(|s, tx| {
        s.status = StatusShape::Running {
            step: 3,
            badges: vec!["build", "lint", "pack"],
        };
        tx.instant();
        s.status_region.invalidate();
    });
    assert!(stale);
    rt.frame(1.0 / 60.0);

    assert_eq!(root_views.load(Ordering::Relaxed), 1, "root view() must be skipped");
    assert_eq!(timeline_builds.load(Ordering::Relaxed), 1, "sibling timeline must stay un-rebuilt");
    assert_eq!(status_builds.load(Ordering::Relaxed), 2, "status region rebuilds once");
    assert_eq!(rt.stats.rebuilds, 1);
    assert_eq!(rt.stats.remounts, 1);
    assert_eq!(rt.stats.commits, rt.stats.rebuilds + rt.stats.relayouts + rt.stats.remounts);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(rt.retained_stats().regions_rebuilt, 1);
    assert_eq!(rt.retained_stats().fallbacks, 0);

    let els = rt.elements();
    assert!(find_el(&els, "shape-idle").is_none());
    assert!(find_el(&els, "dot").is_some());
    assert_eq!(
        find_el(&els, "status-step").and_then(|e| e.text.as_deref()),
        Some("Step 3")
    );
    assert!(find_el(&els, "badge-build").is_some());
    assert!(find_el(&els, "badge-lint").is_some());
    assert!(find_el(&els, "badge-pack").is_some());

    // Shape 2 -> Shape 3 (error pair) with duplicate invalidations coalesced to a single build.
    rt.update_retained(|s, tx| {
        s.status = StatusShape::Error { code: 503, detail: "retry" };
        tx.instant();
        s.status_region.invalidate();
        s.status_region.invalidate();
        s.status_region.invalidate();
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(root_views.load(Ordering::Relaxed), 1);
    assert_eq!(timeline_builds.load(Ordering::Relaxed), 1);
    assert_eq!(status_builds.load(Ordering::Relaxed), 3, "coalesced batch builds once");
    assert_eq!(rt.retained_stats().splices, 2);
    let els = rt.elements();
    assert_eq!(
        find_el(&els, "err-code").and_then(|e| e.text.as_deref()),
        Some("ERR 503")
    );
    assert_eq!(
        find_el(&els, "err-detail").and_then(|e| e.text.as_deref()),
        Some("retry")
    );
    // Same-mount updates preserve generation 1.
    assert_eq!(rt.state.status_region.generation(), 1);
}

struct MultiState {
    vals: [u32; 3],
    regions: [RetainedRegion; 3],
    root_views: Arc<AtomicUsize>,
    build_counts: [Arc<AtomicUsize>; 3],
}

fn multi_view(s: &MultiState, _: &mut Cx<MultiState>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    let mut root = col().size(300.0, 120.0);
    for idx in 0..3 {
        let counter = Arc::clone(&s.build_counts[idx]);
        root = root.child(
            s.regions[idx]
                .view_from(
                    format!("r{idx}"),
                    move |st: &MultiState| -> &u32 { &st.vals[idx] },
                    move |val: &u32, _cx: &mut Cx<MultiState>| {
                        counter.fetch_add(1, Ordering::Relaxed);
                        text(format!("v{idx}={val}")).key(format!("t{idx}")).size(300.0, 30.0)
                    },
                )
                .size(300.0, 30.0),
        );
    }
    root
}

#[test]
fn batch_coalesces_and_drains_in_deterministic_ingress_order() {
    let state = MultiState {
        vals: [0, 0, 0],
        regions: [RetainedRegion::new(), RetainedRegion::new(), RetainedRegion::new()],
        root_views: Arc::new(AtomicUsize::new(0)),
        build_counts: [
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        ],
    };
    let ids = [state.regions[0].id(), state.regions[1].id(), state.regions[2].id()];
    let mut rt = Runtime::new(state, multi_view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Queue duplicates in reverse/mixed order: C, A, C, B, A, C -> must drain ONCE each as [C, A, B].
    rt.update_retained(|s, tx| {
        s.vals = [10, 20, 30];
        tx.instant();
        s.regions[2].invalidate();
        s.regions[0].invalidate();
        s.regions[2].invalidate();
        s.regions[1].invalidate();
        s.regions[0].invalidate();
        s.regions[2].invalidate();
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.root_views.load(Ordering::Relaxed), 1);
    assert_eq!(rt.state.build_counts[0].load(Ordering::Relaxed), 2);
    assert_eq!(rt.state.build_counts[1].load(Ordering::Relaxed), 2);
    assert_eq!(rt.state.build_counts[2].load(Ordering::Relaxed), 2);
    assert_eq!(
        rt.last_retained_splice_order(),
        vec![ids[2], ids[0], ids[1]],
        "builders must run in deterministic first-seen ingress order"
    );
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(rt.retained_stats().regions_rebuilt, 3);
}

struct HandlerState {
    clicks: u32,
    region: RetainedRegion,
    root_views: Arc<AtomicUsize>,
}

fn handler_view(s: &HandlerState, _: &mut Cx<HandlerState>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    col().size(200.0, 100.0).child(
        s.region
            .view("bar", |s: &HandlerState, _| {
                el().key("inc-btn")
                    .size(120.0, 32.0)
                    .fill(Color::WHITE)
                    .on_press(|s: &mut HandlerState, tx: &mut Tx| {
                        s.clicks += 1;
                        tx.instant();
                        tx.retained_only(s.region.token());
                    })
                    .child(text(format!("clicks={}", s.clicks)).key("inc-label"))
            })
            .size(200.0, 40.0),
    )
}

#[test]
fn handler_retained_only_and_worker_token_wake_splice_without_root_view() {
    let root_views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        HandlerState {
            clicks: 0,
            region: RetainedRegion::new(),
            root_views: Arc::clone(&root_views),
        },
        handler_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    rt.set_live_waker(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));
    rt.frame(0.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 1);

    // Click handler inside the retained region uses `Tx::retained_only`.
    // Send pointer events directly instead of `Runtime::click`, which calls `settle_all()`
    // (dirtying the root view for a full rebuild before delivering the click).
    let (x, y) = rt.find("inc-btn").expect("inc-btn must be laid out");
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 1);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(
        find_el(&rt.elements(), "inc-label").and_then(|e| e.text.as_deref()),
        Some("clicks=1")
    );

    // Worker thread invalidation via weak `RegionToken` wakes the host window and splices cleanly.
    let token = rt.state.region.token();
    rt.state.clicks = 7;
    let wakes_before = wakes.load(Ordering::Relaxed);
    let sent = std::thread::spawn(move || token.invalidate())
        .join()
        .unwrap();
    assert!(sent);
    assert!(wakes.load(Ordering::Relaxed) > wakes_before, "worker invalidation must wake host");
    assert!(rt.stale());
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 1);
    assert_eq!(rt.retained_stats().splices, 2);
    assert_eq!(
        find_el(&rt.elements(), "inc-label").and_then(|e| e.text.as_deref()),
        Some("clicks=7")
    );
}

struct FallbackState {
    tall: bool,
    show_input: bool,
    show_parent: bool,
    edit: TextEdit,
    label: &'static str,
    region: RetainedRegion,
    root_views: Arc<AtomicUsize>,
}

fn fallback_view(s: &FallbackState, _: &mut Cx<FallbackState>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    let mut root = col().size(400.0, 300.0);
    if s.show_parent {
        // Auto-height container so growing content escapes layout bounds and forces fallback.
        root = root.child(
            col()
                .key("parent")
                .w(400.0)
                .child(
                    s.region
                        .view("auto-status", |s: &FallbackState, _| {
                            if s.show_input {
                                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                                    .key("inner-edit")
                                    .size(200.0, 24.0)
                                    .on_edit(|s: &mut FallbackState| &mut s.edit)
                            } else {
                                let h = if s.tall { 64.0 } else { 24.0 };
                                el().key("inner-box")
                                    .size(200.0, h)
                                    .child(text(s.label).key("inner-label"))
                            }
                        })
                        .w(400.0),
                ),
        );
    }
    root.child(el().key("below").size(400.0, 40.0))
}

#[test]
fn automatic_fallback_on_layout_bounds_env_unsupported_subtree_and_missing_parent() {
    let root_views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        FallbackState {
            tall: false,
            show_input: false,
            show_parent: true,
            edit: TextEdit::new(""),
            label: "a",
            region: RetainedRegion::new(),
            root_views: Arc::clone(&root_views),
        },
        fallback_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(find_el(&rt.elements(), "below").unwrap().rect[1], 24.0);

    // Same height (24 -> 24): isolated splice succeeds.
    rt.update_retained(|s, tx| {
        s.label = "b";
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 1);
    assert_eq!(rt.retained_stats().splices, 1);

    // Layout bounds escape (24 -> 64): MUST roll back and fall back to full `view()` rebuild.
    rt.update_retained(|s, tx| {
        s.tall = true;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 2);
    assert_eq!(rt.retained_stats().fallbacks, 1);
    assert_eq!(
        rt.retained_stats().last_fallback,
        Some(RetainedFallbackReason::LayoutBoundsChanged)
    );
    assert_eq!(find_el(&rt.elements(), "below").unwrap().rect[1], 64.0);

    // Environment change (`set_system_dark`) alongside invalidation falls back to full rebuild.
    rt.set_system_dark(false);
    rt.update_retained(|s, tx| {
        s.label = "c";
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 3);
    assert_eq!(rt.retained_stats().fallbacks, 2);
    assert_eq!(
        rt.retained_stats().last_fallback,
        Some(RetainedFallbackReason::EnvironmentChanged)
    );

    // Switching subtree to contain a `text_input` falls back (`FocusOrIme`).
    rt.update_retained(|s, tx| {
        s.show_input = true;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 4);
    assert_eq!(rt.retained_stats().fallbacks, 3);
    assert_eq!(
        rt.retained_stats().last_fallback,
        Some(RetainedFallbackReason::FocusOrIme)
    );
    assert!(find_el(&rt.elements(), "inner-edit").is_some());

    // Unmounting the parent immediately disconnects the region; stale invalidations are no-ops.
    let stale_token = rt.state.region.mount_token().unwrap();
    rt.update(|s, tx| {
        s.show_parent = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.region.is_mounted());
    assert!(!stale_token.is_live());
    assert!(!stale_token.invalidate());
    let commits_before = rt.stats.commits;
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits_before, "unmounted invalidation must not commit");
}

struct MountLoopState {
    mounted: bool,
    region: RetainedRegion,
}

fn mount_loop_view(s: &MountLoopState, _: &mut Cx<MountLoopState>) -> El {
    let mut root = col().size(200.0, 100.0);
    if s.mounted {
        root = root.child(
            s.region
                .view("ephemeral", |_: &MountLoopState, _| {
                    el().key("leaf")
                        .size(100.0, 20.0)
                        .fill(Color::WHITE)
                        .transition(Transition::opacity())
                })
                .size(100.0, 20.0)
                .transition(Transition::opacity()),
        );
    }
    root
}

#[test]
fn unmount_disconnects_subscriptions_immediately_and_bounds_live_count() {
    let mut rt = Runtime::new(
        MountLoopState { mounted: false, region: RetainedRegion::new() },
        mount_loop_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.region.live_subscriptions(), 0);
    assert!(rt.state.region.on_unmount(|| unreachable!()).is_none());

    let cleanups_fired = Arc::new(AtomicUsize::new(0));
    let mut old_tokens = Vec::new();
    let mut seen_gens = Vec::new();

    for cycle in 0..80 {
        rt.update(|s, tx| {
            s.mounted = true;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.state.region.is_mounted());
        let g = rt.state.region.generation();
        assert_eq!(g & 1, 1, "mounted generation must be odd");
        seen_gens.push(g);

        let tok = rt.state.region.mount_token().unwrap();
        assert!(tok.is_live());
        let fired = Arc::clone(&cleanups_fired);
        let sub = rt
            .state
            .region
            .on_unmount(move || {
                fired.fetch_add(1, Ordering::Relaxed);
            })
            .unwrap();
        assert!(sub.is_active());
        assert_eq!(rt.state.region.live_subscriptions(), 2, "1 sink + 1 cleanup");
        assert_eq!(rt.retained_stats().live_subscriptions, 2);

        // Animated unmount on first cycle verifies cleanup runs immediately at logical unmount,
        // even while visual exit nodes still fade out in `Scene`.
        rt.update(|s, tx| {
            s.mounted = false;
            if cycle > 0 {
                tx.instant();
            } else {
                tx.animated();
            }
        });
        rt.frame(1.0 / 60.0);

        assert!(!rt.state.region.is_mounted());
        if cycle == 0 {
            assert!(
                rt.elements().iter().any(|e| e.key.as_deref() == Some("ephemeral") && e.exiting),
                "visual exit presentation must remain alive after logical unmount disconnects effects"
            );
        }
        assert!(!tok.is_live());
        assert!(!sub.is_active());
        assert!(!sub.cancel(), "cancelling already-fired cleanup is a harmless no-op");
        assert_eq!(cleanups_fired.load(Ordering::Relaxed), cycle + 1);
        assert_eq!(rt.state.region.live_subscriptions(), 0);
        assert_eq!(rt.retained_stats().mounted, 0);
        assert_eq!(rt.retained_stats().live_subscriptions, 0);
        assert!(tok.run_if_live(|| 1u32).is_none());
        old_tokens.push(tok);
    }

    // Remount one final time: every historical `mount_token` stays permanently dead!
    rt.update(|s, tx| {
        s.mounted = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    for old in &old_tokens {
        assert!(!old.is_live(), "historical mount_token must never revive after remount");
        assert!(!old.invalidate());
    }
    assert!(seen_gens.windows(2).all(|w| w[0] < w[1]), "generations are strictly monotonic");

    // Dropping the region handle immediately disconnects even before another frame runs.
    let drop_fired = Arc::new(AtomicUsize::new(0));
    let df = Arc::clone(&drop_fired);
    let _ = rt.state.region.on_unmount(move || {
        df.fetch_add(1, Ordering::Relaxed);
    });
    let weak = rt.state.region.token();
    rt.state.region = RetainedRegion::new();
    assert_eq!(drop_fired.load(Ordering::Relaxed), 1);
    assert!(!weak.is_live());
    assert!(!weak.invalidate());
}

struct ParityState {
    phase: u8,
    region: RetainedRegion,
    edit: TextEdit,
    rewind: Rewind,
    root_views: Arc<AtomicUsize>,
}

fn parity_view(s: &ParityState, _: &mut Cx<ParityState>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    col()
        .size(400.0, 240.0)
        .child(
            s.region
                .view("status", |s: &ParityState, _| {
                    if s.phase == 0 {
                        row().key("status-body").size(400.0, 40.0).child(
                            el().key("badge-a")
                                .size(80.0, 24.0)
                                .fill(Color::WHITE)
                                .focusable(true)
                                .transition(Transition::opacity()),
                        )
                    } else {
                        row()
                            .key("status-body")
                            .size(400.0, 40.0)
                            .child(
                                el().key("badge-b")
                                    .size(90.0, 24.0)
                                    .fill(Color::WHITE)
                                    .transition(Transition::opacity()),
                            )
                            .child(
                                el().key("pill-c")
                                    .size(50.0, 24.0)
                                    .fill(Color::WHITE)
                                    .transition(Transition::opacity()),
                            )
                    }
                })
                .size(400.0, 40.0),
        )
        .child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("composer")
                .size(300.0, 32.0)
                .on_edit(|s: &mut ParityState| &mut s.edit),
        )
}

#[test]
fn identical_focus_exit_and_rewind_frames_vs_full_rebuild() {
    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            ParityState {
                phase: 0,
                region: RetainedRegion::new(),
                edit: TextEdit::new("hello"),
                rewind: Rewind::new(),
                root_views: Arc::clone(&views),
            },
            parity_view,
            (400.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, tx| {
            tx.record_rewind(Some(&s.rewind));
            tx.focus("composer", true);
        });
        rt.frame(1.0 / 60.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, views_full) = make();
    let base_iso_views = views_iso.load(Ordering::Relaxed);
    let base_full_views = views_full.load(Ordering::Relaxed);
    assert_eq!(focused_key(&rt_iso).as_deref(), Some("composer"));
    assert_eq!(focused_key(&rt_full).as_deref(), Some("composer"));

    // Animated transition swapping `badge-a` -> `badge-b` + `pill-c` while sibling `composer` keeps focus.
    rt_iso.update_retained(|s, tx| {
        s.phase = 1;
        tx.animated();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.phase = 1;
        tx.animated();
    });

    for step in 0..20 {
        rt_iso.frame(1.0 / 60.0);
        rt_full.frame(1.0 / 60.0);
        assert_eq!(
            focused_key(&rt_iso),
            focused_key(&rt_full),
            "focused key diverged at step {step}"
        );
    }

    assert_eq!(
        views_iso.load(Ordering::Relaxed),
        base_iso_views,
        "isolated splice must skip root view() while sibling composer holds focus"
    );
    assert_eq!(
        views_full.load(Ordering::Relaxed),
        base_full_views + 1,
        "control runtime runs root view()"
    );
    assert_eq!(rt_iso.retained_stats().splices, 1);

    let clip_iso = rt_iso.state.rewind.freeze();
    let clip_full = rt_full.state.rewind.freeze();
    assert_eq!(clip_iso.len(), clip_full.len());
    assert!(clip_iso.len() >= 20);
    for k in 0..clip_iso.len() {
        let mut f_iso: Vec<_> = clip_iso
            .frame(k)
            .into_iter()
            .map(|(id, shot)| (clip_iso.name(id).to_owned(), id, shot))
            .collect();
        let mut f_full: Vec<_> = clip_full
            .frame(k)
            .into_iter()
            .map(|(id, shot)| (clip_full.name(id).to_owned(), id, shot))
            .collect();
        f_iso.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        f_full.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        assert_eq!(f_iso, f_full, "Rewind frame {k} differed between isolated splice and full rebuild");
    }

    // Focusing a node INSIDE the dirty region automatically falls back to full rebuild, matching control.
    let (mut rt_in_iso, views_in_iso) = make();
    let (mut rt_in_full, views_in_full) = make();
    rt_in_iso.update(|_, tx| tx.focus("badge-a", true));
    rt_in_full.update(|_, tx| tx.focus("badge-a", true));
    rt_in_iso.frame(1.0 / 60.0);
    rt_in_full.frame(1.0 / 60.0);
    let before = views_in_iso.load(Ordering::Relaxed);

    rt_in_iso.update_retained(|s, tx| {
        s.phase = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt_in_full.update(|s, tx| {
        s.phase = 1;
        tx.instant();
    });
    rt_in_iso.frame(1.0 / 60.0);
    rt_in_full.frame(1.0 / 60.0);
    // Full fallback rebuild + `settle_reads_and_focus` re-measure after focus rescue activates
    // `composer`'s `.on_edit` (`edit.focused = true`), matching control `rt_in_full`.
    assert_eq!(views_in_iso.load(Ordering::Relaxed), before + 2);
    assert_eq!(views_in_iso.load(Ordering::Relaxed), views_in_full.load(Ordering::Relaxed));
    assert_eq!(
        rt_in_iso.retained_stats().last_fallback,
        Some(RetainedFallbackReason::FocusOrIme)
    );
    assert_eq!(focused_key(&rt_in_iso), focused_key(&rt_in_full));
}

struct VerifyState {
    label: String,
    theme: Provided<&'static str>,
    region: RetainedRegion,
    root_views: Arc<AtomicUsize>,
    region_builds: Arc<AtomicUsize>,
}

fn verify_view(s: &VerifyState, cx: &mut Cx<VerifyState>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    let builds = Arc::clone(&s.region_builds);
    cx.provide(&s.theme, |_| {
        col().size(240.0, 60.0).child(
            s.region
                .view("themed", move |s: &VerifyState, cx: &mut Cx<VerifyState>| {
                    builds.fetch_add(1, Ordering::Relaxed);
                    let mode = cx.provided::<&'static str>().map_or("none", |p| *p);
                    text(format!("{mode}:{}", s.label)).key("themed-label").size(240.0, 30.0)
                })
                .size(240.0, 30.0),
        )
    })
}

#[test]
fn provided_scope_explicit_debug_verify_and_hot_struct_sizes() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136);

    let root_views = Arc::new(AtomicUsize::new(0));
    let region_builds = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        VerifyState {
            label: "v1".into(),
            theme: Provided::new("dark"),
            region: RetainedRegion::new(),
            root_views: Arc::clone(&root_views),
            region_builds: Arc::clone(&region_builds),
        },
        verify_view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(crate::memo::MemoVerifyMode::WARN);
    rt.frame(0.0);
    assert_eq!(
        find_el(&rt.elements(), "themed-label").and_then(|e| e.text.as_deref()),
        Some("dark:v1")
    );
    assert!(rt.verify_retained_regions().is_empty());

    // Isolated splice preserves captured `Provided` scope.
    rt.update_retained(|s, tx| {
        s.label = "v2".into();
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 1);
    assert_eq!(
        find_el(&rt.elements(), "themed-label").and_then(|e| e.text.as_deref()),
        Some("dark:v2")
    );
    assert!(rt.verify_retained_regions().is_empty());

    // Mutate state WITHOUT calling `invalidate()`: automatic frame does NOT run root or region
    // (metrics stay clean), while explicit `verify_retained_regions()` reports the stale region.
    let commits_before = rt.stats.commits;
    let rebuilds_before = rt.stats.rebuilds;
    let builds_before = region_builds.load(Ordering::Relaxed);
    rt.state.label = "uninvalidated".into();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits_before);
    assert_eq!(root_views.load(Ordering::Relaxed), 1);
    assert_eq!(region_builds.load(Ordering::Relaxed), builds_before);

    let warnings = rt.verify_retained_regions();
    assert_eq!(rt.stats.commits, commits_before, "verify must not commit");
    assert_eq!(rt.stats.rebuilds, rebuilds_before, "verify must not increment rebuilds");
    #[cfg(debug_assertions)]
    assert_eq!(warnings.len(), 1, "expected 1 stale warning, got {warnings:?}");
    #[cfg(not(debug_assertions))]
    assert!(warnings.is_empty());
}

#[test]
fn retained_region_reading_a11y_active_splices_without_fallback_and_rebuilds_on_toggle() {
    struct S { tick: u32, read_a11y: bool, region: RetainedRegion, root_views: Arc<AtomicUsize> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        col().size(220.0, 40.0).child(el().key("host").size(220.0, 40.0).retained(&s.region, |s: &S, cx| {
            let label = if s.read_a11y { format!("{}:{}", s.tick, cx.a11y_active()) } else { format!("{}:skip", s.tick) };
            text(label).key("a11y-label")
        }))
    }

    let root_views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        S { tick: 0, read_a11y: false, region: RetainedRegion::new(), root_views: Arc::clone(&root_views) },
        view,
        (220.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.core().commit.a11y_view(), None);
    let label = |rt: &Runtime<S>| find_el(&rt.elements(), "a11y-label").and_then(|e| e.text.as_deref()).map(str::to_owned);

    // First retained splice calls `cx.a11y_active()`: splices without fallback and records `Some(false)`.
    rt.update_retained(|s, tx| { s.tick = 1; s.read_a11y = true; tx.instant(); s.region.invalidate(); });
    rt.frame(1.0 / 60.0);
    assert_eq!((root_views.load(Ordering::Relaxed), rt.retained_stats().splices, rt.retained_stats().fallbacks), (1, 1, 0));
    assert_eq!((rt.core().commit.a11y_view(), label(&rt).as_deref()), (Some(false), Some("1:false")));

    // Activating a11y invalidates via `a11y_view_changed()`, rebuilding so the region observes `true`.
    rt.core_mut().a11y_activate("Window");
    rt.frame(1.0 / 60.0);
    assert_eq!((root_views.load(Ordering::Relaxed), rt.core().commit.a11y_view(), label(&rt).as_deref()), (2, Some(true), Some("1:true")));

    // Subsequent retained splice while a11y stays active splices cleanly with `cx.a11y_active() == true`.
    rt.update_retained(|s, tx| { s.tick = 2; tx.instant(); s.region.invalidate(); });
    rt.frame(1.0 / 60.0);
    assert_eq!((root_views.load(Ordering::Relaxed), rt.retained_stats().splices, rt.retained_stats().fallbacks), (2, 2, 0));
    assert_eq!(label(&rt).as_deref(), Some("2:true"));

    // Deactivating a11y invalidates again and returns the region to `false`.
    rt.core_mut().a11y_deactivate();
    rt.frame(1.0 / 60.0);
    assert_eq!((root_views.load(Ordering::Relaxed), rt.core().commit.a11y_view(), label(&rt).as_deref()), (3, Some(false), Some("2:false")));
}
