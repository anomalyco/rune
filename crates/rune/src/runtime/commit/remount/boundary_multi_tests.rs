//! Parity and admission tests for scrollport-scoped multi/nested `LayoutBoundary` virtual remounts,
//! `plans.is_empty()` zero-solve short-circuit, anchored-overlay safety on empty remounts,
//! `wrap_scroll_area` (`ScrollBar`) vertical/horizontal flex-basis behavior, untouched nested
//! virtuals inside staying rows, and fail-closed cross-scrollport fallback.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::el::{GrowthSpec, col, el, row, text};
use crate::runtime::Runtime;
use crate::{Cx, El, Env, Live, ScrollSpec, Spring, TextStyle, VirtualItems};

use super::boundary_parity_tests::{DT, assert_bit_exact_parity};

struct DynamicItems {
    keys: RefCell<Vec<String>>,
    version: Cell<u64>,
}

impl DynamicItems {
    fn new(keys: Vec<String>) -> Rc<Self> {
        Rc::new(Self {
            keys: RefCell::new(keys),
            version: Cell::new(1),
        })
    }

    fn set_keys(&self, next: Vec<String>) {
        *self.keys.borrow_mut() = next;
        self.version.set(self.version.get() + 1);
    }

    fn bump_version_same_keys(&self) {
        self.version.set(self.version.get() + 1);
    }
}

impl VirtualItems for DynamicItems {
    fn version(&self) -> u64 {
        self.version.get()
    }

    fn keys(&self) -> Vec<String> {
        self.keys.borrow().clone()
    }

    fn build(&self, key: &str) -> El {
        row()
            .w_full()
            .h(22.0)
            .child(text(key.to_owned()).font(TextStyle::new(12.0, 400.0)))
    }
}

#[test]
fn empty_remount_plan_short_circuits_with_zero_taffy_solve_and_zero_multi_blocker() {
    struct App {
        items: Rc<DynamicItems>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .size(400.0, 260.0)
            .child(row().key("hdr").w_full().h(32.0).child(text("Header")))
            .child(
                col()
                    .key("vp")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        col()
                            .key("items")
                            .w_full()
                            .virtual_items(Rc::clone(&s.items) as Rc<dyn VirtualItems>),
                    ),
            )
    }

    let make = || {
        let items = DynamicItems::new(vec!["it-0".into(), "it-1".into(), "it-2".into()]);
        let mut rt = Runtime::new(
            App {
                items: Rc::clone(&items),
            },
            view,
            (400.0, 260.0),
            Env::new(true, 1.0),
        );
        rt.set_wheel_glide(false);
        (rt, items)
    };

    let (mut rt_cand, cand_items) = make();
    let (mut rt_ref, ref_items) = make();
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    // Bump `VirtualItems::version()` while keeping identical keys: `step.rs` keeps
    // `state_unchanged == true`, chooses `CommitKind::Remount`, and `remount_virtuals` produces
    // `had_eligible == true && plans.is_empty()`.
    let rebuilds0 = rt_cand.stats.rebuilds;
    let remounts0 = rt_cand.stats.remounts;
    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_blocked_multi_or_items = 0;

    cand_items.bump_version_same_keys();
    ref_items.bump_version_same_keys();
    rt_cand.frame(DT);
    rt_ref.frame(DT);

    assert_bit_exact_parity(
        &rt_cand,
        &rt_ref,
        (400.0, 260.0),
        1.0,
        "empty remount plan short-circuit",
    );
    assert_eq!(
        rt_cand.stats.rebuilds, rebuilds0,
        "must stay on Remount, not Rebuild"
    );
    assert_eq!(rt_cand.stats.remounts, remounts0 + 1);
    assert_eq!(
        rt_cand.stats.bounded_remounts, 0,
        "zero-solve empty remount must not inflate bounded_remounts"
    );
    assert_eq!(rt_cand.stats.remount_blocked_multi_or_items, 0);
    assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_empty"));
    assert_eq!(
        rt_cand.stats.layout_solver_visits, 0,
        "empty remount plan must skip Taffy solve completely"
    );
    assert_eq!(rt_cand.stats.layout_placed_nodes, 0);
}

#[test]
fn empty_remount_updates_anchored_overlay_after_scroll_with_exact_parity() {
    struct App {
        items: Rc<DynamicItems>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut rows = Vec::new();
        for i in 0..16usize {
            let mut r = row().w_full().h(28.0).child(text(format!("Line {i}")));
            if i == 4 {
                r = r.key("anchor-row");
            }
            rows.push(r);
        }
        col()
            .size(400.0, 220.0)
            .child(
                col()
                    .key("vp")
                    .w_full()
                    .h(220.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .children(rows)
                    .child(
                        col()
                            .key("items")
                            .w_full()
                            .virtual_items(Rc::clone(&s.items) as Rc<dyn VirtualItems>),
                    ),
            )
            .child(el().key("tip").size(80.0, 20.0).above("anchor-row", 4.0))
    }

    let make = || {
        let items = DynamicItems::new(vec!["k0".into(), "k1".into()]);
        let mut rt = Runtime::new(
            App {
                items: Rc::clone(&items),
            },
            view,
            (400.0, 220.0),
            Env::new(true, 1.0),
        );
        rt.set_wheel_glide(false);
        (rt, items)
    };

    let (mut rt_cand, cand_items) = make();
    let (mut rt_ref, ref_items) = make();
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    let tip_y = |rt: &Runtime<App>| {
        rt.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("tip"))
            .unwrap()
            .target[1]
    };
    let y0 = tip_y(&rt_cand);

    // Scroll so `anchor-row` shifts up, then trigger an empty remount via version bump with same keys.
    rt_cand.wheel(200.0, 100.0, -40.0);
    rt_ref.wheel(200.0, 100.0, -40.0);
    rt_cand.frame(DT);
    rt_ref.frame(DT);

    let rebuilds0 = rt_cand.stats.rebuilds;
    rt_cand.stats.remount_blocked_multi_or_items = 0;
    cand_items.bump_version_same_keys();
    ref_items.bump_version_same_keys();
    rt_cand.frame(DT);
    rt_ref.frame(DT);

    assert_eq!(rt_cand.stats.rebuilds, rebuilds0);
    assert_eq!(rt_cand.stats.remount_blocked_multi_or_items, 0);
    assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_full"));
    assert!(
        (tip_y(&rt_cand) - y0).abs() > 10.0,
        "anchored overlay must move with scrolled anchor on empty remount"
    );
    assert_bit_exact_parity(
        &rt_cand,
        &rt_ref,
        (400.0, 220.0),
        1.0,
        "empty remount with non-fitting anchored overlay",
    );
}

#[test]
fn wrapped_horizontal_grow_scroll_x_preserves_intrinsic_height_in_non_stretching_row() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let strip = row()
            .key("hstrip")
            .grow(1.0)
            .scroll_x()
            .child(el().key("wide-content").size(600.0, 44.0));
        let (_, _, outer, inner) = strip.wrap_scroll_area(("boundary_multi_tests", 2, 1));
        col().size(400.0, 200.0).child(
            row()
                .key("bar")
                .w_full()
                .items_start()
                .child(el().size(60.0, 20.0))
                .child(outer.key("hstrip-outer").child(inner)),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let nodes = &rt.core().tree.nodes;
    let outer = nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("hstrip-outer"))
        .expect("outer wrapper");
    let inner = nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("hstrip"))
        .expect("inner horizontal scrollport");
    let (outer_h, (inner_w, inner_h)) = (rt.geom().h(outer), rt.node_size(inner));
    assert!(
        (outer_h - 44.0).abs() <= 1e-3 && (inner_h - 44.0).abs() <= 1e-3,
        "wrapped .grow(1.0).scroll_x() must keep 44pt intrinsic height, got outer={} inner={}",
        outer_h,
        inner_h
    );
    assert!(
        (inner_w - 340.0).abs() <= 1e-3,
        "wrapped .grow(1.0).scroll_x() must fill remaining 340pt row width, got {}",
        inner_w
    );
}

#[test]
fn scrollport_scoped_nested_and_sibling_virtual_lists_and_items_admit_bounded_remount() {
    struct App {
        nested_items: Rc<DynamicItems>,
        sibling_items: Rc<DynamicItems>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let nested_items = Rc::clone(&s.nested_items);
        let outer_list =
            col()
                .key("outer-rows")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_overscan(0.25, 0.1)
                .virtual_rows(
                    180,
                    32.0,
                    |_: &App, i| Cow::Owned(format!("turn-{i}")),
                    move |_: &App, i| {
                        if i == 0 {
                            // Staying row holding a nested `virtual_items` container (~64pt tall).
                            col()
                                .w_full()
                                .child(el().w_full().h(20.0).child(text("Turn 0")))
                                .child(
                                    col()
                                        .key("nested-items")
                                        .w_full()
                                        .virtual_items(
                                            Rc::clone(&nested_items) as Rc<dyn VirtualItems>
                                        ),
                                )
                        } else if i == 1 {
                            // Staying row holding a nested `virtual_rows` list (`v.nested == true`):
                            // 16 rows * 24pt = 384pt spanning `y = 64..448` so a single `-120pt` scroll
                            // shifts BOTH `outer-rows` and `inner-list` mounted ranges simultaneously.
                            let inner = col()
                                .key("inner-list")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_overscan(0.25, 0.1)
                                .virtual_rows(
                                    16,
                                    24.0,
                                    |_: &App, j| Cow::Owned(format!("sub-{j}")),
                                    |_: &App, j| {
                                        row().w_full().h(24.0).child(text(format!("Nested {j}")))
                                    },
                                );
                            col().w_full().child(inner)
                        } else {
                            row()
                                .w_full()
                                .h(32.0)
                                .child(text(format!("Outer turn {i}")))
                        }
                    },
                );

        let sibling_list = col()
            .key("sib-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_overscan(0.25, 0.1)
            .virtual_rows(
                60,
                26.0,
                |_: &App, i| Cow::Owned(format!("sib-{i}")),
                |_: &App, i| row().w_full().h(26.0).child(text(format!("Sibling {i}"))),
            );

        let sibling_items = col()
            .key("sib-items")
            .w_full()
            .virtual_items(Rc::clone(&s.sibling_items) as Rc<dyn VirtualItems>);

        // Wrap the scrollport via `wrap_scroll_area` (`ScrollBar`) to exercise Part 2 + Part 3
        // together: `.grow(1.0)` on a vertical scrollport preserves `MODE_BASIS_ZERO` on inner.
        let vp = col()
            .key("shared-vp")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(sibling_items)
            .child(outer_list)
            .child(sibling_list);
        let (_, _, vp_outer, vp_inner) = vp.wrap_scroll_area(("boundary_multi_tests", 1, 1));

        col()
            .size(480.0, 320.0)
            .child(row().key("top-hdr").w_full().h(32.0).child(text("Header")))
            .child(vp_outer.child(vp_inner))
    }

    let make = || {
        let nested_items = DynamicItems::new(vec!["ni-0".into(), "ni-1".into()]);
        let sibling_items = DynamicItems::new(vec!["si-0".into(), "si-1".into()]);
        let mut rt = Runtime::new(
            App {
                nested_items: Rc::clone(&nested_items),
                sibling_items: Rc::clone(&sibling_items),
            },
            view,
            (480.0, 320.0),
            Env::new(true, 1.0),
        );
        rt.set_wheel_glide(false);
        (rt, nested_items, sibling_items)
    };

    let (mut rt_cand, cand_nested, cand_sib) = make();
    let (mut rt_ref, ref_nested, ref_sib) = make();
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    let list_range = |rt: &Runtime<App>, suffix: &str| {
        rt.core()
            .commit
            .virtuals
            .iter()
            .find(|(p, _)| p.ends_with(suffix))
            .map(|(_, v)| v.range.clone())
            .unwrap_or_else(|| panic!("missing virtual list ending with {suffix}"))
    };

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_blocked_multi_or_items = 0;
    rt_cand.stats.remount_blocked_boundary_style = 0;

    // 1. Scroll `-160.0` so BOTH `outer-rows` and `inner-list` shift mounted ranges in the same
    //    bounded remount commit while staying row 0's untouched `nested-items` moves intact.
    let mut saw_simultaneous_nested_shift = false;
    for step in 0..3 {
        let outer_before = list_range(&rt_cand, "/outer-rows");
        let inner_before = list_range(&rt_cand, "/inner-list");
        let bounded_before = rt_cand.stats.bounded_remounts;
        rt_cand.wheel(240.0, 180.0, -160.0);
        rt_ref.wheel(240.0, 180.0, -160.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (480.0, 320.0),
            1.0,
            &format!("shared scrollport multi/nested step {step}"),
        );
        let outer_after = list_range(&rt_cand, "/outer-rows");
        let inner_after = list_range(&rt_cand, "/inner-list");
        if outer_after != outer_before
            && inner_after != inner_before
            && (!rt_cand.core().commit.layout.supports_subtree_layout()
                || rt_cand.stats.bounded_remounts > bounded_before)
        {
            saw_simultaneous_nested_shift = true;
            break;
        }
    }
    assert!(
        saw_simultaneous_nested_shift,
        "outer-rows and nested inner-list must shift simultaneously in one bounded remount commit"
    );
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(rt_cand.stats.bounded_remounts > 0);
        assert_eq!(rt_cand.stats.remount_blocked_multi_or_items, 0);
        assert_eq!(rt_cand.stats.remount_blocked_boundary_style, 0);
    }

    // 2. Active `Plan::Items` (`sib-items` + `nested-items` simultaneously inside the same scrollport)
    //    must also admit `LayoutBoundary` with bit-exact parity.
    let bounded_before = rt_cand.stats.bounded_remounts;
    let remounts_before = rt_cand.stats.remounts;
    cand_sib.set_keys(vec!["si-0".into(), "si-1".into(), "si-2".into()]);
    ref_sib.set_keys(vec!["si-0".into(), "si-1".into(), "si-2".into()]);
    cand_nested.set_keys(vec!["ni-0".into(), "ni-1".into(), "ni-2".into()]);
    ref_nested.set_keys(vec!["ni-0".into(), "ni-1".into(), "ni-2".into()]);
    rt_cand.frame(DT);
    rt_ref.frame(DT);
    assert_bit_exact_parity(
        &rt_cand,
        &rt_ref,
        (480.0, 320.0),
        1.0,
        "multi Plan::Items in shared scrollport",
    );
    assert!(rt_cand.stats.remounts > remounts_before);
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > bounded_before,
            "scrollport-scoped Plan::Items must admit bounded remount: {:?}",
            rt_cand.stats
        );
        assert_eq!(rt_cand.stats.remount_blocked_multi_or_items, 0);
    }
}

#[test]
fn cross_scrollport_simultaneous_plans_fail_closed_with_exact_parity() {
    struct App {
        items_a: Rc<DynamicItems>,
        items_b: Rc<DynamicItems>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let pane_a = col()
            .key("vp-a")
            .w(240.0)
            .h_full()
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                col()
                    .key("items-a")
                    .w_full()
                    .virtual_items(Rc::clone(&s.items_a) as Rc<dyn VirtualItems>),
            );
        let pane_b = col()
            .key("vp-b")
            .w(240.0)
            .h_full()
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                col()
                    .key("items-b")
                    .w_full()
                    .virtual_items(Rc::clone(&s.items_b) as Rc<dyn VirtualItems>),
            );
        row().size(480.0, 240.0).children([pane_a, pane_b])
    }

    let make = || {
        let items_a = DynamicItems::new(vec!["a-0".into(), "a-1".into()]);
        let items_b = DynamicItems::new(vec!["b-0".into(), "b-1".into()]);
        let rt = Runtime::new(
            App {
                items_a: Rc::clone(&items_a),
                items_b: Rc::clone(&items_b),
            },
            view,
            (480.0, 240.0),
            Env::new(true, 1.0),
        );
        (rt, items_a, items_b)
    };

    let (mut rt_cand, cand_a, cand_b) = make();
    let (mut rt_ref, ref_a, ref_b) = make();
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_blocked_multi_or_items = 0;

    // Both `vp-a` and `vp-b` have active plans in the same commit -> must fail closed (`MultiOrItems`).
    cand_a.set_keys(vec!["a-0".into(), "a-1".into(), "a-2".into()]);
    ref_a.set_keys(vec!["a-0".into(), "a-1".into(), "a-2".into()]);
    cand_b.set_keys(vec!["b-0".into(), "b-1".into(), "b-2".into()]);
    ref_b.set_keys(vec!["b-0".into(), "b-1".into(), "b-2".into()]);
    rt_cand.frame(DT);
    rt_ref.frame(DT);

    assert_bit_exact_parity(
        &rt_cand,
        &rt_ref,
        (480.0, 240.0),
        1.0,
        "cross-scrollport multi-plan fail closed",
    );
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert_eq!(rt_cand.stats.bounded_remounts, 0);
        assert!(
            rt_cand.stats.remount_blocked_multi_or_items > 0,
            "active plans in two distinct scrollports must fail closed with MultiOrItems: {:?}",
            rt_cand.stats
        );
    }
}

struct ExteriorLiveApp {
    sidebar_w: Live<f32>,
    badge_h: Option<Live<f32>>,
    smoothed: bool,
}

fn exterior_live_view(s: &ExteriorLiveApp, _: &mut Cx<ExteriorLiveApp>) -> El {
    let mut sidebar = col()
        .key("sidebar")
        .w(140.0)
        .h_full()
        .child(text("Sidebar"));
    sidebar = if s.smoothed {
        sidebar.live_width(s.sidebar_w.smooth(Spring::new(0.25, 0.0)))
    } else {
        sidebar.live_width(&s.sidebar_w)
    };
    let mut hdr = row().key("hdr").w_full().h(36.0).child(sidebar);
    if let Some(badge_h) = &s.badge_h {
        hdr = hdr.child(el().key("badge").w(48.0).h(18.0).live_height(badge_h));
    }
    hdr = hdr.child(
        row()
            .key("hdr-tail")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .child(text("Header")),
    );
    let list = col()
        .key("rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            300,
            28.0,
            |_: &ExteriorLiveApp, i| Cow::Owned(format!("ext-live-{i}")),
            |_: &ExteriorLiveApp, i| row().w_full().h(28.0).child(text(format!("Row {i}"))),
        );
    col().size(520.0, 300.0).child(hdr).child(
        col()
            .key("vp")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list),
    )
}

fn make_exterior_live_rt(with_badge: bool, smoothed: bool) -> Runtime<ExteriorLiveApp> {
    let mut rt = Runtime::new(
        ExteriorLiveApp {
            sidebar_w: Live::new(140.0),
            badge_h: with_badge.then(|| Live::new(18.0)),
            smoothed,
        },
        exterior_live_view,
        (520.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.set_wheel_glide(false);
    rt
}

#[test]
fn resting_exterior_live_size_admits_bounded_remount_with_exact_parity() {
    let mut rt_cand = make_exterior_live_rt(true, false);
    let mut rt_ref = make_exterior_live_rt(true, false);
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    let remounts0 = rt_cand.stats.remounts;
    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_blocked_cross_boundary = 0;
    rt_cand.stats.remount_cross_boundary_reasons = Default::default();

    for step in 0..12 {
        rt_cand.wheel(260.0, 180.0, -120.0);
        rt_ref.wheel(260.0, 180.0, -120.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (520.0, 300.0),
            1.0,
            &format!("resting exterior live_size step {step}"),
        );
    }

    assert!(rt_cand.stats.remounts > remounts0, "must remount virtual rows");
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > 0,
            "resting exterior live_width/live_height must admit bounded remount: {:?}",
            rt_cand.stats
        );
        assert_eq!(
            rt_cand.stats.remount_cross_boundary_reasons.exterior_hazard, 0,
            "resting exterior live_size must not trigger exteriorHazard: {:?}",
            rt_cand.stats
        );
        assert_eq!(rt_cand.stats.remount_boundary_blocked_total(), 0);
    }
}

#[test]
fn active_or_unlatched_exterior_live_width_fails_closed_with_exact_parity() {
    // Case A: unlatched dirty instant `live_width` publication during scroll remount must fail
    // closed (`ExteriorHazard`), then admit bounded remounts once latched and back at rest.
    {
        let mut rt_cand = make_exterior_live_rt(false, false);
        let mut rt_ref = make_exterior_live_rt(false, false);
        rt_ref.set_remount_layout_boundary(false);
        rt_cand.frame(0.0);
        rt_ref.frame(0.0);
        while rt_cand.frame(DT) | rt_ref.frame(DT) | rt_cand.wake_deadline().is_some() | rt_ref.wake_deadline().is_some() {}

        let remounts0 = rt_cand.stats.remounts;
        rt_cand.stats.bounded_remounts = 0;
        rt_cand.stats.remount_blocked_cross_boundary = 0;
        rt_cand.stats.remount_cross_boundary_reasons = Default::default();

        for step in 0..4 {
            let next_w = 148.0 + step as f32 * 8.0;
            let dy = if step == 0 { -90.0 } else { -28.0 };
            rt_cand.state.sidebar_w.set(next_w);
            rt_ref.state.sidebar_w.set(next_w);
            rt_cand.wheel(260.0, 180.0, dy);
            rt_ref.wheel(260.0, 180.0, dy);
            rt_cand.frame(DT);
            rt_ref.frame(DT);
            assert_bit_exact_parity(
                &rt_cand,
                &rt_ref,
                (520.0, 300.0),
                1.0,
                &format!("unlatched dirty exterior live_width step {step}"),
            );
        }

        assert!(rt_cand.stats.remounts > remounts0, "unlatched case must remount");
        if rt_cand.core().commit.layout.supports_subtree_layout() {
            assert_eq!(
                rt_cand.stats.bounded_remounts, 0,
                "unlatched exterior live_width must fail closed: {:?}",
                rt_cand.stats
            );
            assert!(
                rt_cand.stats.remount_cross_boundary_reasons.exterior_hazard > 0,
                "expected exteriorHazard for unlatched live_width: {:?}",
                rt_cand.stats
            );
        }

        // Once latched and back at rest, subsequent scrolls admit bounded remounts again.
        let remounts1 = rt_cand.stats.remounts;
        rt_cand.stats.bounded_remounts = 0;
        rt_cand.stats.remount_cross_boundary_reasons = Default::default();
        for step in 0..8 {
            rt_cand.wheel(260.0, 180.0, -150.0);
            rt_ref.wheel(260.0, 180.0, -150.0);
            rt_cand.frame(DT);
            rt_ref.frame(DT);
            assert_bit_exact_parity(
                &rt_cand,
                &rt_ref,
                (520.0, 300.0),
                1.0,
                &format!("post-latch resting exterior live_width step {step}"),
            );
        }
        assert!(rt_cand.stats.remounts > remounts1);
        if rt_cand.core().commit.layout.supports_subtree_layout() {
            assert!(
                rt_cand.stats.bounded_remounts > 0,
                "settled instant live_width must re-admit bounded remount: {:?}",
                rt_cand.stats
            );
            assert_eq!(rt_cand.stats.remount_cross_boundary_reasons.exterior_hazard, 0);
        }
    }

    // Case B: active smoothed `live_width` spring (`live_size_springs == true` with `Bound::seen`
    // already caught up) must fail closed (`ExteriorHazard`), then re-admit once settled.
    {
        let mut rt_cand = make_exterior_live_rt(false, true);
        let mut rt_ref = make_exterior_live_rt(false, true);
        rt_ref.set_remount_layout_boundary(false);
        rt_cand.frame(0.0);
        rt_ref.frame(0.0);
        while rt_cand.frame(DT) | rt_ref.frame(DT) | rt_cand.wake_deadline().is_some() | rt_ref.wake_deadline().is_some() {}

        rt_cand.state.sidebar_w.set(196.0);
        rt_ref.state.sidebar_w.set(196.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert!(
            rt_cand.core().frame.live_size_springs,
            "smoothed exterior live_width spring must be active mid-flight"
        );

        let remounts0 = rt_cand.stats.remounts;
        rt_cand.stats.bounded_remounts = 0;
        rt_cand.stats.remount_blocked_cross_boundary = 0;
        rt_cand.stats.remount_cross_boundary_reasons = Default::default();

        for step in 0..4 {
            assert!(
                rt_cand.core().frame.live_size_springs,
                "spring should remain active during step {step}"
            );
            rt_cand.wheel(260.0, 180.0, -300.0);
            rt_ref.wheel(260.0, 180.0, -300.0);
            rt_cand.frame(DT);
            rt_ref.frame(DT);
            assert_bit_exact_parity(
                &rt_cand,
                &rt_ref,
                (520.0, 300.0),
                1.0,
                &format!("active spring exterior live_width step {step}"),
            );
        }

        assert!(rt_cand.stats.remounts > remounts0, "spring case must remount");
        if rt_cand.core().commit.layout.supports_subtree_layout() {
            assert_eq!(
                rt_cand.stats.bounded_remounts, 0,
                "active live_width spring must fail closed: {:?}",
                rt_cand.stats
            );
            assert!(
                rt_cand.stats.remount_cross_boundary_reasons.exterior_hazard > 0,
                "expected exteriorHazard while live_width spring runs: {:?}",
                rt_cand.stats
            );
        }

        while rt_cand.frame(DT) | rt_ref.frame(DT) | rt_cand.wake_deadline().is_some() | rt_ref.wake_deadline().is_some() {}
        assert!(
            !rt_cand.core().frame.live_size_springs,
            "smoothed live_width spring must settle"
        );

        let remounts1 = rt_cand.stats.remounts;
        rt_cand.stats.bounded_remounts = 0;
        rt_cand.stats.remount_cross_boundary_reasons = Default::default();
        for step in 0..8 {
            rt_cand.wheel(260.0, 180.0, -150.0);
            rt_ref.wheel(260.0, 180.0, -150.0);
            rt_cand.frame(DT);
            rt_ref.frame(DT);
            assert_bit_exact_parity(
                &rt_cand,
                &rt_ref,
                (520.0, 300.0),
                1.0,
                &format!("settled spring exterior live_width step {step}"),
            );
        }
        assert!(rt_cand.stats.remounts > remounts1);
        if rt_cand.core().commit.layout.supports_subtree_layout() {
            assert!(
                rt_cand.stats.bounded_remounts > 0,
                "settled smoothed live_width must re-admit bounded remount: {:?}",
                rt_cand.stats
            );
            assert_eq!(rt_cand.stats.remount_cross_boundary_reasons.exterior_hazard, 0);
        }
    }
}

#[test]
fn empty_remount_admits_resting_exterior_live_size_while_protected_roles_fail_closed() {
    #[derive(Clone, Copy)]
    enum Placement {
        ExteriorResting,
        AncestorSpine,
        Scrollport,
        InteriorRow,
    }

    struct LiveItems {
        keys: Vec<String>,
        version: Cell<u64>,
        live_w: Option<Live<f32>>,
    }

    impl VirtualItems for LiveItems {
        fn version(&self) -> u64 {
            self.version.get()
        }

        fn keys(&self) -> Vec<String> {
            self.keys.clone()
        }

        fn build(&self, key: &str) -> El {
            let mut r = row()
                .w_full()
                .h(22.0)
                .child(text(key.to_owned()).font(TextStyle::new(12.0, 400.0)));
            if key == "it-0"
                && let Some(lw) = &self.live_w
            {
                r = r.live_width(lw);
            }
            r
        }
    }

    struct App {
        items: Rc<LiveItems>,
        live_w: Live<f32>,
        placement: Placement,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut sidebar = col().key("sidebar").w(120.0).h_full().child(text("Side"));
        if matches!(s.placement, Placement::ExteriorResting) {
            sidebar = sidebar.live_width(&s.live_w);
        }
        let mut vp = col()
            .key("vp")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                col()
                    .key("items")
                    .w_full()
                    .virtual_items(Rc::clone(&s.items) as Rc<dyn VirtualItems>),
            );
        if matches!(s.placement, Placement::Scrollport) {
            vp = vp.live_width(&s.live_w);
        }
        let mut shell = col().key("shell").w_full().grow(1.0).min_h(0.0).child(vp);
        if matches!(s.placement, Placement::AncestorSpine) {
            shell = shell.live_width(&s.live_w);
        }
        col()
            .size(420.0, 260.0)
            .child(row().key("hdr").w_full().h(32.0).child(sidebar).child(text("Header")))
            .child(shell)
    }

    for (label, placement, expected_kind) in [
        ("exterior-resting", Placement::ExteriorResting, "remount_empty"),
        ("ancestor-spine", Placement::AncestorSpine, "remount_full"),
        ("scrollport", Placement::Scrollport, "remount_full"),
        ("interior-row", Placement::InteriorRow, "remount_full"),
    ] {
        let make = || {
            let init_w = if matches!(placement, Placement::ExteriorResting) { 120.0 } else { 420.0 };
            let live_w = Live::new(init_w);
            let items = Rc::new(LiveItems {
                keys: vec!["it-0".into(), "it-1".into(), "it-2".into()],
                version: Cell::new(1),
                live_w: matches!(placement, Placement::InteriorRow).then(|| live_w.clone()),
            });
            let mut rt = Runtime::new(
                App {
                    items: Rc::clone(&items),
                    live_w,
                    placement,
                },
                view,
                (420.0, 260.0),
                Env::new(true, 1.0),
            );
            rt.set_wheel_glide(false);
            (rt, items)
        };

        let (mut rt_cand, cand_items) = make();
        let (mut rt_ref, ref_items) = make();
        rt_ref.set_remount_layout_boundary(false);
        rt_cand.frame(0.0);
        rt_ref.frame(0.0);
        while rt_cand.frame(DT) | rt_ref.frame(DT) {}

        let rebuilds0 = rt_cand.stats.rebuilds;
        let remounts0 = rt_cand.stats.remounts;
        rt_cand.stats.bounded_remounts = 0;

        cand_items.version.set(cand_items.version.get() + 1);
        ref_items.version.set(ref_items.version.get() + 1);
        rt_cand.frame(DT);
        rt_ref.frame(DT);

        assert_bit_exact_parity(&rt_cand, &rt_ref, (420.0, 260.0), 1.0, label);
        assert_eq!(rt_cand.stats.rebuilds, rebuilds0, "{label}: must stay on Remount");
        assert_eq!(rt_cand.stats.remounts, remounts0 + 1, "{label}: expected 1 remount");
        assert_eq!(rt_cand.stats.bounded_remounts, 0, "{label}: empty remount must not bump bounded_remounts");
        assert_eq!(
            rt_cand.stats.layout_commit_kind,
            Some(expected_kind),
            "{label}: unexpected layout_commit_kind"
        );
        if expected_kind == "remount_empty" {
            assert_eq!(rt_cand.stats.layout_solver_visits, 0, "{label}: must skip Taffy solve");
        }
    }
}
