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
        loop_vis: true,
        input_caret: None,
        caret: None,
        selected_ink: None,
        rows: 0.0..0.0,
        inline_image_wake: None, ca_caret_eligible: false, caret_mark: 0,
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
        matches!(rt_above.tree.nodes[idx_above].text_layout(), Some(crate::text::TextLayout::Paragraphs(_))),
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
        matches!(rt_below.tree.nodes[idx_below].text_layout(), Some(crate::text::TextLayout::Paragraphs(_))),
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
        matches!(rt.tree.nodes[idx].text_layout(), Some(crate::text::TextLayout::Paragraphs(_))),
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
            rt.tree.nodes[idx].text_layout(),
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

fn glyph_x_bounds<S: 'static>(rt: &Runtime<S>, key: &str, scale: f32) -> (f32, f32) {
    let [_, y, _, h] = rt.presented(key).expect("presented rect").0;
    let (y0, y1) = (y * scale, (y + h) * scale);
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    let mut count = 0usize;
    for inst in &rt.instances {
        if inst.kind() != Some(crate::render::Kind::Glyph) || inst.fill[3] <= 0.0 {
            continue;
        }
        let cy = inst.rect[1] + inst.rect[3] * 0.5;
        if !(y0..y1).contains(&cy) {
            continue;
        }
        let gx0 = inst.rect[0].max(inst.clip[0]);
        let gx1 = (inst.rect[0] + inst.rect[2]).min(inst.clip[2]);
        if gx1 <= gx0 {
            continue;
        }
        lo = lo.min(gx0);
        hi = hi.max(gx1);
        count += 1;
    }
    assert!(count > 0, "expected visible glyph quads for `{key}` at scale={scale}");
    (lo, hi)
}

#[derive(Clone, Copy)]
struct AlignPairCase {
    align: crate::Align,
    dir: crate::Direction,
    single_line: bool,
    nowrap: bool,
    focused: bool,
    pad: [f32; 2],
    width: f32,
    height: f32,
    text: &'static str,
    use_body_tok: bool,
}

fn render_align_pair(case: AlignPairCase, scale: f32) -> ((f32, f32), (f32, f32), [f32; 4], [f32; 4], crate::el::Flow) {
    struct State {
        empty: TextEdit,
        filled: TextEdit,
        case: AlignPairCase,
    }
    fn build(edit: &TextEdit, key: &'static str, c: AlignPairCase) -> El {
        let st = if c.use_body_tok { crate::tok::type_::BODY } else { style() };
        let mut e = text_input(edit, st)
            .key(key)
            .size(c.width, c.height)
            .pl(c.pad[0])
            .pr(c.pad[1])
            .dir(c.dir)
            .align(c.align)
            .color(Color::BLACK)
            .placeholder(c.text, Color::BLACK);
        if c.single_line {
            e = e.single_line();
        } else if c.nowrap {
            e = e.nowrap();
        }
        if key == "empty" {
            e.on_edit(|s: &mut State| &mut s.empty)
        } else {
            e.on_edit(|s: &mut State| &mut s.filled)
        }
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .padding(16.0)
            .gap(12.0)
            .child(build(&s.empty, "empty", s.case))
            .child(build(&s.filled, "filled", s.case))
    }

    let mut empty = TextEdit::default();
    let mut filled = TextEdit::new(case.text);
    empty.focused = case.focused;
    filled.focused = case.focused;
    let mut rt = Runtime::new(
        State { empty, filled, case },
        view,
        (case.width + 64.0, case.height * 2.0 + 64.0),
        Env::new(false, scale),
    );
    rt.frame(0.0);
    let empty_bounds = glyph_x_bounds(&rt, "empty", scale);
    let filled_bounds = glyph_x_bounds(&rt, "filled", scale);
    let rect = rt.presented("empty").expect("empty rect").0;
    let empty_idx = find_field_node(&rt, "empty");
    let inset = rt.node_inset(&rt.tree.nodes[empty_idx]);
    let filled_idx = find_field_node(&rt, "filled");
    let flow = rt.tree.nodes[filled_idx]
        .text_layout()
        .as_ref()
        .expect("filled layout")
        .view()
        .flow();
    (empty_bounds, filled_bounds, rect, inset, flow)
}

#[test]
fn placeholder_align_matches_entered_text_multiline_ltr() {
    for scale in [1.0, 2.0] {
        let mut results = Vec::new();
        for align in [crate::Align::Start, crate::Align::Center, crate::Align::End] {
            let (ph, txt, rect, _, flow) = render_align_pair(
                AlignPairCase {
                    align,
                    dir: crate::Direction::Ltr,
                    single_line: false,
                    nowrap: false,
                    focused: false,
                    pad: [0.0, 0.0],
                    width: 240.0,
                    height: 40.0,
                    text: "Sample",
                    use_body_tok: true,
                },
                scale,
            );
            assert_eq!(flow, crate::el::Flow::Ltr);
            assert!(
                (ph.0 - txt.0).abs() <= 1e-3 && (ph.1 - txt.1).abs() <= 1e-3,
                "scale={scale} align={align:?}: placeholder {ph:?} != entered {txt:?}"
            );
            let box_mid = (rect[0] + rect[2] * 0.5) * scale;
            if align == crate::Align::Center {
                let ph_mid = (ph.0 + ph.1) * 0.5;
                assert!(
                    (ph_mid - box_mid).abs() <= 2.0 * scale,
                    "scale={scale}: centered placeholder midpoint {ph_mid} not near box center {box_mid}"
                );
            }
            results.push(ph);
        }
        assert!(
            results[0].0 + 20.0 * scale < results[1].0 && results[1].0 + 20.0 * scale < results[2].0,
            "scale={scale}: expected LTR Start < Center < End, got {results:?}"
        );
    }
}

#[test]
fn placeholder_align_matches_entered_text_multiline_rtl() {
    for scale in [1.0, 2.0] {
        let mut results = Vec::new();
        for align in [crate::Align::Start, crate::Align::Center, crate::Align::End] {
            let (ph, txt, rect, inset, flow) = render_align_pair(
                AlignPairCase {
                    align,
                    dir: crate::Direction::Rtl,
                    single_line: false,
                    nowrap: false,
                    focused: false,
                    pad: [20.0, 8.0],
                    width: 240.0,
                    height: 40.0,
                    text: "Sample",
                    use_body_tok: false,
                },
                scale,
            );
            assert_eq!(flow, crate::el::Flow::Rtl);
            assert!(
                (ph.0 - txt.0).abs() <= 1e-3 && (ph.1 - txt.1).abs() <= 1e-3,
                "RTL scale={scale} align={align:?}: placeholder {ph:?} != entered {txt:?}"
            );
            let content_x0 = (rect[0] + inset[0]) * scale;
            let content_x1 = (rect[0] + rect[2] - inset[2]) * scale;
            if align == crate::Align::Center {
                let ph_mid = (ph.0 + ph.1) * 0.5;
                let box_mid = (content_x0 + content_x1) * 0.5;
                assert!(
                    (ph_mid - box_mid).abs() <= 2.0 * scale,
                    "RTL scale={scale}: centered placeholder midpoint {ph_mid} not near {box_mid}"
                );
            }
            results.push(ph);
        }
        assert!(
            results[2].0 + 20.0 * scale < results[1].0 && results[1].0 + 20.0 * scale < results[0].0,
            "RTL scale={scale}: expected End < Center < Start, got {results:?}"
        );
    }
}

#[test]
fn placeholder_align_matches_entered_text_single_line_ltr_and_rtl() {
    for scale in [1.0, 2.0] {
        for dir in [crate::Direction::Ltr, crate::Direction::Rtl] {
            for focused in [false, true] {
                let mut results = Vec::new();
                for align in [crate::Align::Start, crate::Align::Center, crate::Align::End] {
                    let (ph, txt, _, _, flow) = render_align_pair(
                        AlignPairCase {
                            align,
                            dir,
                            single_line: true,
                            nowrap: false,
                            focused,
                            pad: [12.0, 12.0],
                            width: 240.0,
                            height: 40.0,
                            text: "Sample",
                            use_body_tok: false,
                        },
                        scale,
                    );
                    let expected_flow = match dir {
                        crate::Direction::Rtl => crate::el::Flow::Rtl,
                        _ => crate::el::Flow::Ltr,
                    };
                    assert_eq!(flow, expected_flow);
                    assert!(
                        (ph.0 - txt.0).abs() <= 1e-3 && (ph.1 - txt.1).abs() <= 1e-3,
                        "single_line dir={dir:?} focused={focused} scale={scale} align={align:?}: placeholder {ph:?} != entered {txt:?}"
                    );
                    results.push(ph);
                }
                if dir == crate::Direction::Ltr {
                    assert!(
                        results[0].0 + 20.0 * scale < results[1].0 && results[1].0 + 20.0 * scale < results[2].0,
                        "single_line LTR focused={focused} scale={scale}: expected Start < Center < End, got {results:?}"
                    );
                } else {
                    assert!(
                        results[2].0 + 20.0 * scale < results[1].0 && results[1].0 + 20.0 * scale < results[0].0,
                        "single_line RTL focused={focused} scale={scale}: expected End < Center < Start, got {results:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn placeholder_align_matches_entered_text_nowrap_multiline_and_single_line_clip() {
    // Unwrapped multi-line (.nowrap()) matches entered text across alignments and directions.
    for dir in [crate::Direction::Ltr, crate::Direction::Rtl] {
        for align in [crate::Align::Start, crate::Align::Center, crate::Align::End] {
            let (ph, txt, _, _, _) = render_align_pair(
                AlignPairCase {
                    align,
                    dir,
                    single_line: false,
                    nowrap: true,
                    focused: false,
                    pad: [8.0, 8.0],
                    width: 240.0,
                    height: 40.0,
                    text: "Sample",
                    use_body_tok: false,
                },
                1.0,
            );
            assert!(
                (ph.0 - txt.0).abs() <= 1e-3 && (ph.1 - txt.1).abs() <= 1e-3,
                "nowrap dir={dir:?} align={align:?}: placeholder {ph:?} != entered {txt:?}"
            );
        }
    }

    // Overflowing aligned single-line placeholder clips to the content box just like entered text.
    const LONG: &str = "A very long placeholder string that overflows the single-line input box";
    for dir in [crate::Direction::Ltr, crate::Direction::Rtl] {
        for align in [crate::Align::Start, crate::Align::Center, crate::Align::End] {
            let (ph, txt, rect, _, _) = render_align_pair(
                AlignPairCase {
                    align,
                    dir,
                    single_line: true,
                    nowrap: false,
                    focused: false,
                    pad: [8.0, 8.0],
                    width: 120.0,
                    height: 36.0,
                    text: LONG,
                    use_body_tok: false,
                },
                1.0,
            );
            let x0 = rect[0] + 8.0;
            let x1 = rect[0] + rect[2] - 8.0;
            assert!(
                ph.0 >= x0 - 0.5 && ph.1 <= x1 + 0.5,
                "overflow dir={dir:?} align={align:?}: placeholder {ph:?} escaped [{x0}, {x1}]"
            );
            assert!(
                (ph.0 - txt.0).abs() <= 1e-3 && (ph.1 - txt.1).abs() <= 1e-3,
                "overflow dir={dir:?} align={align:?}: placeholder {ph:?} != entered {txt:?}"
            );
        }
    }
}