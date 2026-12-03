use super::super::*;

fn para_links(src: &str) -> Vec<(String, String)> {
    let blocks = parse(src);
    let mut out = Vec::new();
    for b in blocks {
        if let Block::Para(inl) = b {
            for (a, z, u) in &inl.links {
                out.push((inl.text[*a..*z].to_owned(), u.clone()));
            }
        }
    }
    out
}

fn para_link_spans_match(src: &str) {
    let blocks = parse(src);
    for b in blocks {
        if let Block::Para(inl) = b {
            let from_spans: Vec<(usize, usize)> = inl
                .spans
                .iter()
                .filter(|(_, _, st)| matches!(st, Style::Link))
                .map(|&(a, b, _)| (a, b))
                .collect();
            let from_links: Vec<(usize, usize)> = inl.links.iter().map(|&(a, b, _)| (a, b)).collect();
            assert_eq!(from_spans, from_links, "Style::Link spans match links order for {src:?}");
        }
    }
}

#[test]
fn autolinks_after_quotes_and_ascii_punctuation() {
    for (src, want) in [
        ("\"https://example.com\"", "https://example.com"),
        ("'https://example.com'", "https://example.com"),
        ("\"https://example.com/a.\"", "https://example.com/a"),
        ("'https://example.com/a.'", "https://example.com/a"),
        ("See:https://example.com", "https://example.com"),
        ("See:http://example.com:8080/a?x=1#top.", "http://example.com:8080/a?x=1#top"),
        ("url=https://example.com", "https://example.com"),
        ("—https://example.com", "https://example.com"),
        ("https://example.com—next", "https://example.com"),
        ("https://example.com…more", "https://example.com"),
        ("“https://example.com/curly”", "https://example.com/curly"),
        ("‘https://example.com/single’", "https://example.com/single"),
        ("«https://example.com/guil»", "https://example.com/guil"),
        ("(\"https://example.com/a_(b)\")", "https://example.com/a_(b)"),
        ("('https://example.com/a_(b)')", "https://example.com/a_(b)"),
        ("{https://example.com/users/{id}}", "https://example.com/users/{id}"),
        ("{https://example.com}", "https://example.com"),
        ("https://en.wikipedia.org/wiki/Murphy's_law", "https://en.wikipedia.org/wiki/Murphy's_law"),
    ] {
        assert_eq!(
            para_links(src),
            vec![(want.to_owned(), want.to_owned())],
            "input: {src:?}"
        );
    }
}

#[test]
fn autolinks_after_cjk_text_and_strips_cjk_punctuation() {
    for (src, want) in [
        ("中文https://example.com", "https://example.com"),
        ("日本語https://example.com", "https://example.com"),
        ("한국어https://example.com", "https://example.com"),
        ("请看https://example.com/zhpunct。下一句", "https://example.com/zhpunct"),
        ("https://example.com。下一句", "https://example.com"),
        ("https://example.com，下一句", "https://example.com"),
        ("https://example.com；下一句", "https://example.com"),
        ("https://example.com：说明", "https://example.com"),
        ("https://example.com！太棒了", "https://example.com"),
        ("https://example.com？真的吗", "https://example.com"),
        ("（https://example.com/paren）后面", "https://example.com/paren"),
        ("【https://example.com/lenticular】后面", "https://example.com/lenticular"),
        ("《https://example.com/angle》后面", "https://example.com/angle"),
        ("「https://example.com/corner」后面", "https://example.com/corner"),
        ("『https://example.com/white』后面", "https://example.com/white"),
        ("〔https://example.com/tortoise〕后面", "https://example.com/tortoise"),
        ("“https://example.com/cnquote”后面", "https://example.com/cnquote"),
        ("‘https://example.com/cnsingle’后面", "https://example.com/cnsingle"),
        ("请看https://example.com（见文档）", "https://example.com"),
        ("请看https://zh.wikipedia.org/wiki/中文。下一句", "https://zh.wikipedia.org/wiki/中文"),
        ("请看https://ja.wikipedia.org/wiki/ジョン・レノン。次", "https://ja.wikipedia.org/wiki/ジョン・レノン"),
        ("请看(https://example.com/a_(b))。下一句", "https://example.com/a_(b)"),
    ] {
        assert_eq!(
            para_links(src),
            vec![(want.to_owned(), want.to_owned())],
            "input: {src:?}"
        );
    }

    assert_eq!(
        para_links("参考：https://a.example、https://b.example，以及“https://c.example”和‘https://d.example’。"),
        vec![
            ("https://a.example".into(), "https://a.example".into()),
            ("https://b.example".into(), "https://b.example".into()),
            ("https://c.example".into(), "https://c.example".into()),
            ("https://d.example".into(), "https://d.example".into()),
        ]
    );
}

#[test]
fn www_and_scheme_boundaries_reject_word_prefixes() {
    for (src, label, dest) in [
        ("See:www.example.com", "www.example.com", "http://www.example.com"),
        ("\"www.example.com\"", "www.example.com", "http://www.example.com"),
        ("'www.example.com'", "www.example.com", "http://www.example.com"),
        ("url=www.example.com", "www.example.com", "http://www.example.com"),
        ("—www.example.com", "www.example.com", "http://www.example.com"),
        ("中文www.example.com。下一句", "www.example.com", "http://www.example.com"),
    ] {
        assert_eq!(
            para_links(src),
            vec![(label.to_owned(), dest.to_owned())],
            "input: {src:?}"
        );
    }

    for src in [
        "examplewww.com",
        "123www.example.com",
        "foo_www.example.com",
        "sub.www.example.com",
        "user@www.example.com",
        "path/www.example.com",
        "shttp://example.com",
        "foohttps://example.com",
        "123https://example.com",
    ] {
        assert!(para_links(src).is_empty(), "should stay plain: {src:?}");
    }
}

#[test]
fn preserves_explicit_links_incomplete_destinations_code_and_html_attributes() {
    assert_eq!(
        para_links("请看[文档](https://example.com/docs)。"),
        vec![("文档".into(), "https://example.com/docs".into())]
    );
    assert_eq!(
        para_links("[see \"https://example.com\"](https://dest.example)"),
        vec![("see \"https://example.com\"".into(), "https://dest.example".into())]
    );
    assert_eq!(
        para_links("<https://angle.example>"),
        vec![("https://angle.example".into(), "https://angle.example".into())]
    );

    // Incomplete inline link / image destinations stay plain while streaming.
    for src in [
        "[label](https://example.com",
        "[label](<https://example.com",
        "[label](www.example.com",
        "![alt](https://example.com",
    ] {
        assert!(para_links(src).is_empty(), "incomplete link dest should stay plain: {src:?}");
    }

    // Inline code, fenced code, and HTML attributes never autolink.
    for src in [
        "`\"https://example.com\"`",
        "`See:https://example.com`",
        "```\nSee:https://example.com\n```",
        "<a href=\"https://example.com\">click</a>",
        "<a href='https://example.com'>click</a>",
        "<a href=https://example.com>click</a>",
        "<img src=\"https://example.com/a.png\" alt=\"pic\">",
        "<div data-url=\"https://example.com\">\nhello\n</div>",
    ] {
        assert!(para_links(src).is_empty(), "code/HTML should not autolink: {src:?}");
    }

    // Mixed explicit links and bare URLs keep Style::Link spans aligned with links.
    let mixed = "请看https://first.example，然后[中间](https://mid.example)，再看“https://last.example”。";
    assert_eq!(
        para_links(mixed),
        vec![
            ("https://first.example".into(), "https://first.example".into()),
            ("中间".into(), "https://mid.example".into()),
            ("https://last.example".into(), "https://last.example".into()),
        ]
    );
    para_link_spans_match(mixed);
}

#[test]
fn autolink_opt_out_still_disables_bare_urls() {
    let (blocks, ..) = parse_doc("请看\"https://example.com\"。", false);
    let Block::Para(inl) = &blocks[0] else { panic!("{blocks:?}") };
    assert!(inl.links.is_empty());
}

#[test]
fn autolinks_in_headings_lists_quotes_tables_and_halfwidth_cjk() {
    let doc = concat!(
        "# 参考:https://heading.example。\n\n",
        "- \"https://list.example/item\"\n\n",
        "> 请看https://quote.example/a，下一句\n\n",
        "| Col |\n|---|\n| ｢https://table.example/cell｣｡次 |\n\n",
        "**bold \"https://strong.example/a\"**\n",
    );
    let blocks = parse(doc);
    let Block::Heading(_, h) = &blocks[0] else { panic!("{blocks:?}") };
    assert_eq!(h.links.iter().map(|(a, z, u)| (&h.text[*a..*z], u.as_str())).collect::<Vec<_>>(), [("https://heading.example", "https://heading.example")]);

    let Block::List { items, .. } = &blocks[1] else { panic!("{blocks:?}") };
    let Block::Para(li) = &items[0][0] else { panic!("{items:?}") };
    assert_eq!(li.links.iter().map(|(a, z, u)| (&li.text[*a..*z], u.as_str())).collect::<Vec<_>>(), [("https://list.example/item", "https://list.example/item")]);

    let Block::Quote(q) = &blocks[2] else { panic!("{blocks:?}") };
    let Block::Para(qp) = &q[0] else { panic!("{q:?}") };
    assert_eq!(qp.links.iter().map(|(a, z, u)| (&qp.text[*a..*z], u.as_str())).collect::<Vec<_>>(), [("https://quote.example/a", "https://quote.example/a")]);

    let Block::Table(t) = &blocks[3] else { panic!("{blocks:?}") };
    let cell = &t.rows[0][0];
    assert_eq!(cell.links.iter().map(|(a, z, u)| (&cell.text[*a..*z], u.as_str())).collect::<Vec<_>>(), [("https://table.example/cell", "https://table.example/cell")]);

    let Block::Para(sp) = &blocks[4] else { panic!("{blocks:?}") };
    assert_eq!(sp.links.iter().map(|(a, z, u)| (&sp.text[*a..*z], u.as_str())).collect::<Vec<_>>(), [("https://strong.example/a", "https://strong.example/a")]);
}
