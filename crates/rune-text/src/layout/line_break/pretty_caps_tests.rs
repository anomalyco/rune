use std::sync::Arc;

use crate::engine::breaker::LineExtra;
use crate::engine::breaker::align::{plan_total_fit, plan_total_fit_vec};
use crate::engine::{Alignment, BrokenParagraph, EngineScratch, ShapedParagraph};
use crate::layout::{justify, pretty, rich::TextInput};
use crate::{CodeBlockLayout, HangingIndent, LineLayout, TextStyle, TextSystem};

use super::{
    BreakSpec, CapsMap, INLINE_PRETTY_CAPS, LineCap, PrettyCaps, apply_plain_pretty, break_new,
    sorted_get_last, take_line_break_passes,
};

fn body() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn extra_bits(e: &LineExtra) -> [u32; 12] {
    [
        e.line_index,
        e.offset.to_bits(),
        e.indent.to_bits(),
        e.hanging_advance.to_bits(),
        e.inline_min_coord.to_bits(),
        e.inline_max_coord.to_bits(),
        e.content_top.to_bits(),
        e.content_bottom.to_bits(),
        e.line_height.to_bits(),
        e.justify_per_gap.to_bits(),
        e.justify_end_cluster,
        e.num_justify_gaps,
    ]
}

fn assert_broken_bits_eq(a: &BrokenParagraph, b: &BrokenParagraph, ctx: &str) {
    assert_eq!(a.lines.len(), b.lines.len(), "{ctx}: line count");
    for (i, (la, lb)) in a.lines.iter().zip(&b.lines).enumerate() {
        assert_eq!(
            (
                la.item_start, la.item_len, la.flags, la.top.to_bits(), la.baseline.to_bits(),
                la.bottom.to_bits(), la.advance.to_bits(), la.byte_start, la.byte_end,
            ),
            (
                lb.item_start, lb.item_len, lb.flags, lb.top.to_bits(), lb.baseline.to_bits(),
                lb.bottom.to_bits(), lb.advance.to_bits(), lb.byte_start, lb.byte_end,
            ),
            "{ctx}: line {i}",
        );
    }
    assert_eq!(a.items.len(), b.items.len(), "{ctx}: item count");
    for (i, (ia, ib)) in a.items.iter().zip(&b.items).enumerate() {
        assert_eq!(
            (ia.x.to_bits(), ia.advance.to_bits(), ia.index, ia.kind_and_meta),
            (ib.x.to_bits(), ib.advance.to_bits(), ib.index, ib.kind_and_meta),
            "{ctx}: item {i}",
        );
    }
    assert_eq!(a.glyph_slices, b.glyph_slices, "{ctx}: glyph_slices");
    assert_eq!(a.line_extras.len(), b.line_extras.len(), "{ctx}: line_extras count");
    for (i, (ea, eb)) in a.line_extras.iter().zip(&b.line_extras).enumerate() {
        assert_eq!(extra_bits(ea), extra_bits(eb), "{ctx}: line_extra {i}");
    }
    assert_eq!(a.large_line_item_lens, b.large_line_item_lens, "{ctx}: large_line_item_lens");
    assert_eq!(
        (a.width.to_bits(), a.full_width.to_bits(), a.height.to_bits(), a.height_f64.to_bits(), a.alignment),
        (b.width.to_bits(), b.full_width.to_bits(), b.height.to_bits(), b.height_f64.to_bits(), b.alignment),
        "{ctx}: summary",
    );
}

fn shape_text(ts: &mut TextSystem, text: &str, total_fit: bool) -> Arc<ShapedParagraph> {
    let mut input = TextInput::plain(text, &[], body());
    input.total_fit = total_fit;
    let align = if total_fit { Alignment::Justify } else { Alignment::Start };
    Arc::clone(&ts.layout_for_spec(&input, 1.0, Some(320.0), align).shaped)
}

fn find_pretty_width(
    scratch: &mut EngineScratch,
    shaped: &Arc<ShapedParagraph>,
    text: &str,
    text_indent: f32,
    hanging: HangingIndent,
) -> (f32, Vec<((usize, usize), f32)>) {
    let mut target = BrokenParagraph::default();
    for step in (100_u32..=540).step_by(4) {
        let width = step as f32;
        break_new(
            scratch, &mut target, Arc::clone(shaped), text, &[], CodeBlockLayout::DEFAULT,
            text_indent, hanging, &[], false, 14.0, 1.0, Some(width), false, false, &[], None,
            Alignment::Start,
        );
        let found = pretty::with_caps(&target, text, &[], 14.0, 1.0, width, |raw| {
            assert!(raw.windows(2).all(|w| w[0].0 < w[1].0), "pretty caps must be strictly ascending");
            (!raw.is_empty()).then(|| raw.to_vec())
        });
        if let Some(raw) = found {
            return (width, raw);
        }
    }
    panic!("no width in 100..=540 triggered pretty wrap for {text:?}");
}

#[test]
fn sorted_get_last_matches_caps_map_for_monotonic_rewind_and_duplicates() {
    let empty: &[((usize, usize), f32)] = &[];
    let mut cur = 0_usize;
    assert!(sorted_get_last(empty, &mut cur, (0, 0)).is_none());
    assert!(sorted_get_last(empty, &mut cur, (1, 0)).is_none());

    let single = [((0_usize, 1_usize), 42.5_f32)];
    let mut single_cur = 0_usize;
    for key in [(0, 0), (0, 1), (0, 2), (0, 1), (0, 0), (0, 1)] {
        let got = sorted_get_last(&single, &mut single_cur, key).map(f32::to_bits);
        let want = (key == (0, 1)).then_some(42.5_f32.to_bits());
        assert_eq!(got, want, "single probe {key:?}");
    }

    let raw = [
        ((0, 0), 10.0_f32),
        ((0, 0), 12.25_f32),
        ((0, 2), 20.5_f32),
        ((1, 0), 30.0_f32),
        ((1, 0), 31.0_f32),
        ((1, 0), 33.75_f32),
        ((3, 1), 99.0_f32),
        ((usize::MAX, usize::MAX), 7.5_f32),
    ];
    let map = CapsMap::from_pretty(&raw);
    let probes = [
        (0, 0), (0, 0), (0, 1), (0, 2), (0, 5), (0, 2), (0, 0),
        (1, 0), (1, 0), (1, 1), (1, 0), (2, 0), (3, 1), (3, 2),
        (3, 1), (usize::MAX, usize::MAX), (0, 2), (0, 5), (0, 3),
    ];
    let mut probe_cur = 0_usize;
    for key in probes {
        let got = sorted_get_last(&raw, &mut probe_cur, key).map(f32::to_bits);
        let want = map.get(key).map(|cap| match cap {
            LineCap::Width(w) => w.to_bits(),
            LineCap::Chars(n) => panic!("unexpected char cap {n}"),
        });
        assert_eq!(got, want, "probe {key:?}");
    }

    for len in [1_usize, INLINE_PRETTY_CAPS, INLINE_PRETTY_CAPS + 5] {
        let entries: Vec<((usize, usize), f32)> = (0..len).map(|i| ((i / 3, i % 3), i as f32 + 8.0)).collect();
        let stored = PrettyCaps::from_slice(&entries);
        assert_eq!(stored.as_slice().len(), len);
        for (a, b) in stored.as_slice().iter().zip(&entries) {
            assert_eq!((a.0, a.1.to_bits()), (b.0, b.1.to_bits()));
        }
    }
}

#[test]
fn break_pretty_slice_matches_caps_map_across_empty_single_multi_and_indented() {
    let mut ts = TextSystem::default();
    let mut scratch = EngineScratch::default();
    let single_text = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu.";
    let multi_text = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu.\n\
                      short line.\n\
                      one two three four five six seven eight nine ten eleven twelve ok.";

    let cases: &[(&str, f32, HangingIndent, f32, &[((usize, usize), f32)])] = &[
        ("empty", 0.0, HangingIndent::None, 200.0, &[]),
        ("single-empty-caps", 0.0, HangingIndent::None, 180.0, &[]),
        ("single-dup-caps", 0.0, HangingIndent::None, 260.0, &[((0, 0), 90.0), ((0, 0), 150.0)]),
        ("multi-caps", 0.0, HangingIndent::None, 260.0, &[((0, 0), 140.0), ((2, 0), 130.0), ((2, 1), 160.0)]),
        ("indented-caps", 16.0, HangingIndent::Points(12.0), 260.0, &[((0, 0), 120.0), ((0, 1), 150.0)]),
    ];
    for &(label, indent, hanging, width, raw) in cases {
        let text = match label {
            "empty" => "",
            "multi-caps" => multi_text,
            _ => single_text,
        };
        let shaped = shape_text(&mut ts, text, false);
        for (wrap_anywhere, align) in [(false, Alignment::Start), (true, Alignment::Center)] {
            let spec = BreakSpec::resolve(
                &shaped, text, &[], CodeBlockLayout::DEFAULT, indent, hanging, &[],
                14.0, 1.0, Some(width), wrap_anywhere, align, justify::alignment(false),
            );
            let map = CapsMap::from_pretty(raw);
            let (mut got, mut want_none, mut want_some) =
                (BrokenParagraph::default(), BrokenParagraph::default(), BrokenParagraph::default());
            let mut meta = Vec::new();
            spec.break_pretty_slice(&mut scratch, &mut got, Arc::clone(&shaped), raw, 0.0, &[]);
            spec.break_capped(&mut scratch, &mut want_none, Arc::clone(&shaped), &map, None, 0.0, &[]);
            spec.break_capped(&mut scratch, &mut want_some, Arc::clone(&shaped), &map, Some(&mut meta), 0.0, &[]);
            assert_broken_bits_eq(&got, &want_none, label);
            assert_broken_bits_eq(&got, &want_some, label);
        }
    }

    let shaped = shape_text(&mut ts, single_text, false);
    let (plain_w, plain_raw) = find_pretty_width(&mut scratch, &shaped, single_text, 0.0, HangingIndent::None);
    let mut got_plain = BrokenParagraph::default();
    break_new(
        &mut scratch, &mut got_plain, Arc::clone(&shaped), single_text, &[], CodeBlockLayout::DEFAULT,
        0.0, HangingIndent::None, &[], false, 14.0, 1.0, Some(plain_w), false, false, &[], None,
        Alignment::Start,
    );
    let _reset = take_line_break_passes();
    apply_plain_pretty(&mut scratch, &mut got_plain, single_text, 14.0, 1.0, plain_w, false, Alignment::Start);
    assert_eq!(take_line_break_passes(), 0, "apply_plain_pretty must not count a block pass");

    let spec = BreakSpec::resolve(
        &shaped, single_text, &[], CodeBlockLayout::DEFAULT, 0.0, HangingIndent::None, &[],
        14.0, 1.0, Some(plain_w), false, Alignment::Start, justify::alignment(false),
    );
    let mut want_plain = BrokenParagraph::default();
    spec.break_capped(&mut scratch, &mut want_plain, Arc::clone(&shaped), &CapsMap::from_pretty(&plain_raw), None, 0.0, &[]);
    assert_broken_bits_eq(&got_plain, &want_plain, "apply_plain_pretty vs CapsMap");

    let _reset = take_line_break_passes();
    let mut got_new = BrokenParagraph::default();
    break_new(
        &mut scratch, &mut got_new, Arc::clone(&shaped), single_text, &[], CodeBlockLayout::DEFAULT,
        0.0, HangingIndent::None, &[], false, 14.0, 1.0, Some(plain_w), false, true, &[], None,
        Alignment::Start,
    );
    assert_eq!(take_line_break_passes(), 0, "plain pretty break_new must not count a block pass");
    assert_broken_bits_eq(&got_new, &want_plain, "plain pretty break_new vs CapsMap");

    let multi_shaped = shape_text(&mut ts, multi_text, false);
    let (multi_w, multi_raw) = find_pretty_width(&mut scratch, &multi_shaped, multi_text, 0.0, HangingIndent::None);
    let (mut got_multi, mut want_multi) = (BrokenParagraph::default(), BrokenParagraph::default());
    break_new(
        &mut scratch, &mut got_multi, Arc::clone(&multi_shaped), multi_text, &[], CodeBlockLayout::DEFAULT,
        0.0, HangingIndent::None, &[], false, 14.0, 1.0, Some(multi_w), false, true, &[], None,
        Alignment::Start,
    );
    let multi_spec = BreakSpec::resolve(
        &multi_shaped, multi_text, &[], CodeBlockLayout::DEFAULT, 0.0, HangingIndent::None, &[],
        14.0, 1.0, Some(multi_w), false, Alignment::Start, justify::alignment(false),
    );
    multi_spec.break_capped(&mut scratch, &mut want_multi, multi_shaped, &CapsMap::from_pretty(&multi_raw), None, 0.0, &[]);
    assert_broken_bits_eq(&got_multi, &want_multi, "multi-paragraph pretty break_new vs CapsMap");

    let hanging = HangingIndent::Points(12.0);
    let (ind_w, ind_raw) = find_pretty_width(&mut scratch, &shaped, single_text, 16.0, hanging);
    let mut got_ind = BrokenParagraph::default();
    let _reset = take_line_break_passes();
    break_new(
        &mut scratch, &mut got_ind, Arc::clone(&shaped), single_text, &[], CodeBlockLayout::DEFAULT,
        16.0, hanging, &[], false, 14.0, 1.0, Some(ind_w), false, true, &[], None,
        Alignment::Start,
    );
    assert_eq!(take_line_break_passes(), 2, "indented non-pill pretty rebreak must count 2 passes");
    let ind_spec = BreakSpec::resolve(
        &shaped, single_text, &[], CodeBlockLayout::DEFAULT, 16.0, hanging, &[],
        14.0, 1.0, Some(ind_w), false, Alignment::Start, justify::alignment(false),
    );
    let mut want_ind = BrokenParagraph::default();
    ind_spec.break_capped(&mut scratch, &mut want_ind, Arc::clone(&shaped), &CapsMap::from_pretty(&ind_raw), None, 0.0, &[]);
    assert_broken_bits_eq(&got_ind, &want_ind, "indented non-pill pretty break_new vs CapsMap");

    let _reset = take_line_break_passes();
    break_new(
        &mut scratch, &mut got_ind, Arc::clone(&shaped), single_text, &[], CodeBlockLayout::DEFAULT,
        16.0, hanging, &[], false, 14.0, 1.0, Some(10_000.0), false, true, &[], None,
        Alignment::Start,
    );
    assert_eq!(take_line_break_passes(), 1, "single-line indented pretty must count 1 pass");
}

#[test]
fn plan_total_fit_vec_matches_plan_total_fit_and_break_fit_slice_matches_caps_map() {
    let mut ts = TextSystem::default();
    let mut scratch = EngineScratch::default();
    let base = -justify::BASE_EM * 14.0;
    let prose = "Locking lines while text streams in loses most of total-fit balance across widths.\n\n\
                 Second paragraph with enough words to wrap neatly onto multiple justified lines.";
    let no_wrap = [(0_usize, 13_usize)];
    let cfg = justify::config(base, &no_wrap);

    for text in ["", "one two   ", prose] {
        let shaped = shape_text(&mut ts, text, true);
        let room = |para: usize, first: bool| -> Option<f32> {
            if para == 2 { None } else if first { Some(220.0) } else { Some(240.0) }
        };
        let vec_plan = plan_total_fit_vec(&shaped, text, &cfg, room);
        let map_plan = plan_total_fit(&shaped, text, &cfg, room);
        assert!(vec_plan.windows(2).all(|w| w[0].0 < w[1].0), "fit plan must be strictly ascending");
        assert_eq!(vec_plan.len(), map_plan.len(), "fit plan len mismatch");
        for &(key, fit) in &vec_plan {
            let mapped = map_plan.get(&key).copied().expect("key missing from FxHashMap plan");
            assert_eq!(
                (fit.cap.to_bits(), fit.width.to_bits()),
                (mapped.cap.to_bits(), mapped.width.to_bits()),
                "fit line mismatch at {key:?}",
            );
        }
    }

    let shaped = shape_text(&mut ts, prose, true);
    let layouts = [
        LineLayout { first_line_x: 10.0, wrap_x: 0.0, nowrap: false },
        LineLayout { first_line_x: 0.0, wrap_x: 0.0, nowrap: false },
        LineLayout { first_line_x: 0.0, wrap_x: 0.0, nowrap: true },
    ];
    let spec = BreakSpec::resolve(
        &shaped, prose, &[], CodeBlockLayout::DEFAULT, 16.0, HangingIndent::Points(12.0), &layouts,
        14.0, 1.0, Some(280.0), false, Alignment::Justify, justify::alignment(true),
    );
    let is_rtl = shaped.base_level.is_rtl();
    let plan = justify::plan(&shaped, prose, &no_wrap, base, |para, first| {
        let (_, line_max, nowrap, line_indent) = spec.line_room(para, usize::from(!first), is_rtl);
        (!nowrap && line_max < f32::MAX * 0.5).then_some((line_max - line_indent).max(1.0))
    });
    assert!(!plan.is_empty());
    let (mut got, mut want) = (BrokenParagraph::default(), BrokenParagraph::default());
    let _reset = take_line_break_passes();
    break_new(
        &mut scratch, &mut got, Arc::clone(&shaped), prose, &[], CodeBlockLayout::DEFAULT,
        16.0, HangingIndent::Points(12.0), &layouts, false, 14.0, 1.0, Some(280.0), false, false,
        &no_wrap, Some(base), Alignment::Justify,
    );
    assert_eq!(take_line_break_passes(), 1, "non-pill total-fit break_new must count 1 pass");
    spec.break_capped(&mut scratch, &mut want, shaped, &CapsMap::from_fit(&plan), None, 0.0, &[]);
    assert_broken_bits_eq(&got, &want, "non-pill total-fit break_fit_slice vs CapsMap");
}