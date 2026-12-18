#![forbid(unsafe_code)]

//! Subprocess-isolated end-to-end test for the monotonic `USED_RETAINED_REGION` latch: verifies
//! `virtual_rows` + `memo` frames leave the latch unset, and late `RetainedRegion::new()` after
//! frame 1 cleanly mounts, performs isolated splices (`splices == 2, fallbacks == 0`), and
//! unmounts with cleanup execution.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune::{Cx, El, Env, GrowthSpec, RetainedRegion, RetainedStats, Runtime, ScrollSpec, col, memo, text};

fn run_unlatched_then_late_latch_scenario() {
    let _verify = rune::memo::verify::guard_region_verify(rune::memo::MemoVerifyMode::WARN);
    assert!(
        !rune::el::used::retained_region_used(),
        "USED_RETAINED_REGION latch must start false before any RetainedRegion is created",
    );

    struct State {
        rows: usize,
        memo_ver: u64,
        region: Option<RetainedRegion>,
        show_region: bool,
        label: &'static str,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _cx: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let ver = s.memo_ver;
        let header = memo("header", ver, || {
            col().size(400.0, 32.0).child(text(format!("v{ver}")).size(400.0, 32.0))
        });
        let list = col()
            .key("list")
            .size(400.0, 240.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
                    s.rows,
                    24.0,
                    |_: &State, i| Cow::Owned(format!("r{i}")),
                    |_: &State, i| text(format!("row-{i}")).size(400.0, 24.0),
                ),
            );
        let mut root = col().size(400.0, 400.0).child(header).child(list);
        if s.show_region
            && let Some(region) = s.region.as_ref()
        {
            root = root.child(
                region
                    .view("island", |s: &State, _cx: &mut Cx<State>| {
                        text(s.label).key("island-label").size(400.0, 32.0)
                    })
                    .size(400.0, 32.0),
            );
        }
        root
    }

    // Exercise a full unlatched runtime lifecycle including `rest()` and `Drop`.
    {
        let views = Arc::new(AtomicUsize::new(0));
        let mut unlatched = Runtime::new(
            State {
                rows: 40,
                memo_ver: 1,
                region: None,
                show_region: false,
                label: "init",
                root_views: views,
            },
            view,
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        unlatched.frame(0.0);
        unlatched.update(|s, tx| {
            s.memo_ver = 2;
            tx.instant();
            tx.scroll_to_instant("list", 0.0, 120.0);
        });
        for _ in 0..8 {
            if !unlatched.frame(1.0 / 60.0) {
                break;
            }
        }
        assert!(unlatched.verify_retained_regions().is_empty());
        assert_eq!(unlatched.retained_stats(), RetainedStats::default());
        unlatched.rest();
        assert!(!rune::el::used::retained_region_used());
    }
    assert!(!rune::el::used::retained_region_used());

    // Frame 1 stays unlatched, then late `RetainedRegion::new()` mounts, splices twice, and unmounts.
    let root_views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        State {
            rows: 40,
            memo_ver: 1,
            region: None,
            show_region: false,
            label: "init",
            root_views: Arc::clone(&root_views),
        },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rune::el::used::retained_region_used());
    assert_eq!(rt.retained_stats(), RetainedStats::default());

    let region = RetainedRegion::new();
    assert!(rune::el::used::retained_region_used());
    rt.update(|s, tx| {
        s.region = Some(region);
        s.show_region = true;
        tx.instant();
    });
    for _ in 0..8 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(rt.state.region.as_ref().expect("region").is_mounted());
    assert_eq!(rt.retained_stats().mounted, 1);
    assert!(rt.verify_retained_regions().is_empty());

    let unmounts = Arc::new(AtomicUsize::new(0));
    let unmounts_cb = Arc::clone(&unmounts);
    let _sub = rt
        .state
        .region
        .as_ref()
        .expect("region")
        .on_unmount(move || {
            unmounts_cb.fetch_add(1, Ordering::Relaxed);
        })
        .expect("on_unmount must arm while mounted");

    let views_before = root_views.load(Ordering::Relaxed);
    for next_label in ["one", "two"] {
        let stale = rt.update_retained(|s, tx| {
            s.label = next_label;
            tx.instant();
            assert!(s.region.as_ref().expect("region").invalidate());
        });
        assert!(stale);
        rt.frame(1.0 / 60.0);
    }

    assert_eq!(root_views.load(Ordering::Relaxed), views_before, "root view() must be skipped");
    let stats = rt.retained_stats();
    assert_eq!(stats.splices, 2);
    assert_eq!(stats.fallbacks, 0);
    assert_eq!(stats.regions_rebuilt, 2);
    let els = rt.elements();
    assert_eq!(
        els.iter()
            .find(|e| e.key.as_deref() == Some("island-label"))
            .and_then(|e| e.text.as_deref()),
        Some("two"),
    );
    assert!(rt.verify_retained_regions().is_empty());

    rt.update(|s, tx| {
        s.show_region = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.region.as_ref().expect("region").is_mounted());
    assert_eq!(rt.retained_stats().mounted, 0);
    assert_eq!(rt.retained_stats().live_subscriptions, 0);
    assert_eq!(unmounts.load(Ordering::Relaxed), 1);
    assert!(rune::el::used::retained_region_used());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn unlatched_then_late_retained_region_splices_and_unmounts() {
    const CHILD_ENV: &str = "RUNE_RETAINED_REGION_LATCH_CHILD";
    if rune::env::var(CHILD_ENV).as_deref() == Some("1") {
        run_unlatched_then_late_latch_scenario();
        return;
    }
    let exe = std::env::current_exe().expect("current test executable");
    let out = std::process::Command::new(exe)
        .arg("--exact")
        .arg("retained_region_latch::unlatched_then_late_retained_region_splices_and_unmounts")
        .arg("--nocapture")
        .env(CHILD_ENV, "1")
        .output()
        .expect("spawn retained-region latch subprocess");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "retained-region latch subprocess failed ({:?}):\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
        out.status,
    );
}

#[cfg(target_arch = "wasm32")]
#[test]
fn unlatched_then_late_retained_region_splices_and_unmounts() {
    run_unlatched_then_late_latch_scenario();
}
