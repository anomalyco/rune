//! CommonMark, GFM, offset-validity, entity, and adversarial linear-time tests for
//! `rune-markdown`.

use std::borrow::Cow;
use std::ops::Range;

use rune_markdown::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, LinkType, MAX_NESTING_DEPTH,
    Options, Parser, Tag, TagEnd,
};

fn parse_checked(src: &str, opts: Options) -> Vec<(Event<'_>, Range<usize>)> {
    let events: Vec<_> = Parser::new_ext(src, opts).into_offset_iter().collect();
    let mut stack: Vec<TagEnd> = Vec::new();
    for (ev, range) in &events {
        assert!(
            range.start <= range.end && range.end <= src.len(),
            "out-of-bounds range {range:?} (len {}) for {ev:?}",
            src.len(),
        );
        assert!(
            src.is_char_boundary(range.start) && src.is_char_boundary(range.end),
            "non-char-boundary range {range:?} for {ev:?}",
        );
        match ev {
            Event::Start(tag) => stack.push(tag.to_end()),
            Event::End(end) => {
                let expected = stack.pop();
                assert_eq!(expected, Some(*end), "mismatched End({end:?}) in {events:?}");
            }
            _ => {}
        }
    }
    assert!(stack.is_empty(), "unclosed tags {stack:?} in {events:?}");
    events
}

fn events_only(src: &str, opts: Options) -> Vec<Event<'_>> {
    parse_checked(src, opts).into_iter().map(|(e, _)| e).collect()
}

fn plain_text(events: &[Event<'_>]) -> String {
    let mut out = String::new();
    for ev in events {
        match ev {
            Event::Text(s) | Event::Code(s) => out.push_str(s),
            Event::SoftBreak => out.push(' '),
            Event::HardBreak => out.push('\n'),
            _ => {}
        }
    }
    out
}

fn kit_opts() -> Options {
    Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS
}

#[test]
fn atx_and_setext_headings() {
    let src = "# One\n## Two ##\n### Three###\n#### Four\n##### Five\n###### Six\n####### Not\n";
    let evs = events_only(src, Options::empty());
    let levels: Vec<_> = evs
        .iter()
        .filter_map(|e| match e {
            Event::Start(Tag::Heading { level, .. }) => Some(*level),
            _ => None,
        })
        .collect();
    assert_eq!(
        levels,
        vec![
            HeadingLevel::H1,
            HeadingLevel::H2,
            HeadingLevel::H3,
            HeadingLevel::H4,
            HeadingLevel::H5,
            HeadingLevel::H6,
        ]
    );
    assert!(evs.iter().any(|e| matches!(e, Event::Text(t) if t == "Two")));
    assert!(evs.iter().any(|e| matches!(e, Event::Text(t) if t == "Three###")));
    assert!(evs.iter().any(|e| matches!(e, Event::Text(t) if t == "####### Not")));

    let setext = "Title\n=====\n\nSub\n---\n";
    let sevs = events_only(setext, Options::empty());
    assert!(matches!(
        sevs.as_slice(),
        [
            Event::Start(Tag::Heading { level: HeadingLevel::H1, .. }),
            Event::Text(t1),
            Event::End(TagEnd::Heading(HeadingLevel::H1)),
            Event::Start(Tag::Heading { level: HeadingLevel::H2, .. }),
            Event::Text(t2),
            Event::End(TagEnd::Heading(HeadingLevel::H2)),
        ] if t1 == "Title" && t2 == "Sub"
    ));

    let attrs = events_only("# Intro {#intro .lead data-k=\"v\"}\n", Options::ENABLE_HEADING_ATTRIBUTES);
    assert!(matches!(
        &attrs[0],
        Event::Start(Tag::Heading { level: HeadingLevel::H1, id: Some(id), classes, attrs })
            if id == "intro"
                && classes.len() == 1
                && classes[0] == "lead"
                && attrs.len() == 1
                && attrs[0].0 == "data-k"
                && attrs[0].1.as_deref() == Some("v")
    ));
}

#[test]
fn fenced_and_indented_code_blocks() {
    let src = "```rust,ignore\nfn main() {}\n```\n\n~~~\ntilde\n~~~\n\n    ind1\n    ind2\n\n";
    let pairs = parse_checked(src, Options::empty());
    let (ev0, r0) = &pairs[0];
    assert!(matches!(ev0, Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(i))) if i == "rust,ignore"));
    assert!(src[r0.clone()].trim_end().ends_with("```"));

    let unclosed = "```python\nprint(1)";
    let up = parse_checked(unclosed, Options::empty());
    assert!(!unclosed[up[0].1.clone()].trim_end().ends_with("```"));
    assert!(matches!(&up[1].0, Event::Text(t) if t == "print(1)"));

    let indented_lines: Vec<_> = pairs
        .iter()
        .filter_map(|(e, _)| match e {
            Event::Text(t) if t.starts_with("ind") => Some(t.as_ref()),
            _ => None,
        })
        .collect();
    assert_eq!(indented_lines, vec!["ind1\n", "ind2\n"]);
}

#[test]
fn lists_tight_loose_nested_and_interrupts() {
    let tight = events_only("- a\n- b\n", Options::empty());
    assert!(!tight.iter().any(|e| matches!(e, Event::Start(Tag::Paragraph))));

    let loose = events_only("- a\n\n- b\n", Options::empty());
    let para_count = loose.iter().filter(|e| matches!(e, Event::Start(Tag::Paragraph))).count();
    assert_eq!(para_count, 2);

    let ordered = events_only("3. third\n4. fourth\n", Options::empty());
    assert!(matches!(ordered[0], Event::Start(Tag::List(Some(3)))));
    assert!(matches!(ordered.last(), Some(Event::End(TagEnd::List(true)))));

    // CommonMark §5.2: only ordered lists starting at 1 may interrupt a paragraph.
    let no_int = events_only("Heading\n4. item\n", Options::empty());
    assert!(!no_int.iter().any(|e| matches!(e, Event::Start(Tag::List(_)))));

    let yes_int = events_only("Heading\n1. item\n", Options::empty());
    assert!(yes_int.iter().any(|e| matches!(e, Event::Start(Tag::List(Some(1))))));

    // Different bullet delimiters begin a new list.
    let split = events_only("- a\n* b\n", Options::empty());
    let lists = split.iter().filter(|e| matches!(e, Event::Start(Tag::List(None)))).count();
    assert_eq!(lists, 2);

    // Nested list with inner blank line leaves outer list tight.
    let nested = events_only("- a\n  - b\n\n  - c\n- d\n", Options::empty());
    let lists = nested.iter().filter(|e| matches!(e, Event::Start(Tag::List(None)))).count();
    assert_eq!(lists, 2);
}

#[test]
fn blockquotes_lazy_and_alerts() {
    let lazy = events_only("> line one\nlazy two\n", Options::empty());
    assert_eq!(plain_text(&lazy), "line one lazy two");
    let quotes = lazy.iter().filter(|e| matches!(e, Event::Start(Tag::BlockQuote(None)))).count();
    assert_eq!(quotes, 1);

    let alert = events_only("> [!WARNING]\n> watch out\n", Options::ENABLE_GFM);
    assert!(matches!(alert[0], Event::Start(Tag::BlockQuote(Some(BlockQuoteKind::Warning)))));
    assert_eq!(plain_text(&alert), "watch out");

    let no_alert = events_only("> [!WARNING]\n> plain\n", Options::empty());
    assert!(matches!(no_alert[0], Event::Start(Tag::BlockQuote(None))));
}

#[test]
fn gfm_tables_strikethrough_tasklists_and_autolinks() {
    let tbl = "| L | C | R | N |\n| :--- | :---: | ---: | --- |\n| 1 | `a\\|b` |\n| x | y | z | w | extra |\n";
    let pairs = parse_checked(tbl, kit_opts());
    let evs: Vec<_> = pairs.iter().map(|(e, _)| e.clone()).collect();
    assert!(matches!(
        &evs[0],
        Event::Start(Tag::Table(a))
            if a.as_slice() == [Alignment::Left, Alignment::Center, Alignment::Right, Alignment::None]
    ));
    // Short row padded to 4 cells, long row truncated to 4 cells; 4 head + 8 body = 12 cells.
    let cell_count = evs.iter().filter(|e| matches!(e, Event::Start(Tag::TableCell))).count();
    assert_eq!(cell_count, 12);
    assert!(evs.iter().any(|e| matches!(e, Event::Code(c) if c == "a|b")));
    assert!(!evs.iter().any(|e| matches!(e, Event::Text(t) if t == "extra")));

    let strike = events_only("~~gone~~ and ~one~ and ~~~raw~~~", Options::ENABLE_STRIKETHROUGH);
    let strikes = strike.iter().filter(|e| matches!(e, Event::Start(Tag::Strikethrough))).count();
    assert_eq!(strikes, 2);
    assert!(strike.iter().any(|e| matches!(e, Event::Text(t) if t.contains("~~~raw~~~"))));

    let tasks = parse_checked("- [ ] todo\n- [x] done\n- [X] upper\n- [~] active\n", kit_opts());
    let markers: Vec<_> = tasks
        .iter()
        .filter_map(|(e, r)| match e {
            Event::TaskListMarker(done) => Some((*done, tasks_src_slice(r))),
            _ => None,
        })
        .collect();
    assert_eq!(markers, vec![(false, "[ ]"), (true, "[x]"), (true, "[X]")]);

    // Bare URLs stay off under kit_opts (rune-kit-core handles them itself).
    let no_bare = events_only("see https://example.com today", kit_opts());
    assert!(!no_bare.iter().any(|e| matches!(e, Event::Start(Tag::Link { .. }))));

    let bare = events_only(
        "see (https://en.wikipedia.org/wiki/Rust_(lang)), and www.example.org!",
        Options::ENABLE_AUTOLINKS,
    );
    let urls: Vec<_> = bare
        .iter()
        .filter_map(|e| match e {
            Event::Start(Tag::Link { link_type: LinkType::Autolink, dest_url, .. }) => {
                Some(dest_url.as_ref())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        urls,
        vec![
            "https://en.wikipedia.org/wiki/Rust_(lang)",
            "http://www.example.org",
        ]
    );
}

fn tasks_src_slice(r: &Range<usize>) -> &'static str {
    &"- [ ] todo\n- [x] done\n- [X] upper\n- [~] active\n"[r.clone()]
}

#[test]
fn links_images_refdefs_and_autolinks() {
    let src = "[first]: https://a.example \"Title A\"\n[FIRST]: https://ignored.example\n\n\
               [inline](https://i.example/a_(b) 'hi'), [full][first], [first][], [FIRST], \
               ![alt](img.png \"pic\"), <https://auto.example>, <user@example.com>\n";
    let parser = Parser::new(src);
    // Reference definitions must be readable before consuming events.
    assert_eq!(parser.reference_definitions().len(), 1);
    let def = parser.reference_definitions().get("First").expect("def");
    assert_eq!(def.dest, "https://a.example");
    assert_eq!(def.title.as_deref(), Some("Title A"));

    let evs: Vec<_> = parser.collect();
    let links: Vec<_> = evs
        .iter()
        .filter_map(|e| match e {
            Event::Start(Tag::Link { link_type, dest_url, title, .. }) => {
                Some((*link_type, dest_url.as_ref(), title.as_ref()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        links,
        vec![
            (LinkType::Inline, "https://i.example/a_(b)", "hi"),
            (LinkType::Reference, "https://a.example", "Title A"),
            (LinkType::Collapsed, "https://a.example", "Title A"),
            (LinkType::Shortcut, "https://a.example", "Title A"),
            (LinkType::Autolink, "https://auto.example", ""),
            (LinkType::Email, "user@example.com", ""),
        ]
    );
    assert!(evs.iter().any(|e| matches!(
        e,
        Event::Start(Tag::Image { dest_url, title, .. }) if dest_url == "img.png" && title == "pic"
    )));

    // Refdef immediately before `---` yields a thematic break, not a Setext heading.
    let ref_hr = events_only("[x]: /u\n---\n", Options::empty());
    assert_eq!(ref_hr, vec![Event::Rule]);
}

#[test]
fn emphasis_nesting_and_intraword_rules() {
    let evs = events_only("***both*** and *a **b*** and foo_bar_baz and foo*bar*baz", Options::empty());
    assert!(matches!(
        &evs[..6],
        [
            Event::Start(Tag::Paragraph),
            Event::Start(Tag::Emphasis),
            Event::Start(Tag::Strong),
            Event::Text(t),
            Event::End(TagEnd::Strong),
            Event::End(TagEnd::Emphasis),
        ] if t == "both"
    ));
    let em_count = evs.iter().filter(|e| matches!(e, Event::Start(Tag::Emphasis))).count();
    let strong_count = evs.iter().filter(|e| matches!(e, Event::Start(Tag::Strong))).count();
    // `both`, `a **b**`, and `foo*bar*baz` (NOT `foo_bar_baz`).
    assert_eq!(em_count, 3);
    assert_eq!(strong_count, 2);

    // Links cannot contain links.
    let nested_link = events_only("[outer [inner](https://b.example)](https://a.example)", Options::empty());
    let link_urls: Vec<_> = nested_link
        .iter()
        .filter_map(|e| match e {
            Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.as_ref()),
            _ => None,
        })
        .collect();
    assert_eq!(link_urls, vec!["https://b.example"]);
}

#[test]
fn autolinks_inside_links_do_not_nest() {
    fn assert_no_nested_links(src: &str) -> Vec<Event<'_>> {
        let evs = events_only(src, Options::empty());
        let mut depth = 0usize;
        for ev in &evs {
            match ev {
                Event::Start(Tag::Link { .. }) => {
                    assert_eq!(depth, 0, "nested Tag::Link in {src:?}: {evs:?}");
                    depth += 1;
                }
                Event::End(TagEnd::Link) => depth -= 1,
                _ => {}
            }
        }
        assert_eq!(depth, 0);
        evs
    }

    // URI and email autolinks invalidate enclosing link brackets (CommonMark §6.3).
    let uri = assert_no_nested_links("[foo <https://example.com>](/url)");
    let uri_links: Vec<_> = uri
        .iter()
        .filter_map(|e| match e {
            Event::Start(Tag::Link { link_type, dest_url, .. }) => Some((*link_type, dest_url.as_ref())),
            _ => None,
        })
        .collect();
    assert_eq!(uri_links, [(LinkType::Autolink, "https://example.com")]);

    let email = assert_no_nested_links("[foo <a@b.com>](/url)");
    let email_links: Vec<_> = email
        .iter()
        .filter_map(|e| match e {
            Event::Start(Tag::Link { link_type, dest_url, .. }) => Some((*link_type, dest_url.as_ref())),
            _ => None,
        })
        .collect();
    assert_eq!(email_links, [(LinkType::Email, "a@b.com")]);

    // Images may still contain autolinks (CommonMark §6.4).
    let img = assert_no_nested_links("![alt <https://example.com>](/img.png)");
    assert!(img.iter().any(|e| matches!(e, Event::Start(Tag::Image { dest_url, .. }) if dest_url == "/img.png")));
    assert!(img.iter().any(|e| matches!(e, Event::Start(Tag::Link { dest_url, .. }) if dest_url == "https://example.com")));

    // A link wrapping an image that contains an autolink stays flat (no nested Tag::Link).
    let wrapped = assert_no_nested_links("[foo ![bar <https://example.com>](/img.png)](/url)");
    assert!(wrapped.iter().any(|e| matches!(e, Event::Start(Tag::Image { dest_url, .. }) if dest_url == "/img.png")));
    assert_eq!(
        wrapped
            .iter()
            .filter_map(|e| match e {
                Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.as_ref()),
                _ => None,
            })
            .collect::<Vec<_>>(),
        ["https://example.com"]
    );
}

#[test]
fn entities_escapes_breaks_code_spans_and_math() {
    let src = "&amp; &lt; &gt; &quot; &copy; &mdash; &#123; &#x1F600; &#0; &#xD800; &nope;";
    let text = plain_text(&events_only(src, Options::empty()));
    assert_eq!(text, "& < > \" \u{00A9} \u{2014} { \u{1F600} \u{FFFD} \u{FFFD} &nope;");

    // Zero-copy borrowing on plain text and escaped ASCII punctuation.
    let esc = parse_checked("a \\* b", Options::empty());
    assert!(matches!(&esc[1], (Event::Text(Cow::Borrowed("a ")), r) if *r == (0..2)));
    assert!(matches!(&esc[2], (Event::Text(Cow::Borrowed("*")), r) if *r == (3..4)));

    // Backslash and two-space hard breaks, plus multi-backtick code span stripping.
    let brk = events_only("a  \nb\\\nc\n`` `x` ``", Options::empty());
    let hard = brk.iter().filter(|e| matches!(e, Event::HardBreak)).count();
    let soft = brk.iter().filter(|e| matches!(e, Event::SoftBreak)).count();
    assert_eq!(hard, 2);
    assert_eq!(soft, 1);
    assert!(brk.iter().any(|e| matches!(e, Event::Code(c) if c == "`x`")));

    // Math is off by default and active when ENABLE_MATH is set.
    let m_off = events_only("$x$ and $$y^2$$", Options::empty());
    assert!(!m_off.iter().any(|e| matches!(e, Event::InlineMath(_) | Event::DisplayMath(_))));
    let m_on = events_only("$x$ and $$y^2$$", Options::ENABLE_MATH);
    assert!(m_on.iter().any(|e| matches!(e, Event::InlineMath(s) if s == "x")));
    assert!(m_on.iter().any(|e| matches!(e, Event::DisplayMath(s) if s == "y^2")));
}

#[test]
fn footnotes_html_utf8_and_crlf_offsets() {
    let fn_src = "Body[^1].\n\n[^1]: Note line 1.\n\n    Note line 2.\n";
    let fn_evs = events_only(fn_src, Options::ENABLE_FOOTNOTES);
    assert!(fn_evs.iter().any(|e| matches!(e, Event::FootnoteReference(l) if l == "1")));
    assert!(fn_evs.iter().any(|e| matches!(e, Event::Start(Tag::FootnoteDefinition(l)) if l == "1")));

    let html_src = "<div>\nblock\n</div>\n\nHello <span>world</span> <!-- c -->.\n";
    let html_evs = events_only(html_src, Options::empty());
    assert!(html_evs.iter().any(|e| matches!(e, Event::Start(Tag::HtmlBlock))));
    assert!(html_evs.iter().any(|e| matches!(e, Event::InlineHtml(h) if h == "<span>")));

    // Multi-byte UTF-8 and CRLF offset boundary check.
    let utf8 = "> café **日本語**\r\n> héllo `🦀` — [λ](https://example.org/é)\r\n";
    assert!(!parse_checked(utf8, Options::all()).is_empty());
}

#[test]
fn hostile_deep_and_pathological_inputs_stay_bounded() {
    let quotes = format!("{} leaf", ">".repeat(10_000));
    let brackets = "[".repeat(10_000);
    let stars = "*".repeat(10_000);
    let nested_em = format!("{}{}", "*a ".repeat(2_000), "a*".repeat(2_000));
    let nested_lists = format!("{}item", "- ".repeat(2_000));
    let unclosed_ticks = "`a ".repeat(10_000);
    let unclosed_links = format!("[a](b 'x {}", "y".repeat(10_000));
    let unclosed_html = "<a ".repeat(10_000);
    let unclosed_angles = format!("{}>", "<".repeat(10_000));
    let unclosed_parens = "[a](".repeat(10_000);
    let trailing_parens = format!("https://example.com/{}", ")".repeat(10_000));

    let opts = Options::all();
    for input in [
        &quotes,
        &brackets,
        &stars,
        &nested_em,
        &nested_lists,
        &unclosed_ticks,
        &unclosed_links,
        &unclosed_html,
        &unclosed_angles,
        &unclosed_parens,
        &trailing_parens,
    ] {
        let events = parse_checked(input, opts);
        let mut block_depth = 0usize;
        let mut inline_depth = 0usize;
        for (ev, _) in &events {
            match ev {
                Event::Start(
                    Tag::BlockQuote(_) | Tag::List(_) | Tag::Item | Tag::FootnoteDefinition(_),
                ) => {
                    block_depth += 1;
                    assert!(block_depth <= MAX_NESTING_DEPTH);
                }
                Event::End(
                    TagEnd::BlockQuote(_)
                    | TagEnd::List(_)
                    | TagEnd::Item
                    | TagEnd::FootnoteDefinition,
                ) => {
                    block_depth -= 1;
                }
                Event::Start(
                    Tag::Emphasis
                    | Tag::Strong
                    | Tag::Strikethrough
                    | Tag::Link { .. }
                    | Tag::Image { .. },
                ) => {
                    inline_depth += 1;
                    assert!(inline_depth <= MAX_NESTING_DEPTH);
                }
                Event::End(
                    TagEnd::Emphasis
                    | TagEnd::Strong
                    | TagEnd::Strikethrough
                    | TagEnd::Link
                    | TagEnd::Image,
                ) => {
                    inline_depth -= 1;
                }
                _ => {}
            }
        }
        assert_eq!(block_depth, 0);
        assert_eq!(inline_depth, 0);
    }

    // Missing quote inside a failed inline link must not poison a subsequent valid link.
    let after_bad = events_only("[a](b 'unclosed [ok](https://ok.example)", Options::empty());
    assert!(after_bad.iter().any(|e| matches!(
        e,
        Event::Start(Tag::Link { dest_url, .. }) if dest_url == "https://ok.example"
    )));
}

#[test]
fn interrupted_paragraphs_and_tables_preserve_following_blocks() {
    let evs = events_only("text\n# Heading\n", Options::empty());
    assert!(matches!(
        evs.as_slice(),
        [
            Event::Start(Tag::Paragraph),
            Event::Text(t1),
            Event::End(TagEnd::Paragraph),
            Event::Start(Tag::Heading { level: HeadingLevel::H1, .. }),
            Event::Text(t2),
            Event::End(TagEnd::Heading(HeadingLevel::H1)),
        ] if t1 == "text" && t2 == "Heading"
    ));

    let quote = events_only("before\n> quoted\n", Options::empty());
    assert!(quote.iter().any(|e| matches!(e, Event::Start(Tag::BlockQuote(None)))));

    let rule = events_only("before\n***\n", Options::empty());
    assert!(rule.contains(&Event::Rule));

    let fence = events_only("before\n```rs\nlet x = 1;\n```\n", Options::empty());
    assert!(fence.iter().any(|e| matches!(e, Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))))));

    let html = events_only("before\n<div>\nhi\n</div>\n", Options::empty());
    assert!(html.iter().any(|e| matches!(e, Event::Start(Tag::HtmlBlock))));

    let after_tbl = events_only("| a |\n| - |\n| 1 |\n# After\n", Options::ENABLE_TABLES);
    assert!(after_tbl.iter().any(|e| matches!(e, Event::Start(Tag::Table(_)))));
    assert!(after_tbl.iter().any(|e| matches!(e, Event::Start(Tag::Heading { level: HeadingLevel::H1, .. }))));
}

#[test]
fn ordered_list_sibling_items_and_interruption_rules() {
    let sibs = events_only("1. first\n2. second\n3. third\n", Options::empty());
    let lists = sibs.iter().filter(|e| matches!(e, Event::Start(Tag::List(Some(1))))).count();
    let items = sibs.iter().filter(|e| matches!(e, Event::Start(Tag::Item))).count();
    assert_eq!(lists, 1);
    assert_eq!(items, 3);

    let custom = events_only("3. third\n4. fourth\n", Options::empty());
    assert_eq!(custom.iter().filter(|e| matches!(e, Event::Start(Tag::Item))).count(), 2);

    // Indented `2.` inside item 1 interrupts item 1's paragraph to start a NEW list -> rejected.
    let nested_two = events_only("1. first\n   2. not nested\n", Options::empty());
    assert_eq!(nested_two.iter().filter(|e| matches!(e, Event::Start(Tag::List(_)))).count(), 1);
    assert_eq!(nested_two.iter().filter(|e| matches!(e, Event::Start(Tag::Item))).count(), 1);

    // Different ordered delimiter at the list boundary closes the first list and starts a new
    // one even when starting at `2` (CommonMark §5.3 Example 302, matching `pulldown-cmark` 0.13).
    let diff_delim = events_only("1. first\n2) second\n", Options::empty());
    assert_eq!(diff_delim.iter().filter(|e| matches!(e, Event::Start(Tag::List(_)))).count(), 2);
    assert_eq!(diff_delim.iter().filter(|e| matches!(e, Event::Start(Tag::Item))).count(), 2);
}

#[test]
fn reference_expansion_budget_caps_owned_clones() {
    // 4 KB destination containing an entity so `dest` is `Cow::Owned`. Separate shortcut
    // references with spaces because adjacent `[a][a]` is one full reference link (§6.3).
    let dest = format!("https://example.com/{}&amp;x", "a".repeat(4_000));
    let refs = "[a] ".repeat(2_000);
    let src = format!("[a]: {dest}\n\n{refs}\n");
    let evs = events_only(&src, Options::empty());
    let expanded = evs.iter().filter(|e| matches!(e, Event::Start(Tag::Link { .. }))).count();
    assert!(expanded > 0, "first references must still expand");
    assert!(expanded < 2_000, "budget must halt repeated owned expansions (got {expanded})");

    // Unescaped destination stays `Cow::Borrowed` and does not exhaust the budget.
    let raw_dest = format!("https://example.com/{}", "b".repeat(4_000));
    let raw_src = format!("[b]: {raw_dest}\n\n{}\n", "[b] ".repeat(2_000));
    let raw_evs = events_only(&raw_src, Options::empty());
    let raw_expanded = raw_evs
        .iter()
        .filter(|e| matches!(e, Event::Start(Tag::Link { dest_url: Cow::Borrowed(_), .. })))
        .count();
    assert_eq!(raw_expanded, 2_000);
}

#[test]
fn comment_bare_url_depth_paren_math_and_html5_entities() {
    // Repeated `<!--` openers before the first `-->` stay linear and form one HTML comment
    // per CommonMark 0.31.2 §6.6 (no restriction against inner `--` or nested `<!--`).
    // Prefix non-space text so the line does not start a type-2 HTML block (CommonMark §4.6).
    let comments = format!("x {}a-->", "<!-- ".repeat(5_000));
    let cevs = events_only(&comments, Options::empty());
    assert!(
        cevs.iter()
            .any(|e| matches!(e, Event::InlineHtml(h) if h.as_ref() == &comments[2..])),
    );
    let unclosed_comments = format!("x {}", "<!-- ".repeat(5_000));
    let ucevs = events_only(&unclosed_comments, Options::empty());
    assert!(!ucevs.iter().any(|e| matches!(e, Event::InlineHtml(_))));

    // Repeated invalid bare-URL prefixes stay linear; following valid URL still links.
    let bad_urls = format!("{} https://good.example", "(https://x/".repeat(5_000));
    let uevs = events_only(&bad_urls, Options::ENABLE_AUTOLINKS);
    let urls: Vec<_> = uevs
        .iter()
        .filter_map(|e| match e {
            Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.as_ref()),
            _ => None,
        })
        .collect();
    assert_eq!(urls, vec!["https://good.example"]);

    // 128 nested emphasis wrappers + bare URL must not exceed MAX_NESTING_DEPTH.
    let deep_url = format!(
        "{}https://example.com{}",
        "*a ".repeat(MAX_NESTING_DEPTH),
        " a*".repeat(MAX_NESTING_DEPTH),
    );
    let devs = events_only(&deep_url, Options::ENABLE_AUTOLINKS);
    let mut depth = 0usize;
    for ev in &devs {
        match ev {
            Event::Start(Tag::Emphasis | Tag::Strong | Tag::Strikethrough | Tag::Link { .. } | Tag::Image { .. }) => {
                depth += 1;
                assert!(depth <= MAX_NESTING_DEPTH);
            }
            Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link | TagEnd::Image) => {
                depth -= 1;
            }
            _ => {}
        }
    }

    // Inner `)` in a failed outer inline link must not poison `[ok](/x)`.
    let outer = events_only("[outer]([ok](/x)", Options::empty());
    assert!(outer.iter().any(|e| matches!(e, Event::Start(Tag::Link { dest_url, .. }) if dest_url == "/x")));

    // Math parity: `$a$$b$` -> two inline math events; `$$$$` -> empty display math.
    let math = events_only("$a$$b$ and $$$$", Options::ENABLE_MATH);
    let inl_math: Vec<_> = math
        .iter()
        .filter_map(|e| match e {
            Event::InlineMath(s) => Some(s.as_ref()),
            _ => None,
        })
        .collect();
    assert_eq!(inl_math, vec!["a", "b"]);
    assert!(math.iter().any(|e| matches!(e, Event::DisplayMath(s) if s.is_empty())));

    // Full HTML5 entity table coverage (uppercase aliases, multi-codepoint, long names).
    let ent = "&AMP;&LT;&GT;&QUOT;&COPY;&REG;&TRADE;&Dcaron;&ngE;&CounterClockwiseContourIntegral;";
    assert_eq!(
        plain_text(&events_only(ent, Options::empty())),
        "&<>\"\u{00A9}\u{00AE}\u{2122}\u{010E}\u{2267}\u{0338}\u{2233}",
    );
}

#[test]
fn adversarial_unclosed_refdef_title_before_delimiter_lines_stays_linear() {
    // Unclosed title followed by thousands of delimiter rows must stay linear and reject tables.
    let mut unclosed = String::from("[a]: https://example.com \"unclosed\n");
    for _ in 0..4_000 {
        unclosed.push_str("| - | - |\n");
    }
    let parser = Parser::new_ext(&unclosed, Options::ENABLE_TABLES);
    assert!(parser.reference_definitions().is_empty());
    let evs: Vec<_> = parser.collect();
    assert!(!evs.iter().any(|e| matches!(e, Event::Start(Tag::Table(_)))));

    // Escaped quotes do not close the title prematurely; a later unescaped quote closes it and
    // allows a trailing single-line header + delimiter row to upgrade into a table.
    let mut with_close = String::from("[a]: https://example.com \"line1\n");
    for _ in 0..200 {
        with_close.push_str("\\\"\n| - | - |\n");
    }
    with_close.push_str("\"\nH1 | H2\n| - | - |\n");
    let parser = Parser::new_ext(&with_close, Options::ENABLE_TABLES);
    let def = parser.reference_definitions().get("a").expect("closed multi-line refdef");
    assert_eq!(def.dest.as_ref(), "https://example.com");
    assert!(def.title.as_deref().is_some_and(|t| t.starts_with("line1\n\"\n")));
    let evs: Vec<_> = parser.collect();
    assert!(evs.iter().any(|e| matches!(e, Event::Start(Tag::Table(a)) if a.len() == 2)));

    // Draining earlier definitions keeps `scanned_lines` relative to the remaining slice so a
    // closing quote on the following line is still discovered.
    let drained = "[ok1]: /1\n[ok2]: /2\n[b]: /3 \"open\n| - | - |\n\"\n";
    let drained_parser = Parser::new_ext(drained, Options::ENABLE_TABLES);
    let b_def = drained_parser.reference_definitions().get("b").expect("drained follow-up refdef");
    assert_eq!(b_def.dest.as_ref(), "/3");
    assert_eq!(b_def.title.as_deref(), Some("open\n| - | - |\n"));

    // A destination placed on the line after `[a]:` survives an intermediate 2-column delimiter.
    let next_line_dest = "[a]:\n|---|---|\n";
    let dest_parser = Parser::new_ext(next_line_dest, Options::ENABLE_TABLES);
    assert_eq!(
        dest_parser.reference_definitions().get("a").map(|d| d.dest.as_ref()),
        Some("|---|---|"),
    );
}

#[test]
fn lazy_continuation_rejects_non_one_ordered_and_empty_list_markers() {
    for (src, expected_text) in [("> foo\n2. bar\n", "foo 2. bar"), ("> foo\n-\n", "foo -")] {
        let evs = events_only(src, Options::empty());
        assert!(!evs.iter().any(|e| matches!(e, Event::Start(Tag::List(_)))), "{src:?}");
        assert_eq!(
            evs.iter().filter(|e| matches!(e, Event::Start(Tag::BlockQuote(None)))).count(),
            1,
        );
        assert_eq!(plain_text(&evs), expected_text);
    }

    let nested_lazy = events_only("> - a\n2. b\n", Options::empty());
    assert_eq!(nested_lazy.iter().filter(|e| matches!(e, Event::Start(Tag::List(None)))).count(), 1);
    assert!(!nested_lazy.iter().any(|e| matches!(e, Event::Start(Tag::List(Some(_))))));
    assert_eq!(plain_text(&nested_lazy), "a 2. b");

    // Start-at-1 ordered and non-empty unordered markers still interrupt lazily, and switching
    // list kind at an enclosing list boundary still starts a new list at `2`.
    assert!(events_only("> foo\n1. bar\n", Options::empty())
        .iter()
        .any(|e| matches!(e, Event::Start(Tag::List(Some(1))))));
    assert!(events_only("> foo\n- bar\n", Options::empty())
        .iter()
        .any(|e| matches!(e, Event::Start(Tag::List(None)))));
    let boundary = events_only("- a\n2) b\n", Options::empty());
    let starts: Vec<_> = boundary
        .iter()
        .filter_map(|e| match e {
            Event::Start(Tag::List(s)) => Some(*s),
            _ => None,
        })
        .collect();
    assert_eq!(starts, vec![None, Some(2)]);
}

#[test]
fn list_tightness_handles_indented_blank_lines_and_removed_refdefs() {
    let has_para = |src| {
        events_only(src, Options::empty())
            .iter()
            .any(|e| matches!(e, Event::Start(Tag::Paragraph)))
    };
    let code_text = |src| {
        let mut in_code = false;
        let mut out = String::new();
        for ev in events_only(src, Options::empty()) {
            match ev {
                Event::Start(Tag::CodeBlock(_)) => in_code = true,
                Event::End(TagEnd::CodeBlock) => in_code = false,
                Event::Text(t) if in_code => out.push_str(&t),
                _ => {}
            }
        }
        out
    };

    assert!(!has_para("- [ref]: /u\n\n  para\n"));
    assert!(has_para("- para1\n\n  [ref]: /u\n  para2\n"));
    assert!(has_para("- para1\n\n  [ref]: /u\n- item2\n"));
    assert!(has_para("- # h\n  [ref]: /u\n\n  para2\n"));
    assert!(!has_para("- # h\n  [ref]: /u\n  para2\n"));

    // Blank lines after already-closed leaf blocks or just-closed blockquotes make the list loose.
    assert!(has_para("- # h\n\n  para\n"));
    assert!(!has_para("- # h\n  para\n"));
    assert!(has_para("- # h\n\n  [ref]: /u\n  para\n"));
    assert!(!has_para("- # h\n\n  [ref]: /u\n"));
    assert!(has_para("- h\n  ---\n\n  para\n"));
    assert!(has_para("- ***\n\n  para\n"));
    assert!(has_para("- ```\n  x\n  ```\n\n  para\n"));
    assert!(has_para("- <!-- c -->\n\n  para\n"));
    let para_count = |src| {
        events_only(src, Options::empty())
            .iter()
            .filter(|e| matches!(e, Event::Start(Tag::Paragraph)))
            .count()
    };
    assert_eq!(para_count("- > q\n\n  para\n"), 2);
    assert_eq!(para_count("- > q\n  >\n  > r\n- b\n"), 2);

    // Blank lines inside fenced code blocks or nested sublists keep the enclosing list tight.
    assert!(!has_para("- ```\n\n  ```\n"));
    assert!(!has_para("- ```\n\n  ```\n  para\n"));
    let mut depth = 0usize;
    let mut outer_paras = 0usize;
    let mut inner_paras = 0usize;
    for ev in events_only("- a\n  - b\n\n  - c\n- d\n", Options::empty()) {
        match ev {
            Event::Start(Tag::List(_)) => depth += 1,
            Event::End(TagEnd::List(_)) => depth -= 1,
            Event::Start(Tag::Paragraph) if depth == 1 => outer_paras += 1,
            Event::Start(Tag::Paragraph) if depth == 2 => inner_paras += 1,
            _ => {}
        }
    }
    assert_eq!((outer_paras, inner_paras), (0, 2));

    assert!(has_para("-     code\n        \n- item2\n"));
    assert_eq!(code_text("-     code\n        \n- item2\n"), "code\n");
    assert_eq!(code_text(">     code\n>   \t\n"), "code\n");
    assert_eq!(code_text("    code\n      \n    more\n"), "code\n  \nmore\n");
}

#[test]
fn table_rejects_columns_past_1024_and_type7_accepts_closing_pre() {
    let mut hdr_1024 = "|a".repeat(1024);
    hdr_1024.push_str("|\n");
    let mut delim_1024 = "|-".repeat(1024);
    delim_1024.push_str("|\n");
    let mut hdr_1025 = "|a".repeat(1025);
    hdr_1025.push_str("|\n");
    let mut delim_1025 = "|-".repeat(1025);
    delim_1025.push_str("|\n");
    let mut delim_bad = "|-".repeat(1024);
    delim_bad.push_str("|bad|\n");
    let mut delim_esc = "|-".repeat(1024);
    delim_esc.push_str("|-\\|-|\n");

    // Any header or delimiter row exceeding MAX_TABLE_COLUMNS (1,024) — including matching
    // 1,025-column rows — is rejected as a table and falls back to a plain paragraph.
    for src in [
        format!("{hdr_1025}{delim_1025}"),
        format!("{hdr_1025}{delim_1024}"),
        format!("{hdr_1024}{delim_1025}"),
        format!("{hdr_1025}{delim_bad}"),
        format!("{hdr_1025}{delim_esc}"),
    ] {
        let evs = events_only(&src, Options::ENABLE_TABLES);
        assert!(!evs.iter().any(|e| matches!(e, Event::Start(Tag::Table(_)))));
        assert!(evs.iter().any(|e| matches!(e, Event::Start(Tag::Paragraph))));
    }

    // Exactly 1,024 columns still parses as a table, and a 1,025-column body row preserves
    // its 1,024th cell while dropping the extra cell per GFM §4.10.
    let mut body_1025 = "|a".repeat(1023);
    body_1025.push_str("|last|extra|\n");
    let ok_src = format!("{hdr_1024}{delim_1024}{body_1025}");
    let ok_evs = events_only(&ok_src, Options::ENABLE_TABLES);
    assert!(ok_evs.iter().any(|e| matches!(e, Event::Start(Tag::Table(a)) if a.len() == 1024)));
    assert!(ok_evs.iter().any(|e| matches!(e, Event::Text(t) if t == "last")));
    assert!(!ok_evs.iter().any(|e| matches!(e, Event::Text(t) if t == "extra")));

    // CommonMark 0.31.2 §4.6 Rule 7 excludes type-1 tag names only on opening tags.
    assert_eq!(
        events_only("</pre>\n", Options::empty()),
        vec![
            Event::Start(Tag::HtmlBlock),
            Event::Html(Cow::Borrowed("</pre>\n")),
            Event::End(TagEnd::HtmlBlock),
        ],
    );
    assert!(!events_only("para\n</pre>\n", Options::empty())
        .iter()
        .any(|e| matches!(e, Event::Start(Tag::HtmlBlock))));
}

#[test]
fn strikethrough_double_tilde_keeps_single_tildes_literal() {
    let opts = Options::ENABLE_STRIKETHROUGH | Options::STRIKETHROUGH_DOUBLE_TILDE;

    assert_eq!(
        events_only(
            "Items 1~5 are fine. Check **real footage 1~2 clips** before release.",
            opts,
        ),
        vec![
            Event::Start(Tag::Paragraph),
            Event::Text(Cow::Borrowed("Items 1~5 are fine. Check ")),
            Event::Start(Tag::Strong),
            Event::Text(Cow::Borrowed("real footage 1~2 clips")),
            Event::End(TagEnd::Strong),
            Event::Text(Cow::Borrowed(" before release.")),
            Event::End(TagEnd::Paragraph),
        ],
    );

    assert_eq!(
        events_only("~one~", opts),
        vec![
            Event::Start(Tag::Paragraph),
            Event::Text(Cow::Borrowed("~one~")),
            Event::End(TagEnd::Paragraph),
        ],
    );

    assert_eq!(
        events_only("~one~ and ~~two~~ and ~~~three~~~", opts),
        vec![
            Event::Start(Tag::Paragraph),
            Event::Text(Cow::Borrowed("~one~ and ")),
            Event::Start(Tag::Strikethrough),
            Event::Text(Cow::Borrowed("two")),
            Event::End(TagEnd::Strikethrough),
            Event::Text(Cow::Borrowed(" and ~~~three~~~")),
            Event::End(TagEnd::Paragraph),
        ],
    );

    assert_eq!(
        events_only("**real ~~1~2~~ clips**", opts),
        vec![
            Event::Start(Tag::Paragraph),
            Event::Start(Tag::Strong),
            Event::Text(Cow::Borrowed("real ")),
            Event::Start(Tag::Strikethrough),
            Event::Text(Cow::Borrowed("1~2")),
            Event::End(TagEnd::Strikethrough),
            Event::Text(Cow::Borrowed(" clips")),
            Event::End(TagEnd::Strong),
            Event::End(TagEnd::Paragraph),
        ],
    );

    // Modifier alone does not enable strikethrough; Options::all() keeps single-tilde parity.
    let mod_only = events_only("~~two~~", Options::STRIKETHROUGH_DOUBLE_TILDE);
    assert!(!mod_only.iter().any(|e| matches!(e, Event::Start(Tag::Strikethrough))));
    let all = events_only("~one~", Options::all());
    assert!(all.iter().any(|e| matches!(e, Event::Start(Tag::Strikethrough))));
}
