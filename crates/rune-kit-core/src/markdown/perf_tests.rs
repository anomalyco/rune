//! Regression and scaling tests for Markdown linear parsing, link-span merging, block-key
//! resolution, tabbed code highlight shifting, and outside-list spacing.

use std::cell::Cell;
use std::rc::Rc;

use rune::{Env, LinkPaint, Runtime, col};

use super::parser::{
    BREAK_CLOSE, CLOSE, LINK_CLOSE, backward_scan_steps, parse_doc, reset_backward_scan_steps,
};
use super::*;

#[test]
fn backward_code_pad_scan_is_linear_at_100k_and_preserves_nested_cjk_breaks() {
    let n = 100_000;
    let src = "**a** ".repeat(n);
    reset_backward_scan_steps();
    let (blocks, ..) = parse_doc(&src, true);
    let steps = backward_scan_steps();
    assert_eq!(blocks.len(), 1);
    assert!(
        steps <= 4 * n,
        "backward span scan must stay O(n): got {steps} steps for n={n} (cap {})",
        4 * n
    );

    // Neighbouring cases: plain and outer-formatted inline code before CJK / em-dash extend the
    // closing `CodePad` with `\u{200b}` (`BREAK_CLOSE`), while inline code inside a link keeps
    // `LINK_CLOSE`, and a link opened right after `CLOSE` shifts its start past `\u{200b}`.
    for md in ["`code`漢字", "**`code`**（漢字）", "**`code`**—tail", "*`code`*—tail"] {
        let (b, ..) = parse_doc(md, true);
        let Block::Para(inl) = &b[0] else { panic!("expected para for {md}") };
        let close_pads: Vec<&str> = inl
            .spans
            .iter()
            .filter(|s| s.2 == Style::CodePad)
            .map(|s| &inl.text[s.0 as usize..s.1 as usize])
            .collect();
        assert_eq!(close_pads.len(), 2, "{md}: {close_pads:?}");
        assert_eq!(close_pads[1], BREAK_CLOSE, "{md} must extend closing CodePad to BREAK_CLOSE");
    }

    let (plain_ascii, ..) = parse_doc("**`code`** plain", true);
    let Block::Para(inl_ascii) = &plain_ascii[0] else { panic!() };
    let ascii_pads: Vec<&str> = inl_ascii
        .spans
        .iter()
        .filter(|s| s.2 == Style::CodePad)
        .map(|s| &inl_ascii.text[s.0 as usize..s.1 as usize])
        .collect();
    assert_eq!(ascii_pads[1], CLOSE, "space after code needs no zero-width break");

    let (in_link, ..) = parse_doc("[`code`](https://example.com)漢字", true);
    let Block::Para(inl_link) = &in_link[0] else { panic!() };
    let link_pads: Vec<&str> = inl_link
        .spans
        .iter()
        .filter(|s| s.2 == Style::CodePad)
        .map(|s| &inl_link.text[s.0 as usize..s.1 as usize])
        .collect();
    assert_eq!(link_pads[1], LINK_CLOSE, "code inside a link keeps LINK_CLOSE");

    let (before_link, ..) = parse_doc("*outer **`code`**[漢字](https://example.com)*", true);
    let Block::Para(inl_bl) = &before_link[0] else { panic!() };
    assert_eq!(inl_bl.links.len(), 1);
    let (la, lb, _) = inl_bl.links[0];
    assert_eq!(&inl_bl.text[la..lb], "漢字", "link opened after CLOSE starts after \u{200b}");
}

#[test]
fn five_thousand_links_in_one_paragraph_merge_spans_linearly_and_keep_precedence() {
    let n = 5_000;
    let mut src = String::with_capacity(n * 36);
    for i in 0..n {
        if i % 5 == 0 {
            src.push_str(&format!("**[link-{i}](https://example.com/{i})** "));
        } else if i % 5 == 1 {
            src.push_str(&format!("[**bold-{i}** *em*](https://example.com/{i}) "));
        } else if i % 5 == 2 {
            src.push_str(&format!("https://example.com/auto-{i} "));
        } else if i % 5 == 3 {
            src.push_str(&format!("`path_{i}.rs` "));
        } else {
            src.push_str(&format!("[plain-{i}](https://example.com/{i}) "));
        }
    }

    let strong_ink = Color { r: 0.9, g: 0.7, b: 0.2, a: 1.0 };
    let code_link_ink = Color { r: 0.2, g: 0.8, b: 0.5, a: 1.0 };
    let custom_link_ink = Color { r: 0.3, g: 0.6, b: 1.0, a: 1.0 };
    let style = MarkdownStyle::neutral(true).strong_color(strong_ink);

    let (blocks, sources, tasks, ..) = doc_cached(&src);
    let Block::Para(inl) = &blocks[0] else { panic!("expected single paragraph") };
    let cl: CodeLink = (
        Rc::new(|code: &str| code.ends_with(".rs").then(|| format!("file:{code}"))),
        code_link_ink,
    );
    let look: LinkLook = Rc::new(move |url: &str| {
        url.contains("/1").then(|| (Span::new(0, 0).color(custom_link_ink).weight(500.0), LinkPaint::new()))
    });
    let mut cfg = Markdown::new("");
    cfg.link_look = Some(look);
    cfg.code_link = Some(cl);
    let r = test_renderer(&cfg, &style, sources, tasks);

    let spans = r.spans(inl, style.body);
    assert!(spans.len() >= n, "expected at least {n} spans, got {}", spans.len());

    // Verify inner strong inside `[**bold-1** *em*](https://example.com/1)` sits AFTER its link
    // span so strong's weight (default > 500) wins over the link's custom 500 weight, while keeping
    // the link's custom ink.
    let target = "bold-1";
    let t_start = inl.text.find(target).unwrap() as u32;
    let t_end = t_start + target.len() as u32;
    let link_pos = spans
        .iter()
        .position(|sp| sp.start <= t_start && t_end <= sp.end && sp.color == Some(custom_link_ink))
        .unwrap();
    let strong_pos = spans
        .iter()
        .position(|sp| sp.start == t_start && sp.end == t_end && sp.weight == Some(style.strong_weight))
        .unwrap();
    assert!(link_pos < strong_pos, "link span must precede nested strong span: {link_pos} vs {strong_pos}");

    // Plain disjoint links keep strictly non-overlapping byte order (`disjoint_spans`).
    let mut plain_links = String::with_capacity(n * 28);
    for i in 0..n {
        plain_links.push_str(&format!("[w{i}](https://example.com/{i}) "));
    }
    let (pblocks, psources, ptasks, ..) = doc_cached(&plain_links);
    let Block::Para(pinl) = &pblocks[0] else { panic!() };
    let plain_style = MarkdownStyle::neutral(true);
    let pcfg = Markdown::new("");
    let r_plain = test_renderer(&pcfg, &plain_style, psources, ptasks);
    let pspans = r_plain.spans(pinl, style.body);
    assert_eq!(pspans.len(), n);
    assert!(
        pspans.windows(2).all(|w| w[0].start < w[0].end && w[0].end <= w[1].start),
        "disjoint links must emit sorted non-overlapping spans"
    );
}

#[test]
fn block_keys_first_offset_wins_and_five_thousand_adversarial_keys_resolve_linearly() {
    // Duplicate source offsets keep the first caller key; forward-colliding `b{i}` keys never
    // get stolen by earlier fallback blocks.
    let src = "Alpha\n\nBeta\n\nGamma\n\nDelta";
    let beta_at = src.find("Beta").unwrap();
    let gamma_at = src.find("Gamma").unwrap();
    let mut rt = Runtime::new(
        (src, beta_at, gamma_at),
        |&(src, beta_at, gamma_at), _| {
            col().w(320.0).child(
                Markdown::new(src)
                    .block_keys([
                        (0, ""),
                        (beta_at, "b0"),
                        (beta_at, "second-ignored"),
                        (gamma_at, "b0"),
                    ])
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (320.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let top_keys: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.path.contains("/md/") && e.path.matches('/').count() == 2)
        .filter_map(|e| e.key)
        .collect();
    assert_eq!(top_keys, ["b1", "b0", "b2", "b3"]);

    // 5,000 blocks where the first half are empty fallbacks and the second half claim `b0..b2499`.
    let count = 5_000usize;
    let keys: Vec<String> = (0..count)
        .map(|i| if i < count / 2 { String::new() } else { format!("b{}", i - count / 2) })
        .collect();
    let resolved = rendered_keys(count, &keys);
    assert_eq!(resolved.len(), count);
    assert_eq!(resolved[0], format!("b{}", count / 2));
    assert_eq!(resolved[count / 2 - 1], format!("b{}", count - 1));
    assert_eq!(resolved[count / 2], "b0");
    assert_eq!(resolved[count - 1], format!("b{}", count / 2 - 1));
}

#[test]
fn tabbed_non_mono_code_shifts_highlights_without_losing_keys_or_styles() {
    let src = "```text\n\talpha\tbeta\n```";
    let a_at = src.find("alpha").unwrap();
    let b_at = src.find("beta").unwrap();
    let ring_c = Color { r: 1.0, g: 0.5, b: 0.0, a: 1.0 };
    let mut style = MarkdownStyle::neutral(true);
    style.code_block.family = Family::Sans;

    let mut rt = Runtime::new(
        (src, a_at, b_at, ring_c, style),
        |(src, a_at, b_at, ring_c, style), _| {
            col().w(400.0).child(
                Markdown::new(*src)
                    .highlights([
                        (*a_at..*a_at + 5, Highlight::new().key("hl-alpha").ring(*ring_c, 1.5)),
                        (*b_at..*b_at + 4, Highlight::new().key("hl-beta").current_match(true)),
                    ])
                    .render(style),
            )
        },
        (400.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let marks: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "mark")
        .map(|e| (e.key.unwrap_or_default(), e.label.unwrap_or_default()))
        .collect();
    assert_eq!(
        marks,
        vec![
            ("hl-alpha".to_owned(), "alpha".to_owned()),
            ("hl-beta".to_owned(), "beta".to_owned()),
        ]
    );
}

#[cfg(feature = "mermaid")]
#[test]
fn frame_keys_memoise_settled_code_and_mermaid_blocks_across_streaming_tail() {
    use super::memo::{block_builds, reset_block_builds};

    struct State {
        src: String,
        code_key: u64,
        diag_key: u64,
        code_calls: Rc<Cell<usize>>,
        diag_calls: Rc<Cell<usize>>,
        style: MarkdownStyle,
    }
    let prefix = concat!(
        "```rust\nfn settled() -> usize { 42 }\n```\n\n",
        "```mermaid\nflowchart LR\n  A[Start] --> B[End]\n```\n\n",
        "Streaming tail: "
    );
    let code_calls = Rc::new(Cell::new(0));
    let diag_calls = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State {
            src: prefix.to_owned(),
            code_key: 1,
            diag_key: 1,
            code_calls: code_calls.clone(),
            diag_calls: diag_calls.clone(),
            style: MarkdownStyle::neutral(true),
        },
        |s: &State, _| {
            let cc = s.code_calls.clone();
            let dc = s.diag_calls.clone();
            let md = Markdown::new(&s.src)
                .style(s.style.clone())
                .streaming(true)
                .code_frame(move |card, _| { cc.set(cc.get() + 1); card })
                .code_frame_key(s.code_key)
                .diagram_frame(move |card, _| { dc.set(dc.get() + 1); card })
                .diagram_frame_key(s.diag_key);
            col().w(680.0).child(md.render(&s.style).key("md"))
        },
        (720.0, 800.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert_eq!((code_calls.get(), diag_calls.get()), (1, 1));

    // Appending tokens to the trailing paragraph must rebuild ZERO settled code/mermaid blocks.
    reset_block_builds();
    code_calls.set(0);
    diag_calls.set(0);
    rt.update(|s, _| s.src.push_str("more words arriving "));
    rt.frame(1.0 / 60.0);
    assert_eq!(block_builds(), 0, "settled code and mermaid blocks must stay memoised across streaming tokens");
    assert_eq!((code_calls.get(), diag_calls.get()), (0, 0));

    // Changing code_frame_key invalidates ONLY the code block, leaving Mermaid cached.
    code_calls.set(0);
    diag_calls.set(0);
    rt.update(|s, _| s.code_key = 2);
    rt.frame(2.0 / 60.0);
    assert_eq!((code_calls.get(), diag_calls.get()), (1, 0), "only code block should rebuild");

    // Changing diagram_frame_key invalidates ONLY the Mermaid block, leaving code cached.
    code_calls.set(0);
    diag_calls.set(0);
    rt.update(|s, _| s.diag_key = 2);
    rt.frame(3.0 / 60.0);
    assert_eq!((code_calls.get(), diag_calls.get()), (0, 1), "only mermaid block should rebuild");
}

#[test]
fn link_keys_enable_can_memo_links_while_unkeyed_capturing_handlers_stay_safe() {
    let style = MarkdownStyle::neutral(true);
    let check = |md: &Markdown| {
        let r = test_renderer(md, &style, Rc::new(Vec::new()), Rc::new(Vec::new()));
        (r.can_memo_links(false), r.can_memo_links(true))
    };

    // Non-capturing handlers stay memoised automatically without keys.
    let non_cap = Markdown::new("")
        .on_link(|_: &mut (), _| {})
        .on_link_secondary(|_: &mut (), _, _, _| {})
        .on_link_hover(|_: &mut (), _, _, _| {});
    assert_eq!(check(&non_cap), (true, true));

    // Capturing handlers WITHOUT keys disable memoisation for link-bearing blocks only.
    let tag = 7u64;
    let cap_click = Markdown::new("").on_link_tx(move |_: &mut (), _, _| { std::hint::black_box(tag); });
    let cap_sec = Markdown::new("").on_link_secondary(move |_: &mut (), _, _, _| { std::hint::black_box(tag); });
    let cap_hover = Markdown::new("").on_link_hover(move |_: &mut (), _, _, _| { std::hint::black_box(tag); });
    assert_eq!(check(&cap_click), (true, false));
    assert_eq!(check(&cap_sec), (true, false));
    assert_eq!(check(&cap_hover), (true, false));

    // Capturing handlers WITH keys re-enable memoisation regardless of builder call order.
    let keyed_after = Markdown::new("")
        .on_link_tx(move |_: &mut (), _, _| { std::hint::black_box(tag); })
        .on_link_key(tag)
        .on_link_secondary(move |_: &mut (), _, _, _| { std::hint::black_box(tag); })
        .on_link_secondary_key(tag)
        .on_link_hover(move |_: &mut (), _, _, _| { std::hint::black_box(tag); })
        .on_link_hover_key(tag);
    let keyed_before = Markdown::new("")
        .on_link_key(tag)
        .on_link_tx(move |_: &mut (), _, _| { std::hint::black_box(tag); })
        .on_link_secondary_key(tag)
        .on_link_secondary(move |_: &mut (), _, _, _| { std::hint::black_box(tag); })
        .on_link_hover_key(tag)
        .on_link_hover(move |_: &mut (), _, _, _| { std::hint::black_box(tag); });
    assert_eq!(check(&keyed_after), (true, true));
    assert_eq!(check(&keyed_before), (true, true));

    // If any single capturing handler lacks a key, link blocks stay safely un-memoised.
    let partial = Markdown::new("")
        .on_link_tx(move |_: &mut (), _, _| { std::hint::black_box(tag); })
        .on_link_key(tag)
        .on_link_secondary(move |_: &mut (), _, _, _| { std::hint::black_box(tag); });
    assert_eq!(check(&partial), (true, false));
}

#[test]
fn capturing_link_callbacks_with_keys_memoise_blocks_and_chunks_and_invalidate_on_key_change() {
    use super::memo::{block_builds, reset_block_builds};
    use super::render::{memo_lookups, reset_memo_lookups};

    struct State {
        src: String,
        link_key: u64,
        sec_key: u64,
        hover_key: u64,
        help_key: u64,
        fav_key: u64,
        clicks: Vec<(u64, String)>,
        secondaries: Vec<(u64, String)>,
        hovers: Vec<(u64, Option<String>)>,
        help_calls: Rc<std::cell::Cell<usize>>,
        fav_calls: Rc<std::cell::Cell<usize>>,
        style: MarkdownStyle,
    }

    // 66 settled blocks = two 32-block chunks (c0 has links in para/heading/list/table,
    // c1 is link-free) + 2 blocks in c2 + 1 open streaming tail.
    let mut src = String::from(
        "Read [Docs](https://docs.example.test/guide) now.\n\n\
         ## See [Spec](https://spec.example.test/v1)\n\n\
         - Item with [Crate](https://crate.example.test/a)\n\n\
         | Col | Destination Link |\n| --- | --- |\n| row | [Cell](https://cell.example.test/r) |\n\n",
    );
    for i in 4..66 {
        src.push_str(&format!("Plain settled paragraph {i}.\n\n"));
    }
    src.push_str("Streaming tail:");

    let help_calls = Rc::new(std::cell::Cell::new(0));
    let fav_calls = Rc::new(std::cell::Cell::new(0));
    let mut rt = Runtime::new(
        State {
            src,
            link_key: 1,
            sec_key: 1,
            hover_key: 1,
            help_key: 1,
            fav_key: 1,
            clicks: Vec::new(),
            secondaries: Vec::new(),
            hovers: Vec::new(),
            help_calls: help_calls.clone(),
            fav_calls: fav_calls.clone(),
            style: MarkdownStyle::neutral(true).link_icons(14.0, 4.0),
        },
        |s: &State, _| {
            let (lk, sk, hk, hpk, fk) = (s.link_key, s.sec_key, s.hover_key, s.help_key, s.fav_key);
            let hc = s.help_calls.clone();
            let fc = s.fav_calls.clone();
            let px = rune::Pixels::new();
            px.set(2, 2, vec![fk as u8; 16]);
            let md = Markdown::new(&s.src)
                .streaming(true)
                .on_link_tx(move |st: &mut State, url, _| st.clicks.push((lk, url.to_owned())))
                .on_link_key(lk)
                .on_link_secondary(move |st: &mut State, url, _, _| st.secondaries.push((sk, url.to_owned())))
                .on_link_secondary_key(sk)
                .on_link_hover(move |st: &mut State, url, _, _| st.hovers.push((hk, url.map(str::to_owned))))
                .on_link_hover_key(hk)
                .link_help(move |url| {
                    hc.set(hc.get() + 1);
                    Some(format!("help-v{hpk}:{url}"))
                })
                .link_help_key(hpk)
                .link_favicon(move |_| {
                    fc.set(fc.get() + 1);
                    Some(px.clone())
                })
                .link_favicon_key(fk);
            col().w(680.0).child(md.render(&s.style).key("md"))
        },
        (720.0, 3200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(help_calls.get() > 0 && fav_calls.get() > 0);

    // Streaming token append: ZERO settled block rebuilds, 2 full chunks + 2 blocks = 4 lookups,
    // and ZERO re-queries of keyed link_help / link_favicon!
    reset_block_builds();
    reset_memo_lookups();
    help_calls.set(0);
    fav_calls.set(0);
    rt.update(|s, _| s.src.push_str(" token1"));
    rt.frame(1.0 / 60.0);
    assert_eq!(block_builds(), 0, "settled link blocks and chunks must stay memoised across streaming tokens");
    assert_eq!(memo_lookups(), 4, "c0 (with links) + c1 (plain) + b64 + b65 = 4 memo lookups");
    assert_eq!((help_calls.get(), fav_calls.get()), (0, 0), "keyed link_help/link_favicon must not re-run on memo hit");

    // Verify wired handlers and tooltip on the memoised link in c0.
    let (lx, ly) = rt.find("https://docs.example.test/guide").expect("guide link");
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.clicks, [(1, "https://docs.example.test/guide".into())]);
    rt.secondary_down(lx, ly);
    rt.secondary_up(lx, ly);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.secondaries, [(1, "https://docs.example.test/guide".into())]);
    rt.pointer_move(lx, ly);
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.hovers.last(), Some(&(1, Some("https://docs.example.test/guide".into()))));
    let help_of = |rt: &Runtime<State>| {
        rt.elements()
            .into_iter()
            .find(|e| e.role == "link" && e.key.as_deref() == Some("https://docs.example.test/guide"))
            .and_then(|e| e.help)
    };
    assert_eq!(help_of(&rt).as_deref(), Some("help-v1:https://docs.example.test/guide"));

    // Changing on_link_key invalidates ONLY link-bearing chunk c0 (32 blocks + 1..=2 inner table
    // rows; link-free c1 and b64/b65 stay cached) and updates the live click closure.
    let assert_only_c0 = |builds: usize, what: &str| {
        assert!(
            (32..=34).contains(&builds),
            "only link-bearing c0 should rebuild on {what} (c1 must stay cached), got {builds}"
        );
    };
    reset_block_builds();
    rt.update(|s, _| s.link_key = 2);
    rt.frame(5.0 / 60.0);
    assert_only_c0(block_builds(), "on_link_key");
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.state.clicks.last(), Some(&(2, "https://docs.example.test/guide".into())));
    let (cx, cy) = rt.find("https://cell.example.test/r").expect("table cell link");
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(6.5 / 60.0);
    assert_eq!(rt.state.clicks.last(), Some(&(2, "https://cell.example.test/r".into())));

    // Changing on_link_secondary_key invalidates c0 and updates the right-click closure.
    reset_block_builds();
    rt.update(|s, _| s.sec_key = 2);
    rt.frame(7.0 / 60.0);
    assert_only_c0(block_builds(), "on_link_secondary_key");
    rt.secondary_down(lx, ly);
    rt.secondary_up(lx, ly);
    rt.frame(8.0 / 60.0);
    assert_eq!(rt.state.secondaries.last(), Some(&(2, "https://docs.example.test/guide".into())));

    // Changing on_link_hover_key invalidates c0 and updates the hover closure.
    rt.pointer_move(0.0, 0.0);
    rt.frame(9.0 / 60.0);
    reset_block_builds();
    rt.update(|s, _| s.hover_key = 2);
    rt.frame(10.0 / 60.0);
    assert_only_c0(block_builds(), "on_link_hover_key");
    rt.pointer_move(lx, ly);
    rt.frame(11.0 / 60.0);
    assert_eq!(rt.state.hovers.last(), Some(&(2, Some("https://docs.example.test/guide".into()))));

    // Changing link_help_key invalidates c0 and updates tooltip text.
    reset_block_builds();
    help_calls.set(0);
    rt.update(|s, _| s.help_key = 2);
    rt.frame(12.0 / 60.0);
    assert_only_c0(block_builds(), "link_help_key");
    assert!(help_calls.get() > 0);
    assert_eq!(help_of(&rt).as_deref(), Some("help-v2:https://docs.example.test/guide"));

    // Changing link_favicon_key invalidates c0 and re-queries link_favicon.
    reset_block_builds();
    fav_calls.set(0);
    rt.update(|s, _| s.fav_key = 2);
    rt.frame(13.0 / 60.0);
    assert_only_c0(block_builds(), "link_favicon_key");
    assert!(fav_calls.get() > 0);
}

#[test]
fn unkeyed_capturing_link_handler_stays_unmemoised_and_never_serves_stale_capture() {
    use super::memo::{block_builds, reset_block_builds};

    struct State {
        src: String,
        tag: u64,
        clicked: Vec<u64>,
        style: MarkdownStyle,
    }
    let mut rt = Runtime::new(
        State {
            src: "Plain settled paragraph.\n\nSee [Link](https://example.test/a).\n\nTail:".into(),
            tag: 1,
            clicked: Vec::new(),
            style: MarkdownStyle::neutral(true),
        },
        |s: &State, _| {
            let tag = s.tag;
            col().w(480.0).child(
                Markdown::new(&s.src)
                    .streaming(true)
                    .on_link_tx(move |st: &mut State, _, _| st.clicked.push(tag))
                    .render(&s.style)
                    .key("md"),
            )
        },
        (520.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Updating the captured tag without a key must NOT serve a stale closure, while the plain
    // settled paragraph stays memoised (0 memoised block rebuilds).
    reset_block_builds();
    rt.update(|s, _| {
        s.tag = 2;
        s.src.push_str(" more");
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(block_builds(), 0, "plain settled block still hits memo; link block builds uncached");

    let (x, y) = rt.find("https://example.test/a").expect("link");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.clicked, [2], "unkeyed capturing closure must always observe latest capture");
}

#[cfg(feature = "syntax")]
#[test]
fn streaming_open_code_fence_keeps_settled_syntax_cache_clean_until_closed() {
    let settled_code = "fn settled_cached_fn(n: usize) -> usize { n * 2 }";
    let settled_prefix = format!("```rust\n{settled_code}\n```\n\n```rust\n");
    let mut rt = Runtime::new(
        settled_prefix,
        |s: &String, _| {
            col().w(680.0).child(
                Markdown::new(s.as_str())
                    .streaming(true)
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (720.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        crate::syntax::cache_contains(Some("rust"), settled_code),
        "closed first code fence must be cached in syntax::CACHE"
    );
    let (entries_before, bytes_before) = crate::syntax::cache_stats();

    // Stream lines + mid-line tokens into the open second fence.
    let mut t = 1.0 / 60.0;
    for i in 0..24 {
        rt.update(|s, _| s.push_str(&format!("let v_{i} = ")));
        rt.frame(t);
        t += 1.0 / 60.0;
        rt.update(|s, _| s.push_str(&format!("{i} + 1;\n")));
        rt.frame(t);
        t += 1.0 / 60.0;
    }
    assert_eq!(
        crate::syntax::cache_stats(),
        (entries_before, bytes_before),
        "live open fence streaming must not insert superseded prefixes into syntax::CACHE"
    );
    assert!(
        crate::syntax::cache_contains(Some("rust"), settled_code),
        "settled first code fence must stay in syntax::CACHE"
    );

    // Closing the second fence settles it and caches its final source once.
    let mut expected_second: String = (0..24).map(|i| format!("let v_{i} = {i} + 1;\n")).collect();
    expected_second.pop(); // parser strips trailing newline of a closed fence
    rt.update(|s, _| s.push_str("```\n"));
    rt.frame(t);
    assert!(
        crate::syntax::cache_contains(Some("rust"), &expected_second),
        "closed second code fence must be cached once settled"
    );
}

#[test]
fn swapping_capturing_link_closure_type_with_same_key_invalidates_via_type_id() {
    struct State {
        use_b: bool,
        tag: u64,
        events: Vec<(&'static str, u64, String)>,
        style: MarkdownStyle,
    }
    let mut rt = Runtime::new(
        State { use_b: false, tag: 1, events: Vec::new(), style: MarkdownStyle::neutral(true) },
        |s: &State, _| {
            let tag = s.tag;
            let md = Markdown::new("Open [Site](https://typeid.example.test/x).\n\nTail:").streaming(true);
            let md = if s.use_b {
                md.on_link_tx(move |st: &mut State, url, _| st.events.push(("b", tag, url.to_owned())))
            } else {
                md.on_link_tx(move |st: &mut State, url, _| st.events.push(("a", tag, url.to_owned())))
            };
            col().w(480.0).child(md.on_link_key(tag).render(&s.style).key("md"))
        },
        (520.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (x, y) = rt.find("https://typeid.example.test/x").expect("link");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [("a", 1, "https://typeid.example.test/x".into())]);

    // Same key (1), different closure type -> must invalidate via TypeId and run closure B.
    rt.update(|s, _| s.use_b = true);
    rt.frame(2.0 / 60.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(3.0 / 60.0);
    assert_eq!(
        rt.state.events,
        [
            ("a", 1, "https://typeid.example.test/x".into()),
            ("b", 1, "https://typeid.example.test/x".into()),
        ]
    );
}

#[test]
fn non_streaming_stream_key_reuses_chunk_index_memos_on_append() {
    use super::memo::{block_builds, reset_block_builds};
    use super::render::{memo_lookups, reset_memo_lookups};

    struct State {
        buf: AppendableSource,
        tick: u32,
        style: MarkdownStyle,
    }
    let mut initial: String = (0..64).map(|i| format!("VK{i:04}: settled paragraph.\n\n")).collect();
    initial.push_str("VK_TAIL: start");
    let mut rt = Runtime::new(
        State {
            buf: AppendableSource::with_text(0xC42A_0094, &initial),
            tick: 0,
            style: MarkdownStyle::neutral(true),
        },
        |s: &State, _| {
            let _ = s.tick;
            let md = Markdown::borrowed().stream_key(s.buf.stream_key()).render_str(&s.style, s.buf.as_str());
            col().w(600.0).child(md.key("md"))
        },
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Extending the trailing block hits both 32-block leaf memos (2 lookups) and rebuilds only block 64.
    reset_block_builds();
    reset_memo_lookups();
    rt.update(|s, _| s.buf.append(" more"));
    rt.frame(1.0 / 60.0);
    assert_eq!(memo_lookups(), 3, "64 settled blocks coalesce into 2 leaf memos plus 1 trailing block");
    assert_eq!(block_builds(), 1, "only the modified trailing block should rebuild");
    // Bidi identifier isolation wraps `VK_TAIL` (underscore) in LRI/PDI (`\u{2066}`/`\u{2069}`).
    assert!(rt.elements().into_iter().any(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.replace(['\u{2066}', '\u{2069}'], "") == "VK_TAIL: start more")));

    // Unchanged rebuild hits all 3 memos with zero block rebuilds.
    reset_block_builds();
    reset_memo_lookups();
    rt.update(|s, _| s.tick += 1);
    rt.frame(2.0 / 60.0);
    assert_eq!((memo_lookups(), block_builds()), (3, 0));
}

#[test]
fn static_root_memo_allows_keyed_callbacks_and_invalidates_on_changes() {
    const DOC: &str = "Read [docs](https://root-memo-keyed.example.test/a).\n\n```rust\nlet x = 1;\n```\n";

    struct State {
        tick: u32,
        width: f32,
        with_code_frame: bool,
        key_code: bool,
        code_key: u64,
        key_link: bool,
        link_key: u64,
        sec_key: u64,
        hover_key: u64,
        use_alt_link: bool,
        last_tag: u64,
        code_calls: Rc<Cell<usize>>,
    }
    let code_calls = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State {
            tick: 0,
            width: 520.0,
            with_code_frame: true,
            key_code: true,
            code_key: 1,
            key_link: true,
            link_key: 1,
            sec_key: 1,
            hover_key: 1,
            use_alt_link: false,
            last_tag: 0,
            code_calls: code_calls.clone(),
        },
        |s: &State, _| {
            let _ = (s.tick, s.last_tag);
            let st = MarkdownStyle::neutral(true).text_width(s.width);
            let (lk, sk, hk) = (s.link_key, s.sec_key, s.hover_key);
            let mut md = if s.with_code_frame {
                let cc = s.code_calls.clone();
                Markdown::borrowed().code_frame(move |card, _| {
                    cc.set(cc.get() + 1);
                    card
                })
            } else {
                Markdown::borrowed()
            };
            if s.key_code {
                md = md.code_frame_key(s.code_key);
            }
            md = if s.use_alt_link {
                md.on_link(move |st: &mut State, _| st.last_tag = lk.wrapping_add(100))
            } else {
                md.on_link(move |st: &mut State, _| st.last_tag = lk)
            };
            if s.key_link {
                md = md.on_link_key(lk);
            }
            let el = md
                .on_link_secondary(move |st: &mut State, _, _, _| st.last_tag = sk)
                .on_link_secondary_key(sk)
                .on_link_hover(move |st: &mut State, _, _, _| st.last_tag = hk)
                .on_link_hover_key(hk)
                .render_str(&st, DOC);
            col().w(s.width).child(el.key("md"))
        },
        (560.0, 400.0),
        Env::new(true, 1.0),
    );

    let mut t = 0.0f64;
    let mut step = |rt: &mut Runtime<State>, mutate: fn(&mut State)| -> usize {
        RENDERS.with(|n| n.set(0));
        rt.update(|s, _| mutate(s));
        t += 1.0 / 60.0;
        rt.frame(t);
        RENDERS.with(Cell::get)
    };

    RENDERS.with(|n| n.set(0));
    rt.frame(0.0);
    assert_eq!(RENDERS.with(Cell::get), 1);
    code_calls.set(0);

    assert_eq!(step(&mut rt, |s| s.tick += 1), 0, "unchanged keyed callbacks must hit root memo");
    assert_eq!(code_calls.get(), 0);
    assert_eq!(step(&mut rt, |s| s.code_key = 2), 1, "code_frame_key change must invalidate root memo");
    assert_eq!(code_calls.get(), 1);
    assert_eq!(step(&mut rt, |s| s.link_key = 2), 1, "on_link_key change must invalidate root memo");
    assert_eq!(step(&mut rt, |s| s.sec_key = 2), 1, "on_link_secondary_key change must invalidate root memo");
    assert_eq!(step(&mut rt, |s| s.hover_key = 2), 1, "on_link_hover_key change must invalidate root memo");
    assert_eq!(step(&mut rt, |s| s.width = 320.0), 1, "text_width change must invalidate keyed code_frame memo");
    assert_eq!(step(&mut rt, |s| s.use_alt_link = true), 1, "on_link TypeId swap with same key must invalidate");
    assert_eq!(step(&mut rt, |s| s.tick += 1), 0);
    assert_eq!(step(&mut rt, |s| s.with_code_frame = false), 1, "removing code_frame while keeping key must invalidate");
    assert_eq!(step(&mut rt, |s| s.tick += 1), 0);

    // Unkeyed `code_frame` or unkeyed capturing `on_link` must bypass root memo.
    assert_eq!(step(&mut rt, |s| { s.with_code_frame = true; s.key_code = false; }), 1);
    assert_eq!(step(&mut rt, |s| s.tick += 1), 1, "unkeyed code_frame must not cache");
    assert_eq!(step(&mut rt, |s| { s.key_code = true; s.key_link = false; }), 1);
    assert_eq!(step(&mut rt, |s| s.tick += 1), 1, "unkeyed capturing on_link must not cache");

    // Non-capturing `on_link` without an explicit key still hits root memo (matching `wire_memoable`).
    let mut zst_rt = Runtime::new(
        0u32,
        |tick: &u32, _| {
            let _ = tick;
            let st = MarkdownStyle::neutral(true);
            col().w(480.0).child(Markdown::borrowed().on_link(|_: &mut u32, _| {}).render_str(&st, DOC).key("md"))
        },
        (520.0, 300.0),
        Env::new(true, 1.0),
    );
    RENDERS.with(|n| n.set(0));
    zst_rt.frame(0.0);
    assert_eq!(RENDERS.with(Cell::get), 1);
    RENDERS.with(|n| n.set(0));
    zst_rt.update(|tick, _| *tick += 1);
    zst_rt.frame(1.0 / 60.0);
    assert_eq!(RENDERS.with(Cell::get), 0, "non-capturing on_link without key should hit root memo");
}

#[test]
fn static_root_memo_allows_keyed_help_favicon_diagram_and_code_wrap_hooks() {
    const DOC: &str = "Read [docs](https://root-memo-hooks.example.test/a) and `path`.\n\n```rust\nlet x = 1;\n```\n";
    macro_rules! keyed { ($m:expr, $k:expr, $f:ident) => {{ let m = $m; if let Some(v) = $k { m.$f(v) } else { m } }}; }

    #[derive(Clone, Copy)]
    enum Mode { Off, A(Option<u64>), B(Option<u64>) }
    #[derive(Clone, Copy)]
    enum Extra { None, LinkStyle, CodeLink }
    struct State {
        tick: u32, width: f32, with_code_frame: bool, code_key: u64, last_tag: u64,
        help: Mode, fav: Mode, diag: Mode, wrap: Mode, extra: Extra,
        calls: [Rc<Cell<usize>>; 4],
    }

    let calls: [Rc<Cell<usize>>; 4] = std::array::from_fn(|_| Rc::new(Cell::new(0)));
    let [hc0, fc0, wc0, cc0] = calls.clone();
    let mut rt = Runtime::new(
        State {
            tick: 0, width: 520.0, with_code_frame: true, code_key: 0, last_tag: 0,
            help: Mode::A(Some(0)), fav: Mode::A(Some(0)), diag: Mode::A(Some(0)), wrap: Mode::A(Some(0)),
            extra: Extra::None, calls,
        },
        |s: &State, _| {
            let _ = (s.tick, s.last_tag);
            let st = MarkdownStyle::neutral(true).link_icons(14.0, 4.0).text_width(s.width);
            let [hc, fc, wc, cc] = s.calls.clone();
            let lk = 0u64;
            let mut md = Markdown::borrowed()
                .on_link(move |st: &mut State, _| st.last_tag = lk).on_link_key(lk)
                .on_link_secondary(move |st: &mut State, _, _, _| st.last_tag = lk).on_link_secondary_key(lk)
                .on_link_hover(|st: &mut State, _, _, _| st.last_tag = 3);
            if s.with_code_frame {
                md = md.code_frame(move |card, _| { cc.set(cc.get() + 1); card }).code_frame_key(s.code_key);
            }
            md = match s.help {
                Mode::Off => md.link_help_key(0u64),
                Mode::A(k) => keyed!(md.link_help(move |u| { hc.set(hc.get() + 1); Some(format!("a:{u}:{k:?}")) }), k, link_help_key),
                Mode::B(k) => keyed!(md.link_help(move |u| { hc.set(hc.get() + 1); Some(format!("b:{u}:{k:?}")) }), k, link_help_key),
            };
            let px = rune::Pixels::new();
            px.set(2, 2, vec![1u8; 16]);
            md = match s.fav {
                Mode::Off => md.link_favicon_key(0u64),
                Mode::A(k) => keyed!(md.link_favicon(move |_| { let _ = k; fc.set(fc.get() + 1); Some(px.clone()) }), k, link_favicon_key),
                Mode::B(k) => keyed!(md.link_favicon(move |_| { let _ = k; fc.set(fc.get() + 1); Some(px.clone()) }), k, link_favicon_key),
            };
            md = match s.diag {
                Mode::Off => md.diagram_frame_key(0u64),
                Mode::A(k) | Mode::B(k) => keyed!(md.diagram_frame(move |card, _| { let _ = k; card }), k, diagram_frame_key),
            };
            md = match s.wrap {
                Mode::Off => md.code_wrap_key(0u64),
                Mode::A(k) | Mode::B(k) => keyed!(md.code_wrap(move |_, _| { wc.set(wc.get() + 1); k == Some(1) }), k, code_wrap_key),
            };
            let tick = s.tick;
            md = match s.extra {
                Extra::None => md,
                Extra::LinkStyle => md.link_style(move |_| { let _ = tick; None }),
                Extra::CodeLink => md.code_link(Color::WHITE, move |_| { let _ = tick; None }),
            };
            col().w(s.width).child(md.render_str(&st, DOC).key("md"))
        },
        (560.0, 400.0),
        Env::new(true, 1.0),
    );

    let mut t = 0.0f64;
    let mut step = |rt: &mut Runtime<State>, mutate: fn(&mut State)| -> usize {
        RENDERS.with(|n| n.set(0));
        rt.update(|s, _| mutate(s));
        t += 1.0 / 60.0;
        rt.frame(t);
        RENDERS.with(Cell::get)
    };
    let zero_calls = || { hc0.set(0); fc0.set(0); wc0.set(0); cc0.set(0); };

    RENDERS.with(|n| n.set(0));
    rt.frame(0.0);
    assert_eq!(RENDERS.with(Cell::get), 1);
    assert!(hc0.get() > 0 && fc0.get() > 0 && wc0.get() > 0 && cc0.get() > 0);
    zero_calls();

    // Unchanged keyed callbacks hit root memo with zero hook invocations.
    assert_eq!(step(&mut rt, |s| s.tick += 1), 0, "all keyed hooks must hit root memo");
    assert_eq!((hc0.get(), fc0.get(), wc0.get(), cc0.get()), (0, 0, 0, 0));

    // Removing each hook while keeping key `0` stays disjoint from `Some(0)`.
    let toggle_cases: [(fn(&mut State), fn(&mut State), &str); 4] = [
        (|s: &mut State| s.help = Mode::Off, |s: &mut State| s.help = Mode::A(Some(0)), "link_help"),
        (|s: &mut State| s.fav = Mode::Off, |s: &mut State| s.fav = Mode::A(Some(0)), "link_favicon"),
        (|s: &mut State| s.diag = Mode::Off, |s: &mut State| s.diag = Mode::A(Some(0)), "diagram_frame"),
        (|s: &mut State| s.wrap = Mode::Off, |s: &mut State| s.wrap = Mode::A(Some(0)), "code_wrap"),
    ];
    for (off, on, name) in toggle_cases {
        assert_eq!(step(&mut rt, off), 1, "removing {name} with key 0 must invalidate");
        assert_eq!(step(&mut rt, |s| s.tick += 1), 0, "removed {name} must remain cached");
        let _ = step(&mut rt, on);
    }

    // Flipping each key `0 -> 1` invalidates and re-runs the hook; TypeId swap invalidates too.
    hc0.set(0);
    assert_eq!(step(&mut rt, |s| s.help = Mode::A(Some(1))), 1, "link_help_key flip");
    assert!(hc0.get() > 0);
    fc0.set(0);
    assert_eq!(step(&mut rt, |s| s.fav = Mode::A(Some(1))), 1, "link_favicon_key flip");
    assert!(fc0.get() > 0);
    assert_eq!(step(&mut rt, |s| s.diag = Mode::A(Some(1))), 1, "diagram_frame_key flip");
    wc0.set(0);
    assert_eq!(step(&mut rt, |s| s.wrap = Mode::A(Some(1))), 1, "code_wrap_key flip");
    assert!(wc0.get() > 0);
    cc0.set(0);
    assert_eq!(step(&mut rt, |s| s.code_key = 1), 1, "code_frame_key flip");
    assert!(cc0.get() > 0);
    assert_eq!(step(&mut rt, |s| s.help = Mode::B(Some(1))), 1, "link_help TypeId swap");
    assert_eq!(step(&mut rt, |s| s.fav = Mode::B(Some(1))), 1, "link_favicon TypeId swap");
    assert_eq!(step(&mut rt, |s| s.tick += 1), 0);

    // Without `code_frame`, `text_width` changes do not invalidate the remaining keyed hooks.
    assert_eq!(step(&mut rt, |s| s.with_code_frame = false), 1);
    assert_eq!(step(&mut rt, |s| s.width = 360.0), 0, "hooks without code_frame do not read text_width");
    let _ = step(&mut rt, |s| s.with_code_frame = true);

    // Unkeyed capturing hooks, `link_style`, and `code_link` must bypass root memo.
    let unkeyed_cases: [(fn(&mut State), fn(&mut State), &str); 6] = [
        (|s: &mut State| s.help = Mode::A(None), |s: &mut State| s.help = Mode::A(Some(1)), "link_help"),
        (|s: &mut State| s.fav = Mode::A(None), |s: &mut State| s.fav = Mode::A(Some(1)), "link_favicon"),
        (|s: &mut State| s.diag = Mode::A(None), |s: &mut State| s.diag = Mode::A(Some(1)), "diagram_frame"),
        (|s: &mut State| s.wrap = Mode::A(None), |s: &mut State| s.wrap = Mode::A(Some(1)), "code_wrap"),
        (|s: &mut State| s.extra = Extra::LinkStyle, |s: &mut State| s.extra = Extra::None, "link_style"),
        (|s: &mut State| s.extra = Extra::CodeLink, |s: &mut State| s.extra = Extra::None, "code_link"),
    ];
    for (set_unkeyed, restore, name) in unkeyed_cases {
        let _ = step(&mut rt, set_unkeyed);
        assert_eq!(step(&mut rt, |s| s.tick += 1), 1, "unkeyed {name} must bypass root memo");
        let _ = step(&mut rt, restore);
    }

    // Even a non-capturing `link_help` without a key must bypass root memo (may read global state).
    let mut zst_rt = Runtime::new(0u32, |tick: &u32, _| {
        let _ = tick;
        let el = Markdown::borrowed().on_link(|_: &mut u32, _| {}).link_help(|_| None).render_str(&MarkdownStyle::neutral(true), DOC);
        col().w(480.0).child(el.key("md"))
    }, (520.0, 300.0), Env::new(true, 1.0));
    zst_rt.frame(0.0);
    RENDERS.with(|n| n.set(0));
    zst_rt.update(|tick, _| *tick += 1);
    zst_rt.frame(1.0 / 60.0);
    assert_eq!(RENDERS.with(Cell::get), 1, "unkeyed non-capturing link_help must bypass root memo");
}
