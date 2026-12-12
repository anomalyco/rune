//! Parity and admission tests for scrollport-scoped multi/nested `LayoutBoundary` virtual remounts,
//! `plans.is_empty()` zero-solve short-circuit, untouched nested virtuals inside staying rows,
//! `wrap_scroll_area` (`ScrollBar`) definite flex-basis preservation, and fail-closed cross-scrollport
//! fallback.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::el::{GrowthSpec, col, row, text};
use crate::runtime::Runtime;
use crate::{Cx, El, Env, ScrollSpec, TextStyle, VirtualItems};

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
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                80,
                30.0,
                |_: &(), i| Cow::Owned(format!("r-{i}")),
                |_: &(), i| {
                    row()
                        .w_full()
                        .h(30.0)
                        .child(text(format!("Row {i}")).font(TextStyle::new(13.0, 400.0)))
                },
            );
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
                    .child(list),
            )
    }

    let mut rt_cand = Runtime::new((), view, (400.0, 260.0), Env::new(true, 1.0));
    let mut rt_ref = Runtime::new((), view, (400.0, 260.0), Env::new(true, 1.0));
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.set_wheel_glide(false);
    rt_ref.set_wheel_glide(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    // Trigger a virtual-only remount pass with no window change (`had_eligible && plans.is_empty()`).
    for rt in [&mut rt_cand, &mut rt_ref] {
        rt.core_mut().commit.set_state_unchanged(true);
        rt.core_mut().commit.watch.cause = crate::runtime::CommitWhy::VIRTUAL;
        rt.core_mut().commit.dirty = true;
    }
    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_blocked_multi_or_items = 0;
    let remounts0 = rt_cand.stats.remounts;

    rt_cand.frame(DT);
    rt_ref.frame(DT);

    assert_bit_exact_parity(
        &rt_cand,
        &rt_ref,
        (400.0, 260.0),
        1.0,
        "empty remount plan short-circuit",
    );
    assert_eq!(rt_cand.stats.remounts, remounts0 + 1);
    assert_eq!(rt_cand.stats.bounded_remounts, 1);
    assert_eq!(rt_cand.stats.remount_blocked_multi_or_items, 0);
    assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_bounded"));
    assert_eq!(
        rt_cand.stats.layout_solver_visits, 0,
        "empty remount plan must skip Taffy solve completely"
    );
    assert_eq!(rt_cand.stats.layout_placed_nodes, 0);
}

#[test]
fn scrollport_scoped_nested_and_sibling_virtual_lists_and_items_admit_bounded_remount() {
    struct App {
        nested_items: Rc<DynamicItems>,
        sibling_items: Rc<DynamicItems>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let nested_items = Rc::clone(&s.nested_items);
        let outer_list = col()
            .key("outer-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                180,
                32.0,
                |_: &App, i| Cow::Owned(format!("turn-{i}")),
                move |_: &App, i| {
                    if i == 0 {
                        // Staying row holding a nested `virtual_items` container.
                        col().w_full().child(text("Turn 0")).child(
                            col()
                                .key("nested-items")
                                .w_full()
                                .virtual_items(Rc::clone(&nested_items) as Rc<dyn VirtualItems>),
                        )
                    } else if i == 1 {
                        // Staying row holding a nested `virtual_rows` list (`v.nested == true`).
                        let inner = col()
                            .key("inner-list")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                60,
                                24.0,
                                |_: &App, j| Cow::Owned(format!("sub-{j}")),
                                |_: &App, j| {
                                    row().w_full().h(24.0).child(text(format!("Nested {j}")))
                                },
                            );
                        col().w_full().child(text("Turn 1")).child(inner)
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

        // Also wrap the scrollport via `wrap_scroll_area` (`ScrollBar`) to exercise Part 2 + Part 3
        // together: `.grow(1.0)` must preserve `MODE_BASIS_ZERO` on the inner scrollport.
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

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_blocked_multi_or_items = 0;
    rt_cand.stats.remount_blocked_boundary_style = 0;

    // 1. Scroll the shared scrollport so outer `virtual_rows` + nested `virtual_rows` remount while
    //    staying row 0's untouched nested `virtual_items` moves intact as a `ReusedSpan`.
    for step in 0..6 {
        rt_cand.wheel(240.0, 180.0, -36.0);
        rt_ref.wheel(240.0, 180.0, -36.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (480.0, 320.0),
            1.0,
            &format!("shared scrollport multi/nested step {step}"),
        );
    }
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > 0,
            "nested/sibling virtuals inside ScrollBar-wrapped scrollport must admit bounded remount: {:?}",
            rt_cand.stats
        );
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
