//! Deterministic `O(dirty)` skip-walk and Stage 1 scroll-only unit tests for the web DOM
//! accessibility mirror walk cache (`#8315`).

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use std::borrow::Cow;
use std::collections::BTreeMap;

use rune_json::Value;

use super::super::super::patch::PatchState;
use super::super::super::{A11yItem, A11yMirror};
use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, memo, row, text};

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
                for list in self.children.values_mut() { list.retain(|c| c != key); }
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
                        if other_parent != parent_key { list.retain(|c| c != kid); }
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
    rt: &Runtime<S>, mirror: &mut A11yMirror, model: &mut MirrorModel, label: &str,
) -> Option<Value> {
    let patch = rt
        .core()
        .web_a11y_patch(mirror)
        .map(|raw| rune_json::parse_owned(raw).expect("valid patch json"));
    if let Some(p) = &patch { model.apply_patch(p); }
    let full = rt.web_a11y_items();
    assert_eq!(materialized(mirror), full, "{label}: cached items diverge from full walk");
    model.assert_canonical_eq(&MirrorModel::from_full(&full, rt.core().web_a11y_root_dir()), label);
    patch
}

#[test]
fn streaming_1000_block_chunked_and_flat_append_is_o_dirty() {
    let _labels = crate::labels::test_lock();
    // 1. Chunked 32x32 = 1,024 blocks: updating/appending inside the tail chunk skips all 31 prior chunks.
    struct ChunkState { tail_count: usize, tail_rev: u64, tail_text: String }
    fn view_chunked(s: &ChunkState, _: &mut Cx<ChunkState>) -> El {
        let mut root = col().key("chunks").w_full();
        for c in 0..31usize {
            root = root.child(memo(format!("c-{c}"), 0u64, move || {
                let mut g = col().w_full();
                for j in 0..32usize {
                    g = g.child(text(format!("Chunk {c} block {j}")).key(format!("b-{j}")).w_full().h(20.0));
                }
                g
            }));
        }
        let (tc, txt) = (s.tail_count, s.tail_text.clone());
        root = root.child(memo("c-31", s.tail_rev, move || {
            let mut g = col().w_full();
            for j in 0..tc {
                let label = if j + 1 == tc { format!("Tail {j}: {txt}") } else { format!("Tail {j}") };
                g = g.child(text(label).key(format!("b-{j}")).w_full().h(20.0));
            }
            g
        }));
        col().w_full().h_full().child(
            col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(root),
        )
    }

    let mut crt = Runtime::new(
        ChunkState { tail_count: 32, tail_rev: 0, tail_text: "v0".into() },
        view_chunked,
        (440.0, 600.0),
        Env::new(true, 1.0),
    );
    crt.frame(0.0);
    let (mut cm, mut cmod) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&crt, &mut cm, &mut cmod, "chunk-init").is_some());
    for step in 1..=3usize {
        crt.update(|s, _| {
            s.tail_count += 1;
            s.tail_rev = step as u64;
            s.tail_text = format!("v{step}");
        });
        crt.frame(1.0 / 60.0);
        assert!(sync_and_check(&crt, &mut cm, &mut cmod, &format!("chunk-{step}")).is_some());
        let ws = cm.tree_cache.last_stats();
        let ps = cm.patch.last_stats();
        assert_eq!(ws.items_cloned, 0, "chunk-{step}: reused items must not clone: {ws:?}");
        assert!(ws.probe_steps <= 48 && ws.nodes_visited < 48 && ws.pose_steps < 64 && ws.geom_hashes < 64, "chunk-{step}: {ws:?}");
        assert!(cm.last_refresh_scanned <= 48, "chunk-{step}: refresh scanned {}", cm.last_refresh_scanned);
        assert!(ws.items_rebuilt <= 64 && ps.sent_compared <= 64, "chunk-{step}: ws={ws:?} ps={ps:?}");
        assert!(ws.items_reused >= 992, "chunk-{step}: expected 31 chunks reused: {ws:?}");
    }

    // 2. Flat 1,000 sibling memos: appending 1 new block rebuilds only 1 item with 0 clones.
    struct FlatState { count: usize }
    fn view_flat(s: &FlatState, _: &mut Cx<FlatState>) -> El {
        let mut list = col().key("list").w_full();
        for i in 0..s.count {
            list = list.child(memo(format!("m-{i}"), 0u64, move || {
                text(format!("Flat {i}")).w_full().h(20.0)
            }));
        }
        col().w_full().h_full().child(
            col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }

    let mut frt = Runtime::new(FlatState { count: 1_000 }, view_flat, (440.0, 600.0), Env::new(true, 1.0));
    frt.frame(0.0);
    let (mut fm, mut fmod) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&frt, &mut fm, &mut fmod, "flat-init").is_some());
    for step in 1..=3usize {
        frt.update(|s, _| s.count += 1);
        frt.frame(1.0 / 60.0);
        assert!(sync_and_check(&frt, &mut fm, &mut fmod, &format!("flat-{step}")).is_some());
        let ws = fm.tree_cache.last_stats();
        let ps = fm.patch.last_stats();
        assert_eq!(ws.items_cloned, 0, "flat-{step}: {ws:?}");
        assert_eq!(ws.items_rebuilt, 1, "flat-{step}: {ws:?}");
        assert!(ws.probe_steps <= 48 && ws.nodes_visited < 16 && ws.pose_steps < 16 && ws.geom_hashes < 16, "flat-{step}: {ws:?}");
        assert!(fm.last_refresh_scanned <= 16, "flat-{step}: refresh scanned {}", fm.last_refresh_scanned);
        assert_eq!(ps.sent_compared, 1, "flat-{step}: {ps:?}");
        assert!(ws.items_reused >= 1_000, "flat-{step}: {ws:?}");
    }
}

#[test]
fn windowed_virtual_streaming_with_500_sibling_nodes_skips_siblings_and_clean_window_blocks() {
    let _labels = crate::labels::test_lock();
    struct State { count: usize, head_rev: u64 }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let sidebar = memo("sib-500", 0u64, || {
            let mut c = col().w(120.0);
            for i in 0..500usize {
                c = c.child(text(format!("Nav {i}")).key(format!("n-{i}")).w_full().h(18.0));
            }
            c
        });
        let rows = col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
            s.count,
            32.0,
            |_: &State, i| Cow::Owned(format!("b{i}")),
            |s: &State, i| {
                let rev = if i == 0 { s.head_rev } else { 0 };
                memo(format!("rb-{i}"), rev, move || {
                    text(format!("Block {i} r{rev}")).w_full().h(32.0)
                })
            },
        );
        let pane = col().key("pane").w(320.0).h_full().scroll(ScrollSpec { stick_bottom: false }).child(rows);
        row().w_full().h_full().child(sidebar).child(pane)
    }

    let mut rt = Runtime::new(State { count: 120, head_rev: 0 }, view, (440.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..4 { rt.frame(1.0 / 60.0); }
    let (mut mirror, mut model) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "win-init").is_some());

    for step in 1..=3usize {
        rt.update(|s, _| { s.count += 1; s.head_rev = step as u64; });
        rt.frame(1.0 / 60.0);
        assert!(sync_and_check(&rt, &mut mirror, &mut model, &format!("win-{step}")).is_some());
        let ws = mirror.tree_cache.last_stats();
        assert_eq!(ws.items_cloned, 0, "win-{step}: {ws:?}");
        assert!(ws.items_reused >= 505, "win-{step}: expected 500 siblings + staying window rows reused: {ws:?}");
        assert!(ws.nodes_visited < 80 && ws.pose_steps < 80 && ws.geom_hashes < 80, "win-{step}: {ws:?}");
    }
}

#[test]
fn scroll_only_1000_rows_plain_sticky_and_anchored_is_o_1_at_dpr_3() {
    let _labels = crate::labels::test_lock();
    let env = Env::new(true, 3.0);

    // 1. Plain 1,000-row scroll pane at @3x.
    fn view_plain(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().key("list").w_full();
        for i in 0..1_000usize {
            list = list.child(text(format!("Row {i}")).key(format!("r{i}")).w_full().h(36.25));
        }
        col().w_full().h_full().child(col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list))
    }
    let mut prt = Runtime::new((), view_plain, (360.0, 240.0), env);
    prt.frame(0.0);
    let (mut pm, mut pmod) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&prt, &mut pm, &mut pmod, "plain-init").is_some());
    prt.update_if(|_, tx| { tx.scroll_to_instant("pane", 0.0, 120.333); false });
    prt.frame(0.0);
    assert!(sync_and_check(&prt, &mut pm, &mut pmod, "plain-scroll").is_some());
    let ws = pm.tree_cache.last_stats();
    let ps = pm.patch.last_stats();
    assert_eq!((ws.same_topology, ws.items_rebuilt, ws.items_reused, ws.items_cloned), (true, 1, 1_000, 0));
    assert!(ws.pose_steps <= 4 && ws.geom_hashes == 0 && ws.nodes_visited == 0, "plain: {ws:?}");
    assert_eq!((ps.tier, ps.sent_compared, ps.orders_rebuilt), (2, 1, 0));

    // 2. Sticky header + 1,000 rows at @3x (unstuck and stuck).
    fn view_sticky(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().key("list").w_full()
            .child(el().key("intro").w_full().h(60.0))
            .child(row().key("hdr").w_full().h(30.0).sticky_top(0.0).child(text("Header").key("hdr-t").h(30.0)));
        for i in 0..1_000usize {
            list = list.child(text(format!("Row {i}")).key(format!("r{i}")).w_full().h(36.25));
        }
        col().w_full().h_full().child(col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list))
    }
    let mut srt = Runtime::new((), view_sticky, (360.0, 240.0), Env::new(true, 3.0));
    srt.frame(0.0);
    let (mut sm, mut smod) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&srt, &mut sm, &mut smod, "sticky-init").is_some());
    srt.update_if(|_, tx| { tx.scroll_to_instant("pane", 0.0, 20.333); false });
    srt.frame(0.0);
    assert!(sync_and_check(&srt, &mut sm, &mut smod, "sticky-unstuck").is_some());
    let ws = sm.tree_cache.last_stats();
    assert_eq!((ws.same_topology, ws.items_rebuilt, ws.items_cloned), (true, 1, 0));
    assert!(ws.pose_steps <= 8 && ws.geom_hashes == 0, "sticky-unstuck: {ws:?}");
    srt.update_if(|_, tx| { tx.scroll_to_instant("pane", 0.0, 180.333); false });
    srt.frame(0.0);
    assert!(sync_and_check(&srt, &mut sm, &mut smod, "sticky-stuck").is_some());
    let ws = sm.tree_cache.last_stats();
    let ps = sm.patch.last_stats();
    assert_eq!((ws.same_topology, ws.items_rebuilt, ws.items_cloned), (true, 2, 0));
    assert!(ws.pose_steps <= 12 && ws.geom_hashes == 0, "sticky-stuck: {ws:?}");
    assert_eq!((ps.tier, ps.sent_compared, ps.orders_rebuilt), (2, 2, 0));

    // 3. Anchored overlay + 1,000 rows at @3x.
    fn view_anchored(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().key("list").w_full()
            .child(el().w_full().h(100.0))
            .child(text("Anchor").key("anchor-row").size(120.0, 24.0));
        for i in 0..1_000usize {
            list = list.child(text(format!("Row {i}")).key(format!("r{i}")).w_full().h(36.25));
        }
        el().w_full().h_full()
            .child(col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list))
            .child(el().key("pop").above("anchor-row", 6.0).size(100.0, 28.0).child(text("Tip").key("tip").size(100.0, 20.0)))
    }
    let mut art = Runtime::new((), view_anchored, (360.0, 240.0), Env::new(true, 3.0));
    art.frame(0.0);
    let (mut am, mut amod) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&art, &mut am, &mut amod, "anch-init").is_some());
    art.update_if(|_, tx| { tx.scroll_to_instant("pane", 0.0, 30.333); false });
    art.frame(0.0);
    assert!(sync_and_check(&art, &mut am, &mut amod, "anch-scroll").is_some());
    let ws = am.tree_cache.last_stats();
    let ps = am.patch.last_stats();
    assert_eq!((ws.same_topology, ws.items_cloned), (true, 0));
    assert!(ws.items_rebuilt <= 4 && ws.pose_steps <= 16 && ws.geom_hashes == 0, "anch: {ws:?}");
    assert_eq!((ps.tier, ps.orders_rebuilt), (2, 0));
}

#[test]
fn removing_preceding_siblings_remaps_reused_parent_up_without_underflow() {
    let _labels = crate::labels::test_lock();
    // 1. Mount 5 memo siblings, remove first, sync, then modify last and sync again.
    struct SmallState { drop_first: bool, tail_rev: u64 }
    fn view_small(s: &SmallState, _: &mut Cx<SmallState>) -> El {
        let mut list = col().key("list").w_full();
        let start = usize::from(s.drop_first);
        for i in start..4usize {
            list = list.child(memo(format!("s-{i}"), 0u64, move || {
                text(format!("Sib {i}")).w_full().h(20.0)
            }));
        }
        let rev = s.tail_rev;
        list = list.child(memo("s-4", rev, move || text(format!("Tail v{rev}")).w_full().h(20.0)));
        col().w_full().h_full().child(list)
    }
    let mut srt = Runtime::new(SmallState { drop_first: false, tail_rev: 0 }, view_small, (320.0, 240.0), Env::new(true, 1.0));
    srt.frame(0.0);
    let (mut sm, mut smod) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&srt, &mut sm, &mut smod, "small-init").is_some());
    srt.update(|s, _| s.drop_first = true);
    srt.frame(1.0 / 60.0);
    assert!(sync_and_check(&srt, &mut sm, &mut smod, "small-drop-first").is_some());
    srt.update(|s, _| s.tail_rev = 1);
    srt.frame(1.0 / 60.0);
    assert!(sync_and_check(&srt, &mut sm, &mut smod, "small-edit-last").is_some());

    // 2. Remove 10 preceding siblings before a deep subtree and sync twice.
    struct DeepState { prefix: usize, tail_rev: u64 }
    fn view_deep(s: &DeepState, _: &mut Cx<DeepState>) -> El {
        let mut list = col().key("list").w_full();
        for i in (10 - s.prefix)..10usize {
            list = list.child(memo(format!("p-{i}"), 0u64, move || {
                text(format!("Pre {i}")).w_full().h(16.0)
            }));
        }
        list = list.child(memo("deep", 0u64, || {
            col().key("d0").child(col().key("d1").child(col().key("d2").child(
                col().key("d3").child(text("Deep leaf").key("leaf").w_full().h(20.0)),
            )))
        }));
        let rev = s.tail_rev;
        list = list.child(memo("after", rev, move || text(format!("After v{rev}")).w_full().h(20.0)));
        col().w_full().h_full().child(list)
    }
    let mut drt = Runtime::new(DeepState { prefix: 10, tail_rev: 0 }, view_deep, (320.0, 400.0), Env::new(true, 1.0));
    drt.frame(0.0);
    let (mut dm, mut dmod) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&drt, &mut dm, &mut dmod, "deep-init").is_some());
    drt.update(|s, _| s.prefix = 0);
    drt.frame(1.0 / 60.0);
    assert!(sync_and_check(&drt, &mut dm, &mut dmod, "deep-drop-10").is_some());
    drt.update(|s, _| s.tail_rev = 1);
    drt.frame(1.0 / 60.0);
    assert!(sync_and_check(&drt, &mut dm, &mut dmod, "deep-sync-2").is_some());
}

#[test]
fn sticky_header_scroll_updates_static_child_parent_relative_coords() {
    let _labels = crate::labels::test_lock();
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let hdr = row()
            .key("hdr")
            .role("region")
            .label("Hdr")
            .w_full()
            .h(30.0)
            .sticky_top(0.0)
            .child(text("Section A").key("hdr-text").h(30.0))
            .child(
                el().key("pin")
                    .above("row-anchor", 4.0)
                    .size(80.0, 20.0)
                    .child(text("Pinned").key("pin-text").size(80.0, 20.0)),
            );
        let mut list = col()
            .key("list")
            .w_full()
            .child(hdr)
            .child(el().w_full().h(170.0))
            .child(text("Anchor").key("row-anchor").size(120.0, 24.0));
        for i in 0..200usize {
            list = list.child(text(format!("Row {i}")).key(format!("r{i}")).w_full().h(36.0));
        }
        col().w_full().h_full().child(
            col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }

    let find_y = |model: &MirrorModel, suffix: &str| -> f64 {
        model.nodes.values()
            .find(|v| v["p"].as_str().is_some_and(|p| p.ends_with(suffix)))
            .unwrap_or_else(|| panic!("missing {suffix}"))["r"][1]
            .as_f64()
            .expect("numeric r[1]")
    };

    let mut rt = Runtime::new((), view, (360.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut mirror, mut model) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "sticky-child-init").is_some());
    let hdr_y0 = find_y(&model, "/hdr");
    let pin_y0 = find_y(&model, "/pin-text");

    rt.update_if(|_, tx| { tx.scroll_to_instant("pane", 0.0, 100.0); false });
    rt.frame(0.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "sticky-child-scroll").is_some());
    assert!(mirror.tree_cache.last_stats().same_topology);
    let hdr_y1 = find_y(&model, "/hdr");
    let pin_y1 = find_y(&model, "/pin-text");
    assert!((hdr_y1 - hdr_y0 - 100.0).abs() <= 0.5, "hdr should counter-shift: {hdr_y0} -> {hdr_y1}");
    assert!((pin_y1 - pin_y0 + 100.0).abs() <= 0.5, "static child parent-relative y must shift: {pin_y0} -> {pin_y1}");

    rt.update_if(|_, tx| { tx.scroll_to_instant("pane", 0.0, 0.0); false });
    rt.frame(0.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "sticky-child-return").is_some());
}

#[test]
fn sibling_run_skip_does_not_bypass_inline_join_across_unmirrored_spacer_after_lang_change() {
    let _labels = crate::labels::test_lock();
    struct State { lead_lang: &'static str, rev: u64 }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let lang = s.lead_lang;
        row()
            .key("line")
            .size(300.0, 32.0)
            .child(memo("lead", s.rev, move || text("Hello ").lang(lang)))
            .child(memo("spacer", 0u64, || el().size(0.0, 0.0)))
            .child(memo("tail", 0u64, || text("world").lang("fr")))
    }

    let mut rt = Runtime::new(State { lead_lang: "en", rev: 0 }, view, (320.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut mirror, mut model) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "lang-spacer-init").is_some());
    assert_eq!(rt.web_a11y_items().len(), 2, "en and fr tokens must stay separate");

    // Switching lead to "fr" lets tail join lead right across the unmirrored spacer memo.
    rt.update(|s, _| { s.lead_lang = "fr"; s.rev = 1; });
    rt.frame(1.0 / 60.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "lang-spacer-join").is_some());
    assert_eq!(rt.web_a11y_items().len(), 1, "matching fr tokens must join across unmirrored spacer");

    // Switching lead back to "en" splits them cleanly again.
    rt.update(|s, _| { s.lead_lang = "en"; s.rev = 2; });
    rt.frame(1.0 / 60.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "lang-spacer-split").is_some());
    assert_eq!(rt.web_a11y_items().len(), 2, "diverging en/fr tokens must split again");
}

#[test]
fn f_id_collides_flips_clean_memo_descendant_in_o_dirty_and_skips_steady_duplicates_and_scroll() {
    let _labels = crate::labels::test_lock();
    struct State {
        extra_panels: usize,
        extra_badge: bool,
        tail_rev: u64,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col().key("list").w_full();
        for c in 0..16usize {
            list = list.child(memo(format!("c-{c}"), 0u64, move || {
                let mut g = col().w_full();
                for j in 0..16usize {
                    g = g.child(text(format!("Steady {c}:{j}")).key(format!("steady-{j}")).w_full().h(20.0));
                }
                g
            }));
        }
        list = list.child(memo("target-wrap", 0u64, || {
            col().w_full()
                .child(col().key("panel").role("region").label("Clean Panel").w(160.0).h(24.0))
                .child(text("Ready").key("badge").role("status").w(160.0).h(20.0))
        }));
        let tail_rev = s.tail_rev;
        list = list.child(memo("tail", tail_rev, move || text(format!("Tail {tail_rev}")).w_full().h(20.0)));
        for k in 0..s.extra_panels {
            list = list.child(
                col().key(format!("ex-{k}"))
                    .child(col().key("panel").role("region").label(format!("Extra {k}")).w(160.0).h(24.0)),
            );
        }
        if s.extra_badge {
            list = list.child(col().key("ex-badge").child(text("Busy").key("badge").role("status").w(160.0).h(20.0)));
        }
        col().w_full().h_full().child(
            col().key("pane").w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }

    let mut rt = Runtime::new(
        State { extra_panels: 0, extra_badge: false, tail_rev: 0 },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut mirror, mut model) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "dup-init").is_some());

    let node_id = |rt: &Runtime<State>, suffix: &str| {
        rt.core().tree.walk_nodes().map(|(_, n)| n).find(|n| n.path.ends_with(suffix)).unwrap().id.0
    };
    let clean_panel_nid = node_id(&rt, "target-wrap/panel");
    let clean_badge_nid = node_id(&rt, "target-wrap/badge");
    let item_id = |mirror: &A11yMirror, suffix: &str| -> Option<String> {
        materialized(mirror).into_iter().find(|it| it.path.ends_with(suffix)).and_then(|it| it.id)
    };
    assert_eq!(item_id(&mirror, "target-wrap/panel").as_deref(), Some("panel"));
    assert_eq!(item_id(&mirror, "target-wrap/badge").as_deref(), Some("badge"));

    // 1 -> 2 flips the untouched memo descendant's id in O(dirty) without rebuilding the 16 steady chunks.
    // Land setup commits with `tx.instant()` so `list`'s height spring is not still running on the
    // bare `Runtime` (`motion_needs_cause == false`) during the Stage 1 scroll-only check below.
    rt.update(|s, tx| { s.extra_panels = 1; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "dup-1-to-2").is_some());
    let ws = mirror.tree_cache.last_stats();
    let expected_panel = format!("panel--p{clean_panel_nid}");
    assert_eq!(item_id(&mirror, "target-wrap/panel").as_deref(), Some(expected_panel.as_str()));
    assert_eq!(item_id(&mirror, "ex-0/panel").as_deref(), Some(format!("panel--p{}", node_id(&rt, "ex-0/panel")).as_str()));
    assert_eq!(ws.items_cloned, 0, "1->2: {ws:?}");
    assert!(ws.items_rebuilt <= 4 && ws.nodes_visited <= 16 && ws.items_reused >= 256, "1->2: {ws:?}");

    // 2 -> 3 keeps collision state steady: clean memo descendant stays skipped.
    rt.update(|s, tx| { s.extra_panels = 2; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "dup-2-to-3").is_some());
    let ws = mirror.tree_cache.last_stats();
    assert_eq!(ws.items_cloned, 0, "2->3: {ws:?}");
    assert!(ws.items_rebuilt <= 4 && ws.nodes_visited <= 16 && ws.items_reused >= 256, "2->3: {ws:?}");

    // Unrelated edit while duplicates are active skips all steady duplicate chunks and panels.
    rt.update(|s, tx| { s.tail_rev = 1; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "dup-tail").is_some());
    let ws = mirror.tree_cache.last_stats();
    assert_eq!(ws.items_cloned, 0, "tail: {ws:?}");
    assert!(ws.items_rebuilt <= 2 && ws.nodes_visited <= 16 && ws.items_reused >= 256, "tail: {ws:?}");

    // Scrolling with active duplicate keys stays on the Stage 1 O(1) fast path.
    rt.update_if(|_, tx| { tx.scroll_to_instant("pane", 0.0, 80.0); false });
    rt.frame(0.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "dup-scroll").is_some());
    let ws = mirror.tree_cache.last_stats();
    assert_eq!((ws.same_topology, ws.items_rebuilt, ws.nodes_visited, ws.geom_hashes, ws.items_cloned), (true, 1, 0, 0, 0), "scroll: {ws:?}");

    // 3 -> 2 stays colliding; 2 -> 1 restores the bare id on the clean memo descendant.
    rt.update(|s, _| s.extra_panels = 1);
    rt.frame(1.0 / 60.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "dup-3-to-2").is_some());
    assert_eq!(item_id(&mirror, "target-wrap/panel").as_deref(), Some(expected_panel.as_str()));

    rt.update(|s, _| s.extra_panels = 0);
    rt.frame(1.0 / 60.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "dup-2-to-1").is_some());
    let ws = mirror.tree_cache.last_stats();
    assert_eq!(item_id(&mirror, "target-wrap/panel").as_deref(), Some("panel"));
    assert_eq!(ws.items_cloned, 0, "2->1: {ws:?}");
    assert!(ws.items_rebuilt <= 4 && ws.nodes_visited <= 16 && ws.items_reused >= 256, "2->1: {ws:?}");

    // Collapsed role-text also flips cleanly on 1 -> 2 -> 1.
    rt.update(|s, _| s.extra_badge = true);
    rt.frame(1.0 / 60.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "badge-1-to-2").is_some());
    assert_eq!(item_id(&mirror, "target-wrap/badge").as_deref(), Some(format!("badge--p{clean_badge_nid}").as_str()));
    rt.update(|s, _| s.extra_badge = false);
    rt.frame(1.0 / 60.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "badge-2-to-1").is_some());
    assert_eq!(item_id(&mirror, "target-wrap/badge").as_deref(), Some("badge"));
}

#[test]
fn web_a11y_snapshot_preserves_non_virtual_commit_signal_tier_deltas_and_zero_commit_stamps() {
    let _labels = crate::labels::test_lock();
    use super::super::super::schedule::ScheduleEvent;

    struct State { label: &'static str, rev: u64, tick: u64 }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let (label, rev) = (s.label, s.rev);
        col().key("root").w(320.0).h(60.0)
            .child(memo("head", rev, move || text(label).w(300.0).h(20.0)))
            .child(memo("body", 0u64, || text("Static").w(300.0).h(20.0)))
    }

    let mut rt = Runtime::new(State { label: "v0", rev: 0, tick: 0 }, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().host.set_fit_height(true);
    rt.frame(0.0);
    let (mut mirror, mut model) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "stamps-init").is_some());
    assert!(matches!(
        rt.core().web_a11y_frame_event(&mut mirror, crate::time::now(), false),
        ScheduleEvent::Frame { dirty: false, non_virtual_commit: false, .. },
    ));

    // Snapshot-only mirror (never patched) releases prev_meta immediately.
    let mut snap_only = A11yMirror::default();
    assert!(rt.core().web_a11y(&mut snap_only).is_some());
    assert_eq!(snap_only.tree_cache.prev_meta().build_id, 0);

    // 1. Snapshot before patch after a commit preserves non_virtual_commit and Tier 2 delta.
    rt.update(|s, _| { s.label = "v1"; s.rev = 1; });
    rt.frame(1.0 / 60.0);
    let snap1 = rt.core().web_a11y(&mut mirror).expect("snapshot v1").to_owned();
    assert_eq!(snap1, rt.a11y_json());
    assert_ne!(mirror.tree_cache.prev_meta().build_id, 0, "snapshot must keep prev delta while patch lags");
    let ev1 = rt.core().web_a11y_frame_event(&mut mirror, crate::time::now(), false);
    assert!(matches!(ev1, ScheduleEvent::Frame { dirty: true, non_virtual_commit: true, .. }), "{ev1:?}");
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "patch-v1-after-snap").is_some());
    assert_eq!(mirror.patch.last_stats().tier, 2);
    assert_eq!(mirror.tree_cache.prev_meta().build_id, 0);
    let ev1_done = rt.core().web_a11y_frame_event(&mut mirror, crate::time::now(), false);
    assert!(matches!(ev1_done, ScheduleEvent::Frame { dirty: false, non_virtual_commit: false, .. }), "{ev1_done:?}");

    // 2. Snapshot before patch on an unchanged commit preserves non_virtual_commit and Tier 1 delta.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().web_a11y(&mut mirror).is_none());
    assert_ne!(mirror.tree_cache.prev_meta().build_id, 0, "unchanged snapshot must keep prev delta while patch lags");
    let ev2 = rt.core().web_a11y_frame_event(&mut mirror, crate::time::now(), false);
    assert!(matches!(ev2, ScheduleEvent::Frame { dirty: true, non_virtual_commit: true, .. }), "{ev2:?}");
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "patch-noop-after-snap").is_none());
    assert_eq!(mirror.patch.last_stats().tier, 1);
    assert_eq!(mirror.tree_cache.prev_meta().build_id, 0);

    // 3. Patch-first then snapshot-second releases prev_meta cleanly.
    rt.update(|s, _| { s.label = "v2"; s.rev = 2; });
    rt.frame(1.0 / 60.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "patch-v2").is_some());
    assert!(rt.core().web_a11y(&mut mirror).is_some());
    assert_eq!(mirror.tree_cache.prev_meta().build_id, 0);

    // 4. All 10 zero-commit stamps trigger needs_sync without bumping commits, and focus_at tracks nodes_gen/text_fill_gen.
    let assert_stamp = |rt: &mut Runtime<State>, mirror: &mut A11yMirror, name: &str, mutate: fn(&mut Runtime<State>, &mut A11yMirror)| {
        assert!(!rt.core().web_a11y_needs_sync_for_test(mirror), "{name}: expected clean before mutation");
        let commits_before = rt.core().commit.commits;
        mutate(rt, mirror);
        assert_eq!(rt.core().commit.commits, commits_before, "{name}: mutation must be zero-commit");
        assert!(rt.core().web_a11y_needs_sync_for_test(mirror), "{name}: stamp must invalidate mirror");
        let _ = rt.core().web_a11y_patch(mirror);
        assert!(!rt.core().web_a11y_needs_sync_for_test(mirror), "{name}: expected clean after sync");
    };
    assert_stamp(&mut rt, &mut mirror, "nodes_gen", |r, _| r.core_mut().tree.nodes_changed());
    let _ = rt.core().web_a11y_focus(&mut mirror);
    assert_eq!(mirror.focus_at.2, rt.core().tree.nodes_gen());

    assert_stamp(&mut rt, &mut mirror, "text_fill_gen", |r, _| r.core_mut().tree.text_fill_gen += 1);
    let _ = rt.core().web_a11y_focus(&mut mirror);
    assert_eq!(mirror.focus_at.3, rt.core().tree.text_fill_gen);

    assert_stamp(&mut rt, &mut mirror, "env_scale", |r, _| r.core_mut().env = Env::new(true, 2.0));
    assert_stamp(&mut rt, &mut mirror, "fit_anchor_offset", |r, _| {
        r.core_mut().host.set_resize_anchor(crate::ResizeAnchor::BottomLeft);
    });
    assert_stamp(&mut rt, &mut mirror, "is_page", |r, _| r.core_mut().page_mode());
    assert_stamp(&mut rt, &mut mirror, "page_offset", |r, _| {
        r.core_mut().host.page.as_mut().expect("page").top = 48.0;
    });
    assert_stamp(&mut rt, &mut mirror, "web_automation", |r, _| r.core_mut().host.web_automation = true);
    assert_stamp(&mut rt, &mut mirror, "web_focus_default", |r, _| {
        r.core_mut().commit.defaults.web_focus = !r.core().commit.defaults.web_focus;
    });
    assert_stamp(&mut rt, &mut mirror, "has_portal", |r, _| r.core_mut().tree.has_portal = true);
    assert_stamp(&mut rt, &mut mirror, "focused_idx", |_, m| m.focused_idx = Some(usize::MAX));
}

#[test]
fn settled_active_siblings_skip_on_tail_append_and_invalidate_on_new_motion() {
    let _labels = crate::labels::test_lock();
    struct State { count: usize, rev: u64, dx: f32, bumped: bool }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col().key("list").w_full();
        for i in 0..s.count {
            let bump = s.bumped && i == 50;
            let rev = if bump { s.rev + 1 } else { s.rev };
            let dx = if bump { 24.0 } else { s.dx };
            list = list.child(memo(format!("m-{i}"), rev, move || {
                text(format!("Block {i}"))
                    .w_full()
                    .h(20.0)
                    .offset(dx, 0.0)
                    .offset_motion(rune_motion::Spring::new(0.2, 0.0))
            }));
        }
        col().w_full().h_full().child(
            col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }
    let x_of_50 = |mirror: &A11yMirror| -> f32 {
        mirror
            .tree_cache
            .items()
            .iter()
            .find(|ci| ci.item.text == "Block 50")
            .expect("Block 50")
            .item
            .rect[0]
    };

    let mut rt = Runtime::new(
        State { count: 300, rev: 0, dx: 12.0, bumped: false },
        view,
        (440.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Animate all 300 siblings from x=12 to x=0 so every sibling (and ancestor chain) is
    // promoted into Scene's active tier, then run until every track settles.
    rt.update(|s, _| { s.dx = 0.0; s.rev = 1; });
    rt.frame(1.0 / 60.0);
    for _ in 0..200 {
        if !rt.frame(0.05) { break; }
    }
    rt.frame(1.0 / 60.0);

    let (mut mirror, mut model) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "settled-base").is_some());
    let path_50 = mirror
        .tree_cache
        .items()
        .iter()
        .find(|ci| ci.item.text == "Block 50")
        .expect("Block 50")
        .item
        .path
        .clone();
    let id_50 = rt.core().tree.walk_nodes().map(|(_, n)| n).find(|n| n.path.as_str() == path_50).expect("node 50").id;
    assert!(!rt.core().scene.is_all_resting(), "promoted nodes stay in the active tier");
    assert!(!rt.core().scene.is_resting(id_50), "tier check stays false for settled active node");
    assert!(rt.core().scene.is_pose_settled(id_50), "settled active node must be pose-settled");

    // Appending 1 tail block skips all 300 settled active siblings in O(dirty).
    rt.update(|s, _| s.count += 1);
    rt.frame(1.0 / 60.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "append-1").is_some());
    let ws = mirror.tree_cache.last_stats();
    assert_eq!(ws.items_cloned, 0, "append-1: {ws:?}");
    assert_eq!(ws.items_rebuilt, 1, "append-1: {ws:?}");
    assert!(ws.probe_steps <= 48 && ws.nodes_visited < 16 && ws.pose_steps < 16 && ws.geom_hashes < 16, "append-1: {ws:?}");
    assert!(ws.items_reused >= 300, "append-1: {ws:?}");

    // Starting a new offset animation on a previously settled active sibling invalidates it
    // (including on a subsequent zero-commit mid-flight frame).
    rt.update(|s, _| s.bumped = true);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().scene.is_pose_settled(id_50), "mid-flight sibling must not be pose-settled");
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "bump-mid-1");
    rt.frame(1.0 / 60.0);
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "bump-mid-2");
    let mid_x = x_of_50(&mirror);
    assert!(mid_x > 0.0 && mid_x < 24.0, "mid-flight sibling offset must advance: {mid_x}");
    let ws_mid = mirror.tree_cache.last_stats();
    assert!(ws_mid.items_reused >= 299, "unrelated settled siblings should stay reused: {ws_mid:?}");

    // Once settled at the new static non-zero offset, tail appends skip cleanly again.
    for _ in 0..200 {
        if !rt.frame(0.05) { break; }
    }
    rt.frame(1.0 / 60.0);
    assert!(rt.core().scene.is_pose_settled(id_50), "re-settled sibling must be pose-settled");
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "bump-settled");
    assert!((x_of_50(&mirror) - 24.0).abs() <= 0.01, "settled offset mismatch: {}", x_of_50(&mirror));

    rt.update(|s, _| s.count += 1);
    rt.frame(1.0 / 60.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "append-2").is_some());
    let ws2 = mirror.tree_cache.last_stats();
    assert_eq!(ws2.items_rebuilt, 1, "append-2: {ws2:?}");
    assert!(ws2.probe_steps <= 48 && ws2.pose_steps < 16 && ws2.items_reused >= 301, "append-2: {ws2:?}");
}

#[test]
fn deferred_offset_settlement_between_flushes_and_before_scroll_updates_mirror() {
    let _labels = crate::labels::test_lock();
    struct State { count: usize, rev: u64, dx: f32, target_40: Option<(u64, f32)> }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col().key("list").w_full();
        for i in 0..s.count {
            let (rev, dx) = if i == 40 && let Some(t) = s.target_40 { t } else { (s.rev, s.dx) };
            list = list.child(memo(format!("m-{i}"), rev, move || {
                text(format!("Item {i}"))
                    .w_full()
                    .h(20.0)
                    .offset(dx, 0.0)
                    .offset_motion(rune_motion::Spring::new(0.2, 0.0))
            }));
        }
        col().w_full().h_full().child(
            col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }
    let settle = |rt: &mut Runtime<State>| {
        for _ in 0..200 {
            if !rt.frame(0.05) { break; }
        }
        // Extra idle frame clears `AnimationStore::touched` before the deferred mirror flush.
        rt.frame(1.0 / 60.0);
    };
    let x_of_40 = |mirror: &A11yMirror| -> f32 {
        mirror.tree_cache.items().iter().find(|ci| ci.item.text == "Item 40").expect("Item 40").item.rect[0]
    };

    let mut rt = Runtime::new(
        State { count: 200, rev: 0, dx: 8.0, target_40: None },
        view,
        (440.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, _| { s.dx = 0.0; s.rev = 1; });
    rt.frame(1.0 / 60.0);
    settle(&mut rt);

    let (mut mirror, mut model) = (A11yMirror::default(), MirrorModel::default());
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "def-base").is_some());
    let path_40 = mirror.tree_cache.items().iter().find(|ci| ci.item.text == "Item 40").unwrap().item.path.clone();
    let id_40 = rt.core().tree.walk_nodes().map(|(_, n)| n).find(|n| n.path.as_str() == path_40).expect("node 40").id;

    // 1. Offset animation starts, settles, and clears `touched` entirely between mirror flushes.
    rt.update(|s, _| s.target_40 = Some((2, 24.0)));
    rt.frame(1.0 / 60.0);
    settle(&mut rt);
    assert!(rt.core().scene.is_pose_settled(id_40));
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "def-settled-24").is_some());
    assert!((x_of_40(&mirror) - 24.0).abs() <= 0.01, "expected x=24, got {}", x_of_40(&mirror));

    // 2. Return animation observed mid-flight, settled + idle tick, then followed by a scroll-only frame.
    rt.update(|s, _| s.target_40 = Some((3, 0.0)));
    rt.frame(1.0 / 60.0);
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "def-mid-back");
    rt.frame(1.0 / 60.0);
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "def-mid-back-2");
    let mid_x = x_of_40(&mirror);
    assert!(mid_x > 0.0 && mid_x < 24.0, "expected mid-flight x in (0,24), got {mid_x}");
    settle(&mut rt);
    rt.update_if(|_, tx| { tx.scroll_to_instant("pane", 0.0, 120.0); false });
    rt.frame(0.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "def-settle-then-scroll").is_some());
    assert!(x_of_40(&mirror).abs() <= 0.01, "scroll-only path kept stale mid-flight x={}", x_of_40(&mirror));

    // Once consumed, a subsequent scroll-only frame resumes the O(1) Stage 1 fast path.
    rt.update_if(|_, tx| { tx.scroll_to_instant("pane", 0.0, 180.0); false });
    rt.frame(0.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "def-scroll-fast").is_some());
    let ws = mirror.tree_cache.last_stats();
    assert!(ws.nodes_visited == 0 && ws.geom_hashes == 0 && ws.items_reused >= 200, "scroll-fast: {ws:?}");

    // 3. Zero-commit direct scene animation starting and settling between flushes still triggers sync,
    //    and 300+ non-spatial (opacity / paint-only dash phase) settlements cannot overflow the ring
    //    or force an O(n) `all_spatial_dirty` walk.
    rt.core_mut().scene.animate(id_40, rune_motion::prop::OFFSET, rune_motion::Vec2::new(16.0, 0.0), rune_motion::Spring::new(0.2, 0.0));
    rt.frame(1.0 / 60.0);
    settle(&mut rt);
    let seq_before_visual = rt.core().scene.store().touch_seq();
    {
        let store = rt.core_mut().scene.store_mut();
        for k in 0..300u64 {
            store.set(rune_motion::NodeId(900_000 + k), rune_motion::prop::OPACITY, 0.5);
            store.set(rune_motion::NodeId(950_000 + k), rune_runtime::runtime::motion::props::P_DASH_PHASE, k as f32);
        }
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().scene.store().touch_seq(), seq_before_visual, "non-spatial touches must not advance ring");
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "def-direct-zero-commit").is_some());
    assert!((x_of_40(&mirror) - 16.0).abs() <= 0.01, "expected x=16, got {}", x_of_40(&mirror));
    let ws_def = mirror.tree_cache.last_stats();
    assert!(ws_def.items_reused >= 199 && ws_def.nodes_visited < 16, "non-spatial touches forced O(n) walk: {ws_def:?}");
}

#[path = "cache_skip_growth_tests.rs"]
mod growth_tests;
