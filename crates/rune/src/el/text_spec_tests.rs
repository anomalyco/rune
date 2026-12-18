use std::borrow::Cow;

use super::*;
use crate::{InlineImage, PillStyle, Pixels, Span, TextCase, text};

fn spec_of(el: crate::El) -> TextSpec { el.text.as_deref().expect("a text").clone() }

/// Markdown's inline-code padding: narrow spaces and a bidi isolate either side, none copied.
const CODE: &str = "run \u{202f}\u{202f}\u{2066}ls\u{2069}\u{202f}\u{202f} now";

fn code() -> TextSpec {
    let open = "run ".len();
    let close = CODE.len() - " now".len();
    let pad = "\u{202f}\u{202f}\u{2066}".len();
    spec_of(text(CODE).uncopied(open..open + pad).uncopied(close - pad..close))
}

fn formula() -> TextSpec {
    spec_of(text("so $e^x$ grows").inline_image(3..8, InlineImage::new(Pixels::new(), 14.0, 9.0, 0.5).label("e to the x")))
}

/// dev's `copy_slice`, transcribed.
fn dev_copy_slice(spec: &TextSpec, start: u32, end: u32) -> Option<String> {
    if spec.redacted { return None; }
    let mut out = String::new();
    let mut at = start;
    for &(a, b) in spec.cold.uncopied.iter().filter(|r| r.1 > start && r.0 < end) {
        if a > at { out.push_str(spec.source_slice(at, a)?); }
        at = at.max(b);
    }
    if at < end { out.push_str(spec.source_slice(at, end)?); }
    Some(out)
}

#[test]
fn copying_takes_what_it_took_on_dev_over_every_range() {
    let mut cased = spec_of(text("straße und mehr").text_case(TextCase::Uppercase).uncopied(2..4));
    cased.apply_case();
    for spec in [code(), formula(), cased, spec_of(text("plain"))] {
        let len = spec.content.len() as u32;
        let at = |i: u32| spec.content.is_char_boundary(i as usize);
        for start in (0..=len).filter(|&i| at(i)) {
            for end in (start..=len).filter(|&i| at(i)) {
                assert_eq!(spec.copy_slice(start, end), dev_copy_slice(&spec, start, end), "{:?} {start}..{end}", spec.content);
            }
        }
    }
}

#[test]
fn a_reader_and_a_page_skip_uncopied_bytes_and_say_image_labels() {
    let code = code();
    let len = code.content.len() as u32;
    assert_eq!(code.extract_slice(0, len, Extract::SPOKEN).as_deref(), Some("run ls now"));
    assert_eq!(code.extract_slice(0, len, Extract::EXPORT).as_deref(), Some("run ls now"));
    let formula = formula();
    let len = formula.content.len() as u32;
    assert_eq!(formula.extract_slice(0, len, Extract::SPOKEN).as_deref(), Some("so e to the x grows"));
    assert_eq!(formula.extract_slice(0, len, Extract::EXPORT).as_deref(), Some("so e to the x grows"));
    assert_eq!(formula.extract_slice(0, len, Extract::COPY).as_deref(), Some("so $e^x$ grows"));
    // Nothing left out or replaced: a borrow.
    let plain = spec_of(text("plain words"));
    assert!(matches!(plain.extract_slice(0, 5, Extract::SPOKEN), Some(Cow::Borrowed("plain"))));
    assert!(matches!(formula.extract_slice(9, 14, Extract::SPOKEN), Some(Cow::Borrowed("grows"))));
}

#[test]
fn a_link_goes_where_its_href_says_when_that_is_safe() {
    let spec = spec_of(text("a link"));
    let at = |link: Link, ids| spec.resolved_link_href(&link, ids);
    for ids in [LinkIds::Relative, LinkIds::Absolute] {
        assert_eq!(at(Link::new(0..1, "doc-7").href("https://example.com/7"), ids).as_deref(), Some("https://example.com/7"));
        assert_eq!(at(Link::new(0..1, "https://example.com/ok").href("javascript:alert(1)"), ids), None, "a refused href doesn't fall back");
        assert_eq!(at(Link::new(0..1, "HTTPS://example.com/a"), ids).as_deref(), Some("https://example.com/a"));
        assert_eq!(at(Link::new(0..1, "file:///etc/passwd"), ids), None);
        assert_eq!(at(Link::new(0..1, "javascript://%0aalert(1)"), ids), None);
        assert_eq!(at(Link::new(0..1, "doc-7").href("/notes/7"), ids).as_deref(), Some("/notes/7"));
    }
    assert_eq!(at(Link::new(0..1, "notes/42"), LinkIds::Relative).as_deref(), Some("notes/42"));
    assert_eq!(at(Link::new(0..1, "notes/42"), LinkIds::Absolute), None, "an opaque id isn't an address outside the app");
    let mut secret = spec.clone();
    secret.redacted = true;
    assert_eq!(secret.resolved_link_href(&Link::new(0..1, "https://example.com"), LinkIds::Relative), None);
}

#[test]
fn a_cased_pill_stays_on_the_characters_it_marks() {
    // Lower-casing dotted capital I (2 bytes) grows it to i plus a combining dot (3 bytes).
    let mut spec = spec_of(text("İx").pill(2..3, PillStyle::default()).text_case(TextCase::Lowercase));
    spec.apply_case();
    assert_eq!(spec.content, "i\u{307}x");
    let pill = &spec.cold.pills[0];
    assert_eq!((pill.start, pill.end), (3, 4), "the pill must follow the cased bytes, not stay at 2..3");
}

#[test]
fn conceal_and_set_content_clear_all_content_ranges_including_highlights_isolates_and_widgets() {
    let mut el = crate::rich("secret token", vec![Span::new(0, 6).bold()])
        .link(Link::new(0..6, "https://example.com"))
        .uncopied(0..2)
        .span_ring(0, 6, Color::WHITE, 1.0)
        .strike(0, 6, Some(Color::WHITE))
        .double_strike(0, 6, Some(Color::WHITE))
        .double_underline(0, 6, Some(Color::WHITE))
        .overline(0, 6, Some(Color::WHITE))
        .span_box(0..6, crate::SpanBox::new().bg(Color::WHITE))
        .no_wrap_range(0..6)
        .text_case_range(0..6, TextCase::Uppercase)
        .conceal(std::iter::once(6..7))
        .replace_range(7..12, "alias")
        .a11y_replace(0..6, "hidden")
        .span_family(0..6, "monospace")
        .text_highlight(crate::TextHighlight::new(0..6, Color::WHITE))
        .text_help(0..6, "secret range tip")
        .line_fill(LineFill::new(0, 6).bg(Color::WHITE))
        .isolate(0..6, crate::Direction::Ltr)
        .inline(6, crate::InlineBox::new(10.0, 10.0), crate::el())
        .pill(7..12, PillStyle::default())
        .secure()
        .revealed(true);
    {
        let cold = &mut el.text.as_mut().unwrap().cold;
        cold.line_widgets.push(crate::text::LineWidgetRun { at: 0, height: 24.0, child: 0, auto: false });
        cold.blocks.push(crate::edit::Block::Quote);
        cold.soft_breaks.push(1);
        cold.source_uncopied.push((0, 2));
        cold.source_a11y_replacements.push((0, 6, "hidden".to_owned()));
    }

    let mut concealed = spec_of(el.clone());
    concealed.conceal();
    assert_eq!(concealed.content, crate::edit::MULTILINE_SECURE_MASK);
    assert!(concealed.spans.is_empty());
    let c = concealed.cold.get().unwrap();
    assert!(!c.secure_revealed);
    assert!(c.links.is_empty());
    assert!(c.uncopied.is_empty());
    assert!(c.rings.is_empty());
    assert!(c.strikes.is_empty());
    assert!(c.double_strikes.is_empty());
    assert!(c.double_underlines.is_empty());
    assert!(c.overlines.is_empty());
    assert!(c.span_boxes.is_empty());
    assert!(c.no_wrap_ranges.is_empty());
    assert!(c.case_ranges.is_empty());
    assert!(c.concealed.is_empty());
    assert!(c.replacements.is_empty());
    assert!(c.source_uncopied.is_empty());
    assert!(c.a11y_replacements.is_empty());
    assert!(c.source_a11y_replacements.is_empty());
    assert!(c.span_styles.is_empty());
    assert!(c.highlights.is_empty(), "conceal must clear plaintext highlights");
    assert!(c.helps.is_empty(), "conceal must clear plaintext text_help ranges");
    assert!(c.line_fills.is_empty());
    assert!(c.isolates.is_empty(), "conceal must clear plaintext isolates");
    assert!(c.inline_boxes.is_empty());
    assert!(c.inline_anchors.is_empty());
    assert!(c.line_widgets.is_empty());
    assert!(c.pills.is_empty());
    assert!(c.blocks.is_empty());
    assert!(c.soft_breaks.is_empty());

    el.set_content("replacement");
    let c2 = el.text.as_ref().unwrap().cold.get().unwrap();
    assert!(c2.highlights.is_empty());
    assert!(c2.helps.is_empty());
    assert!(c2.isolates.is_empty());
    assert!(c2.double_strikes.is_empty(), "set_content must clear double_strikes");
    assert!(c2.double_underlines.is_empty(), "set_content must clear double_underlines");
    assert!(c2.line_widgets.is_empty(), "set_content must clear line_widgets");
    assert!(c2.case_ranges.is_empty(), "set_content must clear case_ranges");
    assert!(c2.concealed.is_empty(), "set_content must clear concealed");
    assert!(c2.replacements.is_empty(), "set_content must clear replacements");
    assert!(c2.source_uncopied.is_empty(), "set_content must clear source_uncopied");
    assert!(c2.a11y_replacements.is_empty(), "set_content must clear a11y_replacements");
    assert!(c2.source_a11y_replacements.is_empty(), "set_content must clear source_a11y_replacements");
}

#[test]
fn double_decorations_remap_across_text_case_and_bidi_isolates() {
    // Uppercasing "ß" (2 bytes) expands to "SS" (2 bytes); lowercasing "İ" (2 bytes) expands to "i\u{307}" (3 bytes).
    let mut cased = spec_of(
        text("İ total")
            .double_underline(3, 8, Some(Color::WHITE))
            .double_strike(0, 2, None)
            .text_case(TextCase::Lowercase),
    );
    cased.apply_case();
    assert_eq!(cased.content, "i\u{307} total");
    assert_eq!(cased.cold.double_strikes, vec![(0, 3, None)]);
    assert_eq!(cased.cold.double_underlines, vec![(4, 9, Some(Color::WHITE))]);

    // Bidi isolate around "npm" (4..7) inserts LRI (3 bytes) and PDI (3 bytes).
    let mut iso = spec_of(
        text("run npm now")
            .isolate(4..7, crate::Direction::Ltr)
            .double_underline(4, 7, Some(Color::WHITE)) // strictly inside isolate
            .double_strike(8, 11, None), // after isolate
    );
    iso.apply_isolates();
    assert_eq!(iso.cold.double_underlines, vec![(7, 10, Some(Color::WHITE))]);
    assert_eq!(iso.cold.double_strikes, vec![(14, 17, None)]);
}

#[test]
fn remap_byte_ranges_moves_line_widgets_under_case_and_isolates_while_keeping_inline_anchors() {
    let mut cased = spec_of(
        text("İx")
            .inline(2, crate::InlineBox::new(8.0, 8.0), crate::el())
            .text_help(2..3, "after i-dot")
            .text_case(TextCase::Lowercase),
    );
    cased.cold.line_widgets.push(crate::text::LineWidgetRun { at: 2, height: 20.0, child: 0, auto: false });
    cased.apply_case();
    assert_eq!(cased.content, "i\u{307}x");
    assert_eq!(cased.cold.inline_boxes[0].at, 3);
    assert_eq!(cased.cold.inline_anchors[0].at, 2, "inline_anchors stay in authored bytes");
    assert_eq!(cased.cold.line_widgets[0].at, 3, "line_widgets follow cased byte offsets");
    assert_eq!(cased.cold.helps[0].range(), 3..4, "text_help follows cased byte offsets");

    let mut isolated = spec_of(text("run npm now").isolate(4..7, crate::Direction::Ltr).text_help(8..11, "after iso"));
    isolated.cold.line_widgets.push(crate::text::LineWidgetRun { at: 8, height: 20.0, child: 0, auto: false });
    isolated.apply_isolates();
    // LRI (3 bytes) + PDI (3 bytes) inserted around 4..7 shift byte 8 -> 14.
    assert_eq!(isolated.cold.line_widgets[0].at, 14, "line_widgets shift across bidi isolate marks");
    assert_eq!(isolated.cold.helps[0].range(), 14..17, "text_help shifts across bidi isolate marks");
}

#[test]
fn plain_text_input_borrows_edit_text_without_second_copy() {
    use crate::{Cx, El, Env, Ime, Key, KeyEvent, Runtime, TextEdit, TextStyle, Tx, text_input};

    // Struct size guardrails.
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136);
    assert!(std::mem::size_of::<Tx>() <= 400);
    assert_eq!(std::mem::size_of::<TextSpec>(), 112);
    assert!(std::mem::size_of::<TextCold>() <= 96);

    let payload = "hello world — ".repeat(256);
    let mut edit = TextEdit::new(payload.clone());
    assert!(edit.is_direct_display());

    // 1. Plain text_input avoids allocating TextSpec::content and borrows InputSpec::edit.text directly.
    let style = TextStyle::new(14.0, 400.0);
    let built = text_input(&edit, style);
    let spec = built.text.as_deref().expect("input has TextSpec");
    let inp = built.cold.input.as_deref().expect("input has InputSpec");
    assert!(spec.is_input_plain_content());
    assert!(spec.content.is_empty());
    assert_eq!(spec.content.capacity(), 0, "plain text_input must not allocate a second backing String");
    assert!(std::ptr::eq(spec.display_str(Some(inp)), inp.edit.text.as_str()));
    assert_eq!(spec.display_str(Some(inp)), payload);
    assert_eq!(spec.source_text_for(Some(inp)), payload);

    // 2. Direct mutation of public `edit.text` clamps stale invariants and reflects immediately.
    edit.set_concealed(vec![0..5, payload.len() - 4..payload.len()]);
    assert!(!edit.is_direct_display());
    let transformed = text_input(&edit, style);
    let t_spec = transformed.text.as_deref().unwrap();
    assert!(!t_spec.is_input_plain_content());
    assert_eq!(t_spec.content.len(), payload.len() - 9);

    // Clearing transforms via `.conceal([])` drops the owned copy and returns to direct display.
    let cleared = transformed.conceal(std::iter::empty());
    let c_spec = cleared.text.as_deref().unwrap();
    let c_inp = cleared.cold.input.as_deref().unwrap();
    assert!(c_spec.is_input_plain_content());
    assert_eq!(c_spec.content.capacity(), 0);
    assert_eq!(c_spec.display_str(Some(c_inp)), payload);

    // Direct truncation that drops an out-of-bounds conceal range restores direct display after sync_invariants.
    edit.set_concealed([payload.len() - 4..payload.len()]);
    edit.anchor = payload.len();
    edit.focus = payload.len();
    edit.text = "short".to_owned();
    let clamped = text_input(&edit, style);
    let cl_spec = clamped.text.as_deref().unwrap();
    let cl_inp = clamped.cold.input.as_deref().unwrap();
    assert_eq!((cl_inp.edit.anchor, cl_inp.edit.focus), (5, 5));
    assert!(cl_spec.is_input_plain_content());
    assert_eq!(cl_spec.content.capacity(), 0);
    assert_eq!(cl_spec.display_str(Some(cl_inp)), "short");

    // 3. IME preedit uses owned spliced display text, then returns to direct display on commit.
    let mut ime_edit = TextEdit::new("ab");
    ime_edit.set_selection(1, 1);
    ime_edit.ime(&Ime::Preedit("日本".into(), Some((0, 6)), Vec::new()));
    assert!(!ime_edit.is_direct_display());
    let composing = text_input(&ime_edit, style);
    let comp_spec = composing.text.as_deref().unwrap();
    assert!(!comp_spec.is_input_plain_content());
    assert_eq!(comp_spec.content, "a日本b");
    assert!(ime_edit.finish_composition());
    assert!(ime_edit.is_direct_display());
    let committed = text_input(&ime_edit, style);
    let cm_spec = committed.text.as_deref().unwrap();
    let cm_inp = committed.cold.input.as_deref().unwrap();
    assert!(cm_spec.is_input_plain_content());
    assert_eq!(cm_spec.content.capacity(), 0);
    assert_eq!(cm_spec.display_str(Some(cm_inp)), "a日本b");

    // 4. Secure and revealed fields never use the direct-borrow path (both model-flag and modifier orders).
    let secret_model = TextEdit::new("hunter2").secure();
    assert!(!secret_model.is_direct_display());
    let sec_el = text_input(&secret_model, style).single_line();
    let sec_spec = sec_el.text.as_deref().unwrap();
    assert!(!sec_spec.is_input_plain_content());
    assert!(sec_spec.redacted);
    assert_eq!(sec_spec.content, "•".repeat(7));

    let revealed_model = TextEdit::new("hunter2").secure().revealed(true);
    assert!(!revealed_model.is_direct_display());
    let rev_el = text_input(&revealed_model, style);
    let rev_spec = rev_el.text.as_deref().unwrap();
    assert!(!rev_spec.is_input_plain_content());
    assert!(rev_spec.redacted);
    assert_eq!(rev_spec.content, "hunter2");

    let plain_secret = TextEdit::new("hunter2");
    let chained_sec = text_input(&plain_secret, style).single_line().secure();
    assert!(!chained_sec.text.as_deref().unwrap().is_input_plain_content());
    assert_eq!(chained_sec.text.as_deref().unwrap().content, "•".repeat(7));

    let rev_then_sec = text_input(&plain_secret, style).revealed(true).secure();
    assert!(!rev_then_sec.text.as_deref().unwrap().is_input_plain_content());
    assert!(rev_then_sec.text.as_deref().unwrap().redacted);
    assert_eq!(rev_then_sec.text.as_deref().unwrap().content, "hunter2");

    // 5. Full Runtime rebuild, unrelated state change, external mutation, typing, undo, and memo_reuse.
    struct App {
        edit: TextEdit,
        tick: u32,
        ver: u32,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        crate::el()
            .size(300.0, if s.tick > 0 { 121.0 } else { 120.0 })
            .child(crate::memo::memo("f", (s.ver, s.edit.focused), || {
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .placeholder("empty", Color::WHITE)
                    .size(240.0, 48.0)
                    .on_edit(|a: &mut App| &mut a.edit)
            }))
    }
    let mut rt = Runtime::new(
        App { edit: TextEdit::new("initial\nsecond"), tick: 0, ver: 0 },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    fn field_node(rt: &Runtime<App>) -> &crate::runtime::Node {
        rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("f")).unwrap()
    }
    let n0 = field_node(&rt);
    assert!(n0.text_spec().unwrap().is_input_plain_content());
    assert_eq!(n0.text_spec().unwrap().content.capacity(), 0);
    assert_eq!(
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("f")).unwrap().text.as_deref(),
        Some("initial\nsecond"),
    );

    // Unrelated rebuild hitting memo_reuse preserves direct display and layout.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("f")).unwrap().text.as_deref(),
        Some("initial\nsecond"),
    );

    // Direct external mutation updates immediately when rebuilt.
    rt.update(|s, _| {
        s.edit.text.push_str(" updated");
        let end = s.edit.text.len();
        s.edit.set_selection(end, end);
        s.ver += 1;
    });
    rt.frame(1.0 / 60.0);
    let n1 = field_node(&rt);
    assert!(n1.text_spec().unwrap().is_input_plain_content());
    assert_eq!(n1.text_spec().unwrap().content.capacity(), 0);
    assert_eq!(
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("f")).unwrap().text.as_deref(),
        Some("initial\nsecond updated"),
    );

    // Interactive focus + typing + focus sync after external mutation.
    // Let the key edit `s.edit` before bumping `s.ver`; marking the tree dirty before the key
    // runs triggers the pre-key routed commit and caches `ver = 2` with the pre-key text.
    rt.update(|_, tx| tx.focus("f", false));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::Text("!".into())));
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.ver += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edit.text, "initial\nsecond updated!");
    assert_eq!(
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("f")).unwrap().text.as_deref(),
        Some("initial\nsecond updated!"),
    );

    // Mutate `edit.text` in app state without incrementing memo version, then blur to trigger
    // `sync_input_focus`: old layout bytes must detach cleanly into `spec.content` without panic.
    rt.update(|s, tx| {
        s.edit.text = "mutated-before-blur".into();
        tx.blur();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("f")));
}

#[test]
fn plain_text_input_handles_drag_preview_links_highlights_listitem_html_and_text_marks() {
    use crate::{Cx, El, Env, Link, Runtime, TextEdit, TextHighlight, TextMark, TextStyle, col, el, text_input};

    // 1. Plain text_input with .link() and .text_highlight() works cleanly in rt.elements().
    {
        struct LinkApp {
            edit: TextEdit,
        }
        fn link_view(s: &LinkApp, _: &mut Cx<LinkApp>) -> El {
            let style = TextStyle::new(14.0, 400.0);
            text_input(&s.edit, style)
                .key("rich-field")
                .size(260.0, 40.0)
                .link(Link::new(5..9, "https://example.com/docs"))
                .text_highlight(TextHighlight::new(10..14, Color::WHITE).key("hl"))
        }
        let mut rt = Runtime::new(
            LinkApp { edit: TextEdit::new("read docs here") },
            link_view,
            (300.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("rich-field")).unwrap();
        assert!(node.text_spec().unwrap().is_input_plain_content());
        let elems = rt.elements();
        let link_el = elems.iter().find(|e| e.role == "link").expect("link element reported");
        assert_eq!(link_el.text.as_deref(), Some("docs"));
        let mark_el = elems.iter().find(|e| e.key.as_deref() == Some("hl")).expect("highlight element reported");
        assert_eq!(mark_el.text.as_deref(), Some("here"));
    }

    // 2. Default drag preview drops c.input after materializing INPUT_PLAIN_CONTENT text.
    {
        struct DragResetGuard;
        impl Drop for DragResetGuard {
            fn drop(&mut self) {
                crate::app_drag::reset_global_for_test();
            }
        }
        crate::app_drag::reset_global_for_test();
        let _guard = DragResetGuard;

        struct DragApp {
            edit: TextEdit,
        }
        fn drag_view(s: &DragApp, _: &mut Cx<DragApp>) -> El {
            let field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("drag-field")
                .size(120.0, 28.0)
                .text_highlight(TextHighlight::new(0..4, Color::WHITE));
            let row = el()
                .key("drag-row")
                .absolute(10.0, 10.0)
                .size(220.0, 60.0)
                .drag_payload(99u32)
                .drag_threshold(4.0)
                .child(field);
            col().w_full().h_full().child(row)
        }
        let mut rt = Runtime::new(
            DragApp { edit: TextEdit::new("drag text") },
            drag_view,
            (320.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(0.5 / 60.0);
        // Start pointer drag on the row outside the 120x28 child text_input hit box.
        rt.pointer_down(190.0, 40.0);
        rt.pointer_move(250.0, 120.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.is_app_dragging());
        assert!(rt.app_drag_preview_rect().is_some(), "drag preview painted without INPUT_PLAIN_CONTENT panic");
        rt.pointer_up(250.0, 120.0);
        rt.frame(2.0 / 60.0);
        assert!(!rt.is_app_dragging());
    }

    // 3. HTML copy inside a role("listitem") whose first child is a plain text_input (even "1.").
    {
        struct ListApp {
            edit: TextEdit,
        }
        fn list_view(s: &ListApp, _: &mut Cx<ListApp>) -> El {
            col().role("list").size(300.0, 100.0).child(
                col()
                    .role("listitem")
                    .size(280.0, 80.0)
                    .child(text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("item-input").size(80.0, 24.0))
                    .child(text("copyable body").key("item-body").selectable(true).size(200.0, 24.0)),
            )
        }
        let mut rt = Runtime::new(
            ListApp { edit: TextEdit::new("1.") },
            list_view,
            (300.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let body_rect = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("item-body")).unwrap().rect;
        let y = body_rect[1] + body_rect[3] * 0.5;
        rt.pointer_down(body_rect[0] + 0.1, y);
        rt.pointer_move(body_rect[0] + body_rect[2] - 0.1, y);
        rt.pointer_up(body_rect[0] + body_rect[2] - 0.1, y);
        rt.frame(1.0 / 60.0);
        let html = rt.core().copy_html().expect("selected text yields HTML");
        assert!(html.contains("copyable body"), "unexpected html: {html}");
        assert!(html.contains("<ul>") && !html.contains("<ol>"), "plain text_input child must not count as numeric list marker: {html}");
    }

    // 4. Click-to-edit swapping a TextMark-ed selectable text for a plain text_input at the same path.
    {
        struct SwapApp {
            editing: bool,
            edit: TextEdit,
            mark_path: Option<String>,
        }
        fn swap_view(s: &SwapApp, cx: &mut Cx<SwapApp>) -> El {
            if let Some(p) = &s.mark_path {
                cx.mark_texts([TextMark::new(p.clone(), 0..5, "hello")]);
            }
            if s.editing {
                text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("cell").size(200.0, 24.0)
            } else {
                text("hello world").key("cell").selectable(true).size(200.0, 24.0)
            }
        }
        let mut rt = Runtime::new(
            SwapApp { editing: false, edit: TextEdit::new("hello world"), mark_path: None },
            swap_view,
            (260.0, 80.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let path = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("cell")).unwrap().path;
        rt.update(|s, _| s.mark_path = Some(path));
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| s.editing = true);
        rt.frame(2.0 / 60.0);
        let cell = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("cell")).unwrap();
        assert!(cell.text_spec().unwrap().is_input_plain_content());
    }
}

#[test]
fn as_text_input_unkeyed_skips_shape_key_check_for_placeholder_text() {
    use crate::{TextEdit, TextStyle, text_input};

    let base_style = TextStyle::new(14.0, 400.0).lh(16.0);
    let pl_style = TextStyle::new(12.0, 500.0).lh(16.0);

    // Plain empty text_input keyed at scale 1.0 (shape_key holds the key for "").
    let el = text_input(&TextEdit::new(""), base_style);
    let inp = el.cold.input.as_deref();
    let mut spec = el.text.as_deref().expect("input text spec").clone();
    spec.key_shape_with(inp, 1.0);
    let keyed = spec.shape();
    assert!(keyed.is_some(), "non-redacted input text must cache a shape key");

    // Auxiliary placeholder text differs from "" and must build an unkeyed TextInput without
    // tripping shape_key_for's debug assertion or disturbing the spec's cached shape key.
    let pl = spec.as_text_input_unkeyed("Search...", pl_style);
    assert_eq!(pl.content, "Search...");
    assert!(pl.shape_key.is_none());
    assert!(pl.spans.is_empty());
    assert!(!pl.redacted);
    assert_eq!(pl.style, pl_style);
    assert_eq!(spec.shape(), keyed);
    assert_eq!(spec.as_text_input_with(inp, 1.0).shape_key, keyed.map(|(_, k)| k));

    // Secure empty text_input preserves redacted=true (and masked_display=false) so custom
    // measurers stay bypassed and Parley shaping stays uncached.
    let sec_el = text_input(&TextEdit::new("").secure(), base_style);
    let sec_spec = sec_el.text.as_deref().expect("secure input text spec");
    assert!(sec_spec.redacted);
    let sec_pl = sec_spec.as_text_input_unkeyed("Password", pl_style);
    assert_eq!(sec_pl.content, "Password");
    assert!(sec_pl.shape_key.is_none());
    assert!(sec_pl.redacted);
    assert!(!sec_pl.masked_display);
    assert_eq!(sec_pl.style, pl_style);
}

#[test]
fn multiline_direct_input_key_shape_uses_certified_hash_and_survives_plain_content_handoff() {
    use crate::{TextEdit, TextStyle, text_input};

    let style = TextStyle::new(14.0, 400.0);
    let edit = TextEdit::new("first line\nsecond line\nthird line");
    let el = text_input(&edit, style);
    let inp = el.cold.input.as_deref().expect("input spec");
    assert!(inp.edit.certified_text_hash().is_some(), "text_input must certify direct-display hash");

    let mut spec = el.text.as_deref().expect("text spec").clone();
    spec.key_shape_with(Some(inp), 2.0);
    let keyed = spec.shape();
    assert!(keyed.is_some());
    assert_eq!(spec.as_text_input_with(Some(inp), 2.0).shape_key, keyed.map(|(_, k)| k));

    // Simulate focus-sync preserving pre-sync bytes into `spec.content` and clearing
    // `INPUT_PLAIN_CONTENT` without clearing `shape_key`: debug verification must still pass.
    spec.content = TextStr::from(inp.edit.text.as_str());
    spec.set_input_plain_content(false);
    assert_eq!(spec.as_text_input_with(Some(inp), 2.0).shape_key, keyed.map(|(_, k)| k));

    // Editing a single character changes the certified hash and therefore the shape key.
    let edit2 = TextEdit::new("first line\nsecondXline\nthird line");
    let el2 = text_input(&edit2, style);
    let inp2 = el2.cold.input.as_deref().expect("input spec");
    let mut spec2 = el2.text.as_deref().expect("text spec").clone();
    spec2.key_shape_with(Some(inp2), 2.0);
    assert_ne!(spec2.shape(), keyed);
}

#[test]
fn settled_multiline_text_input_ime_lifecycle_retains_shaped_paragraphs_and_secure_chaining_evicts_hints() {
    use std::rc::Rc;
    use crate::edit::Ime;
    use crate::text::{ParagraphLayout, TextLayout};
    use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, text_input};

    struct App {
        edit: TextEdit,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        crate::el().size(420.0, 1200.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("ed")
                .size(400.0, 1100.0)
                .on_edit(|a: &mut App| &mut a.edit),
        )
    }

    fn ed_layout(rt: &Runtime<App>) -> Rc<ParagraphLayout> {
        let node = rt
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("ed"))
            .expect("ed node");
        let Some(TextLayout::Paragraphs(pl)) = node.text_layout() else {
            panic!("expected ParagraphLayout for multi-line text_input");
        };
        pl.clone()
    }

    let mut doc = String::new();
    let mut line20_start = 0usize;
    for i in 0..48 {
        if i > 0 {
            doc.push('\n');
        }
        if i == 20 {
            line20_start = doc.len();
        }
        doc.push_str(&format!("editor line {i:02} settled ime test"));
    }

    let mut edit = TextEdit::new(doc);
    edit.set_caret(line20_start + 6);
    let mut rt = Runtime::new(App { edit }, view, (420.0, 1200.0), Env::new(true, 1.0));
    let mut t = 0.0;
    for _ in 0..64 {
        rt.frame(t);
        t += 1.0 / 60.0;
        if !ed_layout(&rt).waiting() {
            break;
        }
    }
    let pl0 = ed_layout(&rt);
    assert!(!pl0.waiting(), "initial 48-line editor must settle before IME starts");
    let head_rc = pl0.paragraphs[2].layout.clone();
    let tail_rc = pl0.paragraphs[40].layout.clone();

    // 1. Start IME preedit "n" -> stays settled and keeps untouched shaped paragraphs.
    rt.update(|s, _| {
        let _ = s.edit.ime(&Ime::Preedit("n".into(), Some((0, 1)), Vec::new()));
    });
    rt.frame(t);
    t += 1.0 / 60.0;
    let pl_pre1 = ed_layout(&rt);
    assert!(!pl_pre1.waiting(), "starting IME preedit must not requeue settled paragraphs");
    assert!(Rc::ptr_eq(&pl_pre1.paragraphs[2].layout, &head_rc));
    assert!(Rc::ptr_eq(&pl_pre1.paragraphs[40].layout, &tail_rc));

    // 2. Update IME preedit "n" -> "に".
    rt.update(|s, _| {
        let _ = s.edit.ime(&Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    });
    rt.frame(t);
    t += 1.0 / 60.0;
    let pl_pre2 = ed_layout(&rt);
    assert!(!pl_pre2.waiting(), "updating IME preedit must stay settled");
    assert!(Rc::ptr_eq(&pl_pre2.paragraphs[2].layout, &head_rc));
    assert!(Rc::ptr_eq(&pl_pre2.paragraphs[40].layout, &tail_rc));

    // 3. Commit "日" -> returns to direct display while keeping untouched paragraphs.
    rt.update(|s, _| {
        let _ = s.edit.ime(&Ime::Commit("日".into()));
    });
    rt.frame(t);
    let pl_commit = ed_layout(&rt);
    assert!(!pl_commit.waiting(), "committing IME preedit must stay settled");
    assert!(Rc::ptr_eq(&pl_commit.paragraphs[2].layout, &head_rc));
    assert!(Rc::ptr_eq(&pl_commit.paragraphs[40].layout, &tail_rc));

    // 4. Owned `El::text_input_owned` preedit registers hint & certifies shape cleanly.
    let style = TextStyle::new(14.0, 400.0);
    let mut owned_edit = TextEdit::new("line zero\nline one\nline two");
    owned_edit.set_caret(10);
    let _ = owned_edit.ime(&Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    let mut owned_el = El::text_input_owned(owned_edit, style);
    let owned_text = owned_el.text.as_deref_mut().expect("owned input text");
    let owned_inp = owned_el.cold.input.as_deref().expect("owned input spec");
    assert!(!owned_text.is_input_plain_content());
    let pre_hash = ParagraphLayout::hint_content_hash(owned_text.content.as_str())
        .expect("owned preedit input must register a preedit hint");
    assert_eq!(pre_hash, TextEdit::hash_bytes(owned_text.content.as_bytes()));
    owned_text.key_shape_with(Some(owned_inp), 1.0);
    assert!(owned_text.shape().is_some());

    // 5. Chaining `.secure()` on a plain or composing `text_input` evicts model hints immediately.
    let sec_direct = TextEdit::new("top secret\nsecond line");
    let direct_plain = text_input(&sec_direct, style);
    assert!(
        ParagraphLayout::hint_content_hash(direct_plain.cold.input.as_deref().unwrap().edit.text.as_str()).is_some(),
        "plain direct text_input must register a direct hint before .secure()"
    );
    let secured_direct = direct_plain.secure();
    assert!(secured_direct.text.as_deref().unwrap().redacted);
    assert_eq!(
        ParagraphLayout::hint_content_hash(secured_direct.cold.input.as_deref().unwrap().edit.text.as_str()),
        None,
        "chaining .secure() must evict direct edit hints for that model"
    );

    let mut sec_base = TextEdit::new("top secret\nsecond line");
    sec_base.set_caret(4);
    let _ = sec_base.ime(&Ime::Preedit("x".into(), Some((0, 1)), Vec::new()));
    let composing_plain = text_input(&sec_base, style);
    assert!(
        ParagraphLayout::hint_content_hash(composing_plain.text.as_deref().unwrap().content.as_str()).is_some(),
        "plain composing text_input must register a preedit hint before .secure()"
    );
    let secured = composing_plain.secure();
    assert!(secured.text.as_deref().unwrap().redacted);
    assert_eq!(
        ParagraphLayout::hint_content_hash(secured.text.as_deref().unwrap().content.as_str()),
        None,
        "chaining .secure() must evict preedit hints for that model"
    );

    // 6. Inherited ancestor `.secure()` container also evicts direct & preedit hints on descendants.
    struct InheritedSecureApp {
        direct: TextEdit,
        composing: TextEdit,
    }
    fn inherited_secure_view(s: &InheritedSecureApp, _: &mut Cx<InheritedSecureApp>) -> El {
        crate::col()
            .size(300.0, 120.0)
            .secure()
            .child(text_input(&s.direct, TextStyle::new(14.0, 400.0)).key("inh-direct").size(260.0, 40.0))
            .child(text_input(&s.composing, TextStyle::new(14.0, 400.0)).key("inh-pre").size(260.0, 40.0))
    }
    let mut inh_comp = TextEdit::new("secret line 1\nsecret line 2");
    inh_comp.set_caret(6);
    let _ = inh_comp.ime(&Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    let mut inh_rt = Runtime::new(
        InheritedSecureApp {
            direct: TextEdit::new("direct secret\nsecond line"),
            composing: inh_comp,
        },
        inherited_secure_view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    inh_rt.frame(0.0);
    for k in ["inh-direct", "inh-pre"] {
        let node = inh_rt
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(k))
            .expect("inherited secure descendant node");
        let ts = node.text_spec().expect("descendant text spec");
        let inp = node.input.as_deref().expect("descendant input spec");
        assert!(ts.redacted, "{k}: inherited secure descendant must be redacted");
        assert!(!ts.is_input_plain_content(), "{k}: inherited secure descendant must not borrow plain edit text");
        assert_eq!(
            ParagraphLayout::hint_content_hash(inp.edit.text.as_str()),
            None,
            "{k}: inherited secure container must evict direct edit hints"
        );
        assert_eq!(
            ParagraphLayout::hint_content_hash(ts.content.as_str()),
            None,
            "{k}: inherited secure container must evict preedit hints"
        );
    }
}

#[test]
fn acquire_snapshot_is_uncertified_and_inplace_mutation_does_not_reuse_stale_hash() {
    use crate::el::InputSpec;
    use crate::text::ParagraphLayout;
    use crate::{El, TextEdit, TextStyle};

    std::thread::spawn(|| {
        InputSpec::clear_pool();
        let style = TextStyle::new(14.0, 400.0);
        let model = TextEdit::new("alpha beta gamma\nsecond line");
        let orig_hash = TextEdit::hash_bytes(model.text.as_bytes());
        let want_hash = TextEdit::hash_bytes(b"Zlpha beta gamma\nsecond line");
        assert_ne!(want_hash, orig_hash);

        let check_snapshot = |mut snap: Box<InputSpec>, label: &str| {
            assert_eq!(
                snap.edit.certified_text_hash(),
                None,
                "{label}: acquire_snapshot must return an uncertified snapshot"
            );
            let before = (
                snap.edit.text.as_ptr(),
                snap.edit.text.capacity(),
                snap.edit.text.len(),
                snap.edit.content_revision(),
            );
            snap.edit.text.replace_range(0..1, "Z");
            assert_eq!(
                (
                    snap.edit.text.as_ptr(),
                    snap.edit.text.capacity(),
                    snap.edit.text.len(),
                    snap.edit.content_revision(),
                ),
                before,
                "{label}: same-length replace_range must stay in place"
            );
            assert_eq!(snap.edit.certified_text_hash(), None);

            let el = snap.into_text_input(style);
            let inp = el.cold.input.as_deref().expect("input spec");
            assert_eq!(
                inp.edit.certified_text_hash(),
                Some(want_hash),
                "{label}: into_text_input must hash mutated bytes live"
            );
            assert_eq!(
                ParagraphLayout::hint_content_hash(inp.edit.text.as_str()),
                Some(want_hash),
                "{label}: paragraph hint must record mutated hash, not stale hash"
            );
        };

        // Fresh snapshot path.
        check_snapshot(InputSpec::acquire_snapshot(&model), "fresh");

        // Pooled snapshot path (seed a recycled certified snapshot first).
        let mut seed = InputSpec::acquire_snapshot(&model);
        assert_eq!(seed.edit.certify_text_hash(), orig_hash);
        InputSpec::recycle_box(model.model_id(), seed);
        assert_eq!(InputSpec::pool_len(), 1);
        check_snapshot(InputSpec::acquire_snapshot(&model), "pooled");

        // Owned path still clears a stale certified tag after in-place same-length mutation.
        let mut owned = model.view_snapshot_certified();
        assert_eq!(owned.certified_text_hash(), Some(orig_hash));
        owned.text.replace_range(0..1, "Z");
        let owned_el = El::text_input_owned(owned, style);
        let owned_inp = owned_el.cold.input.as_deref().expect("owned input spec");
        assert_eq!(owned_inp.edit.certified_text_hash(), Some(want_hash));
        assert_eq!(
            ParagraphLayout::hint_content_hash(owned_inp.edit.text.as_str()),
            Some(want_hash)
        );
        InputSpec::clear_pool();
    })
    .join()
    .unwrap();
}
