//! Tests for `ui.rich` TLS scratch pooling, trim/rest hooks, and in-place default underline
//! patching (`default_underline_mask` + `extra_default_underlines`).

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use rune::{Color, El, Span, TextStr};
use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use super::{
    ACTIVE_TRIM_CAP, APPLIED, AppliedRich, MAX_RETAINED_CAP, Rich, record_default_underline,
    rich_scratch_rest_epoch, rich_scratch_stats, with_rich_scratch,
};
use crate::{Data, Script, ScriptOptions, Sources, default_palette};

fn hex(s: &str) -> Color {
    rune::color::hex(s).unwrap_or_else(|| panic!("invalid hex color {s:?}"))
}

fn find_by_key<'a>(el: &'a El, key: &str) -> Option<&'a El> {
    if el.key_ref() == Some(key) {
        return Some(el);
    }
    el.children.iter().find_map(|child| find_by_key(child, key))
}

fn text_of<'a>(root: &'a El, key: &str) -> &'a TextStr {
    let el = find_by_key(root, key).unwrap_or_else(|| panic!("missing key {key}"));
    &el.text
        .as_ref()
        .unwrap_or_else(|| panic!("key {key} is not a text element"))
        .content
}

fn reset_thread_state() {
    APPLIED.with(|a| a.borrow_mut().clear());
    run_thread_rest_hooks();
    assert!(rich_scratch_stats().is_none());
}

fn take_applied() -> Vec<AppliedRich> {
    APPLIED.with(|a| std::mem::take(&mut *a.borrow_mut()))
}

fn compile_script(name: &str, src: &str, opts: ScriptOptions) -> Script {
    let script = Script::with_options(name, Sources::single(src), opts);
    assert!(
        script.error().is_none(),
        "start error for {name}: {:?}",
        script.error()
    );
    script
}

#[test]
fn rich_content_sizes_inline_pooled_and_oversized_cap_scratch() {
    reset_thread_state();
    let src = r##"
const ui = require("@rune/ui");
const STYLE = Object.freeze({ color: ui.hex("#224466") });
module.exports = {
    empty() {
        return ui.rich([], STYLE, { key: "empty" });
    },
    short() {
        return ui.col({}, [
            ui.rich(["hi", " ", 7], STYLE, { key: "tiny" }),
            ui.rich(["abcdefghij", "klmnopqrstuv"], STYLE, { key: "len22" }),
            ui.rich(["héllo ", { text: "世界", bold: true }, "🦀"], STYLE, { key: "utf8" }),
            ui.rich(["x".repeat(48), "y".repeat(48)], STYLE, { key: "len96" }),
        ]);
    },
    oversized() {
        return ui.rich(
            [{ text: "a".repeat(6000), bold: true }, "b".repeat(6000)],
            STYLE,
            { key: "big" },
        );
    },
    smallAgain() {
        return ui.rich(["warm ", "reuse"], STYLE, { key: "warm" });
    },
};
"##;
    let script = compile_script("rich_sizes", src, ScriptOptions::new().strict_props(true));

    // Empty `ui.rich([])` returns `TextStr::EMPTY` without parking a zero-capacity scratch buffer.
    let root_empty = script.render_uncached::<()>("empty", false);
    let empty_text = text_of(&root_empty, "empty");
    assert!(empty_text.is_empty());
    assert!(empty_text.is_static());
    assert!(rich_scratch_stats().is_none());
    let _applied_empty = take_applied();

    let root_short = script.render_uncached::<()>("short", false);
    let tiny = text_of(&root_short, "tiny");
    assert_eq!(tiny.as_str(), "hi 7");
    assert!(tiny.is_inline());

    let len22 = text_of(&root_short, "len22");
    assert_eq!(len22.as_str(), "abcdefghijklmnopqrstuv");
    let inline_cap = if cfg!(target_pointer_width = "64") {
        22
    } else {
        10
    };
    assert_eq!(len22.is_inline(), 22 <= inline_cap);

    let utf8 = text_of(&root_short, "utf8");
    assert_eq!(utf8.as_str(), "héllo 世界🦀");
    assert_eq!(utf8.is_inline(), utf8.len() <= inline_cap);

    let len96 = text_of(&root_short, "len96");
    assert_eq!(len96.len(), 96);
    assert!(!len96.is_inline());
    assert_eq!(len96.as_str(), format!("{}{}", "x".repeat(48), "y".repeat(48)));
    let (short_len, short_cap) = rich_scratch_stats().expect("scratch parked after short render");
    assert_eq!(short_len, 0);
    assert!(short_cap > 0 && short_cap <= ACTIVE_TRIM_CAP);
    let _applied_short = take_applied();

    // Oversized content (`12 KiB > 4 KiB`) is preserved verbatim and scratch shrinks back to cap.
    let root_big = script.render_uncached::<()>("oversized", false);
    let big = text_of(&root_big, "big");
    let expected_big = format!("{}{}", "a".repeat(6000), "b".repeat(6000));
    assert_eq!(big.as_str(), expected_big);
    let applied_big = take_applied();
    assert_eq!(applied_big.len(), 1);
    assert_eq!(applied_big[0].spans.len(), 1);
    assert_eq!((applied_big[0].spans[0].start, applied_big[0].spans[0].end), (0, 6000));

    let (big_len, big_cap) = rich_scratch_stats().expect("scratch parked after oversized render");
    assert_eq!(big_len, 0);
    assert!(
        big_cap > ACTIVE_TRIM_CAP && big_cap <= MAX_RETAINED_CAP,
        "expected capped warm capacity in ({ACTIVE_TRIM_CAP}, {MAX_RETAINED_CAP}], got {big_cap}"
    );

    // Subsequent small render reuses the warm buffer without retaining the previous 12 KiB text.
    let root_warm = script.render_uncached::<()>("smallAgain", false);
    assert_eq!(text_of(&root_warm, "warm").as_str(), "warm reuse");
    assert_eq!(rich_scratch_stats(), Some((0, big_cap)));
    assert!(script.log().is_empty(), "unexpected logs: {:?}", script.log());
    run_thread_rest_hooks();
}

#[test]
fn default_underline_mask_and_overflow_cover_1_to_130_spans() {
    reset_thread_state();

    // Directly verify `record_default_underline` keeps `extra` unallocated through index 63 and
    // spills into `extra` at index 64+.
    let mut mask = 0u64;
    let mut extra = Vec::new();
    for idx in 0..64 {
        record_default_underline(idx, idx, &mut mask, &mut extra).expect("inline index fits");
    }
    assert_eq!(mask, u64::MAX);
    assert_eq!(extra.capacity(), 0, "overflow Vec must remain unallocated for idx < 64");
    for idx in 64..130 {
        record_default_underline(idx, idx, &mut mask, &mut extra).expect("overflow index fits");
    }
    assert_eq!(extra.len(), 66);
    assert_eq!(extra[0], 64);
    assert_eq!(extra[65], 129);

    let src = r##"
const ui = require("@rune/ui");
const DEF = ui.hex("#ff0000");
const SEG = ui.hex("#0000ff");
const ULINE = ui.hex("#00aa00");
const STYLE = Object.freeze({ color: DEF });
let next = 1;
module.exports = {
    batch() {
        const out = [];
        for (let k = 0; k < 10 && next <= 130; k++, next++) {
            const n = next;
            const items = [];
            for (let i = 0; i < n; i++) {
                if (i === 32) {
                    items.push({ text: "", underline: true });
                }
                const kind = i & 3;
                if (kind === 0) {
                    items.push({ text: "a", underline: true });
                } else if (kind === 1) {
                    items.push({ text: "b", underline: true, color: SEG });
                } else if (kind === 2) {
                    items.push({ text: "c", underline: ULINE });
                } else {
                    items.push({ text: "d", bold: true });
                }
            }
            out.push(ui.rich(items, STYLE));
        }
        return ui.col({}, out);
    },
    allDefault() {
        const items = [];
        for (let i = 0; i < 130; i++) {
            items.push({ text: "x", underline: true });
        }
        return ui.rich(items, STYLE);
    },
    themeFallback() {
        return ui.rich([{ text: "plain", underline: true }]);
    },
};
"##;
    let def = hex("#ff0000");
    let seg = hex("#0000ff");
    let uline = hex("#00aa00");
    let script = compile_script("rich_underlines", src, ScriptOptions::new().strict_props(true));

    let mut checked = 0usize;
    for chunk in 0..13 {
        drop(script.render_uncached::<()>("batch", false));
        let applied = take_applied();
        assert_eq!(applied.len(), 10, "batch {chunk} should apply 10 nodes");
        checked += applied.len();
        for (offset, entry) in applied.iter().enumerate() {
            let n = chunk * 10 + offset + 1;
            assert_eq!(entry.content.len(), n);
            assert_eq!(entry.spans.len(), n);
            for (i, span) in entry.spans.iter().enumerate() {
                assert_eq!((span.start, span.end), (i as u32, (i + 1) as u32));
                match i & 3 {
                    0 => {
                        assert_eq!(span.color, None);
                        assert_eq!(span.underline, Some(def));
                    }
                    1 => {
                        assert_eq!(span.color, Some(seg));
                        assert_eq!(span.underline, Some(seg));
                    }
                    2 => {
                        assert_eq!(span.color, None);
                        assert_eq!(span.underline, Some(uline));
                    }
                    _ => {
                        assert_eq!(span.underline, None);
                        assert!(span.weight.is_some());
                    }
                }
            }
        }
    }
    assert_eq!(checked, 130);

    // Every bit in `0..64` plus every overflow slot in `64..130` patches in place.
    drop(script.render_uncached::<()>("allDefault", false));
    let all = take_applied();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].spans.len(), 130);
    for span in &all[0].spans {
        assert_eq!(span.underline, Some(def));
    }

    // Without a node `color` prop, `underline: true` resolves to the theme's `text` colour.
    drop(script.render_uncached::<()>("themeFallback", false));
    let fallback = take_applied();
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].spans.len(), 1);
    assert_eq!(
        fallback[0].spans[0].underline,
        Some(rune::tok::theme(false).text)
    );

    // Direct `Rich::apply` leaves non-marked spans untouched and respects segment color.
    let mut el = rune::text("abc");
    let mut s1 = Span::new(1, 2);
    s1.color = Some(seg);
    let direct = Rich {
        content: "abc".to_owned(),
        spans: vec![Span::new(0, 1), s1, Span::new(2, 3)],
        default_underline_mask: 0b11,
        extra_default_underlines: Vec::new(),
        strikes: Vec::new(),
        links: Vec::new(),
    };
    direct.apply(&mut el, def);
    let applied_direct = take_applied();
    assert_eq!(applied_direct.len(), 1);
    assert_eq!(applied_direct[0].spans[0].underline, Some(def));
    assert_eq!(applied_direct[0].spans[1].underline, Some(seg));
    assert_eq!(applied_direct[0].spans[2].underline, None);

    assert!(script.log().is_empty(), "unexpected logs: {:?}", script.log());
    run_thread_rest_hooks();
}

#[test]
fn mid_object_error_rolls_back_and_caps_scratch() {
    reset_thread_state();
    let src = r##"
const ui = require("@rune/ui");
let errs = [];
function catchErr(fn) {
    try {
        fn();
        errs.push("OK");
    } catch (e) {
        errs.push(e.message || String(e));
    }
}
module.exports = {
    onlyErr() {
        errs = [];
        const prefix = "LEAK_".repeat(1200);
        catchErr(() => ui.rich([prefix, { text: "partial", href: "" }]));
        return ui.box({});
    },
    render() {
        errs = [];
        const prefix = "LEAK_".repeat(1200);
        catchErr(() => ui.rich([prefix, { text: "partial", href: "" }]));
        catchErr(() => ui.rich([prefix, { text: "partial", weight: 0 }]));
        catchErr(() => ui.rich([prefix, { bold: true }]));
        catchErr(() => ui.rich([prefix, true]));
        return ui.rich(["clean", " ", "ok"], { key: "after" });
    },
    errs() {
        return errs;
    },
};
"##;
    let script = compile_script("rich_err_rollback", src, ScriptOptions::new().strict_props(true));

    drop(script.render_uncached::<()>("onlyErr", false));
    let (err_len, err_cap) = rich_scratch_stats().expect("scratch parked after failed render");
    assert_eq!(err_len, 0);
    assert!(err_cap > 0 && err_cap <= MAX_RETAINED_CAP);

    let root = script.render_uncached::<()>("render", false);
    assert_eq!(text_of(&root, "after").as_str(), "clean ok");

    let (len, cap) = rich_scratch_stats().expect("scratch parked after failed and valid renders");
    assert_eq!(len, 0);
    assert!(cap > 0 && cap <= MAX_RETAINED_CAP);

    let Data::List(errs) = script.query("errs", []).expect("errs query") else {
        panic!("expected error list");
    };
    let expected = [
        "href must be a non-empty string",
        "weight",
        "needs a text string",
        "must be a string, number or object",
    ];
    assert_eq!(errs.len(), expected.len());
    for (idx, want) in expected.iter().enumerate() {
        let got = errs[idx].as_str().expect("error message string");
        assert!(
            got.contains(want),
            "case {idx}: expected {want:?} in {got:?}"
        );
    }
    assert!(script.log().is_empty(), "unexpected logs: {:?}", script.log());
    run_thread_rest_hooks();
}

#[test]
fn scratch_hooks_trim_to_active_cap_release_on_rest_and_deduplicate() {
    reset_thread_state();
    // Repeated idle hooks on an empty slot stay `None`.
    run_thread_trim_hooks();
    run_thread_rest_hooks();
    assert!(rich_scratch_stats().is_none());

    // Empty closure does not park a zero-capacity `String`.
    with_rich_scratch(|s| assert!(s.content.is_empty()));
    assert!(rich_scratch_stats().is_none());

    // Small buffer (`<= ACTIVE_TRIM_CAP`) stays warm across trim hooks.
    with_rich_scratch(|s| s.content.push_str("hello world"));
    let (len, small_cap) = rich_scratch_stats().expect("small scratch parked");
    assert_eq!(len, 0);
    assert!(small_cap > 0 && small_cap <= ACTIVE_TRIM_CAP);
    let e0 = rich_scratch_rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(rich_scratch_rest_epoch(), e0.wrapping_add(1));
    assert_eq!(rich_scratch_stats(), Some((0, small_cap)));

    // Oversized buffer trims to `MAX_RETAINED_CAP` on drop, then `ACTIVE_TRIM_CAP` on trim hook.
    with_rich_scratch(|s| s.content.push_str(&"x".repeat(MAX_RETAINED_CAP * 3)));
    let (_, steady_cap) = rich_scratch_stats().expect("steady scratch parked");
    assert!(steady_cap > ACTIVE_TRIM_CAP && steady_cap <= MAX_RETAINED_CAP);
    for _ in 0..8 {
        with_rich_scratch(|s| s.content.push_str("repeat"));
    }
    let e1 = rich_scratch_rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(
        rich_scratch_rest_epoch(),
        e1.wrapping_add(1),
        "trim hook must register only once per thread"
    );
    let (trimmed_len, trimmed_cap) = rich_scratch_stats().expect("trimmed scratch remains parked");
    assert_eq!(trimmed_len, 0);
    assert!(trimmed_cap > 0 && trimmed_cap <= ACTIVE_TRIM_CAP);

    // Rest hook releases the parked scratch completely (`0 B` retained) and bumps epoch once.
    let e2 = rich_scratch_rest_epoch();
    run_thread_rest_hooks();
    assert_eq!(
        rich_scratch_rest_epoch(),
        e2.wrapping_add(1),
        "rest hook must register only once per thread"
    );
    assert!(rich_scratch_stats().is_none());

    // Re-entrant entry uses a fresh fallback buffer without disturbing the outer buffer or slot.
    with_rich_scratch(|outer| {
        assert!(rich_scratch_stats().is_none());
        outer.content.push_str("outer-payload");
        with_rich_scratch(|inner| {
            assert!(inner.content.is_empty());
            inner.content.push_str("inner");
        });
        assert_eq!(outer.content, "outer-payload");
        let (inner_len, inner_cap) = rich_scratch_stats().expect("inner parked its fallback");
        assert_eq!(inner_len, 0);
        assert!(inner_cap >= 5);
    });
    assert!(rich_scratch_stats().is_some());

    // Mid-scope rest and trim hooks prevent the in-flight guard from re-parking its buffer.
    run_thread_rest_hooks();
    with_rich_scratch(|s| {
        s.content.push_str(&"r".repeat(MAX_RETAINED_CAP));
        run_thread_rest_hooks();
    });
    assert!(rich_scratch_stats().is_none());

    with_rich_scratch(|s| {
        s.content.push_str(&"t".repeat(MAX_RETAINED_CAP));
        run_thread_trim_hooks();
    });
    assert!(rich_scratch_stats().is_none());

    // Unwind safety: panicking inside the scope still clears and caps the scratch buffer.
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        with_rich_scratch(|s| {
            s.content.push_str(&"p".repeat(MAX_RETAINED_CAP * 2));
            panic!("intentional rich scratch panic");
        });
    }));
    assert!(panicked.is_err());
    let (after_len, after_cap) = rich_scratch_stats().expect("scratch restored after panic");
    assert_eq!(after_len, 0);
    assert!(after_cap > 0 && after_cap <= MAX_RETAINED_CAP);
    run_thread_rest_hooks();
}

#[test]
fn mid_render_palette_hooks_reject_reparking_inflight_scratch() {
    reset_thread_state();
    let base = default_palette();
    let hits = Rc::new(Cell::new(0u32));
    let hits_cb = Rc::clone(&hits);
    let palette = Rc::new(move |name: &str, dark: bool| match name {
        "hook-rest" => {
            hits_cb.set(hits_cb.get() + 1);
            assert!(rich_scratch_stats().is_none());
            run_thread_rest_hooks();
            rune::color::hex("#123456")
        }
        "hook-trim" => {
            hits_cb.set(hits_cb.get() + 1);
            assert!(rich_scratch_stats().is_none());
            run_thread_trim_hooks();
            rune::color::hex("#654321")
        }
        _ => base(name, dark),
    });
    let src = r#"
const ui = require("@rune/ui");
module.exports = {
    restCase() {
        return ui.rich(["z".repeat(6000), { text: "R", color: "hook-rest" }], { key: "r" });
    },
    trimCase() {
        return ui.rich(["w".repeat(6000), { text: "T", color: "hook-trim" }], { key: "t" });
    },
};
"#;
    let script = compile_script(
        "rich_palette_hooks",
        src,
        ScriptOptions::new().palette(palette).strict_props(true),
    );

    let root_r = script.render_uncached::<()>("restCase", false);
    assert_eq!(hits.get(), 1);
    assert_eq!(text_of(&root_r, "r").len(), 6001);
    assert!(rich_scratch_stats().is_none());
    let applied_r = take_applied();
    assert_eq!(applied_r.len(), 1);
    assert_eq!(applied_r[0].spans[0].color, Some(hex("#123456")));

    let root_t = script.render_uncached::<()>("trimCase", false);
    assert_eq!(hits.get(), 2);
    assert_eq!(text_of(&root_t, "t").len(), 6001);
    assert!(rich_scratch_stats().is_none());
    let applied_t = take_applied();
    assert_eq!(applied_t.len(), 1);
    assert_eq!(applied_t[0].spans[0].color, Some(hex("#654321")));

    assert!(script.log().is_empty(), "unexpected logs: {:?}", script.log());
    run_thread_rest_hooks();
}
