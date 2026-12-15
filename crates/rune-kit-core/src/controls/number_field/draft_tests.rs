use super::NumberFieldState;
use crate::headless::number_field::{
    DraftEvent, DraftState, NumberFieldSpec as Spec, step_draft as step,
};

/// What a user or an app does to a number field, each through the field's own code.
#[derive(Clone, Copy, Debug)]
enum Ev {
    /// Types `text` over the draft.
    Type(&'static str),
    /// Blurs: commits only a draft edited since it settled.
    Blur,
    /// Presses Enter: always commits.
    Enter,
    /// Steps up by one.
    Step,
    /// The app sets a value.
    Set,
}

/// In a required field bounded to 1..=10 with no decimals.
const ALPHABET: [Ev; 10] = [
    Ev::Type("7"),
    Ev::Type("abc"),
    Ev::Type("-"),
    Ev::Type(""),
    Ev::Type("99"),
    Ev::Type("2.5"),
    Ev::Blur,
    Ev::Enter,
    Ev::Step,
    Ev::Set,
];

/// The field's `invalid` and `dirty` flags as dev kept them, assignment for assignment. The
/// verdict for each typed text is written out here, so the reference parses nothing.
#[derive(Clone, Copy, Default)]
struct Dev {
    invalid: bool,
    dirty: bool,
}

impl Dev {
    fn typed(&mut self, text: &str) {
        self.dirty = true;
        self.invalid = match text {
            "7" | "-" => false,
            "abc" | "" | "99" | "2.5" => true,
            other => unreachable!("no verdict for {other:?}"),
        };
    }
    /// Whether a commit runs; one that does clears both.
    fn commit(&mut self, force: bool) -> bool {
        if !force && !self.dirty && !self.invalid { return false; }
        self.invalid = false;
        self.dirty = false;
        true
    }
    fn settled(&mut self) {
        self.invalid = false;
        self.dirty = false;
    }
}

fn walk(len: usize, alphabet: &[Ev], mut each: impl FnMut(&[Ev])) {
    fn go(seq: &mut Vec<Ev>, len: usize, alphabet: &[Ev], each: &mut dyn FnMut(&[Ev])) {
        each(seq);
        if seq.len() == len { return; }
        for &ev in alphabet {
            seq.push(ev);
            go(seq, len, alphabet, each);
            seq.pop();
        }
    }
    go(&mut Vec::new(), len, alphabet, &mut each);
}

/// Every sequence of up to five edits, blurs, Enters, steps and app sets runs through
/// `Spec` and `NumberFieldState` as the control runs them, and after each event the field reads
/// invalid, and a blur commits, exactly when dev's two flags said so.
#[test]
fn a_number_field_s_draft_steps_as_dev_s_invalid_and_dirty_flags_did_on_every_sequence() {
    let spec = Spec::normalized(Some(1.0), Some(10.0), 1.0, None, Some(0), false, false);
    let mut cases = 0;
    walk(5, &ALPHABET, |seq| {
        cases += 1;
        let (mut s, mut dev) = (NumberFieldState::new(Some(5.0)), Dev::default());
        for (i, ev) in seq.iter().enumerate() {
            match *ev {
                Ev::Type(text) => {
                    s.edit_mut().replace_text(text);
                    spec.apply_input_change(&mut s);
                    dev.typed(text);
                }
                Ev::Blur => assert_eq!(spec.commit(&mut s, false).committed.is_some(), dev.commit(false), "blur at {i} of {seq:?}"),
                Ev::Enter => assert_eq!(spec.commit(&mut s, true).committed.is_some(), dev.commit(true), "enter at {i} of {seq:?}"),
                Ev::Step => {
                    spec.step_by(&mut s, 1);
                    dev.settled();
                }
                Ev::Set => {
                    s.set_value(Some(3.0));
                    dev.settled();
                }
            }
            assert_eq!(s.is_invalid(), dev.invalid, "invalid after {:?}", &seq[..=i]);
            // A blur now would commit exactly when dev's flags say: checked on a copy.
            let (mut probe, mut dev_probe) = (s.clone(), dev);
            assert_eq!(spec.commit(&mut probe, false).committed.is_some(), dev_probe.commit(false), "blur after {:?}", &seq[..=i]);
        }
    });
    assert_eq!(cases, (0..=5u32).map(|n| 10usize.pow(n)).sum::<usize>(), "every sequence walked");
}

#[test]
fn an_untouched_field_is_never_invalid_and_its_blur_commits_nothing() {
    let mut state = DraftState::default();
    assert_eq!(state, DraftState::Synced);
    assert!(step(&mut state, DraftEvent::CommitAsked { force: false }).is_empty());
    assert!(!step(&mut state, DraftEvent::CommitAsked { force: true }).is_empty(), "Enter commits anyway");
    assert_eq!(state, DraftState::Synced, "asking to commit settles nothing by itself");
    step(&mut state, DraftEvent::Edited { invalid: true });
    assert!(state.is_invalid());
    step(&mut state, DraftEvent::Edited { invalid: false });
    assert_eq!(state, DraftState::Editing, "fixing the text keeps the edit to commit");
    assert!(!step(&mut state, DraftEvent::CommitAsked { force: false }).is_empty());
    step(&mut state, DraftEvent::Settled);
    assert_eq!(state, DraftState::Synced);
}

#[test]
fn kit_number_field_parity_setters_escape_revert_and_preserve_invalid_draft() {
    use rune::{Autofill, Cx, Direction, El, Env, InputBudget, InputMode, Key, KeyEvent, Mods, Runtime, col, el};
    use crate::Kit;
    use super::NumberField;

    struct App {
        nf: NumberFieldState,
        ext: Option<f64>,
        commits: Vec<Option<f64>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(6.0)
            .child(
                NumberField::new(&s.nf)
                    .label("Limit")
                    .range(1.0..=20.0)
                    .allow_empty(false)
                    .required(true)
                    .preserve_invalid_draft(true)
                    .controlled_value(s.ext)
                    .input_budget(InputBudget::chars(5))
                    .input_mode(InputMode::Decimal)
                    .autofill(Autofill::Off)
                    .dir(Direction::Ltr)
                    .on_edit(|s: &mut App| &mut s.nf)
                    .on_commit(|s: &mut App, v| s.commits.push(v))
                    .build(&k)
                    .key("limit"),
            )
            .child(el().key("away").focusable(true).size(40.0, 20.0))
    }

    fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
        if v["key"] == key { return Some(v); }
        v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
    }

    let mut rt = Runtime::new(
        App { nf: NumberFieldState::new(Some(8.0)), ext: Some(8.0), commits: vec![] },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let input_path = rt
        .elements()
        .into_iter()
        .find(|e| e.path.ends_with("limit/value/input"))
        .expect("limit/value/input")
        .path;
    let tree = rt.accessibility_json();
    let spin = find_a11y(find_a11y(&tree, "limit").unwrap(), "input").unwrap();
    assert!(spin["states"].as_array().unwrap().iter().any(|s| s == "required"));

    // Focus, type out-of-bounds "999999" (capped at 5 chars by input_budget -> "99999"), press Enter.
    let p = input_path.clone();
    rt.update(move |_, tx| tx.focus(&p, false));
    rt.frame(0.0);
    rt.update(|s, _| s.nf.edit_mut().replace_text(""));
    rt.frame(0.0);
    for ch in "999999".chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.text(), "99999");

    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.text(), "99999", "preserve_invalid_draft keeps text on Enter");
    assert!(rt.state.nf.is_invalid());
    assert!(rt.state.commits.is_empty());

    // Blur keeps invalid draft across frames while controlled_value still matches 8.0.
    rt.update(|_, tx| tx.focus("away", true));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.text(), "99999");
    assert!(rt.state.nf.is_invalid());

    // Refocus and press Escape -> reverts to "8" without committing.
    let p = input_path;
    rt.update(move |_, tx| tx.focus(&p, false));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.text(), "8");
    assert!(!rt.state.nf.is_invalid());
    assert!(rt.state.commits.is_empty());
}
