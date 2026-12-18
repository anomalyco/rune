//! Deterministic walk-cache and 3-tier patch-diff tests for the web DOM accessibility mirror.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use rune_json::Value;

use super::super::super::patch::PatchState;
use super::super::super::{A11yItem, A11yMirror};
use crate::{
    Cx, Direction, El, Env, Key, KeyEvent, LiveRegion, LiveText, Mods, Runtime, ScrollSpec,
    TextCase, TextEdit, TextStyle, TouchPhase, col, el, memo, row, text, text_input,
};

#[derive(Clone, Debug, Default, PartialEq)]
struct MirrorModel {
    nodes: BTreeMap<String, Value>,
    children: BTreeMap<String, Vec<String>>,
    dir: Option<String>,
    masked: BTreeSet<String>,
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
                self.masked.remove(key);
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
        if let Some(masked) = patch.get("m").and_then(Value::as_array) {
            self.masked = masked.iter().map(|v| v.as_str().expect("masked key").to_owned()).collect();
        }
    }

    fn unmasked_view(&self) -> Self {
        if self.masked.is_empty() {
            return self.clone();
        }
        let mut hidden = BTreeSet::new();
        let mut stack: Vec<&str> = self.masked.iter().map(String::as_str).collect();
        while let Some(k) = stack.pop() {
            if hidden.insert(k.to_owned()) && let Some(kids) = self.children.get(k) {
                stack.extend(kids.iter().map(String::as_str));
            }
        }
        let nodes = self.nodes.iter().filter(|(k, _)| !hidden.contains(k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
        let mut children = BTreeMap::new();
        for (pk, kids) in &self.children {
            if !pk.is_empty() && hidden.contains(pk.as_str()) {
                continue;
            }
            let kept: Vec<String> = kids.iter().filter(|k| !hidden.contains(k.as_str())).cloned().collect();
            if !kept.is_empty() {
                children.insert(pk.clone(), kept);
            }
        }
        Self { nodes, children, dir: self.dir.clone(), masked: BTreeSet::new() }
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
    model.unmasked_view().assert_canonical_eq(&MirrorModel::from_full(&full, rt.core().web_a11y_root_dir()), label);
    if rt.core().a11y_modal_mask().is_none() {
        assert!(model.masked.is_empty(), "{label}: masked set must clear when modal closes");
    }
    patch
}

fn assert_synced<S: 'static>(
    rt: &Runtime<S>,
    mirror: &mut A11yMirror,
    model: &mut MirrorModel,
    label: &str,
) {
    let _patch = sync_and_check(rt, mirror, model, label);
}

fn next_u64(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *seed;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[test]
fn typing_in_1000_row_thread_rebuilds_zero_messages_and_skips_patch_diff() {
    struct State { draft: TextEdit }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col().key("list").w_full();
        for i in 0..1_000usize {
            list = list.child(memo(format!("m-{i}"), 0u64, move || {
                text(format!("Message {i}")).w_full().h(24.0)
            }));
        }
        let pane = col().key("pane").w_full().h(500.0).scroll(ScrollSpec { stick_bottom: false }).child(list);
        let composer = text_input(&s.draft, crate::tok::type_::BODY)
            .key("composer").single_line().label("Message").size(300.0, 36.0)
            .on_edit(|s: &mut State| &mut s.draft);
        let send = el()
            .key("send").role("button").disabled(s.draft.text.is_empty()).size(80.0, 36.0)
            .on_press(|_: &mut State| {})
            .child(text("Send").key("send-lbl"));
        col().key("root").size(440.0, 600.0).child(pane).child(row().key("bar").w_full().h(40.0).child(composer).child(send))
    }

    let mut rt = Runtime::new(State { draft: TextEdit::new("") }, view, (440.0, 600.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("composer", true));
    rt.frame(0.0);
    assert!(rt.state.draft.focused, "composer focused before typing");

    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "initial").is_some());
    assert!(rt.core().web_a11y_patch(&mut mirror).is_none());

    for k in 1..=30usize {
        let commits_before = rt.core().commit.commits;
        rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.draft.text.len(), k);
        assert!(rt.core().commit.commits > commits_before);
        let patch = sync_and_check(&rt, &mut mirror, &mut model, &format!("key-{k}"));
        let ws = mirror.tree_cache.last_stats();
        let ps = mirror.patch.last_stats();
        if k == 1 {
            // Keystroke 1 enables the Send button while reusing all 1,000 messages + scroller.
            assert!(patch.is_some(), "keystroke 1 updates Send button disabled state");
            assert_eq!(ws.items_rebuilt, 1);
            assert_eq!((ps.tier, ps.sent_compared, ps.orders_rebuilt), (2, 1, 0));
        } else {
            assert!(patch.is_none(), "keystroke {k} emits no patch");
            assert_eq!((ws.items_rebuilt, ws.unchanged, ws.items_reused), (0, true, 1_002));
            assert!(
                ws.subtrees_reused >= 2 && ws.nodes_visited < 10 && ws.pose_steps < 16 && ws.geom_hashes < 16 && ws.items_cloned == 0,
                "unexpected walk stats: {ws:?}",
            );
            assert_eq!((ps.tier, ps.sent_compared, ps.orders_rebuilt), (1, 0, 0));
        }
    }

    // In web_automation mode the focused textbox stays mounted, so only that 1 item rebuilds/diffs.
    rt.core_mut().host.web_automation = true;
    let mut auto_mirror = A11yMirror::default();
    let mut auto_model = MirrorModel::default();
    assert!(sync_and_check(&rt, &mut auto_mirror, &mut auto_model, "auto-init").is_some());
    for k in 1..=5usize {
        rt.key(KeyEvent { key: Key::Text("b".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        let patch = sync_and_check(&rt, &mut auto_mirror, &mut auto_model, &format!("auto-{k}"));
        let p = patch.expect("automation keystroke emits textbox value upsert");
        assert_eq!(p["u"].as_array().map(<[Value]>::len), Some(1));
        assert_eq!(auto_mirror.tree_cache.last_stats().items_rebuilt, 1);
        let ps = auto_mirror.patch.last_stats();
        assert_eq!((ps.tier, ps.sent_compared, ps.orders_rebuilt), (2, 1, 0));
    }
}

#[test]
fn touch_and_wheel_scroll_settle_on_long_thread_rebuilds_only_scroller_and_sticky_headers() {
    fn view_plain(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().key("list").w_full();
        for i in 0..1_000usize {
            list = list.child(memo(format!("r-{i}"), 0u64, move || {
                text(format!("Row {i}")).w_full().h(40.0)
            }));
        }
        col().w_full().h_full().child(
            col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }

    let mut rt = Runtime::new((), view_plain, (400.0, 240.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "plain-init").is_some());

    // Wheel scroll settle rebuilds only the scroller on the same_topology fast path.
    let c0 = rt.core().commit.commits;
    rt.wheel(200.0, 120.0, -240.0);
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if !rt.core().web_a11y_scroll_active() { break; }
    }
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "wheel-settle").is_some());
    let ws = mirror.tree_cache.last_stats();
    let ps = mirror.patch.last_stats();
    assert_eq!(rt.core().commit.commits, c0);
    assert_eq!((ws.same_topology, ws.items_rebuilt, ps.tier, ps.sent_compared, ps.orders_rebuilt), (true, 1, 2, 1, 0));
    assert!(ws.pose_steps <= 4 && ws.geom_hashes == 0 && ws.items_cloned == 0, "unexpected scroll stats: {ws:?}");

    // Touch pan held still before release (no fling) scrolls cleanly and rebuilds only the scroller.
    let c1 = rt.core().commit.commits;
    rt.touch(1, TouchPhase::Started, 200.0, 200.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 200.0, 120.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 200.0, 120.0, 0.5);
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "touch-settle").is_some());
    let ws = mirror.tree_cache.last_stats();
    let ps = mirror.patch.last_stats();
    if rt.core().commit.commits == c1 { assert!(ws.same_topology); }
    assert_eq!((ws.items_rebuilt, ps.tier, ps.sent_compared, ps.orders_rebuilt), (1, 2, 1, 0));

    // With a sticky header, scroll rebuilds only the scroller + counter-shifted sticky header (2).
    fn view_sticky(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().key("list").w_full().child(
            row().key("hdr").w_full().h(30.0).sticky_top(0.0).child(text("Section A").key("hdr-text").h(30.0)),
        );
        for i in 0..200usize {
            list = list.child(text(format!("Row {i}")).key(format!("r{i}")).w_full().h(40.0));
        }
        col().w_full().h_full().child(
            col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }
    let mut srt = Runtime::new((), view_sticky, (400.0, 200.0), Env::new(false, 1.0));
    srt.frame(0.0);
    let mut sm = A11yMirror::default();
    let mut smod = MirrorModel::default();
    assert!(sync_and_check(&srt, &mut sm, &mut smod, "sticky-init").is_some());
    srt.update(|_, tx| tx.scroll_to_instant("pane", 0.0, 160.0));
    srt.frame(0.0);
    let sp = sync_and_check(&srt, &mut sm, &mut smod, "sticky-scroll").expect("sticky patch");
    assert_eq!(sp["u"].as_array().map(<[Value]>::len), Some(2));
    let sws = sm.tree_cache.last_stats();
    let sps = sm.patch.last_stats();
    assert_eq!((sws.items_rebuilt, sps.tier, sps.sent_compared, sps.orders_rebuilt), (2, 2, 2, 0));

    // Virtual rows: staying rows stay reused across CommitWhy::VIRTUAL window shifts.
    fn view_virtual(_: &(), _: &mut Cx<()>) -> El {
        let rows = col().key("rows").w_full().growth(crate::el::GrowthSpec::default()).virtual_rows(
            200,
            40.0,
            |_: &(), i| Cow::Owned(format!("m{i}")),
            |_: &(), i| text(format!("Message {i}")).w_full().h(40.0),
        );
        col().w_full().h_full().child(
            col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(rows),
        )
    }
    let mut vrt = Runtime::new((), view_virtual, (400.0, 240.0), Env::new(false, 1.0));
    vrt.frame(0.0);
    for _ in 0..8 { vrt.frame(1.0 / 60.0); }
    let mut vm = A11yMirror::default();
    let mut vmod = MirrorModel::default();
    assert!(sync_and_check(&vrt, &mut vm, &mut vmod, "virt-init").is_some());
    vrt.wheel(200.0, 120.0, -300.0);
    for _ in 0..120 {
        vrt.frame(1.0 / 60.0);
        if !vrt.core().web_a11y_scroll_active() { break; }
    }
    assert!(sync_and_check(&vrt, &mut vm, &mut vmod, "virt-scroll").is_some());
    let vws = vm.tree_cache.last_stats();
    assert!(vws.items_reused > 0, "staying virtual rows must be reused: {vws:?}");
    assert!(vws.items_rebuilt < vrt.web_a11y_items().len(), "expected fewer rebuilt than total: {vws:?}");
}

#[test]
fn streaming_tokens_in_1000_row_thread_rebuilds_only_active_message() {
    struct State { rev: u64, active: String }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col().key("list").w_full();
        for i in 0..999usize {
            list = list.child(memo(format!("m-{i}"), 0u64, move || {
                text(format!("Message {i}")).w_full().h(24.0)
            }));
        }
        let active = s.active.clone();
        list = list.child(memo("m-999", s.rev, move || {
            text(active).w_full().h(24.0)
        }));
        col().w_full().h_full().child(
            col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }

    let mut rt = Runtime::new(State { rev: 0, active: "start".into() }, view, (440.0, 600.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "stream-init").is_some());
    for k in 1..=10u64 {
        rt.update(|s, _| { s.rev = k; s.active = format!("tok {k}"); });
        rt.frame(1.0 / 60.0);
        let patch = sync_and_check(&rt, &mut mirror, &mut model, &format!("stream-{k}")).expect("stream patch");
        assert_eq!(patch["u"].as_array().map(<[Value]>::len), Some(1));
        let ws = mirror.tree_cache.last_stats();
        let ps = mirror.patch.last_stats();
        assert_eq!((ws.items_rebuilt, ps.tier, ps.sent_compared, ps.orders_rebuilt), (1, 2, 1, 0));
    }

    // Zero-commit LiveText streaming also rebuilds only the active message on same_topology.
    let live = LiveText::new("live 0");
    fn view_live(live: &LiveText, _: &mut Cx<LiveText>) -> El {
        let mut list = col().key("list").w_full();
        for i in 0..999usize {
            list = list.child(memo(format!("m-{i}"), 0u64, move || {
                text(format!("Message {i}")).w_full().h(24.0)
            }));
        }
        list = list.child(text("live 0").key("t-999").live_text(live).w_full().h(24.0));
        col().w_full().h_full().child(
            col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }
    let mut lrt = Runtime::new(live.clone(), view_live, (440.0, 600.0), Env::new(false, 1.0));
    lrt.frame(0.0);
    let mut lm = A11yMirror::default();
    let mut lmod = MirrorModel::default();
    assert!(sync_and_check(&lrt, &mut lm, &mut lmod, "live-init").is_some());
    for k in 1..=5u64 {
        let c0 = lrt.core().commit.commits;
        live.set(format!("live {k}"));
        lrt.frame(1.0 / 60.0);
        assert_eq!(lrt.core().commit.commits, c0);
        assert!(sync_and_check(&lrt, &mut lm, &mut lmod, &format!("live-{k}")).is_some());
        let ws = lm.tree_cache.last_stats();
        let ps = lm.patch.last_stats();
        assert_eq!((ws.same_topology, ws.items_rebuilt, ps.tier, ps.sent_compared, ps.orders_rebuilt), (true, 1, 2, 1, 0));
    }
}

#[test]
fn inline_joins_flow_paragraphs_focus_handoff_and_cross_subtree_relations_match_full_oracle() {
    struct State {
        split_inline: bool,
        mid: String,
        flow_mid: String,
        flow_upper: bool,
        show_flow_mid: bool,
        fa: TextEdit,
        fb: TextEdit,
        title_ver: u64,
        title: String,
        live_desc: LiveText,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        let mut line = row().key("line").w(400.0).h(24.0).child(text("let").key("tok-a").font(st).h(20.0));
        if s.split_inline { line = line.child(el().key("gap").size(40.0, 20.0)); }
        line = line.child(text(s.mid.clone()).key("tok-b").font(st).h(20.0)).child(text("=1").key("tok-c").font(st).h(20.0));

        let mut flow_row = row().key("flow-wrap").w(400.0).h(24.0).child(text("alpha").key("flow-0").font(st));
        if s.show_flow_mid {
            let mut w = text(s.flow_mid.clone()).key("flow-1").font(st);
            if s.flow_upper { w = w.text_case(TextCase::Uppercase); }
            flow_row = flow_row.child(row().child(w));
        }
        flow_row = flow_row.child(text("gamma").key("flow-2").font(st));

        let title = s.title.clone();
        col().size(420.0, 300.0)
            .child(line)
            .child(flow_row)
            .child(text_input(&s.fa, st).key("fa").single_line().label("A").size(160.0, 28.0).on_edit(|s: &mut State| &mut s.fa))
            .child(text_input(&s.fb, st).key("fb").single_line().label("B").size(160.0, 28.0).on_edit(|s: &mut State| &mut s.fb))
            .child(memo("ext-title", s.title_ver, move || text(title).h(20.0)))
            .child(text("desc0").key("ext-desc").live_text(&s.live_desc).h(20.0))
            .child(memo("panel", 0u64, || {
                el().role("region").labelled_by("ext-title").described_by("ext-desc").size(120.0, 24.0)
            }))
    }

    let live_desc = LiveText::new("desc0");
    let mut rt = Runtime::new(
        State {
            split_inline: true, mid: "x".into(), flow_mid: "beta".into(), flow_upper: false,
            show_flow_mid: true, fa: TextEdit::new("1"), fb: TextEdit::new("2"),
            title_ver: 0, title: "Title A".into(), live_desc: live_desc.clone(),
        },
        view, (420.0, 300.0), Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    assert_synced(&rt, &mut mirror, &mut model, "init");
    assert!(model.nodes.values().any(|v| {
        v["p"].as_str().is_some_and(|p| p.ends_with("/panel")) && v["t"] == "Title A" && v["d"] == "desc0"
    }));

    // 1. Inline join merges into a previously reused trailing item, edits while merged, then splits.
    rt.update(|s, _| s.split_inline = false);
    rt.frame(0.0);
    assert_synced(&rt, &mut mirror, &mut model, "inline-merge");
    rt.update(|s, _| s.mid = "count".into());
    rt.frame(0.0);
    assert_synced(&rt, &mut mirror, &mut model, "inline-edit");
    rt.update(|s, _| s.split_inline = true);
    rt.frame(0.0);
    assert_synced(&rt, &mut mirror, &mut model, "inline-split");

    // 2. Flow paragraph edit, text_case split, removal, and restore across unkeyed 1-word wrapper.
    rt.update(|s, _| s.flow_mid = "delta".into());
    rt.frame(0.0);
    assert_synced(&rt, &mut mirror, &mut model, "flow-edit");
    rt.update(|s, _| s.flow_upper = true);
    rt.frame(0.0);
    assert_synced(&rt, &mut mirror, &mut model, "flow-upper");
    rt.update(|s, _| s.show_flow_mid = false);
    rt.frame(0.0);
    assert_synced(&rt, &mut mirror, &mut model, "flow-hide");
    rt.update(|s, _| { s.show_flow_mid = true; s.flow_upper = false; });
    rt.frame(0.0);
    assert_synced(&rt, &mut mirror, &mut model, "flow-restore");

    // 3. Focus handoff onto, between, and off non-combo text inputs without epoch change.
    rt.update(|_, tx| tx.focus("fa", true));
    rt.frame(0.0);
    assert_synced(&rt, &mut mirror, &mut model, "focus-fa");
    rt.update(|_, tx| tx.focus("fb", true));
    rt.frame(0.0);
    assert_synced(&rt, &mut mirror, &mut model, "focus-fb");
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    assert_synced(&rt, &mut mirror, &mut model, "blur");

    // 4. Cross-subtree labelled_by (commit) and described_by (LiveText) update memoized panel.
    rt.update(|s, _| { s.title_ver += 1; s.title = "Title B".into(); });
    rt.frame(0.0);
    assert_synced(&rt, &mut mirror, &mut model, "rel-commit");
    assert!(model.nodes.values().any(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/panel")) && v["t"] == "Title B"));
    live_desc.set("desc1");
    rt.frame(1.0 / 60.0);
    assert_synced(&rt, &mut mirror, &mut model, "rel-live");
    assert!(model.nodes.values().any(|v| v["p"].as_str().is_some_and(|p| p.ends_with("/panel")) && v["d"] == "desc1"));
}

#[test]
fn differential_multi_commit_ui_fuzz_matches_fresh_full_walk_and_patch() {
    #[derive(Clone)]
    struct Card {
        id: u64,
        kind: u8,
        label: String,
        hidden: bool,
        inert: bool,
        disabled: bool,
        aria_disabled: bool,
        busy: bool,
        expanded: bool,
        rtl: bool,
        tagged: bool,
    }
    struct State {
        tick: u64,
        rtl_root: bool,
        zoom: f32,
        modal: bool,
        cards: Vec<Card>,
        fa: TextEdit,
        fb: TextEdit,
        live: LiveText,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.zoom(s.zoom);
        let st = TextStyle::new(14.0, 400.0);
        let mut list = col().key("list").w_full();
        for c in &s.cards {
            let mut node = match c.kind % 6 {
                0 => text(c.label.clone()).font(st).h(24.0),
                1 => el().role("button").label(c.label.clone()).size(120.0, 24.0).on_press(|_: &mut State| {}),
                2 => text(c.label.clone()).role("heading").font(st).h(24.0),
                3 => row().w(260.0).h(24.0)
                    .child(text(c.label.clone()).key(format!("ia-{}", c.id)).font(st).h(20.0))
                    .child(text("tail").key(format!("ib-{}", c.id)).font(st).h(20.0)),
                4 => row().key(format!("fw-{}", c.id)).w(260.0).h(24.0)
                    .child(text(c.label.clone()).key("flow-0").font(st))
                    .child(row().child(text("end").key("flow-1").font(st))),
                _ => col().role("region").labelled_by("live-src").live_region(LiveRegion::Polite).size(200.0, 24.0)
                    .child(text(c.label.clone()).key(format!("rt-{}", c.id)).font(st)),
            };
            if c.kind % 6 != 4 { node = node.key(format!("c-{}", c.id)); }
            if c.hidden { node = node.a11y_hidden(); }
            if c.inert { node = node.inert(); }
            if c.disabled { node = node.disabled(true); }
            if c.aria_disabled { node = node.aria_disabled(true); }
            if c.busy { node = node.busy(true); }
            if c.expanded { node = node.expanded(true); }
            if c.rtl { node = node.dir(Direction::Rtl); }
            if c.tagged { node = node.test_id("card-tag"); }
            list = list.child(node);
        }
        let mut root = col().key("root").size(400.0, 500.0)
            .dir(if s.rtl_root { Direction::Rtl } else { Direction::Ltr })
            .child(text("src0").key("live-src").live_text(&s.live).h(20.0))
            .child(col().key("pane").w_full().h(300.0).scroll(ScrollSpec { stick_bottom: false }).child(list))
            .child(text_input(&s.fa, st).key("fa").single_line().label("A").size(160.0, 28.0).on_edit(|s: &mut State| &mut s.fa))
            .child(text_input(&s.fb, st).key("fb").single_line().label("B").size(160.0, 28.0).on_edit(|s: &mut State| &mut s.fb));
        if s.modal {
            root = root.child(
                col().key("dlg").role("dialog").label("Modal").size(200.0, 120.0)
                    .modal(true, |s: &mut State| s.modal = false)
                    .child(text("Inside modal").key("dlg-t")),
            );
        }
        let _ = s.tick;
        root
    }

    let live = LiveText::new("src0");
    let mut rt = Runtime::new(
        State {
            tick: 0, rtl_root: false, zoom: 1.0, modal: false,
            cards: Vec::new(), fa: TextEdit::new(""), fb: TextEdit::new("ok"), live: live.clone(),
        },
        view, (400.0, 500.0), Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let mut snap_mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    assert_synced(&rt, &mut mirror, &mut model, "fuzz-0");
    let mut last_snap = rt.core().web_a11y(&mut snap_mirror).expect("init snap").to_owned();
    assert_eq!(last_snap, rt.a11y_json());

    let mut seed = 0x5eed_8135_cafe_babe_u64;
    let mut next_id = 1u64;
    for step in 1..=100usize {
        let r = next_u64(&mut seed);
        match r % 10 {
            0 | 1 if rt.state.cards.len() < 18 => {
                let id = next_id; next_id += 1;
                let pos = (next_u64(&mut seed) as usize) % (rt.state.cards.len() + 1);
                let kind = (next_u64(&mut seed) % 6) as u8;
                rt.update(|s, _| s.cards.insert(pos, Card {
                    id, kind, label: format!("item-{id}"), hidden: false, inert: false,
                    disabled: false, aria_disabled: false, busy: false, expanded: false, rtl: false, tagged: false,
                }));
            }
            2 if !rt.state.cards.is_empty() => {
                let pos = (next_u64(&mut seed) as usize) % rt.state.cards.len();
                rt.update(|s, _| { s.cards.remove(pos); });
            }
            3 if rt.state.cards.len() >= 2 => {
                let a = (next_u64(&mut seed) as usize) % rt.state.cards.len();
                let b = (next_u64(&mut seed) as usize) % rt.state.cards.len();
                rt.update(|s, _| s.cards.swap(a, b));
            }
            4 | 5 if !rt.state.cards.is_empty() => {
                let pos = (next_u64(&mut seed) as usize) % rt.state.cards.len();
                let bit = next_u64(&mut seed) % 10;
                rt.update(|s, _| {
                    let c = &mut s.cards[pos];
                    match bit {
                        0 => c.label = format!("v{step}-{}", c.id),
                        1 => c.kind = c.kind.wrapping_add(1),
                        2 => c.hidden = !c.hidden,
                        3 => c.inert = !c.inert,
                        4 => c.disabled = !c.disabled,
                        5 => c.aria_disabled = !c.aria_disabled,
                        6 => c.busy = !c.busy,
                        7 => c.expanded = !c.expanded,
                        8 => c.rtl = !c.rtl,
                        _ => c.tagged = !c.tagged,
                    }
                });
            }
            6 => {
                let target = next_u64(&mut seed) % 3;
                rt.update(|_, tx| match target {
                    0 => tx.focus("fa", true),
                    1 => tx.focus("fb", true),
                    _ => tx.blur(),
                });
            }
            7 => {
                let y = ((next_u64(&mut seed) % 20) * 15) as f32;
                rt.update(|_, tx| tx.scroll_to_instant("pane", 0.0, y));
            }
            8 => { live.set(format!("src-{step}")); }
            _ => {
                let flip = next_u64(&mut seed) % 4;
                if flip == 3 { rt.core_mut().host.web_automation = !rt.core().host.web_automation; }
                rt.update(|s, _| {
                    s.tick += 1;
                    match flip {
                        0 => s.rtl_root = !s.rtl_root,
                        1 => s.zoom = if s.zoom == 1.0 { 1.25 } else { 1.0 },
                        2 => s.modal = !s.modal,
                        _ => {}
                    }
                });
            }
        }
        rt.frame(1.0 / 60.0);
        assert_synced(&rt, &mut mirror, &mut model, &format!("fuzz-{step}"));
        assert!(rt.core().web_a11y_patch(&mut mirror).is_none(), "fuzz-{step}: redundant patch");
        if let Some(s) = rt.core().web_a11y(&mut snap_mirror) {
            last_snap = s.to_owned();
        }
        assert_eq!(last_snap, rt.a11y_json(), "fuzz-{step}: snapshot diverges");
    }
}

#[test]
fn tier3_custom_action_container_preserves_order_on_sibling_insert_and_remove() {
    struct State {
        items: Vec<&'static str>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut card = col()
            .key("card")
            .role("region")
            .label("Card")
            .size(300.0, 200.0)
            .a11y_action("pin", "Pin", |_: &mut State, _| {})
            .a11y_action("mute", "Mute", |_: &mut State, _| {});
        for &name in &s.items {
            card = card.child(text(name).key(name).h(20.0));
        }
        col().size(320.0, 220.0).child(card)
    }

    let mut rt = Runtime::new(State { items: vec!["a", "b"] }, view, (320.0, 220.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "ca-init").is_some());

    let card_key = model
        .nodes
        .iter()
        .find_map(|(k, v)| (v["k"] == "group" && v["p"].as_str().is_some_and(|p| p.ends_with("/card"))).then(|| k.clone()))
        .expect("card container present");
    let card_path = model.nodes[&card_key]["p"].as_str().unwrap().to_owned();
    let pin_key = format!("button:{card_path}\x1fpin");
    let mute_key = format!("button:{card_path}\x1fmute");
    let expected_kids = |items: &[&str]| -> Vec<String> {
        let mut kids = vec![pin_key.clone(), mute_key.clone()];
        kids.extend(items.iter().map(|name| format!("p:{card_path}/{name}")));
        kids
    };
    assert_eq!(model.children.get(&card_key), Some(&expected_kids(&["a", "b"])));

    let steps: &[(&str, Vec<&'static str>)] = &[
        ("ca-append", vec!["a", "b", "c"]),
        ("ca-prepend", vec!["z", "a", "b", "c"]),
        ("ca-remove-mid", vec!["z", "b", "c"]),
        ("ca-empty", vec![]),
        ("ca-readd", vec!["x"]),
    ];
    for (label, next) in steps {
        let next_items = next.clone();
        rt.update(move |s, _| s.items = next_items);
        rt.frame(0.0);
        assert!(sync_and_check(&rt, &mut mirror, &mut model, label).is_some());
        assert_eq!(mirror.patch.last_stats().tier, 3, "{label}: expected Tier 3 diff");
        assert_eq!(
            model.children.get(&card_key),
            Some(&expected_kids(next)),
            "{label}: reused custom-action buttons must stay at the head of card's order",
        );
    }
}

#[test]
fn interleaved_web_a11y_snapshot_and_patch_on_same_mirror_stay_synced() {
    struct State {
        label: &'static str,
        draft: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(320.0, 200.0)
            .child(text(s.label).key("msg").h(24.0))
            .child(
                text_input(&s.draft, crate::tok::type_::BODY)
                    .key("draft")
                    .single_line()
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.draft),
            )
    }

    let mut rt = Runtime::new(
        State { label: "v0", draft: TextEdit::new("") },
        view,
        (320.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("draft", true));
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();

    // 1. Snapshot first, then patch on the same frame: patch must still flush.
    let snap0 = rt.core().web_a11y(&mut mirror).expect("initial snapshot").to_owned();
    assert_eq!(snap0, rt.a11y_json());
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "init-patch-after-snap").is_some());
    assert!(rt.core().web_a11y(&mut mirror).is_none());
    assert!(rt.core().web_a11y_patch(&mut mirror).is_none());

    // 2. Snapshot advances shared stamps; subsequent frame event and patch must stay pending.
    rt.update(|s, _| s.label = "v1");
    rt.frame(0.0);
    let snap1 = rt.core().web_a11y(&mut mirror).expect("snap v1").to_owned();
    assert_eq!(snap1, rt.a11y_json());
    let ev = rt.core().web_a11y_frame_event(&mut mirror, crate::time::now(), false);
    assert!(matches!(ev, super::super::super::schedule::ScheduleEvent::Frame { dirty: true, .. }));
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "patch-v1-after-snap").is_some());
    assert!(rt.core().web_a11y(&mut mirror).is_none());
    assert!(rt.core().web_a11y_patch(&mut mirror).is_none());

    // 3. Patch advances shared stamps; subsequent snapshot must still serialize.
    rt.update(|s, _| s.label = "v2");
    rt.frame(0.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "patch-v2").is_some());
    let snap2 = rt.core().web_a11y(&mut mirror).expect("snap v2 after patch").to_owned();
    assert_eq!(snap2, rt.a11y_json());
    assert!(rt.core().web_a11y(&mut mirror).is_none());
    assert!(rt.core().web_a11y_patch(&mut mirror).is_none());

    // 4. No-op mirror commit (typing in focused field): both stay quiet via Tier 1.
    rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(sync_and_check(&rt, &mut mirror, &mut model, "noop-patch").is_none());
    assert_eq!(mirror.patch.last_stats().tier, 1);
    assert!(rt.core().web_a11y(&mut mirror).is_none());
}

#[test]
fn duplicate_keys_bypass_tier1_and_use_full_fallback() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 100.0).child(text("Only").key("dup").h(20.0))
    }
    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let mut cache = super::MirrorTreeCache::default();
    let mut patch = PatchState::default();
    rt.core().sync_web_a11y_cache(&mut cache);
    assert!(!cache.cur_buf().has_dup_keys);
    assert!(patch.diff_cached(&cache, "ltr", None, ("Text input", "Password input")).is_some());

    // Duplicate the single cached item so both `prev` and `cur` carry `has_dup_keys = true`.
    let first = &cache.cur.items[0];
    let dup = super::CachedItem {
        item: std::rc::Rc::clone(&first.item),
        parent: first.parent,
        key: std::rc::Rc::clone(&first.key),
        flow: first.flow,
        lang: first.lang,
        rev: first.rev,
        owner: first.owner,
        skip_len: first.skip_len,
    };
    cache.cur.items.push(dup);
    cache.cur.build_id = 2;
    cache.unchanged = false;
    cache.update_has_dup_keys(false, false);
    assert!(cache.cur.has_dup_keys);
    let _p1 = patch.diff_cached(&cache, "ltr", None, ("Text input", "Password input"));
    assert_eq!(patch.last_stats().tier, 0);

    // Even when `last_sync_unchanged()` is true, duplicate keys must bypass Tier 1.
    cache.prev_meta = super::PrevMeta { build_id: 2, has_dup_keys: true, items_len: cache.cur.items.len() };
    cache.prev_gaps.clear();
    cache.cur.build_id = 3;
    cache.unchanged = true;
    cache.update_has_dup_keys(true, true);
    assert!(cache.cur.has_dup_keys);
    assert!(patch.diff_cached(&cache, "ltr", None, ("Text input", "Password input")).is_none());
    assert_eq!(patch.last_stats().tier, 0);
}
#[test]
fn modal_open_and_close_masks_background_without_tearing_down_or_rebuilding() {
    struct State {
        modal: bool,
        secret_hidden: bool,
        dlg_label: &'static str,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        let mut list = col().key("list").w_full();
        for i in 0..40 {
            list = list.child(text(format!("Row {i}")).key(format!("r{i}")).font(st).h(20.0));
        }
        let mut secret = el()
            .key("secret-btn")
            .role("button")
            .label("Secret")
            .size(100.0, 24.0)
            .on_press(|_: &mut State| {});
        if s.secret_hidden {
            secret = secret.a11y_hidden();
        }
        let mut root = col()
            .key("root")
            .size(400.0, 500.0)
            .child(col().key("pane").w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false }).child(list))
            .child(el().key("bg-btn").role("button").label("Background").size(100.0, 24.0).on_press(|_: &mut State| {}))
            .child(secret);
        if s.modal {
            root = root.child(
                col()
                    .key("dlg")
                    .role("dialog")
                    .label(s.dlg_label)
                    .size(200.0, 120.0)
                    .modal(true, |s: &mut State| s.modal = false)
                    .child(text("Inside modal").key("dlg-t").font(st).h(20.0)),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State { modal: false, secret_hidden: false, dlg_label: "Confirm" },
        view,
        (400.0, 500.0),
        Env::default(),
    );
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "init");
    assert!(model.masked.is_empty());

    // Open modal and legitimately hide `secret-btn` on the same frame.
    rt.update(|s, _| {
        s.modal = true;
        s.secret_hidden = true;
    });
    rt.frame(0.0);
    let open = sync_and_check(&rt, &mut mirror, &mut model, "open").expect("open patch");
    let open_d: Vec<&str> = open.get("d").and_then(Value::as_array).map_or_else(Vec::new, |a| {
        a.iter().filter_map(Value::as_str).collect()
    });
    assert!(open_d.iter().any(|k| k.ends_with("/secret-btn")), "a11y_hidden node must be deleted: {open_d:?}");
    assert!(!open_d.iter().any(|k| k.ends_with("/pane") || k.ends_with("/bg-btn") || k.contains("/list/r")), "background must stay alive: {open_d:?}");
    let open_m: Vec<&str> = open["m"].as_array().expect("open masked roots").iter().filter_map(Value::as_str).collect();
    assert!(open_m.iter().any(|k| k.ends_with("/pane")), "pane root masked: {open_m:?}");
    assert!(open_m.iter().any(|k| k.ends_with("/bg-btn")), "bg-btn root masked: {open_m:?}");
    assert!(!open_m.iter().any(|k| k.contains("/list/r")), "descendant rows must not be listed in m: {open_m:?}");
    assert!(!open_m.iter().any(|k| k.ends_with("/secret-btn")), "deleted node must not be masked: {open_m:?}");
    let open_u = open["u"].as_array().expect("open upserts");
    assert!(open_u.iter().any(|it| it["p"].as_str().is_some_and(|p| p.ends_with("/dlg")) && it["mo"] == true), "aria-modal preserved: {open_u:?}");
    assert!(!open_u.iter().any(|it| it["p"].as_str().is_some_and(|p| p.ends_with("/pane") || p.contains("/list/r"))), "background not upserted on open: {open_u:?}");
    assert!(!open.get("o").and_then(Value::as_object).is_some_and(|o| o.iter().any(|(k, _)| k.ends_with("/pane"))), "masked pane order untouched on open: {open}");

    // Updating only the modal while open omits `m` (unchanged masked set).
    rt.update(|s, _| s.dlg_label = "Confirm action");
    rt.frame(0.0);
    let stay = sync_and_check(&rt, &mut mirror, &mut model, "stay-open").expect("stay-open patch");
    assert!(stay.get("m").is_none(), "unchanged masked set must be omitted: {stay}");

    // Closing the modal clears `m` without deleting/upserting background rows or reviving `secret-btn`.
    rt.update(|s, _| s.modal = false);
    rt.frame(0.0);
    let close = sync_and_check(&rt, &mut mirror, &mut model, "close").expect("close patch");
    let close_d: Vec<&str> = close["d"].as_array().expect("close deletes").iter().filter_map(Value::as_str).collect();
    assert!(close_d.iter().any(|k| k.ends_with("/dlg")), "modal removed: {close_d:?}");
    assert!(!close_d.iter().any(|k| k.ends_with("/pane") || k.ends_with("/bg-btn")), "background kept: {close_d:?}");
    assert!(close.get("u").and_then(Value::as_array).is_none_or(|a| a.is_empty()), "no background upserts on close: {close}");
    assert_eq!(close["m"], rune_json::json!([]), "close clears masked roots: {close}");
    assert!(!close.get("o").and_then(Value::as_object).is_some_and(|o| o.iter().any(|(k, _)| k.ends_with("/pane"))), "pane order untouched on close: {close}");
    assert!(model.masked.is_empty());
    assert!(!model.nodes.keys().any(|k| k.ends_with("/secret-btn")), "a11y_hidden node stays absent after close");
}

#[test]
fn nested_modals_mask_outer_modal_and_restore_on_close() {
    struct State {
        outer: bool,
        inner: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().key("root").size(400.0, 400.0).child(
            el().key("bg-btn")
                .role("button")
                .label("Background")
                .size(100.0, 24.0)
                .on_press(|_: &mut State| {}),
        );
        if s.outer {
            let mut dlg_a = col()
                .key("dlg-a")
                .role("dialog")
                .label("Outer")
                .size(240.0, 160.0)
                .modal(true, |s: &mut State| s.outer = false)
                .child(
                    el().key("a-btn")
                        .role("button")
                        .label("Outer action")
                        .size(100.0, 24.0)
                        .on_press(|_: &mut State| {}),
                );
            if s.inner {
                dlg_a = dlg_a.child(
                    col()
                        .key("dlg-b")
                        .role("dialog")
                        .label("Inner")
                        .size(160.0, 90.0)
                        .modal(true, |s: &mut State| s.inner = false)
                        .child(
                            el().key("b-btn")
                                .role("button")
                                .label("Inner action")
                                .size(100.0, 24.0)
                                .on_press(|_: &mut State| {}),
                        ),
                );
            }
            root = root.child(dlg_a);
        }
        root
    }

    let keys = |patch: &Value, field: &str| -> Vec<String> {
        patch
            .get(field)
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
    };

    let mut rt = Runtime::new(
        State {
            outer: false,
            inner: false,
        },
        view,
        (400.0, 400.0),
        Env::default(),
    );
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    let _ = sync_and_check(&rt, &mut mirror, &mut model, "init");

    // Open modal A: page background is masked.
    rt.update(|s, _| s.outer = true);
    rt.frame(0.0);
    let open_a = sync_and_check(&rt, &mut mirror, &mut model, "open-a").expect("open-a patch");
    let open_a_m = keys(&open_a, "m");
    assert!(open_a_m.iter().any(|k| k.ends_with("/bg-btn")));
    assert!(!open_a_m.iter().any(|k| k.ends_with("/dlg-a")));

    // Open modal B inside modal A: both page background and modal A are masked (not A's child).
    rt.update(|s, _| s.inner = true);
    rt.frame(0.0);
    let open_b = sync_and_check(&rt, &mut mirror, &mut model, "open-b").expect("open-b patch");
    let open_b_d = keys(&open_b, "d");
    assert!(
        !open_b_d
            .iter()
            .any(|k| k.ends_with("/bg-btn") || k.ends_with("/dlg-a") || k.ends_with("/a-btn")),
        "page background and outer modal must stay alive: {open_b_d:?}"
    );
    let open_b_m = keys(&open_b, "m");
    assert!(open_b_m.iter().any(|k| k.ends_with("/bg-btn")));
    assert!(open_b_m.iter().any(|k| k.ends_with("/dlg-a")));
    assert!(
        !open_b_m
            .iter()
            .any(|k| k.ends_with("/a-btn") || k.ends_with("/dlg-b") || k.ends_with("/b-btn")),
        "only top-most masked roots should be listed: {open_b_m:?}"
    );

    // Close modal B: modal A unmasks without teardown while page background stays masked.
    rt.update(|s, _| s.inner = false);
    rt.frame(0.0);
    let close_b = sync_and_check(&rt, &mut mirror, &mut model, "close-b").expect("close-b patch");
    let close_b_d = keys(&close_b, "d");
    assert!(close_b_d.iter().any(|k| k.ends_with("/dlg-b")));
    assert!(
        !close_b_d
            .iter()
            .any(|k| k.ends_with("/bg-btn") || k.ends_with("/dlg-a") || k.ends_with("/a-btn")),
        "page background and outer modal must stay alive on inner close: {close_b_d:?}"
    );
    let close_b_m = keys(&close_b, "m");
    assert!(close_b_m.iter().any(|k| k.ends_with("/bg-btn")));
    assert!(
        !close_b_m
            .iter()
            .any(|k| k.ends_with("/dlg-a") || k.ends_with("/a-btn")),
        "outer modal must be unmasked after inner close: {close_b_m:?}"
    );

    // Close modal A: page background is restored with empty masked set.
    rt.update(|s, _| s.outer = false);
    rt.frame(0.0);
    let close_a = sync_and_check(&rt, &mut mirror, &mut model, "close-a").expect("close-a patch");
    let close_a_d = keys(&close_a, "d");
    assert!(close_a_d.iter().any(|k| k.ends_with("/dlg-a")));
    assert!(!close_a_d.iter().any(|k| k.ends_with("/bg-btn")));
    assert_eq!(close_a["m"], rune_json::json!([]));
    assert!(model.masked.is_empty());
}
