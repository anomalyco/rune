//! Regression tests for secure diff redaction and nested [`memo_unverified`] opt-out.

use std::cell::Cell;
use std::rc::Rc;

#[cfg(debug_assertions)]
use crate::{Icon, TextEdit, TextStyle, el, icon, text_input};
use crate::{Cx, El, Env, Runtime, col, memo, text};

#[cfg(debug_assertions)]
use super::derived_tests::scope;
use super::{MemoVerifyMode, cached, digest, memo_unverified};
#[cfg(debug_assertions)]
use super::{MemoCache, clear_stale_memo_reuses, region, region_warnings};

#[cfg(debug_assertions)]
#[test]
fn secure_diffs_redact_label_actions_web_image_matched_and_inherited() {
    struct State {
        step: u8,
        changed: bool,
        plain_edit: TextEdit,
        sec_edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let (step, changed) = (s.step, s.changed);
        let val = if changed { "tok-new-secret" } else { "tok-old-secret" };
        let url = if changed {
            "https://example.com/tok-new-secret.png"
        } else {
            "https://example.com/tok-old-secret.png"
        };
        let pub_val = if changed { "pub-b" } else { "pub-a" };
        let pub_url = if changed { "https://e.co/pub-b.png" } else { "https://e.co/pub-a.png" };
        memo("row", 0, || match step {
            // Direct `a11y.secure`.
            0 => el().secure().label(val),
            1 => el().secure().a11y_action(val, "Keep", |_: &mut State, _| {}),
            2 => el().secure().a11y_action("keep", val, |_: &mut State, _| {}),
            3 => el().secure().web_image(url),
            4 => el().secure().matched(val),
            // Isolated `input.secure` (without `a11y.secure`, `edit.is_secure()`, or `text.redacted`).
            5 => {
                let mut e = text_input(&s.plain_edit, TextStyle::new(14.0, 400.0)).label(val);
                e.cold_mut().input.as_deref_mut().expect("input").secure = true;
                e
            }
            6 => {
                let mut e = text_input(&s.plain_edit, TextStyle::new(14.0, 400.0)).web_image(url);
                e.cold_mut().input.as_deref_mut().expect("input").secure = true;
                e
            }
            // `input.edit.is_secure()`.
            7 => text_input(&s.sec_edit, TextStyle::new(14.0, 400.0)).a11y_action(
                "keep",
                val,
                |_: &mut State, _| {},
            ),
            8 => text_input(&s.sec_edit, TextStyle::new(14.0, 400.0)).matched(val),
            // Isolated `TextSpec::redacted` (without `a11y.secure` or `input`).
            9 => {
                let mut e = text("plain").label(val);
                e.text.as_mut().expect("text").redacted = true;
                e
            }
            10 => {
                let mut e = text("plain").matched(val);
                e.text.as_mut().expect("text").redacted = true;
                e
            }
            // Inherited security from an enclosing `.secure()` ancestor.
            11 => col().secure().child(el().label(val)),
            12 => col().secure().child(el().a11y_action(val, "Keep", |_: &mut State, _| {})),
            13 => col().secure().child(el().web_image(url)),
            14 => col().secure().child(el().matched(val)),
            15 => col().secure().child(text(val)),
            // One-sided security (old secure or new secure).
            16 => (if changed { el() } else { el().secure() }).label(val),
            17 => (if changed { el().secure() } else { el() }).label(val),
            // Non-secure controls remain readable.
            18 => el().matched(pub_val),
            19 => el().a11y_action(pub_val, "Keep", |_: &mut State, _| {}),
            _ => el().web_image(pub_url),
        })
    }

    let check = |step: u8| -> String {
        let mut rt = Runtime::new(
            State {
                step,
                changed: false,
                plain_edit: TextEdit::new("plain"),
                sec_edit: TextEdit::new("plain").secure(),
            },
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
        warnings[0].clone()
    };

    let redacted_cases = [
        (0, "(label: [redacted] -> [redacted])"),
        (1, "(handler options: custom_a11y_actions[0].id [redacted] -> [redacted])"),
        (2, "(handler options: custom_a11y_actions[0].label [redacted] -> [redacted])"),
        (3, "(visuals: web_image [redacted] -> [redacted])"),
        (4, "(element properties: matched [redacted] -> [redacted])"),
        (5, "(label: [redacted] -> [redacted])"),
        (6, "(visuals: web_image [redacted] -> [redacted])"),
        (7, "(handler options: custom_a11y_actions[0].label [redacted] -> [redacted])"),
        (8, "(element properties: matched [redacted] -> [redacted])"),
        (9, "(label: [redacted] -> [redacted])"),
        (10, "(element properties: matched [redacted] -> [redacted])"),
        (11, "(label: [redacted] -> [redacted])"),
        (12, "(handler options: custom_a11y_actions[0].id [redacted] -> [redacted])"),
        (13, "(visuals: web_image [redacted] -> [redacted])"),
        (14, "(element properties: matched [redacted] -> [redacted])"),
        (15, "(text: [redacted] -> [redacted])"),
        (16, "(label: [redacted] -> [redacted])"),
        (17, "(label: [redacted] -> [redacted])"),
    ];
    for (step, expected) in redacted_cases {
        let w = check(step);
        assert!(w.contains(expected), "step {step}: expected {expected} in {w}");
        assert!(
            !w.contains("tok-old") && !w.contains("tok-new"),
            "step {step}: secret leaked in {w}",
        );
    }

    let w_matched = check(18);
    assert!(
        w_matched.contains("(element properties: matched \"pub-a\" -> \"pub-b\")"),
        "unexpected non-secure matched diff: {w_matched}",
    );
    let w_action = check(19);
    assert!(
        w_action.contains("(handler options: custom_a11y_actions[0].id \"pub-a\" -> \"pub-b\")"),
        "unexpected non-secure action diff: {w_action}",
    );
    let w_img = check(20);
    assert!(
        w_img.contains("(visuals: web_image ")
            && w_img.contains("pub-a.png")
            && w_img.contains("pub-b.png"),
        "unexpected non-secure web_image diff: {w_img}",
    );
    clear_stale_memo_reuses();
}

#[test]
fn nested_memo_unverified_is_skipped_during_outer_verification() {
    struct State {
        outer_label: &'static str,
        inner_label: &'static str,
        tick: u32,
        inner_calls: Rc<Cell<usize>>,
        deep_calls: Rc<Cell<usize>>,
        leaf_calls: Rc<Cell<usize>>,
        cached_calls: Rc<Cell<usize>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let (ol, il) = (s.outer_label, s.inner_label);
        let (ic, dc, lc, cc) = (
            s.inner_calls.clone(),
            s.deep_calls.clone(),
            s.leaf_calls.clone(),
            s.cached_calls.clone(),
        );
        col().children([
            memo("outer", 0, || {
                col().children([
                    text(ol),
                    memo_unverified("inner", 0, || {
                        ic.set(ic.get() + 1);
                        text(il)
                    }),
                ])
            }),
            memo("outer-mid", 0, || {
                col().child(memo("mid", 0, || {
                    memo_unverified("deep", 0, || {
                        dc.set(dc.get() + 1);
                        text(il)
                    })
                }))
            }),
            memo("direct", 0, || {
                memo_unverified("leaf", 0, || {
                    lc.set(lc.get() + 1);
                    text(il)
                })
            }),
            memo("via-cached", 0, || {
                cached(digest("wrap"), || {
                    memo_unverified("c-inner", 0, || {
                        cc.set(cc.get() + 1);
                        text(il)
                    })
                })
            }),
        ])
    }

    for mode in [MemoVerifyMode::WARN, MemoVerifyMode::STRICT] {
        let (ic, dc, lc, cc) = (
            Rc::new(Cell::new(0)),
            Rc::new(Cell::new(0)),
            Rc::new(Cell::new(0)),
            Rc::new(Cell::new(0)),
        );
        let mut rt = Runtime::new(
            State {
                outer_label: "stable",
                inner_label: "v0",
                tick: 0,
                inner_calls: ic.clone(),
                deep_calls: dc.clone(),
                leaf_calls: lc.clone(),
                cached_calls: cc.clone(),
            },
            view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.verify_memos(mode);
        rt.frame(0.0);
        let (hits0, misses0) = rt.core().commit.memo_counts();
        assert_eq!((ic.get(), dc.get(), lc.get(), cc.get()), (1, 1, 1, 1));

        rt.update(|s, _| {
            s.inner_label = "v1";
            s.tick += 1;
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(
            (ic.get(), dc.get(), lc.get(), cc.get()),
            (1, 1, 1, 1),
            "nested memo_unverified must not re-run during enclosing verification ({mode:?})",
        );
        assert!(rt.stale_memo_reuses().is_empty(), "{mode:?}: {:?}", rt.stale_memo_reuses());
        let (hits1, misses1) = rt.core().commit.memo_counts();
        assert_eq!(hits1, hits0 + 4);
        assert_eq!(misses1, misses0);

        #[cfg(debug_assertions)]
        {
            rt.update(|s, _| {
                s.outer_label = "stale-outer";
                s.tick += 1;
            });
            if matches!(mode, MemoVerifyMode::Strict { .. }) {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    rt.frame(2.0 / 60.0);
                }));
                assert!(res.is_err(), "strict mode must still panic on genuine outer staleness");
            } else {
                rt.frame(2.0 / 60.0);
                let warnings = rt.stale_memo_reuses();
                assert_eq!(warnings.len(), 1, "{warnings:?}");
                assert!(
                    warnings[0].contains("\"outer\"")
                        && warnings[0].contains("stable")
                        && warnings[0].contains("stale-outer"),
                    "unexpected outer warning: {}",
                    warnings[0],
                );
            }
            assert_eq!(ic.get(), 1);
            clear_stale_memo_reuses();
        }
    }
}

#[cfg(debug_assertions)]
#[test]
fn nested_memo_unverified_version_change_and_region_opt_out() {
    struct VerState {
        inner_rev: u64,
        label: &'static str,
        tick: u32,
    }
    fn ver_view(s: &VerState, _: &mut Cx<VerState>) -> El {
        let _ = s.tick;
        let (inner_rev, label) = (s.inner_rev, s.label);
        memo("outer-ver", 0, || col().child(memo_unverified("inner-ver", inner_rev, || text(label))))
    }

    for mode in [MemoVerifyMode::WARN, MemoVerifyMode::STRICT] {
        let mut rt = Runtime::new(
            VerState { inner_rev: 0, label: "v0", tick: 0 },
            ver_view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.verify_memos(mode);
        rt.frame(0.0);
        rt.update(|s, _| {
            s.inner_rev = 1;
            s.label = "v1";
            s.tick += 1;
        });
        if matches!(mode, MemoVerifyMode::Strict { .. }) {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                rt.frame(1.0 / 60.0);
            }));
            assert!(res.is_err(), "outer memo passing stale inner version must panic in strict");
        } else {
            rt.frame(1.0 / 60.0);
            let warnings = rt.stale_memo_reuses();
            assert_eq!(warnings.len(), 1, "{warnings:?}");
            assert!(warnings[0].contains("\"outer-ver\""), "{}", warnings[0]);
        }
    }

    struct RegState {
        label: &'static str,
        tick: u32,
        calls: Rc<Cell<usize>>,
    }
    fn reg_view(s: &RegState, _: &mut Cx<RegState>) -> El {
        let _ = s.tick;
        let label = s.label;
        let calls = s.calls.clone();
        region("reg-unverified-outer", || {
            col().child(memo_unverified("reg-inner", 0, || {
                calls.set(calls.get() + 1);
                text(label)
            }))
        })
    }

    let calls = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        RegState { label: "v0", tick: 0, calls: calls.clone() },
        reg_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(MemoVerifyMode::WARN);
    rt.frame(0.0);
    rt.update(|s, _| {
        s.label = "v1";
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 1);
    assert!(
        !region_warnings().iter().any(|w| w.contains("\"reg-unverified-outer\"")),
        "unexpected region warning: {:?}",
        region_warnings(),
    );
    clear_stale_memo_reuses();
}

#[cfg(debug_assertions)]
#[test]
fn secure_diffs_redact_keys_and_remaining_string_fields() {
    static ICON_OLD: Icon = Icon { name: "tok-old-secret", view: 16.0, body: "" };
    static ICON_NEW: Icon = Icon { name: "tok-new-secret", view: 16.0, body: "" };
    struct KeyState {
        step: u8,
        changed: bool,
    }
    fn view(s: &KeyState, _: &mut Cx<KeyState>) -> El {
        let (step, changed) = (s.step, s.changed);
        let val = if changed { "tok-new-secret" } else { "tok-old-secret" };
        let pub_val = if changed { "pub-b" } else { "pub-a" };
        memo("row", 0, || match step {
            0 => el().secure().hover_group_shared(val),
            1 => el().secure().group_focus_within(val),
            2 => el().secure().joined_row_face(val),
            3 => icon(if changed { &ICON_NEW } else { &ICON_OLD }, 16.0).secure(),
            4 => el().secure().cache_key(if changed { 987_654 } else { 123_456 }),
            5 => el().secure().trace_namespace(val, "host"),
            6 => el().secure().above(val, 4.0),
            7 => el().secure().above("tok-old-secret", if changed { 8.0 } else { 4.0 }),
            8 => el().secure().lang(if changed { "fr" } else { "en" }),
            9 => el().secure().stick_bottom_stop_at(val, 8.0),
            10 => {
                el().secure().stick_bottom_stop_at("tok-old-secret", if changed { 16.0 } else { 8.0 })
            }
            11 => el().secure().on_far_from_bottom_under(16.0, val, |_: &mut KeyState, _| {}),
            12 => el().secure().label(val),
            13 => col().child(el().secure().key(val)),
            14 => col().child(if changed {
                el().key("tok-new-secret")
            } else {
                el().secure().key("tok-old-secret")
            }),
            15 => col().child(if changed {
                el().secure().key("tok-new-secret")
            } else {
                el().key("tok-old-secret")
            }),
            16 => col().secure().child(el().key(val)),
            17 => col().child(
                el().secure()
                    .key("tok-old-secret")
                    .opacity(if changed { 0.5 } else { 1.0 }),
            ),
            18 => {
                if changed {
                    col()
                } else {
                    col().child(el().secure().key("tok-old-secret"))
                }
            }
            19 => {
                if changed {
                    col().child(el().secure().key("tok-new-secret"))
                } else {
                    col()
                }
            }
            20 => {
                if changed {
                    col().secure()
                } else {
                    col().secure().child(el().key("tok-old-secret"))
                }
            }
            21 => {
                if changed {
                    col().secure().child(el().key("tok-new-secret"))
                } else {
                    col().secure()
                }
            }
            22 => el().hover_group_shared(pub_val),
            23 => col().child(el().key(pub_val)),
            24 => {
                if changed {
                    col().child(el().key("pub-add"))
                } else {
                    col()
                }
            }
            _ => {
                if changed {
                    col()
                } else {
                    col().child(el().key("pub-rem"))
                }
            }
        })
    }

    let check = |step: u8| -> String {
        let mut rt = Runtime::new(
            KeyState { step, changed: false },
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
        warnings[0].clone()
    };

    let redacted_cases = [
        (0, "(visuals: hover_share [redacted] -> [redacted])"),
        (1, "(visuals: group_focus [redacted] -> [redacted])"),
        (2, "(visuals: row_face [redacted] -> [redacted])"),
        (3, "(visuals: icon [redacted] -> [redacted])"),
        (4, "(visuals: cache_key [redacted] -> [redacted])"),
        (5, "(element properties: trace_namespace [redacted] -> [redacted])"),
        (6, "(element properties: above [redacted] -> [redacted])"),
        (7, "(element properties: above [redacted] -> [redacted])"),
        (8, "(element properties: lang [redacted] -> [redacted])"),
        (9, "(element properties: stick_bottom_stop [redacted] -> [redacted])"),
        (10, "(element properties: stick_bottom_stop [redacted] -> [redacted])"),
        (11, "(handler options: on_far_from_bottom [redacted] -> [redacted])"),
        (12, "reused at /[redacted] (label: [redacted] -> [redacted])"),
        (13, "reused at /row/[redacted] (key: [redacted] -> [redacted])"),
        (14, "reused at /row/[redacted] (key: [redacted] -> [redacted])"),
        (15, "reused at /row/[redacted] (key: [redacted] -> [redacted])"),
        (16, "reused at /[redacted]/[redacted] (key: [redacted] -> [redacted])"),
        (17, "reused at /row/[redacted] (opacity: 1.000 -> 0.500)"),
        (18, "reused at /row (children: 1 -> 0 (removed [redacted]))"),
        (19, "reused at /row (children: 0 -> 1 (added [redacted]))"),
        (20, "reused at /[redacted] (children: 1 -> 0 (removed [redacted]))"),
        (21, "reused at /[redacted] (children: 0 -> 1 (added [redacted]))"),
    ];
    for (step, expected) in redacted_cases {
        let w = check(step);
        assert!(w.contains(expected), "step {step}: expected {expected} in {w}");
        assert!(
            !w.contains("tok-old")
                && !w.contains("tok-new")
                && !w.contains("123456")
                && !w.contains("987654")
                && !w.contains("\"en\"")
                && !w.contains("\"fr\""),
            "step {step}: secret leaked in {w}",
        );
    }

    let public_cases = [
        (22, "reused at /row (visuals: hover_share \"pub-a\" -> \"pub-b\")"),
        (23, "reused at /row/pub-a (key: Some(\"pub-a\") -> Some(\"pub-b\"))"),
        (24, "reused at /row (children: 0 -> 1 (added pub-add))"),
        (25, "reused at /row (children: 1 -> 0 (removed pub-rem))"),
    ];
    for (step, expected) in public_cases {
        let w = check(step);
        assert!(w.contains(expected), "step {step}: expected {expected} in {w}");
    }
    clear_stale_memo_reuses();
}

#[cfg(debug_assertions)]
#[test]
fn panic_inside_verification_closure_restores_verify_and_probe_state() {
    clear_stale_memo_reuses();
    let inner_calls = Rc::new(Cell::new(0));
    let mut cache = MemoCache::default();
    cache.set_verify_mode(MemoVerifyMode::WARN);

    let guard = scope(cache);
    drop(memo("panic-outer", 0, || {
        col().children([
            text("stable"),
            memo("mid", 0, || {
                cached(digest("wrap"), || {
                    memo_unverified("inner", 0, || {
                        inner_calls.set(inner_calls.get() + 1);
                        text("v0")
                    })
                })
            }),
        ])
    }));
    drop(memo("panic-sibling", 0, || text("sib-0")));
    drop(region("panic-region", || {
        col().children([text("reg-0"), memo_unverified("reg-inner", 0, || text("ri-0"))])
    }));
    let (cache, _) = guard.finish();
    assert_eq!(inner_calls.get(), 1);
    assert!(!super::is_verifying());
    assert!(!super::verify::has_verify_probe());

    let guard = scope(cache);
    let saw_verifying = Rc::new(Cell::new(false));
    let saw_probe = Rc::new(Cell::new(false));
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(memo("panic-outer", 0, || {
            col().child(memo("mid", 0, || {
                cached(digest("wrap"), || {
                    saw_verifying.set(super::is_verifying());
                    saw_probe.set(super::verify::has_verify_probe());
                    drop(memo_unverified("inner", 0, || {
                        inner_calls.set(inner_calls.get() + 1);
                        text("v1")
                    }));
                    panic!("verification probe boom")
                })
            }))
        }));
    }));
    assert_eq!(
        res.expect_err("expected panic inside memo verification closure").downcast_ref::<&str>(),
        Some(&"verification probe boom"),
    );
    assert!(saw_verifying.get() && saw_probe.get(), "panic must run inside active probe");
    assert!(!super::is_verifying(), "memo scope stuck in verify mode after panic");
    assert!(!super::verify::has_verify_probe(), "verify probe leaked after panic");
    assert_eq!(inner_calls.get(), 1, "nested memo_unverified must not run before probe panic");

    let reg_saw_verifying = Rc::new(Cell::new(false));
    let reg_saw_probe = Rc::new(Cell::new(false));
    let reg_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(region("panic-region", || {
            reg_saw_verifying.set(super::is_verifying());
            reg_saw_probe.set(super::verify::has_verify_probe());
            panic!("region probe boom")
        }));
    }));
    assert_eq!(
        reg_res
            .expect_err("expected panic inside region verification closure")
            .downcast_ref::<&str>(),
        Some(&"region probe boom"),
    );
    assert!(reg_saw_verifying.get() && reg_saw_probe.get());
    assert!(!super::is_verifying(), "memo scope stuck in verify mode after region panic");
    assert!(!super::verify::has_verify_probe(), "verify probe leaked after region panic");

    drop(memo("panic-sibling", 0, || text("sib-1")));
    assert!(!super::is_verifying());
    assert!(!super::verify::has_verify_probe());
    let (cache, _) = guard.finish();
    assert_eq!(cache.stale_reuses().len(), 1, "{:?}", cache.stale_reuses());
    assert!(
        cache
            .stale_reuses()
            .iter()
            .any(|w| w.contains("\"panic-sibling\"") && w.contains("sib-1")),
        "subsequent sibling verification did not fire after panic: {:?}",
        cache.stale_reuses(),
    );

    let guard = scope(cache);
    drop(memo("panic-outer", 0, || {
        col().children([
            text("stale-after-panic"),
            memo("mid", 0, || {
                cached(digest("wrap"), || {
                    memo_unverified("inner", 0, || {
                        inner_calls.set(inner_calls.get() + 1);
                        text("v2")
                    })
                })
            }),
        ])
    }));
    assert!(!super::is_verifying());
    assert!(!super::verify::has_verify_probe());
    let (cache, _) = guard.finish();
    assert_eq!(inner_calls.get(), 1, "nested memo_unverified must stay skipped after recovery");
    assert!(
        cache
            .stale_reuses()
            .iter()
            .any(|w| w.contains("\"panic-outer\"") && w.contains("stale-after-panic")),
        "subsequent outer verification did not fire after panic: {:?}",
        cache.stale_reuses(),
    );
    clear_stale_memo_reuses();
}

#[cfg(debug_assertions)]
#[test]
fn secure_diffs_redact_memo_id_and_role() {
    struct State {
        step: u8,
        changed: bool,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let (step, changed) = (s.step, s.changed);
        let role = if changed { "secret-role-new" } else { "secret-role-old" };
        let val = if changed { "tok-new-secret" } else { "tok-old-secret" };
        match step {
            0 => memo("secret-memo-id", 0, || el().secure().label(val)),
            1 => memo("secret-memo-id", 0, || if changed { el() } else { el().secure() }),
            2 => memo("secret-memo-id", 0, || if changed { el().secure() } else { el() }),
            3 => memo("secret-memo-id", 0, || el().secure().role(role)),
            4 => memo("public-memo-id", 0, || col().child(el().secure().role(role))),
            5 => memo("secret-memo-id", 0, || col().secure().child(el().role(role))),
            6 => memo("secret-memo-id", 0, || {
                (if changed { el() } else { el().secure() }).role(role)
            }),
            7 => memo("secret-memo-id", 0, || {
                (if changed { el().secure() } else { el() }).role(role)
            }),
            _ => memo("public-memo-id", 0, || {
                el().role(if changed { "link" } else { "button" })
            }),
        }
    }

    let check = |step: u8| -> String {
        let mut rt = Runtime::new(
            State { step, changed: false, tick: 0 },
            view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.verify_memos(MemoVerifyMode::WARN);
        rt.frame(0.0);
        rt.update(|s, _| s.changed = true);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| s.tick += 1);
        rt.frame(2.0 / 60.0);
        let warnings = rt.stale_memo_reuses();
        assert_eq!(warnings.len(), 1, "step {step}: {warnings:?}");
        warnings[0].clone()
    };

    let redacted_cases = [
        (0, "stale memo [redacted] reused at /[redacted] (label: [redacted] -> [redacted])"),
        (1, "stale memo [redacted] reused at /[redacted] (a11y: secure true -> false)"),
        (2, "stale memo [redacted] reused at /[redacted] (a11y: secure false -> true)"),
        (3, "stale memo [redacted] reused at /[redacted] (role: [redacted] -> [redacted])"),
        (4, "stale memo \"public-memo-id\" reused at /public-memo-id/#0 (role: [redacted] -> [redacted])"),
        (5, "stale memo [redacted] reused at /[redacted]/#0 (role: [redacted] -> [redacted])"),
        (6, "stale memo [redacted] reused at /[redacted] (role: [redacted] -> [redacted])"),
        (7, "stale memo [redacted] reused at /[redacted] (role: [redacted] -> [redacted])"),
    ];
    for (step, expected) in redacted_cases {
        let w = check(step);
        assert!(w.contains(expected), "step {step}: expected {expected} in {w}");
        assert!(
            !w.contains("secret-memo-id")
                && !w.contains("secret-role-old")
                && !w.contains("secret-role-new")
                && !w.contains("tok-old")
                && !w.contains("tok-new"),
            "step {step}: secret leaked in {w}",
        );
    }

    let w_pub = check(8);
    assert!(
        w_pub.contains("stale memo \"public-memo-id\" reused at /public-memo-id (role: \"button\" -> \"link\")"),
        "unexpected non-secure role diff: {w_pub}",
    );
    clear_stale_memo_reuses();
}
