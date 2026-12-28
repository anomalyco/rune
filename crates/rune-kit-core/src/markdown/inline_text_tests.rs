use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::{Color, Cx, Env, InlineAlign, InlineBox, Key, KeyEvent, Mods, Runtime, ScrollSpec, Span, TextHighlight, TextStyle, col, el, row, text};

use super::super::memo::{block_builds, reset_block_builds};
use super::super::render::{memo_lookups, reset_memo_lookups};
use super::super::*;
use super::resolve_decorations;

const PILL_BG: Color = Color { r: 0.2, g: 0.45, b: 0.9, a: 1.0 };
const HL_BG: Color = Color { r: 1.0, g: 0.85, b: 0.2, a: 0.35 };
const ACCENT: Color = Color { r: 0.85, g: 0.25, b: 0.45, a: 1.0 };

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.focused)
        .and_then(|e| e.key)
}

#[test]
fn plain_runs_and_is_plain_skip_code_links_and_keep_emphasis() {
    type RunLog = Rc<RefCell<Vec<Vec<String>>>>;
    struct State {
        src: &'static str,
        runs: RunLog,
        checks: Rc<RefCell<Vec<bool>>>,
    }

    let seen_runs: RunLog = Rc::new(RefCell::new(Vec::new()));
    let seen_plain_checks: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(Vec::new()));

    let src = "See [1], `arr[1]`, [ref [1]](https://example.com), and **bold [1]**!";
    let mut rt = Runtime::new(
        State { src, runs: seen_runs.clone(), checks: seen_plain_checks.clone() },
        |s: &State, _| {
            let runs_c = s.runs.clone();
            let checks_c = s.checks.clone();
            col().w(560.0).child(
                Markdown::new(s.src)
                    .on_inline_text(move |ctx, content| {
                        let runs: Vec<String> = ctx
                            .plain_runs()
                            .into_iter()
                            .map(|r| content[r].to_owned())
                            .collect();
                        runs_c.borrow_mut().push(runs);

                        let first_cite = content.find("[1]").unwrap();
                        let code_cite = content.find("arr[1]").unwrap() + 3;
                        let link_cite = content.find("ref [1]").unwrap() + 4;
                        let bold_cite = content.rfind("[1]").unwrap();
                        *checks_c.borrow_mut() = vec![
                            ctx.is_plain(first_cite..first_cite + 3),
                            ctx.is_plain(code_cite..code_cite + 3),
                            ctx.is_plain(link_cite..link_cite + 3),
                            ctx.is_plain(bold_cite..bold_cite + 3),
                            ctx.is_plain(content.len()..content.len()),
                            ctx.is_plain(content.len() + 1..content.len() + 1),
                        ];
                        InlineDecorations::new()
                    })
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (560.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let captured = seen_runs.borrow();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0], vec!["See [1], ", ", ", ", and bold [1]!"]);
    assert_eq!(*seen_plain_checks.borrow(), vec![true, false, false, true, true, false]);
}

#[test]
fn block_context_reports_paragraphs_headings_lists_quotes_and_table_cells() {
    #[derive(Clone, Debug, PartialEq)]
    struct Seen {
        kind: InlineBlockKind,
        in_list: bool,
        list_depth: u32,
        in_quote: bool,
        heading_level: Option<u8>,
        text: String,
    }
    struct State {
        src: &'static str,
        seen: Rc<RefCell<Vec<Seen>>>,
    }

    let seen: Rc<RefCell<Vec<Seen>>> = Rc::new(RefCell::new(Vec::new()));

    let src = concat!(
        "# Title\n\n",
        "Plain para.\n\n",
        "- List item\n  - Nested item\n\n",
        "> Quoted line\n\n",
        "| Col |\n|---|\n| Cell |\n",
    );

    let mut rt = Runtime::new(
        State { src, seen: seen.clone() },
        |s: &State, _| {
            let seen_c = s.seen.clone();
            col().w(560.0).child(
                Markdown::new(s.src)
                    .on_inline_text(move |ctx, content| {
                        seen_c.borrow_mut().push(Seen {
                            kind: ctx.kind(),
                            in_list: ctx.in_list(),
                            list_depth: ctx.list_depth(),
                            in_quote: ctx.in_quote(),
                            heading_level: ctx.heading_level(),
                            text: content.to_owned(),
                        });
                        InlineDecorations::new()
                    })
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (560.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let list = seen.borrow();
    assert!(list.iter().any(|x| x.kind == InlineBlockKind::Heading(1) && x.heading_level == Some(1) && !x.in_list && !x.in_quote && x.text == "Title"));
    assert!(list.iter().any(|x| x.kind == InlineBlockKind::Paragraph && !x.in_list && !x.in_quote && x.text == "Plain para."));
    assert!(list.iter().any(|x| x.kind == InlineBlockKind::Paragraph && x.in_list && x.list_depth == 1 && !x.in_quote && x.text == "List item"));
    assert!(list.iter().any(|x| x.kind == InlineBlockKind::Paragraph && x.in_list && x.list_depth == 2 && !x.in_quote && x.text == "Nested item"));
    assert!(list.iter().any(|x| x.kind == InlineBlockKind::Paragraph && !x.in_list && x.in_quote && x.text == "Quoted line"));
    assert!(list.iter().any(|x| x.kind == InlineBlockKind::TableHeader && x.text == "Col"));
    assert!(list.iter().any(|x| x.kind == InlineBlockKind::TableCell && x.text == "Cell"));
}

#[test]
fn interactive_inline_boxes_hit_test_focus_and_highlight_across_blocks() {
    #[derive(Default)]
    struct App {
        clicked: Vec<&'static str>,
        hovered: bool,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let src = concat!(
            "# Heading [H]\n\n",
            "Claim [1] in paragraph.\n\n",
            "- Bullet [L]\n\n",
            "> Quote [Q]\n",
        );
        col().w(520.0).padding(12.0).child(
            Markdown::new(src)
                .selectable(true)
                .on_inline_text(|ctx, content| {
                    let mut out = InlineDecorations::new();
                    for run in ctx.plain_runs() {
                        let slice = &content[run.clone()];
                        for (tok, key, tag) in [
                            ("[H]", "pill-h", "H"),
                            ("[1]", "pill-p", "1"),
                            ("[L]", "pill-l", "L"),
                            ("[Q]", "pill-q", "Q"),
                        ] {
                            if let Some(off) = slice.find(tok) {
                                let range = run.start + off..run.start + off + tok.len();
                                let slot = InlineBox::new(28.0, 18.0).align(InlineAlign::TextCenter);
                                let mut pill = row()
                                    .key(key)
                                    .role("button")
                                    .label(format!("Citation {tag}"))
                                    .focusable(true)
                                    .center()
                                    .radius(9.0)
                                    .fill(PILL_BG)
                                    .on_press(move |s: &mut App| s.clicked.push(tag))
                                    .child(text(tag).font(TextStyle::new(11.0, 600.0)));
                                if tag == "1" {
                                    pill = pill.on_hover_change(|s: &mut App, inside, _| s.hovered = inside);
                                }
                                out.push_inline_box(
                                    InlineBoxItem::replace(range, slot, pill).a11y_exclude_replaced(true),
                                );
                            }
                        }
                        if let Some(off) = slice.find("Claim") {
                            let range = run.start + off..run.start + off + "Claim".len();
                            out.push_highlight(TextHighlight::new(range, HL_BG).key("hl-claim"));
                            out.push_span(Span::new(run.start + off, run.start + off + 5).color(ACCENT));
                        }
                    }
                    out
                })
                .render(&MarkdownStyle::neutral(true))
                .key("md"),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (540.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Every block's inline pill is laid out with exact requested dimensions.
    for key in ["pill-h", "pill-p", "pill-l", "pill-q"] {
        let info = find_el(&rt, key);
        assert_eq!(info.role, "button");
        assert!((info.rect[2] - 28.0).abs() < 0.2, "{key} width: {:?}", info.rect);
        assert!((info.rect[3] - 18.0).abs() < 0.2, "{key} height: {:?}", info.rect);
    }

    // Keyboard focus traverses pills in reading order across heading, paragraph, list, and quote.
    for want in ["pill-h", "pill-p", "pill-l", "pill-q"] {
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(focused_key(&rt).as_deref(), Some(want));
    }

    // Hover + click each pill in paragraphs, headings, lists, and block quotes.
    let pill_p = find_el(&rt, "pill-p").rect;
    let (px, py) = (pill_p[0] + pill_p[2] * 0.5, pill_p[1] + pill_p[3] * 0.5);
    rt.pointer_move(px, py);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.hovered, "hover must hit inline pill in paragraph");

    for key in ["pill-h", "pill-p", "pill-l", "pill-q"] {
        let r = find_el(&rt, key).rect;
        let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.clicked, vec!["H", "1", "L", "Q"]);

    // TextHighlight from on_inline_text paints a keyed mark element.
    let mark = rt
        .elements()
        .into_iter()
        .find(|e| e.role == "mark" && e.key.as_deref() == Some("hl-claim"))
        .expect("mark element for hl-claim");
    assert!(mark.rect[2] > 15.0 && mark.rect[3] > 8.0, "mark rect: {:?}", mark.rect);
}

#[test]
fn replace_copy_modes_and_at_insertion_preserve_selection_and_copy() {
    struct State {
        copy_replaced: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let copy_rep = s.copy_replaced;
        col().w(480.0).child(
            Markdown::new("Alpha [1] beta")
                .selectable(true)
                .on_inline_text_key(copy_rep)
                .on_inline_text(move |_, content| {
                    let mut out = InlineDecorations::new();
                    if let Some(off) = content.find("[1]") {
                        let slot = InlineBox::new(22.0, 16.0).align(InlineAlign::TextCenter);
                        out.push_inline_box(
                            InlineBoxItem::replace(off..off + 3, slot, el().key("rep").fill(PILL_BG))
                                .copy_replaced(copy_rep),
                        );
                    }
                    let tail = InlineBox::new(14.0, 14.0).align(InlineAlign::TextCenter);
                    out.push_box_at(content.len(), tail, el().key("tail-badge").fill(ACCENT));
                    out
                })
                .render(&MarkdownStyle::neutral(true))
                .key("md"),
        )
    }

    let mut rt = Runtime::new(State { copy_replaced: true }, view, (500.0, 140.0), Env::new(true, 1.0));
    let clip = rune::clipboard::memory();
    rt.use_clipboard(&clip);
    rt.frame(0.0);

    // Both replacement box and trailing `At(len)` box are mounted.
    let rep_r = find_el(&rt, "rep").rect;
    let tail_r = find_el(&rt, "tail-badge").rect;
    assert!(tail_r[0] > rep_r[0] + rep_r[2], "trailing badge follows replaced pill: {tail_r:?} vs {rep_r:?}");

    // Default `copy_replaced(true)` preserves authored text verbatim.
    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(clip.text().as_deref().map(String::as_str), Some("Alpha [1] beta"));

    // `copy_replaced(false)` omits the replaced token bytes from clipboard copy.
    rt.update(|s, _| s.copy_replaced = false);
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(clip.text().as_deref().map(String::as_str), Some("Alpha  beta"));
}

#[test]
fn composes_with_shortcut_keycaps_find_highlights_and_text_links() {
    let src = "Press `⌘K` then check @410/8 and [1] for details.";
    let mut rt = Runtime::new(
        src,
        |s: &&str, _| {
            let find_hits: Vec<(Vec<Range<usize>>, Highlight)> = find(s, "details", Case::Sensitive)
                .into_iter()
                .map(|r| (r, Highlight::current().key("find-details")))
                .collect();
            col().w(560.0).child(
                Markdown::new(*s)
                    .selectable(true)
                    .highlights(find_hits)
                    .text_links(1u64, |run| {
                        run.match_indices("@410/8")
                            .map(|(at, m)| TextLink::new(at..at + m.len(), "parcel:410/8"))
                            .collect()
                    })
                    .on_inline_text(|ctx, content| {
                        let mut out = InlineDecorations::new();
                        for run in ctx.plain_runs() {
                            // `@410/8` became a link via `text_links`, so `plain_runs` skips it.
                            assert!(!content[run.clone()].contains("@410/8"));
                            if let Some(off) = content[run.clone()].find("[1]") {
                                let range = run.start + off..run.start + off + 3;
                                let slot = InlineBox::new(24.0, 16.0).align(InlineAlign::TextCenter);
                                out.push_box_replacing(range, slot, el().key("cite-1").fill(PILL_BG));
                            }
                            if let Some(off) = content[run.clone()].find("Press") {
                                let range = run.start + off..run.start + off + 5;
                                out.push_highlight(TextHighlight::new(range, HL_BG).key("hook-hl"));
                            }
                        }
                        out
                    })
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (560.0, 160.0),
        Env::new(true, 1.0),
    );
    let clip = rune::clipboard::memory();
    rt.use_clipboard(&clip);
    rt.frame(0.0);

    let els = rt.elements();
    assert!(els.iter().any(|e| e.path.contains("/sc0/k0")), "shortcut keycap preserved");
    assert!(els.iter().any(|e| e.key.as_deref() == Some("cite-1")), "custom inline box mounted");
    assert!(els.iter().any(|e| e.role == "mark" && e.key.as_deref() == Some("find-details")));
    assert!(els.iter().any(|e| e.role == "mark" && e.key.as_deref() == Some("hook-hl")));

    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(clip.text().as_deref().map(String::as_str), Some("Press ⌘K then check @410/8 and [1] for details."));
}

#[test]
fn table_columns_account_for_inline_box_widths_and_dynamic_unkeyed_updates() {
    struct State {
        pill_w: f32,
    }

    const TABLE_SRC: &str = "| Label | Badge |\n|---|---|\n| Row | [1] |";
    let mut rt = Runtime::new(
        State { pill_w: 96.0 },
        |s: &State, _| {
            let w = s.pill_w;
            col().w(520.0).child(
                Markdown::new(TABLE_SRC)
                    .on_inline_text(move |ctx, content| {
                        let mut out = InlineDecorations::new();
                        if ctx.kind() == InlineBlockKind::TableCell
                            && let Some(off) = content.find("[1]")
                        {
                            let slot = InlineBox::new(w, 18.0).align(InlineAlign::TextCenter);
                            out.push_box_replacing(off..off + 3, slot, el().key("tbl-pill").fill(PILL_BG));
                        }
                        out
                    })
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (520.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let cell0 = rt.elements().into_iter().find(|e| e.path.ends_with("/r0/c1")).expect("r0/c1");
    let pill0 = find_el(&rt, "tbl-pill").rect;
    assert!((pill0[2] - 96.0).abs() < 0.2);
    assert!(cell0.rect[2] >= 96.0, "table cell ({}) must fit 96pt inline pill", cell0.rect[2]);

    // Changing captured pill width without `on_inline_text_key` must never serve stale cached widths.
    rt.update(|s, tx| {
        s.pill_w = 180.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let cell1 = rt.elements().into_iter().find(|e| e.path.ends_with("/r0/c1")).expect("r0/c1 after resize");
    let pill1 = find_el(&rt, "tbl-pill").rect;
    assert!((pill1[2] - 180.0).abs() < 0.2);
    assert!(cell1.rect[2] >= 180.0, "table cell ({}) must widen to fit 180pt inline pill", cell1.rect[2]);
}

#[test]
fn streaming_memo_and_chunks_stay_cached_with_pure_and_keyed_hooks_and_invalidate_on_key_change() {
    struct StreamState {
        src: String,
        active: u32,
        calls: Rc<Cell<usize>>,
    }

    let mut initial: String = (0..32)
        .map(|i| format!("Settled paragraph {i} with citation [1].\n\n"))
        .collect();
    initial.push_str("Tail paragraph");
    let calls = Rc::new(Cell::new(0));

    let mut rt = Runtime::new(
        StreamState { src: initial, active: 1, calls: calls.clone() },
        |s: &StreamState, _| {
            let active = s.active;
            let calls = s.calls.clone();
            let md = Markdown::new(s.src.as_str())
                .streaming(true)
                .autolink(false)
                .reveal(0.0)
                .on_inline_text_key(active)
                .on_inline_text(move |ctx, content| {
                    calls.set(calls.get() + 1);
                    let mut out = InlineDecorations::new();
                    for run in ctx.plain_runs() {
                        if let Some(off) = content[run.clone()].find("[1]") {
                            let range = run.start + off..run.start + off + 3;
                            let slot = InlineBox::new(22.0, 16.0).align(InlineAlign::TextCenter);
                            let fill = if active == 1 { PILL_BG } else { ACCENT };
                            out.push_box_replacing(range, slot, el().key("c1").fill(fill));
                        }
                    }
                    out
                })
                .build(&Kit::neutral(true))
                .key("md");
            col().key("vp").w_full().h_full().scroll(ScrollSpec::stick_bottom()).child(md)
        },
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Appending to the open tail with unchanged key reuses the entire 32-block chunk (0 settled builds).
    reset_block_builds();
    reset_memo_lookups();
    calls.set(0);
    rt.update(|s, tx| {
        s.src.push_str(" growing");
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(block_builds(), 0, "settled 32-block chunk must not rebuild on tail append");
    assert_eq!(memo_lookups(), 1, "32 settled blocks must coalesce into 1 leaf chunk memo");
    assert_eq!(calls.get(), 1, "on_inline_text must run only for the growing tail block");

    // Flipping `on_inline_text_key` invalidates settled chunks and updates pill fill.
    let before_fill = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.ends_with("/b0/c1"))
        .expect("b0/c1")
        .fill;
    assert_eq!(before_fill, PILL_BG);

    rt.update(|s, tx| {
        s.active = 2;
        tx.instant();
    });
    rt.frame(2.0 / 60.0);
    let after_fill = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.ends_with("/b0/c1"))
        .expect("b0/c1 after key change")
        .fill;
    assert_eq!(after_fill, ACCENT, "changing on_inline_text_key must invalidate memoised pills");
}

#[test]
fn non_capturing_hook_memoises_settled_chunks_without_explicit_key() {
    let mut initial: String = (0..32)
        .map(|i| format!("Settled {i} [1].\n\n"))
        .collect();
    initial.push_str("Live tail");

    let mut rt = Runtime::new(
        initial,
        |s: &String, _| {
            let md = Markdown::new(s.as_str())
                .streaming(true)
                .autolink(false)
                .reveal(0.0)
                .on_inline_text(|ctx, content| {
                    let mut out = InlineDecorations::new();
                    for run in ctx.plain_runs() {
                        if let Some(off) = content[run.clone()].find("[1]") {
                            let slot = InlineBox::new(20.0, 16.0).align(InlineAlign::TextCenter);
                            out.push_box_replacing(run.start + off..run.start + off + 3, slot, el().key("p").fill(PILL_BG));
                        }
                    }
                    out
                })
                .build(&Kit::neutral(true))
                .key("md");
            col().w_full().h_full().child(md)
        },
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    reset_block_builds();
    reset_memo_lookups();
    rt.update(|s, tx| {
        s.push_str(" more");
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(block_builds(), 0, "non-capturing hook must keep settled 32-block chunk memoised");
    assert_eq!(memo_lookups(), 1);
}

#[test]
fn sanitization_drops_invalid_non_boundary_and_overlapping_entries_without_panicking() {
    let text_str = "Café [1][2] ok";
    let slot = InlineBox::new(16.0, 14.0);
    let mut raw = InlineDecorations::new();
    // Out of bounds, empty, inverted, and mid-UTF-8-char ('é' is bytes 3..5).
    raw.push_span(Span::new(0, 999))
        .push_span(Span::new(4, 4))
        .push_span(Span::new(4, 6))
        .push_span(Span::new(0, 5))
        .push_highlight(TextHighlight::new(4..6, HL_BG))
        .push_highlight(TextHighlight::new(6..9, HL_BG))
        // Overlapping replace: 6..9 wins over 7..12; non-overlapping 9..12 also accepted.
        .push_box_replacing(7..12, slot, el().key("overlap-loser"))
        .push_box_replacing(6..9, slot, el().key("first"))
        .push_box_replacing(9..12, slot, el().key("second"))
        // Invalid `Replace` (mid-char / empty / out-of-bounds).
        .push_box_replacing(4..6, slot, el().key("bad-utf8"))
        .push_box_replacing(5..5, slot, el().key("empty"))
        .push_box_replacing(0..99, slot, el().key("oob"))
        // `At` strictly inside accepted 6..9 is dropped; boundary `At(6)` and trailing `At(len)` stay.
        .push_box_at(7, slot, el().key("inside-replace"))
        .push_box_at(4, slot, el().key("bad-at-utf8"))
        .push_box_at(99, slot, el().key("oob-at"))
        .push_box_at(6, slot, el().key("at-boundary"))
        .push_box_at(text_str.len(), slot, el().key("at-end"));

    let resolved = resolve_decorations(raw, text_str, &[]).expect("valid entries remain");
    assert_eq!(resolved.spans.len(), 1);
    assert_eq!((resolved.spans[0].start, resolved.spans[0].end), (0, 5));
    assert_eq!(resolved.highlights.len(), 1);
    assert_eq!(resolved.highlights[0].range(), 6..9);

    let placements: Vec<InlineBoxPlacement> = resolved.boxes.iter().map(|b| b.placement().clone()).collect();
    assert_eq!(
        placements,
        vec![
            InlineBoxPlacement::Replace(6..9),
            InlineBoxPlacement::At(6),
            InlineBoxPlacement::Replace(9..12),
            InlineBoxPlacement::At(text_str.len()),
        ]
    );
}
#[test]
fn inline_text_ctx_alert_tracks_innermost_quote_across_block_kinds() {
    const SRC: &str = concat!(
        "Top para\n\n",
        "> Plain quote\n\n",
        "> [!NOTE]\n",
        "> Alert para\n",
        ">\n",
        "> ## Alert heading\n",
        ">\n",
        "> - Alert item\n",
        ">\n",
        "> | AH |\n",
        "> | --- |\n",
        "> | AC |\n",
        ">\n",
        "> > Nested plain\n",
        ">\n",
        "> After nested plain\n\n",
        "> Outer plain\n",
        ">\n",
        "> > [!WARNING]\n",
        "> > Nested warning\n",
        ">\n",
        "> After nested warning\n\n",
        "> [!TIP]\n",
        "> > [!CAUTION]\n",
        "> > Inner caution\n",
    );

    let seen: Rc<RefCell<Vec<(String, InlineBlockKind, bool, Option<AlertKind>)>>> = Rc::default();
    let mut rt = Runtime::new(
        Rc::clone(&seen),
        |s: &Rc<RefCell<Vec<(String, InlineBlockKind, bool, Option<AlertKind>)>>>, _: &mut Cx<_>| {
            let log = Rc::clone(s);
            col().w(500.0).child(
                Markdown::new(SRC)
                    .alerts(true)
                    .on_inline_text(move |ctx, content| {
                        log.borrow_mut().push((content.to_owned(), ctx.kind(), ctx.in_quote(), ctx.alert()));
                        InlineDecorations::new()
                    })
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (520.0, 900.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let list = seen.borrow();
    let expect = |text: &str, kind: InlineBlockKind, in_quote: bool, alert: Option<AlertKind>| {
        assert!(
            list.iter().any(|(t, k, q, a)| t == text && *k == kind && *q == in_quote && *a == alert),
            "expected ({text:?}, {kind:?}, in_quote={in_quote}, alert={alert:?}) in {list:?}",
        );
    };
    expect("Top para", InlineBlockKind::Paragraph, false, None);
    expect("Plain quote", InlineBlockKind::Paragraph, true, None);
    expect("Alert para", InlineBlockKind::Paragraph, true, Some(AlertKind::Note));
    expect("Alert heading", InlineBlockKind::Heading(2), true, Some(AlertKind::Note));
    expect("Alert item", InlineBlockKind::Paragraph, true, Some(AlertKind::Note));
    expect("AH", InlineBlockKind::TableHeader, true, Some(AlertKind::Note));
    expect("AC", InlineBlockKind::TableCell, true, Some(AlertKind::Note));
    expect("Nested plain", InlineBlockKind::Paragraph, true, None);
    expect("After nested plain", InlineBlockKind::Paragraph, true, Some(AlertKind::Note));
    expect("Outer plain", InlineBlockKind::Paragraph, true, None);
    expect("Nested warning", InlineBlockKind::Paragraph, true, Some(AlertKind::Warning));
    expect("After nested warning", InlineBlockKind::Paragraph, true, None);
    expect("Inner caution", InlineBlockKind::Paragraph, true, Some(AlertKind::Caution));
}

#[test]
fn alert_title_replaces_title_keeps_role_label_and_preserves_text() {
    const SRC: &str = "Before.\n\n> [!WARNING]\n> Watch the step.\n\nAfter.";
    let dialect = Dialect::new().alerts(true);

    let md_plain = Markdown::new(SRC).alerts(true);
    let md_custom = Markdown::new(SRC)
        .alerts(true)
        .alert_title(|title, _kind| row().key("custom-title").gap(8.0).child(el().key("alert-icon")).child(title));
    let plain_texts: Vec<String> = md_plain.rendered().texts().map(str::to_owned).collect();
    let custom_texts: Vec<String> = md_custom.rendered().texts().map(str::to_owned).collect();
    assert_eq!(plain_texts, custom_texts);
    assert_eq!(
        md_plain.rendered().find(SRC, "Watch", Case::Sensitive),
        md_custom.rendered().find(SRC, "Watch", Case::Sensitive),
    );
    assert_eq!(
        Markdown::find_with(SRC, "Warning", Case::Sensitive, dialect),
        Vec::<Vec<std::ops::Range<usize>>>::new(),
    );

    fn copy_all(mode: u8) -> (Option<String>, Vec<rune::ElementInfo>) {
        let mut rt = Runtime::new(
            mode,
            |m: &u8, _: &mut Cx<u8>| {
                let mut md = Markdown::new(SRC).alerts(true).selectable(true);
                md = match *m {
                    0 => md,
                    1 => md.alert_title(|title, kind| {
                        assert_eq!(kind, AlertKind::Warning);
                        row()
                            .key("custom-title")
                            .gap(8.0)
                            .items_center()
                            .child(el().key("alert-icon").w(12.0).h(12.0))
                            .child(title)
                    }),
                    _ => md.alert_title(|_title, kind| {
                        assert_eq!(kind, AlertKind::Warning);
                        text("Heads up").key("replaced-title")
                    }),
                };
                col().w(480.0).child(md.render(&MarkdownStyle::neutral(true)).key("md"))
            },
            (500.0, 300.0),
            Env::new(true, 1.0),
        );
        let clip = rune::clipboard::memory();
        rt.use_clipboard(&clip);
        rt.frame(0.0);
        rt.update(|_, tx| tx.select_all_text("md"));
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
        rt.frame(1.0 / 60.0);
        (clip.text().as_deref().map(String::clone), rt.elements())
    }

    let (plain_copy, plain_els) = copy_all(0);
    let (wrapped_copy, wrapped_els) = copy_all(1);
    let (replaced_copy, replaced_els) = copy_all(2);

    assert_eq!(plain_copy, wrapped_copy);
    assert_eq!(plain_copy, replaced_copy);
    assert!(plain_els.iter().all(|e| e.key.as_deref() != Some("custom-title")));

    for (els, title_key) in [(&wrapped_els, "custom-title"), (&replaced_els, "replaced-title")] {
        let note = els.iter().find(|e| e.role == "note").expect("alert keeps role=note");
        assert_eq!(note.label.as_deref(), Some("Warning"));
        let title = els.iter().find(|e| e.key.as_deref() == Some(title_key)).expect("custom title mounted");
        let body = els
            .iter()
            .find(|e| e.text.as_deref() == Some("Watch the step."))
            .expect("alert body mounted");
        assert!(title.rect[1] < body.rect[1], "title must sit above body: {:?} vs {:?}", title.rect, body.rect);
    }
    assert!(replaced_els.iter().all(|e| e.key.as_deref() != Some("alert-title")));
}

#[test]
fn alert_title_streaming_parity_and_cache_invalidation() {
    // 1. Unkeyed capturing closure updates immediately without being hidden by memoisation.
    struct Unkeyed {
        src: String,
        tag: u32,
        streaming: bool,
    }
    let mut rt = Runtime::new(
        Unkeyed { src: "> [!NOTE]\n> Body\n\nTail".to_owned(), tag: 1, streaming: false },
        |s: &Unkeyed, _: &mut Cx<Unkeyed>| {
            let tag = s.tag;
            col().w(480.0).child(
                Markdown::new(s.src.as_str())
                    .alerts(true)
                    .streaming(s.streaming)
                    .streaming_motion(false)
                    .alert_title(move |title, _| row().key(format!("t-{tag}")).child(title))
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (500.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let _ = find_el(&rt, "t-1");
    rt.update(|s, tx| { s.tag = 2; tx.instant(); });
    rt.frame(1.0 / 60.0);
    let _ = find_el(&rt, "t-2");
    rt.update(|s, tx| { s.streaming = true; s.tag = 3; tx.instant(); });
    rt.frame(1.0 / 60.0);
    let _ = find_el(&rt, "t-3");
    rt.update(|s, tx| { s.tag = 4; tx.instant(); });
    rt.frame(1.0 / 60.0);
    let _ = find_el(&rt, "t-4");

    // 2. Keyed closure stays memoised across streaming tail appends, invalidates on key change,
    // and never confuses distinct alert kinds sharing an identical body.
    struct Keyed {
        src: String,
        key: u32,
        calls: Rc<Cell<usize>>,
    }
    let calls = Rc::new(Cell::new(0));
    let mut krt = Runtime::new(
        Keyed { src: "> [!NOTE]\n> Same\n\nTail".to_owned(), key: 1, calls: Rc::clone(&calls) },
        |s: &Keyed, _: &mut Cx<Keyed>| {
            let key = s.key;
            let c = Rc::clone(&s.calls);
            col().w(480.0).child(
                Markdown::new(s.src.as_str())
                    .alerts(true)
                    .streaming(true)
                    .streaming_motion(false)
                    .alert_title_key(key)
                    .alert_title(move |title, kind| {
                        c.set(c.get() + 1);
                        row().key(format!("k-{key}-{}", kind.title())).child(title)
                    })
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (500.0, 300.0),
        Env::new(true, 1.0),
    );
    krt.frame(0.0);
    let _ = find_el(&krt, "k-1-Note");
    calls.set(0);
    krt.update(|s, tx| { s.src.push_str(" more"); tx.instant(); });
    krt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 0, "settled alert block should stay memoised when alert_title_key is unchanged");

    krt.update(|s, tx| { s.key = 2; tx.instant(); });
    krt.frame(1.0 / 60.0);
    let _ = find_el(&krt, "k-2-Note");
    assert_eq!(calls.get(), 1, "changing alert_title_key must rebuild the settled alert block");

    krt.update(|s, tx| { s.src = "> [!WARNING]\n> Same\n\nTail more".to_owned(); tx.instant(); });
    krt.frame(1.0 / 60.0);
    let _ = find_el(&krt, "k-2-Warning");

    // 3. Streamed document matches whole-document render once settled.
    let full = "> [!NOTE]\n> First line.\n>\n> - Item\n\n> Plain.\n\n> [!CAUTION]\n> Last line.\n";
    let snapshot = |rt: &Runtime<(String, bool)>| -> Vec<(Option<String>, &'static str, Option<String>, Option<String>)> {
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .map(|e| (e.key, e.role, e.label, e.text))
            .collect()
    };
    fn doc_view(s: &(String, bool), _: &mut Cx<(String, bool)>) -> El {
        col().w(480.0).child(
            Markdown::new(s.0.as_str())
                .alerts(true)
                .streaming(s.1)
                .streaming_motion(false)
                .alert_title_key(0u8)
                .alert_title(|title, kind| row().key(format!("hdr-{}", kind.title())).child(title))
                .render(&MarkdownStyle::neutral(true))
                .key("md"),
        )
    }
    let mut streamed = Runtime::new((String::new(), true), doc_view, (500.0, 400.0), Env::new(true, 1.0));
    for end in (1..=full.len()).step_by(5).chain(std::iter::once(full.len())) {
        if !full.is_char_boundary(end) { continue; }
        streamed.update(|s, tx| { s.0 = full[..end].to_owned(); tx.instant(); });
        streamed.frame(1.0 / 60.0);
    }
    streamed.update(|s, tx| { s.1 = false; tx.instant(); });
    streamed.frame(1.0 / 60.0);

    let mut whole = Runtime::new((full.to_owned(), false), doc_view, (500.0, 400.0), Env::new(true, 1.0));
    whole.frame(0.0);
    assert_eq!(snapshot(&streamed), snapshot(&whole));
}
