use std::cell::Cell;

use crate::{
    Cx, Direction, El, Env, GrowthSpec, Live, Runtime, ScrollSpec, TextEdit, TextStyle, col, el,
    row, text_input,
};

const INTER: &[u8] = include_bytes!("../../../../assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../assets/IBMPlexMono-Regular.ttf");

fn embedded_text() -> crate::text::TextSystem {
    crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn body_style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn make_prose(paragraphs: usize) -> String {
    (0..paragraphs)
        .map(|p| {
            format!(
                "Paragraph {p:04}: the quick brown fox jumps over the lazy dog across wrapped lines of prose text."
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn byte_at_paragraph(text: &str, target: usize) -> usize {
    if target == 0 {
        return 0;
    }
    let mut seen = 0usize;
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' {
            seen += 1;
            if seen == target {
                return (idx + 1).min(text.len());
            }
        }
    }
    text.len()
}

fn scroll_state<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a crate::runtime::ScrollState {
    let id = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll viewport {key:?}"))
        .id;
    &rt.scroll.scrolls[&id]
}

fn caret_and_vp<S: 'static>(rt: &Runtime<S>, vp_key: &str, field_key: &str) -> ([f32; 4], [f32; 4]) {
    let els = rt.elements();
    let vp = els
        .iter()
        .find(|e| e.key.as_deref() == Some(vp_key))
        .unwrap_or_else(|| panic!("missing viewport {vp_key:?}"))
        .rect;
    let caret = els
        .iter()
        .find(|e| e.key.as_deref() == Some(field_key))
        .unwrap_or_else(|| panic!("missing field {field_key:?}"))
        .caret
        .unwrap_or_else(|| panic!("missing caret on {field_key:?}"));
    (vp, caret)
}

fn assert_caret_visible_y<S: 'static>(rt: &Runtime<S>, vp_key: &str, field_key: &str, step: &str) {
    let (vp, caret) = caret_and_vp(rt, vp_key, field_key);
    assert!(
        caret[1] >= vp[1] - 1.0 && caret[1] + caret[3] <= vp[1] + vp[3] + 1.0,
        "{step}: caret y=[{}, {}] outside viewport y=[{}, {}]",
        caret[1],
        caret[1] + caret[3],
        vp[1],
        vp[1] + vp[3]
    );
}

fn assert_caret_visible_x<S: 'static>(rt: &Runtime<S>, vp_key: &str, field_key: &str, step: &str) {
    let (vp, caret) = caret_and_vp(rt, vp_key, field_key);
    assert!(
        caret[0] >= vp[0] - 1.0 && caret[0] + caret[2] <= vp[0] + vp[2] + 1.0,
        "{step}: caret x=[{}, {}] outside viewport x=[{}, {}]",
        caret[0],
        caret[0] + caret[2],
        vp[0],
        vp[0] + vp[2]
    );
}

struct NoteState {
    edit: TextEdit,
    stick_bottom: bool,
    scroll_anchor: bool,
    seen_caret: Cell<Option<[f32; 4]>>,
}

fn note_view(s: &NoteState, cx: &mut Cx<NoteState>) -> El {
    s.seen_caret.set(cx.caret("field"));
    let mut vp = col()
        .key("viewport")
        .w_full()
        .h_full()
        .padding(16.0)
        .scroll(ScrollSpec { stick_bottom: s.stick_bottom });
    if s.scroll_anchor {
        vp = vp.scroll_anchor();
    }
    let field = text_input(&s.edit, body_style())
        .key("field")
        .w_full()
        .wrap()
        .reveal_caret_on_focus(true)
        .on_edit(|s: &mut NoteState| &mut s.edit);
    col().w_full().h_full().child(vp.child(field))
}

fn make_note_rt(
    paragraphs: usize,
    caret_para: usize,
    viewport: (f32, f32),
    stick_bottom: bool,
    scroll_anchor: bool,
) -> Runtime<NoteState> {
    let text = make_prose(paragraphs);
    let pos = byte_at_paragraph(&text, caret_para);
    let mut edit = TextEdit::new(text);
    edit.focused = true;
    edit.anchor = pos;
    edit.focus = pos;
    let mut rt = Runtime::with_text(
        NoteState {
            edit,
            stick_bottom,
            scroll_anchor,
            seen_caret: Cell::new(None),
        },
        note_view,
        viewport,
        Env::new(true, 1.0),
        embedded_text(),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn center_caret_in_viewport(rt: &mut Runtime<NoteState>) {
    let (vp, caret) = caret_and_vp(rt, "viewport", "field");
    let cur = scroll_state(rt, "viewport").offset;
    let max = scroll_state(rt, "viewport").max;
    let want = (cur + f64::from(caret[1] - vp[1]) - f64::from(vp[3]) * 0.4).clamp(0.0, max);
    rt.update(move |_, tx| tx.scroll_to_instant("viewport", 0.0, want as f32));
    rt.frame(1.0 / 60.0);
    assert_caret_visible_y(rt, "viewport", "field", "center setup");
}

#[test]
fn narrow_and_widen_small_and_200kb_notes_keep_caret_visible_first_frame_and_idle() {
    for (label, paragraphs, caret_para) in [("small", 80, 45), ("200kb", 2_200, 1_100)] {
        let mut rt = make_note_rt(paragraphs, caret_para, (760.0, 320.0), false, false);
        center_caret_in_viewport(&mut rt);
        let (vp0, c0) = caret_and_vp(&rt, "viewport", "field");
        let anchor0 = c0[1] - vp0[1];
        assert!(scroll_state(&rt, "viewport").offset > 10.0, "{label}: scrolled into interior");

        for (step_idx, width) in [760.0_f32, 759.0, 760.0, 388.0, 760.0].into_iter().enumerate() {
            rt.set_viewport((width, 320.0), 1.0);
            rt.frame(1.0 / 60.0);
            assert_caret_visible_y(
                &rt,
                "viewport",
                "field",
                &format!("{label} step={step_idx} w={width} first frame"),
            );
            let (vp1, c1) = caret_and_vp(&rt, "viewport", "field");
            let anchor1 = c1[1] - vp1[1];
            assert!(
                (anchor1 - anchor0).abs() <= 2.5,
                "{label} step={step_idx} w={width}: anchor_dy drifted {anchor0} -> {anchor1}"
            );
            let y_first = scroll_state(&rt, "viewport").offset;
            let commits_first = rt.stats.commits;
            rt.frame(1.0 / 60.0);
            assert_caret_visible_y(
                &rt,
                "viewport",
                "field",
                &format!("{label} step={step_idx} w={width} idle"),
            );
            assert!(
                (scroll_state(&rt, "viewport").offset - y_first).abs() < 1e-6,
                "{label} step={step_idx} w={width}: idle frame drifted scroll"
            );
            if label == "small" {
                assert_eq!(rt.stats.commits, commits_first, "{label}: idle frame must not recommit");
            }
        }
    }
}

#[test]
fn manual_offscreen_scroll_before_resize_never_hijacks_scroll() {
    let mut rt = make_note_rt(120, 90, (760.0, 300.0), false, false);
    // Scroll manually back to top so caret at paragraph 90 is well offscreen below.
    rt.update(|_, tx| tx.scroll_to_instant("viewport", 0.0, 0.0));
    rt.frame(1.0 / 60.0);
    let (vp, caret) = caret_and_vp(&rt, "viewport", "field");
    assert!(caret[1] > vp[1] + vp[3] + 50.0, "caret must be offscreen before resize");
    let before = scroll_state(&rt, "viewport").offset;

    rt.set_viewport((388.0, 300.0), 1.0);
    rt.frame(1.0 / 60.0);
    let after = scroll_state(&rt, "viewport").offset;
    assert!(
        (after - before).abs() < 1e-6,
        "offscreen caret must not hijack scroll: {before} -> {after}"
    );
}

#[test]
fn top_of_document_stays_at_zero_until_narrowing_pushes_caret_past_bottom() {
    let mut rt = make_note_rt(60, 1, (760.0, 320.0), false, false);
    rt.update(|_, tx| tx.scroll_to_instant("viewport", 0.0, 0.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(scroll_state(&rt, "viewport").offset, 0.0);

    // Narrow modestly while paragraph 1 stays well inside the top viewport: scroll stays 0.0.
    rt.set_viewport((420.0, 320.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(scroll_state(&rt, "viewport").offset, 0.0, "top-of-doc caret stays at scroll_y=0");
    assert_caret_visible_y(&rt, "viewport", "field", "top modest narrow");

    // Now move caret near the bottom edge of the first screen while still at scroll_y == 0.0,
    // then narrow sharply so wrapped lines above push the caret past the viewport bottom.
    let mut rt2 = make_note_rt(60, 7, (760.0, 320.0), false, false);
    rt2.update(|_, tx| tx.scroll_to_instant("viewport", 0.0, 0.0));
    rt2.frame(1.0 / 60.0);
    assert_eq!(scroll_state(&rt2, "viewport").offset, 0.0);
    assert_caret_visible_y(&rt2, "viewport", "field", "near-bottom at scroll 0");

    rt2.set_viewport((220.0, 320.0), 1.0);
    rt2.frame(1.0 / 60.0);
    assert!(
        scroll_state(&rt2, "viewport").offset > 1.0,
        "narrowing that pushes caret past bottom must scroll from 0.0"
    );
    assert_caret_visible_y(&rt2, "viewport", "field", "pushed past bottom");
}

#[test]
fn forty_frame_live_resize_drag_keeps_caret_visible_every_frame() {
    let mut rt = make_note_rt(100, 55, (760.0, 300.0), false, false);
    center_caret_in_viewport(&mut rt);

    for frame in 1..=40 {
        let w = 760.0 - frame as f32 * 10.0;
        rt.set_viewport((w, 300.0), 1.0);
        rt.frame(1.0 / 60.0);
        assert_caret_visible_y(&rt, "viewport", "field", &format!("drag frame {frame} w={w}"));
    }
    for frame in 1..=40 {
        let w = 360.0 + frame as f32 * 10.0;
        rt.set_viewport((w, 300.0), 1.0);
        rt.frame(1.0 / 60.0);
        assert_caret_visible_y(&rt, "viewport", "field", &format!("widen frame {frame} w={w}"));
    }
}

#[test]
fn live_width_splitter_preserves_caret_with_zero_commits() {
    struct SplitState {
        sidebar_w: Live<f32>,
        edit: TextEdit,
    }

    fn split_view(s: &SplitState, _: &mut Cx<SplitState>) -> El {
        let side = el().key("sidebar").w(120.0).h_full().live_width(&s.sidebar_w);
        let main = col()
            .key("viewport")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .padding(12.0)
            .scroll(ScrollSpec::default())
            .child(
                text_input(&s.edit, body_style())
                    .key("field")
                    .w_full()
                    .wrap()
                    .reveal_caret_on_focus(true)
                    .on_edit(|s: &mut SplitState| &mut s.edit),
            );
        row().w_full().h_full().child(side).child(main)
    }

    let text = make_prose(90);
    let pos = byte_at_paragraph(&text, 50);
    let mut edit = TextEdit::new(text);
    edit.focused = true;
    edit.anchor = pos;
    edit.focus = pos;

    let mut rt = Runtime::with_text(
        SplitState { sidebar_w: Live::new(120.0), edit },
        split_view,
        (760.0, 300.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    rt.check_live_only(false);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let (vp, caret) = caret_and_vp(&rt, "viewport", "field");
    let cur = scroll_state(&rt, "viewport").offset;
    let max = scroll_state(&rt, "viewport").max;
    let want = (cur + f64::from(caret[1] - vp[1]) - f64::from(vp[3]) * 0.4).clamp(0.0, max);
    rt.update(move |_, tx| tx.scroll_to_instant("viewport", 0.0, want as f32));
    rt.frame(1.0 / 60.0);
    assert_caret_visible_y(&rt, "viewport", "field", "splitter start");

    let commits0 = rt.stats.commits;
    for step in 1..=20 {
        rt.state.sidebar_w.set(120.0 + step as f32 * 16.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.stats.commits, commits0, "live_width splitter step {step} must not commit");
        assert_caret_visible_y(&rt, "viewport", "field", &format!("splitter step {step}"));
    }
}

#[test]
fn diagonal_shrink_reveals_caret_while_height_only_resize_leaves_scroll_untouched() {
    let mut rt = make_note_rt(100, 50, (760.0, 400.0), false, false);
    // Put caret near bottom of the 400 pt viewport (around y = 320).
    let (vp, caret) = caret_and_vp(&rt, "viewport", "field");
    let cur = scroll_state(&rt, "viewport").offset;
    let max = scroll_state(&rt, "viewport").max;
    let want = (cur + f64::from(caret[1] - vp[1]) - 300.0).clamp(0.0, max);
    rt.update(move |_, tx| tx.scroll_to_instant("viewport", 0.0, want as f32));
    rt.frame(1.0 / 60.0);
    assert_caret_visible_y(&rt, "viewport", "field", "before height-only");

    // Height-only resize (width unchanged 760 -> 760, height 400 -> 200) must leave scroll_y untouched.
    let before_y = scroll_state(&rt, "viewport").offset;
    rt.set_viewport((760.0, 200.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert!(
        (scroll_state(&rt, "viewport").offset - before_y).abs() < 1e-6,
        "height-only resize must not change scroll_y"
    );

    // Restore 400 height and place caret near y = 300 again, then shrink diagonally (w & h).
    rt.set_viewport((760.0, 400.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_caret_visible_y(&rt, "viewport", "field", "restored before diagonal");
    rt.set_viewport((388.0, 140.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_caret_visible_y(&rt, "viewport", "field", "after diagonal shrink");
}

#[test]
fn scroll_anchor_explicit_scroll_to_stick_bottom_and_cx_caret_cooperate() {
    // 1. `.scroll_anchor()` must not tug the viewport back over reflow caret restoration.
    let mut rt_anchor = make_note_rt(100, 55, (760.0, 300.0), false, true);
    center_caret_in_viewport(&mut rt_anchor);
    rt_anchor.set_viewport((360.0, 300.0), 1.0);
    rt_anchor.frame(1.0 / 60.0);
    assert_caret_visible_y(&rt_anchor, "viewport", "field", "scroll_anchor first frame");
    rt_anchor.frame(1.0 / 60.0);
    assert_caret_visible_y(&rt_anchor, "viewport", "field", "scroll_anchor after follow_keeps");

    // 2. Explicit same-frame `Tx::scroll_to` wins over reflow caret restoration.
    let mut rt_tx = make_note_rt(100, 55, (760.0, 300.0), false, false);
    center_caret_in_viewport(&mut rt_tx);
    rt_tx.set_viewport((360.0, 300.0), 1.0);
    rt_tx.update(|_, tx| tx.scroll_to_instant("viewport", 0.0, 24.0));
    rt_tx.frame(1.0 / 60.0);
    assert!(
        (scroll_state(&rt_tx, "viewport").offset - 24.0).abs() < 0.5,
        "explicit Tx::scroll_to_instant must win on resize frame"
    );

    // 3. `stick_bottom: true` — detached stays detached (`let_down`), pinned unpins if caret pushed off.
    let mut rt_det = make_note_rt(80, 79, (360.0, 300.0), true, false);
    let max_narrow = scroll_state(&rt_det, "viewport").max;
    rt_det.update(move |_, tx| tx.scroll_to_instant("viewport", 0.0, (max_narrow - 20.0).max(0.0) as f32));
    rt_det.frame(1.0 / 60.0);
    assert!(!scroll_state(&rt_det, "viewport").pinned(), "scrolled up detaches stick_bottom");
    assert_caret_visible_y(&rt_det, "viewport", "field", "detached caret visible before widen");
    // Widen so content shrinks and target clamps to new max; viewport must stay detached.
    rt_det.set_viewport((760.0, 300.0), 1.0);
    rt_det.frame(1.0 / 60.0);
    assert!(!scroll_state(&rt_det, "viewport").pinned(), "widening must not re-pin detached stick_bottom");
    assert!(scroll_state(&rt_det, "viewport").let_down, "clamped detached stick_bottom must latch let_down");

    let mut rt_pin = make_note_rt(80, 70, (760.0, 300.0), true, false);
    rt_pin.update(|_, tx| tx.scroll_to_bottom_instant("viewport"));
    rt_pin.frame(1.0 / 60.0);
    assert!(scroll_state(&rt_pin, "viewport").pinned(), "starts pinned at bottom");
    assert_caret_visible_y(&rt_pin, "viewport", "field", "pinned caret visible near top of view");
    // Narrow sharply so paragraphs 71..80 below the caret wrap taller than the viewport:
    // staying pinned at max would push paragraph 70 off top, so reflow unpins to keep caret visible.
    rt_pin.set_viewport((220.0, 300.0), 1.0);
    rt_pin.frame(1.0 / 60.0);
    assert_caret_visible_y(&rt_pin, "viewport", "field", "pinned narrow keeps caret visible");
    assert!(!scroll_state(&rt_pin, "viewport").pinned(), "unpinned when bottom outran caret");

    // 4. `Cx::caret` updates in the same frame as reflow restoration.
    let mut rt_cx = make_note_rt(100, 55, (760.0, 300.0), false, false);
    center_caret_in_viewport(&mut rt_cx);
    rt_cx.set_viewport((360.0, 300.0), 1.0);
    rt_cx.frame(1.0 / 60.0);
    let (_, actual) = caret_and_vp(&rt_cx, "viewport", "field");
    let seen = rt_cx.state.seen_caret.get().expect("Cx::caret must be populated");
    assert!(
        (seen[1] - actual[1]).abs() <= 1.0,
        "Cx::caret y={} must match post-reflow caret y={} on the same frame",
        seen[1],
        actual[1]
    );
}

#[test]
fn scroll_xy_ltr_and_rtl_reveal_caret_horizontally_on_narrow() {
    struct XyState {
        edit: TextEdit,
        dir: Direction,
    }

    fn xy_view(s: &XyState, _: &mut Cx<XyState>) -> El {
        col().w_full().h_full().child(
            col()
                .key("viewport")
                .dir(s.dir)
                .w_full()
                .h_full()
                .scroll_xy()
                .child(
                    text_input(&s.edit, body_style())
                        .key("field")
                        .w(640.0)
                        .on_edit(|s: &mut XyState| &mut s.edit),
                ),
        )
    }

    for (label, dir) in [("ltr", Direction::Ltr), ("rtl", Direction::Rtl)] {
        let line = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi";
        let mut edit = TextEdit::new(line);
        edit.focused = true;
        // Logical end sits on the trailing visual edge in both LTR (right) and RTL (left).
        let pos = line.len();
        edit.anchor = pos;
        edit.focus = pos;

        let mut rt = Runtime::with_text(
            XyState { edit, dir },
            xy_view,
            (760.0, 200.0),
            Env::new(true, 1.0),
            embedded_text(),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert_caret_visible_x(&rt, "viewport", "field", &format!("{label} wide"));

        rt.set_viewport((260.0, 200.0), 1.0);
        rt.frame(1.0 / 60.0);
        assert!(
            scroll_state(&rt, "viewport").x.offset > 10.0,
            "{label}: narrowing must scroll X to keep caret visible"
        );
        assert_caret_visible_x(&rt, "viewport", "field", &format!("{label} narrowed"));
    }
}

#[test]
fn virtualized_text_input_rows_remount_and_keep_caret_visible_on_narrow() {
    fn rows_view(s: &Vec<TextEdit>, _: &mut Cx<Vec<TextEdit>>) -> El {
        let children = s.iter().enumerate().map(|(i, edit)| {
            text_input(edit, body_style())
                .key(format!("b{i}"))
                .w_full()
                .wrap()
                .reveal_caret_on_focus(true)
                .on_edit(move |s: &mut Vec<TextEdit>| &mut s[i])
        });
        col().w_full().h_full().child(
            col()
                .key("viewport")
                .w_full()
                .h_full()
                .padding(12.0)
                .scroll(ScrollSpec::default())
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .gap(8.0)
                        .growth(GrowthSpec::default())
                        .children(children)
                        .virtualize(40.0),
                ),
        )
    }

    let mut rows: Vec<TextEdit> = (0..120)
        .map(|i| {
            TextEdit::new(format!(
                "Row {i:03}: wrapped editable prose block with enough words to grow taller when the viewport narrows sharply."
            ))
        })
        .collect();
    rows[80].focused = true;
    let end = rows[80].text.len();
    rows[80].anchor = end;
    rows[80].focus = end;

    let mut rt = Runtime::with_text(
        rows,
        rows_view,
        (760.0, 280.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_into_view("b80"));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_caret_visible_y(&rt, "viewport", "b80", "virtual row wide");

    rt.set_viewport((260.0, 280.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_caret_visible_y(&rt, "viewport", "b80", "virtual row narrowed first frame");
    rt.frame(1.0 / 60.0);
    assert_caret_visible_y(&rt, "viewport", "b80", "virtual row narrowed idle");
}

#[test]
fn horizontal_explicit_scroll_into_view_and_scroll_to_win_on_narrow() {
    fn horiz_view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        col().w_full().h_full().child(
            col().key("viewport").w_full().h_full().scroll_xy().child(
                row()
                    .w(780.0)
                    .h(60.0)
                    .child(
                        text_input(s, body_style())
                            .key("field")
                            .w(240.0)
                            .on_edit(|s: &mut TextEdit| s),
                    )
                    .child(el().w(420.0).h(40.0))
                    .child(el().key("far_right").w(120.0).h(40.0)),
            ),
        )
    }

    let make_rt = || {
        let mut edit = TextEdit::new("left side caret");
        edit.focused = true;
        edit.anchor = 0;
        edit.focus = 0;
        let mut rt = Runtime::with_text(
            edit,
            horiz_view,
            (760.0, 160.0),
            Env::new(true, 1.0),
            embedded_text(),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert_caret_visible_x(&rt, "viewport", "field", "horiz initial");
        rt
    };

    // 1. Same-frame explicit `Tx::scroll_into_view("far_right")` wins over reflow caret X restore.
    let mut rt_reveal = make_rt();
    rt_reveal.set_viewport((260.0, 160.0), 1.0);
    rt_reveal.update(|_, tx| tx.scroll_into_view("far_right"));
    rt_reveal.frame(1.0 / 60.0);
    assert!(
        scroll_state(&rt_reveal, "viewport").x.offset > 400.0,
        "explicit horizontal scroll_into_view must not be undone by reflow caret restore"
    );

    // 2. Same-frame explicit `Tx::scroll_to_instant("viewport", 320.0, 0.0)` wins on X.
    let mut rt_to = make_rt();
    rt_to.set_viewport((260.0, 160.0), 1.0);
    rt_to.update(|_, tx| tx.scroll_to_instant("viewport", 320.0, 0.0));
    rt_to.frame(1.0 / 60.0);
    assert!(
        (scroll_state(&rt_to, "viewport").x.offset - 320.0).abs() < 0.5,
        "explicit horizontal scroll_to_instant must not be undone by reflow caret restore"
    );
}

#[test]
fn virtualized_height_only_resize_never_remounts_or_moves_scroll() {
    fn rows_view(s: &Vec<TextEdit>, _: &mut Cx<Vec<TextEdit>>) -> El {
        let children = s.iter().enumerate().map(|(i, edit)| {
            text_input(edit, body_style())
                .key(format!("b{i}"))
                .w_full()
                .wrap()
                .on_edit(move |s: &mut Vec<TextEdit>| &mut s[i])
        });
        col().w_full().h_full().child(
            col()
                .key("viewport")
                .w_full()
                .h_full()
                .scroll(ScrollSpec::default())
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .gap(8.0)
                        .growth(GrowthSpec::default())
                        .children(children)
                        .virtualize(40.0),
                ),
        )
    }

    let mut rows: Vec<TextEdit> = (0..120)
        .map(|i| TextEdit::new(format!("Row {i:03}: short virtualized line.")))
        .collect();
    rows[80].focused = true;

    let mut rt = Runtime::with_text(
        rows,
        rows_view,
        (760.0, 480.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_into_view("b80"));
    rt.frame(1.0 / 60.0);
    // Place row 80 near the bottom of the 480 pt viewport so shrinking height to 80 pt drops it
    // below the viewport (and outside overscan) without changing width.
    let (vp, caret) = caret_and_vp(&rt, "viewport", "b80");
    let cur = scroll_state(&rt, "viewport").offset;
    let max = scroll_state(&rt, "viewport").max;
    let want = (cur + f64::from(caret[1] - vp[1]) - 420.0).clamp(0.0, max);
    rt.update(move |_, tx| tx.scroll_to_instant("viewport", 0.0, want as f32));
    rt.frame(1.0 / 60.0);
    assert_caret_visible_y(&rt, "viewport", "b80", "virtual row near bottom");

    let before_y = scroll_state(&rt, "viewport").offset;
    rt.set_viewport((760.0, 80.0), 1.0);
    rt.frame(1.0 / 60.0);
    let after_y = scroll_state(&rt, "viewport").offset;
    assert!(
        (after_y - before_y).abs() < 1e-6,
        "height-only resize on virtualized list must not remount or move scroll: {before_y} -> {after_y}"
    );
}

#[test]
fn disjoint_nested_scrollers_clip_caret_out_and_never_hijack_scroll() {
    fn nested_view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        // Outer viewport is y=[0, 200]; spacer pushes inner viewport to y=[200, 400], so the
        // accumulated clip intersection of outer and inner is empty (`[200, 200]`).
        let inner = col()
            .key("inner")
            .w_full()
            .h(200.0)
            .scroll(ScrollSpec::default())
            .child(
                text_input(s, body_style())
                    .key("field")
                    .w_full()
                    .wrap()
                    .on_edit(|s: &mut TextEdit| s),
            );
        col().w_full().h_full().child(
            col()
                .key("outer")
                .w_full()
                .h(200.0)
                .scroll(ScrollSpec::default())
                .child(el().w_full().h(200.0))
                .child(inner),
        )
    }

    let text = make_prose(80);
    let pos = byte_at_paragraph(&text, 40);
    let mut edit = TextEdit::new(text);
    edit.focused = true;
    edit.anchor = pos;
    edit.focus = pos;

    let mut rt = Runtime::with_text(
        edit,
        nested_view,
        (760.0, 400.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    rt.frame(0.0);
    // Position the 20 pt caret to straddle y=[190, 210]: it overlaps `outer` ([0, 200]) by 10 pt
    // AND overlaps `inner` ([200, 400]) by 10 pt, yet the intersection of outer & inner is empty.
    let (inner_vp, caret) = caret_and_vp(&rt, "inner", "field");
    let cur = scroll_state(&rt, "inner").offset;
    let max = scroll_state(&rt, "inner").max;
    let want = (cur + f64::from(caret[1] - inner_vp[1]) + 10.0).clamp(0.0, max);
    rt.update(move |_, tx| tx.scroll_to_instant("inner", 0.0, want as f32));
    rt.frame(1.0 / 60.0);

    let outer_before = scroll_state(&rt, "outer").offset;
    let inner_before = scroll_state(&rt, "inner").offset;
    assert_eq!(outer_before, 0.0);
    assert!(inner_before > 10.0);

    rt.set_viewport((360.0, 400.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert!(
        (scroll_state(&rt, "outer").offset - outer_before).abs() < 1e-6,
        "disjoint nested scrollers must not hijack outer scroll"
    );
    assert!(
        (scroll_state(&rt, "inner").offset - inner_before).abs() < 1e-6,
        "disjoint nested scrollers must not hijack inner scroll"
    );
}
