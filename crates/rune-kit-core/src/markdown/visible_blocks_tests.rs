//! Headless tests for [`Markdown::on_visible_blocks`] and [`Markdown::on_visible_blocks_key`]
//! across eager (`<= 32` and `> 32` blocks) and windowed (`windowed(true)`) documents, mixed
//! block heights, zero-rebuild scroll bookkeeping, empty documents, sibling offsets, source copy,
//! custom block keys, and whole-document memoisation.

use std::fmt::Write as _;

use rune::{Cx, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec};

use super::*;

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

/// Document with widely varying block heights (short headings, tall fenced code blocks, tables,
/// multi-item lists, block quotes, and paragraphs) where a linear scroll-offset ratio drifts.
fn make_varied_doc(blocks: usize) -> String {
    let mut out = String::new();
    for i in 0..blocks {
        if i > 0 {
            out.push('\n');
        }
        match i % 6 {
            0 => writeln!(out, "## Heading {i}").unwrap(),
            1 => {
                writeln!(out, "```rust").unwrap();
                for line in 0..12 {
                    writeln!(out, "let b{i}_line{line} = {line};").unwrap();
                }
                writeln!(out, "```").unwrap();
            }
            2 => writeln!(out, "Short paragraph {i}.").unwrap(),
            3 => {
                writeln!(out, "| ColA | ColB |").unwrap();
                writeln!(out, "| --- | --- |").unwrap();
                for r in 0..6 {
                    writeln!(out, "| row-{i}-{r} | val-{r} |").unwrap();
                }
            }
            4 => {
                for item in 0..5 {
                    writeln!(out, "- List {i} item {item}").unwrap();
                }
            }
            _ => writeln!(out, "> Quote {i}\n>\n> Second quote paragraph {i}.").unwrap(),
        }
    }
    out
}

fn top_level_block_index(e: &rune::runtime::ElementInfo, vblocks_prefix: &str) -> Option<usize> {
    if e.exiting {
        return None;
    }
    let rest = e.path.strip_prefix(vblocks_prefix)?;
    if rest.contains('/') {
        return None;
    }
    rest.strip_prefix('b')?.parse::<usize>().ok()
}

fn vblocks_prefix<S: 'static>(rt: &Runtime<S>) -> String {
    let vblocks = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("vblocks"))
        .expect("vblocks must mount");
    format!("{}/", vblocks.path)
}

fn mounted_block_indices<S: 'static>(rt: &Runtime<S>) -> Vec<usize> {
    let prefix = vblocks_prefix(rt);
    let mut out: Vec<usize> = rt
        .elements()
        .into_iter()
        .filter_map(|e| top_level_block_index(&e, &prefix))
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Computes the exact range of mounted top-level `vblocks/b{i}` blocks whose rendered rects
/// overlap the viewport (`[vp_top, vp_bottom)`).
fn rect_overlapping_blocks<S: 'static>(rt: &Runtime<S>, vp_key: &str) -> Range<usize> {
    let els = rt.elements();
    let vp = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some(vp_key)).expect("viewport");
    let prefix = format!(
        "{}/",
        els.iter().find(|e| !e.exiting && e.key.as_deref() == Some("vblocks")).expect("vblocks").path
    );
    let vp_top = vp.rect[1];
    let vp_bottom = vp.rect[1] + vp.rect[3];
    let mut first: Option<usize> = None;
    let mut last: Option<usize> = None;
    for e in &els {
        let Some(idx) = top_level_block_index(e, &prefix) else {
            continue;
        };
        let top = e.rect[1];
        let bottom = e.rect[1] + e.rect[3];
        if bottom > vp_top + 0.5 && top < vp_bottom - 0.5 {
            first = Some(first.map_or(idx, |f| f.min(idx)));
            last = Some(last.map_or(idx + 1, |l| l.max(idx + 1)));
        }
    }
    match (first, last) {
        (Some(a), Some(b)) => a..b,
        _ => 0..0,
    }
}

#[test]
fn eager_and_windowed_report_exact_visible_blocks_across_varied_heights() {
    for (label, count, windowed, expect_all_mounted) in [
        ("eager-small", 18, false, true),
        ("windowed-small-stays-mounted", 18, true, true),
        ("eager-large", 60, false, true),
        ("windowed-large", 80, true, false),
    ] {
        struct S {
            src: String,
            style: MarkdownStyle,
            windowed: bool,
            visible: Option<Range<usize>>,
            reports: Vec<Range<usize>>,
            views: Rc<Cell<usize>>,
        }
        fn view(s: &S, _: &mut Cx<S>) -> El {
            s.views.set(s.views.get() + 1);
            col().w_full().h_full().child(
                col()
                    .key("vp")
                    .size(400.0, 220.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        Markdown::new(s.src.as_str())
                            .key("doc")
                            .windowed(s.windowed)
                            .on_visible_blocks(|s: &mut S, range| {
                                s.visible = Some(range.clone());
                                s.reports.push(range);
                                false
                            })
                            .render(&s.style),
                    ),
            )
        }

        let src = make_varied_doc(count);
        assert_eq!(parse(&src).len(), count);
        let style = MarkdownStyle::neutral(true).text_width(400.0);
        let views = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            S {
                src,
                style,
                windowed,
                visible: None,
                reports: Vec::new(),
                views: Rc::clone(&views),
            },
            view,
            (400.0, 220.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);

        let mounted = mounted_block_indices(&rt);
        if expect_all_mounted {
            assert_eq!(mounted.len(), count, "{label}: eager/small doc must keep all {count} blocks mounted");
        } else {
            assert!(
                mounted.len() < count,
                "{label}: windowed large doc must cull offscreen blocks (mounted {} of {count})",
                mounted.len()
            );
        }

        let initial = rt.state.visible.clone().unwrap_or_else(|| panic!("{label}: expected initial report"));
        let expected0 = rect_overlapping_blocks(&rt, "vp");
        assert_eq!(initial.start, 0, "{label}: starts at block 0");
        assert!(
            initial.start <= expected0.start && initial.end >= expected0.end && !initial.is_empty(),
            "{label}: initial report {initial:?} must match rendered overlap {expected0:?}"
        );
        assert!(initial.end < count, "{label}: initial report {initial:?} must be viewport-only, not 0..{count}");

        // Scrolling while returning `false` updates the reported range with zero extra view builds.
        let views_before = views.get();
        for target_y in [400.0_f32, 1200.0, 2400.0, 0.0] {
            rt.update(move |_, tx| {
                tx.scroll_to_instant("vp", 0.0, target_y);
                tx.live_only();
            });
            settle(&mut rt);
            let got = rt.state.visible.clone().expect("visible range");
            let expected = rect_overlapping_blocks(&rt, "vp");
            assert!(
                got.start <= expected.start
                    && got.end >= expected.end
                    && expected.start.saturating_sub(got.start) <= 1
                    && got.end.saturating_sub(expected.end) <= 1,
                "{label} at y={target_y}: reported {got:?} drifted from rendered rects {expected:?}"
            );
            if expect_all_mounted {
                assert_eq!(
                    mounted_block_indices(&rt).len(),
                    count,
                    "{label} at y={target_y}: all blocks stay mounted"
                );
            }
        }
        assert_eq!(
            views.get(),
            views_before,
            "{label}: returning false from on_visible_blocks must skip view rebuilds while scrolling"
        );
    }
}

#[test]
fn returning_true_rebuilds_view_and_grows_across_window_threshold() {
    struct S {
        src: String,
        style: MarkdownStyle,
        top_block: usize,
        views: Rc<Cell<usize>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        col()
            .w_full()
            .h_full()
            .child(text(format!("top={}", s.top_block)).key("status"))
            .child(
                col()
                    .key("vp")
                    .size(360.0, 180.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        Markdown::new(s.src.as_str())
                            .key("doc")
                            .windowed(true)
                            .on_visible_blocks(|s: &mut S, range| {
                                let next = range.start;
                                if s.top_block != next {
                                    s.top_block = next;
                                    true
                                } else {
                                    false
                                }
                            })
                            .render(&s.style),
                    ),
            )
    }

    let style = MarkdownStyle::neutral(true).text_width(360.0);
    let views = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        S {
            src: make_varied_doc(12),
            style,
            top_block: 0,
            views: Rc::clone(&views),
        },
        view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert_eq!(mounted_block_indices(&rt).len(), 12, "below 32 blocks stays fully mounted");
    assert_eq!(rt.state.top_block, 0);

    // Scroll in small mode: returning `true` rebuilds the view so the status label updates.
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 500.0));
    settle(&mut rt);
    assert!(rt.state.top_block > 0, "scrolled past block 0");
    let status = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("status"))
        .and_then(|e| e.text)
        .expect("status label");
    assert_eq!(status, format!("top={}", rt.state.top_block));

    // Grow across WINDOW_BLOCKS_MIN (12 -> 70 blocks): switches cleanly to windowed culling
    // without losing visible-block tracking.
    rt.update(|s, _| s.src = make_varied_doc(70));
    settle(&mut rt);
    let mounted = mounted_block_indices(&rt);
    assert!(mounted.len() < 70, "above 32 blocks switches to windowed culling (mounted {})", mounted.len());

    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 2500.0));
    settle(&mut rt);
    let expected = rect_overlapping_blocks(&rt, "vp");
    assert!(
        rt.state.top_block <= expected.start && expected.start.saturating_sub(rt.state.top_block) <= 1,
        "after growing past 32 blocks: top_block={} vs rendered overlap {expected:?}",
        rt.state.top_block
    );
}

#[test]
fn empty_document_and_header_offset_and_copy_source_and_custom_keys() {
    struct S {
        src: String,
        style: MarkdownStyle,
        header_h: f32,
        custom_keys: Vec<(usize, String)>,
        visible: Option<Range<usize>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut md = Markdown::new(s.src.as_str())
            .key("doc")
            .selectable(true)
            .copy_source(true)
            .on_visible_blocks(|s: &mut S, range| {
                s.visible = Some(range);
                false
            });
        if !s.custom_keys.is_empty() {
            md = md.block_keys(s.custom_keys.clone());
        }
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(360.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(el().key("banner").w_full().h(s.header_h))
                .child(md.render(&s.style)),
        )
    }

    let style = MarkdownStyle::neutral(true).text_width(360.0);
    let mut rt = Runtime::new(
        S {
            src: String::new(),
            style,
            header_h: 0.0,
            custom_keys: Vec::new(),
            visible: None,
        },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert_eq!(rt.state.visible, Some(0..0), "empty document reports 0..0");

    // Populate with a tall header above a multi-block Markdown inside the same scroll viewport.
    let doc = make_varied_doc(14);
    rt.update({
        let doc = doc.clone();
        move |s, _| {
            s.header_h = 300.0;
            s.src = doc;
        }
    });
    settle(&mut rt);
    assert_eq!(
        rt.state.visible,
        Some(0..0),
        "document wholly below a 300pt header in a 200pt viewport reports 0..0"
    );

    // Scroll to the start of the document (past the 300pt header): block 0 is at the top.
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 300.0));
    settle(&mut rt);
    let at_doc_top = rt.state.visible.clone().expect("at doc top");
    assert_eq!(at_doc_top.start, 0, "scrolling to header_h lands on block 0: {at_doc_top:?}");
    let expected_top = rect_overlapping_blocks(&rt, "vp");
    assert_eq!(at_doc_top.start, expected_top.start);

    // Scroll further into the document: header_h is subtracted from scroll offset.
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 900.0));
    settle(&mut rt);
    let at_mid = rt.state.visible.clone().expect("at mid");
    let expected_mid = rect_overlapping_blocks(&rt, "vp");
    assert!(
        at_mid.start > 0 && at_mid.start <= expected_mid.start && expected_mid.start - at_mid.start <= 1,
        "scrolled with 300pt header: got {at_mid:?} vs rendered {expected_mid:?}"
    );

    // `selectable(true).copy_source(true)` still copies verbatim Markdown source in eager mode.
    let short_doc = "# Heading A\n\nParagraph **one**.\n\nParagraph **two**.\n";
    rt.update(|s, _| {
        s.header_h = 0.0;
        s.src = short_doc.to_owned();
    });
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 0.0));
    settle(&mut rt);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.key(KeyEvent { key: Key::Command('a'), mods: Mods::CMD });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods::CMD });
    rt.frame(1.0 / 60.0);
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some(short_doc));

    // Custom `block_keys` keep accurate block indices.
    let mut doc_with_keys = String::new();
    let mut keys = Vec::new();
    for i in 0..20 {
        let start = doc_with_keys.len();
        keys.push((start, format!("sec-{i}")));
        writeln!(doc_with_keys, "Paragraph {i} with some body text to give height.\n").unwrap();
    }
    rt.update(move |s, _| {
        s.header_h = 0.0;
        s.src = doc_with_keys;
        s.custom_keys = keys;
    });
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 0.0));
    settle(&mut rt);
    let r0 = rt.state.visible.clone().expect("custom keys initial");
    assert_eq!(r0.start, 0);
    assert!(r0.end > 0 && r0.end < 20);

    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 300.0));
    settle(&mut rt);
    let r1 = rt.state.visible.clone().expect("custom keys scrolled");
    assert!(r1.start > 0 && r1.end > r1.start, "custom keys scrolled range: {r1:?}");

    // Shrinking back to empty reports 0..0 again.
    rt.update(|s, _| {
        s.src.clear();
        s.custom_keys.clear();
    });
    settle(&mut rt);
    assert_eq!(rt.state.visible, Some(0..0), "cleared document reports 0..0");
}

#[test]
fn memoisation_and_unused_default_path() {
    let style = MarkdownStyle::neutral(true).text_width(360.0);
    let src = make_varied_doc(10);

    // Unused default: no `vblocks` wrapper on eager or small windowed docs.
    let mut rt_def = Runtime::new(
        (src.clone(), style.clone()),
        |(src, st): &(String, MarkdownStyle), _| {
            col()
                .key("vp")
                .size(360.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(src.as_str()).windowed(true).render(st).key("doc"))
        },
        (360.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_def);
    assert!(!rt_def.elements().iter().any(|e| e.key.as_deref() == Some("vblocks")));

    // Non-capturing `on_visible_blocks` stays memoised automatically across unchanged renders.
    struct MemoState {
        src: String,
        style: MarkdownStyle,
        tick: u32,
        tag: u32,
        keyed: bool,
        last: Option<(u32, Range<usize>)>,
    }
    fn view_non_capturing(s: &MemoState, _: &mut Cx<MemoState>) -> El {
        let _ = s.tick;
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(360.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::new(s.src.as_str())
                        .key("memo-nc")
                        .on_visible_blocks(|s: &mut MemoState, r| {
                            s.last = Some((0, r));
                            false
                        })
                        .render(&s.style),
                ),
        )
    }

    RENDERS.with(|n| n.set(0));
    let mut rt_nc = Runtime::new(
        MemoState { src: src.clone(), style: style.clone(), tick: 0, tag: 0, keyed: false, last: None },
        view_non_capturing,
        (360.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_nc);
    let r0 = RENDERS.with(Cell::get);
    rt_nc.update(|s, _| s.tick += 1);
    settle(&mut rt_nc);
    assert_eq!(RENDERS.with(Cell::get), r0, "non-capturing on_visible_blocks must hit memo cache");

    // Capturing `on_visible_blocks` with `on_visible_blocks_key` hits memo while key is unchanged
    // and invalidates when key changes; without a key, it never serves a stale capture.
    fn view_capturing(s: &MemoState, _: &mut Cx<MemoState>) -> El {
        let _ = s.tick;
        let tag = s.tag;
        let mut md = Markdown::new(s.src.as_str()).key("memo-cap").on_visible_blocks(move |s: &mut MemoState, r| {
            s.last = Some((tag, r));
            false
        });
        if s.keyed {
            md = md.on_visible_blocks_key(tag);
        }
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(360.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(md.render(&s.style)),
        )
    }

    RENDERS.with(|n| n.set(0));
    let mut rt_cap = Runtime::new(
        MemoState { src, style, tick: 0, tag: 1, keyed: true, last: None },
        view_capturing,
        (360.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_cap);
    assert_eq!(rt_cap.state.last.as_ref().map(|x| x.0), Some(1));
    let k0 = RENDERS.with(Cell::get);
    rt_cap.update(|s, _| s.tick += 1);
    settle(&mut rt_cap);
    assert_eq!(RENDERS.with(Cell::get), k0, "keyed capturing handler hits memo while key is unchanged");

    rt_cap.update(|s, _| s.tag = 2);
    settle(&mut rt_cap);
    assert!(RENDERS.with(Cell::get) > k0, "changing on_visible_blocks_key invalidates memo");
    rt_cap.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 300.0));
    settle(&mut rt_cap);
    assert_eq!(rt_cap.state.last.as_ref().map(|x| x.0), Some(2), "new captured tag runs after key change");

    // Unkeyed capturing handler bypasses root memo so a changed capture always takes effect.
    rt_cap.update(|s, _| {
        s.keyed = false;
        s.tag = 3;
    });
    settle(&mut rt_cap);
    rt_cap.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 600.0));
    settle(&mut rt_cap);
    assert_eq!(rt_cap.state.last.as_ref().map(|x| x.0), Some(3), "unkeyed capturing handler uses fresh capture");
}
