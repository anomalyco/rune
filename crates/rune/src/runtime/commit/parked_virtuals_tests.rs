use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use super::RECENT_VIRTUALS_CAP;
use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, Tracked, col, el, region_with, text};

thread_local! {
    static KEY_CALLS: Cell<usize> = const { Cell::new(0) };
    static HEIGHT_CALLS: Cell<usize> = const { Cell::new(0) };
}

fn instant_update<S>(rt: &mut Runtime<S>, f: impl FnOnce(&mut S)) {
    rt.update(|s, tx| {
        tx.instant();
        f(s);
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn virtual_list_retained_across_tab_switch_and_flushed_on_rest_and_clear_memo() {
    struct App {
        tab: u8,
        version: u64,
        count_a: usize,
        tick: u32,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let _ = s.tick;
        let body = if s.tab == 0 {
            col().key("scroll-a").size(400.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("rows-a").w_full().growth(GrowthSpec::default())
                    .virtual_rows(
                        s.count_a,
                        40.0,
                        |_: &App, i| {
                            KEY_CALLS.set(KEY_CALLS.get() + 1);
                            Cow::Owned(format!("a-{i}"))
                        },
                        |_: &App, i| el().w_full().h(if i == 0 { 96.0 } else { 40.0 }),
                    )
                    .virtual_rows_version(s.version),
            )
        } else {
            col().key("scroll-b").size(400.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("rows-b").w_full().growth(GrowthSpec::default())
                    .virtual_rows(
                        40,
                        32.0,
                        |_: &App, i| Cow::Owned(format!("b-{i}")),
                        |_: &App, _| el().w_full().h(32.0),
                    )
                    .virtual_rows_version(0u64),
            )
        };
        col().key("root").w_full().h_full().child(body)
    }

    KEY_CALLS.set(0);
    let mut rt = Runtime::new(
        App { tab: 0, version: 1, count_a: 120, tick: 0 },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.commit.virtuals["root/scroll-a/rows-a"].height("a-0"), 96.0);
    assert_eq!(KEY_CALLS.get(), 120);

    // Switch A -> B: A leaves live `virtuals` and moves into `recent_virtuals`.
    instant_update(&mut rt, |s| s.tab = 1);
    assert!(!rt.commit.virtuals.contains_key("root/scroll-a/rows-a"));
    assert!(rt.commit.recent_virtuals.contains_key("root/scroll-a/rows-a"));

    // Switch B -> A: A is restored with zero key re-collection and preserves measured height!
    KEY_CALLS.set(0);
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(KEY_CALLS.get(), 0, "warm return with matching version must skip 0..count key scan");
    assert_eq!(rt.commit.virtuals["root/scroll-a/rows-a"].height("a-0"), 96.0);
    assert!(rt.commit.recent_virtuals.contains_key("root/scroll-b/rows-b"));

    // Viewport width resize while on B invalidates stale measured heights on return, while still keeping keys.
    instant_update(&mut rt, |s| s.tab = 1);
    rt.set_viewport((520.0, 200.0), 1.0);
    rt.frame(1.0 / 60.0);
    KEY_CALLS.set(0);
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(KEY_CALLS.get(), 0, "keys remain reused even when measured heights invalidate on resize");
    // Row 0 is mounted so it immediately re-measures to 96.0; unmounted rows were cleared cleanly.
    assert_eq!(rt.commit.virtuals["root/scroll-a/rows-a"].height("a-0"), 96.0);

    // Row count change while unmounted cleanly re-keys without crashing or stale length.
    instant_update(&mut rt, |s| s.tab = 1);
    instant_update(&mut rt, |s| {
        s.count_a = 80;
        s.tab = 0;
    });
    assert_eq!(rt.commit.virtuals["root/scroll-a/rows-a"].keys.len(), 80);

    // rest() flushes all parked virtual tables.
    instant_update(&mut rt, |s| s.tab = 1);
    assert!(rt.commit.recent_virtuals.len() >= 1);
    rt.rest();
    assert_eq!(rt.commit.recent_virtuals.len(), 0, "rest() flushes recent_virtuals");

    // clear_memo() (hot reload / font change) also flushes parked virtual tables.
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(rt.commit.recent_virtuals.len(), 1);
    rt.commit.clear_memo();
    assert_eq!(rt.commit.recent_virtuals.len(), 0, "clear_memo() flushes recent_virtuals");
}

#[test]
fn recent_virtuals_lru_caps_at_16_and_releases_stored_row_resources_on_park() {
    struct App {
        tab: usize,
        held: Rc<()>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let held = s.held.clone();
        let rows = (0..25).map(move |i| {
            let r = el().key(format!("r{i}")).w_full().h(30.0);
            if i == 24 {
                let held = held.clone();
                r.on_press(move |_: &mut App| { let _ = &held; })
            } else {
                r
            }
        });
        col().key("root").size(200.0, 120.0).child(
            col().key(format!("s-{}", s.tab)).size(200.0, 120.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("list").w_full().growth(GrowthSpec::default()).virtualize(30.0).children(rows),
            ),
        )
    }

    let mut rt = Runtime::new(App { tab: 0, held: Rc::new(()) }, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(Rc::strong_count(&rt.state.held), 2, "live tab stores offscreen row holding Rc");

    for t in 1..=(RECENT_VIRTUALS_CAP + 4) {
        instant_update(&mut rt, |s| s.tab = t);
        // Only the currently live tab (not any parked tab!) may hold `s.held`.
        assert_eq!(
            Rc::strong_count(&rt.state.held),
            2,
            "parked virtual lists must drop selection.stored immediately (tab {t})"
        );
    }
    assert_eq!(rt.commit.recent_virtuals.len(), RECENT_VIRTUALS_CAP);
    assert!(!rt.commit.recent_virtuals.contains_key("root/s-0/list"), "oldest tab evicted");
    assert!(!rt.commit.recent_virtuals.contains_key("root/s-3/list"), "4th oldest evicted");
    assert!(rt.commit.recent_virtuals.contains_key("root/s-4/list"), "5th oldest retained");
}

#[test]
fn sync_known_heights_skips_when_unchanged_and_invalidates_on_version_tracked_width_and_append() {
    struct App {
        tab: u8,
        rows: usize,
        h_ver: u64,
        k_ver: u64,
        base_h: f32,
        extra: Tracked<f32>,
        unrelated: u32,
        use_version: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let body = if s.tab == 0 {
            col().key("scroll").w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                region_with("list-reg", (s.rows, s.h_ver, s.k_ver, s.use_version), || {
                    let mut list = col().w_full().growth(GrowthSpec::default())
                        .virtual_rows(
                            s.rows,
                            40.0,
                            |_: &App, i| Cow::Owned(format!("r{i}")),
                            |s: &App, _| el().w_full().h(s.base_h + *s.extra),
                        )
                        .virtual_rows_version(s.k_ver)
                        .virtual_rows_append_only()
                        .virtual_row_heights(|s: &App, _| {
                            HEIGHT_CALLS.set(HEIGHT_CALLS.get() + 1);
                            s.base_h + *s.extra
                        });
                    if s.use_version {
                        list = list.virtual_row_heights_version(s.h_ver);
                    }
                    list
                }),
            )
        } else {
            col().key("other").size(400.0, 200.0).child(text("other"))
        };
        col().key("root").w_full().h_full().children([
            text(format!("u {}", s.unrelated)).key("u"),
            body,
        ])
    }

    HEIGHT_CALLS.set(0);
    let mut rt = Runtime::new(
        App { tab: 0, rows: 100, h_ver: 1, k_ver: 1, base_h: 50.0, extra: Tracked::new(0.0), unrelated: 0, use_version: true },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(HEIGHT_CALLS.get(), 100, "initial commit scans all 100 rows");

    // 1. Unrelated state mutation (perf-only tick) with matching heights_version -> 0 scans!
    HEIGHT_CALLS.set(0);
    rt.update(|s, _| s.unrelated += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 0, "unchanged virtual_row_heights_version must skip 0..rows scan");

    // 2. Warm tab switch A -> B -> A with unchanged version & viewport -> 0 scans on return!
    instant_update(&mut rt, |s| s.tab = 1);
    HEIGHT_CALLS.set(0);
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(HEIGHT_CALLS.get(), 0, "warm tab return with parked VirtualList and same heights_version skips scan");

    // 3. Append-only growth of 5 rows with unchanged heights_version -> queries ONLY the 5 new rows!
    HEIGHT_CALLS.set(0);
    rt.update(|s, _| s.rows = 105);
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 5, "append-only growth with unchanged heights_version scans only suffix");

    // 4. Bumping heights_version re-scans all 105 rows and updates heights!
    HEIGHT_CALLS.set(0);
    rt.update(|s, _| {
        s.base_h = 60.0;
        s.h_ver = 2;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 105, "bumping virtual_row_heights_version re-scans all rows");
    assert_eq!(rt.commit.virtuals["root/scroll/list-reg"].height("r104"), 60.0);

    // 5. Mutating a Tracked value read inside virtual_row_heights invalidates even without version bump!
    HEIGHT_CALLS.set(0);
    rt.update(|s, _| *s.extra = 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 105, "Tracked read mutation invalidates cached known heights");
    assert_eq!(rt.commit.virtuals["root/scroll/list-reg"].height("r104"), 70.0);

    // 6. Viewport width change invalidates even with unchanged heights_version!
    HEIGHT_CALLS.set(0);
    rt.set_viewport((500.0, 200.0), 1.0);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 105, "viewport width change re-scans known heights");

    // 7. Display scale change invalidates!
    HEIGHT_CALLS.set(0);
    rt.set_viewport((500.0, 200.0), 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 105, "display scale change re-scans known heights");

    // 8. Without explicit heights_version, state_unchanged scroll commit STILL skips scan!
    rt.update(|s, _| s.use_version = false);
    rt.frame(1.0 / 60.0);
    HEIGHT_CALLS.set(0);
    rt.update_if(|_, tx| {
        tx.scroll_to("scroll", 0.0, 120.0);
        false
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 0, "state_unchanged scroll commit skips scan even without explicit version");
}
