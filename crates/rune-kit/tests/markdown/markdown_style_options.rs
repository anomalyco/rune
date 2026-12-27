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
