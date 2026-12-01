//! Headless Runtime tests for `Markdown::trailing_on_last_line`: attaching to the last
//! paragraph (fit on last line, overflow to new line, RTL last paragraph), fallback trailing row
//! for non-paragraph trailing blocks (code block, table, list, quote, empty document), and
//! pointer hit testing on the trailing element.

use rune::{Cx, Env, Runtime, TextStyle, col, row, text};

use super::*;

fn meta_style() -> TextStyle {
    TextStyle::new(11.0, 400.0).lh(14.0)
}

fn find_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<[f32; 4]> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
}

#[test]
fn markdown_last_paragraph_fits_on_last_line_on_frame1() {
    struct State {
        style: MarkdownStyle,
        src: &'static str,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let ts = text("12:34").key("ts").font(meta_style());
        col()
            .w(320.0)
            .padding(12.0)
            .gap(16.0)
            .child(Markdown::new(s.src).render(&s.style).key("plain-md"))
            .child(
                Markdown::new(s.src)
                    .trailing_on_last_line(8.0, ts)
                    .render(&s.style)
                    .key("ts-md"),
            )
    }

    let state = State {
        style: MarkdownStyle::neutral(true),
        src: "First paragraph here.\n\nShort **closing** line.",
    };
    let mut rt = Runtime::new(state, view, (360.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let plain_r = find_rect(&rt, "plain-md").expect("plain markdown rect");
    let ts_md_r = find_rect(&rt, "ts-md").expect("trailing markdown rect");
    let ts_r = find_rect(&rt, "ts").expect("timestamp rect");

    assert!(
        (ts_md_r[3] - plain_r[3]).abs() < 0.5,
        "Markdown with fitting trailing timestamp keeps exact frame-1 height: with={ts_md_r:?} plain={plain_r:?}",
    );
    assert!(
        ((ts_r[0] + ts_r[2]) - (ts_md_r[0] + ts_md_r[2])).abs() < 0.5,
        "timestamp sits at trailing edge: ts={ts_r:?} md={ts_md_r:?}",
    );
    assert!(
        ts_r[1] + ts_r[3] <= ts_md_r[1] + ts_md_r[3] + 0.5,
        "timestamp sits inside last paragraph line: ts={ts_r:?} md={ts_md_r:?}",
    );
}

#[test]
fn markdown_long_last_line_and_rtl_last_paragraph_drop_to_new_line() {
    struct State {
        style: MarkdownStyle,
        width: f32,
        long_src: &'static str,
        rtl_src: &'static str,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w(s.width)
            .gap(12.0)
            .child(Markdown::new(s.long_src).render(&s.style).key("long-plain"))
            .child(
                Markdown::new(s.long_src)
                    .trailing_on_last_line(8.0, text("12:34").key("long-ts").font(meta_style()))
                    .render(&s.style)
                    .key("long-md"),
            )
            .child(Markdown::new(s.rtl_src).render(&s.style).key("rtl-plain"))
            .child(
                Markdown::new(s.rtl_src)
                    .trailing_on_last_line(8.0, text("12:34").key("rtl-ts").font(meta_style()))
                    .render(&s.style)
                    .key("rtl-md"),
            )
    }

    let style = MarkdownStyle::neutral(true);
    let long_src = "This closing paragraph fills almost all of the narrow width right up to its edge";
    let rtl_src = "English intro.\n\nمرحبا بكم";

    // Choose a width where `long_src` ends near the right edge so the timestamp wraps below.
    let mut chosen_w = 240.0f32;
    for candidate in [180.0, 190.0, 200.0, 210.0, 220.0, 230.0, 240.0, 250.0, 260.0] {
        let mut probe = Runtime::new(
            State { style: style.clone(), width: candidate, long_src, rtl_src },
            view,
            (candidate + 40.0, 480.0),
            Env::new(true, 1.0),
        );
        probe.frame(0.0);
        let pr = find_rect(&probe, "long-plain").unwrap();
        let mr = find_rect(&probe, "long-md").unwrap();
        if mr[3] > pr[3] + 10.0 {
            chosen_w = candidate;
            break;
        }
    }

    let mut rt = Runtime::new(
        State { style, width: chosen_w, long_src, rtl_src },
        view,
        (chosen_w + 40.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let long_plain = find_rect(&rt, "long-plain").unwrap();
    let long_md = find_rect(&rt, "long-md").unwrap();
    let long_ts = find_rect(&rt, "long-ts").unwrap();
    assert!(
        (long_md[3] - (long_plain[3] + long_ts[3])).abs() < 0.5,
        "long last line in Markdown drops timestamp to new line on frame 1: md={long_md:?} plain={long_plain:?} ts={long_ts:?}",
    );
    assert!(
        ((long_ts[0] + long_ts[2]) - (long_md[0] + long_md[2])).abs() < 0.5,
        "dropped Markdown timestamp stays trailing-aligned: ts={long_ts:?} md={long_md:?}",
    );

    let rtl_plain = find_rect(&rt, "rtl-plain").unwrap();
    let rtl_md = find_rect(&rt, "rtl-md").unwrap();
    let rtl_ts = find_rect(&rt, "rtl-ts").unwrap();
    assert!(
        (rtl_md[3] - (rtl_plain[3] + rtl_ts[3])).abs() < 0.5,
        "RTL last paragraph in Markdown drops timestamp to its own line: md={rtl_md:?} plain={rtl_plain:?} ts={rtl_ts:?}",
    );
}

#[test]
fn markdown_non_paragraph_last_blocks_and_empty_place_trailing_row_below() {
    struct State {
        style: MarkdownStyle,
        src: &'static str,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w(300.0)
            .padding(12.0)
            .gap(12.0)
            .child(Markdown::new(s.src).render(&s.style).key("plain"))
            .child(
                Markdown::new(s.src)
                    .trailing_on_last_line(8.0, text("12:34").key("ts").font(meta_style()))
                    .render(&s.style)
                    .key("with-ts"),
            )
    }

    let style = MarkdownStyle::neutral(true);
    let cases = [
        ("code", "Intro\n\n```rust\nlet x = 1;\n```"),
        ("list", "- item one\n- item two"),
        ("table", "| A | B |\n| --- | --- |\n| 1 | 2 |"),
        ("quote", "> quoted line"),
        ("empty", ""),
    ];

    for (name, src) in cases {
        let mut rt = Runtime::new(
            State { style: style.clone(), src },
            view,
            (340.0, 320.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        let plain = find_rect(&rt, "plain").unwrap();
        let with_ts = find_rect(&rt, "with-ts").unwrap();
        let ts = find_rect(&rt, "ts").unwrap();
        assert!(
            with_ts[3] >= plain[3] + ts[3] - 0.5,
            "{name}: trailing row placed below block: with={with_ts:?} plain={plain:?} ts={ts:?}",
        );
        assert!(
            ((ts[0] + ts[2]) - (with_ts[0] + with_ts[2])).abs() < 0.5,
            "{name}: fallback trailing row aligned to trailing edge: ts={ts:?} md={with_ts:?}",
        );
        assert!(
            ts[1] >= with_ts[1] + plain[3] - 0.5,
            "{name}: fallback trailing row sits below last block: ts={ts:?} md={with_ts:?} plain_h={}",
            plain[3],
        );
    }
}

#[test]
fn markdown_trailing_element_receives_pointer_press() {
    struct State {
        style: MarkdownStyle,
        clicks: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let btn = row()
            .key("ts-click")
            .on_press(|s: &mut State| s.clicks += 1)
            .child(text("12:34").font(meta_style()));
        col().w(300.0).padding(12.0).child(
            Markdown::new("Hello from **Markdown**!")
                .selectable(true)
                .trailing_on_last_line(8.0, btn)
                .render(&s.style),
        )
    }

    let mut rt = Runtime::new(
        State { style: MarkdownStyle::neutral(true), clicks: 0 },
        view,
        (340.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let r = find_rect(&rt, "ts-click").expect("clickable trailing element");
    let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1, "trailing element inside selectable Markdown handles clicks");
}
