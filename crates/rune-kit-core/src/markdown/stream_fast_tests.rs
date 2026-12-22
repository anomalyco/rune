use std::panic::{AssertUnwindSafe, catch_unwind};

use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use super::super::parser::parse_doc_tail;
use super::*;

fn prefixes(doc: &str) -> impl Iterator<Item = &str> {
    (0..=doc.len()).filter(|&i| doc.is_char_boundary(i)).map(|i| &doc[..i])
}

fn reference_streaming(src: &str, dialect: Dialect) -> (ParsedDoc, bool, Option<usize>) {
    let (raw, tail, raw_has_ref_def) = parse_doc_tail(src, dialect);
    let raw_cols = columns(&raw);
    let end = held_table(src, tail, raw_cols > 0).unwrap_or(src.len());
    let (patch, patch_start) = match tail {
        Tail::Inline(start, scope) if start < end => {
            let p = close_tail(&src[start..end], start, scope);
            let at = p.is_some().then_some(start);
            (p, at)
        }
        _ => (None, None),
    };
    let Some(Patch { cut, closers, markers, code }) = patch else {
        if end == src.len() {
            return (raw, raw_has_ref_def, None);
        }
        let (doc, has_ref, _) = parse_doc_with_refs(&src[..end], dialect);
        return (doc, raw_has_ref_def || has_ref, None);
    };
    if !closers.is_empty() {
        let kept = src[..cut].trim_end();
        let view = [kept, closers.as_str()].concat();
        let (mut doc, has_ref, _) = parse_doc_with_refs(&view, dialect);
        let added = kept.len()..view.len();
        if !markers.iter().chain([&added]).any(|r| doc.5.iter().any(|m| shows(m, r))) {
            if code {
                drop_closing_pad(&mut doc);
            }
            return (doc, raw_has_ref_def || has_ref, patch_start);
        }
    }
    let (doc, has_ref, _) = parse_doc_with_refs(&src[..cut], dialect);
    if columns(&doc) >= raw_cols {
        return (doc, raw_has_ref_def || has_ref, patch_start);
    }
    let with_pipe = [&src[..cut], "|"].concat();
    let (doc, pipe_has_ref, _) = parse_doc_with_refs(&with_pipe, dialect);
    if columns(&doc) >= raw_cols {
        (doc, raw_has_ref_def || pipe_has_ref, patch_start)
    } else {
        (raw, raw_has_ref_def, patch_start)
    }
}

#[test]
fn may_need_stream_patch_scopes_to_trailing_block_and_preserves_non_para_tails() {
    for plain in [
        "",
        "\n",
        "   \n",
        "a **b** `c` [d](e)\n\nplain words",
        "a **b\n\nplain\n",
        "a `b\n\nplain",
        "a **b\r\n\r\nplain",
        "a **b\n\n",
        "a **b\n   \n",
        "a **b\n\n   ",
        "a **b\n\n>",
        "a _b_ ~~c~~\n\n>\n\n",
        "p **b\n\n> \n> text",
        "p **b\n\n| a\nplain",
        "- ```rs\n  foo\n\n  bar",
        "# `a\n\nplain",
        "# `a\n\n\u{00a0}",
        "| a | `b |\n|---|---|\n\nplain",
    ] {
        assert!(!may_need_stream_patch(plain), "expected false for {plain:?}");
    }

    for active in [
        "|",
        "p\n\n  | a\n",
        "p\n\n\u{00a0}| a",
        "a **b\n",
        "a **b\n   ",
        "p\n\n> **b\n> \n> text",
        "- ```rs\n  foo\n\n  bar **x",
        "# `a\n\n",
        "# `a\n\n   ",
        "# `a\n\n>",
        "# `a\n\n>   \n>\n\n",
        "# `a\r\n\r\n",
        "# `a\n\n[ref]: /x\n\n",
        "# [link](https://ex\n\n",
        "a `b\n===\n\n",
        "| a | `b |\n|---|---|\n\n",
        "| a | `b |\n|---|---|\n\n>",
        "a `b\n\u{00a0}\n====",
        "a `b\n\u{000c}\n====",
    ] {
        assert!(may_need_stream_patch(active), "expected true for {active:?}");
    }
}

#[test]
fn swar_helpers_match_scalar_across_offsets_and_adjacent_high_bytes() {
    let markers = [b'`', b'!', b'[', b'*', b'_', b'~'];
    let neighbors = [0x00u8, 0x01, b'a', 0x7e, 0x7f, 0x80, 0xc2, 0xff];

    for len in 0..=24usize {
        for &fill in &neighbors {
            if markers.contains(&fill) {
                continue;
            }
            let buf = vec![fill; len];
            assert!(!has_marker::<true>(&buf));
            assert!(!has_marker::<false>(&buf));
            assert_eq!(rfind_nl(&buf), None);

            for pos in 0..len {
                let mut nl_buf = buf.clone();
                nl_buf[pos] = b'\n';
                assert_eq!(rfind_nl(&nl_buf), Some(pos), "len={len} pos={pos} fill={fill:#x}");
                if pos > 0 {
                    nl_buf[0] = b'\n';
                    assert_eq!(rfind_nl(&nl_buf), Some(pos));
                }

                for &m in &markers {
                    let mut m_buf = buf.clone();
                    m_buf[pos] = m;
                    assert!(has_marker::<true>(&m_buf), "len={len} pos={pos} m={m:#x} fill={fill:#x}");
                    assert_eq!(
                        has_marker::<false>(&m_buf),
                        m == b'`' || m == b'[',
                        "len={len} pos={pos} m={m:#x} fill={fill:#x}"
                    );
                }
            }
        }
    }

    for pad_len in 0..=24usize {
        let pad = "a".repeat(pad_len);
        for ch in ['`', '!', '[', '*', '_', '~'] {
            let s = format!("prev **x\n\n{pad}{ch}");
            assert!(may_need_stream_patch(&s), "pad_len={pad_len} ch={ch:?}");
            let utf8_s = format!("prev **x\n\n{pad}\u{00e9}{ch}");
            assert!(may_need_stream_patch(&utf8_s), "utf8 pad_len={pad_len} ch={ch:?}");
        }
        for ch in ['`', '['] {
            let s = format!("# {pad}{ch}open\n\n");
            assert!(may_need_stream_patch(&s), "trailing pad_len={pad_len} ch={ch:?}");
        }
    }
}

#[test]
fn streaming_and_probe_match_reference_across_all_utf8_prefixes() {
    let mut docs: Vec<String> = [
        "a **b** `c` [d](e)\n\nplain words here",
        "a **b\n\nplain words",
        "# `open\n\n",
        "# `open\n\n   ",
        "# `open\n\n>",
        "# `open\n\n>   \n>",
        "# `open\n\nplain",
        "# [link](https://ex\n\n",
        "a `open\n===\n\n",
        "a `open\n\u{00a0}\n====",
        "# `open\n\n[ref]: /x\n\n",
        "prev **x\n\n> **open\n> \n> still\n\nplain",
        "> a\n>\n> b",
        "- one **x**\n\n- two\n\n- three *y",
        "- a\n- b\n- [x] done\n- [~] active\n- [x\n- [X",
        "- ```rs\n  let x = 1;\n\n  let y = 2;\n  ```\n\nplain",
        "  - ~~~py\n    a * b\n\n    c\n",
        "<!-- comment\n\nstill -->\n\nplain",
        "    code `x\n\n    more",
        "| a | `b |\n|---|---|\n\n",
        "| a | `b |\n|---|---|\n\n>",
        "| a | `b |\n|---|---|\n\nplain",
        "| File | Change\n|---|---|\n| x | **y",
        "p **x\n\n| File\n| Change",
        "a **b\r\n\r\nplain",
        "# `a\r\n\r\n",
        "a **b\n   \n",
        "a **b\n   ",
        "a **b\n\n\r",
        "a **b\u{00a0}\n\nplain",
        "![alt](x.png) ![empty]()\n\n> - **nested",
        "مرحبا **عربي\n\nنص عادي هنا",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    for offset in 0..=24usize {
        docs.push(format!("earlier **bold**\n\n{}*em*", "x".repeat(offset)));
        docs.push(format!("earlier **bold**\n\n{}", "x".repeat(offset)));
    }

    for dialect in [Dialect::default(), Dialect { html_as_text: true, ..Dialect::default() }] {
        for doc in &docs {
            for src in prefixes(doc) {
                let (raw, raw_tail, raw_ref) = parse_doc_tail(src, dialect);
                let (p_tail, p_ref, p_cols, p_doc) = probe_doc_tail(src, dialect);
                assert_eq!((p_tail, p_ref, p_cols), (raw_tail, raw_ref, columns(&raw)), "probe {src:?}");
                if let Some(d) = p_doc {
                    assert_eq!(d, raw, "probe fallback {src:?}");
                }
                let got = parse_streaming_with_refs(src, dialect);
                let want = reference_streaming(src, dialect);
                assert_eq!(got, want, "stream {src:?} ({dialect:?})");
            }
        }
    }
}

#[test]
fn stream_scratch_pool_reentrancy_trim_rest_and_probe_hooks() {
    run_thread_rest_hooks();
    assert!(stream_scratch_stats().is_none());

    // Fast-path plain trailing block skips TLS scratch completely.
    let (plain_doc, _, plain_patch) = parse_streaming_with_refs("prev **bold**\n\nplain", Dialect::default());
    assert_eq!(plain_patch, None);
    assert_eq!(plain_doc.0.len(), 2);
    assert!(stream_scratch_stats().is_none());

    // Patched streaming call warms the pool and leaves all buffers empty.
    let (_, _, patch_at) = parse_streaming_with_refs("hello **world", Dialect::default());
    assert_eq!(patch_at, Some(0));
    let primed = stream_scratch_stats().expect("pool primed after patched stream");
    assert_eq!(primed.map(|(len, _)| len), [0, 0, 0, 0]);
    assert!(primed[0].1 <= STREAM_SCRATCH_CAP);
    assert!(primed[1].1 <= MAX_RETAINED_VEC_CAP);
    assert!(primed[2].1 <= MAX_RETAINED_CLOSERS_CAP);
    assert!(primed[3].1 <= MAX_RETAINED_VEC_CAP);

    // Re-entrant entry gets a fresh cleared scratch without disturbing the outer checkout.
    with_stream_scratch(|outer| {
        assert!(stream_scratch_stats().is_none());
        outer.view.push_str("outer");
        outer.open_stack.push(Open { at: 0, ch: b'*', n: 2 });
        outer.closers.push_str("**");
        outer.markers.push(0..2);
        with_stream_scratch(|inner| {
            assert!(inner.view.is_empty());
            assert!(inner.open_stack.is_empty());
            assert!(inner.closers.is_empty());
            assert!(inner.markers.is_empty());
            inner.view.push_str("inner");
            inner.closers.push('*');
        });
        assert_eq!(outer.view, "outer");
        assert_eq!(outer.closers, "**");
        let after_inner = stream_scratch_stats().expect("inner parked scratch");
        assert_eq!(after_inner.map(|(len, _)| len), [0, 0, 0, 0]);
    });

    // Borrow contention falls back cleanly without panicking.
    STREAM_SCRATCH
        .try_with(|cell| {
            let _held = cell.borrow_mut();
            with_stream_scratch(|s| {
                s.view.push_str("busy");
                s.open_stack.push(Open { at: 1, ch: b'_', n: 1 });
            });
        })
        .expect("TLS available");

    // Steady-state cap, active trim cap, and full release on rest.
    run_thread_rest_hooks();
    with_stream_scratch(|s| {
        s.view.reserve(STREAM_SCRATCH_CAP + 64);
        s.open_stack.reserve(MAX_RETAINED_VEC_CAP + 64);
        s.closers.reserve(MAX_RETAINED_CLOSERS_CAP + 64);
        s.markers.reserve(MAX_RETAINED_VEC_CAP + 64);
    });
    if let Some(warm) = stream_scratch_stats() {
        assert_eq!(warm.map(|(len, _)| len), [0, 0, 0, 0]);
        assert!(warm[0].1 <= STREAM_SCRATCH_CAP);
        assert!(warm[1].1 <= MAX_RETAINED_VEC_CAP);
        assert!(warm[2].1 <= MAX_RETAINED_CLOSERS_CAP);
        assert!(warm[3].1 <= MAX_RETAINED_VEC_CAP);
    }

    with_stream_scratch(|s| {
        s.view.reserve(ACTIVE_TRIM_VIEW_CAP + 128);
        s.open_stack.reserve(ACTIVE_TRIM_VEC_CAP + 16);
        s.closers.reserve(ACTIVE_TRIM_CLOSERS_CAP + 64);
        s.markers.reserve(ACTIVE_TRIM_VEC_CAP + 16);
    });
    let epoch = stream_scratch_rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(stream_scratch_rest_epoch(), epoch.wrapping_add(1));
    if let Some(trimmed) = stream_scratch_stats() {
        assert_eq!(trimmed.map(|(len, _)| len), [0, 0, 0, 0]);
        assert!(trimmed[0].1 <= ACTIVE_TRIM_VIEW_CAP);
        assert!(trimmed[1].1 <= ACTIVE_TRIM_VEC_CAP);
        assert!(trimmed[2].1 <= ACTIVE_TRIM_CLOSERS_CAP);
        assert!(trimmed[3].1 <= ACTIVE_TRIM_VEC_CAP);
    }
    run_thread_rest_hooks();
    assert!(stream_scratch_stats().is_none());

    // In-flight trim or rest bumps the epoch so the returning guard drops instead of parking.
    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        with_stream_scratch(|s| {
            s.view.reserve(64);
            hook();
        });
        assert!(stream_scratch_stats().is_none());
    }

    // Panic inside checkout drops instead of parking stale scratch, leaving the pool usable.
    let unwound = catch_unwind(AssertUnwindSafe(|| {
        with_stream_scratch(|s| {
            s.view.push_str("stale");
            panic!("intentional unwind");
        });
    }));
    assert!(unwound.is_err());
    assert!(stream_scratch_stats().is_none());
    let (_, _, after_panic) = parse_streaming_with_refs("ok `code", Dialect::default());
    assert_eq!(after_panic, Some(0));

    // Exercise ProbeScratch across deep-nesting fallback, math fallback, trim, and rest hooks.
    let deep = format!("{}deep *ok*", "> ".repeat(260));
    let nested = "> - ![a](x.png)\n> - **open";
    let (d_tail, d_ref, d_cols, d_doc) = probe_doc_tail(&deep, Dialect::default());
    assert!(d_doc.is_some());
    let (m_tail, m_ref, m_cols, m_doc) = probe_doc_tail("$x + y$", Dialect::default());
    assert!(m_doc.is_some());
    let want_nested = probe_doc_tail(nested, Dialect::default());
    run_thread_trim_hooks();
    assert_eq!(probe_doc_tail(nested, Dialect::default()), want_nested);
    run_thread_rest_hooks();
    run_thread_rest_hooks();
    assert_eq!(probe_doc_tail(nested, Dialect::default()), want_nested);
    assert_eq!(probe_doc_tail(&deep, Dialect::default()), (d_tail, d_ref, d_cols, d_doc));
    assert_eq!(probe_doc_tail("$x + y$", Dialect::default()), (m_tail, m_ref, m_cols, m_doc));

    run_thread_rest_hooks();
}