//! Integration tests for [`Markdown::autolink_code`]: inline-code pill preservation, calm resting
//! ink, hover underline and pointer cursor, zero leading link icons inside code pills, coexistence
//! with [`Markdown::code_link`], primary/secondary/hover/help/keyboard activation, drag-select
//! copy, and streaming table cells.

use std::cell::RefCell;
use std::rc::Rc;

use rune::render::{KIND_GLYPH, KIND_RECT};
use rune::{Color, Cursor, Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};
use rune_kit::{Markdown, MarkdownStyle};

const CODE_BG: Color = Color { r: 0.14, g: 0.52, b: 0.36, a: 1.0 };
const CODE_INK: Color = Color { r: 0.86, g: 0.90, b: 0.94, a: 1.0 };
const LINK_ACCENT: Color = Color { r: 0.25, g: 0.58, b: 0.96, a: 1.0 };
const LINK_HOVER: Color = Color { r: 0.95, g: 0.42, b: 0.18, a: 1.0 };
const FILE_COLOR: Color = Color { r: 0.72, g: 0.34, b: 0.92, a: 1.0 };

fn close_color(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.02)
}

fn fill_rects_of<S>(rt: &Runtime<S>, color: Color) -> Vec<[f32; 4]> {
    let want = color.premul(1.0);
    rt.instances
        .iter()
        .filter(|i| i.params[1] == KIND_RECT && close_color(i.fill, want))
        .map(|i| i.rect)
        .collect()
}

fn underlines_in<S>(rt: &Runtime<S>, color: Color) -> Vec<[f32; 4]> {
    let want = color.premul(1.0);
    rt.instances
        .iter()
        .filter(|i| {
            i.params[1] == KIND_RECT
                && i.rect[3] >= 0.5
                && i.rect[3] <= 2.5
                && i.rect[2] > 10.0
                && close_color(i.fill, want)
        })
        .map(|i| i.rect)
        .collect()
}

fn glyph_count_in<S>(rt: &Runtime<S>, color: Color, rect: [f32; 4]) -> usize {
    let want = color.premul(1.0);
    rt.instances
        .iter()
        .filter(|i| {
            i.params[1] == KIND_GLYPH
                && close_color(i.fill, want)
                && i.rect[0] + i.rect[2] * 0.5 >= rect[0] - 2.0
                && i.rect[0] + i.rect[2] * 0.5 <= rect[0] + rect[2] + 2.0
                && i.rect[1] + i.rect[3] * 0.5 >= rect[1] - 2.0
                && i.rect[1] + i.rect[3] * 0.5 <= rect[1] + rect[3] + 2.0
        })
        .count()
}

#[derive(Default)]
struct App {
    autolink_code: bool,
    opened: Vec<String>,
    secondary: Vec<String>,
    hovered: Vec<Option<String>>,
    fav_asked: Rc<RefCell<Vec<String>>>,
}

fn test_style() -> MarkdownStyle {
    MarkdownStyle::neutral(true)
        .inline_code_bg(CODE_BG)
        .inline_code_text(CODE_INK)
        .link(LINK_ACCENT)
        .link_hover(LINK_HOVER)
        .link_icons(14.0, 4.0)
}

#[test]
fn inline_code_urls_keep_pill_skip_icons_coexist_with_code_link_and_support_full_interaction() {
    const PR_URL: &str = "https://github.com/anomalyco/rune/pull/6513";
    const INSTALL_URL: &str = "https://opencode.ai/install";
    const OUTER_URL: &str = "https://bar.example/outer";
    const PROSE_URL: &str = "https://docs.example.com/guide";
    const SRC: &str = concat!(
        "See `src/lib.rs` and `https://github.com/anomalyco/rune/pull/6513` here.\n\n",
        "Run `curl -fsSL https://opencode.ai/install | bash`, ",
        "[`https://foo.example`](https://bar.example/outer), or https://docs.example.com/guide.",
    );

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let asked = s.fav_asked.clone();
        col().w(720.0).padding(12.0).child(
            Markdown::new(SRC)
                .autolink_code(s.autolink_code)
                .selectable(true)
                .code_link(FILE_COLOR, |code| {
                    code.ends_with(".rs").then(|| format!("file:///ws/{code}"))
                })
                .link_favicon(move |url| {
                    asked.borrow_mut().push(url.to_owned());
                    None
                })
                .link_help(|url| Some(format!("Visit {url}")))
                .on_link(|st: &mut App, url| st.opened.push(url.to_owned()))
                .on_link_secondary(|st: &mut App, url, _, _| st.secondary.push(url.to_owned()))
                .on_link_hover(|st: &mut App, url, _, _| st.hovered.push(url.map(str::to_owned)))
                .render(&test_style())
                .key("md"),
        )
    }

    // 1. Baseline with `autolink_code(false)` to compare pill rects and icon widths.
    let mut rt_off = Runtime::new(
        App { autolink_code: false, ..App::default() },
        view,
        (760.0, 260.0),
        Env::new(true, 1.0),
    );
    rt_off.set_srgb_blend(false);
    rt_off.frame(0.0);
    let pills_off = fill_rects_of(&rt_off, CODE_BG);
    assert_eq!(
        pills_off.len(),
        2,
        "code_link drops pill bg and outer link drops pill bg, leaving 2 inline-code pills: {pills_off:?}"
    );

    // 2. Live runtime with `autolink_code(true)`.
    let fav_asked: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App { autolink_code: true, fav_asked: fav_asked.clone(), ..App::default() },
        view,
        (760.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(0.0);

    // All 5 links are registered in document order.
    let link_els: Vec<_> = rt.elements().into_iter().filter(|e| e.role == "link").collect();
    let link_keys: Vec<&str> = link_els.iter().filter_map(|e| e.key.as_deref()).collect();
    assert_eq!(
        link_keys,
        ["file:///ws/src/lib.rs", PR_URL, INSTALL_URL, OUTER_URL, PROSE_URL]
    );

    // Pill backgrounds are preserved on BOTH inline-code URL spans with identical widths to
    // `autolink_code(false)` (proving ZERO 14pt+4pt leading icon was injected inside either pill).
    let pills_on = fill_rects_of(&rt, CODE_BG);
    assert_eq!(pills_on.len(), 2, "both inline-code URL spans keep CODE_BG pill: {pills_on:?}");
    for (off, on) in pills_off.iter().zip(&pills_on) {
        assert!(
            (off[2] - on[2]).abs() < 0.5,
            "inline-code pill width must not grow from injected link icon: off={off:?} on={on:?}"
        );
    }

    // `link_favicon` is queried only for the prose/outer non-GitHub links, NEVER for the inline-code URL.
    let asked = fav_asked.borrow().clone();
    assert!(
        asked.iter().all(|u| u != INSTALL_URL && u != PR_URL && u != "file:///ws/src/lib.rs"),
        "inline-code URLs and code_link must not query link_favicon: {asked:?}"
    );
    assert!(asked.iter().any(|u| u == PROSE_URL), "prose link still queries link_favicon: {asked:?}");

    // Resting look: `src/lib.rs` keeps `FILE_COLOR` glyphs; inline-code PR URL keeps calm
    // `CODE_INK` glyphs (no resting `LINK_ACCENT` colour and no resting hover underline).
    let file_el = link_els.iter().find(|e| e.key.as_deref() == Some("file:///ws/src/lib.rs")).unwrap();
    let pr_el = link_els.iter().find(|e| e.key.as_deref() == Some(PR_URL)).unwrap();
    let install_el = link_els.iter().find(|e| e.key.as_deref() == Some(INSTALL_URL)).unwrap();
    assert!(glyph_count_in(&rt, FILE_COLOR, file_el.rect) > 0, "code_link keeps FILE_COLOR");
    assert!(glyph_count_in(&rt, CODE_INK, pr_el.rect) > 0, "inline-code URL keeps calm CODE_INK at rest");
    assert_eq!(glyph_count_in(&rt, LINK_ACCENT, pr_el.rect), 0, "inline-code URL has no resting accent colour");
    assert!(underlines_in(&rt, LINK_HOVER).is_empty(), "no hover underline at rest");

    // `link_help` tooltip is wired on inline-code URLs.
    assert_eq!(pr_el.help.as_deref(), Some("Visit https://github.com/anomalyco/rune/pull/6513"));
    assert_eq!(install_el.help.as_deref(), Some("Visit https://opencode.ai/install"));

    // Hovering the inline-code PR URL sets `Cursor::Pointer`, paints `LINK_HOVER` underline, and fires `on_link_hover`.
    let (px, py) = (pr_el.rect[0] + pr_el.rect[2] * 0.5, pr_el.rect[1] + pr_el.rect[3] * 0.5);
    rt.pointer_move(px, py);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.cursor(), Cursor::Pointer);
    assert!(
        !underlines_in(&rt, LINK_HOVER).is_empty(),
        "hovering inline-code URL paints LINK_HOVER underline"
    );
    assert!(
        glyph_count_in(&rt, LINK_HOVER, pr_el.rect) > 0,
        "hovering inline-code URL paints glyphs in LINK_HOVER"
    );
    assert_eq!(rt.state.hovered.last().and_then(|o| o.as_deref()), Some(PR_URL));

    // Primary and secondary clicks fire `on_link` and `on_link_secondary`.
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(1.0 / 60.0);
    rt.secondary_down(px, py);
    rt.secondary_up(px, py);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.opened, [PR_URL]);
    assert_eq!(rt.state.secondary, [PR_URL]);

    // Hovering and clicking the embedded URL inside `curl -fsSL https://opencode.ai/install | bash`.
    let (ix, iy) = (install_el.rect[0] + install_el.rect[2] * 0.5, install_el.rect[1] + install_el.rect[3] * 0.5);
    rt.pointer_move(ix, iy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.cursor(), Cursor::Pointer);
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.opened, [PR_URL, INSTALL_URL]);

    // Keyboard Tab focus reaches `PR_URL` (second Tab stop after `file:///ws/src/lib.rs`) and Enter activates it.
    rt.pointer_leave();
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    let focused = rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
    assert_eq!(focused.as_deref(), Some(PR_URL), "Tab focuses inline-code URL");
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.opened, [PR_URL, INSTALL_URL, PR_URL]);

    // Drag-selecting across the inline-code PR URL and copying yields clean text without `CodePad` markers.
    let x0 = pr_el.rect[0] - 8.0;
    let x1 = pr_el.rect[0] + pr_el.rect[2] + 8.0;
    rt.pointer_move(x0, py);
    rt.pointer_down(x0, py);
    for step in 1..=8 {
        let f = step as f32 / 8.0;
        rt.pointer_move(x0 + (x1 - x0) * f, py);
    }
    rt.pointer_up(x1, py);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    let copied = clipboard.text().map(|t| t.to_string()).unwrap_or_default();
    assert_eq!(rt.state.opened.len(), 3, "dragging to select across the URL must not activate on_link");
    assert!(copied.contains(PR_URL), "drag-select copies URL cleanly: {copied:?}");
    assert!(
        !copied.contains('\u{202f}') && !copied.contains('\u{2066}') && !copied.contains('\u{2069}'),
        "copied text excludes inline-code padding and isolate characters: {copied:?}"
    );
}

#[test]
fn streaming_table_open_inline_code_url_keeps_pill_padding_and_width() {
    fn view(&autolink_code: &bool, _: &mut Cx<bool>) -> El {
        let src = "| Resource | Endpoint |\n| --- | --- |\n| API | `https://api.example.com";
        col().w(520.0).padding(8.0).child(
            Markdown::new(src)
                .streaming(true)
                .autolink_code(autolink_code)
                .on_link(|_: &mut bool, _| {})
                .render(&test_style())
                .key("md"),
        )
    }

    let mut off = Runtime::new(false, view, (540.0, 180.0), Env::new(true, 1.0));
    off.set_srgb_blend(false);
    off.frame(0.0);

    let mut on = Runtime::new(true, view, (540.0, 180.0), Env::new(true, 1.0));
    on.set_srgb_blend(false);
    on.frame(0.0);

    let off_pills = fill_rects_of(&off, CODE_BG);
    let on_pills = fill_rects_of(&on, CODE_BG);
    assert_eq!(off_pills.len(), 1);
    assert_eq!(on_pills.len(), 1, "streaming open inline-code URL in table keeps pill bg");
    assert!(
        (off_pills[0][2] - on_pills[0][2]).abs() < 0.5,
        "streaming open inline-code URL keeps inline_code_pad width: off={:?} on={:?}",
        off_pills[0],
        on_pills[0]
    );
    assert!(on.find("https://api.example.com").is_some(), "streaming open inline-code URL is linked");
}