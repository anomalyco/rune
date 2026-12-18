//! Regression tests for unscrolled `f64` web accessibility mirror poses across fractional and
//! high device-pixel ratios (`#8153`): steady scroll settles, sticky headers, rebased virtual
//! rows, anchored overlays, `live_offset`, `offset` springs, scaling, and `PoseOnly` retained
//! scroll layers.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use rune_motion::{Spring, Vec2};
use rune_json::Value;

use super::patch::PatchState;
use super::{A11yItem, A11yMirror, round1};
use crate::el::GrowthSpec;
use crate::el::virtual_list::VIRTUAL_REBASE_THRESHOLD;
use crate::present::{PopulatedRange, PropertyUpdate, RetainedLayerId, RetainedLayerSpec, ScrollConfig};
use crate::{
    Color, Cx, El, Env, GesturePhase, Live, Runtime, ScrollSpec, TextStyle, WheelEvent, col, el,
    memo, row, text,
};

#[derive(Clone, Debug, Default, PartialEq)]
struct MirrorModel {
    nodes: BTreeMap<String, Value>,
    children: BTreeMap<String, Vec<String>>,
    dir: Option<String>,
}

impl MirrorModel {
    fn from_full(items: &[A11yItem], dir: &str) -> Self {
        let mut fresh = PatchState::default();
        let mut model = Self { dir: Some(dir.to_owned()), ..Self::default() };
        if let Some(patch) = fresh.diff(items) {
            let raw = rune_json::to_string(&patch).expect("serialize full patch");
            let round: Value = rune_json::parse_owned(&raw).expect("parse full patch");
            model.apply_patch(&round);
        }
        model
    }

    fn apply_patch(&mut self, patch: &Value) {
        assert_eq!(patch["p"], 1, "patch protocol marker");
        if let Some(d) = patch.get("dir").and_then(Value::as_str) {
            self.dir = Some(d.to_owned());
        }
        if let Some(removed) = patch.get("d").and_then(Value::as_array) {
            for k in removed {
                let key = k.as_str().expect("removed key");
                self.nodes.remove(key);
                self.children.remove(key);
                for list in self.children.values_mut() {
                    list.retain(|c| c != key);
                }
            }
        }
        if let Some(upserts) = patch.get("u").and_then(Value::as_array) {
            for item in upserts {
                self.nodes.insert(patch_item_key(item), item.clone());
            }
        }
        if let Some(orders) = patch.get("o").and_then(Value::as_object) {
            for (parent_key, kids_val) in orders {
                let kids: Vec<String> = kids_val
                    .as_array()
                    .expect("child array")
                    .iter()
                    .map(|v| v.as_str().expect("child key").to_owned())
                    .collect();
                for kid in &kids {
                    for (other_parent, list) in &mut self.children {
                        if other_parent != parent_key {
                            list.retain(|c| c != kid);
                        }
                    }
                }
                self.children.insert(parent_key.clone(), kids);
            }
        }
        self.children.retain(|_, list| !list.is_empty());
    }

    fn assert_canonical_eq(&self, other: &Self, label: &str) {
        assert_eq!(self.dir, other.dir, "{label}: dir mismatch");
        assert_eq!(self.children, other.children, "{label}: children mismatch");
        assert_eq!(self.nodes.len(), other.nodes.len(), "{label}: node count mismatch");
        let mut parent_of: BTreeMap<&str, &str> = BTreeMap::new();
        for (pk, kids) in &self.children {
            for k in kids { parent_of.insert(k.as_str(), pk.as_str()); }
        }
        for (key, a_val) in &self.nodes {
            let b_val = other.nodes.get(key).unwrap_or_else(|| panic!("{label}: missing {key}"));
            let p_key = parent_of.get(key.as_str()).copied();
            let sc_of = |nodes: &BTreeMap<String, Value>| {
                p_key.and_then(|pk| nodes.get(pk)).and_then(|v| v.get("sc")).and_then(Value::as_array)
                    .map(|a| [a[0].as_f64().unwrap(), a[1].as_f64().unwrap()])
            };
            let (a_sc, b_sc) = (sc_of(&self.nodes), sc_of(&other.nodes));
            let strip = |item: &Value, psc: Option<[f64; 2]>| {
                let mut c = item.clone();
                let has_sc = c.get("sc").is_some();
                if let Some(sv) = c.get_mut("sc") { *sv = rune_json::json!([0.0, 0.0]); }
                let mut xy = [0.0, 0.0];
                if let Some(arr) = c.get_mut("r").and_then(Value::as_array_mut) {
                    xy = [arr[0].as_f64().unwrap() - psc.map_or(0.0, |s| s[0]), arr[1].as_f64().unwrap() - psc.map_or(0.0, |s| s[1])];
                    arr[0] = rune_json::json!(0.0);
                    arr[1] = rune_json::json!(0.0);
                }
                (c, xy, has_sc)
            };
            let ((an, axy, asc), (bn, bxy, bsc)) = (strip(a_val, a_sc), strip(b_val, b_sc));
            assert_eq!(asc, bsc, "{label}: sc presence mismatch on {key}");
            assert_eq!(an, bn, "{label}: node mismatch on {key}");
            let tol = if a_sc.is_some() { 1e-3 } else { 0.0 };
            assert!((axy[0] - bxy[0]).abs() <= tol && (axy[1] - bxy[1]).abs() <= tol, "{label}: pos mismatch on {key}: {axy:?} vs {bxy:?}");
        }
    }
}

fn patch_item_key(item: &Value) -> String {
    let kind = item["k"].as_str().unwrap();
    let path = item["p"].as_str().unwrap();
    let tag = match kind {
        "group" | "textbox" => item.get("g").and_then(Value::as_str).unwrap_or("div").to_owned(),
        "heading" => format!("h{}", item.get("l").and_then(Value::as_u64).unwrap_or(2)),
        "button" => "button".to_owned(),
        "link" => "a".to_owned(),
        "image" | "progressbar" | "scroll_x" => "div".to_owned(),
        _ => "p".to_owned(),
    };
    match item.get("ca").and_then(Value::as_str) {
        Some(ca) => format!("{tag}:{path}\x1f{ca}"),
        None => format!("{tag}:{path}"),
    }
}

fn materialized(mirror: &A11yMirror) -> Vec<A11yItem> {
    mirror
        .tree_cache
        .items()
        .iter()
        .map(|ci| {
            let mut it = (*ci.item).clone();
            it.parent = ci.parent;
            it
        })
        .collect()
}

fn sync_and_check<S: 'static>(
    rt: &Runtime<S>,
    mirror: &mut A11yMirror,
    model: &mut MirrorModel,
    label: &str,
) -> Option<Value> {
    let patch = rt
        .core()
        .web_a11y_patch(mirror)
        .map(|raw| rune_json::parse_owned(raw).expect("valid patch json"));
    if let Some(p) = &patch {
        model.apply_patch(p);
    }
    let full = rt.web_a11y_items();
    assert_eq!(materialized(mirror), full, "{label}: cached items diverge from full walk");
    model.assert_canonical_eq(&MirrorModel::from_full(&full, rt.core().web_a11y_root_dir()), label);
    patch
}

fn settle<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) {
    let _ = rt.frame(0.0);
    for _ in 0..max_frames {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn find_item<'a>(items: &'a [A11yItem], suffix: &str) -> &'a A11yItem {
    items
        .iter()
        .find(|it| it.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing mirror item ending with {suffix:?}"))
}

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

#[test]
fn dpr_1_5_2_and_3_chat_flings_emit_only_scroller_sc_and_reuse_all_rows() {
    let _labels = crate::labels::test_lock();
    struct State {
        zoom: f32,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.zoom(s.zoom);
        let style = TextStyle::new(14.0, 400.0);
        let mut list = col().key("list").w_full();
        for i in 0..100usize {
            let h = if i % 2 == 0 { 36.25 } else { 36.75 };
            list = list.child(memo(format!("r-{i}"), 0u64, move || {
                text(format!("Message {i}")).font(style).w_full().h(h)
            }));
        }
        col().key("root").w_full().h_full().child(
            col()
                .key("pane")
                .w_full()
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    const DELTAS: [f32; 4] = [37.13, 37.37, 37.67, 37.89];
    for scale in [1.0_f32, 1.5, 2.0, 3.0] {
        for zoom in [1.0_f32, 1.25] {
            let mut rt = Runtime::new(State { zoom }, view, (400.0, 300.0), Env::new(false, scale));
            rt.set_wheel_glide(false);
            settle(&mut rt, 8);

            let mut mirror = A11yMirror::default();
            let mut model = MirrorModel::default();
            assert!(
                sync_and_check(&rt, &mut mirror, &mut model, &format!("init s={scale} z={zoom}"))
                    .is_some()
            );

            for step in 1..=30usize {
                let c0 = rt.core().commit.commits;
                let dy = DELTAS[step % DELTAS.len()];
                rt.wheel_event(WheelEvent::new(0.0, -dy).at(100.0, 100.0).precise(true));
                for _ in 0..60 {
                    let _ = rt.frame(1.0 / 60.0);
                    if !rt.core().web_a11y_scroll_active() {
                        break;
                    }
                }
                let label = format!("s={scale} z={zoom} step={step}");
                assert_eq!(rt.core().commit.commits, c0, "{label}: scroll must not commit");
                let patch = sync_and_check(&rt, &mut mirror, &mut model, &label)
                    .unwrap_or_else(|| panic!("{label}: expected scroller scroll patch"));
                let u = patch["u"].as_array().expect("upserts array");
                assert_eq!(u.len(), 1, "{label}: expected only scroller upsert, got {u:?}");
                assert!(
                    u[0]["p"].as_str().is_some_and(|p| p.ends_with("/pane")),
                    "{label}: expected pane upsert, got {u:?}"
                );
                assert!(u[0].get("sc").is_some(), "{label}: expected sc on pane upsert, got {u:?}");
                let ws = mirror.tree_cache.last_stats();
                let ps = mirror.patch.last_stats();
                assert_eq!(
                    (ws.same_topology, ws.items_rebuilt, ps.tier, ps.sent_compared, ps.orders_rebuilt),
                    (true, 1, 2, 1, 0),
                    "{label}: unexpected stats ws={ws:?} ps={ps:?}",
                );
            }
        }
    }
}

#[test]
fn dpr_3_virtual_rows_and_sticky_header_scroll_preserve_cache_and_screen_bounds() {
    let _labels = crate::labels::test_lock();
    // 1. Sticky header at @3x: unstuck scroll emits only the scroller (1); stuck scroll emits
    //    only the scroller + sticky header (2) and keeps the header pinned at viewport top.
    fn view_sticky(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col()
            .key("list")
            .w_full()
            .child(el().key("intro").w_full().h(60.0))
            .child(
                row()
                    .key("hdr")
                    .w_full()
                    .h(30.0)
                    .sticky_top(0.0)
                    .child(text("Section A").key("hdr-text").h(30.0)),
            );
        for i in 0..200usize {
            let h = if i % 2 == 0 { 40.25 } else { 40.75 };
            list = list.child(text(format!("Row {i}")).key(format!("r{i}")).w_full().h(h));
        }
        col().w_full().h_full().child(
            col()
                .key("pane")
                .w_full()
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let mut srt = Runtime::new((), view_sticky, (400.0, 200.0), Env::new(false, 3.0));
    settle(&mut srt, 4);
    let mut sm = A11yMirror::default();
    let mut smod = MirrorModel::default();
    assert!(sync_and_check(&srt, &mut sm, &mut smod, "sticky-init").is_some());

    srt.update(|_, tx| tx.scroll_to_instant("pane", 0.0, 20.333));
    let _ = srt.frame(0.0);
    let unstuck = sync_and_check(&srt, &mut sm, &mut smod, "sticky-unstuck").expect("unstuck patch");
    assert_eq!(unstuck["u"].as_array().map(<[Value]>::len), Some(1));
    let items_unstuck = srt.web_a11y_items();
    assert_eq!(find_item(&items_unstuck, "/hdr-text").rect[1], 60.0);

    srt.update(|_, tx| tx.scroll_to_instant("pane", 0.0, 160.333));
    let _ = srt.frame(0.0);
    let stuck = sync_and_check(&srt, &mut sm, &mut smod, "sticky-stuck").expect("stuck patch");
    assert_eq!(stuck["u"].as_array().map(<[Value]>::len), Some(2));
    let items_stuck = srt.web_a11y_items();
    let pane_sc = find_item(&items_stuck, "/pane").scroll.expect("pane scroll")[1];
    let hdr_y = find_item(&items_stuck, "/hdr-text").rect[1];
    assert!(
        (hdr_y - pane_sc).abs() <= 0.2,
        "stuck header must sit at viewport top (hdr_y={hdr_y}, pane_sc={pane_sc})"
    );

    // 2. Growth-row virtual_rows past VIRTUAL_REBASE_THRESHOLD at @3x: staying rows (including
    //    grandchildren carrying virtual_child_sub_err) emit 0 upserts across fractional scrolls.
    const ROW_H: f32 = 64.0;
    const ROWS: usize = 4_000;
    const START_Y: f64 = 156_000.0;
    assert!(START_Y > VIRTUAL_REBASE_THRESHOLD);

    fn view_virtual(_: &(), _: &mut Cx<()>) -> El {
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                ROWS,
                ROW_H,
                |_: &(), i| Cow::Owned(format!("m{i}")),
                |_: &(), i| {
                    row()
                        .w_full()
                        .h(ROW_H)
                        .child(text(format!("Message {i}")).key("lbl").h(20.0))
                },
            );
        col().w_full().h_full().child(
            col()
                .key("pane")
                .w_full()
                .h(320.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(rows),
        )
    }

    let mut vrt = Runtime::new((), view_virtual, (400.0, 320.0), Env::new(true, 3.0));
    vrt.set_wheel_glide(false);
    settle(&mut vrt, 8);
    vrt.update(|_, tx| tx.scroll_to_instant_f64("pane", 0.0, START_Y));
    for _ in 0..16 {
        let _ = vrt.frame(1.0 / 60.0);
    }
    let rows_idx = node_idx(&vrt, "rows");
    assert!(
        vrt.core().virtual_growth_origin(rows_idx) > 0.0,
        "virtual list at {START_Y} must be rebased with non-zero scene_origin"
    );

    let mut vm = A11yMirror::default();
    let mut vmod = MirrorModel::default();
    assert!(sync_and_check(&vrt, &mut vm, &mut vmod, "virt-init").is_some());

    for (k, delta) in [19.3333_f64, 140.6667_f64].into_iter().enumerate() {
        let before: BTreeSet<String> = vrt
            .web_a11y_items()
            .into_iter()
            .filter(|it| it.kind == "text")
            .map(|it| it.path)
            .collect();
        vrt.update(|_, tx| tx.scroll_to_instant_f64("pane", 0.0, START_Y + delta));
        for _ in 0..16 {
            let _ = vrt.frame(1.0 / 60.0);
        }
        let patch = sync_and_check(&vrt, &mut vm, &mut vmod, &format!("virt-step-{k}"))
            .expect("virtual scroll patch");
        let after_items = vrt.web_a11y_items();
        let after: BTreeSet<String> = after_items
            .iter()
            .filter(|it| it.kind == "text")
            .map(|it| it.path.clone())
            .collect();
        let staying: BTreeSet<&str> = before.intersection(&after).map(String::as_str).collect();
        assert!(!staying.is_empty(), "step {k}: expected overlapping staying rows");
        if let Some(upserts) = patch.get("u").and_then(Value::as_array) {
            for up in upserts {
                let path = up["p"].as_str().unwrap_or("");
                assert!(
                    !staying.contains(path),
                    "step {k}: staying virtual row {path:?} must not upsert: {up}"
                );
            }
        }
    }
}

#[test]
fn dpr_3_anchored_overlay_live_offset_offset_spring_and_scale_stay_exact() {
    let _labels = crate::labels::test_lock();
    struct State {
        live_off: Live<[f32; 2]>,
        live_sc: Live<f32>,
        spring_off: [f32; 2],
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().key("root")
            .size(400.0, 300.0)
            .child(
                col()
                    .key("pane")
                    .absolute(0.0, 0.0)
                    .size(300.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(120.0))
                    .child(text("Anchor").key("anchor-row").size(120.0, 24.0))
                    .child(
                        el().key("inner-pop")
                            .above("anchor-row", 6.0)
                            .size(100.0, 28.0)
                            .child(text("Inner").key("inner-pop-lbl").size(100.0, 20.0)),
                    )
                    .child(el().w_full().h(400.0)),
            )
            .child(
                el().key("root-pop")
                    .above("anchor-row", 6.0)
                    .size(100.0, 28.0)
                    .child(text("Root").key("root-pop-lbl").size(100.0, 20.0)),
            )
            .child(
                el().key("missing-pop")
                    .above("no-such-anchor", 6.0)
                    .size(100.0, 28.0)
                    .child(text("Hidden").key("missing-pop-lbl").size(100.0, 20.0)),
            )
            .child(
                el().key("live-box")
                    .absolute(10.0, 210.0)
                    .size(80.0, 24.0)
                    .live_offset(&s.live_off)
                    .child(text("Live").key("live-lbl").size(80.0, 24.0)),
            )
            .child(
                el().key("spring-box")
                    .absolute(120.0, 210.0)
                    .size(80.0, 24.0)
                    .offset(s.spring_off[0], s.spring_off[1])
                    .offset_motion(Spring::new(0.25, 0.0))
                    .child(text("Spring").key("spring-lbl").size(80.0, 24.0)),
            )
            .child(
                el().key("scale-outer")
                    .absolute(240.0, 210.0)
                    .size(100.0, 40.0)
                    .origin(0.0, 0.0)
                    .scale(0.5)
                    .child(
                        el().key("scale-inner")
                            .absolute(10.0, 10.0)
                            .size(80.0, 20.0)
                            .origin(0.0, 0.0)
                            .live_scale(&s.live_sc)
                            .child(text("Scaled").key("scaled-lbl").size(80.0, 20.0)),
                    ),
            )
    }

    let mut rt = Runtime::new(
        State {
            live_off: Live::new([0.0, 0.0]),
            live_sc: Live::new(1.0),
            spring_off: [0.0, 0.0],
        },
        view,
        (400.0, 300.0),
        Env::new(true, 3.0),
    );
    settle(&mut rt, 8);

    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "scene-init").is_some());

    let init = rt.web_a11y_items();
    assert!(
        !init.iter().any(|it| it.path.ends_with("/missing-pop-lbl")),
        "unresolved anchored overlay must stay suppressed"
    );
    let root_pop0 = find_item(&init, "/root-pop-lbl").rect[1];
    assert_eq!(find_item(&init, "/live-lbl").rect, [10.0, 210.0, 80.0, 24.0]);
    assert_eq!(find_item(&init, "/spring-lbl").rect, [120.0, 210.0, 80.0, 24.0]);
    // Outer scale 0.5 about (240, 210); inner sits at (250, 220) -> (245, 215), size 40x10.
    assert_eq!(find_item(&init, "/scaled-lbl").rect, [245.0, 215.0, 40.0, 10.0]);

    // Scroll pane by 30.333 pt: root and inner anchored popovers both follow anchor-row.
    rt.update(|_, tx| tx.scroll_to_instant("pane", 0.0, 30.333));
    let _ = rt.frame(0.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "scene-scroll").is_some());
    let scrolled = rt.web_a11y_items();
    let pane_sc = find_item(&scrolled, "/pane").scroll.expect("pane scroll")[1];
    let root_pop1 = find_item(&scrolled, "/root-pop-lbl").rect[1];
    let inner_pop1 = find_item(&scrolled, "/inner-pop-lbl").rect[1];
    assert!((root_pop1 - (root_pop0 - pane_sc)).abs() <= 0.3, "root pop: {root_pop0} -> {root_pop1} (sc={pane_sc})");
    assert!((inner_pop1 - pane_sc - root_pop1).abs() <= 0.3, "inner pop screen y mismatch: inner={inner_pop1} sc={pane_sc} root={root_pop1}");

    // Zero-commit live_offset update.
    let c_live = rt.core().commit.commits;
    rt.state.live_off.set([12.5, -6.5]);
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.commits, c_live);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "scene-live-offset").is_some());
    assert_eq!(find_item(&rt.web_a11y_items(), "/live-lbl").rect, [22.5, 203.5, 80.0, 24.0]);

    // Zero-commit live_scale 2.0 (composed scale 0.5 * 2.0 = 1.0 with anchor != anchor_to).
    let c_sc = rt.core().commit.commits;
    rt.state.live_sc.set(2.0);
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.commits, c_sc);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "scene-live-scale").is_some());
    assert_eq!(find_item(&rt.web_a11y_items(), "/scaled-lbl").rect, [245.0, 215.0, 80.0, 20.0]);

    // Offset spring: mid-flight and settled bounds match drawn_box and final target.
    rt.update(|s, _| s.spring_off = [40.0, -20.0]);
    let _ = rt.frame(0.0);
    for _ in 0..8 {
        let _ = rt.frame(1.0 / 60.0);
    }
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "scene-spring-mid");
    let mid_r = find_item(&rt.web_a11y_items(), "/spring-lbl").rect;
    let mid_drawn = rt.core().drawn_box(node_idx(&rt, "spring-lbl"));
    assert!((mid_r[0] - mid_drawn[0]).abs() <= 0.35 && (mid_r[1] - mid_drawn[1]).abs() <= 0.35);
    assert!(mid_r[0] > 121.0 && mid_r[1] < 209.0, "spring mid-flight rect: {mid_r:?}");

    for _ in 0..240 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "scene-spring-rest");
    assert_eq!(find_item(&rt.web_a11y_items(), "/spring-lbl").rect, [160.0, 190.0, 80.0, 24.0]);

    // PoseOnly retained-scroll step at @3x updates only the scroller's `sc` with 0 row upserts.
    fn retained_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(42)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0),
        );
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let rows = (0..10usize).map(|i| {
            text(format!("Ret row {i}"))
                .key(format!("ret-r{i}"))
                .font(style)
                .color(Color::WHITE)
                .size(200.0, 48.25)
        });
        el().w_full().h_full().fill(Color::BLACK).child(
            col()
                .key("ret-scroll")
                .absolute(10.0, 10.0)
                .size(220.0, 140.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .retained_layer(spec)
                .children(rows),
        )
    }

    let mut pose_rt = Runtime::new((), retained_view, (240.0, 190.0), Env::new(true, 3.0));
    settle(&mut pose_rt, 16);
    let mut pose_mirror = A11yMirror::default();
    let mut pose_model = MirrorModel::default();
    assert!(sync_and_check(&pose_rt, &mut pose_mirror, &mut pose_model, "pose-init").is_some());

    let _ = pose_rt.present_arm_pose_headless([720, 570]).expect("arm retained pose layer");
    let pose_commits = pose_rt.core().commit.commits;
    let pose_builds = pose_rt.core().tree.build_gen;
    pose_rt.wheel_event(
        WheelEvent::new(0.0, -32.33)
            .at(100.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    let _ = pose_rt.present_step_pose_headless([720, 570]).expect("step retained PoseOnly scroll");
    assert_eq!(pose_rt.core().commit.commits, pose_commits, "PoseOnly must not commit");
    assert_eq!(pose_rt.core().tree.build_gen, pose_builds, "PoseOnly must not rebuild paint");

    let snapped_y = pose_rt
        .present_latest_frame()
        .and_then(|f| f.layer(RetainedLayerId(42)).map(|l| l.snapped_scroll_offset.y))
        .expect("retained layer sample");
    assert!(snapped_y > 20.0, "expected retained scroll to advance, got {snapped_y}");

    let pose_patch = sync_and_check(&pose_rt, &mut pose_mirror, &mut pose_model, "pose-step")
        .expect("PoseOnly scroll must emit mirror patch");
    let u = pose_patch["u"].as_array().expect("upserts array");
    assert_eq!(u.len(), 1, "PoseOnly scroll must upsert only ret-scroll, got {u:?}");
    assert!(u[0]["p"].as_str().is_some_and(|p| p.ends_with("/ret-scroll")));
    let got_sc = u[0]["sc"][1].as_f64().expect("numeric sc.y") as f32;
    assert_eq!(got_sc, round1(snapped_y));
    assert_eq!(pose_mirror.tree_cache.last_stats().items_rebuilt, 1);
    let ps = pose_mirror.patch.last_stats();
    assert_eq!((ps.tier, ps.sent_compared, ps.orders_rebuilt), (2, 1, 0));
}

#[test]
fn presenter_only_scroll_and_translation_mark_mirror_dirty_without_commit_or_scroll_state() {
    let _labels = crate::labels::test_lock();
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(71)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0),
        );
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let rows = (0..8usize).map(|i| {
            text(format!("Item {i}"))
                .key(format!("item-{i}"))
                .font(style)
                .color(Color::WHITE)
                .size(180.0, 40.0)
        });
        el().w_full().h_full().fill(Color::BLACK).child(
            col()
                .key("scroller")
                .absolute(20.0, 40.0)
                .size(200.0, 160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .retained_layer(spec)
                .children(rows),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 240.0), Env::new(true, 3.0));
    settle(&mut rt, 8);
    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "pres-init").is_some());
    assert!(!rt.core().web_a11y_needs_sync_for_test(&mirror));
    assert!(rt.core().web_a11y_patch(&mut mirror).is_none());

    let commits0 = rt.core().commit.commits;
    let builds0 = rt.core().tree.build_gen;
    let scroll_id = rt.core().tree.nodes[node_idx(&rt, "scroller")].id;
    let scroll_state = |r: &Runtime<()>| {
        let st = &r.core().scroll.scrolls[&scroll_id];
        (st.offset.to_bits(), st.drawn.y().to_bits())
    };
    let st0 = scroll_state(&rt);
    let init_items = rt.web_a11y_items();
    let scroller_r0 = find_item(&init_items, "/scroller").rect;
    let item0_r0 = find_item(&init_items, "/item-0").rect;

    // 1. Presenter-only scroll delta without a commit or ScrollState update.
    assert!(
        rt.present_send_property(PropertyUpdate::ScrollDelta {
            id: RetainedLayerId(71),
            delta: Vec2::new(0.0, 24.33),
        })
        .is_some()
    );
    assert_eq!(rt.core().commit.commits, commits0, "presenter scroll must not commit");
    assert_eq!(rt.core().tree.build_gen, builds0, "presenter scroll must not rebuild paint");
    assert_eq!(scroll_state(&rt), st0, "presenter scroll must not mutate ScrollState");
    let sd1 = rt.core().scroll_digest_for_test();
    assert!(rt.core().web_a11y_needs_sync_with(&mirror, sd1, 0, false));
    assert!(rt.core().web_a11y_needs_sync_for_test(&mirror));

    let p1 = sync_and_check(&rt, &mut mirror, &mut model, "pres-scroll")
        .expect("presenter-only scroll must emit mirror patch");
    let snapped_y = rt
        .present_latest_frame()
        .and_then(|f| f.layer(RetainedLayerId(71)).map(|l| l.snapped_scroll_offset.y))
        .expect("retained scroll sample");
    let u1 = p1["u"].as_array().expect("upserts array");
    assert_eq!(u1.len(), 1, "expected only scroller upsert, got {u1:?}");
    assert!(u1[0]["p"].as_str().is_some_and(|p| p.ends_with("/scroller")));
    assert_eq!(u1[0]["sc"][1].as_f64().expect("numeric sc.y") as f32, round1(snapped_y));
    assert!(!rt.core().web_a11y_needs_sync_for_test(&mirror));
    assert!(rt.core().web_a11y_patch(&mut mirror).is_none());

    // 2. Presenter-only translation without a commit or ScrollState update.
    assert!(
        rt.present_send_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(71),
            target: Vec2::new(15.0, 12.0),
            spring: None,
        })
        .is_some()
    );
    assert_eq!(rt.core().commit.commits, commits0, "presenter translation must not commit");
    assert_eq!(scroll_state(&rt), st0, "presenter translation must not mutate ScrollState");
    assert!(rt.core().web_a11y_needs_sync_for_test(&mirror));

    assert!(sync_and_check(&rt, &mut mirror, &mut model, "pres-translate").is_some());
    let moved_items = rt.web_a11y_items();
    assert_eq!(
        find_item(&moved_items, "/scroller").rect,
        [scroller_r0[0] + 15.0, scroller_r0[1] + 12.0, scroller_r0[2], scroller_r0[3]],
    );
    assert_eq!(
        find_item(&moved_items, "/item-0").rect,
        [item0_r0[0] + 15.0, item0_r0[1] + 12.0, item0_r0[2], item0_r0[3]],
    );
    assert!(!rt.core().web_a11y_needs_sync_for_test(&mirror));
    assert!(rt.core().web_a11y_patch(&mut mirror).is_none());
}

#[test]
fn retained_scroll_layer_without_el_scroll_applies_presenter_scroll_delta() {
    let _labels = crate::labels::test_lock();
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(72)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0),
        );
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let rows = (0..8usize).map(|i| {
            text(format!("Row {i}"))
                .key(format!("r-{i}"))
                .font(style)
                .color(Color::WHITE)
                .size(180.0, 40.0)
        });
        el().w_full().h_full().fill(Color::BLACK).child(
            col()
                .key("retained-list")
                .absolute(20.0, 30.0)
                .size(200.0, 160.0)
                .gap(4.0)
                .children(rows)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 240.0), Env::new(true, 3.0));
    settle(&mut rt, 8);
    assert!(rt.core().scroll.scrolls.is_empty(), "retained layer must have no El::scroll state");

    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "no-el-scroll-init").is_some());
    assert!(!rt.core().web_a11y_needs_sync_for_test(&mirror));

    let init = rt.web_a11y_items();
    let r0 = find_item(&init, "/r-0").rect;
    let r1 = find_item(&init, "/r-1").rect;

    for (step, delta_y) in [(1usize, 32.0_f32), (2, 10.33_f32)] {
        assert!(
            rt.present_send_property(PropertyUpdate::ScrollDelta {
                id: RetainedLayerId(72),
                delta: Vec2::new(0.0, delta_y),
            })
            .is_some()
        );
        assert!(rt.core().scroll.scrolls.is_empty());
        assert!(rt.core().web_a11y_needs_sync_for_test(&mirror));

        let label = format!("no-el-scroll-step-{step}");
        assert!(sync_and_check(&rt, &mut mirror, &mut model, &label).is_some());
        let snapped_y = rt
            .present_latest_frame()
            .and_then(|f| f.layer(RetainedLayerId(72)).map(|l| l.snapped_scroll_offset.y))
            .expect("retained scroll sample");
        assert!(snapped_y > 0.0, "{label}: expected positive snapped_scroll_offset, got {snapped_y}");

        let after = rt.web_a11y_items();
        let got0 = find_item(&after, "/r-0").rect;
        let got1 = find_item(&after, "/r-1").rect;
        let drawn0 = rt.core().drawn_box(node_idx(&rt, "r-0"));
        let drawn1 = rt.core().drawn_box(node_idx(&rt, "r-1"));
        assert!((got0[1] - round1(r0[1] - snapped_y)).abs() <= 0.1, "{label}: r-0 {got0:?} vs {}", r0[1] - snapped_y);
        assert!((got1[1] - round1(r1[1] - snapped_y)).abs() <= 0.1, "{label}: r-1 {got1:?} vs {}", r1[1] - snapped_y);
        assert!((got0[1] - drawn0[1]).abs() <= 0.2, "{label}: r-0 mirror {got0:?} vs drawn {drawn0:?}");
        assert!((got1[1] - drawn1[1]).abs() <= 0.2, "{label}: r-1 mirror {got1:?} vs drawn {drawn1:?}");
        model.assert_canonical_eq(&MirrorModel::from_full(&after, rt.core().web_a11y_root_dir()), &label);
        assert!(!rt.core().web_a11y_needs_sync_for_test(&mirror));
        assert!(rt.core().web_a11y_patch(&mut mirror).is_none());
    }
}
