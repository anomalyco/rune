//! `El::trailing_space_on_double_click`: keeping a double-click's word without trailing spaces or
//! tabs on Windows for selectable text, list-item markers, single- and multi-line text fields,
//! subtree scoping (including `memo`, `dir_by_paragraph`, and mounted `virtual_rows`), descendant
//! opt-back-in, and backward word-drag anchors.

use crate::{
    Cx, El, Env, GrowthSpec, Key, KeyEvent, Mods, Runtime, ScrollSpec, TextEdit, TextStyle, col,
    el, memo, row, text, text_input,
};

const LINE: &str = "var config = ParseConfig(path) ?? Default;";
const WIN: bool = cfg!(target_os = "windows");

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0).mono()
}

fn node_index<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn point_at_byte<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize) -> (f32, f32) {
    let i = node_index(rt, key);
    let n = &rt.tree.nodes[i];
    let piece = n.text_layout.as_ref().expect("text_layout").view().piece_at(byte);
    let (l, shaped) = (piece.layout, piece.shaped(byte));
    let s = rt.env.scale;
    let cl = parley::Cluster::from_byte_index(l, shaped).expect("cluster");
    let x0 = cl.visual_offset().expect("visual offset");
    let adv = cl.advance();
    let cur = parley::Cursor::from_byte_index(l, shaped, parley::Affinity::Downstream);
    let bb = crate::text::cursor_geometry(&cur, l, 1.0);
    let r = rect_of(rt, key);
    (
        r[0] + n.inset[0] + (x0 + adv * 0.35) / s,
        r[1] + n.inset[1] + (piece.y + ((bb.y0 + bb.y1) * 0.5) as f32) / s,
    )
}

fn double_click<S: 'static>(rt: &mut Runtime<S>, (x, y): (f32, f32)) {
    // Advance past any previous double-click interval first so each call starts fresh at click 1.
    rt.frame(rt.double_click_interval + 0.1);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn expected_default(word: &str, trailing: &str) -> String {
    if WIN { format!("{word}{trailing}") } else { word.to_owned() }
}

#[test]
fn unset_element_allocates_no_cold_block_and_preserves_el_and_text_spec_sizes() {
    assert_eq!(std::mem::size_of::<El>(), 192);
    assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 224);

    let plain_box = el().key("b");
    let plain_text = text("hello world").key("t").selectable(true);
    assert!(plain_box.cold.is_empty(), "plain el allocates no ElCold");
    assert!(plain_text.cold.is_empty(), "plain selectable text allocates no ElCold");

    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .size(300.0, 120.0)
                .child(el().key("b").size(10.0, 10.0))
                .child(text("hello world").key("t").font(style()).selectable(true))
                .child(
                    text("code world")
                        .key("c")
                        .font(style())
                        .selectable(true)
                        .trailing_space_on_double_click(false),
                )
        },
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let b = node_index(&rt, "b");
    let t = node_index(&rt, "t");
    let c = node_index(&rt, "c");
    assert!(rt.tree.nodes[b].cold.is_empty());
    assert!(rt.tree.nodes[t].cold.is_empty());
    assert!(!rt.tree.nodes[c].cold.is_empty());
    assert!(rt.core().trailing_space_on_double_click_for(t));
    assert!(!rt.core().trailing_space_on_double_click_for(c));
}

#[test]
fn selectable_text_respects_per_element_subtree_override_memo_and_virtual_rows() {
    struct S {
        root_opt: Option<bool>,
        child_opt_in: bool,
    }

    fn v_row(_: &S, i: usize) -> El {
        text(format!("row{i} next"))
            .key(format!("vr-{i}"))
            .font(style())
            .w(280.0)
            .h(24.0)
            .selectable(true)
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut prose = text("alpha beta").key("prose").font(style()).w(400.0).selectable(true);
        if s.child_opt_in {
            prose = prose.trailing_space_on_double_click(true);
        }
        let nested_off = col()
            .trailing_space_on_double_click(true)
            .child(
                text("inner word")
                    .key("nested-off")
                    .font(style())
                    .w(400.0)
                    .selectable(true)
                    .trailing_space_on_double_click(false),
            );
        let root = col()
            .key("root")
            .size(640.0, 320.0)
            .padding(8.0)
            .gap(4.0)
            .child(text(LINE).key("default-line").font(style()).w(600.0).selectable(true))
            .child(
                text(LINE)
                    .key("code-line")
                    .font(style())
                    .w(600.0)
                    .selectable(true)
                    .trailing_space_on_double_click(false),
            )
            .child(
                text("var\tconfig  end")
                    .key("tab-line")
                    .font(style())
                    .w(600.0)
                    .selectable(true)
                    .trailing_space_on_double_click(false),
            )
            .child(prose)
            .child(nested_off)
            // Fixed version key so memo stays reused while root's setting toggles.
            .child(memo("fixed-memo", 0u8, || {
                col().child(text("memo word").key("memo-text").font(style()).w(400.0).selectable(true))
            }))
            .child(
                col()
                    .key("vscroll")
                    .w(300.0)
                    .h(48.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("vlist")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(4, 24.0, |_: &S, i| format!("r{i}").into(), v_row),
                    ),
            );
        match s.root_opt {
            Some(on) => root.trailing_space_on_double_click(on),
            None => root,
        }
    }

    let mut rt = Runtime::new(
        S { root_opt: None, child_opt_in: false },
        view,
        (640.0, 320.0),
        Env::new(true, 1.0),
    );
    let clipboard = crate::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(0.0);

    // Effective policy queries work identically on every OS.
    assert!(rt.core().trailing_space_on_double_click_for(node_index(&rt, "default-line")));
    assert!(!rt.core().trailing_space_on_double_click_for(node_index(&rt, "code-line")));
    assert!(rt.core().trailing_space_on_double_click_for(node_index(&rt, "prose")));
    assert!(!rt.core().trailing_space_on_double_click_for(node_index(&rt, "nested-off")));
    assert!(rt.core().trailing_space_on_double_click_for(node_index(&rt, "memo-text")));
    assert!(rt.core().trailing_space_on_double_click_for(node_index(&rt, "vr-0")));

    // Default line keeps Windows trailing space; code line selects only the word.
    let cfg_off = LINE.find("config").unwrap() + 2;
    let fn_off = LINE.find("ParseConfig").unwrap() + 3;
    double_click(&mut rt, point_at_byte(&rt, "default-line", cfg_off));
    assert_eq!(rt.selected_text(), Some(expected_default("config", " ")));

    double_click(&mut rt, point_at_byte(&rt, "code-line", 1));
    assert_eq!(rt.selected_text().as_deref(), Some("var"));

    double_click(&mut rt, point_at_byte(&rt, "code-line", cfg_off));
    assert_eq!(rt.selected_text().as_deref(), Some("config"));
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some("config"));

    double_click(&mut rt, point_at_byte(&rt, "code-line", fn_off));
    assert_eq!(rt.selected_text().as_deref(), Some("ParseConfig"));

    // Tabs and multiple trailing spaces are also excluded when disabled.
    double_click(&mut rt, point_at_byte(&rt, "tab-line", 1));
    assert_eq!(rt.selected_text().as_deref(), Some("var"));
    double_click(&mut rt, point_at_byte(&rt, "tab-line", 6));
    assert_eq!(rt.selected_text().as_deref(), Some("config"));

    // Turning it off on the root reaches plain text, reused memo subtrees, and mounted virtual rows,
    // while `prose.trailing_space_on_double_click(true)` opts back in.
    rt.update(|s, _| {
        s.root_opt = Some(false);
        s.child_opt_in = true;
    });
    rt.frame(0.0);
    assert!(!rt.core().trailing_space_on_double_click_for(node_index(&rt, "default-line")));
    assert!(rt.core().trailing_space_on_double_click_for(node_index(&rt, "prose")));
    assert!(!rt.core().trailing_space_on_double_click_for(node_index(&rt, "memo-text")));
    assert!(!rt.core().trailing_space_on_double_click_for(node_index(&rt, "vr-0")));

    double_click(&mut rt, point_at_byte(&rt, "default-line", cfg_off));
    assert_eq!(rt.selected_text().as_deref(), Some("config"));
    double_click(&mut rt, point_at_byte(&rt, "memo-text", 1));
    assert_eq!(rt.selected_text().as_deref(), Some("memo"));
    double_click(&mut rt, point_at_byte(&rt, "vr-0", 1));
    assert_eq!(rt.selected_text().as_deref(), Some("row0"));
    double_click(&mut rt, point_at_byte(&rt, "prose", 1));
    assert_eq!(rt.selected_text(), Some(expected_default("alpha", " ")));

    // Turning root back on propagates back into the reused memo without rebuilding it.
    rt.update(|s, _| s.root_opt = Some(true));
    rt.frame(0.0);
    assert!(rt.core().trailing_space_on_double_click_for(node_index(&rt, "memo-text")));
    double_click(&mut rt, point_at_byte(&rt, "memo-text", 1));
    assert_eq!(rt.selected_text(), Some(expected_default("memo", " ")));
}

#[test]
fn dir_by_paragraph_split_pieces_inherit_trailing_space_setting() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col().size(400.0, 120.0).child(
                text("first second\nשלום עולם")
                    .key("bidi")
                    .font(style())
                    .w(360.0)
                    .selectable(true)
                    .dir_by_paragraph()
                    .trailing_space_on_double_click(false),
            )
        },
        (400.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let p0 = node_index(&rt, "p0");
    assert!(!rt.core().trailing_space_on_double_click_for(p0));
    double_click(&mut rt, point_at_byte(&rt, "p0", 2));
    assert_eq!(rt.selected_text().as_deref(), Some("first"));
}

#[test]
fn list_marker_double_click_respects_trailing_space_setting() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col().size(400.0, 120.0).role("list").children([
                row().key("li-default").role("listitem").children([
                    text("•").key("m-default").font(style()).w(16.0).role("list-marker").a11y_hidden(),
                    text("alpha beta").key("t-default").font(style()).w(200.0).selectable(true),
                ]),
                row()
                    .key("li-code")
                    .role("listitem")
                    .trailing_space_on_double_click(false)
                    .children([
                        text("•").key("m-code").font(style()).w(16.0).role("list-marker").a11y_hidden(),
                        text("alpha beta").key("t-code").font(style()).w(200.0).selectable(true),
                    ]),
            ])
        },
        (400.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let md = rect_of(&rt, "m-default");
    double_click(&mut rt, (md[0] + md[2] * 0.5, md[1] + md[3] * 0.5));
    assert_eq!(rt.selected_text(), Some(expected_default("alpha", " ")));

    let mc = rect_of(&rt, "m-code");
    double_click(&mut rt, (mc[0] + mc[2] * 0.5, mc[1] + mc[3] * 0.5));
    assert_eq!(rt.selected_text().as_deref(), Some("alpha"));
}

#[test]
fn text_fields_and_backward_word_drag_respect_trailing_space_setting() {
    struct Form {
        single_default: TextEdit,
        single_code: TextEdit,
        multi_code: TextEdit,
        multi_inherited: TextEdit,
        field_opt_in: bool,
    }

    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let sc = text_input(&s.single_code, style())
            .single_line()
            .key("single-code")
            .size(560.0, 24.0)
            .trailing_space_on_double_click(s.field_opt_in)
            .on_edit(|s: &mut Form| &mut s.single_code);
        col()
            .size(600.0, 260.0)
            .padding(8.0)
            .gap(8.0)
            .child(
                text_input(&s.single_default, style())
                    .single_line()
                    .key("single-default")
                    .size(560.0, 24.0)
                    .on_edit(|s: &mut Form| &mut s.single_default),
            )
            .child(sc)
            .child(
                text_input(&s.multi_code, style())
                    .key("multi-code")
                    .size(560.0, 60.0)
                    .trailing_space_on_double_click(false)
                    .on_edit(|s: &mut Form| &mut s.multi_code),
            )
            .child(
                col().trailing_space_on_double_click(false).child(
                    text_input(&s.multi_inherited, style())
                        .key("multi-inherited")
                        .size(560.0, 60.0)
                        .on_edit(|s: &mut Form| &mut s.multi_inherited),
                ),
            )
    }

    let mut rt = Runtime::new(
        Form {
            single_default: TextEdit::new(LINE),
            single_code: TextEdit::new(LINE),
            multi_code: TextEdit::new("let first = 1;\nvar config = ParseConfig(path);"),
            multi_inherited: TextEdit::new("one two three"),
            field_opt_in: false,
        },
        view,
        (600.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let cfg_off = LINE.find("config").unwrap() + 2;
    assert!(rt.core().trailing_space_on_double_click_for(node_index(&rt, "single-default")));
    assert!(!rt.core().trailing_space_on_double_click_for(node_index(&rt, "single-code")));
    assert!(!rt.core().trailing_space_on_double_click_for(node_index(&rt, "multi-code")));
    assert!(!rt.core().trailing_space_on_double_click_for(node_index(&rt, "multi-inherited")));

    double_click(&mut rt, point_at_byte(&rt, "single-default", cfg_off));
    assert_eq!(rt.state.single_default.selected(), expected_default("config", " "));

    double_click(&mut rt, point_at_byte(&rt, "single-code", cfg_off));
    assert_eq!(rt.state.single_code.selected(), "config");

    // Double-click "config" and drag left onto "var": anchor stays at end of "config" (byte 10),
    // never pulling in the space after "config" on Windows.
    rt.frame(rt.double_click_interval + 0.1);
    let p_cfg = point_at_byte(&rt, "single-code", cfg_off);
    let p_var = point_at_byte(&rt, "single-code", 1);
    rt.pointer_move(p_cfg.0, p_cfg.1);
    rt.pointer_down(p_cfg.0, p_cfg.1);
    rt.pointer_up(p_cfg.0, p_cfg.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(p_cfg.0, p_cfg.1);
    rt.pointer_move(p_var.0, p_var.1);
    rt.pointer_up(p_var.0, p_var.1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.single_code.anchor, rt.state.single_code.focus), (10, 0));
    assert_eq!(rt.state.single_code.selected(), "var config");

    // Multi-line code field and container-inherited field select only the word.
    let m_cfg = rt.state.multi_code.text.find("config").unwrap() + 2;
    double_click(&mut rt, point_at_byte(&rt, "multi-code", m_cfg));
    assert_eq!(rt.state.multi_code.selected(), "config");

    double_click(&mut rt, point_at_byte(&rt, "multi-inherited", 1));
    assert_eq!(rt.state.multi_inherited.selected(), "one");

    // Toggling the field back to `true` restores Windows' trailing-space rule.
    rt.update(|s, _| s.field_opt_in = true);
    rt.frame(0.0);
    assert!(rt.core().trailing_space_on_double_click_for(node_index(&rt, "single-code")));
    double_click(&mut rt, point_at_byte(&rt, "single-code", cfg_off));
    assert_eq!(rt.state.single_code.selected(), expected_default("config", " "));
}