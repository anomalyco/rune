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
    let end = ref_held_table(src, tail, raw_cols > 0).unwrap_or(src.len());
    let (patch, patch_start) = match tail {
        Tail::Inline(start, scope) if start < end => {
            let p = ref_close_tail(&src[start..end], start, scope);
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

fn ref_run_len(b: &[u8], i: usize) -> usize {
    b[i..].iter().copied().take_while(|&c| c == b[i]).count()
}

fn ref_closing_ticks(b: &[u8], mut from: usize, n: usize) -> Option<usize> {
    while from < b.len() {
        if b[from] != b'`' {
            from += 1;
            continue;
        }
        let len = ref_run_len(b, from);
        if len == n {
            return Some(from);
        }
        from += len;
    }
    None
}

fn ref_pending_table_cols(src: &str) -> usize {
    let mut lines = src.trim_end().lines();
    let Some(head) = lines.next().map(str::trim) else { return 0 };
    let delim = lines.next().map(str::trim);
    let bad_delim = delim.is_some_and(|d| {
        !d.starts_with('|') || !d.bytes().all(|b| matches!(b, b'|' | b':' | b'-' | b' '))
    });
    if lines.next().is_some() || !head.starts_with('|') || bad_delim {
        return 0;
    }
    let (inner, mut count, mut non_ws) = (&head[1..], 1usize, false);
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                chars.next();
                non_ws = true;
            }
            '|' if count > super::super::parser::MAX_TABLE_COLUMNS => break,
            '|' => {
                count += 1;
                non_ws = false;
            }
            c if !c.is_whitespace() => non_ws = true,
            _ => {}
        }
    }
    if !non_ws && inner.trim_end().ends_with('|') {
        count -= 1;
    }
    let cols = count.min(super::super::parser::MAX_TABLE_COLUMNS);
    if cols < 2 { 0 } else { cols }
}

fn ref_held_table(src: &str, tail: Tail, last_is_table: bool) -> Option<usize> {
    if tail == Tail::Code || last_is_table {
        return None;
    }
    let body = src.strip_suffix('\n').unwrap_or(src);
    let open = body.len() == src.len();
    let start = |end: usize| body[..end].rfind('\n').map_or(0, |i| i + 1);
    let piped = |line: &str| line.trim_start().starts_with('|');
    let delim = |line: &str| line.trim().bytes().all(|b| matches!(b, b'|' | b':' | b'-' | b' '));
    let header = |at: usize| {
        let s = start(at.checked_sub(1)?);
        let above = s.checked_sub(1).map(start);
        (piped(&body[s..at - 1]) && !delim(&body[s..at - 1]) && above.is_none_or(|a| !piped(&body[a..s - 1]))).then_some(s)
    };
    let line = start(body.len());
    if !piped(&body[line..]) {
        return None;
    }
    if open {
        return Some(header(line).filter(|_| delim(&body[line..])).unwrap_or(line));
    }
    (line == 0 || !piped(&body[start(line - 1)..line - 1])).then_some(line)
}

fn ref_close_tail(run: &str, base: usize, scope: Scope) -> Option<Patch> {
    if scope == Scope::Para && run.split('\n').rev().skip(1).any(|l| l.trim().is_empty()) {
        return None;
    }
    let b = run.as_bytes();
    let mut stack: Vec<Open> = Vec::new();
    let mut closers = String::new();
    let mut markers = Vec::new();
    let mut code = None;
    let mut cut = run.len();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'\n' if scope != Scope::Para => {
                stack.clear();
                i += 1;
            }
            b'|' if scope == Scope::Cell => {
                stack.clear();
                i += 1;
            }
            b'`' => {
                let n = ref_run_len(b, i);
                match ref_closing_ticks(b, i + n, n) {
                    Some(j) => i = j + n,
                    None => {
                        code = Some((i, n));
                        break;
                    }
                }
            }
            b'!' if i + 1 == b.len() && word_start(run[..i].chars().next_back()) => {
                cut = i;
                break;
            }
            b'[' if word_start(run[..i].chars().next_back()) => {
                let at = if i > 0 && b[i - 1] == b'!' { i - 1 } else { i };
                stack.push(Open { at, ch: b'[', n: i + 1 - at });
                i += 1;
            }
            b']' => {
                let Some(p) = stack.iter().rposition(|o| o.ch == b'[') else {
                    i += 1;
                    continue;
                };
                match b.get(i + 1) {
                    None => {
                        cut = i;
                        break;
                    }
                    Some(b'(') => match run[i + 2..].find(')') {
                        Some(j) => {
                            stack.truncate(p);
                            i += 2 + j + 1;
                        }
                        None => {
                            stack.truncate(p + 1);
                            let title = run[i + 2..].split_once(char::is_whitespace).map(|t| t.1.trim_start());
                            stack[p].ch = match title.and_then(|t| t.bytes().next()) {
                                Some(q @ (b'"' | b'\'')) if !title.is_some_and(|t| t.len() > 1 && t.ends_with(char::from(q))) => q,
                                _ => b'(',
                            };
                            break;
                        }
                    },
                    _ => {
                        stack.remove(p);
                        i += 1;
                    }
                }
            }
            b'h' | b'w' if url_at(run, i) => i += run[i..].find(char::is_whitespace).unwrap_or(run.len() - i),
            ch @ (b'*' | b'_' | b'~') => {
                let n = ref_run_len(b, i);
                let before = run[..i].chars().next_back();
                let Some(after) = run[i + n..].chars().next() else {
                    let may_close = !space(before) && stack.iter().any(|o| o.ch == ch);
                    if word_start(before) || may_close {
                        cut = i;
                    }
                    break;
                };
                if ch == b'~' && n != 2 {
                    i += n;
                    continue;
                }
                let (opens, closes) = flanks(ch, before, after);
                let mut left = n;
                if closes {
                    while left > 0 {
                        let Some(p) = stack.iter().rposition(|o| o.ch == ch) else { break };
                        let used = stack[p].n.min(left);
                        stack[p].n -= used;
                        left -= used;
                        stack.truncate(if stack[p].n == 0 { p } else { p + 1 });
                    }
                }
                if left > 0 && opens {
                    stack.push(Open { at: i + n - left, ch, n: left });
                }
                i += n;
            }
            _ => i += 1,
        }
    }
    if let Some((at, n)) = code {
        let content = run[..cut].trim_end_matches('`').trim_end().len();
        if content <= at + n {
            cut = at;
            code = None;
        } else {
            cut = content;
        }
    }
    if code.is_none() {
        let empty = |o: &Open, cut: usize| {
            let rest = run.get(o.at + o.n..cut).unwrap_or("").trim_end();
            rest.is_empty() || (o.ch == b'[' && o.n == 1 && (rest == "x" || rest == "X"))
        };
        while let Some(o) = stack.last().filter(|o| empty(o, cut)) {
            cut = o.at;
            stack.pop();
        }
    }
    if cut == run.len() && code.is_none() && stack.is_empty() {
        return None;
    }
    if let Some((at, n)) = code {
        if run[at + n..cut].starts_with(' ') {
            closers.push(' ');
        }
        closers.extend(std::iter::repeat_n('`', n));
        markers.push(base + at..base + at + n);
    }
    for o in stack.iter().rev() {
        match o.ch {
            b'[' => closers.push_str("]()"),
            b'(' => closers.push(')'),
            q @ (b'"' | b'\'') => closers.extend([char::from(q), ')']),
            ch => closers.extend(std::iter::repeat_n(char::from(ch), o.n)),
        }
        markers.push(base + o.at..base + o.at + o.n);
    }
    (cut < run.len() || !closers.is_empty()).then_some(Patch { cut: base + cut, closers, markers, code: code.is_some() })
}

fn ref_next_inline_delim<const STOP_NL: bool, const STOP_PIPE: bool>(bytes: &[u8], from: usize) -> usize {
    let len = bytes.len();
    for (off, &c) in bytes.get(from..).unwrap_or(&[]).iter().enumerate() {
        let i = from + off;
        let last = i + 1 == len;
        let url_pair = !last && ((c == b'h' && bytes[i + 1] == b't') || (c == b'w' && bytes[i + 1] == b'w'));
        if matches!(c, b'\\' | b'`' | b'[' | b']' | b'*' | b'_' | b'~')
            || (last && c == b'!')
            || url_pair
            || (STOP_NL && c == b'\n')
            || (STOP_PIPE && c == b'|')
        {
            return i;
        }
    }
    len
}

fn assert_delim_eq(bytes: &[u8], from: usize) {
    assert_eq!(scan::next_inline_delim::<false, false>(bytes, from), ref_next_inline_delim::<false, false>(bytes, from));
    assert_eq!(scan::next_inline_delim::<true, false>(bytes, from), ref_next_inline_delim::<true, false>(bytes, from));
    assert_eq!(scan::next_inline_delim::<true, true>(bytes, from), ref_next_inline_delim::<true, true>(bytes, from));
}

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

#[test]
fn scan_primitives_match_scalar_across_alignments_and_adjacent_bytes() {
    let fills = [0x00u8, 0x01, b' ', b'!', b'a', b'h', b'w', b'^', 0x5a, 0x61, 0x7f, 0x80, 0xc2, 0xff];
    let probes = [b'\\', b'`', b'[', b']', b'^', b'_', b'*', b'~', b'!', b'\n', b'|', b'h', b'w', b't', 0x00, 0x01];
    assert_delim_eq(&[], 0);
    assert_eq!(scan::find_byte(&[], 0, b'`'), None);
    assert_eq!(scan::find_byte2(&[], 0, b'\\', b'|'), None);
    assert_eq!(scan::run_len(&[], 0), 0);
    assert_eq!(scan::find_whitespace("", 0), None);
    assert!(scan::is_cm_blank(&[]));
    assert!(scan::is_blank_or_quote(&[]));
    assert!(scan::is_table_delim(&[]));

    for len in (0..=20).chain([24, 31, 32, 33, 64, 65, 66]) {
        for &fill in &fills {
            let mut buf = vec![fill; len];
            assert_eq!(scan::is_cm_blank(&buf), buf.iter().all(|&b| matches!(b, b' ' | b'\t' | b'\r')));
            assert_eq!(scan::is_blank_or_quote(&buf), buf.iter().all(|&b| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'>')));
            assert_eq!(scan::is_table_delim(&buf), buf.iter().all(|&b| matches!(b, b'|' | b':' | b'-' | b' ')));
            assert_delim_eq(&buf, 0);
            assert_delim_eq(&buf, len);
            assert_delim_eq(&buf, len + 1);
            if len <= 20 || matches!(fill, 0x00 | b'a' | b'h' | b'w' | 0x80) {
                for pos in 0..len {
                    for &p in &probes {
                        buf[pos] = p;
                        assert_eq!(scan::find_byte(&buf, 0, b'`'), buf.iter().position(|&b| b == b'`'));
                        assert_eq!(scan::find_byte2(&buf, 0, b'\\', b'|'), buf.iter().position(|&b| b == b'\\' || b == b'|'));
                        assert_eq!(scan::run_len(&buf, pos), ref_run_len(&buf, pos));
                        assert_delim_eq(&buf, 0);
                        assert_delim_eq(&buf, pos);
                        buf[pos] = fill;
                    }
                }
            }
        }
        // Adjacent 0x00/0x01, `\`-adjacent, and cross-word `ht`/`ww` pairs across every alignment.
        for pair in [[0x00u8, 0x01], [0x01, 0x00], [b'\\', b'`'], [b'\\', b'|'], [b'\\', b'\n'], [b'\\', b'!'], [b'h', b't'], [b'w', b'w'], [b'!', b'[']] {
            if len < 2 {
                continue;
            }
            for pos in 0..=len - 2 {
                let mut buf = vec![b'a'; len];
                buf[pos] = pair[0];
                buf[pos + 1] = pair[1];
                assert_delim_eq(&buf, 0);
                assert_delim_eq(&buf, pos);
                assert_eq!(scan::run_len(&buf, pos), ref_run_len(&buf, pos));
            }
        }
    }

    for pad in 0..=65 {
        let prefix = "x".repeat(pad);
        for sep in [" ", "\t", "\x0b", "\x0c", "\r", "\n", "\u{00a0}", "\u{2003}", "\u{3000}", "\x00a ", "\u{00e9} ", "\u{4e2d}\t", ""] {
            let s = format!("{prefix}{sep}tail");
            for from in [0, pad.min(s.len()), s.len()] {
                assert_eq!(scan::find_whitespace(&s, from), s[from..].find(char::is_whitespace).map(|o| from + o), "pad={pad} sep={sep:?} from={from}");
            }
        }
        for b in [b' ', b'\t', b'\r', b'\n', b'>', b'|', b':', b'-', b'`'] {
            let mut buf = vec![b; pad];
            assert_eq!(scan::run_len(&buf, 0), pad);
            if pad > 0 {
                buf[pad - 1] = b'z';
                assert_eq!(scan::run_len(&buf, 0), ref_run_len(&buf, 0));
            }
            assert_eq!(scan::is_cm_blank(&buf), buf.iter().all(|&c| matches!(c, b' ' | b'\t' | b'\r')));
            assert_eq!(scan::is_blank_or_quote(&buf), buf.iter().all(|&c| matches!(c, b' ' | b'\t' | b'\r' | b'\n' | b'>')));
            assert_eq!(scan::is_table_delim(&buf), buf.iter().all(|&c| matches!(c, b'|' | b':' | b'-' | b' ')));
        }
        let ticks = format!("{}{}", prefix, "`".repeat((pad % 12) + 1));
        for n in 1..=4 {
            assert_eq!(closing_ticks(ticks.as_bytes(), 0, n), ref_closing_ticks(ticks.as_bytes(), 0, n));
        }
    }
}

#[test]
fn close_tail_and_table_scanners_match_scalar_reference() {
    let scopes = [Scope::Para, Scope::Line, Scope::Cell];
    for len in 0..=256 {
        let prose = "a".repeat(len);
        for scope in scopes {
            assert_eq!(close_tail(&prose, 0, scope), ref_close_tail(&prose, 0, scope));
        }
    }
    let tokens = [
        "**", "*", "_", "__", "~~", "~", "`", "``", "```", "``````````", "[", "]", "![", "!",
        "\\!", "\\`", "\\|", "\\\n", "\\\u{00e9}*", "\\http://ex", "^^^^", "right", "wwwx",
        "http://example.com/a_b", "https://example.com/p_q\u{00a0}r", "www.example.com/x_y",
        "[t](https://ex \"ti", "[t](https://ex 'ti')", "[t](https://ex\u{00a0}\"q", " | ", "\n",
        "\r\n", "\r", "\n   \n", "\n\u{00a0}\n", "\n\x0b\n", "\u{4e2d}\u{6587}**\u{65e5}", "\u{1f680}*x", "\u{0645}\u{0631}_y",
    ];
    for pad in 0..=65 {
        let ascii = "p".repeat(pad);
        let wide = "\u{00e9}".repeat(pad);
        for tok in tokens {
            let s1 = format!("{ascii}{tok}");
            let s2 = format!("{wide}{tok} end");
            for (s, base) in [(&s1, 0), (&s1, 17), (&s2, 5)] {
                for scope in scopes {
                    assert_eq!(close_tail(s, base, scope), ref_close_tail(s, base, scope), "s={s:?} scope={scope:?}");
                }
            }
        }
        let tbl = format!("|{ascii}a\\|b|{}c|\r\n|{}|{}|", " ".repeat(pad % 19), "-".repeat(pad + 1), ":".repeat((pad % 9) + 1));
        assert_eq!(pending_table_cols(&tbl), ref_pending_table_cols(&tbl));
        for tail in [Tail::None, Tail::Code, Tail::Inline(0, Scope::Para)] {
            for is_tbl in [false, true] {
                assert_eq!(held_table(&tbl, tail, is_tbl), ref_held_table(&tbl, tail, is_tbl));
            }
        }
    }
    for cols in 126..=132 {
        let header = format!("{}|", "|c".repeat(cols));
        assert_eq!(pending_table_cols(&header), ref_pending_table_cols(&header));
    }
    for edge in [
        "| a | \x0b | b |",
        "| a | \u{00a0} | ",
        "| a\\\\|b | c |",
        "| a\\|b |",
        "|        |        x        |",
        "|\n|---|",
        "| File | Change |\n|---:|\r\n",
        "| File | Change |\n|---|---|\n",
        "prev\r\n| a | b",
        "prev\n| a | b |\n",
    ] {
        assert_eq!(pending_table_cols(edge), ref_pending_table_cols(edge));
        assert_eq!(held_table(edge, Tail::None, false), ref_held_table(edge, Tail::None, false));
        assert_eq!(scan::has_blank_line_before_last(edge), edge.split('\n').rev().skip(1).any(|l| l.trim().is_empty()));
    }

    let alphabet = [
        "a", "h", "t", "w", " ", "\t", "\r", "\n", "\\", "`", "[", "]", "!", "^", "*", "_", "~",
        "|", ":", "-", ">", "(", ")", "\"", "'", "http://x_", "https://y*", "www.z_",
        "\u{00a0}", "\x0b", "\u{00e9}", "\u{4e2d}", "\u{1f680}",
    ];
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    let mut s = String::new();
    for _ in 0..1_200 {
        s.clear();
        let count = (next_u64(&mut rng) % 48) as usize;
        for _ in 0..count {
            let idx = (next_u64(&mut rng) as usize) % alphabet.len();
            s.push_str(alphabet[idx]);
        }
        for scope in scopes {
            assert_eq!(close_tail(&s, 3, scope), ref_close_tail(&s, 3, scope), "fuzz close_tail {s:?} {scope:?}");
        }
        assert_eq!(pending_table_cols(&s), ref_pending_table_cols(&s), "fuzz table {s:?}");
        assert_eq!(held_table(&s, Tail::None, false), ref_held_table(&s, Tail::None, false), "fuzz held {s:?}");
        assert_eq!(
            scan::has_blank_line_before_last(&s),
            s.split('\n').rev().skip(1).any(|l| l.trim().is_empty()),
            "fuzz blank {s:?}"
        );
    }
}

#[test]
fn streaming_chunk_splits_match_reference_and_bulk() {
    let docs = [
        "Lead **bold** then plain prose exceeding sixteen bytes without markup before `code span` and https://example.com/a_b_c.",
        "Escapes \\` \\| \\\n and trailing \\! then [link text](https://example.com/path \"open title",
        "```rust\nlet x = a * b;\n```\n\n````\n```\n````\n\n~~~\nunclosed *fence",
        "| Col One | Col\\|Two |\r\n| --- | :---: |\r\n| \u{4e2d}\u{6587} | **\u{1f680} \u{0645}\u{0631}",
        "CR\rline\r\nCRLF\n\n# Heading with ``nine```` ticks and trailing !",
    ];
    let dialect = Dialect::default();
    let mut rng = 0xd1b5_4a32_d192_ed03u64;
    for doc in docs {
        let bounds: Vec<usize> = (0..=doc.len()).filter(|&i| doc.is_char_boundary(i)).collect();
        for &end in &bounds {
            let chunk = &doc[..end];
            assert_eq!(parse_streaming_with_refs(chunk, dialect), reference_streaming(chunk, dialect), "step {chunk:?}");
        }
        let mut cursor = 0usize;
        let mut streamed = String::new();
        while cursor + 1 < bounds.len() {
            let step = 1 + (next_u64(&mut rng) as usize % 7);
            let next = (cursor + step).min(bounds.len() - 1);
            streamed.push_str(&doc[bounds[cursor]..bounds[next]]);
            assert_eq!(parse_streaming_with_refs(&streamed, dialect), reference_streaming(&streamed, dialect));
            cursor = next;
        }
        let bulk = parse_streaming_with_refs(doc, dialect);
        assert_eq!(parse_streaming_with_refs(&streamed, dialect), bulk);
        let (blocks, ..) = stream_cached(doc);
        assert_eq!(*blocks, bulk.0.0);
    }
}
