use rune::accesskit::{Action, ActionData};
use rune::{
    Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, col, el, row, text_input,
};

use super::{Int64Codec, NumberField, NumberFieldLens, NumberFieldState, ScrubPhase};

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .rect
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = rect_of(rt, key);
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DismissAt {
    Never,
    Change,
    ChangeText,
    Commit,
    ScrubBegan,
}

#[test]
fn headless_number_field_on_edit_opt_f64_some_and_same_turn_none_dismissal() {
    struct App {
        dialog: Option<NumberFieldState>,
        fallback: NumberFieldState,
        other: TextEdit,
        controlled: Option<f64>,
        close_on_scrub_began: bool,
        close_on_change: bool,
        declines: usize,
        changes: Vec<Option<f64>>,
        commits: Vec<Option<f64>>,
        scrubs: Vec<(f64, ScrubPhase)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let snap = s.dialog.as_ref().unwrap_or(&s.fallback);
        let mut nf = NumberField::new(snap)
            .label("Amount")
            .range(0.0..=100.0)
            .step(1.0)
            .integer()
            .scrub(true)
            .scrub_rate(4.0)
            .container(row().key("nf-root").size(220.0, 28.0))
            .scrub_target(el().key("handle").size(24.0, 28.0))
            .input(
                text_input(snap.edit(), TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("input")
                    .size(140.0, 28.0),
            )
            .decrement_button(el().key("dec").size(24.0, 28.0))
            .increment_button(el().key("inc").size(24.0, 28.0))
            .on_edit_opt(|a: &mut App| {
                if a.dialog.is_none() {
                    a.declines += 1;
                }
                a.dialog.as_mut()
            })
            .on_change(|a: &mut App, v| {
                a.changes.push(v);
                if a.close_on_change {
                    a.dialog = None;
                }
            })
            .on_commit(|a: &mut App, v| a.commits.push(v))
            .on_scrub(|a: &mut App, v, phase, _| {
                a.scrubs.push((v, phase));
                if a.close_on_scrub_began && phase == ScrubPhase::Began {
                    a.dialog = None;
                }
            });
        if let Some(cv) = s.controlled {
            nf = nf.controlled_value(Some(cv));
        }
        col().size(260.0, 80.0).child(nf.build()).child(
            text_input(&s.other, TextStyle::new(14.0, 400.0))
                .single_line()
                .key("other")
                .size(140.0, 28.0)
                .on_edit(|a: &mut App| &mut a.other),
        )
    }

    let mut rt = Runtime::new(
        App {
            dialog: Some(NumberFieldState::new(Some(5.0))),
            fallback: NumberFieldState::new(Some(99.0)),
            other: TextEdit::new("keep"),
            controlled: Some(10.0),
            close_on_scrub_began: false,
            close_on_change: false,
            declines: 0,
            changes: vec![],
            commits: vec![],
            scrubs: vec![],
        },
        view,
        (260.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Controlled sync + stepper press when `Some`.
    click_key(&mut rt, "inc");
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(11.0));
    assert_eq!(rt.state.changes, vec![Some(11.0)]);
    assert_eq!(rt.state.commits, vec![Some(11.0)]);

    // Uncontrolled typing, submit, keyboard step, scrub, and a11y when `Some`.
    rt.update(|s, _| {
        s.controlled = None;
        s.changes.clear();
        s.commits.clear();
        s.dialog.as_mut().unwrap().edit_mut().replace_text("");
    });
    rt.frame(1.0 / 60.0);
    click_key(&mut rt, "input");
    for ch in "25".chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    rt.frame(1.0 / 60.0);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(25.0));
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(26.0));

    let h = rect_of(&rt, "handle");
    let hy = h[1] + h[3] * 0.5;
    rt.pointer_move(h[0] + 10.0, hy);
    rt.pointer_down(h[0] + 10.0, hy);
    rt.pointer_move(h[0] + 22.0, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(h[0] + 22.0, hy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(29.0));
    assert_eq!(
        rt.state.scrubs,
        vec![(26.0, ScrubPhase::Began), (29.0, ScrubPhase::Changed), (29.0, ScrubPhase::Ended)]
    );

    assert!(rt.accessibility_action("input", Action::SetValue, Some(ActionData::NumericValue(40.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(40.0));
    assert!(rt.accessibility_action("input", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(41.0));

    // Mid-turn dismissal inside `on_scrub` on `Began` drops trailing `Changed` without panicking.
    rt.update(|s, _| {
        s.scrubs.clear();
        s.declines = 0;
        s.close_on_scrub_began = true;
    });
    rt.frame(1.0 / 60.0);
    rt.pointer_move(h[0] + 10.0, hy);
    rt.pointer_down(h[0] + 10.0, hy);
    rt.pointer_move(h[0] + 22.0, hy);
    rt.pointer_up(h[0] + 22.0, hy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.dialog.is_none());
    assert_eq!(rt.state.scrubs, vec![(41.0, ScrubPhase::Began)]);
    assert!(rt.state.declines > 0);
    assert_eq!(rt.state.fallback.value(), Some(99.0));

    // Mid-turn dismissal inside `on_change` during typing followed by submit drops cleanly.
    rt.update(|s, _| {
        let mut nf = NumberFieldState::new(Some(1.0));
        nf.edit_mut().focused = true;
        nf.edit_mut().set_caret(1);
        s.dialog = Some(nf);
        s.close_on_scrub_began = false;
        s.close_on_change = true;
        s.changes.clear();
        s.commits.clear();
        s.declines = 0;
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Text("2".into()), mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.dialog.is_none());
    assert_eq!(rt.state.changes, vec![Some(12.0)]);
    assert!(rt.state.commits.is_empty());

    // Re-open focused with `controlled_value`, then drop `dialog = None` before firing every path
    // in the same turn (typing, step, submit, stepper press, scrub drag/move, a11y, blur).
    rt.update(|s, _| {
        let mut nf = NumberFieldState::new(Some(12.0));
        nf.edit_mut().focused = true;
        s.dialog = Some(nf);
        s.controlled = Some(12.0);
        s.close_on_change = false;
        s.changes.clear();
        s.commits.clear();
        s.scrubs.clear();
        s.declines = 0;
    });
    rt.frame(1.0 / 60.0);
    let root_r = rect_of(&rt, "nf-root");
    let inc = rect_of(&rt, "inc");
    let dec = rect_of(&rt, "dec");
    let other = rect_of(&rt, "other");

    rt.state.dialog = None;
    rt.key(KeyEvent { key: Key::Text("7".into()), mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Backspace, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.pointer_move(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_down(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_up(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_move(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_down(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_up(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_move(h[0] + 10.0, hy);
    rt.pointer_down(h[0] + 10.0, hy);
    rt.pointer_move(h[0] + 26.0, hy);
    rt.pointer_up(h[0] + 26.0, hy);
    rt.pointer_move(root_r[0] + 40.0, root_r[1] + 14.0);
    let _ = rt.accessibility_action("input", Action::SetValue, Some(ActionData::NumericValue(50.0)));
    let _ = rt.accessibility_action("input", Action::Increment, None);
    rt.pointer_move(other[0] + 10.0, other[1] + 14.0);
    rt.pointer_down(other[0] + 10.0, other[1] + 14.0);
    rt.pointer_up(other[0] + 10.0, other[1] + 14.0);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.dialog.is_none());
    assert!(rt.state.declines > 0, "stale events must have consulted the fallible lens");
    assert!(rt.state.changes.is_empty());
    assert!(rt.state.commits.is_empty());
    assert!(rt.state.scrubs.is_empty());
    assert_eq!(rt.state.fallback.value(), Some(99.0));
    assert!(!rt.state.fallback.is_focused());
    assert!(rt.state.other.focused);
}

#[test]
fn headless_number_field_on_edit_opt_codec_and_from_erased_opt() {
    struct App {
        dialog: Option<NumberFieldState>,
        fallback: NumberFieldState,
        other: TextEdit,
        controlled_text: Option<String>,
        close_on_scrub_began: bool,
        declines: usize,
        changes: Vec<Option<String>>,
        commits: Vec<Option<String>>,
        scrubs: Vec<(Option<String>, ScrubPhase)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let snap = s.dialog.as_ref().unwrap_or(&s.fallback);
        let lens = NumberFieldLens::from_erased_opt(|sa| {
            let a = sa.downcast::<App>();
            if a.dialog.is_none() {
                a.declines += 1;
            }
            a.dialog.as_mut()
        });
        let mut nf = NumberField::new(snap)
            .label("Count")
            .codec(Int64Codec::new().range(0..=100))
            .scrub(true)
            .scrub_rate(4.0)
            .container(row().key("nf-root").size(220.0, 28.0))
            .scrub_target(el().key("handle").size(24.0, 28.0))
            .input(
                text_input(snap.edit(), TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("input")
                    .size(140.0, 28.0),
            )
            .decrement_button(el().key("dec").size(24.0, 28.0))
            .increment_button(el().key("inc").size(24.0, 28.0))
            .on_edit_lens(lens)
            .on_change_text(|a: &mut App, t| a.changes.push(t.map(str::to_owned)))
            .on_commit_text(|a: &mut App, t| a.commits.push(t.map(str::to_owned)))
            .on_scrub_text(|a: &mut App, t, phase, _| {
                a.scrubs.push((t.map(str::to_owned), phase));
                if a.close_on_scrub_began && phase == ScrubPhase::Began {
                    a.dialog = None;
                }
            });
        if let Some(ct) = &s.controlled_text {
            nf = nf.controlled_text(Some(ct.as_str()));
        }
        col().size(260.0, 80.0).child(nf.build()).child(
            text_input(&s.other, TextStyle::new(14.0, 400.0))
                .single_line()
                .key("other")
                .size(140.0, 28.0)
                .on_edit(|a: &mut App| &mut a.other),
        )
    }

    let codec = Int64Codec::new().range(0..=100);
    let mut rt = Runtime::new(
        App {
            dialog: Some(NumberFieldState::with_codec(Some("10"), &codec)),
            fallback: NumberFieldState::with_codec(Some("77"), &codec),
            other: TextEdit::new("other"),
            controlled_text: Some("20".to_owned()),
            close_on_scrub_began: false,
            declines: 0,
            changes: vec![],
            commits: vec![],
            scrubs: vec![],
        },
        view,
        (260.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Controlled codec sync + stepper press when `Some`.
    click_key(&mut rt, "inc");
    assert_eq!(rt.state.dialog.as_ref().unwrap().committed_text(), Some("21"));

    // Mid-turn dismissal inside `on_scrub_text` drops trailing codec scrub effects cleanly.
    rt.update(|s, _| {
        s.controlled_text = None;
        s.scrubs.clear();
        s.declines = 0;
        s.close_on_scrub_began = true;
    });
    rt.frame(1.0 / 60.0);
    let h = rect_of(&rt, "handle");
    let hy = h[1] + h[3] * 0.5;
    rt.pointer_move(h[0] + 10.0, hy);
    rt.pointer_down(h[0] + 10.0, hy);
    rt.pointer_move(h[0] + 22.0, hy);
    rt.pointer_up(h[0] + 22.0, hy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.dialog.is_none());
    assert_eq!(rt.state.scrubs, vec![(Some("21".to_owned()), ScrubPhase::Began)]);
    assert!(rt.state.declines > 0);

    // Same-turn `None` dismissal across Escape, typing, step, submit, stepper, scrub, a11y, blur.
    rt.update(|s, _| {
        let mut nf = NumberFieldState::with_codec(Some("30"), &codec);
        nf.edit_mut().focused = true;
        s.dialog = Some(nf);
        s.controlled_text = Some("30".to_owned());
        s.close_on_scrub_began = false;
        s.changes.clear();
        s.commits.clear();
        s.scrubs.clear();
        s.declines = 0;
    });
    rt.frame(1.0 / 60.0);
    let root_r = rect_of(&rt, "nf-root");
    let inc = rect_of(&rt, "inc");
    let dec = rect_of(&rt, "dec");
    let other = rect_of(&rt, "other");

    rt.state.dialog = None;
    rt.key(KeyEvent { key: Key::Text("5".into()), mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.pointer_move(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_down(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_up(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_move(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_down(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_up(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_move(h[0] + 10.0, hy);
    rt.pointer_down(h[0] + 10.0, hy);
    rt.pointer_move(h[0] + 26.0, hy);
    rt.pointer_up(h[0] + 26.0, hy);
    rt.pointer_move(root_r[0] + 40.0, root_r[1] + 14.0);
    let _ = rt.accessibility_action("input", Action::SetValue, Some(ActionData::NumericValue(60.0)));
    let _ = rt.accessibility_action("input", Action::Decrement, None);
    rt.pointer_move(other[0] + 10.0, other[1] + 14.0);
    rt.pointer_down(other[0] + 10.0, other[1] + 14.0);
    rt.pointer_up(other[0] + 10.0, other[1] + 14.0);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.dialog.is_none());
    assert!(rt.state.declines > 0, "stale codec events must have consulted the fallible lens");
    assert!(rt.state.changes.is_empty());
    assert!(rt.state.commits.is_empty());
    assert!(rt.state.scrubs.is_empty());
    assert_eq!(rt.state.fallback.committed_text(), Some("77"));
    assert!(rt.state.other.focused);
}

#[test]
fn on_edit_opt_dismiss_in_callback_suppresses_paired_text_and_commit_f64_and_codec() {
    struct App {
        codec_mode: bool,
        dismiss: DismissAt,
        dialog: Option<NumberFieldState>,
        fallback: NumberFieldState,
        other: TextEdit,
        changes: Vec<Option<f64>>,
        change_texts: Vec<Option<String>>,
        commits: Vec<Option<f64>>,
        commit_texts: Vec<Option<String>>,
        scrubs: Vec<(f64, ScrubPhase)>,
        scrub_texts: Vec<(Option<String>, ScrubPhase)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let snap = s.dialog.as_ref().unwrap_or(&s.fallback);
        let mut nf = NumberField::new(snap)
            .label("Val")
            .range(0.0..=100.0)
            .step(1.0)
            .integer()
            .scrub(true)
            .scrub_rate(4.0)
            .container(row().key("nf-root").size(220.0, 28.0))
            .scrub_target(el().key("handle").size(24.0, 28.0))
            .input(
                text_input(snap.edit(), TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("input")
                    .size(140.0, 28.0),
            )
            .increment_button(el().key("inc").size(24.0, 28.0))
            .on_edit_opt(|a: &mut App| a.dialog.as_mut())
            .on_change(|a: &mut App, v| {
                a.changes.push(v);
                if a.dismiss == DismissAt::Change {
                    a.dialog = None;
                }
            })
            .on_change_text(|a: &mut App, t| {
                a.change_texts.push(t.map(str::to_owned));
                if a.dismiss == DismissAt::ChangeText {
                    a.dialog = None;
                }
            })
            .on_commit(|a: &mut App, v| {
                a.commits.push(v);
                if a.dismiss == DismissAt::Commit {
                    a.dialog = None;
                }
            })
            .on_commit_text(|a: &mut App, t| a.commit_texts.push(t.map(str::to_owned)))
            .on_scrub(|a: &mut App, v, phase, _| {
                a.scrubs.push((v, phase));
                if a.dismiss == DismissAt::ScrubBegan && phase == ScrubPhase::Began {
                    a.dialog = None;
                }
            })
            .on_scrub_text(|a: &mut App, t, phase, _| {
                a.scrub_texts.push((t.map(str::to_owned), phase));
            });
        if s.codec_mode {
            nf = nf.codec(Int64Codec::new().range(0..=100));
        }
        col().size(260.0, 80.0).child(nf.build()).child(
            text_input(&s.other, TextStyle::new(14.0, 400.0))
                .single_line()
                .key("other")
                .size(140.0, 28.0)
                .on_edit(|a: &mut App| &mut a.other),
        )
    }

    let codec = Int64Codec::new().range(0..=100);
    for codec_mode in [false, true] {
        let mut rt = Runtime::new(
            App {
                codec_mode,
                dismiss: DismissAt::Never,
                dialog: None,
                fallback: NumberFieldState::new(Some(0.0)),
                other: TextEdit::new("other"),
                changes: vec![],
                change_texts: vec![],
                commits: vec![],
                commit_texts: vec![],
                scrubs: vec![],
                scrub_texts: vec![],
            },
            view,
            (260.0, 80.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        let reset = |rt: &mut Runtime<App>, val: i64, dismiss: DismissAt, focused: bool| {
            rt.update(|s, _| {
                let mut nf = if s.codec_mode {
                    let text = val.to_string();
                    NumberFieldState::with_codec(Some(&text), &codec)
                } else {
                    NumberFieldState::new(Some(val as f64))
                };
                if focused {
                    nf.edit_mut().focused = true;
                    let end = nf.text().len();
                    nf.edit_mut().set_caret(end);
                }
                s.dialog = Some(nf);
                s.other.focused = false;
                s.dismiss = dismiss;
                s.changes.clear();
                s.change_texts.clear();
                s.commits.clear();
                s.commit_texts.clear();
                s.scrubs.clear();
                s.scrub_texts.clear();
            });
            rt.frame(1.0 / 60.0);
        };

        // 1. Stepper press: dismissing in `on_change` suppresses `on_change_text`, `on_commit`, `on_commit_text`.
        reset(&mut rt, 10, DismissAt::Change, false);
        click_key(&mut rt, "inc");
        assert!(rt.state.dialog.is_none());
        assert_eq!(rt.state.changes, vec![Some(11.0)]);
        assert!(rt.state.change_texts.is_empty());
        assert!(rt.state.commits.is_empty());
        assert!(rt.state.commit_texts.is_empty());

        // 2. Keyboard step: dismissing in `on_change` suppresses paired text & commit.
        reset(&mut rt, 10, DismissAt::Change, true);
        press_key(&mut rt, Key::Up);
        assert!(rt.state.dialog.is_none());
        assert_eq!(rt.state.changes, vec![Some(11.0)]);
        assert!(rt.state.change_texts.is_empty());
        assert!(rt.state.commits.is_empty());
        assert!(rt.state.commit_texts.is_empty());

        // 3. A11y SetValue: dismissing in `on_change` suppresses paired text & commit.
        reset(&mut rt, 10, DismissAt::Change, false);
        assert!(rt.accessibility_action("input", Action::SetValue, Some(ActionData::NumericValue(33.0))));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.dialog.is_none());
        assert_eq!(rt.state.changes, vec![Some(33.0)]);
        assert!(rt.state.change_texts.is_empty());
        assert!(rt.state.commits.is_empty());
        assert!(rt.state.commit_texts.is_empty());

        // 4. Submit clamping: "15" + "0" -> "150" (out of bounds) then Enter clamps to 100.
        reset(&mut rt, 15, DismissAt::Change, true);
        press_key(&mut rt, Key::Text("0".into()));
        assert!(rt.state.dialog.is_some());
        assert!(rt.state.changes.is_empty());
        press_key(&mut rt, Key::Enter);
        assert!(rt.state.dialog.is_none());
        assert_eq!(rt.state.changes, vec![Some(100.0)]);
        assert!(rt.state.change_texts.is_empty());
        assert!(rt.state.commits.is_empty());
        assert!(rt.state.commit_texts.is_empty());

        // 5. Blur clamping: "15" + "0" -> "150" (out of bounds) then click `other` clamps to 100.
        reset(&mut rt, 15, DismissAt::Change, true);
        press_key(&mut rt, Key::Text("0".into()));
        assert!(rt.state.dialog.is_some());
        assert!(rt.state.changes.is_empty());
        click_key(&mut rt, "other");
        assert!(rt.state.dialog.is_none());
        assert_eq!(rt.state.changes, vec![Some(100.0)]);
        assert!(rt.state.change_texts.is_empty());
        assert!(rt.state.commits.is_empty());
        assert!(rt.state.commit_texts.is_empty());

        // 6. Dismissing in `on_change_text` suppresses trailing `on_commit` & `on_commit_text`.
        reset(&mut rt, 10, DismissAt::ChangeText, false);
        click_key(&mut rt, "inc");
        assert!(rt.state.dialog.is_none());
        assert_eq!(rt.state.changes, vec![Some(11.0)]);
        assert_eq!(rt.state.change_texts, vec![Some("11".to_owned())]);
        assert!(rt.state.commits.is_empty());
        assert!(rt.state.commit_texts.is_empty());

        // 7. Dismissing in `on_commit` suppresses paired `on_commit_text`.
        reset(&mut rt, 10, DismissAt::Commit, true);
        press_key(&mut rt, Key::Enter);
        assert!(rt.state.dialog.is_none());
        assert_eq!(rt.state.commits, vec![Some(10.0)]);
        assert!(rt.state.commit_texts.is_empty());

        // 8. Dismissing in `on_scrub` on `Began` suppresses paired `on_scrub_text` and trailing `Changed`.
        reset(&mut rt, 10, DismissAt::ScrubBegan, false);
        let h = rect_of(&rt, "handle");
        let hy = h[1] + h[3] * 0.5;
        rt.pointer_move(h[0] + 10.0, hy);
        rt.pointer_down(h[0] + 10.0, hy);
        rt.pointer_move(h[0] + 22.0, hy);
        rt.pointer_up(h[0] + 22.0, hy);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.dialog.is_none());
        assert_eq!(rt.state.scrubs, vec![(10.0, ScrubPhase::Began)]);
        assert!(rt.state.scrub_texts.is_empty());
    }
}

#[test]
fn on_edit_opt_guards_on_focus_change_when_target_is_gone() {
    struct App {
        dialog: Option<NumberFieldState>,
        fallback: NumberFieldState,
        other: TextEdit,
        declines: usize,
        focus_events: Vec<bool>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let snap = s.dialog.as_ref().unwrap_or(&s.fallback);
        col()
            .size(220.0, 80.0)
            .child(
                NumberField::new(snap)
                    .label("Focus")
                    .input(
                        text_input(snap.edit(), TextStyle::new(14.0, 400.0))
                            .single_line()
                            .key("input")
                            .size(160.0, 28.0),
                    )
                    .on_edit_opt(|a: &mut App| {
                        if a.dialog.is_none() {
                            a.declines += 1;
                        }
                        a.dialog.as_mut()
                    })
                    .on_focus_change(|a: &mut App, focused, _| a.focus_events.push(focused))
                    .build(),
            )
            .child(
                text_input(&s.other, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("other")
                    .size(160.0, 28.0)
                    .on_edit(|a: &mut App| &mut a.other),
            )
    }

    let mut rt = Runtime::new(
        App {
            dialog: Some(NumberFieldState::new(Some(1.0))),
            fallback: NumberFieldState::new(Some(0.0)),
            other: TextEdit::new("other"),
            declines: 0,
            focus_events: vec![],
        },
        view,
        (220.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Live target receives focus and blur notifications normally.
    click_key(&mut rt, "input");
    assert_eq!(rt.state.focus_events, vec![true]);
    click_key(&mut rt, "other");
    assert_eq!(rt.state.focus_events, vec![true, false]);

    // Dismissing the target before a stale blur drops `on_focus_change(false)`.
    click_key(&mut rt, "input");
    rt.state.focus_events.clear();
    rt.state.declines = 0;
    rt.state.dialog = None;
    click_key(&mut rt, "other");
    assert!(rt.state.other.focused);
    assert!(rt.state.focus_events.is_empty(), "stale blur must not invoke on_focus_change");
    assert!(rt.state.declines > 0);

    // Dismissing the target before a stale focus gain drops `on_focus_change(true)`.
    rt.update(|s, _| {
        s.dialog = Some(NumberFieldState::new(Some(2.0)));
        s.other.focused = true;
        s.focus_events.clear();
        s.declines = 0;
    });
    rt.frame(1.0 / 60.0);
    rt.state.dialog = None;
    click_key(&mut rt, "input");
    assert!(rt.state.focus_events.is_empty(), "stale focus must not invoke on_focus_change");
    assert!(rt.state.declines > 0);
}

#[test]
fn infallible_on_edit_skips_post_callback_rechecks_when_on_change_removes_target() {
    struct App {
        dialog: Option<NumberFieldState>,
        fallback: NumberFieldState,
        changes: Vec<Option<f64>>,
        change_texts: Vec<Option<String>>,
        commits: Vec<Option<f64>>,
        commit_texts: Vec<Option<String>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let snap = s.dialog.as_ref().unwrap_or(&s.fallback);
        NumberField::new(snap)
            .label("Infallible")
            .range(0.0..=100.0)
            .step(1.0)
            .integer()
            .container(row().key("nf-root").size(200.0, 28.0))
            .input(
                text_input(snap.edit(), TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("input")
                    .size(140.0, 28.0),
            )
            .increment_button(el().key("inc").size(24.0, 28.0))
            .on_edit(|a: &mut App| a.dialog.as_mut().expect("infallible lens must not be re-called"))
            .on_change(|a: &mut App, v| {
                a.changes.push(v);
                a.dialog = None;
            })
            .on_change_text(|a: &mut App, t| a.change_texts.push(t.map(str::to_owned)))
            .on_commit(|a: &mut App, v| a.commits.push(v))
            .on_commit_text(|a: &mut App, t| a.commit_texts.push(t.map(str::to_owned)))
            .build()
    }

    let mut rt = Runtime::new(
        App {
            dialog: Some(NumberFieldState::new(Some(10.0))),
            fallback: NumberFieldState::new(Some(0.0)),
            changes: vec![],
            change_texts: vec![],
            commits: vec![],
            commit_texts: vec![],
        },
        view,
        (220.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Stepper press: `on_change` clears `dialog`, and infallible lens is NOT re-called before
    // `on_change_text`, `on_commit`, or `on_commit_text` (zero panic, backwards compatible).
    click_key(&mut rt, "inc");
    assert!(rt.state.dialog.is_none());
    assert_eq!(rt.state.changes, vec![Some(11.0)]);
    assert_eq!(rt.state.change_texts, vec![Some("11".to_owned())]);
    assert_eq!(rt.state.commits, vec![Some(11.0)]);
    assert_eq!(rt.state.commit_texts, vec![Some("11".to_owned())]);
}