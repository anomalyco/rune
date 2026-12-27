//! Deterministic parity and cache-reuse tests for lazy screen-space hit grids, per-commit
//! `InputIndices`, and `ActiveModal` surface/host geometry caches (`anomalyco/rune#4382`).

use super::grid::GRID_THRESHOLD;
use super::*;
use crate::{
    Align, Cursor, Cx, El, Env, Key, KeyEvent, Live, Mods, PointerButton, Runtime, ScrollSpec,
    Side, TextEdit, TextStyle, Tx, col, el, row, text, text_input,
};

// ── Independent brute-force linear scan oracles ─────────────────────────────────────────────────

fn brute_authored_opaque(core: &RuntimeCore, mut j: usize) -> bool {
    loop {
        if core.tree.node(j).vis.opacity <= 0.001 {
            return false;
        }
        let Some(p) = core.tree.node(j).parent() else {
            return true;
        };
        j = p;
    }
}

fn brute_top_hit_where(core: &RuntimeCore, x: f32, y: f32, accept: impl Fn(usize) -> bool) -> Option<usize> {
    core.hit.hits.iter().rev().find_map(|&(id, r)| {
        if !core.hit_contains(id, r, x, y) {
            return None;
        }
        let i = core.tree.node_index.get(&id)?;
        (!core.subtree_exiting(i) && core.allowed(i) && accept(i)).then_some(i)
    })
}

fn brute_point_in_modal_layer(
    core: &RuntimeCore,
    layer: &crate::runtime::focus::ActiveModal,
    x: f32,
    y: f32,
) -> bool {
    let in_own = |j: usize| layer.own.get(j).copied().unwrap_or(false) && core.allowed(j);
    if brute_top_hit_where(core, x, y, in_own).is_some() {
        return true;
    }
    core.tree.iter_slot_nodes().any(|(j, n)| {
        in_own(j)
            && !core.subtree_exiting(j)
            && (j == layer.index
                || n.above.is_some()
                || n.is_portal_surface()
                || n.handlers.get().is_some_and(crate::el::Handlers::takes_hit)
                || n.focus.get().is_some_and(|f| f.enabled))
            && brute_authored_opaque(core, j)
            && core.node_contains(j, x, y)
    })
}

fn brute_point_in_host(
    core: &RuntimeCore,
    layer: &crate::runtime::focus::ActiveModal,
    x: f32,
    y: f32,
) -> bool {
    let Some(host_nodes) = &layer.host_nodes else {
        return true;
    };
    let Some(h) = layer.host else {
        return true;
    };
    if brute_authored_opaque(core, h) && core.node_contains(h, x, y) {
        return true;
    }
    core.tree.iter_slot_nodes().any(|(j, n)| {
        host_nodes.get(j).copied().unwrap_or(false)
            && !core.subtree_exiting(j)
            && !n.above.as_ref().is_some_and(|a| a.backdrop)
            && brute_authored_opaque(core, j)
            && core.node_contains(j, x, y)
    })
}

fn brute_modal_blocking_point(core: &RuntimeCore, x: f32, y: f32) -> Option<usize> {
    let scope = core.kbd.modal_scope.as_ref()?;
    let top_allowed = brute_top_hit_where(core, x, y, |_| true);
    for layer in scope.layers.iter().rev() {
        if brute_point_in_modal_layer(core, layer, x, y) {
            return None;
        }
        let Some(host) = layer.host else {
            return Some(layer.index);
        };
        if let Some(t) = top_allowed
            && !layer.host_nodes.as_ref().is_some_and(|hn| hn.get(t).copied().unwrap_or(false))
            && !core.node_holds(t, host)
        {
            continue;
        }
        if brute_point_in_host(core, layer, x, y) {
            return Some(layer.index);
        }
    }
    None
}

fn brute_modal_at_point(core: &RuntimeCore, x: f32, y: f32) -> Option<usize> {
    let scope = core.kbd.modal_scope.as_ref()?;
    scope
        .layers
        .iter()
        .rev()
        .find(|l| brute_point_in_modal_layer(core, l, x, y))
        .map(|l| l.index)
}

fn brute_covered_by_overlay_above(core: &RuntimeCore, i: usize, x: f32, y: f32) -> bool {
    let covers = |j: usize| {
        core.allowed(j)
            && !core.subtree_exiting(j)
            && !core.subtree_unmounted(j)
            && core.tree.get_node(j).is_some_and(|n| n.above.as_ref().is_some_and(|a| !a.backdrop))
            && brute_authored_opaque(core, j)
            && core.node_contains(j, x, y)
    };
    let order = core.paint.layer_paint_order();
    if !order.is_empty()
        && let Some(pos) = order.iter().position(|&k| k as usize == i)
    {
        return order[pos + 1..].iter().any(|&k| covers(k as usize));
    }
    core.tree.walk_nodes().skip_while(|&(j, _)| j != i).skip(1).any(|(j, _)| covers(j))
}

fn brute_active_key_layer(core: &RuntimeCore) -> Option<usize> {
    core.tree.iter_slot_nodes().filter(|&(i, n)| {
        n.handlers
            .get()
            .is_some_and(|h| h.key_layer.is_some() || h.key_layer_up.is_some())
            && core.allowed(i)
            && !core.subtree_exiting(i)
            && !core.subtree_unmounted(i)
    }).map(|(i, _)| i).last()
}

fn brute_textbox_input(core: &RuntimeCore, i: usize) -> Option<usize> {
    if core.tree.node(i).input.is_some() {
        return core.can_focus(i).then_some(i);
    }
    if core.tree.node(i).role() != "textbox" {
        return None;
    }
    let mut inputs = core.tree.iter_slot_nodes().filter(|&(j, n)| {
        n.input.is_some()
            && core.can_focus(j)
            && std::iter::successors(n.parent(), |&p| core.tree.node(p).parent())
                .any(|p| p == i)
    }).map(|(j, _)| j);
    let first = inputs.next()?;
    inputs.next().is_none().then_some(first)
}

fn brute_chain_start(core: &RuntimeCore, x: f32, y: f32, skip_wheel_below: bool) -> Option<usize> {
    if brute_modal_blocking_point(core, x, y).is_some() {
        return None;
    }
    core.hit.wheel_hits.iter().rev().find_map(|&(id, r)| {
        if !core.hit_contains(id, r, x, y) {
            return None;
        }
        let i = core.tree.node_index.get(&id)?;
        let ok = !skip_wheel_below || !core.tree.node(i).handlers.wheel_passes_below;
        (!core.subtree_exiting(i) && core.allowed(i) && ok).then_some(i)
    })
}

fn brute_collect_hits(
    core: &RuntimeCore,
    x: f32,
    y: f32,
    interactive: bool,
    drop_targets: bool,
) -> Vec<usize> {
    let mut out = Vec::new();
    let mut seen = HashSet::default();
    let resolve = |id: NodeId| {
        let i = core.tree.node_index.get(&id)?;
        (!core.subtree_exiting(i) && core.allowed(i)).then_some(i)
    };
    let mut push = |id: NodeId, r: [f32; 4]| {
        if core.hit_contains(id, r, x, y)
            && let Some(i) = resolve(id)
            && seen.insert(i)
        {
            out.push(i);
        }
    };
    match (interactive, drop_targets) {
        (true, false) => {
            for &(id, r) in core.hit.hits.iter().rev() {
                push(id, r);
            }
        }
        (false, true) => {
            for &(id, r, _) in core.hit.drop_hits.iter().rev() {
                push(id, r);
            }
        }
        (true, true) => {
            let mut hi = core.hit.hits.len();
            let mut di = core.hit.drop_hits.len();
            while hi > 0 || di > 0 {
                if hi > 0 && (di == 0 || hi > core.hit.drop_hits[di - 1].2) {
                    hi -= 1;
                    let (id, r) = core.hit.hits[hi];
                    push(id, r);
                } else {
                    di -= 1;
                    let (id, r, _) = core.hit.drop_hits[di];
                    push(id, r);
                }
            }
        }
        (false, false) => {}
    }
    out
}

fn assert_point_parity(core: &RuntimeCore, x: f32, y: f32, label: &str) {
    let modal_block = brute_modal_blocking_point(core, x, y);
    assert_eq!(core.modal_blocking_point(x, y), modal_block, "{label}: modal_blocking_point({x}, {y})");
    assert_eq!(core.modal_at_point(x, y), brute_modal_at_point(core, x, y), "{label}: modal_at_point({x}, {y})");

    let want_top = if modal_block.is_some() { None } else { brute_top_hit_where(core, x, y, |_| true) };
    assert_eq!(core.top_hit(x, y), want_top, "{label}: top_hit({x}, {y})");

    let want_hover = if modal_block.is_some() {
        None
    } else {
        brute_top_hit_where(core, x, y, |i| !core.tree.node(i).focus.hover_below)
    };
    assert_eq!(core.top_hover_hit(x, y), want_hover, "{label}: top_hover_hit({x}, {y})");

    let want_id = core.hit.hits.iter().rev().find(|&&(id, r)| core.hit_contains(id, r, x, y)).map(|&(id, _)| id);
    assert_eq!(core.top_hit_id_at(x, y), want_id, "{label}: top_hit_id_at({x}, {y})");

    let want_idx = core.hit.hits.iter().enumerate().rev()
        .find(|&(_, &(id, r))| core.hit_contains(id, r, x, y))
        .map(|(k, &(id, _))| (k, id));
    assert_eq!(core.top_hit_index_at(x, y), want_idx, "{label}: top_hit_index_at({x}, {y})");

    assert_eq!(core.chain_start(x, y), brute_chain_start(core, x, y, true), "{label}: chain_start({x}, {y})");
    assert_eq!(core.raw_chain_start(x, y), brute_chain_start(core, x, y, false), "{label}: raw_chain_start({x}, {y})");

    let want_help = core.hit.help_hits.iter().rev()
        .find(|&&(id, r, _, _)| core.hit_contains(id, r, x, y))
        .map(|&(id, _, seq, link)| (id, seq, link));
    let got_help = core.top_help_at(x, y, |id, r, _| core.hit_contains(id, r, x, y));
    assert_eq!(got_help, want_help, "{label}: top_help_at({x}, {y})");

    let resolve = |id: NodeId| {
        let i = core.tree.node_index.get(&id)?;
        (!core.subtree_exiting(i) && core.allowed(i)).then_some(i)
    };
    let want_drop_or_hit = core.hit.top_drop_or_hit(|id, r| core.hit_contains(id, r, x, y), resolve);
    assert_eq!(core.top_drop_or_hit_at(x, y, resolve), want_drop_or_hit, "{label}: top_drop_or_hit_at({x}, {y})");

    for (inter, drops) in [(true, false), (false, true), (true, true)] {
        let mut got = Vec::new();
        core.collect_hits_at(x, y, inter, drops, resolve, &mut got);
        let want = brute_collect_hits(core, x, y, inter, drops);
        assert_eq!(got, want, "{label}: collect_hits_at({x}, {y}, {inter}, {drops})");
    }

    let mut fwd_got = Vec::new();
    core.for_each_hit_at(x, y, |id, r| {
        if core.hit_contains(id, r, x, y) {
            fwd_got.push(id);
        }
    });
    let fwd_want: Vec<NodeId> = core.hit.hits.iter()
        .filter(|&&(id, r)| core.hit_contains(id, r, x, y))
        .map(|&(id, _)| id)
        .collect();
    assert_eq!(fwd_got, fwd_want, "{label}: for_each_hit_at({x}, {y})");

    assert_eq!(core.active_key_layer(), brute_active_key_layer(core), "{label}: active_key_layer");
}

fn sample_points(w: f32, h: f32, cols: usize, rows: usize) -> Vec<(f32, f32)> {
    let mut pts = Vec::with_capacity(cols * rows + 8);
    for r in 0..rows {
        let y = (r as f32) * h / (rows as f32);
        for c in 0..cols {
            let x = (c as f32) * w / (cols as f32);
            pts.push((x, y));
        }
    }
    // Include exact viewport edges, negative coords, out-of-bounds, and -0.0 / NaN.
    pts.extend([
        (0.0, 0.0),
        (-0.0, 0.0),
        (w - 0.001, h - 0.001),
        (w, h),
        (-10.0, 15.0),
        (w + 25.0, 15.0),
        (f32::NAN, 10.0),
        (10.0, f32::INFINITY),
    ]);
    pts
}

// ── Size invariants & threshold behavior ────────────────────────────────────────────────────────

#[test]
fn el_and_tx_sizes_and_below_threshold_allocates_no_grid() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");

    // Empty / tiny tree stays below GRID_THRESHOLD and allocates zero grids.
    fn tiny_view(count: &usize, _: &mut Cx<usize>) -> El {
        let mut root = col().w_full().h_full();
        for i in 0..*count {
            root = root.child(el().key(format!("b{i}")).size(40.0, 5.0).on_press(|_: &mut usize| {}));
        }
        root
    }

    let mut rt = Runtime::new(0usize, tiny_view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for (x, y) in sample_points(400.0, 400.0, 5, 5) {
        assert_point_parity(rt.core(), x, y, "empty");
    }
    assert!(rt.core().hit.grids.borrow().is_none(), "empty tree allocates no HitGrids");

    rt.update(|c, _| *c = GRID_THRESHOLD - 1);
    rt.frame(0.0);
    assert_eq!(rt.core().hit.hits.len(), GRID_THRESHOLD - 1);
    for (x, y) in sample_points(400.0, 400.0, 6, 6) {
        assert_point_parity(rt.core(), x, y, "below-threshold");
    }
    assert!(rt.core().hit.grids.borrow().is_none(), "below-threshold tree allocates no HitGrids");

    rt.update(|c, _| *c = GRID_THRESHOLD);
    rt.frame(0.0);
    assert_eq!(rt.core().hit.hits.len(), GRID_THRESHOLD);
    for (x, y) in sample_points(400.0, 400.0, 8, 8) {
        assert_point_parity(rt.core(), x, y, "at-threshold");
    }
    let rebuilds = rt.core().hit.grids.borrow().as_ref().expect("grid built").hits.rebuilds;
    assert_eq!(rebuilds, 1, "grid built once and reused across all pointer queries");

    // `rest()` releases the lazily allocated HitGrids while keeping `InputIndices` hot.
    rt.rest();
    assert!(rt.core().hit.grids.borrow().is_none(), "rest() drops HitGrids");
    assert!(rt.core().tree.fresh_input_indices().is_some(), "rest() preserves InputIndices freshness");
}

// ── Huge trees: 2D grid cells + wide horizontal rows + tall vertical columns + z-layers ─────────

#[test]
fn parity_across_large_grid_wide_rows_tall_columns_z_layers_help_and_drops() {
    #[derive(Default)]
    struct S {
        moves: Vec<String>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        let mut root = el()
            .key("root")
            .size(800.0, 600.0)
            .hit()
            .on_pointer_move_local(|s: &mut S, _, _| s.moves.push("root".into()));

        // 120 full-width short rows -> exercises 1D Y-band CSR.
        let mut list = col().key("rows").absolute(0.0, 0.0).size(800.0, 600.0);
        for i in 0..120 {
            let mut item = el()
                .key(format!("row-{i}"))
                .size(800.0, 5.0)
                .on_press(|_: &mut S| {})
                .help(format!("row tip {i}"));
            if i % 2 == 0 {
                item = item.on_drop_text(|_: &mut S, _, _| {});
            }
            list = list.child(item);
        }
        root = root.child(list);

        // 80 tall narrow columns -> exercises 1D X-band CSR.
        let mut cols = row().key("cols").absolute(0.0, 0.0).size(800.0, 600.0);
        for i in 0..80 {
            let mut c = el()
                .key(format!("col-{i}"))
                .size(10.0, 600.0)
                .hover_passes_below()
                .hit();
            if i % 3 == 0 {
                c = c.wheel_passes_below();
            }
            cols = cols.child(c);
        }
        root = root.child(cols);

        // 12×10 = 120 small 2D cells with alternating paint_order, raise, help, drops, and pointer_move.
        for r in 0..10 {
            for c in 0..12 {
                let idx = r * 12 + c;
                let mut cell = el()
                    .key(format!("cell-{idx}"))
                    .absolute(c as f32 * 62.0 + 10.0, r as f32 * 54.0 + 10.0)
                    .size(58.0, 48.0)
                    .paint_order(if idx % 2 == 0 { 2 } else { 1 })
                    .on_press(|_: &mut S| {})
                    .help(format!("cell tip {idx}"))
                    .on_drop_text(|_: &mut S, _, _| {});
                if idx % 7 == 0 {
                    cell = cell.raise();
                }
                if idx % 11 == 0 {
                    cell = cell.on_pointer_move_local(move |s: &mut S, _, _| {
                        s.moves.push(format!("cell-{idx}"));
                    });
                }
                root = root.child(cell);
            }
        }

        // Overlapping raised floating panel and anchored overlay.
        root = root
            .child(
                el().key("anchor-target")
                    .absolute(300.0, 200.0)
                    .size(120.0, 40.0)
                    .on_press(|_: &mut S| {}),
            )
            .child(
                el().key("floating-raised")
                    .absolute(260.0, 180.0)
                    .size(180.0, 120.0)
                    .raise()
                    .wheel_passes_below()
                    .on_press(|_: &mut S| {})
                    .cursor(Cursor::Pointer),
            )
            .child(
                el().key("anchored-pop")
                    .size(140.0, 80.0)
                    .anchored("anchor-target", Side::Bottom, Align::Start, 4.0)
                    .hit(),
            );

        root
    }

    let mut rt = Runtime::new(S::default(), view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);

    assert!(rt.core().hit.hits.len() >= 300);
    assert!(rt.core().hit.wheel_hits.len() >= 300);
    assert!(rt.core().hit.help_hits.len() >= 200);
    assert!(rt.core().hit.drop_hits.len() >= 180);

    // Exhaustive point sweep across cells, cell boundaries, overlaps, and out-of-viewport coords.
    let pts = sample_points(800.0, 600.0, 32, 24);
    for &(x, y) in &pts {
        assert_point_parity(rt.core(), x, y, "large-mixed");
    }

    // Check `covered_by_overlay_above` parity for sampled nodes and points.
    for (i, _) in rt.core().tree.iter_slot_nodes().step_by(19) {
        for &(x, y) in pts.iter().step_by(23) {
            assert_eq!(
                rt.core().covered_by_overlay_above(i, x, y),
                brute_covered_by_overlay_above(rt.core(), i, x, y),
                "covered_by_overlay_above({i}, {x}, {y})"
            );
        }
    }

    // Check `has_node_hit_at` parity for present-inside, present-outside, and absent NodeIds.
    let some_id = rt.core().hit.hits[50].0;
    let some_rect = rt.core().hit.hits[50].1;
    let cx = (some_rect[0] + some_rect[2]) * 0.5;
    let cy = (some_rect[1] + some_rect[3]) * 0.5;
    assert_eq!(rt.core().has_node_hit_at(some_id, cx, cy), Some(true));
    assert_eq!(rt.core().has_node_hit_at(some_id, 799.5, 599.5), Some(false));
    assert_eq!(rt.core().has_node_hit_at(NodeId(u64::MAX - 1), cx, cy), None);

    // Verify all four grids built exactly once across hundreds of queries.
    {
        let g = rt.core().hit.grids.borrow();
        let g = g.as_ref().expect("grids allocated");
        assert_eq!(g.hits.rebuilds, 1);
        assert_eq!(g.wheel.rebuilds, 1);
        assert_eq!(g.help.rebuilds, 1);
        assert_eq!(g.drops.rebuilds, 1);
    }

    // Verify `on_pointer_move` fires in exact ascending paint order (root before cell).
    let (mx, my) = rt.find("cell-0").expect("cell-0");
    rt.pointer_move(mx, my);
    rt.frame(0.0);
    assert_eq!(rt.state.moves, ["root", "cell-0"]);
}

// ── Modals: whole-window, host-scoped, stacked, overflowing popover, frame-0 entrance ───────────

#[test]
fn parity_across_whole_window_scoped_and_stacked_modals_and_cache_reuse() {
    #[derive(Default)]
    struct S {
        mode: u8,
        show_overflow: bool,
        show_global_overlay: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut pane_a = col().key("pane-a").absolute(0.0, 0.0).size(400.0, 600.0);
        for i in 0..80 {
            pane_a = pane_a.child(
                el().key(format!("a-{i}")).size(380.0, 7.0).on_press(|_: &mut S| {}),
            );
        }
        if s.show_overflow {
            // Host child overflowing past pane-a's right edge (x = 400..470).
            pane_a = pane_a.child(
                el().key("a-overflow")
                    .absolute(380.0, 120.0)
                    .size(90.0, 60.0)
                    .on_press(|_: &mut S| {}),
            );
        }

        let mut pane_b = col().key("pane-b").absolute(400.0, 0.0).size(400.0, 600.0);
        for i in 0..80 {
            pane_b = pane_b.child(
                el().key(format!("b-{i}")).size(380.0, 7.0).on_press(|_: &mut S| {}),
            );
        }

        let mut root = el().key("root").size(800.0, 600.0).child(pane_a).child(pane_b);

        if s.mode >= 1 {
            // Host-scoped modal isolating pane-a, with an anchored popover extending outside it.
            let mut m = col()
                .key("modal-a")
                .absolute(40.0, 80.0)
                .size(220.0, 200.0)
                .modal_trap()
                .modal_scope("pane-a")
                .child(el().key("modal-a-trig").size(80.0, 30.0).on_press(|_: &mut S| {}));
            for i in 0..20 {
                m = m.child(el().key(format!("ma-{i}")).size(180.0, 8.0).on_press(|_: &mut S| {}));
            }
            root = root.child(m).child(
                el().key("modal-a-pop")
                    .size(120.0, 60.0)
                    .anchored("modal-a-trig", Side::Right, Align::Start, 180.0)
                    .on_press(|_: &mut S| {}),
            );
        }
        if s.mode == 2 {
            // Stacked second modal scoped to pane-b.
            root = root.child(
                col().key("modal-b")
                    .absolute(460.0, 100.0)
                    .size(200.0, 160.0)
                    .modal_trap()
                    .modal_scope("pane-b")
                    .child(el().key("modal-b-btn").size(80.0, 30.0).on_press(|_: &mut S| {})),
            );
        }
        if s.mode == 3 {
            // Stacked whole-window modal above scoped modal.
            root = root.child(
                col().key("modal-win")
                    .absolute(250.0, 200.0)
                    .size(300.0, 200.0)
                    .modal_trap()
                    .child(el().key("modal-win-btn").size(100.0, 30.0).on_press(|_: &mut S| {})),
            );
        }
        if s.show_global_overlay {
            root = root.child(
                el().key("global-overlay")
                    .absolute(350.0, 260.0)
                    .size(140.0, 80.0)
                    .raise()
                    .on_press(|_: &mut S| {}),
            );
        }
        root
    }

    // Default runtime has reduced_motion=false (Env::new first arg is system_dark), so frame 0 covers entrance opacity fade.
    let mut rt = Runtime::new(S::default(), view, (800.0, 600.0), Env::new(false, 1.0));
    rt.frame(0.0);

    let pts = sample_points(800.0, 600.0, 25, 19);
    for (mode, show_overflow, show_global_overlay) in [
        (1, false, false),
        (1, true, false),
        (1, true, true),
        (2, true, true),
        (3, false, false),
    ] {
        rt.update(move |s, _| {
            s.mode = mode;
            s.show_overflow = show_overflow;
            s.show_global_overlay = show_global_overlay;
        });
        // Frame 0 (entrance fade starts at opacity 0).
        rt.frame(0.0);
        let tag = format!("m{mode}-ov{show_overflow}-gl{show_global_overlay}");
        for &(x, y) in &pts {
            assert_point_parity(rt.core(), x, y, &format!("{tag}-f0"));
        }
        // Verify modal geom cache stayed at <= 1 rebuild across hundreds of outside queries.
        if let Some(scope) = rt.core().kbd.modal_scope.as_ref() {
            for layer in &scope.layers {
                let c = layer.geom_cache.borrow();
                assert!(c.surface_rebuilds <= 1, "{tag}: surface rebuilt {} times", c.surface_rebuilds);
                assert!(c.host_rebuilds <= 1, "{tag}: host rebuilt {} times", c.host_rebuilds);
            }
        }
        // Settled frame.
        rt.frame(1.0);
        for &(x, y) in &pts {
            assert_point_parity(rt.core(), x, y, &format!("{tag}-settled"));
        }
    }
}

// ── Scroll (`PaintKeep` shift), `live_offset`, `live_width`, and `wheel_passes_below` ───────────

#[test]
fn parity_across_scroll_live_offset_live_width_and_wheel_passes_below() {
    struct S {
        offset: Live<[f32; 2]>,
        width: Live<f32>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut scroller = col()
            .key("scroller")
            .size(400.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: false });
        for i in 0..120 {
            scroller = scroller.child(
                el().key(format!("srow-{i}"))
                    .size(380.0, 4.0)
                    .on_press(|_: &mut S| {})
                    .help(format!("srow {i}")),
            );
        }
        el().key("root")
            .size(600.0, 400.0)
            .child(scroller)
            .child(
                el().key("hud-pass")
                    .absolute(20.0, 20.0)
                    .size(200.0, 120.0)
                    .raise()
                    .wheel_passes_below()
                    .on_press(|_: &mut S| {}),
            )
            .child(
                el().key("live-box")
                    .absolute(410.0, 30.0)
                    .size(100.0, 80.0)
                    .live_width(&s.width)
                    .live_offset(&s.offset)
                    .on_press(|_: &mut S| {}),
            )
    }

    let mut rt = Runtime::new(
        S { offset: Live::new([0.0, 0.0]), width: Live::new(100.0) },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(false);
    rt.frame(0.0);
    assert!(rt.core().hit.wheel_hits.len() >= GRID_THRESHOLD, "scroll wheel_hits must exercise grid");
    assert!(rt.core().hit.help_hits.len() >= GRID_THRESHOLD, "scroll help_hits must exercise grid");
    let pts = sample_points(600.0, 400.0, 20, 16);

    for &(x, y) in &pts {
        assert_point_parity(rt.core(), x, y, "initial");
    }

    // Wheel over `hud-pass` (`wheel_passes_below`) must scroll `scroller` beneath while keeping
    // `top_hit` and `raw_chain_start` on `hud-pass`.
    let hud_idx = rt.core().tree.selects_index("hud-pass").expect("hud-pass");
    assert_eq!(rt.core().top_hit(60.0, 60.0), Some(hud_idx));
    assert_eq!(rt.core().raw_chain_start(60.0, 60.0), Some(hud_idx));
    assert_ne!(rt.core().chain_start(60.0, 60.0), Some(hud_idx));

    rt.wheel(60.0, 60.0, -180.0);
    rt.frame(0.016);
    for &(x, y) in &pts {
        assert_point_parity(rt.core(), x, y, "after-scroll");
    }

    // Move `live-box` via `live_offset` and resize via `live_width` (in-place relayout, 0 commits).
    let commits_before = rt.stats.commits;
    rt.state.offset.set([-80.0, 90.0]);
    rt.state.width.set(170.0);
    rt.frame(0.016);
    assert_eq!(rt.stats.commits, commits_before, "live_offset + live_width ran with 0 commits");
    for &(x, y) in &pts {
        assert_point_parity(rt.core(), x, y, "after-live-offset-and-width");
    }
    let live_idx = rt.core().tree.selects_index("live-box").expect("live-box");
    assert_eq!(rt.core().top_hit(410.0 - 80.0 + 140.0, 30.0 + 90.0 + 40.0), Some(live_idx));
    assert_ne!(rt.core().top_hit(450.0, 50.0), Some(live_idx));
}

// ── Rotated (`El::rotate`), scaled (`El::scale`), slanted (`El::slant`), and HiDPI scale ────────

#[test]
fn parity_across_rotated_scaled_and_slanted_nodes_at_1x_and_2x_scale() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = el().key("root").size(600.0, 500.0);
        // Push past GRID_THRESHOLD with background grid cells.
        for r in 0..8 {
            for c in 0..10 {
                root = root.child(
                    el().key(format!("bg-{r}-{c}"))
                        .absolute(c as f32 * 60.0, r as f32 * 60.0)
                        .size(56.0, 56.0)
                        .on_press(|_: &mut ()| {}),
                );
            }
        }
        // Rotated group containing scaled & slanted children + nested rotation.
        root = root.child(
            el().key("rot-outer")
                .absolute(140.0, 120.0)
                .size(220.0, 140.0)
                .rotate(0.55)
                .on_press(|_: &mut ()| {})
                .child(
                    el().key("rot-child-slant")
                        .absolute(20.0, 20.0)
                        .size(120.0, 60.0)
                        .slant(0.35)
                        .on_press(|_: &mut ()| {}),
                )
                .child(
                    el().key("rot-inner")
                        .absolute(110.0, 50.0)
                        .size(80.0, 50.0)
                        .rotate(-0.9)
                        .scale(1.25)
                        .on_press(|_: &mut ()| {}),
                ),
        );
        // Standalone scaled & slanted element.
        root = root.child(
            el().key("slanted-standalone")
                .absolute(400.0, 260.0)
                .size(140.0, 90.0)
                .slant(-0.4)
                .scale(0.85)
                .on_press(|_: &mut ()| {}),
        );
        root
    }

    for scale in [1.0f32, 2.0f32] {
        let mut rt = Runtime::new((), view, (600.0, 500.0), Env::new(true, scale));
        rt.frame(0.0);
        assert!(rt.core().hit.hits.len() >= GRID_THRESHOLD);
        assert!(!rt.core().paint.turn_scratch.is_empty());
        let pts = sample_points(600.0, 500.0, 30, 25);
        for &(x, y) in &pts {
            assert_point_parity(rt.core(), x, y, &format!("turned-scale-{scale}"));
        }
    }
}

// ── Per-commit `InputIndices`: textbox, key_layer, default_button, escape, key_up, any_press ───

#[test]
fn input_indices_parity_key_layers_press_modal_key_up_textbox_and_fallback() {
    struct S {
        edit_a: TextEdit,
        edit_b: TextEdit,
        modal_open: bool,
        layer_open: bool,
        log: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        let mut root = col()
            .key("root")
            .size(500.0, 400.0)
            .on_any_press(|s: &mut S, _, _, _| s.log.push("any"))
            .on_key_up(|s: &mut S, _, _| {
                s.log.push("root-up");
                true
            })
            .on_escape(|s: &mut S, _| s.log.push("root-esc"))
            .child(
                el().key("tb-single")
                    .role("textbox")
                    .size(200.0, 36.0)
                    .child(text_input(&s.edit_a, st).key("in-a").size(200.0, 36.0).on_edit(|s: &mut S| &mut s.edit_a)),
            )
            .child(
                el().key("tb-multi")
                    .role("textbox")
                    .size(200.0, 36.0)
                    .child(text_input(&s.edit_a, st).key("in-m1"))
                    .child(text_input(&s.edit_b, st).key("in-m2")),
            )
            .child(
                el().key("def-btn")
                    .size(80.0, 28.0)
                    .default_button()
                    .on_press(|s: &mut S| s.log.push("default")),
            );
        for i in 0..80 {
            root = root.child(text(format!("filler {i}")).h(4.0));
        }
        if s.layer_open {
            root = root.child(
                el().key("popup-layer")
                    .size(100.0, 40.0)
                    .key_layer(|s: &mut S, ev, _| {
                        if ev.key == Key::Down {
                            s.log.push("layer-down");
                            true
                        } else {
                            false
                        }
                    })
                    .key_layer_up(|s: &mut S, ev, _| {
                        if ev.key == Key::Down {
                            s.log.push("layer-up");
                            true
                        } else {
                            false
                        }
                    }),
            );
        }
        if s.modal_open {
            root = root.child(
                el().key("modal")
                    .absolute(100.0, 100.0)
                    .size(200.0, 150.0)
                    .modal_trap()
                    .child(el().key("m-btn").size(80.0, 28.0).on_press(|_: &mut S| {})),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S {
            edit_a: TextEdit::default(),
            edit_b: TextEdit::default(),
            modal_open: false,
            layer_open: true,
            log: Vec::new(),
        },
        view,
        (500.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // `textbox_input` parity on every node in the tree (single input, multi-input, non-textbox).
    for (i, _) in rt.core().tree.iter_slot_nodes() {
        assert_eq!(rt.core().textbox_input(i), brute_textbox_input(rt.core(), i), "textbox_input({i})");
    }
    let single = rt.core().tree.selects_index("tb-single").expect("tb-single");
    let multi = rt.core().tree.selects_index("tb-multi").expect("tb-multi");
    assert!(rt.core().textbox_input(single).is_some());
    assert_eq!(rt.core().textbox_input(multi), None);

    // `active_key_layer`, `key_layer`, `key_layer_up`, `default_button`, `on_escape`, `on_any_press`.
    assert_eq!(rt.core().active_key_layer(), brute_active_key_layer(rt.core()));
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(0.0);
    rt.key_up(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["layer-down", "layer-up"]);

    // Enter presses default button; Escape fires `on_escape`.
    rt.state.log.clear();
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["default", "root-esc"]);

    // `#4363` PressModal parity: key pressed unfocused before modal opens still delivers key_up
    // to pre-modal `root-up` when modal opens before release.
    rt.state.log.clear();
    rt.update(|s, _| s.layer_open = false);
    rt.frame(0.0);
    assert_eq!(rt.core().active_key_layer(), None);
    rt.key(KeyEvent { key: Key::Text("k".into()), mods: Mods::default() });
    rt.frame(0.0);
    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.0);
    rt.key_up(KeyEvent { key: Key::Text("k".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.log.contains(&"root-up"), "pre-modal unfocused key_up must still route: {:?}", rt.state.log);

    // `on_any_press` fires via `any_press_nodes` (close modal first so root is allowed).
    rt.state.log.clear();
    rt.update(|s, _| s.modal_open = false);
    rt.frame(0.0);
    rt.button_down(10.0, 10.0, PointerButton::Primary);
    rt.frame(0.0);
    assert!(rt.state.log.contains(&"any"), "on_any_press must fire via indexed list");

    // Invalidation fallback parity: calling `nodes_replaced()` clears `InputIndices` stamp and
    // every query still matches its brute-force oracle cleanly.
    rt.core_mut().nodes_replaced();
    assert!(rt.core().tree.fresh_input_indices().is_none());
    assert_eq!(rt.core().active_key_layer(), brute_active_key_layer(rt.core()));
    assert_eq!(rt.core().textbox_input(single), brute_textbox_input(rt.core(), single));
    assert_eq!(rt.core().textbox_input(multi), brute_textbox_input(rt.core(), multi));
}

#[test]
fn covered_by_overlay_above_uses_paint_and_tree_order_on_sparse_slots() {
    fn view(with_scrim: &bool, _: &mut Cx<bool>) -> El {
        let mut root = el()
            .key("root")
            .size(200.0, 200.0)
            .child(el().key("anchor").absolute(10.0, 10.0).size(100.0, 20.0));
        if *with_scrim {
            root = root.child(el().key("scrim").absolute(0.0, 0.0).size(200.0, 200.0).hit());
        }
        root.child(
            el().key("pop")
                .size(100.0, 60.0)
                .anchored("anchor", Side::Bottom, Align::Start, 0.0)
                .hit(),
        )
    }

    let mut rt = Runtime::new(false, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        tx.instant();
        *s = true;
    });
    rt.frame(0.0);

    let scrim = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("scrim")).unwrap();
    let pop = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("pop")).unwrap();
    assert!(pop < scrim, "overlay ({pop}) should have a lower slot than later-mounted scrim ({scrim})");
    let r = rt.core().paint.drawn[pop];
    let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    assert!(rt.core().covered_by_overlay_above(scrim, cx, cy));
    assert!(!rt.core().covered_by_overlay_above(pop, cx, cy));

    // Tree-order fallback when `layer_paint_order` is empty (indexed and unindexed).
    rt.core_mut().paint.clear_layer_paint_order();
    assert!(rt.core().covered_by_overlay_above(scrim, cx, cy));
    rt.core_mut().tree.input_indices.clear();
    assert!(rt.core().tree.fresh_input_indices().is_none());
    assert!(rt.core().covered_by_overlay_above(scrim, cx, cy));
}
