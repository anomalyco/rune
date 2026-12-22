//! Bit-exact equivalence, lifecycle, memo-scope, accessibility, and atomic rollback tests for
//! Phase 2 `RetainedRegion` interior `virtual_rows`, `virtual_cols`, `virtual_grid`,
//! `.virtualize()`, and `virtual_items` subtrees.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::memo::{cached, digest};
use crate::{
    Color, Cx, El, Env, GrowthSpec, Live, RetainedFallbackReason, RetainedRegion, Runtime,
    ScrollSpec, TextEdit, TextStyle, VirtualItems, col, el, memo, row, text, text_input,
};

const DT: f64 = 1.0 / 60.0;
const BG: Color = Color { r: 0.12, g: 0.14, b: 0.18, a: 1.0 };
const HEADER_BG: Color = Color { r: 0.20, g: 0.24, b: 0.30, a: 1.0 };

fn assert_full_parity<S: 'static>(rt_iso: &Runtime<S>, rt_full: &Runtime<S>, label: &str) {
    let (iso_core, full_core) = (rt_iso.core(), rt_full.core());
    let (iso_tree, full_tree) = (&iso_core.tree, &full_core.tree);
    assert_eq!(iso_tree.live_len(), full_tree.live_len(), "{label}: node count mismatch");
    for (i, ((ia, a), (ib, b))) in iso_tree.walk_nodes().zip(full_tree.walk_nodes()).enumerate() {
        assert_eq!(a.path.as_str(), b.path.as_str(), "{label}: path mismatch at {i}");
        let (la, lb) = (iso_core.node_local(ia), full_core.node_local(ib));
        assert_eq!(
            [la.x.to_bits(), la.y.to_bits(), la.w.to_bits(), la.h.to_bits()],
            [lb.x.to_bits(), lb.y.to_bits(), lb.w.to_bits(), lb.h.to_bits()],
            "{label}: local mismatch at {i} ({:?})", a.path.as_str(),
        );
        assert_eq!(iso_core.node_target(ia).map(f32::to_bits), full_core.node_target(ib).map(f32::to_bits), "{label}: target mismatch at {i}");
        let (a_ins, b_ins) = (iso_core.node_inset(a), full_core.node_inset(b));
        assert_eq!(a_ins.map(f32::to_bits), b_ins.map(f32::to_bits), "{label}: inset mismatch at {i}");
        assert_eq!(a.text_layout().is_some(), b.text_layout().is_some(), "{label}: text_layout mismatch at {i}");
        if a.scroll.is_some() || b.scroll.is_some() {
            assert_eq!(a.scroll, b.scroll, "{label}: scroll spec mismatch at {:?}", a.path.as_str());
            match (iso_core.scroll.scrolls.get(&a.id), full_core.scroll.scrolls.get(&b.id)) {
                (Some(sa), Some(sb)) => {
                    assert_eq!(sa.offset.to_bits(), sb.offset.to_bits(), "{label}: offset mismatch at {:?}", a.path.as_str());
                    assert_eq!(sa.max.to_bits(), sb.max.to_bits(), "{label}: max mismatch at {:?}", a.path.as_str());
                    assert_eq!(sa.mode, sb.mode, "{label}: mode mismatch at {:?}", a.path.as_str());
                    assert_eq!(sa.snap_phase, sb.snap_phase, "{label}: snap_phase mismatch at {:?}", a.path.as_str());
                    assert_eq!(sa.x.offset.to_bits(), sb.x.offset.to_bits(), "{label}: x.offset mismatch at {:?}", a.path.as_str());
                    assert_eq!(sa.x.max.to_bits(), sb.x.max.to_bits(), "{label}: x.max mismatch at {:?}", a.path.as_str());
                    assert_eq!(sa.x.motion, sb.x.motion, "{label}: x.motion mismatch at {:?}", a.path.as_str());
                    assert_eq!(sa.x.flow, sb.x.flow, "{label}: x.flow mismatch at {:?}", a.path.as_str());
                }
                (None, None) => {}
                _ => panic!("{label}: ScrollState presence mismatch at {:?}", a.path.as_str()),
            }
        }
    }

    let (iso_els, full_els) = (rt_iso.elements(), rt_full.elements());
    assert_eq!(iso_els.len(), full_els.len(), "{label}: element count mismatch");
    for (i, (a, b)) in iso_els.iter().zip(full_els.iter()).enumerate() {
        assert_eq!((&a.path, &a.key, &a.text), (&b.path, &b.key, &b.text), "{label}: element meta at {i}");
        assert_eq!(a.rect.map(f32::to_bits), b.rect.map(f32::to_bits), "{label}: element rect at {i}");
        assert_eq!(a.target.map(f32::to_bits), b.target.map(f32::to_bits), "{label}: element target at {i}");
        assert_eq!(a.scrolled.map(f32::to_bits), b.scrolled.map(f32::to_bits), "{label}: element scrolled at {i}");
    }

    let (iso_inst, full_inst) = (rt_iso.instances(), rt_full.instances());
    assert_eq!(iso_inst.len(), full_inst.len(), "{label}: painted instance count mismatch");
    assert_eq!(bytemuck::cast_slice::<_, u8>(iso_inst), bytemuck::cast_slice::<_, u8>(full_inst), "{label}: instances mismatch");

    let (vw, vh) = iso_core.viewport;
    let check_hit = |px: f32, py: f32| {
        let (ha, hb) = (rt_iso.element_at(px, py), rt_full.element_at(px, py));
        assert_eq!(ha, hb, "{label}: hit-test mismatch at ({px}, {py})");
        if let (Some(pa), Some(pb)) = (ha, hb) {
            assert_eq!(pa.rect().map(f32::to_bits), pb.rect().map(f32::to_bits), "{label}: hit rect at ({px}, {py})");
            assert_eq!(pa.local().map(f32::to_bits), pb.local().map(f32::to_bits), "{label}: hit local at ({px}, {py})");
        }
    };
    for gx in 0..4usize {
        for gy in 0..4usize {
            check_hit(vw * (gx as f32 + 0.5) / 4.0, vh * (gy as f32 + 0.5) / 4.0);
        }
    }
    for e in iso_els.iter().take(48) {
        if e.rect[2] > 1.0 && e.rect[3] > 1.0 {
            let (cx, cy) = (e.rect[0] + e.rect[2] * 0.5, e.rect[1] + e.rect[3] * 0.5);
            if cx >= 0.0 && cx < vw && cy >= 0.0 && cy < vh { check_hit(cx, cy); }
        }
    }

    assert_eq!(rt_iso.a11y_json(), rt_full.a11y_json(), "{label}: a11y_json mismatch");
    assert_eq!(rt_iso.accessibility_json(), rt_full.accessibility_json(), "{label}: AccessKit mismatch");
    assert_eq!(rt_iso.paint_keep_mismatches(), 0, "{label}: rt_iso PaintKeep mismatch");
    assert_eq!(rt_full.paint_keep_mismatches(), 0, "{label}: rt_full PaintKeep mismatch");
}

fn settle_pair<S: 'static>(rt_iso: &mut Runtime<S>, rt_full: &mut Runtime<S>, max_frames: usize) {
    for _ in 0..max_frames {
        let (a, b) = (rt_iso.frame(DT), rt_full.frame(DT));
        if !a && !b && rt_iso.wake_deadline().is_none() && rt_full.wake_deadline().is_none() {
            break;
        }
    }
}

fn node_epoch_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> u32 {
    rt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}")).epoch
}

fn scroll_state_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a crate::runtime::types::ScrollState {
    let n = rt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll viewport keyed {key:?}"));
    &rt.core().scroll.scrolls[&n.id]
}

fn el_rect_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}")).rect
}

fn byte_x<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize) -> f32 {
    let i = rt.core().tree.find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"));
    let n = rt.core().tree.node(i);
    let left = rt.core().node_target(i)[0] + rt.core().node_inset(n)[0];
    if byte == 0 { return left + 0.5; }
    let scale = rt.core().env.scale;
    let flow = n.text_layout().expect("laid-out text").view();
    left + flow.range_boxes(0, byte, true).into_iter().map(|(bb, _)| bb.x1 / scale).fold(0.0f32, f32::max)
}

fn drag_select_pair<S: 'static>(rt_iso: &mut Runtime<S>, rt_full: &mut Runtime<S>, key: &str, from: usize, to: usize) {
    let r = el_rect_by_key(rt_iso, key);
    let (y, x0, x1) = (r[1] + r[3] * 0.5, byte_x(rt_iso, key, from), byte_x(rt_iso, key, to));
    for rt in [rt_iso, rt_full] {
        rt.pointer_move(x0, y);
        rt.pointer_down(x0, y);
        rt.pointer_move(x1, y);
        rt.pointer_up(x1, y);
        rt.frame(0.0);
    }
}

fn find_json_key<'a>(val: &'a rune_json::Value, key: &str) -> Option<&'a rune_json::Value> {
    if val.get("key").and_then(|k| k.as_str()) == Some(key) { return Some(val); }
    val.get("children").and_then(|c| c.as_array()).and_then(|a| a.iter().find_map(|c| find_json_key(c, key)))
}

// 1. Mutating `virtual_rows`, `virtual_cols`, `virtual_grid`, and `.virtualize()`:
//    count changes, append-only fast path, prepends/deletions above viewport (`anchor_delta`),
//    variable row heights, `KnownHeightsKey` hits across subsequent `Rebuild`, and sticky headers.
#[test]
fn virtual_rows_cols_grid_and_virtualize_splice_equivalence() {
    struct RowItem { id: usize, h: f32, header: bool }
    struct State {
        rows: Vec<RowItem>,
        rows_ver: u64,
        heights_ver: u64,
        col_count: usize,
        grid_count: usize,
        eager_count: usize,
        root_tick: u32,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
        height_calls: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let pane = s.region.view("pane", |s: &State, _| {
            let sticky: Vec<usize> = s.rows.iter().enumerate().filter_map(|(i, r)| r.header.then_some(i)).collect();
            let vrows = col().key("vp-rows").size(280.0, 180.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("vrows").w_full().growth(GrowthSpec::default())
                    .virtual_rows(
                        s.rows.len(), 32.0,
                        |s: &State, i| Cow::Owned(format!("row-{}", s.rows[i].id)),
                        |s: &State, i| {
                            let r = &s.rows[i];
                            el().w_full().h(r.h).fill(if r.header { HEADER_BG } else { BG }).child(
                                text(format!("Row {}", r.id)).key(format!("rt-{}", r.id))
                                    .font(TextStyle::new(12.0, 400.0)).color(Color::WHITE),
                            )
                        },
                    )
                    .virtual_rows_version(s.rows_ver)
                    .virtual_rows_append_only()
                    .virtual_row_heights(|s: &State, i| { s.height_calls.fetch_add(1, Ordering::Relaxed); s.rows[i].h })
                    .virtual_row_heights_version(s.heights_ver)
                    .virtual_sticky_headers(sticky),
            );
            let vcols = row().key("vp-cols").size(280.0, 60.0).scroll_x().child(
                row().key("vcols").h_full().gap(4.0).virtual_cols(
                    s.col_count, 48.0,
                    |_: &State, i| Cow::Owned(format!("col-{i}")),
                    |_: &State, i| el().size(48.0, 48.0).fill(BG).child(text(format!("C{i}")).color(Color::WHITE)),
                ),
            );
            let vgrid = col().key("vp-grid").size(280.0, 120.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("vgrid").w_full().gap(6.0).virtual_grid(
                    s.grid_count, (64.0, 40.0),
                    |_: &State, i| Cow::Owned(format!("g-{i}")),
                    |_: &State, i| el().size(64.0, 40.0).fill(BG).child(text(format!("G{i}")).color(Color::WHITE)),
                ),
            );
            let eager = col().key("vp-eager").size(280.0, 80.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("veager").w_full().growth(GrowthSpec::default()).virtualize(24.0).children(
                    (0..s.eager_count).map(|i| el().key(format!("eg-{i}")).w_full().h(24.0).fill(BG).child(text(format!("E{i}")).color(Color::WHITE))),
                ),
            );
            col().w_full().h_full().children([vrows, vcols, vgrid, eager])
        }).size(280.0, 440.0);
        row().size(360.0, 440.0).child(pane).child(el().key("sib").size(80.0, 440.0).child(text(format!("T{}", s.root_tick))))
    }

    let make = || {
        let (views, hcalls) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let rows = (0..120usize).map(|i| RowItem {
            id: 1000 + i,
            h: if i % 10 == 0 { 26.0 } else if i % 3 == 0 { 44.0 } else { 30.0 },
            header: i % 10 == 0,
        }).collect();
        let mut rt = Runtime::new(
            State {
                rows, rows_ver: 1, heights_ver: 1, col_count: 80, grid_count: 100, eager_count: 50,
                root_tick: 0, region: RetainedRegion::new(),
                root_views: Arc::clone(&views), height_calls: Arc::clone(&hcalls),
            },
            view, (360.0, 440.0), Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        (rt, views, hcalls)
    };

    let (mut rt_iso, views_iso, hcalls_iso) = make();
    let (mut rt_full, _, _) = make();
    settle_pair(&mut rt_iso, &mut rt_full, 12);
    assert_full_parity(&rt_iso, &rt_full, "initial virtual suite");

    for rt in [&mut rt_iso, &mut rt_full] {
        rt.update(|_, tx| {
            tx.scroll_to_instant("vp-rows", 0.0, 520.0);
            tx.scroll_to_instant("vp-cols", 240.0, 0.0);
        });
    }
    settle_pair(&mut rt_iso, &mut rt_full, 12);
    assert_full_parity(&rt_iso, &rt_full, "mid-scroll before splice");

    let views_before = views_iso.load(Ordering::Relaxed);
    let ep_sib = node_epoch_by_key(&rt_iso, "sib");

    // Splice 1: append-only fast path on `virtual_rows` + grow `virtual_cols`, `virtual_grid`, `.virtualize()`.
    let mutate_append = |s: &mut State| {
        let base = s.rows.len();
        for k in 0..8usize { s.rows.push(RowItem { id: 1000 + base + k, h: 34.0, header: false }); }
        s.col_count += 12;
        s.grid_count += 16;
        s.eager_count += 6;
    };
    rt_iso.update_retained(|s, tx| { mutate_append(s); tx.instant(); s.region.invalidate(); });
    rt_full.update(|s, tx| { mutate_append(s); tx.instant(); });
    settle_pair(&mut rt_iso, &mut rt_full, 8);
    assert_eq!((rt_iso.retained_stats().splices, rt_iso.retained_stats().fallbacks), (1, 0));
    assert_eq!(views_iso.load(Ordering::Relaxed), views_before, "root view must not run");
    assert_eq!(node_epoch_by_key(&rt_iso, "sib"), ep_sib, "untouched sibling keeps epoch");
    assert_full_parity(&rt_iso, &rt_full, "after append splice");

    // Splice 2: prepend 4 variable-height rows + delete 2 rows above viewport (`anchor_delta` compensation).
    let anchor_y_before = el_rect_by_key(&rt_iso, "row-1018")[1];
    let mutate_prepend = |s: &mut State| {
        s.rows.drain(1..3);
        for k in 0..4usize { s.rows.insert(k, RowItem { id: 500 + k, h: 38.0, header: false }); }
        s.rows_ver += 1;
        s.heights_ver += 1;
    };
    rt_iso.update_retained(|s, tx| { mutate_prepend(s); tx.instant(); s.region.invalidate(); });
    rt_full.update(|s, tx| { mutate_prepend(s); tx.instant(); });
    settle_pair(&mut rt_iso, &mut rt_full, 8);
    assert_eq!((rt_iso.retained_stats().splices, rt_iso.retained_stats().fallbacks), (2, 0));
    assert_eq!(views_iso.load(Ordering::Relaxed), views_before);
    let anchor_y_after = el_rect_by_key(&rt_iso, "row-1018")[1];
    assert!((anchor_y_after - anchor_y_before).abs() < 0.5, "anchor_delta drifted: {anchor_y_before} -> {anchor_y_after}");
    assert_full_parity(&rt_iso, &rt_full, "after prepend/delete anchor splice");

    // Subsequent full `Rebuild` must hit `KnownHeightsKey` with zero extra height callback scans.
    let hcalls_before = hcalls_iso.load(Ordering::Relaxed);
    for rt in [&mut rt_iso, &mut rt_full] {
        rt.update(|s, tx| { s.root_tick += 1; tx.instant(); });
    }
    settle_pair(&mut rt_iso, &mut rt_full, 8);
    assert_eq!(hcalls_iso.load(Ordering::Relaxed), hcalls_before, "KnownHeightsKey must hit on subsequent Rebuild");
    assert_full_parity(&rt_iso, &rt_full, "after subsequent Rebuild KnownHeightsKey hit");
}

// 2. Splice -> Scroll `Remount` (`LayoutBoundary`) -> Splice round-trip on 1,000 `virtual_rows`.
#[test]
fn splice_remount_layout_boundary_splice_round_trip() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    struct State { tag: u32, count: usize, region: RetainedRegion, root_views: Arc<AtomicUsize> }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let list_pane = s.region.view("feed-region", |s: &State, _| {
            col().key("feed-vp").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("feed-list").w_full().growth(GrowthSpec::default()).virtual_rows(
                    s.count, 28.0,
                    |_: &State, i| Cow::Owned(format!("item-{i}")),
                    |s: &State, i| el().w_full().h(28.0).fill(BG).child(
                        text(format!("Item {i} v{}", s.tag)).font(TextStyle::new(13.0, 400.0)).color(Color::WHITE),
                    ),
                ),
            )
        }).size(360.0, 240.0);
        let sidebar = col().key("sidebar").size(140.0, 240.0)
            .children((0..30usize).map(|i| el().key(format!("sb-{i}")).w_full().h(8.0).fill(BG)));
        row().size(500.0, 240.0).child(list_pane).child(sidebar)
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State { tag: 1, count: 1_000, region: RetainedRegion::new(), root_views: Arc::clone(&views) },
            view, (500.0, 240.0), Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        (rt, views)
    };
    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();
    settle_pair(&mut rt_iso, &mut rt_full, 12);
    let views0 = views_iso.load(Ordering::Relaxed);

    // Splice 1.
    rt_iso.update_retained(|s, tx| { s.tag = 2; s.count = 1_010; tx.instant(); s.region.invalidate(); });
    rt_full.update(|s, tx| { s.tag = 2; s.count = 1_010; tx.instant(); });
    settle_pair(&mut rt_iso, &mut rt_full, 12);
    assert_eq!((rt_iso.retained_stats().splices, rt_iso.retained_stats().fallbacks), (1, 0));
    assert_eq!(views_iso.load(Ordering::Relaxed), views0);
    assert_full_parity(&rt_iso, &rt_full, "round-trip after splice 1");

    // Wheel-scroll 600 pt -> CommitKind::Remount + LayoutBoundary, zero root view().
    let (bounded0, remounts0) = (rt_iso.stats.bounded_remounts, rt_iso.stats.remounts);
    for _ in 0..6 {
        rt_iso.wheel(180.0, 120.0, -100.0);
        rt_full.wheel(180.0, 120.0, -100.0);
        rt_iso.frame(DT);
        rt_full.frame(DT);
    }
    settle_pair(&mut rt_iso, &mut rt_full, 24);
    assert!(scroll_state_by_key(&rt_iso, "feed-vp").offset > 500.0);
    assert!(rt_iso.stats.remounts > remounts0, "scroll must take CommitKind::Remount");
    assert!(rt_iso.stats.bounded_remounts > bounded0, "scroll inside RetainedRegion must hit LayoutBoundary");
    assert_eq!(views_iso.load(Ordering::Relaxed), views0, "Remount must not call root view()");
    assert!(rt_iso.verify_retained_regions().is_empty(), "retained snapshot must stay clean");
    assert_full_parity(&rt_iso, &rt_full, "round-trip after Remount scroll");

    // Splice 2 after Remount.
    rt_iso.update_retained(|s, tx| { s.tag = 3; s.count = 1_020; tx.instant(); s.region.invalidate(); });
    rt_full.update(|s, tx| { s.tag = 3; s.count = 1_020; tx.instant(); });
    settle_pair(&mut rt_iso, &mut rt_full, 12);
    assert_eq!((rt_iso.retained_stats().splices, rt_iso.retained_stats().fallbacks), (2, 0));
    assert_eq!(views_iso.load(Ordering::Relaxed), views0);
    assert!(rt_iso.verify_retained_regions().is_empty());
    assert_full_parity(&rt_iso, &rt_full, "round-trip after splice 2");
}

// 3. `virtual_items` budgeted fill & `virtual_rows` unmount/park (`recent_virtuals` + `sync_virtual_scroll_owners`).
#[test]
fn virtual_items_budgeted_fill_and_virtual_rows_unmount_park_lifecycle() {
    struct BudgetItems { ver: Cell<u64>, keys: RefCell<Vec<String>> }
    impl VirtualItems for BudgetItems {
        fn version(&self) -> u64 { self.ver.get() }
        fn keys(&self) -> Vec<String> { self.keys.borrow().clone() }
        fn build(&self, key: &str) -> El { el().size(60.0, 20.0).fill(BG).child(text(key.to_owned()).color(Color::WHITE)) }
        fn mount_budget(&self) -> Option<usize> { Some(3) }
    }
    struct State {
        items: Rc<BudgetItems>,
        show_list: bool,
        list_count: usize,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let pane = s.region.view("mixed", |s: &State, _| {
            let items_box = col().key("vitems").size(260.0, 120.0)
                .virtual_items(Rc::clone(&s.items) as Rc<dyn VirtualItems>);
            let bottom = if s.show_list {
                col().key("list-vp").size(260.0, 120.0).scroll(ScrollSpec { stick_bottom: false }).child(
                    col().key("park-list").w_full().growth(GrowthSpec::default()).virtual_rows(
                        s.list_count, 24.0,
                        |_: &State, i| Cow::Owned(format!("pk-{i}")),
                        |_: &State, i| el().w_full().h(24.0).fill(BG).child(text(format!("P{i}")).color(Color::WHITE)),
                    ),
                )
            } else {
                col().key("empty-box").size(260.0, 120.0).child(text("Empty state").key("empty-lbl").color(Color::WHITE))
            };
            col().w_full().h_full().child(items_box).child(bottom)
        }).size(260.0, 240.0);
        col().size(260.0, 240.0).child(pane)
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let items = Rc::new(BudgetItems { ver: Cell::new(1), keys: RefCell::new(vec!["k0".into(), "k1".into()]) });
        let mut rt = Runtime::new(
            State { items, show_list: true, list_count: 60, region: RetainedRegion::new(), root_views: Arc::clone(&views) },
            view, (260.0, 240.0), Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        (rt, views)
    };
    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();
    settle_pair(&mut rt_iso, &mut rt_full, 12);
    let views0 = views_iso.load(Ordering::Relaxed);
    let list_path = rt_iso.core().commit.virtuals().keys().next().expect("virtual_rows path").clone();

    // Part A: Bump `virtual_items` to 10 keys with budget 3 via Retained splice -> multi-frame Remount fill.
    let bump_items = |s: &State| {
        *s.items.keys.borrow_mut() = (0..10usize).map(|i| format!("k{i}")).collect();
        s.items.ver.set(2);
    };
    rt_iso.update_retained(|s, tx| { bump_items(s); tx.instant(); s.region.invalidate(); });
    rt_full.update(|s, tx| { bump_items(s); tx.instant(); });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!((rt_iso.retained_stats().splices, rt_iso.retained_stats().fallbacks), (1, 0));
    assert_eq!(views_iso.load(Ordering::Relaxed), views0);
    assert_full_parity(&rt_iso, &rt_full, "virtual_items frame 1 budgeted batch");
    for step in 0..8 {
        let (a, b) = (rt_iso.frame(DT), rt_full.frame(DT));
        assert_full_parity(&rt_iso, &rt_full, &format!("virtual_items fill step {step}"));
        if !a && !b { break; }
    }
    assert_eq!(views_iso.load(Ordering::Relaxed), views0, "budgeted fill must stay on Remount");
    assert!(rt_iso.elements().iter().any(|e| e.key.as_deref() == Some("k9")));

    // Part B: Unmount `virtual_rows` to empty placeholder -> parks in `recent_virtuals` & clears scroll owner.
    rt_iso.update_retained(|s, tx| { s.show_list = false; tx.instant(); s.region.invalidate(); });
    rt_full.update(|s, tx| { s.show_list = false; tx.instant(); });
    settle_pair(&mut rt_iso, &mut rt_full, 6);
    assert_eq!((rt_iso.retained_stats().splices, rt_iso.retained_stats().fallbacks), (2, 0));
    assert!(rt_iso.core().commit.virtuals().is_empty());
    assert!(rt_iso.core().commit.recent_virtuals.contains_key(&list_path));
    assert!(rt_iso.core().commit.apply_scratch.virtual_scroll_owners.is_empty());
    assert_full_parity(&rt_iso, &rt_full, "after virtual_rows unmount to empty state");

    // Re-mount `virtual_rows` via splice -> restores from `recent_virtuals` & re-registers scroll owner.
    rt_iso.update_retained(|s, tx| { s.show_list = true; tx.instant(); s.region.invalidate(); });
    rt_full.update(|s, tx| { s.show_list = true; tx.instant(); });
    settle_pair(&mut rt_iso, &mut rt_full, 12);
    assert_eq!((rt_iso.retained_stats().splices, rt_iso.retained_stats().fallbacks), (3, 0));
    assert!(!rt_iso.core().commit.recent_virtuals.contains_key(&list_path));
    assert_eq!(rt_iso.core().commit.apply_scratch.virtual_scroll_owners.len(), 1);
    assert_full_parity(&rt_iso, &rt_full, "after virtual_rows remount from recent_virtuals");
}

// 4. Per-row `memo` and `cached` (`DigestKey`) reuse across `Rebuild` -> `Retained` -> `Remount`,
//    with zero stale reuse and zero leaked live memos on deletion.
#[test]
fn row_memo_cached_scope_attribution_and_paint_keep_across_modes() {
    struct State {
        rows: Vec<(u64, u64)>,
        region: RetainedRegion,
        memo_builds: Arc<AtomicUsize>,
        cached_builds: Arc<AtomicUsize>,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let pane = s.region.view("memo-pane", |s: &State, _| {
            col().key("memo-vp").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("memo-list").w_full().growth(GrowthSpec::default()).virtual_rows(
                    s.rows.len(), 28.0,
                    |s: &State, i| Cow::Owned(format!("mr-{}", s.rows[i].0)),
                    |s: &State, i| {
                        let (id, ver) = s.rows[i];
                        let (mb, cb) = (Arc::clone(&s.memo_builds), Arc::clone(&s.cached_builds));
                        let named = memo(format!("row-memo-{id}"), ver, move || {
                            mb.fetch_add(1, Ordering::Relaxed);
                            el().key(format!("nm-{id}")).size(120.0, 28.0).child(text(format!("M{id}:{ver}")).color(Color::WHITE))
                        });
                        let pure = cached(digest(&(id, ver)), move || {
                            cb.fetch_add(1, Ordering::Relaxed);
                            el().key(format!("cd-{id}")).size(120.0, 28.0).child(text(format!("C{id}:{ver}")).color(Color::WHITE))
                        });
                        row().w_full().h(28.0).fill(BG).child(named).child(pure)
                    },
                ),
            )
        }).size(280.0, 168.0);
        col().size(280.0, 168.0).child(pane)
    }

    let make = || {
        let (mb, cb, rv) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let mut rt = Runtime::new(
            State {
                rows: (0..200u64).map(|i| (i, 1)).collect(),
                region: RetainedRegion::new(),
                memo_builds: Arc::clone(&mb), cached_builds: Arc::clone(&cb), root_views: Arc::clone(&rv),
            },
            view, (280.0, 168.0), Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        (rt, mb, cb, rv)
    };
    let (mut rt_iso, mb_iso, cb_iso, rv_iso) = make();
    let (mut rt_full, _, _, _) = make();
    settle_pair(&mut rt_iso, &mut rt_full, 30);
    assert_full_parity(&rt_iso, &rt_full, "memo initial");

    let (rv0, mb0, cb0) = (rv_iso.load(Ordering::Relaxed), mb_iso.load(Ordering::Relaxed), cb_iso.load(Ordering::Relaxed));
    let ep_row0 = node_epoch_by_key(&rt_iso, "mr-0");

    // Mutate only row 2 -> only row 2 rebuilds; all other rows hit `memo` and `cached` across Rebuild -> Retained.
    rt_iso.update_retained(|s, tx| { s.rows[2].1 = 2; tx.instant(); s.region.invalidate(); });
    rt_full.update(|s, tx| { s.rows[2].1 = 2; tx.instant(); });
    settle_pair(&mut rt_iso, &mut rt_full, 6);
    assert_eq!((rt_iso.retained_stats().splices, rt_iso.retained_stats().fallbacks), (1, 0));
    assert_eq!(rv_iso.load(Ordering::Relaxed), rv0);
    assert_eq!(mb_iso.load(Ordering::Relaxed), mb0 + 1, "only row 2 named memo must rebuild");
    assert_eq!(cb_iso.load(Ordering::Relaxed), cb0 + 1, "only row 2 cached memo must rebuild");
    assert_eq!(node_epoch_by_key(&rt_iso, "mr-0"), ep_row0, "unchanged row 0 keeps PaintKeep epoch");
    assert_full_parity(&rt_iso, &rt_full, "memo after single-row splice");

    // Scroll via `Remount`, then scroll back and truncate to 4 rows -> deleted rows must not leak live memos.
    for _ in 0..5 {
        rt_iso.wheel(140.0, 84.0, -80.0);
        rt_full.wheel(140.0, 84.0, -80.0);
        rt_iso.frame(DT);
        rt_full.frame(DT);
    }
    settle_pair(&mut rt_iso, &mut rt_full, 16);
    assert_eq!(rv_iso.load(Ordering::Relaxed), rv0);
    assert_full_parity(&rt_iso, &rt_full, "memo after Remount scroll");

    for rt in [&mut rt_iso, &mut rt_full] { rt.update(|_, tx| tx.scroll_to_instant("memo-vp", 0.0, 0.0)); }
    settle_pair(&mut rt_iso, &mut rt_full, 10);
    rt_iso.update_retained(|s, tx| { s.rows.truncate(4); tx.instant(); s.region.invalidate(); });
    rt_full.update(|s, tx| { s.rows.truncate(4); tx.instant(); });
    settle_pair(&mut rt_iso, &mut rt_full, 6);
    assert_eq!((rt_iso.retained_stats().splices, rt_iso.retained_stats().fallbacks), (2, 0));
    assert_eq!(rt_iso.core().commit.memo_live_len(), 8, "truncated rows must not leak live row memos");
    assert_full_parity(&rt_iso, &rt_full, "memo after truncation splice");
}

// 5. Offscreen pinned text selection, focus/`virtual_inputs` guard, AccessKit `pos_in_set`/`set_size`
//    parity, and atomic rollback stress (`Pass::Retry`, `LayoutBoundsChanged`, `settle_layout_reads`).
#[test]
fn selection_focus_a11y_and_atomic_rollback_stress() {
    // 5A. Offscreen pinned text selection + AccessKit `pos_in_set`/`set_size` across splices.
    {
        struct SelState { count: usize, tag: u32, region: RetainedRegion, root_views: Arc<AtomicUsize> }
        fn sel_view(s: &SelState, _: &mut Cx<SelState>) -> El {
            s.root_views.fetch_add(1, Ordering::Relaxed);
            let pane = s.region.view("sel-pane", |s: &SelState, _| {
                let total = s.count;
                col().key("sel-vp").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
                    col().key("sel-list").role("feed").label("Messages").w_full().growth(GrowthSpec::default())
                        .virtual_rows(
                            s.count, 28.0,
                            |_: &SelState, i| Cow::Owned(format!("sr-{i}")),
                            |s: &SelState, i| el().role("article").label(format!("Article {i}")).w_full().h(28.0).fill(BG).child(
                                text(format!("Alpha-{i}-v{}", s.tag)).key(format!("st-{i}"))
                                    .selectable(true).font(TextStyle::new(13.0, 400.0)).color(Color::WHITE),
                            ),
                        )
                        .virtual_row_set_pos(move |i| Some((i + 1, Some(total)))),
                )
            }).size(320.0, 140.0);
            col().size(320.0, 140.0).child(pane)
        }
        let make = || {
            let rv = Arc::new(AtomicUsize::new(0));
            let mut rt = Runtime::new(
                SelState { count: 120, tag: 1, region: RetainedRegion::new(), root_views: Arc::clone(&rv) },
                sel_view, (320.0, 140.0), Env::new(true, 1.0),
            );
            rt.set_paint_keep_strict(true);
            rt.frame(0.0);
            (rt, rv)
        };
        let (mut rt_iso, rv_iso) = make();
        let (mut rt_full, _) = make();
        settle_pair(&mut rt_iso, &mut rt_full, 10);

        drag_select_pair(&mut rt_iso, &mut rt_full, "st-0", 0, 7);
        assert_eq!(rt_iso.selected_text().as_deref(), Some("Alpha-0"));
        for rt in [&mut rt_iso, &mut rt_full] { rt.update(|_, tx| tx.scroll_to_instant("sel-vp", 0.0, 1_400.0)); }
        settle_pair(&mut rt_iso, &mut rt_full, 10);
        assert_eq!(rt_iso.selected_text().as_deref(), Some("Alpha-0"));

        let rv0 = rv_iso.load(Ordering::Relaxed);
        rt_iso.update_retained(|s, tx| { s.count = 135; s.tag = 2; tx.instant(); s.region.invalidate(); });
        rt_full.update(|s, tx| { s.count = 135; s.tag = 2; tx.instant(); });
        settle_pair(&mut rt_iso, &mut rt_full, 10);
        assert_eq!((rt_iso.retained_stats().splices, rt_iso.retained_stats().fallbacks), (1, 0));
        assert_eq!(rv_iso.load(Ordering::Relaxed), rv0);
        assert_eq!(rt_iso.selected_text().as_deref(), Some("Alpha-0"));
        assert_eq!(rt_iso.selected_text(), rt_full.selected_text());
        assert_eq!(find_json_key(&rt_iso.accessibility_json(), "sel-list").expect("feed")["setSize"], 135);
        assert_full_parity(&rt_iso, &rt_full, "offscreen selection + a11y setSize splice");
    }

    // 5B. Focus / `virtual_inputs` guard -> fails closed with `FocusOrIme`.
    {
        struct FocusState { tick: u32, edit: TextEdit, region: RetainedRegion }
        fn focus_view(s: &FocusState, _: &mut Cx<FocusState>) -> El {
            let pane = s.region.view("f-pane", |_: &FocusState, _| {
                col().key("f-vp").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
                    col().key("f-list").w_full().growth(GrowthSpec::default()).virtual_rows(
                        40, 28.0,
                        |_: &FocusState, i| Cow::Owned(format!("fr-{i}")),
                        |s: &FocusState, i| {
                            if i == 0 {
                                row().w_full().h(28.0).child(
                                    text_input(&s.edit, TextStyle::new(13.0, 400.0))
                                        .key("row-edit").single_line().size(180.0, 24.0)
                                        .on_edit(|a: &mut FocusState| &mut a.edit),
                                )
                            } else {
                                el().w_full().h(28.0).child(text(format!("R{i}:{}", s.tick)))
                            }
                        },
                    ),
                )
            }).size(260.0, 140.0);
            col().size(260.0, 140.0).child(pane)
        }
        let mut rt = Runtime::new(
            FocusState { tick: 0, edit: TextEdit::new("hi"), region: RetainedRegion::new() },
            focus_view, (260.0, 140.0), Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.click("row-edit");
        rt.frame(DT);
        rt.update(|_, tx| tx.scroll_to_instant("f-vp", 0.0, 900.0));
        for _ in 0..16 { if !rt.frame(DT) { break; } }
        assert!(!rt.core().commit.virtual_inputs.is_empty(), "offscreen focused row input must populate virtual_inputs");
        rt.update_retained(|s, tx| { s.tick = 1; tx.instant(); s.region.invalidate(); });
        rt.frame(DT);
        assert_eq!(rt.retained_stats().splices, 0);
        assert_eq!(rt.retained_stats().last_fallback, Some(RetainedFallbackReason::FocusOrIme));
    }

    // 5C. Atomic rollback on (0) `Pass::Retry` (`measure_virtuals` retry), (1) `LayoutBoundsChanged`,
    //     and (2) `settle_layout_reads` (`CommitState::discard_measured`). Each prepends rows above
    //     a scrolled viewport so missing rollback would double-apply `anchor_delta()` and break parity.
    for mode in 0u8..3 {
        struct RollbackState { mode: u8, rows: Vec<usize>, ver: u64, triggered: bool, region: RetainedRegion }
        fn rb_view(s: &RollbackState, _: &mut Cx<RollbackState>) -> El {
            let mut host = s.region.view("rb-pane", |s: &RollbackState, cx: &mut Cx<RollbackState>| {
                let probe_rect = (s.mode == 2).then(|| cx.layout("rb-probe")).flatten();
                let header_h = if s.mode != 0 && s.triggered { 44.0 } else { 20.0 };
                let probe = el().key("rb-probe").w_full().h(header_h).fill(HEADER_BG)
                    .child(text(format!("h={:.0}", probe_rect.map_or(0.0, |r| r[3]))).color(Color::WHITE));
                let (est, ov) = if s.mode == 0 && s.triggered { (220.0, (0.0, 0.0)) } else { (20.0, (1.0, 0.5)) };
                let mut vlist = col().key("rb-list").w_full().growth(GrowthSpec::default())
                    .virtual_rows(
                        s.rows.len(), est,
                        |s: &RollbackState, i| Cow::Owned(format!("rb-{}", s.rows[i])),
                        |s: &RollbackState, i| el().w_full().h(20.0).fill(BG).child(text(format!("Row {}", s.rows[i])).color(Color::WHITE)),
                    )
                    .virtual_rows_version(s.ver)
                    .virtual_overscan(ov.0, ov.1);
                if s.mode == 0 && s.triggered { vlist = vlist.key("rb-list-fresh"); }
                let mut vp = col().key("rb-vp").w_full().scroll(ScrollSpec { stick_bottom: false }).child(vlist);
                vp = if s.mode == 1 { vp.h(140.0) } else { vp.grow(1.0) };
                let inner = col().w_full().child(probe).child(vp);
                if s.mode == 1 { inner } else { inner.h_full() }
            });
            host = if s.mode != 1 { host.size(280.0, 200.0) } else { host.w(280.0) };
            col().size(280.0, 260.0).child(host).child(el().key("rb-tail").size(280.0, 20.0))
        }

        let make = || {
            let mut rt = Runtime::new(
                RollbackState { mode, rows: (100..220usize).collect(), ver: 1, triggered: false, region: RetainedRegion::new() },
                rb_view, (280.0, 260.0), Env::new(true, 1.0),
            );
            rt.set_paint_keep_strict(true);
            rt.frame(0.0);
            rt
        };
        let (mut rt_iso, mut rt_full) = (make(), make());
        settle_pair(&mut rt_iso, &mut rt_full, 10);
        for rt in [&mut rt_iso, &mut rt_full] { rt.update(|_, tx| tx.scroll_to_instant("rb-vp", 0.0, 400.0)); }
        settle_pair(&mut rt_iso, &mut rt_full, 10);

        let trigger = |s: &mut RollbackState| {
            s.triggered = true;
            for k in 0..5usize { s.rows.insert(k, 10 + k); }
            s.ver += 1;
        };
        rt_iso.update_retained(|s, tx| { trigger(s); tx.instant(); s.region.invalidate(); });
        rt_full.update(|s, tx| { trigger(s); tx.instant(); });
        settle_pair(&mut rt_iso, &mut rt_full, 10);

        assert_eq!(rt_iso.retained_stats().splices, 0, "mode={mode} must roll back and fall back");
        assert_eq!(rt_iso.retained_stats().fallbacks, 1, "mode={mode} must record fallback");
        assert_eq!(rt_iso.retained_stats().last_fallback, Some(RetainedFallbackReason::LayoutBoundsChanged));
        assert_full_parity(&rt_iso, &rt_full, &format!("atomic rollback parity mode={mode}"));
    }

    // 5D. Append-only `Delta` rollback via `settle_layout_reads` discard + spine `live_width`
    //     fail-closed guard (preserving `KnownHeightsKey` parity).
    {
        struct AppendRollbackState {
            rows: Vec<usize>,
            expanded: bool,
            region: RetainedRegion,
        }
        fn ar_view(s: &AppendRollbackState, _: &mut Cx<AppendRollbackState>) -> El {
            let pane = s.region.view("ar-pane", |s: &AppendRollbackState, cx: &mut Cx<AppendRollbackState>| {
                let r = cx.layout("ar-probe");
                let h = if s.expanded { 40.0 } else { 20.0 };
                let probe = el().key("ar-probe").w_full().h(h).fill(HEADER_BG)
                    .child(text(format!("h={:.0}", r.map_or(0.0, |b| b[3]))).color(Color::WHITE));
                let vp = col().key("ar-vp").w_full().grow(1.0).scroll(ScrollSpec { stick_bottom: false }).child(
                    col().key("ar-list").w_full().growth(GrowthSpec::default())
                        .virtual_rows(
                            s.rows.len(), 20.0,
                            |s: &AppendRollbackState, i| Cow::Owned(format!("ar-{}", s.rows[i])),
                            |s: &AppendRollbackState, i| el().w_full().h(20.0).fill(BG).child(text(format!("A{}", s.rows[i])).color(Color::WHITE)),
                        )
                        .virtual_rows_version(1u64)
                        .virtual_rows_append_only(),
                );
                col().w_full().h_full().child(probe).child(vp)
            }).size(260.0, 180.0);
            col().size(260.0, 180.0).child(pane)
        }
        let make = || {
            let mut rt = Runtime::new(
                AppendRollbackState { rows: (0..80usize).collect(), expanded: false, region: RetainedRegion::new() },
                ar_view, (260.0, 180.0), Env::new(true, 1.0),
            );
            rt.set_paint_keep_strict(true);
            rt.frame(0.0);
            rt
        };
        let (mut rt_iso, mut rt_full) = (make(), make());
        settle_pair(&mut rt_iso, &mut rt_full, 8);
        let mutate = |s: &mut AppendRollbackState| {
            s.expanded = true;
            for k in 80..86usize { s.rows.push(k); }
        };
        rt_iso.update_retained(|s, tx| { mutate(s); tx.instant(); s.region.invalidate(); });
        rt_full.update(|s, tx| { mutate(s); tx.instant(); });
        settle_pair(&mut rt_iso, &mut rt_full, 8);
        assert_eq!(rt_iso.retained_stats().splices, 0, "layout read move must discard append-only splice");
        assert_eq!(rt_iso.retained_stats().last_fallback, Some(RetainedFallbackReason::LayoutBoundsChanged));
        assert_full_parity(&rt_iso, &rt_full, "append-only Delta rollback via discard_measured");
    }

    {
        struct LiveSpineState { count: usize, width: Live<f32>, region: RetainedRegion }
        fn live_spine_view(s: &LiveSpineState, _: &mut Cx<LiveSpineState>) -> El {
            let pane = s.region.view("ls-pane", |s: &LiveSpineState, _| {
                col().key("ls-vp").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
                    col().key("ls-list").w_full().growth(GrowthSpec::default()).virtual_rows(
                        s.count, 24.0,
                        |_: &LiveSpineState, i| Cow::Owned(format!("ls-{i}")),
                        |_: &LiveSpineState, i| el().w_full().h(24.0).fill(BG).child(text(format!("L{i}")).color(Color::WHITE)),
                    ),
                )
            }).size(220.0, 160.0);
            col().size(300.0, 200.0).child(col().key("live-wrap").w(260.0).live_width(&s.width).h(160.0).child(pane))
        }
        let mut rt = Runtime::new(
            LiveSpineState { count: 40, width: Live::new(240.0), region: RetainedRegion::new() },
            live_spine_view, (300.0, 200.0), Env::new(true, 1.0),
        );
        rt.frame(0.0);
        for _ in 0..12 { if !rt.frame(DT) { break; } }
        rt.update_retained(|s, tx| { s.count = 44; tx.instant(); s.region.invalidate(); });
        rt.frame(DT);
        assert_eq!(rt.retained_stats().splices, 0, "spine live_width ancestor must fail closed");
        assert_eq!(rt.retained_stats().last_fallback, Some(RetainedFallbackReason::UnsupportedSubtree));
    }

    // 5E. Direct unit check of `VirtualListUndo` delta capture/restore (stays `is_delta()` across
    //     tail appends & mounted-row height edits without cloning `O(total_rows)` buffers).
    {
        use crate::el::virtual_list::{VirtualList, VirtualListUndo};
        let mut list = VirtualList::default();
        list.set_estimate(24.0);
        let init_keys: Vec<String> = (0..1_000usize).map(|i| format!("r-{i}")).collect();
        let _ = list.set_keys(init_keys, 1, None);
        list.set_height("r-10", 42.0);
        list.reveal_selected_enabled = true;
        let extent_before = list.extent();
        let mut undo = VirtualListUndo::capture(&list);
        assert!(undo.is_delta(), "capture must stay in O(visible) Delta mode");
        let _ = list.append_keys((1_000..1_005usize).map(|i| format!("r-{i}")).collect(), 2, None);
        undo.record_measured_row(&list, 10);
        list.set_height("r-10", 68.0);
        list.reveal_selected_enabled = false;
        assert!(undo.is_delta(), "append + mounted-row measurement must stay in Delta mode");
        assert_eq!(list.keys.len(), 1_005);
        undo.restore(&mut list);
        assert_eq!(list.keys.len(), 1_000);
        assert_eq!(list.index_of("r-1000"), None);
        assert_eq!(list.index_of("r-999"), Some(999));
        assert_eq!(list.extent().to_bits(), extent_before.to_bits());
        assert!(list.reveal_selected_enabled, "delta restore must restore reveal_selected_enabled");
    }
}
