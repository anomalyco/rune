//! The accessibility tree the runtime builds, and the actions it runs.

use rune_a11y::{Action as Ak, ActionData, ActionRequest, Role, TreeId};
use serde_json::Value;

use crate::{Cx, El, Env, GrowthSpec, LiveRegion, Runtime, ScrollSpec, TextEdit, col, row, text, text_input};
use super::tests_support::{actions, find, states};

fn count(v: &Value) -> usize {
    1 + v["children"].as_array().map_or(0, |c| c.iter().map(count).sum())
}

fn request<S>(rt: &Runtime<S>, key: &str, action: Ak, data: Option<ActionData>) -> ActionRequest {
    let tree = rt.accessibility_tree();
    let (id, _) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).expect("node keyed so");
    ActionRequest { action, target_tree: TreeId::ROOT, target_node: *id, data }
}

#[derive(Default)]
struct Form {
    presses: u32,
    on: bool,
    open: bool,
    level: i32,
    name: TextEdit,
    menu: u32,
}

fn form(s: &Form, _: &mut Cx<Form>) -> El {
    col().w_full().gap(8.0)
        .child(text("Settings").key("title").role("heading").level(1))
        .child(row().key("save").role("button").focusable(true).on_press(|s: &mut Form| s.presses += 1)
            .on_secondary_press(|s: &mut Form, _, _| s.menu += 1)
            .child(text("Save")))
        .child(row().key("close").role("button").label("Close window").focusable(true).on_press(|s: &mut Form| s.presses += 10)
            .child(crate::el().key("x").role("icon").size(12.0, 12.0)))
        .child(row().key("wifi").role("switch").checked(s.on).focusable(true).on_press(|s: &mut Form| s.on = !s.on)
            .child(text("Wi-Fi")))
        .child(row().key("more").role("button").expanded(s.open).focusable(true).on_press(|s: &mut Form| s.open = !s.open)
            .child(text("More")))
        .child(crate::el().key("volume").role("slider").range_value(f64::from(s.level), 0.0, 10.0).range_step(1.0)
            .label("Volume").size(100.0, 12.0)
            .on_step(|s: &mut Form, d, _| s.level = (s.level + d).clamp(0, 10)))
        .child(text_input(&s.name, crate::tok::type_::BODY).key("name").single_line().w(200.0)
            .on_edit(|s: &mut Form| &mut s.name))
        .child(row().key("off").role("button").disabled(true).child(text("Unavailable")))
        .child(text("Saved").key("status").role("status"))
        .child(text("Decoration").key("deco").a11y_hidden())
}

fn form_rt() -> Runtime<Form> {
    let mut rt = Runtime::new(Form::default(), form, (400.0, 500.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt
}

#[test]
fn controls_report_role_name_value_states_and_actions() {
    let rt = form_rt();
    let tree = rt.accessibility_json();
    assert_eq!(tree["role"], "window");
    let title = find(&tree, "title").unwrap();
    assert_eq!((title["role"].as_str(), title["name"].as_str(), title["level"].as_u64()), (Some("heading"), Some("Settings"), Some(1)));
    let save = find(&tree, "save").unwrap();
    assert_eq!((save["role"].as_str(), save["name"].as_str()), (Some("button"), Some("Save")));
    assert!(actions(save).contains(&"click") && actions(save).contains(&"focus") && actions(save).contains(&"context-menu"));
    let close = find(&tree, "close").unwrap();
    assert_eq!(close["name"], "Close window", "an icon-only button takes its label");
    let wifi = find(&tree, "wifi").unwrap();
    assert_eq!((wifi["role"].as_str(), wifi["name"].as_str()), (Some("switch"), Some("Wi-Fi")));
    assert!(states(wifi).contains(&"unchecked"));
    let more = find(&tree, "more").unwrap();
    assert!(states(more).contains(&"collapsed") && actions(more).contains(&"expand"));
    let volume = find(&tree, "volume").unwrap();
    assert_eq!(volume["role"], "slider");
    assert_eq!(volume["range"], serde_json::json!([0.0, 0.0, 10.0, 1.0]));
    assert!(actions(volume).contains(&"increment"));
    let name = find(&tree, "name").unwrap();
    assert_eq!(name["role"], "text-input");
    assert!(actions(name).contains(&"set-value"));
    let off = find(&tree, "off").unwrap();
    assert!(states(off).contains(&"disabled") && actions(off).is_empty());
    let status = find(&tree, "status").unwrap();
    assert!(states(status).contains(&"live-polite"));
    assert!(find(&tree, "deco").is_none(), "a11y_hidden leaves the tree");
    let b = save["bounds"].as_array().unwrap();
    assert!(b[2].as_f64().unwrap() > 0.0 && b[3].as_f64().unwrap() > 0.0, "bounds in points: {b:?}");
}

#[test]
fn actions_run_the_same_handlers_as_pointer_and_keys() {
    let mut rt = form_rt();
    let click = request(&rt, "save", Ak::Click, None);
    assert!(rt.a11y_action(&click));
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 1);
    let menu = request(&rt, "save", Ak::ShowContextMenu, None);
    assert!(rt.a11y_action(&menu));
    rt.frame(0.0);
    assert_eq!(rt.state.menu, 1);
    let toggle = request(&rt, "wifi", Ak::Click, None);
    rt.a11y_action(&toggle);
    rt.frame(0.0);
    assert!(rt.state.on);
    assert!(states(find(&rt.accessibility_json(), "wifi").unwrap()).contains(&"checked"));
    let expand = request(&rt, "more", Ak::Expand, None);
    assert!(rt.a11y_action(&expand));
    rt.frame(0.0);
    assert!(rt.state.open);
    let expand_again = request(&rt, "more", Ak::Expand, None);
    assert!(!rt.a11y_action(&expand_again), "expanding an open disclosure does nothing");
    for _ in 0..3 {
        let up = request(&rt, "volume", Ak::Increment, None);
        rt.a11y_action(&up);
        rt.frame(0.0);
    }
    assert_eq!(rt.state.level, 3);
    let to_seven = request(&rt, "volume", Ak::SetValue, Some(ActionData::NumericValue(7.2)));
    assert!(rt.a11y_action(&to_seven), "a slider with a step takes a number");
    rt.frame(0.0);
    assert_eq!(rt.state.level, 7, "set as steps through on_step, rounded to a step");
    let set = request(&rt, "name", Ak::SetValue, Some(ActionData::Value("Ada".into())));
    assert!(rt.a11y_action(&set));
    rt.frame(0.0);
    assert_eq!(rt.state.name.text, "Ada");
    let tree = rt.accessibility_json();
    let name = find(&tree, "name").unwrap();
    assert_eq!(name["value"], "Ada");
    assert!(states(name).contains(&"focused"), "editing focuses the field: {name}");
    let off = request(&rt, "off", Ak::Click, None);
    assert!(!rt.a11y_action(&off), "a disabled control takes no action");
}

#[test]
fn focus_moves_through_the_tree() {
    let mut rt = form_rt();
    assert_eq!(rt.accessibility_tree().focus, super::tree::ROOT);
    let focus = request(&rt, "save", Ak::Focus, None);
    assert!(rt.a11y_action(&focus));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    assert_eq!(tree.nodes.iter().find(|(id, _)| *id == tree.focus).and_then(|(_, n)| n.author_id()), Some("save"));
}

#[test]
fn updates_send_only_what_changed_and_nothing_while_inactive() {
    let mut rt = form_rt();
    assert!(rt.a11y_update().is_none(), "no client, no tree");
    rt.a11y_activate("Form");
    let full = rt.a11y_update().expect("first update after activation");
    assert!(full.tree.is_some() && full.nodes.len() > 10);
    assert!(rt.a11y_update().is_none(), "nothing changed");
    rt.frame(0.0);
    assert!(rt.a11y_update().is_none(), "an idle frame changes nothing");
    let toggle = request(&rt, "wifi", Ak::Click, None);
    rt.a11y_action(&toggle);
    rt.frame(0.0);
    let update = rt.a11y_update().expect("the switch changed");
    assert!(update.tree.is_none());
    assert!(update.nodes.len() <= 3, "only the switch and what moved: {:?}", update.nodes.iter().map(|(_, n)| n.role()).collect::<Vec<_>>());
    assert!(update.nodes.iter().any(|(_, n)| n.author_id() == Some("wifi")));
    rt.a11y_deactivate();
    rt.frame(0.0);
    assert!(rt.a11y_update().is_none());
}

/// A window closed and opened again keeps its runtime but gets a new adapter, which AccessKit
/// may already hold active (AT-SPI turned on): its first update must hold the whole tree, or
/// AccessKit panics building the tree from it.
#[test]
fn a_reopened_surface_gets_the_whole_tree() {
    let mut rt = form_rt();
    let mut first = crate::AccessibilityLink::new();
    first.activate();
    assert!(first.service(&mut rt, "Form").expect("activated").tree.is_some());
    let toggle = request(&rt, "wifi", Ak::Click, None);
    rt.a11y_action(&toggle);
    rt.frame(0.0);
    assert!(first.service(&mut rt, "Form").expect("the switch changed").tree.is_none());
    drop(first);
    let mut second = crate::AccessibilityLink::new();
    rt.frame(0.0);
    assert!(second.service(&mut rt, "Form").is_none(), "nothing before the new client asks");
    second.activate();
    assert!(second.service(&mut rt, "Form").expect("activated").tree.is_some());
}

#[derive(Default)]
struct List { rows: usize }

fn list(s: &List, _: &mut Cx<List>) -> El {
    col().key("scroller").w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false }).child(
        col().key("rows").role("list").growth(GrowthSpec::default()).virtual_rows(s.rows, 20.0,
            |_: &List, i| format!("row-{i}").into(),
            |_: &List, i| row().role("listitem").h(20.0).child(text(format!("Entry {i}")))),
    )
}

#[test]
fn virtual_lists_report_their_size_and_rows_their_place() {
    let mut rt = Runtime::new(List { rows: 10_000 }, list, (300.0, 200.0), Env::new(true, 1.0));
    for _ in 0..4 { rt.frame(0.0); }
    let tree = rt.accessibility_json();
    let rows = find(&tree, "rows").unwrap();
    assert_eq!(rows["setSize"], 10_000);
    let first = find(&tree, "row-0").unwrap();
    // Read through its text, not named from it too (it takes no focus).
    assert_eq!((first["position"].as_u64(), first["name"].as_str()), (Some(1), None));
    assert_eq!(first["children"][0]["name"], "Entry 0");
    assert!(count(&tree) < 400, "only mounted rows: {}", count(&tree));
    let scroller = find(&tree, "scroller").unwrap();
    assert_eq!(scroller["role"], "scroll-view");
    assert!(states(scroller).contains(&"clips") && actions(scroller).contains(&"scroll-down"));
    let down = request(&rt, "scroller", Ak::ScrollDown, None);
    assert!(rt.a11y_action(&down));
    for _ in 0..4 { rt.frame(0.0); }
    let tree = rt.accessibility_json();
    let y = find(&tree, "scroller").unwrap()["scroll"][1].as_f64().unwrap();
    assert!(y > 100.0, "a page down scrolled: {y}");
}

/// A document's list item is read through its children (ARIA names a listitem from its author
/// alone), so VoiceOver doesn't hear it twice; one that takes focus says its content as its name.
#[test]
fn list_items_are_named_from_their_content_only_when_they_take_focus() {
    struct S;
    let view = |_: &S, _: &mut Cx<S>| -> El {
        col().role("list")
            .child(row().key("doc").role("listitem").child(text("•")).child(text("A point in a paper")))
            .child(row().key("nav").role("listitem").focusable(true).child(text("Charlie")))
            .child(row().key("named").role("listitem").label("Given").child(text("words")))
    };
    let mut rt = Runtime::new(S, view, (300.0, 200.0), Env::new(true, 1.0));
    for _ in 0..2 { rt.frame(0.0); }
    let tree = rt.accessibility_json();
    let doc = find(&tree, "doc").unwrap();
    assert!(doc["name"].is_null(), "{doc}");
    let words: Vec<_> = doc["children"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap_or_default().to_owned()).collect();
    assert_eq!(words, ["•", "A point in a paper"]);
    assert_eq!(find(&tree, "nav").unwrap()["name"], "Charlie");
    assert_eq!(find(&tree, "named").unwrap()["name"], "Given");
}

#[test]
fn scrolling_changes_only_the_viewport_node() {
    // 20 rows (400 pt) fit within initial overscan so scroll-only delta stays free of overscan churn.
    let mut rt = Runtime::new(List { rows: 20 }, list, (300.0, 200.0), Env::new(true, 1.0));
    for _ in 0..4 { rt.frame(0.0); }
    rt.a11y_activate("List");
    rt.a11y_update();
    let down = request(&rt, "scroller", Ak::SetScrollOffset, Some(ActionData::SetScrollOffset(rune_a11y::Point { x: 0.0, y: 40.0 })));
    rt.a11y_action(&down);
    rt.frame(0.0);
    let update = rt.a11y_update().expect("scrolled");
    let changed: Vec<_> = update.nodes.iter().map(|(_, n)| n.author_id().unwrap_or("")).collect();
    assert!(changed.contains(&"scroller"), "{changed:?}");
    assert!(update.nodes.iter().all(|(_, n)| n.role() != Role::Label), "rows keep their content-space bounds: {changed:?}");
}

#[derive(Default)]
struct Field {
    edit: TextEdit,
}

fn field(s: &Field, _: &mut Cx<Field>) -> El {
    col().child(text_input(&s.edit, crate::tok::type_::BODY).key("note").w(300.0).on_edit(|s: &mut Field| &mut s.edit))
}

#[test]
fn text_fields_expose_lines_caret_and_selection() {
    let mut edit = TextEdit::new("hello world");
    edit.focused = true;
    edit.set_selection(0, 5);
    let mut rt = Runtime::new(Field { edit }, field, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (_, note) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("note")).unwrap();
    assert_eq!(note.role(), Role::MultilineTextInput);
    let runs: Vec<_> = tree.nodes.iter().filter(|(_, n)| n.role() == Role::TextRun).collect();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].1.value(), Some("hello world"));
    assert_eq!(runs[0].1.character_lengths().len(), 11);
    let sel = note.text_selection().expect("a selection");
    assert_eq!((sel.anchor.character_index, sel.focus.character_index), (0, 5));
    let positions = runs[0].1.character_positions().unwrap_or_default();
    assert!(positions.windows(2).all(|w| w[1] > w[0]), "characters advance: {positions:?}");
    // A reader moves the caret to the end of "world".
    let request = ActionRequest {
        action: Ak::SetTextSelection, target_tree: TreeId::ROOT, target_node: tree.nodes.iter().find(|(_, n)| n.author_id() == Some("note")).unwrap().0,
        data: Some(ActionData::SetTextSelection(rune_a11y::TextSelection {
            anchor: rune_a11y::TextPosition { node: runs[0].0, character_index: 11 },
            focus: rune_a11y::TextPosition { node: runs[0].0, character_index: 11 },
        })),
    };
    assert!(rt.a11y_action(&request));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.range(), (11, 11));
}

#[test]
fn secure_fields_never_expose_their_text() {
    let edit = TextEdit::new("hunter2").secure();
    let mut rt = Runtime::new(Field { edit }, |s: &Field, _: &mut Cx<Field>| {
        col().child(text_input(&s.edit, crate::tok::type_::BODY).key("pw").single_line().label("Password").w(200.0).on_edit(|s: &mut Field| &mut s.edit))
    }, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let json = rt.accessibility_json().to_string();
    assert!(!json.contains("hunter2"), "{json}");
    let tree = rt.accessibility_json();
    let pw = find(&tree, "pw").unwrap();
    assert_eq!((pw["role"].as_str(), pw["name"].as_str()), (Some("password-input"), Some("Password")));
}

/// Every selection end in `tree` that AccessKit's AT-SPI adapter would read names a `TextRun`
/// in it: the adapter unwraps that and takes the app down otherwise.
#[cfg(target_os = "linux")]
fn assert_selections_on_runs(tree: &rune_a11y::TreeUpdate) {
    let role = |id| tree.nodes.iter().find(|(n, _)| *n == id).map(|(_, n)| n.role());
    for (_, n) in &tree.nodes {
        if let Some(sel) = n.text_selection() {
            assert_eq!((role(sel.anchor.node), role(sel.focus.node)), (Some(Role::TextRun), Some(Role::TextRun)), "{sel:?}");
        }
    }
}

#[test]
fn an_empty_field_answers_as_a_short_one() {
    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(Field { edit }, field, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    // Parley shapes an empty text as one space; the field still has no visual lines box.
    assert!(!tree.nodes.iter().any(|(_, n)| n.class_name() == Some(super::tree::LINES_BOX_CLASS)));
    #[cfg(target_os = "linux")]
    assert_selections_on_runs(&tree);
    // The first character typed moves the caret from the empty field into its run.
    rt.update(|s, _| {
        s.edit = TextEdit::new("h");
        s.edit.focused = true;
    });
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (_, note) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("note")).unwrap();
    let sel = note.text_selection().expect("a caret");
    assert_eq!(sel.focus.character_index, 1);
    #[cfg(target_os = "linux")]
    assert_selections_on_runs(&tree);
}

#[cfg(target_os = "linux")]
#[test]
fn a_long_field_marks_selection_on_itself_on_linux() {
    let mut edit = TextEdit::new("word ".repeat(14_000));
    edit.focused = true;
    edit.set_selection(20, 5);
    let mut rt = Runtime::new(Field { edit }, field, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (id, note) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("note")).unwrap();
    let s = note.text_selection().expect("long field selection");
    assert_eq!((s.anchor.node, s.anchor.character_index, s.focus.node, s.focus.character_index), (*id, 20, *id, 5));
}

#[derive(Default)]
struct Linked {
    opened: Vec<String>,
}

#[test]
fn inline_links_are_their_own_nodes() {
    let mut rt = Runtime::new(Linked::default(), |_: &Linked, _: &mut Cx<Linked>| {
        col().child(crate::rich("Read the spec now.", vec![]).key("para").w(300.0)
            .link(crate::Link::new(9..13, "https://example.com/spec"))
            .on_link(|s: &mut Linked, id, _| s.opened.push(id.to_owned())))
    }, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let para = find(&tree, "para").unwrap();
    assert_eq!(para["name"], "Read the spec now.");
    let link = find(&tree, "https://example.com/spec").unwrap();
    assert_eq!((link["role"].as_str(), link["name"].as_str(), link["url"].as_str()), (Some("link"), Some("spec"), Some("https://example.com/spec")));
    let click = request(&rt, "https://example.com/spec", Ak::Click, None);
    assert!(rt.a11y_action(&click));
    rt.frame(0.0);
    assert_eq!(rt.state.opened, ["https://example.com/spec"]);
}

#[test]
fn modal_hides_the_background_and_live_regions_announce() {
    #[derive(Default)]
    struct M;
    let mut rt = Runtime::new(M, |_: &M, _: &mut Cx<M>| {
        col()
            .child(row().key("behind").role("button").on_press(|_: &mut M| {}).child(text("Behind")))
            .child(col().key("sheet").label("Confirm").modal(true, |_: &mut M| {})
                .child(text("Are you sure?").key("q").live_region(LiveRegion::Assertive)))
    }, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert!(find(&tree, "behind").is_none(), "behind a modal: {tree}");
    let sheet = find(&tree, "sheet").unwrap();
    assert_eq!((sheet["role"].as_str(), sheet["name"].as_str()), (Some("dialog"), Some("Confirm")));
    assert!(states(sheet).contains(&"modal"));
    assert!(states(find(&tree, "q").unwrap_or_else(|| panic!("{tree:#}"))).contains(&"live-assertive"));
}

struct Big {
    on: Vec<bool>,
}

fn big(s: &Big, _: &mut Cx<Big>) -> El {
    col().key("big").w_full().h(600.0).scroll(ScrollSpec { stick_bottom: false }).children(s.on.iter().enumerate().map(|(i, on)| {
        row().key(format!("r{i}")).role("listitem").h(24.0).gap(8.0)
            .child(row().key("check").role("checkbox").checked(*on).focusable(true).size(16.0, 16.0)
                .on_press(move |s: &mut Big| s.on[i] = !s.on[i]))
            .child(text(format!("Row {i}: the quick brown fox")))
    }))
}

/// What the tree costs: `cargo test -p rune --profile perf a11y_cost -- --ignored --nocapture`.
#[test]
#[ignore]
fn a11y_cost() {
    super::tree::CHECK_SENT.set(false);
    let median = |mut v: Vec<f64>| { v.sort_by(f64::total_cmp); v[v.len() / 2] };
    let mut rt = Runtime::new(Big { on: vec![false; 2000] }, big, (800.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let toggle = |rt: &mut Runtime<Big>, i: usize| { rt.update(|s, _| s.on[i] = !s.on[i]); rt.frame(0.0); };
    let time = |f: &mut dyn FnMut()| { let t = crate::time::now(); f(); t.elapsed().as_secs_f64() * 1e6 };
    let off: Vec<f64> = (0..30).map(|i| time(&mut || toggle(&mut rt, i))).collect();
    rt.a11y_activate("Big");
    let full: Vec<f64> = (0..10).map(|_| { rt.a11y_activate("Big"); time(&mut || { rt.a11y_update(); }) }).collect();
    let on: Vec<f64> = (0..30).map(|i| time(&mut || toggle(&mut rt, i))).collect();
    let incremental: Vec<f64> = (0..30).map(|i| { toggle(&mut rt, i); time(&mut || { rt.a11y_update(); }) }).collect();
    let idle: Vec<f64> = (0..30).map(|_| time(&mut || { rt.a11y_update(); })).collect();
    rt.pointer_move(100.0, 100.0);
    let scroll: Vec<f64> = (1..=30).map(|k| {
        rt.wheel_event(crate::WheelEvent::new(0.0, -24.0).precise(true).at(100.0, 100.0));
        rt.frame(10.0 + k as f64 / 60.0);
        let commits = rt.commit.commits;
        let mut sent = None;
        let t = time(&mut || { sent = rt.a11y_update().map(|u| u.nodes.len()); });
        assert_eq!(rt.commit.commits, commits);
        assert!(sent.is_some_and(|n| n > 0), "a scroll sends its viewports");
        t
    }).collect();
    let nodes = rt.accessibility_tree().nodes.len();
    println!("a11y_cost elements={} nodes={nodes} commit_us={:.0} commit_active_us={:.0} full_us={:.0} incremental_us={:.0} scroll_us={:.1} idle_turn_us={:.2}",
        rt.tree.nodes.len(), median(off), median(on), median(full), median(incremental), median(scroll), median(idle));
}

#[test]
fn help_describes_unless_it_repeats_the_name_and_rows_point_at_their_active_descendant() {
    #[derive(Default)]
    struct H;
    let mut rt = Runtime::new(H, |_: &H, _: &mut Cx<H>| {
        col()
            .child(row().key("save").role("button").label("Save").help("Save the file").on_press(|_: &mut H| {}))
            .child(row().key("trash").role("button").label("Delete").help("Moves it to the Trash").on_press(|_: &mut H| {}))
            .child(row().key("quiet").role("button").label("Quiet").help("Hush").description("").on_press(|_: &mut H| {}))
            .child(col().key("tree").role("tree").focusable(true).active_descendant("b")
                .child(row().key("a").role("treeitem").child(text("Alpha")))
                .child(row().key("b").role("treeitem").focus_selected(true).child(text("Beta"))))
            .child(col().role("textbox").child(text_input(&TextEdit::new(""), crate::tok::type_::BODY).key("field").label("Find")))
            .child(text("Bad").key("bad").invalid(true))
    }, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert!(find(&tree, "save").unwrap()["description"].is_null(), "help that repeats the name: {tree}");
    assert_eq!(find(&tree, "trash").unwrap()["description"], "Moves it to the Trash");
    assert!(find(&tree, "quiet").unwrap()["description"].is_null());
    assert!(states(find(&tree, "b").unwrap()).contains(&"selected"), "a selected row outside a focus group: {tree}");
    let whole = rt.accessibility_tree();
    let (_, t) = whole.nodes.iter().find(|(_, n)| n.author_id() == Some("tree")).unwrap();
    let (b, _) = whole.nodes.iter().find(|(_, n)| n.author_id() == Some("b")).unwrap();
    assert_eq!(t.active_descendant(), Some(*b));
    // The box around the field joins its parent; the field is the text box.
    let field_parent_is_root = tree["children"].as_array().unwrap().iter().any(|c| c["key"] == "field");
    assert!(field_parent_is_root, "{tree}");
    let (_, bad) = whole.nodes.iter().find(|(_, n)| n.author_id() == Some("bad")).unwrap();
    assert_eq!(bad.invalid(), Some(rune_a11y::Invalid::True));
}

#[test]
fn updates_report_structure_and_motion_beyond_accesskit_events() {
    let mut rt = Runtime::new(List { rows: 200 }, list, (300.0, 200.0), Env::new(true, 1.0));
    for _ in 0..4 { rt.frame(0.0); }
    rt.a11y_activate("List");
    rt.a11y_update();
    rt.update(|s, _| s.rows = 3);
    for _ in 0..4 { rt.frame(0.0); }
    rt.a11y_update();
    assert!(rt.a11y_changes().structure, "rows went");
    rt.pointer_move(50.0, 50.0);
    rt.update(|s, _| s.rows = 200);
    for _ in 0..4 { rt.frame(0.0); }
    rt.a11y_update();
    rt.wheel_event(crate::WheelEvent::new(0.0, -30.0).precise(true).at(50.0, 50.0));
    rt.frame(1.0 / 60.0);
    assert!(rt.a11y_update().is_some(), "a scroll sends its viewport");
    assert!(rt.a11y_changes().moved, "a scroll moves boxes");
}

#[test]
fn scaled_text_and_long_field_lines_use_drawn_scale_and_invalidate() {
    // 1. Selectable text inside El::scale(2.0) scales inset, line bounds and glyph widths.
    fn scaled_text_view(scale: &f32, _: &mut Cx<f32>) -> El {
        col().size(500.0, 200.0).child(
            col().size(200.0, 60.0).scale(*scale).origin(0.0, 0.0)
                .child(text("Hello world").key("t").selectable(true).padding(10.0).align(crate::Align::Center)),
        )
    }
    let make_text = |scale: f32| {
        let mut rt = Runtime::new(scale, scaled_text_view, (500.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("t")).unwrap();
        rt.core().a11y_lines(i).unwrap().1
    };
    let l1 = make_text(1.0);
    let l2 = make_text(2.0);
    assert!((l2[0].rect[0] - l1[0].rect[0] * 2.0).abs() < 0.5, "scaled x origin: {:?} vs {:?}", l1[0].rect, l2[0].rect);
    assert!((l2[0].rect[1] - l1[0].rect[1] * 2.0).abs() < 0.5, "scaled y inset: {:?} vs {:?}", l1[0].rect, l2[0].rect);
    assert!((l2[0].rect[2] - l1[0].rect[2] * 2.0).abs() < 0.5, "scaled width: {:?} vs {:?}", l1[0].rect, l2[0].rect);
    assert!((l2[0].rect[3] - l1[0].rect[3] * 2.0).abs() < 0.5, "scaled height: {:?} vs {:?}", l1[0].rect, l2[0].rect);
    assert!((l2[0].widths[0] - l1[0].widths[0] * 2.0).abs() < 0.25, "scaled char width: {} vs {}", l1[0].widths[0], l2[0].widths[0]);

    // 2. Long field (> 64KB) inside El::scale invalidates lines_box_print and scales drawn lines.
    struct LongScaled { edit: TextEdit, scale: f32 }
    fn long_view(s: &LongScaled, _: &mut Cx<LongScaled>) -> El {
        col().size(600.0, 400.0).child(
            col().size(240.0, 150.0).scale(s.scale).origin(0.0, 0.0).child(
                text_input(&s.edit, crate::tok::type_::BODY).key("big").size(240.0, 150.0).padding(10.0)
                    .on_edit(|s: &mut LongScaled| &mut s.edit),
            ),
        )
    }
    let big_text = "long line for a11y scaling test\n".repeat(2500);
    let mut rt = Runtime::new(LongScaled { edit: TextEdit::new(big_text), scale: 1.0 }, long_view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("big")).unwrap();
    assert!(rt.core().a11y_uses_long_field(i), "fixture must use the long-field path");
    rt.a11y_activate("Long");
    let first = rt.a11y_update().expect("initial tree");
    let first_line_h = first.nodes.iter()
        .find(|(_, n)| n.class_name() == Some("\x1frune-line"))
        .and_then(|(_, n)| n.bounds())
        .map(|b| (b.y1 - b.y0) as f32)
        .expect("drawn long-field line at 1x");
    let mut walk = super::tree::Walk::default();
    walk.clip_y = [0.0, 400.0];
    let print1 = rt.core().a11y_lines_box_print(i, &walk);

    rt.update(|s, tx| { s.scale = 2.0; tx.instant(); });
    rt.frame(1.0 / 60.0);
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("big")).unwrap();
    let print2 = rt.core().a11y_lines_box_print(i, &walk);
    assert_ne!(print1, print2, "a11y_lines_box_print must change when drawn_scale changes");
    let update = rt.a11y_update().expect("scale change emits updated long-field lines");
    let scaled_line_h = update.nodes.iter()
        .find(|(_, n)| n.class_name() == Some("\x1frune-line"))
        .and_then(|(_, n)| n.bounds())
        .map(|b| (b.y1 - b.y0) as f32)
        .expect("drawn long-field line at 2x");
    assert!((scaled_line_h - first_line_h * 2.0).abs() < 1.0, "long-field line height scales 2x: {first_line_h} -> {scaled_line_h}");
}

#[test]
fn rtl_a11y_scroll_left_and_right_step_in_visual_direction() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 60.0).child(
            row().key("rtl_x").dir(crate::Direction::Rtl).size(200.0, 60.0).scroll_x()
                .child(crate::el().w(600.0).h(60.0)),
        )
    }
    let mut rt = Runtime::new((), view, (200.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("rtl_x")).unwrap().id;
    assert_eq!(rt.core().semantic_view().scroll_state(id).unwrap().x.offset, 0.0);

    // In RTL, content overflows to the left: ScrollLeft reveals it (offset increases).
    assert!(rt.accessibility_action("rtl_x", rune_a11y::Action::ScrollLeft, Some(rune_a11y::ActionData::ScrollUnit(rune_a11y::ScrollUnit::Item))));
    rt.frame(0.0);
    let after_left = rt.core().semantic_view().scroll_state(id).unwrap().x.offset;
    assert!(after_left > 20.0, "RTL ScrollLeft must increase offset toward left content, got {after_left}");

    // ScrollRight returns toward the right start edge (offset decreases).
    assert!(rt.accessibility_action("rtl_x", rune_a11y::Action::ScrollRight, Some(rune_a11y::ActionData::ScrollUnit(rune_a11y::ScrollUnit::Item))));
    rt.frame(0.0);
    assert!(rt.core().semantic_view().scroll_state(id).unwrap().x.offset < after_left - 20.0, "RTL ScrollRight must decrease offset: {after_left} -> {}", rt.core().semantic_view().scroll_state(id).unwrap().x.offset);
}

#[test]
fn a11y_active_descendant_and_labelled_by_skip_exiting_shadow() {
    // 1. active_descendant: exiting child inside the container must not shadow the live replacement elsewhere.
    fn ad_view(inside: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col().size(200.0, 120.0);
        if !*inside {
            root = root.child(row().key("item").role("option").size(80.0, 20.0).child(text("Live item")));
        }
        let mut list = col().key("list").role("listbox").focusable(true).active_descendant("item").size(100.0, 40.0);
        if *inside {
            list = list.child(row().key("item").role("option").size(80.0, 20.0)
                .transition(crate::Transition::opacity()).child(text("Old item")));
        }
        root.child(list)
    }
    let mut rt = Runtime::new(true, ad_view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| *s = false);
    rt.frame(1.0 / 60.0);
    let list_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("list")).unwrap();
    let live_item = rt.tree.nodes.iter().enumerate().position(|(i, n)| n.key.as_deref() == Some("item") && !rt.core().subtree_exiting(i)).unwrap();
    assert_eq!(rt.core().a11y_active_descendant(list_idx), Some(live_item), "exiting child must not shadow live active_descendant");

    // 2. a11y_keyed (labelled_by): exiting local key must not shadow live outer key.
    fn lbl_view(local: &bool, _: &mut Cx<bool>) -> El {
        let mut inner = col().key("inner").size(100.0, 60.0)
            .child(row().key("btn").role("button").focusable(true).labelled_by("title").size(80.0, 20.0));
        if *local {
            inner = inner.child(text("Inner title").key("title").transition(crate::Transition::opacity()));
        }
        col().key("outer").size(200.0, 120.0)
            .child(text("Outer title").key("title"))
            .child(inner)
    }
    let mut rt = Runtime::new(true, lbl_view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| *s = false);
    rt.frame(1.0 / 60.0);
    let btn_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("btn")).unwrap();
    let outer_title = rt.tree.nodes.iter().enumerate().position(|(i, n)| n.key.as_deref() == Some("title") && !rt.core().subtree_exiting(i)).unwrap();
    assert_eq!(rt.core().a11y_keyed(btn_idx, "title"), Some(outer_title), "exiting inner key must not shadow live outer key");
}

#[test]
fn nested_selectable_control_inside_focusable_group_item_is_not_in_outer_group() {
    let mut rt = Runtime::new((), |_: &(), _: &mut Cx<()>| {
        col().key("tabs").role("tablist").focus_group().size(200.0, 60.0)
            .child(
                row().key("tab1").role("tab").focusable(true).focus_selected(true).size(160.0, 40.0)
                    .child(crate::el().key("inner-opt").role("option").focusable(true).size(20.0, 20.0)),
            )
    }, (200.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (_, inner) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("inner-opt")).unwrap();
    assert_eq!(inner.is_selected(), None, "control nested inside a focusable item is not a member of the outer focus group");
}

#[test]
fn text_input_preserves_combobox_and_spinbutton_roles_with_text_and_range() {
    struct State { size: TextEdit, place: TextEdit, value: i32 }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(300.0, 200.0)
            .child(text_input(&s.size, crate::tok::type_::BODY).key("size").single_line().w(120.0)
                .on_edit(|s: &mut State| &mut s.size).role("spinbutton").label("Size")
                .range_value(f64::from(s.value), 1.0, 16.0).range_step(1.0)
                .on_step(|s: &mut State, d, _| { s.value = (s.value + d).clamp(1, 16); s.size = TextEdit::new(s.value.to_string()); }))
            .child(text_input(&s.place, crate::tok::type_::BODY).key("place").single_line().w(200.0)
                .on_edit(|s: &mut State| &mut s.place).role("combobox").label("Location").expanded(true))
    }
    let mut rt = Runtime::new(State { size: TextEdit::new("4"), place: TextEdit::new("/home"), value: 4 }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (_, size) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("size")).unwrap();
    let (_, place) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("place")).unwrap();
    assert_eq!(size.role(), Role::SpinButton);
    assert_eq!(place.role(), Role::EditableComboBox);
    let json = rt.accessibility_json();
    let size_j = find(&json, "size").unwrap();
    assert_eq!((size_j["role"].as_str(), size_j["value"].as_str()), (Some("spin-button"), Some("4")));
    assert_eq!(size_j["range"], serde_json::json!([4.0, 1.0, 16.0, 1.0]));
    assert!(actions(size_j).contains(&"increment") && actions(size_j).contains(&"set-value"));
    let place_j = find(&json, "place").unwrap();
    assert_eq!((place_j["role"].as_str(), place_j["value"].as_str()), (Some("editable-combo-box"), Some("/home")));
    assert!(states(place_j).contains(&"expanded"));
    let numeric = request(&rt, "size", Ak::SetValue, Some(ActionData::NumericValue(9.0)));
    assert!(rt.a11y_action(&numeric), "spinbutton takes numeric SetValue");
    rt.frame(0.0);
    assert_eq!((rt.state.value, rt.state.size.text.as_str()), (9, "9"));
    let text_val = request(&rt, "size", Ak::SetValue, Some(ActionData::Value("12".into())));
    assert!(rt.a11y_action(&text_val), "spinbutton also takes text SetValue");
    rt.frame(0.0);
    assert_eq!(rt.state.size.text, "12");
}

#[test]
fn live_region_off_sets_explicit_off_on_accesskit_node() {
    fn view(off: &bool, _: &mut Cx<bool>) -> El {
        let mut when = text("2 minutes ago").key("when");
        if *off { when = when.live_region(LiveRegion::Off); }
        col().size(400.0, 200.0)
            .child(
                row().key("status").role("status").size(300.0, 40.0)
                    .child(text("Saved").key("words"))
                    .child(when),
            )
            .child(text("Muted alert").key("muted-alert").role("alert").live_region(LiveRegion::Off))
    }
    let mut rt = Runtime::new(true, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let live_of = |key: &str| {
        tree.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).unwrap().1.live()
    };
    assert_eq!(live_of("status"), Some(rune_a11y::Live::Polite));
    assert_eq!(live_of("words"), None, "unset child inherits its parent's live region");
    assert_eq!(live_of("when"), Some(rune_a11y::Live::Off), "explicit LiveRegion::Off must stop inheritance from a live parent");
    assert_eq!(live_of("muted-alert"), Some(rune_a11y::Live::Off), "explicit LiveRegion::Off overrides a live role default");

    // Incremental update: toggling LiveRegion::Off emits an updated node with Live::Off.
    let mut rt = Runtime::new(false, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.a11y_activate("Test");
    let _ = rt.a11y_update().expect("initial tree");
    rt.update(|off, _| *off = true);
    rt.frame(1.0 / 60.0);
    let update = rt.a11y_update().expect("toggling LiveRegion::Off emits an update");
    let (_, when) = update.nodes.iter().find(|(_, n)| n.author_id() == Some("when")).expect("updated when node");
    assert_eq!(when.live(), Some(rune_a11y::Live::Off));
}

#[test]
fn sibling_keys_with_slashes_or_indices_produce_distinct_node_and_a11y_ids() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().motion(crate::Spring::NONE)
            .child(row().key("ancestor:a").child(text("A")))
            .child(row().key("ancestor:a/#0").child(text("B")))
            .child(row().child(text("C")))
            .child(row().key("#2").child(text("D")))
            .child(row().key("ancestor:a%2F#0").child(text("E")))
            .child(row().key("#!ancestor:a%2F#0").child(text("F")))
    }
    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::default());
    rt.frame(0.0);

    let mut seen_paths = std::collections::HashSet::new();
    let mut seen_ids = std::collections::HashSet::new();
    for n in &rt.tree.nodes {
        assert!(seen_paths.insert(n.path.as_str()), "duplicate node path: {}", n.path);
        assert!(seen_ids.insert(n.id), "duplicate node id {:?} for path {}", n.id, n.path);
    }

    let update = rt.accessibility_tree();
    let mut a11y_ids = std::collections::HashSet::new();
    let mut child_ids = std::collections::HashSet::new();
    for (id, node) in &update.nodes {
        assert!(a11y_ids.insert(*id), "duplicate AccessKit node id {id:?}");
        for child in node.children() {
            assert!(child_ids.insert(*child), "duplicate AccessKit child {child:?}");
        }
    }
    for child in &child_ids {
        assert!(a11y_ids.contains(child), "missing AccessKit child {child:?}");
    }

    // Unambiguous paths stay identical.
    let plain = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("ancestor:a")).unwrap();
    assert_eq!(plain.path, "#0/ancestor:a");
    let plain_child = rt.tree.nodes.iter().find(|n| n.text().is_some_and(|t| t.content == "A")).unwrap();
    assert_eq!(plain_child.path, "#0/ancestor:a/#0");
    let pct = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("ancestor:a%2F#0")).unwrap();
    assert_eq!(pct.path, "#0/ancestor:a%2F#0");
}

fn assert_secure_tree_clean(update: &rune_a11y::TreeUpdate, secrets: &[&str]) {
    for (_, node) in &update.nodes {
        assert_ne!(node.role(), Role::TextRun, "secure scene must emit no TextRun");
        assert!(
            !matches!(node.class_name(), Some(super::tree::LINES_BOX_CLASS | super::tree::LINE_CLASS)),
            "secure scene must emit no long-field line nodes",
        );
        assert!(node.character_lengths().is_empty(), "no character_lengths on {:?}", node.role());
        assert!(node.character_positions().is_none_or(|p| p.is_empty()), "no character_positions");
        assert!(node.character_widths().is_none_or(|w| w.is_empty()), "no character_widths");
        assert!(node.word_starts().is_empty(), "no word_starts");
        assert!(node.text_selection().is_none(), "no text_selection on {:?}", node.role());
        if node.role() == Role::PasswordInput {
            assert!(node.value().is_none(), "password node must leave value unset");
            assert!(!node.supports_action(Ak::SetTextSelection), "password node must not advertise SetTextSelection");
            for a in [Ak::Click, Ak::Focus, Ak::SetValue, Ak::ReplaceSelectedText] {
                assert!(node.supports_action(a), "password node must keep {a:?}");
            }
        }
        for field in [node.value(), node.label(), node.description(), node.placeholder()] {
            let Some(text) = field else { continue };
            assert!(!text.contains('•'), "mask dots leaked in accessibility field: {text:?}");
            for secret in secrets {
                assert!(!text.contains(secret), "secret {secret:?} leaked in accessibility field: {text:?}");
            }
        }
    }
}

#[test]
fn secure_fields_emit_no_text_runs_selection_or_length_masked_or_revealed() {
    struct Form {
        single: TextEdit,
        multi: TextEdit,
        revealed: bool,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        col().size(400.0, 300.0)
            .child(text_input(&s.single, crate::tok::type_::BODY).key("pw-one").single_line()
                .label("Password").placeholder("Enter password", crate::Color::WHITE)
                .w(200.0).on_edit(|s: &mut Form| &mut s.single))
            .child(text_input(&s.multi, crate::tok::type_::BODY).key("pw-multi")
                .label("Secret note").placeholder("Paste key", crate::Color::WHITE)
                .w(200.0).on_edit(|s: &mut Form| &mut s.multi))
            .child(text("label-secret-value").key("pw-label").secure().revealed(s.revealed).selectable(true))
            .child(col().key("pw-box").secure().child(text("boxed-secret-value")))
    }
    const SINGLE: &str = "hunter2secret"; // 13 chars
    const MULTI: &str = "line-one-secret
line-two-secret"; // 31 chars
    let secrets = [SINGLE, "line-one-secret", "line-two-secret", "label-secret-value", "boxed-secret-value"];
    let mut single = TextEdit::new(SINGLE).secure();
    single.focused = true;
    single.set_selection(2, 9);
    let mut multi = TextEdit::new(MULTI).secure();
    multi.set_selection(0, MULTI.len());
    let mut rt = Runtime::new(Form { single, multi, revealed: false }, view, (400.0, 300.0), Env::new(true, 1.0));

    for revealed in [false, true] {
        rt.update(|s, _| {
            s.revealed = revealed;
            s.single.set_revealed(revealed);
            s.multi.set_revealed(revealed);
        });
        rt.frame(0.0);
        let tree = rt.accessibility_tree();
        assert_secure_tree_clean(&tree, &secrets);
        for key in ["pw-one", "pw-multi"] {
            let (id, node) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).unwrap();
            assert_eq!(node.role(), Role::PasswordInput);
            assert!(node.children().is_empty(), "{key} must have no children");
            let sel_req = ActionRequest {
                action: Ak::SetTextSelection,
                target_tree: TreeId::ROOT,
                target_node: *id,
                data: Some(ActionData::SetTextSelection(rune_a11y::TextSelection {
                    anchor: rune_a11y::TextPosition { node: *id, character_index: 0 },
                    focus: rune_a11y::TextPosition { node: *id, character_index: 3 },
                })),
            };
            assert!(!rt.a11y_action(&sel_req), "{key} must refuse SetTextSelection");
        }
        for include_runs in [false, true] {
            let dumped = super::dump::json(&tree, include_runs).to_string();
            assert!(!dumped.contains('•'), "dump(runs={include_runs}) leaked mask: {dumped}");
            assert!(!dumped.contains("\"selection\""), "dump(runs={include_runs}) leaked selection: {dumped}");
            assert!(!dumped.contains("\"chars\""), "dump(runs={include_runs}) leaked char count: {dumped}");
            for secret in secrets {
                assert!(!dumped.contains(secret), "dump(runs={include_runs}) leaked {secret}: {dumped}");
            }
        }
    }
}

#[test]
fn secure_fields_reveal_and_conceal_updates_leak_nothing() {
    struct Form {
        single: TextEdit,
        multi: TextEdit,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        col().size(400.0, 200.0)
            .child(text_input(&s.single, crate::tok::type_::BODY).key("pw-one").single_line()
                .label("Password").w(200.0).on_edit(|s: &mut Form| &mut s.single))
            .child(text_input(&s.multi, crate::tok::type_::BODY).key("pw-multi")
                .label("Secret note").w(200.0).on_edit(|s: &mut Form| &mut s.multi))
    }
    let secrets = ["hunter2secret", "line-one-secret", "line-two-secret"];
    let mut single = TextEdit::new("hunter2secret").secure();
    single.focused = true;
    let multi = TextEdit::new("line-one-secret
line-two-secret").secure();
    let mut rt = Runtime::new(Form { single, multi }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = super::AccessibilityLink::new();
    link.activate();
    let initial = link.service(&mut rt, "Login").expect("initial tree");
    assert_secure_tree_clean(&initial, &secrets);

    for revealed in [true, false] {
        rt.update(|s, _| {
            s.single.set_revealed(revealed);
            s.multi.set_revealed(revealed);
        });
        rt.frame(0.0);
        if let Some(update) = link.service(&mut rt, "Login") {
            assert_secure_tree_clean(&update, &secrets);
        }
        assert_secure_tree_clean(&rt.accessibility_tree(), &secrets);
    }

    // SetValue and ReplaceSelectedText remain usable on secure fields without leaking via Debug.
    assert!(rt.accessibility_action("pw-one", Ak::SetValue, Some(ActionData::Value("fresh-secret".into()))));
    rt.frame(0.0);
    assert_eq!(rt.state.single.text, "fresh-secret");
    assert!(rt.accessibility_action("pw-one", Ak::ReplaceSelectedText, Some(ActionData::Value("!".into()))));
    rt.frame(0.0);
    assert_eq!(rt.state.single.text, "fresh-secret!");
    if let Some(update) = link.service(&mut rt, "Login") {
        assert_secure_tree_clean(&update, &["fresh-secret"]);
    }
}

#[test]
fn a11y_show_context_menu_on_link_lays_out_only_that_link() {
    struct Doc {
        body: String,
        links: Vec<(usize, usize, String)>,
        menus: Vec<(String, f32, f32)>,
    }
    let mut body = String::new();
    let mut links = Vec::with_capacity(40);
    for idx in 0..40 {
        if idx > 0 { body.push(' '); }
        let start = body.len();
        let (label, id) = if idx == 15 {
            ("long_wrapped_link_phrase across_two_lines".to_owned(), "wrapped".to_owned())
        } else {
            (format!("link{idx:02}"), format!("l{idx}"))
        };
        body.push_str(&label);
        links.push((start, body.len(), id));
    }
    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        let mut t = text(s.body.clone())
            .key("doc")
            .font(crate::TextStyle::new(14.0, 400.0).lh(20.0))
            .wrap()
            .w_full();
        for (start, end, id) in &s.links {
            t = t.link(crate::Link::new(*start..*end, id.as_str()));
        }
        t = t.on_link_secondary(|s: &mut Doc, id, ev, _| {
            s.menus.push((id.to_owned(), ev.x, ev.y));
        });
        col().w(180.0).h(500.0).child(t)
    }
    let mut rt = Runtime::new(Doc { body, links, menus: Vec::new() }, view, (180.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let i = rt.tree.nodes.iter().position(|n| n.text().is_some()).expect("text node");
    let node_id = rt.tree.nodes[i].id;
    let drawn_boxes = rt.core().link_boxes(i, rt.core().drawn_box(i));
    let link_index = |rt: &Runtime<Doc>, id: &str| {
        rt.core().tree.nodes[i].text().unwrap().cold.links.iter().position(|l| l.id == id).unwrap()
    };
    let wrapped_k = link_index(&rt, "wrapped");
    let wrapped_boxes = drawn_boxes.iter().filter(|(j, _)| *j == wrapped_k).count();
    assert!(wrapped_boxes >= 2, "expected wrapped link to span at least 2 line boxes, got {wrapped_boxes}");

    for id in ["l10", "wrapped"] {
        let k = link_index(&rt, id);
        let (_, r) = drawn_boxes.iter().find(|(j, _)| *j == k).unwrap();
        let (ex, ey) = (r[0], r[3]);
        let menu = request(&rt, id, Ak::ShowContextMenu, None);
        let (queued, queries) = crate::runtime::count_span_box_queries(|| rt.a11y_action(&menu));
        assert!(queued, "ShowContextMenu should queue for {id}");
        assert_eq!(queries, 1, "ShowContextMenu should lay out only link {id}");
        rt.frame(0.0);
        let (got_id, gx, gy) = rt.state.menus.pop().expect("on_link_secondary fired");
        assert_eq!(got_id, id);
        assert!((gx - ex).abs() < 0.01 && (gy - ey).abs() < 0.01, "{id}: got ({gx}, {gy}), want ({ex}, {ey})");
    }

    let missing = ActionRequest {
        action: Ak::ShowContextMenu,
        target_tree: TreeId::ROOT,
        target_node: super::tree::link_id(node_id, 99),
        data: None,
    };
    let (queued, queries) = crate::runtime::count_span_box_queries(|| rt.a11y_action(&missing));
    assert!(!queued, "out-of-range link should not queue");
    assert_eq!(queries, 0, "out-of-range link should query 0 spans");
}

#[test]
fn settings_notification_updates_reduced_transparency_and_queues_rebuild() {
    let mut rt = Runtime::new(false, |_: &bool, cx| {
        text(cx.system_reduced_transparency().to_string())
    }, (200.0, 80.0), Env::default());
    rt.frame(0.0);
    assert!(!rt.system_reduced_transparency());
    let mut link = super::AccessibilityLink::new();
    let _on = crate::platform::preferences::test_overrides::set_reduced_transparency(true);
    link.shared.push(|i| i.settings = true);
    assert!(link.receive_core(rt.core_mut(), "Test"), "changed reduced transparency must queue rebuild");
    assert!(rt.system_reduced_transparency());
    rt.frame(0.0);
    // Repeated settings notification with unchanged preference does not queue another rebuild.
    link.shared.push(|i| i.settings = true);
    assert!(!link.receive_core(rt.core_mut(), "Test"), "unchanged preference must not queue rebuild");
}
