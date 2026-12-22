use std::borrow::Cow;

use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use super::super::decode_entities_cow;
use super::*;

#[derive(Debug, Clone, Copy)]
struct ScratchStats {
    vecs: [(usize, usize); 9],
    cursors: (usize, usize, usize),
}

fn scratch_stats() -> Option<ScratchStats> {
    HTML_SERIALIZE_SCRATCH
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let s = slot.as_ref()?;
            Some(ScratchStats {
                vecs: [
                    (s.paras.len(), s.paras.capacity()),
                    (s.dirs_rtl.len(), s.dirs_rtl.capacity()),
                    (s.open_lists.len(), s.open_lists.capacity()),
                    (s.marks.active_marks.len(), s.marks.active_marks.capacity()),
                    (s.marks.active_pills.len(), s.marks.active_pills.capacity()),
                    (s.marks.sub.active.len(), s.marks.sub.active.capacity()),
                    (s.marks.span.bounds.len(), s.marks.span.bounds.capacity()),
                    (s.marks.span.covering.len(), s.marks.span.covering.capacity()),
                    (s.marks.span.overflow.len(), s.marks.span.overflow.capacity()),
                ],
                cursors: (s.marks.cursor, s.marks.sub.cursor, s.marks.sub.pos),
            })
        })
        .ok()
        .flatten()
}

fn rest_epoch() -> u64 {
    HTML_SERIALIZE_REST_EPOCH.try_with(Cell::get).unwrap_or(0)
}

fn hooks_registered() -> bool {
    HTML_SERIALIZE_HOOKS_REGISTERED.try_with(Cell::get).unwrap_or(false)
}

fn assert_clean_and_capped(stats: ScratchStats, cap: usize) {
    for (len, capacity) in stats.vecs {
        assert_eq!(len, 0, "pooled vector must be cleared before parking");
        assert!(capacity <= cap, "capacity {capacity} exceeded cap {cap}");
    }
    assert_eq!(stats.cursors, (0, 0, 0));
}

fn ref_escape_html(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn ref_escape_html_attr(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\0' => {}
            '\t' => out.push_str("&#9;"),
            '\r' => out.push_str("&#13;"),
            '\n' => out.push_str("&#10;"),
            _ => out.push(ch),
        }
    }
    out
}

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn ref_serialize_plain(edit: &TextEdit, range: Range<usize>) -> String {
    let start = range.start.min(edit.text.len());
    let end = range.end.min(edit.text.len()).max(start);
    if start == end && edit.blocks.is_empty() { return String::new(); }
    let all = edit.paragraphs();
    let mut paras = Vec::new();
    for p in &all {
        let p_end_nl = if p.range.end < edit.text.len() { p.range.end + 1 } else { p.range.end };
        if p.range.start <= end && p_end_nl >= start {
            let (ss, se) = (p.range.start.max(start), p.range.end.min(end));
            if ss <= se && (ss < se || start == end || (p.range.start >= start && p.range.end <= end)) {
                paras.push((p.index, ss..se, p.block, p.soft_break && p.range.start > start));
            }
        }
    }
    let Some(last_idx) = paras.last().map(|p| p.0) else { return String::new() };
    let forced = edit.forced_dir().map(|f| if f == Flow::Rtl { Direction::Rtl } else { Direction::Ltr });
    let mut last = None;
    let shown: Vec<Option<Direction>> = all[..(last_idx + 1).min(all.len())]
        .iter()
        .map(|p| { last = forced.or_else(|| Direction::of(&edit.text[p.range.clone()])).or(last); last })
        .collect();
    let at = |i: usize| shown.get(i).copied().flatten();
    let rtl = paras.iter().any(|p| p.2 != Block::Code && at(p.0) == Some(Direction::Rtl));
    let dirs: Vec<&'static str> = paras
        .iter()
        .map(|p| match (p.2, at(p.0)) {
            _ if !rtl => "",
            (Block::Code, _) | (_, Some(Direction::Ltr)) => " dir=\"ltr\"",
            (_, Some(Direction::Rtl)) => " dir=\"rtl\"",
            _ => "",
        })
        .collect();
    let mut out = String::new();
    let mut idx = 0usize;
    let emit = |out: &mut String, idx: &mut usize, tag: &str, blk: Block| {
        out.push('<');
        out.push_str(tag);
        out.push_str(dirs[*idx]);
        out.push('>');
        out.push_str(&ref_escape_html(&edit.text[paras[*idx].1.clone()]));
        *idx += 1;
        while *idx < paras.len() && paras[*idx].3 && paras[*idx].2 == blk {
            out.push_str("<br>");
            out.push_str(&ref_escape_html(&edit.text[paras[*idx].1.clone()]));
            *idx += 1;
        }
        out.push_str("</");
        out.push_str(tag);
        out.push('>');
    };
    while idx < paras.len() {
        let blk = paras[idx].2;
        match blk {
            Block::Code => {
                out.push_str("<pre");
                out.push_str(dirs[idx]);
                out.push_str("><code>");
                let mut first = true;
                while idx < paras.len() && paras[idx].2 == Block::Code {
                    if !first { out.push('\n'); }
                    first = false;
                    out.push_str(&ref_escape_html(&edit.text[paras[idx].1.clone()]));
                    idx += 1;
                }
                out.push_str("</code></pre>");
            }
            Block::Bullet(_) | Block::Numbered(_) => {
                let mut open = Vec::new();
                while idx < paras.len() && paras[idx].2.is_list() {
                    let b = paras[idx].2;
                    let (k, lv) = match b {
                        Block::Bullet(l) => (0u8, usize::from(l)),
                        Block::Numbered(l) => (1u8, usize::from(l)),
                        _ => unreachable!(),
                    };
                    let td = lv + 1;
                    while open.len() > td && let Some(c) = open.pop() { out.push_str(if c == 0 { "</ul>" } else { "</ol>" }); }
                    if open.len() == td && open.last() != Some(&k) && let Some(c) = open.pop() { out.push_str(if c == 0 { "</ul>" } else { "</ol>" }); }
                    while open.len() < td {
                        let nk = if open.len() + 1 == td { k } else { *open.last().unwrap_or(&k) };
                        out.push_str(if nk == 0 { "<ul" } else { "<ol" });
                        out.push_str(dirs[idx]);
                        out.push('>');
                        open.push(nk);
                    }
                    emit(&mut out, &mut idx, "li", b);
                }
                while let Some(c) = open.pop() { out.push_str(if c == 0 { "</ul>" } else { "</ol>" }); }
            }
            Block::Quote => emit(&mut out, &mut idx, "blockquote", Block::Quote),
            Block::Heading(l) => emit(&mut out, &mut idx, ["h1", "h2", "h3", "h4", "h5", "h6"][usize::from(l.clamp(1, 6)) - 1], blk),
            Block::Rule => { out.push_str("<hr>"); idx += 1; }
            Block::Paragraph => emit(&mut out, &mut idx, "p", Block::Paragraph),
        }
    }
    out
}

#[test]
fn rtl_ltr_inheritance_forced_dir_and_separators() {
    let mut mixed = TextEdit::from_parts(
        "123\n456\n\u{05e9}\u{05dc}\u{05d5}\u{05dd}\nhello\n\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}\n789",
        Vec::new(),
        vec![Block::Paragraph, Block::Code, Block::Code, Block::Paragraph, Block::Paragraph, Block::Paragraph],
    );
    assert_eq!(mixed.to_html(), ref_serialize_plain(&mixed, 0..mixed.text.len()));
    let ps = mixed.paragraphs();
    assert_eq!(
        mixed.selected_html_range(ps[0].range.start..ps[3].range.end),
        ref_serialize_plain(&mixed, ps[0].range.start..ps[3].range.end)
    );
    // Code-only RTL never sets `rtl = true` or emits `dir=`.
    let code_only = TextEdit::from_parts("\u{05e9}\u{05dc}\u{05d5}\u{05dd}", Vec::new(), vec![Block::Code]);
    assert_eq!(code_only.to_html(), "<pre><code>\u{05e9}\u{05dc}\u{05d5}\u{05dd}</code></pre>");
    // `Rule` inheriting RTL flips `rtl = true` for adjacent code block.
    let rule_rtl = TextEdit::from_parts("\u{05e9}\u{05dc}\u{05d5}\u{05dd}\n123\n", Vec::new(), vec![Block::Paragraph, Block::Code, Block::Rule]);
    let rp = rule_rtl.paragraphs();
    assert_eq!(
        rule_rtl.selected_html_range(rp[1].range.start..rule_rtl.text.len()),
        "<pre dir=\"ltr\"><code>123</code></pre><hr>"
    );
    // Selection starting after the leading RTL char still inherits full-line direction.
    let partial = TextEdit::new("\u{05e9}\u{05dc}\u{05d5}\u{05dd} hello");
    let rtl_len = "\u{05e9}\u{05dc}\u{05d5}\u{05dd} ".len();
    assert_eq!(partial.selected_html_range(rtl_len..partial.text.len()), "<p dir=\"rtl\">hello</p>");
    // `forced_dir` overrides natural direction; `clear_dir` restores it.
    mixed.force_dir(Flow::Ltr);
    assert!(!mixed.to_html().contains("dir="));
    mixed.force_dir(Flow::Rtl);
    assert_eq!(mixed.to_html(), ref_serialize_plain(&mixed, 0..mixed.text.len()));
    let mut forced_code = TextEdit::from_parts("abc\ndef", Vec::new(), vec![Block::Code, Block::Code]);
    forced_code.force_dir(Flow::Rtl);
    assert_eq!(forced_code.to_html(), "<pre><code>abc\ndef</code></pre>");
    mixed.clear_dir();
    assert_eq!(mixed.to_html(), ref_serialize_plain(&mixed, 0..mixed.text.len()));
    // Only `\n` splits paragraphs; `\r` and `\u{2029}` stay inside one paragraph.
    let sep = TextEdit::new("a\rb\u{2029}c\nd");
    assert_eq!(sep.to_html(), "<p>a\rb\u{2029}c</p><p>d</p>");
}

#[test]
fn nested_lists_soft_breaks_empty_and_trailing_newline_boundaries() {
    let list = TextEdit::from_parts(
        "a\nb\nc\nd\ne\nf\ng\nh\ni",
        Vec::new(),
        vec![
            Block::Bullet(0), Block::Bullet(2), Block::Numbered(2), Block::Numbered(0),
            Block::Paragraph, Block::Quote, Block::Quote, Block::Numbered(1), Block::Bullet(0),
        ],
    )
    .with_soft_breaks(vec![1, 6]);
    assert_eq!(list.to_html(), ref_serialize_plain(&list, 0..list.text.len()));
    for start in 0..=list.text.len() + 1 {
        for end in start.saturating_sub(1)..=list.text.len() + 1 {
            assert_eq!(serialize_html_with(&list, start..end, None), ref_serialize_plain(&list, start..end), "{start}..{end}");
        }
    }
    let trailing = TextEdit::new("a\n\nb\n");
    for start in 0..=trailing.text.len() + 1 {
        for end in 0..=trailing.text.len() + 1 {
            assert_eq!(serialize_html_with(&trailing, start..end, None), ref_serialize_plain(&trailing, start..end), "t {start}..{end}");
        }
    }
    let styled_empty = TextEdit::from_parts("", Vec::new(), vec![Block::Quote]);
    assert_eq!(serialize_html_with(&styled_empty, 0..0, None), "<blockquote></blockquote>");
    assert_eq!(styled_empty.selected_html_range(0..0), "");
    let styled_trail = TextEdit::from_parts("a\n", Vec::new(), vec![Block::Paragraph, Block::Quote]);
    assert_eq!(serialize_html_with(&styled_trail, 2..2, None), "<blockquote></blockquote>");
}

#[test]
fn randomized_ranges_match_reference_and_stream_prefix_only() {
    let chunks = ["a", "hello", "123", "", "\u{05e9}\u{05dc}", "\u{0645}", "<&>\"", "12\u{05d0}"];
    let blocks_pool = [
        Block::Paragraph, Block::Bullet(0), Block::Bullet(1), Block::Numbered(0),
        Block::Numbered(1), Block::Quote, Block::Code, Block::Heading(2), Block::Rule,
    ];
    let mut seed = 0x517c_c1b7_2722_0a95u64;
    for case in 0..300usize {
        let lines = 1 + (xorshift64(&mut seed) as usize) % 10;
        let mut text = String::new();
        let mut blocks = Vec::with_capacity(lines);
        for i in 0..lines {
            if i > 0 { text.push('\n'); }
            let blk = blocks_pool[(xorshift64(&mut seed) as usize) % blocks_pool.len()];
            text.push_str(if blk == Block::Rule { "" } else { chunks[(xorshift64(&mut seed) as usize) % chunks.len()] });
            blocks.push(blk);
        }
        let sb: Vec<u32> = (1..lines).filter(|_| (xorshift64(&mut seed) & 3) == 0).map(|i| i as u32).collect();
        let mut edit = TextEdit::from_parts(text, Vec::new(), blocks).with_soft_breaks(sb);
        match case % 4 {
            1 => edit.force_dir(Flow::Rtl),
            2 => edit.force_dir(Flow::Ltr),
            _ => {}
        }
        let bounds: Vec<usize> = edit.text.char_indices().map(|(i, _)| i).chain(std::iter::once(edit.text.len())).collect();
        let a = bounds[(xorshift64(&mut seed) as usize) % bounds.len()];
        let b = bounds[(xorshift64(&mut seed) as usize) % bounds.len()];
        assert_eq!(serialize_html_with(&edit, a..b, None), ref_serialize_plain(&edit, a..b), "case {case} {a}..{b}");
        if a < b {
            assert_eq!(edit.selected_html_range(a..b), ref_serialize_plain(&edit, a..b), "sel {case} {a}..{b}");
        }
    }
    // Selecting the first two lines of a 1,000-line doc never grows `paras` for trailing lines.
    run_thread_rest_hooks();
    let big = TextEdit::new(["line"; 1000].join("\n"));
    assert_eq!(big.selected_html_range(0..9), "<p>line</p><p>line</p>");
    let stats = scratch_stats().expect("scratch parked");
    assert_clean_and_capped(stats, MAX_RETAINED_CAP);
    assert!(stats.vecs[0].1 <= 16, "unexpected paras capacity {} for 2-line slice", stats.vecs[0].1);
    assert_eq!(stats.vecs[1].1, 0, "LTR slice must leave dirs_rtl unallocated");
    run_thread_rest_hooks();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tls_pool_fresh_thread_bypass() {
    std::thread::spawn(|| {
        let plain = TextEdit::new("hello");
        assert_eq!(serialize_html_with(&plain, 2..2, None), "");
        assert!(!hooks_registered());
        assert!(scratch_stats().is_none());
        let nl = TextEdit::new("a\nb");
        assert_eq!(nl.selected_html_range(1..2), "");
        assert!(hooks_registered());
        assert!(scratch_stats().is_none());
    })
    .join()
    .expect("fresh thread");
}

#[test]
fn tls_pool_hooks_and_reentrancy() {
    run_thread_rest_hooks();
    assert!(scratch_stats().is_none());
    assert_eq!(TextEdit::new("a\nb").selected_html_range(1..2), "");
    assert!(scratch_stats().is_none());

    let n = MAX_RETAINED_CAP + 40;
    let mut text = String::new();
    for i in 0..n {
        if i > 0 { text.push('\n'); }
        text.push_str(if i % 2 == 0 { "\u{05e9}\u{05dc}" } else { "ab" });
    }
    let mut big = TextEdit::from_parts(text, Vec::new(), vec![Block::Paragraph; n]);
    big.marks = crate::SharedSlice::from_vec((0..n).map(|_| MarkRange::new(0..4, Mark::Bold)).collect());
    assert!(serialize_html_with(&big, 0..big.text.len(), None).contains("dir=\"rtl\""));
    assert!(hooks_registered());
    let parked = scratch_stats().expect("parked after big RTL");
    assert_clean_and_capped(parked, MAX_RETAINED_CAP);
    assert!(parked.vecs[0].1 > ACTIVE_TRIM_CAP && parked.vecs[1].1 > ACTIVE_TRIM_CAP);
    let e0 = rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(rest_epoch(), e0.wrapping_add(1));
    let trimmed = scratch_stats().expect("trimmed kept");
    assert_clean_and_capped(trimmed, ACTIVE_TRIM_CAP);
    assert!(trimmed.vecs[0].1 > 0);
    run_thread_rest_hooks();
    assert_eq!(rest_epoch(), e0.wrapping_add(2));
    assert!(scratch_stats().is_none());

    // Re-entrant `export_image` calling nested `to_html()` keeps outer and inner output intact.
    let outer = TextEdit::from_parts(
        "L1 @p1\n\u{05e9}\u{05dc} @p2",
        vec![MarkRange::new(3..6, Mark::Pill("p1".into())), MarkRange::new(12..15, Mark::Pill("p2".into()))],
        vec![Block::Paragraph, Block::Paragraph],
    );
    let inner = TextEdit::from_parts("hi", vec![MarkRange::new(0..2, Mark::Bold)], vec![Block::Quote]);
    let mut nested_seen = Vec::new();
    let html = outer.to_html_with_images(|id, _| {
        nested_seen.push(inner.to_html());
        Some(HtmlImage::new(format!("{id}.png")))
    });
    assert_eq!(nested_seen, ["<blockquote><strong>hi</strong></blockquote>"; 2]);
    assert_eq!(html, "<p dir=\"ltr\">L1 <img src=\"p1.png\"></p><p dir=\"rtl\">\u{05e9}\u{05dc} <img src=\"p2.png\"></p>");
    assert_clean_and_capped(scratch_stats().expect("parked after reentry"), MAX_RETAINED_CAP);

    // Rest hook firing inside `export_image` bumps epoch so outer scratch drops instead of parking.
    let single = TextEdit::from_parts("@x", vec![MarkRange::new(0..2, Mark::Pill("x".into()))], vec![Block::Paragraph]);
    assert_eq!(single.to_html_with_images(|_, _| { run_thread_rest_hooks(); None }), "<p><span data-pill=\"x\">@x</span></p>");
    assert!(scratch_stats().is_none());
    run_thread_rest_hooks();
}

#[cfg(panic = "unwind")]
#[test]
fn tls_pool_panic_clears_and_returns_slot() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    run_thread_rest_hooks();
    let single = TextEdit::from_parts("@x", vec![MarkRange::new(0..2, Mark::Pill("x".into()))], vec![Block::Paragraph]);
    let unwound = catch_unwind(AssertUnwindSafe(|| {
        single.to_html_with_images(|_, _| -> Option<HtmlImage> { panic!("boom") })
    }))
    .is_err();
    assert!(unwound);
    assert_clean_and_capped(scratch_stats().expect("parked after unwind"), MAX_RETAINED_CAP);
    run_thread_rest_hooks();
}

#[test]
fn swar_escape_decode_and_find_byte_across_alignments() {
    let all_ascii: String = (0u8..=127u8).map(char::from).collect();
    let (mut got_h, mut got_a) = (String::new(), String::new());
    escape_html(&all_ascii, &mut got_h);
    escape_html_attr(&all_ascii, &mut got_a);
    assert_eq!(got_h, ref_escape_html(&all_ascii));
    assert_eq!(got_a, ref_escape_html_attr(&all_ascii));

    let tokens = ["&", "<", ">", "\"", "'", "\0", "\t", "\r", "\n", "\x01", "\x1f", " ", "\x7f", "\u{00e9}", "\u{4e2d}", "\u{1f600}"];
    for pad_len in 0..=24usize {
        let pad = "a".repeat(pad_len);
        assert!(matches!(decode_entities_cow(&pad), Cow::Borrowed(b) if std::ptr::eq(b, pad.as_str())));
        for &tok in &tokens {
            for tail_len in [0usize, 1, 7, 8, 9, 24] {
                let s = format!("{pad}{tok}{}", "z".repeat(tail_len));
                let (mut h, mut a) = ("P:".to_owned(), "P:".to_owned());
                escape_html(&s, &mut h);
                escape_html_attr(&s, &mut a);
                assert_eq!(h, format!("P:{}", ref_escape_html(&s)), "html pad={pad_len} tok={tok:?}");
                assert_eq!(a, format!("P:{}", ref_escape_html_attr(&s)), "attr pad={pad_len} tok={tok:?}");
            }
        }
        let ent = format!("{pad}&amp;&lt;&gt;&quot;&apos;&#39;&#65;&#x41;&#X1F600;&nbsp;&copy;&mdash;&ndash;&hellip;&lsquo;&rsquo;&ldquo;&rdquo;&bull;&colon;&Tab;&NewLine;&;&&amp;&no;&a b;&#xD800;&#x110000;&{};&{}\u{1f600};&", "x".repeat(33), "y".repeat(31));
        assert_eq!(decode_entities_cow(&ent).as_ref(), format!("{pad}&<>\"''AA\u{1f600}\u{00a0}\u{00a9}\u{2014}\u{2013}\u{2026}\u{2018}\u{2019}\u{201c}\u{201d}\u{2022}:\t\n&;&&&no;&a b;&#xD800;&#x110000;&{};&{}\u{1f600};&", "x".repeat(33), "y".repeat(31)));
        assert!(matches!(decode_entities_cow(&ent), Cow::Owned(_)));
    }
    for len in 0..=24usize {
        let base = vec![0xffu8; len];
        assert_eq!(find_byte(&base, b'\n'), None);
        for pos in 0..len {
            let mut buf = base.clone();
            buf[pos] = b'\n';
            assert_eq!(find_byte(&buf, b'\n'), Some(pos));
        }
    }
}
