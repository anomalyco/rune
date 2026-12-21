use super::*;
use crate::text::{InlineBox, InlineBoxRun};

fn run(at: u32, child: u32) -> InlineBoxRun {
    InlineBoxRun { at, slot: InlineBox::new(12.0, 12.0), child }
}

/// Neighbouring cases that must not change: non-empty cuts (`head < tail`) and end-of-text empty
/// cuts (`head == tail == content_len`) map before-cut boxes unchanged, drop boxes inside the cut
/// (and trailing boxes cut with the tail), and place boxes at/after `tail` past the ellipsis.
#[test]
fn elision_inline_boxes_preserve_nonempty_and_end_of_text_cuts() {
    // "abcdef" (len 6) -> "ab…ef" (head = 2, tail = 4, after = 5, drawn len = 7).
    let middle = Elision::new(2, 4, Elision::ELLIPSIS.len());
    let boxes = [run(0, 0), run(1, 1), run(2, 2), run(3, 3), run(4, 4), run(5, 5), run(6, 6)];
    let mapped = middle.inline_boxes(&boxes, 6);
    let pairs: Vec<(u32, u32)> = mapped.iter().map(|b| (b.child, b.at)).collect();
    assert_eq!(pairs, vec![(0, 0), (1, 1), (4, 5), (5, 6), (6, 7)]);

    // End cut "abcdef" (len 6) -> "abc…" (head = 3, tail = 6): boxes in 3..=6 are dropped.
    let end_cut = Elision::new(3, 6, Elision::ELLIPSIS.len());
    let mapped_end = end_cut.inline_boxes(&boxes, 6);
    let pairs_end: Vec<(u32, u32)> = mapped_end.iter().map(|b| (b.child, b.at)).collect();
    assert_eq!(pairs_end, vec![(0, 0), (1, 1), (2, 2)]);

    // Empty cut at the very end "abcdef" (len 6) -> "abcdef…" (head = 6, tail = 6):
    // end-of-text box at `content_len` stays at `Some(content_len)` before the ellipsis.
    let at_end = Elision::new(6, 6, Elision::ELLIPSIS.len());
    let mapped_at_end = at_end.inline_boxes(&boxes, 6);
    let pairs_at_end: Vec<(u32, u32)> = mapped_at_end.iter().map(|b| (b.child, b.at)).collect();
    assert_eq!(pairs_at_end, vec![(0, 0), (1, 1), (2, 2), (3, 3), (4, 4), (5, 5), (6, 6)]);
}

/// Regression test for `head == tail < content_len` (e.g. `cut(n)` under `Elide::Head` or
/// `Elide::Middle`): inserting `"…"` (3 UTF-8 bytes) at `head == tail` shifts every inline box
/// at or after `tail` by `ELLIPSIS.len()`, matching `Elision::drawn` and keeping every mapped
/// offset on a valid UTF-8 boundary of the drawn string.
#[test]
fn elision_inline_boxes_shift_after_empty_cut_before_content_end() {
    // Middle empty cut on "abcd" (len 4) -> "ab…cd" (head = 2, tail = 2, after = 5, drawn = 7).
    let content = "abcd";
    let drawn = format!("{}…{}", &content[..2], &content[2..]);
    assert_eq!(drawn, "ab…cd");
    let e = Elision::new(2, 2, Elision::ELLIPSIS.len());
    let boxes = [run(0, 0), run(1, 1), run(2, 2), run(3, 3), run(4, 4)];
    let mapped = e.inline_boxes(&boxes, content.len());
    let ats: Vec<usize> = mapped.iter().map(|b| b.at as usize).collect();
    assert_eq!(
        ats,
        vec![0, 1, 5, 6, 7],
        "boxes at/after tail must shift past 3-byte ellipsis, never landing mid-UTF-8 at byte 4"
    );
    for (orig, &m) in (0..=content.len()).zip(&ats) {
        assert!(drawn.is_char_boundary(m), "mapped offset {m} is not a char boundary in {drawn:?}");
        if orig != e.head {
            assert_eq!(m, e.drawn(orig, false), "orig {orig} disagrees with Elision::drawn");
        } else {
            assert_eq!(m, e.after(), "box at tail (< content_len) sits immediately after ellipsis");
        }
    }

    // Head empty cut on "abcd" (len 4) -> "…abcd" (head = 0, tail = 0, after = 3, drawn = 7).
    let head_e = Elision::new(0, 0, Elision::ELLIPSIS.len());
    let head_ats: Vec<usize> = head_e
        .inline_boxes(&boxes, content.len())
        .iter()
        .map(|b| b.at as usize)
        .collect();
    assert_eq!(head_ats, vec![3, 4, 5, 6, 7]);

    // End-to-end Parley layout on `drawn` with the remapped inline boxes must not panic on UTF-8
    // boundaries and must place all 5 inline boxes.
    let mut ts = TextSystem::default();
    let mut spec = TextSpec::new(content.into());
    spec.cold.inline_boxes = boxes.to_vec();
    let input = spec.as_text_input(2.0, false);
    let mut span_buf = Vec::new();
    let mut inline_buf = Vec::new();
    e.spans_into(&spec.spans, &mut span_buf);
    e.inline_boxes_into(&spec.cold.inline_boxes, content.len(), &mut inline_buf);
    let laid = ts.layout_cut_inline(&input, &drawn, &span_buf, &inline_buf, 2.0, None, crate::text::Alignment::Start, true);
    let placed_boxes = laid
        .lines()
        .flat_map(|l| l.items())
        .filter(|it| matches!(it, crate::text::PositionedItem::InlineBox(_)))
        .count();
    assert_eq!(placed_boxes, 5);
}

fn pill(start: u32, end: u32) -> crate::text::PillChip {
    crate::text::PillChip {
        start,
        end,
        icon: None,
        icon_anim_rate: None, icon_playback: None,
        image: None,
        bg: None,
        fg: None,
        ring: None,
        radius: None,
        pad_x: None,
        margin_x: None,
        bare: None,
    }
}

#[test]
fn elision_pills_keep_whole_outer_pills_drop_cut_and_shift_tail() {
    // "aa BB cc DD ee FF" (len 17): pills at 3..5 ("BB"), 9..11 ("DD"), 15..17 ("FF").
    let pills = [pill(3, 5), pill(9, 11), pill(15, 17)];

    // Tail cut keeping 0..8 ("aa BB cc…"): keeps BB unchanged, drops DD and FF.
    let end_e = Elision::new(8, 17, Elision::ELLIPSIS.len());
    let mapped_end: Vec<(u32, u32)> = end_e.pills(&pills).iter().map(|p| (p.start, p.end)).collect();
    assert_eq!(mapped_end, vec![(3, 5)]);

    // Cut ending right inside BB (head = 4): straddling pill is dropped.
    let straddle = Elision::new(4, 17, Elision::ELLIPSIS.len());
    assert!(straddle.pills(&pills).is_empty());

    // Middle cut (head = 6, tail = 14, after = 9): "aa BB …FF" keeps BB at 3..5 and FF at 10..12.
    let mid = Elision::new(6, 14, Elision::ELLIPSIS.len());
    let mapped_mid: Vec<(u32, u32)> = mid.pills(&pills).iter().map(|p| (p.start, p.end)).collect();
    assert_eq!(mapped_mid, vec![(3, 5), (10, 12)]);

    // Head cut (head = 0, tail = 14, after = 3): "…FF" drops BB and DD, shifts FF to 4..6.
    let head = Elision::new(0, 14, Elision::ELLIPSIS.len());
    let mapped_head: Vec<(u32, u32)> = head.pills(&pills).iter().map(|p| (p.start, p.end)).collect();
    assert_eq!(mapped_head, vec![(4, 6)]);

    // Empty cut right between adjacent pills "$a$$b$" (0..3, 3..6) at head=3, tail=3 ("$a$…$b$").
    let adj = [pill(0, 3), pill(3, 6)];
    let between = Elision::new(3, 3, Elision::ELLIPSIS.len());
    let mapped_adj: Vec<(u32, u32)> = between.pills(&adj).iter().map(|p| (p.start, p.end)).collect();
    assert_eq!(mapped_adj, vec![(0, 3), (6, 9)]);
}

#[test]
fn cut_bounds_keeps_pills_atomic_including_adjacent_and_whitespace() {
    let content = "so $e^x$   $y$ end";
    let pills = [pill(3, 8), pill(8, 11), pill(11, 14)];
    let bounds = cut_bounds(content, 0, content.len(), &pills);
    // No boundary may fall strictly inside 3..8, 8..11, or 11..14.
    for p in &pills {
        assert!(!bounds.iter().any(|&b| (p.start as usize) < b && b < (p.end as usize)), "split pill {p:?}: {bounds:?}");
        assert!(bounds.contains(&(p.start as usize)) && bounds.contains(&(p.end as usize)));
    }
    assert!(has_pill_overlap(&pills, 8, 11), "whitespace pill must not be treated as trimmable whitespace");
    assert!(!has_pill_overlap(&pills, 2, 3));
}
#[test]
fn elision_maps_custom_ellipsis_byte_lengths() {
    // 5-byte UTF-8 ellipsis (" ⋯ "): "abcdef" (len 6) -> "ab ⋯ ef" (head=2, tail=4, after=7, drawn=9).
    let wide_ell = " ⋯ ";
    assert_eq!(wide_ell.len(), 5);
    let e = Elision::new(2, 4, wide_ell.len());
    assert_eq!(e.after(), 7);
    assert_eq!(e.drawn_len(6), 9);
    assert_eq!(e.content(2), 2);
    assert_eq!(e.content(3), 4);
    assert_eq!(e.content(6), 4);
    assert_eq!(e.content(7), 4);
    assert_eq!(e.content(9), 6);
    assert_eq!(e.range(1, 3), (1, 7));
    assert_eq!(e.range(4, 6), (7, 9));
    assert_eq!(e.mark(1, 5, true), (1, 8));
    assert_eq!(e.mark(1, 3, true), (1, 2));
    assert_eq!(e.mark(1, 3, false), (1, 7));

    let drawn = format!("ab{wide_ell}ef");
    let boxes = [run(0, 0), run(2, 2), run(4, 4), run(6, 6)];
    let mapped: Vec<(u32, u32)> = e.inline_boxes(&boxes, 6).iter().map(|b| (b.child, b.at)).collect();
    assert_eq!(mapped, vec![(0, 0), (4, 7), (6, 9)]);
    for &(_, at) in &mapped {
        assert!(drawn.is_char_boundary(at as usize), "offset {at} splits UTF-8 in {drawn:?}");
    }

    let pills = [pill(0, 2), pill(2, 4), pill(4, 6)];
    let mapped_pills: Vec<(u32, u32)> = e.pills(&pills).iter().map(|p| (p.start, p.end)).collect();
    assert_eq!(mapped_pills, vec![(0, 2), (7, 9)]);

    // 0-byte empty ellipsis (""): "abcdef" -> "abef" (head=2, tail=4, after=2, drawn=4).
    let empty_e = Elision::new(2, 4, 0);
    assert_eq!(empty_e.after(), 2);
    assert_eq!(empty_e.drawn_len(6), 4);
    assert_eq!(empty_e.content(2), 2);
    assert_eq!(empty_e.content(3), 5);
    assert_eq!(empty_e.range(1, 5), (1, 3));
    assert_eq!(empty_e.mark(1, 3, false), (1, 2));
    assert_eq!(empty_e.mark(3, 5, false), (2, 3));
    let empty_boxes: Vec<(u32, u32)> = empty_e.inline_boxes(&boxes, 6).iter().map(|b| (b.child, b.at)).collect();
    assert_eq!(empty_boxes, vec![(0, 0), (4, 2), (6, 4)]);
}

mod placeholder {
    use super::{TextSystem, placeholder_height, placeholder_measure_key};
    use crate::{Color, Cx, El, Env, Runtime, TextEdit, TextStyle, auto_grow, col, el, text, text_input};

    const HINT: &str = "Describe what changed, why it changed, and how a reviewer can check it carefully across platforms";
    const INDENT: f32 = 40.0;

    fn style() -> TextStyle {
        TextStyle::new(13.0, 400.0).lh(18.0)
    }

    fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("no element with key {key:?}"))
            .rect
    }

    #[test]
    fn empty_multiline_field_grows_to_wrapped_placeholder_and_scales() {
        struct S {
            style: TextStyle,
            ph_style: Option<TextStyle>,
        }
        fn view(s: &S, _: &mut Cx<S>) -> El {
            let mut field = text_input(&TextEdit::new(""), s.style)
                .placeholder(HINT, Color::WHITE)
                .key("field")
                .w(200.0);
            if let Some(ps) = s.ph_style {
                field = field.placeholder_font(ps);
            }
            let reference = text(HINT)
                .font(s.ph_style.unwrap_or(s.style))
                .wrap()
                .key("ref")
                .w(200.0);
            let typed = text_input(&TextEdit::new(HINT), s.style)
                .key("typed")
                .w(200.0);
            col()
                .items_start()
                .child(field)
                .child(el().key("below").size(200.0, 20.0))
                .child(reference)
                .child(typed)
        }

        let mut rt = Runtime::new(S { style: style(), ph_style: None }, view, (400.0, 2000.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let field_1x = rect_of(&rt, "field");
        let below_1x = rect_of(&rt, "below");
        let typed_1x = rect_of(&rt, "typed");
        assert_eq!(field_1x[3], typed_1x[3], "empty field must match same words typed");
        assert!(field_1x[3] >= 3.0 * 18.0, "expected >= 3 wrapped lines at 200pt, got {}", field_1x[3]);
        assert!(below_1x[1] >= field_1x[1] + field_1x[3], "sibling below overlapped field: {field_1x:?} vs {below_1x:?}");

        // Doubling the style size/line-height (2x text scale) grows the empty field by at least 2x.
        let style_2x = TextStyle::new(26.0, 400.0).lh(36.0);
        rt.update(|s, tx| {
            s.style = style_2x;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        let field_2x = rect_of(&rt, "field");
        let below_2x = rect_of(&rt, "below");
        assert_eq!(field_2x[3], rect_of(&rt, "typed")[3], "2x empty field must match 2x typed text");
        assert!(field_2x[3] >= field_1x[3] * 2.0, "2x field height {} should be >= 2x base {}", field_2x[3], field_1x[3]);
        assert!(below_2x[1] >= field_2x[1] + field_2x[3], "2x sibling below overlapped field");

        // Explicit placeholder_font drives the placeholder's wrapped measurement.
        let big_ph = TextStyle::new(22.0, 400.0).lh(30.0);
        rt.update(|s, tx| {
            s.style = style();
            s.ph_style = Some(big_ph);
            tx.instant();
        });
        rt.frame(2.0 / 60.0);
        assert_eq!(rect_of(&rt, "field")[3], rect_of(&rt, "ref")[3], "placeholder_font must drive measured height");
        assert!(rect_of(&rt, "field")[3] > field_1x[3], "larger placeholder_font must grow empty field");
    }

    #[test]
    fn swapping_placeholder_text_style_or_typing_remeasures() {
        struct S {
            edit: TextEdit,
            hint: &'static str,
            ph_style: Option<TextStyle>,
        }
        fn view(s: &S, _: &mut Cx<S>) -> El {
            let mut field = text_input(&s.edit, style())
                .placeholder(s.hint, Color::WHITE)
                .key("field")
                .w(200.0);
            if let Some(ps) = s.ph_style {
                field = field.placeholder_font(ps);
            }
            col().items_start().child(field)
        }

        let mut rt = Runtime::new(
            S { edit: TextEdit::new(""), hint: "Notes", ph_style: None },
            view,
            (400.0, 1200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let short = rect_of(&rt, "field")[3];
        assert_eq!(short, 18.0);

        rt.update(|s, tx| {
            s.hint = HINT;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        let long = rect_of(&rt, "field")[3];
        assert!(long > short, "longer placeholder must invalidate cached measurement: {long} vs {short}");

        rt.update(|s, tx| {
            s.hint = "Notes";
            tx.instant();
        });
        rt.frame(2.0 / 60.0);
        assert_eq!(rect_of(&rt, "field")[3], short, "shorter placeholder must shrink field back");

        rt.update(|s, tx| {
            s.ph_style = Some(TextStyle::new(24.0, 400.0).lh(32.0));
            tx.instant();
        });
        rt.frame(3.0 / 60.0);
        assert_eq!(rect_of(&rt, "field")[3], 32.0, "taller placeholder_font must invalidate cached measurement");

        rt.update(|s, tx| {
            s.hint = HINT;
            s.ph_style = None;
            s.edit = TextEdit::new("ok");
            tx.instant();
        });
        rt.frame(4.0 / 60.0);
        assert_eq!(rect_of(&rt, "field")[3], short, "non-empty field must ignore placeholder height");
    }

    #[test]
    fn indented_empty_field_holds_placeholder_as_painted() {
        struct Field {
            width: f32,
        }
        fn view(s: &Field, _: &mut Cx<Field>) -> El {
            let field = text_input(&TextEdit::new(""), style())
                .text_indent(INDENT)
                .placeholder(HINT, Color::WHITE);
            col()
                .items_start()
                .child(field.key("field").w(s.width))
                .child(text(HINT).font(style()).wrap().key("painted").w(s.width - INDENT))
                .child(text(HINT).font(style()).wrap().key("unindented").w(s.width))
        }

        let mut saw_extra_line = false;
        let mut width = 120.0;
        while width <= 300.0 {
            let mut rt = Runtime::new(Field { width }, view, (600.0, 1200.0), Env::new(true, 1.0));
            rt.frame(0.0);
            let h_field = rect_of(&rt, "field")[3];
            let h_painted = rect_of(&rt, "painted")[3];
            let h_unindented = rect_of(&rt, "unindented")[3];
            assert_eq!(h_field, h_painted, "at {width} points wide");
            if h_painted > h_unindented {
                saw_extra_line = true;
            }
            width += 3.0;
        }
        assert!(saw_extra_line, "sweep must cover a width where indent adds an extra wrapped line");
    }

    #[test]
    fn single_line_nowrap_explicit_height_and_max_lines_unchanged() {
        struct S;
        fn view(_: &S, _: &mut Cx<S>) -> El {
            let auto_field = text_input(&TextEdit::new(""), style())
                .placeholder(HINT, Color::WHITE)
                .w_full();
            col()
                .items_start()
                .child(text_input(&TextEdit::new(""), style()).single_line().placeholder(HINT, Color::WHITE).key("single").w(200.0))
                .child(text_input(&TextEdit::new(""), style()).nowrap().placeholder(HINT, Color::WHITE).key("nowrap").w(200.0))
                .child(text_input(&TextEdit::new(""), style()).placeholder(HINT, Color::WHITE).key("fixed").w(200.0).h(24.0))
                .child(text_input(&TextEdit::new("ok"), style()).placeholder(HINT, Color::WHITE).key("nonempty").w(200.0))
                .child(col().w(200.0).child(auto_grow(auto_field, 1, 2).key("autogrow")))
        }

        let mut rt = Runtime::new(S, view, (400.0, 1200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(rect_of(&rt, "single")[3], 18.0, "single_line field must remain one line tall");
        assert_eq!(rect_of(&rt, "nowrap")[3], 18.0, "nowrap field must remain one line tall");
        assert_eq!(rect_of(&rt, "fixed")[3], 24.0, "explicit height must win over wrapped placeholder");
        assert_eq!(rect_of(&rt, "nonempty")[3], 18.0, "non-empty field must measure its own text");
        assert_eq!(rect_of(&rt, "autogrow")[3], 36.0, "auto_grow(1, 2) must cap viewport at 2 lines");

        // Direct guard for internal spec.max_lines clamping on placeholder_height.
        let mut ts = TextSystem::default();
        let mut field = text_input(&TextEdit::new(""), style()).placeholder(HINT, Color::WHITE);
        let inp = field.cold.input.as_deref().unwrap();
        let spec = field.text.as_deref_mut().unwrap();
        let full = placeholder_height(&mut ts, inp, spec, 1.0, Some(200.0), false, false, false);
        spec.max_lines = 2;
        let clamped = placeholder_height(&mut ts, inp, spec, 1.0, Some(200.0), false, false, false);
        assert!(full > clamped, "unclamped {full} should exceed 2-line clamp {clamped}");
        assert_eq!(clamped, 36.0);
    }

    #[test]
    fn placeholder_measure_key_distinguishes_active_inputs_and_changes() {
        let base_el = text_input(&TextEdit::new(""), style()).placeholder("Short", Color::WHITE);
        let base_inp = base_el.cold.input.as_deref().unwrap();
        let base_spec = base_el.text.as_deref().unwrap();
        assert_eq!(placeholder_measure_key(None, base_spec, 1.0), 0);

        let single_el = text_input(&TextEdit::new(""), style()).single_line().placeholder("Short", Color::WHITE);
        assert_eq!(placeholder_measure_key(single_el.cold.input.as_deref(), single_el.text.as_deref().unwrap(), 1.0), 0);

        let empty_ph = text_input(&TextEdit::new(""), style());
        assert_eq!(placeholder_measure_key(empty_ph.cold.input.as_deref(), empty_ph.text.as_deref().unwrap(), 1.0), 0);

        let nonempty = text_input(&TextEdit::new("x"), style()).placeholder("Short", Color::WHITE);
        assert_eq!(placeholder_measure_key(nonempty.cold.input.as_deref(), nonempty.text.as_deref().unwrap(), 1.0), 0);

        let k_base = placeholder_measure_key(Some(base_inp), base_spec, 1.0);
        assert_ne!(k_base, 0);

        let longer = text_input(&TextEdit::new(""), style()).placeholder(HINT, Color::WHITE);
        assert_ne!(k_base, placeholder_measure_key(longer.cold.input.as_deref(), longer.text.as_deref().unwrap(), 1.0));

        let styled = text_input(&TextEdit::new(""), style())
            .placeholder("Short", Color::WHITE)
            .placeholder_font(TextStyle::new(20.0, 400.0).lh(26.0));
        assert_ne!(k_base, placeholder_measure_key(styled.cold.input.as_deref(), styled.text.as_deref().unwrap(), 1.0));

        let indented = text_input(&TextEdit::new(""), style()).placeholder("Short", Color::WHITE).text_indent(16.0);
        assert_ne!(k_base, placeholder_measure_key(indented.cold.input.as_deref(), indented.text.as_deref().unwrap(), 1.0));

        let unwrapped = text_input(&TextEdit::new(""), style()).placeholder("Short", Color::WHITE).nowrap();
        assert_ne!(k_base, placeholder_measure_key(unwrapped.cold.input.as_deref(), unwrapped.text.as_deref().unwrap(), 1.0));
    }

    type SeenCalls = std::rc::Rc<std::cell::RefCell<Vec<(String, TextStyle)>>>;

    struct CellMeasurer {
        cell_w: f32,
        seen: SeenCalls,
    }

    impl CellMeasurer {
        fn build(cell_w: f32) -> (std::rc::Rc<dyn crate::text::TextMeasurer>, SeenCalls) {
            let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let measurer: std::rc::Rc<dyn crate::text::TextMeasurer> = std::rc::Rc::new(Self {
                cell_w,
                seen: std::rc::Rc::clone(&seen),
            });
            (measurer, seen)
        }
    }

    impl crate::text::TextMeasurer for CellMeasurer {
        fn layout(&self, req: &crate::text::TextMeasureRequest<'_>) -> Option<crate::text::MeasuredText> {
            use crate::text::{
                CaretSide, CaretStop, LineEnd, MeasuredLine, MeasuredText, PlainWrap, TextWidth,
                VisualCluster,
            };

            self.seen.borrow_mut().push((req.display.to_owned(), req.style));
            let cw = self.cell_w;
            let line_h = req.style.line_px();
            let max_w = match req.width {
                TextWidth::MaxContent => f32::INFINITY,
                TextWidth::MinContent => 0.0,
                TextWidth::AtMost(w) => w.max(0.0),
            };
            let chars: Vec<(usize, usize)> = req
                .display
                .char_indices()
                .map(|(i, c)| (i, i + c.len_utf8()))
                .collect();
            if chars.is_empty() {
                return Some(MeasuredText {
                    lines: vec![MeasuredLine {
                        bytes: 0..0,
                        end: LineEnd::EndOfText,
                        top: 0.0,
                        height: line_h,
                        baseline: line_h * 0.8,
                        advance: 0.0,
                        full_advance: 0.0,
                        clusters: Vec::new(),
                        carets: vec![CaretStop { byte: 0, side: CaretSide::Downstream, x: 0.0 }],
                    }],
                });
            }
            let mut lines = Vec::new();
            let mut top = 0.0f32;
            let mut i = 0;
            while i < chars.len() {
                let lstart = chars[i].0;
                let mut x = 0.0f32;
                let mut clusters = Vec::new();
                let mut carets = vec![CaretStop {
                    byte: lstart,
                    side: CaretSide::Downstream,
                    x: 0.0,
                }];
                let mut lend = lstart;
                let mut wrapped = false;
                while i < chars.len() {
                    let (cs, ce) = chars[i];
                    if req.wrap != PlainWrap::NoWrap && !clusters.is_empty() && x + cw > max_w + 1e-4 {
                        wrapped = true;
                        break;
                    }
                    clusters.push(VisualCluster { bytes: cs..ce, x: x..(x + cw) });
                    x += cw;
                    lend = ce;
                    i += 1;
                }
                for (ci, cl) in clusters.iter().enumerate() {
                    let soft_last = wrapped && ci + 1 == clusters.len();
                    carets.push(CaretStop {
                        byte: cl.bytes.end,
                        side: if soft_last { CaretSide::Upstream } else { CaretSide::Downstream },
                        x: cl.x.end,
                    });
                }
                lines.push(MeasuredLine {
                    bytes: lstart..lend,
                    end: if wrapped { LineEnd::SoftWrap } else { LineEnd::EndOfText },
                    top,
                    height: line_h,
                    baseline: top + line_h * 0.8,
                    advance: x,
                    full_advance: x,
                    clusters,
                    carets,
                });
                top += line_h;
            }
            Some(MeasuredText { lines })
        }
    }

    #[test]
    fn custom_measurer_empty_multiline_field_measures_wrapped_placeholder() {
        const PLACEHOLDER: &str = "abcdefghi";
        let base_style = TextStyle::new(14.0, 400.0).lh(20.0);
        let custom_ph_style = TextStyle::new(18.0, 400.0).lh(30.0);

        struct S {
            edit: TextEdit,
            ph_style: Option<TextStyle>,
        }

        fn view(s: &S, _: &mut Cx<S>) -> El {
            let base = TextStyle::new(14.0, 400.0).lh(20.0);
            let mut field = text_input(&s.edit, base)
                .wrap_anywhere()
                .placeholder(PLACEHOLDER, Color::WHITE)
                .key("field")
                .w(30.0);
            if let Some(ps) = s.ph_style {
                field = field.placeholder_font(ps);
            }
            let auto_field = text_input(&TextEdit::new(""), base)
                .wrap_anywhere()
                .placeholder(PLACEHOLDER, Color::WHITE)
                .w_full();
            col()
                .items_start()
                .child(field)
                .child(col().w(30.0).child(auto_grow(auto_field, 1, 2).key("autogrow")))
        }

        let (measurer, seen) = CellMeasurer::build(10.0);
        let mut rt = Runtime::with_text(
            S { edit: TextEdit::new(""), ph_style: None },
            view,
            (200.0, 400.0),
            Env::new(true, 1.0),
            TextSystem::default().with_measurer(measurer),
        );
        rt.frame(0.0);
        assert_eq!(
            rect_of(&rt, "field")[3],
            60.0,
            "9 chars at 10x20 pt cells in 30 pt width must measure 3 rows (60 pt)",
        );
        assert_eq!(
            rect_of(&rt, "autogrow")[3],
            40.0,
            "auto_grow(1, 2) must clamp to 2 rows (40 pt)",
        );

        // Entering 1-row text drops the height back to a single 20 pt row.
        rt.update(|s, tx| {
            s.edit = TextEdit::new("a");
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(rect_of(&rt, "field")[3], 20.0, "1-row typed text must drop height to 20 pt");

        // Clearing text returns to the 3-row placeholder height, then starting IME preedit drops it to 20 pt.
        rt.update(|s, tx| {
            s.edit = TextEdit::new("");
            tx.instant();
        });
        rt.frame(2.0 / 60.0);
        assert_eq!(rect_of(&rt, "field")[3], 60.0, "clearing text must restore 3-row placeholder height");

        rt.update(|s, tx| {
            let mut pre = TextEdit::new("");
            pre.ime(&crate::edit::Ime::Preedit("a".into(), Some((1, 1)), Vec::new()));
            s.edit = pre;
            tx.instant();
        });
        rt.frame(3.0 / 60.0);
        assert_eq!(rect_of(&rt, "field")[3], 20.0, "active IME preedit must drop height to 20 pt");

        // Clearing preedit and setting a custom placeholder_font drives placeholder sizing.
        seen.borrow_mut().clear();
        rt.update(|s, tx| {
            s.edit = TextEdit::new("");
            s.ph_style = Some(custom_ph_style);
            tx.instant();
        });
        rt.frame(4.0 / 60.0);
        assert_eq!(
            rect_of(&rt, "field")[3],
            90.0,
            "30 pt custom placeholder line height across 3 rows must measure 90 pt",
        );
        assert!(
            seen.borrow().iter().any(|(d, st)| d == PLACEHOLDER && *st == custom_ph_style),
            "custom measurer must receive placeholder text with custom placeholder_style: {:?}",
            *seen.borrow(),
        );

        // Direct guard for internal spec.max_lines clamping and MinContent probes on custom placeholders.
        let (direct_m, _) = CellMeasurer::build(10.0);
        let mut ts = TextSystem::default().with_measurer(direct_m);
        let mut field = text_input(&TextEdit::new(""), base_style)
            .wrap_anywhere()
            .placeholder(PLACEHOLDER, Color::WHITE);
        let inp = field.cold.input.as_deref().unwrap();
        let spec = field.text.as_deref_mut().unwrap();
        assert_eq!(placeholder_height(&mut ts, inp, spec, 1.0, Some(30.0), false, true, false), 60.0);
        assert_eq!(placeholder_height(&mut ts, inp, spec, 1.0, Some(0.0), true, true, false), 180.0);
        spec.max_lines = 2;
        assert_eq!(placeholder_height(&mut ts, inp, spec, 1.0, Some(30.0), false, true, false), 40.0);
    }

    #[test]
    fn custom_measurer_never_receives_placeholder_for_secure_multiline_field() {
        const DIRECT_HINT: &str = "secret-direct-placeholder";
        const REVEALED_HINT: &str = "secret-revealed-placeholder";
        const ANCESTOR_HINT: &str = "secret-ancestor-placeholder";

        fn view(_: &(), _: &mut Cx<()>) -> El {
            let base = TextStyle::new(14.0, 400.0).lh(20.0);
            col()
                .items_start()
                .child(
                    text_input(&TextEdit::new("").secure(), base)
                        .secure()
                        .wrap_anywhere()
                        .placeholder(DIRECT_HINT, Color::WHITE)
                        .key("sec_direct")
                        .w(30.0),
                )
                .child(
                    text_input(&TextEdit::new("").secure().revealed(true), base)
                        .secure()
                        .revealed(true)
                        .wrap_anywhere()
                        .placeholder(REVEALED_HINT, Color::WHITE)
                        .key("sec_revealed")
                        .w(30.0),
                )
                .child(
                    col().secure().child(
                        text_input(&TextEdit::new(""), base)
                            .wrap_anywhere()
                            .placeholder(ANCESTOR_HINT, Color::WHITE)
                            .key("sec_ancestor")
                            .w(30.0),
                    ),
                )
        }

        let (measurer, seen) = CellMeasurer::build(10.0);
        let mut rt = Runtime::with_text(
            (),
            view,
            (200.0, 400.0),
            Env::new(true, 1.0),
            TextSystem::default().with_measurer(measurer),
        );
        rt.frame(0.0);
        assert!(
            !seen.borrow().iter().any(|(d, _)| {
                d == DIRECT_HINT || d == REVEALED_HINT || d == ANCESTOR_HINT || d.contains("placeholder")
            }),
            "custom measurer must never be called with secure field placeholder text: {:?}",
            *seen.borrow(),
        );
        assert_eq!(
            rt.core().text.cached_layout_count(),
            0,
            "secure multiline placeholders must not populate the shared layout cache",
        );
    }

    #[test]
    fn elision_caches_winners_with_layout_ids_without_caching_probes_or_secure_text() {
        use crate::text::TextLayout;

        const N_TRUNC: usize = 8;
        const N_CLAMP: usize = 6;

        fn assert_elided_with_id<S: 'static>(rt: &Runtime<S>, key: &str) {
            let core = rt.core();
            let node = core
                .tree
                .nodes
                .iter()
                .find(|n| n.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing node {key:?}"));
            assert!(node.elided.is_some(), "expected {key:?} to elide");
            let single = match node.text_layout() {
                Some(TextLayout::Single(l)) => l,
                other => panic!("expected Single layout for {key:?}, got {:?}", other.is_some()),
            };
            assert!(
                core.text.layout_id(single).is_some(),
                "winning elided layout for {key:?} must carry a stamped LayoutId",
            );
        }

        fn trunc_view(&truncate: &bool, _: &mut Cx<bool>) -> El {
            let font = TextStyle::new(13.0, 400.0).lh(18.0);
            let mut root = col().key("root").w(90.0);
            for i in 0..N_TRUNC {
                let s = format!("Distinct label {i:02} with plenty of trailing words to force binary search");
                let mut item = text(s).key(format!("t{i}")).font(font).min_w(0.0);
                if truncate {
                    item = item.truncate();
                }
                root = root.child(item);
            }
            root
        }

        let mut rt_plain = Runtime::new(false, trunc_view, (300.0, 400.0), Env::new(true, 1.0));
        rt_plain.frame(0.0);
        let plain_layouts = rt_plain.core().text.cached_layout_count();

        let mut rt_trunc = Runtime::new(true, trunc_view, (300.0, 400.0), Env::new(true, 1.0));
        rt_trunc.frame(0.0);
        for i in 0..N_TRUNC {
            assert_elided_with_id(&rt_trunc, &format!("t{i}"));
        }
        assert_eq!(rt_trunc.core().text.cached_elision_count(), N_TRUNC);
        assert!(
            rt_trunc.core().text.cached_layout_count() <= plain_layouts,
            "discarded truncation probes must not grow cached_layout_count ({} > plain {})",
            rt_trunc.core().text.cached_layout_count(),
            plain_layouts,
        );

        fn clamp_view(_: &(), _: &mut Cx<()>) -> El {
            let font = TextStyle::new(13.0, 400.0).lh(18.0);
            let mut root = col().key("root").w(110.0);
            for i in 0..N_CLAMP {
                let s = format!(
                    "Clamped paragraph {i:02} describing enough distinct words across multiple lines to exceed two lines and run a probe search cleanly"
                );
                root = root.child(text(s).key(format!("c{i}")).font(font).wrap().max_lines(2).min_w(0.0));
            }
            root
        }

        let mut rt_clamp = Runtime::new((), clamp_view, (300.0, 600.0), Env::new(true, 1.0));
        rt_clamp.frame(0.0);
        for i in 0..N_CLAMP {
            assert_elided_with_id(&rt_clamp, &format!("c{i}"));
        }
        assert_eq!(rt_clamp.core().text.cached_elision_count(), N_CLAMP);
        assert!(
            rt_clamp.core().text.cached_layout_count() <= N_CLAMP,
            "discarded line-clamp probes must not grow cached_layout_count ({} > {})",
            rt_clamp.core().text.cached_layout_count(),
            N_CLAMP,
        );

        fn secure_view(_: &(), _: &mut Cx<()>) -> El {
            let font = TextStyle::new(13.0, 400.0).lh(18.0);
            col()
                .key("root")
                .w(90.0)
                .child(
                    text("Direct concealed secret label that is masked by default")
                        .key("sec_masked")
                        .font(font)
                        .secure()
                        .truncate()
                        .min_w(0.0),
                )
                .child(
                    text("Direct secret label that is definitely too wide to fit cleanly")
                        .key("sec_direct")
                        .font(font)
                        .secure()
                        .revealed(true)
                        .truncate()
                        .min_w(0.0),
                )
                .child(
                    col().secure().w(90.0).child(
                        text("Inherited secret label that is definitely too wide to fit cleanly")
                            .key("sec_inherited")
                            .font(font)
                            .truncate()
                            .min_w(0.0),
                    ),
                )
        }

        let mut rt_sec = Runtime::new((), secure_view, (300.0, 200.0), Env::new(true, 1.0));
        rt_sec.frame(0.0);
        assert_elided_with_id(&rt_sec, "sec_direct");
        assert_elided_with_id(&rt_sec, "sec_inherited");
        assert_eq!(rt_sec.core().text.cached_elision_count(), 0);
        assert_eq!(rt_sec.core().text.cached_layout_count(), 0);
    }
}
