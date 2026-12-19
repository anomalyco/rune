//! Unit and headless runtime tests for opt-in debug stale-reuse verification of [`memo`].

#[cfg(debug_assertions)]
use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

#[cfg(debug_assertions)]
use crate::{Color, GrowthSpec, LiveText, Shape, TextEdit, TextStyle, Tracked, el, text_input};
use crate::{Cx, El, Env, Runtime, Tx, col, memo, text};

use super::{MemoVerifyMode, memo_unverified};

#[cfg(debug_assertions)]
use super::verify::parse_env_mode;
#[cfg(debug_assertions)]
use super::{
    clear_stale_memo_reuses, clear_verify_mode, set_verify_mode, stale_memo_reuses, verify_mode,
};

#[test]
fn off_by_default_runs_zero_extra_closure_evaluations() {
    struct State {
        rev: u64,
        label: &'static str,
        tick: u32,
        calls: Rc<Cell<usize>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let label = s.label;
        let calls = s.calls.clone();
        memo("row", s.rev, || {
            calls.set(calls.get() + 1);
            text(label)
        })
    }

    let calls = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State { rev: 1, label: "hello", tick: 0, calls: calls.clone() },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(calls.get(), 1);

    rt.update(|s, _| {
        s.label = "stale-but-unchecked";
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 1, "memo verification off by default must not re-run closure on hit");
    assert!(rt.stale_memo_reuses().is_empty());
}

#[test]
fn bumped_version_rebuilds_cleanly_with_zero_warnings() {
    struct State {
        rev: u64,
        label: &'static str,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let label = s.label;
        memo("row", s.rev, || text(label))
    }

    let mut rt = Runtime::new(
        State { rev: 1, label: "first", tick: 0 },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(MemoVerifyMode::STRICT);
    rt.frame(0.0);

    rt.update(|s, _| {
        s.rev = 2;
        s.label = "second";
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);

    // Subsequent hit with unchanged state stays clean under strict mode.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.stale_memo_reuses().is_empty());
}

#[test]
fn hot_struct_sizes_stay_pinned() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[cfg(debug_assertions)]
#[test]
fn stale_text_label_detected_in_warn_and_panics_in_strict() {
    struct State {
        rev: u64,
        label: &'static str,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let label = s.label;
        memo("row", s.rev, || text(label))
    }

    let mut rt = Runtime::new(
        State { rev: 0, label: "Hello", tick: 0 },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(MemoVerifyMode::WARN);
    rt.frame(0.0);
    assert!(rt.stale_memo_reuses().is_empty());

    rt.update(|s, _| {
        s.label = "Bonjour";
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    let warnings = rt.stale_memo_reuses();
    assert_eq!(warnings.len(), 1, "expected 1 stale warning, got {warnings:?}");
    assert!(warnings[0].contains("\"row\""), "missing memo id: {}", warnings[0]);
    assert!(warnings[0].contains("/row"), "missing path: {}", warnings[0]);
    assert!(warnings[0].contains("text"), "missing field kind: {}", warnings[0]);
    assert!(
        warnings[0].contains("Hello") && warnings[0].contains("Bonjour"),
        "missing text diff detail: {}",
        warnings[0]
    );

    // Strict mode panics immediately on the stale reuse.
    let mut strict_rt = Runtime::new(
        State { rev: 0, label: "Hello", tick: 0 },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    strict_rt.verify_memos(MemoVerifyMode::STRICT);
    strict_rt.frame(0.0);
    strict_rt.update(|s, _| {
        s.label = "Hola";
        s.tick += 1;
    });
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        strict_rt.frame(1.0 / 60.0);
    }));
    assert!(res.is_err(), "strict mode must panic on stale memo reuse");
}

#[cfg(debug_assertions)]
#[test]
fn matched_crop_alignment_is_part_of_visual_identity() {
    fn view(centered: &bool, _: &mut Cx<bool>) -> El {
        memo("card", 0, || if *centered { el().matched_crop_centered() } else { el().matched_crop() })
    }
    let mut rt = Runtime::new(false, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.verify_memos(MemoVerifyMode::WARN);
    rt.frame(0.0);
    rt.update(|centered, _| *centered = true);
    rt.frame(1.0 / 120.0);
    assert!(rt.stale_memo_reuses().iter().any(|w| w.contains("visuals")));
}

#[cfg(debug_assertions)]
#[test]
fn stale_style_visuals_and_child_count_detected() {
    struct StyleState {
        rev: u64,
        pad: f32,
        opacity: f32,
        count: usize,
        tick: u32,
    }
    fn view_style(s: &StyleState, _: &mut Cx<StyleState>) -> El {
        let _ = s.tick;
        let (pad, opacity, count) = (s.pad, s.opacity, s.count);
        memo("card", s.rev, || {
            let mut box_el = col().px(pad).opacity(opacity).fill(Color::WHITE);
            for i in 0..count {
                box_el = box_el.child(text(format!("item-{i}")).key(format!("i{i}")));
            }
            box_el
        })
    }

    // 1. Style (padding) change without version bump.
    let mut rt = Runtime::new(
        StyleState { rev: 0, pad: 4.0, opacity: 1.0, count: 1, tick: 0 },
        view_style,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(MemoVerifyMode::WARN);
    rt.frame(0.0);
    rt.update(|s, _| {
        s.pad = 16.0;
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.stale_memo_reuses().iter().any(|w| w.contains("\"card\"") && w.contains("style")),
        "expected style diff: {:?}",
        rt.stale_memo_reuses()
    );

    // 2. Visual opacity change without version bump.
    let mut rt_vis = Runtime::new(
        StyleState { rev: 0, pad: 4.0, opacity: 1.0, count: 1, tick: 0 },
        view_style,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_vis.verify_memos(MemoVerifyMode::WARN);
    rt_vis.frame(0.0);
    rt_vis.update(|s, _| {
        s.opacity = 0.5;
        s.tick += 1;
    });
    rt_vis.frame(1.0 / 60.0);
    assert!(
        rt_vis.stale_memo_reuses().iter().any(|w| w.contains("\"card\"") && w.contains("opacity")),
        "expected opacity diff: {:?}",
        rt_vis.stale_memo_reuses()
    );

    // 3. Child count change without version bump.
    let mut rt_kids = Runtime::new(
        StyleState { rev: 0, pad: 4.0, opacity: 1.0, count: 1, tick: 0 },
        view_style,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_kids.verify_memos(MemoVerifyMode::WARN);
    rt_kids.frame(0.0);
    rt_kids.update(|s, _| {
        s.count = 3;
        s.tick += 1;
    });
    rt_kids.frame(1.0 / 60.0);
    assert!(
        rt_kids
            .stale_memo_reuses()
            .iter()
            .any(|w| w.contains("\"card\"") && w.contains("children") && w.contains("1 -> 3")),
        "expected children diff: {:?}",
        rt_kids.stale_memo_reuses()
    );
}

#[cfg(debug_assertions)]
#[test]
fn stale_a11y_disabled_and_input_focus_detected() {
    struct FormState {
        rev: u64,
        aria_label: &'static str,
        disabled: bool,
        edit: TextEdit,
        tick: u32,
    }
    fn view(s: &FormState, _: &mut Cx<FormState>) -> El {
        let _ = s.tick;
        let aria_label = s.aria_label;
        let disabled = s.disabled;
        let edit = s.edit.clone();
        memo("form", s.rev, || {
            col().children([
                el().key("btn").role("button").label(aria_label).disabled(disabled),
                text_input(&edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(160.0, 32.0)
                    .on_edit(|s: &mut FormState| &mut s.edit),
            ])
        })
    }

    // Input focus change.
    let mut rt_focus = Runtime::new(
        FormState {
            rev: 0,
            aria_label: "Save",
            disabled: false,
            edit: TextEdit::new("abc"),
            tick: 0,
        },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_focus.verify_memos(MemoVerifyMode::WARN);
    rt_focus.frame(0.0);
    rt_focus.update(|s, _| {
        s.edit.focused = true;
        s.tick += 1;
    });
    rt_focus.frame(1.0 / 60.0);
    assert!(
        rt_focus
            .stale_memo_reuses()
            .iter()
            .any(|w| w.contains("\"form\"") && w.contains("/form/field") && w.contains("input focus")),
        "expected input focus diff: {:?}",
        rt_focus.stale_memo_reuses()
    );

    // Disabled flag change.
    let mut rt_dis = Runtime::new(
        FormState {
            rev: 0,
            aria_label: "Save",
            disabled: false,
            edit: TextEdit::new("abc"),
            tick: 0,
        },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_dis.verify_memos(MemoVerifyMode::WARN);
    rt_dis.frame(0.0);
    rt_dis.update(|s, _| {
        s.disabled = true;
        s.tick += 1;
    });
    rt_dis.frame(1.0 / 60.0);
    assert!(
        rt_dis
            .stale_memo_reuses()
            .iter()
            .any(|w| w.contains("\"form\"") && w.contains("/form/btn") && w.contains("disabled")),
        "expected disabled diff: {:?}",
        rt_dis.stale_memo_reuses()
    );

    // A11y label change.
    let mut rt_lbl = Runtime::new(
        FormState {
            rev: 0,
            aria_label: "Save",
            disabled: false,
            edit: TextEdit::new("abc"),
            tick: 0,
        },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_lbl.verify_memos(MemoVerifyMode::WARN);
    rt_lbl.frame(0.0);
    rt_lbl.update(|s, _| {
        s.aria_label = "Submit";
        s.tick += 1;
    });
    rt_lbl.frame(1.0 / 60.0);
    assert!(
        rt_lbl
            .stale_memo_reuses()
            .iter()
            .any(|w| w.contains("\"form\"") && w.contains("/form/btn") && w.contains("label")),
        "expected label diff: {:?}",
        rt_lbl.stale_memo_reuses()
    );
}

#[cfg(debug_assertions)]
#[test]
fn valid_memos_with_fresh_closures_nested_memos_tracked_live_and_empty_have_zero_false_positives() {
    struct State {
        rev: u64,
        tick: u32,
        tracked: Tracked<u32>,
        live_text: LiveText,
        edit: TextEdit,
        rows: Vec<&'static str>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let rev = s.rev;
        let tracked_val = *s.tracked;
        let live_text = s.live_text.clone();
        let edit = s.edit.clone();
        let row_count = s.rows.len();
        memo("outer", (rev, tracked_val, row_count), || {
            col().children([
                // Empty element.
                el().key("empty"),
                // Fresh on_press, on_hover, on_key closures every build.
                el().key("interactive")
                    .role("button")
                    .label("Action")
                    .shape(Shape::new().rect([0.0, 0.0, 12.0, 12.0], Color::WHITE))
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.tick += 1;
                    })
                    .on_hover(|s: &mut State| {
                        s.tick += 1;
                    })
                    .on_key(|_: &mut State, _, _| false),
                // LiveText handle updated in place without rebuilding memo.
                text(&*live_text.get()).key("live").live_text(&live_text),
                // Text input with fresh on_edit closure.
                text_input(&edit, TextStyle::new(14.0, 400.0))
                    .key("input")
                    .size(120.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.edit),
                // Nested memo with keyed children and a Tracked read inside the closure.
                memo("inner", (rev, tracked_val), || {
                    let inside_tracked = *s.tracked;
                    col().children([
                        text(format!("val={inside_tracked}")).key("k0"),
                        el().key("k1"),
                    ])
                }),
                // Virtual rows with fresh key/build closures and unchanged count.
                col().key("vlist").size(160.0, 80.0).growth(GrowthSpec::default()).virtual_rows(
                    row_count,
                    24.0,
                    |s: &State, i| Cow::Borrowed(s.rows[i]),
                    |s: &State, i| text(s.rows[i]),
                ),
            ])
        })
    }

    let live = LiveText::new("initial");
    let mut rt = Runtime::new(
        State {
            rev: 1,
            tick: 0,
            tracked: Tracked::new(7),
            live_text: live.clone(),
            edit: TextEdit::new("unchanged"),
            rows: vec!["r0", "r1"],
        },
        view,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(MemoVerifyMode::STRICT);
    rt.frame(0.0);

    // Mutate LiveText in place (memo does not need rebuild) and trigger a view commit via `tick`.
    assert!(live.set("updated-live"));
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.stale_memo_reuses().is_empty());

    // Another commit hit: still zero false positives and memo hits stay intact.
    let (hits_before, misses_before) = rt.core().commit.memo_counts();
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    let (hits_after, misses_after) = rt.core().commit.memo_counts();
    assert!(rt.stale_memo_reuses().is_empty());
    assert_eq!(hits_after, hits_before + 1, "verification probe must not corrupt memo hit counts");
    assert_eq!(misses_after, misses_before, "verification probe must not corrupt memo miss counts");
}

#[cfg(debug_assertions)]
#[test]
fn stale_nested_memo_inside_reused_outer_memo_is_detected_without_cache_corruption() {
    struct State {
        outer_rev: u64,
        inner_rev: u64,
        label: &'static str,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let inner_rev = s.inner_rev;
        let label = s.label;
        memo("outer", s.outer_rev, || {
            col().child(memo("inner", inner_rev, || text(label)))
        })
    }

    let mut rt = Runtime::new(
        State { outer_rev: 1, inner_rev: 1, label: "old", tick: 0 },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(MemoVerifyMode::WARN);
    rt.frame(0.0);
    let (hits0, misses0) = rt.core().commit.memo_counts();
    assert_eq!((hits0, misses0), (0, 2));

    // Change inner_rev + label without bumping outer_rev: outer hits and silently serves "old".
    rt.update(|s, _| {
        s.inner_rev = 2;
        s.label = "new";
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    let (hits1, misses1) = rt.core().commit.memo_counts();
    assert_eq!(hits1, 1, "outer memo hit once");
    assert_eq!(misses1, 2, "probe must not record misses for nested memos");
    let warnings = rt.stale_memo_reuses();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("\"outer\"")
            && warnings[0].contains("/outer/inner")
            && warnings[0].contains("old")
            && warnings[0].contains("new"),
        "unexpected warning: {}",
        warnings[0]
    );
}

#[cfg(debug_assertions)]
#[test]
fn sampling_cadence_checks_every_nth_hit_and_clear_resets_warnings() {
    struct State {
        rev: u64,
        label: &'static str,
        tick: u32,
        calls: Rc<Cell<usize>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let label = s.label;
        let calls = s.calls.clone();
        memo("sampled", s.rev, || {
            calls.set(calls.get() + 1);
            text(label)
        })
    }

    let calls = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State { rev: 0, label: "v0", tick: 0, calls: calls.clone() },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(MemoVerifyMode::warn_every(3));
    rt.frame(0.0);
    assert_eq!(calls.get(), 1); // initial miss

    // Hit 0 (0 % 3 == 0): verified (unchanged) -> 2 calls, 0 warnings.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 2);
    assert!(rt.stale_memo_reuses().is_empty());

    // Mutate without bumping rev:
    // Hit 1 (1 % 3 != 0): skipped -> still 2 calls, 0 warnings.
    rt.update(|s, _| {
        s.label = "v1";
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 2);
    assert!(rt.stale_memo_reuses().is_empty());

    // Hit 2 (2 % 3 != 0): skipped -> still 2 calls, 0 warnings.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 2);
    assert!(rt.stale_memo_reuses().is_empty());

    // Hit 3 (3 % 3 == 0): verified -> 3 calls, stale warning recorded!
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 3);
    assert_eq!(rt.stale_memo_reuses().len(), 1);

    rt.clear_stale_memo_reuses();
    assert!(rt.stale_memo_reuses().is_empty());
}

#[cfg(debug_assertions)]
#[test]
fn stale_secure_text_is_detected_without_leaking_secret() {
    struct State {
        rev: u64,
        secret: &'static str,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let secret = s.secret;
        memo("sec-memo", s.rev, || text(secret).secure())
    }

    let mut rt = Runtime::new(
        State { rev: 0, secret: "alpha-secret-token", tick: 0 },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(MemoVerifyMode::WARN);
    rt.frame(0.0);
    rt.update(|s, _| {
        s.secret = "beta-secret-token";
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    let warnings = rt.stale_memo_reuses();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("[redacted]"), "expected redacted marker: {}", warnings[0]);
    assert!(
        !warnings[0].contains("alpha-secret-token") && !warnings[0].contains("beta-secret-token"),
        "secure text leaked into warning: {}",
        warnings[0]
    );
}

#[cfg(debug_assertions)]
#[test]
fn thread_local_verify_mode_and_env_parser_work() {
    assert_eq!(parse_env_mode(""), MemoVerifyMode::Off);
    assert_eq!(parse_env_mode("0"), MemoVerifyMode::Off);
    assert_eq!(parse_env_mode("off"), MemoVerifyMode::Off);
    assert_eq!(parse_env_mode("false"), MemoVerifyMode::Off);
    assert_eq!(parse_env_mode("1"), MemoVerifyMode::WARN);
    assert_eq!(parse_env_mode("warn"), MemoVerifyMode::WARN);
    assert_eq!(parse_env_mode("true"), MemoVerifyMode::WARN);
    assert_eq!(parse_env_mode("panic"), MemoVerifyMode::STRICT);
    assert_eq!(parse_env_mode("strict"), MemoVerifyMode::STRICT);
    assert_eq!(parse_env_mode("5"), MemoVerifyMode::warn_every(5));
    assert_eq!(parse_env_mode("warn:4"), MemoVerifyMode::warn_every(4));
    assert_eq!(parse_env_mode("panic:3"), MemoVerifyMode::strict_every(3));
    assert_eq!(parse_env_mode("strict:2"), MemoVerifyMode::strict_every(2));
    assert_eq!(parse_env_mode("panic:0"), MemoVerifyMode::Off);

    clear_stale_memo_reuses();
    set_verify_mode(MemoVerifyMode::WARN);
    assert_eq!(verify_mode(), MemoVerifyMode::WARN);

    struct State {
        rev: u64,
        label: &'static str,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let label = s.label;
        memo("tls-row", s.rev, || text(label))
    }

    let mut rt = Runtime::new(
        State { rev: 0, label: "one", tick: 0 },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, _| {
        s.label = "two";
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    assert!(
        stale_memo_reuses().iter().any(|w| w.contains("\"tls-row\"") && w.contains("two")),
        "thread-local verify mode did not report stale memo: {:?}",
        stale_memo_reuses()
    );

    clear_verify_mode();
    clear_stale_memo_reuses();
}

#[test]
fn region_with_and_retained_region_verification_are_gated_by_opt_in() {
    use crate::{RetainedRegion, region_with};
    use super::region_warnings;

    struct State {
        key: u32,
        label: &'static str,
        tick: u32,
        region_id: &'static str,
        calls: Rc<Cell<usize>>,
        retained: RetainedRegion,
        retained_calls: Rc<Cell<usize>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let label = s.label;
        let calls = s.calls.clone();
        let ret_calls = s.retained_calls.clone();
        col().size(240.0, 80.0).children([
            region_with(s.region_id, s.key, || {
                calls.set(calls.get() + 1);
                text(label)
            }),
            s.retained
                .view("ret-gate", move |st: &State, _: &mut Cx<State>| {
                    ret_calls.set(ret_calls.get() + 1);
                    text(st.label).key("ret-gate-label").size(240.0, 30.0)
                })
                .size(240.0, 30.0),
        ])
    }

    // 1. Default (Off): region_with cache hit must not re-run closure and must not warn;
    //    RetainedRegion skips snapshot capture so verify_retained_regions() stays empty without
    //    false-positive mismatches even after an uninvalidated mutation or splice.
    let off_calls = Rc::new(Cell::new(0));
    let off_ret_calls = Rc::new(Cell::new(0));
    let mut rt_off = Runtime::new(
        State {
            key: 1,
            label: "v1",
            tick: 0,
            region_id: "region-gate-off",
            calls: off_calls.clone(),
            retained: RetainedRegion::new(),
            retained_calls: off_ret_calls.clone(),
        },
        view,
        (240.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_off.frame(0.0);
    assert_eq!(off_calls.get(), 1);
    assert_eq!(off_ret_calls.get(), 1);

    rt_off.update(|s, _| {
        s.label = "stale-off";
        s.tick += 1;
    });
    rt_off.frame(1.0 / 60.0);
    assert_eq!(
        off_calls.get(),
        1,
        "region_with verification off by default must not re-run closure on cache hit",
    );
    assert!(!region_warnings().iter().any(|w| w.contains("\"region-gate-off\"")));
    rt_off.state.label = "stale-retained-off";
    rt_off.frame(2.0 / 60.0);
    assert!(
        rt_off.verify_retained_regions().is_empty(),
        "un-snapshotted RetainedRegion must not emit false-positive warnings when verify is off",
    );

    // 2. Opt-in (MemoVerifyMode::WARN): stale region_with and RetainedRegion are caught in debug.
    let on_calls = Rc::new(Cell::new(0));
    let on_ret_calls = Rc::new(Cell::new(0));
    let mut rt_on = Runtime::new(
        State {
            key: 1,
            label: "v1",
            tick: 0,
            region_id: "region-gate-on",
            calls: on_calls.clone(),
            retained: RetainedRegion::new(),
            retained_calls: on_ret_calls.clone(),
        },
        view,
        (240.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_on.verify_memos(MemoVerifyMode::WARN);
    rt_on.frame(0.0);
    assert_eq!(on_calls.get(), 1);
    assert_eq!(on_ret_calls.get(), 1);

    rt_on.update(|s, _| {
        s.label = "stale-on";
        s.tick += 1;
    });
    rt_on.frame(1.0 / 60.0);
    let ret_builds_after_update = on_ret_calls.get();
    // Mutate state directly without `update()` / `invalidate()` so the committed retained snapshot
    // is not refreshed before `verify_retained_regions()` checks it.
    rt_on.state.label = "stale-retained-on";
    rt_on.frame(2.0 / 60.0);
    assert_eq!(on_ret_calls.get(), ret_builds_after_update);
    let ret_warnings = rt_on.verify_retained_regions();
    #[cfg(debug_assertions)]
    {
        assert_eq!(
            on_calls.get(),
            2,
            "region_with verification must re-run closure on hit when WARN is enabled",
        );
        assert!(
            region_warnings().iter().any(|w| w.contains("\"region-gate-on\"")),
            "expected stale region_with warning, got {:?}",
            region_warnings(),
        );
        assert_eq!(ret_warnings.len(), 1, "expected 1 stale retained warning, got {ret_warnings:?}");
    }
    #[cfg(not(debug_assertions))]
    {
        assert_eq!(on_calls.get(), 1);
        assert!(ret_warnings.is_empty());
    }
}

#[cfg(debug_assertions)]
#[test]
fn stale_warning_reports_call_site_and_field_details() {
    struct State {
        step: u8,
        changed: bool,
        line: Rc<Cell<u32>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let (step, changed) = (s.step, s.changed);
        s.line.set(line!() + 1);
        memo("row", 0, || match step {
            0 => el().role("button").label("Open").expanded(changed),
            1 => if changed { el().description("Details") } else { el() },
            2 => el().busy(changed),
            3 => el().secure().a11y_value(if changed { "secret-two" } else { "secret-one" }),
            4 => if changed { el().hover_alone() } else { el() },
            5 => if changed { el().matched_crop_centered() } else { el().matched_crop() },
            6 => if changed { el().unmirrored() } else { el() },
            7 => if changed { el().press_on_down() } else { el() },
            8 => if changed { el().wheel_passes_below() } else { el() },
            _ => if changed { el().click_slop(8.0) } else { el() },
        })
    }
    let check = |step: u8| -> (String, u32) {
        let line = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            State { step, changed: false, line: line.clone() },
            view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.verify_memos(MemoVerifyMode::WARN);
        rt.frame(0.0);
        rt.update(|s, _| s.changed = true);
        rt.frame(1.0 / 60.0);
        let warnings = rt.stale_memo_reuses();
        assert_eq!(warnings.len(), 1, "step {step}: {warnings:?}");
        (warnings[0].clone(), line.get())
    };

    let (w0, line) = check(0);
    let site = format!("[{}:{line}]", file!());
    assert!(
        w0.contains(&format!("(a11y: expanded false -> true) {site}:")),
        "missing a11y detail or call site {site}: {w0}",
    );
    let cases = [
        (1, "(a11y: description none -> \"Details\")"),
        (2, "(a11y: busy false -> true)"),
        (3, "(a11y: value [redacted] -> [redacted])"),
        (4, "(visuals: hover_alone false -> true)"),
        (5, "(visuals: flight_fit CropLeading -> CropCentered)"),
        (6, "(element properties: unmirrored false -> true)"),
        (7, "(handler options: press_on_down false -> true)"),
        (8, "(handler options: wheel_passes_below false -> true)"),
        (9, "(handler options: click_slop none -> 8.0)"),
    ];
    for (step, expected) in cases {
        let (w, _) = check(step);
        assert!(w.contains(expected), "step {step}: expected {expected} in {w}");
        if step == 3 {
            assert!(!w.contains("secret-one") && !w.contains("secret-two"), "leaked: {w}");
        }
    }
    clear_stale_memo_reuses();
}

#[test]
fn memo_unverified_skips_rerun_reports_and_sample_counter() {
    struct State {
        label: &'static str,
        tick: u32,
        unverified_calls: Rc<Cell<usize>>,
        verified_calls: Rc<Cell<usize>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let label = s.label;
        let (u, v) = (s.unverified_calls.clone(), s.verified_calls.clone());
        col().children([
            memo_unverified("live", 0, || {
                u.set(u.get() + 1);
                text(label)
            }),
            memo("checked", 0, || {
                v.set(v.get() + 1);
                text("static")
            }),
        ])
    }

    let (u, v) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    let mut rt = Runtime::new(
        State { label: "v0", tick: 0, unverified_calls: u.clone(), verified_calls: v.clone() },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(MemoVerifyMode::STRICT);
    rt.frame(0.0);
    rt.update(|s, _| {
        s.label = "v1";
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(u.get(), 1, "memo_unverified must never re-run on cache hit");
    assert!(rt.stale_memo_reuses().is_empty());

    let (su, sv) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    let mut sampled = Runtime::new(
        State { label: "v0", tick: 0, unverified_calls: su.clone(), verified_calls: sv.clone() },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    sampled.verify_memos(MemoVerifyMode::warn_every(2));
    sampled.frame(0.0);
    for _ in 0..2 {
        sampled.update(|s, _| s.tick += 1);
        sampled.frame(1.0 / 60.0);
    }
    assert_eq!(su.get(), 1);
    #[cfg(debug_assertions)]
    assert_eq!(sv.get(), 2, "memo_unverified must not advance verify_hits sample counter");
    #[cfg(not(debug_assertions))]
    assert_eq!(sv.get(), 1);
}
