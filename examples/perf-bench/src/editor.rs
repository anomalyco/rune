//! Multi-paragraph text editor typing benchmark (single-character insert + backspace cycle).

use std::fmt::Write as _;
use std::hint::black_box;

use rune::text::TextSystem;
use rune::{
    Color, Cx, El, Env, Ime, Key, KeyEvent, Runtime, ScrollSpec, TextEdit, TextStyle, col,
    text_input,
};

use crate::report::{BenchResult, measure};

const BG: Color = Color {
    r: 0.012,
    g: 0.014,
    b: 0.018,
    a: 1.0,
};

struct EditorState {
    doc: TextEdit,
}

fn editor_style() -> TextStyle {
    TextStyle::new(15.0, 400.0).lh(22.0)
}

fn editor_view(s: &EditorState, _: &mut Cx<EditorState>) -> El {
    col().w_full().h_full().fill(BG).child(
        col()
            .key("editor-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                col().w_full().px(28.0).py(20.0).child(
                    text_input(&s.doc, editor_style())
                        .key("editor")
                        .w_full()
                        .color(Color::WHITE)
                        .on_edit(|s: &mut EditorState| &mut s.doc)
                        .on_submit(|s: &mut EditorState, _| s.doc.insert("\n")),
                ),
            ),
    )
}

fn sample_document(paragraphs: usize) -> String {
    const LINES: &[&str] = &[
        "Amber lantern orchard quiet harbor, copper meadow signal drift under a steady wind.",
        "Pebble willow ember tide along the breakwater while the layout engine shapes paragraphs.",
        "Juniper kestrel lumen and nimbus opal prism remain crisp at high refresh rates.",
        "Deterministic prose keeps wrapping widths and line counts identical across every run.",
    ];
    let mut out = String::with_capacity(paragraphs * 320);
    for p in 0..paragraphs {
        writeln!(
            out,
            "Paragraph {}: {} {} {}",
            p + 1,
            LINES[p % LINES.len()],
            LINES[(p + 1) % LINES.len()],
            LINES[(p + 2) % LINES.len()],
        )
        .ok();
        if p + 1 < paragraphs {
            out.push('\n');
        }
    }
    out
}

pub(crate) fn run_editor_typing(runs: usize) -> BenchResult {
    let body = sample_document(48);
    let mid = body[..body.len() / 2].rfind(' ').map_or(0, |i| i + 1);
    let mut doc = TextEdit::new(&body);
    doc.focused = true;
    doc.set_caret(mid);

    let mut fonts = TextSystem::default();
    fonts.set_respect_user_font_smoothing(false);
    fonts.layout_rich("Warm fonts", &[], editor_style(), 2.0, None);
    for _ in 0..3 {
        fonts.end_commit();
    }

    let mut rt = Runtime::with_text(
        EditorState { doc },
        editor_view,
        (820.0, 900.0),
        Env::new(true, 2.0),
        fonts,
    );
    rt.frame(0.0);
    for _ in 0..30 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }

    let doc_bytes = rt.state.doc.text.len();
    let res = measure(
        "editor_typing",
        "editor",
        "us",
        5,
        runs,
        2,
        |_| {
            // Insert one character, commit a frame, then backspace it and commit a frame so the
            // document stays at steady length across measured iterations.
            rt.ime(Ime::Commit("a".into()));
            rt.frame(1.0 / 120.0);
            rt.key(KeyEvent::from(Key::Backspace));
            rt.frame(1.0 / 120.0);
            black_box(rt.instances().len());
        },
        String::new(),
    );
    BenchResult {
        notes: format!("48 paragraphs ({doc_bytes} B), insert+backspace per frame"),
        ..res
    }
}
