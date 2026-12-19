//! Bit-exact equivalence and fail-closed tests for Phase 1 `RetainedRegion` interior scroll
//! viewports, `ScrollView`/`ScrollBar` chrome, sticky headers, and `.growth()` stacks.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_layout::prelude::{CompactStyle, Position, Style};

use crate::present::{ScrollChromeDriver, VerticalNativeBarSnapshot, VerticalNativeChromeSpec};
use crate::{
    Anim, Color, Cx, Direction, El, Env, GrowthSpec, Live, RetainedFallbackReason, RetainedRegion,
    Runtime, ScrollPos, ScrollSpec, Spring, TextStyle, VirtualItems, col, el, row, text,
};

const DT: f64 = 1.0 / 60.0;
const BG: Color = Color { r: 0.12, g: 0.14, b: 0.18, a: 1.0 };
const THUMB: Color = Color { r: 0.62, g: 0.72, b: 0.86, a: 0.9 };

fn assert_full_parity<S: 'static>(rt_iso: &Runtime<S>, rt_full: &Runtime<S>, label: &str) {
    let (iso_core, full_core) = (rt_iso.core(), rt_full.core());
    let (iso_nodes, full_nodes) = (&iso_core.tree.nodes, &full_core.tree.nodes);
    assert_eq!(iso_nodes.len(), full_nodes.len(), "{label}: node count mismatch");
    for (i, (a, b)) in iso_nodes.iter().zip(full_nodes.iter()).enumerate() {
        assert_eq!(a.path.as_str(), b.path.as_str(), "{label}: path mismatch at {i}");
        let (la, lb) = (iso_core.node_local(i), full_core.node_local(i));
        assert_eq!(
            [la.x.to_bits(), la.y.to_bits(), la.w.to_bits(), la.h.to_bits()],
            [lb.x.to_bits(), lb.y.to_bits(), lb.w.to_bits(), lb.h.to_bits()],
            "{label}: local mismatch at {i} ({:?}): {:?} vs {:?}", a.path.as_str(), la, lb,
        );
        let (ta, tb) = (iso_core.node_target(i), full_core.node_target(i));
        assert_eq!(
            ta.map(f32::to_bits), tb.map(f32::to_bits),
            "{label}: target mismatch at {i} ({:?}): {:?} vs {:?}", a.path.as_str(), ta, tb,
        );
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

    assert_eq!(iso_core.scroll.scrolls.len(), full_core.scroll.scrolls.len(), "{label}: scroll map len");
    assert_eq!(iso_core.tree.has_sticky, full_core.tree.has_sticky, "{label}: has_sticky");
    assert_eq!(iso_core.paint.layer_paint_order(), full_core.paint.layer_paint_order(), "{label}: layer_paint_order");
    assert_eq!(iso_core.scroll.stuck.len(), full_core.scroll.stuck.len(), "{label}: scroll.stuck len");
    for (i, (a, b)) in iso_core.scroll.stuck.iter().zip(full_core.scroll.stuck.iter()).enumerate() {
        assert_eq!([a[0].to_bits(), a[1].to_bits()], [b[0].to_bits(), b[1].to_bits()], "{label}: stuck[{i}]");
    }

    let (iso_els, full_els) = (rt_iso.elements(), rt_full.elements());
    assert_eq!(iso_els.len(), full_els.len(), "{label}: element count mismatch");
    for (i, (a, b)) in iso_els.iter().zip(full_els.iter()).enumerate() {
        assert_eq!(a.path, b.path, "{label}: element path mismatch at {i}");
        assert_eq!(a.key, b.key, "{label}: element key mismatch at {i}");
        assert_eq!(a.text, b.text, "{label}: element text mismatch at {i}");
        assert_eq!(a.rect.map(f32::to_bits), b.rect.map(f32::to_bits), "{label}: element rect at {i} ({:?})", a.path);
        assert_eq!(a.target.map(f32::to_bits), b.target.map(f32::to_bits), "{label}: element target at {i} ({:?})", a.path);
        assert_eq!(a.scrolled.map(f32::to_bits), b.scrolled.map(f32::to_bits), "{label}: element scrolled at {i} ({:?})", a.path);
    }

    // Rendered output parity: painted GPU instances must match byte-for-byte.
    let (iso_inst, full_inst) = (rt_iso.instances(), rt_full.instances());
    assert_eq!(iso_inst.len(), full_inst.len(), "{label}: painted instance count mismatch");
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(iso_inst),
        bytemuck::cast_slice::<_, u8>(full_inst),
        "{label}: painted instances mismatch",
    );

    // Hit-test parity across a viewport grid and visible element centers.
    let (vw, vh) = iso_core.viewport;
    let check_hit = |px: f32, py: f32| {
        let (ha, hb) = (rt_iso.element_at(px, py), rt_full.element_at(px, py));
        assert_eq!(ha, hb, "{label}: hit-test mismatch at ({px}, {py})");
        if let (Some(pa), Some(pb)) = (ha, hb) {
            assert_eq!(pa.rect().map(f32::to_bits), pb.rect().map(f32::to_bits), "{label}: hit rect at ({px}, {py})");
            assert_eq!(pa.local().map(f32::to_bits), pb.local().map(f32::to_bits), "{label}: hit local at ({px}, {py})");
        }
    };
    for gx in 0..5usize {
        for gy in 0..5usize {
            check_hit(vw * (gx as f32 + 0.5) / 5.0, vh * (gy as f32 + 0.5) / 5.0);
        }
    }
    for e in &iso_els {
        if e.rect[2] > 1.0 && e.rect[3] > 1.0 {
            let (cx, cy) = (e.rect[0] + e.rect[2] * 0.5, e.rect[1] + e.rect[3] * 0.5);
            if cx >= 0.0 && cx < vw && cy >= 0.0 && cy < vh {
                check_hit(cx, cy);
            }
        }
    }

    assert_eq!(rt_iso.a11y_json(), rt_full.a11y_json(), "{label}: a11y_json mismatch");
    assert_eq!(rt_iso.paint_keep_mismatches(), 0, "{label}: rt_iso PaintKeep mismatch");
    assert_eq!(rt_full.paint_keep_mismatches(), 0, "{label}: rt_full PaintKeep mismatch");
}

fn node_epoch_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> u32 {
    rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}")).epoch
}

fn scroll_state_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a crate::runtime::types::ScrollState {
    let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll viewport keyed {key:?}"));
    &rt.core().scroll.scrolls[&n.id]
}

fn el_rect_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}")).rect
}

// 1. Repro & vertical scroll preservation inside fixed-size RetainedRegion.
#[test]
fn vertical_scroll_splice_preserves_offset_epochs_and_skips_root_view() {
    struct State {
        rows: Vec<(usize, String)>,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let scroll_pane = s.region.view("pane", |s: &State, _| {
            col().key("vp").w_full().h_full().scroll(ScrollSpec::default()).children(
                s.rows.iter().map(|(id, label)| {
                    el().key(format!("r-{id}")).w_full().h(28.0).fill(BG).child(
                        text(label.clone()).key(format!("t-{id}")).font(TextStyle::new(13.0, 400.0)).color(Color::WHITE),
                    )
                }),
            )
        }).size(400.0, 300.0);
        let sibling = col().key("sibling").size(200.0, 300.0).children(
            (0..60usize).map(|i| el().key(format!("sib-{i}")).w_full().h(12.0).fill(BG)),
        );
        row().size(600.0, 300.0).child(scroll_pane).child(sibling)
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State {
                rows: (0..40usize).map(|i| (i, format!("Row {i:02}"))).collect(),
                region: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            view, (600.0, 300.0), Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();
    assert_full_parity(&rt_iso, &rt_full, "vertical initial");

    rt_iso.wheel(200.0, 150.0, -240.0);
    rt_full.wheel(200.0, 150.0, -240.0);
    for _ in 0..8 {
        rt_iso.frame(DT);
        rt_full.frame(DT);
    }
    assert!(scroll_state_by_key(&rt_iso, "vp").offset > 100.0);
    assert_full_parity(&rt_iso, &rt_full, "vertical mid-scroll");

    let (ep_r0, ep_t0, ep_r10, ep_r20) = (
        node_epoch_by_key(&rt_iso, "r-0"),
        node_epoch_by_key(&rt_iso, "t-0"),
        node_epoch_by_key(&rt_iso, "r-10"),
        node_epoch_by_key(&rt_iso, "r-20"),
    );

    let mutate = |rows: &mut Vec<(usize, String)>| {
        rows[15].1 = "Row 15 updated content".to_owned();
        rows.retain(|(id, _)| *id != 38);
        rows.push((40, "Row 40 appended".to_owned()));
    };
    rt_iso.update_retained(|s, tx| { mutate(&mut s.rows); tx.instant(); s.region.invalidate(); });
    rt_full.update(|s, tx| { mutate(&mut s.rows); tx.instant(); });
    rt_iso.frame(DT);
    rt_full.frame(DT);

    assert_eq!(rt_iso.retained_stats().splices, 1);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    assert_eq!(views_iso.load(Ordering::Relaxed), 1, "root view must not re-run on scroll splice");
    assert_eq!(node_epoch_by_key(&rt_iso, "r-0"), ep_r0, "unchanged row r-0 must preserve epoch");
    assert_eq!(node_epoch_by_key(&rt_iso, "t-0"), ep_t0, "unchanged text t-0 must preserve epoch");
    assert_eq!(node_epoch_by_key(&rt_iso, "r-10"), ep_r10, "unchanged row r-10 must preserve epoch");
    assert_eq!(node_epoch_by_key(&rt_iso, "r-20"), ep_r20, "unchanged row r-20 must preserve epoch");
    assert_full_parity(&rt_iso, &rt_full, "vertical post-splice");

    rt_iso.wheel(200.0, 150.0, -90.0);
    rt_full.wheel(200.0, 150.0, -90.0);
    for _ in 0..4 {
        rt_iso.frame(DT);
        rt_full.frame(DT);
    }
    assert_full_parity(&rt_iso, &rt_full, "vertical post-splice wheel");
}

// 2. Horizontal & 2D scroll (`ScrollXChild::Single` and `ScrollXChild::Many` / `unwrapped_width`).
#[test]
fn horizontal_and_2d_scroll_splice_matches_rebuild_for_single_and_many_children() {
    struct State {
        single_cols: usize,
        many_cols: usize,
        many_rows: usize,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let host = s.region.view("h2d", |s: &State, _| {
            let single = col().key("sx_single").size(320.0, 80.0).scroll_x().child(
                row().key("strip").h(60.0).gap(8.0).children(
                    (0..s.single_cols).map(|i| el().key(format!("sc-{i}")).size(90.0, 50.0).fill(BG)),
                ),
            );
            let many = col().key("sxy_many").size(320.0, 120.0).scroll_xy().children(
                (0..s.many_rows).map(|r| {
                    row().key(format!("mr-{r}")).h(32.0).gap(6.0).children(
                        (0..s.many_cols).map(|c| el().key(format!("mc-{r}-{c}")).size(84.0, 28.0).fill(BG)),
                    )
                }),
            );
            col().key("body").w_full().h_full().child(single).child(many)
        }).size(320.0, 200.0);
        col().size(400.0, 240.0).child(host)
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State { single_cols: 8, many_cols: 8, many_rows: 10, region: RetainedRegion::new(), root_views: Arc::clone(&views) },
            view, (400.0, 240.0), Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();

    rt_iso.update(|_, tx| { tx.scroll_to_instant("sx_single", 350.0, 0.0); tx.scroll_to_instant("sxy_many", 360.0, 140.0); });
    rt_full.update(|_, tx| { tx.scroll_to_instant("sx_single", 350.0, 0.0); tx.scroll_to_instant("sxy_many", 360.0, 140.0); });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_full_parity(&rt_iso, &rt_full, "h2d scrolled");

    let views_before = views_iso.load(Ordering::Relaxed);
    for (step, (sc, mc, mr)) in [(12usize, 11usize, 14usize), (4, 4, 6)].into_iter().enumerate() {
        rt_iso.update_retained(|s, tx| { s.single_cols = sc; s.many_cols = mc; s.many_rows = mr; tx.instant(); s.region.invalidate(); });
        rt_full.update(|s, tx| { s.single_cols = sc; s.many_cols = mc; s.many_rows = mr; tx.instant(); });
        rt_iso.frame(DT);
        rt_full.frame(DT);

        assert_eq!(rt_iso.retained_stats().splices, (step + 1) as u64);
        assert_eq!(rt_iso.retained_stats().fallbacks, 0);
        assert_eq!(views_iso.load(Ordering::Relaxed), views_before);
        assert_full_parity(&rt_iso, &rt_full, &format!("h2d step {step}"));
    }
    assert!(scroll_state_by_key(&rt_iso, "sx_single").x.offset <= scroll_state_by_key(&rt_iso, "sx_single").x.max + 1e-3);
    assert!(scroll_state_by_key(&rt_iso, "sxy_many").x.offset <= scroll_state_by_key(&rt_iso, "sxy_many").x.max + 1e-3);
}

// 3. `ScrollView`/`ScrollBar` (`on_path` + `scroll_chrome` + `Position::Absolute` `live_rect` track
//    + smoothed `live_width` spring preserving in-flight Taffy length via `old_present_len`).
struct TestBar {
    pos: Cell<ScrollPos>,
    track: Live<[f32; 4]>,
    slot: Live<[f32; 4]>,
    thumb: Live<[f32; 4]>,
    slot_w: Live<f32>,
    fill: Live<Color>,
    opacity: Live<f32>,
}

impl TestBar {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            pos: Cell::new(ScrollPos::default()),
            track: Live::new([0.0; 4]),
            slot: Live::new([0.0; 4]),
            thumb: Live::new([0.0; 4]),
            slot_w: Live::new(8.0),
            fill: Live::new(THUMB),
            opacity: Live::new(1.0),
        })
    }

    fn sync_rects(&self, mut at: ScrollPos) {
        at.viewport = at.drawn;
        self.pos.set(at);
        let len = (at.viewport[1] - 8.0).max(0.0);
        let shows = at.max[1] > 0.5 && len >= 32.0;
        self.track.snap([at.viewport[0] - 10.0, 4.0, 10.0, if shows { len } else { 0.0 }]);
        let raw_len = (len * at.viewport[1] / (at.viewport[1] + at.max[1]).max(1.0)).max(32.0).min(len);
        let raw_top = if at.max[1] > 0.0 { (len - raw_len) * (at.offset[1] / at.max[1]).clamp(0.0, 1.0) } else { 0.0 };
        let h = if shows { (raw_len - 4.0).max(0.0) } else { 0.0 };
        self.slot.snap([2.0, raw_top + 2.0, 6.0, h]);
        self.thumb.snap([0.0, 0.0, 6.0, h]);
    }
}

struct TestBarDriver(Rc<TestBar>);

impl ScrollChromeDriver for TestBarDriver {
    fn on_normal_scroll(&self, at: ScrollPos, _scrolled: bool, _instant: bool, _now: f64) {
        self.0.sync_rects(at);
    }

    fn snapshot_vertical_native(&self, _now: f64) -> Option<VerticalNativeBarSnapshot> {
        let at = self.0.pos.get();
        let len = at.viewport[1] - 8.0;
        Some(VerticalNativeBarSnapshot {
            spec: VerticalNativeChromeSpec {
                viewport_size: at.viewport, max_scroll: at.max, strip_width: 10.0, thumb_width: 6.0,
                widest_width: 6.0, edge_gap: 2.0, top_offset: 0.0, end_offset: 0.0, inset: 4.0,
                min_thumb: 32.0, clear_border: 2.0, device_pixels: 0.0, gutter: false,
                centered: false, thumb_only: false, rtl: at.direction == Direction::Rtl,
            },
            visible: at.max[1] > 0.5 && len >= 32.0,
            overlay: false,
        })
    }

    fn commit_pose_scroll(
        &self, mut at: ScrollPos, slot_local_rect: [f32; 4], thumb_local_rect: [f32; 4], _overlay: bool, _now: f64,
    ) {
        at.viewport = at.drawn;
        self.0.pos.set(at);
        self.0.slot.store_quiet(slot_local_rect);
        self.0.thumb.store_quiet(thumb_local_rect);
    }
}

fn wrap_with_test_bar(viewport: El, bar: Rc<TestBar>) -> El {
    let (_area, key, outer, viewport) = viewport.wrap_scroll_area(("scroll_splice_tests", 1, 1));
    let bar_vp = Rc::clone(&bar);
    let viewport = viewport.bind_path(move |_, patch| {
        patch.native_scroll_chrome(Rc::new(TestBarDriver(Rc::clone(&bar_vp))));
    });
    outer
        .bind_path(move |area_path, patch| {
            let target = crate::child_path(area_path, &key);
            let slot = el().key("thumb-slot").absolute(0.0, 0.0).live_rect(bar.slot.smooth(Spring::NONE)).child(
                el().key("thumb").absolute(0.0, 0.0).live_rect(bar.thumb.smooth(Spring::NONE)).live_fill(bar.fill.smooth(Spring::NONE)),
            );
            let track = el()
                .key("scroll-bar").absolute(0.0, 0.0).live_rect(&bar.track)
                .live_opacity(bar.opacity.smooth_with(Anim::INSTANT).rest_with(Anim::INSTANT))
                .a11y_hidden().wheel_scrolls(target).child(slot);
            patch.child(track);
        })
        .child(viewport)
}

#[test]
fn scroll_view_and_scroll_bar_splice_updates_thumb_metrics_wheel_routing_and_live_width() {
    struct State {
        row_count: usize,
        bar: Rc<TestBar>,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let host = s.region.view("bar-pane", |s: &State, _| {
            let vp = col().key("vp").w_full().h_full().scroll(ScrollSpec::default()).children(
                (0..s.row_count).map(|i| {
                    el().key(format!("row-{i}")).w_full().h(30.0).fill(BG).child(text(format!("Item {i}")).color(Color::WHITE))
                }),
            );
            let bar_area = wrap_with_test_bar(vp, Rc::clone(&s.bar));
            let hit_pill = el().key("slot-hit").absolute(0.0, 0.0).size(8.0, 20.0)
                .live_width(s.bar.slot_w.smooth(Spring::new(0.25, 0.0)));
            col().key("wrap").w_full().h_full().child(bar_area).child(hit_pill)
        }).size(300.0, 200.0);
        col().size(360.0, 240.0).child(host)
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State { row_count: 12, bar: TestBar::new(), region: RetainedRegion::new(), root_views: Arc::clone(&views) },
            view, (360.0, 240.0), Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();
    assert_full_parity(&rt_iso, &rt_full, "bar initial");
    let thumb_h_12 = rt_iso.state.bar.thumb.get()[3];
    assert!(thumb_h_12 > 32.0, "12-row thumb should exceed min height: {thumb_h_12}");

    rt_iso.state.bar.slot_w.set(24.0);
    rt_full.state.bar.slot_w.set(24.0);
    for _ in 0..2 {
        rt_iso.frame(DT);
        rt_full.frame(DT);
    }

    rt_iso.update_retained(|s, tx| { s.row_count = 36; tx.instant(); s.region.invalidate(); });
    rt_full.update(|s, tx| { s.row_count = 36; tx.instant(); });
    rt_iso.frame(DT);
    rt_full.frame(DT);

    assert_eq!(rt_iso.retained_stats().splices, 1);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    assert_eq!(views_iso.load(Ordering::Relaxed), 1);
    let thumb_h_36 = rt_iso.state.bar.thumb.get()[3];
    assert!(thumb_h_36 < thumb_h_12, "growing rows must shrink thumb: {thumb_h_36} vs {thumb_h_12}");
    assert_eq!(rt_iso.state.bar.thumb.get().map(f32::to_bits), rt_full.state.bar.thumb.get().map(f32::to_bits));
    assert_eq!(rt_iso.state.bar.slot.get().map(f32::to_bits), rt_full.state.bar.slot.get().map(f32::to_bits));
    let mid_w = el_rect_by_key(&rt_iso, "slot-hit")[2];
    assert!(mid_w > 8.0 && mid_w < 24.0, "smoothed live_width must keep in-flight Taffy length, got {mid_w}");
    assert_full_parity(&rt_iso, &rt_full, "bar grown");

    rt_iso.wheel(295.0, 100.0, -180.0);
    rt_full.wheel(295.0, 100.0, -180.0);
    for _ in 0..6 {
        rt_iso.frame(DT);
        rt_full.frame(DT);
    }
    assert!(scroll_state_by_key(&rt_iso, "vp").offset > 50.0, "wheel over scrollbar track must scroll viewport");
    assert_eq!(rt_iso.state.bar.slot.get().map(f32::to_bits), rt_full.state.bar.slot.get().map(f32::to_bits));
    assert_full_parity(&rt_iso, &rt_full, "bar wheel routed");
}

// 4. Sticky headers (`.sticky_top` / `.sticky_bottom` + RTL): add, mutate, remove at mid-scroll.
#[test]
fn sticky_headers_splice_add_mutate_remove_and_rtl_preserve_paint_keep_and_layer_order() {
    struct State {
        phase: u8,
        region_ltr: RetainedRegion,
        region_rtl: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn build_section(prefix: &str, phase: u8) -> El {
        let mut s1 = col().key(format!("{prefix}-s1")).w_full();
        if phase < 2 {
            let lbl = if phase == 0 { "Section A" } else { "Section A (edited)" };
            s1 = s1.child(
                el().key(format!("{prefix}-hdr1")).w_full().h(28.0).fill(BG).sticky_top(0.0).child(text(lbl).color(Color::WHITE)),
            );
        }
        s1 = s1.children((0..12usize).map(|i| el().key(format!("{prefix}-a{i}")).w_full().h(30.0).fill(BG)));
        let mut s2 = col().key(format!("{prefix}-s2")).w_full();
        if phase == 1 {
            s2 = s2.child(
                el().key(format!("{prefix}-hdr2")).w_full().h(28.0).fill(BG).sticky_top(0.0).child(text("Section B").color(Color::WHITE)),
            );
        }
        s2 = s2.children((0..10usize).map(|i| el().key(format!("{prefix}-b{i}")).w_full().h(30.0).fill(BG)));
        if phase < 2 {
            s2 = s2.child(
                el().key(format!("{prefix}-foot")).w_full().h(24.0).fill(BG).sticky_bottom(0.0).child(text("Footer").color(Color::WHITE)),
            );
        }
        col().key(format!("{prefix}-vp")).w_full().h_full().scroll(ScrollSpec::default()).child(s1).child(s2)
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let ltr = s.region_ltr.view("ltr-pane", |s: &State, _| build_section("ltr", s.phase)).size(240.0, 200.0);
        let rtl = s.region_rtl.view("rtl-pane", |s: &State, _| build_section("rtl", s.phase)).size(240.0, 200.0).dir(Direction::Rtl);
        row().size(500.0, 220.0).gap(10.0).child(ltr).child(rtl)
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State { phase: 0, region_ltr: RetainedRegion::new(), region_rtl: RetainedRegion::new(), root_views: Arc::clone(&views) },
            view, (500.0, 220.0), Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();

    for x in [120.0, 370.0] {
        rt_iso.wheel(x, 100.0, -140.0);
        rt_full.wheel(x, 100.0, -140.0);
    }
    for _ in 0..6 {
        rt_iso.frame(DT);
        rt_full.frame(DT);
    }
    assert!(rt_iso.core().tree.has_sticky);
    assert!(!rt_iso.core().paint.layer_paint_order().is_empty());
    assert!(rt_iso.core().scroll.stuck.iter().any(|s| s[1].abs() > 0.5));
    assert_full_parity(&rt_iso, &rt_full, "sticky mid-scroll");

    for (phase, expected_sticky) in [(1u8, true), (2u8, false)] {
        rt_iso.update_retained(|s, tx| {
            s.phase = phase;
            tx.instant();
            s.region_ltr.invalidate();
            s.region_rtl.invalidate();
        });
        rt_full.update(|s, tx| { s.phase = phase; tx.instant(); });
        rt_iso.frame(DT);
        rt_full.frame(DT);
        assert_eq!(rt_iso.retained_stats().splices, u64::from(phase));
        assert_eq!(rt_iso.retained_stats().fallbacks, 0);
        assert_eq!(views_iso.load(Ordering::Relaxed), 1);
        assert_eq!(rt_iso.core().tree.has_sticky, expected_sticky);
        assert_eq!(!rt_iso.core().paint.layer_paint_order().is_empty(), expected_sticky);
        assert_full_parity(&rt_iso, &rt_full, &format!("sticky phase {phase}"));
    }

    rt_iso.wheel(120.0, 100.0, -80.0);
    rt_full.wheel(120.0, 100.0, -80.0);
    for _ in 0..4 {
        rt_iso.frame(DT);
        rt_full.frame(DT);
    }
    assert_full_parity(&rt_iso, &rt_full, "sticky post-removal wheel");
}

// 5. `El::scroll_anchor`, explicit `Keep`/`Hold` (`Tx::keep_on_screen`), `Reveal`
//    (`Tx::scroll_into_view`), and `ScrollSpec::stick_bottom` + `.growth()` stack.
#[test]
fn scroll_anchor_keep_reveal_and_stick_bottom_growth_stack_splice_matches_rebuild() {
    struct State {
        prepended: usize,
        expand_top: bool,
        appended: usize,
        anchor_region: RetainedRegion,
        growth_region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let anchored = s.anchor_region.view("anchor-pane", |s: &State, _| {
            let mut vp = col().key("anchor-vp").w_full().h_full().scroll(ScrollSpec::default()).scroll_anchor();
            for i in 0..s.prepended {
                vp = vp.child(el().key(format!("pre-{i}")).w_full().h(30.0).fill(BG));
            }
            for i in 0..24usize {
                let h = if i == 2 && s.expand_top { 90.0 } else { 30.0 };
                vp = vp.child(el().key(format!("a-{i}")).w_full().h(h).fill(BG));
            }
            vp
        }).size(240.0, 200.0);

        let growing = s.growth_region.view("growth-pane", |s: &State, _| {
            let stack = col().key("gstack").w_full().growth(GrowthSpec::default()).children(
                (0..12 + s.appended).map(|i| {
                    el().key(format!("g-{i}")).w_full().h(34.0).fill(BG).child(text(format!("Msg {i}")).color(Color::WHITE))
                }),
            );
            col().key("growth-vp").w_full().h_full().scroll(ScrollSpec::stick_bottom()).child(stack)
        }).size(240.0, 200.0);

        row().size(500.0, 220.0).gap(10.0).child(anchored).child(growing)
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State {
                prepended: 0, expand_top: false, appended: 0,
                anchor_region: RetainedRegion::new(), growth_region: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            view, (500.0, 220.0), Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();

    rt_iso.update(|_, tx| tx.scroll_to_instant("anchor-vp", 0.0, 240.0));
    rt_full.update(|_, tx| tx.scroll_to_instant("anchor-vp", 0.0, 240.0));
    for _ in 0..3 {
        rt_iso.frame(DT);
        rt_full.frame(DT);
    }
    let anchor_y_before = el_rect_by_key(&rt_iso, "a-8")[1];
    assert!(scroll_state_by_key(&rt_iso, "growth-vp").pinned());
    assert_full_parity(&rt_iso, &rt_full, "anchor+growth settled");

    let views_before = views_iso.load(Ordering::Relaxed);
    // Splice 1: automatic `El::scroll_anchor` + `stick_bottom` `.growth()` append.
    rt_iso.update_retained(|s, _| {
        s.prepended = 4;
        s.expand_top = true;
        s.appended = 3;
        s.anchor_region.invalidate();
        s.growth_region.invalidate();
    });
    rt_full.update(|s, _| { s.prepended = 4; s.expand_top = true; s.appended = 3; });
    for step in 0..20 {
        rt_iso.frame(DT);
        rt_full.frame(DT);
        assert_full_parity(&rt_iso, &rt_full, &format!("anchor+growth frame {step}"));
    }
    assert_eq!(rt_iso.retained_stats().splices, 1);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    assert_eq!(views_iso.load(Ordering::Relaxed), views_before);
    let anchor_y_after = el_rect_by_key(&rt_iso, "a-8")[1];
    assert!((anchor_y_after - anchor_y_before).abs() < 0.5, "a-8 y drifted: {anchor_y_before} -> {anchor_y_after}");
    let g_state = scroll_state_by_key(&rt_iso, "growth-vp");
    assert!(g_state.pinned(), "stick_bottom growth stack must stay pinned");
    assert!((g_state.offset - g_state.max).abs() < 0.5);

    // Splice 2: explicit `Tx::keep_on_screen` (Keep/Hold) overrides default top anchor across splice.
    let kept_y_before = el_rect_by_key(&rt_iso, "a-10")[1];
    rt_iso.update_retained(|s, tx| {
        s.prepended = 6;
        tx.keep_on_screen("a-10");
        s.anchor_region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.prepended = 6;
        tx.keep_on_screen("a-10");
    });
    for step in 0..8 {
        rt_iso.frame(DT);
        rt_full.frame(DT);
        assert_full_parity(&rt_iso, &rt_full, &format!("keep_on_screen frame {step}"));
    }
    assert_eq!(rt_iso.retained_stats().splices, 2);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    let kept_y_after = el_rect_by_key(&rt_iso, "a-10")[1];
    assert!((kept_y_after - kept_y_before).abs() < 0.5, "kept a-10 y drifted: {kept_y_before} -> {kept_y_after}");

    // Splice 3: explicit `Tx::scroll_into_view` (Reveal) scrolls offscreen tail row into view.
    rt_iso.update_retained(|s, tx| {
        tx.scroll_into_view("a-23");
        s.anchor_region.invalidate();
    });
    rt_full.update(|_, tx| tx.scroll_into_view("a-23"));
    for step in 0..45 {
        rt_iso.frame(DT);
        rt_full.frame(DT);
        assert_full_parity(&rt_iso, &rt_full, &format!("reveal frame {step}"));
    }
    assert_eq!(rt_iso.retained_stats().splices, 3);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    assert_eq!(views_iso.load(Ordering::Relaxed), views_before);
    let rev = el_rect_by_key(&rt_iso, "a-23");
    assert!(rev[1] >= -0.5 && rev[1] + rev[3] <= 200.5, "revealed a-23 must be inside viewport: {rev:?}");
}

struct StubItems(Cell<u64>);

impl VirtualItems for StubItems {
    fn version(&self) -> u64 { self.0.get() }
    fn keys(&self) -> Vec<String> { vec!["i0".to_owned(), "i1".to_owned()] }
    fn build(&self, key: &str) -> El { el().size(40.0, 20.0).child(text(key.to_owned())) }
}

// 6. Fail-closed negative guards: host `.scroll()`, host `.sticky_top()`, `Position::Static` host
//    with absolute child, unscrolled auto-height bounds escape, exterior-scrollport `virtual_rows`,
//    and `bind_path`-injected virtual lists.
#[test]
fn fail_closed_negative_guards_for_host_scroll_sticky_static_auto_height_and_virtuals() {
    for host_sticky in [false, true] {
        struct HostGuardState { tick: u32, host_sticky: bool, region: RetainedRegion }
        fn host_view(s: &HostGuardState, _: &mut Cx<HostGuardState>) -> El {
            let mut host = s.region.view("host", |s: &HostGuardState, _| {
                el().key("inner").size(180.0, 260.0).child(text(format!("t={}", s.tick)))
            }).size(200.0, 120.0);
            host = if s.host_sticky { host.sticky_top(0.0) } else { host.scroll(ScrollSpec::default()) };
            col().key("outer").size(240.0, 160.0).scroll(ScrollSpec::default()).child(host).child(el().w_full().h(300.0))
        }
        let mut rt = Runtime::new(
            HostGuardState { tick: 0, host_sticky, region: RetainedRegion::new() },
            host_view, (240.0, 160.0), Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update_retained(|s, tx| { s.tick = 1; tx.instant(); s.region.invalidate(); });
        rt.frame(DT);
        assert_eq!(rt.retained_stats().splices, 0, "host_sticky={host_sticky} must not splice");
        assert_eq!(rt.retained_stats().fallbacks, 1);
        assert_eq!(rt.retained_stats().last_fallback, Some(RetainedFallbackReason::UnsupportedSubtree));
    }

    {
        struct StaticState { x: f32, region: RetainedRegion }
        fn static_view(s: &StaticState, _: &mut Cx<StaticState>) -> El {
            let mut host = s.region.view("static-host", |s: &StaticState, _| {
                el().key("abs").absolute(s.x, 12.0).size(40.0, 20.0).fill(BG)
            }).size(180.0, 80.0);
            let mut st = Style::from(&host.style);
            st.position = Position::Static;
            host.style = CompactStyle::from(st);
            let mut root = col().size(400.0, 300.0).padding(30.0).child(host);
            for i in 0..40usize {
                root = root.child(el().key(format!("pad-{i}")).size(100.0, 4.0));
            }
            root
        }
        let make_static = || {
            let mut rt = Runtime::new(
                StaticState { x: 10.0, region: RetainedRegion::new() },
                static_view, (400.0, 300.0), Env::new(true, 1.0),
            );
            rt.set_paint_keep_strict(true);
            rt.frame(0.0);
            rt
        };
        let (mut rt_iso, mut rt_full) = (make_static(), make_static());
        rt_iso.update_retained(|s, tx| { s.x = 24.0; tx.instant(); s.region.invalidate(); });
        rt_full.update(|s, tx| { s.x = 24.0; tx.instant(); });
        rt_iso.frame(DT);
        rt_full.frame(DT);
        assert_eq!(rt_iso.stats.layout_nodes, rt_iso.core().tree.nodes.len(), "Position::Static host must bypass subtree solve");
        assert_full_parity(&rt_iso, &rt_full, "static host abs child");
    }

    // Unscrolled auto-height RetainedRegion inside a column: growing child height (30 -> 90)
    // shifts sibling scroll viewport and forces LayoutBoundsChanged without mutating ScrollState.
    {
        struct AutoState { tall: bool, region: RetainedRegion }
        fn auto_view(s: &AutoState, _: &mut Cx<AutoState>) -> El {
            let auto_host = s.region.view("auto", |s: &AutoState, _| {
                el().key("inner").size(200.0, if s.tall { 90.0 } else { 30.0 }).fill(BG)
            }).w(200.0);
            let sib_scroll = col().key("sib-vp").size(200.0, 120.0).scroll(ScrollSpec::default())
                .children((0..20usize).map(|i| el().key(format!("sr-{i}")).w_full().h(24.0)));
            col().size(240.0, 260.0).child(auto_host).child(sib_scroll)
        }
        let mut rt = Runtime::new(AutoState { tall: false, region: RetainedRegion::new() }, auto_view, (240.0, 260.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(el_rect_by_key(&rt, "sib-vp")[1], 30.0);
        rt.update(|_, tx| tx.scroll_to_instant("sib-vp", 0.0, 150.0));
        rt.frame(DT);
        let offset_before = scroll_state_by_key(&rt, "sib-vp").offset;
        rt.update_retained(|s, tx| { s.tall = true; tx.instant(); s.region.invalidate(); });
        rt.frame(DT);
        assert_eq!(rt.retained_stats().splices, 0);
        assert_eq!(rt.retained_stats().fallbacks, 1);
        assert_eq!(rt.retained_stats().last_fallback, Some(RetainedFallbackReason::LayoutBoundsChanged));
        assert_eq!(el_rect_by_key(&rt, "sib-vp")[1], 90.0, "auto-height host must actually grow and shift sibling");
        assert_eq!(scroll_state_by_key(&rt, "sib-vp").offset.to_bits(), offset_before.to_bits());
    }

    // Unscrolled `virtual_rows` relying on an exterior scrollport and `bind_path`-injected
    // virtual lists still fail closed with UnsupportedSubtree.
    for mode in 0u8..3 {
        struct VirtState { mode: u8, active: bool, items: Rc<StubItems>, region: RetainedRegion }
        fn make_vrows() -> El {
            col().key("vlist").w_full().growth(GrowthSpec::default()).virtual_rows(
                40, 24.0,
                |_: &VirtState, i| Cow::Owned(format!("vr-{i}")),
                |_: &VirtState, i| el().w_full().h(24.0).child(text(format!("V{i}"))),
            )
        }
        fn virt_view(s: &VirtState, _: &mut Cx<VirtState>) -> El {
            let host = s.region.view("virt-host", |s: &VirtState, _| {
                match s.mode {
                    0 => make_vrows(),
                    1 => {
                        let inject = s.active;
                        col().key("bvp").w_full().h_full().scroll(ScrollSpec::default()).bind_path(move |_, patch| {
                            if inject { patch.child(make_vrows()); }
                        })
                    }
                    _ => {
                        let (inject, items) = (s.active, Rc::clone(&s.items));
                        col().key("bivp").w_full().h_full().bind_path(move |_, patch| {
                            if inject {
                                patch.child(el().key("bvitems").w_full().h_full().virtual_items(Rc::clone(&items) as Rc<dyn VirtualItems>));
                            }
                        })
                    }
                }
            }).size(240.0, 160.0);
            if s.mode == 0 {
                col().key("ext-vp").size(300.0, 200.0).scroll(ScrollSpec::default()).child(host)
            } else {
                col().size(300.0, 200.0).child(host)
            }
        }
        let mut rt = Runtime::new(
            VirtState { mode, active: false, items: Rc::new(StubItems(Cell::new(1))), region: RetainedRegion::new() },
            virt_view, (300.0, 200.0), Env::new(true, 1.0),
        );
        rt.frame(0.0);
        for _ in 0..12 {
            if !rt.frame(DT) {
                break;
            }
        }
        rt.update_retained(|s, tx| {
            s.active = true;
            tx.instant();
            s.region.invalidate();
        });
        rt.frame(DT);
        assert_eq!(rt.retained_stats().splices, 0, "mode={mode} must not splice");
        assert_eq!(rt.retained_stats().fallbacks, 1, "mode={mode} must record fallback");
        assert_eq!(
            rt.retained_stats().last_fallback,
            Some(RetainedFallbackReason::UnsupportedSubtree),
            "mode={mode} must fail closed with UnsupportedSubtree",
        );
    }
}