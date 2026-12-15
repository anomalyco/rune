//! Regression tests for `El::virtual_row_set_pos` and eager `El::virtualize` ordered-set
//! item counting across AccessKit trees, incremental updates, and `memo` row reuse.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rune_a11y::{Node, NodeId, TreeUpdate};
use rune_core::fx::FxHashMap;

use crate::{AccessibilityLink, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, memo, row, text};

#[derive(Default)]
struct Mirror {
    nodes: FxHashMap<NodeId, Node>,
}

impl Mirror {
    fn apply(&mut self, update: TreeUpdate) {
        for (id, node) in update.nodes {
            self.nodes.insert(id, node);
        }
    }

    fn by_key(&self, key: &str) -> Option<(NodeId, &Node)> {
        self.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .map(|(&id, n)| (id, n))
    }
}

fn find_json<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_json(c, key))
}

#[test]
fn virtual_row_set_pos_excludes_dividers_keeps_memo_rows_on_prepend_and_handles_unknown_size() {
    #[derive(Clone)]
    enum Row {
        Divider { id: String, title: String },
        Article { id: String, title: String },
    }
    impl Row {
        fn id(&self) -> &str {
            match self {
                Row::Divider { id, .. } | Row::Article { id, .. } => id,
            }
        }
    }
    struct State {
        rows: Vec<Row>,
        known_total: bool,
        container_role: &'static str,
        builds: Rc<RefCell<HashMap<String, usize>>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let total = s.rows.iter().filter(|r| matches!(r, Row::Article { .. })).count();
        let mut ord = 0usize;
        let positions: Vec<Option<(usize, Option<usize>)>> = s
            .rows
            .iter()
            .map(|r| match r {
                Row::Divider { .. } => None,
                Row::Article { .. } => {
                    ord += 1;
                    Some((ord, s.known_total.then_some(total)))
                }
            })
            .collect();

        col().size(320.0, 400.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col()
                .key("feed")
                .role(s.container_role)
                .label("Timeline")
                .growth(GrowthSpec::default())
                .virtual_rows(
                    s.rows.len(),
                    40.0,
                    |s: &State, i| s.rows[i].id().into(),
                    |s: &State, i| match &s.rows[i] {
                        Row::Divider { title, .. } => text(title).h(40.0).role("heading"),
                        Row::Article { id, title } => {
                            let id_key = id.clone();
                            let title = title.clone();
                            let builds = s.builds.clone();
                            memo(id, 1u32, || {
                                *builds.borrow_mut().entry(id_key).or_insert(0) += 1;
                                el().role("article").label(title).h(40.0)
                            })
                        }
                    },
                )
                .virtual_row_set_pos(move |i| positions.get(i).copied().flatten()),
        )
    }

    let builds = Rc::new(RefCell::new(HashMap::new()));
    let initial = vec![
        Row::Divider { id: "d0".into(), title: "Today".into() },
        Row::Article { id: "a1".into(), title: "First".into() },
        Row::Article { id: "a2".into(), title: "Second".into() },
        Row::Divider { id: "d1".into(), title: "Yesterday".into() },
        Row::Article { id: "a3".into(), title: "Third".into() },
    ];
    let mut rt = Runtime::new(
        State { rows: initial, known_total: true, container_role: "feed", builds: builds.clone() },
        view,
        (320.0, 400.0),
        Env::new(true, 1.0),
    );
    let mut link = AccessibilityLink::new();
    let mut mirror = Mirror::default();
    link.activate();
    rt.frame(0.0);
    if let Some(u) = link.service(&mut rt, "App") {
        mirror.apply(u);
    }

    // 1. Initial feed: 3 articles report 1..3 of 3; dividers get no position.
    let tree = rt.accessibility_json();
    let feed = find_json(&tree, "feed").unwrap();
    assert_eq!(feed["setSize"], 3, "feed setSize must equal article count, not 5");
    assert!(find_json(&tree, "d0").unwrap()["position"].is_null());
    assert!(find_json(&tree, "d1").unwrap()["position"].is_null());
    assert_eq!(find_json(&tree, "a1").unwrap()["position"], 1);
    assert_eq!(find_json(&tree, "a2").unwrap()["position"], 2);
    assert_eq!(find_json(&tree, "a3").unwrap()["position"], 3);
    assert_eq!(mirror.by_key("feed").unwrap().1.size_of_set(), Some(3));
    assert_eq!(mirror.by_key("a1").unwrap().1.position_in_set(), Some(0));
    assert_eq!(mirror.by_key("a3").unwrap().1.position_in_set(), Some(2));
    assert!(mirror.by_key("a1").unwrap().1.size_of_set().is_none(), "unlevelled feed owns setSize");
    assert_eq!(builds.borrow().get("a1").copied(), Some(1));
    assert_eq!(builds.borrow().get("a2").copied(), Some(1));
    assert_eq!(builds.borrow().get("a3").copied(), Some(1));

    // 2. Prepend a divider + article at top: existing memo rows MUST NOT rebuild,
    // while incremental AccessKit updates shift positions to 1..4 of 4.
    rt.update(|s, _| {
        s.rows.insert(0, Row::Article { id: "a0".into(), title: "Prepended".into() });
        s.rows.insert(0, Row::Divider { id: "d-pre".into(), title: "Earlier".into() });
    });
    rt.frame(0.016);
    let update = link.service(&mut rt, "App").expect("prepend updates a11y tree");
    mirror.apply(update);

    assert_eq!(builds.borrow().get("a0").copied(), Some(1), "new prepended row builds once");
    assert_eq!(builds.borrow().get("a1").copied(), Some(1), "a1 memo must NOT invalidate on prepend");
    assert_eq!(builds.borrow().get("a2").copied(), Some(1), "a2 memo must NOT invalidate on prepend");
    assert_eq!(builds.borrow().get("a3").copied(), Some(1), "a3 memo must NOT invalidate on prepend");

    assert_eq!(mirror.by_key("feed").unwrap().1.size_of_set(), Some(4));
    assert!(mirror.by_key("d-pre").unwrap().1.position_in_set().is_none());
    assert!(mirror.by_key("d0").unwrap().1.position_in_set().is_none());
    assert_eq!(mirror.by_key("a0").unwrap().1.position_in_set(), Some(0));
    assert_eq!(mirror.by_key("a1").unwrap().1.position_in_set(), Some(1));
    assert_eq!(mirror.by_key("a2").unwrap().1.position_in_set(), Some(2));
    assert_eq!(mirror.by_key("a3").unwrap().1.position_in_set(), Some(3));

    // 3. Unknown set size (`None`): omits `size_of_set` on container (suppressing keys.len()
    // fallback!) and on items, while keeping 1-based positions.
    rt.update(|s, _| s.known_total = false);
    rt.frame(0.032);
    let update = link.service(&mut rt, "App").expect("unknown total updates a11y tree");
    mirror.apply(update);

    assert_eq!(
        mirror.by_key("feed").unwrap().1.size_of_set(),
        None,
        "unknown total must suppress container keys.len() fallback",
    );
    assert_eq!(mirror.by_key("a0").unwrap().1.position_in_set(), Some(0));
    assert_eq!(mirror.by_key("a0").unwrap().1.size_of_set(), None);
    assert_eq!(mirror.by_key("a3").unwrap().1.position_in_set(), Some(3));
    assert_eq!(mirror.by_key("a3").unwrap().1.size_of_set(), None);

    // 4. Non-ordered-set container (`log`) with unknown total also omits per-item `size_of_set`,
    // and restores it when total becomes known.
    rt.update(|s, _| s.container_role = "log");
    rt.frame(0.048);
    if let Some(u) = link.service(&mut rt, "App") {
        mirror.apply(u);
    }
    assert_eq!(mirror.by_key("feed").unwrap().1.size_of_set(), None);
    assert_eq!(mirror.by_key("a0").unwrap().1.position_in_set(), Some(0));
    assert_eq!(mirror.by_key("a0").unwrap().1.size_of_set(), None);

    rt.update(|s, _| s.known_total = true);
    rt.frame(0.064);
    let update = link.service(&mut rt, "App").expect("known total in log updates item size_of_set");
    mirror.apply(update);
    assert_eq!(mirror.by_key("feed").unwrap().1.size_of_set(), None);
    assert_eq!(mirror.by_key("a0").unwrap().1.size_of_set(), Some(4));
    assert_eq!(mirror.by_key("a3").unwrap().1.size_of_set(), Some(4));
}

#[test]
fn virtual_row_set_pos_invoked_only_for_mounted_rows_and_none_suppresses_item_role() {
    struct State {
        called: Rc<RefCell<HashSet<usize>>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let called = s.called.clone();
        col().size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col()
                .key("rows")
                .role("feed")
                .label("Big feed")
                .growth(GrowthSpec::default())
                .virtual_rows(
                    1_000,
                    25.0,
                    |_: &State, i| format!("r{i}").into(),
                    |_: &State, i| el().role("article").label(format!("Row {i}")).h(25.0),
                )
                .virtual_row_set_pos(move |i| {
                    called.borrow_mut().insert(i);
                    // Mark index 0 as a non-item even though it carries role("article").
                    if i == 0 {
                        None
                    } else {
                        Some((i, Some(999)))
                    }
                }),
        )
    }

    let called = Rc::new(RefCell::new(HashSet::new()));
    let mut rt = Runtime::new(State { called: called.clone() }, view, (300.0, 200.0), Env::new(true, 1.0));
    for _ in 0..4 {
        rt.frame(0.0);
    }
    let mounted = rt.commit.virtuals["#0/rows"].range.clone();
    assert!(mounted.len() < 150, "list must be windowed: {mounted:?}");
    called.borrow_mut().clear();

    let tree = rt.accessibility_json();
    let seen = called.borrow();
    assert!(!seen.is_empty(), "callback must run for mounted rows");
    assert!(
        seen.iter().all(|i| mounted.contains(i)),
        "callback must never run for unmounted rows; mounted={mounted:?}, called={seen:?}",
    );

    let feed = find_json(&tree, "rows").unwrap();
    assert_eq!(feed["setSize"], 999);
    // Index 0 returned None despite role("article") -> no position or setSize.
    let r0 = find_json(&tree, "r0").unwrap();
    assert!(r0["position"].is_null(), "None from callback must omit position: {r0}");
    assert!(r0["setSize"].is_null(), "None from callback must omit setSize: {r0}");
    // Index 1 returned Some((1, Some(999))) -> 1-based position 1.
    let r1 = find_json(&tree, "r1").unwrap();
    assert_eq!(r1["position"], 1);
}

#[test]
fn virtual_row_set_pos_supports_levelled_flat_trees_and_explicit_row_override() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // Levelled flat tree: 2 top-level nodes; first has 3 level-2 children.
        const SPEC: [(u32, usize, usize); 5] = [
            (1, 1, 2),
            (2, 1, 3),
            (2, 2, 3),
            (2, 3, 3),
            (1, 2, 2),
        ];
        col().size(300.0, 300.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col()
                .key("tree")
                .role("tree")
                .label("Files")
                .growth(GrowthSpec::default())
                .virtual_rows(
                    SPEC.len(),
                    24.0,
                    |_: &(), i| format!("t{i}").into(),
                    |_: &(), i| {
                        let base = el().role("treeitem").label(format!("Item {i}")).level(SPEC[i].0).h(24.0);
                        // Explicit position_in_set on row 4 overrides callback.
                        if i == 4 { base.position_in_set(9, 10) } else { base }
                    },
                )
                .virtual_row_set_pos(|i| Some((SPEC[i].1, Some(SPEC[i].2)))),
        )
    }

    let mut rt = Runtime::new((), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.016);
    let tree = rt.accessibility_json();
    // Row 4 is also level 1 with explicit size 10, overriding shallowest level size.
    assert_eq!(find_json(&tree, "t0").unwrap()["position"], 1);
    assert_eq!(find_json(&tree, "t0").unwrap()["setSize"], 2);
    assert_eq!(find_json(&tree, "t1").unwrap()["position"], 1);
    assert_eq!(find_json(&tree, "t1").unwrap()["setSize"], 3);
    assert_eq!(find_json(&tree, "t2").unwrap()["position"], 2);
    assert_eq!(find_json(&tree, "t2").unwrap()["setSize"], 3);
    assert_eq!(find_json(&tree, "t4").unwrap()["position"], 9);
    assert_eq!(find_json(&tree, "t4").unwrap()["setSize"], 10);
}

#[test]
fn eager_virtualize_counts_only_ordered_set_item_roles_including_offscreen_rows() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // 40 eager rows: every 4th row (10 rows) is a heading, row 2 is a11y_hidden article -> 29 visible articles.
        let children: Vec<El> = (0..40)
            .map(|i| {
                if i % 4 == 0 {
                    text(format!("Section {}", i / 4)).key(format!("r{i}")).role("heading").h(30.0)
                } else if i == 2 {
                    el().key(format!("r{i}")).role("article").label("Hidden").a11y_hidden().h(30.0)
                } else {
                    memo(format!("r{i}"), 0u32, || {
                        el().role("article").label(format!("Article {i}")).h(30.0)
                    })
                }
            })
            .collect();
        col().key("scroller").size(300.0, 150.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col()
                .key("feed")
                .role("feed")
                .label("News")
                .growth(GrowthSpec::default())
                .virtualize(30.0)
                .children(children),
        )
    }

    let mut rt = Runtime::new((), view, (300.0, 150.0), Env::new(true, 1.0));
    for _ in 0..4 {
        rt.frame(0.0);
    }
    let mounted = rt.commit.virtuals["scroller/feed"].range.clone();
    assert!(mounted.end < 40, "offscreen rows must be culled: {mounted:?}");

    let tree = rt.accessibility_json();
    let feed = find_json(&tree, "feed").unwrap();
    assert_eq!(feed["setSize"], 29, "eager virtualize must count only visible ordered-set items");
    assert!(find_json(&tree, "r0").unwrap()["position"].is_null(), "heading has no position");
    assert_eq!(find_json(&tree, "r1").unwrap()["position"], 1, "first article is 1");
    assert!(find_json(&tree, "r2").is_none(), "a11y_hidden article is omitted from tree");
    assert_eq!(find_json(&tree, "r3").unwrap()["position"], 2, "second visible article skips hidden r2");
    assert!(find_json(&tree, "r4").unwrap()["position"].is_null(), "second heading has no position");
    assert_eq!(find_json(&tree, "r5").unwrap()["position"], 3, "third visible article skips heading r4");

    // Scroll down to reveal later articles (e.g. r21) and verify offscreen items above were counted.
    rt.update(|_, tx| tx.scroll_key_to("r21", 0.0));
    for _ in 0..6 {
        rt.frame(0.016);
    }
    let tree = rt.accessibility_json();
    // Before r21: 6 headings (0,4,8,12,16,20) + 1 hidden (2) = 7 non-items -> 21 - 7 = 14 articles before r21 -> r21 is 15th!
    assert_eq!(find_json(&tree, "feed").unwrap()["setSize"], 29);
    assert_eq!(find_json(&tree, "r21").unwrap()["position"], 15);
    assert!(find_json(&tree, "r20").unwrap()["position"].is_null());
}

#[test]
fn eager_virtualize_rows_count_in_treegrid_but_not_plain_grid() {
    fn view(container_role: &&'static str, _: &mut Cx<&'static str>) -> El {
        let children = vec![
            text("Group").key("r0").role("heading").h(24.0),
            row().key("r1").role("row").label("First").h(24.0),
            row().key("r2").role("row").label("Second").h(24.0),
        ];
        col().size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col()
                .key("tbl")
                .role(container_role)
                .label("Table")
                .growth(GrowthSpec::default())
                .virtualize(24.0)
                .children(children),
        )
    }

    // TreeGrid is both ordered_set and table_container: rows get 1..2 of 2 for set position,
    // while keeping table row_count (3) and row_index (2, 3).
    let mut tg = Runtime::new("treegrid", view, (300.0, 200.0), Env::new(true, 1.0));
    tg.frame(0.0);
    tg.frame(0.016);
    let tree = tg.accessibility_json();
    assert_eq!(find_json(&tree, "tbl").unwrap()["setSize"], 2);
    assert_eq!(find_json(&tree, "tbl").unwrap()["rowCount"], 3);
    assert!(find_json(&tree, "r0").unwrap()["position"].is_null());
    assert_eq!(find_json(&tree, "r1").unwrap()["position"], 1);
    assert_eq!(find_json(&tree, "r1").unwrap()["rowIndex"], 2);
    assert_eq!(find_json(&tree, "r2").unwrap()["position"], 2);
    assert_eq!(find_json(&tree, "r2").unwrap()["rowIndex"], 3);

    // Plain Grid is NOT an ordered_set: rows get rowCount/rowIndex only, no setSize/position.
    let mut grid = Runtime::new("grid", view, (300.0, 200.0), Env::new(true, 1.0));
    grid.frame(0.0);
    grid.frame(0.016);
    let tree = grid.accessibility_json();
    assert!(find_json(&tree, "tbl").unwrap()["setSize"].is_null());
    assert_eq!(find_json(&tree, "tbl").unwrap()["rowCount"], 3);
    assert!(find_json(&tree, "r1").unwrap()["position"].is_null());
    assert_eq!(find_json(&tree, "r1").unwrap()["rowIndex"], 2);
}
