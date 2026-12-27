//! Headless Runtime tests for `El::word_spacing`, `El::font_width`, and inherited
//! `El::font_synthesis` (including descendant overrides and memo invalidation).

use crate::el::{col, text};
use crate::text::PositionedItem;
use crate::{Env, FontWidth, Runtime, SpanStyle, TextStyle, memo};

const INTER: &[u8] = include_bytes!("../../../assets/web/Inter-Regular.ttf");

fn single_layout<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a crate::text::BrokenParagraph {
    let n = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some(key))
        .expect("node by key");
    n.text_layout().expect("text layout").single().expect("single layout")
}

fn first_synth(layout: &crate::text::BrokenParagraph) -> (bool, Option<f32>) {
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let s = gr.run().synthesis();
            return (s.embolden(), s.skew());
        }
    }
    panic!("expected at least one glyph run");
}

#[test]
fn el_font_synthesis_inherits_overrides_and_invalidates_memo() {
    let ts = crate::text::TextSystem::new(&[INTER], ("Inter", "Inter"));
    let mut rt = Runtime::with_text(
        false,
        |allow: &bool, _| {
            let italic = TextStyle::new(14.0, 400.0).italic();
            col()
                .w(400.0)
                .child(
                    col()
                        .font_synthesis(*allow, *allow)
                        .child(col().child(text("upright").key("inherited").font(italic)))
                        .child(memo("synth-memo", 0u32, move || {
                            text("memoized").key("memoized").font(italic)
                        }))
                        .child(
                            col()
                                .font_synthesis(true, true)
                                .child(text("reopened").key("reopened").font(italic)),
                        )
                        .child(text("bold").key("bold").font(TextStyle::new(14.0, 900.0))),
                )
                .child(text("default").key("default").font(italic))
        },
        (400.0, 200.0),
        Env::default(),
        ts,
    );
    rt.frame(0.0);
    assert_eq!(first_synth(single_layout(&rt, "inherited")).1, None);
    assert_eq!(first_synth(single_layout(&rt, "memoized")).1, None);
    assert!(first_synth(single_layout(&rt, "reopened")).1.is_some());
    assert!(!first_synth(single_layout(&rt, "bold")).0);
    assert!(first_synth(single_layout(&rt, "default")).1.is_some());

    // Toggling ancestor font_synthesis back on updates inherited and memoized descendants.
    assert!(rt.update_if(|allow, _| {
        *allow = true;
        true
    }));
    rt.frame(0.016);
    assert!(first_synth(single_layout(&rt, "inherited")).1.is_some());
    assert!(first_synth(single_layout(&rt, "memoized")).1.is_some());
    assert!(first_synth(single_layout(&rt, "bold")).0);
}

#[test]
fn el_word_spacing_and_default_zero_alloc() {
    let plain_el = text("hello").word_spacing(0.0).word_spacing(-0.0).font_width(FontWidth::NORMAL);
    assert!(plain_el.text.as_deref().expect("text spec").cold.get().is_none());

    let ts = crate::text::TextSystem::new(&[INTER], ("Inter", "Inter"));
    let mut rt = Runtime::with_text(
        (),
        |_: &(), _| {
            let style = TextStyle::new(14.0, 400.0);
            col()
                .w(600.0)
                .child(text("one two three").key("plain").font(style))
                .child(text("one two three").key("elem").font(style).word_spacing(5.0))
                .child(
                    text("one two three")
                        .key("span")
                        .font(style)
                        .span_style(SpanStyle::new(0, 7).word_spacing(5.0)),
                )
        },
        (600.0, 200.0),
        Env::default(),
        ts,
    );
    rt.frame(0.0);
    let w_plain = single_layout(&rt, "plain").width();
    let w_elem = single_layout(&rt, "elem").width();
    let w_span = single_layout(&rt, "span").width();
    assert!((w_elem - w_plain - 10.0).abs() < 0.05, "plain={w_plain} elem={w_elem}");
    assert!((w_span - w_plain - 5.0).abs() < 0.05, "plain={w_plain} span={w_span}");
}
