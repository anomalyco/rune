//! Tests for `<details>` / `<summary>` document-text semantics: inline Markdown parsing,
//! `Rendered` places and source maps, search/highlights, selection and copy, link clicks,
//! click-vs-drag toggling, keyboard activation, and the `"Details"` fallback.

use rune::{Cx, Env, Key, KeyEvent, Mods, Runtime};

use super::*;
use crate::markdown::parser::OPEN;

fn make_piece(path: &str, range: Range<usize>, len: usize) -> rune::SelectedText {
    rune::SelectedText {
        path: path.to_owned(),
        key: None,
        range,
        len,
        whole: false,
        text: String::new(),
        content: String::new(),
    }
}

#[test]
fn summary_is_in_rendered_with_place_and_source_map_open_and_closed() {
    for open_tag in ["<details open>", "<details>"] {
        let src = format!(
            "{open_tag}\n<summary>The **copy** plan, see [notes](https://example.com)</summary>\n\nBody text\n\n</details>\n"
        );
        let dialect = Dialect::new().details(true);
        let md = Markdown::new(src.clone())
            .selectable(true)
            .details(|_, open| open, |_: &mut (), _, _, _| {});
        let rendered = md.rendered();
        let texts: Vec<&str> = rendered.texts().collect();
        assert_eq!(texts, ["The copy plan, see notes", "Body text"], "tag={open_tag}");
        assert_eq!(rendered.place(0), &[TextStep::Block(0), TextStep::Block(0)]);
        assert_eq!(rendered.place(1), &[TextStep::Block(0), TextStep::Block(1)]);

        // Source ranges map rendered summary words back to their exact source bytes.
        let copy_at = texts[0].find("copy").unwrap();
        let copy_sr = rendered.source_ranges(&src, 0, copy_at..copy_at + 4);
        assert_eq!(copy_sr.len(), 1);
        assert_eq!(&src[copy_sr[0].clone()], "copy");

        let notes_at = texts[0].find("notes").unwrap();
        let notes_sr = rendered.source_ranges(&src, 0, notes_at..notes_at + 5);
        assert_eq!(notes_sr.len(), 1);
        assert_eq!(&src[notes_sr[0].clone()], "notes");

        // Search finds matches spanning inline formatting inside the summary.
        let hits = find_with(&src, "The copy plan", Case::Sensitive, dialect);
        assert_eq!(hits.len(), 1);
        let joined: String = hits[0].iter().map(|r| &src[r.clone()]).collect();
        assert_eq!(joined, "The copy plan");

        // Element paths resolve summary and body entries and ignore chrome.
        assert_eq!(
            rendered.text_at("md", &make_piece("md/b0/details-summary/b0", copy_at..copy_at + 4, texts[0].len())),
            Some((0, copy_at..copy_at + 4)),
        );
        assert_eq!(
            rendered.text_at("md", &make_piece("md/b0/details-body/b1", 0..4, texts[1].len())),
            Some((1, 0..4)),
        );
        assert_eq!(rendered.text_at("md", &make_piece("md/b0/details-summary/details-mark", 0..3, 3)), None);
        assert_eq!(rendered.text_at("md", &make_piece("md/b0/details-summary/details-title", 0..7, 7)), None);
    }
}

#[test]
fn multiline_quoted_leading_code_and_marker_summaries_parse_and_map() {
    let dialect = Dialect::new().details(true);

    // Multi-line summary nested inside a block quote keeps exact source byte offsets.
    let quoted = "> <details>\n> <summary>\n>   First **line**\n>   second\n> </summary>\n>\n> Body\n> </details>\n";
    let rq = Rendered::new_with(quoted, dialect);
    let qt: Vec<&str> = rq.texts().collect();
    assert_eq!(qt, ["First line second", "Body"]);
    let line_at = qt[0].find("line").unwrap();
    let line_sr = rq.source_ranges(quoted, 0, line_at..line_at + 4);
    assert_eq!(line_sr.len(), 1);
    assert_eq!(&quoted[line_sr[0].clone()], "line");
    let sec_at = qt[0].find("second").unwrap();
    let sec_sr = rq.source_ranges(quoted, 0, sec_at..sec_at + 6);
    assert_eq!(sec_sr.len(), 1);
    assert_eq!(&quoted[sec_sr[0].clone()], "second");

    // Leading inline code keeps its padding in the AST while exposing unpadded accessible text.
    let code_src = "<details>\n<summary>`cmd` status</summary>\n\nOut\n\n</details>\n";
    let blocks = parse_with(code_src, dialect);
    let Block::Quote(inner) = &blocks[0] else { panic!("expected details quote") };
    let Block::Para(inl) = &inner[0] else { panic!("expected summary para") };
    assert!(inl.text.starts_with(OPEN), "leading inline-code padding must stay intact: {:?}", inl.text);
    assert!(inl.spans.iter().any(|s| s.2 == Style::Code));
    let rc = Rendered::new_with(code_src, dialect);
    assert_eq!(rc.texts().collect::<Vec<_>>(), ["cmd status", "Out"]);
    let cmd_sr = rc.source_ranges(code_src, 0, 0..3);
    assert_eq!(cmd_sr.len(), 1);
    assert_eq!(&code_src[cmd_sr[0].clone()], "cmd");

    fn code_view(_: &(), _: &mut Cx<()>) -> El {
        let k = crate::Kit::neutral(true);
        col().w(400.0).child(
            Markdown::new("<details>\n<summary>`cmd` status</summary>\n\nOut\n\n</details>\n")
                .details(|_, open| open, |_: &mut (), _, _, _| {})
                .build(&k),
        )
    }
    let mut rt = Runtime::new((), code_view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let btn = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("details-summary")).unwrap();
    assert_eq!(btn.label.as_deref(), Some("cmd status"));

    // Leading list/heading markers stay inline inside the summary with inline formatting intact.
    for (raw, want) in [
        ("<details>\n<summary>1. **Step** one</summary>\n\nBody\n\n</details>\n", "1. Step one"),
        ("<details>\n<summary># **Title**</summary>\n\nBody\n\n</details>\n", "# Title"),
    ] {
        let parsed = parse_with(raw, dialect);
        let Block::Quote(children) = &parsed[0] else { panic!("expected details quote") };
        let Block::Para(sum) = &children[0] else { panic!("expected summary para") };
        assert_eq!(sum.text, want);
        assert!(sum.spans.iter().any(|s| s.2 == Style::Strong));
    }

    // Inline `<summary>` inside a paragraph (`Event::InlineHtml`) also becomes the summary.
    let inline_src = "Lead <details><summary>  Inline **head** </summary> tail</details>";
    let ri = Rendered::new_with(inline_src, dialect);
    assert_eq!(ri.texts().collect::<Vec<_>>(), ["Lead", "Inline head", " tail"]);
}

#[test]
fn details_without_or_with_empty_summary_keeps_non_document_fallback() {
    for src in [
        "<details open>\n\nOnly body\n\n</details>\n",
        "<details open>\n<summary>   </summary>\n\nOnly body\n\n</details>\n",
        "<details open>\n<summary><span></span></summary>\n\nOnly body\n\n</details>\n",
    ] {
        let rendered = Markdown::new(src)
            .details(|_, open| open, |_: &mut (), _, _, _| {})
            .rendered();
        assert_eq!(rendered.texts().collect::<Vec<_>>(), ["Only body"], "src={src:?}");
        assert_eq!(rendered.place(0), &[TextStep::Block(0), TextStep::Block(0)]);
        assert_eq!(rendered.text_at("md", &make_piece("md/b0/details-summary/details-title", 0..7, 7)), None);
        assert_eq!(rendered.text_at("md", &make_piece("md/b0/details-body/b0", 0..4, 9)), Some((0, 0..4)));

        let mut rt = Runtime::new(
            src,
            |s: &&str, _: &mut Cx<&str>| {
                let k = crate::Kit::neutral(true);
                col().size(400.0, 200.0).child(
                    Markdown::new(*s)
                        .selectable(true)
                        .details(|_, open| open, |_: &mut &str, _, _, _| {})
                        .build(&k)
                        .key("md"),
                )
            },
            (400.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let els = rt.elements();
        let title = els.iter().find(|e| e.key.as_deref() == Some("details-title")).unwrap();
        assert_eq!(title.text.as_deref(), Some("Details"));
        let summary = els.iter().find(|e| e.key.as_deref() == Some("details-summary")).unwrap();
        assert_eq!(summary.label.as_deref(), Some("Details"));
    }
}

#[test]
fn summary_supports_selection_copy_links_click_and_keyboard_toggle() {
    const SRC: &str = "Before\n\n<details open>\n<summary>The **copy** plan, see [notes](https://example.com)</summary>\n\nBody text\n\n</details>\n";

    struct App {
        open: bool,
        toggles: Vec<bool>,
        links: Vec<String>,
        pieces: Vec<rune::SelectedText>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = crate::Kit::neutral(true);
        let open = s.open;
        let hits = find_with(SRC, "copy", Case::Sensitive, Dialect::new().details(true));
        col().size(480.0, 240.0).child(
            Markdown::new(SRC)
                .selectable(true)
                .highlights(hits)
                .on_link(|s: &mut App, url| s.links.push(url.to_owned()))
                .details(
                    move |_, _| open,
                    |s: &mut App, _, next, _| {
                        s.open = next;
                        s.toggles.push(next);
                    },
                )
                .build(&k)
                .key("md")
                .on_selection_change(|s: &mut App, change, _| {
                    s.pieces = change.selection().map_or_else(Vec::new, |sel| sel.texts().to_vec());
                }),
        )
    }

    let mut rt = Runtime::new(
        App { open: true, toggles: Vec::new(), links: Vec::new(), pieces: Vec::new() },
        view,
        (480.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let rendered = Markdown::new(SRC).dialect(Dialect::new().details(true)).rendered();
    let els = rt.elements();
    let md_path = els.iter().find(|e| e.key.as_deref() == Some("md")).unwrap().path.clone();
    let summary_text = els
        .iter()
        .find(|e| e.text.as_deref() == Some("The copy plan, see notes"))
        .expect("summary rendered with inline Markdown")
        .clone();
    let summary_btn = els.iter().find(|e| e.key.as_deref() == Some("details-summary")).unwrap();
    assert_eq!(summary_btn.role, "button");
    assert_eq!(summary_btn.label.as_deref(), Some("The copy plan, see notes"));
    assert_eq!(summary_btn.expanded, Some(true));
    assert!(summary_btn.focusable);

    // 1. Dragging across the summary selects it, maps back to source, and does NOT fold the block.
    let [sx, sy, sw, sh] = summary_text.rect;
    rt.pointer_down(sx + 1.0, sy + sh * 0.5);
    rt.pointer_move(sx + sw - 1.0, sy + sh * 0.5);
    rt.pointer_up(sx + sw - 1.0, sy + sh * 0.5);
    rt.frame(1.0 / 60.0);
    let selected: Vec<String> = rt.elements().into_iter().filter_map(|e| e.selected).map(|s| s.to_string()).collect();
    assert_eq!(selected, ["The copy plan, see notes"]);
    assert!(rt.state.toggles.is_empty(), "drag selection must not toggle <details>");
    let piece = rt.state.pieces.iter().find(|p| p.path().ends_with("details-summary/b0")).expect("selection piece");
    let (ti, tr) = rendered.text_at(&md_path, piece).expect("text_at resolves summary selection");
    assert_eq!(ti, 1);
    assert_eq!(tr, 0.."The copy plan, see notes".len());

    // 2. Dragging from before the block across the summary into the body copies the summary too.
    let els = rt.elements();
    let before = els.iter().find(|e| e.text.as_deref() == Some("Before")).unwrap().rect;
    let body = els.iter().find(|e| e.text.as_deref() == Some("Body text")).unwrap().rect;
    rt.pointer_down(before[0] + 1.0, before[1] + before[3] * 0.5);
    rt.pointer_move(body[0] + body[2] - 1.0, body[1] + body[3] * 0.5);
    rt.pointer_up(body[0] + body[2] - 1.0, body[1] + body[3] * 0.5);
    rt.frame(1.0 / 60.0);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        clipboard.text().as_ref().map(|s| s.as_str()),
        Some("Before\n\nThe copy plan, see notes\n\nBody text"),
    );

    // 3. Clicking the inline link follows it without folding the block.
    let (lx, ly) = rt.find("https://example.com").expect("summary link hit target");
    rt.pointer_move(lx, ly);
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.links, ["https://example.com"]);
    assert!(rt.state.toggles.is_empty(), "clicking a link in <summary> must not toggle <details>");

    // 4. Clicking plain text on the summary folds and unfolds the block.
    rt.pointer_move(sx + 4.0, sy + sh * 0.5);
    rt.pointer_down(sx + 4.0, sy + sh * 0.5);
    rt.pointer_up(sx + 4.0, sy + sh * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.toggles, [false]);
    assert!(rt.elements().iter().all(|e| e.exiting || e.key.as_deref() != Some("details-body")));

    // 5. While closed, the summary stays selectable and remains a Tab stop for Enter and Space.
    let closed_btn = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("details-summary")).unwrap();
    assert_eq!(closed_btn.expanded, Some(false));
    if !closed_btn.focused {
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }
    assert!(
        rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("details-summary") && e.focused),
        "details-summary should be focused; focused={:?}",
        rt.elements().iter().filter(|e| e.focused).map(|e| (&e.path, &e.key)).collect::<Vec<_>>(),
    );
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.toggles, [false, true]);
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.toggles, [false, true, false]);
}
