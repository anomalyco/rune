use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::el::{col, el, positioned_text, text};
use crate::{
    GrowthSpec, Key, KeyEvent, Link, LinkPaint, Live, Mods, PhysicalInput, PositionedText, ScrollSpec,
    TextHighlight, TextMark, TextStyle, oklch,
};

fn push_line(s: &mut String, rects: &mut Vec<[f32; 4]>, line: &str, origin: [f32; 2], cell: [f32; 2], br: &str) {
    let ([mut cx, y], [cw, ch]) = (origin, cell);
    for c in line.chars() {
        s.push(c);
        rects.push([cx, y, cw, ch]);
        cx += cw;
    }
    for b in br.chars() {
        s.push(b);
        rects.push([0.0; 4]);
    }
}

/// Builds a two-column PDF-style page (600x400) with:
/// - Column 1 (`x = 20..260`): two lines with `"foo.bar"`, `"can't"`, and ligature `"fi"`,
///   plus a paragraph gap beside Column 2.
/// - Column 2 (`x = 320..560`): two lines sharing y-bands with Column 1 and its paragraph gap.
fn make_pdf_page(tag: &str) -> PositionedText {
    let mut s = String::new();
    let mut rects = Vec::new();
    push_line(&mut s, &mut rects, &format!("{tag} foo.bar can't"), [20.0, 20.0], [8.0, 14.0], "\n");
    let mut cx = 20.0;
    for c in "A ".chars() { s.push(c); rects.push([cx, 40.0, 8.0, 14.0]); cx += 8.0; }
    let lig_rect = [cx, 40.0, 12.0, 14.0];
    for c in "fi".chars() { s.push(c); rects.push(lig_rect); }
    cx += 12.0;
    for c in "ne day".chars() { s.push(c); rects.push([cx, 40.0, 8.0, 14.0]); cx += 8.0; }
    s.push('\n'); rects.push([0.0; 4]);
    push_line(&mut s, &mut rects, "Col1 after gap", [20.0, 84.0], [8.0, 14.0], "\n");
    push_line(&mut s, &mut rects, "Col2 top line", [320.0, 20.0], [8.0, 14.0], "\n");
    push_line(&mut s, &mut rects, "Col2 beside gap", [320.0, 62.0], [8.0, 14.0], "");
    PositionedText::new(s, rects).view_box(600.0, 400.0)
}

fn plain_key(key: Key) -> KeyEvent { KeyEvent { key, mods: Mods::default() } }
fn shift_key(key: Key) -> KeyEvent { KeyEvent { key, mods: Mods { shift: true, ..Mods::default() } } }
fn cmd_key(c: char) -> KeyEvent {
    let mods = if cfg!(target_os = "macos") {
        Mods { cmd: true, logo: true, ..Mods::default() }
    } else {
        Mods { cmd: true, ctrl: true, ..Mods::default() }
    };
    KeyEvent { key: Key::Command(c), mods }
}

fn press_at<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32, t: f64) {
    rt.frame(t);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.frame(t);
}

fn release_at<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32, t: f64) {
    rt.frame(t);
    rt.pointer_up(x, y);
    rt.frame(t);
}

fn drag<S: 'static>(rt: &mut Runtime<S>, a: (f32, f32), b: (f32, f32), t0: f64) {
    press_at(rt, a.0, a.1, t0);
    rt.pointer_move(b.0, b.1);
    rt.frame(t0 + 0.01);
    release_at(rt, b.0, b.1, t0 + 0.02);
}

fn glyph_quad_count<S: 'static>(rt: &Runtime<S>) -> usize {
    rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).count()
}

#[test]
fn text_spec_size_unchanged_and_zero_content_copy() {
    assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 112);
    let page = make_pdf_page("P1");
    let elem = positioned_text(&page);
    let spec = elem.text.as_deref().expect("positioned_text sets TextSpec");
    assert!(spec.content.is_empty() && spec.content.capacity() == 0, "TextSpec::content allocates 0 bytes");
    assert_eq!(spec.content_str(), page.text());
    assert_eq!(spec.source_text(), page.text());
}

#[test]
fn drag_forward_backward_double_triple_shift_and_select_all() {
    let page = make_pdf_page("P1");
    let board = crate::clipboard::memory();
    let mut rt = Runtime::new(
        page.clone(),
        |p: &PositionedText, _| {
            col().size(600.0, 400.0).child(
                positioned_text(p).key("pdf").w_full().h_full().selection_color(oklch(0.65, 0.16, 250.0).alpha(0.35)),
            )
        },
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);
    assert_eq!(glyph_quad_count(&rt), 0, "positioned_text emits zero glyph quads");

    // Forward drag over `"P1 foo"` on line 0 (`x = 20..68, y = 27`).
    drag(&mut rt, (21.0, 27.0), (67.0, 27.0), 0.1);
    assert_eq!(rt.selected_text().as_deref(), Some("P1 foo"));
    assert_eq!(glyph_quad_count(&rt), 0);
    assert!(rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Rect)), "selection highlight painted");

    // Backward drag over `"foo"` (`x = 67 -> 45`). Clear the prior selection first so
    // pressing inside `"P1 foo"` starts a new selection instead of a copy-only text drag.
    rt.update(|_, tx| tx.clear_text_selection());
    rt.frame(1.0 / 60.0);
    drag(&mut rt, (67.0, 27.0), (45.0, 27.0), 1.0);
    assert_eq!(rt.selected_text().as_deref(), Some("foo"));
    assert!(rt.selection().unwrap().backward());

    // Double-click on `"foo"` in `"foo.bar"` selects `"foo"` (Unicode word boundary).
    // Note: `Runtime::frame(dt)` takes a frame delta in seconds.
    rt.frame(1.0);
    press_at(&mut rt, 46.0, 27.0, 0.01);
    release_at(&mut rt, 46.0, 27.0, 0.01);
    press_at(&mut rt, 46.0, 27.0, 0.02);
    release_at(&mut rt, 46.0, 27.0, 0.01);
    let word = rt.selected_text().unwrap();
    assert!(word == "foo" || word == "foo ", "double-click selected word: {word:?}");

    // Triple-click on line 0 selects only line 0 (never merges Col 2 on the same y-band!).
    press_at(&mut rt, 46.0, 27.0, 0.02);
    release_at(&mut rt, 46.0, 27.0, 0.01);
    assert_eq!(rt.selected_text().as_deref(), Some("P1 foo.bar can't\n"));

    // Shift+click extends selection into Column 2 (`Col2 top line` at `x = 345, y = 27`).
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    press_at(&mut rt, 345.0, 27.0, 3.0);
    release_at(&mut rt, 345.0, 27.0, 3.02);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    let extended = rt.selected_text().unwrap();
    assert!(extended.starts_with("P1 foo.bar") && extended.contains("Col1 after gap") && extended.contains("Col"));

    // Cmd/Ctrl+A selects entire page; Cmd/Ctrl+C copies it.
    rt.key(cmd_key('a'));
    rt.frame(3.1);
    assert_eq!(rt.selected_text().as_deref(), Some(page.text()));
    rt.key(cmd_key('c'));
    rt.frame(3.2);
    assert_eq!(board.content().unwrap().text(), page.text());
}

#[test]
fn multi_page_selection_group_mixed_with_normal_text_plain_and_html_copy() {
    struct Doc { p1: PositionedText, p2: PositionedText }
    let doc = Doc { p1: make_pdf_page("Page1"), p2: make_pdf_page("Page2") };
    let board = crate::clipboard::memory();
    let mut rt = Runtime::new(
        doc,
        |d: &Doc, _| {
            col().size(600.0, 900.0).selection_group(true)
                .child(text("Document Title").key("hdr").selectable(true).copy_prefix("# "))
                .child(positioned_text(&d.p1).key("p1").size(600.0, 400.0))
                .child(positioned_text(&d.p2).key("p2").size(600.0, 400.0))
                .child(text("End Footer").key("ftr").selectable(true))
        },
        (600.0, 900.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);

    press_at(&mut rt, 30.0, 60.0, 0.1);
    release_at(&mut rt, 30.0, 60.0, 0.12);
    rt.key(cmd_key('a'));
    rt.frame(0.2);
    rt.key(cmd_key('c'));
    rt.frame(0.3);

    let clip = board.content().expect("Cmd/Ctrl+C copied mixed selection group");
    assert!(clip.text().starts_with("# Document Title\nPage1 foo.bar"));
    assert!(clip.text().contains("Page2 foo.bar"));
    assert!(clip.text().ends_with("End Footer"));
    let html = clip.html().expect("copy_html emitted HTML for mixed selection group");
    assert!(html.contains("Document Title") && html.contains("Page1 foo.bar") && html.contains("Page2 foo.bar") && html.contains("End Footer"));
}

#[test]
fn virtual_rows_offscreen_anchor_copy_and_rebind() {
    let pages: Vec<PositionedText> = (0..20).map(|i| make_pdf_page(&format!("Pg{i:02}"))).collect();
    let board = crate::clipboard::memory();
    let mut rt = Runtime::new(
        pages,
        |ps: &Vec<PositionedText>, _| {
            col().size(600.0, 260.0).selection_group(true).child(
                col().key("vp").w_full().h_full().scroll(ScrollSpec::default()).child(
                    col().key("pages").w_full().growth(GrowthSpec::default()).virtual_rows(
                        ps.len(),
                        120.0,
                        |_: &Vec<PositionedText>, i| Cow::Owned(format!("page-{i}")),
                        |s: &Vec<PositionedText>, i| {
                            el().size(600.0, 120.0).child(positioned_text(&s[i]).key(format!("pt-{i}")).w_full().h_full())
                        },
                    ),
                ),
            )
        },
        (600.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);

    // Start a drag on Page 0 (mounted at top).
    drag(&mut rt, (22.0, 8.0), (60.0, 8.0), 0.1);
    assert!(rt.selected_text().unwrap().starts_with("Pg00"));

    // Scroll down far enough that Page 0 unmounts into pinned OffscreenText and Page 15 is mounted.
    rt.update(|_, tx| { tx.instant(); tx.scroll_to("vp", 0.0, 15.0 * 120.0); });
    rt.frame(0.016);
    rt.frame(0.016);
    let mounted: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).filter(|k| k.starts_with("pt-")).collect();
    assert!(!mounted.iter().any(|k| k == "pt-0"), "page 0 unmounted: {mounted:?}");
    assert!(mounted.iter().any(|k| k == "pt-15"), "page 15 mounted: {mounted:?}");

    // Shift+click on mounted Page 15 extends from offscreen Page 0 anchor through Page 15.
    let p15_drawn = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("pt-15")).unwrap().rect;
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    press_at(&mut rt, p15_drawn[0] + 60.0, p15_drawn[1] + 8.0, 0.3);
    release_at(&mut rt, p15_drawn[0] + 60.0, p15_drawn[1] + 8.0, 0.02);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));

    // Copy spans pinned offscreen Page 0 + on-demand unbuilt Pages 1..14 + mounted Page 15.
    rt.key(cmd_key('c'));
    rt.frame(0.4);
    let copied = board.content().expect("virtual positioned_text copy").text().to_owned();
    assert!(copied.starts_with("Pg00 foo.bar"), "starts at pinned Page 0: {:?}", &copied[..40]);
    assert!(copied.contains("Pg07 foo.bar"), "includes unbuilt intermediate Page 7");
    assert!(copied.contains("Pg15"), "reaches mounted Page 15");

    // Scroll back to top: Page 0 remounts and selection rebinds cleanly.
    rt.update(|_, tx| { tx.instant(); tx.scroll_to("vp", 0.0, 0.0); });
    rt.frame(0.016);
    rt.frame(0.016);
    assert!(rt.selected_text().unwrap().starts_with("Pg00 foo.bar"));
}

#[test]
fn caret_browsing_across_lines_and_pages() {
    struct TwoPages { p1: PositionedText, p2: PositionedText }
    let state = TwoPages { p1: make_pdf_page("One"), p2: make_pdf_page("Two") };
    let board = crate::clipboard::memory();
    let mut rt = Runtime::new(
        state,
        |s: &TwoPages, _| {
            col().key("doc").size(600.0, 820.0).selection_group(true).caret_browsing(true)
                .child(positioned_text(&s.p1).key("p1").size(600.0, 400.0))
                .child(positioned_text(&s.p2).key("p2").size(600.0, 400.0))
        },
        (600.0, 820.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);

    rt.key(plain_key(Key::Tab));
    rt.frame(0.1);
    let p1_caret = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("p1")).unwrap().caret;
    assert!(p1_caret.is_some(), "collapsed caret visible on positioned_text");
    assert_eq!(glyph_quad_count(&rt), 0);
    assert!(rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Rect)), "caret bar painted");

    for k in 0..4 { rt.key(plain_key(Key::Right)); rt.frame(0.12 + k as f64 * 0.01); }
    assert_eq!(rt.text_selection().map(|(_, r)| r), Some(4..4));
    for k in 0..5 { rt.key(plain_key(Key::Down)); rt.frame(0.2 + k as f64 * 0.01); }
    let (sel_path, _) = rt.text_selection().expect("caret crossed onto Page 2");
    assert!(sel_path.ends_with("p2"), "expected caret on p2, got {sel_path}");

    // Line Home / Shift+Line End: Cmd+Left / Shift+Cmd+Right on macOS, Home / Shift+End elsewhere.
    let (line_home, shift_line_end) = if cfg!(target_os = "macos") {
        (
            KeyEvent { key: Key::Left, mods: Mods { cmd: true, logo: true, ..Mods::default() } },
            KeyEvent { key: Key::Right, mods: Mods { cmd: true, logo: true, shift: true, ..Mods::default() } },
        )
    } else {
        (plain_key(Key::Home), shift_key(Key::End))
    };
    rt.key(line_home); rt.frame(0.3);
    rt.key(shift_line_end); rt.frame(0.35);
    rt.key(cmd_key('c')); rt.frame(0.4);
    assert_eq!(board.content().unwrap().text(), "Two foo.bar can't");
}

#[test]
fn live_scale_zero_commit_and_zero_alloc_zoom_plus_view_box_layout_zoom() {
    struct ZoomState { page: PositionedText, zoom: Live<f32>, layout_zoom: f32, builds: Arc<AtomicUsize> }
    let builds = Arc::new(AtomicUsize::new(0));
    let zoom = Live::new(1.0f32);
    let state = ZoomState { page: make_pdf_page("Z1"), zoom: zoom.clone(), layout_zoom: 1.0, builds: builds.clone() };
    let mut rt = Runtime::new(
        state,
        |s: &ZoomState, _| {
            s.builds.fetch_add(1, Ordering::Relaxed);
            col().size(900.0, 600.0).child(
                el().key("page_box").size(600.0 * s.layout_zoom, 400.0 * s.layout_zoom).origin(0.0, 0.0).live_scale(&s.zoom)
                    .child(positioned_text(&s.page).key("pdf").w_full().h_full()),
            )
        },
        (900.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.016);

    // Steady idle frame allocates 0 bytes.
    let allocs_before_idle = crate::tooling::test_alloc::allocs();
    rt.frame(0.032);
    let idle_allocs = crate::tooling::test_alloc::allocs() - allocs_before_idle;
    assert_eq!(idle_allocs, 0, "steady idle frame must allocate nothing");

    // Warm both PaintKeep buffers once for live_scale, then drive a 10-frame zoom gesture
    // (1.05 -> 1.5): 0 commits, 0 view builds, 0 allocs!
    let commits_before = rt.commit.commits;
    let builds_before = builds.load(Ordering::Relaxed);
    zoom.set(1.02);
    rt.frame(1.0 / 60.0);
    zoom.set(1.035);
    rt.frame(1.0 / 60.0);
    zoom.set(1.05);
    rt.frame(1.0 / 60.0);
    let allocs_before_zoom = crate::tooling::test_alloc::allocs();
    for step in 1..=10 {
        zoom.set(1.05 + step as f32 * 0.045);
        rt.frame(1.0 / 60.0);
    }
    let zoom_allocs = crate::tooling::test_alloc::allocs() - allocs_before_zoom;
    assert_eq!(rt.commit.commits, commits_before, "live_scale zoom triggers 0 commits");
    assert_eq!(builds.load(Ordering::Relaxed), builds_before, "live_scale zoom triggers 0 view builds");
    assert_eq!(zoom_allocs, 0, "live_scale zoom allocates 0 bytes");
    assert_eq!(glyph_quad_count(&rt), 0);

    // Drag at 1.5x live_scale selects `"Z1 foo"` accurately and paints highlight with 0 glyphs.
    drag(&mut rt, (21.0 * 1.5, 27.0 * 1.5), (67.0 * 1.5, 27.0 * 1.5), 0.3);
    assert_eq!(rt.selected_text().as_deref(), Some("Z1 foo"));
    assert_eq!(glyph_quad_count(&rt), 0);

    // Hit-testing at 1.5x live_scale aligns with scaled boxes: source (21, 27) -> window (31.5, 40.5).
    assert_eq!(rt.text_offset_at("pdf", 21.0 * 1.5, 27.0 * 1.5), Some(0));
    assert_eq!(rt.text_offset_at("pdf", 27.0 * 1.5, 27.0 * 1.5), Some(1));

    // Layout-size zoom (view_box): reset live_scale to 1.0 and scale element size to 1.5x.
    zoom.set(1.0);
    rt.update(|s, _| s.layout_zoom = 1.5);
    rt.frame(0.6);
    assert_eq!(rt.text_offset_at("pdf", 21.0 * 1.5, 27.0 * 1.5), Some(0));
    assert_eq!(rt.text_offset_at("pdf", 27.0 * 1.5, 27.0 * 1.5), Some(1));
}

#[test]
fn selection_rects_tx_text_offset_at_highlights_and_marks() {
    struct S { page: PositionedText, seen_rects: Rc<RefCell<Vec<[f32; 4]>>>, tx_offset: Option<usize>, mark: Option<TextMark> }
    let seen_rects = Rc::new(RefCell::new(Vec::new()));
    let page = make_pdf_page("M1");
    let mut rt = Runtime::new(
        S { page, seen_rects: seen_rects.clone(), tx_offset: None, mark: None },
        |s: &S, cx: &mut Cx<S>| {
            *s.seen_rects.borrow_mut() = cx.selection_rects();
            if let Some(m) = &s.mark { cx.mark_texts([m.clone()]); }
            col().size(600.0, 400.0)
                .child(
                    positioned_text(&s.page)
                        .key("pdf")
                        .w_full()
                        .h_full()
                        .text_highlight(TextHighlight::new(0..2, oklch(0.85, 0.15, 95.0))),
                )
                .highlight_texts(|t| {
                    t.match_indices("foo").map(|(at, m)| TextHighlight::new(at..at + m.len(), oklch(0.8, 0.12, 140.0))).collect::<Vec<_>>()
                })
        },
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(glyph_quad_count(&rt), 0);
    assert!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect)).count() >= 2);

    // Select `"M1 foo"` and verify Cx::selection_rects + mark_texts.
    drag(&mut rt, (21.0, 27.0), (67.0, 27.0), 0.1);
    rt.frame(0.15);
    let boxes = seen_rects.borrow().clone();
    assert_eq!(boxes.len(), 1);
    assert!((boxes[0][0] - 20.0).abs() < 1.0 && (boxes[0][1] - 20.0).abs() < 1.0);

    let sel = rt.selection().unwrap();
    let mark = sel.texts()[0].mark();
    rt.update(|s, tx| { s.mark = Some(mark.clone()); tx.clear_text_selection(); });
    rt.frame(0.2);
    assert!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect)).count() >= 3);

    // Verify Tx::text_offset_at resolves exact byte offset in `"M1 foo.bar"` (byte 3 = 'f').
    rt.update(|_, tx| tx.text_offset_at("pdf", 45.0, 27.0, |s: &mut S, off, _| s.tx_offset = off));
    rt.frame(0.3);
    assert_eq!(rt.state.tx_offset, Some(3));
}

#[test]
fn links_armed_drag_slop_menus_and_selectable_opt_outs() {
    struct LinkDemo { page: PositionedText, clicked: Vec<String>, allow: bool }
    let page = make_pdf_page("L1");
    let mut rt = Runtime::new(
        LinkDemo { page, clicked: Vec::new(), allow: true },
        |s: &LinkDemo, _| {
            col().size(600.0, 400.0).selection_enabled(s.allow).child(
                positioned_text(&s.page)
                    .key("pdf")
                    .w_full()
                    .h_full()
                    .link(Link::new(3..10, "https://example.com"))
                    .on_link(|s: &mut LinkDemo, id, _| s.clicked.push(id.to_owned())),
            )
        },
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Plain click on `"foo.bar"` (bytes 3..10, x = 44..100, y = 20..34) activates link.
    press_at(&mut rt, 52.0, 27.0, 0.1);
    release_at(&mut rt, 52.0, 27.0, 0.12);
    assert_eq!(rt.state.clicked, vec!["https://example.com"]);

    // 2. Drag past CLICK_SLOP starting inside the link cancels link activation and selects text.
    rt.state.clicked.clear();
    drag(&mut rt, (46.0, 27.0), (96.0, 27.0), 0.5);
    assert!(rt.state.clicked.is_empty(), "drag inside link must not fire on_link");
    assert_eq!(rt.selected_text().as_deref(), Some("foo.ba"));

    // 3. Secondary press on link queues default link_menu (Open Link / Copy Link).
    rt.pointer_move(52.0, 27.0);
    rt.secondary_down(52.0, 27.0);
    rt.frame(1.0);
    rt.secondary_up(52.0, 27.0);
    rt.frame(1.02);
    let link_menu = rt.core().host.popups.front().expect("link context menu queued");
    let ids: Vec<&str> = link_menu.menu.entries.iter().filter_map(|e| match e { crate::PopupEntry::Item(it) => Some(it.id.as_str()), _ => None }).collect();
    assert!(ids.contains(&"open-link") && ids.contains(&"copy-link"), "link_menu items: {ids:?}");
    rt.core_mut().host.popups = Default::default();

    // 4. Secondary press away from link queues selection_menu (Copy).
    rt.pointer_move(25.0, 27.0);
    rt.secondary_down(25.0, 27.0);
    rt.frame(1.2);
    rt.secondary_up(25.0, 27.0);
    rt.frame(1.22);
    let sel_menu = rt.core().host.popups.front().expect("selection context menu queued");
    let sids: Vec<&str> = sel_menu.menu.entries.iter().filter_map(|e| match e { crate::PopupEntry::Item(it) => Some(it.id.as_str()), _ => None }).collect();
    assert!(sids.contains(&"copy"), "selection_menu items: {sids:?}");
    rt.core_mut().host.popups = Default::default();

    // 5. `.selectable(false)` drops Cursor::Text, and `.selection_enabled(false)` turns off selection.
    let opt_out = positioned_text(&rt.state.page).selectable(false);
    assert_eq!(opt_out.handlers.cursor, None);
    rt.update(|s, _| s.allow = false);
    rt.frame(1.5);
    drag(&mut rt, (21.0, 27.0), (67.0, 27.0), 1.6);
    assert_eq!(rt.selected_text(), None);
}

const LINK_RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const LINK_BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const LINK_GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const LINK_YELLOW: Color = Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 };
fn is_red(r: u8, g: u8, b: u8, a: u8) -> bool { r > 200 && g < 40 && b < 40 && a > 200 }
fn is_blue(r: u8, g: u8, b: u8, a: u8) -> bool { b > 200 && r < 40 && g < 40 && a > 200 }
fn is_green(r: u8, g: u8, b: u8, a: u8) -> bool { g > 200 && r < 40 && b < 40 && a > 200 }
fn is_yellow(r: u8, g: u8, b: u8, a: u8) -> bool { r > 200 && g > 200 && b < 40 && a > 200 }

fn count_pixels<S: 'static>(rt: &mut Runtime<S>, key: &str, pred: impl Fn(u8, u8, u8, u8) -> bool) -> usize {
    let pix = rt.capture_subtree_pixels(key).expect("capture_subtree_pixels");
    pix.with_rgba(|_, _, bytes| bytes.chunks_exact(4).filter(|px| pred(px[0], px[1], px[2], px[3])).count())
        .expect("captured RGBA")
}

#[test]
fn positioned_text_link_paint_mouse_and_touch_press() {
    let mut s = String::new();
    let mut rects = Vec::new();
    push_line(&mut s, &mut rects, "Hello link world", [20.0, 20.0], [8.0, 14.0], "\n");
    push_line(&mut s, &mut rects, "wrap", [20.0, 44.0], [8.0, 14.0], "\n");
    push_line(&mut s, &mut rects, "next", [20.0, 64.0], [8.0, 14.0], "");
    let page = PositionedText::new(s, rects).view_box(240.0, 400.0);

    struct Demo {
        page: PositionedText,
        selectable: bool,
        clicked: Vec<String>,
    }

    fn view(d: &Demo, _: &mut Cx<Demo>) -> El {
        col()
            .key("scroller")
            .size(240.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col().key("page").size(240.0, 400.0).child(
                    positioned_text(&d.page)
                        .key("pdf")
                        .w_full()
                        .h_full()
                        .selectable(d.selectable)
                        .link(Link::new(6..10, "fn-0").pressed(LinkPaint::new().bg(LINK_RED)))
                        .link(
                            Link::new(17..26, "multi")
                                .hover(LinkPaint::new().bg(LINK_BLUE).underline(LINK_GREEN))
                                .focused(LinkPaint::new().ring(LINK_YELLOW, 2.0)),
                        )
                        .on_link(|s: &mut Demo, id, _| s.clicked.push(id.to_owned())),
                ),
            )
    }

    let mut rt = Runtime::new(
        Demo { page: page.clone(), selectable: true, clicked: Vec::new() },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(glyph_quad_count(&rt), 0, "positioned_text remains glyph-less");
    assert_eq!(count_pixels(&mut rt, "pdf", is_red), 0);

    // 1. Mouse hover over multi-line link ("wrap\nnext", x = 20..52, y = 44..58 and 64..78) paints bg + underline.
    rt.pointer_move(36.0, 51.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(glyph_quad_count(&rt), 0);
    assert!(count_pixels(&mut rt, "pdf", is_blue) > 200, "multi-line hover bg must paint");
    assert!(count_pixels(&mut rt, "pdf", is_green) > 20, "multi-line hover underline must paint");
    rt.pointer_move(2.0, 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(count_pixels(&mut rt, "pdf", is_blue), 0);
    assert_eq!(count_pixels(&mut rt, "pdf", is_green), 0);

    // 2. Mouse press on "link" (bytes 6..10, x = 68..100, y = 20..34): red on press, clears on drag-out and release.
    rt.pointer_move(84.0, 27.0);
    rt.pointer_down(84.0, 27.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(glyph_quad_count(&rt), 0);
    assert!(count_pixels(&mut rt, "pdf", is_red) > 200, "mouse press must paint red LinkPaint::bg");
    rt.pointer_move(20.0, 27.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(count_pixels(&mut rt, "pdf", is_red), 0, "dragging off link clears pressed paint");
    rt.pointer_up(20.0, 27.0);
    rt.frame(1.0);
    assert!(rt.state.clicked.is_empty());

    rt.pointer_move(84.0, 27.0);
    rt.pointer_down(84.0, 27.0);
    rt.frame(1.0 / 60.0);
    assert!(count_pixels(&mut rt, "pdf", is_red) > 200);
    rt.pointer_up(84.0, 27.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(count_pixels(&mut rt, "pdf", is_red), 0, "releasing mouse clears pressed paint");
    assert_eq!(rt.state.clicked, ["fn-0"]);

    // 3. Keyboard Tab focus paints LinkPaint::ring on Link 1.
    rt.pointer_move(2.0, 2.0);
    rt.frame(1.0 / 60.0);
    for _ in 0..4 {
        if rt.core().link_focus() == Some(1) { break; }
        rt.key(plain_key(Key::Tab));
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.core().link_focus(), Some(1), "Tab must reach Link 1");
    assert!(count_pixels(&mut rt, "pdf", is_yellow) > 40, "focused ring must paint on positioned_text");
    rt.pointer_move(2.0, 2.0);
    rt.pointer_down(2.0, 2.0);
    rt.pointer_up(2.0, 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(count_pixels(&mut rt, "pdf", is_yellow), 0);

    // 4. Touch press on "fn-0": paints red without hover, activates on lift, clears on release.
    rt.state.clicked.clear();
    let t0 = rt.core().clock;
    rt.touch(1, TouchPhase::Started, 84.0, 27.0, t0);
    rt.frame(1.0 / 60.0);
    assert_eq!(glyph_quad_count(&rt), 0);
    assert_eq!(rt.core().hovered_link(), None, "touch press must not set hovered_link");
    assert!(count_pixels(&mut rt, "pdf", is_red) > 200, "touch press must paint red LinkPaint::bg");
    rt.touch(1, TouchPhase::Ended, 84.0, 27.0, t0 + 0.04);
    rt.frame(1.0 / 60.0);
    assert_eq!(count_pixels(&mut rt, "pdf", is_red), 0, "touch release clears pressed paint");
    assert_eq!(rt.state.clicked, ["fn-0"]);

    // 5. Touch slide off link within TOUCH_SLOP (5 pt) clears pressed paint immediately without firing on_link.
    rt.state.clicked.clear();
    let t1 = rt.core().clock;
    rt.touch(2, TouchPhase::Started, 98.0, 27.0, t1);
    rt.frame(1.0 / 60.0);
    assert!(count_pixels(&mut rt, "pdf", is_red) > 200);
    rt.touch(2, TouchPhase::Moved, 103.0, 27.0, t1 + 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(count_pixels(&mut rt, "pdf", is_red), 0, "sliding finger off link within slop clears pressed paint");
    rt.touch(2, TouchPhase::Ended, 103.0, 27.0, t1 + 0.04);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.clicked.is_empty());

    // 6. Touch cancel clears pressed paint immediately.
    let t2 = rt.core().clock;
    rt.touch(3, TouchPhase::Started, 84.0, 27.0, t2);
    rt.frame(1.0 / 60.0);
    assert!(count_pixels(&mut rt, "pdf", is_red) > 200);
    rt.touch(3, TouchPhase::Cancelled, 84.0, 27.0, t2 + 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(count_pixels(&mut rt, "pdf", is_red), 0, "touch cancel clears pressed paint");

    // 7. Touch long-press clears pressed paint once hold fires into Mode::Menu.
    let t3 = rt.core().clock;
    rt.touch(4, TouchPhase::Started, 84.0, 27.0, t3);
    rt.frame(1.0 / 60.0);
    assert!(count_pixels(&mut rt, "pdf", is_red) > 200);
    rt.frame(0.7);
    assert!(rt.core().touch_in_menu(), "long-press on selectable positioned_text enters Mode::Menu");
    assert_eq!(count_pixels(&mut rt, "pdf", is_red), 0, "long-press clears pressed paint");
    rt.touch(4, TouchPhase::Ended, 84.0, 27.0, t3 + 0.75);
    rt.frame(1.0 / 60.0);
    rt.core_mut().host.popups = Default::default();
    assert!(rt.state.clicked.is_empty());
    rt.core_mut().clear_text_selection();
    rt.frame(1.0 / 60.0);

    // 8. Touch crossing TOUCH_SLOP into vertical pan clears pressed paint immediately.
    let t4 = rt.core().clock;
    rt.touch(5, TouchPhase::Started, 84.0, 27.0, t4);
    rt.frame(1.0 / 60.0);
    assert!(count_pixels(&mut rt, "pdf", is_red) > 200);
    rt.touch(5, TouchPhase::Moved, 84.0, 13.0, t4 + 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(count_pixels(&mut rt, "pdf", is_red), 0, "crossing TOUCH_SLOP into pan clears pressed paint");
    rt.touch(5, TouchPhase::Ended, 84.0, 13.0, t4 + 0.04);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.clicked.is_empty());

    // 9. Non-selectable positioned_text (.selectable(false)) still paints LinkPaint on touch press.
    let mut non_sel = Runtime::new(
        Demo { page, selectable: false, clicked: Vec::new() },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    non_sel.frame(0.0);
    non_sel.touch(1, TouchPhase::Started, 84.0, 27.0, 0.0);
    non_sel.frame(1.0 / 60.0);
    assert!(count_pixels(&mut non_sel, "pdf", is_red) > 200, "selectable(false) positioned_text must paint LinkPaint");
    non_sel.touch(1, TouchPhase::Ended, 84.0, 27.0, 0.04);
    non_sel.frame(1.0 / 60.0);
    assert_eq!(count_pixels(&mut non_sel, "pdf", is_red), 0);
}

#[test]
fn positioned_text_thin_line_box_underline_clamps_to_box_height_at_2x() {
    let (mut s, mut rects) = (String::new(), Vec::new());
    push_line(&mut s, &mut rects, "link", [10.0, 20.0], [8.0, 0.5], "");
    let page = PositionedText::new(s, rects).view_box(100.0, 60.0);
    let mut rt = Runtime::new(
        page,
        |p: &PositionedText, _| {
            col().size(100.0, 60.0).child(
                positioned_text(p)
                    .key("pdf")
                    .w_full()
                    .h_full()
                    .link(Link::new(0..4, "thin").hover(LinkPaint::new().underline(LINK_GREEN))),
            )
        },
        (100.0, 60.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    rt.pointer_move(20.0, 20.25);
    rt.frame(1.0 / 60.0);
    let ul = rt.instances.iter().find(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[1] > 0.5).expect("underline rect");
    assert_eq!(ul.rect, [20.0, 40.0, 64.0, 1.0], "1-device-px line box underline must clamp to pr[3]");
    let pix = rt.capture_subtree_pixels("pdf").expect("capture");
    let (above, on_row, below) = pix
        .with_rgba(|w, _, bytes| {
            let row_green = |y: usize| {
                (0..w as usize)
                    .filter(|&x| {
                        let o = (y * w as usize + x) * 4;
                        is_green(bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3])
                    })
                    .count()
            };
            (row_green(39), row_green(40), row_green(41))
        })
        .expect("captured RGBA");
    assert_eq!(above, 0, "underline must not extend above pr[1]");
    assert_eq!(on_row, 64, "underline must cover the 1-device-px line box row");
    assert_eq!(below, 0, "underline must not extend below pr[1] + pr[3]");
}

#[test]
fn regular_text_link_touch_pressed_without_hover_and_clears_on_leave_or_pan() {
    #[derive(Default)]
    struct State { clicks: Vec<String>, hovers: Vec<Option<String>> }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().key("scroller").size(280.0, 120.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().size(280.0, 400.0).padding(16.0).child(
                text("Tap link here to test")
                    .key("doc")
                    .w(240.0)
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .link(
                        Link::new(4..8, "doc-link")
                            .hover(LinkPaint::new().bg(LINK_BLUE))
                            .pressed(LinkPaint::new().bg(LINK_RED)),
                    )
                    .on_link(|s: &mut State, id, _| s.clicks.push(id.to_owned()))
                    .on_link_hover(|s: &mut State, url, _, _| s.hovers.push(url.map(str::to_owned))),
            ),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (280.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let doc_i = rt.tree.find_slot(|n| n.key.as_deref() == Some("doc")).unwrap();
    let [x0, y0, x1, y1] = rt.core().link_boxes_for(doc_i, 0, rt.core().drawn_box(doc_i))[0].1;
    let (lx, ly) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);

    assert_eq!(count_pixels(&mut rt, "doc", is_red), 0);
    assert_eq!(count_pixels(&mut rt, "doc", is_blue), 0);

    // 1. Touch press paints pressed bg (red), never hover bg (blue) or on_link_hover, and clears on lift.
    let t0 = rt.core().clock;
    rt.touch(1, TouchPhase::Started, lx, ly, t0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().hovered_link(), None);
    assert_eq!(rt.core().link_states(doc_i), (None, Some(0), None));
    assert!(rt.state.hovers.is_empty(), "touch must not fire on_link_hover");
    assert!(count_pixels(&mut rt, "doc", is_red) > 50, "touch press must paint pressed LinkPaint::bg");
    assert_eq!(count_pixels(&mut rt, "doc", is_blue), 0, "touch press must not paint hover LinkPaint::bg");

    rt.touch(1, TouchPhase::Moved, lx + 1.0, ly, t0 + 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().link_states(doc_i), (None, Some(0), None));
    assert!(count_pixels(&mut rt, "doc", is_red) > 50);

    rt.touch(1, TouchPhase::Ended, lx + 1.0, ly, t0 + 0.04);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().link_states(doc_i), (None, None, None));
    assert_eq!(count_pixels(&mut rt, "doc", is_red), 0);
    assert_eq!(count_pixels(&mut rt, "doc", is_blue), 0);
    assert_eq!(rt.state.clicks, ["doc-link"]);
    assert!(rt.state.hovers.is_empty());

    // 2. Finger leaving the link while still within TOUCH_SLOP clears pressed paint immediately.
    let t1 = rt.core().clock;
    rt.touch(2, TouchPhase::Started, x1 - 1.5, ly, t1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().link_states(doc_i), (None, Some(0), None));
    assert!(count_pixels(&mut rt, "doc", is_red) > 50);

    rt.touch(2, TouchPhase::Moved, x1 + 4.0, ly, t1 + 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().link_states(doc_i), (None, None, None));
    assert_eq!(count_pixels(&mut rt, "doc", is_red), 0, "leaving link within slop clears pressed paint");
    assert_eq!(count_pixels(&mut rt, "doc", is_blue), 0);
    rt.touch(2, TouchPhase::Ended, x1 + 4.0, ly, t1 + 0.04);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, ["doc-link"]);
    assert!(rt.state.hovers.is_empty());

    // 3. Desktop mouse hover + press behavior remains intact.
    rt.pointer_move(lx, ly);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().link_states(doc_i), (Some(0), None, None));
    assert!(count_pixels(&mut rt, "doc", is_blue) > 50, "mouse hover paints hover bg");
    assert_eq!(count_pixels(&mut rt, "doc", is_red), 0);
    assert_eq!(rt.state.hovers, [Some("doc-link".into())]);

    rt.pointer_down(lx, ly);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().link_states(doc_i), (Some(0), Some(0), None));
    assert!(count_pixels(&mut rt, "doc", is_red) > 50, "mouse press paints pressed bg");
    assert_eq!(count_pixels(&mut rt, "doc", is_blue), 0);

    rt.pointer_up(lx, ly);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().link_states(doc_i), (Some(0), None, None));
    assert!(count_pixels(&mut rt, "doc", is_blue) > 50);
    assert_eq!(count_pixels(&mut rt, "doc", is_red), 0);
    assert_eq!(rt.state.clicks, ["doc-link", "doc-link"]);

    rt.pointer_move(2.0, 2.0);
    rt.frame(1.0 / 60.0);
    rt.state.hovers.clear();

    // 4. Touch crossing TOUCH_SLOP into vertical scroll pan clears pressed paint immediately.
    let t2 = rt.core().clock;
    rt.touch(3, TouchPhase::Started, lx, ly, t2);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().link_states(doc_i), (None, Some(0), None));
    assert!(count_pixels(&mut rt, "doc", is_red) > 50);

    rt.touch(3, TouchPhase::Moved, lx, ly - 14.0, t2 + 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().link_states(doc_i), (None, None, None));
    assert_eq!(count_pixels(&mut rt, "doc", is_red), 0, "crossing TOUCH_SLOP into pan clears pressed paint");
    assert_eq!(count_pixels(&mut rt, "doc", is_blue), 0);
    rt.touch(3, TouchPhase::Ended, lx, ly - 14.0, t2 + 0.04);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, ["doc-link", "doc-link"]);
    assert!(rt.state.hovers.is_empty(), "touch pan must not fire on_link_hover");
}
