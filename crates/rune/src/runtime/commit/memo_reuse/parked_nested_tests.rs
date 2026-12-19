//! Parity and fail-closed tests for parking and warm-splicing nested `virtual_rows` lists sharing
//! an enclosing scroll viewport (such as windowed Markdown blocks inside a chat timeline).

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use super::tests::assert_same_tree;
use crate::{
    Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, TextStyle, Tracked, VirtualFill, col, memo,
    region, region_with, row, text,
};

const VIEWPORT: (f32, f32) = (420.0, 240.0);
const OUTER_COUNT: usize = 30;
const INNER_COUNT: usize = 60;
const ROW_H: f32 = 20.0;

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn snapshot_ids<S: 'static>(rt: &Runtime<S>, needle: &str) -> HashMap<String, u64> {
    rt.tree
        .nodes
        .iter()
        .filter(|n| n.path.as_str().contains(needle))
        .map(|n| (n.path.as_str().to_owned(), n.id.0))
        .collect()
}

fn switch_tab<S: 'static>(
    rt_m: &mut Runtime<S>,
    rt_f: &mut Runtime<S>,
    mut mutate: impl FnMut(&mut S),
    should_settle: bool,
) {
    rt_m.update(|s, tx| {
        tx.instant();
        mutate(s);
    });
    rt_f.update(|s, tx| {
        tx.instant();
        mutate(s);
    });
    if should_settle {
        settle(rt_m);
        settle(rt_f);
    } else {
        rt_m.frame(1.0 / 60.0);
        rt_f.frame(1.0 / 60.0);
    }
}

#[derive(Clone, Copy)]
struct Cfg {
    outer_fill: VirtualFill,
    inner_fill: VirtualFill,
    stick_bottom: bool,
    versioned_keys: bool,
    versioned_heights: bool,
    inner_scroll: bool,
    two_nested: bool,
    versioned_keys_b: bool,
    inner_overscan: Option<(f32, f32)>,
}

impl Default for Cfg {
    fn default() -> Self {
        Self {
            outer_fill: VirtualFill::Eager,
            inner_fill: VirtualFill::Eager,
            stick_bottom: true,
            versioned_keys: true,
            versioned_heights: true,
            inner_scroll: false,
            two_nested: false,
            versioned_keys_b: true,
            inner_overscan: None,
        }
    }
}

struct State {
    use_region: bool,
    cfg: Cfg,
    tab: usize,
    note_a: Tracked<u32>,
    note_b: Tracked<u32>,
    key_prefix: &'static str,
    key_prefix_b: &'static str,
    key_b_checked: Rc<Cell<bool>>,
    inner_h: f32,
    outer_builds: Rc<Cell<usize>>,
    inner_builds: Rc<Cell<usize>>,
}

impl State {
    fn new(use_region: bool, cfg: Cfg) -> Self {
        Self {
            use_region,
            cfg,
            tab: 0,
            note_a: Tracked::new(11),
            note_b: Tracked::new(33),
            key_prefix: "b",
            key_prefix_b: "b",
            key_b_checked: Rc::new(Cell::new(false)),
            inner_h: ROW_H,
            outer_builds: Rc::new(Cell::new(0)),
            inner_builds: Rc::new(Cell::new(0)),
        }
    }
}

fn build_inner(tag: &'static str, cfg: Cfg, use_b: bool) -> El {
    let mut list = col()
        .key(tag)
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_fill(cfg.inner_fill)
        .virtual_selection_skip_eager(true)
        .virtual_rows(
            INNER_COUNT,
            ROW_H,
            move |st: &State, i| {
                let pfx = if use_b {
                    st.key_b_checked.set(true);
                    st.key_prefix_b
                } else {
                    st.key_prefix
                };
                Cow::Owned(format!("{pfx}{i}"))
            },
            move |st: &State, i| {
                st.inner_builds.set(st.inner_builds.get() + 1);
                let note = if use_b { *st.note_b } else { *st.note_a };
                row()
                    .w_full()
                    .h(st.inner_h)
                    .child(text(format!("{tag}-{i}-n{note}")).font(TextStyle::new(12.0, 400.0)).key("t"))
            },
        )
        .virtual_row_heights(|st: &State, _| st.inner_h);
    if let Some((os, edge)) = cfg.inner_overscan {
        list = list.virtual_overscan(os, edge);
    }
    if (use_b && cfg.versioned_keys_b) || (!use_b && cfg.versioned_keys) {
        list = list.virtual_rows_version(1);
    }
    if cfg.versioned_heights {
        list = list.virtual_row_heights_version(1);
    }
    if cfg.inner_scroll {
        col()
            .key("inner-sc")
            .w_full()
            .h(120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
    } else {
        col().w_full().child(list)
    }
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let cfg = s.cfg;
    let body = if s.tab == 0 {
        let build_pane = move || {
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: cfg.stick_bottom })
                .child(
                    col()
                        .key("timeline")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_fill(cfg.outer_fill)
                        .virtual_rows(
                            OUTER_COUNT,
                            ROW_H,
                            |_: &State, i| Cow::Owned(format!("m-{i}")),
                            move |st: &State, i| {
                                st.outer_builds.set(st.outer_builds.get() + 1);
                                if i == OUTER_COUNT - 1 {
                                    region_with("msg-a", 1u32, move || build_inner("vblocks", cfg, false))
                                } else if cfg.two_nested && i == OUTER_COUNT - 2 {
                                    region_with("msg-b", 1u32, move || build_inner("vblocks-b", cfg, true))
                                } else {
                                    row().w_full().h(ROW_H).child(
                                        text(format!("Msg {i}"))
                                            .font(TextStyle::new(12.0, 400.0))
                                            .key("lbl"),
                                    )
                                }
                            },
                        )
                        .virtual_row_estimates(|st: &State, i| {
                            if i == OUTER_COUNT - 1 || (st.cfg.two_nested && i == OUTER_COUNT - 2) {
                                INNER_COUNT as f32 * st.inner_h
                            } else {
                                ROW_H
                            }
                        })
                        .virtual_rows_version(1),
                )
        };
        if s.use_region {
            region("ntab-0", build_pane)
        } else {
            build_pane().key("ntab-0")
        }
    } else {
        col().key("other").w_full().h_full().child(text("Other").key("o"))
    };
    col().key("root").w_full().h_full().child(body)
}

fn make_pair(cfg: Cfg) -> (Runtime<State>, Runtime<State>, Rc<Cell<usize>>, Rc<Cell<usize>>) {
    let sm = State::new(true, cfg);
    let ob = Rc::clone(&sm.outer_builds);
    let ib = Rc::clone(&sm.inner_builds);
    let sf = State::new(false, cfg);
    (
        Runtime::new(sm, view, VIEWPORT, Env::new(true, 1.0)),
        Runtime::new(sf, view, VIEWPORT, Env::new(true, 1.0)),
        ob,
        ib,
    )
}

fn inner_path(rt: &Runtime<State>, suffix: &str) -> String {
    rt.commit
        .virtuals
        .keys()
        .find(|k| k.ends_with(suffix))
        .cloned()
        .unwrap_or_else(|| panic!("missing virtual list ending with {suffix}"))
}

#[test]
fn nested_virtual_list_parks_splices_and_reuses_live_core() {
    let (mut rt_m, mut rt_f, ob, ib) = make_pair(Cfg::default());
    settle(&mut rt_m);
    settle(&mut rt_f);
    assert_same_tree(&rt_m, &rt_f, "initial");

    let ip = inner_path(&rt_m, "/vblocks");
    assert!(rt_m.commit.virtuals[&ip].nested);
    let ids0 = snapshot_ids(&rt_m, "ntab-0");
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 0);

    // Park Tab 0 -> Tab 1.
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);
    assert!(rt_m.commit.recent_virtuals.contains_key(&ip));

    // Warm return Tab 1 -> Tab 0: zero outer or inner row rebuilds.
    ob.set(0);
    ib.set(0);
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices0 + 1);
    assert_eq!(ob.get(), 0, "outer rows must not rebuild on warm splice");
    assert_eq!(ib.get(), 0, "nested rows must not rebuild on warm splice");
    assert_eq!(snapshot_ids(&rt_m, "ntab-0"), ids0);
    assert!(rt_m.commit.virtuals[&ip].selection.skip_eager_selection);
    assert!(rt_m.commit.virtuals[&ip].selection.pins.source().is_some());
    assert_same_tree(&rt_m, &rt_f, "return-1");

    // Second departure must reuse the existing `Arc<ParkedFlatCore>`.
    let reuses0 = rt_m.commit.memo_reuse.parked.core_reuse_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    assert!(
        rt_m.commit.memo_reuse.parked.core_reuse_count() > reuses0,
        "repeat park of spliced nested virtual tab must reuse live core"
    );

    // Second warm return still splices with zero rebuilds.
    ob.set(0);
    ib.set(0);
    let splices1 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices1 + 1);
    assert_eq!(ob.get(), 0);
    assert_eq!(ib.get(), 0);
    assert_same_tree(&rt_m, &rt_f, "return-2");
}

#[test]
fn nested_virtual_list_lazy_outer_deferred_inner_splices_and_finishes() {
    let cfg = Cfg {
        outer_fill: VirtualFill::Lazy,
        inner_fill: VirtualFill::Budgeted,
        ..Cfg::default()
    };
    let (mut rt_m, mut rt_f, ob, ib) = make_pair(cfg);
    // Start on tab 1 so tab 0 mounts at `commits > 0` (avoiding the frame-0 `held && commits == 0`
    // eager bypass), then advance only until the immediate 0.5 vp idle band mounts (before the
    // 100 ms idle overscan tail fires).
    rt_m.state.tab = 1;
    rt_f.state.tab = 1;
    settle(&mut rt_m);
    settle(&mut rt_f);
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 0;
        });
        rt.frame(1.0 / 60.0);
        for _ in 0..4 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
    }
    let ip = inner_path(&rt_m, "/vblocks");
    assert!(rt_m.commit.virtuals[&ip].has_deferred_overscan_fill(), "inner list must be deferred before parking");
    let ids0 = snapshot_ids(&rt_m, "ntab-0");

    // Switch away before the 100 ms idle tail completes.
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, false);
    assert_eq!(rt_m.commit.memo_reuse.parked.len(), 1);

    ob.set(0);
    ib.set(0);
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, false);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices0 + 1);
    assert_eq!(ob.get(), 0);
    assert_eq!(ib.get(), 0);
    assert_eq!(snapshot_ids(&rt_m, "ntab-0"), ids0);
    assert!(rt_m.commit.virtuals[&ip].has_deferred_overscan_fill(), "inner list must remain deferred immediately after splice");

    // Advance past the 100 ms idle overscan tail so the inner list settles completely.
    for _ in 0..40 {
        rt_m.frame(1.0 / 60.0);
        rt_f.frame(1.0 / 60.0);
    }
    settle(&mut rt_m);
    settle(&mut rt_f);
    assert!(!rt_m.commit.virtuals[&ip].has_deferred_overscan_fill(), "inner list must settle after idle tail");
    assert_same_tree(&rt_m, &rt_f, "lazy-deferred-settled");
}

#[test]
fn nested_virtual_list_tracked_read_change_fails_closed() {
    let (mut rt_m, mut rt_f, _, ib) = make_pair(Cfg::default());
    settle(&mut rt_m);
    settle(&mut rt_f);

    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    switch_tab(&mut rt_m, &mut rt_f, |s| *s.note_a = 99, true);

    ib.set(0);
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices0);
    assert!(ib.get() > 0, "inner rows must rebuild when Tracked read changed while parked");
    assert_same_tree(&rt_m, &rt_f, "tracked-change");
}

#[test]
fn nested_virtual_list_same_size_edit_while_live_invalidates_live_core() {
    let (mut rt_m, mut rt_f, _, _) = make_pair(Cfg::default());
    settle(&mut rt_m);
    settle(&mut rt_f);

    // Park and splice once to populate `live_cores`.
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.live_core_len(), 1);

    // Edit same-width nested content while live, then switch away and back.
    switch_tab(&mut rt_m, &mut rt_f, |s| *s.note_a = 22, true);
    let reuses0 = rt_m.commit.memo_reuse.parked.core_reuse_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    assert_eq!(
        rt_m.commit.memo_reuse.parked.core_reuse_count(),
        reuses0,
        "stale live core must not be reused after nested Tracked edit"
    );
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_same_tree(&rt_m, &rt_f, "same-size-live-edit");
}

#[test]
fn nested_virtual_list_viewport_resize_fails_closed() {
    let (mut rt_m, mut rt_f, _, ib) = make_pair(Cfg::default());
    settle(&mut rt_m);
    settle(&mut rt_f);

    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    for rt in [&mut rt_m, &mut rt_f] {
        rt.set_viewport((420.0, 380.0), 1.0);
        settle(rt);
    }

    ib.set(0);
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices0);
    assert!(ib.get() > 0);
    assert_same_tree(&rt_m, &rt_f, "viewport-resize");
}

#[test]
fn nested_virtual_list_unversioned_heights_fails_closed() {
    let cfg = Cfg { versioned_heights: false, ..Cfg::default() };
    let (mut rt_m, mut rt_f, _, ib) = make_pair(cfg);
    settle(&mut rt_m);
    settle(&mut rt_f);

    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    switch_tab(&mut rt_m, &mut rt_f, |s| s.inner_h = 28.0, true);

    ib.set(0);
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices0);
    assert!(ib.get() > 0);
    assert_same_tree(&rt_m, &rt_f, "unversioned-heights");
}

#[test]
fn nested_virtual_list_unversioned_key_change_fails_closed() {
    let cfg = Cfg { versioned_keys: false, ..Cfg::default() };
    let (mut rt_m, mut rt_f, _, ib) = make_pair(cfg);
    settle(&mut rt_m);
    settle(&mut rt_f);

    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    switch_tab(&mut rt_m, &mut rt_f, |s| s.key_prefix = "k", true);

    ib.set(0);
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices0);
    assert!(ib.get() > 0);
    assert_same_tree(&rt_m, &rt_f, "unversioned-keys");
}

#[test]
fn nested_virtual_list_independent_inner_scroll_fails_closed() {
    let cfg = Cfg { inner_scroll: true, ..Cfg::default() };
    let (mut rt_m, mut rt_f, _, _) = make_pair(cfg);
    settle(&mut rt_m);
    settle(&mut rt_f);

    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices0);
    assert_same_tree(&rt_m, &rt_f, "inner-scroll");
}

#[test]
fn nested_virtual_list_second_mismatch_rolls_back_first_recent_virtual() {
    let cfg = Cfg { two_nested: true, versioned_keys_b: false, ..Cfg::default() };
    let (mut rt_m, mut rt_f, _, ib) = make_pair(cfg);
    for rt in [&mut rt_m, &mut rt_f] {
        rt.set_viewport((420.0, 1400.0), 1.0);
        settle(rt);
    }
    let pa = inner_path(&rt_m, "/vblocks");
    let _pb = inner_path(&rt_m, "/vblocks-b");
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);

    // Mutate only `vblocks-b`'s unversioned key prefix (no `Tracked` invalidation of outer region).
    // `vblocks` (shorter path) is probed first and succeeds; `vblocks-b` fails `all_keys_match`.
    let snap_before = rt_m.commit.recent_virtuals.debug_entries();
    let total_keys_before = rt_m.commit.recent_virtuals.total_keys;
    let (idx_a, mut entry_a) = rt_m.commit.recent_virtuals.take_raw(&pa).unwrap();
    let saved_gen = entry_a.list.layout_gen;
    entry_a.list.layout_gen = saved_gen.wrapping_add(7);
    entry_a.list.layout_gen = saved_gen;
    rt_m.commit.recent_virtuals.restore_raw(idx_a, entry_a);
    assert_eq!(rt_m.commit.recent_virtuals.debug_entries(), snap_before);
    assert_eq!(rt_m.commit.recent_virtuals.total_keys, total_keys_before);

    let checked = Rc::clone(&rt_m.state.key_b_checked);
    switch_tab(&mut rt_m, &mut rt_f, |s| s.key_prefix_b = "z", true);
    checked.set(false);
    ib.set(0);
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert!(checked.get(), "second nested list's all_keys_match must execute after first probe succeeded");
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices0);
    assert!(ib.get() > 0);
    assert_same_tree(&rt_m, &rt_f, "second-mismatch-rollback");
}

#[test]
fn nested_virtual_list_scrolled_unpinned_splices_and_matches_twin() {
    fn shared_view(s: &State, _: &mut Cx<State>) -> El {
        let cfg = s.cfg;
        let inner = if s.tab == 0 {
            let make = move || {
                col()
                    .key("timeline")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_fill(VirtualFill::Eager)
                    .virtual_rows(
                        OUTER_COUNT,
                        ROW_H,
                        |_: &State, i| Cow::Owned(format!("m-{i}")),
                        move |st: &State, i| {
                            st.outer_builds.set(st.outer_builds.get() + 1);
                            if i == OUTER_COUNT - 1 {
                                region_with("msg-a", 1u32, move || build_inner("vblocks", cfg, false))
                            } else {
                                row().w_full().h(ROW_H).child(text(format!("Msg {i}")).font(TextStyle::new(12.0, 400.0)).key("lbl"))
                            }
                        },
                    )
                    .virtual_row_estimates(|st: &State, i| {
                        if i == OUTER_COUNT - 1 { INNER_COUNT as f32 * st.inner_h } else { ROW_H }
                    })
                    .virtual_rows_version(1)
            };
            if s.use_region { region("ntab-0", make) } else { make().key("ntab-0") }
        } else {
            col().key("other").w_full().h(2000.0).child(text("Other").key("o"))
        };
        col()
            .key("root")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(inner)
    }
    let cfg = Cfg { stick_bottom: false, ..Cfg::default() };
    let sm = State::new(true, cfg);
    let ob = Rc::clone(&sm.outer_builds);
    let ib = Rc::clone(&sm.inner_builds);
    let mut rt_m = Runtime::new(sm, shared_view, VIEWPORT, Env::new(true, 1.0));
    let mut rt_f = Runtime::new(State::new(false, cfg), shared_view, VIEWPORT, Env::new(true, 1.0));
    settle(&mut rt_m);
    settle(&mut rt_f);
    for rt in [&mut rt_m, &mut rt_f] {
        rt.update(|_, tx| {
            tx.instant();
            tx.scroll_to_y("root", 860.0);
        });
        settle(rt);
    }
    let ip = inner_path(&rt_m, "/vblocks");
    let range0 = rt_m.commit.virtuals[&ip].range.clone();
    assert!(!range0.is_empty(), "nested list must mount visible rows when scrolled into view");
    assert!(range0.start > 0 && range0.end < INNER_COUNT, "expected partial window, got {range0:?}");
    let ids0 = snapshot_ids(&rt_m, "ntab-0");

    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    ob.set(0);
    ib.set(0);
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices0 + 1);
    assert_eq!(ob.get(), 0);
    assert_eq!(ib.get(), 0);
    assert_eq!(rt_m.commit.virtuals[&ip].range, range0);
    assert_eq!(snapshot_ids(&rt_m, "ntab-0"), ids0);
    assert_same_tree(&rt_m, &rt_f, "scrolled-unpinned-return");
}

#[test]
fn nested_virtual_list_depth_two_splices_cleanly() {
    struct D2 {
        use_region: bool,
        tab: usize,
        builds: Rc<Cell<usize>>,
    }
    fn d2_view(s: &D2, _: &mut Cx<D2>) -> El {
        let body = if s.tab == 0 {
            let pane = || {
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(
                        col()
                            .key("outer")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_fill(VirtualFill::Eager)
                            .virtual_rows(
                                10,
                                ROW_H,
                                |_: &D2, i| Cow::Owned(format!("o{i}")),
                                |st: &D2, i| {
                                    st.builds.set(st.builds.get() + 1);
                                    if i == 9 {
                                        col().w_full().child(
                                            col()
                                                .key("mid")
                                                .w_full()
                                                .growth(GrowthSpec::default())
                                                .virtual_fill(VirtualFill::Eager)
                                                .virtual_rows(
                                                    10,
                                                    ROW_H,
                                                    |_: &D2, j| Cow::Owned(format!("m{j}")),
                                                    |st: &D2, j| {
                                                        st.builds.set(st.builds.get() + 1);
                                                        if j == 9 {
                                                            col().w_full().child(
                                                                col()
                                                                    .key("leaf")
                                                                    .w_full()
                                                                    .growth(GrowthSpec::default())
                                                                    .virtual_fill(VirtualFill::Eager)
                                                                    .virtual_rows(
                                                                        40,
                                                                        ROW_H,
                                                                        |_: &D2, k| Cow::Owned(format!("l{k}")),
                                                                        |st: &D2, k| {
                                                                            st.builds.set(st.builds.get() + 1);
                                                                            row().w_full().h(ROW_H).child(
                                                                                text(format!("L{k}")).font(TextStyle::new(12.0, 400.0)).key("t"),
                                                                            )
                                                                        },
                                                                    )
                                                                    .virtual_rows_version(1),
                                                            )
                                                        } else {
                                                            row().w_full().h(ROW_H).child(text(format!("M{j}")).key("t"))
                                                        }
                                                    },
                                                )
                                                .virtual_rows_version(1),
                                        )
                                    } else {
                                        row().w_full().h(ROW_H).child(text(format!("O{i}")).key("t"))
                                    }
                                },
                            )
                            .virtual_rows_version(1),
                    )
            };
            if s.use_region { region("d2-tab", pane) } else { pane().key("d2-tab") }
        } else {
            col().key("other").w_full().h_full().child(text("Other").key("o"))
        };
        col().key("root").w_full().h_full().child(body)
    }
    let bm = Rc::new(Cell::new(0));
    let mut rt_m = Runtime::new(D2 { use_region: true, tab: 0, builds: Rc::clone(&bm) }, d2_view, VIEWPORT, Env::new(true, 1.0));
    let mut rt_f = Runtime::new(D2 { use_region: false, tab: 0, builds: Rc::new(Cell::new(0)) }, d2_view, VIEWPORT, Env::new(true, 1.0));
    settle(&mut rt_m);
    settle(&mut rt_f);
    assert_same_tree(&rt_m, &rt_f, "d2-initial");
    assert!(rt_m.commit.virtuals.keys().any(|k| k.ends_with("/leaf")));

    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    bm.set(0);
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices0 + 1);
    assert_eq!(bm.get(), 0, "depth-2 nested virtual lists must splice with zero rebuilds");
    assert_same_tree(&rt_m, &rt_f, "d2-return");
}

#[test]
fn nested_virtual_list_flat_list_splice_via_unparkable_region() {
    struct Ft {
        use_region: bool,
        tab: usize,
        edit: crate::TextEdit,
        note: Tracked<u32>,
        builds: Rc<Cell<usize>>,
    }
    fn ft_view(s: &Ft, _: &mut Cx<Ft>) -> El {
        let body = if s.tab == 0 {
            let make_pane = || {
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .child(crate::text_input(&s.edit, TextStyle::new(12.0, 400.0)).h(24.0).key("fld"))
                    .child(
                        col()
                            .key("sc")
                            .w_full()
                            .grow(1.0)
                            .min_h(0.0)
                            .scroll(ScrollSpec { stick_bottom: true })
                            .child(
                                col()
                                    .key("timeline")
                                    .w_full()
                                    .growth(GrowthSpec::default())
                                    .virtual_fill(VirtualFill::Eager)
                                    .virtual_rows(
                                        OUTER_COUNT,
                                        ROW_H,
                                        |_: &Ft, i| Cow::Owned(format!("m-{i}")),
                                        |st: &Ft, i| {
                                            st.builds.set(st.builds.get() + 1);
                                            if i == OUTER_COUNT - 1 {
                                                col().w_full().child(
                                                    col()
                                                        .key("vblocks")
                                                        .w_full()
                                                        .growth(GrowthSpec::default())
                                                        .virtual_fill(VirtualFill::Eager)
                                                        .virtual_rows(
                                                            INNER_COUNT,
                                                            ROW_H,
                                                            |_: &Ft, j| Cow::Owned(format!("b{j}")),
                                                            |st: &Ft, j| {
                                                                st.builds.set(st.builds.get() + 1);
                                                                let v = *st.note;
                                                                row().w_full().h(ROW_H).child(
                                                                    text(format!("B{j}-{v}")).font(TextStyle::new(12.0, 400.0)).key("t"),
                                                                )
                                                            },
                                                        )
                                                        .virtual_rows_version(1),
                                                )
                                            } else {
                                                row().w_full().h(ROW_H).child(text(format!("M{i}")).key("t"))
                                            }
                                        },
                                    )
                                    .virtual_row_estimates(|_: &Ft, i| {
                                        if i == OUTER_COUNT - 1 { INNER_COUNT as f32 * ROW_H } else { ROW_H }
                                    })
                                    .virtual_rows_version(1),
                            ),
                    )
            };
            if s.use_region { region("ftab", make_pane) } else { make_pane().key("ftab") }
        } else {
            col().key("other").w_full().h_full().child(text("Other").key("o"))
        };
        col().key("root").w_full().h_full().child(body)
    }

    let bm = Rc::new(Cell::new(0));
    let mut rt_m = Runtime::new(
        Ft { use_region: true, tab: 0, edit: crate::TextEdit::new(""), note: Tracked::new(5), builds: Rc::clone(&bm) },
        ft_view,
        VIEWPORT,
        Env::new(true, 1.0),
    );
    let mut rt_f = Runtime::new(
        Ft { use_region: false, tab: 0, edit: crate::TextEdit::new(""), note: Tracked::new(5), builds: Rc::new(Cell::new(0)) },
        ft_view,
        VIEWPORT,
        Env::new(true, 1.0),
    );
    settle(&mut rt_m);
    settle(&mut rt_f);
    assert_same_tree(&rt_m, &rt_f, "flat-list-initial");

    // Enclosing `region` contains `text_input`, so only `FlatTarget::List` (`timeline` + `vblocks`) parks.
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    assert!(rt_m.commit.memo_reuse.parked.len() >= 1);

    bm.set(0);
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert!(rt_m.commit.memo_reuse.parked.splice_count() > splices0);
    assert_eq!(bm.get(), 0, "FlatTarget::List with nested virtual list must splice with zero rebuilds");
    assert_same_tree(&rt_m, &rt_f, "flat-list-return");
}

#[test]
fn nested_virtual_list_inside_plain_memo_fails_closed() {
    struct Pm {
        use_region: bool,
        tab: usize,
        live_val: Tracked<u32>,
    }
    fn pm_view(s: &Pm, _: &mut Cx<Pm>) -> El {
        let body = if s.tab == 0 {
            let pane = || {
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(
                        col()
                            .key("timeline")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_fill(VirtualFill::Eager)
                            .virtual_rows(
                                4,
                                ROW_H,
                                |_: &Pm, i| Cow::Owned(format!("m-{i}")),
                                |_: &Pm, i| {
                                    if i == 3 {
                                        memo("plain", 1u32, || {
                                            col().w_full().child(
                                                col()
                                                    .key("vblocks")
                                                    .w_full()
                                                    .growth(GrowthSpec::default())
                                                    .virtual_fill(VirtualFill::Eager)
                                                    .virtual_rows(
                                                        10,
                                                        ROW_H,
                                                        |_: &Pm, j| Cow::Owned(format!("b{j}")),
                                                        |st: &Pm, j| {
                                                            let v = if j == 9 { *st.live_val } else { 0 };
                                                            row().w_full().h(ROW_H).child(text(format!("V{j}-{v}")).key("t"))
                                                        },
                                                    )
                                                    .virtual_rows_version(1),
                                            )
                                        })
                                    } else {
                                        row().w_full().h(ROW_H).child(text(format!("M{i}")).key("t"))
                                    }
                                },
                            )
                            .virtual_rows_version(1),
                    )
            };
            if s.use_region { region("pm-tab", pane) } else { pane().key("pm-tab") }
        } else {
            col().key("other").w_full().h_full().child(text("Other").key("o"))
        };
        col().key("root").w_full().h_full().child(body)
    }
    let mut rt_m = Runtime::new(Pm { use_region: true, tab: 0, live_val: Tracked::new(1) }, pm_view, VIEWPORT, Env::new(true, 1.0));
    let mut rt_f = Runtime::new(Pm { use_region: false, tab: 0, live_val: Tracked::new(1) }, pm_view, VIEWPORT, Env::new(true, 1.0));
    settle(&mut rt_m);
    settle(&mut rt_f);
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    switch_tab(&mut rt_m, &mut rt_f, |s| *s.live_val = 99, true);
    let splices0 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), splices0);
    assert_same_tree(&rt_m, &rt_f, "plain-memo-fails-closed");
}

#[test]
fn nested_virtual_list_read_scope_inside_plain_memo_splices_and_tracks() {
    struct Rs {
        use_region: bool,
        tab: usize,
        live_val: Tracked<u32>,
        builds: Rc<Cell<usize>>,
    }
    fn rs_view(s: &Rs, _: &mut Cx<Rs>) -> El {
        let body = if s.tab == 0 {
            let pane = || {
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(
                        col()
                            .key("timeline")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_fill(VirtualFill::Eager)
                            .virtual_rows(
                                4,
                                ROW_H,
                                |_: &Rs, i| Cow::Owned(format!("m-{i}")),
                                |_: &Rs, i| {
                                    if i == 3 {
                                        memo("plain", 1u32, || {
                                            let inner = {
                                                let _scope = rune_core::tracked::ReadScope::new();
                                                col()
                                                    .key("vblocks")
                                                    .w_full()
                                                    .growth(GrowthSpec::default())
                                                    .virtual_fill(VirtualFill::Eager)
                                                    .virtual_rows(
                                                        10,
                                                        ROW_H,
                                                        |_: &Rs, j| Cow::Owned(format!("b{j}")),
                                                        |st: &Rs, j| {
                                                            st.builds.set(st.builds.get() + 1);
                                                            let v = if j == 9 { *st.live_val } else { 0 };
                                                            row().w_full().h(ROW_H).child(text(format!("V{j}-{v}")).key("t"))
                                                        },
                                                    )
                                                    .virtual_rows_version(1)
                                            };
                                            col().w_full().child(inner)
                                        })
                                    } else {
                                        row().w_full().h(ROW_H).child(text(format!("M{i}")).key("t"))
                                    }
                                },
                            )
                            .virtual_rows_version(1),
                    )
            };
            if s.use_region { region("rs-tab", pane) } else { pane().key("rs-tab") }
        } else {
            col().key("other").w_full().h_full().child(text("Other").key("o"))
        };
        col().key("root").w_full().h_full().child(body)
    }
    let bm = Rc::new(Cell::new(0));
    let mut rt_m = Runtime::new(Rs { use_region: true, tab: 0, live_val: Tracked::new(1), builds: Rc::clone(&bm) }, rs_view, VIEWPORT, Env::new(true, 1.0));
    let mut rt_f = Runtime::new(Rs { use_region: false, tab: 0, live_val: Tracked::new(1), builds: Rc::new(Cell::new(0)) }, rs_view, VIEWPORT, Env::new(true, 1.0));
    settle(&mut rt_m);
    settle(&mut rt_f);
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    bm.set(0);
    let s0 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), s0 + 1);
    assert_eq!(bm.get(), 0);
    assert_same_tree(&rt_m, &rt_f, "read-scope-spliced");
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 1, true);
    switch_tab(&mut rt_m, &mut rt_f, |s| *s.live_val = 42, true);
    bm.set(0);
    let s1 = rt_m.commit.memo_reuse.parked.splice_count();
    switch_tab(&mut rt_m, &mut rt_f, |s| s.tab = 0, true);
    assert_eq!(rt_m.commit.memo_reuse.parked.splice_count(), s1);
    assert!(bm.get() > 0);
    assert_same_tree(&rt_m, &rt_f, "read-scope-invalidated");
}
