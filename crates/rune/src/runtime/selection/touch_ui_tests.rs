use super::*;
use crate::frame::clock::FrameClock;
use crate::platform::embed_frame;
use crate::{
    App, AppSpec, Cx, El, Env, FieldMenuRequest, PopupItem, PopupMenu, PopupMenuRequest, Runtime,
    ScrollSpec, TextEdit, TextStyle, TouchPhase, Tx, col, el, text, text_input,
};

#[test]
fn field_handles_clip_when_scrolled_and_read_only_omits_collapsed_caret() {
    struct S {
        edit: TextEdit,
        ro: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(300.0, 120.0).child(
            col().key("scroller").size(300.0, 60.0).scroll(ScrollSpec::default())
                .child(el().size(300.0, 10.0))
                .child(
                    text_input(&s.edit, TextStyle::new(14.0, 400.0))
                        .key("ed")
                        .on_edit(|s: &mut S| &mut s.edit)
                        .size(260.0, 28.0),
                )
                .child(
                    text_input(&s.ro, TextStyle::new(14.0, 400.0))
                        .key("ro")
                        .read_only(true)
                        .on_edit(|s: &mut S| &mut s.ro)
                        .size(260.0, 28.0),
                )
                .child(el().size(300.0, 240.0)),
        )
    }
    let mut edit = TextEdit::new("hello world");
    edit.focused = true;
    edit.set_selection(0, 5);
    let ro = TextEdit::new("readonly text");
    let mut rt = Runtime::new(S { edit, ro }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let snap = rt.core().touch_selection_snapshot().expect("field range snapshot");
    assert_eq!(snap.kind, TouchSelectionKind::FieldRange);
    assert!(snap.editable && snap.can_copy && snap.can_select_all);
    assert!(snap.start.visible);
    let end = snap.end.expect("end handle");
    assert!(end.visible);
    assert!(end.x > snap.start.x, "end handle must stand right of start handle");

    // Scroll the scroller down past the field: both handles clip out of sight.
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to("scroller", 0.0, 120.0);
    });
    rt.frame(0.0);
    let clipped = rt.core().touch_selection_snapshot().expect("still focused");
    assert!(!clipped.start.visible, "scrolled-away start handle must be hidden");
    assert!(!clipped.end.unwrap().visible, "scrolled-away end handle must be hidden");

    // Focus read-only field with collapsed caret: no caret handle is exposed.
    rt.update(|s, tx| {
        tx.instant();
        tx.scroll_to("scroller", 0.0, 0.0);
        s.edit.focused = false;
        s.ro.focused = true;
        s.ro.set_caret(3);
    });
    rt.frame(0.0);
    assert!(rt.core().touch_selection_snapshot().is_none(), "collapsed read-only caret shows no handle");

    // With a non-empty selection in the read-only field, both handles appear with editable=false.
    rt.update(|s, _| s.ro.set_selection(0, 8));
    rt.frame(0.0);
    let ro_snap = rt.core().touch_selection_snapshot().expect("read-only range");
    assert_eq!(ro_snap.kind, TouchSelectionKind::FieldRange);
    assert!(!ro_snap.editable && ro_snap.can_copy);
}

#[test]
fn field_handle_drag_extends_and_stops_short_of_other_end() {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().size(300.0, 80.0).child(
            text_input(edit, TextStyle::new(14.0, 400.0))
                .key("ed")
                .on_edit(|e: &mut TextEdit| e)
                .size(280.0, 32.0),
        )
    }
    let mut edit = TextEdit::new("alpha beta gamma");
    edit.focused = true;
    edit.set_selection(6, 10); // "beta"
    let mut rt = Runtime::new(edit, view, (300.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let snap = rt.core().touch_selection_snapshot().unwrap();
    let mid_y = (snap.start.top + snap.start.bottom) * 0.5;

    // Drag End handle past the far right to extend through "gamma".
    assert!(rt.core_mut().touch_handle_grab(Handle::End, snap.end.unwrap().x, mid_y));
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.touch_handle_drag(&mut app, 260.0, mid_y));
    }
    rt.frame(0.0);
    assert_eq!(rt.state.range(), (6, 16));

    // Drag End handle all the way left past Start (byte 6): stops short at byte 7 (1 char after Start).
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.touch_handle_drag(&mut app, 0.0, mid_y));
    }
    rt.frame(0.0);
    assert_eq!(rt.state.range(), (6, 7), "End handle must stop short of Start");
    rt.core_mut().touch_handle_release();

    // Now select "beta" again, grab Start handle, drag left to 0, then past End: stops at 9.
    rt.update(|e, _| e.set_selection(6, 10));
    rt.frame(0.0);
    let snap2 = rt.core().touch_selection_snapshot().unwrap();
    assert!(rt.core_mut().touch_handle_grab(Handle::Start, snap2.start.x, mid_y));
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.touch_handle_drag(&mut app, 0.0, mid_y));
    }
    rt.frame(0.0);
    assert_eq!(rt.state.range(), (0, 10));
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.touch_handle_drag(&mut app, 260.0, mid_y));
    }
    rt.frame(0.0);
    assert_eq!(rt.state.range(), (9, 10), "Start handle must stop short of End");
    rt.core_mut().touch_handle_release();
}

#[test]
fn field_caret_handle_drag_moves_caret() {
    fn view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().size(300.0, 80.0).child(
            text_input(edit, TextStyle::new(14.0, 400.0))
                .key("ed")
                .on_edit(|e: &mut TextEdit| e)
                .size(280.0, 32.0),
        )
    }
    let mut edit = TextEdit::new("hello world");
    edit.focused = true;
    edit.set_caret(0);
    let mut rt = Runtime::new(edit, view, (300.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let snap = rt.core().touch_selection_snapshot().expect("caret snapshot");
    assert_eq!(snap.kind, TouchSelectionKind::FieldCaret);
    let mid_y = (snap.start.top + snap.start.bottom) * 0.5;
    assert!(rt.core_mut().touch_handle_grab(Handle::Caret, snap.start.x, mid_y));
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.touch_handle_drag(&mut app, 260.0, mid_y));
    }
    rt.frame(0.0);
    assert_eq!(rt.state.range(), (11, 11));
    rt.core_mut().touch_handle_release();
}

#[test]
fn selectable_group_handle_drag_crosses_lines_stops_short_and_copies_updated_text() {
    let board = crate::clipboard::memory();
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("grp").selection_group(true).size(300.0, 200.0)
            .child(text("first line here").font(TextStyle::new(14.0, 400.0)).key("l1").selectable(true))
            .child(text("second line here").font(TextStyle::new(14.0, 400.0)).key("l2").selectable(true))
            .child(text("third line here").font(TextStyle::new(14.0, 400.0)).key("l3").selectable(true))
    }
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.use_clipboard(&board);
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);

    // Long press on "first" in line 1 selects the word and queues Copy menu.
    let (lx, ly) = rt.find("l1").unwrap();
    let l1_rect = rt.presented("l1").unwrap().0;
    rt.touch(1, TouchPhase::Started, l1_rect[0] + 10.0, ly, 0.0);
    rt.frame(0.6);
    rt.touch(1, TouchPhase::Ended, l1_rect[0] + 10.0, ly, 0.6);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("first"));
    let menu = rt.core_mut().take_text_menu().expect("selectable text menu");
    assert!(menu.menu.find("copy").is_some_and(|i| i.is_enabled()));
    // Cancel old menu as handle drag begins.
    rt.resolve_popup(None).unwrap();

    // Drag End handle down across l2 into l3.
    let snap = rt.core().touch_selection_snapshot().expect("selectable snap");
    assert_eq!(snap.kind, TouchSelectionKind::SelectableRange);
    let l3_rect = rt.presented("l3").unwrap().0;
    assert!(rt.core_mut().touch_handle_grab(Handle::End, snap.end.unwrap().x, ly));
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.touch_handle_drag(&mut app, l3_rect[0] + 200.0, l3_rect[1] + l3_rect[3] * 0.5));
    }
    rt.frame(0.0);
    let extended = rt.selected_text().expect("extended selection");
    assert!(extended.contains("first line here") && extended.contains("second line here") && extended.contains("third"), "got {extended:?}");

    // Drag End handle back above l1 start: stops short at 1 char ("f").
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.touch_handle_drag(&mut app, 0.0, l1_rect[1] - 10.0));
    }
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("f"), "End handle must stop short of Start in group");

    // Extend back across l2 and release, then reopen text menu and Copy -> copies fresh text.
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.touch_handle_drag(&mut app, lx + 200.0, l3_rect[1] + l3_rect[3] * 0.5));
    }
    rt.core_mut().touch_handle_release();
    rt.frame(0.0);
    let expected = rt.selected_text().unwrap();
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.open_selection_text_menu(&mut app));
    }
    assert!(rt.core_mut().take_text_menu().is_some());
    rt.resolve_popup(Some("copy")).unwrap();
    rt.frame(0.0);
    assert_eq!(board.text().as_deref().map(String::as_str), Some(expected.as_str()));
}

#[test]
fn handle_held_at_bottom_edge_scrolls_field_and_selectable_group() {
    // 1. Multiline text field inside a vertical scroll viewport.
    fn field_view(edit: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().key("scroller").size(260.0, 100.0).scroll(ScrollSpec::default()).child(
            text_input(edit, TextStyle::new(14.0, 400.0))
                .key("note")
                .on_edit(|e: &mut TextEdit| e)
                .w_full(),
        )
    }
    let lines: String = (0..40).map(|i| format!("line {i:02} note text\n")).collect();
    let mut edit = TextEdit::new(lines);
    edit.focused = true;
    edit.set_selection(0, 4);
    let mut rt = Runtime::new(edit, field_view, (260.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let snap = rt.core().touch_selection_snapshot().unwrap();
    assert!(rt.core_mut().touch_handle_grab(Handle::End, snap.end.unwrap().x, 10.0));
    {
        let (core, mut app) = rt.split_mut();
        core.touch_handle_drag(&mut app, 80.0, 96.0); // within bottom edge-scroll band of 100dp viewport
    }
    for _ in 0..10 {
        rt.frame(0.03);
    }
    let scrolled = rt.core().scroll.scrolls.values().next().unwrap().offset;
    assert!(scrolled > 10.0, "holding field handle at viewport bottom must edge-scroll (got {scrolled})");
    assert!(rt.state.range().1 > 60, "selection must extend into scrolled lines (got {:?})", rt.state.range());
    rt.core_mut().touch_handle_release();

    // 2. Selectable selection_group inside a vertical scroll viewport.
    fn group_view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().key("glist").selection_group(true).w_full();
        for i in 0..30 {
            list = list.child(text(format!("row {i:02} selectable item")).font(TextStyle::new(14.0, 400.0)).key(format!("r{i}")).selectable(true));
        }
        col().key("gscroll").size(260.0, 100.0).scroll(ScrollSpec::default()).child(list)
    }
    let mut rt2 = Runtime::new((), group_view, (260.0, 100.0), Env::new(true, 1.0));
    rt2.core_mut().host.text_menus = true;
    rt2.frame(0.0);
    let r0 = rt2.presented("r0").unwrap().0;
    rt2.touch(1, TouchPhase::Started, r0[0] + 10.0, r0[1] + r0[3] * 0.5, 0.0);
    rt2.frame(0.6);
    rt2.touch(1, TouchPhase::Ended, r0[0] + 10.0, r0[1] + r0[3] * 0.5, 0.6);
    rt2.frame(0.0);
    assert_eq!(rt2.selected_text().as_deref(), Some("row"));
    let snap2 = rt2.core().touch_selection_snapshot().unwrap();
    assert!(rt2.core_mut().touch_handle_grab(Handle::End, snap2.end.unwrap().x, r0[1] + r0[3] * 0.5));
    {
        let (core, mut app) = rt2.split_mut();
        core.touch_handle_drag(&mut app, 120.0, 96.0);
    }
    for _ in 0..10 {
        rt2.frame(0.03);
    }
    let gscrolled = rt2.core().scroll.scrolls.values().next().unwrap().offset;
    assert!(gscrolled > 10.0, "holding group handle at viewport bottom must edge-scroll (got {gscrolled})");
    let sel_text = rt2.selected_text().unwrap_or_default();
    assert!(sel_text.contains("row 05"), "selection must extend into scrolled rows, got {sel_text:?}");
    rt2.core_mut().touch_handle_release();
}

#[test]
fn host_text_menus_precedence_long_press_blank_paste_and_cut_paste_flow() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        custom: TextEdit,
        field_menu_calls: Vec<FieldMenuRequest>,
        popup_menu_calls: Vec<PopupMenuRequest>,
        custom_secondary: usize,
        app_picks: Vec<Option<String>>,
    }
    fn init() -> S {
        S {
            edit: TextEdit::new("hello"),
            custom: TextEdit::new("custom"),
            ..Default::default()
        }
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(360.0, 200.0)
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .on_edit(|s: &mut S| &mut s.edit)
                    .size(300.0, 32.0),
            )
            .child(
                text_input(&s.custom, TextStyle::new(14.0, 400.0))
                    .key("custom")
                    .on_edit(|s: &mut S| &mut s.custom)
                    .on_secondary_press(|s: &mut S, _, _| s.custom_secondary += 1)
                    .size(300.0, 32.0),
            )
            .child(
                el().key("btn").size(120.0, 32.0).on_press(|_: &mut S, tx: &mut Tx| {
                    let m = PopupMenu::new().item(PopupItem::new("one", "One"));
                    tx.popup_menu(m, "btn", |s: &mut S, picked, _| {
                        s.app_picks.push(picked.map(str::to_owned));
                    });
                }),
            )
    }

    let board = crate::clipboard::memory();
    let mut rt = App::new(AppSpec::new("text-menus", (360.0, 200.0), init, view))
        .on_field_menu(|s: &mut S, req, _| s.field_menu_calls.push(req))
        .on_popup_menu(|s: &mut S, req, _| s.popup_menu_calls.push(req))
        .headless_runtime((360.0, 200.0), Env::new(true, 1.0));
    rt.use_clipboard(&board);
    rt.core_mut().host.text_menus = true;
    rt.core_mut().host.force_field_menu_fallback = true;
    rt.core_mut().host.force_popup_menu_fallback = true;
    let start = crate::time::now();
    let mut clock = FrameClock::new(start);
    rt.wall_start = Some(start);
    {
        let (core, mut app) = rt.split_mut();
        embed_frame::step_and_flush(&mut clock, core, &mut app, start, false);
    }

    // 1. Long press in the blank space to the right of "hello" places caret and offers Paste (no word selected).
    let frect = rt.presented("field").unwrap().0;
    rt.secondary_down(frect[0] + 250.0, frect[1] + frect[3] * 0.5);
    rt.secondary_up(frect[0] + 250.0, frect[1] + frect[3] * 0.5);
    {
        let (core, mut app) = rt.split_mut();
        embed_frame::step_and_flush(&mut clock, core, &mut app, start + std::time::Duration::from_millis(16), false);
    }
    assert!(rt.state.field_menu_calls.is_empty(), "App::on_field_menu must yield to host.text_menus");
    assert!(rt.state.popup_menu_calls.is_empty(), "App::on_popup_menu must not steal text menus");
    assert_eq!(rt.state.edit.range(), (5, 5), "long press in blank space places caret instead of selecting word");
    let blank_menu = rt.core_mut().take_text_menu().expect("blank long-press leaves text menu for host");
    assert!(!blank_menu.menu.find("copy").unwrap().is_enabled());
    assert!(!blank_menu.menu.find("cut").unwrap().is_enabled());
    assert!(blank_menu.menu.find("paste").unwrap().is_enabled());
    rt.resolve_popup(None).unwrap();

    // 2. Long press directly on "hello" selects it; Cut removes it and puts it on the clipboard; Paste restores it.
    rt.secondary_down(frect[0] + 12.0, frect[1] + frect[3] * 0.5);
    rt.secondary_up(frect[0] + 12.0, frect[1] + frect[3] * 0.5);
    {
        let (core, mut app) = rt.split_mut();
        embed_frame::step_and_flush(&mut clock, core, &mut app, start + std::time::Duration::from_millis(32), false);
    }
    assert_eq!(rt.state.edit.range(), (0, 5), "long press on word selects the word");
    let word_menu = rt.core_mut().take_text_menu().expect("word text menu");
    assert!(word_menu.menu.find("cut").unwrap().is_enabled());
    assert!(word_menu.menu.find("copy").unwrap().is_enabled());
    rt.resolve_popup(Some("cut")).unwrap();
    {
        let (core, mut app) = rt.split_mut();
        embed_frame::step_and_flush(&mut clock, core, &mut app, start + std::time::Duration::from_millis(48), false);
    }
    assert_eq!(rt.state.edit.text, "");
    assert_eq!(board.text().as_deref().map(String::as_str), Some("hello"));

    // Open field menu again and Paste -> restores "hello".
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.open_selection_text_menu(&mut app));
    }
    assert!(rt.core_mut().take_text_menu().is_some());
    rt.resolve_popup(Some("paste")).unwrap();
    {
        let (core, mut app) = rt.split_mut();
        embed_frame::step_and_flush(&mut clock, core, &mut app, start + std::time::Duration::from_millis(64), false);
    }
    assert_eq!(rt.state.edit.text, "hello");

    // 3. Field with its own on_secondary_press keeps that instead of opening native toolbar.
    let (cx, cy) = rt.find("custom").unwrap();
    rt.secondary_down(cx, cy);
    rt.secondary_up(cx, cy);
    {
        let (core, mut app) = rt.split_mut();
        embed_frame::step_and_flush(&mut clock, core, &mut app, start + std::time::Duration::from_millis(80), false);
    }
    assert_eq!(rt.state.custom_secondary, 1);
    assert!(rt.core_mut().take_text_menu().is_none());

    // 4. General Tx::popup_menu still routes to App::on_popup_menu on LayerHost.
    let (bx, by) = rt.find("btn").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    {
        let (core, mut app) = rt.split_mut();
        embed_frame::step_and_flush(&mut clock, core, &mut app, start + std::time::Duration::from_millis(96), false);
    }
    assert_eq!(rt.state.popup_menu_calls.len(), 1, "general Tx::popup_menu honors App::on_popup_menu");
    rt.update(|_, tx| tx.resolve_popup_menu(Some("one")));
    {
        let (core, mut app) = rt.split_mut();
        embed_frame::step_and_flush(&mut clock, core, &mut app, start + std::time::Duration::from_millis(112), false);
    }
    assert_eq!(rt.state.app_picks, [Some("one".to_owned())]);
}
#[test]
fn touch_hold_selects_word_without_host_text_menus_while_mouse_right_click_preserves_desktop_behavior() {
    let board = crate::clipboard::memory();
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 120.0).child(
            text("hello world here")
                .font(TextStyle::new(14.0, 400.0))
                .key("t")
                .selectable(true),
        )
    }
    let mut rt = Runtime::new((), view, (300.0, 120.0), Env::new(true, 1.0));
    rt.use_clipboard(&board);
    assert!(!rt.core().host.text_menus, "default host (web/desktop) leaves host.text_menus false");
    rt.frame(0.0);

    let r = rt.presented("t").unwrap().0;
    let (wx, wy) = (r[0] + 10.0, r[1] + r[3] * 0.5);

    // 1. Desktop mouse right-click keeps existing per-OS policy (Windows/Linux/web do not select).
    rt.secondary_down(wx, wy);
    rt.secondary_up(wx, wy);
    rt.frame(0.0);
    if !cfg!(target_os = "macos") {
        assert_eq!(
            rt.selected_text(),
            None,
            "desktop mouse right-click must not select a word when host.text_menus is false"
        );
    }
    rt.resolve_popup(None).unwrap();
    rt.core_mut().clear_text_selection();
    rt.frame(0.0);

    // 2. Touch long-press ALWAYS selects the word under the finger even when host.text_menus is false.
    let t0 = rt.core().clock;
    rt.touch(1, TouchPhase::Started, wx, wy, t0);
    rt.frame(0.6);
    rt.touch(1, TouchPhase::Ended, wx, wy, t0 + 0.6);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("hello"));
    let menu = rt.core().popup_menu().expect("Copy pop-up queued on touch hold");
    assert!(menu.find("copy").is_some_and(|i| i.is_enabled()));
    rt.resolve_popup(Some("copy")).unwrap();
    rt.frame(0.0);
    assert_eq!(board.text().as_deref().map(String::as_str), Some("hello"));
}

#[test]
fn secondary_target_inside_virtual_rows_resolves_descendant_selectable_text_without_piercing_overlay() {
    use crate::GrowthSpec;

    #[derive(Default)]
    struct S {
        row_secondary: usize,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        let vlist = col()
            .key("vlist")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                5,
                32.0,
                |_: &S, i| format!("vr{i}").into(),
                |_: &S, i| {
                    let mut row_el = col()
                        .w_full()
                        .h(32.0)
                        .hit()
                        .child(
                            text(format!("alpha beta row{i}"))
                                .font(TextStyle::new(14.0, 400.0))
                                .key(format!("txt-{i}"))
                                .selectable(true),
                        );
                    if i == 3 {
                        // Non-selectable opaque painted sibling inside the same hit wrapper (no `.hit()`).
                        row_el = row_el.child(
                            el().key("inner-cover")
                                .absolute(0.0, 0.0)
                                .size(320.0, 32.0)
                                .fill(crate::Color::WHITE),
                        );
                    }
                    if i == 2 {
                        row_el.on_secondary_press(|s: &mut S, _, _| s.row_secondary += 1)
                    } else {
                        row_el
                    }
                },
            );
        col()
            .key("root")
            .size(320.0, 200.0)
            .selection_group(true)
            .child(
                col()
                    .key("scroller")
                    .size(320.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(vlist),
            )
            // Opaque sibling overlay painted above row 1 inside the same selection_group.
            .child(el().key("overlay").absolute(0.0, 32.0).size(320.0, 32.0).hit())
    }

    let mut rt = Runtime::new(S::default(), view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. When top_hit_id_at lands on the virtual_rows row wrapper (child selectable text beneath
    //    it in hits), secondary_target resolves the descendant selectable text and touch hold selects.
    let row0_rect = rt.presented("vr0").unwrap().0;
    let txt0_rect = rt.presented("txt-0").unwrap().0;
    let row0_id = rt.core().tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("vr0")).unwrap().id;
    let (x0, y0) = (txt0_rect[0] + 10.0, txt0_rect[1] + txt0_rect[3] * 0.5);
    rt.core_mut().hit.push_hit(
        row0_id,
        [row0_rect[0], row0_rect[1], row0_rect[0] + row0_rect[2], row0_rect[1] + row0_rect[3]],
    );
    rt.core_mut().hit.invalidate_grids();
    assert_eq!(rt.core().top_hit_id_at(x0, y0), Some(row0_id), "top hit must be the row wrapper");
    assert_eq!(
        rt.core().secondary_target(x0, y0),
        None,
        "desktop mouse right-click on untargeted wrapper must not fall through to descendants"
    );
    let target0 = rt
        .core()
        .secondary_target_for(x0, y0, true)
        .expect("touch descendant selectable text resolved");
    assert!(target0.ends_with("txt-0"), "expected txt-0 target, got {target0}");

    rt.touch(1, TouchPhase::Started, x0, y0, 0.0);
    // Keep the row wrapper on top of hits across the hold frame so CommitHold exercises the fallback.
    rt.core_mut().hit.push_hit(
        row0_id,
        [row0_rect[0], row0_rect[1], row0_rect[0] + row0_rect[2], row0_rect[1] + row0_rect[3]],
    );
    rt.core_mut().hit.invalidate_grids();
    rt.frame(0.6);
    rt.touch(1, TouchPhase::Ended, x0, y0, 0.6);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("alpha"));
    rt.resolve_popup(None).unwrap();
    rt.core_mut().clear_text_selection();

    // 2. Opaque sibling overlay above row 1 must NOT steal hits to txt-1 beneath it.
    let txt1_rect = rt.presented("txt-1").unwrap().0;
    let overlay_id = rt.core().tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("overlay")).unwrap().id;
    let (x1, y1) = (txt1_rect[0] + 10.0, txt1_rect[1] + txt1_rect[3] * 0.5);
    assert_eq!(rt.core().top_hit_id_at(x1, y1), Some(overlay_id));
    assert_eq!(
        rt.core().secondary_target_for(x1, y1, true),
        None,
        "opaque sibling overlay must not leak secondary target to covered selectable text"
    );

    // 2b. Non-selectable opaque painted sibling overlay INSIDE the same hit wrapper (no .hit())
    //     occludes txt-3 beneath it, so touch fallback must not pierce it.
    let row3_rect = rt.presented("vr3").unwrap().0;
    let txt3_rect = rt.presented("txt-3").unwrap().0;
    let row3_id = rt.core().tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("vr3")).unwrap().id;
    let (x3, y3) = (txt3_rect[0] + 10.0, txt3_rect[1] + txt3_rect[3] * 0.5);
    rt.core_mut().hit.push_hit(
        row3_id,
        [row3_rect[0], row3_rect[1], row3_rect[0] + row3_rect[2], row3_rect[1] + row3_rect[3]],
    );
    rt.core_mut().hit.invalidate_grids();
    assert_eq!(rt.core().top_hit_id_at(x3, y3), Some(row3_id));
    assert_eq!(
        rt.core().secondary_target_for(x3, y3, true),
        None,
        "non-selectable opaque painted sibling inside same wrapper must occlude selectable text"
    );

    // 3. Explicit on_secondary_press on row 2 still wins over descendant selectable text.
    let txt2_rect = rt.presented("txt-2").unwrap().0;
    let (x2, y2) = (txt2_rect[0] + 10.0, txt2_rect[1] + txt2_rect[3] * 0.5);
    let target2 = rt.core().secondary_target(x2, y2).expect("vr2 target");
    assert!(target2.ends_with("vr2"), "row on_secondary_press must win, got {target2}");
    rt.secondary_down(x2, y2);
    rt.secondary_up(x2, y2);
    rt.frame(0.0);
    assert_eq!(rt.state.row_secondary, 1);
}

#[test]
fn touch_hold_then_drag_widens_selection_and_handle_drag_refines_without_host_text_menus() {
    let board = crate::clipboard::memory();
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("grp")
            .selection_group(true)
            .size(320.0, 160.0)
            .child(
                text("alpha beta gamma")
                    .font(TextStyle::new(14.0, 400.0))
                    .key("r0")
                    .selectable(true),
            )
            .child(
                text("delta epsilon zeta")
                    .font(TextStyle::new(14.0, 400.0))
                    .key("r1")
                    .selectable(true),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 160.0), Env::new(true, 1.0));
    rt.use_clipboard(&board);
    assert!(!rt.core().host.text_menus);
    rt.frame(0.0);

    let r0 = rt.presented("r0").unwrap().0;
    let r1 = rt.presented("r1").unwrap().0;
    let (x0, y0) = (r0[0] + 10.0, r0[1] + r0[3] * 0.5);

    // 1. Long-press "alpha" on row 0 without lifting: selects "alpha" and queues initial Copy menu.
    rt.touch(1, TouchPhase::Started, x0, y0, 0.0);
    rt.frame(0.6);
    assert!(rt.core().touch_in_menu());
    assert_eq!(rt.selected_text().as_deref(), Some("alpha"));
    assert!(rt.core().popup_menu().is_some());

    // 2. Keep finger down and drag past TOUCH_SLOP onto row 1: enters SelectDrag, hides initial
    //    menu, and widens the selection across words and rows.
    let (x1, y1) = (r1[0] + 85.0, r1[1] + r1[3] * 0.5);
    rt.touch(1, TouchPhase::Moved, x1, y1, 0.65);
    rt.frame(0.0);
    assert!(rt.core().touch_in_select_drag());
    assert!(rt.core().popup_menu().is_none(), "initial Copy menu dismisses while hold-dragging");
    assert!(
        rt.core().touch_selection_snapshot().is_none(),
        "touch_selection_snapshot hides during hold-drag so native Android/iOS toolbars dismiss"
    );
    let widened = rt.selected_text().expect("widened hold-drag selection");
    assert!(
        widened.contains("alpha beta gamma") && widened.contains("delta"),
        "expected selection across rows, got {widened:?}"
    );

    // 3. Lift finger: exits SelectDrag, keeps widened selection, and re-queues Copy menu.
    rt.touch(1, TouchPhase::Ended, x1, y1, 0.7);
    rt.frame(0.0);
    assert!(!rt.core().touch_in_select_drag());
    assert_eq!(rt.selected_text().as_deref(), Some(widened.as_str()));
    assert!(
        rt.core().popup_menu().and_then(|m| m.find("copy")).is_some_and(|i| i.is_enabled()),
        "Copy menu re-opens on hold-drag release"
    );
    rt.core_mut().dismiss_front_text_menu();

    // 4. Grab Start handle and drag right across row 0 to narrow selection, then reopen Copy menu.
    let snap = rt.core().touch_selection_snapshot().expect("touch selection snapshot");
    assert_eq!(snap.kind, TouchSelectionKind::SelectableRange);
    assert!(rt.core_mut().touch_handle_grab(Handle::Start, snap.start.x, y0));
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.touch_handle_drag(&mut app, r0[0] + 55.0, y0));
    }
    rt.core_mut().touch_handle_release();
    rt.frame(0.0);
    let narrowed = rt.selected_text().expect("narrowed selection");
    assert!(narrowed.len() < widened.len(), "Start handle drag must narrow selection: {narrowed:?} vs {widened:?}");
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.open_selection_text_menu_at(&mut app, (x1, y1)));
    }
    rt.resolve_popup(Some("copy")).unwrap();
    rt.frame(0.0);
    assert_eq!(board.text().as_deref().map(String::as_str), Some(narrowed.as_str()));
}

#[test]
fn touch_hold_on_custom_secondary_press_does_not_enter_select_drag() {
    #[derive(Default)]
    struct S {
        custom: usize,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(300.0, 140.0)
            .child(
                text("selectable alpha beta")
                    .font(TextStyle::new(14.0, 400.0))
                    .key("txt")
                    .selectable(true),
            )
            .child(
                el().key("btn")
                    .size(200.0, 50.0)
                    .on_secondary_press(|s: &mut S, _, _| s.custom += 1),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // First select "selectable" via long press.
    let tr = rt.presented("txt").unwrap().0;
    rt.touch(1, TouchPhase::Started, tr[0] + 10.0, tr[1] + tr[3] * 0.5, 0.0);
    rt.frame(0.6);
    rt.touch(1, TouchPhase::Ended, tr[0] + 10.0, tr[1] + tr[3] * 0.5, 0.6);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("selectable"));
    rt.resolve_popup(None).unwrap();

    // Long-press on the custom secondary-press button and drag past slop: must stay Mode::Menu.
    let (bx, by) = rt.find("btn").unwrap();
    let t1 = rt.core().clock;
    rt.touch(2, TouchPhase::Started, bx, by, t1);
    rt.frame(0.6);
    assert_eq!(rt.state.custom, 1);
    assert!(rt.core().touch_in_menu());
    rt.touch(2, TouchPhase::Moved, bx + 40.0, by, t1 + 0.65);
    rt.frame(0.0);
    assert!(
        !rt.core().touch_in_select_drag(),
        "custom secondary-press hold must not enter SelectDrag"
    );
    rt.touch(2, TouchPhase::Ended, bx + 40.0, by, t1 + 0.7);
    rt.frame(0.0);
}

#[test]
fn touch_double_tap_selects_word_and_bumps_touch_selection_revision() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 100.0).child(
            text("hello world here")
                .font(TextStyle::new(14.0, 400.0))
                .key("t")
                .selectable(true),
        )
    }
    let mut rt = Runtime::new((), view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let r = rt.presented("t").unwrap().0;
    let (x, y) = (r[0] + 10.0, r[1] + r[3] * 0.5);
    let rev0 = rt.core().edit.touch_selection_rev;

    // First tap: no range selected yet.
    rt.touch(1, TouchPhase::Started, x, y, 0.0);
    rt.frame(0.02);
    rt.touch(1, TouchPhase::Ended, x, y, 0.05);
    rt.frame(0.02);
    assert_eq!(rt.selected_text(), None);

    // Second tap within double-click interval: selects word and bumps touch_selection_rev.
    rt.touch(2, TouchPhase::Started, x, y, 0.12);
    rt.frame(0.02);
    rt.touch(2, TouchPhase::Ended, x, y, 0.15);
    rt.frame(0.02);
    assert_eq!(rt.selected_text().as_deref(), Some("hello"));
    let snap = rt.core().touch_selection_snapshot().expect("double-tap range snapshot");
    assert_eq!(snap.kind, TouchSelectionKind::SelectableRange);
    assert!(snap.revision > rev0, "touch double-tap must bump touch_selection_rev");
}

fn field_byte_pt<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize) -> (f32, f32) {
    let c = rt.core();
    let i = c.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap();
    let n = c.tree.node(i);
    let (spec, flow, s) = (n.text().unwrap(), n.text_layout().unwrap().view(), c.env.scale);
    let [ox, oy] = crate::runtime::text_origin(c.node_inset(n), spec, flow, c.drawn_box(i), s, 1.0);
    let bb = flow.caret(byte, crate::text::Affinity::Downstream, 1.5 * s);
    (ox + bb.x0 / s + 1.0, oy + ((bb.y0 + bb.y1) * 0.5) / s)
}

fn touch_hold_at<S: 'static>(rt: &mut Runtime<S>, id: u64, x: f32, y: f32) {
    let t0 = rt.core().clock;
    rt.touch(id, TouchPhase::Started, x, y, t0);
    rt.frame(0.6);
    rt.touch(id, TouchPhase::Ended, x, y, t0 + 0.6);
    rt.frame(0.0);
}

#[test]
fn touch_hold_in_text_input_selects_word_and_preserves_mouse_right_click_policy() {
    struct S { edit: TextEdit, sel_changes: usize }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(340.0, 80.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("field").single_line().size(320.0, 32.0)
                .on_edit(|s: &mut S| &mut s.edit).on_input_selection(|s: &mut S, _| s.sel_changes += 1),
        )
    }
    let board = crate::clipboard::memory();
    let mut rt = Runtime::new(S { edit: TextEdit::new("hello world again"), sel_changes: 0 }, view, (340.0, 80.0), Env::new(true, 1.0));
    rt.use_clipboard(&board);
    assert!(!rt.core().host.text_menus);
    rt.set_touch_controls(false);
    rt.frame(0.0);

    let ((hx, hy), (ax, ay), frect) = (field_byte_pt(&rt, "field", 1), field_byte_pt(&rt, "field", 13), rt.presented("field").unwrap().0);
    let (bx, by) = (frect[0] + 290.0, frect[1] + frect[3] * 0.5);

    // 1. Desktop mouse right-click on unfocused field stays collapsed caret.
    rt.secondary_down(hx, hy);
    rt.secondary_up(hx, hy);
    rt.frame(0.0);
    let m = rt.core().popup_menu().expect("mouse field menu");
    assert!(rt.state.edit.focused && rt.state.edit.range().0 == rt.state.edit.range().1);
    assert!(!m.find("cut").unwrap().is_enabled() && !m.find("copy").unwrap().is_enabled() && m.find("paste").unwrap().is_enabled());
    rt.resolve_popup(None).unwrap();

    // 2. Unfocused touch hold (touch_controls=false): selects word, bumps rev, fires on_input_selection, copies "hello".
    rt.update(|s, tx| { tx.blur(); s.edit.set_caret(0); });
    rt.frame(0.0);
    let (rev0, sc0) = (rt.core().edit.touch_selection_rev, rt.state.sel_changes);
    touch_hold_at(&mut rt, 1, hx, hy);
    let snap = rt.core().touch_selection_snapshot().expect("field range snapshot");
    let menu = rt.core().popup_menu().expect("touch hold popup");
    assert!(rt.state.edit.focused && rt.state.edit.range() == (0, 5) && rt.state.sel_changes > sc0);
    assert!(snap.kind == TouchSelectionKind::FieldRange && snap.revision > rev0);
    assert!(menu.find("cut").unwrap().is_enabled() && menu.find("copy").unwrap().is_enabled());
    rt.resolve_popup(Some("copy")).unwrap();
    rt.frame(0.0);
    assert_eq!(board.text().as_deref().map(String::as_str), Some("hello"));

    // 3. Pre-focused (touch_controls=true): touch hold selects word; mouse right-click collapses caret.
    rt.set_touch_controls(true);
    rt.update(|s, _| s.edit.set_caret(0));
    rt.frame(0.0);
    touch_hold_at(&mut rt, 2, ax, ay);
    assert_eq!(rt.state.edit.range(), (12, 17));
    rt.resolve_popup(None).unwrap();
    rt.secondary_down(hx, hy);
    rt.secondary_up(hx, hy);
    rt.frame(0.0);
    assert_eq!(rt.state.edit.range().0, rt.state.edit.range().1);
    rt.resolve_popup(None).unwrap();

    // 4. Blank-space hold places collapsed caret (Paste enabled, Cut/Copy disabled).
    touch_hold_at(&mut rt, 3, bx, by);
    let blank = rt.core().popup_menu().expect("blank-space menu");
    assert!(rt.state.edit.range() == (17, 17) && !blank.find("cut").unwrap().is_enabled() && !blank.find("copy").unwrap().is_enabled() && blank.find("paste").unwrap().is_enabled());
    rt.resolve_popup(None).unwrap();

    // 5. Multi-word selection (0, 11) preserved on inside hold, reselected on outside hold;
    //    blank trailing hold after selected final word (12, 17) collapses caret instead of preserving.
    rt.update(|s, _| s.edit.set_selection(0, 11));
    rt.frame(0.0);
    touch_hold_at(&mut rt, 4, hx, hy);
    assert_eq!(rt.state.edit.range(), (0, 11));
    rt.resolve_popup(None).unwrap();
    touch_hold_at(&mut rt, 5, ax, ay);
    assert_eq!(rt.state.edit.range(), (12, 17));
    rt.resolve_popup(None).unwrap();
    touch_hold_at(&mut rt, 6, bx, by);
    let trail = rt.core().popup_menu().expect("trailing blank menu");
    assert!(rt.state.edit.range() == (17, 17) && !trail.find("cut").unwrap().is_enabled() && !trail.find("copy").unwrap().is_enabled() && trail.find("paste").unwrap().is_enabled());
    rt.resolve_popup(None).unwrap();
}

#[test]
fn touch_hold_in_text_input_covers_in_window_menus_disabled_geometry_readonly_secure_spell_and_conceal() {
    #[derive(Default)]
    struct Fb { edit: TextEdit, field_reqs: Vec<FieldMenuRequest>, popup_reqs: Vec<PopupMenuRequest> }
    fn fb_init() -> Fb { Fb { edit: TextEdit::new("hello world"), ..Default::default() } }
    fn fb_view(s: &Fb, _: &mut Cx<Fb>) -> El {
        col().size(280.0, 60.0).child(text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("field").single_line().size(260.0, 32.0).on_edit(|s: &mut Fb| &mut s.edit))
    }

    // 1. App::in_window_popup_menus(true) with on_field_menu, then on_popup_menu only.
    let board = crate::clipboard::memory();
    let mut fbrt = App::new(AppSpec::new("touch-fm", (280.0, 60.0), fb_init, fb_view))
        .in_window_popup_menus(true).on_field_menu(|s: &mut Fb, req, _| s.field_reqs.push(req))
        .headless_runtime((280.0, 60.0), Env::new(true, 1.0));
    fbrt.use_clipboard(&board);
    fbrt.frame(0.0);
    let (fx, fy) = field_byte_pt(&fbrt, "field", 1);
    touch_hold_at(&mut fbrt, 1, fx, fy);
    assert!(fbrt.state.edit.range() == (0, 5) && fbrt.state.field_reqs.len() == 1 && fbrt.state.field_reqs[0].menu().find("copy").unwrap().is_enabled());
    fbrt.update(|_, tx| tx.resolve_field_menu(Some("copy")));
    fbrt.frame(0.0);
    assert_eq!(board.text().as_deref().map(String::as_str), Some("hello"));

    let mut pmrt = App::new(AppSpec::new("touch-pm", (280.0, 60.0), fb_init, fb_view))
        .in_window_popup_menus(true).on_popup_menu(|s: &mut Fb, req, _| s.popup_reqs.push(req))
        .headless_runtime((280.0, 60.0), Env::new(true, 1.0));
    pmrt.frame(0.0);
    let (px, py) = field_byte_pt(&pmrt, "field", 1);
    touch_hold_at(&mut pmrt, 1, px, py);
    assert!(pmrt.state.edit.range() == (0, 5) && pmrt.state.popup_reqs.len() == 1 && pmrt.state.popup_reqs[0].menu().find("copy").unwrap().is_enabled());
    pmrt.update(|_, tx| tx.resolve_popup_menu(None));
    pmrt.frame(0.0);

    // 2. without_field_menu, text_geometry, read_only, secure, spellcheck trailing space, and conceal.
    let _spell_guard = crate::spell::with_test_misspelled(|s| s.find("wrnog").map(|p| vec![(p, p + 5)]).unwrap_or_default());
    struct Modes { quiet: TextEdit, geom: TextEdit, ro: TextEdit, secret: TextEdit, sp: TextEdit, concealed: TextEdit }
    fn modes_view(s: &Modes, _: &mut Cx<Modes>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        let lines = vec![crate::TextGeometryLine { range: 0..10, rect: [0.0, 0.0, 100.0, 20.0], carets: (0..=10).map(|k| k as f32 * 10.0).collect() }];
        col().size(280.0, 220.0)
            .child(text_input(&s.quiet, st).key("quiet").single_line().without_field_menu().on_edit(|s: &mut Modes| &mut s.quiet).size(240.0, 28.0))
            .child(text_input(&s.geom, st).key("geom").single_line().text_geometry(lines).on_edit(|s: &mut Modes| &mut s.geom).size(240.0, 28.0))
            .child(text_input(&s.ro, st).key("ro").single_line().read_only(true).on_edit(|s: &mut Modes| &mut s.ro).size(240.0, 28.0))
            .child(text_input(&s.secret, st).key("secret").single_line().secure().on_edit(|s: &mut Modes| &mut s.secret).size(240.0, 28.0))
            .child(text_input(&s.sp, st).key("sp").single_line().spellcheck(true).on_edit(|s: &mut Modes| &mut s.sp).size(240.0, 28.0))
            .child(text_input(&s.concealed, st).key("concealed").single_line().conceal([0..2, 4..6]).on_edit(|s: &mut Modes| &mut s.concealed).size(240.0, 28.0))
    }
    let mut rt = Runtime::new(
        Modes {
            quiet: TextEdit::new("hello world"), geom: TextEdit::new("alpha beta"), ro: TextEdit::new("readonly word"),
            secret: TextEdit::new("hunter two"), sp: TextEdit::new("hello wrnog"), concealed: TextEdit::new("**hi** tail"),
        },
        modes_view, (280.0, 220.0), Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // without_field_menu: word select bumps rev; unfocused focus-gain with existing selection ALSO bumps rev.
    let (qrev, (qx, qy)) = (rt.core().edit.touch_selection_rev, field_byte_pt(&rt, "quiet", 1));
    touch_hold_at(&mut rt, 1, qx, qy);
    assert!(rt.state.quiet.range() == (0, 5) && rt.core().popup_menu().is_none() && rt.core().edit.touch_selection_rev > qrev);
    rt.update(|_, tx| tx.blur());
    rt.frame(0.0);
    let qrev2 = rt.core().edit.touch_selection_rev;
    assert!(rt.core().touch_selection_snapshot().is_none());
    touch_hold_at(&mut rt, 2, qx, qy);
    let qsnap = rt.core().touch_selection_snapshot().expect("refocused quiet range snapshot");
    assert!(rt.state.quiet.focused && rt.state.quiet.range() == (0, 5) && rt.core().popup_menu().is_none());
    assert!(qsnap.kind == TouchSelectionKind::FieldRange && qsnap.revision > qrev2);

    // text_geometry: final word select + trailing blank collapses instead of preserving.
    let grect = rt.presented("geom").unwrap().0;
    touch_hold_at(&mut rt, 3, grect[0] + 75.0, grect[1] + 10.0);
    assert_eq!(rt.state.geom.range(), (6, 10));
    rt.resolve_popup(None).unwrap();
    touch_hold_at(&mut rt, 4, grect[0] + 160.0, grect[1] + 10.0);
    assert_eq!(rt.state.geom.range(), (10, 10));
    rt.resolve_popup(None).unwrap();

    // read_only: selects word, enables Copy, disables Cut/Paste, editable=false snapshot.
    let (rx, ry) = field_byte_pt(&rt, "ro", 2);
    touch_hold_at(&mut rt, 5, rx, ry);
    let (rm, ro_snap) = (rt.core().popup_menu().expect("read-only menu"), rt.core().touch_selection_snapshot().expect("read-only range snapshot"));
    assert!(rt.state.ro.range() == (0, 8) && rm.find("copy").unwrap().is_enabled() && !rm.find("cut").unwrap().is_enabled() && !rm.find("paste").unwrap().is_enabled());
    assert!(ro_snap.kind == TouchSelectionKind::FieldRange && !ro_snap.editable && ro_snap.can_copy);
    rt.resolve_popup(None).unwrap();

    // secure: never exposes word boundaries.
    let srect = rt.presented("secret").unwrap().0;
    touch_hold_at(&mut rt, 6, srect[0] + 12.0, srect[1] + srect[3] * 0.5);
    let sm = rt.core().popup_menu().expect("secure menu");
    assert!(rt.state.secret.range().0 == rt.state.secret.range().1 && !sm.find("cut").unwrap().is_enabled() && !sm.find("copy").unwrap().is_enabled() && sm.find("paste").unwrap().is_enabled());
    rt.resolve_popup(None).unwrap();

    // spellcheck: trailing blank hold past misspelled "wrnog" collapses caret; direct hold selects it.
    let sprect = rt.presented("sp").unwrap().0;
    touch_hold_at(&mut rt, 7, sprect[0] + 220.0, sprect[1] + sprect[3] * 0.5);
    let sp_blank = rt.core().popup_menu().expect("spell trailing blank menu");
    assert!(rt.state.sp.range() == (11, 11) && sp_blank.find("learn-spelling").is_none() && sp_blank.find("paste").unwrap().is_enabled());
    rt.resolve_popup(None).unwrap();
    let (spx, spy) = field_byte_pt(&rt, "sp", 7);
    touch_hold_at(&mut rt, 8, spx, spy);
    assert!(rt.state.sp.range() == (6, 11) && rt.core().popup_menu().unwrap().find("learn-spelling").is_some());
    rt.resolve_popup(None).unwrap();

    // conceal: EditOverrideGuard maps display hit to model word "tail" (7..11).
    let (cx, cy) = field_byte_pt(&rt, "concealed", 4);
    touch_hold_at(&mut rt, 9, cx, cy);
    assert_eq!(rt.state.concealed.range(), (7, 11));
    rt.resolve_popup(None).unwrap();
}
