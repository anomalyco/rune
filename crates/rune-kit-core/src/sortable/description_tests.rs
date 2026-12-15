//! Headless accessibility tests for `SortableItem::description` and `SortableGroup::description`
//! (issue #4661).

use std::borrow::Cow;

use rune::accesskit::{Live, Role};
use rune::{Cx, El, Env, Key, KeyEvent, Runtime, el, text};

use super::*;
use crate::Kit;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BuildMode {
    EagerFlat,
    EagerGrouped,
    Virtual,
}

#[derive(Clone)]
struct RowSpec {
    id: String,
    label: String,
    descriptions: Vec<String>,
}

impl RowSpec {
    fn plain(id: &str, label: &str) -> Self {
        Self { id: id.into(), label: label.into(), descriptions: Vec::new() }
    }

    fn described(id: &str, label: &str, descriptions: &[&str]) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            descriptions: descriptions.iter().map(|s| (*s).to_owned()).collect(),
        }
    }
}

struct DescApp {
    mode: BuildMode,
    tree_mode: bool,
    rows: Vec<RowSpec>,
    sortable: SortableState,
    version: u64,
}

fn build_item(spec: &RowSpec) -> SortableItem {
    let mut item = SortableItem::new(
        &spec.id,
        &spec.label,
        el().w_full().h(32.0).child(text(&spec.label)),
    );
    for desc in &spec.descriptions {
        item = item.description(desc.as_str());
    }
    item
}

fn desc_view(s: &DescApp, _: &mut Cx<DescApp>) -> El {
    let k = Kit::neutral(true);
    let list = SortableList::new("refs")
        .label("External references")
        .tree(s.tree_mode)
        .gap(0.0)
        .state(&s.sortable, |s: &mut DescApp| &mut s.sortable);

    let list = match s.mode {
        BuildMode::EagerFlat => list.items(s.rows.iter().map(build_item)),
        BuildMode::EagerGrouped => list
            .groups([SortableGroup::new("g1", "References").items(s.rows.iter().map(build_item))]),
        BuildMode::Virtual => list
            .virtual_rows(
                s.rows.len(),
                32.0,
                |s: &DescApp, i| Cow::Borrowed(s.rows[i].id.as_str()),
                |s: &DescApp, i| build_item(&s.rows[i]),
            )
            .virtual_rows_version(s.version),
    };

    list.build(&k)
}

fn step_frames<S: 'static>(rt: &mut Runtime<S>, count: usize) {
    for _ in 0..count {
        rt.frame(1.0 / 60.0);
    }
}

fn slot_description<S: 'static>(rt: &Runtime<S>, role: Role, label: &str) -> Option<String> {
    let tree = rt.accessibility_tree();
    let (_, node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.role() == role && n.label() == Some(label))
        .unwrap_or_else(|| panic!("missing {role:?} node labelled {label:?}"));
    node.description().map(str::to_owned)
}

fn polite_announcements<S: 'static>(rt: &Runtime<S>) -> Vec<String> {
    rt.accessibility_tree()
        .nodes
        .into_iter()
        .filter_map(|(_, n)| {
            (n.live() == Some(Live::Polite)).then(|| n.label().map(str::to_owned)).flatten()
        })
        .collect()
}

#[test]
fn sortable_item_description_populates_slot_and_omits_blanks() {
    let rows = vec![
        RowSpec::described("r1", "site-plan.dwg", &["File not found"]),
        RowSpec::plain("r2", "elevations.dwg"),
        RowSpec::described("r3", "empty.dwg", &[""]),
        RowSpec::described("r4", "spaces.dwg", &["   \t\n  "]),
        RowSpec::described("r5", "cleared.dwg", &["Sync warning", "   "]),
        RowSpec::described("r6", "replaced.dwg", &["Outdated", "Up to date"]),
    ];

    for (mode, mode_tag) in [
        (BuildMode::EagerFlat, "eager-flat"),
        (BuildMode::EagerGrouped, "eager-grouped"),
        (BuildMode::Virtual, "virtual"),
    ] {
        for (tree_mode, role) in [(false, Role::ListItem), (true, Role::TreeItem)] {
            let app = DescApp {
                mode,
                tree_mode,
                rows: rows.clone(),
                sortable: SortableState::new(),
                version: 0,
            };
            let mut rt = Runtime::new(app, desc_view, (280.0, 400.0), Env::new(true, 1.0));
            step_frames(&mut rt, 2);

            assert_eq!(
                slot_description(&rt, role, "site-plan.dwg").as_deref(),
                Some("File not found"),
                "non-blank description missing ({mode_tag}, tree={tree_mode})"
            );
            assert_eq!(
                slot_description(&rt, role, "elevations.dwg"),
                None,
                "omitted description should stay None ({mode_tag}, tree={tree_mode})"
            );
            assert_eq!(
                slot_description(&rt, role, "empty.dwg"),
                None,
                "empty description should be omitted ({mode_tag}, tree={tree_mode})"
            );
            assert_eq!(
                slot_description(&rt, role, "spaces.dwg"),
                None,
                "whitespace-only description should be omitted ({mode_tag}, tree={tree_mode})"
            );
            assert_eq!(
                slot_description(&rt, role, "cleared.dwg"),
                None,
                "chaining blank description should clear earlier value ({mode_tag}, tree={tree_mode})"
            );
            assert_eq!(
                slot_description(&rt, role, "replaced.dwg").as_deref(),
                Some("Up to date"),
                "later non-blank description should win ({mode_tag}, tree={tree_mode})"
            );

            // Dynamic update and clearing to blank reflected after re-frame.
            rt.update(|s, _| {
                s.rows[0].descriptions = vec!["Reloading".into()];
                s.rows[1].descriptions = vec!["Modified externally".into()];
                s.version += 1;
            });
            step_frames(&mut rt, 2);
            assert_eq!(
                slot_description(&rt, role, "site-plan.dwg").as_deref(),
                Some("Reloading"),
                "updated description should propagate ({mode_tag}, tree={tree_mode})"
            );
            assert_eq!(
                slot_description(&rt, role, "elevations.dwg").as_deref(),
                Some("Modified externally"),
                "newly added description should propagate ({mode_tag}, tree={tree_mode})"
            );

            rt.update(|s, _| {
                s.rows[0].descriptions = vec!["  ".into()];
                s.version += 1;
            });
            step_frames(&mut rt, 2);
            assert_eq!(
                slot_description(&rt, role, "site-plan.dwg"),
                None,
                "clearing description to blank should remove it ({mode_tag}, tree={tree_mode})"
            );
        }
    }
}

#[test]
fn sortable_item_description_does_not_pollute_drag_announcements() {
    let app = DescApp {
        mode: BuildMode::EagerFlat,
        tree_mode: false,
        rows: vec![
            RowSpec::described("r1", "site-plan.dwg", &["File not found"]),
            RowSpec::plain("r2", "sections.dwg"),
        ],
        sortable: SortableState::new(),
        version: 0,
    };
    let mut rt = Runtime::new(app, desc_view, (280.0, 240.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);

    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("r1"));
    let announcements = polite_announcements(&rt);
    assert!(
        announcements.iter().any(|m| m.contains("Picked up site-plan.dwg")),
        "expected lift announcement using label: {announcements:?}"
    );
    assert!(
        announcements.iter().all(|m| !m.contains("File not found")),
        "description must not pollute drag announcement: {announcements:?}"
    );
}

#[test]
fn sortable_group_description_populates_group_and_omits_blanks() {
    struct MultiGroupApp {
        sortable: SortableState,
    }

    fn view(s: &MultiGroupApp, _: &mut Cx<MultiGroupApp>) -> El {
        let k = Kit::neutral(true);
        let row = |id: &str, lbl: &str| SortableItem::new(id, lbl, el().w_full().h(28.0).child(text(lbl)));
        SortableList::new("board")
            .label("Drawings")
            .state(&s.sortable, |s: &mut MultiGroupApp| &mut s.sortable)
            .groups([
                SortableGroup::new("g1", "Active")
                    .description("2 files missing")
                    .item(row("a", "plan.dwg")),
                SortableGroup::new("g2", "Archived").item(row("b", "old.dwg")),
                SortableGroup::new("g3", "Empty desc")
                    .description("")
                    .item(row("c", "c.dwg")),
                SortableGroup::new("g4", "Blank desc")
                    .description("  \t ")
                    .item(row("d", "d.dwg")),
                SortableGroup::new("g5", "Cleared desc")
                    .description("Temporary")
                    .description("")
                    .item(row("e", "e.dwg")),
            ])
            .build(&k)
    }

    let mut rt = Runtime::new(
        MultiGroupApp { sortable: SortableState::new() },
        view,
        (280.0, 480.0),
        Env::new(true, 1.0),
    );
    step_frames(&mut rt, 2);

    assert_eq!(slot_description(&rt, Role::Group, "Active").as_deref(), Some("2 files missing"));
    assert_eq!(slot_description(&rt, Role::Group, "Archived"), None);
    assert_eq!(slot_description(&rt, Role::Group, "Empty desc"), None);
    assert_eq!(slot_description(&rt, Role::Group, "Blank desc"), None);
    assert_eq!(slot_description(&rt, Role::Group, "Cleared desc"), None);
}
