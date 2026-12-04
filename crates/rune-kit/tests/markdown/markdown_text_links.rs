//! Integration tests for [`Markdown::text_links`] and [`TextLink`]: clicks, hover, secondary press,
//! tooltips, highlights over replaced labels, selection/copy vs `copy_source`, all container types,
//! `link_targets`, and streaming/key caching.

use rune::{Color, Cx, El, Env, Key, KeyEvent, LinkPaint, Mods, Runtime, Span, col};
use rune_kit::markdown::{Case, Highlight, find};
use rune_kit::{Kit, Markdown, TextLink};

#[derive(Default)]
struct App {
    src: String,
    rev: u64,
    copy_source: bool,
    opened: Vec<String>,
    secondary: Vec<String>,
    hovered: Vec<String>,
}

fn find_app_links(run: &str, rev: u64) -> Vec<TextLink> {
    let mut out = Vec::new();
    for (at, m) in run.match_indices("@410/8") {
        let label = if rev == 1 { "Block 410, parcel 8" } else { "Block 410 (revised)" };
        out.push(TextLink::new(at..at + m.len(), "parcel:410/8").text(label));
    }
    for (at, m) in run.match_indices("#3545") {
        out.push(TextLink::new(at..at + m.len(), "issue:3545"));
    }
    for (at, m) in run.match_indices("FOO-42") {
        out.push(TextLink::new(at..at + m.len(), "ticket:FOO-42"));
    }
    out
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let kit = Kit::neutral(true);
    let rev = s.rev;
    let hl_bg = Color { r: 0.9, g: 0.7, b: 0.1, a: 0.35 };
    let link_bg = Color { r: 0.2, g: 0.4, b: 0.9, a: 0.2 };
    let matches = find(&s.src, "@410/8", Case::Sensitive);
    let highlights: Vec<_> = matches
        .into_iter()
        .enumerate()
        .map(|(i, r)| (r, Highlight::new().bg(hl_bg).key(format!("hl-{i}"))))
        .collect();
    col().w(560.0).padding(8.0).child(
        Markdown::new(s.src.clone())
            .selectable(true)
            .copy_source(s.copy_source)
            .highlights(highlights)
            .text_links(rev, move |run| find_app_links(run, rev))
            .link_style(move |url| {
                url.starts_with("parcel:").then_some((Span::new(0, 0).bg(link_bg, 2.0), LinkPaint::new()))
            })
            .link_help(|url| Some(format!("Open {url}")))
            .on_link(|s: &mut App, url| s.opened.push(url.to_owned()))
            .on_link_secondary(|s: &mut App, url, _, _| s.secondary.push(url.to_owned()))
            .on_link_hover(|s: &mut App, url, _, _| {
                if let Some(u) = url {
                    s.hovered.push(u.to_owned());
                }
            })
            .build(&kit)
            .key("md"),
    )
}

#[test]
fn text_links_end_to_end_across_blocks_code_links_highlights_and_copy() {
    let src = concat!(
        "# Inspect @410/8\n\n",
        "Check **@410/8**, #3545, FOO-42, `@410/8`, [keep @410/8](https://example.com/outer) and https://example.com/FOO-42.\n\n",
        "- List item @410/8\n\n",
        "> Quote @410/8\n\n",
        "| Ref | Ticket |\n| --- | --- |\n| @410/8 | FOO-42 |\n\n",
        "~~~\n@410/8 in fence\n~~~\n\n",
        "    @410/8 in indented code\n",
    );
    let mut rt = Runtime::new(
        App { src: src.into(), rev: 1, ..App::default() },
        view,
        (560.0, 900.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);

    let link_keys: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "link")
        .filter_map(|e| e.key)
        .collect();
    assert_eq!(
        link_keys,
        [
            "parcel:410/8",
            "parcel:410/8",
            "issue:3545",
            "ticket:FOO-42",
            "https://example.com/outer",
            "https://example.com/FOO-42",
            "parcel:410/8",
            "parcel:410/8",
            "parcel:410/8",
            "ticket:FOO-42",
        ],
        "code spans, fences, indented code, written links and bare URLs stay untouched"
    );

    // Every rendered link carries its tooltip from `link_help`.
    let parcel_el = rt
        .elements()
        .into_iter()
        .find(|e| e.role == "link" && e.key.as_deref() == Some("parcel:410/8"))
        .expect("parcel link");
    assert_eq!(parcel_el.help.as_deref(), Some("Open parcel:410/8"));

    // Hover, primary click and secondary click all deliver the custom target.
    let (x, y) = rt.find("parcel:410/8").expect("parcel link rect");
    rt.pointer_move(x, y);
    rt.frame(0.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.hovered, ["parcel:410/8"]);
    assert_eq!(rt.state.opened, ["parcel:410/8"]);
    assert_eq!(rt.state.secondary, ["parcel:410/8"]);

    // Highlight from `markdown::find(src, "@410/8", ...)` covers the replaced label width (not empty).
    let hl0 = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("hl-0"))
        .expect("highlight on replaced heading label");
    assert!(
        (hl0.rect[2] - parcel_el.rect[2]).abs() < 4.0 && hl0.rect[2] > 60.0,
        "highlight covers the full replacement label: hl={:?}, link={:?}",
        hl0.rect,
        parcel_el.rect
    );

    // Selecting and copying without `copy_source` copies the drawn display text (and leaves code raw).
    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    let copied = clipboard.text().map(|t| t.to_string()).unwrap_or_default();
    assert!(copied.contains("Inspect Block 410, parcel 8"), "copied heading has replacement: {copied:?}");
    assert!(copied.contains("keep @410/8"), "written link label untouched: {copied:?}");
    assert!(copied.contains("@410/8 in fence"), "fenced code untouched: {copied:?}");
    assert!(copied.contains("@410/8 in indented code"), "indented code untouched: {copied:?}");

    // With `copy_source(true)`, copying all copies the original source verbatim.
    rt.update(|s, _| s.copy_source = true);
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    let copied_src = clipboard.text().map(|t| t.to_string()).unwrap_or_default();
    assert_eq!(copied_src, src);

    // Changing the revision key updates the drawn replacement label across all blocks.
    rt.update(|s, _| s.rev = 2);
    rt.frame(1.0 / 60.0);
    let all_text: String = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.text.map(|t| t.replace(['\u{2066}', '\u{2069}'], "")))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all_text.contains("Block 410 (revised)"), "updated replacement drawn: {all_text:?}");
    assert!(!all_text.contains("Block 410, parcel 8"), "previous replacement gone: {all_text:?}");
}