use super::*;
use rune::{Env, Runtime};

#[test]
fn a_rich_paste_shows_its_forms_and_the_field_keeps_the_text() {
    let board = clipboard::memory();
    assert_eq!(board.revision(), 0);
    let mut rt = Runtime::new(State::default(), view, (560.0, 620.0), Env::new(true, 2.0));
    rt.use_clipboard(&board);
    rt.frame(0.0);
    assert!(rt.find("revision").is_some());
    assert!(rt.accessibility_json().to_string().contains("Rich text editor"));
    rt.update(|s, _| s.field.focused = true);
    rt.frame(0.0);
    board.set_content(ClipboardContent::new("Hi").with_html("<b>Hi</b><img src=x onerror=alert(1)>"));
    assert_eq!(board.revision(), 1);
    rt.update(|_, tx| tx.request_paste());
    rt.frame(0.0);
    assert_eq!(rt.state.field.text, "Hi");
    let (how, content) = rt.state.last.clone().unwrap();
    assert_eq!((how, content.html()), ("Pasted", Some(r#"<b>Hi</b><img src="x">"#)));

    let (x, y) = rt.find("copy").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(board.content(), Some(sample()));
    assert_eq!(board.revision(), 2);

    let (x, y) = rt.find("check-revision").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.revision, clipboard::revision());
    assert_eq!(revision_status(Some(7)), "Clipboard revision: 7");
    assert_eq!(revision_status(None), "Clipboard revision: unavailable");

    // Selecting text and pressing a colour swatch applies Mark::Color and updates to_html().
    rt.update(|s, _| s.field.set_selection(0, 2));
    rt.frame(0.0);
    let (rx, ry) = rt.find("color-red").unwrap();
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(0.0);
    assert_eq!(rt.state.field.active_color(), Some("#e05252"));
    assert!(rt.state.field.to_html().contains("<span style=\"#e05252\">") || rt.state.field.to_html().contains("<span style=\"color:#e05252\">"));
}

#[test]
fn floating_selection_bar_and_byte_offset_hit_test() {
    let mut rt = Runtime::new(State::default(), view, (560.0, 620.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert!(rt.find("selection-bar").is_none(), "hidden without a selection");

    // Select text in the field: the floating bar mounts over the selection's line boxes.
    rt.update(|s, tx| {
        s.field = TextEdit::new("Rune copies bold, italic and coloured text.").rich();
        s.field.focused = true;
        s.field.set_selection(12, 24);
        tx.instant();
    });
    rt.frame(0.0);
    assert!(rt.find("selection-bar").is_some(), "floating bar appears for selection");

    // Pressing Bold in the floating bar keeps focus and applies Bold to the selection.
    let (bx, by) = rt.find("float-bold").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.field.focused);
    assert!(rt.state.field.to_html().contains("<strong>bold, italic</strong>"), "{}", rt.state.field.to_html());

    // Right-clicking the field resolves the UTF-8 byte offset via Tx::text_offset_at.
    let (fx, fy) = rt.find("field").unwrap();
    rt.secondary_down(fx, fy);
    rt.secondary_up(fx, fy);
    rt.frame(0.0);
    let (target, offset) = rt.state.hit.expect("field secondary click should hit-test offset");
    assert_eq!(target, "field");
    assert!(rt.state.field.text.is_char_boundary(offset));

    // Clicking the read-only sample text resolves its UTF-8 byte offset too.
    let (sx, sy) = rt.find("sample").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.0);
    let (target, offset) = rt.state.hit.expect("sample click should hit-test offset");
    assert_eq!(target, "sample");
    assert!(SAMPLE_TEXT.is_char_boundary(offset));
}

#[test]
fn decorations_scene_renders_pill_logos_rings_and_markdown_line_fills() {
    let mut s = State::default();
    s.decorations_scene();
    let mut rt = Runtime::new(s, view, (560.0, 620.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.find("markdown-field").is_some());
    assert!(rt.find("static-pills").is_some());
    assert!(rt.find("filter-chips").is_some());
    assert!(rt.find("overline-sample").is_some());
    let fills = markdown_line_fills(&rt.state.notes.text, Color::WHITE, Color::WHITE);
    assert_eq!(fills.len(), 2, "markdown sample produces one code block fill and one quote bar");
}

#[test]
fn pill_copy_scene_exports_url_payload_and_round_trips_own_pills() {
    let board = clipboard::memory();
    let mut s = State::default();
    s.pill_copy_scene();
    let mut rt = Runtime::new(s, view, (560.0, 620.0), Env::new(true, 1.0));
    rt.use_clipboard(&board);
    rt.frame(0.0);
    assert!(rt.find("copy-status").is_some());

    rt.key(rune::KeyEvent {
        key: rune::Key::Command('c'),
        mods: rune::Mods { cmd: true, ..rune::Mods::default() },
    });
    rt.frame(0.0);

    let expected_plain = "Open https://mail.google.com or https://github.com now.";
    let copied = board.content().unwrap();
    assert_eq!(copied.text(), expected_plain);
    assert!(copied.html().is_some_and(|h| h.contains(r#"<span data-pill="app:gmail">@Gmail</span>"#)));
    assert_eq!(rt.state.last_copy, Some((false, expected_plain.to_owned())));

    // Paste back into the field: has_own_pills() is true and both mention pills round-trip.
    rt.update(|s, _| {
        s.field.clear();
        s.field.focused = true;
    });
    rt.frame(0.0);
    rt.update(|_, tx| tx.request_paste());
    rt.frame(0.0);
    let (_, pasted) = rt.state.last.as_ref().unwrap();
    assert!(pasted.has_own_pills());
    assert_eq!(
        rt.state.field.pills().map(|(_, id)| id).collect::<Vec<_>>(),
        ["app:gmail", "app:github"]
    );
}

#[test]
fn pill_press_inspects_mention_and_input_selection_updates_readout() {
    let mut s = State::default();
    s.decorations_scene();
    s.field.set_caret(0);
    let mut rt = Runtime::new(s, view, (560.0, 680.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.find("pill-status").is_some());
    assert!(rt.find("selection-status").is_some());

    // Focus field and arrow right: on_input_selection updates readout in the same frame.
    rt.update(|s, _| s.field.focused = true);
    rt.frame(1.0 / 60.0);
    rt.key(rune::KeyEvent::from(rune::Key::Right));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selection_readout, (1, 1));
    assert_eq!(rt.state.selection_events, 1);

    // Scan across the first line of the field to locate the @Gmail pill (Cursor::Pointer).
    let fr = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).unwrap().rect;
    let py = fr[1] + 16.0;
    let mut pill_pt = None;
    for step in 0..80 {
        let px = fr[0] + 8.0 + step as f32 * 4.0;
        rt.pointer_move(px, py);
        if rt.cursor() == rune::Cursor::Pointer {
            pill_pt = Some((px, py));
            break;
        }
    }
    let (px, py) = pill_pt.expect("expected Cursor::Pointer over @Gmail pill");
    let sel_before = (rt.state.field.anchor, rt.state.field.focus);
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.inspected_pill.as_ref().map(|(id, _)| id.as_str()), Some("app:gmail"));
    assert_eq!((rt.state.field.anchor, rt.state.field.focus), sel_before, "consuming pill press keeps caret still");
}

#[test]
fn ime_option_as_alt_scene_selects_option_keys_and_mounts_caret() {
    let mut s = State::default();
    s.ime_option_as_alt_scene();
    let mut rt = Runtime::new(s, view, (560.0, 680.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.find("custom-ime-caret").is_some());
    assert!(rt.ime_area.is_some());
    assert_eq!(rt.state.option_as_alt, OptionAsAlt::Left);

    let tree = rt.accessibility_json().to_string();
    assert!(tree.contains("macOS Option-as-Alt"));
    assert!(tree.contains("Option as Alt: Left"));

    for (key, expected) in [
        ("opt-right", OptionAsAlt::Right),
        ("opt-both", OptionAsAlt::Both),
        ("opt-none", OptionAsAlt::None),
        ("opt-left", OptionAsAlt::Left),
    ] {
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.option_as_alt, expected);
        assert!(rt.state.custom_caret);
    }
}
