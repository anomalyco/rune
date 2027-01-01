use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune::render::unpack_fade;
use rune::runtime::ElementInfo;
use rune::{Color, Cx, Direction, Drag, El, Env, Key, KeyEvent, Mods, Phase, Runtime, ScrollBars, Tx, col, el};

use super::super::{PaneState, Reorder, SidebarToggle, SplitView};
use super::{INSET, ROW_HEIGHT, RowStatus, Sidebar, SidebarRow, SidebarSection};
use crate::{FileNode, FileTree, Kit, ScrollBarStyle, Tree, TreeItem, TreeModel};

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

#[test]
fn section_headers_stick_while_rows_scroll_and_hand_off_without_bleed_through() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let first_rows = (0..30).map(|i| {
            SidebarRow::new(format!("First {i:02}"))
                .trailing(el().key("marker").size(12.0, 12.0).fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }))
                .build(&k)
                .key(format!("first-{i}"))
        });
        let second_rows = (0..30).map(|i| {
            SidebarRow::new(format!("Second {i:02}"))
                .trailing(el().key("marker").size(12.0, 12.0).fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }))
                .build(&k)
                .key(format!("second-{i}"))
        });
        col().w_full().h_full().child(
            Sidebar::new()
                .label("Sections")
                .header(el().key("top-chrome").w_full().h(24.0))
                .section(SidebarSection::new("First").key("sec-first").rows(first_rows))
                .section(SidebarSection::new("Second").key("sec-second").rows(second_rows))
                .build(&k),
        )
    }

    let mut rt = Runtime::new((), view, (240.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let header_of = |els: &[ElementInfo], sec_key: &str| -> ElementInfo {
        let needle = format!("{sec_key}/section-header");
        els.iter()
            .find(|e| e.key.as_deref() == Some("section-header") && e.path.ends_with(&needle))
            .unwrap_or_else(|| panic!("missing section header for {sec_key}"))
            .clone()
    };

    // At rest: first header sits flush at the scroll viewport's top and is not stuck.
    let els = rt.elements();
    let scroll_top = expect_el(&els, "sidebar-scroll").rect[1];
    let first_rest = header_of(&els, "sec-first");
    let second_rest = header_of(&els, "sec-second");
    let first_row0 = expect_el(&els, "first-0");
    assert!((first_rest.rect[1] - scroll_top).abs() < 0.5, "first header rests at list top: {:?}", first_rest.rect);
    assert_eq!(first_rest.stuck, 0.0);
    assert!((first_row0.rect[1] - (first_rest.rect[1] + first_rest.rect[3] + 2.0)).abs() < 0.5);
    let sec_second_offset = second_rest.rect[1] - scroll_top;

    // Scrolled 10 rows into the first section: the first header stays pinned at the list's top
    // and rows underneath clip and fade below the pinned header's bottom edge.
    let ten_rows = 10.0 * (ROW_HEIGHT + 2.0);
    rt.update(move |_, tx| tx.scroll_to_instant("sidebar-scroll", 0.0, ten_rows));
    rt.frame(0.0);
    let els = rt.elements();
    let first_stuck = header_of(&els, "sec-first");
    assert!((first_stuck.rect[1] - scroll_top).abs() < 0.5, "first header pins at list top: {:?}", first_stuck.rect);
    assert!(first_stuck.stuck > 0.0);
    let pinned_bottom = scroll_top + first_stuck.rect[3];
    let is_green = |i: &rune::render::Instance| i.fill[0] == 0.0 && i.fill[1] > 0.9 && i.fill[2] == 0.0;
    let first_markers: Vec<_> = rt.instances.iter().filter(|i| is_green(i)).collect();
    assert!(!first_markers.is_empty(), "visible first-section rows should paint markers");
    for m in &first_markers {
        assert!(m.clip[1] >= pinned_bottom - 0.5, "row marker crossed pinned header bottom {pinned_bottom}: {:?}", m.clip);
        let top_fade = unpack_fade(m.fade).0[1];
        assert!(top_fade > 0.0, "first-section rows should fade below the pinned header");
    }

    // Scrolled until the second header sits half a header below the list's top: the first header
    // is pushed upward directly above it, and no row of the first section paints above the first
    // header's bottom edge.
    let handoff = sec_second_offset - ROW_HEIGHT * 0.5;
    rt.update(move |_, tx| tx.scroll_to_instant("sidebar-scroll", 0.0, handoff));
    rt.frame(0.0);
    let els = rt.elements();
    let first_pushed = header_of(&els, "sec-first");
    let second_incoming = header_of(&els, "sec-second");
    let first_bottom = first_pushed.rect[1] + first_pushed.rect[3];
    assert!(
        (second_incoming.rect[1] - (scroll_top + ROW_HEIGHT * 0.5)).abs() < 0.5,
        "second header sits half a header below top: {:?}",
        second_incoming.rect,
    );
    assert!(
        (first_bottom - second_incoming.rect[1]).abs() < 0.5,
        "first header bottom ({first_bottom}) meets incoming second header ({})",
        second_incoming.rect[1],
    );
    assert_eq!(second_incoming.stuck, 0.0, "incoming header has not stuck yet");
    for m in rt.instances.iter().filter(|i| is_green(i)) {
        assert!(
            m.clip[1] >= first_bottom - 0.5,
            "first-section row bled above pushed header bottom {first_bottom}: {:?}",
            m.clip,
        );
    }

    // Scrolled past the handoff into the second section: the second header pins at the list's top.
    let into_second = sec_second_offset + ten_rows;
    rt.update(move |_, tx| tx.scroll_to_instant("sidebar-scroll", 0.0, into_second));
    rt.frame(0.0);
    let els = rt.elements();
    let first_gone = header_of(&els, "sec-first");
    let second_stuck = header_of(&els, "sec-second");
    assert!(first_gone.rect[1] + first_gone.rect[3] <= scroll_top + 0.5, "first header scrolled out of view: {:?}", first_gone.rect);
    assert!((second_stuck.rect[1] - scroll_top).abs() < 0.5, "second header pins at list top: {:?}", second_stuck.rect);
    assert!(second_stuck.stuck > 0.0);
}

#[test]
fn empty_collapsed_unlabelled_and_non_sticky_sidebar_lists_stay_clean() {
    // 1. Empty, collapsed, and unlabelled sections inside a scrolling sidebar.
    fn sections_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let collapsed_rows = (0..10).map(|i| SidebarRow::new(format!("Hidden {i}")).build(&k).key(format!("hid-{i}")));
        let unnamed_rows = (0..25).map(|i| SidebarRow::new(format!("Item {i}")).build(&k).key(format!("item-{i}")));
        col().w_full().h_full().child(
            Sidebar::new()
                .label("Mixed")
                .section(SidebarSection::new("Empty").key("sec-empty"))
                .section(SidebarSection::new("Collapsed").key("sec-collapsed").collapsed(true).rows(collapsed_rows))
                .section(SidebarSection::new("").key("sec-unnamed").rows(unnamed_rows))
                .build(&k),
        )
    }
    let mut rt = Runtime::new((), sections_view, (240.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("sidebar-scroll", 0.0, 120.0));
    rt.frame(0.0);
    let els = rt.elements();
    let scroll_top = expect_el(&els, "sidebar-scroll").rect[1];
    let find_hdr = |sec: &str| {
        let needle = format!("{sec}/section-header");
        els.iter().find(|e| e.key.as_deref() == Some("section-header") && e.path.ends_with(&needle)).unwrap()
    };
    assert_eq!(find_hdr("sec-empty").stuck, 0.0, "empty section header never sticks");
    assert_eq!(find_hdr("sec-collapsed").stuck, 0.0, "collapsed section header never sticks");
    assert!(find_hdr("sec-empty").rect[1] < scroll_top, "empty section scrolls away");
    assert!(find_hdr("sec-collapsed").rect[1] < scroll_top, "collapsed section scrolls away");
    let unnamed = find_hdr("sec-unnamed");
    assert!((unnamed.rect[1] - scroll_top).abs() < 0.5, "unlabelled section header sticks cleanly: {:?}", unnamed.rect);
    assert!(unnamed.stuck > 0.0);

    // 2. Non-sticky plain child rows keep a hard top edge at rest and 16 pt bottom fade, then
    // fade at the top once scrolled.
    fn plain_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut sb = Sidebar::new().label("Plain");
        for i in 0..25 {
            sb = sb.child(
                SidebarRow::new(format!("Plain {i}"))
                    .trailing(el().key("dot").size(10.0, 10.0).fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }))
                    .build(&k)
                    .key(format!("plain-{i}")),
            );
        }
        col().w_full().h_full().child(sb.build(&k))
    }
    let mut plain_rt = Runtime::new((), plain_view, (240.0, 220.0), Env::new(true, 1.0));
    plain_rt.frame(0.0);
    let red_fades = |rt: &Runtime<()>| -> (f32, f32) {
        let inst = rt.instances.iter().find(|i| i.fill[0] > 0.9 && i.fill[1] == 0.0 && i.fill[2] == 0.0).expect("red dot");
        let w = unpack_fade(inst.fade).0;
        (w[1], w[3])
    };
    let (top_rest, bot_rest) = red_fades(&plain_rt);
    assert_eq!(top_rest, 0.0, "at rest top edge is hard");
    assert!((bot_rest - 16.0).abs() < 0.5, "overflowing bottom keeps 16 pt fade: {bot_rest}");

    plain_rt.update(|_, tx| tx.scroll_to_instant("sidebar-scroll", 0.0, 120.0));
    plain_rt.frame(0.0);
    let (top_scrolled, bot_scrolled) = red_fades(&plain_rt);
    assert!((top_scrolled - ROW_HEIGHT).abs() < 0.5, "scrolled plain list fades top over row height: {top_scrolled}");
    assert!((bot_scrolled - 16.0).abs() < 0.5, "scrolled plain list keeps 16 pt bottom fade: {bot_scrolled}");
}

#[test]
fn sidebar_row_and_collapsed_toggle_status_dots_scale_with_text_scale() {
    fn rows_view(scale: &f32, _: &mut Cx<f32>) -> El {
        let k = Kit::neutral(true).with_text_scale(*scale);
        col().w_full().h_full().child(
            Sidebar::new()
                .label("Sessions")
                .child(SidebarRow::new("Attention").status(RowStatus::Attention).build(&k).key("row-attn"))
                .child(SidebarRow::new("Unread").status(RowStatus::Unread).build(&k).key("row-unread"))
                .build(&k),
        )
    }

    struct CollapsedApp {
        scale: f32,
        pane: PaneState,
    }
    fn collapsed_split_view(s: &CollapsedApp, _: &mut Cx<CollapsedApp>) -> El {
        let k = Kit::neutral(true).with_text_scale(s.scale);
        let sidebar = Sidebar::new().label("Sessions").build(&k);
        SplitView::new(col().key("main"))
            .sidebar(&s.pane, |s: &mut CollapsedApp| &mut s.pane, sidebar)
            .sidebar_toggle(SidebarToggle::new().unread(true))
            .build(&k)
    }

    for (scale, expected_dot) in [(1.0_f32, 7.0_f32), (2.0_f32, 14.0_f32)] {
        let mut rows_rt = Runtime::new(scale, rows_view, (320.0, 240.0), Env::new(true, 1.0));
        rows_rt.frame(0.0);
        rows_rt.settle_all();
        rows_rt.frame(1.0 / 60.0);
        let els = rows_rt.elements();
        for row_key in ["row-attn", "row-unread"] {
            let needle = format!("/{row_key}/");
            let mark = els
                .iter()
                .find(|e| e.key.as_deref() == Some("status-mark") && e.path.contains(&needle))
                .unwrap_or_else(|| panic!("missing status-mark in {row_key} at scale={scale}"));
            let prefix = format!("{}/", mark.path);
            let dot = els
                .iter()
                .find(|e| e.path.starts_with(&prefix))
                .unwrap_or_else(|| panic!("missing status dot in {row_key} at scale={scale}"));
            assert!(
                (dot.rect[2] - expected_dot).abs() < 0.01 && (dot.rect[3] - expected_dot).abs() < 0.01,
                "{row_key} scale={scale}: expected {expected_dot}x{expected_dot} dot, got {:?}",
                dot.rect
            );
            assert!(
                (dot.radius - expected_dot / 2.0).abs() < 0.01,
                "{row_key} scale={scale}: expected dot radius {}, got {}",
                expected_dot / 2.0,
                dot.radius
            );
        }

        let app = CollapsedApp { scale, pane: PaneState::new(240.0).collapsed() };
        let mut split_rt = Runtime::new(app, collapsed_split_view, (800.0, 500.0), Env::new(true, 1.0));
        split_rt.frame(0.0);
        split_rt.settle_all();
        split_rt.frame(1.0 / 60.0);
        let els = split_rt.elements();
        let toggle = expect_el(&els, "sidebar-toggle");
        let dot = expect_el(&els, "sidebar-toggle-unread");
        assert!(dot.opacity > 0.99, "scale={scale}: unread dot visible when collapsed");
        assert!(
            (dot.rect[2] - expected_dot).abs() < 0.01 && (dot.rect[3] - expected_dot).abs() < 0.01,
            "toggle unread scale={scale}: expected {expected_dot}x{expected_dot} dot, got {:?}",
            dot.rect
        );
        assert!(
            (dot.radius - expected_dot / 2.0).abs() < 0.01,
            "toggle unread scale={scale}: expected dot radius {}, got {}",
            expected_dot / 2.0,
            dot.radius
        );
        let cx = dot.rect[0] + dot.rect[2] / 2.0 - toggle.rect[0];
        let cy = dot.rect[1] + dot.rect[3] / 2.0 - toggle.rect[1];
        assert!(
            (cx - (toggle.rect[2] - 1.5)).abs() < 0.01 && (cy - 1.5).abs() < 0.01,
            "toggle unread scale={scale}: expected dot centered at ({}, 1.5), got ({cx}, {cy})",
            toggle.rect[2] - 1.5
        );
    }
}

#[test]
fn sidebar_row_reorder_skips_160hz_sub_slop_rebuilds_and_survives_mid_drag_shrink() {
    struct ReorderApp {
        reorder: Reorder,
        ids: Vec<usize>,
        drops: Vec<(usize, usize)>,
        builds: Arc<AtomicUsize>,
    }

    fn view(s: &ReorderApp, _: &mut Cx<ReorderApp>) -> El {
        s.builds.fetch_add(1, Ordering::Relaxed);
        let k = Kit::neutral(true);
        let count = s.ids.len();
        col().size(240.0, 200.0).gap(2.0).children(s.ids.iter().enumerate().map(|(i, &id)| {
            SidebarRow::new(format!("Row {id}"))
                .height(24.0)
                .reorder(&s.reorder, i, count, |s: &mut ReorderApp| &mut s.reorder, |s: &mut ReorderApp, from, to| {
                    let moved = s.ids.remove(from);
                    s.ids.insert(to, moved);
                    s.drops.push((from, to));
                })
                .build(&k)
                .key(format!("r{id}"))
        }))
    }

    let builds = Arc::new(AtomicUsize::new(0));
    let app = ReorderApp { reorder: Reorder::new().gap(2.0), ids: (0..5).collect(), drops: Vec::new(), builds: Arc::clone(&builds) };
    let mut rt = Runtime::new(app, view, (240.0, 200.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let center_of = |rt: &Runtime<ReorderApp>, key: &str| {
        let els = rt.elements();
        let r = expect_el(&els, key).rect;
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    };

    // Hold row 4 and jitter inside slop at 160 Hz: zero view rebuilds and zero commits.
    let (x, y) = center_of(&rt, "r4");
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.reorder.held());
    assert_eq!(rt.state.reorder.dragging(), None);

    let builds_before = builds.load(Ordering::Relaxed);
    let commits_before = rt.stats.commits;
    let skips_before = rt.live_only_events();
    for i in 0..160 {
        let dy = [0.0, 1.5, -2.0, 3.0][i % 4];
        let dx = if i % 2 == 0 { 0.0 } else { 1.0 };
        rt.pointer_move(x + dx, y + dy);
        rt.frame(1.0 / 160.0);
    }
    assert_eq!(builds.load(Ordering::Relaxed), builds_before, "sub-slop jitter must not rebuild view");
    assert_eq!(rt.stats.commits, commits_before, "sub-slop jitter must not commit");
    assert!(rt.live_only_events() >= skips_before + 160, "expected live_only skips for sub-slop moves");
    assert_eq!(rt.state.reorder.dragging(), None);

    // Drag past slop (2 pitches = 52 pt); subsequent zero-dy moves stay live_only.
    rt.pointer_move(x, y - 52.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.reorder.dragging(), rt.state.reorder.target()), (Some(4), Some(2)));
    let (active_builds, active_commits) = (builds.load(Ordering::Relaxed), rt.stats.commits);
    rt.pointer_move(x, y - 52.0);
    rt.frame(1.0 / 160.0);
    rt.pointer_move(x + 2.0, y - 52.0);
    rt.frame(1.0 / 160.0);
    assert_eq!(builds.load(Ordering::Relaxed), active_builds, "zero-dy move during drag must not rebuild");
    assert_eq!(rt.stats.commits, active_commits, "zero-dy move during drag must not commit");

    // Post-commit shrink past dragged index (4 >= 2) while keeping row 4 mounted; Phase::Move clears target.
    rt.update(|s, _| s.ids.retain(|&id| id >= 3));
    rt.frame(1.0 / 60.0);
    rt.pointer_move(x, y - 52.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.reorder.target(), None);
    assert_eq!((rt.state.reorder.shift(0), rt.state.reorder.shift(1)), (0.0, 0.0));
    rt.pointer_up(x, y - 52.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drops.is_empty());
    assert_eq!(rt.state.reorder.dragging(), None);
    assert_eq!(rt.state.ids, [3, 4]);

    // Post-commit shrink past dragged index before Phase::Up with zero intervening Phase::Move: no OOB drop.
    rt.update(|s, _| s.ids = (0..5).collect());
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let (x, y) = center_of(&rt, "r4");
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x, y - 52.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.reorder.dragging(), rt.state.reorder.target()), (Some(4), Some(2)));
    rt.update(|s, _| s.ids.retain(|&id| id >= 3));
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, y - 52.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drops.is_empty());
    assert_eq!(rt.state.reorder.dragging(), None);
    assert_eq!(rt.state.ids, [3, 4]);
}

#[test]
fn reorder_drag_release_respects_smaller_count_seen_by_follow() {
    struct App {
        reorder: Reorder,
        index: usize,
        move_count: usize,
        release_count: usize,
        non_finite_move: bool,
        ups: usize,
        drops: Vec<(usize, usize)>,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        el().key("row").size(200.0, 200.0).on_drag(|s: &mut App, d: &mut Drag, tx: &mut Tx| {
            d.h = 24.0;
            if d.phase == Phase::Move && s.non_finite_move {
                d.dy = f32::NAN;
            }
            let count = if d.phase == Phase::Up {
                s.ups += 1;
                s.release_count
            } else {
                s.move_count
            };
            if let Some(pair) = super::reorder_drag(&mut s.reorder, s.index, count, d, tx) {
                s.drops.push(pair);
            }
        })
    }

    let app = App {
        reorder: Reorder::new().gap(2.0),
        index: 4,
        move_count: 5,
        release_count: 5,
        non_finite_move: false,
        ups: 0,
        drops: Vec::new(),
    };
    let mut rt = Runtime::new(app, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Drag row 4 up 2 pitches to target 2, then observe a shrink to 2 via a non-finite move.
    rt.pointer_move(50.0, 100.0);
    rt.pointer_down(50.0, 100.0);
    rt.pointer_move(50.0, 48.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.reorder.dragging(), rt.state.reorder.target()), (Some(4), Some(2)));

    rt.update(|s, _| {
        s.index = 1;
        s.move_count = 2;
        s.non_finite_move = true;
    });
    rt.frame(1.0 / 60.0);
    rt.pointer_move(50.0, 46.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        (rt.state.reorder.dragging(), rt.state.reorder.target(), rt.state.reorder.offset()),
        (Some(4), None, Some(-52.0)),
    );
    assert_eq!(rt.state.reorder.last_count(), Some(2));

    // Releasing with a stale `count = 5` must not resurrect the out-of-bounds drop.
    rt.pointer_up(50.0, 48.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ups, 1);
    assert!(rt.state.drops.is_empty());
    assert_eq!(rt.state.reorder.dragging(), None);

    // Partial shrink (`5 -> 3`) followed by a stale `count = 5` release stays clamped to `0..3`.
    rt.update(|s, _| {
        s.index = 0;
        s.move_count = 5;
        s.release_count = 5;
        s.non_finite_move = false;
    });
    rt.frame(1.0 / 60.0);
    rt.pointer_move(50.0, 40.0);
    rt.pointer_down(50.0, 40.0);
    rt.pointer_move(50.0, 144.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.reorder.dragging(), rt.state.reorder.target()), (Some(0), Some(4)));

    rt.update(|s, _| s.move_count = 3);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(50.0, 143.0);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.reorder.target(), rt.state.reorder.last_count()), (Some(2), Some(3)));

    rt.pointer_up(50.0, 143.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.ups, 2);
    assert_eq!(rt.state.drops, [(0, 2)]);
    assert_eq!(rt.state.reorder.dragging(), None);
}

#[test]
fn collapsible_sidebar_section_header_centers_title_vertically() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col().w_full().h_full().child(
            Sidebar::new()
                .label("Sections")
                .section(
                    SidebarSection::new("Today")
                        .key("sec-today")
                        .on_toggle(|_: &mut (), _| {})
                        .row(SidebarRow::new("Alpha").build(&k).key("row-0")),
                )
                .build(&k),
        )
    }

    let mut rt = Runtime::new((), view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let header = expect_el(&els, "section-header");
    let title = expect_el(&els, "section-title");
    assert!((header.rect[3] - ROW_HEIGHT).abs() < 0.5, "header keeps ROW_HEIGHT: {:?}", header.rect);
    let header_mid = header.rect[1] + header.rect[3] * 0.5;
    let title_mid = title.rect[1] + title.rect[3] * 0.5;
    assert!(
        (title_mid - header_mid).abs() <= 0.5,
        "title centre ({title_mid}) should match header centre ({header_mid}): header={:?}, title={:?}",
        header.rect,
        title.rect,
    );
}

#[derive(Clone, Copy)]
enum SidebarBarCase {
    DefaultItems,
    DisabledAfterStyled,
    CustomBody,
    KitSections,
    StyledVirtual(f32),
    RtlSections,
}

fn sidebar_bar_view(case: &SidebarBarCase, _: &mut Cx<SidebarBarCase>) -> El {
    let k = Kit::neutral(true);
    let make_sections = |k: &Kit| {
        let rows = (0..35).map(|i| {
            SidebarRow::new(format!("Item {i:02}"))
                .trailing(el().key("dot").size(8.0, 8.0).fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }))
                .build(k)
                .key(format!("item-{i}"))
        });
        Sidebar::new()
            .label("Nav")
            .header(el().key("sb-hdr").w_full().h(24.0))
            .section(SidebarSection::new("Recent").key("sec-recent").rows(rows))
            .footer(el().key("sb-ftr").w_full().h(20.0))
    };
    let sb = match *case {
        SidebarBarCase::DefaultItems => make_sections(&k),
        SidebarBarCase::DisabledAfterStyled => {
            make_sections(&k).scroll_bar_styled(ScrollBarStyle::from_kit(&k).width(9.0)).scroll_bar(false)
        }
        SidebarBarCase::CustomBody => Sidebar::new().scroll_bar(true).body(el().key("custom-body")),
        SidebarBarCase::KitSections | SidebarBarCase::RtlSections => make_sections(&k).scroll_bar(true),
        SidebarBarCase::StyledVirtual(w) => Sidebar::new()
            .label("History")
            .virtual_rows(
                60,
                |_: &SidebarBarCase, i| Cow::Owned(format!("vrow-{i}")),
                |_: &SidebarBarCase, i| SidebarRow::new(format!("Row {i:02}")).build(&Kit::neutral(true)).key(format!("vrow-{i}")),
            )
            .scroll_bar_styled(ScrollBarStyle::from_kit(&k).width(w)),
    };
    let root = col().w_full().h_full().child(sb.build(&k));
    if matches!(case, SidebarBarCase::RtlSections) { root.dir(Direction::Rtl) } else { root }
}

#[test]
fn sidebar_scroll_bar_defaults_off_and_respects_disable_and_custom_body() {
    for case in [SidebarBarCase::DefaultItems, SidebarBarCase::DisabledAfterStyled, SidebarBarCase::CustomBody] {
        let mut rt = Runtime::new(case, sidebar_bar_view, (240.0, 220.0), Env::new(true, 1.0));
        rt.set_system_scroll_bars(ScrollBars::Always);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let els = rt.elements();
        assert!(find_el(&els, "scroll-bar").is_none(), "no scroll-bar expected");
        assert!(find_el(&els, "thumb").is_none(), "no thumb expected");
        if matches!(case, SidebarBarCase::CustomBody) {
            assert!(find_el(&els, "sidebar-scroll").is_none());
            assert!(find_el(&els, "custom-body").is_some());
        } else {
            assert!(find_el(&els, "sidebar-scroll").is_some());
        }
    }
}

#[test]
fn sidebar_scroll_bar_supports_items_virtual_rows_styled_and_rtl() {
    // 1. Built-in section list with `scroll_bar(true)`: mounts bar on right edge, drags thumb with
    // zero commits, and preserves `sidebar-scroll`, `sidebar-list` (`role("list")`), and `scroll_fade`.
    let mut rt = Runtime::new(SidebarBarCase::KitSections, sidebar_bar_view, (240.0, 220.0), Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let els = rt.elements();
    let list = expect_el(&els, "sidebar-list");
    assert_eq!(list.role, "list");
    assert_rect_eq(list.inset, [INSET, 0.0, INSET, INSET], "sidebar-list inset");
    assert!(find_el(&els, "sidebar-scroll").is_some());
    let red_dot = rt.instances.iter().find(|i| i.fill[0] > 0.9 && i.fill[1] == 0.0 && i.fill[2] == 0.0).expect("row dot");
    assert!((unpack_fade(red_dot.fade).0[3] - 16.0).abs() < 0.5, "bottom scroll fade preserved");
    let bar = expect_el(&els, "scroll-bar").clone();
    let thumb = expect_el(&els, "thumb").clone();
    assert!(thumb.rect[3] >= 20.0 && bar.opacity > 0.5, "thumb={:?} opacity={}", thumb.rect, bar.opacity);
    assert!(bar.rect[0] > 200.0, "LTR bar sits on right edge: {:?}", bar.rect);

    rt.check_live_only(false);
    let commits_before = rt.stats.commits;
    let x = thumb.rect[0] + thumb.rect[2] * 0.5;
    let y0 = thumb.rect[1] + thumb.rect[3] * 0.5;
    rt.pointer_move(x, y0);
    rt.pointer_down(x, y0);
    rt.frame(2.0 / 60.0);
    rt.pointer_move(x, y0 + 50.0);
    rt.frame(3.0 / 60.0);
    rt.pointer_up(x, y0 + 50.0);
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.stats.commits, commits_before, "dragging sidebar scroll bar must not commit");
    let els = rt.elements();
    let moved_thumb = expect_el(&els, "thumb").rect;
    assert!(moved_thumb[1] > thumb.rect[1] + 20.0, "thumb moved down: {:?} -> {:?}", thumb.rect, moved_thumb);
    rt.check_live_only(true);

    // 2. Virtual rows with `scroll_bar_styled`: custom width applies, rows remain virtualised,
    // and wheel over the bar scrolls the viewport.
    let mut vrt = Runtime::new(SidebarBarCase::StyledVirtual(9.0), sidebar_bar_view, (240.0, 220.0), Env::new(true, 1.0));
    vrt.set_system_scroll_bars(ScrollBars::Always);
    vrt.frame(0.0);
    vrt.frame(1.0 / 60.0);
    let vels = vrt.elements();
    let vthumb = expect_el(&vels, "thumb").clone();
    let vbar = expect_el(&vels, "scroll-bar").clone();
    assert!((vthumb.rect[2] - 9.0).abs() < 0.5, "custom thumb width 9pt: {:?}", vthumb.rect);
    let mounted = vels.iter().filter(|e| e.role == "listitem").count();
    assert!(mounted > 0 && mounted < 60, "expected virtualised rows, got {mounted}");
    vrt.wheel(vbar.rect[0] + vbar.rect[2] * 0.5, vbar.rect[1] + 40.0, -120.0);
    vrt.frame(2.0 / 60.0);
    let vthumb_after = expect_el(&vrt.elements(), "thumb").rect;
    assert!(vthumb_after[1] > vthumb.rect[1], "wheel over bar scrolled virtual sidebar: {:?} -> {:?}", vthumb.rect, vthumb_after);

    // 3. RTL places the scroll bar on the left edge.
    let mut rtl = Runtime::new(SidebarBarCase::RtlSections, sidebar_bar_view, (240.0, 220.0), Env::new(true, 1.0));
    rtl.set_system_scroll_bars(ScrollBars::Always);
    rtl.frame(0.0);
    rtl.frame(1.0 / 60.0);
    let rbar = expect_el(&rtl.elements(), "scroll-bar").rect;
    assert!(rbar[0] < 20.0, "RTL bar sits on left edge: {:?}", rbar);
}
