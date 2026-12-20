//! Differential parity and scratch-reuse tests for inline parsing.

use alloc::borrow::Cow;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::mem;
use core::ops::Range;

use crate::blocks::{SpanLine, split_lines};
use crate::blocks::table::TableCellSlice;
use crate::event::{Event, LinkDef, LinkType, ReferenceDefinitions, Tag, TagEnd};
use crate::options::Options;
use crate::{MAX_NESTING_DEPTH, Parser};

use super::delim::{DelimList, DelimTag, DelimTagNode, next_tag_index};
use super::segmap::{SegMap, SegScratch};
use super::{
    InlineCtx, InlineScratch, PLAIN_TRIGGERS, ParseScratch, Tok, default_ref_budget, parse_inline,
    parse_lines, parse_segmap, parse_table_cell, plain_trigger_mask, try_emit_plain_slice,
};

fn all_inline_option_combos() -> Vec<Options> {
    let mut out = Vec::with_capacity(32);
    for bits in 0u8..32 {
        let mut opts = Options::empty();
        if bits & 1 != 0 {
            opts |= Options::ENABLE_STRIKETHROUGH;
        }
        if bits & 2 != 0 {
            opts |= Options::ENABLE_MATH;
        }
        if bits & 4 != 0 {
            opts |= Options::ENABLE_AUTOLINKS;
        }
        if bits & 8 != 0 {
            opts |= Options::ENABLE_GFM;
        }
        if bits & 16 != 0 {
            opts |= Options::ENABLE_SMART_PUNCTUATION;
        }
        out.push(opts);
    }
    out.push(Options::ENABLE_FOOTNOTES);
    out.push(Options::all());
    out
}

fn parse_lines_ref<'a>(
    src: &'a str,
    lines: &[SpanLine],
    options: Options,
    refdefs: &ReferenceDefinitions<'a>,
    footnotes: &BTreeSet<String>,
) -> Vec<(Event<'a>, Range<usize>)> {
    let mut out = Vec::new();
    if lines.is_empty() {
        return out;
    }
    let mut ctx = InlineCtx {
        options,
        refdefs,
        footnotes,
        ref_budget: default_ref_budget(src.len()),
    };
    let mut seg_scratch = SegScratch::default();
    let mut parse_scratch = ParseScratch::default();
    let segs = SegMap::from_lines(src, lines, &mut seg_scratch);
    parse_segmap(&segs, 0, &mut ctx, &mut parse_scratch, &mut out);
    out
}

fn parse_cell_ref<'a>(
    src: &'a str,
    cell: TableCellSlice,
    options: Options,
    refdefs: &ReferenceDefinitions<'a>,
    footnotes: &BTreeSet<String>,
) -> Vec<(Event<'a>, Range<usize>)> {
    let mut out = Vec::new();
    if cell.start >= cell.end {
        return out;
    }
    let mut ctx = InlineCtx {
        options,
        refdefs,
        footnotes,
        ref_budget: default_ref_budget(src.len()),
    };
    let mut seg_scratch = SegScratch::default();
    let mut parse_scratch = ParseScratch::default();
    let segs = SegMap::from_table_cell(src, cell.start, cell.end, cell.has_escaped_pipe, &mut seg_scratch);
    parse_segmap(&segs, 0, &mut ctx, &mut parse_scratch, &mut out);
    out
}

fn assert_events_eq_with_borrow(
    label: &str,
    actual: &[(Event<'_>, Range<usize>)],
    expected: &[(Event<'_>, Range<usize>)],
) {
    assert_eq!(actual, expected, "event mismatch for {label}");
    for ((a, _), (e, _)) in actual.iter().zip(expected.iter()) {
        if let (Event::Text(ac), Event::Text(ec)) = (a, e) {
            assert_eq!(
                matches!(ac, Cow::Borrowed(_)),
                matches!(ec, Cow::Borrowed(_)),
                "borrow/owned mismatch for {label}: actual={ac:?} expected={ec:?}"
            );
        }
    }
}

#[test]
fn plain_fast_path_matches_full_parser_across_all_options() {
    let mut refdefs = ReferenceDefinitions::new();
    assert!(refdefs.insert(
        "ref",
        LinkDef {
            dest: Cow::Borrowed("https://example.com"),
            title: Some(Cow::Borrowed("Ref")),
            span: 0..0,
        },
    ));
    let mut footnotes = BTreeSet::new();
    footnotes.insert("1".to_string());

    let cases: &[&str] = &[
        "",
        " ",
        "\t  \t",
        "plain ASCII",
        "  leading spaces preserved",
        "trailing spaces trimmed   \t ",
        "  both sides  ",
        "café résumé",
        "日本語テキスト",
        "🚀 launch ready",
        "trailing nbsp\u{00A0}",
        "12345",
        "status: ok",
        "12:34:56",
        "path/to/file",
        "a\0b",
        "\0",
        "hello\0world",
        "http://localhost",
        "http://example.com",
        "https://example.com/path_(1)",
        "HTTP://EXAMPLE.COM",
        "www.example.com",
        "WWW.EXAMPLE.COM",
        "www.localhost",
        "a@b.c",
        "user@localhost",
        "mailto:a@b.c",
        "xmpp:a@b.c",
        "Visit https://example.com today",
        "...",
        "..",
        ".",
        "--",
        "---",
        "----",
        "-",
        "us-east-1",
        "\"hi\"",
        "'hi'",
        "wait... really--yes---now",
        "$x$",
        "$100",
        "$$a + b$$",
        "~a~",
        "~~a~~",
        "~~~a~~~",
        "*a*",
        "a_b_c",
        "_a_",
        "`a`",
        "``a``",
        "`` `a` ``",
        "hello!",
        "hello ![img](https://example.com/i.png)",
        "hello [ref]",
        "hello [x][ref]",
        "hello]world",
        "hello &amp; world",
        "hello <b>world</b>",
        "hello <https://example.com>",
        "hello \\*escaped\\*",
        "hello [^1]",
        "hello world *end*",
        "hello world\nnext",
        "hello\rworld",
    ];

    for options in all_inline_option_combos() {
        let mut scratch = InlineScratch::default();
        for &input in cases {
            let line = SpanLine {
                start: 0,
                end: input.len(),
                nl_end: input.len(),
            };
            let mut ctx = InlineCtx {
                options,
                refdefs: &refdefs,
                footnotes: &footnotes,
                ref_budget: default_ref_budget(input.len()),
            };
            let mut actual = Vec::new();
            parse_lines(input, &[line], &mut ctx, &mut scratch, &mut actual);
            let expected = parse_lines_ref(input, &[line], options, &refdefs, &footnotes);
            assert_events_eq_with_borrow(
                &format!("opts={options:?} input={input:?}"),
                &actual,
                &expected,
            );
            assert!(scratch.parse.toks.is_empty());
        }
    }
}

#[test]
fn plain_triggers_cover_every_ascii_byte_and_leave_non_ascii_clear() {
    for b in 0x80u8..=0xFF {
        assert_eq!(PLAIN_TRIGGERS[b as usize], 0, "non-ASCII byte {b:#04x} flagged");
    }

    let refdefs = ReferenceDefinitions::new();
    let footnotes = BTreeSet::new();
    let samples: Vec<String> = (0u8..=127u8)
        .flat_map(|b| {
            let ch = char::from(b);
            vec![
                format!("{ch}"),
                format!("a{ch}b"),
                format!("a{ch}{ch}{ch}b"),
                format!("a{ch}b{ch}c"),
            ]
        })
        .collect();

    for options in all_inline_option_combos() {
        let mut scratch = InlineScratch::default();
        for sample in &samples {
            let line = SpanLine {
                start: 0,
                end: sample.len(),
                nl_end: sample.len(),
            };
            let mut ctx = InlineCtx {
                options,
                refdefs: &refdefs,
                footnotes: &footnotes,
                ref_budget: default_ref_budget(sample.len()),
            };
            let mut actual = Vec::new();
            parse_lines(sample, &[line], &mut ctx, &mut scratch, &mut actual);
            let expected = parse_lines_ref(sample, &[line], options, &refdefs, &footnotes);
            assert_events_eq_with_borrow(
                &format!("opts={options:?} sample={sample:?}"),
                &actual,
                &expected,
            );
        }
    }

    // Plain ASCII/UTF-8 sentences with `h`/`w` must stay on the fast path when bare autolinks are on.
    let gfm_mask = plain_trigger_mask(Options::ENABLE_GFM);
    for plain in [
        "Hello world",
        "The quick brown fox",
        "status: ok",
        "12:34:56",
        "http://localhost",
        "path/to/file",
        "日本語",
    ] {
        assert!(
            plain
                .as_bytes()
                .iter()
                .all(|&b| PLAIN_TRIGGERS[b as usize] & gfm_mask == 0),
            "expected fast path for {plain:?} under ENABLE_GFM"
        );
    }
}

#[test]
fn non_zero_offsets_and_table_cells_preserve_exact_ranges() {
    let refdefs = ReferenceDefinitions::new();
    let footnotes = BTreeSet::new();
    let src = "🚀 prefix | plain cell  | a\\|b | `a\\|b` | a\\\\|b | *em* |   | tail";
    let slices: &[(&str, bool)] = &[
        ("plain cell  ", false),
        ("a\\|b", true),
        ("`a\\|b`", true),
        ("a\\\\|b", true),
        ("*em*", false),
        ("   ", false),
        ("tail", false),
    ];

    let mut scratch = InlineScratch::default();
    for &(needle, has_escaped_pipe) in slices {
        let start = src.find(needle).expect("needle present");
        let end = start + needle.len();
        let cell = TableCellSlice {
            raw_start: start,
            raw_end: end,
            start,
            end,
            has_escaped_pipe,
        };
        let mut ctx = InlineCtx {
            options: Options::all(),
            refdefs: &refdefs,
            footnotes: &footnotes,
            ref_budget: default_ref_budget(src.len()),
        };
        let mut actual = Vec::new();
        parse_table_cell(src, cell, &mut ctx, &mut scratch, &mut actual);
        let expected = parse_cell_ref(src, cell, Options::all(), &refdefs, &footnotes);
        assert_events_eq_with_borrow(needle, &actual, &expected);
    }

    // Verify `try_emit_plain_slice` emits exact trimmed range and leaves `scratch` untouched.
    let mut out = Vec::new();
    let start = src.find("plain cell  ").expect("present");
    assert_eq!(
        try_emit_plain_slice(src, start, start + "plain cell  ".len(), Options::all(), &mut out),
        None
    );
    assert_eq!(
        out,
        vec![(Event::Text(Cow::Borrowed("plain cell")), start..start + "plain cell".len())]
    );

    // Late trigger returns relative offset and trimmed end.
    let s = "hello world *x*  ";
    out.clear();
    assert_eq!(try_emit_plain_slice(s, 0, s.len(), Options::empty(), &mut out), Some((15, 12)));
    assert!(out.is_empty());

    // `parse_inline` (0/1/multi-line, LF/CRLF/CR, plain and formatted) matches full path.
    for input in [
        "",
        "   ",
        "hello",
        "hello\n",
        "hello\r\n",
        "hello\r",
        "hello *em*\n",
        "a\nb",
        "a\r\nb",
        "a\rb",
    ] {
        let actual = parse_inline(input, Options::all(), &refdefs);
        let lines: Vec<SpanLine> = split_lines(input)
            .map(|raw| SpanLine {
                start: raw.start,
                end: raw.content_end,
                nl_end: raw.end,
            })
            .collect();
        let expected = parse_lines_ref(input, &lines, Options::all(), &refdefs, &footnotes);
        assert_events_eq_with_borrow(input, &actual, &expected);
    }
}

#[test]
fn scratch_reuse_resets_every_cache_and_stack_between_cells() {
    let mut refdefs = ReferenceDefinitions::new();
    assert!(refdefs.insert(
        "ref",
        LinkDef {
            dest: Cow::Borrowed("https://example.com"),
            title: None,
            span: 0..0,
        },
    ));
    let mut footnotes = BTreeSet::new();
    footnotes.insert("1".to_string());

    let bt32 = "`".repeat(32);
    let bt33 = "`".repeat(33);
    let deep_open = "*".repeat(MAX_NESTING_DEPTH + 10);
    let deep_close = "*".repeat(MAX_NESTING_DEPTH + 10);

    let sequence: Vec<String> = vec![
        // Backticks: unclosed -> plain -> closed (1, 2, 32, 33 overflow)
        "unclosed ` backtick".into(),
        "plain cell in between".into(),
        "closed `code` span".into(),
        "unclosed `` double".into(),
        "closed ``code`` span".into(),
        format!("{bt32} unclosed 32"),
        format!("{bt32} ok {bt32}"),
        format!("{bt33} unclosed 33 and `` small"),
        format!("{bt33} ok {bt33} and ``x``"),
        "trailing `".into(),
        // FailCache: all 11 watermarks (unclosed -> valid on next cell)
        "<unclosed angle".into(),
        "<https://example.com>".into(),
        "[a](<unclosed".into(),
        "[a](<https://example.com>)".into(),
        "<!-- unclosed comment".into(),
        "<!-- ok -->".into(),
        "<? unclosed pi".into(),
        "<? ok ?>".into(),
        "<![CDATA[ unclosed".into(),
        "<![CDATA[ok]]>".into(),
        "<a title='unclosed".into(),
        "<a title='ok'>".into(),
        "<a title=\"unclosed".into(),
        "<a title=\"ok\">".into(),
        "$unclosed math".into(),
        "$x + y$".into(),
        "$$unclosed display".into(),
        "$$x + y$$".into(),
        "[a](unclosed".into(),
        "[a](https://example.com)".into(),
        "[a][unclosed".into(),
        "[a][ref]".into(),
        // DelimStack & brackets & open_kept
        "*unmatched _and ~tilde ~~double".into(),
        "*ok* _ok_ ~ok~ ~~ok~~".into(),
        "[[nested](https://example.com)".into(),
        "[outer](https://example.com)".into(),
        "![unclosed image".into(),
        "![ok](https://example.com/a.png)".into(),
        "[^1 unclosed".into(),
        "[^1]".into(),
        format!("{deep_open}deep{deep_close}"),
        "*after deep*".into(),
    ];

    let mut scratch = InlineScratch::default();
    for item in &sequence {
        let line = SpanLine {
            start: 0,
            end: item.len(),
            nl_end: item.len(),
        };
        let mut ctx = InlineCtx {
            options: Options::all(),
            refdefs: &refdefs,
            footnotes: &footnotes,
            ref_budget: default_ref_budget(item.len()),
        };
        let mut actual = Vec::new();
        parse_lines(item, &[line], &mut ctx, &mut scratch, &mut actual);
        let expected = parse_lines_ref(item, &[line], Options::all(), &refdefs, &footnotes);
        assert_events_eq_with_borrow(item, &actual, &expected);
        assert!(scratch.parse.toks.is_empty());
        assert!(scratch.parse.start_tags.is_empty());
        assert!(scratch.parse.strings.is_empty());
    }

    scratch.parse.clear();
    assert!(scratch.parse.start_tags.is_empty());
    assert!(scratch.parse.strings.is_empty());
    assert!(scratch.parse.delim_tags.is_empty());
    assert!(scratch.parse.delims.is_empty());
    assert!(scratch.parse.brackets.is_empty());
    assert!(scratch.parse.open_kept.is_empty());
    assert!(scratch.parse.cache.is_clean());
    assert!(
        scratch
            .parse
            .backticks
            .as_ref()
            .expect("backticks initialized")
            .is_clean()
    );
}

#[test]
fn scratch_retains_allocations_and_stays_untouched_for_plain_spans() {
    let refdefs = ReferenceDefinitions::new();
    let footnotes = BTreeSet::new();
    let mut scratch = InlineScratch::default();

    // Plain-only spans leave every scratch buffer unallocated and `backticks` uninitialized.
    let plain = "plain table cell with zero markup";
    let mut ctx = InlineCtx {
        options: Options::all(),
        refdefs: &refdefs,
        footnotes: &footnotes,
        ref_budget: default_ref_budget(plain.len()),
    };
    let mut out = Vec::new();
    parse_lines(
        plain,
        &[SpanLine {
            start: 0,
            end: plain.len(),
            nl_end: plain.len(),
        }],
        &mut ctx,
        &mut scratch,
        &mut out,
    );
    assert_eq!(scratch.parse.toks.capacity(), 0);
    assert_eq!(scratch.parse.start_tags.capacity(), 0);
    assert_eq!(scratch.parse.strings.capacity(), 0);
    assert_eq!(scratch.parse.delim_tags.capacity(), 0);
    assert_eq!(scratch.parse.delims.entries_addr_cap().1, 0);
    assert_eq!(scratch.parse.brackets.capacity(), 0);
    assert_eq!(scratch.parse.open_kept.capacity(), 0);
    assert_eq!(scratch.segs.buf_addr_cap().1, 0);
    assert_eq!(scratch.segs.segments_addr_cap().1, 0);
    assert!(scratch.parse.backticks.is_none());

    // Warm up every scratch buffer (including `SegScratch` via non-contiguous lines), without backticks.
    let multi = "> *one* **two** [three](https://example.com) ~~four~~ $x$\r\n> *five* [six](https://example.com)";
    let lines = [
        SpanLine {
            start: 2,
            end: 57,
            nl_end: 59,
        },
        SpanLine {
            start: 61,
            end: multi.len(),
            nl_end: multi.len(),
        },
    ];
    out.clear();
    parse_lines(multi, &lines, &mut ctx, &mut scratch, &mut out);
    assert!(scratch.parse.backticks.is_none());

    assert!(scratch.parse.start_tags.is_empty() && scratch.parse.strings.is_empty());
    let toks_ac = (scratch.parse.toks.as_ptr().addr(), scratch.parse.toks.capacity());
    let start_tags_ac = (
        scratch.parse.start_tags.as_ptr().addr(),
        scratch.parse.start_tags.capacity(),
    );
    let strings_ac = (scratch.parse.strings.as_ptr().addr(), scratch.parse.strings.capacity());
    let delim_tags_ac = (
        scratch.parse.delim_tags.as_ptr().addr(),
        scratch.parse.delim_tags.capacity(),
    );
    let delims_ac = scratch.parse.delims.entries_addr_cap();
    let brackets_ac = (
        scratch.parse.brackets.as_ptr().addr(),
        scratch.parse.brackets.capacity(),
    );
    let kept_ac = (
        scratch.parse.open_kept.as_ptr().addr(),
        scratch.parse.open_kept.capacity(),
    );
    let seg_buf_ac = scratch.segs.buf_addr_cap();
    let seg_list_ac = scratch.segs.segments_addr_cap();
    assert!(toks_ac.1 > 0 && start_tags_ac.1 > 0 && strings_ac.1 > 0 && delim_tags_ac.1 > 0);
    assert!(delims_ac.1 > 0 && brackets_ac.1 > 0 && kept_ac.1 > 0);
    assert!(seg_buf_ac.1 > 0 && seg_list_ac.1 > 0);

    // Subsequent smaller non-contiguous parse reuses the exact same heap allocations.
    let small_multi = "a\\|b *c* [d](u)";
    out.clear();
    parse_table_cell(
        small_multi,
        TableCellSlice {
            raw_start: 0,
            raw_end: small_multi.len(),
            start: 0,
            end: small_multi.len(),
            has_escaped_pipe: true,
        },
        &mut ctx,
        &mut scratch,
        &mut out,
    );
    assert_eq!(
        (scratch.parse.toks.as_ptr().addr(), scratch.parse.toks.capacity()),
        toks_ac
    );
    assert_eq!(
        (
            scratch.parse.start_tags.as_ptr().addr(),
            scratch.parse.start_tags.capacity(),
        ),
        start_tags_ac
    );
    assert_eq!(
        (scratch.parse.strings.as_ptr().addr(), scratch.parse.strings.capacity()),
        strings_ac
    );
    assert_eq!(
        (
            scratch.parse.delim_tags.as_ptr().addr(),
            scratch.parse.delim_tags.capacity(),
        ),
        delim_tags_ac
    );
    assert_eq!(scratch.parse.delims.entries_addr_cap(), delims_ac);
    assert_eq!(
        (
            scratch.parse.brackets.as_ptr().addr(),
            scratch.parse.brackets.capacity(),
        ),
        brackets_ac
    );
    assert_eq!(
        (
            scratch.parse.open_kept.as_ptr().addr(),
            scratch.parse.open_kept.capacity(),
        ),
        kept_ac
    );
    assert_eq!(scratch.segs.buf_addr_cap(), seg_buf_ac);
    assert_eq!(scratch.segs.segments_addr_cap(), seg_list_ac);
}

#[test]
fn parser_end_to_end_table_and_blocks_with_reused_scratch() {
    let doc = concat!(
        "# Plain Heading\n\n",
        "Plain paragraph with no markup\n\n",
        "| Name | Value | Note |\n",
        "| --- | --- | --- |\n",
        "| alpha | 42 | plain |\n",
        "| beta | `code` | a\\|b |\n",
        "| gamma | <unclosed | *italic* |\n",
        "| delta | <https://example.com> | ~~gone~~ |\n",
        "| eps | $unclosed | $x$ |\n",
    );
    let events: Vec<_> = Parser::new_ext(doc, Options::all()).into_offset_iter().collect();
    assert!(events.iter().any(|(e, _)| matches!(e, Event::Code(c) if c == "code")));
    assert!(events.iter().any(|(e, _)| matches!(e, Event::InlineMath(m) if m == "x")));
    assert!(
        events
            .iter()
            .any(|(e, r)| matches!(e, Event::Text(Cow::Borrowed("plain"))) && &doc[r.clone()] == "plain")
    );
}

#[test]
fn tok_and_delim_list_layouts_stay_compact() {
    fn assert_copy<T: Copy>() {}
    assert_copy::<DelimList>();
    assert_copy::<DelimTag>();
    assert_copy::<DelimTagNode>();
    assert_eq!(mem::size_of::<DelimList>(), 8);
    assert!(mem::size_of::<Tok>() <= 48);
    assert!(!mem::needs_drop::<Tok>());
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(mem::size_of::<Tok>(), 48);
        assert_eq!(mem::size_of::<DelimTagNode>(), 40);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(mem::size_of::<Tok>(), 28);
    }
}

#[test]
fn delim_list_interleaved_order_and_index_guard() {
    let mk = |end: TagEnd, id: usize| DelimTag {
        end,
        full_start: id,
        full_end: id + 1,
        delim_start: id,
        delim_end: id + 1,
    };
    let collect = |list: DelimList, arena: &[DelimTagNode]| -> Vec<(TagEnd, usize)> {
        list.iter(arena).map(|t| (t.end, t.full_start)).collect()
    };

    let mut arena = Vec::new();
    let mut open_a = DelimList::EMPTY;
    let mut open_b = DelimList::EMPTY;
    let mut close_a = DelimList::EMPTY;
    let mut close_b = DelimList::EMPTY;
    assert!(collect(open_a, &arena).is_empty());

    // Interleave pushes across four handles sharing one arena.
    open_a.push_front(&mut arena, mk(TagEnd::Emphasis, 1));
    close_b.push_back(&mut arena, mk(TagEnd::Emphasis, 1));
    open_b.push_front(&mut arena, mk(TagEnd::Strong, 2));
    close_a.push_back(&mut arena, mk(TagEnd::Strong, 2));
    open_a.push_front(&mut arena, mk(TagEnd::Strong, 3));
    close_a.push_back(&mut arena, mk(TagEnd::Emphasis, 3));
    open_a.push_front(&mut arena, mk(TagEnd::Strikethrough, 4));
    close_a.push_back(&mut arena, mk(TagEnd::Strikethrough, 4));

    assert_eq!(
        collect(open_a, &arena),
        vec![
            (TagEnd::Strikethrough, 4),
            (TagEnd::Strong, 3),
            (TagEnd::Emphasis, 1),
        ]
    );
    assert_eq!(collect(open_b, &arena), vec![(TagEnd::Strong, 2)]);
    assert_eq!(
        collect(close_a, &arena),
        vec![
            (TagEnd::Strong, 2),
            (TagEnd::Emphasis, 3),
            (TagEnd::Strikethrough, 4),
        ]
    );
    assert_eq!(collect(close_b, &arena), vec![(TagEnd::Emphasis, 1)]);

    // Mixed front/back pushes keep `head` and `tail` coherent from either empty start.
    let mut mix_f = DelimList::EMPTY;
    mix_f.push_front(&mut arena, mk(TagEnd::Emphasis, 10));
    mix_f.push_back(&mut arena, mk(TagEnd::Strong, 20));
    mix_f.push_front(&mut arena, mk(TagEnd::Strikethrough, 30));
    assert_eq!(
        collect(mix_f, &arena),
        vec![
            (TagEnd::Strikethrough, 30),
            (TagEnd::Emphasis, 10),
            (TagEnd::Strong, 20),
        ]
    );

    let mut mix_b = DelimList::EMPTY;
    mix_b.push_back(&mut arena, mk(TagEnd::Emphasis, 10));
    mix_b.push_front(&mut arena, mk(TagEnd::Strong, 20));
    mix_b.push_back(&mut arena, mk(TagEnd::Strikethrough, 30));
    assert_eq!(
        collect(mix_b, &arena),
        vec![
            (TagEnd::Strong, 20),
            (TagEnd::Emphasis, 10),
            (TagEnd::Strikethrough, 30),
        ]
    );

    // Reserve `u32::MAX` strictly as the empty/end sentinel.
    assert_eq!(next_tag_index(0), Some(0));
    assert_eq!(next_tag_index(1), Some(1));
    assert_eq!(next_tag_index((u32::MAX as usize) - 2), Some(u32::MAX - 2));
    assert_eq!(next_tag_index((u32::MAX as usize) - 1), Some(u32::MAX - 1));
    assert_eq!(next_tag_index(u32::MAX as usize), None);
    assert_eq!(next_tag_index(usize::MAX), None);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(next_tag_index((u32::MAX as usize) + 1), None);
}

#[test]
fn emphasis_arena_matches_nested_interleaved_and_deep_delimiters() {
    let refdefs: ReferenceDefinitions<'static> = ReferenceDefinitions::new();
    let txt = |s: &'static str, r: Range<usize>| (Event::Text(Cow::Borrowed(s)), r);
    let em_s = |r: Range<usize>| (Event::Start(Tag::Emphasis), r);
    let em_e = |r: Range<usize>| (Event::End(TagEnd::Emphasis), r);
    let st_s = |r: Range<usize>| (Event::Start(Tag::Strong), r);
    let st_e = |r: Range<usize>| (Event::End(TagEnd::Strong), r);
    let dl_s = |r: Range<usize>| (Event::Start(Tag::Strikethrough), r);
    let dl_e = |r: Range<usize>| (Event::End(TagEnd::Strikethrough), r);

    let none = Options::empty();
    let link_s = |url: &'static str, r: Range<usize>| {
        (
            Event::Start(Tag::Link {
                link_type: LinkType::Inline,
                dest_url: Cow::Borrowed(url),
                title: Cow::Borrowed(""),
                id: Cow::Borrowed(""),
            }),
            r,
        )
    };
    let cases: &[(&'static str, Options, Vec<(Event<'static>, Range<usize>)>)] = &[
        ("", none, vec![]),
        ("*", none, vec![txt("*", 0..1)]),
        ("****", none, vec![txt("****", 0..4)]),
        ("***a***", none, vec![em_s(0..7), st_s(1..6), txt("a", 3..4), st_e(1..6), em_e(0..7)]),
        ("*_a_*", none, vec![em_s(0..5), em_s(1..4), txt("a", 2..3), em_e(1..4), em_e(0..5)]),
        ("**_a_**", none, vec![st_s(0..7), em_s(2..5), txt("a", 3..4), em_e(2..5), st_e(0..7)]),
        (
            "~~**a**~~",
            Options::ENABLE_STRIKETHROUGH,
            vec![dl_s(0..9), st_s(2..7), txt("a", 4..5), st_e(2..7), dl_e(0..9)],
        ),
        (
            "*a *b* c*",
            none,
            vec![
                em_s(0..9), txt("a ", 1..3), em_s(3..6), txt("b", 4..5), em_e(3..6),
                txt(" c", 6..8), em_e(0..9),
            ],
        ),
        (
            "***a* b**",
            none,
            vec![st_s(0..9), em_s(2..5), txt("a", 3..4), em_e(2..5), txt(" b", 5..7), st_e(0..9)],
        ),
        (
            "**a *b***",
            none,
            vec![st_s(0..9), txt("a ", 2..4), em_s(4..7), txt("b", 5..6), em_e(4..7), st_e(0..9)],
        ),
        (
            "*a _b* c_",
            none,
            vec![
                em_s(0..6), txt("a ", 1..3), txt("_", 3..4), txt("b", 4..5), em_e(0..6),
                txt(" c", 6..8), txt("_", 8..9),
            ],
        ),
        (
            "*a***b*",
            none,
            vec![
                em_s(0..3), txt("a", 1..2), em_e(0..3), txt("*", 3..4),
                em_s(4..7), txt("b", 5..6), em_e(4..7),
            ],
        ),
        (
            "**a***b*",
            none,
            vec![st_s(0..5), txt("a", 2..3), st_e(0..5), em_s(5..8), txt("b", 6..7), em_e(5..8)],
        ),
        (
            "*****a*****",
            none,
            vec![
                em_s(0..11), st_s(1..10), st_s(3..8), txt("a", 5..6),
                st_e(3..8), st_e(1..10), em_e(0..11),
            ],
        ),
        (
            "[*a* **b**](https://example.com) *c*",
            none,
            vec![
                link_s("https://example.com", 0..32), em_s(1..4), txt("a", 2..3), em_e(1..4),
                txt(" ", 4..5), st_s(5..10), txt("b", 7..8), st_e(5..10),
                (Event::End(TagEnd::Link), 0..32), txt(" ", 32..33),
                em_s(33..36), txt("c", 34..35), em_e(33..36),
            ],
        ),
    ];

    for (input, opts, expected) in cases {
        let actual = parse_inline(*input, *opts, &refdefs);
        assert_eq!(&actual, expected, "mismatch for {input:?}");
    }

    // 100+ nested delimiters, both below and above `MAX_NESTING_DEPTH`.
    for (count, exp_em, exp_strong, exp_text) in [
        (100usize, 0usize, 50usize, "x"),
        (101, 1, 50, "x"),
        (260, 0, MAX_NESTING_DEPTH, "****x****"),
        (261, 1, MAX_NESTING_DEPTH - 1, "******x******"),
    ] {
        let input = format!("{0}x{0}", "*".repeat(count));
        let loop_refs = ReferenceDefinitions::new();
        let events = parse_inline(&input, Options::empty(), &loop_refs);
        let mut stack = Vec::new();
        let mut em = 0usize;
        let mut strong = 0usize;
        let mut text = String::new();
        for (ev, range) in &events {
            assert!(range.start <= range.end && range.end <= input.len());
            match ev {
                Event::Start(tag) => {
                    if matches!(tag, Tag::Emphasis) {
                        em += 1;
                    } else if matches!(tag, Tag::Strong) {
                        strong += 1;
                    }
                    stack.push(tag.to_end());
                }
                Event::End(end) => assert_eq!(stack.pop(), Some(*end)),
                Event::Text(s) => text.push_str(s),
                other => panic!("unexpected event {other:?}"),
            }
        }
        assert!(stack.is_empty());
        assert_eq!((em, strong, text.as_str()), (exp_em, exp_strong, exp_text));
    }

    // Footnote truncation and depth-exceeded links keep arena indices intact and leave scratch clean.
    let mut footnotes = BTreeSet::new();
    footnotes.insert("*a*".to_string());
    footnotes.insert("a&amp;b".to_string());
    let mut scratch = InlineScratch::default();
    let run = |input: &'static str, scratch: &mut InlineScratch<'static>| -> Vec<Event<'static>> {
        let line = SpanLine {
            start: 0,
            end: input.len(),
            nl_end: input.len(),
        };
        let local_refs = ReferenceDefinitions::new();
        let mut ctx = InlineCtx {
            options: Options::ENABLE_FOOTNOTES,
            refdefs: &local_refs,
            footnotes: &footnotes,
            ref_budget: default_ref_budget(input.len()),
        };
        let mut out = Vec::new();
        parse_lines(input, &[line], &mut ctx, scratch, &mut out);
        assert!(scratch.parse.start_tags.is_empty());
        assert!(scratch.parse.strings.is_empty());
        out.into_iter().map(|(e, _)| e).collect()
    };
    assert_eq!(
        run("[^*a*] *after*", &mut scratch),
        vec![
            Event::FootnoteReference(Cow::Borrowed("*a*")),
            Event::Text(Cow::Borrowed(" ")),
            Event::Start(Tag::Emphasis),
            Event::Text(Cow::Borrowed("after")),
            Event::End(TagEnd::Emphasis),
        ]
    );
    assert_eq!(
        run("[^a&amp;b] &lt;", &mut scratch),
        vec![
            Event::FootnoteReference(Cow::Borrowed("a&amp;b")),
            Event::Text(Cow::Borrowed(" ")),
            Event::Text(Cow::Borrowed("<")),
        ]
    );

    let deep_link = format!("{0}[x](https://example.com){0}", "*".repeat(MAX_NESTING_DEPTH * 2));
    let deep_refs = ReferenceDefinitions::new();
    let mut ctx = InlineCtx {
        options: Options::empty(),
        refdefs: &deep_refs,
        footnotes: &footnotes,
        ref_budget: default_ref_budget(deep_link.len()),
    };
    let mut out = Vec::new();
    let mut deep_scratch = InlineScratch::default();
    parse_lines(
        &deep_link,
        &[SpanLine {
            start: 0,
            end: deep_link.len(),
            nl_end: deep_link.len(),
        }],
        &mut ctx,
        &mut deep_scratch,
        &mut out,
    );
    assert!(deep_scratch.parse.start_tags.is_empty());
    assert!(out.iter().all(|(e, _)| !matches!(e, Event::Start(Tag::Link { .. }))));
    let flat: String = out
        .iter()
        .filter_map(|(e, _)| match e {
            Event::Text(t) => Some(t.as_ref()),
            _ => None,
        })
        .collect();
    assert_eq!(flat, "[x](https://example.com)");
}
