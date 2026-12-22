use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use super::parse::{
    CapLabel, MAX_CHORD_CAPS, MAX_RAW_BYTES, MAX_STROKES, MAX_TOTAL_CAPS, RawScan, find_sep_byte,
    may_lead_shortcut, scan_raw_bytes,
};
use super::*;

fn cache_stats() -> Option<(usize, usize)> {
    KEYCAP_CACHE
        .try_with(|cell| cell.borrow().as_ref().map(|c| (c.entries.len(), c.entries.capacity())))
        .ok()
        .flatten()
}

fn cache_rest_epoch() -> u64 {
    KEYCAP_REST_EPOCH.try_with(Cell::get).expect("TLS available")
}

fn strokes_to_vec(parsed: &ParsedStrokes) -> Vec<Vec<String>> {
    parsed
        .iter()
        .map(|st| st.iter().map(|c| c.as_str().to_owned()).collect())
        .collect()
}

fn pair_bits(v: (f32, f32)) -> (u32, u32) {
    (v.0.to_bits(), v.1.to_bits())
}

#[test]
fn swar_scan_and_find_sep_match_scalar_across_all_alignments() {
    let neighbors = [0x00u8, 0x01, 0x08, 0x0e, b'a', b'C', b'*', 0x7e, 0x7f, 0x80, 0xc2, 0xe2, 0xff];
    let special = [b'\n', b'\r', b'\t', b' ', 0x0b, 0x0c, b'+', b'-'];
    let scalar_scan = |buf: &[u8]| -> Option<RawScan> {
        if buf.iter().any(|&b| matches!(b, b'\n' | b'\r' | b'\t')) {
            return None;
        }
        Some(RawScan {
            has_non_ascii: buf.iter().any(|&b| b >= 0x80),
            has_ascii_ws: buf.iter().any(|&b| matches!(b, b' ' | 0x0b | 0x0c)),
            has_sep: buf.iter().any(|&b| b == b'+' || b == b'-'),
        })
    };

    for len in 0..=65usize {
        for &fill in &neighbors {
            let mut buf = vec![fill; len];
            assert_eq!(scan_raw_bytes(&buf), scalar_scan(&buf));
            assert_eq!(find_sep_byte(&buf), None);
            if len == 0 {
                continue;
            }
            for &pos in &[0usize, len - 1, len / 2, 7usize.min(len - 1), 8usize.min(len - 1), 15usize.min(len - 1)] {
                for &sp in &special {
                    buf[pos] = sp;
                    assert_eq!(scan_raw_bytes(&buf), scalar_scan(&buf), "len={len} pos={pos} sp={sp:#x}");
                    let want_sep = (sp == b'+' || sp == b'-').then_some(pos);
                    assert_eq!(find_sep_byte(&buf), want_sep, "len={len} pos={pos} sp={sp:#x}");
                    buf[pos] = fill;
                }
            }
        }
    }

    // Multiple separators return the earliest byte index.
    for len in 1..=33usize {
        for first in [0, len / 3, len - 1] {
            for &sep in &[b'+', b'-'] {
                let mut buf = vec![b'x'; len];
                buf[len - 1] = b'-';
                buf[first] = sep;
                assert_eq!(find_sep_byte(&buf), Some(first));
            }
        }
    }
}

#[test]
fn leading_byte_filter_and_printable_ascii_table_are_exact() {
    let allowed = [b'A', b'B', b'C', b'E', b'H', b'M', b'O', b'P', b'S', b'W'];
    for b in 0u8..=u8::MAX {
        let want = allowed.contains(&b) || b >= 0x80;
        assert_eq!(may_lead_shortcut(b), want, "byte {b:#04x}");
    }
    for b in 0x20u8..=0x7Eu8 {
        let expected = [b];
        assert_eq!(CapLabel::from_ascii(b).as_str().as_bytes(), &expected);
    }
    assert_eq!(MAX_RAW_BYTES, 48);
    assert_eq!(MAX_STROKES, 3);
    assert_eq!(MAX_CHORD_CAPS, 9);
    assert_eq!(MAX_TOTAL_CAPS, 27);
}

#[test]
fn inline_parser_handles_max_chords_overflow_whitespace_and_edge_cases() {
    // 8 distinct modifiers + 1 key (9 caps, stack ceiling).
    let nine = "Ctrl+Alt+Shift+Cmd+Super+Meta+Win+Hyper+K";
    assert!(nine.len() <= MAX_RAW_BYTES);
    let parsed_nine = parse_shortcut_inline(nine).expect("9-cap chord must parse");
    assert_eq!(
        strokes_to_vec(&parsed_nine),
        vec![vec!["CTRL", "ALT", "SHIFT", "CMD", "SUPER", "META", "WIN", "HYPER", "K"]],
    );
    assert_eq!(parse_shortcut_strokes(nine), Some(strokes_to_vec(&parsed_nine)));

    // 10-word spaced chord collapsing to 9 merged parts via `Page Up` (len 47 <= 48).
    let spaced_nine = "Ctrl Alt Shift Cmd Super Meta Win Hyper Page Up";
    assert_eq!(spaced_nine.len(), 47);
    assert_eq!(
        parse_shortcut_strokes(spaced_nine),
        Some(vec![vec![
            "CTRL".into(),
            "ALT".into(),
            "SHIFT".into(),
            "CMD".into(),
            "SUPER".into(),
            "META".into(),
            "WIN".into(),
            "HYPER".into(),
            "PAGE UP".into(),
        ]]),
    );

    // 15-cap maximum across 3 strokes within 48 UTF-8 bytes.
    let fifteen = "⌃⌥⇧⌘K ⌃⌥⇧⌘K ⌃⌥⇧⌘K";
    assert_eq!(fifteen.len(), 41);
    let parsed_15 = parse_shortcut_inline(fifteen).expect("15-cap sequence must parse");
    assert_eq!(parsed_15.stroke_count(), 3);
    assert_eq!(parsed_15.iter().map(|s| s.len()).sum::<usize>(), 15);
    assert_eq!(parse_shortcut_strokes(fifteen), Some(strokes_to_vec(&parsed_15)));

    // Opposite sign tail, double-sign rejection, whitespace variants, and case-mixed named keys.
    assert_eq!(parse_shortcut_strokes("Ctrl+-"), Some(vec![vec!["CTRL".into(), "-".into()]]));
    assert_eq!(parse_shortcut_strokes("Ctrl-+"), Some(vec![vec!["CTRL".into(), "+".into()]]));
    assert_eq!(parse_shortcut_strokes("⌘+-"), Some(vec![vec!["⌘".into(), "-".into()]]));
    assert_eq!(parse_shortcut_strokes("⌘-+"), Some(vec![vec!["⌘".into(), "+".into()]]));
    assert_eq!(parse_shortcut_strokes("Ctrl+pAgE  uP"), Some(vec![vec!["CTRL".into(), "PAGE UP".into()]]));
    assert_eq!(parse_shortcut_strokes("Page\u{00a0}Up"), Some(vec![vec!["PAGE UP".into()]]));
    assert_eq!(parse_shortcut_strokes("Caps\u{000b}Lock"), Some(vec![vec!["CAPS LOCK".into()]]));
    assert_eq!(parse_shortcut_strokes("Ctrl\u{000c}K"), Some(vec![vec!["CTRL".into(), "K".into()]]));
    assert_eq!(parse_shortcut_strokes("Ctrl+PrintScreen"), Some(vec![vec!["CTRL".into(), "PRINT SCREEN".into()]]));
    assert_eq!(parse_shortcut_strokes("⌘+⇧"), Some(vec![vec!["⌘".into(), "⇧".into()]]));

    // Chords with 10..=20 segments, >48 bytes, control whitespace, leading/trailing spaces, emojis,
    // and malformed punctuation must all be rejected cleanly.
    for count in 10..=20usize {
        let plus_chain = std::iter::repeat_n("Ctrl", count).collect::<Vec<_>>().join("+");
        assert_eq!(parse_shortcut_strokes(&plus_chain), None);
        let short_chain = std::iter::repeat_n("A", count).collect::<Vec<_>>().join("+");
        assert_eq!(parse_shortcut_strokes(&short_chain), None);
        let spaced = std::iter::repeat_n("Ctrl", count).collect::<Vec<_>>().join(" ");
        assert_eq!(parse_shortcut_strokes(&spaced), None);
    }
    for bad in [
        "",
        " ",
        " Ctrl+K",
        "Ctrl+K ",
        "Ctrl+K\u{000b}",
        "Ctrl+K\u{00a0}",
        "\u{00a0}⌘K",
        "Ctrl\tK",
        "Ctrl\nK",
        "Ctrl\rK",
        "Ctrl++",
        "Ctrl--",
        "⌘++",
        "⌘--",
        "+",
        "++",
        "--",
        "Ctrl+",
        "+Ctrl",
        "Esc+A",
        "Esc ",
        "Backspace+",
        "PAGE UP",
        "page up",
        "caps lock",
        "Ctrl+😀",
        "😀",
        "Ctrl+F0",
        "Ctrl+F25",
        "Ctrl+F100",
        "Ctrl+Alt+Shift+Cmd+Super+Meta+Win+Hyper+Ctrl+K",
        "⌘K ⌘S ⌘D ⌘F",
        "Ctrl+Alt+Shift+Cmd+Super+Meta+Win+Hyper+Backspace",
        "Option A",
        "Option+A",
        "Option-1",
    ] {
        assert!(parse_shortcut_inline(bad).is_none(), "expected None for {bad:?}");
        assert_eq!(parse_shortcut_strokes(bad), None, "expected None for {bad:?}");
    }
}

#[test]
fn indexed_keys_match_formatted_strings() {
    for (prefix, pstr) in [(b"sc".as_slice(), "sc"), (b"k".as_slice(), "k"), (b"s".as_slice(), "s")] {
        for idx in [0usize, 1, 7, 8, 9, 10, 42, 999, 12_345, usize::MAX] {
            let el = row_with_indexed_key(prefix, idx);
            assert_eq!(el.key_ref(), Some(format!("{pstr}{idx}").as_str()));
        }
    }
}

#[test]
fn keycap_cache_lifecycle_caps_epochs_and_keys() {
    run_thread_rest_hooks();
    assert!(cache_stats().is_none());

    let mk1: crate::MetricsKey = (11, (101, 202));
    let mk2: crate::MetricsKey = (12, (101, 202));
    let base = TextStyle::new(10.5, 530.0).lh(10.5).tracking(0.05).features("\"tnum\", \"lnum\"");

    // Distinct font fields and `is_offset` never collide; labels > 16 bytes bypass cache.
    let k_base = MetricKey::new("CTRL", base, false).expect("short");
    let k_off = MetricKey::new("CTRL", base, true).expect("short");
    let k_neg_zero = MetricKey::new("CTRL", base.tracking(-0.0), false).expect("short");
    let k_pos_zero = MetricKey::new("CTRL", base.tracking(0.0), false).expect("short");
    let k_italic = MetricKey::new("CTRL", base.italic(), false).expect("short");
    let k_mono = MetricKey::new("CTRL", base.mono(), false).expect("short");
    let k_opsz = MetricKey::new("CTRL", TextStyle { optical_size: OpticalSize::Fixed(12.0), ..base }, false)
        .expect("short");
    assert_ne!(k_base, k_off);
    assert_ne!(k_neg_zero, k_pos_zero);
    assert_ne!(k_base, k_italic);
    assert_ne!(k_base, k_mono);
    assert_ne!(k_base, k_opsz);
    assert!(MetricKey::new("0123456789abcdef", base, false).is_some());
    assert!(MetricKey::new("0123456789abcdefg", base, false).is_none());

    // Warm reuse and `MetricsKey` invalidation.
    with_keycap_cache(|c| {
        c.insert(mk1, k_base, (24.0, 0.0));
        c.insert(mk1, k_off, (0.5, -0.5));
        assert_eq!(c.get(mk1, k_base), Some((24.0, 0.0)));
        assert_eq!(c.get(mk1, k_off), Some((0.5, -0.5)));
        assert_eq!(c.get(mk2, k_base), None);
        c.insert(mk2, k_base, (30.0, 0.0));
        assert_eq!(c.get(mk2, k_off), None);
        assert_eq!(c.get(mk2, k_base), Some((30.0, 0.0)));
    });
    let (warm_len, warm_cap) = cache_stats().expect("parked cache");
    assert_eq!(warm_len, 1);
    assert!(warm_cap <= MAX_RETAINED_CAP);

    // Steady-state cap bounds length and capacity to `MAX_RETAINED_CAP`.
    with_keycap_cache(|c| {
        c.entries.reserve(MAX_RETAINED_CAP + 40);
        for i in 0..(MAX_RETAINED_CAP + 20) {
            let label = format!("K{i}");
            let k = MetricKey::new(&label, base, false).expect("short");
            c.insert(mk1, k, (i as f32, 0.0));
        }
    });
    if let Some((len, cap)) = cache_stats() {
        assert!(len <= MAX_RETAINED_CAP);
        assert!(cap <= MAX_RETAINED_CAP);
    }

    // Trim hook bumps epoch and bounds length and capacity to `ACTIVE_TRIM_CAP`.
    with_keycap_cache(|c| {
        for i in 0..40usize {
            let label = format!("T{i}");
            let k = MetricKey::new(&label, base, false).expect("short");
            c.insert(mk1, k, (i as f32, 0.0));
        }
    });
    let epoch_before = cache_rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(cache_rest_epoch(), epoch_before.wrapping_add(1));
    if let Some((len, cap)) = cache_stats() {
        assert!(len <= ACTIVE_TRIM_CAP);
        assert!(cap <= ACTIVE_TRIM_CAP);
    }

    // Rest hook drops cache slot to `None` (zero retained cache-buffer capacity).
    run_thread_rest_hooks();
    assert!(cache_stats().is_none());

    // `take(A) -> rest/trim -> take(B)` for both drop orders (`A` then `B`, and `B` then `A`).
    let ka = MetricKey::new("ALPHA", base, false).expect("short");
    let kb = MetricKey::new("BETA", base, false).expect("short");
    for hook in [run_thread_rest_hooks as fn(), run_thread_trim_hooks as fn()] {
        for drop_a_first in [true, false] {
            run_thread_rest_hooks();
            let mut ga = checkout_keycap_cache();
            ga.cache.insert(mk1, ka, (1.0, 0.0));
            hook();
            let mut gb = checkout_keycap_cache();
            gb.cache.insert(mk1, kb, (2.0, 0.0));
            if drop_a_first {
                drop(ga);
                assert!(cache_stats().is_none(), "stale A must discard after epoch bump");
                drop(gb);
            } else {
                drop(gb);
                drop(ga);
            }
            with_keycap_cache(|c| {
                assert_eq!(c.get(mk1, ka), None, "stale A must not survive");
                assert_eq!(c.get(mk1, kb), Some((2.0, 0.0)), "fresh B must stay parked");
            });
        }
    }

    // Re-entrancy and borrow contention fall back cleanly without panicking.
    run_thread_rest_hooks();
    with_keycap_cache(|outer| {
        assert!(cache_stats().is_none());
        outer.insert(mk1, ka, (7.0, 0.0));
        with_keycap_cache(|inner| {
            assert_eq!(inner.get(mk1, ka), None);
            inner.insert(mk1, kb, (8.0, 0.0));
        });
        assert_eq!(outer.get(mk1, ka), Some((7.0, 0.0)));
    });
    KEYCAP_CACHE
        .try_with(|cell| {
            let _held = cell.borrow_mut();
            with_keycap_cache(|c| c.insert(mk1, ka, (9.0, 0.0)));
            run_thread_trim_hooks();
            run_thread_rest_hooks();
        })
        .expect("TLS available");

    // `cached_cap_metric` bypasses >16B labels and avoids recomputation when metrics are settled.
    let mut long_calls = 0usize;
    let long_label = "TOO_LONG_KEYCAP_LABEL";
    assert_eq!(cached_cap_metric(long_label, base, false, || { long_calls += 1; (5.0, 0.0) }), (5.0, 0.0));
    assert_eq!(cached_cap_metric(long_label, base, false, || { long_calls += 1; (5.0, 0.0) }), (5.0, 0.0));
    assert_eq!(long_calls, 2);

    run_thread_rest_hooks();
    let mut short_calls = 0usize;
    let settled = crate::metrics_key().is_some();
    let first = cached_cap_metric("SHIFT", base, false, || { short_calls += 1; (33.0, 0.0) });
    let second = cached_cap_metric("SHIFT", base, false, || { short_calls += 1; (99.0, 0.0) });
    assert_eq!(first, (33.0, 0.0));
    if settled && crate::metrics_key().is_some() {
        assert_eq!(second, (33.0, 0.0));
        assert_eq!(short_calls, 1);
    }

    // `cap_width` and `optical_offset` match direct computation across repeated calls.
    let style = MarkdownStyle::neutral(true);
    let g = cap_geom(&style, TextStyle::new(14.0, 400.0));
    assert_eq!(cap_width("K", g), g.side);
    assert_eq!(cap_width("⌘", g), g.side);
    let w_raw = rune::text::measure("CTRL", &[], g.font, None).0;
    let text_w = if w_raw.is_finite() { w_raw.max(0.0) } else { 0.0 };
    let w_want = (((text_w + 2.0 * g.pad_x) * 2.0).ceil() * 0.5).max(g.side);
    assert_eq!(cap_width("CTRL", g).to_bits(), w_want.to_bits());
    assert_eq!(cap_width("CTRL", g).to_bits(), w_want.to_bits());
    assert_eq!(optical_offset("CTRL", g.font), (0.0, 0.0));
    let off_want = pair_bits(compute_optical_offset("K", g.font));
    assert_eq!(pair_bits(optical_offset("K", g.font)), off_want);
    assert_eq!(pair_bits(optical_offset("K", g.font)), off_want);

    run_thread_rest_hooks();
}

#[cfg(panic = "unwind")]
#[test]
fn keycap_cache_discards_on_unwind() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    run_thread_rest_hooks();
    let mk: crate::MetricsKey = (77, (1, 2));
    let k = MetricKey::new("ESC", TextStyle::new(10.5, 530.0), false).expect("short");
    let res = catch_unwind(AssertUnwindSafe(|| {
        with_keycap_cache(|c| {
            c.insert(mk, k, (12.0, 0.0));
            panic!("intentional unwind");
        });
    }));
    assert!(res.is_err());
    assert!(cache_stats().is_none(), "unwinding guard must discard cache");
    with_keycap_cache(|c| assert_eq!(c.get(mk, k), None));
    run_thread_rest_hooks();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn keycap_cache_is_isolated_across_threads() {
    run_thread_rest_hooks();
    let mk: crate::MetricsKey = (88, (3, 4));
    let style = TextStyle::new(10.5, 530.0);
    let k_main = MetricKey::new("MAIN", style, false).expect("short");
    let k_other = MetricKey::new("OTHER", style, false).expect("short");
    with_keycap_cache(|c| c.insert(mk, k_main, (11.0, 0.0)));

    let handle = std::thread::spawn(move || {
        assert!(cache_stats().is_none());
        with_keycap_cache(|c| {
            assert_eq!(c.get(mk, k_main), None);
            c.insert(mk, k_other, (22.0, 0.0));
        });
        run_thread_rest_hooks();
        assert!(cache_stats().is_none());
    });
    handle.join().expect("worker joined");

    with_keycap_cache(|c| {
        assert_eq!(c.get(mk, k_main), Some((11.0, 0.0)));
        assert_eq!(c.get(mk, k_other), None);
    });
    run_thread_rest_hooks();
}
