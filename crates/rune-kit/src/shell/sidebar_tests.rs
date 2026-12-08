use std::borrow::Cow;

use rune::runtime::ElementInfo;
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el};

use super::super::{PaneState, SplitView};
use super::{INSET, Sidebar, SidebarRow, SidebarSection};
use crate::{FileNode, FileTree, Kit, Tree, TreeItem, TreeModel};

fn sample_files(count: usize) -> TreeModel<FileNode<()>> {
    let entries = (0..count).map(|i| (format!("file_{i:02}.rs"), ()));
    FileTree::new().key("files-tree").build(entries)
}

fn find_el<'a>(els: &'a [ElementInfo], key: &str) -> Option<&'a ElementInfo> {
    els.iter().find(|e| e.key.as_deref() == Some(key))
}

fn expect_el<'a>(els: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    find_el(els, key).unwrap_or_else(|| panic!("expected element with key {key:?}"))
}

fn assert_rect_eq(actual: [f32; 4], expected: [f32; 4], label: &str) {
    for (i, (a, e)) in actual.into_iter().zip(expected).enumerate() {
        assert!((a - e).abs() < 0.5, "{label}[{i}]: expected {e}, got {a} (full={actual:?})");
    }
}

struct TreeApp {
    files: TreeModel<FileNode<()>>,
    inset: f32,
    header_gap: f32,
    header_pad: [f32; 2],
    with_chrome: bool,
    with_filter: bool,
    body_inset: f32,
}

fn build_tree(s: &TreeApp, k: &Kit) -> El {
    Tree::new(|s: &TreeApp| &s.files, |s: &mut TreeApp| &mut s.files, FileNode::label)
        .name("Files")
        .row(TreeItem::file)
        .build(s, k)
}

fn tree_sidebar_view(s: &TreeApp, _: &mut Cx<TreeApp>) -> El {
    let k = Kit::neutral(true);
    let mut sb = Sidebar::new()
        .label("Ignored List Label")
        .inset(s.inset)
        .header_gap(s.header_gap)
        .header_padding(s.header_pad[0], s.header_pad[1]);
    if s.with_chrome {
        sb = sb
            .header(el().key("hdr-a").w_full().h(24.0))
            .header(el().key("hdr-b").w_full().h(20.0))
            .footer(el().key("ftr-a").w_full().h(22.0));
    }
    let tree = build_tree(s, &k);
    let mut body = if s.with_filter {
        col()
            .key("filter-and-tree")
            .child(el().key("filter-box").w_full().h(28.0))
            .child(tree.grow(1.0).min_h(0.0))
    } else {
        tree
    };
    if s.body_inset > 0.0 {
        body = body.px(s.body_inset);
    }
    col().w_full().h_full().child(sb.body(body).build(&k))
}

#[test]
fn body_bounds_virtual_tree_across_frames_with_flush_edges_and_chrome() {
    let app = TreeApp {
        files: sample_files(60),
        inset: 12.0,
        header_gap: 6.0,
        header_pad: [4.0, 10.0],
        with_chrome: true,
        with_filter: false,
        body_inset: 0.0,
    };
    let mut rt = Runtime::new(app, tree_sidebar_view, (280.0, 420.0), Env::new(true, 1.0));
    // Run multiple frames so frame-1 fallback cannot mask a collapsed viewport.
    rt.frame(0.0);
    rt.frame(0.0);
    rt.frame(0.0);

    let els = rt.elements();
    assert!(find_el(&els, "sidebar-scroll").is_none(), "custom body omits sidebar-scroll");
    assert!(find_el(&els, "sidebar-list").is_none(), "custom body omits sidebar-list");
    assert!(els.iter().all(|e| e.role != "list"), "custom body adds no role(\"list\")");

    let header_h = 4.0 + 24.0 + 6.0 + 20.0 + 10.0;
    let footer_h = INSET + 22.0 + INSET;
    let body_h = 420.0 - header_h - footer_h;

    let header = expect_el(&els, "sidebar-header");
    assert_rect_eq(header.rect, [0.0, 0.0, 280.0, header_h], "sidebar-header");
    assert_rect_eq(header.inset, [12.0, 4.0, 12.0, 10.0], "sidebar-header.inset");
    assert_rect_eq(expect_el(&els, "hdr-a").rect, [12.0, 4.0, 256.0, 24.0], "hdr-a");
    assert_rect_eq(expect_el(&els, "hdr-b").rect, [12.0, 34.0, 256.0, 20.0], "hdr-b");

    let body = expect_el(&els, "sidebar-body");
    assert_rect_eq(body.rect, [0.0, header_h, 280.0, body_h], "sidebar-body");
    assert_rect_eq(body.inset, [0.0, 0.0, 0.0, 0.0], "sidebar-body.inset");
    assert_eq!(body.scroll_axes, [false, false], "sidebar-body does not scroll");
    assert!(!body.focusable, "sidebar-body is not a focus stop");

    let tree = expect_el(&els, "files-tree");
    assert_eq!(tree.role, "tree");
    assert_eq!(tree.label.as_deref(), Some("Files"));
    assert_rect_eq(tree.rect, [0.0, header_h, 280.0, body_h], "files-tree");

    let viewport = els
        .iter()
        .find(|e| e.key.as_deref() == Some("viewport") && e.path.starts_with(&tree.path))
        .expect("tree viewport");
    assert_rect_eq(viewport.rect, [0.0, header_h, 280.0, body_h], "tree viewport");
    assert_eq!(viewport.scroll_axes, [false, true], "tree owns vertical scrolling");

    let footer = expect_el(&els, "sidebar-footer");
    assert_rect_eq(footer.rect, [0.0, header_h + body_h, 280.0, footer_h], "sidebar-footer");
    assert_rect_eq(footer.inset, [12.0, INSET, 12.0, INSET], "sidebar-footer.inset");
    assert_rect_eq(expect_el(&els, "ftr-a").rect, [12.0, header_h + body_h + INSET, 256.0, 22.0], "ftr-a");

    let mounted = els.iter().filter(|e| e.role == "treeitem").count();
    assert!(mounted > 0 && mounted < 60, "expected virtualised tree rows, got {mounted}");

    // Tree keeps its own keyboard navigation without outer list focus_group interference.
    let first = els
        .iter()
        .find(|e| e.role == "treeitem" && e.key.as_deref() == Some("file_00.rs"))
        .expect("file_00.rs treeitem")
        .rect;
    rt.pointer_down(first[0] + first[2] * 0.5, first[1] + first[3] * 0.5);
    rt.pointer_up(first[0] + first[2] * 0.5, first[1] + first[3] * 0.5);
    rt.frame(0.0);
    assert_eq!(rt.state.files.cursor(), Some("file_00.rs"));

    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.files.cursor(), Some("file_01.rs"));
}

#[test]
fn body_supports_composite_column_and_opt_in_horizontal_inset() {
    let app = TreeApp {
        files: sample_files(50),
        inset: 8.0,
        header_gap: 2.0,
        header_pad: [0.0, 8.0],
        with_chrome: false,
        with_filter: true,
        body_inset: 10.0,
    };
    let mut rt = Runtime::new(app, tree_sidebar_view, (260.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.0);
    rt.frame(0.0);

    let els = rt.elements();
    assert_rect_eq(expect_el(&els, "sidebar-body").rect, [0.0, 0.0, 260.0, 300.0], "sidebar-body");
    assert_rect_eq(expect_el(&els, "filter-box").rect, [10.0, 0.0, 240.0, 28.0], "filter-box");
    let tree = expect_el(&els, "files-tree");
    assert_rect_eq(tree.rect, [10.0, 28.0, 240.0, 272.0], "files-tree");
    let viewport = els
        .iter()
        .find(|e| e.key.as_deref() == Some("viewport") && e.path.starts_with(&tree.path))
        .expect("tree viewport");
    assert_rect_eq(viewport.rect, [10.0, 28.0, 240.0, 272.0], "tree viewport");
    let mounted = els.iter().filter(|e| e.role == "treeitem").count();
    assert!(mounted > 0 && mounted < 50, "expected virtualised tree rows, got {mounted}");
}

#[derive(Clone, Copy)]
enum Mode {
    ChildThenBody,
    SectionThenBody,
    VirtualThenBody,
    BodyThenChild,
    BodyThenSection,
    BodyThenVirtual,
    BodyThenBody,
}

fn mode_view(mode: &Mode, _: &mut Cx<Mode>) -> El {
    let k = Kit::neutral(true);
    let make_section = |k: &Kit| {
        SidebarSection::new("Group")
            .key("sec")
            .row(SidebarRow::new("Alpha").build(k).key("sec-row"))
    };
    let make_virtual = |sb: Sidebar| {
        sb.virtual_rows(
            3,
            |_: &Mode, i| Cow::Owned(format!("vrow-{i}")),
            |_: &Mode, i| el().key(format!("vrow-{i}")).w_full().h(28.0),
        )
    };
    let sb = match *mode {
        Mode::ChildThenBody => Sidebar::new()
            .child(el().key("old-child").w_full().h(24.0))
            .body(el().key("custom-a")),
        Mode::SectionThenBody => Sidebar::new()
            .section(make_section(&k))
            .body(el().key("custom-a")),
        Mode::VirtualThenBody => make_virtual(Sidebar::new()).body(el().key("custom-a")),
        Mode::BodyThenChild => Sidebar::new()
            .body(el().key("custom-a"))
            .child(el().key("new-child").w_full().h(24.0)),
        Mode::BodyThenSection => Sidebar::new()
            .body(el().key("custom-a"))
            .section(make_section(&k)),
        Mode::BodyThenVirtual => make_virtual(Sidebar::new().body(el().key("custom-a"))),
        Mode::BodyThenBody => Sidebar::new()
            .body(el().key("custom-a"))
            .body(el().key("custom-b")),
    };
    col().w_full().h_full().child(sb.build(&k))
}

fn elements_for(mode: Mode) -> Vec<ElementInfo> {
    let mut rt = Runtime::new(mode, mode_view, (240.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.0);
    rt.elements()
}

#[test]
fn body_is_mutually_exclusive_with_child_section_and_virtual_rows_last_call_wins() {
    for mode in [Mode::ChildThenBody, Mode::SectionThenBody, Mode::VirtualThenBody] {
        let els = elements_for(mode);
        assert!(find_el(&els, "sidebar-body").is_some());
        assert!(find_el(&els, "custom-a").is_some());
        assert!(find_el(&els, "sidebar-scroll").is_none());
        assert!(find_el(&els, "sidebar-list").is_none());
        assert!(find_el(&els, "old-child").is_none());
        assert!(find_el(&els, "sec-row").is_none());
        assert!(find_el(&els, "vrow-0").is_none());
    }

    let els = elements_for(Mode::BodyThenChild);
    assert!(find_el(&els, "sidebar-scroll").is_some());
    assert!(find_el(&els, "sidebar-list").is_some());
    assert!(find_el(&els, "new-child").is_some());
    assert!(find_el(&els, "sidebar-body").is_none());
    assert!(find_el(&els, "custom-a").is_none());

    let els = elements_for(Mode::BodyThenSection);
    assert!(find_el(&els, "sidebar-scroll").is_some());
    assert!(find_el(&els, "sidebar-list").is_some());
    assert!(find_el(&els, "sec-row").is_some());
    assert!(find_el(&els, "sidebar-body").is_none());
    assert!(find_el(&els, "custom-a").is_none());

    let els = elements_for(Mode::BodyThenVirtual);
    assert!(find_el(&els, "sidebar-scroll").is_some());
    assert!(find_el(&els, "sidebar-list").is_some());
    assert!(find_el(&els, "vrow-0").is_some());
    assert!(find_el(&els, "sidebar-body").is_none());
    assert!(find_el(&els, "custom-a").is_none());

    let els = elements_for(Mode::BodyThenBody);
    assert!(find_el(&els, "sidebar-body").is_some());
    assert!(find_el(&els, "custom-b").is_some());
    assert!(find_el(&els, "custom-a").is_none());
}

struct SplitApp {
    pane: PaneState,
    files: TreeModel<FileNode<()>>,
}

fn split_view(s: &SplitApp, _: &mut Cx<SplitApp>) -> El {
    let k = Kit::neutral(true);
    let tree = Tree::new(|s: &SplitApp| &s.files, |s: &mut SplitApp| &mut s.files, FileNode::label)
        .name("Files")
        .row(TreeItem::file)
        .build(s, &k);
    let sidebar = Sidebar::new()
        .header(el().key("vault-hdr").w_full().h(28.0))
        .body(tree)
        .footer(el().key("vault-ftr").w_full().h(24.0))
        .build(&k);
    SplitView::new(col().key("main"))
        .sidebar(&s.pane, |s: &mut SplitApp| &mut s.pane, sidebar)
        .build(&k)
}

#[test]
fn body_bounds_tree_inside_split_view_sidebar_pane() {
    let app = SplitApp { pane: PaneState::new(240.0), files: sample_files(80) };
    let mut rt = Runtime::new(app, split_view, (800.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.0);
    rt.frame(0.0);

    let els = rt.elements();
    assert!(find_el(&els, "sidebar-scroll").is_none());
    assert!(find_el(&els, "sidebar-list").is_none());
    let body = expect_el(&els, "sidebar-body");
    assert!(body.rect[3] > 300.0 && body.rect[3] < 500.0, "unexpected body height: {:?}", body.rect);
    let tree = expect_el(&els, "files-tree");
    assert_rect_eq(tree.rect, body.rect, "files-tree in split view");
    let mounted = els.iter().filter(|e| e.role == "treeitem").count();
    assert!(mounted > 0 && mounted < 80, "expected virtualised rows in split view, got {mounted}");
}
