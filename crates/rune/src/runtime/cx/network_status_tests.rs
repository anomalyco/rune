//! Headless runtime and memo tests for [`Cx::network_status`], [`Runtime::set_network_status`],
//! and [`App::on_network_change`].

use std::cell::Cell;
use std::rc::Rc;

use crate::{App, AppSpec, Cx, El, Env, NetworkKind, NetworkStatus, Runtime, col, el, memo, region, text};

#[test]
fn network_status_defaults_to_unknown_and_unread_views_stay_clean() {
    struct State {
        views: Cell<u32>,
    }

    fn view(s: &State, _cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        el().size(40.0, 20.0)
    }

    let mut rt = Runtime::new(
        State { views: Cell::new(0) },
        view,
        (120.0, 80.0),
        Env::default(),
    );
    assert_eq!(rt.network_status(), NetworkStatus::UNKNOWN);
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);

    // Identical value is a no-op.
    assert!(!rt.set_network_status(NetworkStatus::UNKNOWN));
    assert!(!rt.needs_commit());

    // Real transition updates Runtime::network_status() without dirtying a view that never read it.
    assert!(rt.set_network_status(NetworkStatus::OFFLINE));
    assert_eq!(rt.network_status(), NetworkStatus::OFFLINE);
    assert!(!rt.needs_commit());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 1, "view that never read cx.network_status() must not rebuild");

    // Non-canonical offline status normalizes to OFFLINE and deduplicates.
    let mut dirty_offline = NetworkStatus::new(false, true, true, NetworkKind::Wifi);
    dirty_offline.expensive = true;
    dirty_offline.constrained = true;
    dirty_offline.kind = NetworkKind::Wifi;
    assert!(!rt.set_network_status(dirty_offline));
    assert_eq!(rt.network_status(), NetworkStatus::OFFLINE);
}

#[test]
fn cx_network_status_tracks_reads_in_views_memos_and_regions() {
    struct State {
        memo_builds: Rc<Cell<u32>>,
        static_memo_builds: Rc<Cell<u32>>,
        region_builds: Rc<Cell<u32>>,
    }

    fn count_real_build(counter: &Cell<u32>) {
        if !crate::memo::is_verifying() {
            counter.set(counter.get() + 1);
        }
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let memo_builds = Rc::clone(&s.memo_builds);
        let static_memo_builds = Rc::clone(&s.static_memo_builds);
        let region_builds = Rc::clone(&s.region_builds);
        let m_net = memo("net-memo", 0u32, || {
            count_real_build(&memo_builds);
            let net = cx.network_status();
            text(if net.is_online() { "online" } else { "offline" })
        });
        let m_static = memo("net-static", 0u32, || {
            count_real_build(&static_memo_builds);
            text("static")
        });
        let r_net = region("net-region", || {
            count_real_build(&region_builds);
            let net = cx.network_status();
            col().child(el().key(if net.is_metered() { "metered" } else { "unmetered" }).size(20.0, 20.0))
        });
        col().size(200.0, 100.0).child(m_net).child(m_static).child(r_net)
    }

    let memo_builds = Rc::new(Cell::new(0));
    let static_memo_builds = Rc::new(Cell::new(0));
    let region_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State {
            memo_builds: Rc::clone(&memo_builds),
            static_memo_builds: Rc::clone(&static_memo_builds),
            region_builds: Rc::clone(&region_builds),
        },
        view,
        (200.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!((memo_builds.get(), static_memo_builds.get(), region_builds.get()), (1, 1, 1));
    assert!(rt.find("unmetered").is_some());

    // Transition to offline invalidates net-memo and net-region while leaving net-static cached.
    assert!(rt.set_network_status(NetworkStatus::OFFLINE));
    assert!(rt.needs_commit());
    rt.frame(1.0 / 60.0);
    assert_eq!(memo_builds.get(), 2);
    assert_eq!(static_memo_builds.get(), 1, "unrelated memo must stay cached");
    assert_eq!(region_builds.get(), 2);

    // Transition to metered cellular invalidates net-memo and net-region again.
    let cell = NetworkStatus::new(true, true, false, NetworkKind::Cellular);
    assert!(rt.set_network_status(cell));
    rt.frame(2.0 / 60.0);
    assert_eq!(memo_builds.get(), 3);
    assert_eq!(static_memo_builds.get(), 1);
    assert_eq!(region_builds.get(), 3);
    assert!(rt.find("metered").is_some());
}

#[test]
fn on_network_change_fires_only_on_real_transitions() {
    #[derive(Default)]
    struct State {
        events: Vec<NetworkStatus>,
        live_ticks: u32,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let net = cx.network_status();
        el().key(format!("{}-{:?}-{}", net.online, net.kind, s.events.len())).size(40.0, 20.0)
    }

    let spec = AppSpec::new("NetHook", (200.0, 120.0), State::default, view);
    let mut rt = App::new(spec)
        .on_network_change(|s, status, tx| {
            s.events.push(status);
            if status.is_online() {
                s.live_ticks += 1;
            }
            tx.instant();
        })
        .headless_runtime((200.0, 120.0), Env::default());

    rt.frame(0.0);
    assert!(rt.state.events.is_empty());

    // Same as default UNKNOWN -> does NOT fire.
    assert!(!rt.set_network_status(NetworkStatus::UNKNOWN));
    assert!(rt.state.events.is_empty());

    // UNKNOWN -> OFFLINE -> fires once.
    assert!(rt.set_network_status(NetworkStatus::OFFLINE));
    assert_eq!(rt.state.events, [NetworkStatus::OFFLINE]);
    assert_eq!(rt.state.live_ticks, 0);

    // Duplicate OFFLINE (including dirty offline flags) -> does NOT fire.
    assert!(!rt.set_network_status(NetworkStatus::OFFLINE));
    let mut dirty_offline = NetworkStatus::new(false, true, false, NetworkKind::Cellular);
    dirty_offline.expensive = true;
    dirty_offline.kind = NetworkKind::Cellular;
    assert!(!rt.set_network_status(dirty_offline));
    assert_eq!(rt.state.events.len(), 1);

    // OFFLINE -> Wi-Fi -> fires once.
    let wifi = NetworkStatus::online_with(NetworkKind::Wifi);
    assert!(rt.set_network_status(wifi));
    assert_eq!(rt.state.events, [NetworkStatus::OFFLINE, wifi]);
    assert_eq!(rt.state.live_ticks, 1);

    // Wi-Fi -> Wi-Fi (constrained Low Data Mode toggled) -> fires once.
    let constrained_wifi = NetworkStatus::new(true, false, true, NetworkKind::Wifi);
    assert!(rt.set_network_status(constrained_wifi));
    assert_eq!(rt.state.events, [NetworkStatus::OFFLINE, wifi, constrained_wifi]);
    assert_eq!(rt.state.live_ticks, 2);

    // Duplicate constrained Wi-Fi -> does NOT fire.
    assert!(!rt.set_network_status(constrained_wifi));
    assert_eq!(rt.state.events.len(), 3);

    rt.frame(1.0 / 60.0);
    assert!(rt.find("true-Wifi-3").is_some());
}

#[test]
fn on_network_change_works_with_panic_recovery() {
    #[derive(Default)]
    struct State {
        seen: Vec<NetworkStatus>,
    }

    let spec = AppSpec::new("NetPanic", (160.0, 80.0), State::default, |_, _| el().size(10.0, 10.0));
    let mut rt = App::new(spec)
        .recover_panics(true)
        .on_network_change(|s, status, _| {
            if status.is_offline() {
                panic!("boom on offline");
            }
            s.seen.push(status);
        })
        .headless_runtime((160.0, 80.0), Env::default());

    rt.frame(0.0);
    assert!(rt.set_network_status(NetworkStatus::OFFLINE));
    assert_eq!(rt.panic_report().map(crate::PanicReport::phase), Some(crate::PanicPhase::Handler));
    assert_eq!(rt.network_status(), NetworkStatus::OFFLINE);
    assert!(rt.state.seen.is_empty());
}

#[test]
fn notify_network_path_change_bumps_generation_and_fires_hook_without_dirtying_view() {
    #[derive(Default)]
    struct State {
        views: Cell<u32>,
        seen: Vec<NetworkStatus>,
    }
    impl State {
        fn view(&self, cx: &mut Cx<Self>) -> El {
            self.views.set(self.views.get() + 1);
            let _ = cx.network_status();
            el().size(40.0, 20.0)
        }
    }

    let spec = AppSpec::new("NetPath", (120.0, 80.0), State::default, State::view);
    let mut rt = App::new(spec)
        .on_network_change(|s, status, tx| {
            s.seen.push(status);
            tx.live_only();
        })
        .headless_runtime((120.0, 80.0), Env::default());
    rt.frame(0.0);
    assert_eq!(rt.network_path_generation(), 0);
    assert_eq!(rt.state.views.get(), 1);

    let wifi = NetworkStatus::online_with(NetworkKind::Wifi);
    assert!(rt.set_network_status(wifi));
    assert_eq!(rt.network_path_generation(), 1);
    assert_eq!(rt.state.seen, [wifi]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);

    // Duplicate set_network_status is still a no-op.
    assert!(!rt.set_network_status(wifi));
    assert_eq!(rt.network_path_generation(), 1);
    assert_eq!(rt.state.seen.len(), 1);

    // Same-kind path change bumps generation and fires on_network_change without rebuilding the view.
    rt.notify_network_path_change();
    assert_eq!(rt.network_path_generation(), 2);
    assert_eq!(rt.network_status(), wifi);
    assert_eq!(rt.state.seen, [wifi, wifi]);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.views.get(), 2);

    // Watch-snapshot delivery deduplicates equal/stale generations and accepts same-kind advances.
    assert!(!rt.with_scoped_driver(|core, app| core.apply_network_watch_snapshot(app, wifi, 1)));
    assert_eq!(rt.state.seen.len(), 2);
    assert!(!rt.with_scoped_driver(|core, app| core.apply_network_watch_snapshot(app, wifi, 1)));
    assert!(rt.with_scoped_driver(|core, app| core.apply_network_watch_snapshot(app, wifi, 2)));
    assert_eq!(rt.network_path_generation(), 3);
    assert_eq!(rt.state.seen, [wifi, wifi, wifi]);
    assert!(!rt.with_scoped_driver(|core, app| core.apply_network_watch_snapshot(app, wifi, 1)));
    assert_eq!(rt.state.seen.len(), 3);
}
