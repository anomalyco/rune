#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;


#[test]
fn secure_input_masks_layout_inspector_and_unicode_pointer_indices() {
    fn view(s: &crate::TextEdit, _: &mut Cx<crate::TextEdit>) -> El {
        crate::text_input(s, crate::TextStyle::new(16.0, 400.0)).single_line().secure()
            .key("secret").size(200.0, 40.0).on_edit(|s: &mut crate::TextEdit| s)
    }
    let mut edit = crate::TextEdit::new("hé🙂");
    edit.focused = true;
    let mut rt = Runtime::new(edit, view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.state.is_secure() && rt.has_secure_focus());
    assert!(rt.ime_area.is_none());
    assert!(rt.elements().iter().all(|e| e.text.is_none()));
    let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("secret")).unwrap();
    assert_eq!(n.text().unwrap().content, "•••");
    let path = n.path.clone();
    let layout = rt.focused_layout().and_then(|l| l.single().cloned()).unwrap();
    let caret = Cursor::from_byte_index(&layout, 6, Affinity::Downstream).geometry(&layout, 1.0);
    rt.frame.queue.push(Action::Focus(path.to_string(), caret.x0 + 0.1, (caret.y0 + caret.y1) * 0.5));
    rt.frame(0.0);
    assert_eq!(rt.state.focus, 3);
    rt.paste("界"); rt.frame(0.0);
    assert_eq!(rt.state.text, "hé界🙂");
    rt.key(KeyEvent { key: crate::Key::Command('a'), mods: Default::default() }); rt.frame(0.0);
    rt.key(KeyEvent { key: crate::Key::Command('c'), mods: Default::default() }); rt.frame(0.0);
    assert!(rt.copy_request.is_none());
    rt.ime(Ime::Commit("ignored".into())); rt.frame(0.0);
    assert_eq!(rt.state.text, "hé界🙂");
    assert!(rt.events.iter().all(|e| !e.contains("hé")));
}

/// The app clears its password as the card leaves; the exiting copy of the field must
/// hold no plaintext from that frame on, yet paint the same dots and no placeholder.
#[test]
fn an_exiting_secure_field_paints_dots_without_its_secret() {
    use crate::{text_input, TextEdit, TextStyle};
    struct Card { pw: TextEdit, open: bool }
    fn view(s: &Card, _: &mut Cx<Card>) -> El {
        let mut root = col().key("root").size(200.0, 100.0);
        if s.open {
            root = root.child(text_input(&s.pw, TextStyle::new(14.0, 400.0)).single_line()
                .placeholder("Enter your password", Color::WHITE).key("pw").size(200.0, 40.0)
                .transition(Transition::blur_replace()).on_edit(|s: &mut Card| &mut s.pw));
        }
        root
    }
    let mut rt = Runtime::new(Card { pw: TextEdit::new("hunter2").secure(), open: true }, view, (200.0, 100.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let painted = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).count();
    rt.update(|s, _| { s.pw.clear(); s.open = false; });
    assert!(rt.frame(1.0 / 60.0));
    let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("pw")).expect("exiting field stays drawn");
    assert!(rt.is_exiting(n.id));
    let edit = &n.input.as_ref().unwrap().edit;
    assert_eq!(edit.text, "•".repeat(7), "only the mask remains");
    assert!(!edit.has_history() && !edit.focused);
    assert_eq!(n.text().unwrap().content, "•".repeat(7));
    // Exit blur adds balanced layer markers; compare the actual dots, not scope records.
    assert_eq!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).count(), painted, "the same dots, no placeholder");
    assert!(!format!("{:?}", rt.elements()).contains("hunter2"));

    // A revealed secure field must also conceal to bullets on the very first exit frame,
    // leaving no plaintext in `input.edit`, `text.content`, `text_layout`, or `Debug`.
    let mut rt = Runtime::new(
        Card { pw: TextEdit::new("hunter2").secure().revealed(true), open: true },
        view,
        (200.0, 100.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let n_open = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("pw")).unwrap();
    assert_eq!(n_open.text().unwrap().content, "hunter2");
    assert!(!format!("{:?}", n_open.input).contains("hunter2"));
    assert!(!format!("{:?}", n_open.text()).contains("hunter2"));
    rt.update(|s, _| { s.pw.clear(); s.open = false; });
    assert!(rt.frame(1.0 / 60.0));
    let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("pw")).expect("exiting field stays drawn");
    assert!(rt.is_exiting(n.id));
    let edit = &n.input.as_ref().unwrap().edit;
    assert!(!edit.is_revealed(), "conceal resets revealed on exit");
    assert_eq!(edit.text, "•".repeat(7), "only the mask remains");
    assert_eq!(n.text().unwrap().content, "•".repeat(7));
    assert_eq!(rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).count(), painted, "exiting revealed field paints bullets");
    assert!(!format!("{:?}", rt.elements()).contains("hunter2"));
    assert!(!format!("{:?}", n.input).contains("hunter2"));
    assert!(!format!("{:?}", n.text()).contains("hunter2"));
}

#[test]
fn secure_revealed_display_does_not_survive_in_layout_or_raster_caches() {
    use crate::{text_input, TextEdit, TextStyle};
    fn view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().key("cache").cache().size(240.0, 100.0).child(
            text_input(s, TextStyle::new(16.0, 400.0)).key("secret")
                .single_line().size(220.0, 40.0).selectable(true)
                .text_case(crate::TextCase::Uppercase)
                .on_edit(|s: &mut TextEdit| s),
        )
    }
    let mut rt = Runtime::new(TextEdit::new("sensitive fixture").secure().revealed(true), view,
        (240.0, 100.0), Env::new(true, 1.0));
    let cached = rt.text.cached_layout_count();
    rt.frame(0.0);
    let i = rt.tree.find_slot(|n| n.key.as_deref() == Some("secret")).unwrap();
    let n = rt.tree.node(i);
    assert!(!rt.is_selectable(i), "selectable cannot opt secure input into text selection");
    assert_eq!(n.text().unwrap().content, "sensitive fixture");
    assert!(n.text().unwrap().cold.source.is_none(), "case conversion is ignored on inputs");
    assert_eq!(Rc::strong_count(n.text_layout().and_then(crate::text::TextLayout::single).unwrap()), 1, "only the node owns the shaped run");
    assert_eq!(rt.text.cached_layout_count(), cached, "measurement and paint leave no cached run");
    assert!(rt.paint.node_caches.or_init().is_empty(), "an unfocused secret also disables ancestor raster caches");
    assert!(rt.text.atlas.resident_caches.is_empty());
    let path = n.path.clone();
    assert!(!rt.selection_menu(&path, 10.0, 10.0), "no context-menu copy");
    rt.set_focus(Some(path.to_string()), true);
    rt.frame(0.0);
    let layout = rt.focused_layout().and_then(|l| l.single().cloned()).unwrap();
    assert_eq!(Rc::strong_count(&layout), 1, "input hit testing also bypasses the layout cache");
    drop(layout);
    let mut tx = Tx::default();
    // Application key-up hooks may observe their own events, but Rune must not keep
    // typed secrets in the dev/event log when such a hook handles the release.
    let root = rt.tree.find_slot(|n| n.key.as_deref() == Some("cache")).unwrap();
    rt.tree.node_mut(root).cold_mut().focus.key_up = Some(Rc::new(|_, _, _| true));
    rt.events.clear();
    assert!(rt.route_key_up(&KeyEvent { key: crate::Key::Text("private fixture".into()), mods: Default::default() }, &mut tx));
    assert!(rt.events.iter().any(|e| e == "key-up [redacted]"));
    assert!(!format!("{:?}", rt.events).contains("private fixture"));
    rt.update(|s, _| s.set_revealed(false));
    rt.frame(0.0);
    assert_eq!(rt.text.cached_layout_count(), cached);
    rt.update(|s, _| s.clear());
    rt.frame(0.0);
    let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("secret")).unwrap();
    assert!(rt.state.text.is_empty() && n.input.as_ref().unwrap().edit.text.is_empty());
    assert!(n.text().unwrap().content.is_empty(), "clearing without exit wipes the display");
    assert_eq!(rt.text.cached_layout_count(), cached);
}

#[test]
fn revealed_secure_input_matches_plain_layout_and_keeps_protections() {
    use crate::{text_input, TextEdit, TextStyle};
    struct Form {
        plain: TextEdit,
        secret: TextEdit,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let style = TextStyle::new(16.0, 400.0);
        col().size(240.0, 100.0)
            .child(text_input(&s.plain, style).single_line().key("plain").size(200.0, 40.0).on_edit(|s: &mut Form| &mut s.plain))
            .child(text_input(&s.secret, style).single_line().key("secret").size(200.0, 40.0).on_edit(|s: &mut Form| &mut s.secret))
    }
    let mut plain = TextEdit::new("hé🙂 world");
    plain.set_selection(1, 7);
    let mut secret = TextEdit::new("hé🙂 world").secure().revealed(true);
    secret.set_selection(1, 7);
    secret.focused = true;
    let mut rt = Runtime::new(Form { plain, secret }, view, (240.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    assert!(rt.state.secret.is_secure() && rt.state.secret.is_revealed());
    assert!(rt.has_secure_focus());
    assert!(rt.ime_area.is_none());
    let els = rt.elements();
    let plain_el = els.iter().find(|e| e.key.as_deref() == Some("plain")).unwrap();
    let secret_el = els.iter().find(|e| e.key.as_deref() == Some("secret")).unwrap();
    assert_eq!(plain_el.text.as_deref(), Some("hé🙂 world"));
    assert!(secret_el.text.is_none(), "accessibility text remains None when revealed");

    let np = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("plain")).unwrap();
    let ns = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("secret")).unwrap();
    assert_eq!(ns.text().unwrap().content, "hé🙂 world");
    assert!(!format!("{:?}", ns.input).contains("hé🙂"));
    assert!(!format!("{:?}", ns.text()).contains("hé🙂"));
    let lp = np.text_layout().and_then(crate::text::TextLayout::single).unwrap().clone();
    let ls = ns.text_layout().and_then(crate::text::TextLayout::single).unwrap().clone();
    assert_eq!(lp.full_width(), ls.full_width(), "revealed layout width matches plain text");
    let secret_caret = secret_el.caret.expect("focused revealed field has caret");
    let secret_sel: Vec<[f32; 4]> = rt.instances.iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.rect[1] >= secret_el.rect[1] && i.rect[1] < secret_el.rect[1] + secret_el.rect[3])
        .map(|i| [i.rect[0] - secret_el.rect[0], i.rect[1] - secret_el.rect[1], i.rect[2], i.rect[3]])
        .collect();
    assert!(!secret_sel.is_empty());

    // Focus the plain field with the same selection and verify caret and selection rects match.
    rt.update(|s, _| { s.secret.focused = false; s.plain.focused = true; });
    rt.frame(0.0);
    let plain_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("plain")).unwrap();
    let plain_caret = plain_el.caret.expect("focused plain field has caret");
    assert_eq!([plain_caret[0] - plain_el.rect[0], plain_caret[1] - plain_el.rect[1], plain_caret[2], plain_caret[3]],
        [secret_caret[0] - secret_el.rect[0], secret_caret[1] - secret_el.rect[1], secret_caret[2], secret_caret[3]]);
    let plain_sel: Vec<[f32; 4]> = rt.instances.iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.rect[1] >= plain_el.rect[1] && i.rect[1] < plain_el.rect[1] + plain_el.rect[3])
        .map(|i| [i.rect[0] - plain_el.rect[0], i.rect[1] - plain_el.rect[1], i.rect[2], i.rect[3]])
        .collect();
    assert_eq!(plain_sel, secret_sel);

    // Refocus secret field: copy, cut, undo and IME must do nothing, and toggling revealed re-measures.
    rt.update(|s, _| { s.plain.focused = false; s.secret.focused = true; });
    rt.frame(0.0);
    for ch in ['c', 'x'] {
        rt.key(KeyEvent { key: crate::Key::Command(ch), mods: crate::Mods { cmd: true, ..Default::default() } });
        rt.frame(0.0);
        assert!(rt.copy_request.is_none(), "⌘{} on revealed field must never write to clipboard", ch.to_uppercase());
        assert_eq!(rt.state.secret.text, "hé🙂 world");
    }
    rt.ime(Ime::Preedit("comp".into(), Some((0, 4)), Vec::new()));
    rt.ime(Ime::Commit("commit".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.secret.text, "hé🙂 world");
    rt.key(KeyEvent { key: crate::Key::Text("X".into()), mods: Default::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.secret.text, "hX world");
    rt.key(KeyEvent { key: crate::Key::Command('z'), mods: crate::Mods { cmd: true, ..Default::default() } });
    rt.frame(0.0);
    assert_eq!(rt.state.secret.text, "hX world", "no undo on revealed field");

    let revealed_w = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("secret")).unwrap().text_layout().and_then(crate::text::TextLayout::single).unwrap().full_width();
    rt.update(|s, _| { s.secret.set_selection(1, 4); s.secret.set_revealed(false); });
    rt.frame(0.0);
    assert_eq!(rt.state.secret.range(), (1, 4), "toggling revealed keeps selection");
    let ns = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("secret")).unwrap();
    assert_eq!(ns.text().unwrap().content, "••••••••");
    let hidden_w = ns.text_layout().and_then(crate::text::TextLayout::single).unwrap().full_width();
    assert_ne!(revealed_w, hidden_w, "toggling revealed re-layouts the text");
}

#[test]
fn multiline_secure_input_hides_length_and_lines_wraps_anywhere_and_conceals_on_exit() {
    use crate::{text_input, TextEdit, TextStyle};
    struct State {
        secret: TextEdit,
        open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(240.0, 200.0);
        if s.open {
            root = root.child(
                text_input(&s.secret, TextStyle::new(14.0, 400.0))
                    .secure()
                    .key("secret")
                    .w(180.0)
                    .on_edit(|s: &mut State| &mut s.secret),
            );
        }
        root
    }

    let short_secret = "short-key!";
    let long_secret = (0..50)
        .map(|i| format!("FAKEPEMLINE{i:02}AAAAB3NzaC1yc2EAAAADAQABAAABAQDfakebase64payloadblock0123456789ABCDEFGH=="))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(long_secret.len() >= 4096);

    let mut short_edit = TextEdit::new(short_secret);
    short_edit.focused = true;
    let mut rt_short = Runtime::new(State { secret: short_edit, open: true }, view, (240.0, 200.0), Env::new(true, 1.0));
    rt_short.frame(0.0);

    let mut long_edit = TextEdit::new(long_secret.clone());
    long_edit.focused = true;
    let mut rt_long = Runtime::new(State { secret: long_edit, open: true }, view, (240.0, 200.0), Env::new(true, 1.0));
    rt_long.frame(0.0);

    let el_short = rt_short.elements().into_iter().find(|e| e.key.as_deref() == Some("secret")).unwrap();
    let el_long = rt_long.elements().into_iter().find(|e| e.key.as_deref() == Some("secret")).unwrap();
    assert!(el_short.text.is_none() && el_long.text.is_none());
    assert_eq!(el_short.rect, el_long.rect, "hidden multi-line rect must not leak content length or line count");
    assert_eq!(el_short.caret, el_long.caret, "hidden multi-line caret rect must be identical");

    let n_short = rt_short.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("secret")).unwrap();
    let n_long = rt_long.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("secret")).unwrap();
    assert_eq!(n_short.text().unwrap().content, crate::edit::MULTILINE_SECURE_MASK);
    assert_eq!(n_long.text().unwrap().content, crate::edit::MULTILINE_SECURE_MASK);
    let l_short = n_short.text_layout().and_then(crate::text::TextLayout::single).unwrap();
    let l_long = n_long.text_layout().and_then(crate::text::TextLayout::single).unwrap();
    assert_eq!(l_short.len(), 1);
    assert_eq!(l_long.len(), 1);
    assert_eq!(l_short.full_width(), l_long.full_width());
    let glyphs_short = rt_short.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).count();
    let glyphs_long = rt_long.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).count();
    assert_eq!(glyphs_short, 12);
    assert_eq!(glyphs_long, 12);

    // Clicking near the left edge of the hidden mask pins the caret to text.len(), never leaking an interior byte index.
    rt_long.pointer_down(el_long.rect[0] + 4.0, el_long.rect[1] + 4.0);
    rt_long.pointer_up(el_long.rect[0] + 4.0, el_long.rect[1] + 4.0);
    rt_long.frame(0.0);
    assert_eq!(rt_long.state.secret.focus, long_secret.len());

    // Revealing wraps unbroken lines at character boundaries within 180pt width.
    rt_long.update(|s, _| s.secret.set_revealed(true));
    rt_long.frame(0.0);
    let n_rev = rt_long.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("secret")).unwrap();
    let l_rev = n_rev.text_layout().and_then(crate::text::TextLayout::single).unwrap();
    assert!(l_rev.len() > 100, "50 long unbroken lines must wrap into >100 visual lines");
    assert!(l_rev.full_width() <= 180.5, "wrapped unbroken lines must fit within field width (got {})", l_rev.full_width());

    // Exiting while revealed conceals back to the fixed multi-line mask on the first exit frame.
    rt_long.update(|s, _| s.open = false);
    rt_long.frame(0.0);
    let exiting = rt_long.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("secret")).expect("exiting node present");
    let exit_edit = &exiting.input.as_ref().unwrap().edit;
    assert!(!exit_edit.is_revealed());
    assert_eq!(exit_edit.text, crate::edit::MULTILINE_SECURE_MASK);
    assert_eq!(exiting.text().unwrap().content, crate::edit::MULTILINE_SECURE_MASK);
    assert_eq!(exiting.text_layout().and_then(crate::text::TextLayout::single).unwrap().len(), 1);
    assert!(!format!("{:?}", exiting.input).contains("FAKEPEMLINE"));
    assert!(!format!("{:?}", exiting.text()).contains("FAKEPEMLINE"));
}

#[test]
fn secure_multiline_conceal_snaps_geometry_scroll_and_bypasses_caches() {
    fn view(s: &crate::TextEdit, _: &mut Cx<crate::TextEdit>) -> El {
        col().cache().w(120.0).child(crate::auto_grow(
            crate::text_input(s, crate::TextStyle::new(14.0, 400.0))
                .w_full().key("secret").on_edit(|s: &mut crate::TextEdit| s), 1, 3))
    }
    let mut edit = crate::TextEdit::new("fictional line\n".repeat(60)).secure().revealed(true);
    edit.focused = true;
    let mut rt = Runtime::new(edit, view, (180.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.text.cached_layout_count(), 0);
    assert!(rt.paint.node_caches.or_init().is_empty());
    let scroll_id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.scroll.is_some()).unwrap().id;
    assert!(rt.scroll.scrolls[&scroll_id].max > 100.0);
    rt.scroll.scrolls.get_mut(&scroll_id).unwrap().offset = 300.0;
    rt.update(|s, _| s.set_revealed(false)); // No tx.instant(): conceal must do this itself.
    rt.frame(0.0);
    let st = &rt.scroll.scrolls[&scroll_id];
    assert_eq!((st.offset, st.max), (0.0, 0.0));
    assert!(st.glide().is_none());
    let elements = rt.elements();
    for e in &elements {
        assert_eq!(e.rect[3], e.target[3], "concealed height must not spring: {}", e.path);
    }
    let secret = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("secret")).unwrap();
    assert_eq!(secret.text_layout().and_then(crate::text::TextLayout::single).unwrap().len(), 1);
    assert_eq!(Rc::strong_count(secret.text_layout().and_then(crate::text::TextLayout::single).unwrap()), 1);
    assert_eq!(rt.text.cached_layout_count(), 0);
    assert!(rt.ime_area.is_none());
    let info = elements.iter().find(|e| e.key.as_deref() == Some("secret")).unwrap();
    assert!(info.text.is_none() && info.selected.is_none());

    // Even a narrow hidden field keeps one mask line, including after wrap_anywhere.
    fn narrow(s: &crate::TextEdit, _: &mut Cx<crate::TextEdit>) -> El {
        crate::text_input(s, crate::TextStyle::new(14.0, 400.0)).wrap_anywhere().w(12.0)
    }
    let mut narrow = Runtime::new(rt.state.clone(), narrow, (50.0, 100.0), Env::new(true, 1.0));
    narrow.frame(0.0);
    assert_eq!(narrow.tree.node(0).text_layout().and_then(crate::text::TextLayout::single).unwrap().len(), 1);
}

#[test]
fn wrap_anywhere_wraps_unbroken_tokens_keeps_word_breaks_and_lowers_min_content_width() {
    use crate::{rich, row, text, Span};
    const LONG_BASE64: &str = "AAAAB3NzaC1yc2EAAAADAQABAAABAQDfakebase64publickeymaterialwithoutspaces0123456789ABCDEF==";
    const WORDS: &str = "alpha beta gamma delta epsilon zeta eta theta";

    let mut explicit = text("token");
    explicit.style.set_flex_shrink(0.25);
    assert_eq!(explicit.wrap_anywhere().style.flex_shrink(), 0.25);
    assert_eq!(text("token").wrap_anywhere().style.flex_shrink(), 0.0);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(400.0, 500.0)
            // Default .wrap() vs .wrap_anywhere() in a narrow 160pt box.
            .child(col().w(160.0).child(text(LONG_BASE64).wrap().key("default_wrap")))
            .child(col().w(160.0).child(text(LONG_BASE64).wrap_anywhere().key("anywhere_wrap")))
            // In a flex row, wrap_anywhere lowers min-content width so the flex parent can shrink it.
            .child(row().w(160.0).child(text(LONG_BASE64).wrap_anywhere().shrink().key("row_anywhere")))
            // Normal words with spaces in the same 160pt width.
            .child(col().w(160.0).child(text(WORDS).wrap().key("words_default")))
            .child(col().w(160.0).child(text(WORDS).wrap_anywhere().key("words_anywhere")))
            // Rich text with wrap_anywhere.
            .child(col().w(160.0).child(rich(LONG_BASE64, vec![Span::new(0, 16).bold()]).wrap_anywhere().key("rich_anywhere")))
    }

    let mut rt = Runtime::new((), view, (400.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let node = |k: &str| rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(k)).unwrap();
    let el = |k: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k)).unwrap();

    // Default .wrap() does not break inside an unbroken token and keeps its full min-content width.
    let def_layout = node("default_wrap").text_layout().and_then(crate::text::TextLayout::single).unwrap();
    assert_eq!(def_layout.len(), 1, "default wrap leaves unbroken base64 on 1 line");
    assert!(def_layout.full_width() > 400.0, "default wrap keeps full unbroken token width");

    // .wrap_anywhere() wraps inside the 160pt box and shrinks inside a 160pt flex row with no glyph past the right edge.
    let any_el = el("anywhere_wrap");
    let any_node = node("anywhere_wrap");
    let any_layout = any_node.text_layout().and_then(crate::text::TextLayout::single).unwrap();
    assert!(any_el.rect[2] <= 160.5, "wrap_anywhere fits 160pt box (got {})", any_el.rect[2]);
    assert!(el("row_anywhere").rect[2] <= 160.5, "wrap_anywhere shrinks inside 160pt flex row (got {})", el("row_anywhere").rect[2]);
    assert!(any_layout.len() >= 4, "long base64 wraps across multiple lines (got {})", any_layout.len());
    assert!(any_layout.full_width() <= 160.5, "no line exceeds the 160pt box (got {})", any_layout.full_width());
    for line in any_layout.lines() {
        assert!(
            line.metrics().advance - line.metrics().hanging_advance <= 160.5,
            "line advance {} exceeds 160pt right edge",
            line.metrics().advance
        );
    }

    // Min-content width (max_width = Some(0.0)) shrinks from the full token width to a single character's width.
    let min_def = rt.text.layout_for_spec(&node("default_wrap").text().unwrap().as_text_input(1.0, false), 1.0, Some(0.0), crate::text::Alignment::Start);
    let min_any = rt.text.layout_for_spec(&any_node.text().unwrap().as_text_input(1.0, false), 1.0, Some(0.0), crate::text::Alignment::Start);
    assert!(min_def.full_width() > 400.0);
    assert!(min_any.full_width() < 20.0, "wrap_anywhere min-content width is a single grapheme (got {})", min_any.full_width());

    // Normal words that fit on a line still break at spaces identically to .wrap().
    let w_def = node("words_default").text_layout().and_then(crate::text::TextLayout::single).unwrap();
    let w_any = node("words_anywhere").text_layout().and_then(crate::text::TextLayout::single).unwrap();
    let ranges_def: Vec<_> = w_def.lines().map(|l| l.text_range()).collect();
    let ranges_any: Vec<_> = w_any.lines().map(|l| l.text_range()).collect();
    assert_eq!(ranges_def, ranges_any, "normal words break at spaces identically under wrap_anywhere");

    // Rich text also supports wrap_anywhere.
    let rich_layout = node("rich_anywhere").text_layout().and_then(crate::text::TextLayout::single).unwrap();
    assert!(rich_layout.len() >= 4 && rich_layout.full_width() <= 160.5);
}

#[test]
fn secure_label_masks_reveals_conceals_and_never_leaks_plaintext() {
    use crate::{text, Transition};
    const SINGLE_SECRET: &str = "sk-fictional-token-987654";
    const MULTI_SECRET: &str = "-----BEGIN FAKE KEY-----\nAAAAB3NzaC1yc2EAAAADAQABAAABAQDfakebase64payload0123456789ABCDEFGH==\n-----END FAKE KEY-----";

    #[derive(Clone)]
    struct State {
        revealed: bool,
        open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().cache().size(240.0, 240.0);
        if s.open {
            root = root
                .child(
                    text(SINGLE_SECRET)
                        .secure()
                        .revealed(s.revealed)
                        .selectable(true)
                        .text_case(crate::TextCase::Uppercase)
                        .transition(Transition::blur_replace())
                        .key("single"),
                )
                .child(
                    text(SINGLE_SECRET)
                        .selectable(true)
                        .secure()
                        .revealed(s.revealed)
                        .truncate()
                        .w(60.0)
                        .key("trunc"),
                )
                .child(
                    col()
                        .w(140.0)
                        .max_h(44.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .key("scroll")
                        .child(
                            text(MULTI_SECRET)
                                .wrap_anywhere()
                                .secure()
                                .revealed(s.revealed)
                                .transition(Transition::blur_replace())
                                .key("multi"),
                        ),
                )
                .child(
                    col().w(140.0).child(
                        text(MULTI_SECRET)
                            .secure()
                            .max_lines(2)
                            .revealed(s.revealed)
                            .key("clamped"),
                    ),
                );
        }
        root
    }

    let mut rt = Runtime::new(State { revealed: false, open: true }, view, (240.0, 240.0), Env::new(true, 1.0));
    let cached0 = rt.text.cached_layout_count();
    rt.frame(0.0);

    // 1. All hidden labels show the same fixed mask, hiding length and line count.
    let check_no_leak = |rt: &mut Runtime<State>| {
        let tree = crate::tooling::tree_json(rt, 0.0).to_string();
        let specs: Vec<_> = rt.tree.walk_nodes().map(|(_, n)| (n.text(), &n.input)).collect();
        let dbg = format!("{:?} {:?}", rt.elements(), specs);
        for needle in ["sk-fictional", "987654", "BEGIN FAKE KEY", "AAAAB3Nza"] {
            assert!(!tree.contains(needle), "--tree leaked {needle}: {tree}");
            assert!(!dbg.contains(needle), "Debug/elements leaked {needle}");
        }
        assert_eq!(rt.text.cached_layout_count(), cached0, "secure labels must bypass TextSystem layout/shape caches");
        assert!(rt.paint.node_caches.or_init().is_empty(), "secure labels must disable ancestor El::cache raster");
        assert!(rt.text.atlas.resident_caches.is_empty());
        for key in ["single", "trunc", "multi", "clamped"] {
            let i = rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap();
            let path = rt.tree.node(i).path.clone();
            assert_eq!(Rc::strong_count(rt.tree.node(i).text_layout().and_then(crate::text::TextLayout::single).unwrap()), 1, "{key} layout owned only by node");
            assert!(!rt.is_selectable(i), "{key} must not be selectable");
            assert!(!rt.selection_menu(&path, 5.0, 5.0), "{key} must not offer Copy menu");
            let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
            assert_eq!(info.role, "text");
            assert!(rt.element_is_secure(&info.path), "{key} must report secure state");
            assert!(info.text.is_none(), "{key} must omit ElementInfo::text");
            assert!(info.selected.is_none(), "{key} must omit ElementInfo::selected");
        }
        assert!(tree.contains("\"secure\":true"), "--tree must include secure flag: {tree}");
    };
    check_no_leak(&mut rt);

    let n_single = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("single")).unwrap();
    assert_eq!(n_single.text().unwrap().content, crate::edit::MULTILINE_SECURE_MASK);
    let n_multi = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("multi")).unwrap();
    assert_eq!(n_multi.text().unwrap().content, crate::edit::MULTILINE_SECURE_MASK);
    assert_eq!(n_multi.text_layout().and_then(crate::text::TextLayout::single).unwrap().len(), 1);
    let n_clamped = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("clamped")).unwrap();
    assert_eq!(n_clamped.text().unwrap().content, crate::edit::MULTILINE_SECURE_MASK);
    assert_eq!(n_clamped.text_layout().and_then(crate::text::TextLayout::single).unwrap().len(), 1);

    // Try selecting and copying via pointer + Cmd+C while hidden.
    let single_rect = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("single")).unwrap().rect;
    rt.pointer_down(single_rect[0] + 2.0, single_rect[1] + 4.0);
    rt.pointer_move(single_rect[0] + 60.0, single_rect[1] + 4.0);
    rt.pointer_up(single_rect[0] + 60.0, single_rect[1] + 4.0);
    rt.key(KeyEvent { key: crate::Key::Command('c'), mods: crate::Mods { cmd: true, ..Default::default() } });
    assert!(rt.selected_text().is_none() && rt.copy_request.is_none());

    // 2. Revealed state: lays out plaintext (with wrap_anywhere, max_lines, truncate) without leaking to caches/tree/Debug.
    rt.update(|s, _| s.revealed = true);
    rt.frame(0.0);
    check_no_leak(&mut rt);

    let n_single = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("single")).unwrap();
    assert_eq!(n_single.text().unwrap().content, SINGLE_SECRET);
    let n_trunc = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("trunc")).unwrap();
    assert!(n_trunc.elided.is_some(), "truncate elides overflowing revealed label");
    let n_multi = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("multi")).unwrap();
    assert!(n_multi.text_layout().and_then(crate::text::TextLayout::single).unwrap().len() >= 4, "wrap_anywhere wraps revealed multi-line label");
    let n_clamped = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("clamped")).unwrap();
    assert_eq!(n_clamped.text_layout().and_then(crate::text::TextLayout::single).unwrap().len(), 2, "max_lines(2) clamps revealed multi-line label");
    assert!(n_clamped.elided.is_some());

    // Try selecting and copying while revealed: still blocked.
    rt.pointer_down(single_rect[0] + 2.0, single_rect[1] + 4.0);
    rt.pointer_move(single_rect[0] + 60.0, single_rect[1] + 4.0);
    rt.pointer_up(single_rect[0] + 60.0, single_rect[1] + 4.0);
    rt.key(KeyEvent { key: crate::Key::Command('c'), mods: crate::Mods { cmd: true, ..Default::default() } });
    assert!(rt.selected_text().is_none() && rt.copy_request.is_none());

    // 3. Concealing (revealed(true) -> revealed(false)) wipes plaintext and snaps geometry and scroll without animating.
    let scroll_id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("scroll")).unwrap().id;
    assert!(rt.scroll.scrolls[&scroll_id].max > 10.0);
    rt.scroll.scrolls.get_mut(&scroll_id).unwrap().offset = 24.0;
    rt.update(|s, _| s.revealed = false); // No tx.instant(): conceal must snap itself.
    rt.frame(0.0);
    check_no_leak(&mut rt);
    let st = &rt.scroll.scrolls[&scroll_id];
    assert_eq!((st.offset, st.max), (0.0, 0.0), "concealing resets ancestor scroll immediately");
    for e in rt.elements() {
        assert_eq!(e.rect[3], e.target[3], "concealed height must not spring: {}", e.path);
    }
    let n_multi = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("multi")).unwrap();
    assert_eq!(n_multi.text().unwrap().content, crate::edit::MULTILINE_SECURE_MASK);

    // 4. Exiting while revealed conceals to the mask on the first exit frame.
    rt.update(|s, tx| {
        s.revealed = true;
        tx.instant();
    });
    rt.frame(0.0);
    rt.update(|s, _| s.open = false);
    assert!(rt.frame(1.0 / 60.0));
    let ex_single = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("single")).expect("exiting single label");
    assert!(rt.is_exiting(ex_single.id));
    assert_eq!(ex_single.text().unwrap().content, crate::edit::MULTILINE_SECURE_MASK);
    assert!(!format!("{:?}", ex_single.text()).contains("sk-fictional"));

    if let Some(dir) = std::env::var_os("RUNE_SECURE_LABEL_STILLS") {
        use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};
        use crate::{oklch, row, TextStyle};
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        fn card_view(revealed: &bool, _: &mut Cx<bool>) -> El {
            let bg = oklch(0.18, 0.01, 260.0);
            let surface = oklch(0.23, 0.012, 260.0);
            let border = oklch(0.34, 0.015, 260.0);
            let muted = oklch(0.68, 0.015, 260.0);
            let fg = oklch(0.95, 0.008, 260.0);
            let badge = if *revealed { "REVEALED" } else { "HIDDEN" };
            col()
                .size(420.0, 230.0)
                .padding(20.0)
                .gap(14.0)
                .fill(bg)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .child(text("Fictional Credential Detail").font(TextStyle::new(14.0, 600.0)).color(fg))
                        .child(text(badge).font(TextStyle::new(11.0, 600.0).mono()).color(muted)),
                )
                .child(
                    col()
                        .w_full()
                        .padding(12.0)
                        .gap(6.0)
                        .fill(surface)
                        .radius(8.0)
                        .border(1.0, border)
                        .child(text("API token (single-line secure label)").font(TextStyle::new(11.0, 500.0)).color(muted))
                        .child(
                            text(SINGLE_SECRET)
                                .font(TextStyle::new(13.0, 400.0).mono())
                                .color(fg)
                                .secure()
                                .revealed(*revealed),
                        ),
                )
                .child(
                    col()
                        .w_full()
                        .padding(12.0)
                        .gap(6.0)
                        .fill(surface)
                        .radius(8.0)
                        .border(1.0, border)
                        .child(text("SSH key (multi-line secure label, wrap_anywhere)").font(TextStyle::new(11.0, 500.0)).color(muted))
                        .child(
                            text(MULTI_SECRET)
                                .font(TextStyle::new(12.0, 400.0).mono())
                                .color(fg)
                                .wrap_anywhere()
                                .secure()
                                .revealed(*revealed),
                        ),
                )
        }
        let Some(gpu) = Gpu::test_headless() else { return };
        let (w, h) = (840, 460);
        for (name, rev) in [("secure-label-hidden.png", false), ("secure-label-revealed.png", true)] {
            let mut rt = Runtime::new(rev, card_view, (420.0, 230.0), Env::new(true, 2.0));
            rt.frame(0.0);
            let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
            renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (w, h));
            renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
            let target = Offscreen::new(&gpu.device, w, h);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target.view, [0.07, 0.08, 0.09, 1.0]);
            target.copy(&mut enc);
            renderer.submit(&gpu.queue, enc);
            let out = target.read(&gpu.device);
            write_png(&dir.join(name), w, h, &out).unwrap();
        }
    }
}

#[test]
fn secure_rich_labels_have_no_links_flights_or_retained_measure_hashes() {
    fn view(revealed: &bool, _: &mut Cx<bool>) -> El {
        col().child(crate::rich("fictional-secret", vec![])
            .link(crate::Link::new(0..9, "fictional-url-secret").label("fictional-link-secret"))
            .secure().revealed(*revealed).key("secret"))
            .child(crate::text("destination").key("target"))
    }
    let mut rt = Runtime::new(true, view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("secret")).unwrap();
    assert!(n.text().unwrap().cold.links.is_empty());
    assert_eq!(rt.commit.layout.measure_hash(n.id.0), Some(Some(0)));
    assert!(rt.element_is_secure(&n.path));
    assert!(!rt.element_is_secure("missing"));
    assert!(!crate::tooling::tree_json(&rt, 0.0).to_string().contains("fictional-"));
    rt.capture_text_flight("secret".into(), "target".into());
    assert!(rt.motion.flights().is_empty(), "a revealed secret must not survive as flying glyphs");
    rt.update(|s, _| *s = false);
    rt.frame(0.0);
    let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("secret")).unwrap();
    assert_eq!(n.text().unwrap().content, crate::edit::MULTILINE_SECURE_MASK);
}

#[test]
fn hidden_multiline_pristine_composes_with_runtime_and_app_on_change() {
    use crate::{text_input, Key, KeyEvent, Mods, TextEdit, TextStyle};

    struct App {
        secret: TextEdit,
        saved: String,
        app_pristine: bool,
        revealed: bool,
    }
    impl App {
        fn new(saved: &str) -> Self {
            Self {
                secret: TextEdit::new(saved),
                saved: saved.to_owned(),
                app_pristine: !saved.is_empty(),
                revealed: false,
            }
        }
        /// Simulates an app that also implements the pristine-replace rule in `on_input_change`:
        /// if `TextEdit` had appended to `saved` while pristine, strip `saved`; if `TextEdit`
        /// had deleted a suffix of `saved`, clear it; otherwise keep `secret.text`.
        fn on_secret_change(&mut self) {
            if self.app_pristine && !self.revealed && !self.saved.is_empty() {
                self.app_pristine = false;
                if self.secret.text.len() > self.saved.len()
                    && let Some(inserted) = self.secret.text.strip_prefix(&self.saved)
                {
                    let inserted = inserted.to_owned();
                    self.secret.replace_text(inserted);
                } else if !self.secret.text.is_empty()
                    && self.secret.text.len() == self.saved.len() - 1
                    && self.saved.starts_with(&self.secret.text)
                {
                    self.secret.clear();
                }
            }
        }
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(240.0, 120.0).child(
            text_input(&s.secret, TextStyle::new(14.0, 400.0))
                .secure()
                .revealed(s.revealed)
                .key("secret")
                .w(200.0)
                .on_edit(|s: &mut App| &mut s.secret)
                .on_input_change(|s: &mut App, _| s.on_secret_change()),
        )
    }

    let focus_by_click = |rt: &mut Runtime<App>| {
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("secret")).unwrap().rect;
        rt.pointer_down(r[0] + 6.0, r[1] + 6.0);
        rt.pointer_up(r[0] + 6.0, r[1] + 6.0);
        rt.frame(0.0);
    };

    // Case 1: Typing after clicking and pressing arrows replaces the whole value, then appends.
    let mut rt = Runtime::new(App::new("old-fictional-private-key\nsecond-line"), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    focus_by_click(&mut rt);
    rt.key(KeyEvent { key: Key::Left, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Home, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.secret.text, "x");
    assert!(!rt.state.secret.is_pristine());
    rt.key(KeyEvent { key: Key::Text("y".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.secret.text, "xy");

    // Keyboard focus does not consume pristine state either.
    let mut tabbed = Runtime::new(App::new("fictional-key"), view, (240.0, 120.0), Env::new(true, 1.0));
    tabbed.frame(0.0);
    tabbed.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    tabbed.frame(0.0);
    assert!(tabbed.elements().iter().any(|e| e.key.as_deref() == Some("secret") && e.focused));
    assert!(tabbed.state.secret.is_pristine());
    tabbed.key(KeyEvent { key: Key::Text("t".into()), mods: Mods::default() });
    tabbed.frame(0.0);
    assert_eq!(tabbed.state.secret.text, "t");

    // Case 2: Pasting after Show -> Hide (without editing) replaces the whole value, then appends.
    let mut rt = Runtime::new(App::new("old-fictional-private-key\nsecond-line"), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    focus_by_click(&mut rt);
    rt.update(|s, _| s.revealed = true);
    rt.frame(0.0);
    rt.update(|s, _| s.revealed = false);
    rt.frame(0.0);
    assert!(rt.state.secret.is_pristine());
    rt.paste("pasted-key\nline-2");
    rt.frame(0.0);
    assert_eq!(rt.state.secret.text, "pasted-key\nline-2");
    rt.paste("\nline-3");
    rt.frame(0.0);
    assert_eq!(rt.state.secret.text, "pasted-key\nline-2\nline-3");

    // Case 3: Backspace while pristine empties the field; subsequent typing starts from "".
    let mut rt = Runtime::new(App::new("old-fictional-private-key\nsecond-line"), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    focus_by_click(&mut rt);
    rt.key(KeyEvent { key: Key::Backspace, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.secret.text, "");
    assert!(!rt.state.secret.is_pristine());
    rt.key(KeyEvent { key: Key::Text("n".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.secret.text, "n");
}

#[test]
fn secure_field_tree_dump_trace_events_and_debug_omit_value_and_length() {
    use crate::{text_input, Key, KeyEvent, Mods, TextEdit, TextStyle};
    struct S {
        single: TextEdit,
        multi: TextEdit,
        handled_keys: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(300.0, 200.0)
            .child(text_input(&s.single, TextStyle::new(16.0, 400.0)).single_line().key("pw-one").label("Password").w(200.0)
                .on_edit(|s: &mut S| &mut s.single))
            .child(text_input(&s.multi, TextStyle::new(16.0, 400.0)).key("pw-multi").label("Recovery key").w(200.0)
                .on_edit(|s: &mut S| &mut s.multi))
    }
    const SECRET_ONE: &str = "hunter2secret"; // 13 bytes
    const SECRET_TWO: &str = "recovery-key-nineteen"; // 21 bytes
    let mut single = TextEdit::new(SECRET_ONE).secure();
    single.focused = true;
    let multi = TextEdit::new(SECRET_TWO).secure().revealed(true);
    let mut rt = Runtime::new(S { single, multi, handled_keys: 0 }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, _, _| { s.handled_keys += 1; true });
    rt.frame(0.0);

    // --tree JSON omits password text, mask dots, caret geometry, and selection/length.
    let tree = crate::tooling::tree_json(&rt, 0.0);
    let serialized = tree.to_string();
    assert!(!serialized.contains(SECRET_ONE) && !serialized.contains(SECRET_TWO), "--tree leaked secret: {serialized}");
    assert!(!serialized.contains('•'), "--tree leaked mask: {serialized}");
    for key in ["pw-one", "pw-multi"] {
        let el = tree["elements"].as_array().unwrap().iter().find(|e| e["key"] == key).unwrap();
        assert_eq!(el["secure"], true);
        assert!(el.get("text").is_none(), "{key} leaked text in --tree");
        assert!(el.get("selection").is_none(), "{key} leaked selection in --tree");
        assert!(el.get("caret").is_none(), "{key} leaked caret in --tree");
    }
    assert!(!tree["accessibility"].to_string().contains("\"selection\""), "--tree accessibility leaked selection");

    // Debug output of TextEdit and node specs redacts both value and byte-length offsets.
    let dbg_single = format!("{:?}", rt.state.single);
    let dbg_multi = format!("{:?}", rt.state.multi);
    assert!(!dbg_single.contains(SECRET_ONE) && !dbg_single.contains("13"), "TextEdit Debug leaked secret or length: {dbg_single}");
    assert!(!dbg_multi.contains(SECRET_TWO) && !dbg_multi.contains("21"), "TextEdit Debug leaked secret or length: {dbg_multi}");

    // Event log / trace redacts keys handled by app.on_key while a secure field has focus.
    rt.events.clear();
    rt.key(KeyEvent { key: Key::Command('k'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(0.0);
    assert_eq!(rt.state.handled_keys, 1);
    assert!(rt.events.iter().any(|e| e == "key [redacted]"), "events: {:?}", rt.events);
    assert!(rt.events.iter().all(|e| !e.contains("Command('k')")), "events leaked key: {:?}", rt.events);
}

#[test]
fn secure_focus_sync_wipes_old_text_on_growth_shrink_and_clear() {
    use crate::tooling::test_alloc::{ReleaseCheck, watch_release};
    use crate::{text_input, TextEdit, TextStyle};

    struct Form {
        pw: TextEdit,
        view_sec: TextEdit,
        turned_sec: TextEdit,
        plain: TextEdit,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(300.0, 200.0)
            .child(text_input(&s.pw, style).single_line().key("pw").label("Password").size(200.0, 32.0).on_edit(|s: &mut Form| &mut s.pw))
            .child(text_input(&s.view_sec, style).single_line().secure().key("view-sec").label("View secret").size(200.0, 32.0).on_edit(|s: &mut Form| &mut s.view_sec))
            .child(text_input(&s.turned_sec, style).single_line().key("turned-sec").label("Turned secret").size(200.0, 32.0).on_edit(|s: &mut Form| &mut s.turned_sec))
            .child(text_input(&s.plain, style).single_line().key("plain").label("Plain").size(200.0, 32.0).on_edit(|s: &mut Form| &mut s.plain))
    }
    let mut rt = Runtime::new(
        Form {
            pw: TextEdit::new("old-secret-value").secure(),
            view_sec: TextEdit::new("view-marked-secret"),
            turned_sec: TextEdit::new("turned-secure-secret"),
            plain: TextEdit::new("plain-draft-buffer-reused"),
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let path_of = |rt: &Runtime<Form>, key: &str| {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap().path.clone()
    };
    fn text_of<'a>(rt: &'a Runtime<Form>, key: &str) -> &'a String {
        &rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap().input.as_ref().unwrap().edit.text
    }

    let pw_path = path_of(&rt, "pw");
    let view_sec_path = path_of(&rt, "view-sec");
    let turned_sec_path = path_of(&rt, "turned-sec");
    let plain_path = path_of(&rt, "plain");

    // 1. Growing a secure field past its copy's capacity must wipe the old buffer before release.
    rt.set_focus(Some(pw_path.to_string()), true);
    let (old_ptr, old_len) = {
        let t = text_of(&rt, "pw");
        (t.as_ptr(), t.len())
    };
    rt.state.pw.replace_text("a-much-longer-replacement-secret-beyond-old-capacity");
    let (_, check) = watch_release(old_ptr, old_len, || rt.set_focus(None, false));
    assert_eq!(check, ReleaseCheck::Zeroed, "growing secure field must wipe old buffer before release");
    assert_eq!(text_of(&rt, "pw"), "a-much-longer-replacement-secret-beyond-old-capacity");

    // 2. Shrinking a secure field must wipe and drop the old buffer rather than leaving tail bytes in spare capacity.
    let (old_ptr, old_len) = {
        let t = text_of(&rt, "pw");
        (t.as_ptr(), t.len())
    };
    rt.state.pw.replace_text("tiny");
    let (_, check) = watch_release(old_ptr, old_len, || rt.set_focus(Some(pw_path.to_string()), true));
    assert_eq!(check, ReleaseCheck::Zeroed, "shrinking secure field must wipe old buffer");
    assert_eq!((text_of(&rt, "pw").as_str(), text_of(&rt, "pw").capacity()), ("tiny", 4));

    // 3. Clearing a secure field (e.g. after sign-in) must wipe and free the old buffer.
    let (old_ptr, old_len) = {
        let t = text_of(&rt, "pw");
        (t.as_ptr(), t.len())
    };
    rt.state.pw.clear();
    let (_, check) = watch_release(old_ptr, old_len, || rt.set_focus(None, false));
    assert_eq!(check, ReleaseCheck::Zeroed, "clearing secure field must wipe old buffer");
    assert_eq!((text_of(&rt, "pw").as_str(), text_of(&rt, "pw").capacity()), ("", 0));

    // 4. A field marked secure on the view element also wipes its old copy on refresh.
    let (old_ptr, old_len) = {
        let t = text_of(&rt, "view-sec");
        (t.as_ptr(), t.len())
    };
    rt.state.view_sec.clear();
    let (_, check) = watch_release(old_ptr, old_len, || rt.set_focus(Some(view_sec_path.to_string()), true));
    assert_eq!(check, ReleaseCheck::Zeroed, "view-marked secure field must wipe old buffer on clear");

    // 5. A field whose app-owned model turned secure before sync also wipes its old copy.
    let (old_ptr, old_len) = {
        let t = text_of(&rt, "turned-sec");
        (t.as_ptr(), t.len())
    };
    rt.state.turned_sec.set_secure(true);
    rt.state.turned_sec.clear();
    let (_, check) = watch_release(old_ptr, old_len, || rt.set_focus(Some(turned_sec_path.to_string()), true));
    assert_eq!(check, ReleaseCheck::Zeroed, "field turned secure on model must wipe old buffer");

    // 6. Plain (non-secure) fields still reuse their buffer without reallocating when shrinking.
    let old_ptr = text_of(&rt, "plain").as_ptr();
    rt.state.plain.replace_text("plain");
    rt.set_focus(Some(plain_path.to_string()), true);
    assert_eq!(text_of(&rt, "plain").as_ptr(), old_ptr, "plain field should keep reusing its buffer");
}

#[test]
fn plain_input_without_on_change_clears_pristine_before_becoming_secure() {
    use crate::{text_input, Key, KeyEvent, Mods, TextEdit, TextStyle};

    struct App { field: TextEdit, secure: bool }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let input = text_input(&s.field, TextStyle::new(14.0, 400.0))
            .label("Field")
            .key("f")
            .w(200.0)
            .on_edit(|s: &mut App| &mut s.field);
        col().size(240.0, 120.0).child(if s.secure { input.secure() } else { input })
    }

    let mut rt = Runtime::new(App { field: TextEdit::new("abc"), secure: false }, view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.field.is_pristine());

    rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.field.text, "abcx");
    assert!(!rt.state.field.is_pristine());

    rt.update(|s, _| s.secure = true);
    rt.frame(0.0);
    rt.paste("y");
    rt.frame(0.0);
    assert_eq!(rt.state.field.text, "abcxy");
}
