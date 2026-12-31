//! Runtime, snapshot, and CPU-rasterization regression tests verifying that selected text,
//! multiline text fields, text marks, zoomed text, and stacked `selection_group` texts emit zero
//! vertically overlapping highlight rectangles and zero double-blended seam pixels.

use bytemuck::Zeroable;

use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::render::{Instance, KIND_GLYPH, KIND_RECT, NO_CLIP};
use crate::{
    Color, Cx, El, Env, PaintCommand, Runtime, SelectionStyle, TextEdit, TextMark, TextStyle, col,
    text, text_input,
};

const SEL_BLUE: Color = Color { r: 0.0, g: 0.45, b: 1.0, a: 0.35 };
const WRAPPED_TEXT: &str = "Selected text highlighting must never overlap vertically between \
consecutive wrapped lines or create bright double-blended seams across fractional DPI scales \
when rendering wrapped paragraphs and editable multiline fields.";

fn selection_instances(instances: &[Instance]) -> Vec<&Instance> {
    instances
        .iter()
        .filter(|i| {
            i.kind() == Some(crate::render::Kind::Rect)
                && i.params[0] == 0.0
                && i.fill[3] > 0.05
                && i.fill[3] < 0.95
                && i.fill[2] > i.fill[0]
        })
        .collect()
}

fn assert_no_rect_overlaps(rects: &[[f32; 4]], label: &str) {
    for a in 0..rects.len() {
        for b in (a + 1)..rects.len() {
            let ra = rects[a];
            let rb = rects[b];
            let h_overlap = ra[0] < rb[0] + rb[2] - 1e-3 && rb[0] < ra[0] + ra[2] - 1e-3;
            let v_overlap = ra[1] < rb[1] + rb[3] - 1e-3 && rb[1] < ra[1] + ra[3] - 1e-3;
            assert!(
                !(h_overlap && v_overlap),
                "{label}: overlapping highlight rects [{a}]={ra:?} and [{b}]={rb:?}"
            );
        }
    }
}

fn assert_no_double_blended_pixels<S: 'static>(
    rt: &mut Runtime<S>,
    size_px: (u32, u32),
    label: &str,
) {
    let core = rt.core_mut();
    let first_sel = *selection_instances(&core.instances)
        .first()
        .unwrap_or_else(|| panic!("{label}: expected at least one selection instance"));

    let mut painter = CpuPainter::new(1);
    painter.fill_masks(&mut core.text.atlas);

    // Measure the exact single-pass blended brightness of `first_sel.fill` over black.
    let ref_inst = Instance {
        rect: [0.0, 0.0, 16.0, 16.0],
        radii: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
        ..*first_sel
    };
    let mut ref_buf = vec![0u8; 16 * 16 * 4];
    let mut ref_painter = CpuPainter::new(1);
    let ref_insts = [ref_inst];
    let ref_scene = Scene::new(&ref_insts, &core.text.atlas, &core.images, (16, 16), core.clear_color())
        .srgb_blend(core.srgb_blend());
    ref_painter
        .paint(&ref_scene, &mut Target::with_stride(&mut ref_buf, 16, 16, 16 * 4))
        .expect("reference CPU paint");
    let center = (8 * 16 + 8) * 4;
    let single_peak = ref_buf[center].max(ref_buf[center + 1]).max(ref_buf[center + 2]);
    assert!(single_peak > 20, "{label}: expected visible selection fill, got peak={single_peak}");

    let mut buf = vec![0u8; (size_px.0 * size_px.1 * 4) as usize];
    let scene = Scene::new(&core.instances, &core.text.atlas, &core.images, size_px, core.clear_color())
        .srgb_blend(core.srgb_blend());
    painter
        .paint(&scene, &mut Target::with_stride(&mut buf, size_px.0, size_px.1, size_px.0 as usize * 4))
        .expect("scene CPU paint");

    let mut max_seen = 0u8;
    let mut bright_px: Option<(u32, u32, [u8; 4])> = None;
    for y in 0..size_px.1 {
        for x in 0..size_px.0 {
            let idx = ((y * size_px.0 + x) * 4) as usize;
            let px = [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]];
            let peak = px[0].max(px[1]).max(px[2]);
            if peak > max_seen {
                max_seen = peak;
            }
            if peak > single_peak + 2 && bright_px.is_none() {
                bright_px = Some((x, y, px));
            }
        }
    }
    assert!(
        max_seen >= single_peak.saturating_sub(2),
        "{label}: selection did not paint visibly (max_seen={max_seen}, expected ~{single_peak})"
    );
    assert!(
        bright_px.is_none(),
        "{label}: found double-blended seam pixel brighter than single selection alpha ({single_peak}): {bright_px:?}"
    );
}

#[test]
fn wrapped_selectable_text_and_zoom_have_zero_overlap_and_zero_double_blend() {
    struct State {
        lh: f32,
        zoom: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.5, 400.0).lh(s.lh);
        let mut t = text(WRAPPED_TEXT)
            .key("prose")
            .font(style)
            .w(210.0)
            .wrap()
            .color(Color::BLACK)
            .selectable(true)
            .selection_color(SEL_BLUE);
        if s.zoom != 1.0 {
            t = t.scale(s.zoom);
        }
        col()
            .size(320.0, 320.0)
            .fill(Color::BLACK)
            .padding(20.0)
            .child(t)
    }

    for (lh, zoom) in [(23.0_f32, 1.0_f32), (22.4_f32, 1.0_f32), (23.0_f32, 1.1_f32)] {
        let mut rt = Runtime::new(State { lh, zoom }, view, (320.0, 320.0), Env::new(true, 1.5));
        rt.frame(0.0);
        rt.update(|_, tx| tx.select_all_text("prose"));
        rt.frame(0.0);

        let label = format!("selectable lh={lh} zoom={zoom}");
        let rects: Vec<[f32; 4]> = selection_instances(&rt.core().instances)
            .into_iter()
            .map(|i| i.rect)
            .collect();
        assert!(rects.len() >= 5, "{label}: expected >= 5 line rects, got {}", rects.len());
        assert_no_rect_overlaps(&rects, &label);
        assert_no_double_blended_pixels(&mut rt, (480, 480), &label);

        let snap = rt.frame_snapshot(0.0).snapshot;
        let snap_rects: Vec<[f32; 4]> = snap
            .commands
            .iter()
            .filter_map(|c| match c {
                PaintCommand::Fill { role: "selection", shape, .. } => Some(shape.rect),
                _ => None,
            })
            .collect();
        assert!(snap_rects.len() >= 5, "{label}: expected >= 5 snapshot selection fills");
        assert_no_rect_overlaps(&snap_rects, &format!("{label} snapshot"));
    }
}

#[test]
fn multiline_text_input_selection_has_zero_overlap_and_zero_double_blend() {
    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.5, 400.0).lh(23.0);
        col()
            .size(320.0, 320.0)
            .fill(Color::BLACK)
            .padding(12.0)
            .child(
                text_input(&s.edit, style)
                    .key("editor")
                    .size(220.0, 280.0)
                    .color(Color::BLACK)
                    .selection_color(SEL_BLUE)
                    .on_edit(|s: &mut State| &mut s.edit),
            )
    }
    let mut edit = TextEdit::new(WRAPPED_TEXT);
    edit.focused = true;
    edit.set_selection(0, WRAPPED_TEXT.len());

    let mut rt = Runtime::new(State { edit }, view, (320.0, 320.0), Env::new(true, 1.5));
    rt.frame(0.0);

    let rects: Vec<[f32; 4]> = selection_instances(&rt.core().instances)
        .into_iter()
        .map(|i| i.rect)
        .collect();
    assert!(rects.len() >= 5, "text_input: expected >= 5 line rects, got {}", rects.len());
    assert_no_rect_overlaps(&rects, "text_input");
    assert_no_double_blended_pixels(&mut rt, (480, 480), "text_input");

    let snap = rt.frame_snapshot(0.0).snapshot;
    let snap_rects: Vec<[f32; 4]> = snap
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill { role: "selection", shape, .. } => Some(shape.rect),
            _ => None,
        })
        .collect();
    assert!(snap_rects.len() >= 5, "text_input snapshot: expected >= 5 fills");
    assert_no_rect_overlaps(&snap_rects, "text_input snapshot");
}

#[test]
fn text_marks_across_wrapped_and_explicit_lines_have_zero_overlap() {
    const MARKED: &str = "First marked paragraph wraps onto a second line cleanly.\nSecond marked paragraph also wraps onto another line here.";
    struct State {
        path: Option<String>,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.5, 400.0).lh(23.0);
        if let Some(path) = &s.path {
            cx.mark_texts([TextMark::new(path.clone(), 0..MARKED.len(), MARKED)]);
        }
        col()
            .size(280.0, 260.0)
            .fill(Color::BLACK)
            .padding(12.0)
            .child(
                text(MARKED)
                    .key("marked")
                    .font(style)
                    .w(180.0)
                    .wrap()
                    .color(Color::BLACK)
                    .selectable(true)
                    .selection_color(SEL_BLUE),
            )
    }
    let mut rt = Runtime::new(State { path: None }, view, (280.0, 260.0), Env::new(true, 1.5));
    rt.frame(0.0);
    let path = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("marked"))
        .unwrap()
        .path;
    rt.update(|s, _| s.path = Some(path));
    rt.frame(0.0);

    let rects: Vec<[f32; 4]> = selection_instances(&rt.core().instances)
        .into_iter()
        .map(|i| i.rect)
        .collect();
    assert!(rects.len() >= 4, "text_marks: expected >= 4 rects, got {}", rects.len());
    assert_no_rect_overlaps(&rects, "text_marks");
    assert_no_double_blended_pixels(&mut rt, (420, 390), "text_marks");

    let snap = rt.frame_snapshot(0.0).snapshot;
    let snap_rects: Vec<[f32; 4]> = snap
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill { role: "highlight", shape, .. } => Some(shape.rect),
            _ => None,
        })
        .collect();
    assert!(snap_rects.len() >= 4, "text_marks snapshot: expected >= 4 highlight fills");
    assert_no_rect_overlaps(&snap_rects, "text_marks snapshot");
}

#[test]
fn stacked_selection_group_texts_never_overlap_or_double_blend() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.5, 400.0).lh(23.0);
        col()
            .key("grp")
            .size(280.0, 260.0)
            .fill(Color::BLACK)
            .padding(12.0)
            .gap(0.0)
            .selection_group(true)
            .child(
                text("First stacked line inside group")
                    .key("l1")
                    .font(style)
                    .w(210.0)
                    .color(Color::BLACK)
                    .selectable(true)
                    .selection_color(SEL_BLUE),
            )
            .child(
                text("Second stacked line inside group")
                    .key("l2")
                    .font(style)
                    .w(210.0)
                    .color(Color::BLACK)
                    .selectable(true)
                    .selection_color(SEL_BLUE),
            )
            .child(
                text("Third stacked line inside group")
                    .key("l3")
                    .font(style)
                    .w(210.0)
                    .color(Color::BLACK)
                    .selectable(true)
                    .selection_color(SEL_BLUE),
            )
    }
    let mut rt = Runtime::new((), view, (280.0, 260.0), Env::new(true, 1.5));
    rt.frame(0.0);

    let rect_of = |rt: &Runtime<()>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap()
            .rect
    };
    let r1 = rect_of(&rt, "l1");
    let r3 = rect_of(&rt, "l3");
    rt.pointer_down(r1[0] + 2.0, r1[1] + r1[3] * 0.5);
    rt.observe_pointer(r3[0] + r3[2] - 2.0, r3[1] + r3[3] * 0.5);
    rt.pointer_up(r3[0] + r3[2] - 2.0, r3[1] + r3[3] * 0.5);
    rt.frame(0.0);

    assert!(rt.selected_text().is_some(), "selection_group: expected active drag selection");
    let rects: Vec<[f32; 4]> = selection_instances(&rt.core().instances)
        .into_iter()
        .map(|i| i.rect)
        .collect();
    assert!(rects.len() >= 3, "selection_group: expected >= 3 rects, got {}", rects.len());
    assert_no_rect_overlaps(&rects, "selection_group");
    assert_no_double_blended_pixels(&mut rt, (420, 390), "selection_group");

    let snap = rt.frame_snapshot(0.0).snapshot;
    let snap_rects: Vec<[f32; 4]> = snap
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill { role: "selection", shape, .. } => Some(shape.rect),
            _ => None,
        })
        .collect();
    assert!(snap_rects.len() >= 3, "selection_group snapshot: expected >= 3 fills");
    assert_no_rect_overlaps(&snap_rects, "selection_group snapshot");
}

#[test]
fn unrelated_same_color_background_never_trims_single_line_selection() {
    fn single_selection_rect(bg: Color) -> [f32; 4] {
        fn view(bg: &Color, _: &mut Cx<Color>) -> El {
            let style = TextStyle::new(14.5, 400.0).lh(23.0);
            col()
                .size(280.0, 140.0)
                .fill(Color::BLACK)
                .padding(20.0)
                .child(
                    col()
                        .size(240.0, 80.0)
                        .fill(*bg)
                        .padding(18.0)
                        .child(
                            text("Single line selectable text")
                                .key("single")
                                .font(style)
                                .color(Color::BLACK)
                                .selectable(true)
                                .selection_color(SEL_BLUE),
                        ),
                )
        }
        let mut rt = Runtime::new(bg, view, (280.0, 140.0), Env::new(true, 1.5));
        rt.frame(0.0);
        rt.update(|_, tx| tx.select_all_text("single"));
        rt.frame(0.0);
        let indices = &rt.core().paint.selection_rect_indices;
        assert_eq!(indices.len(), 1, "expected exactly 1 recorded selection rect");
        rt.core().instances[indices[0]].rect
    }

    let in_black = single_selection_rect(Color::BLACK);
    let in_same_blue = single_selection_rect(SEL_BLUE);
    assert!(in_black[3] >= 30.0, "expected full single-line height, got {in_black:?}");
    assert_eq!(
        in_same_blue, in_black,
        "unrelated same-color background rect must never trim a single-line selection"
    );
}

#[test]
fn long_selection_group_paragraph_over_256_glyphs_still_clamps_next_text() {
    const LONG_PARA: &str = concat!(
        "This first selectable paragraph contains well over three hundred visible characters ",
        "so its emitted glyph instances far exceed any fixed 256-instance tail scan window ",
        "before the next stacked selectable text element in the same selection group begins ",
        "painting directly beneath it with zero gap and fractional DPI scaling enabled across ",
        "every single wrapped line of prose in this long container."
    );

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.5, 400.0).lh(23.0);
        col()
            .key("grp-long")
            .size(320.0, 500.0)
            .fill(Color::BLACK)
            .padding(12.0)
            .gap(0.0)
            .selection_group(true)
            .child(
                text(LONG_PARA)
                    .key("p1")
                    .font(style)
                    .w(260.0)
                    .wrap()
                    .color(Color::BLACK)
                    .selectable(true)
                    .selection_color(SEL_BLUE),
            )
            .child(
                text("Second text after long paragraph")
                    .key("p2")
                    .font(style)
                    .w(260.0)
                    .wrap()
                    .color(Color::BLACK)
                    .selectable(true)
                    .selection_color(SEL_BLUE),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 500.0), Env::new(true, 1.5));
    rt.frame(0.0);
    let rect_of = |rt: &Runtime<()>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap()
            .rect
    };
    let r1 = rect_of(&rt, "p1");
    let r2 = rect_of(&rt, "p2");
    rt.pointer_down(r1[0] + 2.0, r1[1] + 10.0);
    rt.observe_pointer(r2[0] + r2[2] - 2.0, r2[1] + r2[3] - 6.0);
    rt.pointer_up(r2[0] + r2[2] - 2.0, r2[1] + r2[3] - 6.0);
    rt.frame(0.0);

    assert!(rt.core().instances.len() > 300, "expected >300 instances in long paragraph");
    let rects: Vec<[f32; 4]> = rt
        .core()
        .paint
        .selection_rect_indices
        .iter()
        .map(|&idx| rt.core().instances[idx].rect)
        .collect();
    assert!(rects.len() >= 8, "expected >= 8 selection rects across both texts, got {}", rects.len());
    assert_no_rect_overlaps(&rects, "long selection_group >256 glyphs");
    assert_no_double_blended_pixels(&mut rt, (480, 750), "long selection_group >256 glyphs");
}

#[test]
fn clamp_vertical_overlap_trims_recorded_lines_ignores_bg_and_spans_over_256_instances() {
    let fill = [0.0, 0.2, 0.4, 0.35];
    let clip = NO_CLIP;
    let mk_rect = |rect: [f32; 4]| Instance {
        rect,
        fill,
        clip,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Instance::zeroed()
    };
    let mk_glyph = || Instance {
        rect: [0.0, 0.0, 8.0, 14.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        clip,
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        ..Instance::zeroed()
    };

    // Index 0 is an unrelated same-color background rect (NOT recorded in `sel_rects`).
    let mut out = vec![
        mk_rect([0.0, 0.0, 200.0, 120.0]),
        mk_rect([0.0, 0.0, 160.0, 35.0]),
        mk_rect([0.0, 35.0, 160.0, 35.0]),
    ];
    // Insert >256 intervening glyph instances after the last recorded selection rect.
    out.resize_with(out.len() + 300, mk_glyph);
    let sel_rects = vec![1usize, 2usize];

    // Unrelated background at index 0 must NEVER trim a single-line selection when `sel_rects` is empty.
    let mut single = [10.0, 40.0, 120.0, 35.0];
    super::selectable::clamp_vertical_overlap(&out, &[], &mut single, fill, clip);
    assert_eq!(single, [10.0, 40.0, 120.0, 35.0]);

    // Overlapping line >256 instances after selection line 2 STILL gets trimmed from y=69 to y=70.
    let mut below = [0.0, 69.0, 160.0, 35.0];
    super::selectable::clamp_vertical_overlap(&out, &sel_rects, &mut below, fill, clip);
    assert_eq!(below, [0.0, 70.0, 160.0, 34.0]);

    // Horizontally disjoint second column at the same y band stays untouched.
    let mut col2 = [190.0, 69.0, 160.0, 35.0];
    super::selectable::clamp_vertical_overlap(&out, &sel_rects, &mut col2, fill, clip);
    assert_eq!(col2, [190.0, 69.0, 160.0, 35.0]);

    // Same-line BiDi/chip neighbour (small vertical offset) stays untouched.
    let mut same_line = [80.0, 36.0, 80.0, 34.0];
    super::selectable::clamp_vertical_overlap(&out, &sel_rects, &mut same_line, fill, clip);
    assert_eq!(same_line, [80.0, 36.0, 80.0, 34.0]);
}

#[test]
fn shift_selection_rect_indices_tracks_insertions_splices_and_layer_folds() {
    let mut paint = crate::runtime::paint::state::PaintState::new();
    paint.selection_rect_indices = vec![2, 5, 8, 12];

    // No-op when delta is 0 or insertion is after all recorded indices.
    paint.shift_selection_rect_indices_from(5, 0);
    assert_eq!(paint.selection_rect_indices, vec![2, 5, 8, 12]);
    paint.shift_selection_rect_indices_from(13, 4);
    assert_eq!(paint.selection_rect_indices, vec![2, 5, 8, 12]);

    // Retained fallback inserting a layer at inst_start = 5 shifts indices >= 5 by +1.
    paint.shift_selection_rect_indices_from(5, 1);
    assert_eq!(paint.selection_rect_indices, vec![2, 6, 9, 13]);

    // Multi-instance splice at index 0 shifts every recorded index.
    paint.shift_selection_rect_indices_from(0, 2);
    assert_eq!(paint.selection_rect_indices, vec![4, 8, 11, 15]);

    // Signed negative shift (e.g. shape splice shrinking before index 8) shifts tail down.
    paint.shift_selection_rect_indices_signed(8, -2);
    assert_eq!(paint.selection_rect_indices, vec![4, 6, 9, 13]);

    // Folding a 1-primitive layer at start = 12 shifts its lone selection rect 13 -> 12.
    paint.shift_selection_rect_indices_signed(13, -1);
    assert_eq!(paint.selection_rect_indices, vec![4, 6, 9, 12]);

    // Positive signed shift delegates identically to shift_selection_rect_indices_from.
    paint.shift_selection_rect_indices_signed(6, 3);
    assert_eq!(paint.selection_rect_indices, vec![4, 9, 12, 15]);
}

#[test]
fn selection_style_radius_defaults_and_sanitizes_values() {
    assert_eq!(SelectionStyle::radius_of(None), 2.0);
    assert_eq!(SelectionStyle::radius_of(Some(SelectionStyle::new(SEL_BLUE))), 2.0);
    assert_eq!(SelectionStyle::radius_of(Some(SelectionStyle::chromium())), 2.0);
    assert_eq!(SelectionStyle::radius_of(Some(SelectionStyle::new(SEL_BLUE).radius(6.5))), 6.5);

    let square = SelectionStyle::new(SEL_BLUE).radius(0.0);
    for invalid in [-0.0, -4.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let style = SelectionStyle::new(SEL_BLUE).radius(invalid);
        assert_eq!(SelectionStyle::radius_of(Some(style)).to_bits(), 0.0_f32.to_bits(), "input {invalid:?}");
        // Canonicalized so memo/keep-epoch equality stays reflexive for NaN and -0.0.
        assert_eq!(style, square, "input {invalid:?}");
    }

    let huge = SelectionStyle::radius_of(Some(SelectionStyle::new(SEL_BLUE).radius(f32::MAX)));
    assert!(huge.is_finite() && huge > 0.0 && (huge * 4.0).is_finite());
}

#[test]
fn selection_style_radius_applies_to_text_field_snapshot_and_updates() {
    struct State {
        edit: TextEdit,
        style: Option<SelectionStyle>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(14.0, 400.0);
        let apply = |el: El| match s.style {
            Some(st) => el.selection_style(st),
            None => el.selection_color(SEL_BLUE),
        };
        col().size(320.0, 200.0).fill(Color::BLACK).children([
            apply(text("Selected").key("prose").font(font).selectable(true)),
            apply(text_input(&s.edit, font).key("editor").w(200.0).on_edit(|s: &mut State| &mut s.edit)),
        ])
    }
    let read_radii = |rt: &mut Runtime<State>| {
        let live: Vec<[f32; 4]> = selection_instances(&rt.core().instances).into_iter().map(|i| i.radii).collect();
        let snap: Vec<([f32; 4], [f32; 4])> = rt
            .frame_snapshot(0.0)
            .snapshot
            .commands
            .iter()
            .filter_map(|cmd| match cmd {
                PaintCommand::Fill { role: "selection", shape, .. } => Some((shape.rect, shape.radii)),
                _ => None,
            })
            .collect();
        (live, snap)
    };

    for is_field in [false, true] {
        let mut edit = TextEdit::new("Selected");
        edit.focused = is_field;
        edit.set_selection(0, if is_field { 8 } else { 0 });
        let mut rt = Runtime::new(State { edit, style: None }, view, (320.0, 200.0), Env::new(true, 2.0));
        rt.frame(0.0);
        if !is_field {
            rt.update(|_, tx| tx.select_all_text("prose"));
            rt.frame(0.0);
        }

        // Reuse the same Runtime across updates so repaint invalidation is exercised too.
        let cases = [
            (None, 2.0),
            (Some(SelectionStyle::chromium()), 2.0),
            (Some(SelectionStyle::new(SEL_BLUE).radius(0.0)), 0.0),
            (Some(SelectionStyle::new(SEL_BLUE).radius(5.0)), 5.0),
            (Some(SelectionStyle::new(SEL_BLUE).radius(-2.0)), 0.0),
            (Some(SelectionStyle::new(SEL_BLUE).radius(f32::NAN)), 0.0),
            (Some(SelectionStyle::new(SEL_BLUE).radius(f32::INFINITY)), 0.0),
        ];
        for (style, expected_pt) in cases {
            rt.update(|s, _| s.style = style);
            rt.frame(0.0);
            let (live, snap) = read_radii(&mut rt);
            assert_eq!(live, vec![[expected_pt * 2.0; 4]], "field={is_field} style={style:?}");
            let snap_radii: Vec<[f32; 4]> = snap.into_iter().map(|(_, r)| r).collect();
            assert_eq!(snap_radii, vec![[expected_pt; 4]], "field={is_field} style={style:?}");
        }

        // Snapshot caps radii above half the shorter side of the highlight rect.
        rt.update(|s, _| s.style = Some(SelectionStyle::new(SEL_BLUE).radius(100.0)));
        rt.frame(0.0);
        let (_, snap) = read_radii(&mut rt);
        assert_eq!(snap.len(), 1, "field={is_field}");
        let (rect, radii) = snap[0];
        let half = rect[2].min(rect[3]) * 0.5;
        assert_eq!(radii, [half; 4], "field={is_field} rect={rect:?}");
    }
}
