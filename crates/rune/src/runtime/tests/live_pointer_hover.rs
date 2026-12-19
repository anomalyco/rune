//! Clean-room unit tests for live-only `pointer_move` + `on_hover_change` hover frames over
//! virtualized lists, unchanged hit-grid reuse, and non-empty `pick_reads` / rebuilding hover
//! parity.

use std::borrow::Cow;
use std::cell::Cell;

use super::*;
use crate::{Live, text};

const DT: f64 = 1.0 / 60.0;

fn element_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing presented element {key:?}"))
}

#[test]
fn live_only_pointer_move_over_virtual_list_updates_highlight_with_zero_rebuilds_and_no_cold_tx() {
    struct App {
        views: Cell<usize>,
        hl_rect: Live<[f32; 4]>,
        hl_alpha: Live<f32>,
        moves: usize,
        enters: usize,
        leaves: usize,
        saw_cold_tx: bool,
    }

    const ROW_H: f32 = 28.0;
    const ROW_COUNT: usize = 2_000;

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        let list = col().key("rows").w_full().growth(crate::GrowthSpec::default()).virtual_rows(
            ROW_COUNT,
            ROW_H,
            |_: &App, i| Cow::Owned(format!("row-{i}")),
            |_: &App, i| {
                let row_y = i as f32 * ROW_H;
                el().key(format!("row-{i}"))
                    .w_full()
                    .h(ROW_H)
                    .on_pointer_move_local(move |s: &mut App, _, tx| {
                        if tx.cold.is_some() {
                            s.saw_cold_tx = true;
                        }
                        tx.live_only();
                        s.moves += 1;
                        s.hl_rect.set([0.0, row_y, 400.0, ROW_H]);
                        s.hl_alpha.set(1.0);
                    })
                    .on_hover_change(|s: &mut App, inside, tx| {
                        if tx.cold.is_some() {
                            s.saw_cold_tx = true;
                        }
                        tx.live_only();
                        if inside {
                            s.enters += 1;
                        } else {
                            s.leaves += 1;
                        }
                    })
                    .child(text(format!("Row {i}")))
            },
        );
        let highlight = el()
            .key("highlight")
            .absolute(0.0, 0.0)
            .size(400.0, ROW_H)
            .fill(Color::WHITE)
            .live_rect(&s.hl_rect)
            .live_opacity(&s.hl_alpha)
            .hover_passes_below();
        col()
            .key("root")
            .size(400.0, 420.0)
            .child(
                col()
                    .key("scroll")
                    .size(400.0, 420.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(list)
                    .child(highlight),
            )
    }

    let mut rt = Runtime::new(
        App {
            views: Cell::new(0),
            hl_rect: Live::new([0.0, 0.0, 400.0, ROW_H]),
            hl_alpha: Live::new(0.0),
            moves: 0,
            enters: 0,
            leaves: 0,
            saw_cold_tx: false,
        },
        view,
        (400.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..16 {
        if !rt.frame(DT) {
            break;
        }
    }

    let views0 = rt.state.views.get();
    let commits0 = rt.commit.commits;

    for row_idx in 0..10usize {
        let y = row_idx as f32 * ROW_H + ROW_H * 0.5;
        rt.pointer_move(120.0, y);
        rt.frame(DT);

        assert_eq!(rt.state.views.get(), views0, "row {row_idx}: live_only hover must not rebuild view");
        assert_eq!(rt.commit.commits, commits0, "row {row_idx}: live_only hover must not commit");
        assert!(!rt.state.saw_cold_tx, "row {row_idx}: empty pick_reads must not allocate TxCold");
        assert_eq!(rt.state.moves, row_idx + 1);
        assert_eq!(rt.state.enters, row_idx + 1);
        assert_eq!(rt.state.leaves, row_idx);

        let hl = element_by_key(&rt, "highlight");
        let want_y = row_idx as f32 * ROW_H;
        assert!(
            (hl.rect[0] - 0.0).abs() < 1e-3
                && (hl.rect[1] - want_y).abs() < 1e-3
                && (hl.rect[2] - 400.0).abs() < 1e-3
                && (hl.rect[3] - ROW_H).abs() < 1e-3,
            "row {row_idx}: highlight rect {:?} != [0, {want_y}, 400, {ROW_H}]",
            hl.rect,
        );
        assert!((hl.opacity - 1.0).abs() < 1e-3, "row {row_idx}: highlight alpha {}", hl.opacity);
    }

    rt.pointer_leave();
    rt.frame(DT);
    assert_eq!(rt.state.views.get(), views0, "pointer_leave live_only must not rebuild view");
    assert_eq!(rt.state.leaves, 10, "pointer_leave must deliver final leave");
    assert!(!rt.state.saw_cold_tx);
}

#[test]
fn live_only_pointer_move_reuses_unchanged_hit_grid_across_frames() {
    struct App {
        views: Cell<usize>,
        hl_rect: Live<[f32; 4]>,
        hl_alpha: Live<f32>,
        moves: usize,
    }

    const ROW_H: f32 = 8.0;
    const ROWS: usize = 80;

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        let rows = (0..ROWS).map(|i| {
            let row_y = i as f32 * ROW_H;
            el().key(format!("r{i}"))
                .w_full()
                .h(ROW_H)
                .on_pointer_move_local(move |s: &mut App, _, tx| {
                    tx.live_only();
                    s.moves += 1;
                    s.hl_rect.set([0.0, row_y, 200.0, ROW_H]);
                    s.hl_alpha.set(0.75);
                })
        });
        col()
            .key("root")
            .size(200.0, ROWS as f32 * ROW_H)
            .children(rows)
            .child(
                el().key("hl")
                    .absolute(0.0, 0.0)
                    .size(200.0, ROW_H)
                    .fill(Color::WHITE)
                    .live_rect(&s.hl_rect)
                    .live_opacity(&s.hl_alpha)
                    .hover_passes_below(),
            )
    }

    let mut rt = Runtime::new(
        App {
            views: Cell::new(0),
            hl_rect: Live::new([0.0, 0.0, 200.0, ROW_H]),
            hl_alpha: Live::new(0.0),
            moves: 0,
        },
        view,
        (200.0, ROWS as f32 * ROW_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.hit.hits().len() >= 64, "scene must exceed spatial grid threshold");

    let views0 = rt.state.views.get();
    for i in 0..6usize {
        rt.pointer_move(50.0, i as f32 * ROW_H + 4.0);
        rt.frame(DT);
        assert_eq!(rt.state.views.get(), views0);
        assert_eq!(rt.state.moves, i + 1);
        let hl = element_by_key(&rt, "hl");
        assert!((hl.rect[1] - i as f32 * ROW_H).abs() < 1e-3);
        assert!((hl.opacity - 0.75).abs() < 1e-3);
    }
    assert_eq!(
        rt.hit.hits_grid_rebuilds(),
        1,
        "unchanged hit list must carry spatial grid across live_only hover frames",
    );
}

#[test]
fn non_empty_pick_reads_and_rebuilding_hover_handlers_preserve_parity() {
    struct App {
        views: Cell<usize>,
        commit_on_pick: bool,
        picked_path: Option<String>,
        hovered_label: bool,
        alpha: Live<f32>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        let mut root = col().key("root").size(240.0, 120.0);
        root = root.child(
            el().key("pick-row")
                .size(240.0, 40.0)
                .fill(Color::BLACK)
                .hover_group()
                .on_pointer_move_local(|s: &mut App, p, tx| {
                    tx.live_only();
                    let do_commit = s.commit_on_pick;
                    tx.element_at(p.window_x, p.window_y, move |s: &mut App, picked, tx| {
                        s.picked_path = picked.map(|hit| hit.path().to_owned());
                        s.alpha.set(0.5);
                        if !do_commit {
                            tx.live_only();
                        }
                    });
                })
                .child(el().key("dot").size(10.0, 10.0).fill(Color::WHITE).live_opacity(&s.alpha)),
        );
        let mut rebuild_row = el()
            .key("rebuild-row")
            .size(240.0, 40.0)
            .fill(Color::BLACK)
            .hover_group()
            .on_hover_change(|s: &mut App, inside, _| {
                s.hovered_label = inside;
            })
            .child(el().key("light").size(16.0, 16.0).fill(Color::WHITE).group_opacity(0.0, 1.0));
        if s.hovered_label {
            rebuild_row = rebuild_row.child(text("hovered").key("badge"));
        }
        root.child(rebuild_row)
    }

    let mut rt = Runtime::new(
        App {
            views: Cell::new(0),
            commit_on_pick: false,
            picked_path: None,
            hovered_label: false,
            alpha: Live::new(1.0),
        },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let views0 = rt.state.views.get();

    // Non-empty pick_reads with tx.live_only(): callback runs, live value updates, 0 view rebuilds.
    rt.pointer_move(40.0, 20.0);
    rt.frame(DT);
    assert_eq!(rt.state.views.get(), views0, "live_only pick_read must skip view rebuild");
    assert!(
        rt.state.picked_path.as_deref().is_some_and(|p| p.contains("pick-row")),
        "element_at callback must observe pick-row, got {:?}",
        rt.state.picked_path,
    );
    assert!((element_by_key(&rt, "dot").opacity - 0.5).abs() < 1e-3);

    // Non-empty pick_reads without tx.live_only(): triggers view commit.
    rt.state.commit_on_pick = true;
    rt.pointer_move(60.0, 20.0);
    rt.frame(DT);
    assert_eq!(rt.state.views.get(), views0 + 1, "non-live_only pick_read must commit view");

    // Tree-mutating on_hover_change starts hover visuals on the same frame (#5582 parity).
    rt.pointer_move(40.0, 60.0);
    rt.frame(DT);
    assert!(rt.state.hovered_label);
    assert_eq!(rt.state.views.get(), views0 + 2);
    assert!(
        element_by_key(&rt, "light").opacity > 0.0,
        "group_opacity must light on same frame after tree-mutating on_hover_change",
    );
}

#[test]
fn queue_pointer_move_hits_handles_stale_and_cyclic_parent_links() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(160.0, 100.0)
            .child(
                col()
                    .key("branch")
                    .size(120.0, 60.0)
                    .on_pointer_move_local(|_: &mut (), _, _| {})
                    .child(
                        el().key("leaf")
                            .size(80.0, 40.0)
                            .on_pointer_move_local(|_: &mut (), _, _| {}),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (160.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let len = rt.core().tree.nodes.len();
    let leaf = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("leaf"))
        .expect("leaf node");
    let branch = rt.core().tree.nodes[leaf].parent().expect("leaf parent");
    let leaf_path = rt.core().tree.nodes[leaf].path.to_string();
    let branch_path = rt.core().tree.nodes[branch].path.to_string();

    // Out-of-bounds `top` index returns cleanly without panicking.
    let before = rt.core().frame.queue.len();
    rt.core_mut().queue_pointer_move_hits(20.0, 20.0, len + 10);
    assert_eq!(rt.core().frame.queue.len(), before);

    // Stale out-of-bounds parent index does not panic and still delivers `leaf`.
    rt.core_mut().tree.nodes[leaf].set_parent(Some(len + 10));
    let before = rt.core().frame.queue.len();
    rt.core_mut().queue_pointer_move_hits(20.0, 20.0, leaf);
    let queued: Vec<&str> = rt
        .core()
        .frame
        .queue
        .iter()
        .skip(before)
        .filter_map(|a| match a {
            Action::PointerMove(p, _) => Some(p.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(queued, vec![leaf_path.as_str()]);

    // Cyclic parent links (`leaf <-> branch`) terminate without hanging and deliver both hits.
    rt.core_mut().tree.nodes[leaf].set_parent(Some(branch));
    rt.core_mut().tree.nodes[branch].set_parent(Some(leaf));
    let before = rt.core().frame.queue.len();
    rt.core_mut().queue_pointer_move_hits(20.0, 20.0, leaf);
    let queued: Vec<&str> = rt
        .core()
        .frame
        .queue
        .iter()
        .skip(before)
        .filter_map(|a| match a {
            Action::PointerMove(p, _) => Some(p.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(queued, vec![branch_path.as_str(), leaf_path.as_str()]);
}

#[test]
fn collect_keyed_descendants_includes_leaf_in_non_preorder_tree() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root")
            .size(120.0, 80.0)
            .child(
                el().key("branch")
                    .size(100.0, 60.0)
                    .child(el().key("leaf").size(80.0, 40.0)),
            )
    }

    let mut rt = Runtime::new((), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let root = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("root"))
        .expect("root node");
    let branch = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("branch"))
        .expect("branch node");
    let leaf = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("leaf"))
        .expect("leaf node");
    assert_eq!((root, branch, leaf), (0, 1, 2));
    let leaf_path = rt.core().tree.nodes[leaf].path.to_string();

    // Rearrange into non-preorder `[root, leaf(parent=branch), branch(parent=root)]`.
    let (leaf_idx, branch_idx) = (branch, leaf);
    let core = rt.core_mut();
    core.tree.nodes.swap(leaf_idx, branch_idx);
    core.tree.root_origins.swap(leaf_idx, branch_idx);
    core.tree.nodes[leaf_idx].set_parent(Some(branch_idx));
    core.tree.nodes[branch_idx].set_parent(Some(root));
    core.paint.drawn.swap(leaf_idx, branch_idx);
    core.paint.inh_scratch.swap(leaf_idx, branch_idx);
    if core.paint.drawn_scale.len() > branch_idx {
        core.paint.drawn_scale.swap(leaf_idx, branch_idx);
    }

    let mut paths = Vec::new();
    rt.core().collect_keyed_descendants(root, 20.0, 20.0, &mut paths);
    assert_eq!(
        paths,
        vec![leaf_path.clone()],
        "non-preorder [root, leaf(parent=branch), branch(parent=root)] must include leaf",
    );

    // Also verify when only `leaf` is keyed (single-match fast path).
    rt.core_mut().tree.nodes[branch_idx].key = crate::runtime::NodeKey::NONE;
    paths.clear();
    rt.core().collect_keyed_descendants(root, 20.0, 20.0, &mut paths);
    assert_eq!(
        paths,
        vec![leaf_path],
        "non-preorder single keyed leaf must be collected when branch is unkeyed",
    );
}

#[test]
fn collect_keyed_descendants_includes_leaf_in_bfs_topological_tree() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root")
            .size(120.0, 80.0)
            .child(
                el().key("branch")
                    .absolute(0.0, 0.0)
                    .size(100.0, 60.0)
                    .child(el().key("leaf").size(80.0, 40.0)),
            )
            .child(el().key("sibling").absolute(0.0, 0.0).size(100.0, 60.0))
    }

    let mut rt = Runtime::new((), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let root = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("root"))
        .expect("root node");
    let branch = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("branch"))
        .expect("branch node");
    let leaf = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("leaf"))
        .expect("leaf node");
    let sibling = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("sibling"))
        .expect("sibling node");
    assert_eq!((root, branch, leaf, sibling), (0, 1, 2, 3));
    let leaf_path = rt.core().tree.nodes[leaf].path.to_string();

    // Rearrange into BFS topological order `[root, branch(0), sibling(0), leaf(1)]`,
    // where `parent < index` holds everywhere yet `branch`'s child `leaf` sits after `sibling`.
    let (sibling_idx, leaf_idx) = (leaf, sibling);
    let core = rt.core_mut();
    core.tree.nodes.swap(sibling_idx, leaf_idx);
    core.tree.root_origins.swap(sibling_idx, leaf_idx);
    core.tree.nodes[branch].set_parent(Some(root));
    core.tree.nodes[sibling_idx].set_parent(Some(root));
    core.tree.nodes[leaf_idx].set_parent(Some(branch));
    core.paint.drawn.swap(sibling_idx, leaf_idx);
    core.paint.inh_scratch.swap(sibling_idx, leaf_idx);
    if core.paint.drawn_scale.len() > leaf_idx {
        core.paint.drawn_scale.swap(sibling_idx, leaf_idx);
    }

    assert!(
        rt.core()
            .tree
            .nodes
            .iter()
            .enumerate()
            .all(|(i, n)| n.parent().is_none_or(|p| p < i)),
        "BFS layout must still satisfy parent < index everywhere",
    );

    let mut paths = Vec::new();
    rt.core().collect_keyed_descendants(branch, 20.0, 20.0, &mut paths);
    assert_eq!(
        paths,
        vec![leaf_path],
        "BFS [root, branch(0), sibling(0), leaf(1)] querying branch must include leaf",
    );
}
