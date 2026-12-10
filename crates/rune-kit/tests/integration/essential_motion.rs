//! `essential(true)` on the kit's activity indicators: a spinner, a loader, an indeterminate
//! progress bar, a busy tab and a busy sidebar row keep running while the window reduces motion.
//! Each holds still by default.

use rune::render::{KIND_GLYPH, KIND_RECT};
use rune::{Cx, El, Env, Runtime, col, el};
use rune_kit::shell::{RowStatus, TabItem, TabItemStatus, TabOrientation};
use rune_kit::{Kit, Loader, Progress, SidebarRow, Spinner, TabStrip};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    Spinner,
    Loader,
    Progress,
    Tab,
    Row,
}

#[derive(Clone, Copy)]
struct S {
    part: Part,
    reduced: bool,
    essential: bool,
}

fn view(s: &S, cx: &mut Cx<S>) -> El {
    cx.reduced_motion(s.reduced);
    let k = Kit::neutral(true);
    let part = match s.part {
        Part::Spinner => Spinner::new().essential(s.essential).build(&k),
        Part::Loader => Loader::new().essential(s.essential).build(&k),
        Part::Progress => Progress::new(None).essential(s.essential).build(&k),
        Part::Tab => TabStrip::new("tabs", TabOrientation::Horizontal)
            .tabs(vec![TabItem::new("a", "One").status(Some(TabItemStatus::Busy))])
            .busy_essential(s.essential)
            .on_close(|_: &mut S, _, _| {})
            .build(&k),
        Part::Row => SidebarRow::new("Build").status(RowStatus::Busy).busy_essential(s.essential).build(&k),
    };
    col().key("root").size(240.0, 80.0).padding(8.0).child(part.key("part"))
}

fn make(part: Part, reduced: bool, essential: bool) -> Runtime<S> {
    Runtime::new(S { part, reduced, essential }, view, (240.0, 80.0), Env::new(true, 2.0))
}

/// What moves: the spinner's dot opacities, the loader arc's angle, or the bar's left edge.
fn pose(rt: &Runtime<S>) -> Vec<f32> {
    match rt.state.part {
        Part::Spinner | Part::Tab | Part::Row => rt
            .instances
            .iter()
            .filter(|q| q.params[1] == KIND_RECT && q.fill[3] > 0.0 && q.rect[2] <= 8.0 && q.rect[2] == q.rect[3])
            .map(|q| q.params[3])
            .collect(),
        Part::Loader => rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).map(|q| q.params[0]).collect(),
        Part::Progress => {
            let fill = rt.elements().into_iter().find(|e| e.path.ends_with("fill")).expect("the bar's fill");
            vec![fill.rect[0]]
        }
    }
}

/// Runs `secs` of frames, as the host does: on the loop's timer when it has one, else each
/// display frame it asks for. Returns how many frames ran.
fn run(rt: &mut Runtime<S>, secs: f64) -> usize {
    let mut frames = 0;
    let mut animating = rt.frame(0.0);
    while rt.clock < secs {
        let dt = match rt.wake_deadline() {
            Some(due) => due - rt.clock,
            None if animating => 1.0 / 60.0,
            None => break,
        };
        animating = rt.frame(dt);
        frames += 1;
    }
    frames
}

#[test]
fn activity_indicators_hold_still_under_reduced_motion_unless_essential() {
    for part in [Part::Spinner, Part::Loader, Part::Progress, Part::Tab, Part::Row] {
        // Default: reduced motion holds one pose and asks for no frames.
        let mut held = make(part, true, false);
        assert_eq!(run(&mut held, 0.5), 0, "{part:?}: held, it costs no frames");
        assert_eq!(held.wake_deadline(), None, "{part:?}: held, it arms no wake");
        let rest = pose(&held);
        assert!(!rest.is_empty(), "{part:?}: nothing to watch");
        held.frame(0.5);
        assert_eq!(pose(&held), rest, "{part:?}: held, it keeps one pose");

        // Essential: it runs under reduced motion exactly as it does without it.
        let (mut kept, mut free) = (make(part, true, true), make(part, false, false));
        let start = { kept.frame(0.0); pose(&kept) };
        let (frames, free_frames) = (run(&mut kept, 0.5), run(&mut free, 0.5));
        assert!(frames >= 10, "{part:?}: essential, it keeps drawing ({frames} frames in 0.5 s)");
        assert_eq!(frames, free_frames, "{part:?}: at the rate it has without reduced motion");
        assert_ne!(pose(&kept), start, "{part:?}: essential, it moved");
        assert_eq!(pose(&kept), pose(&free), "{part:?}: to the pose it has without reduced motion");
        assert!(kept.reduced_motion() && !free.reduced_motion());
    }
}

#[test]
fn essential_indicators_take_loop_only_steps_under_reduced_motion() {
    // The spinner (alone, in a tab, in a sidebar row) is a dot cycle; the loader a paced rotation.
    for part in [Part::Spinner, Part::Loader, Part::Tab, Part::Row] {
        let mut kept = make(part, true, true);
        assert!(!kept.frame(0.0), "{part:?}: paced, it sleeps between wakes");
        let start = pose(&kept);
        for step in 0..12 {
            let dt = kept.wake_deadline().unwrap_or_else(|| panic!("{part:?} step {step}: no wake armed")) - kept.clock;
            assert_eq!(kept.loop_step_checked_headless(dt), Ok((0, 0.0)), "{part:?} step {step}: a loop-only step draws what the frame draws");
        }
        assert_ne!(pose(&kept), start, "{part:?}: it moved");

        // Held, there is no loop for a step to draw.
        let mut held = make(part, true, false);
        assert!(!held.frame(0.0));
        assert_eq!(held.loop_step_checked_headless(1.0 / 30.0), Err("no loop"), "{part:?}: held");
    }
}

#[test]
fn busy_essential_leaves_a_custom_busy_indicator_in_place_in_either_order() {
    fn custom(_: &Kit) -> El {
        el().size(7.0, 3.0).fill(rune::Color::WHITE)
    }
    type S = bool;
    fn view(custom_first: &S, cx: &mut Cx<S>) -> El {
        cx.reduced_motion(true);
        let k = Kit::neutral(true);
        let strip = TabStrip::new("tabs", TabOrientation::Horizontal)
            .tabs(vec![TabItem::new("a", "One").status(Some(TabItemStatus::Busy))])
            .on_close(|_: &mut S, _, _| {});
        let strip = if *custom_first { strip.busy_indicator(custom).busy_essential(true) } else { strip.busy_essential(true).busy_indicator(custom) };
        col().key("root").size(240.0, 80.0).padding(8.0).child(strip.build(&k))
    }
    for custom_first in [true, false] {
        let mut rt = Runtime::new(custom_first, view, (240.0, 80.0), Env::new(true, 2.0));
        assert!(!rt.frame(0.0));
        let drawn = rt.elements().iter().any(|e| (e.rect[2] - 7.0).abs() < 0.01 && (e.rect[3] - 3.0).abs() < 0.01);
        assert!(drawn, "custom_first={custom_first}: the custom indicator is drawn");
        assert_eq!(rt.wake_deadline(), None, "custom_first={custom_first}: the kit's spinner isn't");
    }
}
