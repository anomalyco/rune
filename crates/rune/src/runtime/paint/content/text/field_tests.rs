//! Regression tests for `paint_text_field` when the visible clip band yields zero pieces
//! (empty, inverted, or scrolled past a multi-line paragraph layout), with and without display
//! transforms (`El::conceal`, `El::replace_range`).

use super::*;
use crate::el::ScrollSpec;
use crate::{Color, Cx, El, Env, Runtime, TextEdit, TextStyle, col, text_input};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn multiline_misspelled_edit() -> TextEdit {
    let mut e = TextEdit::new(
        "Thiss first paragraph has mispelled wordss.\nSecond paragraph with anotherr typo.\nThird line of draft text.",
    );
    e.focused = true;
    e.set_selection(0, 18);
    e.add_caret(46);
    e
}

fn find_field_node<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing field node `{key}`"))
}

fn leaf_for(i: usize, origin: [f32; 2], shown: [f32; 2]) -> TextLeaf {
    TextLeaf {
        i,
        text_start: 0,
        s: 1.0,
        srgb: false,
        now: 0.0,
        r: [0.0, 0.0, 320.0, 400.0],
        o: 1.0,
        color: Color::WHITE,
        tk: 1.0,
        raster: 1.0,
        scale_motion: ScaleMotion::Still,
        gliding: false,
        resting_image: true,
        place_masks: false,
        direct: false,
        ins: [0.0; 4],
        x0: 0.0,
        x1: 320.0,
        y0: 0.0,
        y1: 400.0,
        origin,
        rest_origin: origin,
        still_origin: None,
        glide: [0.0; 2],
        off: [0.0; 2],
        clip: [0.0, 0.0, 320.0, 120.0],
        fade: [0.0; 4],
        shown,
        shown_x: [0.0, 320.0],
        text_fades: false,
        input_caret: None,
        caret: None,
        selected_ink: None,
        rows: 0.0..0.0,
        inline_image_wake: None,
    }
}

#[test]
fn spellcheck_multiline_field_off_viewport_clip_above_and_below_does_not_panic() {
    struct State {
        edit: TextEdit,
        pad_top: f32,
        scrollable: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let field = text_input(&s.edit, style())
            .key("composer")
            .label("Composer")
            .w(300.0)
            .h(480.0)
            .pt(s.pad_top)
            .color(Color::WHITE)
            .spellcheck(true)
            .on_edit(|s: &mut State| &mut s.edit);
        if s.scrollable {
            col()
                .w(320.0)
                .h(120.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .key("scroller")
                .child(field)
        } else {
            col().w(320.0).h(120.0).clip_rounded(0.0).child(field)
        }
    }

    // 1. Clip band completely above the first paragraph (large top padding pushes origin past viewport).
    let mut rt_above = Runtime::new(
        State { edit: multiline_misspelled_edit(), pad_top: 260.0, scrollable: false },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_above.frame(0.0);
    let idx_above = find_field_node(&rt_above, "composer");
    assert!(
        matches!(rt_above.tree.nodes[idx_above].text_layout, Some(crate::text::TextLayout::Paragraphs(_))),
        "multi-line text_input must use TextLayout::Paragraphs"
    );

    // 2. Clip band completely below the last paragraph (scrolled past text inside tall field).
    let mut rt_below = Runtime::new(
        State { edit: multiline_misspelled_edit(), pad_top: 0.0, scrollable: true },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_below.frame(0.0);
    rt_below.wheel(100.0, 60.0, -300.0);
    rt_below.frame(0.016);
    let idx_below = find_field_node(&rt_below, "composer");
    assert!(
        matches!(rt_below.tree.nodes[idx_below].text_layout, Some(crate::text::TextLayout::Paragraphs(_))),
        "scrolled multi-line text_input must use TextLayout::Paragraphs"
    );
}

#[test]
fn spellcheck_multiline_field_with_display_transforms_and_empty_clip_does_not_panic() {
    struct State {
        edit: TextEdit,
        pad_top: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w(320.0).h(120.0).clip_rounded(0.0).child(
            text_input(&s.edit, style())
                .key("composer")
            .label("Composer")
                .w(300.0)
                .h(480.0)
                .pt(s.pad_top)
                .color(Color::WHITE)
                .spellcheck(true)
                .conceal(std::iter::once(0..5))
                .replace_range(6..11, "FIRST")
                .on_edit(|s: &mut State| &mut s.edit),
        )
    }

    let mut rt = Runtime::new(
        State { edit: multiline_misspelled_edit(), pad_top: 260.0 },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let idx = find_field_node(&rt, "composer");
    assert!(
        matches!(rt.tree.nodes[idx].text_layout, Some(crate::text::TextLayout::Paragraphs(_))),
        "multi-line transformed text_input must use TextLayout::Paragraphs"
    );
    assert!(
        rt.tree.nodes[idx].input.as_ref().is_some_and(|inp| inp.edit.has_display_transforms()),
        "field must have active display transforms"
    );
}

#[test]
fn paint_text_field_empty_inverted_and_off_viewport_shown_bands_skip_marks_and_preserve_spell_watch() {
    struct State {
        edit: TextEdit,
        with_transforms: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut inp = text_input(&s.edit, style())
            .key("composer")
            .label("Composer")
            .w(300.0)
            .h(200.0)
            .color(Color::WHITE)
            .spellcheck(true)
            .on_edit(|s: &mut State| &mut s.edit);
        if s.with_transforms {
            inp = inp.conceal(std::iter::once(0..5)).replace_range(6..11, "FIRST");
        }
        col().w(320.0).h(240.0).child(inp)
    }

    for with_transforms in [false, true] {
        let mut rt = Runtime::new(
            State { edit: multiline_misspelled_edit(), with_transforms },
            view,
            (320.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let idx = find_field_node(&rt, "composer");
        assert!(matches!(
            rt.tree.nodes[idx].text_layout,
            Some(crate::text::TextLayout::Paragraphs(_))
        ));

        // Clear spell_watch and instances, then exercise every empty-pieces_in band shape.
        rt.edit.spell_watch = None;
        let bands: &[(&str, [f32; 2])] = &[
            ("empty", [100.0, 100.0]),
            ("inverted", [300.0, 50.0]),
            ("above", [-500.0, -100.0]),
            ("below", [5000.0, 5200.0]),
        ];
        for &(label, shown) in bands {
            rt.instances.clear();
            let mut leaf = leaf_for(idx, [0.0, 0.0], shown);
            rt.core_mut().paint_text_field(&mut leaf);
            assert!(
                rt.instances.is_empty(),
                "with_transforms={with_transforms}, band={label}: empty visible band must emit no selection or spelling instances"
            );
            assert!(
                rt.edit.spell_watch.is_none(),
                "with_transforms={with_transforms}, band={label}: empty visible band must not seed or overwrite spell_watch"
            );
        }

        // Seed spell_watch with a visible band, then verify an inverted band does not disturb it.
        rt.instances.clear();
        let mut visible = leaf_for(idx, [0.0, 0.0], [0.0, 120.0]);
        rt.core_mut().paint_text_field(&mut visible);
        let before_watch = format!("{:?}", rt.edit.spell_watch);
        assert!(rt.edit.spell_watch.is_some(), "visible paint seeds spell_watch");

        rt.instances.clear();
        let mut inverted = leaf_for(idx, [0.0, 0.0], [300.0, 50.0]);
        rt.core_mut().paint_text_field(&mut inverted);
        assert!(rt.instances.is_empty());
        assert_eq!(
            format!("{:?}", rt.edit.spell_watch),
            before_watch,
            "with_transforms={with_transforms}: inverted band must preserve existing spell_watch state"
        );
    }
}