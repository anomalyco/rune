//! Headless Runtime tests for `El::trailing_on_last_line`: frame-1 fit on last line, overflow
//! onto a new trailing-aligned line, wrapped multi-line paragraphs, shrink-to-fit bubbles, RTL
//! last lines, taller trailing children, Relayout resize fast path, memo reuse, PaintKeep, hit
//! testing (including inside selectable text and scrollers), AccessKit + web mirror, zero double
//! text shaping, composition with `El::inline`, and no-op edge cases.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use super::*;
use crate::color::Color;
use crate::el::{col, el, rich, row, text, text_input};
use crate::{
    Direction, Env, InlineAlign, InlineBox, ScrollSpec, Span, TextEdit, TextStyle, memo,
};

const CHIP_BG: Color = Color { r: 0.16, g: 0.42, b: 0.85, a: 1.0 };

fn body_style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn meta_style() -> TextStyle {
    TextStyle::new(11.0, 400.0).lh(14.0)
}

fn find_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<[f32; 4]> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            return;
        }
    }
}

#[test]
fn fits_on_short_last_line_with_exact_frame1_height_and_single_shaping() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let ts = text("12:34").key("ts").font(meta_style());
        col()
            .w(280.0)
            .padding(12.0)
            .child(
                text("See you at noon!")
                    .key("plain")
                    .w(240.0)
                    .font(body_style())
                    .wrap(),
            )
            .child(
                text("See you at noon!")
                    .key("msg")
                    .w(240.0)
                    .font(body_style())
                    .wrap()
                    .trailing_on_last_line(8.0, ts),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let plain_r = find_rect(&rt, "plain").expect("plain rect");
    let msg_r = find_rect(&rt, "msg").expect("msg rect");
    let ts_r = find_rect(&rt, "ts").expect("ts rect");

    // Exact height on frame 1: matches plain text with zero height jump.
    assert!(
        (msg_r[3] - plain_r[3]).abs() < 0.5,
        "short last line must not grow container height on frame 1: msg={msg_r:?} plain={plain_r:?}",
    );
    // Placed at trailing edge of the last line, inside vertical line bounds.
    assert!(
        ((ts_r[0] + ts_r[2]) - (msg_r[0] + msg_r[2])).abs() < 0.5,
        "timestamp aligned to trailing edge: ts={ts_r:?} msg={msg_r:?}",
    );
    assert!(
        ts_r[1] >= msg_r[1] - 0.5 && ts_r[1] + ts_r[3] <= msg_r[1] + msg_r[3] + 0.5,
        "timestamp sits inside last line vertically: ts={ts_r:?} msg={msg_r:?}",
    );
    // Zero double shaping: 1 shape for "See you at noon!" (shared by plain & msg) + 1 for "12:34".
    assert_eq!(
        rt.stats.shaped, 2,
        "paragraph + timestamp must shape once each (no second shaping): shaped={}",
        rt.stats.shaped,
    );

    // Zero idle wakes at rest and no height jump on subsequent frames.
    settle(&mut rt);
    assert_eq!(find_rect(&rt, "msg").unwrap(), msg_r, "frame 1 height stays stable");
    assert!(!rt.frame(1.0 / 60.0), "idle window must not request another frame");
    assert!(rt.wake_deadline().is_none(), "idle window must not schedule a wake");
}

#[test]
fn overflows_to_new_trailing_line_on_frame1_when_last_line_too_long() {
    struct State {
        body: &'static str,
        width: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let ts = text("12:34").key("ts").font(meta_style());
        col()
            .w(s.width + 32.0)
            .padding(12.0)
            .child(text(s.body).key("plain").w(s.width).font(body_style()).wrap())
            .child(
                text(s.body)
                    .key("msg")
                    .w(s.width)
                    .font(body_style())
                    .wrap()
                    .trailing_on_last_line(8.0, ts),
            )
    }

    let body = "This message fills the entire line right up to the edge";
    let body_w = crate::text::measure(body, &[], body_style(), None).0;
    let ts_w = crate::text::measure("12:34", &[], meta_style(), None).0;
    // Choose a width that fits the single line of body text, but NOT body + gap + ts.
    let width = body_w + ts_w * 0.4;

    let mut rt = Runtime::new(State { body, width }, view, (width + 64.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let plain_r = find_rect(&rt, "plain").expect("plain rect");
    let msg_r = find_rect(&rt, "msg").expect("msg rect");
    let ts_r = find_rect(&rt, "ts").expect("ts rect");

    // Frame-1 height includes the extra row for the timestamp.
    assert!(
        (msg_r[3] - (plain_r[3] + ts_r[3])).abs() < 0.5,
        "overflowing trailing child adds its height on frame 1: msg={msg_r:?} plain={plain_r:?} ts={ts_r:?}",
    );
    // Placed right below the text, aligned to the trailing edge.
    assert!(
        (ts_r[1] - (msg_r[1] + plain_r[3])).abs() < 0.5,
        "timestamp starts right below the text: ts={ts_r:?} msg={msg_r:?} plain_h={}",
        plain_r[3],
    );
    assert!(
        ((ts_r[0] + ts_r[2]) - (msg_r[0] + msg_r[2])).abs() < 0.5,
        "overflowing timestamp stays aligned to trailing edge: ts={ts_r:?} msg={msg_r:?}",
    );
}

#[test]
fn multiline_wrap_and_relayout_resize_move_trailing_child_without_rebuild() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct State {
        builds: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.builds.set(s.builds.get() + 1);
        let ts = row()
            .key("ts")
            .fill(CHIP_BG)
            .px(4.0)
            .child(text("12:34").key("ts-label").font(meta_style()));
        col().w_full().padding(12.0).child(
            text("One two three four five six seven eight nine ok")
                .key("msg")
                .w_full()
                .font(body_style())
                .wrap()
                .trailing_on_last_line(8.0, ts),
        )
    }

    let builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(State { builds: builds.clone() }, view, (210.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let msg_r0 = find_rect(&rt, "msg").unwrap();
    let ts_r0 = find_rect(&rt, "ts").unwrap();
    let label_r0 = find_rect(&rt, "ts-label").unwrap();
    assert!(msg_r0[3] >= 39.0, "multi-line wrapped paragraph: {msg_r0:?}");
    assert!(
        ts_r0[1] >= msg_r0[1] + 19.0 && ts_r0[1] + ts_r0[3] <= msg_r0[1] + msg_r0[3] + 0.5,
        "trailing child sits on the last wrapped line: ts={ts_r0:?} msg={msg_r0:?}",
    );
    assert!(
        label_r0[0] >= ts_r0[0] - 0.5 && label_r0[0] + label_r0[2] <= ts_r0[0] + ts_r0[2] + 0.5,
        "nested text inside trailing child placed inside it: label={label_r0:?} ts={ts_r0:?}",
    );

    let builds_after_mount = builds.get();

    // Narrow the viewport via Relayout fast path (no view rebuild).
    rt.set_viewport((90.0, 300.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(builds.get(), builds_after_mount, "resize uses Relayout fast path");
    assert_eq!(rt.stats.shaped, 0, "resize re-breaks cached text with 0 reshapes");
    let msg_narrow = find_rect(&rt, "msg").unwrap();
    let ts_narrow = find_rect(&rt, "ts").unwrap();
    assert!(
        ((ts_narrow[0] + ts_narrow[2]) - (msg_narrow[0] + msg_narrow[2])).abs() < 0.5,
        "relayout keeps trailing alignment: ts={ts_narrow:?} msg={msg_narrow:?}",
    );
    assert!(
        ts_narrow[1] + ts_narrow[3] <= msg_narrow[1] + msg_narrow[3] + 0.5,
        "relayout keeps trailing child inside container height: ts={ts_narrow:?} msg={msg_narrow:?}",
    );
}

#[test]
fn rtl_last_line_places_trailing_child_on_its_own_line_below() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .w(320.0)
            .padding(12.0)
            .gap(12.0)
            .child(
                text("مرحبا بكم")
                    .key("rtl-para")
                    .w(240.0)
                    .font(body_style())
                    .wrap()
                    .trailing_on_last_line(8.0, text("12:34").key("rtl-ts").font(meta_style())),
            )
            .child(text("مرحبا بكم").key("rtl-plain").w(240.0).font(body_style()).wrap())
            .child(
                text("Hello\nمرحبا")
                    .key("mixed-para")
                    .w(240.0)
                    .font(body_style())
                    .wrap()
                    .trailing_on_last_line(8.0, text("12:34").key("mixed-ts").font(meta_style())),
            )
            .child(text("Hello\nمرحبا").key("mixed-plain").w(240.0).font(body_style()).wrap())
            .child(
                text("שלום")
                    .key("dir-rtl")
                    .dir(Direction::Rtl)
                    .w(240.0)
                    .font(body_style())
                    .wrap()
                    .trailing_on_last_line(8.0, text("12:34").key("dir-rtl-ts").font(meta_style())),
            )
    }

    let mut rt = Runtime::new((), view, (360.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let rtl_r = find_rect(&rt, "rtl-para").unwrap();
    let rtl_plain = find_rect(&rt, "rtl-plain").unwrap();
    let rtl_ts = find_rect(&rt, "rtl-ts").unwrap();
    assert!(
        (rtl_r[3] - (rtl_plain[3] + rtl_ts[3])).abs() < 0.5,
        "RTL paragraph puts trailing child on its own line: rtl={rtl_r:?} plain={rtl_plain:?} ts={rtl_ts:?}",
    );
    assert!(
        (rtl_ts[1] - (rtl_r[1] + rtl_plain[3])).abs() < 0.5,
        "RTL trailing child starts below the text: ts={rtl_ts:?} rtl={rtl_r:?}",
    );
    assert!(
        ((rtl_ts[0] + rtl_ts[2]) - (rtl_r[0] + rtl_r[2])).abs() < 0.5,
        "RTL text in LTR container aligns trailing child to container trailing (right) edge",
    );

    let mixed_r = find_rect(&rt, "mixed-para").unwrap();
    let mixed_plain = find_rect(&rt, "mixed-plain").unwrap();
    let mixed_ts = find_rect(&rt, "mixed-ts").unwrap();
    assert!(
        (mixed_r[3] - (mixed_plain[3] + mixed_ts[3])).abs() < 0.5,
        "LTR-then-RTL last line puts trailing child on its own line: mixed={mixed_r:?} plain={mixed_plain:?} ts={mixed_ts:?}",
    );

    let dir_r = find_rect(&rt, "dir-rtl").unwrap();
    let dir_ts = find_rect(&rt, "dir-rtl-ts").unwrap();
    assert!(
        (dir_ts[0] - dir_r[0]).abs() < 0.5,
        "Direction::Rtl element aligns trailing child to its trailing (left) edge: ts={dir_ts:?} box={dir_r:?}",
    );
    assert!(dir_ts[1] >= dir_r[1] + 18.0, "Direction::Rtl trailing child sits below the text");
}

#[test]
fn shrink_to_fit_bubble_and_taller_trailing_child() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .w(320.0)
            .items_start()
            .padding(12.0)
            .gap(12.0)
            .child(
                el().key("bubble")
                    .max_w(260.0)
                    .px(10.0)
                    .py(6.0)
                    .child(
                        text("Hi!")
                            .key("bubble-text")
                            .font(body_style())
                            .wrap()
                            .trailing_on_last_line(8.0, text("12:34").key("bubble-ts").font(meta_style())),
                    ),
            )
            .child(
                text("Short")
                    .key("tall-msg")
                    .w(240.0)
                    .font(body_style())
                    .wrap()
                    .trailing_on_last_line(8.0, el().key("tall-pill").size(44.0, 28.0).fill(CHIP_BG)),
            )
    }

    let mut rt = Runtime::new((), view, (360.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let bubble_text = find_rect(&rt, "bubble-text").unwrap();
    let bubble_ts = find_rect(&rt, "bubble-ts").unwrap();
    let hi_w = crate::text::measure("Hi!", &[], body_style(), None).0;
    assert!(
        bubble_text[3] <= 21.0,
        "shrink-to-fit bubble stays single-line when 'Hi!' + gap + '12:34' fits max_w: {bubble_text:?}",
    );
    assert!(
        bubble_text[2] >= hi_w + 8.0 + bubble_ts[2] - 1.0 && bubble_text[2] < 200.0,
        "shrink-to-fit bubble hugs text + gap + timestamp: text={bubble_text:?} ts={bubble_ts:?} hi_w={hi_w}",
    );
    assert!(
        bubble_ts[0] >= bubble_text[0] + hi_w + 7.0,
        "timestamp sits after text + gap without overlap: text={bubble_text:?} ts={bubble_ts:?}",
    );

    let tall_msg = find_rect(&rt, "tall-msg").unwrap();
    let tall_pill = find_rect(&rt, "tall-pill").unwrap();
    assert!(
        (tall_msg[3] - 28.0).abs() < 0.5,
        "taller trailing child grows last-line height to 28pt on frame 1: {tall_msg:?}",
    );
    assert!(
        (tall_pill[1] - tall_msg[1]).abs() < 0.5,
        "taller trailing child aligns to last-line top without overflowing: pill={tall_pill:?} msg={tall_msg:?}",
    );
}

#[test]
fn hit_testing_hover_press_in_selectable_and_scrolled_text_and_a11y() {
    #[derive(Default)]
    struct State {
        hovered: bool,
        presses: usize,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let ts_btn = row()
            .key("ts-btn")
            .fill(CHIP_BG)
            .px(4.0)
            .role("button")
            .label("Sent at 12:34")
            .focusable(true)
            .on_hover_change(|s: &mut State, inside, _| s.hovered = inside)
            .on_press(|s: &mut State| s.presses += 1)
            .child(text("12:34").font(meta_style()));
        col()
            .key("scroller")
            .w(280.0)
            .h(120.0)
            .scroll(ScrollSpec::default())
            .child(el().h(60.0).w_full())
            .child(
                text("Selectable message")
                    .key("msg")
                    .w(240.0)
                    .font(body_style())
                    .wrap()
                    .selectable(true)
                    .trailing_on_last_line(8.0, ts_btn),
            )
            .child(el().h(200.0).w_full())
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let btn_r = find_rect(&rt, "ts-btn").expect("ts-btn rect");
    let (cx, cy) = (btn_r[0] + btn_r[2] * 0.5, btn_r[1] + btn_r[3] * 0.5);

    // Hover and click hit the trailing button even over selectable text.
    rt.pointer_move(cx, cy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.hovered, "hover hits trailing element");
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.presses, 1, "click hits trailing element on selectable text");

    // Scroll down and click at the scrolled coordinates.
    rt.wheel(140.0, 60.0, -40.0);
    settle(&mut rt);
    let scrolled_r = find_rect(&rt, "ts-btn").unwrap();
    assert!(scrolled_r[1] < btn_r[1] - 10.0, "trailing element scrolls with paragraph: {scrolled_r:?} vs {btn_r:?}");
    let (sx, sy) = (scrolled_r[0] + scrolled_r[2] * 0.5, scrolled_r[1] + scrolled_r[3] * 0.5);
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.presses, 2, "click hits trailing element after scroll");

    // AccessKit (content-space inside scroll container) and web mirror expose the trailing child with matching bounds.
    let tree = rt.accessibility_tree();
    let ak_bounds = tree
        .nodes
        .iter()
        .find(|(_, n)| n.label() == Some("Sent at 12:34"))
        .expect("trailing button in AccessKit")
        .1
        .bounds()
        .expect("trailing button bounds in AccessKit");
    assert!(
        (ak_bounds.x0 as f32 - btn_r[0]).abs() <= 1.0
            && (ak_bounds.y0 as f32 - btn_r[1]).abs() <= 1.0
            && ((ak_bounds.x1 - ak_bounds.x0) as f32 - btn_r[2]).abs() <= 1.0,
        "AccessKit bounds match element rect: ak={ak_bounds:?} rect={btn_r:?}",
    );
    let web_items = rt.core().web_a11y_items();
    assert!(
        web_items.iter().any(|it| it.text == "Sent at 12:34" && (it.rect[0] - scrolled_r[0]).abs() <= 1.0),
        "web a11y mirror includes trailing element with matching bounds",
    );
}

#[test]
fn memo_reuse_replace_inline_composition_and_noop_guards() {
    // 1. No-op on text_input and non-text elements.
    let edit = TextEdit::new("hello");
    let field = text_input(&edit, body_style()).trailing_on_last_line(8.0, text("12:34"));
    assert!(field.children.is_empty());
    assert!(field.text.as_ref().unwrap().cold.trailing_last_line.is_none());

    let plain_box = el().trailing_on_last_line(8.0, text("12:34"));
    assert!(plain_box.children.is_empty());

    // 2. Calling trailing_on_last_line twice replaces the trailing child without duplicating children.
    let replaced = text("Hello")
        .trailing_on_last_line(4.0, text("12:00").key("old"))
        .trailing_on_last_line(10.0, text("12:34").key("new"));
    assert_eq!(replaced.children.len(), 1);
    assert_eq!(replaced.children[0].key.as_deref(), Some("new"));
    assert_eq!(replaced.text.as_ref().unwrap().cold.trailing_last_line.unwrap().gap, 10.0);

    // 3. Composition with El::inline and memo reuse.
    struct State {
        version: u64,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let ver = s.version;
        col().w(300.0).padding(12.0).child(memo("trailing-memo", ver, move || {
            let slot = InlineBox::new(40.0, 16.0).align(InlineAlign::TextCenter);
            let badge = el().key("inline-badge").fill(CHIP_BG);
            let ts = text(format!("12:{ver:02}")).key("memo-ts").font(meta_style());
            rich("See  here", vec![Span::new(0, 3).bold()])
                .w(260.0)
                .font(body_style())
                .wrap()
                .inline(4, slot, badge)
                .trailing_on_last_line(8.0, ts)
        }))
    }

    let mut rt = Runtime::new(State { version: 34 }, view, (320.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let badge_r = find_rect(&rt, "inline-badge").unwrap();
    let ts_r = find_rect(&rt, "memo-ts").unwrap();
    let msg_r = find_rect(&rt, "trailing-memo").unwrap();
    assert!((badge_r[2] - 40.0).abs() < 0.5 && badge_r[0] > msg_r[0] + 10.0);
    assert!(((ts_r[0] + ts_r[2]) - (msg_r[0] + msg_r[2])).abs() < 0.5);
    assert!(ts_r[0] > badge_r[0] + badge_r[2], "trailing child sits to the right of inline box");

    // Reusing memo keeps exact placement; bumping memo key updates trailing child cleanly.
    rt.commit.dirty = true;
    rt.frame(1.0 / 60.0);
    assert_eq!(find_rect(&rt, "memo-ts").unwrap(), ts_r);

    rt.state.version = 55;
    rt.commit.dirty = true;
    rt.frame(1.0 / 60.0);
    let ts_node = rt.core().tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("memo-ts")).unwrap();
    assert_eq!(ts_node.text_spec().unwrap().content, "12:55");
}

#[test]
fn trailing_layout_uses_last_paragraph_metrics_for_paragraph_flow() {
    use crate::el::Flow;
    use crate::runtime::commit::inline::trailing_layout;
    use crate::text::{Alignment, TextDir, TextInput, TextLayout, TextSystem};

    let mut ts = TextSystem::default();
    let style = body_style();
    let make_para = |ts: &mut TextSystem, content: &str, max_w: Option<f32>, dir: TextDir| {
        let spec = text(content).font(style).wrap().text.take().unwrap();
        let input = TextInput { by_paragraph: true, dir, ..TextInput::plain(content, &[], style) };
        let laid = ts.layout_text(&input, false, 1.0, max_w, Alignment::Start, None);
        assert!(matches!(laid, TextLayout::Paragraphs(_)), "expected ParagraphLayout for {content:?}");
        (spec, laid)
    };

    // Short last paragraph fits on the last paragraph's line (not y=0, not width=0).
    let short_text = "First paragraph line\nSecond paragraph line\nHi";
    let (spec, laid) = make_para(&mut ts, short_text, Some(240.0), TextDir::Fixed(Flow::Ltr));
    let tp = trailing_layout(laid.view(), &spec, Flow::Ltr, Some(short_text), 8.0, 32.0, 14.0, Some(240.0), 1.0);
    assert!(tp.on_last_line, "short last paragraph should fit: {tp:?}");
    assert!(tp.y >= 30.0, "trailing child should sit on paragraph 3, not line 0: {tp:?}");
    assert!(tp.min_width > 40.0, "min_width must include last paragraph width: {tp:?}");
    assert!((tp.x - 208.0).abs() < 0.5, "trailing child aligns to container right edge: {tp:?}");

    // Long last paragraph drops below when container is narrower than last line + gap + child.
    let long_text = "First\nThis closing line is wide enough to overflow";
    let (spec_l, laid_l) = make_para(&mut ts, long_text, Some(400.0), TextDir::Fixed(Flow::Ltr));
    let fit_tight = trailing_layout(laid_l.view(), &spec_l, Flow::Ltr, Some(long_text), 8.0, 60.0, 14.0, None, 1.0);
    let tight_w = fit_tight.min_width - 10.0;
    let tp_over = trailing_layout(laid_l.view(), &spec_l, Flow::Ltr, Some(long_text), 8.0, 60.0, 14.0, Some(tight_w), 1.0);
    assert!(!tp_over.on_last_line, "overflowing last paragraph should drop below: {tp_over:?}");
    assert!(tp_over.total_height > fit_tight.total_height + 10.0);

    // Mixed LTR-then-RTL paragraphs inspect the last paragraph's direction (not the first).
    let mixed = "Hello\nمرحبا";
    let (spec_m, laid_m) = make_para(&mut ts, mixed, Some(240.0), TextDir::Plaintext(None));
    let tp_m = trailing_layout(laid_m.view(), &spec_m, Flow::Ltr, Some(mixed), 8.0, 32.0, 14.0, Some(240.0), 1.0);
    assert!(!tp_m.on_last_line, "RTL last paragraph must drop below: {tp_m:?}");

    // Trailing blank paragraph sits below the preceding line and fits cleanly.
    let blank = "Hello\n";
    let (spec_b, laid_b) = make_para(&mut ts, blank, Some(240.0), TextDir::Fixed(Flow::Ltr));
    let tp_b = trailing_layout(laid_b.view(), &spec_b, Flow::Ltr, Some(blank), 8.0, 32.0, 14.0, Some(240.0), 1.0);
    assert!(tp_b.on_last_line, "trailing blank paragraph should fit: {tp_b:?}");
    assert!(tp_b.y >= 15.0, "trailing blank paragraph sits below line 0: {tp_b:?}");
}

#[test]
fn by_line_trailing_on_last_line_end_to_end_and_waiting_paragraph() {
    use std::time::Duration;

    use crate::el::Flow;
    use crate::runtime::commit::inline::trailing_layout;
    use crate::text::{Alignment, TextDir, TextFlow, TextInput, TextLayout, TextSystem};

    const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");
    let mono = TextStyle::new(13.0, 400.0).lh(20.0).mono();
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));

    struct App {
        long_doc: String,
        mono: TextStyle,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .w(300.0)
            .padding(12.0)
            .child(
                text("First paragraph line\nSecond paragraph line\nHi")
                    .key("fit-plain")
                    .w(240.0)
                    .font(body_style())
                    .wrap()
                    .by_line(),
            )
            .child(
                text("First paragraph line\nSecond paragraph line\nHi")
                    .key("fit")
                    .w(240.0)
                    .font(body_style())
                    .wrap()
                    .by_line()
                    .trailing_on_last_line(8.0, el().key("fit-ts").size(32.0, 14.0)),
            )
            .child(text("First\nHi").key("over-plain").w(240.0).font(body_style()).wrap().by_line())
            .child(
                text("First\nHi")
                    .key("over")
                    .w(240.0)
                    .font(body_style())
                    .wrap()
                    .by_line()
                    .trailing_on_last_line(8.0, el().key("over-ts").size(224.0, 14.0)),
            )
            .child(
                text("Hello\nمرحبا")
                    .key("rtl")
                    .w(240.0)
                    .font(body_style())
                    .wrap()
                    .by_line()
                    .trailing_on_last_line(8.0, el().key("rtl-ts").size(32.0, 14.0))
                    .dir_by_paragraph(),
            )
            .child(text(&s.long_doc).key("wait-plain").w(240.0).font(s.mono).wrap().by_line())
            .child(
                text(&s.long_doc)
                    .key("wait")
                    .w(240.0)
                    .font(s.mono)
                    .wrap()
                    .by_line()
                    .trailing_on_last_line(8.0, el().key("wait-ts").size(32.0, 14.0)),
            )
    }

    let long_doc: String = (0..120)
        .map(|i| if i == 119 { "Hi".to_owned() } else { format!("let line_{i:03} = {i};") })
        .collect::<Vec<_>>()
        .join("\n");
    let mut rt = Runtime::with_text(
        App { long_doc, mono },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
        TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono")),
    );
    rt.frame(0.0);

    let layout_of = |key: &str| {
        rt.core()
            .tree
            .walk_nodes()
            .map(|(_, n)| n)
            .find(|n| n.key.as_deref() == Some(key))
            .and_then(|n| n.text_layout().cloned())
    };
    let target_of = |key: &str| {
        let i = rt.core().tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing node {key:?}"));
        let t = rt.core().node_target(i);
        [t[0], t[1], t[2] - t[0], t[3] - t[1]]
    };

    assert!(matches!(layout_of("fit"), Some(TextLayout::Paragraphs(_))));
    assert!(matches!(layout_of("over"), Some(TextLayout::Paragraphs(_))));
    assert!(matches!(layout_of("rtl"), Some(TextLayout::Paragraphs(_))));

    let fit_plain = find_rect(&rt, "fit-plain").unwrap();
    let fit = find_rect(&rt, "fit").unwrap();
    let fit_ts = find_rect(&rt, "fit-ts").unwrap();
    assert!((fit[3] - fit_plain[3]).abs() < 0.5, "fit={fit:?} plain={fit_plain:?}");
    assert!(((fit_ts[0] + fit_ts[2]) - (fit[0] + fit[2])).abs() < 0.5, "fit_ts={fit_ts:?}");
    assert!(
        fit_ts[1] >= fit[1] + 35.0 && fit_ts[1] + fit_ts[3] <= fit[1] + fit[3] + 0.5,
        "fit_ts must sit on paragraph 3: fit_ts={fit_ts:?} fit={fit:?}",
    );

    let over_plain = find_rect(&rt, "over-plain").unwrap();
    let over = find_rect(&rt, "over").unwrap();
    let over_ts = find_rect(&rt, "over-ts").unwrap();
    assert!((over[3] - (over_plain[3] + 14.0)).abs() < 0.5, "over={over:?} plain={over_plain:?}");
    assert!(over_ts[1] >= over[1] + over_plain[3] - 0.5, "over_ts={over_ts:?}");

    let rtl = find_rect(&rt, "rtl").unwrap();
    let rtl_ts = find_rect(&rt, "rtl-ts").unwrap();
    assert!(
        rtl[3] >= over_plain[3] + 13.5
            && (rtl_ts[1] + rtl_ts[3] - (rtl[1] + rtl[3])).abs() < 0.5
            && rtl_ts[1] >= rtl[1] + over_plain[3] - 0.5,
        "RTL last paragraph must drop below: rtl={rtl:?} rtl_ts={rtl_ts:?}",
    );

    // Waiting `by_line` layout (deferred interior lines + eager final "Hi"): exact frame-1 layout.
    let TextLayout::Paragraphs(wait_pl) = layout_of("wait").unwrap() else {
        panic!("expected ParagraphLayout for wait");
    };
    assert!(wait_pl.waiting(), "120-line mono by_line layout should start waiting");
    let wait_plain = target_of("wait-plain");
    let wait = target_of("wait");
    let wait_ts = target_of("wait-ts");
    assert!((wait[3] - wait_plain[3]).abs() < 0.5, "wait={wait:?} plain={wait_plain:?}");
    assert!(
        wait_ts[1] >= wait[1] + wait[3] - 21.0 && wait_ts[1] + wait_ts[3] <= wait[1] + wait[3] + 0.5,
        "wait_ts must sit on final paragraph: wait_ts={wait_ts:?} wait={wait:?}",
    );

    // Unshaped (evicted/waiting) last paragraph falls back to dropping below until filled.
    let doc: String = (0..12)
        .map(|i| if i == 11 { "Hi".to_owned() } else { format!("line {i:02}") })
        .collect::<Vec<_>>()
        .join("\n");
    let mut ts = TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let spec = text(&doc).font(mono).wrap().text.take().unwrap();
    let input = TextInput { by_paragraph: true, dir: TextDir::Fixed(Flow::Ltr), ..TextInput::plain(&doc, &[], mono) };
    let TextLayout::Paragraphs(mut pl) =
        ts.layout_text(&input, true, 1.0, Some(320.0), Alignment::Start, None)
    else {
        panic!("expected ParagraphLayout");
    };
    assert!(ts.evict_offscreen_paragraphs_in_place(&mut pl, &doc, (0.0, 20.0), &[], Duration::MAX));
    assert!(!pl.piece_of(pl.paragraphs.len() - 1).shaped, "last paragraph should be waiting");
    let tp_wait = trailing_layout(
        TextFlow::Paragraphs(&pl),
        &spec,
        Flow::Ltr,
        Some(doc.as_str()),
        8.0,
        32.0,
        14.0,
        Some(320.0),
        1.0,
    );
    assert!(!tp_wait.on_last_line, "unshaped last paragraph must drop below: {tp_wait:?}");
    assert!((tp_wait.total_height - (tp_wait.y + 14.0)).abs() < 0.5, "tp_wait={tp_wait:?}");
    assert!(
        ts.fill_paragraphs_in_place(&mut pl, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
            .is_some()
    );
    assert!(pl.piece_of(pl.paragraphs.len() - 1).shaped);
    let tp_ready = trailing_layout(
        TextFlow::Paragraphs(&pl),
        &spec,
        Flow::Ltr,
        Some(doc.as_str()),
        8.0,
        32.0,
        14.0,
        Some(320.0),
        1.0,
    );
    assert!(tp_ready.on_last_line, "filled last paragraph should fit: {tp_ready:?}");
    assert!(tp_ready.total_height < tp_wait.total_height - 10.0);
}

#[test]
fn max_lines_elided_text_contains_trailing_child() {
    fn view(max_lines: &Option<usize>, _: &mut Cx<Option<usize>>) -> El {
        let mut title = text("Keep the old one or move to the new one from January on")
            .key("title")
            .font(TextStyle::new(13.0, 400.0).lh(18.0))
            .w_full()
            .wrap();
        if let Some(lines) = *max_lines {
            title = title.max_lines(lines);
        }
        col().child(title.trailing_on_last_line(8.0, el().key("child").size(20.0, 10.0)))
    }

    for max_lines in [None, Some(2)] {
        let mut overflowing = Vec::new();
        for width in 90..=200 {
            let mut rt = Runtime::new(max_lines, view, (width as f32, 300.0), Env::new(true, 1.0));
            rt.frame(0.0);
            let title = find_rect(&rt, "title").expect("title rect");
            let child = find_rect(&rt, "child").expect("child rect");
            if child[1] + child[3] > title[1] + title[3] + 0.5 {
                overflowing.push(width);
            }
        }
        assert!(overflowing.is_empty(), "max_lines={max_lines:?} overflowed at widths {overflowing:?}");
    }
}
