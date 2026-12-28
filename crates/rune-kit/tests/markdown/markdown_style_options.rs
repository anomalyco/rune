use rune::{Cx, El, Env, Image, ImageCache, Runtime, col};
use rune_kit::{Kit, Markdown, MarkdownStyle};

fn test_image(w: u32, h: u32) -> Image {
    let cache = ImageCache::new(std::sync::Arc::new(|| {}));
    let image = cache.rgba(w, h, [40u8, 80, 120, 255].repeat((w * h) as usize));
    image.wait().unwrap();
    image
}

fn text_sizes(src: &'static str, width: f32, keep_hyphens: bool) -> Vec<[f32; 2]> {
    type Doc = (&'static str, f32, bool);
    fn view((src, width, keep): &Doc, _: &mut Cx<Doc>) -> El {
        let kit = Kit::neutral(true);
        let style = MarkdownStyle::from_kit(&kit).inline_code_keep_hyphens(*keep);
        col().size(800.0, 600.0).child(
            col().w(*width).child(Markdown::new(*src).style(style).build(&kit)),
        )
    }
    let mut rt = Runtime::new((src, width, keep_hyphens), view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.elements().into_iter().filter_map(|e| e.text_size).collect()
}

#[test]
fn inline_code_keep_hyphens_keeps_names_whole_and_is_opt_in() {
    let hyphen = "The first run used `cargo-mutants` and then stopped.";
    let under = "The first run used `cargo_mutants` and then stopped.";

    let default_diff: Vec<f32> = (140..480)
        .step_by(4)
        .map(|w| w as f32)
        .filter(|&w| text_sizes(hyphen, w, false) != text_sizes(under, w, false))
        .collect();
    assert!(!default_diff.is_empty(), "default should still allow breaking after hyphens");

    let kept_diff: Vec<f32> = (140..480)
        .step_by(4)
        .map(|w| w as f32)
        .filter(|&w| text_sizes(hyphen, w, true) != text_sizes(under, w, true))
        .collect();
    assert!(kept_diff.is_empty(), "hyphenated code laid out differently at {kept_diff:?}");
}

#[test]
fn inline_code_keep_hyphens_still_breaks_overwide_names_and_spaces() {
    let long = "`very-long-hyphenated-package-name-that-exceeds-the-column`";
    let wide = text_sizes(long, 600.0, true)[0];
    let narrow = text_sizes(long, 120.0, true)[0];
    assert!(narrow[0] <= 121.0, "overwide name must fit column: {narrow:?}");
    assert!(narrow[1] > wide[1] * 1.5, "overwide name must wrap: wide={wide:?} narrow={narrow:?}");

    let spaced = "`git add -p`";
    let spaced_wide = text_sizes(spaced, 400.0, true)[0];
    let spaced_narrow = text_sizes(spaced, spaced_wide[0] * 0.7, true)[0];
    assert!(
        spaced_narrow[1] > spaced_wide[1] * 1.5,
        "spaces inside inline code must still break: wide={spaced_wide:?} narrow={spaced_narrow:?}"
    );
}

#[test]
fn inline_code_keep_hyphens_applies_in_headings_lists_quotes_and_tables() {
    let cases = [
        ("## First run used `cargo-mutants` today", "## First run used `cargo_mutants` today"),
        ("- The first run used `cargo-mutants` today.", "- The first run used `cargo_mutants` today."),
        ("> The first run used `cargo-mutants` today.", "> The first run used `cargo_mutants` today."),
        (
            "| Note |\n| --- |\n| The first run used `cargo-mutants` today. |",
            "| Note |\n| --- |\n| The first run used `cargo_mutants` today. |",
        ),
    ];
    for (hyphen, under) in cases {
        let diff: Vec<f32> = (180..420)
            .step_by(8)
            .map(|w| w as f32)
            .filter(|&w| text_sizes(hyphen, w, true) != text_sizes(under, w, true))
            .collect();
        assert!(diff.is_empty(), "{hyphen:?} differed at {diff:?}");
    }
}

#[test]
fn prose_center_wide_blocks_keeps_wide_blocks_full_column_and_centers_images() {
    struct State {
        img: Image,
        col_w: f32,
        prose_w: Option<f32>,
        prose_text_w: Option<f32>,
        wide_blocks: bool,
        keyed_img: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let kit = Kit::neutral(true);
        let mut style = MarkdownStyle::from_kit(&kit)
            .text_width(s.col_w)
            .prose_center(true)
            .prose_center_wide_blocks(s.wide_blocks);
        if let Some(pw) = s.prose_w {
            style = style.prose_width(pw);
        }
        if let Some(ptw) = s.prose_text_w {
            style = style.prose_text_width(ptw);
        }
        let src = concat!(
            "A paragraph.\n\n",
            "```rust\nfn main() {}\n```\n\n",
            "![Wide](wide.png)\n\n",
            "---\n\n",
            "> ```rust\n> let nested = 1;\n> ```\n",
        );
        let pic = s.img.clone();
        let mut md = Markdown::new(src).style(style).images(move |_| Some(pic.clone()));
        if s.keyed_img {
            md = md.image_frame(|el, _| el.key("framed-wide"));
        }
        col().w(s.col_w).child(md.build(&kit).key("md"))
    }

    let img = test_image(1200, 8);
    let run = |col_w, prose_w, prose_text_w, wide_blocks, keyed_img| {
        let mut rt = Runtime::new(
            State { img: img.clone(), col_w, prose_w, prose_text_w, wide_blocks, keyed_img },
            view,
            (col_w, 1200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };
    let span_of = |rt: &Runtime<State>, role: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.role == role)
            .map(|e| (e.rect[0].round(), e.rect[2].round()))
    };
    let rect_by_suffix = |rt: &Runtime<State>, suffix: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.path.ends_with(suffix))
            .map(|e| (e.rect[0].round(), e.rect[2].round()))
    };

    // Default (false): code, image, and rule stay capped at the 760 pt prose measure.
    let off = run(1600.0, Some(760.0), None, false, false);
    assert_eq!(span_of(&off, "code"), Some((420.0, 760.0)));
    assert_eq!(span_of(&off, "image"), Some((420.0, 760.0)));
    assert_eq!(span_of(&off, "separator"), Some((420.0, 760.0)));

    // Opt-in (true): prose stays centred at 760 pt; code and rule take 1600 pt; 1200 pt image centres.
    let on = run(1600.0, Some(760.0), None, true, false);
    assert_eq!(rect_by_suffix(&on, "md/b0"), Some((420.0, 760.0)));
    assert_eq!(span_of(&on, "code"), Some((0.0, 1600.0)));
    assert_eq!(span_of(&on, "image"), Some((200.0, 1200.0)));
    assert_eq!(span_of(&on, "separator"), Some((0.0, 1600.0)));
    // Code inside a quote stays inside the 760 pt prose measure.
    let quote = rect_by_suffix(&on, "md/b4").unwrap();
    assert_eq!(quote, (420.0, 760.0));
    let nested_code: Vec<(f32, f32)> = on
        .elements()
        .into_iter()
        .filter(|e| e.role == "code")
        .map(|e| (e.rect[0].round(), e.rect[2].round()))
        .collect();
    assert_eq!(nested_code.len(), 2);
    assert!(nested_code[1].0 >= 420.0 && nested_code[1].0 + nested_code[1].1 <= 1180.0, "{nested_code:?}");

    // Keyed image via image_frame also centres in the full column.
    let keyed = run(1600.0, Some(760.0), None, true, true);
    assert_eq!(span_of(&keyed, "image"), Some((200.0, 1200.0)));

    // Narrow column (< prose_width): everything fits the column.
    let narrow = run(500.0, Some(760.0), None, true, false);
    assert_eq!(rect_by_suffix(&narrow, "md/b0"), Some((0.0, 500.0)));
    assert_eq!(span_of(&narrow, "code"), Some((0.0, 500.0)));
    assert_eq!(span_of(&narrow, "image"), Some((0.0, 500.0)));

    // prose_text_width still narrows prose from the start edge of the centred prose_width.
    let ptw = run(1600.0, Some(760.0), Some(560.0), true, false);
    assert_eq!(rect_by_suffix(&ptw, "md/b0"), Some((420.0, 760.0)));
    assert_eq!(rect_by_suffix(&ptw, "md/b0/#0"), Some((420.0, 560.0)));
    assert_eq!(span_of(&ptw, "code"), Some((0.0, 1600.0)));

    // Without prose_width, prose_center_wide_blocks does nothing (image stays start-aligned).
    let no_pw = run(1600.0, None, None, true, false);
    assert_eq!(span_of(&no_pw, "image"), Some((0.0, 1200.0)));
}

#[test]
fn prose_center_wide_blocks_lets_nested_media_run_to_column_end() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct State {
        src: &'static str,
        img: Image,
        col_w: f32,
        set_text_width: bool,
        prose_text_w: Option<f32>,
        wide_blocks: bool,
        scroll_wide: bool,
        diag_avail: Rc<Cell<Option<f32>>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let kit = Kit::neutral(true);
        let mut style = MarkdownStyle::from_kit(&kit)
            .table_full_width(true)
            .prose_width(620.0)
            .prose_center(true)
            .prose_center_wide_blocks(s.wide_blocks);
        if s.set_text_width {
            style = style.text_width(s.col_w);
        }
        if let Some(ptw) = s.prose_text_w {
            style = style.prose_text_width(ptw);
        }
        let pic = s.img.clone();
        let avail = s.diag_avail.clone();
        let md = Markdown::new(s.src)
            .style(style)
            .scroll_wide(s.scroll_wide)
            .images(move |_| Some(pic.clone()))
            .diagram_renderer(move |_, ctx| {
                avail.set(ctx.available_width);
                Some(rune::el().role("figure").w_full().h(40.0))
            });
        col().w(s.col_w).child(md.build(&kit).key("md"))
    }

    const LIST_SRC: &str = concat!(
        "- Lead sentence repeated enough times to wrap across the whole prose measure cleanly ",
        "when laid out inside a list item beside a wide picture, table and diagram.\n\n",
        "  ```rust\n  let x = 1;\n  ```\n\n",
        "  ![Wide](wide.png)\n\n",
        "  | a | b |\n  |---|---|\n  | 1 | 2 |\n\n",
        "  ```mermaid\n  graph LR\n  A-->B\n  ```\n",
    );
    const QUOTE_SRC: &str = concat!(
        "> Lead sentence repeated enough times to wrap across the whole prose measure cleanly ",
        "when laid out inside a block quote beside a wide picture, table and diagram.\n>\n",
        "> ```rust\n> let x = 1;\n> ```\n>\n",
        "> ![Wide](wide.png)\n>\n",
        "> | a | b |\n> |---|---|\n> | 1 | 2 |\n>\n",
        "> ```mermaid\n> graph LR\n> A-->B\n> ```\n",
    );

    let img = test_image(1200, 8);
    let run = |src, col_w, set_text_width, prose_text_w, wide_blocks, scroll_wide| {
        let diag_avail = Rc::new(Cell::new(None));
        let mut rt = Runtime::new(
            State {
                src,
                img: img.clone(),
                col_w,
                set_text_width,
                prose_text_w,
                wide_blocks,
                scroll_wide,
                diag_avail: diag_avail.clone(),
            },
            view,
            (col_w, 1200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        (rt, diag_avail.get())
    };
    let bounds = |rt: &Runtime<State>, role: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.role == role)
            .map(|e| (e.rect[0].round(), (e.rect[0] + e.rect[2]).round()))
            .unwrap_or_else(|| panic!("missing role {role}"))
    };
    let para_bounds = |rt: &Runtime<State>| {
        rt.elements()
            .into_iter()
            .find(|e| e.text.as_deref().is_some_and(|t| t.starts_with("Lead sentence")))
            .map(|e| (e.rect[0].round(), (e.rect[0] + e.rect[2]).round()))
            .expect("lead paragraph")
    };

    // Centred 620 pt prose in a 1600 pt column spans 490..1110.
    for (label, src) in [("list", LIST_SRC), ("quote", QUOTE_SRC)] {
        // Default (false): nested media stays capped at the 1110 pt prose end.
        let (off, _) = run(src, 1600.0, true, None, false, false);
        assert_eq!(bounds(&off, "image").1, 1110.0, "{label} off image");
        assert_eq!(bounds(&off, "table").1, 1110.0, "{label} off table");
        assert_eq!(bounds(&off, "figure").1, 1110.0, "{label} off diagram");

        // Opt-in (true): image, table and diagram start at their indent and run to 1600;
        // text and code stay within 1110.
        for scroll_wide in [false, true] {
            let (on, avail) = run(src, 1600.0, true, None, true, scroll_wide);
            let (px0, px1) = para_bounds(&on);
            assert!(px0 > 490.0 && px0 < 560.0, "{label} indent {px0}");
            assert!(px1 <= 1110.0, "{label} text end {px1}");
            assert_eq!(bounds(&on, "code"), (px0, 1110.0), "{label} code scroll={scroll_wide}");
            assert_eq!(bounds(&on, "image"), (px0, 1600.0), "{label} image scroll={scroll_wide}");
            assert_eq!(bounds(&on, "table"), (px0, 1600.0), "{label} table scroll={scroll_wide}");
            assert_eq!(bounds(&on, "figure"), (px0, 1600.0), "{label} diagram scroll={scroll_wide}");
            let got_avail = avail.expect("diagram available_width");
            assert!(
                (got_avail - (1600.0 - px0)).abs() <= 1.0,
                "{label} diagram avail {got_avail} vs {}",
                1600.0 - px0,
            );
        }

        // Under prose_text_width(460), only text narrows to 490 + 460 = 950; code keeps 1110.
        let (ptw, _) = run(src, 1600.0, true, Some(460.0), true, false);
        let (px0, px1) = para_bounds(&ptw);
        assert!(px1 <= 950.0, "{label} ptw text end {px1}");
        assert_eq!(bounds(&ptw, "code"), (px0, 1110.0), "{label} ptw code");
        assert_eq!(bounds(&ptw, "image"), (px0, 1600.0), "{label} ptw image");
        assert_eq!(bounds(&ptw, "table"), (px0, 1600.0), "{label} ptw table");

        // Works from layout alone even without an explicit `text_width`.
        let (no_tw, _) = run(src, 1600.0, false, None, true, false);
        assert_eq!(bounds(&no_tw, "image").1, 1600.0, "{label} no text_width image");
        assert_eq!(bounds(&no_tw, "code").1, 1110.0, "{label} no text_width code");

        // Narrow column (< prose_width): everything fits inside 0..=500.
        let (narrow, _) = run(src, 500.0, true, None, true, true);
        let (nx0, nx1) = para_bounds(&narrow);
        assert!(nx0 > 0.0 && nx1 <= 500.0, "{label} narrow text ({nx0}, {nx1})");
        for role in ["code", "image", "table", "figure"] {
            let (x0, x1) = bounds(&narrow, role);
            assert!(x0 >= 0.0 && x1 <= 500.0, "{label} narrow {role} ({x0}, {x1})");
        }
    }
}

#[test]
fn prose_center_wide_blocks_keeps_list_item_source_when_copied() {
    use rune::{Key, KeyEvent, Mods};

    let img = test_image(1200, 8);
    let mut doc = String::from(
        "- **one**\n- **two**\n\n  ![Wide](wide.png)\n\n> - **three**\n> - **four**\n>\n>   | a | b |\n>   |---|---|\n>   | 1 | 2 |\n",
    );
    doc.push_str(&"\nMore prose.\n".repeat(40));

    type State = (String, Image, bool, bool);
    for (streaming, windowed) in [(false, false), (true, false), (false, true)] {
        for (item, expected) in [("one", "- **one**"), ("three", "> - **three**")] {
            let mut rt = Runtime::new(
                (doc.clone(), img.clone(), streaming, windowed),
                |(d, pic, live, win): &State, _: &mut Cx<State>| {
                    let kit = Kit::neutral(true);
                    let style = MarkdownStyle::from_kit(&kit)
                        .text_width(1200.0)
                        .prose_width(620.0)
                        .prose_center(true)
                        .prose_center_wide_blocks(true)
                        .prose_text_width(500.0);
                    let pic = pic.clone();
                    let md = Markdown::new(d.as_str())
                        .style(style)
                        .selectable(true)
                        .copy_source(true)
                        .streaming(*live)
                        .windowed(*win)
                        .images(move |_| Some(pic.clone()));
                    col().size(1200.0, 800.0).child(md.build(&kit).key("md"))
                },
                (1200.0, 800.0),
                Env::new(true, 1.0),
            );
            let clipboard = rune::clipboard::memory();
            rt.use_clipboard(&clipboard);
            rt.frame(0.0);
            let [x, y, w, h] = rt
                .elements()
                .into_iter()
                .find(|e| e.text.as_deref() == Some(item))
                .unwrap_or_else(|| panic!("missing text {item}"))
                .rect;
            rt.pointer_down(x + 0.2, y + h / 2.0);
            rt.pointer_move(x + w - 0.2, y + h / 2.0);
            rt.pointer_up(x + w - 0.2, y + h / 2.0);
            rt.frame(0.016);
            rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
            rt.frame(0.032);
            assert_eq!(
                clipboard.text().expect("copied text").as_str(),
                expected,
                "streaming={streaming} windowed={windowed} item={item}",
            );
        }
    }
}
