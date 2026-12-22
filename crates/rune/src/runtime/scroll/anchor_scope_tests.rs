use super::{Event, Tx};
use crate::el::{ScrollSpec, col, el, row};
use crate::runtime::{Env, Runtime};
use crate::{Color, Cx, El, RetainedRegion};

struct ScopeState {
    tick: u32,
    fixed_inner: bool,
    grow_inner: bool,
    dirty_inner: RetainedRegion,
    dirty_outer: RetainedRegion,
    clean_ext: RetainedRegion,
}

fn rows(prefix: &str) -> El {
    col().w_full().children((0..12usize).map(|i| {
        el().key(format!("{prefix}-{i}")).size(100.0, 30.0).fill(Color::WHITE)
    }))
}

fn scope_view(s: &ScopeState, _: &mut Cx<ScopeState>) -> El {
    let inner = s.dirty_inner.view("dirty-inner", |s: &ScopeState, _| {
        let c = if s.tick % 2 == 0 { Color::WHITE } else { Color::BLACK };
        let h = if s.grow_inner { 90.0 } else { 30.0 };
        el().key("di-box").size(100.0, h).fill(c)
    });
    let inner = if s.fixed_inner { inner.size(100.0, 30.0) } else { inner.w(100.0) };
    let vp_enclosing = col()
        .key("vp-enclosing")
        .size(100.0, 100.0)
        .scroll(ScrollSpec::default())
        .scroll_anchor()
        .child(col().w_full().child(rows("enc")).child(inner));
    let dirty_outer = s
        .dirty_outer
        .view("dirty-outer", |s: &ScopeState, _| {
            let c = if s.tick % 2 == 0 { Color::WHITE } else { Color::BLACK };
            col()
                .key("vp-descendant")
                .w_full()
                .h_full()
                .scroll(ScrollSpec::default())
                .scroll_anchor()
                .child(rows("desc").child(el().key("do-box").size(100.0, 30.0).fill(c)))
        })
        .size(100.0, 100.0);
    // Shares the "dirty-outer" string prefix without a '/' segment boundary.
    let prefix_sibling = col()
        .key("dirty-outer-2")
        .size(100.0, 100.0)
        .scroll(ScrollSpec::default())
        .scroll_anchor()
        .child(rows("pref"));
    let vp_ext = col()
        .key("vp-ext")
        .size(100.0, 100.0)
        .scroll(ScrollSpec::default())
        .scroll_anchor()
        .child(
            col()
                .w_full()
                .child(el().key("ext-spacer").size(100.0, if s.grow_inner { 60.0 } else { 0.0 }))
                .child(rows("ext"))
                .child(
                    s.clean_ext
                        .view("clean-ext", |_: &ScopeState, _| {
                            el().key("ce-box").size(100.0, 30.0).fill(Color::WHITE)
                        })
                        .size(100.0, 30.0),
                ),
        );
    row()
        .key("root")
        .size(440.0, 120.0)
        .child(vp_enclosing)
        .child(dirty_outer)
        .child(prefix_sibling)
        .child(vp_ext)
}

fn scoped_runtime(fixed_inner: bool) -> Runtime<ScopeState> {
    let mut rt = Runtime::new(
        ScopeState {
            tick: 0,
            fixed_inner,
            grow_inner: false,
            dirty_inner: RetainedRegion::new(),
            dirty_outer: RetainedRegion::new(),
            clean_ext: RetainedRegion::new(),
        },
        scope_view,
        (440.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| {
        for k in ["vp-enclosing", "vp-descendant", "dirty-outer-2", "vp-ext"] {
            tx.scroll_to_instant(k, 0.0, 60.0);
        }
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.core_mut().scroll.requests.step(Event::Cancel);
    rt
}

fn kept_viewports(rt: &Runtime<ScopeState>) -> Vec<String> {
    let mut v: Vec<String> = rt
        .core()
        .scroll
        .requests
        .keeps()
        .map(|k| k.viewport.as_str().to_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn capture_anchor_keeps_scopes_to_pending_retained_regions() {
    let mut rt = scoped_runtime(true);
    rt.update_retained(|s, tx| {
        s.tick = 1;
        tx.instant();
        s.dirty_inner.invalidate();
        s.dirty_outer.invalidate();
    });
    rt.core_mut().capture_keeps_scoped(&mut Tx::default(), true);
    assert_eq!(kept_viewports(&rt), vec!["root/dirty-outer/vp-descendant", "root/vp-enclosing"]);
    assert!(rt.core().scroll.scoped_anchors_skipped);
    for k in rt.core().scroll.requests.keeps() {
        let vi = rt.core().tree.index_of_path(k.viewport.as_str()).unwrap();
        assert_eq!(k.viewport.ptr_addr(), rt.core().tree.node(vi).path.ptr_addr());
    }

    rt.core_mut().scroll.requests.step(Event::Cancel);
    rt.core_mut().capture_keeps_scoped(&mut Tx::default(), false);
    assert_eq!(rt.core().scroll.requests.keeps().count(), 4);
    assert!(!rt.core().scroll.scoped_anchors_skipped);
    rt.core_mut().scroll.requests.step(Event::Cancel);

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(rt.retained_stats().fallbacks, 0);
}

#[test]
fn scoped_anchor_capture_uses_single_snapshot_and_defers_late_invalidation() {
    let mut rt = scoped_runtime(true);
    let inner_id = rt.state.dirty_inner.id();
    let outer_id = rt.state.dirty_outer.id();
    rt.update_retained(|s, tx| {
        s.tick = 1;
        tx.instant();
        s.dirty_inner.invalidate();
    });
    rt.core_mut().capture_keeps_scoped(&mut Tx::default(), true);
    assert_eq!(kept_viewports(&rt), vec!["root/vp-enclosing"]);
    assert!(rt.core().scroll.scoped_anchors_skipped);

    // An invalidation arriving after the snapshot must stay queued for the next frame.
    assert!(rt.state.dirty_outer.invalidate());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(rt.retained_stats().fallbacks, 0);
    assert_eq!(rt.core().commit.retained.last_splice_order, vec![inner_id]);
    assert!(rt.core().commit.retained.has_pending_live());
    assert!(!rt.core().scroll.scoped_anchors_skipped);

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().splices, 2);
    assert_eq!(rt.retained_stats().fallbacks, 0);
    assert_eq!(rt.core().commit.retained.last_splice_order, vec![outer_id]);
    assert!(!rt.core().commit.retained.has_pending_live());
}

#[test]
fn scoped_anchor_capture_restores_exterior_keeps_on_retained_fallback() {
    // 1. Retained splice fallback (LayoutBoundsChanged) recaptures exterior anchors before rebuild.
    let mut rt = scoped_runtime(false);
    let ext_id = rt.core().tree.id_of_path("root/vp-ext").unwrap();
    assert!((rt.core().scroll.scrolls[&ext_id].offset - 60.0).abs() < 0.5);
    rt.update_retained(|s, tx| {
        s.grow_inner = true;
        tx.instant();
        s.dirty_inner.invalidate();
    });
    rt.core_mut().capture_keeps_scoped(&mut Tx::default(), true);
    assert_eq!(kept_viewports(&rt), vec!["root/vp-enclosing"]);
    assert!(rt.core().scroll.scoped_anchors_skipped);

    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().splices, 0);
    assert_eq!(rt.retained_stats().fallbacks, 1);
    assert!(!rt.core().scroll.scoped_anchors_skipped);
    let ext_off = rt.core().scroll.scrolls[&ext_id].offset;
    assert!((ext_off - 120.0).abs() < 0.5, "expected exterior viewport anchored at 120, got {ext_off}");

    // 2. Non-retained commit after scoped capture restores all anchors before measurement.
    let mut rt2 = scoped_runtime(true);
    rt2.update_retained(|s, tx| {
        s.tick = 1;
        tx.instant();
        s.dirty_inner.invalidate();
    });
    rt2.core_mut().capture_keeps_scoped(&mut Tx::default(), true);
    assert_eq!(kept_viewports(&rt2), vec!["root/vp-enclosing"]);
    assert!(rt2.core().scroll.scoped_anchors_skipped);
    rt2.core_mut().commit.set_state_unchanged(false);
    rt2.commit(&Tx::default());
    assert_eq!(rt2.core().scroll.requests.keeps().count(), 4);
    assert!(!rt2.core().scroll.scoped_anchors_skipped);
    assert!(!rt2.core().commit.retained.has_pending_live());
}

#[test]
fn scoped_anchor_capture_restores_exterior_keeps_on_focus_followup_rebuild() {
    struct FocusFollowState {
        select_inner: bool,
        grow_ext: bool,
        extra_nodes: bool,
        dirty_inner: RetainedRegion,
    }

    fn view(s: &FocusFollowState, _: &mut Cx<FocusFollowState>) -> El {
        let group = col()
            .key("grp")
            .size(100.0, 50.0)
            .focus_group()
            .focus_follows()
            .child(
                el().key("item-a")
                    .size(100.0, 20.0)
                    .focusable(true)
                    .fill(Color::WHITE),
            )
            .child(
                s.dirty_inner
                    .view("dirty-inner", |s: &FocusFollowState, _| {
                        let mut wrap = col().key("di-wrap").size(100.0, 30.0).child(
                            el().key("item-b")
                                .size(100.0, 20.0)
                                .focusable(true)
                                .focus_selected(s.select_inner)
                                .on_focus_change(|st: &mut FocusFollowState, focused, _| {
                                    if focused {
                                        st.grow_ext = true;
                                    }
                                })
                                .fill(Color::BLACK),
                        );
                        if s.extra_nodes {
                            wrap = wrap
                                .child(el().key("pad-1").size(100.0, 5.0))
                                .child(el().key("pad-2").size(100.0, 5.0));
                        }
                        wrap
                    })
                    .size(100.0, 30.0),
            );
        let vp_ext = col()
            .key("vp-ext")
            .size(100.0, 100.0)
            .scroll(ScrollSpec::default())
            .scroll_anchor()
            .child(
                col()
                    .w_full()
                    .child(el().key("ext-spacer").size(100.0, if s.grow_ext { 60.0 } else { 0.0 }))
                    .child(rows("ext")),
            );
        row().key("root").size(220.0, 120.0).child(group).child(vp_ext)
    }

    let mut rt = Runtime::new(
        FocusFollowState {
            select_inner: false,
            grow_ext: false,
            extra_nodes: false,
            dirty_inner: RetainedRegion::new(),
        },
        view,
        (220.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.focus("item-a", true);
        tx.scroll_to_instant("vp-ext", 0.0, 60.0);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.core_mut().scroll.requests.step(Event::Cancel);
    assert_eq!(rt.core().kbd.focus.path(), Some("root/grp/item-a"));
    let ext_id = rt.core().tree.id_of_path("root/vp-ext").unwrap();
    let ext_idx0 = rt.core().tree.index_of_path("root/vp-ext").unwrap();
    let ext_dfs0 = rt.core().tree.walk_present().position(|s| s == ext_idx0).unwrap();
    assert!((rt.core().scroll.scrolls[&ext_id].offset - 60.0).abs() < 0.5);

    // Splicing `dirty-inner` shifts `vp-ext` by +2 indices and lets `sync_follows` move focus to
    // `item-b`, whose callback mutates exterior content and triggers a follow-up full rebuild.
    let rebuilds0 = rt.core().stats.rebuilds;
    rt.update_retained(|s, tx| {
        s.select_inner = true;
        s.extra_nodes = true;
        tx.instant();
        s.dirty_inner.invalidate();
    });
    rt.core_mut().capture_keeps_scoped(&mut Tx::default(), true);
    assert_eq!(rt.core().scroll.requests.keeps().count(), 0);
    assert!(rt.core().scroll.scoped_anchors_skipped);

    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(rt.retained_stats().fallbacks, 0);
    assert_eq!(rt.core().stats.rebuilds, rebuilds0 + 1);
    assert!(rt.state.grow_ext);
    assert_eq!(rt.core().kbd.focus.path(), Some("root/grp/dirty-inner/di-wrap/item-b"));
    assert_eq!(rt.core().tree.index_of_path("root/vp-ext"), Some(ext_idx0), "stable SlotId keeps vp-ext at its slot");
    assert_eq!(rt.core().tree.walk_present().position(|s| s == ext_idx0), Some(ext_dfs0 + 2), "splicing dirty-inner shifts vp-ext by +2 in DFS order");
    assert!(!rt.core().scroll.scoped_anchors_skipped);
    assert!(rt.core().scroll.scoped_anchor_skips.is_empty());
    let ext_off = rt.core().scroll.scrolls[&ext_id].offset;
    assert!((ext_off - 120.0).abs() < 0.5, "expected exterior viewport anchored at 120, got {ext_off}");
}

#[test]
fn scoped_anchor_capture_restores_exterior_keeps_on_mount_followup_rebuild() {
    struct MountFollowState {
        mount_child: bool,
        grow_ext: bool,
        dirty_inner: RetainedRegion,
    }

    fn view(s: &MountFollowState, _: &mut Cx<MountFollowState>) -> El {
        let inner = s
            .dirty_inner
            .view("dirty-inner", |s: &MountFollowState, _| {
                let mut wrap = col()
                    .key("di-wrap")
                    .size(100.0, 30.0)
                    .child(el().key("base").size(100.0, 10.0).fill(Color::WHITE));
                if s.mount_child {
                    wrap = wrap
                        .child(el().key("pad-1").size(100.0, 5.0))
                        .child(
                            el().key("mounted")
                                .size(100.0, 10.0)
                                .fill(Color::BLACK)
                                .on_mount(|st: &mut MountFollowState, _| {
                                    st.grow_ext = true;
                                }),
                        );
                }
                wrap
            })
            .size(100.0, 30.0);
        let vp_ext = col()
            .key("vp-ext")
            .size(100.0, 100.0)
            .scroll(ScrollSpec::default())
            .scroll_anchor()
            .child(
                col()
                    .w_full()
                    .child(el().key("ext-spacer").size(100.0, if s.grow_ext { 60.0 } else { 0.0 }))
                    .child(rows("ext")),
            );
        row().key("root").size(220.0, 120.0).child(inner).child(vp_ext)
    }

    let mut rt = Runtime::new(
        MountFollowState {
            mount_child: false,
            grow_ext: false,
            dirty_inner: RetainedRegion::new(),
        },
        view,
        (220.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.scroll_to_instant("vp-ext", 0.0, 60.0);
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.core_mut().scroll.requests.step(Event::Cancel);
    let ext_id = rt.core().tree.id_of_path("root/vp-ext").unwrap();
    let ext_idx0 = rt.core().tree.index_of_path("root/vp-ext").unwrap();
    let ext_dfs0 = rt.core().tree.walk_present().position(|s| s == ext_idx0).unwrap();
    assert!((rt.core().scroll.scrolls[&ext_id].offset - 60.0).abs() < 0.5);

    // Splicing `dirty-inner` shifts `vp-ext` by +2 indices and fires `on_mount`, whose follow-up
    // commit calls `capture_keeps` while `tree.built` is `false`.
    let rebuilds0 = rt.core().stats.rebuilds;
    rt.update_retained(|s, tx| {
        s.mount_child = true;
        tx.instant();
        s.dirty_inner.invalidate();
    });
    rt.core_mut().capture_keeps_scoped(&mut Tx::default(), true);
    assert_eq!(rt.core().scroll.requests.keeps().count(), 0);
    assert!(rt.core().scroll.scoped_anchors_skipped);

    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(rt.retained_stats().fallbacks, 0);
    assert_eq!(rt.core().stats.rebuilds, rebuilds0 + 1);
    assert!(rt.state.grow_ext);
    assert_eq!(rt.core().tree.index_of_path("root/vp-ext"), Some(ext_idx0), "stable SlotId keeps vp-ext at its slot");
    assert_eq!(rt.core().tree.walk_present().position(|s| s == ext_idx0), Some(ext_dfs0 + 2), "splicing dirty-inner shifts vp-ext by +2 in DFS order");
    assert!(!rt.core().scroll.scoped_anchors_skipped);
    assert!(rt.core().scroll.scoped_anchor_skips.is_empty());
    let ext_off = rt.core().scroll.scrolls[&ext_id].offset;
    assert!((ext_off - 120.0).abs() < 0.5, "expected exterior viewport anchored at 120, got {ext_off}");
}

#[test]
fn scoped_anchor_capture_cancel_viewport_and_unbuilt_capture_restore() {
    let mut rt = scoped_runtime(true);
    let pref_id = rt.core().tree.id_of_path("root/dirty-outer-2").unwrap();
    rt.update_retained(|s, tx| {
        s.tick = 1;
        tx.instant();
        s.dirty_inner.invalidate();
    });
    rt.core_mut().capture_keeps_scoped(&mut Tx::default(), true);
    assert_eq!(kept_viewports(&rt), vec!["root/vp-enclosing"]);
    assert_eq!(rt.core().scroll.scoped_anchor_skips.len(), 3);

    {
        let core = rt.core_mut();
        core.scroll.cancel_viewport(&core.tree.built_ids, "root/dirty-outer-2", Some(pref_id));
    }
    assert!(rt.core().scroll.scoped_anchors_skipped);
    assert_eq!(rt.core().scroll.scoped_anchor_skips.len(), 2);

    rt.core_mut().commit.set_state_unchanged(true);
    rt.commit(&Tx::default());
    assert_eq!(rt.retained_stats().splices, 1);
    assert!(!rt.core().tree.built);
    assert!(rt.core().scroll.scoped_anchors_skipped);

    rt.core_mut().capture_keeps(&mut Tx::default());
    assert_eq!(
        kept_viewports(&rt),
        vec!["root/dirty-outer/vp-descendant", "root/vp-enclosing", "root/vp-ext"]
    );
    assert!(!rt.core().scroll.scoped_anchors_skipped);
    assert!(rt.core().scroll.scoped_anchor_skips.is_empty());
}
