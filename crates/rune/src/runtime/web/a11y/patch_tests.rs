#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use std::collections::BTreeMap;

use rune_json::Value;

use super::{PatchState, item_key};
use crate::runtime::web_a11y::{A11yFont, A11yItem, A11yMirror, A11yRun, round1};
use crate::{Cx, El, Env, Runtime, ScrollSpec};

/// Reference DOM-like model used to verify that applying incremental patches matches a fresh
/// full rebuild at every step (structure, attributes, relative rects, and transformed bounds).
#[derive(Clone, Debug, Default, PartialEq)]
struct MirrorModel {
    nodes: BTreeMap<String, Value>,
    children: BTreeMap<String, Vec<String>>,
}

impl MirrorModel {
    fn from_full(items: &[A11yItem]) -> Self {
        let mut fresh = PatchState::default();
        let mut model = Self::default();
        if let Some(patch) = fresh.diff(items) {
            model.apply_patch(&patch);
        }
        model
    }

    fn apply_patch(&mut self, patch: &Value) {
        assert_eq!(patch["p"], 1, "patch protocol marker");
        if let Some(removed) = patch.get("d").and_then(Value::as_array) {
            for k in removed {
                let key = k.as_str().expect("removed key string");
                self.nodes.remove(key);
                self.children.remove(key);
                for list in self.children.values_mut() {
                    list.retain(|c| c != key);
                }
            }
        }
        if let Some(upserts) = patch.get("u").and_then(Value::as_array) {
            for item in upserts {
                let key = patch_item_key(item);
                self.nodes.insert(key, item.clone());
            }
        }
        if let Some(orders) = patch.get("o").and_then(Value::as_object) {
            for (parent_key, kids_val) in orders {
                let kids: Vec<String> = kids_val.as_array().expect("child array")
                    .iter()
                    .map(|v| v.as_str().expect("child key").to_owned())
                    .collect();
                // Detach reparented children from any previous parent, matching DOM insertBefore.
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
        assert_eq!(self.children, other.children, "{label}: children mismatch");
        assert_eq!(self.nodes.len(), other.nodes.len(), "{label}: node count mismatch");
        let mut parent_of: BTreeMap<&str, &str> = BTreeMap::new();
        for (pk, kids) in &self.children {
            for k in kids {
                parent_of.insert(k.as_str(), pk.as_str());
            }
        }
        for (key, a_val) in &self.nodes {
            let b_val = other.nodes.get(key).unwrap_or_else(|| panic!("{label}: missing {key}"));
            let p_key = parent_of.get(key.as_str()).copied();
            let sc_of = |nodes: &BTreeMap<String, Value>| {
                p_key
                    .and_then(|pk| nodes.get(pk))
                    .and_then(|v| v.get("sc"))
                    .and_then(Value::as_array)
                    .map(|a| [a[0].as_f64().unwrap(), a[1].as_f64().unwrap()])
            };
            let (a_sc, b_sc) = (sc_of(&self.nodes), sc_of(&other.nodes));
            let strip = |item: &Value, psc: Option<[f64; 2]>| {
                let mut cloned = item.clone();
                let has_sc = cloned.get("sc").is_some();
                if let Some(sv) = cloned.get_mut("sc") {
                    *sv = rune_json::json!([0.0, 0.0]);
                }
                let mut xy = [0.0, 0.0];
                if let Some(arr) = cloned.get_mut("r").and_then(Value::as_array_mut) {
                    xy[0] = arr[0].as_f64().unwrap() - psc.map_or(0.0, |s| s[0]);
                    xy[1] = arr[1].as_f64().unwrap() - psc.map_or(0.0, |s| s[1]);
                    arr[0] = rune_json::json!(0.0);
                    arr[1] = rune_json::json!(0.0);
                }
                (cloned, xy, has_sc)
            };
            let (an, axy, asc) = strip(a_val, a_sc);
            let (bn, bxy, bsc) = strip(b_val, b_sc);
            assert_eq!(asc, bsc, "{label}: sc presence mismatch on {key}");
            assert_eq!(an, bn, "{label}: node mismatch on {key}");
            // `1e-3` allows only `f64` subtraction noise; any `0.1 px` drift fails.
            let tol = if a_sc.is_some() { 1e-3 } else { 0.0 };
            assert!(
                (axy[0] - bxy[0]).abs() <= tol && (axy[1] - bxy[1]).abs() <= tol,
                "{label}: position mismatch on {key}: {axy:?} vs {bxy:?}",
            );
        }
    }

    /// Computes transformed screen-space bounds `[x, y, w, h]` for every node by walking from root
    /// and applying each scroll container's `sc: [tx, ty]` `translate3d(-tx, -ty, 0)`.
    fn screen_bounds(&self) -> BTreeMap<String, [f32; 4]> {
        let mut out = BTreeMap::new();
        self.walk_bounds("", [0.0, 0.0], &mut out);
        out
    }

    fn walk_bounds(&self, parent: &str, origin: [f32; 2], out: &mut BTreeMap<String, [f32; 4]>) {
        let Some(kids) = self.children.get(parent) else { return };
        for key in kids {
            let item = &self.nodes[key];
            let r = item["r"].as_array().unwrap();
            let (rx, ry, rw, rh) = (
                r[0].as_f64().unwrap() as f32,
                r[1].as_f64().unwrap() as f32,
                r[2].as_f64().unwrap() as f32,
                r[3].as_f64().unwrap() as f32,
            );
            let x = round1(origin[0] + rx);
            let y = round1(origin[1] + ry);
            out.insert(key.clone(), [x, y, rw, rh]);
            let mut next_origin = [x, y];
            if let Some(sc) = item.get("sc").and_then(Value::as_array) {
                next_origin[0] -= sc[0].as_f64().unwrap() as f32;
                next_origin[1] -= sc[1].as_f64().unwrap() as f32;
            }
            self.walk_bounds(key, next_origin, out);
        }
    }
}

fn patch_item_key(item: &Value) -> String {
    let kind = item["k"].as_str().unwrap();
    let path = item["p"].as_str().unwrap();
    let tag = match kind {
        "group" => item.get("g").and_then(Value::as_str).unwrap_or("div").to_owned(),
        "heading" => format!("h{}", item.get("l").and_then(Value::as_u64).unwrap_or(2)),
        "button" => "button".to_owned(),
        "link" => "a".to_owned(),
        "image" | "progressbar" | "scroll_x" => "div".to_owned(),
        _ => "p".to_owned(),
    };
    format!("{tag}:{path}")
}

#[test]
fn virtual_scroll_shift_keeps_staying_rows_unmutated_and_non_virtual_commits_stable() {
    let _labels = crate::labels::test_lock();
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = crate::col().key("rows").w_full().growth(crate::el::GrowthSpec::default()).virtual_rows(
            200,
            40.0,
            |_: &(), i| std::borrow::Cow::Owned(format!("m{i}")),
            |_: &(), i| crate::text(format!("Message {i}")).w_full().h(40.0),
        );
        crate::col().w_full().h_full().child(
            crate::col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(rows),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 240.0), Env::new(false, 1.0));
    rt.frame(0.0);
    for _ in 0..8 { rt.frame(1.0 / 60.0); }

    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    let first: Value = rune_json::parse_owned(
        rt.core().web_a11y_patch(&mut mirror).expect("initial patch"),
    ).unwrap();
    model.apply_patch(&first);
    model.assert_canonical_eq(&MirrorModel::from_full(&rt.web_a11y_items()), "initial");
    assert!(rt.core().web_a11y_patch(&mut mirror).is_none(), "idle frame emits no patch");

    let initial_commits = rt.core().commit.commits;
    let initial_non_virtual = rt.core().commit.non_virtual_commits;

    // Scroll far enough to trigger CommitWhy::VIRTUAL window shift while keeping Message 8 mounted.
    rt.wheel(200.0, 120.0, -300.0);
    for _ in 0..10 { rt.frame(1.0 / 60.0); }

    assert!(rt.core().commit.commits > initial_commits, "virtual window shift committed");
    assert_eq!(
        rt.core().commit.non_virtual_commits,
        initial_non_virtual,
        "CommitWhy::VIRTUAL must not increment non_virtual_commits",
    );
    let ev = rt.core().web_a11y_frame_event(&mut mirror, crate::time::now(), false);
    assert!(
        matches!(ev, crate::runtime::web_a11y::schedule::ScheduleEvent::Frame { dirty: true, motion: true, non_virtual_commit: false, .. }),
        "virtual scroll shift frame must report per-frame scroll movement: {ev:?}",
    );

    // Flush once scrolling settles: staying rows must not be re-upserted.
    let settle: Value = rune_json::parse_owned(
        rt.core().web_a11y_patch(&mut mirror).expect("settle patch"),
    ).unwrap();
    let upserts = settle["u"].as_array().expect("settle patch has upserts");
    let scroll_upsert = upserts.iter().find(|it| it.get("sc").is_some()).expect("scroll container updated");
    assert!(scroll_upsert["sc"][1].as_f64().unwrap() > 100.0, "scroll container carries updated translate3d offset");
    assert!(
        !upserts.iter().any(|it| it.get("t").and_then(Value::as_str) == Some("Message 8")),
        "staying row Message 8 must not be upserted on scroll settle: {upserts:?}",
    );

    model.apply_patch(&settle);
    let full_after = rt.web_a11y_items();
    model.assert_canonical_eq(&MirrorModel::from_full(&full_after), "after scroll");

    // Verify staying row's effective screen-space top matches its drawn box.
    let bounds = model.screen_bounds();
    let row8_item = full_after.iter().find(|it| it.text == "Message 8").expect("Message 8 mounted");
    let row8_node = rt.core().tree.find_slot(|n| n.path == row8_item.path).unwrap();
    let drawn = rt.core().drawn_box(row8_node);
    let row8_screen = bounds[&item_key(row8_item)];
    assert!((row8_screen[1] - drawn[1]).abs() <= 0.2, "transformed top {} vs drawn {}", row8_screen[1], drawn[1]);
}

#[test]
fn sticky_header_counter_shifts_while_normal_rows_stay_unmutated() {
    let _labels = crate::labels::test_lock();
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = crate::col().key("list").w_full()
            .child(
                crate::row().key("hdr").w_full().h(30.0).sticky_top(0.0)
                    .child(crate::text("Section A").key("hdr-text").h(30.0)),
            );
        for i in 0..25 {
            list = list.child(crate::text(format!("Row {i}")).key(format!("r{i}")).w_full().h(40.0));
        }
        crate::col().w_full().h_full().child(
            crate::col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);

    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    let first: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).unwrap()).unwrap();
    model.apply_patch(&first);

    // Scroll down 120 px so the sticky header sticks at top=0 while rows scroll up by 120 px.
    rt.update(|_, tx| tx.scroll_to_instant("pane", 0.0, 120.0));
    rt.frame(0.0);

    let patch: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("scroll patch")).unwrap();
    let upserts = patch["u"].as_array().expect("upserts");
    // Only the scroll container and the counter-shifted sticky header text should be upserted;
    // none of the 25 regular rows should be touched.
    assert_eq!(upserts.len(), 2, "expected only scroll container + sticky header upserted, got: {upserts:?}");
    assert!(upserts.iter().any(|it| it.get("sc").is_some()));
    assert!(upserts.iter().any(|it| it.get("t").and_then(Value::as_str) == Some("Section A")));

    model.apply_patch(&patch);
    let full = rt.web_a11y_items();
    model.assert_canonical_eq(&MirrorModel::from_full(&full), "sticky scroll");

    let bounds = model.screen_bounds();
    let hdr_key = item_key(full.iter().find(|it| it.text == "Section A").unwrap());
    let row5_key = item_key(full.iter().find(|it| it.text == "Row 5").unwrap());
    assert!((bounds[&hdr_key][1] - 0.0).abs() <= 0.2, "sticky header stays pinned at top=0: {:?}", bounds[&hdr_key]);
    // Row 5 starts at 30 (header) + 5*40 = 230, minus 120 scroll = 110.
    assert!((bounds[&row5_key][1] - 110.0).abs() <= 0.2, "row 5 screen top should be 110: {:?}", bounds[&row5_key]);
}

fn next_u64(seed: &mut u64) -> u64 {
    let mut x = *seed;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *seed = x;
    x
}

fn make_item(kind: &'static str, path: &str, rect: [f32; 4]) -> A11yItem {
    A11yItem {
        kind,
        path: path.to_owned(),
        rect,
        font_size: 0.0,
        level: None,
        expanded: None,
        text: String::new(),
        runs: Vec::new(),
        tag: None,
        role: None,
        parent: None,
        id: None,
        href: None,
        font: None,
        selectable: false,
        description: String::new(),
        value: String::new(),
        pressed: None,
        selected: None,
        checked: None,
        set: None,
        live: None,
        range: None,
        value_text: String::new(),
        disabled: false,
        disabled_pressable: false,
        busy: false,
        scroll: None,
        aria: Default::default(),
        dir: None,
        lang: None,
        custom_action: None,
        test_id: None,
        secure: false, label_only: false, shaped_width: None, clip_box: None,
    }
}

#[test]
fn differential_random_patch_sequences_match_full_rebuild() {
    let _labels = crate::labels::test_lock();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut state = PatchState::default();
    let mut patched = MirrorModel::default();

    for step in 0..200usize {
        let mut items: Vec<A11yItem> = Vec::new();
        let zoom = [1.0f32, 1.25, 1.5][(next_u64(&mut seed) % 3) as usize];
        let pane_scroll_y = round1(((next_u64(&mut seed) % 50) as f32) * 12.5 * zoom);
        let pane_scroll_x = if next_u64(&mut seed).is_multiple_of(3) { round1(((next_u64(&mut seed) % 20) as f32) * 4.0 * zoom) } else { 0.0 };
        let pane_is_scroll = !next_u64(&mut seed).is_multiple_of(5);

        // Optional transient wrapper container (tests reparenting out of a deleted parent).
        let has_box_a = next_u64(&mut seed).is_multiple_of(2);
        let box_a_idx = if has_box_a {
            let mut g = make_item("group", "#0/box-a", [round1(10.0 * zoom), round1(10.0 * zoom), 300.0, 80.0]);
            g.tag = Some(if next_u64(&mut seed).is_multiple_of(2) { "section" } else { "div" });
            g.role = (g.tag == Some("div")).then_some("group");
            g.text = "Box A".into();
            items.push(g);
            Some(items.len() - 1)
        } else {
            None
        };

        // Scrollable (or temporarily non-scrollable) virtual pane.
        let mut pane = make_item("group", "#0/pane", [0.0, round1(100.0 * zoom), round1(400.0 * zoom), round1(300.0 * zoom)]);
        pane.tag = Some("div");
        if pane_is_scroll {
            pane.scroll = Some([pane_scroll_x, pane_scroll_y]);
        }
        items.push(pane);
        let pane_idx = items.len() - 1;

        // Sticky header counter-shifted inside the pane.
        if !next_u64(&mut seed).is_multiple_of(4) {
            let mut hdr = make_item(
                "heading",
                "#0/pane/sticky",
                [0.0, round1(100.0 * zoom + if pane_is_scroll { pane_scroll_y } else { 0.0 }), 300.0, 28.0],
            );
            hdr.level = Some(((next_u64(&mut seed) % 3) + 1) as u32);
            hdr.text = format!("Sticky {}", step % 4);
            hdr.parent = Some(pane_idx);
            items.push(hdr);
        }

        // Virtualized window of rows with randomized start/len and occasional reordering.
        let start = (next_u64(&mut seed) % 12) as usize;
        let len = (next_u64(&mut seed) % 8) as usize;
        let mut row_ids: Vec<usize> = (start..start + len).collect();
        if row_ids.len() >= 2 && next_u64(&mut seed).is_multiple_of(3) {
            let a = (next_u64(&mut seed) as usize) % row_ids.len();
            let b = (next_u64(&mut seed) as usize) % row_ids.len();
            row_ids.swap(a, b);
        }
        for r in row_ids {
            let mut row = make_item(
                "text",
                &format!("#0/pane/r{r}"),
                [round1(8.0 * zoom), round1((140.0 + r as f32 * 36.0) * zoom), round1(360.0 * zoom), round1(32.0 * zoom)],
            );
            row.parent = Some(pane_idx);
            row.font_size = round1(14.0 * zoom);
            row.font = Some(A11yFont {
                family: "sans".into(),
                weight: 400.0,
                line_height: round1(18.0 * zoom),
                tracking: 0.0,
                italic: false,
                align: "start",
                text_transform: None,
            });
            if r % 3 == 0 {
                row.runs = vec![
                    A11yRun { text: format!("Row {r} "), href: None, path: None, link: None, description: None, rect: None, lang: None, mark: false, shaped_width: None, soft_wrap_slack: None, sep_before: false },
                    A11yRun {
                        text: "link".into(),
                        href: Some("https://example.com".into()),
                        path: Some(row.path.clone()),
                        link: Some(0),
                        description: next_u64(&mut seed).is_multiple_of(2).then(|| "Open link".into()),
                        rect: None, lang: None, mark: false, shaped_width: None, soft_wrap_slack: None, sep_before: false,
                    },
                ];
            } else {
                row.text = format!("Row {r} v{}", if next_u64(&mut seed).is_multiple_of(4) { step } else { 0 });
            }
            items.push(row);
        }

        // Morphing node that changes tag, kind, and parent across steps.
        let morph_parent = match (next_u64(&mut seed) % 3, box_a_idx) {
            (0, Some(idx)) => Some(idx),
            (1, _) => Some(pane_idx),
            _ => None,
        };
        let morph_rect = [round1(12.0 * zoom), round1(120.0 * zoom), 120.0, 28.0];
        let morph = match next_u64(&mut seed) % 5 {
            0 => {
                let mut it = make_item("button", "#0/morph", morph_rect);
                it.text = "Preset".into();
                it.role = Some("combobox");
                it.expanded = Some(next_u64(&mut seed).is_multiple_of(2));
                it.value = format!("Opt {}", next_u64(&mut seed) % 3);
                it
            }
            1 => {
                let mut it = make_item("heading", "#0/morph", morph_rect);
                it.level = Some(if next_u64(&mut seed).is_multiple_of(2) { 2 } else { 4 });
                it.text = "Title".into();
                it
            }
            2 => {
                let mut it = make_item("text", "#0/morph", morph_rect);
                it.role = Some("status");
                it.live = Some("polite");
                it.text = format!("Saved {}", step % 3);
                it
            }
            3 => {
                let mut it = make_item("progressbar", "#0/morph", morph_rect);
                it.role = Some("progressbar");
                it.text = "Upload".into();
                it.range = Some([0.0, 1.0, 0.5]);
                it.value_text = "50%".into();
                it
            }
            _ => {
                let mut it = make_item("image", "#0/morph", morph_rect);
                it.text = "Logo".into();
                it
            }
        };
        let mut morph = morph;
        morph.parent = morph_parent;
        items.push(morph);

        if let Some(patch) = state.diff(&items) {
            patched.apply_patch(&patch);
        }
        let full = MirrorModel::from_full(&items);
        patched.assert_canonical_eq(&full, &format!("step {step}"));
        let (pb, fb) = (patched.screen_bounds(), full.screen_bounds());
        assert_eq!(pb.len(), fb.len(), "step {step}: screen bounds count mismatch");
        for (k, pr) in &pb {
            let fr = &fb[k];
            assert!(
                (pr[0] - fr[0]).abs() <= 1e-3 && (pr[1] - fr[1]).abs() <= 1e-3 && pr[2] == fr[2] && pr[3] == fr[3],
                "step {step}: screen bounds diverged on {k}: {pr:?} vs {fr:?}",
            );
        }
    }
}

#[test]
fn web_mirror_focus_and_export_expose_feed_role_and_virtual_article_set_positions() {
    struct State {
        role: &'static str,
        count: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        crate::col().w_full().h_full().child(
            crate::col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
                crate::col().key("rows").role(s.role).label("Activity").w_full()
                    .growth(crate::el::GrowthSpec::default())
                    .virtual_rows(
                        s.count,
                        40.0,
                        |_: &State, i| std::borrow::Cow::Owned(format!("row-{i}")),
                        |_: &State, i| {
                            crate::el().role("article").label(format!("Row {i}")).focusable(true).w_full().h(40.0)
                        },
                    ),
            ),
        )
    }

    let mut rt = Runtime::new(State { role: "log", count: 400 }, view, (400.0, 240.0), Env::new(false, 1.0));
    rt.frame(0.0);
    for _ in 0..4 { rt.frame(1.0 / 60.0); }

    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    let first: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("initial patch")).unwrap();
    model.apply_patch(&first);
    let items = rt.web_a11y_items();
    model.assert_canonical_eq(&MirrorModel::from_full(&items), "items");

    let log_item = items.iter().find(|it| it.id.as_deref() == Some("rows")).expect("log container");
    assert_eq!((log_item.tag, log_item.role, log_item.live, log_item.set), (Some("div"), Some("log"), Some("polite"), None));
    let row0 = items.iter().find(|it| it.id.as_deref() == Some("row-0")).expect("first article");
    assert_eq!((row0.tag, row0.role, row0.set), (Some("article"), None, Some((1, Some(400)))));

    // Focusing an article gives the focus proxy role="article" and [pos, size].
    rt.update(|_, tx| tx.focus("row-0", true));
    rt.frame(1.0 / 60.0);
    let focus: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("article focus")).unwrap();
    assert_eq!((&focus["o"], &focus["t"], &focus["n"]), (&rune_json::json!("article"), &rune_json::json!("Row 0"), &rune_json::json!([1, 400])));

    // Switching to role("feed") and growing the list updates container role and article set sizes.
    rt.update(|s, _| {
        s.role = "feed";
        s.count = 405;
    });
    rt.frame(1.0 / 60.0);
    let update: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("feed patch")).unwrap();
    model.apply_patch(&update);
    let after = rt.web_a11y_items();
    model.assert_canonical_eq(&MirrorModel::from_full(&after), "after");
    let feed_item = after.iter().find(|it| it.id.as_deref() == Some("rows")).expect("feed container");
    assert_eq!((feed_item.tag, feed_item.role, feed_item.live, feed_item.set), (Some("div"), Some("feed"), None, None));
    let row0_after = after.iter().find(|it| it.id.as_deref() == Some("row-0")).expect("first article after");
    assert_eq!(row0_after.set, Some((1, Some(405))));

    let focus_after: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("updated article focus")).unwrap();
    assert_eq!((&focus_after["o"], &focus_after["n"]), (&rune_json::json!("article"), &rune_json::json!([1, 405])));

    // Static HTML export emits <div id="rows" role="feed" aria-label="Activity">.
    let exported = rt.core().export_nodes();
    let feed_export = exported.iter().find(|n| n.attrs.contains(r#"id="rows""#)).expect("exported feed");
    assert_eq!(feed_export.tag, "div");
    assert!(feed_export.attrs.contains(r#"role="feed""#), "exported feed attrs: {}", feed_export.attrs);
}

#[test]
fn web_mirror_and_focus_expose_virtual_row_set_pos_dividers_unknown_size_and_eager_virtualize() {
    struct State {
        known_total: bool,
        prepended: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        // [heading, article, article, heading, article] (+ prepended [heading, article] when s.prepended)
        let rows: Vec<(&str, bool)> = if s.prepended {
            vec![("hp", false), ("ap", true), ("h0", false), ("a1", true), ("a2", true), ("h3", false), ("a4", true)]
        } else {
            vec![("h0", false), ("a1", true), ("a2", true), ("h3", false), ("a4", true)]
        };
        let total = rows.iter().filter(|r| r.1).count();
        let mut ord = 0usize;
        let positions: Vec<Option<(usize, Option<usize>)>> = rows
            .iter()
            .map(|&(_, is_item)| {
                if !is_item { return None; }
                ord += 1;
                Some((ord, s.known_total.then_some(total)))
            })
            .collect();
        let keys: Vec<String> = rows.iter().map(|r| r.0.to_owned()).collect();
        let flags: Vec<bool> = rows.iter().map(|r| r.1).collect();
        crate::col().w_full().h_full().child(
            crate::col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
                crate::col().key("feed").role("feed").label("Feed").w_full()
                    .growth(crate::el::GrowthSpec::default())
                    .virtual_rows(
                        keys.len(),
                        40.0,
                        move |_: &State, i| std::borrow::Cow::Owned(keys[i].clone()),
                        move |_: &State, i| {
                            if flags[i] {
                                crate::el().role("article").label(format!("Article {i}")).focusable(true).w_full().h(40.0)
                            } else {
                                crate::text(format!("Heading {i}")).role("heading").w_full().h(40.0)
                            }
                        },
                    )
                    .virtual_row_set_pos(move |i| positions.get(i).copied().flatten()),
            ),
        )
    }

    let mut rt = Runtime::new(State { known_total: false, prepended: false }, view, (400.0, 320.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    let first: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("initial patch")).unwrap();
    model.apply_patch(&first);
    let items = rt.web_a11y_items();
    model.assert_canonical_eq(&MirrorModel::from_full(&items), "items");

    // Unknown total maps to Some((pos, None)) in A11yItem and [pos, -1] in patch JSON.
    let a1 = items.iter().find(|it| it.id.as_deref() == Some("a1")).expect("a1");
    let a4 = items.iter().find(|it| it.id.as_deref() == Some("a4")).expect("a4");
    assert_eq!(a1.set, Some((1, None)));
    assert_eq!(a4.set, Some((3, None)));
    assert_eq!(a1.to_json()["n"], rune_json::json!([1, -1]));
    assert_eq!(a4.to_json()["n"], rune_json::json!([3, -1]));
    let h0 = items.iter().find(|it| it.path.ends_with("/h0")).expect("h0");
    assert_eq!(h0.set, None);

    // Focusing a1 with unknown total emits "n": [1, -1] on the focus proxy.
    rt.update(|_, tx| tx.focus("a1", true));
    rt.frame(1.0 / 60.0);
    let focus: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("focus proxy")).unwrap();
    assert_eq!((&focus["o"], &focus["n"]), (&rune_json::json!("article"), &rune_json::json!([1, -1])));

    // Prepending + revealing known total updates patch and focus proxy to [2, 4].
    rt.update(|s, _| { s.prepended = true; s.known_total = true; });
    rt.frame(1.0 / 60.0);
    let patch: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("updated patch")).unwrap();
    model.apply_patch(&patch);
    let after = rt.web_a11y_items();
    model.assert_canonical_eq(&MirrorModel::from_full(&after), "after");
    assert_eq!(after.iter().find(|it| it.id.as_deref() == Some("ap")).unwrap().set, Some((1, Some(4))));
    assert_eq!(after.iter().find(|it| it.id.as_deref() == Some("a1")).unwrap().set, Some((2, Some(4))));
    assert_eq!(after.iter().find(|it| it.id.as_deref() == Some("a4")).unwrap().set, Some((4, Some(4))));
    let focus_after: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("updated focus")).unwrap();
    assert_eq!(focus_after["n"], rune_json::json!([2, 4]));

    // Eager El::virtualize automatically excludes heading rows in the web mirror too.
    fn eager_view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().w_full().h_full().child(
            crate::col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
                crate::col().key("feed").role("feed").label("Feed").w_full()
                    .growth(crate::el::GrowthSpec::default())
                    .virtualize(40.0)
                    .children(vec![
                        crate::text("Date 1").key("h0").role("heading").w_full().h(40.0),
                        crate::el().key("a1").role("article").label("One").w_full().h(40.0),
                        crate::text("Date 2").key("h2").role("heading").w_full().h(40.0),
                        crate::el().key("a3").role("article").label("Two").w_full().h(40.0),
                    ]),
            ),
        )
    }
    let mut ert = Runtime::new((), eager_view, (400.0, 240.0), Env::new(false, 1.0));
    ert.frame(0.0);
    ert.frame(1.0 / 60.0);
    let eitems = ert.web_a11y_items();
    assert_eq!(eitems.iter().find(|it| it.id.as_deref() == Some("a1")).unwrap().set, Some((1, Some(2))));
    assert_eq!(eitems.iter().find(|it| it.id.as_deref() == Some("a3")).unwrap().set, Some((2, Some(2))));
    assert_eq!(eitems.iter().find(|it| it.path.ends_with("/h0")).unwrap().set, None);
}

#[test]
fn duplicate_key_matching_previous_final_value_emits_no_spurious_upsert() {
    let _labels = crate::labels::test_lock();
    let mut state = PatchState::default();
    let mut final_item = make_item("text", "#0/dup", [10.0, 20.0, 100.0, 20.0]);
    final_item.text = "Final".into();
    assert!(state.diff(&[final_item.clone()]).is_some());

    // Next frame emits a stale earlier duplicate followed by the exact same final item:
    // PatchState deduplicates keys before diffing against `self.sent`, so zero patch is emitted.
    let mut stale_dup = make_item("text", "#0/dup", [10.0, 20.0, 100.0, 20.0]);
    stale_dup.text = "Intermediate".into();
    assert!(
        state.diff(&[stale_dup, final_item]).is_none(),
        "unchanged final duplicate key must not emit a spurious upsert",
    );
}

#[test]
fn virtual_rows_prepend_and_above_viewport_expand_rebase_scroll_origin() {
    let _labels = crate::labels::test_lock();
    struct Row {
        id: usize,
        h: f32,
    }
    struct S {
        rows: Vec<Row>,
        version: u64,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let rows = crate::col()
            .key("rows")
            .w_full()
            .growth(crate::el::GrowthSpec::default())
            .instant_changes()
            .virtual_rows_version(s.version)
            .virtual_overscan(1.5, 0.5)
            .virtual_rows(
                s.rows.len(),
                40.0,
                |s: &S, i| std::borrow::Cow::Owned(format!("m{}", s.rows[i].id)),
                |s: &S, i| {
                    let r = &s.rows[i];
                    crate::text(format!("Message {}", r.id)).w_full().h(r.h)
                },
            );
        crate::col().w_full().h_full().child(
            crate::col()
                .key("pane")
                .w_full()
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(rows),
        )
    }

    let initial_rows = (100..300).map(|id| Row { id, h: 40.0 }).collect();
    let mut rt = Runtime::new(S { rows: initial_rows, version: 0 }, view, (400.0, 240.0), Env::new(true, 1.0));
    let settle = |rt: &mut Runtime<S>| {
        rt.frame(0.0);
        for _ in 0..8 {
            rt.frame(1.0 / 60.0);
        }
    };
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_to_instant("pane", 0.0, 4000.0));
    settle(&mut rt);

    let mut mirror = A11yMirror::default();
    let mut model = MirrorModel::default();
    let first: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("initial")).unwrap();
    model.apply_patch(&first);
    let full0 = rt.web_a11y_items();
    let pane_key = item_key(full0.iter().find(|it| it.scroll.is_some()).expect("pane"));
    assert_eq!(mirror.patch.scroll_origin(&pane_key), None);

    // 1. Prepend 50 older rows (2,000 px) while anchored at Message 200 (y = 4000).
    rt.update(|s, tx| {
        tx.instant();
        let mut next: Vec<Row> = (50..100).map(|id| Row { id, h: 40.0 }).collect();
        next.append(&mut s.rows);
        s.rows = next;
        s.version += 1;
    });
    settle(&mut rt);
    if let Some(raw) = rt.core().web_a11y_patch(&mut mirror) {
        let patch: Value = rune_json::parse_owned(raw).unwrap();
        if let Some(us) = patch.get("u").and_then(Value::as_array) {
            assert!(
                !us.iter().any(|it| matches!(it.get("t").and_then(Value::as_str), Some("Message 200" | "Message 201"))),
                "staying rows must not be re-upserted on anchored prepend: {us:?}",
            );
            assert!(
                !us.iter().any(|it| it.get("sc").is_some()),
                "scroller sc must be omitted when delta_sc == delta_row: {us:?}",
            );
        }
        model.apply_patch(&patch);
    }
    let base_after_prepend = mirror.patch.scroll_origin(&pane_key).expect("rebased after prepend");
    assert!((base_after_prepend[1] - 2000.0).abs() <= 0.2, "got {base_after_prepend:?}");
    let full_pre = rt.web_a11y_items();
    model.assert_canonical_eq(&MirrorModel::from_full(&full_pre), "after prepend");

    // 2. Expand row 199 (immediately above the anchored viewport top) while row 198 stays
    // mounted and unshifted in content space (so row 198 must be re-emitted under the new base).
    let (expand_id, above_id) = (199usize, 198usize);
    rt.update(|s, tx| {
        tx.instant();
        s.rows.iter_mut().find(|r| r.id == expand_id).unwrap().h = 120.0;
        s.version += 1;
    });
    settle(&mut rt);
    let exp_patch: Value = rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("expand patch")).unwrap();
    let exp_us = exp_patch["u"].as_array().expect("upserts");
    let exp_label = format!("Message {expand_id}");
    let above_label = format!("Message {above_id}");
    assert!(exp_us.iter().any(|it| it.get("t").and_then(Value::as_str) == Some(exp_label.as_str())));
    assert!(exp_us.iter().any(|it| it.get("t").and_then(Value::as_str) == Some(above_label.as_str())));
    assert!(
        !exp_us.iter().any(|it| matches!(it.get("t").and_then(Value::as_str), Some("Message 200" | "Message 201"))),
        "rows below expanded overscan row must stay un-upserted: {exp_us:?}",
    );
    model.apply_patch(&exp_patch);
    let base_after_expand = mirror.patch.scroll_origin(&pane_key).expect("rebased after expand");
    assert!((base_after_expand[1] - 2080.0).abs() <= 0.2, "got {base_after_expand:?}");
    model.assert_canonical_eq(&MirrorModel::from_full(&rt.web_a11y_items()), "after expand");

    // 3. Subsequent normal scroll preserves `base`, and returning to top stays exact.
    rt.update(|_, tx| tx.scroll_to_instant("pane", 0.0, 6500.0));
    settle(&mut rt);
    if let Some(raw) = rt.core().web_a11y_patch(&mut mirror) {
        model.apply_patch(&rune_json::parse_owned(raw).unwrap());
    }
    assert_eq!(mirror.patch.scroll_origin(&pane_key), Some(base_after_expand));
    model.assert_canonical_eq(&MirrorModel::from_full(&rt.web_a11y_items()), "after normal scroll");

    rt.update(|_, tx| tx.scroll_to_instant("pane", 0.0, 0.0));
    settle(&mut rt);
    if let Some(raw) = rt.core().web_a11y_patch(&mut mirror) {
        model.apply_patch(&rune_json::parse_owned(raw).unwrap());
    }
    model.assert_canonical_eq(&MirrorModel::from_full(&rt.web_a11y_items()), "after return to top");
}

#[test]
fn scroll_origin_rebase_nested_grandchildren_sticky_simultaneous_and_cleanup() {
    let _labels = crate::labels::test_lock();
    let build = |outer_sc: f32, outer_y: f32, sticky_y: f32, inner_sc: Option<f32>, inner_y: f32| {
        let mut items = Vec::new();
        let mut outer = make_item("group", "#0/outer", [0.0, 0.0, 400.0, 300.0]);
        outer.tag = Some("div");
        outer.scroll = Some([0.0, outer_sc]);
        items.push(outer);
        let mut hdr = make_item("text", "#0/outer/hdr", [0.0, sticky_y, 400.0, 30.0]);
        hdr.text = "Sticky".into();
        hdr.parent = Some(0);
        items.push(hdr);
        for k in 0..4usize {
            let mut r = make_item("text", &format!("#0/outer/r{k}"), [0.0, outer_y + 40.0 + k as f32 * 40.0, 400.0, 40.0]);
            r.text = format!("Outer {k}");
            r.parent = Some(0);
            items.push(r);
        }
        let mut li = make_item("group", "#0/outer/li", [0.0, outer_y + 200.0, 400.0, 40.0]);
        li.tag = Some("li");
        li.parent = Some(0);
        let li_idx = items.len();
        items.push(li);
        let mut gc = make_item("text", "#0/outer/li/gc", [12.0, outer_y + 208.0, 200.0, 24.0]);
        gc.text = "Grandchild".into();
        gc.parent = Some(li_idx);
        items.push(gc);
        let mut inner = make_item("group", "#0/outer/inner", [0.0, outer_y + 260.0, 400.0, 120.0]);
        inner.tag = Some("div");
        inner.scroll = inner_sc.map(|y| [0.0, y]);
        inner.parent = Some(0);
        let inner_idx = items.len();
        items.push(inner);
        for k in 0..3usize {
            let mut r = make_item("text", &format!("#0/outer/inner/i{k}"), [0.0, outer_y + inner_y + k as f32 * 30.0, 400.0, 30.0]);
            r.text = format!("Inner {k}");
            r.parent = Some(inner_idx);
            items.push(r);
        }
        items
    };

    let mut state = PatchState::default();
    let mut model = MirrorModel::default();
    let f1 = build(1000.0, 1000.0, 1000.0, Some(500.0), 500.0);
    model.apply_patch(&state.diff(&f1).unwrap());
    model.assert_canonical_eq(&MirrorModel::from_full(&f1), "f1");

    // Anchored prepend (+400) on outer: zero patch, nested inner origin untouched.
    let f2 = build(1400.0, 1400.0, 1400.0, Some(500.0), 500.0);
    assert!(state.diff(&f2).is_none(), "pure anchored prepend must emit no patch");
    assert_eq!(state.scroll_origin("div:#0/outer"), Some([0.0, 400.0]));
    assert_eq!(state.scroll_origin("div:#0/outer/inner"), None);
    model.assert_canonical_eq(&MirrorModel::from_full(&f2), "f2");

    // Simultaneous scroll (+120) + prepend (+200): delta_sc = +320, rows shift +200, sticky +320.
    let f3 = build(1720.0, 1600.0, 1720.0, Some(500.0), 500.0);
    let p3 = state.diff(&f3).expect("f3 patch");
    let u3 = p3["u"].as_array().unwrap();
    let u3_paths: Vec<&str> = u3.iter().map(|v| v["p"].as_str().unwrap()).collect();
    assert_eq!(u3_paths, vec!["#0/outer", "#0/outer/hdr"]);
    assert_eq!(state.scroll_origin("div:#0/outer"), Some([0.0, 600.0]));
    model.apply_patch(&p3);
    assert!((model.screen_bounds()["p:#0/outer/hdr"][1] - 0.0).abs() <= 0.15);
    model.assert_canonical_eq(&MirrorModel::from_full(&f3), "f3");

    // Independent anchored prepend (+300) on nested inner scroller.
    let f4 = build(1720.0, 1600.0, 1720.0, Some(800.0), 800.0);
    assert!(state.diff(&f4).is_none(), "inner anchored prepend must emit no patch");
    assert_eq!(state.scroll_origin("div:#0/outer"), Some([0.0, 600.0]));
    assert_eq!(state.scroll_origin("div:#0/outer/inner"), Some([0.0, 300.0]));
    model.assert_canonical_eq(&MirrorModel::from_full(&f4), "f4");

    // Toggling `scroll` off on inner clears its origin and restores unshifted child rects.
    let f5 = build(1720.0, 1600.0, 1720.0, None, 800.0);
    let p5 = state.diff(&f5).expect("f5 patch");
    assert_eq!(state.scroll_origin("div:#0/outer/inner"), None);
    model.apply_patch(&p5);
    model.assert_canonical_eq(&MirrorModel::from_full(&f5), "f5");

    // Removing outer clears its origin.
    let p6 = state.diff(&[]).expect("f6 clear patch");
    assert_eq!(state.scroll_origin("div:#0/outer"), None);
    model.apply_patch(&p6);
    model.assert_canonical_eq(&MirrorModel::from_full(&[]), "f6");
}

#[test]
fn scroll_origin_normal_scroll_skips_reused_rows_and_sticky_pairs() {
    let _labels = crate::labels::test_lock();
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = crate::col()
            .key("list")
            .w_full()
            .child(crate::row().key("h1").w_full().h(30.0).sticky_top(0.0).child(crate::text("H1").h(30.0)))
            .child(crate::row().key("h2").w_full().h(30.0).sticky_top(30.0).child(crate::text("H2").h(30.0)));
        for i in 0..80 {
            list = list.child(crate::text(format!("Row {i}")).key(format!("r{i}")).w_full().h(40.0));
        }
        crate::col().w_full().h_full().child(
            crate::col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list),
        )
    }
    let mut rt = Runtime::new((), view, (400.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let _ = rt.core().web_a11y_patch(&mut mirror).expect("init");
    let pane_key = item_key(rt.web_a11y_items().iter().find(|it| it.scroll.is_some()).unwrap());

    rt.update(|_, tx| tx.scroll_to_instant("pane", 0.0, 120.0));
    rt.frame(0.0);
    let _ = rt.core().web_a11y_patch(&mut mirror).expect("scroll");
    let ps = mirror.patch.last_stats();
    assert!(ps.origin_children_probed <= 4, "must skip reused rows on normal scroll: {ps:?}");
    assert_eq!(mirror.patch.scroll_origin(&pane_key), None, "2 sticky headers must not rebase 80 rows");

    // Pure scroll without sticky headers probes zero direct children.
    fn plain_view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = crate::col().key("list").w_full();
        for i in 0..80 { list = list.child(crate::text(format!("P{i}")).key(format!("p{i}")).w_full().h(40.0)); }
        crate::col().w_full().h_full().child(crate::col().key("pane").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list))
    }
    let mut prt = Runtime::new((), plain_view, (400.0, 240.0), Env::new(true, 1.0));
    prt.frame(0.0);
    let mut pm = A11yMirror::default();
    let _ = prt.core().web_a11y_patch(&mut pm);
    prt.update(|_, tx| tx.scroll_to_instant("pane", 0.0, 120.0));
    prt.frame(0.0);
    let _ = prt.core().web_a11y_patch(&mut pm);
    assert_eq!(pm.patch.last_stats().origin_children_probed, 0);
}

#[test]
fn scroll_origin_f64_precision_and_candidate_overcount() {
    let _labels = crate::labels::test_lock();
    let make = |py: f32, sy: f32, ys: &[f32]| {
        let mut items = Vec::with_capacity(ys.len() + 1);
        let mut p = make_item("group", "#0/p", [0.0, py, 400.0, 200.0]);
        p.tag = Some("div");
        p.scroll = Some([0.0, sy]);
        items.push(p);
        for (i, &y) in ys.iter().enumerate() {
            let mut c = make_item("text", &format!("#0/p/r{i}"), [0.0, y, 400.0, 20.0]);
            c.text = format!("R{i}");
            c.parent = Some(0);
            items.push(c);
        }
        items
    };

    // High-magnitude counterexample: py=0.1, cy=500040.2, sy=500000.2 -> base=-600000 rejected
    // (|sy - base| > 524_288), while base=+500000.0 keeps exact 40.0 screen Y.
    let (mut st, mut m) = (PatchState::default(), MirrorModel::default());
    let f0 = make(0.1, 1_100_000.2, &[1_100_040.2, 1_100_080.2, 1_100_120.2]);
    m.apply_patch(&st.diff(&f0).unwrap());
    let f1 = make(0.1, 500_000.2, &[500_040.2, 500_080.2, 500_120.2]);
    if let Some(p) = st.diff(&f1) { m.apply_patch(&p); }
    assert_eq!(st.scroll_origin("div:#0/p"), None);
    assert!((m.screen_bounds()["p:#0/p/r0"][1] - 40.0).abs() <= 0.11);

    let (mut st2, mut m2) = (PatchState::default(), MirrorModel::default());
    let g0 = make(0.1, 0.2, &[40.2, 80.2, 120.2]);
    m2.apply_patch(&st2.diff(&g0).unwrap());
    let g1 = make(0.1, 500_000.2, &[500_040.2, 500_080.2, 500_120.2]);
    if let Some(p) = st2.diff(&g1) { m2.apply_patch(&p); }
    assert_eq!(st2.scroll_origin("div:#0/p"), Some([0.0, 500_000.0]));
    assert!((m2.screen_bounds()["p:#0/p/r0"][1] - 40.0).abs() <= 0.01);

    // Overcount guard: prev_y=40.2 -> cy=600040.1 (single mismatched child among 1 shifted + 2 same).
    let (mut st3, mut m3) = (PatchState::default(), MirrorModel::default());
    let h0 = make(0.0, 0.0, &[40.2, 80.0, 120.0]);
    m3.apply_patch(&st3.diff(&h0).unwrap());
    let h1 = make(0.0, 100.0, &[600_040.1, 80.0, 120.0]);
    if let Some(p) = st3.diff(&h1) { m3.apply_patch(&p); }
    assert_eq!(st3.scroll_origin("div:#0/p"), None);
    m3.assert_canonical_eq(&MirrorModel::from_full(&h1), "overcount");

    // Existing base=-500000 with py=sy=0: newly mounted cy=550000.2 must reset base (not emit 550000.3).
    let (mut st4, mut m4) = (PatchState::default(), MirrorModel::default());
    m4.apply_patch(&st4.diff(&make(0.0, 500_000.0, &[500_040.0, 500_080.0, 500_120.0])).unwrap());
    if let Some(p) = st4.diff(&make(0.0, 0.0, &[40.0, 80.0, 120.0])) { m4.apply_patch(&p); }
    assert_eq!(st4.scroll_origin("div:#0/p"), Some([0.0, -500_000.0]));
    let e2 = make(0.0, 0.0, &[40.0, 80.0, 120.0, 550_000.2]);
    m4.apply_patch(&st4.diff(&e2).expect("reset patch"));
    assert_eq!(st4.scroll_origin("div:#0/p"), None);
    m4.assert_canonical_eq(&MirrorModel::from_full(&e2), "existing-base-child-overflow");
}