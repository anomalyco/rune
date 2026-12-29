//! Double-click word selection without trailing whitespace on Windows across `DiffView`,
//! `CodeEditor`, `TextInput`, `TextArea`, and `TextField` (#3574).

use rune::runtime::ElementInfo;
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, col};
use rune_kit::diff::{Annotation, DiffMode, DiffState, DiffView, FileDiff, LineRef, Side};
use rune_kit::{CodeEditor, Kit, TextArea, TextField, TextInput};

use crate::support::{settle, tick};

const SCALE: f32 = 1.0;
const LINE: &str = "var config = ParseConfig(path) ?? Default;";

fn win_word(word: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{word} ")
    } else {
        word.to_owned()
    }
}

fn find_suffix<S>(rt: &Runtime<S>, suffix: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("no element ending with {suffix:?}"))
}

/// Centres (points) of painted glyphs inside element `e`, ordered left-to-right.
fn line_glyphs<S>(rt: &Runtime<S>, e: &ElementInfo) -> Vec<(f32, f32)> {
    let nodes = rt.spatial_nodes();
    let mut out: Vec<(f32, f32)> = rt
        .instances
        .iter()
        .filter(|i| i.kind() == Some(rune::render::Kind::Glyph))
        .map(|i| {
            let off = nodes.get(usize::from(i.spatial_id())).map_or([0.0; 2], |n| n.offset);
            ((i.rect[0] + off[0] + i.rect[2] * 0.5) / SCALE, (i.rect[1] + off[1] + i.rect[3] * 0.5) / SCALE)
        })
        .filter(|&(x, y)| {
            x >= e.rect[0]
                && x <= e.rect[0] + e.rect[2]
                && y >= e.rect[1]
                && y <= e.rect[1] + e.rect[3]
        })
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

fn non_space_index(s: &str, needle: &str) -> usize {
    let byte = s.find(needle).unwrap_or_else(|| panic!("missing {needle:?} in {s:?}"));
    s[..byte].chars().filter(|c| !c.is_whitespace()).count() + 1
}

fn double_click<S: 'static>(rt: &mut Runtime<S>, (x, y): (f32, f32)) {
    rt.frame(1.0);
    rt.pointer_move(x, y);
    tick(rt);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    tick(rt);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    tick(rt);
}

#[test]
fn diff_view_double_click_excludes_trailing_space_by_default_and_allows_opt_in() {
    struct App {
        diff: DiffState,
        note: TextEdit,
        trailing: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let diff = DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
            .trailing_space_on_double_click(s.trailing)
            .annotation(|s: &App, _: &Annotation| {
                let k_note = Kit::neutral(true);
                TextArea::new(&s.note)
                    .label("Comment")
                    .rows(2)
                    .width(Some(360.0))
                    .on_edit(|s: &mut App| &mut s.note)
                    .build(&k_note)
                    .key("comment")
            })
            .build(s, &k);
        col().w_full().h_full().child(diff)
    }

    let old = format!("keep line\n{LINE}\nend");
    let new = format!("keep line\n{LINE}\nend updated");
    let mut diff = DiffState::new(vec![FileDiff::from_texts("config.cs", &old, &new)]);
    diff.set_annotations(vec![Annotation::new(0, LineRef::new(Side::New, 2), "c1")]);

    let mut rt = Runtime::new(
        App {
            diff,
            note: TextEdit::new("prose comment here"),
            trailing: false,
        },
        view,
        (1000.0, 420.0),
        Env::new(true, SCALE),
    );
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(0.0);
    settle(&mut rt, 1.0 / 60.0, 60);

    // Unified mode: `var`, `config`, and `ParseConfig` select without trailing space.
    let code_el = find_suffix(&rt, "/df0.c2/line/code/text");
    let g = line_glyphs(&rt, &code_el);
    double_click(&mut rt, g[non_space_index(LINE, "var")]);
    assert_eq!(rt.selected_text().as_deref(), Some("var"));

    double_click(&mut rt, g[non_space_index(LINE, "config")]);
    assert_eq!(rt.selected_text().as_deref(), Some("config"));
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    tick(&mut rt);
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some("config"));

    double_click(&mut rt, g[non_space_index(LINE, "ParseConfig")]);
    assert_eq!(rt.selected_text().as_deref(), Some("ParseConfig"));

    // Comment annotation TextArea keeps the default prose Windows rule.
    let note_el = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.contains("/comment/") && e.key.as_deref() == Some("input"))
        .expect("annotation comment input");
    let ng = line_glyphs(&rt, &note_el);
    double_click(&mut rt, ng[non_space_index("prose comment here", "prose")]);
    assert_eq!(rt.state.note.selected(), win_word("prose"));

    // Opting back in via `DiffView::trailing_space_on_double_click(true)` refreshes memoized rows.
    rt.update(|s, _| s.trailing = true);
    rt.frame(0.0);
    settle(&mut rt, 1.0 / 60.0, 30);
    let code_el = find_suffix(&rt, "/df0.c2/line/code/text");
    let g = line_glyphs(&rt, &code_el);
    double_click(&mut rt, g[non_space_index(LINE, "config")]);
    assert_eq!(rt.selected_text(), Some(win_word("config")));

    // Split mode defaults to no trailing space on both old and new panes.
    rt.update(|s, _| {
        s.trailing = false;
        s.diff.set_annotations(Vec::new());
        s.diff.set_mode(DiffMode::Split);
    });
    rt.frame(0.0);
    settle(&mut rt, 1.0 / 60.0, 30);
    for side in ["/df0.c2/old/code/text", "/df0.c2/new/code/text"] {
        let el = find_suffix(&rt, side);
        let sg = line_glyphs(&rt, &el);
        double_click(&mut rt, sg[non_space_index(LINE, "config")]);
        assert_eq!(rt.selected_text().as_deref(), Some("config"), "split {side}");
    }
}

#[test]
fn kit_fields_and_code_editor_honor_trailing_space_on_double_click() {
    struct Form {
        ti_default: TextEdit,
        ti_code: TextEdit,
        ta_default: TextEdit,
        ta_code: TextEdit,
        tf_code: TextEdit,
        scoped_ti: TextEdit,
        scoped_opt_in: TextEdit,
        editor_default: TextEdit,
        editor_prose: TextEdit,
    }

    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(8.0)
            .gap(6.0)
            .child(
                TextInput::new(&s.ti_default)
                    .label("TI default")
                    .width(Some(420.0))
                    .on_edit(|s: &mut Form| &mut s.ti_default)
                    .build(&k)
                    .key("ti-default"),
            )
            .child(
                TextInput::new(&s.ti_code)
                    .label("TI code")
                    .width(Some(420.0))
                    .trailing_space_on_double_click(false)
                    .on_edit(|s: &mut Form| &mut s.ti_code)
                    .build(&k)
                    .key("ti-code"),
            )
            .child(
                TextArea::new(&s.ta_default)
                    .label("TA default")
                    .rows(1)
                    .width(Some(420.0))
                    .on_edit(|s: &mut Form| &mut s.ta_default)
                    .build(&k)
                    .key("ta-default"),
            )
            .child(
                TextArea::new(&s.ta_code)
                    .label("TA code")
                    .rows(1)
                    .width(Some(420.0))
                    .trailing_space_on_double_click(false)
                    .on_edit(|s: &mut Form| &mut s.ta_code)
                    .build(&k)
                    .key("ta-code"),
            )
            .child(
                TextField::new("TF code", &s.tf_code)
                    .trailing_space_on_double_click(false)
                    .on_edit(|s: &mut Form| &mut s.tf_code)
                    .build(&k)
                    .w(420.0)
                    .key("tf-code"),
            )
            .child(
                col()
                    .gap(6.0)
                    .trailing_space_on_double_click(false)
                    .child(
                        TextInput::new(&s.scoped_ti)
                            .label("Scoped")
                            .width(Some(420.0))
                            .on_edit(|s: &mut Form| &mut s.scoped_ti)
                            .build(&k)
                            .key("scoped-ti"),
                    )
                    .child(
                        TextInput::new(&s.scoped_opt_in)
                            .label("Scoped opt in")
                            .width(Some(420.0))
                            .trailing_space_on_double_click(true)
                            .on_edit(|s: &mut Form| &mut s.scoped_opt_in)
                            .build(&k)
                            .key("scoped-opt-in"),
                    ),
            )
            .child(
                CodeEditor::new(&s.editor_default)
                    .label("Editor default")
                    .rows(1)
                    .width(Some(420.0))
                    .on_edit(|s: &mut Form| &mut s.editor_default)
                    .build(&k)
                    .key("ed-default"),
            )
            .child(
                CodeEditor::new(&s.editor_prose)
                    .label("Editor prose")
                    .rows(1)
                    .width(Some(420.0))
                    .trailing_space_on_double_click(true)
                    .on_edit(|s: &mut Form| &mut s.editor_prose)
                    .build(&k)
                    .key("ed-prose"),
            )
    }

    let sample = "var config = 1;";
    let mut rt = Runtime::new(
        Form {
            ti_default: TextEdit::new(sample),
            ti_code: TextEdit::new(sample),
            ta_default: TextEdit::new(sample),
            ta_code: TextEdit::new(sample),
            tf_code: TextEdit::new(sample),
            scoped_ti: TextEdit::new(sample),
            scoped_opt_in: TextEdit::new(sample),
            editor_default: TextEdit::new(sample),
            editor_prose: TextEdit::new(sample),
        },
        view,
        (520.0, 820.0),
        Env::new(true, SCALE),
    );
    rt.frame(0.0);

    let click_word = |rt: &mut Runtime<Form>, key_prefix: &str| {
        let el = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.path.contains(key_prefix) && e.key.as_deref() == Some("input"))
            .unwrap_or_else(|| panic!("no input under {key_prefix}"));
        let g = line_glyphs(rt, &el);
        double_click(rt, g[non_space_index(sample, "config")]);
    };

    click_word(&mut rt, "ti-default");
    assert_eq!(rt.state.ti_default.selected(), win_word("config"));
    click_word(&mut rt, "ti-code");
    assert_eq!(rt.state.ti_code.selected(), "config");

    click_word(&mut rt, "ta-default");
    assert_eq!(rt.state.ta_default.selected(), win_word("config"));
    click_word(&mut rt, "ta-code");
    assert_eq!(rt.state.ta_code.selected(), "config");

    click_word(&mut rt, "tf-code");
    assert_eq!(rt.state.tf_code.selected(), "config");

    click_word(&mut rt, "scoped-ti");
    assert_eq!(rt.state.scoped_ti.selected(), "config");
    click_word(&mut rt, "scoped-opt-in");
    assert_eq!(rt.state.scoped_opt_in.selected(), win_word("config"));

    click_word(&mut rt, "ed-default");
    assert_eq!(rt.state.editor_default.selected(), "config");
    click_word(&mut rt, "ed-prose");
    assert_eq!(rt.state.editor_prose.selected(), win_word("config"));
}