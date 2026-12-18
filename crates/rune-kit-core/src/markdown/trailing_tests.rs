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

#[test]
fn windowed_markdown_attaches_trailing_and_copy_html_toggle() {
    use std::fmt::Write as _;
    use std::num::NonZeroU8;

    let mut big = String::new();
    for i in 0..40 {
        writeln!(big, "Paragraph number {i}.").ok();
        big.push('\n');
    }
    struct WinState {
        style: MarkdownStyle,
        src: String,
    }
    fn win_view(s: &WinState, _: &mut Cx<WinState>) -> El {
        col().w(360.0).h(400.0).child(
            Markdown::new(s.src.clone())
                .windowed(true)
                .mono_tab_columns(NonZeroU8::new(2).expect("non-zero"))
                .trailing_on_last_line(8.0, text("12:34").key("win-ts").font(meta_style()))
                .render(&s.style)
                .key("win-md"),
        )
    }
    let mut rt = Runtime::new(
        WinState { style: MarkdownStyle::neutral(true), src: big },
        win_view,
        (380.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("vblocks")),
        "windowed markdown should mount vblocks",
    );
    let ts_rect = find_rect(&rt, "win-ts").expect("windowed trailing element mounted");
    let md_rect = find_rect(&rt, "win-md").expect("windowed markdown rect");
    assert!(ts_rect[0] >= md_rect[0] && ts_rect[2] > 0.0, "ts={ts_rect:?} md={md_rect:?}");

    struct CopyState {
        style: MarkdownStyle,
        source: bool,
        html: bool,
    }
    fn copy_view(s: &CopyState, _: &mut Cx<CopyState>) -> El {
        col().w(300.0).h(120.0).child(
            Markdown::new("Hello **world**")
                .selectable(true)
                .copy_source(s.source)
                .copy_html(s.html)
                .render(&s.style)
                .key("doc"),
        )
    }
    let run_copy = |source: bool, html: bool, partial: bool| {
        let mut r = Runtime::new(
            CopyState { style: MarkdownStyle::neutral(true), source, html },
            copy_view,
            (320.0, 140.0),
            Env::new(true, 1.0),
        );
        let clipboard = rune::clipboard::memory();
        r.use_clipboard(&clipboard);
        r.frame(0.0);
        if partial {
            let path = r
                .elements()
                .into_iter()
                .find(|e| e.path.ends_with("/b0"))
                .expect("b0 paragraph")
                .path;
            r.update(|_, tx| tx.select_text(path, 6..11));
        } else {
            r.update(|_, tx| tx.select_all_text("doc"));
        }
        r.frame(1.0 / 60.0);
        r.key(rune::KeyEvent { key: rune::Key::Command('c'), mods: rune::Mods::CMD });
        r.frame(1.0 / 60.0);
        let plain = clipboard.text().expect("clipboard text").to_string();
        let html_out = clipboard.content().and_then(|c| c.html().map(str::to_owned));
        (plain, html_out)
    };
    let (plain_off, html_off) = run_copy(false, false, false);
    assert_eq!(plain_off, "Hello world");
    assert_eq!(html_off, None);
    let (plain_on, html_on) = run_copy(false, true, false);
    assert_eq!(plain_on, "Hello world");
    assert!(html_on.is_some_and(|h| h.contains("<strong>world</strong>")));
    let (src_off, src_html_off) = run_copy(true, false, false);
    assert_eq!(src_off, "Hello **world**");
    assert_eq!(src_html_off, None);
    // Partial selection inside one block declines source_copy; copy_html(false) must still stay plain-text-only.
    let (part_off, part_html_off) = run_copy(true, false, true);
    assert_eq!(part_off, "world");
    assert_eq!(part_html_off, None);
    let (part_on, part_html_on) = run_copy(true, true, true);
    assert_eq!(part_on, "world");
    assert!(part_html_on.is_some_and(|h| h.contains("<strong>world</strong>")));
}
