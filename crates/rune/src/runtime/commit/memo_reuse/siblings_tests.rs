//! Unit and headless parity tests for reusing unchanged flattened sibling spans around a single
//! keyed, fixed-footprint, non-input [`RetainedRegion`] child under a warm [`memo`] / [`region`].

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;
use crate::render::Instance;
use crate::{
    Color, Cx, El, Env, GrowthSpec, Provided, RetainedRegion, Runtime, ScrollSpec, TextEdit, TextStyle, Tx,
    col, el, memo, region, row, text, text_input,
};

fn find_live<'a>(els: &'a [crate::ElementInfo], key: &str) -> Option<&'a crate::ElementInfo> {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn assert_same_state<S: 'static>(memo_rt: &Runtime<S>, fresh_rt: &Runtime<S>, step: &str) {
    let ma = memo_rt.core();
    let fb = fresh_rt.core();
    assert_eq!(
        ma.tree.live_len(),
        fb.tree.live_len(),
        "{step}: node count"
    );
    for (idx, ((sa, a), (sb, b))) in ma.tree.walk_nodes().zip(fb.tree.walk_nodes()).enumerate() {
        assert_eq!(a.id, b.id, "{step}: node[{idx}] ({}) id", a.path);
        assert_eq!(a.path, b.path, "{step}: node[{idx}] path");
        assert_eq!(a.key, b.key, "{step}: node[{idx}] key");
        assert_eq!(a.role(), b.role(), "{step}: node[{idx}] role");
        assert_eq!(a.label, b.label, "{step}: node[{idx}] label");
        assert_eq!(
            a.parent().and_then(|p| ma.tree.get_node(p)).map(|n| n.path.as_str()),
            b.parent().and_then(|p| fb.tree.get_node(p)).map(|n| n.path.as_str()),
            "{step}: node[{idx}] parent",
        );
        assert_eq!(ma.node_local(sa), fb.node_local(sb), "{step}: node[{idx}] local ({})", a.path);
        assert_eq!(
            ma.node_target(sa), fb.node_target(sb),
            "{step}: node[{idx}] target ({})",
            a.path
        );
        assert_eq!(ma.node_inset(a), fb.node_inset(b), "{step}: node[{idx}] inset ({})", a.path);
        assert_eq!(a.inert(), b.inert(), "{step}: node[{idx}] inert ({})", a.path);
        assert_eq!(
            a.vis.opacity.to_bits(),
            b.vis.opacity.to_bits(),
            "{step}: node[{idx}] opacity ({})",
            a.path
        );
        assert_eq!(
            a.vis.paint_alpha.to_bits(),
            b.vis.paint_alpha.to_bits(),
            "{step}: node[{idx}] paint_alpha ({})",
            a.path
        );
        assert_eq!(
            a.vis.fill, b.vis.fill,
            "{step}: node[{idx}] fill ({})",
            a.path
        );
        assert_eq!(
            a.vis.radii(),
            b.vis.radii(),
            "{step}: node[{idx}] radius ({})",
            a.path
        );
        assert_eq!(
            a.text().map(|t| (&t.content, t.color, t.shape())),
            b.text().map(|t| (&t.content, t.color, t.shape())),
            "{step}: node[{idx}] text ({})",
            a.path
        );
    }

    assert_eq!(ma.hit.hits, fb.hit.hits, "{step}: hit rects");

    let (ea, eb) = (memo_rt.elements(), fresh_rt.elements());
    assert_eq!(ea.len(), eb.len(), "{step}: ElementInfo count");
    for (i, (a, b)) in ea.iter().zip(&eb).enumerate() {
        assert_eq!(
            (
                &a.path,
                &a.key,
                a.exiting,
                a.focused,
                a.focus_visible,
                a.inert,
                &a.text,
                &a.selected,
                a.caret
            ),
            (
                &b.path,
                &b.key,
                b.exiting,
                b.focused,
                b.focus_visible,
                b.inert,
                &b.text,
                &b.selected,
                b.caret
            ),
            "{step}: ElementInfo[{i}] identity/state",
        );
        assert_eq!(
            (a.rect, a.target, a.visible),
            (b.rect, b.target, b.visible),
            "{step}: ElementInfo[{i}] ({}) geometry",
            a.path,
        );
    }

    assert_eq!(
        ma.instances.len(),
        fb.instances.len(),
        "{step}: instance count"
    );
    let bytes_a: &[u8] = bytemuck::cast_slice::<Instance, u8>(&ma.instances);
    let bytes_b: &[u8] = bytemuck::cast_slice::<Instance, u8>(&fb.instances);
    assert_eq!(bytes_a, bytes_b, "{step}: painted instance bytes mismatch");
}

fn test_inherited() -> InheritedFlatten {
    InheritedFlatten {
        motion: crate::tok::motion::DEFAULT,
        in_row: RowLayout::Free,
        parent_is_stack: false,
        instant_changes: false,
        instant_entrances: false,
        hidden: false,
        inert: false,
        selection_off: false,
        freeze_while_selected: false,
        in_secure: false,
        flow: crate::el::Flow::Ltr,
        directed: false, lang: None, font_synthesis: crate::text::FontSynthesis::ALL, calibrate_baseline: false,
        in_whole_rows: false,
        trace_namespace: None,
        text_wrap: None,
        scale_bits: 1.0f32.to_bits(),
        foreground: None,
    }
}

fn stub_node(id: u64) -> Node {
    let mut flags = types::NodeFlags::default();
    flags.set(types::NodeFlags::IN_FLOW, true);
    Node {
        id: NodeId(id),
        path: types::NodePath::empty(),
        key: types::NodeKey::NONE,
        handlers: Default::default(),
        cold: Default::default(),
        vis: Visual::default(),
        taffy: SlotId(0),
        epoch: 0,
        flags,
        parent_idx: types::ParentIdx::NONE,
        role_tag: crate::el::RoleTag::GROUP,
        vis_flags: crate::el::VisualFlags::default(), layout_flags: Default::default(),
        hover_within_idx: types::NodeTables::NO_HOVER_WITHIN,
        motion_idx: types::NodeTables::DEFAULT_MOTION,
        geom_flags: types::NodeGeomFlags::ZERO, lang_idx: types::NodeTables::NO_LANG,
    }
}

#[test]
fn hot_struct_sizes_stay_locked() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<Node>() <= 104);
}

#[test]
fn commit_flattened_retains_sparse_sibling_spans_and_remaps_slots() {
    let mut tree = types::TreeState::new();
    for i in 0..24usize {
        let mut n = stub_node(100 + i as u64);
        n.taffy = SlotId(i as u32);
        let parent = match i {
            0 => None,
            3 | 4 => Some(2),
            6 | 7 => Some(5),
            _ => Some(0),
        };
        n.set_parent(parent);
        tree.push_node_for_test(n);
    }
    tree.sync_topo();

    let span_for = |tree: &types::TreeState, roots: &[usize], node_count: usize| {
        let root_ids = roots.iter().map(|&r| tree.node(r).id.0).collect();
        FlattenedSiblingSpan {
            roots: rune_core::SmallVec::from(roots),
            node_count,
            root_ids,
            inherited: test_inherited(),
            hover_within: None,
            flags: FlattenedMemo::roots_flags(tree, roots),
        }
    };

    let mut cache = MemoReuseCache::default();
    // Range 0 spans two present direct roots [2, 5] (6 nodes total) -> survives.
    let k0 = SiblingSpanKey { built_id: 10, range_idx: 0 };
    cache.flattened_siblings.insert(k0, span_for(&tree, &[2, 5], 6));
    // Range 1 has a root marked exiting before commit -> must drop.
    let k1 = SiblingSpanKey { built_id: 10, range_idx: 1 };
    cache.flattened_siblings.insert(k1, span_for(&tree, &[10, 11], 2));
    // Range 2 has a root whose NodeId changed -> must drop.
    let k2 = SiblingSpanKey { built_id: 10, range_idx: 2 };
    cache.flattened_siblings.insert(k2, span_for(&tree, &[15, 16], 2));
    // Range 3 has a root marked REBUILT in `delta.updated` -> dropped by `evict_rebuilt_roots`.
    let k3 = SiblingSpanKey { built_id: 10, range_idx: 3 };
    cache.flattened_siblings.insert(k3, span_for(&tree, &[17, 18], 2));

    tree.set_slot_exiting_for_test(11, true);
    tree.sync_topo();
    tree.node_mut(16).id = NodeId(999);
    tree.node_mut(17).flags.set(types::NodeFlags::REBUILT, true);
    let mut delta = types::CommitDelta::default();
    delta.updated.push(17);

    let k_new = SiblingSpanKey { built_id: 20, range_idx: 0 };
    let pending = vec![PendingFlat {
        target: FlatTarget::Sibling(k_new),
        root_slot: 19,
        sibling_roots: rune_core::SmallVec::from([19usize, 20, 21].as_slice()),
        node_count: 3,
        inherited: test_inherited(),
        hover_within: None,
    }];

    cache.evict_rebuilt_roots(&tree, &delta);
    cache.commit_flattened(&tree, Some(pending));

    assert_eq!(cache.flattened_siblings[&k0].roots.as_slice(), &[2, 5]);
    assert_eq!(cache.flattened_siblings[&k0].node_count, 6);
    assert_eq!(cache.flattened_siblings[&k0].root_ids.as_slice(), &[102, 105]);
    assert!(!cache.flattened_siblings.contains_key(&k1));
    assert!(!cache.flattened_siblings.contains_key(&k2));
    assert!(!cache.flattened_siblings.contains_key(&k3));
    assert_eq!(cache.flattened_siblings[&k_new].roots.as_slice(), &[19, 20, 21]);
    assert_eq!(cache.flattened_siblings[&k_new].node_count, 3);
    assert_eq!(cache.flattened_siblings[&k_new].root_ids.as_slice(), &[119, 120, 121]);

    // `remap_all_slots` rewrites surviving roots and drops spans with any unmapped root.
    let mut remap = vec![u32::MAX; tree.slot_cap()];
    for (slot, dst) in remap.iter_mut().enumerate().take(21) {
        *dst = slot as u32;
    }
    remap[2] = 1;
    remap[5] = 3;
    cache.remap_all_slots(&remap);
    assert_eq!(cache.flattened_siblings[&k0].roots.as_slice(), &[1, 3]);
    assert!(!cache.flattened_siblings.contains_key(&k_new));
}

struct SiblingReuseState {
    use_memo: bool,
    outer_tick: u32,
    memo_ver: u32,
    status_step: u32,
    status_extra_badges: usize,
    mount_page: bool,
    reparent_page: bool,
    duplicate_mount: bool,
    theme: Provided<&'static str>,
    status_region: RetainedRegion,
    root_views: Arc<AtomicUsize>,
    status_builds: Arc<AtomicUsize>,
    page_builds: Arc<AtomicUsize>,
}

fn sibling_reuse_view(s: &SiblingReuseState, cx: &mut Cx<SiblingReuseState>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    let status_builds = Arc::clone(&s.status_builds);
    let page_builds = Arc::clone(&s.page_builds);

    let build_page = || {
        page_builds.fetch_add(1, Ordering::Relaxed);
        let status =
            s.status_region
                .view(
                    "status",
                    move |st: &SiblingReuseState, rcx: &mut Cx<SiblingReuseState>| {
                        status_builds.fetch_add(1, Ordering::Relaxed);
                        let mode = rcx.provided::<&'static str>().map_or("none", |p| *p);
                        let mut bar = row().key("status-inner").w_full().h(32.0).child(
                            text(format!("{mode}:step={}", st.status_step)).key("status-label"),
                        );
                        for b in 0..st.status_extra_badges {
                            bar = bar.child(
                                el().key(format!("badge-{b}"))
                                    .size(28.0, 20.0)
                                    .fill(Color::WHITE)
                                    .child(text(format!("B{b}"))),
                            );
                        }
                        bar
                    },
                )
                .w_full()
                .h(32.0);

        let header = row()
            .key("header")
            .w_full()
            .h(40.0)
            .child(text("Workspace Header").key("hdr-title"))
            .child(
                el().key("hdr-pill")
                    .size(44.0, 20.0)
                    .fill(Color::WHITE)
                    .child(text("PRO")),
            );
        let body = col()
            .key("body")
            .w_full()
            .h(120.0)
            .child(text("Line 1").key("b1"))
            .child(text("Line 2").key("b2"))
            .child(text("Line 3").key("b3"));
        let footer_a = row()
            .key("footer-a")
            .w_full()
            .h(28.0)
            .child(text("Footer A").key("fa-txt"));
        let footer_b = row()
            .key("footer-b")
            .w_full()
            .h(28.0)
            .child(text("Footer B").key("fb-txt"));

        col()
            .w_full()
            .h(248.0)
            .child(header)
            .child(body)
            .child(status)
            .child(footer_a)
            .child(footer_b)
    };

    cx.provide(&s.theme, |_| {
        let mut root = col().size(480.0, 320.0).child(
            text(format!("outer={}", s.outer_tick))
                .key("outer-tick")
                .size(480.0, 24.0),
        );
        if s.mount_page {
            let page = if s.use_memo {
                memo("page", s.memo_ver, build_page)
            } else {
                build_page().key("page")
            };
            if s.reparent_page {
                root = root.child(col().key("moved-wrap").w_full().h(248.0).child(page));
            } else {
                root = root.child(page);
            }
        }
        if s.duplicate_mount {
            root = root.child(
                s.status_region
                    .view("dup-status", |st: &SiblingReuseState, _| {
                        text(format!("dup={}", st.status_step)).key("dup-label")
                    })
                    .size(100.0, 24.0),
            );
        }
        root
    })
}

fn make_sibling_pair() -> (Runtime<SiblingReuseState>, Runtime<SiblingReuseState>) {
    let make = |use_memo: bool| {
        Runtime::new(
            SiblingReuseState {
                use_memo,
                outer_tick: 0,
                memo_ver: 1,
                status_step: 1,
                status_extra_badges: 0,
                mount_page: true,
                reparent_page: false,
                duplicate_mount: false,
                theme: Provided::new("dark"),
                status_region: RetainedRegion::new(),
                root_views: Arc::new(AtomicUsize::new(0)),
                status_builds: Arc::new(AtomicUsize::new(0)),
                page_builds: Arc::new(AtomicUsize::new(0)),
            },
            sibling_reuse_view,
            (480.0, 320.0),
            Env::new(true, 1.0),
        )
    };
    (make(true), make(false))
}

#[test]
fn unchanged_siblings_around_fixed_retained_child_reuse_flattened_nodes_with_full_parity() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    let (mut memo_rt, mut fresh_rt) = make_sibling_pair();
    memo_rt.frame(0.0);
    fresh_rt.frame(0.0);
    assert_same_state(&memo_rt, &fresh_rt, "initial");
    assert!(memo_rt.state.status_region.is_mounted());
    assert_eq!(memo_rt.core().commit.memo_reuse.flattened_siblings.len(), 2);
    assert!(memo_rt.verify_retained_regions().is_empty());

    // Prefix: header (4 nodes: header, hdr-title, hdr-pill, text) + body (4 nodes: body, b1, b2, b3) = 8.
    // Suffix: footer-a (2 nodes) + footer-b (2 nodes) = 4. Total eligible sibling nodes = 12.
    let expected_sibling_nodes = 12usize;

    // 1. Unrelated outer state + untracked retained-region state change during full rebuild:
    //    warm parent memo hits, siblings reuse all 12 flattened nodes, while retained child
    //    rebuilds fresh against updated `&S` and preserves `Provided` scope.
    let page_builds_before = memo_rt.state.page_builds.load(Ordering::Relaxed);
    let status_builds_before = memo_rt.state.status_builds.load(Ordering::Relaxed);
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, tx| {
            s.outer_tick += 1;
            s.status_step = 42;
            s.status_extra_badges = 2;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_state(
        &memo_rt,
        &fresh_rt,
        "warm-rebuild-with-untracked-retained-update",
    );
    assert_eq!(
        memo_rt.state.page_builds.load(Ordering::Relaxed),
        page_builds_before,
        "parent memo closure must hit warm"
    );
    assert_eq!(
        memo_rt.state.status_builds.load(Ordering::Relaxed),
        status_builds_before + 1,
        "retained child builder must still rebuild fresh on every full rebuild"
    );
    assert_eq!(
        memo_rt.core().commit.memo_reuse.last_reused_nodes,
        expected_sibling_nodes,
        "all prefix and suffix sibling nodes must reuse flattened spans"
    );
    assert_eq!(
        find_live(&memo_rt.elements(), "status-label").and_then(|e| e.text.as_deref()),
        Some("dark:step=42")
    );
    assert!(memo_rt.verify_retained_regions().is_empty());

    // 2. Independent isolated `RetainedRegion` splice shifts suffix sibling indices by changing
    //    the retained child's internal node count; root `view()` is NOT called.
    let views_before = memo_rt.state.root_views.load(Ordering::Relaxed);
    memo_rt.update_retained(|s, tx| {
        s.status_step = 77;
        s.status_extra_badges = 4;
        tx.instant();
        s.status_region.invalidate();
    });
    fresh_rt.update(|s, tx| {
        s.status_step = 77;
        s.status_extra_badges = 4;
        tx.instant();
    });
    memo_rt.frame(1.0 / 60.0);
    fresh_rt.frame(1.0 / 60.0);
    assert_eq!(
        memo_rt.state.root_views.load(Ordering::Relaxed),
        views_before
    );
    assert_eq!(memo_rt.retained_stats().splices, 1);
    assert_same_state(&memo_rt, &fresh_rt, "after-isolated-splice");
    assert_eq!(
        memo_rt.core().commit.memo_reuse.flattened_siblings.len(),
        2,
        "sibling spans must survive and rebase across isolated retained splices"
    );

    // 3. Subsequent unrelated full rebuild after the splice still reuses both sibling ranges
    //    at their shifted indices!
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, tx| {
            s.outer_tick += 1;
            s.status_step = 88;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_state(&memo_rt, &fresh_rt, "warm-rebuild-after-splice");
    assert_eq!(
        memo_rt.core().commit.memo_reuse.last_reused_nodes,
        expected_sibling_nodes
    );
    assert!(memo_rt.verify_retained_regions().is_empty());

    // 4. Reparenting the memo moves the retained child to a new path: reuse is rejected on the
    //    move commit (zero stale paths) and resumes cleanly on the next steady commit.
    let gen_before_move = memo_rt.state.status_region.generation();
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, tx| {
            s.reparent_page = true;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_state(&memo_rt, &fresh_rt, "reparent-move");
    assert_eq!(
        memo_rt.core().commit.memo_reuse.last_reused_nodes,
        0,
        "reparent must not reuse old paths"
    );
    assert!(memo_rt.state.status_region.generation() > gen_before_move);

    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, tx| {
            s.outer_tick += 1;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_state(&memo_rt, &fresh_rt, "steady-after-reparent");
    assert_eq!(
        memo_rt.core().commit.memo_reuse.last_reused_nodes,
        expected_sibling_nodes
    );

    // 5. Duplicate mount of the same `RetainedRegion` handle in one pass disables sibling reuse.
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, tx| {
            s.duplicate_mount = true;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_state(&memo_rt, &fresh_rt, "duplicate-mount");
    assert_eq!(memo_rt.core().commit.memo_reuse.last_reused_nodes, 0);

    // 6. Logical unmount disconnects the retained region immediately and fires on_unmount.
    let unmounted = Arc::new(AtomicUsize::new(0));
    let u = Arc::clone(&unmounted);
    let _sub = memo_rt.state.status_region.on_unmount(move || {
        u.fetch_add(1, Ordering::Relaxed);
    });
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, tx| {
            s.duplicate_mount = false;
            s.mount_page = false;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_state(&memo_rt, &fresh_rt, "unmounted");
    assert!(!memo_rt.state.status_region.is_mounted());
    assert_eq!(unmounted.load(Ordering::Relaxed), 1);

    // 7. Remounting after logical unmount allocates a fresh odd generation without stale reuse.
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, tx| {
            s.mount_page = true;
            s.reparent_page = false;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_state(&memo_rt, &fresh_rt, "remounted");
    assert!(memo_rt.state.status_region.is_mounted());
    assert_eq!(memo_rt.core().commit.memo_reuse.last_reused_nodes, 0);
}

struct MidBuildSiblingState {
    outer_tick: u32,
    value: Arc<AtomicUsize>,
    inject_once: Arc<AtomicBool>,
    region: RetainedRegion,
    root_views: Arc<AtomicUsize>,
}

fn mid_build_sibling_view(s: &MidBuildSiblingState, _: &mut Cx<MidBuildSiblingState>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    let val = Arc::clone(&s.value);
    let inject = Arc::clone(&s.inject_once);
    let tok = s.region.token();
    col()
        .size(300.0, 120.0)
        .child(
            text(format!("t={}", s.outer_tick))
                .key("t")
                .size(300.0, 20.0),
        )
        .child(region("host", || {
            col()
                .w_full()
                .h(100.0)
                .child(
                    row()
                        .key("pre")
                        .w_full()
                        .h(30.0)
                        .child(text("Prefix").key("pre-txt")),
                )
                .child(
                    s.region
                        .view("slot", move |_: &MidBuildSiblingState, _| {
                            let seen = val.load(Ordering::Relaxed);
                            if inject.swap(false, Ordering::Relaxed) {
                                val.store(99, Ordering::Relaxed);
                                let _ = tok.invalidate();
                            }
                            text(format!("v={seen}")).key("slot-txt").size(300.0, 30.0)
                        })
                        .size(300.0, 30.0),
                )
                .child(
                    row()
                        .key("post")
                        .w_full()
                        .h(30.0)
                        .child(text("Suffix").key("post-txt")),
                )
        }))
}

#[test]
fn mid_build_invalidation_survives_with_warm_sibling_reuse() {
    let value = Arc::new(AtomicUsize::new(1));
    let inject_once = Arc::new(AtomicBool::new(false));
    let root_views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        MidBuildSiblingState {
            outer_tick: 0,
            value: Arc::clone(&value),
            inject_once: Arc::clone(&inject_once),
            region: RetainedRegion::new(),
            root_views: Arc::clone(&root_views),
        },
        mid_build_sibling_view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.core().commit.memo_reuse.flattened_siblings.len(), 2);

    inject_once.store(true, Ordering::Relaxed);
    rt.update(|s, tx| {
        s.outer_tick += 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.core().commit.memo_reuse.last_reused_nodes,
        4,
        "prefix + suffix siblings reused"
    );
    assert_eq!(
        find_live(&rt.elements(), "slot-txt").and_then(|e| e.text.as_deref()),
        Some("v=1")
    );
    assert!(
        rt.stale(),
        "mid-build invalidation must survive commit_staged"
    );

    let views_before = root_views.load(Ordering::Relaxed);
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), views_before);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(
        find_live(&rt.elements(), "slot-txt").and_then(|e| e.text.as_deref()),
        Some("v=99")
    );
}

struct VirtualSiblingState {
    use_memo: bool,
    outer_tick: u32,
    status_tick: u32,
    status: RetainedRegion,
    row_builds: Arc<AtomicUsize>,
}

fn virtual_sibling_view(s: &VirtualSiblingState, _: &mut Cx<VirtualSiblingState>) -> El {
    let row_builds = Arc::clone(&s.row_builds);
    let build_panel = || {
        let header = row()
            .key("v-hdr")
            .w_full()
            .h(24.0)
            .child(text("Header").key("v-hdr-txt"));
        let scroller = col()
            .key("v-scroll")
            .size(320.0, 160.0)
            .scroll(ScrollSpec::default())
            .child(col().key("v-list").w(320.0).growth(GrowthSpec::default()).virtual_rows(
                80,
                28.0,
                |_: &VirtualSiblingState, i| Cow::Owned(format!("row-{i}")),
                move |_: &VirtualSiblingState, i| {
                    row_builds.fetch_add(1, Ordering::Relaxed);
                    el().size(320.0, 32.0)
                        .fill(Color::WHITE)
                        .child(text(format!("Item {i}")))
                },
            ));
        let status = s
            .status
            .view("v-status", |st: &VirtualSiblingState, _| {
                text(format!("s={}", st.status_tick))
                    .key("v-status-txt")
                    .size(320.0, 28.0)
            })
            .size(320.0, 28.0);
        let footer = row()
            .key("v-ftr")
            .w_full()
            .h(24.0)
            .child(text("Footer").key("v-ftr-txt"));

        col()
            .w_full()
            .h(236.0)
            .child(header)
            .child(scroller)
            .child(status)
            .child(footer)
    };

    col()
        .size(320.0, 260.0)
        .child(
            text(format!("outer={}", s.outer_tick))
                .key("v-outer")
                .size(320.0, 24.0),
        )
        .child(if s.use_memo {
            region("v-panel", build_panel)
        } else {
            build_panel().key("v-panel")
        })
}

#[test]
fn virtual_scrolling_sibling_stays_unaffected_and_keeps_list_reuse_with_retained_sibling() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    let make = |use_memo: bool| {
        Runtime::new(
            VirtualSiblingState {
                use_memo,
                outer_tick: 0,
                status_tick: 0,
                status: RetainedRegion::new(),
                row_builds: Arc::new(AtomicUsize::new(0)),
            },
            virtual_sibling_view,
            (320.0, 260.0),
            Env::new(true, 1.0),
        )
    };
    let (mut memo_rt, mut fresh_rt) = (make(true), make(false));
    memo_rt.frame(0.0);
    fresh_rt.frame(0.0);
    // Let overscan settle cleanly on both runtimes.
    for _ in 0..3 {
        memo_rt.frame(1.0 / 60.0);
        fresh_rt.frame(1.0 / 60.0);
    }
    assert_same_state(&memo_rt, &fresh_rt, "virtual-initial");
    assert_eq!(
        memo_rt.core().commit.memo_reuse.flattened_siblings.len(),
        2,
        "header and footer sibling ranges must be tracked around virtual_rows + retained"
    );

    // Warm-up rebuild after overscan settle records `flattened_lists` while already reusing
    // header + footer sibling spans.
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, tx| {
            s.outer_tick += 1;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_state(&memo_rt, &fresh_rt, "virtual-warmup-rebuild");
    assert!(
        memo_rt.core().commit.memo_reuse.last_reused_nodes >= 4,
        "header and footer sibling spans must reuse on warm-up rebuild"
    );

    // Steady warm rebuild: header + footer reuse sibling spans AND virtual_rows keeps its
    // mounted rows via `keeps_list_window` (zero row rebuilds!).
    let row_builds_before = memo_rt.state.row_builds.load(Ordering::Relaxed);
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, tx| {
            s.outer_tick += 1;
            s.status_tick += 1;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_state(&memo_rt, &fresh_rt, "virtual-warm-rebuild");
    assert_eq!(
        memo_rt.state.row_builds.load(Ordering::Relaxed),
        row_builds_before,
        "unchanged virtual_rows sibling inside region must keep its mounted window"
    );
    assert!(
        memo_rt.core().commit.memo_reuse.last_reused_nodes > 4,
        "header, footer, and kept virtual list nodes must all be reused"
    );

    // Scrolling the virtual_rows sibling remounts cleanly (not blocked by sibling RetainedRegion).
    let remounts_before = memo_rt.core().stats.remounts;
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update_if(|_, tx| {
            tx.instant();
            tx.scroll_to_y("v-scroll", 640.0);
            false
        });
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
    }
    assert_same_state(&memo_rt, &fresh_rt, "virtual-after-scroll");
    assert!(
        memo_rt.core().stats.remounts > remounts_before,
        "scrolling virtual sibling should still take the cheap Remount path"
    );

    // After scrolling, another unrelated rebuild still reuses header + footer and stays in parity!
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, tx| {
            s.outer_tick += 1;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }
    assert_same_state(&memo_rt, &fresh_rt, "virtual-rebuild-after-scroll");
    assert!(memo_rt.core().commit.memo_reuse.last_reused_nodes >= 4);
    assert!(memo_rt.verify_retained_regions().is_empty());
}

#[derive(Clone, Copy, Debug)]
enum BlockerKind {
    AutoHeight,
    InputChild,
    NestedRetained,
    SecureChild,
    FocusInside,
}

struct BlockerState {
    use_memo: bool,
    outer_tick: u32,
    kind: BlockerKind,
    edit: TextEdit,
    outer_reg: RetainedRegion,
    inner_reg: RetainedRegion,
}

fn blocker_view(s: &BlockerState, _: &mut Cx<BlockerState>) -> El {
    let kind = s.kind;
    let build = || {
        let mut host = s
            .outer_reg
            .view("b-ret", move |st: &BlockerState, _| match kind {
                BlockerKind::AutoHeight => text("auto").key("b-auto"),
                BlockerKind::InputChild => text_input(&st.edit, TextStyle::new(14.0, 400.0))
                    .key("b-in")
                    .size(200.0, 28.0),
                BlockerKind::NestedRetained => st
                    .inner_reg
                    .view("b-nested", |_: &BlockerState, _| {
                        text("nested").key("b-nested-txt")
                    })
                    .size(120.0, 24.0),
                BlockerKind::SecureChild => text("secret").key("b-sec").secure(),
                BlockerKind::FocusInside => el()
                    .key("b-focusable")
                    .size(100.0, 24.0)
                    .focusable(true)
                    .child(text("btn")),
            });
        if !matches!(kind, BlockerKind::AutoHeight) {
            host = host.size(200.0, 32.0);
        }
        col()
            .w_full()
            .h(120.0)
            .child(
                row()
                    .key("b-pre")
                    .w_full()
                    .h(24.0)
                    .child(text("Pre").key("b-pre-txt")),
            )
            .child(host)
            .child(
                row()
                    .key("b-post")
                    .w_full()
                    .h(24.0)
                    .child(text("Post").key("b-post-txt")),
            )
    };
    col()
        .size(240.0, 150.0)
        .child(
            text(format!("o={}", s.outer_tick))
                .key("b-o")
                .size(240.0, 20.0),
        )
        .child(if s.use_memo {
            memo("b-memo", 1u32, build)
        } else {
            build().key("b-memo")
        })
}

#[test]
fn ineligible_retained_children_fall_back_to_normal_expansion_with_full_parity() {
    for kind in [
        BlockerKind::AutoHeight,
        BlockerKind::InputChild,
        BlockerKind::NestedRetained,
        BlockerKind::SecureChild,
        BlockerKind::FocusInside,
    ] {
        let make = |use_memo: bool| {
            Runtime::new(
                BlockerState {
                    use_memo,
                    outer_tick: 0,
                    kind,
                    edit: TextEdit::new("abc"),
                    outer_reg: RetainedRegion::new(),
                    inner_reg: RetainedRegion::new(),
                },
                blocker_view,
                (240.0, 150.0),
                Env::new(true, 1.0),
            )
        };
        let (mut memo_rt, mut fresh_rt) = (make(true), make(false));
        memo_rt.frame(0.0);
        fresh_rt.frame(0.0);
        if matches!(kind, BlockerKind::FocusInside) {
            for rt in [&mut memo_rt, &mut fresh_rt] {
                rt.update(|_, tx| {
                    tx.focus("b-focusable", true);
                    tx.instant();
                });
                rt.frame(1.0 / 60.0);
            }
        }
        for rt in [&mut memo_rt, &mut fresh_rt] {
            rt.update(|s, tx| {
                s.outer_tick += 1;
                tx.instant();
            });
            rt.frame(1.0 / 60.0);
        }
        assert_same_state(&memo_rt, &fresh_rt, &format!("blocker-{kind:?}"));
        assert_eq!(
            memo_rt.core().commit.memo_reuse.last_reused_nodes,
            0,
            "blocker {kind:?} must not reuse sibling spans"
        );
    }
}
