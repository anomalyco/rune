//! Tests for read-only [`text_input`] participation in [`El::selection_group`] via
//! `.read_only(true).selectable(true)` (and `.selectable(true).read_only(true)`).

use std::borrow::Cow;

use crate::edit::{Block, Mark, MarkRange};
use crate::{
    Color, Cx, El, Env, GrowthSpec, Key, KeyEvent, Mods, Runtime, ScrollSpec, TextEdit, TextStyle,
    col, text, text_input,
};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn plain(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

fn shift(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods { shift: true, ..Mods::default() } }
}

fn cmd(c: char) -> KeyEvent {
    KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, ..Mods::default() } }
}

fn elem<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn node_of<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a crate::runtime::Node {
    rt.core()
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..40 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

#[test]
fn cross_field_drag_forward_and_reverse_preserves_order_roles_and_empty_placeholder() {
    struct State {
        first: TextEdit,
        empty: TextEdit,
        second: TextEdit,
        noted: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("doc")
            .size(360.0, 260.0)
            .padding(16.0)
            .gap(12.0)
            .selection_group(true)
            .child(
                text("Summary Heading")
                    .key("heading")
                    .role("heading")
                    .level(2)
                    .font(style())
                    .selectable(true),
            )
            // Builder order 1: `.read_only(true).selectable(true)`
            .child(
                text_input(&s.first, style())
                    .key("f1")
                    .w(300.0)
                    .read_only(true)
                    .selectable(true),
            )
            // Empty read-only selectable field with placeholder must never leak placeholder into copy.
            .child(
                text_input(&s.empty, style())
                    .key("empty")
                    .w(300.0)
                    .min_h(20.0)
                    .placeholder("Hidden placeholder", Color::WHITE)
                    .read_only(true)
                    .selectable(true),
            )
            // Builder order 2: `.selectable(true).read_only(true)`
            .child(
                text_input(&s.second, style())
                    .key("f2")
                    .w(300.0)
                    .selectable(true)
                    .read_only(true),
            )
            // Explicit non-textbox author role must be preserved on demotion.
            .child(
                text_input(&s.noted, style())
                    .key("noted")
                    .w(300.0)
                    .role("note")
                    .read_only(true)
                    .selectable(true),
            )
    }

    let state = State {
        first: TextEdit::new("Alpha field one"),
        empty: TextEdit::new(""),
        second: TextEdit::new("Beta field two"),
        noted: TextEdit::new("Author note"),
    };
    let mut rt = Runtime::new(state, view, (360.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Demoted default textboxes drop `input`, reset role from `textbox` -> `text`, and clear `a11y.more.read_only`.
    for key in ["f1", "empty", "f2"] {
        let n = node_of(&rt, key);
        assert!(n.input.is_none(), "{key} should be demoted out of InputSpec");
        assert!(n.text().is_some_and(|t| t.selectable), "{key} should be selectable");
        assert_eq!(n.role(), "text", "{key} default textbox role must reset to text");
        assert!(
            n.a11y.more.as_ref().is_none_or(|m| !m.read_only()),
            "{key} should clear a11y read_only when textbox role resets"
        );
    }
    // Non-textbox author role ("note") and its read_only attribute are preserved.
    let noted = node_of(&rt, "noted");
    assert!(noted.input.is_none(), "noted should still demote");
    assert_eq!(noted.role(), "note", "explicit non-textbox author role must be preserved");
    assert!(noted.a11y.more.as_ref().is_some_and(|m| m.read_only()));

    // Forward pointer drag from heading across f1, empty, f2 into noted.
    let head = elem(&rt, "heading").rect;
    let tail = elem(&rt, "noted").rect;
    rt.pointer_down(head[0] - 4.0, head[1] + head[3] * 0.5);
    rt.pointer_move(tail[0] + tail[2] + 8.0, tail[1] + tail[3] * 0.5);
    rt.pointer_up(tail[0] + tail[2] + 8.0, tail[1] + tail[3] * 0.5);

    let expected = "Summary Heading\nAlpha field one\n\nBeta field two\nAuthor note";
    assert_eq!(rt.selected_text().as_deref(), Some(expected));
    assert!(!rt.core().selection_backward());
    assert!(
        !rt.selected_text().unwrap_or_default().contains("Hidden placeholder"),
        "placeholder must never leak into copied selection"
    );

    // Reverse pointer drag from below noted back above heading selects the same cross-field span backward.
    rt.pointer_down(tail[0] + tail[2] + 8.0, tail[1] + tail[3] * 0.5);
    rt.pointer_move(head[0] - 4.0, head[1] + head[3] * 0.5);
    rt.pointer_up(head[0] - 4.0, head[1] + head[3] * 0.5);
    assert_eq!(rt.selected_text().as_deref(), Some(expected));
    assert!(rt.core().selection_backward());
}

#[test]
fn regression_guards_keep_plain_readonly_editable_and_secure_fields_undemoted() {
    struct State {
        plain_ro: TextEdit,
        editable_sel: TextEdit,
        direct_secure: TextEdit,
        inherited_secure: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("doc")
            .size(360.0, 260.0)
            .padding(12.0)
            .gap(10.0)
            .selection_group(true)
            .child(text("Lead").key("lead").font(style()).selectable(true))
            // Plain `.read_only(true)` without `.selectable(true)` stays a textbox.
            .child(
                text_input(&s.plain_ro, style())
                    .key("plain-ro")
                    .w(280.0)
                    .read_only(true),
            )
            // Editable `.selectable(true)` without `.read_only(true)` stays an editable textbox.
            .child(
                text_input(&s.editable_sel, style())
                    .key("editable-sel")
                    .w(280.0)
                    .selectable(true)
                    .on_edit(|st: &mut State| &mut st.editable_sel),
            )
            // Direct `.secure().read_only(true).selectable(true)` must never demote.
            .child(
                text_input(&s.direct_secure, style())
                    .key("sec-direct")
                    .w(280.0)
                    .secure()
                    .read_only(true)
                    .selectable(true),
            )
            // Inherited `.secure()` container must prevent demotion too.
            .child(
                col().secure().child(
                    text_input(&s.inherited_secure, style())
                        .key("sec-parent")
                        .w(280.0)
                        .read_only(true)
                        .selectable(true),
                ),
            )
            .child(text("Tail").key("tail").font(style()).selectable(true))
    }

    let state = State {
        plain_ro: TextEdit::new("plain-ro-val"),
        editable_sel: TextEdit::new("editable-val"),
        direct_secure: TextEdit::new("top-secret-1"),
        inherited_secure: TextEdit::new("top-secret-2"),
    };
    let mut rt = Runtime::new(state, view, (360.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    for key in ["plain-ro", "editable-sel", "sec-direct", "sec-parent"] {
        let n = node_of(&rt, key);
        assert!(n.input.is_some(), "{key} must stay an InputSpec textbox");
        assert_eq!(n.role(), "textbox", "{key} must keep textbox role");
        assert!(!n.text().is_some_and(|t| t.selectable), "{key} must not set TextSpec::selectable");
    }

    // Group select-all only takes `Lead` and `Tail`; none of the undemoted fields leak.
    rt.update(|_, tx| tx.select_all_text("doc"));
    rt.frame(0.0);
    assert_eq!(rt.copy_text().as_deref(), Some("Lead\nTail"));
}

#[test]
fn rich_marks_blocks_pills_conceal_empty_paragraphs_and_html_seam_merge() {
    struct State {
        rich_body: TextEdit,
        list_a: TextEdit,
        list_b: TextEdit,
        ordered_a: TextEdit,
        ordered_b: TextEdit,
    }

    let mut rich_body = TextEdit::new("Hello bold\n\nSee ").rich();
    rich_body.set_marks(vec![MarkRange { start: 6, end: 10, mark: Mark::Bold }]);
    let end = rich_body.text.len();
    rich_body.set_selection(end, end);
    rich_body.insert_pill("url:42", "Spec 42");
    rich_body.insert(" secret done");
    let secret_start = rich_body.text.find(" secret").unwrap();
    rich_body.set_concealed([secret_start..(secret_start + " secret".len())]);

    let list_a = TextEdit::from_parts(
        "Item one",
        vec![MarkRange { start: 5, end: 8, mark: Mark::Italic }],
        vec![Block::Bullet(0)],
    );
    let list_b = TextEdit::from_parts("Item two", vec![], vec![Block::Bullet(0)]);
    let ordered_a = TextEdit::from_parts("Step 1", vec![], vec![Block::Numbered(0)]);
    let ordered_b = TextEdit::from_parts("Step 2", vec![], vec![Block::Numbered(0)]);

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("doc")
            .size(400.0, 320.0)
            .selection_group(true)
            .child(
                text_input(&s.rich_body, style())
                    .key("body")
                    .w(360.0)
                    .read_only(true)
                    .selectable(true)
                    .pill_copy_text(|id| id.strip_prefix("url:").map(|n| format!("https://example.com/{n}"))),
            )
            .child(text_input(&s.list_a, style()).key("ul-a").w(360.0).read_only(true).selectable(true))
            .child(text_input(&s.list_b, style()).key("ul-b").w(360.0).read_only(true).selectable(true))
            .child(text_input(&s.ordered_a, style()).key("ol-a").w(360.0).read_only(true).selectable(true))
            .child(text_input(&s.ordered_b, style()).key("ol-b").w(360.0).read_only(true).selectable(true))
    }

    let mut rt = Runtime::new(
        State { rich_body, list_a, list_b, ordered_a, ordered_b },
        view,
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    rt.update(|_, tx| tx.select_all_text("doc"));
    rt.frame(0.0);

    let (plain_copied, html_copied) = rt.copy_content().expect("copy content from rich demoted group");
    assert_eq!(
        plain_copied,
        "Hello bold\n\nSee https://example.com/42 secret done\nItem one\nItem two\nStep 1\nStep 2"
    );
    let html = html_copied.expect("expected rich HTML copy");
    assert!(html.contains("<strong>bold</strong>"), "expected bold HTML: {html}");
    assert!(html.contains("<p></p>"), "expected empty paragraph preserved in HTML: {html}");
    assert!(
        html.contains(r#"<span data-pill="url:42">Spec 42</span>"#),
        "expected pill markup in HTML: {html}"
    );
    assert!(
        html.contains("<ul><li>Item <em>one</em></li><li>Item two</li></ul>"),
        "expected merged unordered list seam (no </ul><ul>): {html}"
    );
    assert!(
        html.contains("<ol><li>Step 1</li><li>Step 2</li></ol>"),
        "expected merged ordered list seam (no </ol><ol>): {html}"
    );
}

#[test]
fn caret_browsing_navigates_and_copies_across_demoted_readonly_fields() {
    struct State {
        f1: TextEdit,
        f2: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(8.0)
            .child(
                col()
                    .key("doc")
                    .selection_group(true)
                    .caret_browsing(true)
                    .gap(6.0)
                    .child(text("Title line").key("t0").font(style()).selectable(true))
                    .child(
                        text_input(&s.f1, style())
                            .key("f1")
                            .w(280.0)
                            .read_only(true)
                            .selectable(true),
                    )
                    .child(
                        text_input(&s.f2, style())
                            .key("f2")
                            .w(280.0)
                            .selectable(true)
                            .read_only(true),
                    ),
            )
    }

    let board = crate::clipboard::memory();
    let mut rt = Runtime::new(
        State { f1: TextEdit::new("First readonly"), f2: TextEdit::new("Second readonly") },
        view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);

    // Tab focuses the caret-browsing selection group directly (demoted fields are not Tab stops).
    rt.key(plain(Key::Tab));
    rt.frame(0.0);
    assert!(elem(&rt, "doc").focused);
    assert!(rt.core().focused_input().is_none());

    // Shift+Down + Shift+Right crosses from static title into demoted f1.
    rt.key(shift(Key::Down));
    rt.frame(0.0);
    rt.key(shift(Key::Right));
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("Title line\nF"));

    // Cmd/Ctrl+A selects across title + both demoted fields; Cmd/Ctrl+C copies to clipboard.
    rt.key(cmd('a'));
    rt.frame(0.0);
    let expected = "Title line\nFirst readonly\nSecond readonly";
    assert_eq!(rt.selected_text().as_deref(), Some(expected));

    rt.key(cmd('c'));
    rt.frame(0.0);
    assert_eq!(board.content().expect("Cmd/Ctrl+C clipboard content").text(), expected);
}

#[test]
fn virtual_rows_offscreen_copy_demotes_readonly_inputs_and_skips_secure_rows() {
    struct State {
        rows: Vec<TextEdit>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let f = style();
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w(360.0)
                .h(80.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("list")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .selection_group(true)
                        .virtual_overscan(0.0, 0.0)
                        .virtual_rows(
                            s.rows.len(),
                            24.0,
                            |_: &State, i| Cow::Owned(format!("row-{i}")),
                            move |st: &State, i| {
                                let field = text_input(&st.rows[i], f)
                                    .key("cell")
                                    .h(24.0)
                                    .w(320.0)
                                    .read_only(true)
                                    .selectable(true);
                                if i == 5 { field.secure() } else { field }
                            },
                        ),
                ),
        )
    }

    let rows = (0..12)
        .map(|i| {
            let mut e = TextEdit::new(format!("virtual-row-{i}")).rich();
            if i == 9 {
                e.insert_pill("id:9", "Chip9");
            }
            e
        })
        .collect();
    let mut rt = Runtime::new(State { rows }, view, (360.0, 80.0), Env::new(true, 1.0));
    settle(&mut rt);

    rt.update(|_, tx| tx.select_all_text("list"));
    settle(&mut rt);

    let copied = rt.copy_text().expect("expected copy across mounted and unmounted virtual rows");
    assert!(copied.contains("virtual-row-0"), "missing mounted row 0: {copied:?}");
    assert!(copied.contains("virtual-row-11"), "missing offscreen row 11: {copied:?}");
    assert!(copied.contains("Chip9"), "missing offscreen rich pill row 9: {copied:?}");
    assert!(!copied.contains("virtual-row-5"), "secure row 5 must never copy: {copied:?}");
}

#[test]
fn dynamic_readonly_toggle_drops_focus_cleanly_and_restores_without_stealing() {
    struct State {
        read_only: bool,
        a: TextEdit,
        b: TextEdit,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.no_focus_rescue();
        col()
            .key("doc")
            .size(360.0, 180.0)
            .padding(12.0)
            .gap(12.0)
            .selection_group(true)
            .child(
                text_input(&s.a, style())
                    .key("a")
                    .w(300.0)
                    .selectable(true)
                    .read_only(s.read_only)
                    .on_edit(|st: &mut State| &mut st.a),
            )
            .child(
                text_input(&s.b, style())
                    .key("b")
                    .w(300.0)
                    .on_edit(|st: &mut State| &mut st.b),
            )
    }

    let mut rt = Runtime::new(
        State { read_only: false, a: TextEdit::new("Editable A"), b: TextEdit::new("Field B") },
        view,
        (360.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Focus field `a` while editable.
    rt.update(|_, tx| tx.focus("a", false));
    rt.frame(0.0);
    assert!(rt.core().focused_input().is_some(), "editable `a` should be focused_input");
    assert!(elem(&rt, "a").focused);

    // Toggle `a` to `read_only = true`: demotes to selectable text and drops textbox focus cleanly.
    rt.update(|s, _| s.read_only = true);
    rt.frame(0.0);
    assert!(rt.core().focused_input().is_none(), "demoting focused field must drop focused_input");
    assert!(rt.core().kbd.focus.path().is_none(), "demoted field must not leave orphan focus");
    assert!(node_of(&rt, "a").input.is_none());

    // Selection across demoted `a` works immediately.
    rt.update(|_, tx| tx.select_all_text("doc"));
    rt.frame(0.0);
    assert_eq!(rt.copy_text().as_deref(), Some("Editable A"));

    // Focus `b`, then toggle `a` back to editable: `a` must become an editable input without stealing focus from `b`.
    rt.update(|_, tx| tx.focus("b", false));
    rt.frame(0.0);
    assert!(elem(&rt, "b").focused);

    rt.update(|s, _| s.read_only = false);
    rt.frame(0.0);
    assert!(node_of(&rt, "a").input.is_some(), "`a` should restore InputSpec when read_only=false");
    assert!(elem(&rt, "b").focused, "`b` must retain focus when `a` toggles back to editable");
}

#[test]
fn secure_ancestor_virtual_rows_never_demote_or_copy_mounted_or_pinned_inputs() {
    struct State {
        rows: Vec<TextEdit>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let f = style();
        col()
            .key("doc")
            .w_full()
            .h_full()
            .selection_group(true)
            .child(text("Header").key("hdr").font(f).selectable(true))
            .child(
                col().secure().child(
                    col()
                        .key("vp")
                        .w(360.0)
                        .h(60.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(
                            col()
                                .key("sec-list")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_overscan(0.0, 0.0)
                                .virtual_rows(
                                    s.rows.len(),
                                    24.0,
                                    |_: &State, i| Cow::Owned(format!("srow-{i}")),
                                    move |st: &State, i| {
                                        text_input(&st.rows[i], f)
                                            .key("secret-cell")
                                            .h(24.0)
                                            .w(320.0)
                                            .read_only(true)
                                            .selectable(true)
                                    },
                                ),
                        ),
                ),
            )
            .child(text("Footer").key("ftr").font(f).selectable(true))
    }

    let rows = (0..10).map(|i| TextEdit::new(format!("secret-token-{i}"))).collect();
    let mut rt = Runtime::new(State { rows }, view, (360.0, 140.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Mounted rows under `.secure()` ancestor stay `InputSpec` and never demote.
    for n in rt.core().tree.walk_nodes().map(|(_, n)| n).filter(|n| n.key.as_deref() == Some("secret-cell")) {
        assert!(n.input.is_some(), "secure ancestor must prevent virtual-row input demotion");
        assert!(!n.text().is_some_and(|t| t.selectable));
    }

    // Select all across doc, scroll the secure virtual list to exercise pinned/offscreen walks, and copy.
    rt.update(|_, tx| tx.select_all_text("doc"));
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_to_y("vp", 120.0));
    settle(&mut rt);

    let copied = rt.copy_text().expect("header and footer remain selectable");
    assert_eq!(copied, "Header\nFooter");
    assert!(!copied.contains("secret-token"), "secure virtual rows must never leak: {copied:?}");
}

#[test]
fn rich_copy_preserves_authored_uncopied_exclusions_distinct_from_isolate_marks() {
    // Direct authored `uncopied(1..2)` on `"abc"` must copy `"ac"`, never `"ab"`.
    let mut spec = crate::el::TextSpec::new("abc".into());
    spec.cold.uncopied.push((1, 2));
    spec.cold.copy_edit = Some(Box::new(crate::el::RichCopySpec {
        edit: TextEdit::new("abc").rich(),
        pill_replacements: Vec::new(),
        isolate_marks: Vec::new(),
    }));
    assert_eq!(spec.copy_slice(0, 3).as_deref(), Some("ac"));
    assert_eq!(spec.copy_slice(1, 2).as_deref(), Some(""));
    assert_eq!(spec.copy_slice(0, 1).as_deref(), Some("a"));
    assert_eq!(spec.copy_slice(2, 3).as_deref(), Some("c"));
    // Interior authored uncopied splits the slice so `copy_edit_model_range` falls back to inline HTML.
    assert!(spec.copy_edit_model_range(0, 3).is_none());

    // Combined pill isolate marks + authored uncopied exclusion: isolate marks align offsets
    // while authored `uncopied` omits only the excluded byte.
    let mut edit = TextEdit::new("See ").rich();
    edit.set_selection(4, 4);
    edit.insert_pill("url:7", "Doc");
    edit.insert(" xyz");
    let mut pill_spec = crate::el::TextSpec::new("See Doc xyz".into());
    pill_spec.cold.pills.push(crate::text::PillChip {
        start: 4,
        end: 7,
        icon: None,
        icon_anim_rate: None,
        icon_playback: None,
        image: None,
        bg: None,
        fg: None,
        ring: None,
        radius: None,
        pad_x: None,
        margin_x: None,
        bare: None,
    });
    // Exclude 'y' (byte 9..10 before isolate marks).
    pill_spec.cold.uncopied.push((9, 10));
    pill_spec.cold.copy_edit = Some(Box::new(crate::el::RichCopySpec {
        edit,
        pill_replacements: vec![(4, 7, "https://example.com/7".to_owned())],
        isolate_marks: Vec::new(),
    }));
    pill_spec.apply_isolates();
    let len = pill_spec.content.len() as u32;
    assert_eq!(
        pill_spec.copy_slice(0, len).as_deref(),
        Some("See https://example.com/7 xz"),
    );
}
