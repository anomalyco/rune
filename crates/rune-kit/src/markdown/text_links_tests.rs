use std::cell::{Cell, RefCell};

use super::*;
use rune::{Cx, Env, Key, KeyEvent, Mods, Runtime};

fn find_mentions(run: &str) -> Vec<TextLink> {
    let mut out = Vec::new();
    for (at, m) in run.match_indices("@410/8") {
        out.push(TextLink::new(at..at + m.len(), "parcel:410/8").text("Block 410, parcel 8"));
    }
    for (at, m) in run.match_indices("#123") {
        out.push(TextLink::new(at..at + m.len(), "issue:123"));
    }
    for (at, m) in run.match_indices("FOO-42") {
        out.push(TextLink::new(at..at + m.len(), "ticket:FOO-42"));
    }
    out
}

#[test]
fn link_inline_links_custom_patterns_and_respects_excluded_ranges() {
    let src = concat!(
        "See #123, FOO-42, `@123 #123`, [keep #123](https://example.com), ",
        "https://example.com/FOO-42 and **bold #123**.",
    );
    let blocks = parse(src);
    let Block::Para(inl) = &blocks[0] else { panic!("{blocks:?}") };

    let (linked, edits) = link_inline(inl, &[], &find_mentions).expect("matches found");
    assert!(edits.is_empty(), "no replacement text -> no edits");
    assert_eq!(linked.text, inl.text);

    let targets: Vec<(&str, &str)> = linked
        .links
        .iter()
        .map(|(a, b, u)| (&linked.text[*a..*b], u.as_str()))
        .collect();
    assert_eq!(
        targets,
        [
            ("#123", "issue:123"),
            ("FOO-42", "ticket:FOO-42"),
            ("keep #123", "https://example.com"),
            ("https://example.com/FOO-42", "https://example.com/FOO-42"),
            ("#123", "issue:123"),
        ]
    );
    let link_spans: Vec<(usize, usize)> = linked
        .spans
        .iter()
        .filter(|s| s.2 == Style::Link)
        .map(|&(a, b, _)| (a as usize, b as usize))
        .collect();
    let link_ranges: Vec<(usize, usize)> = linked.links.iter().map(|&(a, b, _)| (a, b)).collect();
    assert_eq!(link_spans, link_ranges);
}

#[test]
fn emphasis_does_not_split_runs_and_preserves_surrounding_styles() {
    let seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let seen_c = seen.clone();
    let src = "Check **see @410/8 now** and *@410*/8 and ~~@410/8~~.";
    let blocks = parse(src);
    let Block::Para(inl) = &blocks[0] else { panic!("{blocks:?}") };

    let (linked, edits) = link_inline(inl, &[], &move |run: &str| {
        seen_c.borrow_mut().push(run.to_owned());
        find_mentions(run)
    })
    .expect("matches found");

    // Emphasis never splits a run: the whole paragraph is passed as one run.
    assert_eq!(*seen.borrow(), ["Check see @410/8 now and @410/8 and @410/8."]);
    assert_eq!(
        linked.text,
        "Check see Block 410, parcel 8 now and Block 410, parcel 8 and Block 410, parcel 8."
    );
    assert_eq!(edits.len(), 3);

    let strong_texts: Vec<&str> = linked
        .spans
        .iter()
        .filter(|s| s.2 == Style::Strong)
        .map(|&(a, b, _)| &linked.text[a as usize..b as usize])
        .collect();
    assert_eq!(strong_texts, ["see Block 410, parcel 8 now"]);

    let strike_texts: Vec<&str> = linked
        .spans
        .iter()
        .filter(|s| s.2 == Style::Strike)
        .map(|&(a, b, _)| &linked.text[a as usize..b as usize])
        .collect();
    assert_eq!(strike_texts, ["Block 410, parcel 8"]);

    // Partial inner emphasis (`*@410*/8`) drops cleanly without invalid UTF-8 slices.
    for &(a, b, _) in &linked.spans {
        let (a, b) = (a as usize, b as usize);
        assert!(a < b && linked.text.is_char_boundary(a) && linked.text.is_char_boundary(b));
    }
}

#[test]
fn drops_invalid_empty_oob_non_boundary_and_overlapping_links() {
    let blocks = parse("héllo @a@b world");
    let Block::Para(inl) = &blocks[0] else { panic!("{blocks:?}") };
    let a_at = inl.text.find("@a").unwrap();
    let b_at = inl.text.find("@b").unwrap();
    let w_at = inl.text.find("world").unwrap();

    let (linked, _) = link_inline(inl, &[], &|run: &str| {
        vec![
            // Invalid: empty, reversed, out-of-bounds, off UTF-8 boundary ('é' is bytes 1..3), empty text.
            TextLink::new(0..0, "empty"),
            #[allow(clippy::reversed_empty_ranges)]
            TextLink::new(4..2, "reversed"),
            TextLink::new(0..run.len() + 1, "oob"),
            TextLink::new(2..4, "mid-char"),
            TextLink::new(a_at..a_at + 2, "empty-rep").text(""),
            // Out-of-order non-overlapping + adjacent + overlapping pairs.
            TextLink::new(w_at..w_at + 5, "target:world").text("Earth"),
            TextLink::new(b_at..b_at + 2, "target:b"),
            TextLink::new(a_at..a_at + 2, "target:a").text("Alpha"),
            // Ties / overlaps against `a_at..a_at+2` and `w_at..w_at+5` must be dropped.
            TextLink::new(a_at..a_at + 2, "target:a-dup"),
            TextLink::new(a_at + 1..b_at + 1, "target:overlap"),
            TextLink::new(w_at + 2..w_at + 5, "target:world-overlap"),
        ]
    })
    .expect("valid links kept");

    assert_eq!(linked.text, "héllo Alpha@b Earth");
    let targets: Vec<(&str, &str)> = linked
        .links
        .iter()
        .map(|(a, b, u)| (&linked.text[*a..*b], u.as_str()))
        .collect();
    assert_eq!(
        targets,
        [("Alpha", "target:a"), ("@b", "target:b"), ("Earth", "target:world")]
    );
}

#[test]
fn excluded_inline_images_and_math_are_not_scanned() {
    let src = "*![@410/8](pic.png)* and @410/8";
    let ((blocks, _, _, _, maps), meta) = doc_cached_with_meta(src, Dialect::default());
    let wire = TextLinksWire { id: (1, 1), find: Rc::new(find_mentions) };
    let (linked, _, _) = apply(&blocks, &maps, &meta, &wire);
    let Block::Para(inl) = &linked[0] else { panic!("{linked:?}") };
    assert_eq!(inl.text, "@410/8 and Block 410, parcel 8");
    assert_eq!(inl.links.len(), 1);
    assert_eq!(&inl.text[inl.links[0].0..inl.links[0].1], "Block 410, parcel 8");

    #[cfg(feature = "math")]
    {
        let msrc = "Value $@410/8$ vs @410/8.";
        let ((mb, _, _, _, mm), mmeta) = doc_cached_with_meta(msrc, Dialect::default());
        let (ml, _, _) = apply(&mb, &mm, &mmeta, &wire);
        let Block::Para(minl) = &ml[0] else { panic!("{ml:?}") };
        assert_eq!(minl.text, "Value $@410/8$ vs Block 410, parcel 8.");
        assert_eq!(minl.links.len(), 1);
    }
}

#[test]
fn remap_span_map_moves_highlights_across_longer_shorter_and_emphasis_split_replacements() {
    let src = "See @410/8, *@410*/8 and @very-long-id after.";
    let ((blocks, _, _, _, maps), meta) = doc_cached_with_meta(src, Dialect::default());
    let wire = TextLinksWire {
        id: (2, 2),
        find: Rc::new(|run: &str| {
            let mut out = find_mentions(run);
            for (at, m) in run.match_indices("@very-long-id") {
                out.push(TextLink::new(at..at + m.len(), "short:1").text("OK"));
            }
            out
        }),
    };
    let (linked, linked_maps, _) = apply(&blocks, &maps, &meta, &wire);
    let Block::Para(inl) = &linked[0] else { panic!("{linked:?}") };
    let BlockMap::Inline(smap) = &linked_maps[0] else { panic!("{linked_maps:?}") };
    assert_eq!(inl.text, "See Block 410, parcel 8, Block 410, parcel 8 and OK after.");

    // `find` still searches the source as written, and the remapped SpanMap lands on drawn text.
    let m_parcel = find(src, "@410/8", Case::Sensitive);
    assert_eq!(m_parcel.len(), 2);
    assert_eq!(
        smap.map_ranges(&m_parcel[0], &inl.text)
            .into_iter()
            .map(|r| &inl.text[r])
            .collect::<Vec<_>>(),
        ["Block 410, parcel 8"]
    );
    assert_eq!(
        smap.map_ranges(&m_parcel[1], &inl.text)
            .into_iter()
            .map(|r| &inl.text[r])
            .collect::<Vec<_>>(),
        ["Block 410, parcel 8"]
    );

    let m_short = find(src, "@very-long-id", Case::Sensitive);
    assert_eq!(
        smap.map_ranges(&m_short[0], &inl.text)
            .into_iter()
            .map(|r| &inl.text[r])
            .collect::<Vec<_>>(),
        ["OK"]
    );

    let m_after = find(src, "after", Case::Sensitive);
    assert_eq!(
        smap.map_ranges(&m_after[0], &inl.text)
            .into_iter()
            .map(|r| &inl.text[r])
            .collect::<Vec<_>>(),
        ["after"]
    );
}

#[test]
fn identical_blocks_at_different_offsets_keep_distinct_source_maps() {
    let src = "See @410/8 end.\n\nSee @410/8 end.";
    let ((blocks, _, _, _, maps), meta) = doc_cached_with_meta(src, Dialect::default());
    let wire = TextLinksWire { id: (3, 3), find: Rc::new(find_mentions) };
    let (linked, linked_maps, _) = apply(&blocks, &maps, &meta, &wire);
    let matches = find(src, "end", Case::Sensitive);
    assert_eq!(matches.len(), 2);

    for i in 0..2 {
        let Block::Para(inl) = &linked[i] else { panic!() };
        let BlockMap::Inline(smap) = &linked_maps[i] else { panic!() };
        let hit = smap.map_ranges(&matches[i], &inl.text);
        assert_eq!(hit.iter().map(|r| &inl.text[r.clone()]).collect::<Vec<_>>(), ["end"]);
        // The other block's source range must not highlight this block.
        assert!(smap.map_ranges(&matches[1 - i], &inl.text).is_empty());
    }
}

#[test]
fn cache_isolates_closures_relinks_on_key_without_reparse_and_never_poisons_parse_cache() {
    let src = "Unique text_links cache test: @410/8 and #123.";
    let calls_a = Rc::new(Cell::new(0usize));
    let calls_b = Rc::new(Cell::new(0usize));

    let kit = Kit::neutral(true);
    let ca = calls_a.clone();
    let _ = Markdown::new(src)
        .text_links(1u64, move |run| {
            ca.set(ca.get() + 1);
            find_mentions(run)
        })
        .build(&kit);
    assert_eq!(calls_a.get(), 1);

    // Same closure type + same key hits the cache (0 extra calls, 0 reparses).
    let parses_before = PARSES.get();
    let cb = calls_b.clone();
    let render_a = |rev: u64, counter: Rc<Cell<usize>>| {
        Markdown::new(src)
            .text_links(rev, move |run| {
                counter.set(counter.get() + 1);
                run.match_indices("@410/8")
                    .map(|(at, m)| TextLink::new(at..at + m.len(), format!("parcel:{rev}")).text(format!("Rev {rev}")))
                    .collect()
            })
            .on_link(|_: &mut (), _| {})
            .build(&kit)
    };
    let _ = render_a(10, cb.clone());
    assert_eq!(cb.get(), 1);
    let _ = render_a(10, cb.clone());
    assert_eq!(cb.get(), 1, "same key + same closure type must hit text_links cache");
    assert_eq!(PARSES.get(), parses_before, "cached Markdown parse reused");

    // Changing `key` relinks without reparsing Markdown.
    let _ = render_a(11, cb.clone());
    assert_eq!(cb.get(), 2, "new key must relink");
    assert_eq!(PARSES.get(), parses_before, "new key must not reparse Markdown");

    // Distinct closure type with the exact same key does not collide.
    let other_called = Rc::new(Cell::new(false));
    let oc = other_called.clone();
    let _ = Markdown::new(src)
        .text_links(10u64, move |run| {
            oc.set(true);
            run.match_indices("#123").map(|(at, m)| TextLink::new(at..at + m.len(), "other:123")).collect()
        })
        .build(&kit);
    assert!(other_called.get(), "different closure type with same key must not collide");

    // Shared parse cache and `find` remain completely untouched (unpoisoned).
    let raw = parse_cached(src);
    let Block::Para(raw_inl) = &raw[0] else { panic!() };
    assert_eq!(raw_inl.text, src);
    assert!(raw_inl.links.is_empty());
    assert_eq!(find(src, "@410/8", Case::Sensitive).len(), 1);
}

#[test]
fn streaming_calls_text_links_only_for_arriving_blocks_and_keeps_settled_memoised() {
    struct App {
        src: String,
        rev: u64,
        calls: Rc<RefCell<Vec<String>>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let calls = s.calls.clone();
        let rev = s.rev;
        col().w(520.0).child(
            Markdown::new(s.src.clone())
                .streaming(true)
                .text_links(rev, move |run| {
                    calls.borrow_mut().push(run.to_owned());
                    run.match_indices("@410/8")
                        .map(|(at, m)| {
                            TextLink::new(at..at + m.len(), "parcel:410/8")
                                .text(format!("Parcel v{rev}"))
                        })
                        .collect()
                })
                .on_link(|_: &mut App, _| {})
                .render(&MarkdownStyle::neutral(true))
                .key("md"),
        )
    }

    let base = concat!(
        "Settled para with @410/8 here.\n\n",
        "- Settled list item @410/8\n- Second settled item\n\n",
        "| Col |\n| --- |\n| Settled cell @410/8 |\n\n",
        "Trailing open block ",
    );
    let calls = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App { src: base.into(), rev: 1, calls: calls.clone() },
        view,
        (520.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!calls.borrow().is_empty());
    calls.borrow_mut().clear();

    // Appending to the trailing block calls `f` ONLY for the trailing block, and settled blocks stay memoised.
    reset_block_builds();
    rt.update(|s, tx| {
        tx.instant();
        s.src.push_str("with @410/8");
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(block_builds(), 0, "settled blocks must stay memoised across stream tokens");
    let seen = calls.borrow().clone();
    assert_eq!(seen, ["Trailing open block with @410/8"]);

    // Bumping `rev` relinks settled blocks with 0 Markdown reparses and updates drawn text.
    calls.borrow_mut().clear();
    let parses_before = PARSES.get();
    rt.update(|s, tx| {
        tx.instant();
        s.rev = 2;
    });
    rt.frame(2.0 / 60.0);
    assert_eq!(PARSES.get(), parses_before, "key change must not reparse Markdown");
    let all_text: String = rt.elements().into_iter().filter_map(|e| e.text).collect::<Vec<_>>().join("\n");
    assert!(all_text.contains("Parcel v2"), "drawn text updated for new key: {all_text:?}");
    assert!(!all_text.contains("Parcel v1"), "old label replaced: {all_text:?}");
}

#[test]
fn text_links_integrates_with_link_targets_style_help_ring_and_tab_stops() {
    #[derive(Default)]
    struct App {
        opened: Vec<String>,
        allow_secret: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let allow_secret = s.allow_secret;
        let bg = Color { r: 0.2, g: 0.3, b: 0.9, a: 0.25 };
        col().w(520.0).child(
            Markdown::new("Check @410/8 and @secret/9.")
                .text_links(1u64, |run| {
                    let mut out = Vec::new();
                    for (at, m) in run.match_indices("@410/8") {
                        out.push(TextLink::new(at..at + m.len(), "parcel:410/8").text("Block 410, parcel 8"));
                    }
                    for (at, m) in run.match_indices("@secret/9") {
                        out.push(TextLink::new(at..at + m.len(), "secret:9"));
                    }
                    out
                })
                .link_targets(move |url| url.starts_with("parcel:") || (allow_secret && url.starts_with("secret:")))
                .link_style(move |url| url.starts_with("parcel:").then_some((Span::new(0, 0).bg(bg, 2.0), LinkPaint::new())))
                .link_ring(|url| url.starts_with("parcel:").then_some((Color::WHITE, 1.0)))
                .link_help(|url| Some(format!("Jump to {url}")))
                .on_link(|s: &mut App, url| s.opened.push(url.to_owned()))
                .render(&MarkdownStyle::neutral(true)),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (520.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let links: Vec<(String, Option<String>)> = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "link")
        .map(|e| (e.key.unwrap_or_default(), e.help))
        .collect();
    assert_eq!(links, [("parcel:410/8".into(), Some("Jump to parcel:410/8".into()))]);
    assert!(rt.find("secret:9").is_none());

    // Clicking the custom text link reaches `on_link` with its target.
    let (x, y) = rt.find("parcel:410/8").expect("text link present");
    rt.pointer_move(x, y);
    rt.frame(0.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.opened, ["parcel:410/8"]);

    // Tab stops visit only allowed text links.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    let focused = rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
    assert_eq!(focused.as_deref(), Some("parcel:410/8"));

    // Enabling `secret:` in `link_targets` activates the second text link immediately.
    rt.update(|s, _| s.allow_secret = true);
    rt.frame(0.0);
    assert!(rt.find("secret:9").is_some());
}