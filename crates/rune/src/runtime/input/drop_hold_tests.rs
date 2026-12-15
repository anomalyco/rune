//! `FileHold` walked against dev's `held` / `waited` fields through `PointerState`'s own
//! `hold_files`, `take_held_files` and `files_held`.
use super::*;

/// What dev kept, and its two methods, as they were. Calls nothing of `FileHold`'s.
#[derive(Default)]
struct Dev {
    held: Vec<Queued>,
    waited: bool,
}

impl Dev {
    fn hold_files(&mut self, queue: ActionQueue, stale: bool) -> ActionQueue {
        let aims = |a: &Action| matches!(a, Action::Files(FileEvent::Hover(_) | FileEvent::Move | FileEvent::Drop(_)));
        if !queue.iter().any(aims) { return queue; }
        let waited = std::mem::take(&mut self.waited);
        if waited || !stale { return queue; }
        let (files, rest): (_, Vec<_>) = queue.into_iter().partition(|q| matches!(q.action, Action::Files(_)));
        self.held = files;
        rest.into_iter().collect()
    }
    fn take_held_files(&mut self) -> Option<Vec<Queued>> {
        if self.held.is_empty() { return None; }
        self.waited = true;
        Some(std::mem::take(&mut self.held))
    }
}

/// The queues a frame may run: no file step, a file step that aims, one that doesn't (a leave),
/// and both behind other input.
#[derive(Clone, Copy, Debug)]
enum Q {
    Focus,
    MoveFocus,
    LeaveFocus,
    FocusMoveLeave,
}

fn queue(q: Q) -> ActionQueue {
    let actions: Vec<Action> = match q {
        Q::Focus => vec![Action::WindowFocus(true)],
        Q::MoveFocus => vec![Action::Files(FileEvent::Move), Action::WindowFocus(true)],
        Q::LeaveFocus => vec![Action::Files(FileEvent::Leave), Action::WindowFocus(false)],
        Q::FocusMoveLeave => vec![Action::WindowFocus(true), Action::Files(FileEvent::Move), Action::Files(FileEvent::Leave)],
    };
    actions.into_iter().map(|action| Queued { action, at: None, input: true, space_suppressed: false, press_activation: None, a11y_fence: None, mods_snapshot: None }).collect()
}

fn tags(queued: impl IntoIterator<Item = Queued>) -> Vec<&'static str> {
    queued.into_iter().map(|q| match q.action {
        Action::Files(FileEvent::Move) => "move",
        Action::Files(FileEvent::Leave) => "leave",
        Action::WindowFocus(true) => "focus",
        Action::WindowFocus(false) => "blur",
        _ => "other",
    }).collect()
}

#[derive(Clone, Copy, Debug)]
enum Ev {
    Frame(Q, bool),
    Built,
}

fn alphabet() -> Vec<Ev> {
    let mut all = vec![Ev::Built];
    for q in [Q::Focus, Q::MoveFocus, Q::LeaveFocus, Q::FocusMoveLeave] {
        for stale in [false, true] { all.push(Ev::Frame(q, stale)); }
    }
    all
}

/// Every sequence of up to five frames (each queue, stale or not) and builds: after each, the
/// frame runs the same steps in the same order, a build hands back the same held steps, and
/// `files_held` reads as dev's `waited`.
#[test]
fn file_steps_are_held_and_released_as_dev_s_held_and_waited_fields_did_on_every_sequence() {
    let alphabet = alphabet();
    let mut cases = 0;
    fn go(seq: &mut Vec<Ev>, alphabet: &[Ev], cases: &mut usize) {
        *cases += 1;
        let (mut pointer, mut dev) = (capture::PointerState::new(), Dev::default());
        for (i, ev) in seq.iter().enumerate() {
            match *ev {
                Ev::Frame(q, stale) => assert_eq!(
                    tags(pointer.hold_files(queue(q), stale)),
                    tags(dev.hold_files(queue(q), stale)),
                    "frame at {i} of {seq:?}",
                ),
                Ev::Built => assert_eq!(
                    pointer.take_held_files().map(tags),
                    dev.take_held_files().map(tags),
                    "build at {i} of {seq:?}",
                ),
            }
            assert_eq!(pointer.files_held(), dev.waited, "files_held after {:?}", &seq[..=i]);
        }
        if seq.len() == 5 { return; }
        for &ev in alphabet {
            seq.push(ev);
            go(seq, alphabet, cases);
            seq.pop();
        }
    }
    go(&mut Vec::new(), &alphabet, &mut cases);
    assert_eq!(cases, (0..=5u32).map(|n| 9usize.pow(n)).sum::<usize>(), "every sequence walked");
}

#[test]
fn held_steps_wait_one_build_then_pass_once() {
    let mut pointer = capture::PointerState::new();
    assert_eq!(tags(pointer.hold_files(queue(Q::FocusMoveLeave), true)), ["focus"], "the file steps wait for the build");
    assert!(!pointer.files_held());
    assert_eq!(pointer.take_held_files().map(tags), Some(vec!["move", "leave"]));
    assert!(pointer.files_held(), "they waited a build");
    assert_eq!(pointer.take_held_files().map(tags), None, "and come back only once");
    assert_eq!(tags(pointer.hold_files(queue(Q::MoveFocus), true)), ["move", "focus"], "a stale tree doesn't hold them twice");
    assert!(!pointer.files_held());
    assert_eq!(tags(pointer.hold_files(queue(Q::MoveFocus), true)), ["focus"], "the next ones wait again");
}
