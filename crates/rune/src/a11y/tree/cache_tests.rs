//! Deterministic unit tests for the incremental accessibility walk cache (`a11y/tree/cache.rs`,
//! issue #4390):
//! 1. Editing 1 leaf in a large tree skips rehashing and re-walking unchanged sibling subtrees
//!    (both with `memo` reuse and without `memo` via `keep_epoch`).
//! 2. Mutating text, `label` (including `a11y_repeats_control`), `a11y_value`, `a11y_replace` /
//!    `a11y_exclude` (#4357), `expanded`, `checked`, `role` (including static `separator` #4356),
//!    `focus_selected` / `a11y_selected`, `focus` (including `focus_only`, read-only input focus,
//!    and `a11y_focused` proxy focus), child order, `live_region` (including modal mute/unmute
//!    and `Tx::announce` #4430), scroll bounds (`scrolled_only` + commit + sticky + `a11y_clip`),
//!    relations (`labelled_by`, `described_by`, `controls`, `owns`, `active_descendant`),
//!    inherited ancestor states, `position_in_set` / `set_size` associativity, and exiting tails
//!    all invalidate accurately and produce identical AccessKit `TreeUpdate` nodes and focus to a
//!    fresh full walk.

#[allow(unused_imports)]
use crate::a11y::a11y_ext::*;
use rune_a11y::{Live, Node, NodeId, Role, Toggled, TreeUpdate};
use rune_core::fx::{FxHashMap, FxHashSet};

use super::ANNOUNCER;
use crate::edit::{Key, TextEdit};
use crate::{
    AccessibilityLink, Cx, El, Env, Link, Live as LiveValue, LiveRegion, LiveText, Runtime,
    ScrollSpec, Transition, Tx, col, el, memo, row, text, text_input, tok,
};

#[derive(Default)]
struct TreeMirror {
    root: Option<NodeId>,
    nodes: FxHashMap<NodeId, Node>,
    focus: Option<NodeId>,
}

impl TreeMirror {
    fn apply(&mut self, update: TreeUpdate) {
        self.focus = Some(update.focus);
        if let Some(info) = update.tree {
            self.root = Some(info.root);
            self.nodes.clear();
        }
        for (id, node) in update.nodes {
            self.nodes.insert(id, node);
        }
        let mut live = FxHashSet::default();
        let mut stack: Vec<NodeId> = self.root.into_iter().collect();
        while let Some(id) = stack.pop() {
            if !live.insert(id) {
                continue;
            }
            if let Some(node) = self.nodes.get(&id) {
                stack.extend(node.children().iter().copied());
            }
        }
        self.nodes.retain(|id, _| live.contains(id));
    }

    fn by_key(&self, key: &str) -> Option<(NodeId, &Node)> {
        self.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .map(|(id, n)| (*id, n))
    }

    fn assert_matches_full<S: 'static>(&self, rt: &Runtime<S>, context: &str) {
        let whole = rt.accessibility_tree();
        assert_eq!(
            self.nodes.len(),
            whole.nodes.len(),
            "{context}: mirror node count diverged from full accessibility_tree()"
        );
        for (id, expected) in &whole.nodes {
            let actual = self.nodes.get(id);
            assert_eq!(
                actual,
                Some(expected),
                "{context}: node {id:?} (key={:?}) diverged from full walk",
                expected.author_id()
            );
        }
        assert_eq!(
            self.focus,
            Some(whole.focus),
            "{context}: focus diverged from full walk"
        );
    }
}

fn activate_mirror<S: 'static>(rt: &mut Runtime<S>) -> (AccessibilityLink, TreeMirror) {
    let mut link = AccessibilityLink::new();
    link.activate();
    let mut mirror = TreeMirror::default();
    let initial = link.service(rt, "Window").expect("initial full TreeUpdate");
    mirror.apply(initial);
    mirror.assert_matches_full(rt, "initial activation");
    (link, mirror)
}

fn step_and_assert<S: 'static>(
    rt: &mut Runtime<S>,
    link: &mut AccessibilityLink,
    mirror: &mut TreeMirror,
    context: &str,
) -> TreeUpdate {
    rt.frame(0.0);
    let update = link
        .service(rt, "Window")
        .unwrap_or_else(|| panic!("{context}: expected TreeUpdate"));
    mirror.apply(update.clone());
    mirror.assert_matches_full(rt, context);
    update
}

fn focus_no_commit<S: 'static>(rt: &mut Runtime<S>, key: &str, keyboard: bool) {
    let path = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}"))
        .path
        .clone();
    let (core, mut app) = rt.split_mut();
    core.set_focus(&mut app, Some(path.to_string()), keyboard);
}

fn make_card(card_idx: usize, body: &str) -> El {
    let mut card = col()
        .key(format!("card-{card_idx}"))
        .role("region")
        .label(format!("Card {card_idx}"))
        .size(280.0, 40.0);
    for line in 0..6 {
        card = card.child(
            text(format!("Card {card_idx} line {line}: {body}"))
                .key(format!("card-{card_idx}-line-{line}"))
                .size(260.0, 14.0),
        );
    }
    card.child(
        row()
            .key(format!("card-{card_idx}-btn"))
            .role("button")
            .focusable(true)
            .size(100.0, 20.0)
            .child(text(format!("Open {card_idx}")).key(format!("card-{card_idx}-btn-txt"))),
    )
}

#[test]
fn type_size_invariants_preserved() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn editing_one_leaf_skips_unchanged_memoized_sibling_subtrees() {
    struct S {
        versions: [u64; 24],
        edited_text: String,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(320.0, 1200.0);
        for i in 0..24 {
            let v = s.versions[i];
            let body = if i == 23 { s.edited_text.clone() } else { "unchanged static paragraph payload".into() };
            root = root.child(memo(format!("memo-card-{i}"), v, move || make_card(i, &body)));
        }
        root
    }
    let mut rt = Runtime::new(
        S { versions: [1; 24], edited_text: "initial leaf".into() },
        view,
        (320.0, 1200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let total_nodes = rt.core().tree.nodes.len();
    assert!(total_nodes > 200, "expected a large tree, got {total_nodes}");

    let (mut link, mut mirror) = activate_mirror(&mut rt);
    let init_stats = rt.core().a11y_last_walk_stats();
    assert_eq!(init_stats.nodes_visited, total_nodes);
    assert_eq!(init_stats.nodes_skipped, 0);
    assert_eq!(init_stats.content_hashed, total_nodes);

    // Edit only card 23; cards 0..23 must all be skipped without rehashing their text.
    rt.update(|s, _| {
        s.versions[23] += 1;
        s.edited_text = "updated leaf value".into();
    });
    let update = step_and_assert(&mut rt, &mut link, &mut mirror, "edit memo card 23");
    let stats = rt.core().a11y_last_walk_stats();
    assert!(!stats.focus_only);
    assert!(
        stats.subtrees_skipped >= 23,
        "expected >= 23 unchanged memo subtrees skipped, got {stats:?}"
    );
    assert!(
        stats.nodes_skipped >= 23 * 9,
        "expected all 23 sibling cards skipped, got {stats:?}"
    );
    assert!(
        stats.nodes_visited <= 12,
        "expected only root + card 23 visited, got {stats:?}"
    );
    assert!(
        stats.content_hashed <= 10,
        "expected only dirty card's text hashed, got {stats:?}"
    );
    assert!(update.nodes.iter().any(|(_, n)| n.author_id() == Some("card-23-line-0")));
    assert_eq!(
        mirror.by_key("card-23-line-0").unwrap().1.value(),
        Some("Card 23 line 0: updated leaf value")
    );
}

#[test]
fn editing_one_leaf_without_memo_skips_clean_siblings_via_keep_epoch() {
    struct S {
        leaf: &'static str,
        show_banner: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(320.0, 1200.0);
        if s.show_banner {
            root = root.child(text("Top Banner").key("banner").size(300.0, 30.0));
        }
        for i in 0..20 {
            let body = if i == 19 { s.leaf } else { "static unmemoized content" };
            root = root.child(make_card(i, body));
        }
        root
    }
    let mut rt = Runtime::new(S { leaf: "before", show_banner: false }, view, (320.0, 1200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // Non-memo commit changing only card 19's text.
    rt.update(|s, _| s.leaf = "after");
    step_and_assert(&mut rt, &mut link, &mut mirror, "unmemoized edit card 19");
    let stats = rt.core().a11y_last_walk_stats();
    assert!(stats.subtrees_skipped >= 19, "expected >= 19 skipped subtrees, got {stats:?}");
    assert!(stats.content_hashed <= 7, "expected only modified lines hashed, got {stats:?}");
    assert_eq!(mirror.by_key("card-19-line-0").unwrap().1.value(), Some("Card 19 line 0: after"));

    // Inserting a banner shifts every card's drawn.y so bounds must update, yet text content
    // hashes of all 20 unchanged cards must still be reused without re-hashing.
    rt.update(|s, _| s.show_banner = true);
    step_and_assert(&mut rt, &mut link, &mut mirror, "banner shifts all cards");
    let shift_stats = rt.core().a11y_last_walk_stats();
    assert!(
        shift_stats.content_hashed <= 3,
        "layout shift must not rehash unchanged card text: {shift_stats:?}"
    );
    assert!(mirror.by_key("banner").is_some());
}

#[test]
fn focus_only_fast_path_and_readonly_input_focus_invalidation() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = col().key("root").size(300.0, 600.0);
        for i in 0..20 {
            root = root.child(
                row()
                    .key(format!("btn-{i}"))
                    .role("button")
                    .label(format!("Button {i}"))
                    .focusable(true)
                    .size(200.0, 20.0),
            );
        }
        root
    }
    let mut rt = Runtime::new((), view, (300.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    let commits_before = rt.stats.commits;
    focus_no_commit(&mut rt, "btn-7", false);
    let update = step_and_assert(&mut rt, &mut link, &mut mirror, "focus btn-7");
    assert_eq!(rt.stats.commits, commits_before);
    let stats = rt.core().a11y_last_walk_stats();
    assert!(stats.focus_only, "expected O(1) focus_only fast path: {stats:?}");
    assert_eq!(stats.nodes_visited, 0);
    assert_eq!(stats.content_hashed, 0);
    assert!(update.nodes.is_empty());
    assert_eq!(update.focus, mirror.by_key("btn-7").unwrap().0);

    // Move focus via Tab between non-input buttons (stays local via KeyOutcome::Local, taking
    // the O(1) focus_only fast path with zero commits and zero node visits).
    super::super::tests_support::press_key(&mut rt, Key::Tab);
    assert_eq!(rt.stats.commits, commits_before);
    let update2 = link.service(&mut rt, "Window").expect("tab focus update");
    mirror.apply(update2.clone());
    mirror.assert_matches_full(&rt, "tab to btn-8");
    let tab_stats = rt.core().a11y_last_walk_stats();
    assert!(tab_stats.focus_only, "non-input Tab should take O(1) focus_only fast path: {tab_stats:?}");
    assert_eq!(tab_stats.nodes_visited, 0);
    assert_eq!(tab_stats.content_hashed, 0);
    assert!(update2.nodes.is_empty());
    assert_eq!(update2.focus, mirror.by_key("btn-8").unwrap().0);

    // With a read-only input (no access fn), `sync_input_focus` mutates `input.edit.focused` in
    // place on focus change: must not falsely skip the input node while still skipping siblings.
    struct WithInput {
        ro: TextEdit,
    }
    fn view_input(s: &WithInput, _: &mut Cx<WithInput>) -> El {
        let mut root = col().key("root").size(300.0, 600.0);
        for i in 0..10 {
            root = root.child(make_card(i, "sibling"));
        }
        root.child(text_input(&s.ro, tok::type_::BODY).key("ro-field").label("Read only").size(200.0, 24.0))
    }
    let mut rt_in = Runtime::new(WithInput { ro: TextEdit::new("hello") }, view_input, (300.0, 600.0), Env::new(true, 1.0));
    rt_in.frame(0.0);
    let (mut link_in, mut mirror_in) = activate_mirror(&mut rt_in);
    let ro_commits = rt_in.stats.commits;
    focus_no_commit(&mut rt_in, "ro-field", false);
    step_and_assert(&mut rt_in, &mut link_in, &mut mirror_in, "focus readonly input");
    assert_eq!(rt_in.stats.commits, ro_commits);
    let in_stats = rt_in.core().a11y_last_walk_stats();
    assert!(!in_stats.focus_only);
    assert!(in_stats.subtrees_skipped >= 10, "sibling cards still skipped: {in_stats:?}");
    assert_eq!(in_stats.content_hashed, 1, "only the read-only input node may rehash: {in_stats:?}");
}

#[test]
fn live_text_and_live_range_value_skip_unchanged_siblings() {
    struct S {
        live: LiveText,
        progress: LiveValue<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(320.0, 900.0);
        for i in 0..12 {
            root = root.child(memo(format!("m-{i}"), 1u64, move || make_card(i, "steady")));
        }
        root.child(text("tick-0").key("ticker").live_text(&s.live).size(120.0, 18.0))
            .child(
                row()
                    .key("bar")
                    .role("progressbar")
                    .label("Sync")
                    .range_value(0.0, 0.0, 1.0)
                    .live_range_value(&s.progress)
                    .size(200.0, 12.0),
            )
    }
    let live = LiveText::new("tick-0");
    let progress = LiveValue::new(0.0_f32);
    let mut rt = Runtime::new(S { live: live.clone(), progress: progress.clone() }, view, (320.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    let commits = rt.stats.commits;
    live.set("tick-1");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits);
    let u1 = link.service(&mut rt, "Window").expect("live text update");
    mirror.apply(u1);
    mirror.assert_matches_full(&rt, "live_text tick");
    let s1 = rt.core().a11y_last_walk_stats();
    assert_eq!(s1.content_hashed, 1, "only the mutated LiveText node should rehash: {s1:?}");
    assert!(s1.subtrees_skipped >= 12, "all 12 memo cards must skip: {s1:?}");
    assert_eq!(mirror.by_key("ticker").unwrap().1.value(), Some("tick-1"));

    progress.set(0.75);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.stats.commits, commits);
    let u2 = link.service(&mut rt, "Window").expect("live range update");
    mirror.apply(u2);
    mirror.assert_matches_full(&rt, "live_range_value tick");
    let s2 = rt.core().a11y_last_walk_stats();
    assert!(
        crate::a11y::tree::update::last_range_value_only(),
        "isolated live_range_value tick must take the range_value_only fast path: {s2:?}",
    );
    assert_eq!(s2.content_hashed, 0, "range change hashes zero text: {s2:?}");
    assert_eq!(s2.nodes_visited, 0, "range-only fast path skips walking siblings: {s2:?}");
    assert_eq!(mirror.by_key("bar").unwrap().1.numeric_value(), Some(0.75));
}

#[test]
fn property_mutations_invalidate_with_exact_parity() {
    struct S {
        leaf_text: &'static str,
        btn_label: &'static str,
        val: Option<&'static str>,
        replace_mode: u8,
        expanded: Option<bool>,
        checked: u8,
        role: &'static str,
        sep_labelled: bool,
        selected: bool,
        proxy_selected: bool,
        proxy_focus_which: u8,
        live: LiveRegion,
        live_child: &'static str,
        order: [usize; 3],
        drop_middle: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(400.0, 900.0);
        for i in 0..8 {
            root = root.child(memo(format!("bg-{i}"), 1u64, move || make_card(i, "bg")));
        }
        // `a11y_repeats_control`: toggling btn_label between matching/non-matching child text.
        root = root.child(
            row()
                .key("ctrl-btn")
                .role("button")
                .label(s.btn_label)
                .focusable(true)
                .size(120.0, 24.0)
                .child(text("Save").key("ctrl-btn-child").size(60.0, 18.0)),
        );
        // `a11y_value`, `expanded`, `role`, `a11y_selected`.
        let mut target = row()
            .key("target")
            .role(s.role)
            .label("Target")
            .focusable(true)
            .a11y_selected(s.proxy_selected)
            .size(120.0, 24.0)
            .child(text(s.leaf_text).key("leaf").size(100.0, 18.0));
        if let Some(v) = s.val {
            target = target.a11y_value(v);
        }
        if let Some(exp) = s.expanded {
            target = target.expanded(exp);
        }
        root = root.child(target);

        // `checked`: false / true / mixed.
        let cb = row().key("cb").role("checkbox").label("Agree").focusable(true).size(100.0, 20.0);
        let cb = match s.checked {
            0 => cb.checked(false),
            1 => cb.checked(true),
            _ => cb.checked_mixed(),
        };
        root = root.child(cb);

        // #4357 `a11y_replace` / `a11y_exclude`.
        let spoiler = text("Secret: 123456").key("spoiler").size(160.0, 18.0);
        let spoiler = match s.replace_mode {
            1 => spoiler.a11y_replace(8..14, "redacted"),
            2 => spoiler.a11y_exclude(8..14),
            _ => spoiler,
        };
        root = root.child(spoiler);

        // #4356 static separator.
        let mut sep = el().key("sep").role("separator").size(200.0, 2.0);
        if s.sep_labelled {
            sep = sep.label("Section break");
        }
        root = root.child(sep);

        // `focus_selected` inside a `focus_group`.
        root = root.child(
            row()
                .key("tabs")
                .role("tablist")
                .focus_group()
                .size(200.0, 24.0)
                .child(row().key("tab-a").role("tab").label("A").focusable(true).focus_selected(s.selected).size(60.0, 20.0))
                .child(row().key("tab-b").role("tab").label("B").focusable(true).focus_selected(!s.selected).size(60.0, 20.0)),
        );

        // `a11y_focused` proxy focus ordering.
        let mut pf1 = row().key("pf-1").role("button").label("PF1").size(50.0, 20.0);
        let mut pf2 = row().key("pf-2").role("button").label("PF2").size(50.0, 20.0);
        if s.proxy_focus_which == 1 { pf1 = pf1.a11y_focused(); }
        if s.proxy_focus_which == 2 { pf2 = pf2.a11y_focused(); }
        root = root.child(pf1).child(pf2);

        // Live region politeness & descendant text.
        root = root.child(
            col()
                .key("live")
                .live_region(s.live)
                .size(200.0, 20.0)
                .child(text(s.live_child).key("live-txt").size(180.0, 16.0)),
        );

        // Child order swap / deletion of memoized clean sibling subtrees.
        let mut ordered = col().key("ordered").role("list").size(200.0, 80.0);
        for &idx in &s.order {
            if s.drop_middle && idx == 1 {
                continue;
            }
            ordered = ordered.child(memo(format!("ord-{idx}"), 1u64, move || {
                row()
                    .key(format!("ord-item-{idx}"))
                    .role("listitem")
                    .label(format!("Item {idx}"))
                    .size(180.0, 20.0)
            }));
        }
        root.child(ordered)
    }

    let mut rt = Runtime::new(
        S {
            leaf_text: "one",
            btn_label: "Save",
            val: None,
            replace_mode: 0,
            expanded: None,
            checked: 0,
            role: "button",
            sep_labelled: false,
            selected: true,
            proxy_selected: false,
            proxy_focus_which: 0,
            live: LiveRegion::Polite,
            live_child: "ready",
            order: [0, 1, 2],
            drop_middle: false,
        },
        view,
        (400.0, 900.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);
    assert!(mirror.by_key("ctrl-btn-child").is_none(), "repeating child suppressed");

    let steps: Vec<(&str, Box<dyn FnOnce(&mut S)>)> = vec![
        ("leaf text", Box::new(|s| s.leaf_text = "two")),
        ("label reveals repeating child", Box::new(|s| s.btn_label = "Export")),
        ("label re-suppresses repeating child", Box::new(|s| s.btn_label = "Save file")),
        ("a11y_value set", Box::new(|s| s.val = Some("42%"))),
        ("a11y_value clear", Box::new(|s| s.val = None)),
        ("a11y_replace", Box::new(|s| s.replace_mode = 1)),
        ("a11y_exclude", Box::new(|s| s.replace_mode = 2)),
        ("a11y_replace clear", Box::new(|s| s.replace_mode = 0)),
        ("expanded false", Box::new(|s| s.expanded = Some(false))),
        ("expanded true", Box::new(|s| s.expanded = Some(true))),
        ("expanded none", Box::new(|s| s.expanded = None)),
        ("checked true", Box::new(|s| s.checked = 1)),
        ("checked mixed", Box::new(|s| s.checked = 2)),
        ("role tab", Box::new(|s| s.role = "tab")),
        ("separator label #4356", Box::new(|s| s.sep_labelled = true)),
        ("focus_selected swap", Box::new(|s| s.selected = false)),
        ("a11y_selected true", Box::new(|s| s.proxy_selected = true)),
        ("proxy focus 2", Box::new(|s| s.proxy_focus_which = 2)),
        ("proxy focus 1", Box::new(|s| s.proxy_focus_which = 1)),
        ("proxy focus clear", Box::new(|s| s.proxy_focus_which = 0)),
        ("live assertive", Box::new(|s| s.live = LiveRegion::Assertive)),
        ("live child text", Box::new(|s| s.live_child = "done")),
        ("live off", Box::new(|s| s.live = LiveRegion::Off)),
        ("child order swap", Box::new(|s| s.order = [2, 0, 1])),
        ("child remove middle", Box::new(|s| s.drop_middle = true)),
        ("child restore middle", Box::new(|s| s.drop_middle = false)),
    ];

    for (name, mutate) in steps {
        rt.update(|s, _| mutate(s));
        step_and_assert(&mut rt, &mut link, &mut mirror, name);
        let st = rt.core().a11y_last_walk_stats();
        assert!(st.subtrees_skipped >= 8, "{name}: background memo cards must stay skipped: {st:?}");
    }

    assert_eq!(mirror.by_key("cb").unwrap().1.toggled(), Some(Toggled::Mixed));
    assert_eq!(mirror.by_key("target").unwrap().1.role(), Role::Tab);
    assert_eq!(mirror.by_key("sep").unwrap().1.role(), Role::Splitter);
    assert_eq!(mirror.by_key("sep").unwrap().1.label(), Some("Section break"));
    assert_eq!(mirror.by_key("live").unwrap().1.live(), Some(Live::Off));
}

#[test]
fn hidden_subtrees_skip_geom_hashing_and_preserve_unhide_parity() {
    struct S {
        hide_a11y: bool,
        hide_node: bool,
        zero_opacity: bool,
        pad: f32,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let make_block = |prefix: &'static str, count: usize| {
            let mut c = col().w_full().padding(s.pad);
            for i in 0..count {
                c = c.child(
                    el().key(format!("{prefix}-{i}"))
                        .role("button")
                        .label(format!("{prefix} {i}"))
                        .size(120.0, 20.0),
                );
            }
            c
        };
        let mut a = make_block("ah", 30).key("sec-a11y");
        if s.hide_a11y {
            a = a.a11y_hidden();
        }
        let mut b = make_block("hd", 30).key("sec-hidden");
        if s.hide_node {
            b = b.hidden(true);
        }
        let mut c = make_block("op", 30).key("sec-opacity");
        if s.zero_opacity {
            c = c.opacity(0.0);
        }
        col().size(320.0, 900.0)
            .child(el().key("vis").role("button").label("Visible").size(100.0, 24.0))
            .child(a)
            .child(b)
            .child(c)
    }

    let mut rt = Runtime::new(
        S { hide_a11y: true, hide_node: true, zero_opacity: true, pad: 0.0 },
        view,
        (320.0, 900.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);
    let hidden_stats = rt.core().a11y_last_walk_stats();
    assert!(
        hidden_stats.geom_hashed <= 4,
        "hidden subtrees (90+ descendants) must skip node_geom_hash, hashed={}",
        hidden_stats.geom_hashed
    );
    assert!(mirror.by_key("ah-0").is_none());
    assert!(mirror.by_key("hd-0").is_none());
    assert!(mirror.by_key("op-0").is_none());

    // Mutate layout padding while hidden: still skips geom hashing on hidden subtrees.
    rt.update(|s, _| s.pad = 12.0);
    step_and_assert(&mut rt, &mut link, &mut mirror, "hidden layout shift");
    assert!(rt.core().a11y_last_walk_stats().geom_hashed <= 4);

    // Un-hide all three subtrees: full parity checked by `check_sent` + mirror contains all items.
    rt.update(|s, _| {
        s.hide_a11y = false;
        s.hide_node = false;
        s.zero_opacity = false;
    });
    step_and_assert(&mut rt, &mut link, &mut mirror, "unhide all");
    let visible_stats = rt.core().a11y_last_walk_stats();
    assert!(
        visible_stats.geom_hashed >= 90,
        "unhidden subtrees must resume geometry hashing, got {}",
        visible_stats.geom_hashed
    );
    assert!(mirror.by_key("ah-29").is_some());
    assert!(mirror.by_key("hd-29").is_some());
    assert!(mirror.by_key("op-29").is_some());
}

#[test]
fn oversized_a11y_tree_auto_shrinks_after_large_to_small_transition() {
    struct S {
        count: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut c = col().size(320.0, 800.0);
        for i in 0..s.count {
            c = c.child(
                el().key(format!("item-{i}"))
                    .role("button")
                    .label(format!("Item {i}"))
                    .size(160.0, 20.0),
            );
        }
        c
    }

    let mut rt = Runtime::new(S { count: 600 }, view, (320.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);
    let (peak_sent_cap, peak_cache_cap) = crate::a11y::tree::sent_and_cache_capacity(rt.core().semantic_view());
    assert!(peak_sent_cap >= 600, "peak sent capacity={peak_sent_cap}");
    assert!(peak_cache_cap >= 600, "peak cache capacity={peak_cache_cap}");

    // Drop to 4 items (> 4x hysteresis threshold): update_with_revision shrinks buffers automatically.
    rt.update(|s, _| s.count = 4);
    step_and_assert(&mut rt, &mut link, &mut mirror, "shrink to 4");
    let (shrunk_sent_cap, shrunk_cache_cap) =
        crate::a11y::tree::sent_and_cache_capacity(rt.core().semantic_view());
    assert!(
        shrunk_sent_cap < peak_sent_cap / 2,
        "sent capacity should shrink promptly: {peak_sent_cap} -> {shrunk_sent_cap}"
    );
    assert!(
        shrunk_cache_cap < peak_cache_cap / 2,
        "cache capacity should shrink promptly: {peak_cache_cap} -> {shrunk_cache_cap}"
    );
    assert!(mirror.by_key("item-0").is_some());
    assert!(mirror.by_key("item-3").is_some());
    assert!(mirror.by_key("item-4").is_none());
}

#[test]
fn oversized_a11y_tree_shrinks_4096_buffers_on_return_to_1050_nodes() {
    struct S {
        count: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut c = col().size(320.0, 800.0);
        for i in 0..s.count {
            c = c.child(
                el().key(format!("item-{i}"))
                    .role("button")
                    .label(format!("Item {i}"))
                    .size(160.0, 20.0),
            );
        }
        c
    }

    let mut rt = Runtime::new(S { count: 600 }, view, (320.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);
    // Grow geometrically (600 -> 1,200 -> 2,200) so backing buffers reach >= 4,096 slots.
    for next_count in [1_200, 2_200] {
        rt.update(|s, _| s.count = next_count);
        step_and_assert(&mut rt, &mut link, &mut mirror, "grow to peak");
    }
    let (peak_sent_cap, peak_cache_cap) =
        crate::a11y::tree::sent_and_cache_capacity(rt.core().semantic_view());
    let peak_cache_bytes = rt
        .core()
        .semantic_view()
        .a11y()
        .expect("active tree")
        .cache
        .heap_bytes();
    assert!(peak_cache_cap >= 2_200, "peak cache capacity={peak_cache_cap}");
    assert!(peak_sent_cap >= 2_200, "peak sent capacity={peak_sent_cap}");

    // Drop from ~2,200 nodes (4,096-slot backing tables) to 1,050 nodes (between 2x and 4x):
    // 2x hysteresis shrinks live buffers to ~1.25x and releases transient post-swap scratch.
    rt.update(|s, _| s.count = 1_050);
    step_and_assert(&mut rt, &mut link, &mut mirror, "shrink 2200 -> 1050");
    let (shrunk_sent_cap, shrunk_cache_cap) =
        crate::a11y::tree::sent_and_cache_capacity(rt.core().semantic_view());
    let shrunk_cache_bytes = rt
        .core()
        .semantic_view()
        .a11y()
        .expect("active tree")
        .cache
        .heap_bytes();
    assert!(
        shrunk_cache_cap < peak_cache_cap && shrunk_cache_cap <= 1_600,
        "cache capacity must shrink cleanly on 2100 -> 1050 transition: {peak_cache_cap} -> {shrunk_cache_cap}",
    );
    assert!(
        shrunk_sent_cap < peak_sent_cap,
        "sent capacity must shrink cleanly on 2100 -> 1050 transition: {peak_sent_cap} -> {shrunk_sent_cap}",
    );
    assert!(
        shrunk_cache_bytes < peak_cache_bytes,
        "WalkCache retained heap bytes must shrink cleanly: {peak_cache_bytes} -> {shrunk_cache_bytes}",
    );
    assert!(mirror.by_key("item-0").is_some());
    assert!(mirror.by_key("item-1049").is_some());
    assert!(mirror.by_key("item-1050").is_none());
}

#[test]
fn expanded_transform_containers_and_line_cache_preserve_full_parity() {
    struct S {
        pad: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut list = col()
            .key("list")
            .role("list")
            .size(360.0, 320.0)
            .padding(s.pad);
        for i in 0..8 {
            list = list.child(
                row()
                    .key(format!("li-{i}"))
                    .role("listitem")
                    .size(280.0, 24.0)
                    .child(
                        text(format!("Selectable item {i}"))
                            .key(format!("li-txt-{i}"))
                            .selectable(true)
                            .size(240.0, 20.0),
                    ),
            );
        }
        col().size(380.0, 360.0).child(list)
    }

    let mut rt = Runtime::new(S { pad: 0.0 }, view, (380.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // Role::ListItem with child establishes a transform container, and LineCache holds
    // bounded local Arc<[Line]> entries for the selectable texts.
    let li2 = mirror.by_key("li-2").expect("li-2").1;
    assert_eq!(li2.role(), Role::ListItem);
    assert!(
        li2.transform().is_some(),
        "non-origin ListItem container emits Affine::translate"
    );
    {
        let tree = rt.core().semantic_view().a11y().expect("active tree");
        let lc = tree.line_cache.borrow();
        assert!(lc.len() >= 8 && lc.len() <= 256, "line_cache len={}", lc.len());
        assert!(
            lc.entry_bytes() <= 256 * 1024,
            "line_cache bytes={}",
            lc.entry_bytes()
        );
    }

    // Shift list items rigidly: each ListItem's descendant subtree stays skipped with
    // CHECK_SENT + mirror parity.
    rt.update(|s, _| s.pad = 16.0);
    let shift_upd = step_and_assert(&mut rt, &mut link, &mut mirror, "rigid listitem shift");
    let stats = rt.core().a11y_last_walk_stats();
    assert!(
        stats.subtrees_skipped >= 8,
        "expected clean ListItem descendants skipped: {stats:?}"
    );
    assert!(
        !shift_upd.nodes.iter().any(|(_, n)| n.role() == Role::TextRun),
        "rigid ListItem shift must not re-emit descendant TextRun nodes"
    );

    // rest() clears and shrinks LineCache.
    rt.core_mut()
        .semantic_host()
        .a11y_mut()
        .expect("active tree")
        .rest();
    assert_eq!(
        rt.core()
            .semantic_view()
            .a11y()
            .expect("active tree")
            .line_cache
            .borrow()
            .len(),
        0,
        "rest() must clear LineCache"
    );
}

#[test]
fn same_topology_and_zero_delta_copy_subtree_preserve_full_parity() {
    struct S {
        off: LiveValue<[f32; 2]>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(320.0, 500.0);
        for i in 0..16 {
            let mut card = make_card(i, &format!("Body {i}"));
            if i == 15 {
                card = card.live_offset(&s.off);
            }
            root = root.child(card);
        }
        root
    }

    let off = LiveValue::new([0.0f32, 0.0]);
    let mut rt = Runtime::new(
        S { off: off.clone() },
        view,
        (320.0, 500.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // Non-committing live offset + announcement: same commits + same nodes_gen exercises
    // same_topology, skipped Step 3, and zero-delta bulk copy_subtree for all 15 sibling cards.
    let commits_before = rt.core().semantic_view().commits();
    off.set([10.0, 4.0]);
    rt.frame(0.0);
    assert_eq!(rt.core().semantic_view().commits(), commits_before);
    rt.update_if(|_, tx| {
        tx.announce("moved", LiveRegion::Polite);
        false
    });
    let _ = step_and_assert(
        &mut rt,
        &mut link,
        &mut mirror,
        "same_topology + zero-delta copy",
    );
    let stats = rt.core().a11y_last_walk_stats();
    assert_eq!(
        stats.content_hashed, 0,
        "same_topology must skip Step 3 content hashing: {stats:?}"
    );
    assert!(
        stats.subtrees_skipped >= 15,
        "zero-delta copy_subtree must reuse all 15 clean sibling cards: {stats:?}"
    );
}

#[test]
fn same_topology_skips_clean_interiors_and_invalidates_dirty_subtrees() {
    struct S {
        off: LiveValue<[f32; 2]>,
        clip_off: LiveValue<[f32; 2]>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(320.0, 900.0);
        for i in 0..16 {
            root = root.child(make_card(i, &format!("Body {i}")));
        }
        root.child(make_card(16, "Mover").live_offset(&s.off))
            .child(
                col().key("clip-vp").size(100.0, 40.0).a11y_clip().child(
                    el().key("clip-btn").role("button").label("Clip").size(40.0, 20.0).live_offset(&s.clip_off),
                ),
            )
            .child(
                col().key("sc").size(160.0, 60.0).scroll(ScrollSpec::default())
                    .child(el().key("sc-row").role("button").label("Row").size(140.0, 200.0)),
            )
    }

    let (off, clip_off) = (LiveValue::new([0.0f32, 0.0]), LiveValue::new([0.0f32, 0.0]));
    let mut rt = Runtime::new(S { off: off.clone(), clip_off: clip_off.clone() }, view, (320.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);
    let commits_before = rt.core().semantic_view().commits();

    // 1. Live-offset move on card-16 (`drawn_gen_same == false`, `same_topology == true`) skips
    //    all 16 clean card interiors (128 nodes) while updating card-16.
    off.set([12.0, 4.0]);
    rt.frame(0.0);
    let _ = rt.update_if(|_, tx| { tx.announce("move", LiveRegion::Polite); false });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "same_topology live_offset");
    assert_eq!(rt.core().semantic_view().commits(), commits_before);
    let st = rt.core().a11y_last_walk_stats();
    assert_eq!(st.content_hashed, 0);
    assert!(st.geom_hashed <= 40 && st.subtrees_skipped >= 16, "expected clean interiors skipped: {st:?}");
    let moved_tx = mirror.by_key("card-16").unwrap().1.transform().unwrap().as_coeffs()[4];
    assert!((moved_tx - 12.0).abs() < 1e-4, "card-16 moved_tx={moved_tx}");

    // 2. Quiet announcement (`drawn_gen_same == true`, `same_topology == true`) still skips interiors.
    let _ = rt.update_if(|_, tx| { tx.announce("quiet", LiveRegion::Polite); false });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "same_topology quiet announce");
    assert!(rt.core().a11y_last_walk_stats().geom_hashed <= 40);

    // 3. Moving a clipped child out of and back into `a11y_clip` updates bounds with full parity.
    clip_off.set([-200.0, 0.0]);
    rt.frame(0.0);
    let _ = rt.update_if(|_, tx| { tx.announce("clip-out", LiveRegion::Polite); false });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "same_topology clip out");
    assert!(mirror.by_key("clip-btn").unwrap().1.bounds().is_none());
    clip_off.set([0.0, 0.0]);
    rt.frame(0.0);
    let _ = rt.update_if(|_, tx| { tx.announce("clip-in", LiveRegion::Polite); false });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "same_topology clip in");
    assert!(mirror.by_key("clip-btn").unwrap().1.bounds().is_some());

    // 4. Scrolling alongside a `same_topology` walk updates the scroller while skipping clean cards.
    let _ = rt.update_if(|_, tx| { tx.scroll_to_instant("sc", 0.0, 40.0); tx.announce("scroll", LiveRegion::Polite); false });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "same_topology scroll");
    assert!(rt.core().a11y_last_walk_stats().geom_hashed <= 40);
}

#[path = "cache_context_tests.rs"]
mod context_tests;
#[path = "cache_skip_tests.rs"]
mod skip_tests;
#[path = "cache_retain_tests.rs"]
mod retain_tests;
#[path = "update_fast_tests.rs"]
mod update_fast_tests;
#[path = "geom_patch_tests.rs"]
mod geom_patch_tests;
