use std::cell::Cell;

use super::*;
use crate::window::{WakeEvent, WindowHandle};
use crate::{App, AppSpec, Cx, El, Env, Runtime, Tx, WindowSpec, col, el, memo, region};

#[test]
fn orientations_bitflags_combine_intersect_and_truncate() {
    assert!(Orientations::NONE.is_empty());
    assert_eq!(Orientations::NONE.bits(), 0);
    assert_eq!(Orientations::default(), Orientations::ALL);

    let portrait_and_left = Orientations::PORTRAIT | Orientations::LANDSCAPE_LEFT;
    assert!(!portrait_and_left.is_empty());
    assert!(portrait_and_left.contains(Orientations::PORTRAIT));
    assert!(portrait_and_left.contains(Orientations::LANDSCAPE_LEFT));
    assert!(!portrait_and_left.contains(Orientations::LANDSCAPE_RIGHT));
    assert!(portrait_and_left.intersects(Orientations::LANDSCAPE));
    assert!(!portrait_and_left.contains(Orientations::LANDSCAPE));

    assert_eq!(
        Orientations::LANDSCAPE,
        Orientations::LANDSCAPE_LEFT | Orientations::LANDSCAPE_RIGHT
    );
    assert_eq!(
        Orientations::ALL_BUT_UPSIDE_DOWN,
        Orientations::PORTRAIT | Orientations::LANDSCAPE
    );
    assert_eq!(
        Orientations::ALL,
        Orientations::ALL_BUT_UPSIDE_DOWN | Orientations::PORTRAIT_UPSIDE_DOWN
    );
    assert_eq!(
        Orientations::ALL.without(Orientations::PORTRAIT_UPSIDE_DOWN),
        Orientations::ALL_BUT_UPSIDE_DOWN
    );
    assert_eq!(
        Orientations::ALL & Orientations::LANDSCAPE,
        Orientations::LANDSCAPE
    );

    let mut mask = Orientations::PORTRAIT;
    mask |= Orientations::LANDSCAPE_RIGHT;
    assert_eq!(mask, Orientations::PORTRAIT | Orientations::LANDSCAPE_RIGHT);
    mask &= Orientations::LANDSCAPE;
    assert_eq!(mask, Orientations::LANDSCAPE_RIGHT);

    assert_eq!(Orientations::from_bits_truncate(0xff), Orientations::ALL);
    assert_eq!(Orientations::from_bits_truncate(0xf0), Orientations::NONE);
}

#[test]
fn screen_edges_bitflags_combine_intersect_and_truncate() {
    assert!(ScreenEdges::NONE.is_empty());
    assert_eq!(ScreenEdges::default(), ScreenEdges::NONE);
    assert_eq!(
        ScreenEdges::ALL,
        ScreenEdges::TOP | ScreenEdges::LEFT | ScreenEdges::BOTTOM | ScreenEdges::RIGHT
    );

    let mut edges = ScreenEdges::BOTTOM;
    edges |= ScreenEdges::TOP;
    assert!(edges.contains(ScreenEdges::BOTTOM));
    assert!(edges.intersects(ScreenEdges::TOP | ScreenEdges::LEFT));
    assert_eq!(edges.without(ScreenEdges::TOP), ScreenEdges::BOTTOM);
    edges &= ScreenEdges::BOTTOM;
    assert_eq!(edges, ScreenEdges::BOTTOM);
    assert_eq!(ScreenEdges::from_bits_truncate(0xff), ScreenEdges::ALL);
}

#[test]
fn system_chrome_defaults_builders_equality_and_diffs() {
    let default = SystemChrome::default();
    assert_eq!(default, SystemChrome::new());
    assert_eq!(default.orientations, None);
    assert!(!default.status_bar_hidden);
    assert_eq!(default.status_bar_style, StatusBarStyle::Auto);
    assert!(!default.home_indicator_auto_hidden);
    assert_eq!(default.deferred_system_gesture_edges, ScreenEdges::NONE);
    assert!(!default.diff(default).any());

    let viewer = SystemChrome::new()
        .orientations(Orientations::ALL)
        .status_bar_hidden(true)
        .status_bar_style(StatusBarStyle::Light)
        .home_indicator_auto_hidden(true)
        .deferred_system_gesture_edges(ScreenEdges::BOTTOM);
    assert_eq!(viewer.orientations, Some(Orientations::ALL));
    assert!(viewer.status_bar_hidden);
    assert_eq!(viewer.status_bar_style, StatusBarStyle::Light);
    assert!(viewer.home_indicator_auto_hidden);
    assert_eq!(viewer.deferred_system_gesture_edges, ScreenEdges::BOTTOM);

    let full_diff = default.diff(viewer);
    assert!(full_diff.any());
    assert!(full_diff.orientations);
    assert!(full_diff.status_bar);
    assert!(full_diff.home_indicator);
    assert!(full_diff.deferred_edges);

    let style_only = default.status_bar_style(StatusBarStyle::Dark);
    assert_eq!(
        default.diff(style_only),
        SystemChromeDiff {
            orientations: false,
            status_bar: true,
            home_indicator: false,
            deferred_edges: false,
        }
    );

    let orient_only = default.orientations(Orientations::PORTRAIT);
    assert_eq!(
        default.diff(orient_only),
        SystemChromeDiff {
            orientations: true,
            status_bar: false,
            home_indicator: false,
            deferred_edges: false,
        }
    );
    assert_eq!(orient_only.default_orientations(), default);

    let home_only = default.home_indicator_auto_hidden(true);
    assert_eq!(
        default.diff(home_only),
        SystemChromeDiff {
            orientations: false,
            status_bar: false,
            home_indicator: true,
            deferred_edges: false,
        }
    );

    let edges_only = default.deferred_system_gesture_edges(ScreenEdges::LEFT | ScreenEdges::RIGHT);
    assert_eq!(
        default.diff(edges_only),
        SystemChromeDiff {
            orientations: false,
            status_bar: false,
            home_indicator: false,
            deferred_edges: true,
        }
    );
}

#[test]
fn system_chrome_packed_u16_round_trips_every_variant() {
    assert_eq!(SystemChrome::default().to_packed_u16(), 0);
    assert_eq!(SystemChrome::from_packed_u16(0), SystemChrome::default());

    let orientation_cases = [
        None,
        Some(Orientations::NONE),
        Some(Orientations::PORTRAIT),
        Some(Orientations::PORTRAIT_UPSIDE_DOWN),
        Some(Orientations::LANDSCAPE_LEFT),
        Some(Orientations::LANDSCAPE_RIGHT),
        Some(Orientations::LANDSCAPE),
        Some(Orientations::ALL_BUT_UPSIDE_DOWN),
        Some(Orientations::ALL),
    ];
    let style_cases = [
        StatusBarStyle::Auto,
        StatusBarStyle::Light,
        StatusBarStyle::Dark,
    ];
    let edge_cases = [
        ScreenEdges::NONE,
        ScreenEdges::TOP,
        ScreenEdges::LEFT,
        ScreenEdges::BOTTOM,
        ScreenEdges::RIGHT,
        ScreenEdges::TOP | ScreenEdges::BOTTOM,
        ScreenEdges::ALL,
    ];

    for orientations in orientation_cases {
        for status_bar_hidden in [false, true] {
            for status_bar_style in style_cases {
                for home_indicator_auto_hidden in [false, true] {
                    for deferred_system_gesture_edges in edge_cases {
                        let chrome = SystemChrome {
                            orientations,
                            status_bar_hidden,
                            status_bar_style,
                            home_indicator_auto_hidden,
                            deferred_system_gesture_edges,
                        };
                        let packed = chrome.to_packed_u16();
                        assert_eq!(packed & 0xe000, 0, "top 3 bits stay reserved for atomic flags");
                        assert_eq!(SystemChrome::from_packed_u16(packed), chrome);
                        assert_eq!(SystemChrome::from_packed_u16(packed | 0x8000), chrome);
                    }
                }
            }
        }
    }
}

#[test]
fn runtime_tx_cx_and_handle_track_system_chrome_state_and_deduplicate() {
    fn view(_: &(), cx: &mut Cx<()>) -> crate::El {
        let chrome = cx.system_chrome();
        let label = if chrome.status_bar_hidden { "hidden" } else { "shown" };
        el().key(label).size(100.0, 100.0)
    }

    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    rt.frame(0.0);
    assert_eq!(rt.system_chrome(), SystemChrome::default());
    assert!(rt.find("shown").is_some());
    assert_eq!(rt.core_mut().take_system_chrome_change(), None);

    // Repeating default via Tx does not queue a redundant platform update.
    assert!(!rt.update_if(|_, tx| {
        tx.set_system_chrome(SystemChrome::default());
        false
    }));
    assert_eq!(rt.core_mut().take_system_chrome_change(), None);

    // Updating via Tx latches last-call-wins and reports through Runtime::system_chrome + Cx.
    let fullscreen_media = SystemChrome::new()
        .orientations(Orientations::ALL)
        .status_bar_hidden(true)
        .status_bar_style(StatusBarStyle::Light)
        .home_indicator_auto_hidden(true);
    let portrait_locked = SystemChrome::new()
        .orientations(Orientations::PORTRAIT)
        .status_bar_hidden(false)
        .status_bar_style(StatusBarStyle::Dark);

    rt.update(|_, tx| {
        tx.set_system_chrome(portrait_locked);
        tx.set_system_chrome(fullscreen_media);
    });
    assert_eq!(rt.system_chrome(), fullscreen_media);
    assert_eq!(rt.core_mut().take_system_chrome_change(), Some(fullscreen_media));
    assert_eq!(rt.core_mut().take_system_chrome_change(), None);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("hidden").is_some());

    // Changing and reverting before the host drains cancels the pending update cleanly.
    rt.update_if(|_, tx| {
        tx.set_system_chrome(portrait_locked);
        false
    });
    assert_eq!(rt.system_chrome(), portrait_locked);
    rt.update_if(|_, tx| {
        tx.set_system_chrome(fullscreen_media);
        false
    });
    assert_eq!(rt.system_chrome(), fullscreen_media);
    assert_eq!(rt.core_mut().take_system_chrome_change(), None);

    // Direct headless Runtime setter returns whether state changed and marks view dirty.
    assert!(!rt.set_system_chrome(fullscreen_media));
    assert!(rt.set_system_chrome(portrait_locked));
    assert_eq!(rt.system_chrome(), portrait_locked);
    assert_eq!(rt.core_mut().take_system_chrome_change(), Some(portrait_locked));
    rt.frame(2.0 / 60.0);
    assert!(rt.find("shown").is_some());

    // Merging two Tx values keeps the later call and preserves earlier calls against default.
    let mut base = Tx::default();
    base.set_system_chrome(fullscreen_media);
    let mut later = Tx::default();
    later.set_system_chrome(portrait_locked);
    crate::runtime::action::merge(&mut base, later);
    assert_eq!(
        base.cold().and_then(|cold| cold.system_chrome),
        Some(portrait_locked)
    );
    crate::runtime::action::merge(&mut base, Tx::default());
    assert_eq!(
        base.cold().and_then(|cold| cold.system_chrome),
        Some(portrait_locked)
    );

    // WindowHandle tracks latest requested state and queues WakeEvent::SystemChrome in order.
    let handle = WindowHandle::new("viewer");
    assert_eq!(handle.system_chrome(), SystemChrome::default());
    handle.seed_system_chrome(portrait_locked);
    assert_eq!(handle.system_chrome(), portrait_locked);
    handle.set_system_chrome(fullscreen_media);
    assert_eq!(handle.system_chrome(), fullscreen_media);
    // Late seed never overwrites an explicit handle call.
    handle.seed_system_chrome(SystemChrome::default());
    assert_eq!(handle.system_chrome(), fullscreen_media);
    let queued = handle.take_headless();
    assert!(matches!(queued[..], [WakeEvent::SystemChrome(0, c)] if c == fullscreen_media));

    // Closed handle drops new system_chrome updates.
    handle.mark_closed(None);
    handle.set_system_chrome(portrait_locked);
    assert_eq!(handle.system_chrome(), fullscreen_media);

    // App and WindowSpec builders wire initial system_chrome cleanly.
    let app = App::new(AppSpec::new("Media", (390.0, 844.0), || (), |_, _| el()))
        .system_chrome(fullscreen_media);
    assert_eq!(app.system_chrome, fullscreen_media);
    let spec = WindowSpec::new(
        "media",
        AppSpec::new("Media", (390.0, 844.0), || (), |_, _| el()),
    )
    .system_chrome(portrait_locked);
    assert_eq!(spec.app.system_chrome, portrait_locked);
}

#[test]
fn memo_and_region_rebuild_when_system_chrome_changes_leaving_unrelated_memos_cached() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    struct S {
        tick: u32,
        memo_builds: Cell<u32>,
        region_builds: Cell<u32>,
        static_builds: Cell<u32>,
        seen_memo: Cell<SystemChrome>,
        seen_region: Cell<SystemChrome>,
    }

    fn count_real_build(counter: &Cell<u32>) {
        if !crate::memo::is_verifying() {
            counter.set(counter.get() + 1);
        }
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let chrome_memo = memo("chrome-memo", 0u32, || {
            s.memo_builds.set(s.memo_builds.get() + 1);
            let chrome = cx.system_chrome();
            s.seen_memo.set(chrome);
            let key = if chrome.status_bar_hidden { "m-hidden" } else { "m-shown" };
            col().child(el().key(key).size(10.0, 10.0))
        });
        let chrome_region = region("chrome-region", || {
            count_real_build(&s.region_builds);
            let chrome = cx.system_chrome();
            s.seen_region.set(chrome);
            let key = if chrome.home_indicator_auto_hidden { "r-auto-hide" } else { "r-visible" };
            col().child(el().key(key).size(10.0, 10.0))
        });
        let static_memo = memo("chrome-static", 0u32, || {
            s.static_builds.set(s.static_builds.get() + 1);
            col().child(el().key("static-inner").size(10.0, 10.0))
        });
        col()
            .key(format!("root-{}", s.tick))
            .child(chrome_memo)
            .child(chrome_region)
            .child(static_memo)
    }

    struct Seeded {
        fullscreen: SystemChrome,
    }

    fn seeded_view(s: &Seeded, cx: &mut Cx<Seeded>) -> El {
        memo("seeded-chrome", 0u32, || {
            let key = if cx.system_chrome() == s.fullscreen { "seeded-ok" } else { "seeded-miss" };
            col().child(el().key(key).size(10.0, 10.0))
        })
    }

    let warnings_before = crate::memo::region_warnings().len();
    let mut rt = Runtime::new(
        S {
            tick: 0,
            memo_builds: Cell::new(0),
            region_builds: Cell::new(0),
            static_builds: Cell::new(0),
            seen_memo: Cell::new(SystemChrome::default()),
            seen_region: Cell::new(SystemChrome::default()),
        },
        view,
        (200.0, 100.0),
        Env::default(),
    );

    rt.frame(0.0);
    assert_eq!(
        (rt.state.memo_builds.get(), rt.state.region_builds.get(), rt.state.static_builds.get()),
        (1, 1, 1)
    );
    assert_eq!(rt.state.seen_memo.get(), SystemChrome::default());
    assert_eq!(rt.state.seen_region.get(), SystemChrome::default());
    assert!(rt.find("m-shown").is_some());
    assert!(rt.find("r-visible").is_some());

    // Unrelated root rebuild reuses all three memos/regions.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        (rt.state.memo_builds.get(), rt.state.region_builds.get(), rt.state.static_builds.get()),
        (1, 1, 1)
    );

    // Repeating the current preferences is a no-op.
    assert!(!rt.set_system_chrome(SystemChrome::default()));
    rt.frame(2.0 / 60.0);
    assert_eq!(
        (rt.state.memo_builds.get(), rt.state.region_builds.get(), rt.state.static_builds.get()),
        (1, 1, 1)
    );

    // Runtime::set_system_chrome invalidates ONLY scopes that read Cx::system_chrome().
    let fullscreen = SystemChrome::new()
        .orientations(Orientations::ALL)
        .status_bar_hidden(true)
        .status_bar_style(StatusBarStyle::Light)
        .home_indicator_auto_hidden(true);
    assert!(rt.set_system_chrome(fullscreen));
    rt.frame(3.0 / 60.0);
    assert_eq!(
        (rt.state.memo_builds.get(), rt.state.region_builds.get(), rt.state.static_builds.get()),
        (2, 2, 1)
    );
    assert_eq!(rt.state.seen_memo.get(), fullscreen);
    assert_eq!(rt.state.seen_region.get(), fullscreen);
    assert!(rt.find("m-hidden").is_some());
    assert!(rt.find("r-auto-hide").is_some());

    // Tx::set_system_chrome also updates the live cell and invalidates reading scopes only.
    let portrait = SystemChrome::new()
        .orientations(Orientations::PORTRAIT)
        .status_bar_hidden(false)
        .status_bar_style(StatusBarStyle::Dark)
        .home_indicator_auto_hidden(false);
    rt.update(|_, tx| tx.set_system_chrome(portrait));
    rt.frame(4.0 / 60.0);
    assert_eq!(
        (rt.state.memo_builds.get(), rt.state.region_builds.get(), rt.state.static_builds.get()),
        (3, 3, 1)
    );
    assert_eq!(rt.state.seen_memo.get(), portrait);
    assert_eq!(rt.state.seen_region.get(), portrait);
    assert!(rt.find("m-shown").is_some());
    assert!(rt.find("r-visible").is_some());
    assert_eq!(
        crate::memo::region_warnings().len(),
        warnings_before,
        "system_chrome read must not warn in region"
    );

    // Seeding initial host preferences keeps Cx::system_chrome() in sync before frame 1.
    let mut seeded = Runtime::new(
        Seeded { fullscreen },
        seeded_view,
        (200.0, 100.0),
        Env::default(),
    );
    seeded.core_mut().seed_system_chrome(fullscreen);
    seeded.frame(0.0);
    assert!(seeded.find("seeded-ok").is_some());
}
