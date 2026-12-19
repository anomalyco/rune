//! Residency, warm-unpark, and focus-callback eviction tests for detached `PARKED` `LayoutStore` slots.

#![forbid(unsafe_code)]

use super::MIN_PARK_LEN;
use super::tests::{TabState, step_both, tab_view};
use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, el, memo, text_input};

#[test]
fn parked_slots_stay_resident_across_unrelated_commits_warm_unpark_and_evict() {
    let init = |use_memo| TabState {
        use_memo,
        active_tab: 0,
        tab_outer_ver: 0,
        tick: 0,
        inert: false,
    };
    let mut rt_m = Runtime::new(init(true), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(init(false), tab_view, (480.0, 360.0), Env::new(true, 1.0));
    step_both(&mut rt_m, &mut rt_f, 0.0, "init-0", |_| {});
    assert_eq!(rt_m.commit.layout.parked_count(), 0);

    // Park Tab 0 by switching to Tab 1.
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "park-0", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 1;
        });
    });
    let parked_nodes = rt_m.commit.memo_reuse.parked.total_nodes();
    assert!(parked_nodes >= MIN_PARK_LEN);
    assert_eq!(rt_m.commit.layout.parked_count(), parked_nodes);
    assert_eq!(rt_m.commit.layout.staged_parked_count(), 0);
    assert!(rt_m.commit.memo_reuse.parked.all_slots_parked_in(&rt_m.commit.layout));

    // Several unrelated commits on Tab 1 leave Tab 0's PARKED slots resident and intact.
    for i in 0..4u32 {
        step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, &format!("unrelated-{i}"), |rt| {
            rt.update(|s, tx| {
                tx.instant();
                s.tick += 1;
            });
        });
        assert_eq!(rt_m.commit.layout.parked_count(), parked_nodes);
        assert!(rt_m.commit.memo_reuse.parked.all_slots_parked_in(&rt_m.commit.layout));
    }

    // Warm unpark Tab 0 -> splices cleanly with exact tree parity while parking Tab 1.
    let cap_before = rt_m.commit.layout.storage_stats().slot_capacity;
    let splices_before = rt_m.commit.memo_reuse.parked.splice_count();
    step_both(&mut rt_m, &mut rt_f, 1.0 / 60.0, "warm-unpark-0", |rt| {
        rt.update(|s, tx| {
            tx.instant();
            s.active_tab = 0;
        });
    });
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices_before + 1);
    assert!(rt_m.commit.layout.storage_stats().slot_capacity <= cap_before);
    assert_eq!(
        rt_m.commit.layout.parked_count(),
        rt_m.commit.memo_reuse.parked.total_nodes(),
    );

    // rest() and release_hidden() release all parked LayoutStore slots with zero leak.
    rt_m.rest();
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt_m.commit.layout.parked_count(), 0);
    assert_eq!(rt_m.commit.layout.staged_parked_count(), 0);
    assert_eq!(rt_m.commit.layout.live_count(), rt_m.commit.memo.present_len);

    rt_m.update(|s, tx| {
        tx.instant();
        s.active_tab = 1;
    });
    rt_m.frame(1.0 / 60.0);
    assert!(rt_m.commit.layout.parked_count() >= MIN_PARK_LEN);
    rt_m.core_mut().release_hidden();
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt_m.commit.layout.parked_count(), 0);
    assert_eq!(rt_m.commit.layout.resident_count(), 0);
}

#[test]
fn focus_change_evict_memos_releases_parked_layout_slots() {
    struct FocusState {
        active_tab: usize,
        edit: TextEdit,
        focus_fired: bool,
    }

    fn view(s: &FocusState, _: &mut Cx<FocusState>) -> El {
        let tab = s.active_tab;
        let field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .single_line()
            .key("focus-target")
            .size(160.0, 28.0)
            .on_edit(|st: &mut FocusState| &mut st.edit)
            .on_focus_change(|st: &mut FocusState, focused, tx| {
                if focused {
                    st.focus_fired = true;
                    tx.invalidate_memos_by_prefix("tab-0");
                }
            });
        let pane = memo(format!("tab-{tab}"), tab, || {
            col()
                .w_full()
                .children((0..8usize).map(|i| el().size(20.0, 12.0).key(format!("r-{i}"))))
        });
        col().key("root").w_full().h_full().children([field, pane])
    }

    let mut rt = Runtime::new(
        FocusState { active_tab: 0, edit: TextEdit::new(""), focus_fired: false },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Park Tab 0 while switching to Tab 1.
    rt.update(|s, tx| {
        tx.instant();
        s.active_tab = 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_reuse.parked.len(), 1);
    assert!(rt.commit.layout.parked_count() >= MIN_PARK_LEN);
    assert_eq!(rt.commit.layout.parked_count(), rt.commit.memo_reuse.parked.total_nodes());

    // Request focus so `sync_requested_focus` fires `on_focus_change` and evicts `tab-0` while
    // `measured` holds the layout store. Must release `PARKED` slots with zero leak or assert panic.
    rt.update(|_, tx| {
        tx.instant();
        tx.focus("focus-target", false);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.focus_fired, "on_focus_change must fire during sync_requested_focus");
    assert_eq!(rt.commit.memo_reuse.parked.len(), 0);
    assert_eq!(rt.commit.memo_reuse.parked.total_nodes(), 0);
    assert_eq!(rt.commit.layout.parked_count(), 0);
    assert_eq!(rt.commit.layout.staged_parked_count(), 0);
    assert_eq!(rt.commit.layout.live_count(), rt.commit.memo.present_len);

    // Returning to Tab 0 rebuilds cleanly without stale parked slots.
    rt.update(|s, tx| {
        tx.instant();
        s.active_tab = 0;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.layout.live_count(), rt.commit.memo.present_len);
    assert_eq!(rt.commit.layout.parked_count(), rt.commit.memo_reuse.parked.total_nodes());
}
