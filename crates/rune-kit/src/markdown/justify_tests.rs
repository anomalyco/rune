//! `Markdown::justify` and `Markdown::reveal_lines`.

use rune::{Cx, Env, Runtime, col};

use super::*;

const PARA: &str = "Locking lines while text streams in loses most of total-fit's advantage. Justification needs the whole paragraph, so finished text sets each paragraph with total-fit, and streaming text holds each paragraph until it ends, then reveals it line by line in its final positions.";

fn height(src: String, justify: bool, reveal: Option<f32>) -> f32 {
    struct State {
        src: String,
        justify: bool,
        reveal: Option<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w(320.0).child(Markdown::new(s.src.clone()).justify(s.justify).reveal_lines(s.reveal).render(&MarkdownStyle::neutral(true)).key("md"))
    }
    let mut rt = Runtime::new(State { src, justify, reveal }, view, (360.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some("md")).expect("markdown").rect[3]
}

#[test]
fn atoms_keep_inline_code_with_its_padding_and_links_whole() {
    let blocks = parse_doc_with("Run `bun run check` and read [the docs](https://example.com) first.", Dialect::default()).0;
    let [Block::Para(inl)] = blocks.as_slice() else { panic!("{blocks:?}") };
    let atoms = super::render::atoms_of(inl);
    assert_eq!(atoms.len(), 2, "{atoms:?} in {:?}", inl.text);
    assert!(inl.text[atoms[0].clone()].contains("bun run check"));
    assert_eq!(&inl.text[atoms[1].clone()], "the docs");
}

#[test]
fn justified_prose_renders_every_kind_of_block() {
    let src = format!("# A heading that is long enough to wrap onto a second line here\n\n{PARA}\n\n- {PARA}\n- short item\n\n> {PARA} With `code` in it.\n\n```\nlet x = 1;\n```\n\nOne line.");
    let ragged = height(src.clone(), false, None);
    let justified = height(src, true, None);
    // Total fit may set a paragraph a line shorter, never longer than greedy plus a line.
    assert!((justified - ragged).abs() <= 3.0 * 22.4 + 0.5, "ragged {ragged}, justified {justified}");
}

#[test]
fn reveal_lines_shows_the_last_paragraphs_first_lines_and_grows_with_them() {
    let src = format!("Intro.\n\n{PARA}");
    let full = height(src.clone(), true, None);
    let line = MarkdownStyle::neutral(true).body.line_px();
    let one = height(src.clone(), true, Some(1.0));
    let two = height(src.clone(), true, Some(2.0));
    let half = height(src.clone(), true, Some(1.5));
    assert!((two - one - line).abs() < 0.5, "a line more shows a line taller: {one} {two} ({line})");
    assert!(half > one && half < two, "a fraction shows part of the next line: {one} {half} {two}");
    assert_eq!(height(src, true, Some(100.0)), full, "more lines than it has shows it all");
}