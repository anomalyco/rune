use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::{
    LazyCompleter, LazyOptions, LazySlot, LazyView, drive_slot, lazy_el, lazy_state_el,
    retry_slot, start_slot,
};
use crate::{Cx, El, Env, Runtime, Tx, WakeKey, Waker};

const FEATURE_WAKE: WakeKey = WakeKey::new(77);

fn counting_waker() -> (Waker, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&wakes);
    (
        Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }),
        wakes,
    )
}

struct FeatureApp {
    slot: LazySlot<String, &'static str>,
    pending: Vec<LazyCompleter<String, &'static str>>,
    starts: usize,
}

impl FeatureApp {
    fn new(options: LazyOptions, waker: Waker) -> Self {
        Self {
            slot: LazySlot::with_waker(options, waker),
            pending: Vec::new(),
            starts: 0,
        }
    }
}

fn feature_view(s: &FeatureApp, _: &mut Cx<FeatureApp>) -> El {
    let body = LazyView::new(&s.slot)
        .idle(|| crate::text("idle").key("status"))
        .loading(|| crate::text("loading").key("status"))
        .failed(|err| {
            crate::col()
                .child(crate::text(format!("error: {err}")).key("status"))
                .child(
                    crate::el()
                        .key("retry")
                        .size(80.0, 28.0)
                        .on_press(|s: &mut FeatureApp, tx: &mut Tx| {
                            retry_slot(&mut s.slot, FEATURE_WAKE, tx, |_, completer| {
                                s.starts += 1;
                                s.pending.push(completer);
                            });
                        }),
                )
        })
        .ready(|val| crate::text(format!("ready: {val}")).key("status"))
        .finish();
    crate::col().size(320.0, 120.0).child(body)
}

fn feature_poll(s: &mut FeatureApp, _now: f64, tx: &mut Tx) -> bool {
    drive_slot(&mut s.slot, FEATURE_WAKE, tx, |_, completer| {
        s.starts += 1;
        s.pending.push(completer);
    })
}

fn status_text(rt: &Runtime<FeatureApp>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("status"))
        .and_then(|el| el.text)
}

#[test]
fn headless_runtime_idle_loading_ready_has_zero_pending_commits_and_single_wake() {
    let (waker, wakes) = counting_waker();
    let opts = LazyOptions::default().with_deadline(Some(Duration::from_secs(2)));
    let mut rt = Runtime::new(
        FeatureApp::new(opts, waker),
        feature_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(feature_poll);

    rt.frame(0.0);
    assert_eq!(status_text(&rt).as_deref(), Some("idle"));
    assert_eq!(rt.wake_deadline(), None);

    rt.update(|s, tx| {
        let changed = start_slot(&mut s.slot, FEATURE_WAKE, tx, |_, completer| {
            s.starts += 1;
            s.pending.push(completer);
        });
        assert!(changed);
    });
    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("loading"));
    assert_eq!(rt.state.starts, 1);
    assert_eq!(rt.state.pending.len(), 1);
    assert_eq!(rt.wake_deadline(), Some(2.0));

    // While loading is in flight and before the deadline, advancing frames triggers zero commits.
    let commits_while_loading = rt.stats.commits;
    rt.frame(0.5);
    rt.frame(0.5);
    assert_eq!(rt.stats.commits, commits_while_loading);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Off-thread completion wakes once; the next frame commits Ready and disarms the deadline.
    let completer = rt.state.pending.pop().expect("in-flight completer");
    assert!(completer.resolve("math-pack".to_owned()));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("ready: math-pack"));
    assert_eq!(rt.stats.commits, commits_while_loading + 1);
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
}

#[test]
fn headless_runtime_deadline_timeout_fails_retry_recovers_and_stale_reply_is_ignored() {
    let (waker, wakes) = counting_waker();
    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(2)))
        .with_max_retries(0);
    let mut rt = Runtime::new(
        FeatureApp::new(opts, waker),
        feature_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(feature_poll);

    rt.frame(0.0);
    rt.update(|s, tx| {
        let changed = start_slot(&mut s.slot, FEATURE_WAKE, tx, |_, completer| {
            s.starts += 1;
            s.pending.push(completer);
        });
        assert!(changed);
    });
    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("loading"));
    assert_eq!(rt.wake_deadline(), Some(2.0));

    let stale_completer = rt.state.pending.pop().expect("attempt 1 completer");

    // Advance virtual clock past the 2.0 s deadline -> poll times out and transitions to Failed.
    rt.frame(2.5);
    assert_eq!(status_text(&rt).as_deref(), Some("error: lazy load timed out"));
    assert!(rt.state.slot.is_failed());
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Click the rendered retry button -> starts attempt 2 and shows Loading again.
    rt.click("retry");
    assert_eq!(status_text(&rt).as_deref(), Some("loading"));
    assert_eq!(rt.state.starts, 2);
    assert!(rt.wake_deadline().is_some());

    // Late reply from superseded attempt 1 is dropped without waking or altering state.
    assert!(!stale_completer.is_current());
    assert!(!stale_completer.resolve("stale-payload".to_owned()));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("loading"));

    // Fresh attempt 2 settles cleanly to Ready.
    let fresh_completer = rt.state.pending.pop().expect("attempt 2 completer");
    assert!(fresh_completer.is_current());
    assert!(fresh_completer.resolve("recovered".to_owned()));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);

    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("ready: recovered"));
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
}

#[test]
fn headless_runtime_bounded_auto_retry_backoff_stays_loading_without_extra_commits() {
    let (waker, wakes) = counting_waker();
    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(1)))
        .with_max_retries(1)
        .with_backoff(Duration::from_millis(500), Duration::from_secs(2));
    let mut rt = Runtime::new(
        FeatureApp::new(opts, waker),
        feature_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(feature_poll);

    rt.frame(0.0);
    rt.update(|s, tx| {
        let changed = start_slot(&mut s.slot, FEATURE_WAKE, tx, |_, completer| {
            s.starts += 1;
            s.pending.push(completer);
        });
        assert!(changed);
    });
    rt.frame(0.1);
    assert_eq!(rt.state.starts, 1);
    assert_eq!(rt.wake_deadline(), Some(1.0));

    let commits_loading = rt.stats.commits;

    // Step across the 1.0 s deadline (to t = 1.2): enters 500 ms backoff until t = 1.5, staying
    // Loading with zero extra view commits and zero premature failure wakes.
    rt.frame(1.1);
    assert!(rt.state.slot.is_loading());
    assert!(rt.state.slot.is_waiting_retry());
    assert_eq!(rt.state.starts, 1);
    assert_eq!(rt.wake_deadline(), Some(1.5));
    assert_eq!(rt.stats.commits, commits_loading);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Advance past t = 1.5 -> automatic retry launches attempt 2 without rebuilding the view.
    rt.frame(0.4);
    assert_eq!(rt.state.starts, 2);
    assert!(!rt.state.slot.is_waiting_retry());
    assert_eq!(rt.stats.commits, commits_loading);

    // Attempt 2 succeeds -> transitions Loading -> Ready with one wake and one view commit.
    let retry_completer = rt.state.pending.pop().expect("retry completer");
    assert!(retry_completer.resolve("retried-ok".to_owned()));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("ready: retried-ok"));
    assert_eq!(rt.stats.commits, commits_loading + 1);
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn lazy_el_and_lazy_state_el_only_evaluate_the_active_branch() {
    let placeholder_calls = Cell::new(0usize);
    let failed_calls = Cell::new(0usize);
    let ready_calls = Cell::new(0usize);

    let mut slot: LazySlot<u32, &'static str> = LazySlot::default();
    drop(lazy_el(
        &slot,
        || {
            placeholder_calls.set(placeholder_calls.get() + 1);
            crate::text("placeholder")
        },
        |_| {
            failed_calls.set(failed_calls.get() + 1);
            crate::text("failed")
        },
        |_| {
            ready_calls.set(ready_calls.get() + 1);
            crate::text("ready")
        },
    ));
    assert_eq!((placeholder_calls.get(), failed_calls.get(), ready_calls.get()), (1, 0, 0));

    let attempt = slot.load(0.0).started_attempt().expect("attempt");
    drop(lazy_el(
        &slot,
        || {
            placeholder_calls.set(placeholder_calls.get() + 1);
            crate::text("placeholder")
        },
        |_| {
            failed_calls.set(failed_calls.get() + 1);
            crate::text("failed")
        },
        |_| {
            ready_calls.set(ready_calls.get() + 1);
            crate::text("ready")
        },
    ));
    assert_eq!((placeholder_calls.get(), failed_calls.get(), ready_calls.get()), (2, 0, 0));

    let failed_step = slot.fail(attempt, "offline", 0.5);
    assert!(failed_step.changed);
    drop(lazy_el(
        &slot,
        || {
            placeholder_calls.set(placeholder_calls.get() + 1);
            crate::text("placeholder")
        },
        |_| {
            failed_calls.set(failed_calls.get() + 1);
            crate::text("failed")
        },
        |_| {
            ready_calls.set(ready_calls.get() + 1);
            crate::text("ready")
        },
    ));
    assert_eq!((placeholder_calls.get(), failed_calls.get(), ready_calls.get()), (2, 1, 0));

    let attempt2 = slot.retry(1.0).started_attempt().expect("attempt 2");
    let ready_step = slot.resolve(attempt2, 99);
    assert!(ready_step.changed);
    drop(lazy_state_el(
        slot.state(),
        || crate::text("idle"),
        || crate::text("loading"),
        |_| crate::text("failed"),
        |v| {
            ready_calls.set(ready_calls.get() + 1);
            crate::text(format!("{v}"))
        },
    ));
    assert_eq!((placeholder_calls.get(), failed_calls.get(), ready_calls.get()), (2, 1, 1));
}

struct GateInner<T> {
    outcome: Option<Result<T, crate::split::SplitError>>,
    waker: Option<std::task::Waker>,
}

struct GateHandle<T>(std::rc::Rc<std::cell::RefCell<GateInner<T>>>);

impl<T> Clone for GateHandle<T> {
    fn clone(&self) -> Self {
        Self(std::rc::Rc::clone(&self.0))
    }
}

impl<T> GateHandle<T> {
    fn new() -> Self {
        Self(std::rc::Rc::new(std::cell::RefCell::new(GateInner {
            outcome: None,
            waker: None,
        })))
    }

    fn complete(&self, result: Result<T, crate::split::SplitError>) {
        let waker = {
            let mut inner = self.0.borrow_mut();
            inner.outcome = Some(result);
            inner.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

struct GateFuture<T>(std::rc::Rc<std::cell::RefCell<GateInner<T>>>);

impl<T> std::future::Future for GateFuture<T> {
    type Output = Result<T, crate::split::SplitError>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let mut inner = self.0.borrow_mut();
        if let Some(res) = inner.outcome.take() {
            std::task::Poll::Ready(res)
        } else {
            inner.waker = Some(cx.waker().clone());
            std::task::Poll::Pending
        }
    }
}

fn find_a11y<'a>(node: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if node.get("key").and_then(serde_json::Value::as_str) == Some(key) {
        return Some(node);
    }
    node.get("children")?
        .as_array()?
        .iter()
        .find_map(|c| find_a11y(c, key))
}

#[test]
fn lazy_view_region_busy_and_one_shot_announcements_across_split_slot_lifecycle() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use crate::LiveRegion;
    use crate::split::{SplitError, SplitSlot, slot_with};

    struct SplitApp {
        slot: SplitSlot<&'static str>,
        tick: usize,
        role: &'static str,
    }

    let gates: Rc<RefCell<Vec<GateHandle<&'static str>>>> = Rc::new(RefCell::new(Vec::new()));
    let gates_for_entry = Rc::clone(&gates);
    let opts = LazyOptions::default().with_deadline(None).with_max_retries(0);
    let slot = slot_with(opts, move || {
        let gate = GateHandle::new();
        gates_for_entry.borrow_mut().push(gate.clone());
        GateFuture(gate.0)
    });

    fn view(s: &SplitApp, _: &mut Cx<SplitApp>) -> El {
        let region = LazyView::new(&s.slot)
            .region("settings-panel", "Settings")
            .region_role(s.role)
            .announce_failed(|err| format!("Settings failed to load: {err}"))
            .announce_ready(|val| format!("Settings loaded: {val}"))
            .placeholder(|| crate::text("Loading settings…").key("placeholder-settings"))
            .failed(|err| crate::text(format!("Failed: {err}")).key("failed-settings"))
            .ready(|val| crate::text(format!("Ready: {val}")).key("ready-settings"))
            .finish();
        crate::col()
            .size(360.0, 160.0)
            .child(
                crate::el()
                    .key("keep-focus")
                    .role("button")
                    .label("Keep Focus")
                    .focusable(true)
                    .size(100.0, 28.0)
                    .child(crate::text(format!("Tick {}", s.tick))),
            )
            .child(region)
    }

    fn poll(s: &mut SplitApp, _now: f64, tx: &mut Tx) -> bool {
        s.slot.poll(tx)
    }

    let mut rt = Runtime::new(
        SplitApp { slot, tick: 0, role: "region" },
        view,
        (360.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(poll);

    // Frame 0: placeholder while idle -> region mounted & busy, zero announcements.
    rt.frame(0.0);
    rt.focus_by_role("button", "Keep Focus");
    rt.frame(1.0 / 60.0);
    assert!(rt.take_announcements().is_empty());

    // Start load (held in GateFuture): stable region stays mounted and busy.
    rt.update(|s, tx| {
        assert!(s.slot.load(tx));
    });
    rt.frame(1.0 / 60.0);
    let el = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("settings-panel"))
        .expect("settings-panel mounted while loading");
    assert_eq!(el.role, "region");
    assert_eq!(el.label.as_deref(), Some("Settings"));
    assert!(el.busy, "settings-panel must be busy while loading");
    let loading_json = rt.accessibility_json();
    let loading_node = find_a11y(&loading_json, "settings-panel").expect("region in a11y json");
    assert_eq!(loading_node["role"], "region");
    assert_eq!(loading_node["states"], serde_json::json!(["busy"]));
    assert!(rt.take_announcements().is_empty());

    // Fail attempt 1 -> busy clears, one-shot Polite announcement fires, focus is NOT stolen.
    let g1 = gates.borrow_mut().pop().expect("gate 1");
    g1.complete(Err(SplitError::Fetch(503)));
    rt.frame(1.0 / 60.0);

    let el = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("settings-panel"))
        .expect("settings-panel mounted while failed");
    assert!(!el.busy, "busy must clear when failed");
    assert!(
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("keep-focus"))
            .is_some_and(|e| e.focused),
        "async failure must not steal keyboard focus"
    );
    let anns = rt.take_announcements();
    assert_eq!(anns.len(), 1);
    assert_eq!(anns[0].1, LiveRegion::Polite);
    assert!(anns[0].0.contains("Settings failed to load"));
    assert!(anns[0].0.contains("503"));

    // Extra commit while still failed on attempt 1 emits nothing.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.take_announcements().is_empty());

    // Retry + second failure -> announces once for attempt 2; extra commit stays silent.
    rt.update(|s, tx| {
        assert!(s.slot.retry(tx));
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("settings-panel"))
            .is_some_and(|e| e.busy)
    );
    let g2 = gates.borrow_mut().pop().expect("gate 2");
    g2.complete(Err(SplitError::Timeout));
    rt.frame(1.0 / 60.0);
    let anns2 = rt.take_announcements();
    assert_eq!(anns2.len(), 1);
    assert_eq!(anns2[0].1, LiveRegion::Polite);
    assert!(anns2[0].0.contains("Settings failed to load"));
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.take_announcements().is_empty());

    // Retry + release -> busy clears, announces Ready once, stable region key stays mounted,
    // and `.region_role("tabpanel")` overrides the role cleanly.
    rt.update(|s, tx| {
        s.role = "tabpanel";
        assert!(s.slot.retry(tx));
    });
    rt.frame(1.0 / 60.0);
    let g3 = gates.borrow_mut().pop().expect("gate 3");
    g3.complete(Ok("v2"));
    rt.frame(1.0 / 60.0);

    let ready_el = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("settings-panel"))
        .expect("settings-panel remains mounted when ready");
    assert_eq!(ready_el.role, "tabpanel");
    assert!(!ready_el.busy);
    let ready_json = rt.accessibility_json();
    let ready_node = find_a11y(&ready_json, "settings-panel").expect("region node when ready");
    assert!(ready_node.get("states").is_none(), "cleared busy must omit states");
    assert_eq!(
        rt.take_announcements(),
        vec![("Settings loaded: v2".to_owned(), LiveRegion::Polite)]
    );
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.take_announcements().is_empty());
}

#[test]
fn lazy_view_idle_branch_is_not_busy_while_placeholder_branch_is_busy() {
    struct IdleApp {
        idle_slot: LazySlot<String, &'static str>,
        placeholder_slot: LazySlot<String, &'static str>,
    }

    fn view(s: &IdleApp, _: &mut Cx<IdleApp>) -> El {
        let with_idle = LazyView::new(&s.idle_slot)
            .region("explicit-idle", "Explicit Idle")
            .idle(|| crate::text("Click to load"))
            .loading(|| crate::text("Loading…"))
            .finish();
        let with_placeholder = LazyView::new(&s.placeholder_slot)
            .region("placeholder-idle", "Pending Panel")
            .placeholder(|| crate::text("Preparing…"))
            .finish();
        crate::col()
            .size(320.0, 120.0)
            .child(with_idle)
            .child(with_placeholder)
    }

    let mut rt = Runtime::new(
        IdleApp {
            idle_slot: LazySlot::default(),
            placeholder_slot: LazySlot::default(),
        },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let els = rt.elements();
    let explicit = els
        .iter()
        .find(|e| e.key.as_deref() == Some("explicit-idle"))
        .expect("explicit-idle");
    let placeholder = els
        .iter()
        .find(|e| e.key.as_deref() == Some("placeholder-idle"))
        .expect("placeholder-idle");
    assert!(!explicit.busy, "explicit .idle(...) branch must not be busy");
    assert!(placeholder.busy, ".placeholder(...) branch while Idle must be busy");

    // Once explicit-idle starts loading, it becomes busy.
    rt.update(|s, _| {
        drop(s.idle_slot.load(0.0));
    });
    rt.frame(1.0 / 60.0);
    let explicit_loading = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("explicit-idle"))
        .expect("explicit-idle loading");
    assert!(explicit_loading.busy, "explicit .idle(...) region becomes busy once loading");
}

#[test]
fn pre_settled_frame_zero_suppresses_boot_and_replacement_slot_announces() {
    use crate::LiveRegion;

    struct MountApp {
        slot: LazySlot<String, &'static str>,
        mounted: bool,
        tick: usize,
    }

    fn view(s: &MountApp, _: &mut Cx<MountApp>) -> El {
        let mut root = crate::col().size(320.0, 120.0).child(crate::text(format!("t{}", s.tick)));
        if s.mounted {
            root = root.child(
                LazyView::new(&s.slot)
                    .region("report-panel", "Report")
                    .announce_failed_with(LiveRegion::Assertive, |err| format!("Report failed: {err}"))
                    .announce_ready(|v| format!("Report ready: {v}"))
                    .placeholder(|| crate::text("Loading…"))
                    .failed(|err| crate::text(format!("Err: {err}")))
                    .ready(|v| crate::text(v.as_str()))
                    .finish(),
            );
        }
        root
    }

    let mut pre_failed: LazySlot<String, &'static str> = LazySlot::default();
    let a1 = pre_failed.load(0.0).started_attempt().expect("attempt 1");
    assert!(pre_failed.fail(a1, "offline", 0.0).changed);

    let mut rt = Runtime::new(
        MountApp { slot: pre_failed, mounted: true, tick: 0 },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );

    // Frame 0 pre-settled: must NOT emit a boot announcement.
    rt.frame(0.0);
    assert!(rt.take_announcements().is_empty(), "pre-settled frame 0 must suppress boot announcement");

    // Subsequent commit on the same mounted node & settled attempt stays silent.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.take_announcements().is_empty());

    // Settling a fresh attempt on the same mounted region DOES announce once (Assertive).
    rt.update(|s, _| {
        let a2 = s.slot.retry(1.0).started_attempt().expect("attempt 2");
        assert!(s.slot.fail(a2, "503", 1.1).changed);
    });
    rt.frame(1.0 / 60.0);
    let anns = rt.take_announcements();
    assert_eq!(anns.len(), 1);
    assert_eq!(anns[0].1, LiveRegion::Assertive);
    assert!(anns[0].0.contains("Report failed:"));

    // Unmounting and mounting a replacement LazySlot at the same path gets a fresh NodeId, so
    // its first settlement (Attempt(1)) is NEVER suppressed by the prior unmounted node.
    rt.update(|s, _| s.mounted = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.take_announcements().is_empty());

    rt.update(|s, _| {
        let mut replacement: LazySlot<String, &'static str> = LazySlot::default();
        let rep_a1 = replacement.load(2.0).started_attempt().expect("replacement attempt 1");
        assert!(replacement.fail(rep_a1, "timeout", 2.1).changed);
        s.slot = replacement;
        s.mounted = true;
    });
    rt.frame(1.0 / 60.0);
    let rep_anns = rt.take_announcements();
    assert_eq!(rep_anns.len(), 1, "replacement slot at previously used path must announce Attempt(1)");
    assert_eq!(rep_anns[0].1, LiveRegion::Assertive);
    assert!(rep_anns[0].0.contains("timeout"));

    // Extra commit on the replacement node stays silent.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.take_announcements().is_empty());

    // Size-lock sanity checks (64-bit layout matching production).
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136);
    }
}

#[test]
fn more_than_256_mounted_settled_regions_never_repeat_announcements() {
    use crate::LiveRegion;

    const COUNT: usize = 260;

    struct ManyApp {
        slots: Vec<LazySlot<usize, &'static str>>,
        tick: usize,
    }

    fn view(s: &ManyApp, _: &mut Cx<ManyApp>) -> El {
        let mut root = crate::col().size(400.0, 400.0).child(crate::text(format!("t{}", s.tick)));
        for (idx, slot) in s.slots.iter().enumerate() {
            root = root.child(
                LazyView::new(slot)
                    .region(format!("region-{idx}"), format!("Region {idx}"))
                    .announce_ready(|v| format!("Region {v} ready"))
                    .placeholder(|| crate::text("Loading"))
                    .ready(|v| crate::text(format!("{v}")))
                    .finish(),
            );
        }
        root
    }

    let mut slots: Vec<LazySlot<usize, &'static str>> =
        (0..COUNT).map(|_| LazySlot::default()).collect();
    for slot in &mut slots {
        drop(slot.load(0.0));
    }

    let mut rt = Runtime::new(
        ManyApp { slots, tick: 0 },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.take_announcements().is_empty());

    // Settle all 260 mounted regions simultaneously on a non-initial commit.
    rt.update(|s, _| {
        for (idx, slot) in s.slots.iter_mut().enumerate() {
            let a = slot.active_attempt().expect("in-flight attempt");
            assert!(slot.resolve(a, idx).changed);
        }
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.take_announcements().is_empty(), "initial settle pass should emit announcements");

    // Repeated commits across all 260 mounted settled regions must emit ZERO repeat announcements.
    for _ in 0..3 {
        rt.update(|s, _| s.tick += 1);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.take_announcements().is_empty(),
            "260 mounted settled regions must never evict each other or re-announce"
        );
    }

    // Re-settling a single region announces ONLY that region.
    rt.update(|s, _| {
        let a2 = s.slots[0].reload(1.0).started_attempt().expect("reload attempt 2");
        assert!(s.slots[0].resolve(a2, 999).changed);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.take_announcements(),
        vec![("Region 999 ready".to_owned(), LiveRegion::Polite)]
    );

    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.take_announcements().is_empty());
}

#[test]
fn hidden_transparent_and_modal_obscured_settled_regions_do_not_announce() {
    use crate::LiveRegion;

    struct VisibilityApp {
        transparent_slot: LazySlot<String, &'static str>,
        behind_modal_slot: LazySlot<String, &'static str>,
        inside_modal_slot: LazySlot<String, &'static str>,
        modal_open: bool,
    }

    fn view(s: &VisibilityApp, _: &mut Cx<VisibilityApp>) -> El {
        let mut root = crate::col()
            .size(360.0, 200.0)
            .child(
                crate::col().opacity(0.0).child(
                    LazyView::new(&s.transparent_slot)
                        .region("transparent-panel", "Transparent")
                        .announce_failed(|err| format!("Transparent failed: {err}"))
                        .placeholder(|| crate::text("Loading transparent"))
                        .failed(|err| crate::text(format!("{err}")))
                        .finish(),
                ),
            )
            .child(
                LazyView::new(&s.behind_modal_slot)
                    .region("bg-panel", "Background")
                    .announce_failed(|err| format!("Background failed: {err}"))
                    .placeholder(|| crate::text("Loading background"))
                    .failed(|err| crate::text(format!("{err}")))
                    .finish(),
            );
        if s.modal_open {
            root = root.child(
                crate::col()
                    .key("active-dialog")
                    .role("dialog")
                    .label("Confirm")
                    .modal_trap()
                    .size(200.0, 120.0)
                    .child(
                        LazyView::new(&s.inside_modal_slot)
                            .region("modal-panel", "Dialog Details")
                            .announce_failed(|err| format!("Dialog failed: {err}"))
                            .placeholder(|| crate::text("Loading dialog"))
                            .failed(|err| crate::text(format!("{err}")))
                            .finish(),
                    ),
            );
        }
        root
    }

    let mut transparent_slot = LazySlot::default();
    let mut behind_modal_slot = LazySlot::default();
    let mut inside_modal_slot = LazySlot::default();
    drop(transparent_slot.load(0.0));
    drop(behind_modal_slot.load(0.0));
    drop(inside_modal_slot.load(0.0));

    let mut rt = Runtime::new(
        VisibilityApp {
            transparent_slot,
            behind_modal_slot,
            inside_modal_slot,
            modal_open: true,
        },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.take_announcements().is_empty());

    // Fail both the opacity(0.0) region and the modal-obscured background region: neither may
    // announce while hidden or obscured behind the active modal dialog.
    rt.update(|s, _| {
        let a_t = s.transparent_slot.active_attempt().expect("transparent attempt");
        assert!(s.transparent_slot.fail(a_t, "t-err", 0.1).changed);
        let a_b = s.behind_modal_slot.active_attempt().expect("background attempt");
        assert!(s.behind_modal_slot.fail(a_b, "bg-err", 0.1).changed);
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.take_announcements().is_empty(),
        "settled LazyView inside opacity(0.0) or behind open modal must not announce"
    );

    // A settled LazyView INSIDE the active modal dialog DOES announce once.
    rt.update(|s, _| {
        let a_m = s.inside_modal_slot.active_attempt().expect("modal attempt");
        assert!(s.inside_modal_slot.fail(a_m, "modal-err", 0.2).changed);
    });
    rt.frame(1.0 / 60.0);
    let modal_anns = rt.take_announcements();
    assert_eq!(modal_anns.len(), 1);
    assert_eq!(modal_anns[0].1, LiveRegion::Polite);
    assert!(modal_anns[0].0.contains("Dialog failed:"));
}