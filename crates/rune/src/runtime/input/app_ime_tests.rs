//! Deterministic tests for `Tx::live_only` in `App::on_ime` across `Ime::*`, `finish_composition`,
//! mid-composition `Ime::Disabled` folding, focused `text_input` isolation, iOS `KeyboardTarget`,
//! and touch press handoff.
use std::time::Duration;

use super::*;
use crate::{Cx, El, Env, Live, Spring, TextEdit, TextStyle, TouchPhase, col, el, text, text_input};

struct AppImeState {
    log: Vec<String>,
    field: TextEdit,
    field_changes: u32,
    field_selections: u32,
    caret: bool,
    caret_pos: Live<[f32; 2]>,
    view_count: u32,
    shifted: bool,
    // Controls for `App::on_ime` behavior (hooks are plain `fn` pointers).
    take: bool,
    live_only: bool,
    bump_view: bool,
    arm_wake: bool,
    ask_animated: bool,
    nudge_caret: bool,
    // Optional per-event overrides for mid-composition `Ime::Disabled` (`ClearPreedit` + `Disabled`).
    // (take, live_only, arm_wake, ask_instant, shift_box)
    clear_override: Option<(bool, bool, bool, bool, bool)>,
    // (take, live_only, ask_animated)
    disabled_override: Option<(bool, bool, bool)>,
}

impl Default for AppImeState {
    fn default() -> Self {
        Self {
            log: Vec::new(),
            field: TextEdit::default(),
            field_changes: 0,
            field_selections: 0,
            caret: true,
            caret_pos: Live::new([0.0, 0.0]),
            view_count: 0,
            shifted: false,
            take: true,
            live_only: true,
            bump_view: false,
            arm_wake: false,
            ask_animated: false,
            nudge_caret: true,
            clear_override: None,
            disabled_override: None,
        }
    }
}

fn app_ime_view(s: &AppImeState, _: &mut Cx<AppImeState>) -> El {
    col().size(300.0, 240.0).children([
        text_input(&s.field, TextStyle::new(14.0, 400.0))
            .key("field")
            .size(200.0, 30.0)
            .on_edit(|s: &mut AppImeState| &mut s.field)
            .on_input_change(|s: &mut AppImeState, tx| {
                s.field_changes += 1;
                tx.live_only();
            })
            .on_input_selection(|s: &mut AppImeState, tx| {
                s.field_selections += 1;
                tx.live_only();
            }),
        text(format!("count={}", s.view_count)).key("count"),
        el().key("spring_box")
            .mt(if s.shifted { 60.0 } else { 0.0 })
            .size(40.0, 20.0)
            .motion(Spring::new(0.4, 0.0)),
        el().key("page").size(300.0, 100.0).children(s.caret.then(|| {
            el().key("caret")
                .absolute(40.0, 20.0)
                .size(2.0, 18.0)
                .ime_cursor()
                .live_offset(&s.caret_pos)
        })),
    ])
}

fn app_ime_handler(s: &mut AppImeState, ev: &Ime, tx: &mut Tx) -> bool {
    s.log.push(format!("{ev:?}"));
    if matches!(ev, Ime::Preedit(text, ..) if text.is_empty())
        && let Some((take, live, wake, instant, shift_box)) = s.clear_override
    {
        if shift_box {
            s.shifted = true;
        }
        if wake {
            tx.wake_after(Duration::from_millis(50));
        }
        if instant {
            tx.instant();
        }
        if live {
            tx.live_only();
        }
        return take;
    }
    if matches!(ev, Ime::Disabled)
        && let Some((take, live, animated)) = s.disabled_override
    {
        if animated {
            tx.animated();
        }
        if live {
            tx.live_only();
        }
        return take;
    }
    if s.nudge_caret {
        let [x, y] = s.caret_pos.get();
        s.caret_pos.set([x + 10.0, y]);
    }
    if s.bump_view {
        s.view_count += 1;
    }
    if s.arm_wake {
        tx.wake_after(Duration::from_millis(50));
    }
    if s.ask_animated {
        tx.animated();
    }
    if s.live_only {
        tx.live_only();
    }
    s.take
}

fn app_ime_rt(state: AppImeState) -> Runtime<AppImeState> {
    let mut rt = Runtime::new(state, app_ime_view, (300.0, 240.0), Env::new(true, 1.0));
    rt.hooks.on_ime = Some(app_ime_handler);
    rt.frame(0.0);
    rt
}

fn caret_x(rt: &Runtime<AppImeState>) -> f32 {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("caret"))
        .expect("caret element")
        .rect[0]
}

#[test]
fn app_on_ime_live_only_skips_commits_across_lifecycle_and_updates_live_values() {
    let mut rt = app_ime_rt(AppImeState {
        live_only: true,
        arm_wake: false,
        nudge_caret: true,
        ..AppImeState::default()
    });
    rt.check_live_only(false);
    let commits0 = rt.stats.commits;
    let skips0 = rt.live_only_events();
    let x0 = caret_x(&rt);

    // 1. Enabled
    rt.ime(Ime::Enabled);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits0, "Ime::Enabled must skip commit");
    assert_eq!(rt.live_only_events(), skips0 + 1);
    assert!((caret_x(&rt) - (x0 + 10.0)).abs() < 1e-3);
    assert_eq!(rt.wake_deadline(), None);

    // 2. Preedit (arms a timer wake while staying live-only)
    rt.state.arm_wake = true;
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits0, "Ime::Preedit must skip commit");
    assert_eq!(rt.live_only_events(), skips0 + 2);
    assert!((caret_x(&rt) - (x0 + 20.0)).abs() < 1e-3);
    assert!(rt.wake_deadline().is_some(), "wake_after still arms timer on live_only");

    // 3. Select (reconversion)
    rt.ime(Ime::Select(0..3));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits0, "Ime::Select must skip commit");
    assert_eq!(rt.live_only_events(), skips0 + 3);
    assert!((caret_x(&rt) - (x0 + 30.0)).abs() < 1e-3);

    // 4. Commit
    rt.ime(Ime::Commit("家".into()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits0, "Ime::Commit must skip commit");
    assert_eq!(rt.live_only_events(), skips0 + 4);
    assert!((caret_x(&rt) - (x0 + 40.0)).abs() < 1e-3);

    // 5. Open a new preedit and end it via `finish_composition` (`Action::FinishIme`).
    rt.ime(Ime::Preedit("ね".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits0);
    assert_eq!(rt.live_only_events(), skips0 + 5);

    rt.core_mut().edit.ime_reset = false;
    rt.finish_composition();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits0, "finish_composition must skip commit");
    assert_eq!(rt.live_only_events(), skips0 + 6);
    assert!(rt.core().edit.ime_reset, "finish_composition still sets ime_reset for the host");
    assert!((caret_x(&rt) - (x0 + 60.0)).abs() < 1e-3);

    // 6. Disabled (idle)
    rt.ime(Ime::Disabled);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits0, "Ime::Disabled must skip commit");
    assert_eq!(rt.live_only_events(), skips0 + 7);
    assert!((caret_x(&rt) - (x0 + 70.0)).abs() < 1e-3);
    assert!(rt.wake_deadline().is_some(), "wake_after remains armed across live_only IME");
}

#[test]
fn app_on_ime_declined_or_non_live_only_still_commits_properly() {
    // 1. Declined handler (returns false even after calling `tx.live_only()`) neither commits
    //    nor counts as a live-only skip.
    let mut rt = app_ime_rt(AppImeState {
        take: false,
        live_only: true,
        nudge_caret: false,
        ..AppImeState::default()
    });
    rt.check_live_only(false);
    let commits0 = rt.stats.commits;
    let skips0 = rt.live_only_events();
    rt.ime(Ime::Enabled);
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.ime(Ime::Commit("家".into()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits0, "declined on_ime must not commit");
    assert_eq!(rt.live_only_events(), skips0, "declined on_ime must not record live_only skip");

    // 2. Non-live-only handler commits normally on `Ime::*` and `finish_composition`.
    let mut rt = app_ime_rt(AppImeState {
        take: true,
        live_only: false,
        bump_view: true,
        nudge_caret: false,
        ..AppImeState::default()
    });
    rt.check_live_only(false);
    let commits0 = rt.stats.commits;
    let skips0 = rt.live_only_events();

    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits0 + 1, "non-live-only Preedit commits");
    assert_eq!(rt.live_only_events(), skips0);
    assert_eq!(rt.state.view_count, 1);

    rt.finish_composition();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits0 + 2, "non-live-only FinishIme commits");
    assert_eq!(rt.live_only_events(), skips0);
    assert_eq!(rt.state.view_count, 2);
}

#[cfg(debug_assertions)]
#[test]
fn debug_live_only_check_names_on_ime_on_stale_view_and_stays_quiet_when_clean() {
    // 1. Stale view on `Action::Ime`: debug check fires and names `on_ime`.
    let mut rt = app_ime_rt(AppImeState {
        live_only: true,
        bump_view: true,
        ..AppImeState::default()
    });
    rt.frame(0.5);
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.live_only_warnings().len(), 1, "{:?}", rt.live_only_warnings());
    assert!(
        rt.live_only_warnings()[0].starts_with("rune: on_ime called Tx::live_only"),
        "{}",
        rt.live_only_warnings()[0]
    );

    // 2. Stale view on `Action::FinishIme`: debug check fires and names `on_ime`.
    let mut rt = app_ime_rt(AppImeState {
        live_only: false,
        bump_view: false,
        ..AppImeState::default()
    });
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    rt.frame(0.5);
    rt.state.live_only = true;
    rt.state.bump_view = true;
    rt.finish_composition();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.live_only_warnings().len(), 1, "{:?}", rt.live_only_warnings());
    assert!(
        rt.live_only_warnings()[0].starts_with("rune: on_ime called Tx::live_only"),
        "{}",
        rt.live_only_warnings()[0]
    );

    // 3. Clean `live_only` (only mutating `Live` values): debug check runs and emits no warning.
    let mut rt = app_ime_rt(AppImeState {
        live_only: true,
        bump_view: false,
        nudge_caret: true,
        ..AppImeState::default()
    });
    rt.frame(0.5);
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    rt.frame(0.5);
    rt.finish_composition();
    rt.frame(1.0 / 60.0);
    assert!(rt.frame.live_checks() >= 2, "both IME and FinishIme were checked");
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn focused_text_input_ime_and_finish_ime_always_commit_even_if_change_calls_live_only() {
    let mut rt = app_ime_rt(AppImeState::default());
    rt.check_live_only(false);
    rt.update(|s, _| s.field.focused = true);
    rt.frame(0.0);

    let commits0 = rt.stats.commits;
    let skips0 = rt.live_only_events();

    // 1. Preedit into focused text_input must commit.
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits0 + 1, "focused field Preedit must commit");
    assert_eq!(rt.live_only_events(), skips0);
    assert_eq!(rt.state.field.preedit().map(|(s, _)| s), Some("か"));

    // 2. Commit into focused text_input must commit even though `on_input_change` and
    //    `on_input_selection` call `live_only`.
    rt.ime(Ime::Commit("家".into()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits0 + 2, "focused field Commit must commit");
    assert_eq!(rt.live_only_events(), skips0);
    assert_eq!(rt.state.field.text, "家");
    assert!(rt.state.field_changes >= 1, "on_input_change ran");
    assert!(rt.state.field_selections >= 1, "on_input_selection ran");

    // 2b. Reconversion `Ime::Select` into focused text_input fires `on_input_selection` alone
    //     (which calls `tx.live_only()`) and must still commit.
    let sel_before = rt.state.field_selections;
    let commits_before_sel = rt.stats.commits;
    rt.ime(Ime::Select(0..3));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits_before_sel + 1, "focused field Select must commit");
    assert_eq!(rt.live_only_events(), skips0);
    assert_eq!(rt.state.field.range(), (0, 3));
    assert!(rt.state.field_selections > sel_before, "on_input_selection ran on Select");

    // Clear selection back to caret at end before testing finish_composition.
    rt.update(|s, _| s.field.set_caret(3));
    rt.frame(0.0);

    // 3. `finish_composition` on focused text_input must commit too.
    rt.ime(Ime::Preedit("ね".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    let commits_before_finish = rt.stats.commits;
    rt.core_mut().edit.ime_reset = false;
    rt.finish_composition();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits_before_finish + 1, "focused field FinishIme must commit");
    assert_eq!(rt.live_only_events(), skips0);
    assert_eq!(rt.state.field.text, "家ね");
    assert!(rt.core().edit.ime_reset);
}

#[test]
fn mid_composition_disabled_folds_clear_preedit_and_disabled_live_only() {
    let cases = [
        // (clear_live, disabled_live, expect_commit, expect_skip)
        (true, true, 0u64, 1u64),
        (true, false, 1u64, 0u64),
        (false, true, 1u64, 0u64),
        (false, false, 1u64, 0u64),
    ];
    for (clear_live, disabled_live, want_commits, want_skips) in cases {
        let mut rt = app_ime_rt(AppImeState {
            live_only: true,
            nudge_caret: false,
            clear_override: Some((true, clear_live, true, true, false)),
            disabled_override: Some((true, disabled_live, false)),
            ..AppImeState::default()
        });
        rt.check_live_only(false);
        rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
        rt.frame(1.0 / 60.0);
        rt.state.log.clear();

        let commits0 = rt.stats.commits;
        let skips0 = rt.live_only_events();
        rt.ime(Ime::Disabled);
        rt.frame(1.0 / 60.0);

        assert_eq!(
            rt.state.log,
            [r#"Preedit("", None, [])"#, "Disabled"],
            "case ({clear_live}, {disabled_live}) must deliver ClearPreedit then Disabled"
        );
        assert_eq!(
            rt.stats.commits - commits0,
            want_commits,
            "case ({clear_live}, {disabled_live}) commit count"
        );
        assert_eq!(
            rt.live_only_events() - skips0,
            want_skips,
            "case ({clear_live}, {disabled_live}) live_only skip count"
        );
        assert!(
            rt.wake_deadline().is_some(),
            "case ({clear_live}, {disabled_live}) keeps clear_tx wake_after"
        );
    }

    // Declined Disabled: ClearPreedit takes with live_only, Disabled returns false -> skips commit.
    let mut rt = app_ime_rt(AppImeState {
        live_only: true,
        nudge_caret: false,
        clear_override: Some((true, true, false, false, false)),
        disabled_override: Some((false, false, false)),
        ..AppImeState::default()
    });
    rt.check_live_only(false);
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    let commits0 = rt.stats.commits;
    let skips0 = rt.live_only_events();
    rt.ime(Ime::Disabled);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        (rt.stats.commits - commits0, rt.live_only_events() - skips0),
        (0, 1),
        "declined Disabled after live_only ClearPreedit must still skip commit"
    );

    // Mixed motion: non-live ClearPreedit requests `tx.instant()` while live_only Disabled
    // requests `tx.animated()`. Isolating both onto separate transactions preserves ClearPreedit's
    // `Commit::Instant` snap instead of letting the live_only callback overwrite it.
    let mut rt = app_ime_rt(AppImeState {
        live_only: true,
        nudge_caret: false,
        clear_override: Some((true, false, false, true, true)),
        disabled_override: Some((true, true, true)),
        ..AppImeState::default()
    });
    rt.check_live_only(false);
    let spring_y = |rt: &Runtime<AppImeState>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("spring_box"))
            .expect("spring_box")
            .rect[1]
    };
    let y0 = spring_y(&rt);
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    let commits0 = rt.stats.commits;
    rt.ime(Ime::Disabled);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits0 + 1, "non-live ClearPreedit must commit");
    assert!(
        (spring_y(&rt) - (y0 + 60.0)).abs() < 1e-3,
        "ClearPreedit tx.instant() snap must survive live_only Disabled tx.animated(): got {}, want {}",
        spring_y(&rt),
        y0 + 60.0
    );

    // Live-only action strip clears `asked_motion` so a live_only `App::on_ime` calling
    // `tx.animated()` cannot leak motion intent onto an unrelated commit in the same frame.
    let mut rt = app_ime_rt(AppImeState {
        live_only: true,
        ask_animated: true,
        nudge_caret: false,
        ..AppImeState::default()
    });
    rt.check_live_only(false);
    let mut frame_tx = Tx::default();
    let res = {
        let (core, mut app) = rt.split_mut();
        core.run_action(&mut app, Action::Ime(Ime::Enabled), None, None, &mut frame_tx)
    };
    assert!(!res.ran, "live_only Action::Ime skips view commit");
    assert!(!frame_tx.asked_motion, "live_only strip must clear asked_motion");
    assert_eq!(frame_tx.commit, Commit::Animate);
}

#[test]
fn ios_keyboard_target_app_and_touch_press_into_field_preserve_live_only_isolation() {
    // 1. iOS `KeyboardTarget::App` actions (`Ime`, `FinishComposition`, `KeyboardClosed`) respect
    //    `Tx::live_only`.
    let mut rt = app_ime_rt(AppImeState {
        live_only: true,
        nudge_caret: true,
        ..AppImeState::default()
    });
    rt.check_live_only(false);
    let target = rt.core().keyboard_target().expect("app keyboard target");
    assert!(matches!(target, KeyboardTarget::App { .. }), "{target:?}");
    let commits0 = rt.stats.commits;
    let skips0 = rt.live_only_events();

    rt.core_mut().queue_keyboard_edit(
        target.clone(),
        KeyboardEdit::Ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new())),
    );
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.stats.commits - commits0, rt.live_only_events() - skips0), (0, 1));

    rt.core_mut().queue_keyboard_edit(target.clone(), KeyboardEdit::FinishComposition);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.stats.commits - commits0, rt.live_only_events() - skips0), (0, 2));

    rt.core_mut().queue_keyboard_edit(
        target.clone(),
        KeyboardEdit::Ime(Ime::Preedit("ね".into(), Some((0, 3)), Vec::new())),
    );
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.stats.commits - commits0, rt.live_only_events() - skips0), (0, 3));

    rt.state.log.clear();
    rt.core_mut().queue_keyboard_closed(target);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [r#"Commit("ね")"#, "Disabled"]);
    assert_eq!((rt.stats.commits - commits0, rt.live_only_events() - skips0), (0, 4));

    // 2. Touch press into a `text_input` mid-app-composition finishes `App::on_ime` via
    //    `finish_ime_before_edit`: even though `App::on_ime` calls `tx.live_only()` and
    //    `tx.wake_after`, `live_only` does not leak onto the field tap, so focusing the field
    //    still commits while preserving `wake_after`.
    rt.state.arm_wake = false;
    rt.state.log.clear();
    rt.ime(Ime::Preedit("そ".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.wake_deadline(), None);
    rt.state.arm_wake = true;
    let commits_before_tap = rt.stats.commits;
    let skips_before_tap = rt.live_only_events();
    let (fx, fy) = rt.find("field").expect("field rect");
    rt.touch(1, TouchPhase::Started, fx, fy, 0.20);
    rt.frame(1.0 / 60.0);
    rt.touch(1, TouchPhase::Ended, fx, fy, 0.24);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.log.iter().any(|entry| entry == r#"Commit("そ")"#),
        "touch press into field must commit open app composition: {:?}",
        rt.state.log
    );
    assert!(rt.state.field.focused, "touch press must focus the tapped text_input");
    assert!(
        rt.stats.commits > commits_before_tap,
        "App::on_ime live_only must not suppress the surrounding field tap commit"
    );
    assert_eq!(
        rt.live_only_events(),
        skips_before_tap,
        "field tap must not be counted as a live_only skip"
    );
    assert!(rt.wake_deadline().is_some(), "wake_after from finish_ime_before_edit merges into tx");

    // 3. Once the `text_input` is focused, iOS `KeyboardTarget::Field` edits always commit even
    //    when `on_input_change` calls `tx.live_only()`.
    let field_target = rt.core().keyboard_target().expect("field keyboard target");
    assert!(matches!(field_target, KeyboardTarget::Field { .. }), "{field_target:?}");
    let field_commits = rt.stats.commits;
    let field_skips = rt.live_only_events();
    rt.core_mut().queue_keyboard_edit(
        field_target.clone(),
        KeyboardEdit::Ime(Ime::Preedit("あ".into(), Some((0, 3)), Vec::new())),
    );
    rt.frame(1.0 / 60.0);
    rt.core_mut().queue_keyboard_edit(field_target, KeyboardEdit::FinishComposition);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.text, "あ");
    assert!(rt.stats.commits >= field_commits + 2, "field KeyboardEdit must always commit");
    assert_eq!(rt.live_only_events(), field_skips);

    // 4. Text-drag drop into a focused field mid-app-composition exercises `finish_ime_before_edit`:
    //    commits the open app composition without letting `App::on_ime`'s `live_only` suppress the
    //    drop commit, while still preserving `wake_after` from `App::on_ime`.
    let mut drag_rt = app_ime_rt(AppImeState {
        field: TextEdit::new("hello world"),
        live_only: true,
        arm_wake: false,
        nudge_caret: false,
        ..AppImeState::default()
    });
    drag_rt.check_live_only(false);
    drag_rt.ime(Ime::Preedit("ま".into(), Some((0, 3)), Vec::new()));
    drag_rt.frame(1.0 / 60.0);
    assert_eq!(drag_rt.wake_deadline(), None);
    drag_rt.update(|s, _| {
        s.field.focused = true;
        s.field.anchor = 0;
        s.field.focus = 5;
    });
    drag_rt.frame(0.0);
    let field_path = drag_rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("field"))
        .expect("field node")
        .path
        .to_string();
    drag_rt.state.log.clear();
    drag_rt.state.arm_wake = true;
    let commits_before_drag = drag_rt.stats.commits;
    let skips_before_drag = drag_rt.live_only_events();
    drag_rt.frame.queue.push(Action::TextDrag(Box::new(
        crate::runtime::selection::drag::TextDragDrop {
            source_path: field_path.clone(),
            target_path: field_path,
            source_range: (0, 5),
            drop_offset: 11,
            copy: false,
            source_read_only: false,
            plain_text: None,
        },
    )));
    drag_rt.frame(1.0 / 60.0);
    assert!(
        drag_rt.state.log.iter().any(|entry| entry == r#"Commit("ま")"#),
        "text drag drop must commit open app composition: {:?}",
        drag_rt.state.log
    );
    assert_eq!(drag_rt.state.field.text, " worldhello");
    assert_eq!(drag_rt.stats.commits, commits_before_drag + 1, "text drag drop must commit");
    assert_eq!(drag_rt.live_only_events(), skips_before_drag);
    assert!(drag_rt.wake_deadline().is_some(), "wake_after from finish_ime_before_edit merges");
}

#[test]
fn ios_keyboard_closed_on_idle_app_target_delivers_disabled_and_commits_state() {
    let mut rt = app_ime_rt(AppImeState {
        live_only: false,
        bump_view: true,
        nudge_caret: false,
        ..AppImeState::default()
    });
    rt.check_live_only(false);
    let target = rt.core().keyboard_target().expect("app keyboard target");
    assert!(matches!(target, KeyboardTarget::App { .. }), "{target:?}");
    assert!(!rt.core().edit.app_ime_composing());
    let commits0 = rt.stats.commits;
    let skips0 = rt.live_only_events();

    rt.core_mut().queue_keyboard_closed(target.clone());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, ["Disabled"]);
    assert_eq!(rt.state.view_count, 1);
    assert_eq!(rt.stats.commits, commits0 + 1, "idle App KeyboardClosed must commit state");
    assert_eq!(rt.live_only_events(), skips0);

    // Mixed `live_only` across mid-composition `Commit` (live_only + animated) and `Disabled`
    // (non-live) folds to a commit and strips `Commit`'s motion before merging.
    rt.state.live_only = true;
    rt.state.ask_animated = true;
    rt.state.bump_view = false;
    rt.state.disabled_override = Some((true, false, false));
    rt.core_mut().queue_keyboard_edit(
        target.clone(),
        KeyboardEdit::Ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new())),
    );
    rt.frame(1.0 / 60.0);
    rt.state.log.clear();
    let mut frame_tx = Tx::default();
    let res = {
        let (core, mut app) = rt.split_mut();
        core.run_action(&mut app, Action::KeyboardClosed(target), None, None, &mut frame_tx)
    };
    assert!(res.ran, "non-live Disabled after live_only Commit commits");
    assert!(!frame_tx.asked_motion, "live_only Commit motion must be stripped before merge");
    assert_eq!(rt.state.log, [r#"Commit("か")"#, "Disabled"]);
    assert!(!rt.core().edit.app_ime_composing());
}

#[test]
fn app_ime_folds_retained_only_across_clear_preedit_and_keyboard_closed() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct State {
        region: crate::RetainedRegion,
        root_views: Rc<Cell<usize>>,
        log: Vec<&'static str>,
        count: u32,
        clear_retained: bool,
        commit_retained: bool,
        disabled_retained: bool,
        disabled_take: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.set(s.root_views.get() + 1);
        col()
            .size(200.0, 100.0)
            .child(el().key("caret").absolute(10.0, 10.0).size(2.0, 18.0).ime_cursor())
            .child(
                s.region
                    .view("r", |s: &State, _| {
                        text(format!("c={}", s.count)).size(100.0, 20.0)
                    })
                    .size(100.0, 20.0),
            )
    }
    fn on_ime(s: &mut State, ev: &Ime, tx: &mut Tx) -> bool {
        s.count += 1;
        match ev {
            Ime::Preedit(t, ..) if t.is_empty() => {
                s.log.push("clear");
                if s.clear_retained {
                    tx.retained_only(s.region.token());
                }
                true
            }
            Ime::Preedit(..) => {
                s.log.push("preedit");
                tx.retained_only(s.region.token());
                true
            }
            Ime::Commit(_) => {
                s.log.push("commit");
                if s.commit_retained {
                    tx.retained_only(s.region.token());
                }
                true
            }
            Ime::Disabled => {
                s.log.push("disabled");
                if s.disabled_retained {
                    tx.retained_only(s.region.token());
                }
                s.disabled_take
            }
            _ => true,
        }
    }

    let root_views = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State {
            region: crate::RetainedRegion::new(),
            root_views: Rc::clone(&root_views),
            log: Vec::new(),
            count: 0,
            clear_retained: false,
            commit_retained: false,
            disabled_retained: false,
            disabled_take: true,
        },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.hooks.on_ime = Some(on_ime);
    rt.frame(0.0);

    // 1. Single retained-only Preedit splices without rebuilding root view.
    let views0 = root_views.get();
    let splices0 = rt.retained_stats().splices;
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.get(), views0, "retained_only Preedit must skip root view()");
    assert_eq!(rt.retained_stats().splices, splices0 + 1);
    rt.ime(Ime::Disabled);
    rt.frame(1.0 / 60.0);

    let cases = [
        (true, true, true, true),
        (true, false, true, false),
        (false, true, true, false),
        (true, false, false, true),
        (false, true, false, false),
    ];

    // 2. Mid-composition `Ime::Disabled` (`ClearPreedit` + `Disabled`).
    for (clear_ret, dis_ret, dis_take, want_ret) in cases {
        rt.state.clear_retained = clear_ret;
        rt.state.disabled_retained = dis_ret;
        rt.state.disabled_take = dis_take;
        rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
        rt.frame(1.0 / 60.0);
        rt.state.log.clear();
        let mut frame_tx = Tx::default();
        let res = {
            let (core, mut app) = rt.split_mut();
            core.run_action(&mut app, Action::Ime(Ime::Disabled), None, None, &mut frame_tx)
        };
        assert_eq!(rt.state.log, ["clear", "disabled"]);
        assert_eq!(
            res.retained_only, want_ret,
            "Ime::Disabled ({clear_ret}, {dis_ret}, {dis_take})"
        );
        assert_eq!(res.ran, !want_ret);
    }

    // 3. Mid-composition `Action::KeyboardClosed` (`Commit` + `Disabled`).
    for (commit_ret, dis_ret, dis_take, want_ret) in cases {
        rt.state.commit_retained = commit_ret;
        rt.state.disabled_retained = dis_ret;
        rt.state.disabled_take = dis_take;
        rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
        rt.frame(1.0 / 60.0);
        let target = rt.core().keyboard_target().expect("app keyboard target");
        rt.state.log.clear();
        let mut frame_tx = Tx::default();
        let res = {
            let (core, mut app) = rt.split_mut();
            core.run_action(&mut app, Action::KeyboardClosed(target), None, None, &mut frame_tx)
        };
        assert_eq!(rt.state.log, ["commit", "disabled"]);
        assert_eq!(
            res.retained_only, want_ret,
            "KeyboardClosed ({commit_ret}, {dis_ret}, {dis_take})"
        );
        assert_eq!(res.ran, !want_ret);
    }
}
#[test]
fn touch_tap_on_button_finishes_field_composition_before_on_press() {
    struct TapState {
        field: TextEdit,
        seen: Vec<String>,
    }

    fn view(s: &TapState, _: &mut Cx<TapState>) -> El {
        col()
            .size(320.0, 200.0)
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(240.0, 36.0)
                    .on_edit(|st: &mut TapState| &mut st.field),
            )
            .child(
                el().key("keep")
                    .size(80.0, 36.0)
                    .preserve_focus_on_press(true)
                    .on_press(|st: &mut TapState| st.seen.push(st.field.text.clone())),
            )
            .child(
                el().key("send")
                    .size(80.0, 36.0)
                    .on_press(|st: &mut TapState| st.seen.push(st.field.text.clone())),
            )
    }

    let mut field = TextEdit::new("");
    field.focused = true;
    let mut rt = Runtime::new(
        TapState { field, seen: Vec::new() },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    rt.ime(Ime::Preedit("hello".into(), Some((5, 5)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.text, "");

    // Touch-down alone keeps composition open; lifting as a tap commits before on_press runs.
    let (kx, ky) = rt.find("keep").expect("keep button");
    rt.touch(1, TouchPhase::Started, kx, ky, 0.10);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.field.is_composing());
    rt.touch(1, TouchPhase::Ended, kx, ky, 0.13);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen, ["hello"]);
    assert_eq!(rt.state.field.text, "hello");
    assert!(!rt.state.field.is_composing());
    assert!(rt.state.field.focused);
    assert!(rt.core().edit.ime_reset);

    // A regular button tap also commits the composing word before reading the field.
    rt.ime(Ime::Preedit(" world".into(), Some((6, 6)), Vec::new()));
    rt.frame(1.0 / 60.0);
    let (sx, sy) = rt.find("send").expect("send button");
    rt.touch(2, TouchPhase::Started, sx, sy, 0.20);
    rt.touch(2, TouchPhase::Ended, sx, sy, 0.23);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen, ["hello", "hello world"]);
    assert_eq!(rt.state.field.text, "hello world");
    assert!(!rt.state.field.is_composing());
}

#[test]
fn touch_tap_on_app_ime_surface_sets_field_tap_except_links_siblings_and_field_owner() {
    #[derive(Default)]
    struct S {
        field: TextEdit,
        disabled: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(320.0, 320.0)
            .child(
                col()
                    .key("editor")
                    .ime_cursor()
                    .focusable(true)
                    .disabled(s.disabled)
                    .size(300.0, 160.0)
                    .child(el().key("inner").size(120.0, 32.0).on_press(|_: &mut S, _: &mut Tx| {}))
                    .child(
                        text("Read docs")
                            .key("link")
                            .link(crate::Link::new(0..9, "https://example.com")),
                    ),
            )
            .child(el().key("sibling").size(120.0, 32.0).on_press(|_: &mut S, _: &mut Tx| {}))
            .child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("no_kb_field")
                    .input_mode(crate::InputMode::None)
                    .on_edit(|st: &mut S| &mut st.field)
                    .size(200.0, 32.0),
            )
    }
    let mut rt = Runtime::new(S::default(), view, (320.0, 320.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);
    let tap = |rt: &mut Runtime<S>, id: u64, x: f32, y: f32, t: f64| {
        rt.touch(id, TouchPhase::Started, x, y, t);
        rt.touch(id, TouchPhase::Ended, x, y, t + 0.02);
    };

    // Direct tap on the `ime_cursor` node itself (below its children).
    tap(&mut rt, 1, 200.0, 120.0, 0.0);
    assert!(rt.core_mut().take_field_tap(), "direct tap on ime_cursor sets field_tap");

    // Tap on a descendant inside the `ime_cursor` container.
    let (ix, iy) = rt.find("inner").expect("inner");
    tap(&mut rt, 2, ix, iy, 0.1);
    assert!(rt.core_mut().take_field_tap(), "tap on child of ime_cursor sets field_tap");

    // Tap on a link inside the `ime_cursor` container does not reopen the keyboard.
    let (_, ly) = rt.find("link").expect("link");
    tap(&mut rt, 3, 12.0, ly, 0.2);
    assert!(!rt.core_mut().take_field_tap(), "tap on link must not set field_tap");

    // Tap on a sibling outside the `ime_cursor` container does not set field_tap.
    let (sx, sy) = rt.find("sibling").expect("sibling");
    tap(&mut rt, 4, sx, sy, 0.3);
    assert!(!rt.core_mut().take_field_tap(), "tap on sibling must not set field_tap");

    // Disabled `ime_cursor` surface does not set field_tap.
    rt.update(|s, _| s.disabled = true);
    rt.frame(1.0 / 60.0);
    tap(&mut rt, 5, 200.0, 120.0, 0.4);
    assert!(!rt.core_mut().take_field_tap(), "tap on disabled ime_cursor must not set field_tap");
    rt.update(|s, _| s.disabled = false);
    rt.frame(1.0 / 60.0);

    // While a focused editable field (even InputMode::None) owns the keyboard, app IME is inactive.
    let (fx, fy) = rt.find("no_kb_field").expect("no_kb_field");
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core_mut().take_field_tap());
    tap(&mut rt, 6, 200.0, 120.0, 0.5);
    assert!(!rt.core_mut().take_field_tap(), "focused InputMode::None field suppresses app IME tap");
}
