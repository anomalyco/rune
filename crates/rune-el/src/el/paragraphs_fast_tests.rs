use std::cell::Cell;

use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};
use rune_layout::prelude::FlexDirection;
use rune_text_types::paragraph_ranges;

use super::{
    ACTIVE_TRIM_CAP, MAX_RETAINED_CAP, PARAGRAPH_REST_EPOCH, PARAGRAPH_SCRATCH, ParagraphScratch,
    fill_paragraph_ranges_from, next_paragraph_sep, park_scratch, with_paragraph_scratch,
};
use crate::color::Color;
use crate::edit::TextEdit;
use crate::el::{
    Direction, Flow, RoleTag, TextDir, TextPath, TrailingLastLine, col, el, text, text_input,
};
use crate::text::{InlineBox, InlineBoxRun, Run};
use crate::tok::TextStyle;
use crate::{LiveText, Path};

const MIXED: &str = "hello\n\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}";

fn fill_paragraph_ranges(content: &str, out: &mut Vec<(usize, usize)>) {
    if let Some(first_sep) = next_paragraph_sep(content.as_bytes(), 0) {
        fill_paragraph_ranges_from(content, first_sep, out);
    } else {
        out.clear();
        out.push((0, content.len()));
    }
}

fn scratch_stats() -> Option<[(usize, usize); 2]> {
    PARAGRAPH_SCRATCH
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let s = slot.as_ref()?;
            Some([(s.ranges.len(), s.ranges.capacity()), (s.dirs.len(), s.dirs.capacity())])
        })
        .ok()
        .flatten()
}

fn rest_epoch() -> u64 {
    PARAGRAPH_REST_EPOCH.try_with(Cell::get).unwrap_or(0)
}

fn run_isolated(f: fn()) {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(f).join().expect("isolated test thread completed");
    #[cfg(target_arch = "wasm32")]
    f();
}

#[test]
fn fill_paragraph_ranges_matches_rune_text_types() {
    let cases = [
        "",
        "\n",
        "\r",
        "\r\n",
        "\n\r",
        "\r\r\n",
        "a\n",
        "\n\n",
        "a\r\nb",
        "a\rb",
        "a\u{001C}b\u{001D}c\u{001E}d",
        "a\u{001F}b",
        "a\u{0085}b",
        "a\u{0084}b\u{0086}c",
        "a\u{2029}b",
        "a\u{2028}b\u{202A}c",
        "a\u{000B}b\u{000C}c",
        "\u{2066}iso\u{2069}",
        "\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}",
        "123\nhello",
        "hello\n123",
        "plain ascii text",
    ];
    let mut out = Vec::with_capacity(64);
    for sample in cases {
        out.clear();
        out.push((99, 100));
        fill_paragraph_ranges(sample, &mut out);
        assert_eq!(out, paragraph_ranges(sample), "sample={sample:?}");
        assert!(out.capacity() >= 64);
    }

    let all_chars: String = ('\0'..=char::MAX).collect();
    fill_paragraph_ranges(&all_chars, &mut out);
    let want = paragraph_ranges(&all_chars);
    assert_eq!(out, want);
    assert_eq!(out.len(), 8);
}

fn assert_short_circuit_state_and_no_tls() {
    run_thread_rest_hooks();
    assert!(scratch_stats().is_none());

    for non_text in [el(), col()] {
        let out = non_text.dir_by_paragraph();
        assert!(out.text.is_none() && out.children.is_empty());
    }
    assert!(scratch_stats().is_none());

    let dir_transitions = [
        (TextDir::Auto, TextDir::Plaintext(None)),
        (TextDir::Fixed(Flow::Ltr), TextDir::Plaintext(None)),
        (TextDir::Plaintext(Some(Flow::Rtl)), TextDir::Plaintext(Some(Flow::Rtl))),
        (TextDir::ByteOrder, TextDir::ByteOrder),
    ];
    let single_lines = [
        "",
        "hello world",
        "\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}",
        "hello\u{2028}\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}",
    ];
    for sample in single_lines {
        for (initial, expected) in dir_transitions {
            let mut node = text(sample);
            if let Some(t) = node.text.as_mut() {
                t.set_dir(initial);
                t.set_shape(Some((1.0_f32.to_bits(), 42)));
                t.flags.set_sealed_isolates(true);
            }
            let out = node.dir_by_paragraph();
            let t = out.text.as_deref().unwrap();
            assert_eq!(t.dir(), expected);
            assert_eq!(t.shape(), None);
            assert!(!t.flags.has_sealed_isolates());
            assert!(t.cold.is_empty());
            assert!(out.children.is_empty() && out.role == RoleTag::TEXT);
        }
    }
    assert!(scratch_stats().is_none());

    // Single-line isolate marks still fold before the fast-path return.
    let isolated = text("hello").isolate(0..5, Direction::Ltr).dir_by_paragraph();
    let iso_t = isolated.text.as_deref().unwrap();
    assert_eq!(iso_t.content.as_str(), "\u{2066}hello\u{2069}");
    assert!(iso_t.cold.isolates.is_none());
    assert!(isolated.children.is_empty());
    assert!(scratch_stats().is_none());

    // Text inputs return before clearing `sealed_isolates` and never touch the pool.
    let mut field = text_input(&TextEdit::new(MIXED), TextStyle::new(14.0, 400.0));
    if let Some(t) = field.text.as_mut() {
        t.set_shape(Some((1.0_f32.to_bits(), 7)));
        t.flags.set_sealed_isolates(true);
    }
    let field_out = field.dir_by_paragraph();
    let ft = field_out.text.as_deref().unwrap();
    assert_eq!(ft.dir(), TextDir::Plaintext(None));
    assert_eq!(ft.shape(), None);
    assert!(ft.flags.has_sealed_isolates());
    assert!(field_out.children.is_empty());
    assert!(scratch_stats().is_none());

    // Every `is_always_whole` condition stays a single text without touching TLS.
    let live = LiveText::new("live");
    let run = Run::new("x");
    let mut redacted = text(MIXED);
    redacted.text.as_mut().unwrap().redacted = true;
    let mut with_inline_box = text(MIXED);
    with_inline_box.text.as_mut().unwrap().cold.inline_boxes.push(InlineBoxRun {
        at: 0,
        slot: InlineBox::new(8.0, 8.0),
        child: 0,
    });
    let mut with_trailing = text(MIXED);
    with_trailing.text.as_mut().unwrap().cold.trailing_last_line =
        Some(TrailingLastLine { gap: 2.0, child: 0 });
    let whole_cases = [
        (redacted, true),
        (text(MIXED).truncate(), false),
        (text(MIXED).truncate_fade(), false),
        (text(MIXED).max_lines(2), true),
        (text(MIXED).live_text(&live), false),
        (text(MIXED).advance_in(&run, 0), false),
        (text(MIXED).text_path(TextPath::new(Path::new())), false),
        (with_inline_box, false),
        (with_trailing, false),
    ];
    for (mut node, expect_no_cold) in whole_cases {
        if let Some(t) = node.text.as_mut() {
            t.set_shape(Some((2.0_f32.to_bits(), 9)));
            t.flags.set_sealed_isolates(true);
        }
        let out = node.dir_by_paragraph();
        let t = out.text.as_deref().unwrap();
        assert_eq!(t.dir(), TextDir::Plaintext(None));
        assert_eq!(t.shape(), None);
        assert!(!t.flags.has_sealed_isolates());
        if expect_no_cold {
            assert!(t.cold.is_empty());
        }
        assert!(out.children.is_empty() && out.role == RoleTag::TEXT);
    }
    assert!(scratch_stats().is_none());
}

#[test]
fn single_line_and_always_whole_short_circuit_preserve_state_and_skip_tls() {
    run_isolated(assert_short_circuit_state_and_no_tls);
}

#[test]
fn multiline_inheritance_separators_isolates_and_projections() {
    for uniform in ["hello\nworld", "\u{0645}\u{0631}\n\u{062d}\u{0628}", "123\n456", "hello\n123", "\u{0645}\n123"] {
        let out = text(uniform).dir_by_paragraph();
        let t = out.text.as_deref().unwrap();
        assert!(out.children.is_empty() && t.cold.is_empty());
        assert_eq!(t.dir(), TextDir::Plaintext(None));
    }

    let leading_neutral = text("123\nhello").dir_by_paragraph();
    assert_eq!(leading_neutral.children.len(), 2);
    assert_eq!(leading_neutral.children[0].text.as_deref().unwrap().content.as_str(), "123");
    assert_eq!(leading_neutral.children[0].flags.dir(), None);
    assert_eq!(leading_neutral.children[1].text.as_deref().unwrap().content.as_str(), "hello");
    assert_eq!(leading_neutral.children[1].flags.dir(), None);

    let inherited = text("\u{0645}\u{0631}\n123\nhello\n456").dir_by_paragraph();
    assert!(inherited.text.is_none() && inherited.role == RoleTag::GROUP);
    assert_eq!(inherited.style.flex_direction(), FlexDirection::Column);
    let expected = [
        ("p0", "\u{0645}\u{0631}", None),
        ("p1", "123", Some(Direction::Rtl)),
        ("p2", "hello", None),
        ("p3", "456", Some(Direction::Ltr)),
    ];
    assert_eq!(inherited.children.len(), expected.len());
    for (child, (key, body, dir)) in inherited.children.iter().zip(expected) {
        assert_eq!(child.key.as_deref(), Some(key));
        assert_eq!(child.text.as_deref().unwrap().content.as_str(), body);
        assert_eq!(child.flags.dir(), dir);
    }

    for sep in ["\r\n", "\r", "\u{0085}", "\u{2029}", "\u{001C}", "\u{001D}", "\u{001E}"] {
        let joined = format!("hello{sep}\u{0645}\u{0631}");
        let split = text(joined).dir_by_paragraph();
        assert_eq!(split.children.len(), 2, "sep={sep:?}");
        assert_eq!(split.children[0].text.as_deref().unwrap().content.as_str(), "hello");
        assert_eq!(split.children[1].text.as_deref().unwrap().content.as_str(), "\u{0645}\u{0631}");
    }

    let iso_split = text("hello\n\u{0645}\u{0631} path").isolate(11..15, Direction::Ltr).dir_by_paragraph();
    assert_eq!(iso_split.children.len(), 2);
    assert_eq!(iso_split.children[1].text.as_deref().unwrap().content.as_str(), "\u{0645}\u{0631} \u{2066}path\u{2069}");

    // An isolated RTL line has no strong char outside isolates, so it inherits LTR and stays whole.
    let iso_whole = text("hello\n\u{0645}\u{0631}").isolate(6..10, Direction::Rtl).dir_by_paragraph();
    assert!(iso_whole.children.is_empty());
    assert!(iso_whole.text.as_deref().unwrap().content.as_str().contains('\u{2067}'));

    assert!(text(MIXED).conceal([5..6]).dir_by_paragraph().children.is_empty());
    assert_eq!(text(MIXED).conceal([0..2]).dir_by_paragraph().children.len(), 2);
    assert!(text(MIXED).replace_range(4..8, "x").dir_by_paragraph().children.is_empty());
    assert_eq!(text(MIXED).replace_range(0..2, "x").dir_by_paragraph().children.len(), 2);
    assert!(text(MIXED).a11y_replace(4..8, "x").dir_by_paragraph().children.is_empty());
    assert_eq!(text(MIXED).a11y_replace(6..8, "x").dir_by_paragraph().children.len(), 2);
    assert_eq!(text(MIXED).selection_color(Color::BLACK).dir_by_paragraph().children.len(), 2);

    let with_child = text(MIXED).child(el()).dir_by_paragraph();
    assert_eq!(with_child.children.len(), 3);
    assert!(with_child.children[2].text.is_none());
}

fn assert_tls_lifecycle() {
    run_thread_rest_hooks();
    assert!(scratch_stats().is_none());

    with_paragraph_scratch(|s| {
        assert!(s.ranges.is_empty() && s.dirs.is_empty());
    });
    assert!(scratch_stats().is_none());

    assert_eq!(text(MIXED).dir_by_paragraph().children.len(), 2);
    let [(rl, rc), (dl, dc)] = scratch_stats().expect("multi-paragraph call warms pool");
    assert_eq!((rl, dl), (0, 0));
    assert!(rc >= 2 && dc >= 2);

    // Re-entrant checkout allocates a fresh scratch and keeps outer state intact.
    with_paragraph_scratch(|outer| {
        assert!(scratch_stats().is_none());
        outer.ranges.push((0, 5));
        outer.dirs.push((Some(Direction::Ltr), false));
        with_paragraph_scratch(|inner| {
            assert!(inner.ranges.is_empty() && inner.dirs.is_empty());
            inner.ranges.push((6, 10));
            inner.dirs.push((Some(Direction::Rtl), false));
        });
        assert_eq!(outer.ranges, [(0, 5)]);
        assert_eq!(outer.dirs, [(Some(Direction::Ltr), false)]);
        let [(irl, irc), (idl, idc)] = scratch_stats().expect("inner parked cleared scratch");
        assert_eq!((irl, idl), (0, 0));
        assert!(irc >= 1 && idc >= 1);
    });
    let [(orl, _), (odl, _)] = scratch_stats().expect("slot retains cleared scratch");
    assert_eq!((orl, odl), (0, 0));

    // Borrow contention falls back cleanly without panicking.
    PARAGRAPH_SCRATCH
        .try_with(|cell| {
            let _held = cell.borrow_mut();
            assert_eq!(text(MIXED).dir_by_paragraph().children.len(), 2);
        })
        .expect("TLS available");

    // Steady-state drop caps at `MAX_RETAINED_CAP`; trim drops to `ACTIVE_TRIM_CAP`; rest releases.
    with_paragraph_scratch(|s| {
        s.ranges.reserve(MAX_RETAINED_CAP + 64);
        s.dirs.reserve(MAX_RETAINED_CAP + 64);
        s.ranges.push((0, 1));
    });
    let [(wl, wc), (wdl, wdc)] = scratch_stats().expect("warm scratch parked");
    assert_eq!((wl, wdl), (0, 0));
    assert!(wc > ACTIVE_TRIM_CAP && wc <= MAX_RETAINED_CAP);
    assert!(wdc > ACTIVE_TRIM_CAP && wdc <= MAX_RETAINED_CAP);

    let e0 = rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(rest_epoch(), e0.wrapping_add(1));
    let [(tl, tc), (tdl, tdc)] = scratch_stats().expect("trimmed scratch kept");
    assert_eq!((tl, tdl), (0, 0));
    assert!(tc > 0 && tc <= ACTIVE_TRIM_CAP);
    assert!(tdc > 0 && tdc <= ACTIVE_TRIM_CAP);

    run_thread_rest_hooks();
    assert_eq!(rest_epoch(), e0.wrapping_add(2));
    assert!(scratch_stats().is_none());

    // Trim or rest while checked out bumps the epoch so the returning guard discards its scratch.
    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        with_paragraph_scratch(|s| {
            s.ranges.reserve(8);
            s.dirs.reserve(8);
            hook();
        });
        assert!(scratch_stats().is_none());
    }

    // Direct stale-epoch check in `park_scratch` rejects outdated epochs.
    let mut stale = ParagraphScratch::default();
    stale.ranges.reserve(8);
    park_scratch(stale, rest_epoch().wrapping_sub(1));
    assert!(scratch_stats().is_none());

    #[cfg(not(target_arch = "wasm32"))]
    {
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_paragraph_scratch(|s| {
                s.ranges.push((0, 3));
                s.dirs.push((Some(Direction::Rtl), true));
                panic!("paragraph scratch unwind");
            });
        }))
        .is_err();
        assert!(panicked);
        let [(ul, uc), (udl, udc)] = scratch_stats().expect("cleared scratch parked after unwind");
        assert_eq!((ul, udl), (0, 0));
        assert!(uc >= 1 && udc >= 1);
    }

    run_thread_rest_hooks();
    assert!(scratch_stats().is_none());
}

#[test]
fn tls_scratch_reentry_contention_unwind_trim_rest_and_stale_epoch() {
    run_isolated(assert_tls_lifecycle);
}
