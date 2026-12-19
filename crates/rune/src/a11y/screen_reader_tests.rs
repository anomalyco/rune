//! Tests for `Cx::system_screen_reader`, `Tx::system_screen_reader`, and
//! `Runtime::{system_screen_reader, set_system_screen_reader}`.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use crate::{Cx, El, Env, RetainedRegion, Runtime, Tx, col, el, memo, text};

#[test]
fn non_reading_view_stays_clean_and_tx_defaults_to_false() {
    assert!(!Tx::default().system_screen_reader());
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx must remain <= 400 bytes, got {}",
        std::mem::size_of::<Tx>()
    );

    fn view(builds: &Arc<AtomicUsize>, _: &mut Cx<Arc<AtomicUsize>>) -> El {
        builds.fetch_add(1, Ordering::Relaxed);
        el().size(40.0, 20.0)
    }

    let builds = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(Arc::clone(&builds), view, (100.0, 60.0), Env::default());
    rt.frame(0.0);
    assert_eq!(builds.load(Ordering::Relaxed), 1);
    assert!(!rt.system_screen_reader());

    // Views that never call `Cx::system_screen_reader` incur zero rebuilds on flip.
    rt.set_system_screen_reader(true);
    assert!(rt.system_screen_reader());
    assert!(!rt.stale());
    rt.frame(1.0 / 60.0);
    assert_eq!(builds.load(Ordering::Relaxed), 1);

    rt.set_system_screen_reader(false);
    assert!(!rt.system_screen_reader());
    assert!(!rt.stale());
    rt.frame(1.0 / 60.0);
    assert_eq!(builds.load(Ordering::Relaxed), 1);
}

#[test]
fn cx_system_screen_reader_invalidates_only_reading_memos_and_tx_tracks_value() {
    struct State {
        tick: u32,
        tx_update: bool,
        tx_poll: bool,
        tx_press: bool,
        tx_assistive: bool,
        last_seen: Arc<AtomicBool>,
        outer_builds: Arc<AtomicUsize>,
        inner_builds: Arc<AtomicUsize>,
        unrelated_builds: Arc<AtomicUsize>,
        region_builds: Arc<AtomicUsize>,
        region: RetainedRegion,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let btn = el().key("sr-btn").size(60.0, 40.0).on_press(|s: &mut State, tx: &mut Tx| {
            s.tx_press = tx.system_screen_reader();
        });
        let outer = memo("sr-outer", 0u32, || {
            s.outer_builds.fetch_add(1, Ordering::Relaxed);
            el().size(40.0, 20.0).child(memo("sr-inner", 0u32, || {
                s.inner_builds.fetch_add(1, Ordering::Relaxed);
                let sr = cx.system_screen_reader();
                s.last_seen.store(sr, Ordering::Relaxed);
                el().key("sr-node").size(40.0, 20.0).child(text(if sr { "on" } else { "off" }))
            }))
        });
        let unrelated = memo("sr-unrelated", 0u32, || {
            s.unrelated_builds.fetch_add(1, Ordering::Relaxed);
            el().key("sr-static").size(40.0, 20.0).child(text("static"))
        });
        let reg = el().key("sr-rhost").size(40.0, 20.0).retained(&s.region, |s: &State, rcx| {
            memo("sr-reg-memo", 0u32, || {
                s.region_builds.fetch_add(1, Ordering::Relaxed);
                let sr = rcx.system_screen_reader();
                el().key("sr-rnode").size(40.0, 20.0).child(text(if sr { "ron" } else { "roff" }))
            })
        });
        col()
            .key("root")
            .size(200.0, 160.0)
            .child(btn)
            .child(el().key("tick").size(1.0, 1.0).child(text(s.tick.to_string())))
            .child(outer)
            .child(unrelated)
            .child(reg)
    }

    fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
        s.tx_poll = tx.system_screen_reader();
        false
    }

    let last_seen = Arc::new(AtomicBool::new(false));
    let outer_builds = Arc::new(AtomicUsize::new(0));
    let inner_builds = Arc::new(AtomicUsize::new(0));
    let unrelated_builds = Arc::new(AtomicUsize::new(0));
    let region_builds = Arc::new(AtomicUsize::new(0));
    let counts = || {
        (
            outer_builds.load(Ordering::Relaxed),
            inner_builds.load(Ordering::Relaxed),
            unrelated_builds.load(Ordering::Relaxed),
            region_builds.load(Ordering::Relaxed),
        )
    };

    let mut rt = Runtime::new(
        State {
            tick: 0,
            tx_update: false,
            tx_poll: false,
            tx_press: false,
            tx_assistive: false,
            last_seen: Arc::clone(&last_seen),
            outer_builds: Arc::clone(&outer_builds),
            inner_builds: Arc::clone(&inner_builds),
            unrelated_builds: Arc::clone(&unrelated_builds),
            region_builds: Arc::clone(&region_builds),
            region: RetainedRegion::new(),
        },
        view,
        (200.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(poll);
    rt.frame(0.0);
    assert_eq!(counts(), (1, 1, 1, 1));
    assert!(!last_seen.load(Ordering::Relaxed));
    assert!(rt.core().system_screen_reader_read());

    // Activating the accessibility tree alone does not imply an OS screen reader.
    rt.a11y_activate("Window");
    rt.update(|s, tx| {
        s.tx_assistive = tx.assistive_technology();
        s.tx_update = tx.system_screen_reader();
    });
    assert!(rt.state.tx_assistive);
    assert!(!rt.state.tx_update);
    rt.frame(1.0 / 60.0);
    assert_eq!(counts(), (1, 1, 1, 1));
    assert!(!last_seen.load(Ordering::Relaxed));

    // Unrelated root rebuild reuses all memos and replays `system_screen_reader_read`.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(counts(), (1, 1, 1, 1));
    assert!(rt.core().system_screen_reader_read());

    // Flipping `false -> true` dirties the view, updates `Tx` immediately, and rebuilds only
    // memos that read `Cx::system_screen_reader` (leaving the unrelated sibling memo cached).
    rt.set_system_screen_reader(true);
    assert!(rt.stale());
    rt.update(|s, tx| s.tx_update = tx.system_screen_reader());
    assert!(rt.state.tx_update);
    rt.frame(1.0 / 60.0);
    assert_eq!(counts(), (2, 2, 1, 2));
    assert!(last_seen.load(Ordering::Relaxed));
    assert!(rt.state.tx_poll);

    // Re-setting the same value is a no-op.
    rt.set_system_screen_reader(true);
    assert!(!rt.stale());

    // Isolated retained splice reusing `sr-reg-memo` keeps `system_screen_reader_read` latched.
    rt.update_retained(|s, _| {
        s.region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    let stats = rt.retained_stats();
    assert_eq!(
        (stats.splices, stats.fallbacks),
        (1, 0),
        "unexpected retained fallback: {:?}",
        stats.last_fallback,
    );
    assert!(rt.core().system_screen_reader_read());

    // Pointer press handler observes `Tx::system_screen_reader() == true`.
    rt.pointer_down(30.0, 20.0);
    rt.pointer_up(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.tx_press);
    assert_eq!(counts(), (2, 2, 1, 2));

    // Flipping `true -> false` rebuilds only reading memos again and updates `Tx`.
    rt.set_system_screen_reader(false);
    assert!(rt.stale());
    rt.update(|s, tx| s.tx_update = tx.system_screen_reader());
    assert!(!rt.state.tx_update);
    rt.frame(1.0 / 60.0);
    assert_eq!(counts(), (3, 3, 1, 3));
    assert!(!last_seen.load(Ordering::Relaxed));
    assert!(!rt.state.tx_poll);

    rt.pointer_down(30.0, 20.0);
    rt.pointer_up(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.tx_press);
    assert_eq!(counts(), (3, 3, 1, 3));
}

#[test]
fn retained_region_splice_latches_and_releases_system_screen_reader() {
    struct State {
        region: RetainedRegion,
        read_sr: bool,
        views: Arc<AtomicUsize>,
        panel_builds: Arc<AtomicUsize>,
        seen: Arc<AtomicBool>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        let panel = el().key("sr-only-panel").size(160.0, 40.0).retained(
            &s.region,
            |s: &State, rcx| {
                memo("sr-latched", s.read_sr, || {
                    s.panel_builds.fetch_add(1, Ordering::Relaxed);
                    let label = if s.read_sr {
                        let active = rcx.system_screen_reader();
                        s.seen.store(active, Ordering::Relaxed);
                        if active { "on" } else { "off" }
                    } else {
                        "idle"
                    };
                    el().key("sr-body").w_full().h_full().child(text(label).key("sr-lbl"))
                })
            },
        );
        col().key("root").w_full().h_full().child(panel)
    }

    let views = Arc::new(AtomicUsize::new(0));
    let panel_builds = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(AtomicBool::new(false));
    let mut rt = Runtime::new(
        State {
            region: RetainedRegion::new(),
            read_sr: false,
            views: Arc::clone(&views),
            panel_builds: Arc::clone(&panel_builds),
            seen: Arc::clone(&seen),
        },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!((views.load(Ordering::Relaxed), panel_builds.load(Ordering::Relaxed)), (1, 1));
    assert!(!rt.core().system_screen_reader_read());

    // Non-reading retained region stays clean on flip.
    rt.set_system_screen_reader(true);
    assert!(!rt.stale());
    rt.frame(1.0 / 60.0);
    assert_eq!((views.load(Ordering::Relaxed), panel_builds.load(Ordering::Relaxed)), (1, 1));

    // Retained-only splice starts reading -> latches per-region without tainting base view flag.
    rt.update_retained(|s, tx| {
        s.read_sr = true;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(2.0 / 60.0);
    assert_eq!((views.load(Ordering::Relaxed), panel_builds.load(Ordering::Relaxed)), (1, 2));
    assert_eq!((rt.retained_stats().splices, rt.retained_stats().fallbacks), (1, 0));
    assert!(seen.load(Ordering::Relaxed));
    assert!(rt.core().system_screen_reader_read());
    assert!(!rt.core().host.system_screen_reader_read);

    // Reusing the memo inside an isolated splice keeps the per-region read latched via replay.
    rt.update_retained(|s, tx| {
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(3.0 / 60.0);
    assert_eq!((views.load(Ordering::Relaxed), panel_builds.load(Ordering::Relaxed)), (1, 2));
    assert_eq!((rt.retained_stats().splices, rt.retained_stats().fallbacks), (2, 0));
    assert!(rt.core().system_screen_reader_read());

    // Flip now dirties and rebuilds so the region observes `false`.
    rt.set_system_screen_reader(false);
    assert!(rt.stale());
    rt.frame(4.0 / 60.0);
    assert_eq!((views.load(Ordering::Relaxed), panel_builds.load(Ordering::Relaxed)), (2, 3));
    assert!(!seen.load(Ordering::Relaxed));

    // Retained-only splice stops reading -> releases subscription immediately.
    rt.update_retained(|s, tx| {
        s.read_sr = false;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(5.0 / 60.0);
    assert_eq!((views.load(Ordering::Relaxed), panel_builds.load(Ordering::Relaxed)), (2, 4));
    assert_eq!((rt.retained_stats().splices, rt.retained_stats().fallbacks), (3, 0));
    assert!(!rt.core().system_screen_reader_read());

    // Subsequent flip leaves the non-reading view clean.
    rt.set_system_screen_reader(true);
    assert!(!rt.stale());
    rt.frame(6.0 / 60.0);
    assert_eq!((views.load(Ordering::Relaxed), panel_builds.load(Ordering::Relaxed)), (2, 4));
}
