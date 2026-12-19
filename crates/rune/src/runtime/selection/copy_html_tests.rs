use super::*;
use crate::el::TextSpec;
use crate::{Color, Cx, El, Env, Link, Runtime, Span, col, rich};

fn color_runs_spec(lines: usize) -> TextSpec {
    let mut spec = TextSpec::new("AB\n".repeat(lines).into());
    spec.spans = (0..lines)
        .flat_map(|i| [
            Span::new(3 * i, 3 * i + 1).color(Color::BLACK),
            Span::new(3 * i + 1, 3 * i + 2).color(Color::WHITE),
        ])
        .collect();
    spec
}

#[test]
fn color_only_spans_do_not_rescan_spans_at_every_boundary() {
    let lines = 16_384;
    let spec = color_runs_spec(lines);
    let span_count = spec.spans.len();
    let (html, visits) = count_span_visits(|| inline_html(&spec, 0, spec.content.len()));
    assert_eq!(html, "AB<br>".repeat(lines));
    assert_eq!(
        visits, span_count,
        "paint-only spans should be visited once and skipped, not rescanned (got {visits} for {span_count} spans)",
    );
}

#[test]
fn overlapping_markup_spans_match_existing_html_byte_for_byte() {
    // Bytes: "0123456789" (0..10), "<&>\"\n" (10..15), "xy" (15..17), "é" (17..19), "あ" (19..22), "z" (22..23).
    let content = "0123456789<&>\"\nxyéあz".to_owned();
    let len = content.len();
    let mut spec = TextSpec::new(content.into());
    spec.spans = vec![
        // Overlapping bold (0..8), italic (4..12), mono (6..15), and a second bold (10..19).
        Span::new(0, 8).bold(),
        Span::new(4, 12).italic(),
        Span::new(6, 15).mono(),
        Span::new(10, 19).weight(700.0),
        // Non-bold weight below 600 and paint-only styling emit no markup.
        Span::new(0, len).weight(500.0),
        // Span covering multi-byte UTF-8 characters.
        Span::new(17, len).italic(),
    ].into();
    spec.cold.strikes = vec![(2, 10, None), (15, len as u32, Some(Color::BLACK))];
    // Non-URL link at index 0 shadows URL link at index 1 on their overlap (0..4).
    spec.cold.links = vec![
        Link::new(0..4, "chip-id"),
        Link::new(0..10, "https://example.com/?a=1&b=2"),
        Link::new(10..15, "mailto:hi@example.com"),
    ];

    let expected = concat!(
        "<strong>01</strong>",
        "<strong><s>23</s></strong>",
        "<a href=\"https://example.com/?a=1&amp;b=2\">",
        "<strong><em><s>45</s></em></strong>",
        "<strong><em><s><code>67</code></s></em></strong>",
        "<em><s><code>89</code></s></em>",
        "</a>",
        "<a href=\"mailto:hi@example.com\">",
        "<strong><em><code>&lt;&amp;</code></em></strong>",
        "<strong><code>&gt;&quot;<br></code></strong>",
        "</a>",
        "<strong><s>xy</s></strong>",
        "<strong><em><s>é</s></em></strong>",
        "<em><s>あz</s></em>",
    );
    let actual = inline_html(&spec, 0, len);
    assert_eq!(actual, expected);

    // Partial selection inside overlapping spans preserves outer active marks.
    let partial = inline_html(&spec, 5, 13);
    let expected_partial = concat!(
        "<a href=\"https://example.com/?a=1&amp;b=2\">",
        "<strong><em><s>5</s></em></strong>",
        "<strong><em><s><code>67</code></s></em></strong>",
        "<em><s><code>89</code></s></em>",
        "</a>",
        "<a href=\"mailto:hi@example.com\">",
        "<strong><em><code>&lt;&amp;</code></em></strong>",
        "<strong><code>&gt;</code></strong>",
        "</a>",
    );
    assert_eq!(partial, expected_partial);

    // Mid-character endpoint (byte 18 inside 2-byte 'é') matches original is_char_boundary semantics.
    spec.spans[3].end = 18;
    let expected_mid_char = concat!(
        "<strong>01</strong>",
        "<strong><s>23</s></strong>",
        "<a href=\"https://example.com/?a=1&amp;b=2\">",
        "<strong><em><s>45</s></em></strong>",
        "<strong><em><s><code>67</code></s></em></strong>",
        "<em><s><code>89</code></s></em>",
        "</a>",
        "<a href=\"mailto:hi@example.com\">",
        "<strong><em><code>&lt;&amp;</code></em></strong>",
        "<strong><code>&gt;&quot;<br></code></strong>",
        "</a>",
        "<strong><s>xy</s></strong>",
        "<em><s>éあz</s></em>",
    );
    assert_eq!(inline_html(&spec, 0, len), expected_mid_char);
}

#[test]
fn many_overlapping_markup_spans_sweep_linearly() {
    let n = 512;
    let content = "a".repeat(n + 4);
    let mut spec = TextSpec::new(content.into());
    let mut spans = Vec::with_capacity(n);
    for i in 0..n {
        let sp = match i % 3 {
            0 => Span::new(i, i + 4).bold(),
            1 => Span::new(i, i + 4).italic(),
            _ => Span::new(i, i + 4).mono(),
        };
        spans.push(sp);
    }
    spec.spans = spans.into();
    let span_count = spec.spans.len();
    let (html, visits) = count_span_visits(|| inline_html(&spec, 0, spec.content.len()));

    assert!(
        html.starts_with(
            "<strong>a</strong><strong><em>a</em></strong><strong><em><code>a</code></em></strong><strong><em><code>a</code></em></strong>",
        ),
        "unexpected prefix: {}",
        &html[..html.len().min(160)],
    );
    assert!(
        visits <= 3 * span_count,
        "overlapping markup spans should sweep linearly, not quadratically (got {visits} for {span_count} spans)",
    );
}

#[test]
fn base_style_redacted_uncopied_and_non_char_boundary_spans() {
    // Heading base weight (>= 600) suppresses <strong>; italic base suppresses <em>.
    let mut heading = TextSpec::new("Hello world".into());
    let mut st = heading.style;
    st.weight = 700.0;
    st.italic = true;
    heading.set_style(st);
    heading.spans = vec![
        Span::new(0, 5).bold(),
        Span::new(0, 11).italic(),
        Span::new(6, 11).mono(),
    ].into();
    let (html, visits) = count_span_visits(|| inline_html(&heading, 0, heading.content.len()));
    assert_eq!(html, "Hello <code>world</code>");
    assert!(visits <= 3 * heading.spans.len());

    // Paint-only spans inside a bold span add no extra boundaries.
    let mut painted_bold = TextSpec::new("abcdef".into());
    painted_bold.spans = vec![
        Span::new(0, 6).bold(),
        Span::new(0, 2).color(Color::BLACK),
        Span::new(2, 4).bg(Color::WHITE, 2.0),
        Span::new(4, 6).underline(Color::BLACK).size(16.0),
    ].into();
    let (html, visits) = count_span_visits(|| inline_html(&painted_bold, 0, painted_bold.content.len()));
    assert_eq!(html, "<strong>abcdef</strong>");
    assert!(visits <= painted_bold.spans.len() + 2);

    // Redacted text emits nothing.
    let mut secret = TextSpec::new("secret".into());
    secret.redacted = true;
    secret.spans = vec![Span::new(0, 6).bold()].into();
    assert_eq!(inline_html(&secret, 0, 6), "");

    // Uncopied slice inside a link does not split or close the link prematurely.
    let mut uncopied = TextSpec::new("ab_cd".into());
    uncopied.cold.uncopied = vec![(2, 3)];
    uncopied.cold.links = vec![Link::new(0..5, "https://example.com")];
    uncopied.spans = vec![Span::new(0, 2).bold(), Span::new(3, 5).bold()].into();
    assert_eq!(
        inline_html(&uncopied, 0, 5),
        "<a href=\"https://example.com\"><strong>ab</strong><strong>cd</strong></a>",
    );

    // Non-char-boundary span endpoints never panic or underflow.
    let mut utf8 = TextSpec::new("éé".into());
    utf8.spans = vec![Span::new(1, 3).bold(), Span::new(1, 4).italic()].into();
    assert_eq!(inline_html(&utf8, 0, utf8.content.len()), "éé");
}

#[test]
fn runtime_copy_html_matches_selectable_rich_text() {
    let lines = 64;
    let spans: Vec<Span> = (0..lines)
        .flat_map(|i| [
            Span::new(3 * i, 3 * i + 1).color(Color::BLACK),
            Span::new(3 * i + 1, 3 * i + 2).color(Color::WHITE),
        ])
        .collect();
    let span_count = spans.len();
    let content = "AB\n".repeat(lines);
    let state = (content, spans);

    fn view(s: &(String, Vec<Span>), _: &mut Cx<(String, Vec<Span>)>) -> El {
        col().size(200.0, 200.0).child(
            rich(s.0.clone(), s.1.clone())
                .key("doc")
                .by_line()
                .selectable(true),
        )
    }

    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("doc"));
    rt.frame(0.0);

    let (html, visits) = count_span_visits(|| rt.core().copy_html());
    assert_eq!(html.as_deref(), Some(format!("<p>{}</p>", "AB<br>".repeat(lines)).as_str()));
    assert_eq!(visits, span_count);
}

#[test]
fn a_copied_link_goes_where_its_href_says_and_never_to_a_file() {
    let html = |link: Link| {
        let mut spec = TextSpec::new("see docs".into());
        spec.cold.links = vec![link];
        inline_html(&spec, 0, 8)
    };
    assert_eq!(html(Link::new(4..8, "doc-7").href("https://example.com/7")), "see <a href=\"https://example.com/7\">docs</a>");
    assert_eq!(html(Link::new(4..8, "file:///etc/passwd")), "see docs");
    assert_eq!(html(Link::new(4..8, "javascript://%0aalert(1)")), "see docs");
    assert_eq!(html(Link::new(4..8, "https://example.com/ok").href("javascript:alert(1)")), "see docs");
    // Must not change: a web or mail id is the address; an opaque id is none.
    assert_eq!(html(Link::new(4..8, "https://example.com/d")), "see <a href=\"https://example.com/d\">docs</a>");
    assert_eq!(html(Link::new(4..8, "mailto:hi@example.com")), "see <a href=\"mailto:hi@example.com\">docs</a>");
    assert_eq!(html(Link::new(4..8, "doc-7")), "see docs");
}

#[test]
fn an_element_that_copies_its_own_text_gives_its_html_its_text_alone_or_by_default_the_drawn_html() {
    // 0: its own text and HTML; 1: its own text alone; 2: no provider (the drawn text); 3: its own
    // text with no HTML of its own (the drawn HTML, as before).
    fn view(s: &u8, _: &mut Cx<u8>) -> El {
        let texts = || [crate::text("Alpha").selectable(true), crate::text("Beta").selectable(true)];
        let group = col().key("doc").size(200.0, 200.0).selection_group(true).children(texts());
        match *s {
            0 => group.selection_copy(|_| Some("own".to_owned())).selection_copy_html(|sel| Some(format!("<table><tr><td>{}</td></tr></table>", sel.texts().len()))),
            1 => group.selection_copy(|_| Some("own".to_owned())).selection_copy_html(|_| None),
            3 => group.selection_copy(|_| Some("own".to_owned())),
            _ => group,
        }
    }
    let copy = |which: u8| {
        let mut rt = Runtime::new(which, view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|_, tx| tx.select_all_text("doc"));
        rt.frame(0.0);
        rt.copy_content()
    };
    assert_eq!(copy(0), Some(("own".to_owned(), Some("<table><tr><td>2</td></tr></table>".to_owned()))));
    assert_eq!(copy(1), Some(("own".to_owned(), None)), "its text alone, as it asks");
    let (text, html) = copy(3).unwrap();
    assert_eq!(text, "own");
    assert!(html.is_some_and(|h| h.contains("Alpha") && h.contains("Beta")), "no HTML of its own: the drawn HTML, as before");
    let (text, html) = copy(2).unwrap();
    assert_eq!(text, "Alpha\nBeta");
    assert!(html.is_some_and(|h| h.contains("Alpha") && h.contains("Beta")), "no provider: the drawn text and its HTML, as before");
}

#[test]
fn double_strike_emits_s_tag_and_double_underline_keeps_plain_and_html_clean() {
    let mut spec = TextSpec::new("old total ok".into());
    spec.spans = vec![Span::new(0, 3).bold(), Span::new(4, 9).italic()].into();
    spec.cold.double_strikes = vec![(0, 3, Some(Color::BLACK))];
    spec.cold.double_underlines = vec![(4, 9, Some(Color::WHITE))];
    assert_eq!(
        inline_html(&spec, 0, spec.content.len()),
        "<strong><s>old</s></strong> <em>total</em> ok",
    );
    // Partial selection inside double-struck bold range retains both outer marks.
    assert_eq!(inline_html(&spec, 1, 6), "<strong><s>ld</s></strong> <em>to</em>");
    // Plain text copy is untouched.
    assert_eq!(spec.copy_slice(0, spec.content.len() as u32).as_deref(), Some("old total ok"));

    // End-to-end runtime copy with text_case + bidi isolate + single & double strikes.
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("doc").size(300.0, 100.0).selection_group(true).child(
            rich("İ old total", vec![Span::new(3, 6).italic()])
                .selectable(true)
                .text_case(crate::TextCase::Lowercase)
                .isolate(7..12, crate::Direction::Ltr)
                .double_strike(3, 6, None)
                .double_underline(7, 12, None),
        )
    }
    let mut rt = Runtime::new((), view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("doc"));
    rt.frame(0.0);
    let (plain, html) = rt.copy_content().expect("selection copied");
    assert_eq!(plain, "İ old total");
    assert_eq!(html.as_deref(), Some("<p>İ <em><s>old</s></em> total</p>"));
}

#[test]
fn copy_html_emits_blockquote_hr_table_sections_and_task_checkboxes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("doc").size(400.0, 400.0).selection_group(true)
            .child(col().role("blockquote").child(crate::text("Quoted").selectable(true)))
            .child(crate::el().role("separator").size(200.0, 1.0))
            .child(
                col().role("table")
                    .child(crate::row().role("row").child(crate::el().role("columnheader").child(crate::text("H").selectable(true))))
                    .child(crate::row().role("row").child(crate::el().role("cell").child(crate::text("B").selectable(true)))),
            )
            .child(
                col().role("table")
                    .child(
                        crate::row().role("row")
                            .child(crate::el().role("rowheader").child(crate::text("K").selectable(true)))
                            .child(crate::el().role("cell").child(crate::text("V").selectable(true))),
                    ),
            )
            .child(
                col().role("list")
                    .child(crate::row().role("checkbox").checked(true).child(crate::text("Done").selectable(true)))
                    .child(crate::row().role("checkbox").checked(false).child(crate::text("Todo").selectable(true)))
                    .child(crate::row().role("checkbox").checked_mixed().child(crate::text("Half").selectable(true))),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("doc"));
    rt.frame(0.0);
    let (_, html) = rt.copy_content().expect("selection copied");
    let html = html.expect("html payload");
    assert!(html.contains("<blockquote>Quoted</blockquote>"), "{html}");
    assert!(html.contains("</blockquote><hr><table>"), "{html}");
    assert!(html.contains("<table><thead><tr><th>H</th></tr></thead><tbody><tr><td>B</td></tr></tbody></table>"), "{html}");
    assert!(html.contains("<table><tbody><tr><th>K</th><td>V</td></tr></tbody></table>"), "{html}");
    assert!(html.contains("<input type=\"checkbox\" checked disabled> Done"), "{html}");
    assert!(html.contains("<input type=\"checkbox\" disabled> Todo"), "{html}");
    assert!(html.contains("<input type=\"checkbox\" disabled aria-checked=\"mixed\"> Half"), "{html}");
}

#[test]
fn selection_copy_html_works_without_selection_copy_and_respects_nearest_provider() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    #[derive(Clone, Copy)]
    enum Mode {
        HtmlOnly,
        Passthrough,
        HtmlNone,
        DeclineCopy,
        NestedInnerHtml,
    }
    struct App {
        mode: Mode,
        paths: Rc<RefCell<Vec<String>>>,
        html_calls: Rc<Cell<usize>>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let paths = s.paths.clone();
        let calls = s.html_calls.clone();
        let record_html = move |sel: &crate::TextSelection| {
            calls.set(calls.get() + 1);
            *paths.borrow_mut() = sel.texts().iter().map(|t| t.path().to_owned()).collect();
            Some(format!("<div>{}</div>", sel.text()))
        };
        let kids = [
            crate::text("Alpha").key("a").selectable(true),
            crate::text("Beta").key("b").selectable(true),
        ];
        match s.mode {
            Mode::HtmlOnly => col()
                .key("doc")
                .size(200.0, 200.0)
                .selection_group(true)
                .children(kids)
                .selection_copy_html(record_html),
            Mode::Passthrough => col()
                .key("doc")
                .size(200.0, 200.0)
                .selection_group(true)
                .children(kids)
                .selection_copy(|sel| Some(sel.text().to_owned()))
                .selection_copy_html(record_html),
            Mode::HtmlNone => col()
                .key("doc")
                .size(200.0, 200.0)
                .selection_group(true)
                .children(kids)
                .selection_copy_html(|_| None),
            Mode::DeclineCopy => col()
                .key("doc")
                .size(200.0, 200.0)
                .selection_group(true)
                .children(kids)
                .selection_copy(|_| None)
                .selection_copy_html(record_html),
            Mode::NestedInnerHtml => col()
                .key("outer")
                .size(200.0, 200.0)
                .selection_copy(|_| Some("OUTER".to_owned()))
                .child(
                    col()
                        .key("doc")
                        .selection_group(true)
                        .children(kids)
                        .selection_copy_html(record_html),
                ),
        }
    }
    let run = |mode: Mode| {
        let paths = Rc::new(RefCell::new(Vec::new()));
        let html_calls = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            App { mode, paths: paths.clone(), html_calls: html_calls.clone() },
            view,
            (200.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.select_all_text("doc"));
        rt.frame(0.0);
        let copied = rt.copy_content();
        (copied, paths.borrow().clone(), html_calls.get())
    };

    let (only, only_paths, _) = run(Mode::HtmlOnly);
    let (pass, pass_paths, _) = run(Mode::Passthrough);
    assert_eq!(only, pass);
    assert_eq!(only, Some(("Alpha\nBeta".to_owned(), Some("<div>Alpha\nBeta</div>".to_owned()))));
    assert_eq!(only_paths, pass_paths);
    assert_eq!(only_paths, vec!["a", "b"]);

    let (none_html, _, _) = run(Mode::HtmlNone);
    assert_eq!(none_html, Some(("Alpha\nBeta".to_owned(), None)));

    let (declined, _, calls) = run(Mode::DeclineCopy);
    assert_eq!(calls, 0, "declining selection_copy must skip paired selection_copy_html");
    let (d_text, d_html) = declined.expect("drawn fallback");
    assert_eq!(d_text, "Alpha\nBeta");
    assert!(d_html.is_some_and(|h| h.contains("Alpha") && h.contains("Beta")));

    let (nested, nested_paths, _) = run(Mode::NestedInnerHtml);
    assert_eq!(nested, Some(("Alpha\nBeta".to_owned(), Some("<div>Alpha\nBeta</div>".to_owned()))));
    assert_eq!(nested_paths, vec!["a", "b"]);
}

#[test]
fn selection_copy_html_alone_excludes_secure_descendants() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    struct App {
        secure_only: bool,
        paths: Rc<RefCell<Vec<String>>>,
        calls: Rc<Cell<usize>>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let paths = s.paths.clone();
        let calls = s.calls.clone();
        let mut group = col()
            .key("doc")
            .size(200.0, 200.0)
            .selection_group(true)
            .selection_copy_html(move |sel| {
                calls.set(calls.get() + 1);
                *paths.borrow_mut() = sel.texts().iter().map(|t| t.path().to_owned()).collect();
                Some(format!("<div>{}</div>", sel.text()))
            });
        if !s.secure_only {
            group = group.child(crate::text("Alpha").key("a").selectable(true));
        }
        group = group
            .child(crate::text("SecretDirect").key("s1").selectable(true).secure())
            .child(col().secure().child(crate::text("SecretNested").key("s2").selectable(true)));
        if !s.secure_only {
            group = group.child(crate::text("Beta").key("b").selectable(true));
        }
        group
    }
    let run = |secure_only: bool| {
        let paths = Rc::new(RefCell::new(Vec::new()));
        let calls = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            App { secure_only, paths: paths.clone(), calls: calls.clone() },
            view,
            (200.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.select_all_text("doc"));
        rt.frame(0.0);
        (rt.copy_content(), paths.borrow().clone(), calls.get())
    };

    let (mixed, mixed_paths, mixed_calls) = run(false);
    assert_eq!(mixed_calls, 1);
    assert_eq!(mixed, Some(("Alpha\nBeta".to_owned(), Some("<div>Alpha\nBeta</div>".to_owned()))));
    assert_eq!(mixed_paths, vec!["a", "b"]);

    let (only_secure, secure_paths, secure_calls) = run(true);
    assert_eq!(only_secure, None);
    assert_eq!(secure_calls, 0);
    assert!(secure_paths.is_empty());
}

#[test]
fn selection_copy_html_alone_handles_virtual_host_and_inner_doc_copy_precedence() {
    use std::cell::RefCell;
    use std::rc::Rc;
    use crate::{
        GrowthSpec, ScrollSpec, SelectionCopyBudget, SelectionCopyStep, TextStyle,
        VirtualSelectionEndpoint, text,
    };

    struct App {
        passthrough: bool,
        doc_copy: bool,
        paths: Rc<RefCell<Vec<String>>>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let doc_copy = s.doc_copy;
        let mut list = col()
            .key("list")
            .w_full()
            .growth(GrowthSpec::default())
            .selection_group(true)
            .virtual_rows(
                20,
                60.0,
                |_: &App, i| format!("r{i}").into(),
                move |_, i| {
                    let row = text(format!("item {i}")).font(style).w(140.0).h(60.0).selectable(true);
                    if doc_copy && i == 0 {
                        row.selection_copy_html(|sel| Some(format!("<i>{}</i>", sel.text())))
                    } else {
                        row
                    }
                },
            );
        if doc_copy {
            list = list.virtual_document_copy(1, |_| Some("DOC".to_owned()));
        } else {
            let paths = s.paths.clone();
            if s.passthrough {
                list = list.selection_copy(|sel| Some(sel.text().to_owned()));
            }
            list = list.selection_copy_html(move |sel| {
                *paths.borrow_mut() = sel.texts().iter().map(|t| t.path().to_owned()).collect();
                Some(format!("<pre>{}</pre>", sel.text()))
            });
        }
        col().key("root").size(160.0, 140.0).child(
            col()
                .key("scroll")
                .size(160.0, 140.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }
    let finish_incremental = |rt: &Runtime<App>| {
        let mut job = rt.begin_selection_copy().expect("copy job");
        for _ in 0..200 {
            match rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(4)) {
                SelectionCopyStep::Pending(_) => {}
                SelectionCopyStep::Complete(res) => {
                    return (res.text().to_owned(), res.html().map(str::to_owned));
                }
                SelectionCopyStep::Invalidated(why) => panic!("unexpected invalidation: {why:?}"),
            }
        }
        panic!("incremental copy did not complete");
    };
    let run_pair = |passthrough: bool| {
        let paths = Rc::new(RefCell::new(Vec::new()));
        let mut rt = Runtime::new(
            App { passthrough, doc_copy: false, paths: paths.clone() },
            view,
            (160.0, 140.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.select_all_text("list"));
        rt.frame(0.0);
        let sync_all = rt.copy_content().expect("sync select-all");
        let all_paths = paths.borrow().clone();
        let inc_all = finish_incremental(&rt);
        assert_eq!(sync_all, inc_all);

        let lp = "root/scroll/list";
        assert!(rt.set_virtual_selection(
            VirtualSelectionEndpoint::new(lp, "r1", "", 0),
            VirtualSelectionEndpoint::new(lp, "r15", "", 4),
        ));
        let sync_host = rt.copy_content().expect("sync host copy");
        let host_paths = paths.borrow().clone();
        let inc_host = finish_incremental(&rt);
        assert_eq!(sync_host, inc_host);
        (sync_all, all_paths, sync_host, host_paths)
    };

    let only = run_pair(false);
    let pass = run_pair(true);
    assert_eq!(only, pass);
    assert_eq!(only.1.first().map(String::as_str), Some("r0"));
    assert_eq!(only.1.last().map(String::as_str), Some("r19"));
    assert_eq!(only.3.first().map(String::as_str), Some("r1"));

    // Inner mounted HTML-only provider takes precedence over outer virtual_document_copy.
    let mut rt = Runtime::new(
        App { passthrough: false, doc_copy: true, paths: Rc::new(RefCell::new(Vec::new())) },
        view,
        (160.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let lp = "root/scroll/list";
    assert!(rt.set_virtual_selection(
        VirtualSelectionEndpoint::new(lp, "r0", "", 0),
        VirtualSelectionEndpoint::new(lp, "r0", "", 4),
    ));
    assert_eq!(rt.copy_content(), Some(("item".to_owned(), Some("<i>item</i>".to_owned()))));
    assert!(rt.set_virtual_selection(
        VirtualSelectionEndpoint::new(lp, "r0", "", 0),
        VirtualSelectionEndpoint::new(lp, "r1", "", 4),
    ));
    assert_eq!(rt.copy_content(), Some(("DOC".to_owned(), None)));
}
