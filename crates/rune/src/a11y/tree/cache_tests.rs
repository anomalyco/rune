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

use accesskit::{Live, Node, NodeId, Role, Toggled, TreeUpdate};
use rustc_hash::{FxHashMap, FxHashSet};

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

    // Move focus via Tab (commits via KeyOutcome::Handled, so cached walk skips clean nodes).
    super::super::tests_support::press_key(&mut rt, Key::Tab);
    let update2 = link.service(&mut rt, "Window").expect("tab focus update");
    mirror.apply(update2.clone());
    mirror.assert_matches_full(&rt, "tab to btn-8");
    let tab_stats = rt.core().a11y_last_walk_stats();
    assert!(!tab_stats.focus_only);
    assert!(tab_stats.nodes_skipped >= 20, "tab commit must skip clean nodes: {tab_stats:?}");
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
    assert_eq!(s2.content_hashed, 0, "range change hashes zero text: {s2:?}");
    assert!(s2.subtrees_skipped >= 12, "all 12 memo cards must skip: {s2:?}");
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
fn relations_inherited_flags_set_size_and_exiting_tail_parity() {
    struct S {
        ext_title: &'static str,
        show_panel: bool,
        active_opt: &'static str,
        disabled: bool,
        aria_disabled: bool,
        inert: bool,
        read_only: bool,
        sec_press: bool,
        in_group: bool,
        delegated: bool,
        hidden: bool,
        opacity: f32,
        secure: bool,
        show_exiting: bool,
        item_b_size: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(400.0, 900.0);
        for i in 0..6 {
            root = root.child(memo(format!("stay-{i}"), 1u64, move || make_card(i, "stay")));
        }
        root = root.child(text(s.ext_title).key("ext-title").size(120.0, 16.0));
        if s.show_panel {
            root = root.child(col().key("ext-panel").role("tabpanel").label("Panel").size(100.0, 20.0));
        }
        // Memoized subtree holding ARIA relations referencing nodes outside the memo.
        root = root.child(memo("rel-memo", s.active_opt, || {
            let active = s.active_opt;
            col()
                .key("rel-box")
                .role("listbox")
                .focusable(true)
                .active_descendant(active)
                .size(160.0, 50.0)
                .child(
                    row()
                        .key("rel-btn")
                        .role("button")
                        .focusable(true)
                        .labelled_by("ext-title")
                        .described_by("ext-title")
                        .controls("ext-panel")
                        .owns("ext-panel")
                        .size(100.0, 20.0),
                )
                .child(row().key("opt-1").role("option").label("One").size(60.0, 16.0))
                .child(row().key("opt-2").role("option").label("Two").size(60.0, 16.0))
        }));

        // Inherited ancestor state wrapping a permanently memoized subtree (version stays 1).
        let mut host = col().key("inh-host").size(200.0, 80.0).opacity(s.opacity);
        if s.disabled { host = host.disabled(true); }
        if s.aria_disabled { host = host.aria_disabled(true); }
        if s.inert { host = host.inert(); }
        if s.read_only { host = host.read_only(true); }
        if s.sec_press { host = host.on_secondary_press(|_: &mut S, _, _| {}); }
        if s.in_group { host = host.focus_group(); }
        if s.delegated { host = host.on_a11y_action(|_: &mut S, _, _, _| true); }
        if s.hidden { host = host.a11y_hidden(); }
        if s.secure { host = host.secure(); }
        host = host.child(memo("inh-child", 1u64, || {
            col()
                .key("inh-inner")
                .size(180.0, 60.0)
                .child(row().key("inh-opt").role("option").label("Opt").focusable(true).size(100.0, 20.0))
                .child(text("visit link").key("inh-link").link(Link::new(6..10, "go")).size(120.0, 18.0))
        }));
        root = root.child(host);

        // `position_in_set` / `set_size` with mixed levels through non-emitted wrapper memos.
        root = root.child(
            col()
                .key("tree-list")
                .role("tree")
                .size(200.0, 80.0)
                .child(memo("wrap-a", 1u64, || {
                    col().role("none").child(row().key("t-1").role("treeitem").label("T1").level(1).position_in_set(1, 4).size(80.0, 16.0))
                        .child(row().key("t-2").role("treeitem").label("T2").level(2).position_in_set(1, 9).size(80.0, 16.0))
                }))
                .child(memo("wrap-b", s.item_b_size, || {
                    let sz = s.item_b_size;
                    col().role("none").child(row().key("t-3").role("treeitem").label("T3").level(1).position_in_set(2, sz).size(80.0, 16.0))
                })),
        );

        // Exiting child appended to non-contiguous tail of `tree.nodes`.
        let mut exit_host = col().key("exit-host").role("region").label("Exits").size(160.0, 40.0);
        if s.show_exiting {
            exit_host = exit_host.child(text("leaving soon").key("exit-txt").transition(Transition::opacity()).size(120.0, 16.0));
        }
        root.child(exit_host)
            .child(text("after-exit").key("after-exit").size(80.0, 16.0))
    }

    let mut rt = Runtime::new(
        S {
            ext_title: "Title A",
            show_panel: true,
            active_opt: "opt-1",
            disabled: false,
            aria_disabled: false,
            inert: false,
            read_only: false,
            sec_press: false,
            in_group: false,
            delegated: false,
            hidden: false,
            opacity: 1.0,
            secure: false,
            show_exiting: true,
            item_b_size: 4,
        },
        view,
        (400.0, 900.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    let steps: Vec<(&str, Box<dyn FnOnce(&mut S)>)> = vec![
        ("labelled_by target text", Box::new(|s| s.ext_title = "Title B")),
        ("controls target unmount", Box::new(|s| s.show_panel = false)),
        ("controls target remount", Box::new(|s| s.show_panel = true)),
        ("active_descendant move", Box::new(|s| s.active_opt = "opt-2")),
        ("ancestor disabled", Box::new(|s| s.disabled = true)),
        ("ancestor aria_disabled", Box::new(|s| { s.disabled = false; s.aria_disabled = true; })),
        ("ancestor inert", Box::new(|s| { s.aria_disabled = false; s.inert = true; })),
        ("ancestor read_only", Box::new(|s| { s.inert = false; s.read_only = true; })),
        ("ancestor secondary_press", Box::new(|s| s.sec_press = true)),
        ("ancestor focus_group", Box::new(|s| s.in_group = true)),
        ("ancestor delegated a11y", Box::new(|s| s.delegated = true)),
        ("ancestor a11y_hidden", Box::new(|s| s.hidden = true)),
        ("ancestor unhide + low opacity", Box::new(|s| { s.hidden = false; s.opacity = 0.0; })),
        ("ancestor restore opacity + secure", Box::new(|s| { s.opacity = 1.0; s.secure = true; })),
        ("ancestor unsecure", Box::new(|s| s.secure = false)),
        ("set_size update via level<= tie", Box::new(|s| s.item_b_size = 7)),
        ("start exiting tail", Box::new(|s| s.show_exiting = false)),
    ];

    for (name, mutate) in steps {
        rt.update(|s, _| mutate(s));
        step_and_assert(&mut rt, &mut link, &mut mirror, name);
        let st = rt.core().a11y_last_walk_stats();
        assert!(st.subtrees_skipped >= 6, "{name}: steady sibling cards must stay skipped: {st:?}");
    }
    assert_eq!(mirror.by_key("tree-list").unwrap().1.size_of_set(), Some(7));

    // Advance time until exiting child prunes completely and verify post-prune parity.
    for _ in 0..40 {
        rt.frame(0.1);
        if let Some(u) = link.service(&mut rt, "Window") {
            mirror.apply(u);
            mirror.assert_matches_full(&rt, "exit prune frame");
        }
    }
    rt.update(|s, _| s.ext_title = "Title C");
    step_and_assert(&mut rt, &mut link, &mut mirror, "post-exit commit");
}

#[test]
fn modal_live_mute_scroll_bounds_and_announce_queue_preserved() {
    struct S {
        modal_open: bool,
        modal_count: usize,
        live_msg: &'static str,
        rows: usize,
        clip_h: f32,
        other: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut scroller = col()
            .key("scroller")
            .scroll(ScrollSpec::default())
            .size(200.0, 100.0)
            .child(row().key("hdr").role("heading").label("Sticky").sticky_top(0.0).size(180.0, 20.0));
        for i in 0..s.rows {
            scroller = scroller.child(memo(format!("sr-{i}"), 1u64, move || {
                text(format!("Row {i}")).key(format!("sr-txt-{i}")).size(180.0, 25.0)
            }));
        }
        let mut root = col()
            .key("root")
            .size(400.0, 400.0)
            .child(memo("bg-memo", 1u64, || make_card(0, "modal-bg")))
            .child(
                col()
                    .key("bg-live")
                    .live_region(LiveRegion::Polite)
                    .size(200.0, 20.0)
                    .child(text(s.live_msg).key("bg-live-txt").size(180.0, 16.0)),
            )
            .child(scroller)
            .child(
                col()
                    .key("clip-vp")
                    .a11y_clip()
                    .size(160.0, s.clip_h)
                    .child(memo("clipped-memo", 1u64, || {
                        row().key("clipped-btn").role("button").label("Clipped").size(120.0, 60.0)
                    })),
            )
            .child(text(format!("other={}", s.other)).key("other").size(100.0, 16.0));
        if s.modal_open {
            root = root.child(
                col()
                    .key("dlg")
                    .role("dialog")
                    .label("Modal")
                    .modal_trap()
                    .size(200.0, 120.0)
                    .child(text(format!("modal={}", s.modal_count)).key("dlg-txt").size(160.0, 18.0)),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S { modal_open: false, modal_count: 0, live_msg: "saved", rows: 12, clip_h: 80.0, other: 0 },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // 1. Open modal -> edit inside modal (background memo + hidden live skipped!) -> close modal ->
    //    verify unchanged live region returns muted -> unrelated commit keeps it muted -> changing
    //    live text unmutes it.
    rt.update(|s, _| s.modal_open = true);
    step_and_assert(&mut rt, &mut link, &mut mirror, "open modal");
    assert!(mirror.by_key("bg-live").is_none());

    rt.update(|s, _| s.modal_count = 1);
    step_and_assert(&mut rt, &mut link, &mut mirror, "edit inside modal");
    assert!(rt.core().a11y_last_walk_stats().subtrees_skipped >= 1);

    rt.update(|s, _| s.modal_open = false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "close modal");
    assert_eq!(mirror.by_key("bg-live").unwrap().1.live(), Some(Live::Off));

    rt.update(|s, _| s.other = 1);
    step_and_assert(&mut rt, &mut link, &mut mirror, "unrelated commit keeps live muted");
    assert_eq!(mirror.by_key("bg-live").unwrap().1.live(), Some(Live::Off));

    rt.update(|s, _| s.live_msg = "synced");
    step_and_assert(&mut rt, &mut link, &mut mirror, "live text change unmutes");
    assert_eq!(mirror.by_key("bg-live").unwrap().1.live(), Some(Live::Polite));

    // 2. Scroll without commit (`scrolled_only`), scroll back to 0, then run a non-scroll commit,
    //    plus grow scroll content (`max` changes) and shrink `a11y_clip` viewport.
    rt.update_if(|_, tx| { tx.scroll_to_instant("scroller", 0.0, 80.0); false });
    step_and_assert(&mut rt, &mut link, &mut mirror, "scroll down");
    rt.update_if(|_, tx| { tx.scroll_to_instant("scroller", 0.0, 0.0); false });
    step_and_assert(&mut rt, &mut link, &mut mirror, "scroll back to zero");
    rt.update(|s, _| s.other = 2);
    step_and_assert(&mut rt, &mut link, &mut mirror, "commit after scroll round-trip");
    rt.update(|s, _| s.rows = 18);
    step_and_assert(&mut rt, &mut link, &mut mirror, "grow scroll content max");
    rt.update(|s, _| s.clip_h = 20.0);
    step_and_assert(&mut rt, &mut link, &mut mirror, "shrink a11y_clip viewport");

    // 3. #4430: Same-frame Assertive + Polite `Tx::announce` queue delivers Assertive first, then
    //    Polite on the next turn, while skipping unchanged element subtrees.
    rt.update_if(|_, tx| {
        tx.announce("polite note", LiveRegion::Polite);
        tx.announce("urgent alert", LiveRegion::Assertive);
        false
    });
    step_and_assert(&mut rt, &mut link, &mut mirror, "announce assertive first");
    let ann1 = mirror.nodes.get(&ANNOUNCER).expect("announcer node");
    assert_eq!(ann1.label(), Some("urgent alert"));
    assert_eq!(ann1.live(), Some(Live::Assertive));
    assert_eq!(rt.core().a11y_last_walk_stats().content_hashed, 0);

    step_and_assert(&mut rt, &mut link, &mut mirror, "announce queued polite second");
    let ann2 = mirror.nodes.get(&ANNOUNCER).expect("announcer node");
    assert_eq!(ann2.label().map(|s| s.trim_end_matches('\u{200B}')), Some("polite note"));
    assert_eq!(ann2.live(), Some(Live::Polite));
    assert_eq!(rt.core().a11y_last_walk_stats().content_hashed, 0);
}
#[test]
fn help_cut_target_and_live_offset_bypass_focus_only() {
    struct HelpState;
    fn view_help(_: &HelpState, _: &mut Cx<HelpState>) -> El {
        let mut root = col().key("root").size(320.0, 400.0);
        for i in 0..6 {
            root = root.child(memo(format!("hc-bg-{i}"), 1u64, move || make_card(i, "steady")));
        }
        root.child(
            row()
                .key("tab-card")
                .role("tab")
                .label("Tab")
                .focusable(true)
                .hover_group_pointer()
                .size(120.0, 44.0)
                .help_when_descendant_truncated("title", "Full tab tooltip", None)
                .child(
                    col()
                        .key("title")
                        .size(40.0, 40.0)
                        .child(
                            text("Ok")
                                .key("rest-lbl")
                                .truncate()
                                .size(40.0, 18.0)
                                .group_opacity(1.0, 0.0)
                                .group_focus_within("tab-card"),
                        )
                        .child(
                            text("A very long truncated title string that overflows 40pt")
                                .key("foc-lbl")
                                .truncate()
                                .size(40.0, 18.0)
                                .group_opacity(0.0, 1.0)
                                .group_focus_within("tab-card"),
                        ),
                ),
        )
    }
    let mut rt = Runtime::new(HelpState, view_help, (320.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);
    assert_eq!(mirror.by_key("tab-card").unwrap().1.description(), None);

    let commits = rt.stats.commits;
    focus_no_commit(&mut rt, "tab-card", true);
    step_and_assert(&mut rt, &mut link, &mut mirror, "focus flips help_cut_target opacity");
    assert_eq!(rt.stats.commits, commits);
    assert!(!rt.animating, "pointer hover group must not animate on keyboard focus");
    let st = rt.core().a11y_last_walk_stats();
    assert!(!st.focus_only, "help_cut_target must bypass focus_only: {st:?}");
    assert!(st.subtrees_skipped >= 6, "sibling cards still skipped: {st:?}");
    assert_eq!(mirror.by_key("tab-card").unwrap().1.description(), Some("Full tab tooltip"));

    // Unsmoothed live_offset + focus move must update AccessKit bounds (not take focus_only).
    struct LiveState {
        offset: LiveValue<[f32; 2]>,
    }
    fn view_live(s: &LiveState, _: &mut Cx<LiveState>) -> El {
        let mut root = col().key("root").size(320.0, 400.0);
        for i in 0..6 {
            root = root.child(memo(format!("lo-bg-{i}"), 1u64, move || make_card(i, "steady")));
        }
        root.child(row().key("btn-a").role("button").label("A").focusable(true).size(60.0, 20.0))
            .child(row().key("btn-b").role("button").label("B").focusable(true).size(60.0, 20.0))
            .child(row().key("mover").role("button").label("Mover").size(80.0, 20.0).live_offset(&s.offset))
    }
    let offset = LiveValue::new([0.0_f32, 0.0]);
    let mut rt_lo = Runtime::new(LiveState { offset: offset.clone() }, view_live, (320.0, 400.0), Env::new(true, 1.0));
    rt_lo.frame(0.0);
    let (mut link_lo, mut mirror_lo) = activate_mirror(&mut rt_lo);
    let before_bounds = mirror_lo.by_key("mover").unwrap().1.bounds().expect("initial bounds");

    let lo_commits = rt_lo.stats.commits;
    offset.set([50.0, 12.0]);
    focus_no_commit(&mut rt_lo, "btn-b", false);
    step_and_assert(&mut rt_lo, &mut link_lo, &mut mirror_lo, "live_offset + focus move");
    assert_eq!(rt_lo.stats.commits, lo_commits);
    let lo_st = rt_lo.core().a11y_last_walk_stats();
    assert!(!lo_st.focus_only, "live geometry binding must bypass focus_only: {lo_st:?}");
    assert!(lo_st.subtrees_skipped >= 6, "unmoved sibling cards still skipped: {lo_st:?}");
    let after_bounds = mirror_lo.by_key("mover").unwrap().1.bounds().expect("moved bounds");
    assert!((after_bounds.x0 - (before_bounds.x0 + 50.0)).abs() < 1e-6);
    assert!((after_bounds.y0 - (before_bounds.y0 + 12.0)).abs() < 1e-6);
}

#[test]
fn copied_subtree_rebases_root_up_so_parent_reuses_on_next_commit() {
    struct S {
        extra_child: bool,
        outside: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut head = col().key("fixed-head").size(260.0, 40.0);
        if s.extra_child {
            head = head.child(el().key("extra").size(10.0, 10.0));
        }
        col()
            .key("root")
            .size(320.0, 240.0)
            .child(
                col()
                    .key("wrapper")
                    .role("region")
                    .label("Wrapper")
                    .size(280.0, 120.0)
                    .child(head)
                    .child(memo("stable-card", 1u64, || make_card(0, "fixed"))),
            )
            .child(text(format!("outside={}", s.outside)).key("outside").size(100.0, 16.0))
    }
    let mut rt = Runtime::new(S { extra_child: false, outside: 0 }, view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // Commit 1: `fixed-head` grows in node count (same 40pt height), shifting `stable-card`'s
    // `i - wrapper` offset while `stable-card` itself stays clean and is reused via `copy_subtree`.
    rt.update(|s, _| s.extra_child = true);
    step_and_assert(&mut rt, &mut link, &mut mirror, "shift clean child offset under wrapper");
    let st1 = rt.core().a11y_last_walk_stats();
    assert!(st1.nodes_skipped >= 9, "stable-card must be copied on shift: {st1:?}");

    // Commit 2: mutate only an unrelated sibling outside `wrapper`. With `stable-card.up` rebased,
    // `wrapper` (12 nodes total) must now skip as a single clean subtree.
    rt.update(|s, _| s.outside = 1);
    step_and_assert(&mut rt, &mut link, &mut mirror, "parent wrapper skips after child up rebase");
    let st2 = rt.core().a11y_last_walk_stats();
    assert_eq!(st2.subtrees_skipped, 1, "entire wrapper subtree must skip as one: {st2:?}");
    assert_eq!(st2.nodes_skipped, 12, "all 12 wrapper nodes must be skipped: {st2:?}");
    assert_eq!(st2.nodes_visited, 2, "only root and outside should be visited: {st2:?}");
}

#[test]
fn scoped_focus_only_with_unrelated_input_help_cut_and_live_geometry() {
    struct S {
        ro: TextEdit,
        search: TextEdit,
        offset: LiveValue<[f32; 2]>,
        zoom: LiveValue<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(360.0, 560.0);
        for i in 0..6 {
            root = root.child(memo(format!("sc-bg-{i}"), 1u64, move || make_card(i, "steady")));
        }
        root.child(row().key("btn-a").role("button").label("A").focusable(true).size(60.0, 20.0))
            .child(row().key("btn-b").role("button").label("B").focusable(true).size(60.0, 20.0))
            .child(row().key("btn-c").role("button").label("C").focusable(true).size(60.0, 20.0))
            .child(
                text_input(&s.ro, tok::type_::BODY)
                    .key("ro-field")
                    .label("Read only")
                    .select_all_on_focus(true)
                    .size(200.0, 24.0),
            )
            .child(
                text_input(&s.search, tok::type_::BODY)
                    .key("search")
                    .label("Search")
                    .on_edit(|s: &mut S| &mut s.search)
                    .size(200.0, 24.0),
            )
            .child(
                row()
                    .key("tab-card")
                    .role("tab")
                    .label("Tab")
                    .focusable(true)
                    .hover_group_pointer()
                    .size(120.0, 44.0)
                    .help_when_descendant_truncated("title", "Full tab tooltip", None)
                    .child(
                        col()
                            .key("title")
                            .size(40.0, 40.0)
                            .child(
                                text("Ok")
                                    .key("rest-lbl")
                                    .truncate()
                                    .size(40.0, 18.0)
                                    .group_opacity(1.0, 0.0)
                                    .group_focus_within("tab-card"),
                            )
                            .child(
                                text("A very long truncated title string that overflows 40pt")
                                    .key("foc-lbl")
                                    .truncate()
                                    .size(40.0, 18.0)
                                    .group_opacity(0.0, 1.0)
                                    .group_focus_within("tab-card"),
                            ),
                    ),
            )
            .child(
                row()
                    .key("mover")
                    .role("button")
                    .label("Mover")
                    .size(80.0, 20.0)
                    .live_offset(&s.offset),
            )
            .child(
                el().key("zoomer")
                    .size(120.0, 40.0)
                    .origin(0.0, 0.0)
                    .live_scale(&s.zoom)
                    .child(row().key("zoom-btn").role("button").label("Zoomed").size(60.0, 20.0)),
            )
    }

    let offset = LiveValue::new([0.0_f32, 0.0]);
    let zoom = LiveValue::new(1.0_f32);
    let mut rt = Runtime::new(
        S {
            ro: TextEdit::new("hello"),
            search: TextEdit::new(""),
            offset: offset.clone(),
            zoom: zoom.clone(),
        },
        view,
        (360.0, 560.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);
    let commits = rt.stats.commits;

    // 1. Focus moves between ordinary buttons take O(1) focus_only even with unrelated inputs,
    //    help_when_descendant_truncated, live_offset, and live_scale present in the window.
    for (key, ctx) in [("btn-a", "focus btn-a"), ("btn-b", "focus btn-b"), ("btn-c", "focus btn-c")] {
        focus_no_commit(&mut rt, key, false);
        let upd = step_and_assert(&mut rt, &mut link, &mut mirror, ctx);
        assert_eq!(rt.stats.commits, commits);
        let st = rt.core().a11y_last_walk_stats();
        assert!(st.focus_only, "{ctx}: expected focus_only fast path: {st:?}");
        assert_eq!(st.nodes_visited, 0);
        assert_eq!(st.content_hashed, 0);
        assert!(upd.nodes.is_empty());
        assert_eq!(upd.focus, mirror.by_key(key).unwrap().0);
    }

    // 2. Entering and leaving a read-only input bypasses focus_only so input focus state updates.
    focus_no_commit(&mut rt, "ro-field", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "enter read-only input");
    assert_eq!(rt.stats.commits, commits);
    let st_in = rt.core().a11y_last_walk_stats();
    assert!(!st_in.focus_only, "entering input must bypass focus_only: {st_in:?}");
    assert!(st_in.subtrees_skipped >= 6);

    focus_no_commit(&mut rt, "btn-a", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "leave read-only input");
    assert_eq!(rt.stats.commits, commits);
    let st_out = rt.core().a11y_last_walk_stats();
    assert!(!st_out.focus_only, "leaving input must bypass focus_only: {st_out:?}");
    assert!(st_out.subtrees_skipped >= 6);

    // 3. Ordinary button moves resume focus_only immediately after blurring the input.
    focus_no_commit(&mut rt, "btn-b", false);
    let upd_b = step_and_assert(&mut rt, &mut link, &mut mirror, "resume focus_only after input blur");
    assert!(rt.core().a11y_last_walk_stats().focus_only);
    assert!(upd_b.nodes.is_empty());

    // 4. Focusing and blurring the help_cut_target tab flips its tooltip and bypasses focus_only.
    focus_no_commit(&mut rt, "tab-card", true);
    step_and_assert(&mut rt, &mut link, &mut mirror, "focus help_cut_target tab");
    assert!(!rt.core().a11y_last_walk_stats().focus_only);
    assert_eq!(mirror.by_key("tab-card").unwrap().1.description(), Some("Full tab tooltip"));

    focus_no_commit(&mut rt, "btn-a", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "blur help_cut_target tab");
    assert!(!rt.core().a11y_last_walk_stats().focus_only);
    assert_eq!(mirror.by_key("tab-card").unwrap().1.description(), None);

    // 5. Mutating live_offset or live_scale alongside a focus move bypasses focus_only and updates
    //    bounds; once steady again, subsequent button focus moves resume focus_only.
    let before_mover = mirror.by_key("mover").unwrap().1.bounds().expect("mover bounds");
    offset.set([24.0, 8.0]);
    focus_no_commit(&mut rt, "btn-b", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "live_offset change + focus move");
    assert!(!rt.core().a11y_last_walk_stats().focus_only);
    let after_mover = mirror.by_key("mover").unwrap().1.bounds().expect("moved mover bounds");
    assert!((after_mover.x0 - (before_mover.x0 + 24.0)).abs() < 1e-6);
    assert!((after_mover.y0 - (before_mover.y0 + 8.0)).abs() < 1e-6);

    focus_no_commit(&mut rt, "btn-c", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "steady live_offset resumes focus_only");
    assert!(rt.core().a11y_last_walk_stats().focus_only);

    let before_zoom = mirror.by_key("zoom-btn").unwrap().1.bounds().expect("zoom-btn bounds");
    zoom.set(1.5);
    focus_no_commit(&mut rt, "btn-a", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "live_scale change + focus move");
    assert!(!rt.core().a11y_last_walk_stats().focus_only);
    let after_zoom = mirror.by_key("zoom-btn").unwrap().1.bounds().expect("zoomed zoom-btn bounds");
    assert!(((after_zoom.x1 - after_zoom.x0) - (before_zoom.x1 - before_zoom.x0) * 1.5).abs() < 1e-3);

    focus_no_commit(&mut rt, "btn-b", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "steady live_scale resumes focus_only");
    assert!(rt.core().a11y_last_walk_stats().focus_only);

    // 6. Multi-hop focus through a select_all_on_focus read-only input between updates still
    //    bypasses focus_only via the input digest so AccessKit selection stays in parity.
    focus_no_commit(&mut rt, "ro-field", true);
    focus_no_commit(&mut rt, "btn-c", false);
    step_and_assert(&mut rt, &mut link, &mut mirror, "multi-hop through read-only input");
    assert!(!rt.core().a11y_last_walk_stats().focus_only);
    assert_eq!(rt.stats.commits, commits);
}
