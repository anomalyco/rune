use std::cell::Cell;
use std::time::Duration;

use crate::runtime::Runtime;
use crate::window::covered_step;
use crate::{Cx, El, Env, Spring, el, text};

thread_local! { static BUILDS: Cell<u32> = const { Cell::new(0) }; }

#[derive(Default)]
struct Chat { messages: u32, read: u32, polls: u32 }

fn view(chat: &Chat, _: &mut Cx<Chat>) -> El {
    BUILDS.set(BUILDS.get() + 1);
    el().child(text(format!("{} {}", chat.messages, chat.read)).key("n"))
}

fn shown_text(rt: &Runtime<Chat>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some("n")).and_then(|e| e.text)
}

/// A covered window whose state changes 100 times, from updates, their timers and a poll
/// that reads an inbox, builds no view and lays nothing out, while `poll` and the timers
/// still run. Uncovering builds once, with the latest state.
#[test]
fn a_covered_window_builds_nothing_until_it_uncovers() {
    let mut rt = Runtime::new(Chat::default(), view, (200.0, 50.0), Env { system_dark: true, scale: 1.0 });
    rt.poll = Some(|chat, _, _| { chat.polls += 1; let unread = chat.read < chat.messages; chat.read = chat.messages; unread });
    let start = crate::time::now();
    rt.wall_start = Some(start);
    rt.frame(0.0);
    assert_eq!(shown_text(&rt).as_deref(), Some("0 0"));
    // As the host does for `WindowEvent::Occluded(true)`.
    rt.set_live_visible(false);
    let (builds, commits, polls) = (BUILDS.get(), rt.stats.commits, rt.state.polls);
    for k in 1..=100 {
        rt.update(|chat, tx| { chat.messages += 1; tx.wake_after(Duration::from_millis(10)); });
        covered_step(&mut rt);
        // Its timer comes due before the next message.
        rt.wall_start = Some(start - k * Duration::from_millis(20));
        covered_step(&mut rt);
    }
    assert_eq!((rt.state.messages, rt.state.read), (100, 100), "updates and poll ran");
    assert_eq!(rt.state.polls - polls, 200, "poll runs for every update and timer");
    assert_eq!(rt.wake_deadline(), None, "due timers are spent on time");
    assert_eq!(BUILDS.get() - builds, 0, "no view builds while covered");
    assert_eq!(rt.stats.commits, commits, "no layout while covered");
    assert!(rt.stale(), "the window is marked out of date");

    // As the host does for `WindowEvent::Occluded(false)`, then its first frame.
    rt.set_live_visible(true);
    rt.settle_all();
    rt.frame(1.0 / 120.0);
    assert_eq!(BUILDS.get() - builds, 1, "uncovering builds once");
    assert_eq!(shown_text(&rt).as_deref(), Some("100 100"), "with the latest state");
}

/// Queued input still runs its handlers while covered (a key into a covered window that's
/// still key), which takes a frame without drawing.
#[test]
fn a_covered_window_still_hears_queued_input() {
    let mut rt = Runtime::new(Chat::default(), view, (200.0, 50.0), Env { system_dark: true, scale: 1.0 });
    rt.frame(0.0);
    rt.set_live_visible(false);
    rt.window_focus(false);
    assert!(rt.keys_queued());
    covered_step(&mut rt);
    assert!(!rt.has_pending_input(), "the focus change was delivered");
}

/// Motion running when the window is covered, and motion asked for while it's covered,
/// neither advances nor builds while covered; uncovering lands both in one frame, so
/// nothing plays out after.
#[test]
fn a_covered_window_lands_its_motion_when_it_uncovers() {
    fn view(x: &f32, _: &mut Cx<f32>) -> El {
        crate::col().child(el().key("box").absolute(*x, 0.0).size(10.0, 10.0))
    }
    let x = |rt: &Runtime<f32>| rt.presented("box").unwrap().0[0];
    let mut rt = Runtime::new(0.0_f32, view, (100.0, 100.0), Env { system_dark: true, scale: 1.0 });
    rt.frame(0.0);
    rt.update(|x, tx| { *x = 80.0; tx.motion(Spring::new(0.3, 0.0)); });
    rt.frame(1.0 / 120.0);
    rt.frame(0.05);
    let mid = x(&rt);
    assert!(mid > 0.0 && mid < 80.0 && rt.animating, "in flight: {mid}");
    rt.set_live_visible(false);
    let commits = rt.stats.commits;
    rt.update(|x, tx| { *x = 40.0; tx.motion(Spring::new(0.3, 0.0)); });
    covered_step(&mut rt);
    assert_eq!(x(&rt), mid, "nothing moves while covered");
    assert_eq!(rt.stats.commits, commits, "or builds");
    rt.set_live_visible(true);
    rt.settle_all();
    rt.frame(1.0 / 120.0);
    assert_eq!(x(&rt), 40.0, "uncovering paints where the motion ends");
    assert!(!rt.animating, "with nothing left to play");
}

/// A poll reads the window going off screen and back with `Tx::window_visible`. The host
/// derives it from the window's sight and whether it's minimised; each change wakes the poll
/// once, though a covered window draws no frames, and a step that changes nothing (minimised
/// while already occluded) wakes nothing.
#[test]
fn a_poll_hears_each_visibility_change_once() {
    use super::sight::{Cover, Sight};

    #[derive(Default)]
    struct Seen { visible: Vec<bool> }
    let mut rt = Runtime::new(Seen::default(), |_: &Seen, _: &mut Cx<Seen>| el(), (100.0, 50.0), Env { system_dark: true, scale: 1.0 });
    rt.poll = Some(|seen, _, tx| { seen.visible.push(tx.window_visible()); false });
    rt.frame(0.0);
    assert_eq!(std::mem::take(&mut rt.state.visible), [true]);
    let mut sight = Sight::Seen;
    let mut minimized = false;
    // What the host does on `WindowEvent::Occluded`, a minimise and a restore.
    let step = |rt: &mut Runtime<Seen>, sight: Sight, minimized: bool| {
        rt.set_live_visible(!sight.covered() && !minimized);
        let woken = rt.wake_deadline().is_some_and(|due| due <= rt.clock);
        if woken { covered_step(rt); }
        (woken, std::mem::take(&mut rt.state.visible))
    };
    sight = sight.step(Cover::System, true);
    assert_eq!(step(&mut rt, sight, minimized), (true, vec![false]), "occluded: the poll runs and reads it");
    minimized = true;
    assert_eq!(step(&mut rt, sight, minimized), (false, vec![]), "minimised too: nothing changed");
    sight = sight.step(Cover::System, false);
    assert_eq!(step(&mut rt, sight, minimized), (false, vec![]), "uncovered but still minimised");
    minimized = false;
    assert_eq!(step(&mut rt, sight, minimized), (true, vec![true]), "restored: the poll runs and reads it");
    assert_eq!(rt.wake_deadline(), None, "each wake is spent");
}

/// With an assistive tool attached, a covered window does zero view builds for ordinary
/// background updates and timer wakes, and brings both the view and the accessibility tree
/// up to date in one build when uncovered.
#[test]
fn a_covered_window_with_a11y_skips_ordinary_builds_and_updates_on_uncover() {
    let mut rt = Runtime::new(Chat::default(), view, (200.0, 50.0), Env { system_dark: true, scale: 1.0 });
    rt.poll = Some(|chat, _, _| { chat.polls += 1; let unread = chat.read < chat.messages; chat.read = chat.messages; unread });
    let start = crate::time::now();
    rt.wall_start = Some(start);
    rt.frame(0.0);
    rt.a11y_activate("Chat");
    assert!(rt.a11y_update().is_some(), "initial tree sent");

    rt.set_live_visible(false);
    let (builds, commits, polls) = (BUILDS.get(), rt.stats.commits, rt.state.polls);
    for k in 1..=30 {
        rt.update(|chat, tx| { chat.messages += 1; tx.wake_after(Duration::from_millis(10)); });
        covered_step(&mut rt);
        rt.wall_start = Some(start - k * Duration::from_millis(20));
        covered_step(&mut rt);
    }
    assert_eq!((rt.state.messages, rt.state.read), (30, 30), "updates and poll ran");
    assert_eq!(rt.state.polls - polls, 60, "poll runs for every wake and timer");
    assert_eq!(BUILDS.get() - builds, 0, "no view builds for ordinary wakes while covered with a11y");
    assert_eq!(rt.stats.commits, commits, "no commits while covered");
    assert!(rt.a11y_update().is_none(), "no spurious tree update while covered");

    rt.set_live_visible(true);
    rt.settle_all();
    rt.frame(1.0 / 120.0);
    assert_eq!(BUILDS.get() - builds, 1, "uncovering builds once");
    assert_eq!(shown_text(&rt).as_deref(), Some("30 30"));
    let update = rt.a11y_update().expect("uncovering brings the a11y tree up to date at once");
    assert!(
        update.nodes.iter().any(|(_, n)| n.value() == Some("30 30") || n.label() == Some("30 30")),
        "a11y tree reflects the latest state after uncover"
    );
}

/// First activation on an out-of-date covered window builds once so the initial tree is current,
/// then ordinary wakes and repeated activations do zero builds.
#[test]
fn a_covered_window_with_a11y_builds_once_on_first_activation() {
    let mut rt = Runtime::new(Chat::default(), view, (200.0, 50.0), Env { system_dark: true, scale: 1.0 });
    rt.poll = Some(|chat, _, _| { let unread = chat.read < chat.messages; chat.read = chat.messages; unread });
    rt.frame(0.0);
    rt.set_live_visible(false);

    let builds = BUILDS.get();
    for _ in 0..5 {
        rt.update(|chat, _| chat.messages += 1);
        covered_step(&mut rt);
    }
    assert_eq!(BUILDS.get() - builds, 0, "no builds before activation");

    let mut link = crate::AccessibilityLink::new();
    link.activate();
    assert!(link.receive_core(rt.core_mut(), "Chat"), "stale first activation asks the host for a frame");
    covered_step(&mut rt);
    assert_eq!(BUILDS.get() - builds, 1, "first activation builds once when covered and stale");
    assert_eq!(shown_text(&rt).as_deref(), Some("5 5"));
    let initial = rt.a11y_update().expect("initial tree after first activation");
    assert!(
        initial.nodes.iter().any(|(_, n)| n.value() == Some("5 5") || n.label() == Some("5 5")),
        "initial tree carries the updates made before activation"
    );

    // Ordinary updates and a repeated activation do not rebuild while covered.
    for _ in 0..5 {
        rt.update(|chat, _| chat.messages += 1);
        covered_step(&mut rt);
    }
    link.activate();
    assert!(!link.receive_core(rt.core_mut(), "Chat"), "repeated activation does not ask for a rebuild");
    covered_step(&mut rt);
    assert_eq!(BUILDS.get() - builds, 1, "no further builds after first activation");

    // First activation on a clean covered window does not ask for a rebuild either.
    let mut clean = Runtime::new(Chat::default(), view, (200.0, 50.0), Env { system_dark: true, scale: 1.0 });
    clean.frame(0.0);
    clean.set_live_visible(false);
    let clean_builds = BUILDS.get();
    let mut clean_link = crate::AccessibilityLink::new();
    clean_link.activate();
    assert!(!clean_link.receive_core(clean.core_mut(), "Chat"), "clean first activation needs no rebuild");
    covered_step(&mut clean);
    assert_eq!(BUILDS.get() - clean_builds, 0, "clean first activation does zero builds");
}

/// An assistive client's own action on a covered window still builds once and updates the tree,
/// while ordinary updates before and after it do zero builds.
#[test]
fn a_covered_window_with_a11y_builds_once_for_assistive_action() {
    #[derive(Default)]
    struct Counter { messages: u32, clicks: u32 }
    fn counter_view(s: &Counter, _: &mut Cx<Counter>) -> El {
        BUILDS.set(BUILDS.get() + 1);
        crate::col()
            .child(text(format!("m={} c={}", s.messages, s.clicks)).key("status"))
            .child(
                el().key("btn")
                    .size(40.0, 20.0)
                    .focusable(true)
                    .role("button")
                    .label("Act")
                    .on_press(|s: &mut Counter| s.clicks += 1),
            )
    }

    let mut rt = Runtime::new(Counter::default(), counter_view, (200.0, 80.0), Env { system_dark: true, scale: 1.0 });
    rt.frame(0.0);
    rt.a11y_activate("Counter");
    assert!(rt.a11y_update().is_some());
    rt.set_live_visible(false);

    let builds = BUILDS.get();
    for _ in 0..5 {
        rt.update(|s, _| s.messages += 1);
        covered_step(&mut rt);
    }
    assert_eq!(BUILDS.get() - builds, 0, "ordinary updates do zero builds");

    assert!(rt.accessibility_action("btn", rune_a11y::Action::Click, None));
    covered_step(&mut rt);
    assert_eq!(BUILDS.get() - builds, 1, "assistive action builds once");
    assert_eq!(rt.state.clicks, 1);
    let update = rt.a11y_update().expect("action updates the a11y tree");
    assert!(
        update.nodes.iter().any(|(_, n)| n.value() == Some("m=5 c=1") || n.label() == Some("m=5 c=1")),
        "tree reflects the action's result"
    );

    for _ in 0..5 {
        rt.update(|s, _| s.messages += 1);
        covered_step(&mut rt);
    }
    assert_eq!(BUILDS.get() - builds, 1, "ordinary updates after action do zero builds");
}

/// A programmatic focus request while covered (PR #995: a permission card arrives in poll and
/// requests focus while the window is minimised/covered) builds once so focus lands on the new
/// card, while ordinary updates before and after do zero builds.
#[test]
fn a_covered_window_with_a11y_builds_once_for_programmatic_focus_request() {
    #[derive(Default)]
    struct PermApp {
        messages: u32,
        ask_permission: bool,
        permission_open: bool,
        ask_when_shown: bool,
        second_open: bool,
    }
    fn perm_view(s: &PermApp, _: &mut Cx<PermApp>) -> El {
        BUILDS.set(BUILDS.get() + 1);
        let mut root = crate::col()
            .child(text(format!("msgs={}", s.messages)).key("msgs"))
            .child(el().key("prompt").size(80.0, 20.0).focusable(true).label("Prompt"));
        if s.permission_open {
            root = root.child(
                el().key("perm-card")
                    .size(120.0, 40.0)
                    .focusable(true)
                    .role("region")
                    .label("Permission required"),
            );
        }
        if s.second_open {
            root = root.child(
                el().key("second-card")
                    .size(120.0, 40.0)
                    .focusable(true)
                    .role("region")
                    .label("Second permission"),
            );
        }
        root
    }

    let mut rt = Runtime::new(PermApp::default(), perm_view, (240.0, 120.0), Env { system_dark: true, scale: 1.0 });
    rt.poll = Some(|s, _, tx| {
        if s.ask_permission {
            s.ask_permission = false;
            s.permission_open = true;
            tx.announce("Permission required", crate::LiveRegion::Assertive);
            tx.focus("perm-card", true);
            return true;
        }
        if s.ask_when_shown {
            s.ask_when_shown = false;
            s.second_open = true;
            tx.focus_when_shown("second-card", true);
            return true;
        }
        false
    });
    rt.frame(0.0);
    rt.a11y_activate("Perm");
    assert!(rt.a11y_update().is_some());
    rt.set_live_visible(false);

    let builds = BUILDS.get();
    for _ in 0..10 {
        rt.update(|s, _| s.messages += 1);
        covered_step(&mut rt);
    }
    assert_eq!(BUILDS.get() - builds, 0, "ordinary updates do zero builds");

    // PR #995 scenario: permission arrives in poll and asks for focus while covered.
    rt.state.ask_permission = true;
    covered_step(&mut rt);
    assert_eq!(BUILDS.get() - builds, 1, "programmatic Tx::focus builds once");
    let update = rt.a11y_update().expect("a11y tree updates with focused permission card");
    let focused = update.nodes.iter().find(|(id, _)| *id == update.focus).map(|(_, n)| (n.author_id(), n.label()));
    assert_eq!(focused, Some((Some("perm-card"), Some("Permission required"))), "focus reaches the permission card while covered");

    // Ordinary updates afterwards do zero builds again.
    for _ in 0..5 {
        rt.update(|s, _| s.messages += 1);
        covered_step(&mut rt);
    }
    assert_eq!(BUILDS.get() - builds, 1, "ordinary updates after focus request do zero builds");

    // Tx::focus_when_shown also builds once and focuses the new card.
    rt.state.ask_when_shown = true;
    covered_step(&mut rt);
    assert_eq!(BUILDS.get() - builds, 2, "programmatic Tx::focus_when_shown builds once");
    let update2 = rt.a11y_update().expect("a11y tree updates with second focused card");
    let focused2 = update2.nodes.iter().find(|(id, _)| *id == update2.focus).map(|(_, n)| (n.author_id(), n.label()));
    assert_eq!(focused2, Some((Some("second-card"), Some("Second permission"))));
}

/// Switching away from a window (covering/occluding it) and returning settles running motion
/// without re-pinning a scrolled-up `stick_bottom` viewport to the bottom — even when new rows
/// arrive while covered or when a virtual list is active — while a viewport that was already
/// pinned at the bottom continues to follow and land on the latest row.
#[test]
fn uncovering_a_window_preserves_scrolled_up_stick_bottom_position() {
    use crate::{GrowthSpec, ScrollSpec, col};

    fn list_view(rows: &usize, _: &mut Cx<usize>) -> El {
        let mut stack = col().key("stack").w_full().growth(GrowthSpec::default()).virtualize(40.0);
        for i in 0..*rows {
            stack = stack.child(el().key(format!("r{i}")).w_full().h(40.0));
        }
        col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(stack)
    }

    let mut rt = Runtime::new(60usize, list_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.scroll_at_bottom("scroll"), Some(true));

    // Scroll up into the middle of the list and let the wheel settle.
    for _ in 0..5 {
        rt.wheel(100.0, 100.0, 240.0);
        rt.frame(1.0 / 120.0);
    }
    for _ in 0..60 {
        rt.frame(1.0 / 120.0);
    }
    let scroll_y = |rt: &Runtime<usize>| -> f64 {
        let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("scroll")).unwrap().id;
        rt.core().semantic_view().scroll_state(id).unwrap().offset
    };
    assert_eq!(rt.scroll_at_bottom("scroll"), Some(false));
    let before_offset = scroll_y(&rt);
    assert!(before_offset > 0.0 && before_offset < 2000.0, "scrolled up: {before_offset}");

    // Window becomes covered (e.g. macOS WindowEvent::Occluded(true)) while new rows arrive.
    rt.set_live_visible(false);
    rt.update(|rows, _| *rows = 65);
    covered_step(&mut rt);

    // Window uncovers (WindowEvent::Occluded(false)) and also receives focus on the same frame.
    rt.set_live_visible(true);
    rt.settle_reveal();
    rt.window_focus(true);
    rt.frame(1.0 / 120.0);

    assert_eq!(rt.scroll_at_bottom("scroll"), Some(false), "uncover must not re-pin a scrolled-up viewport");
    let after_offset = scroll_y(&rt);
    assert!((after_offset - before_offset).abs() < 0.5, "scroll position drifted across uncover: {before_offset} -> {after_offset}");

    // Now test the pinned case: a reader already at the bottom stays pinned across uncover.
    rt.update(|_, tx| tx.scroll_to_bottom_instant("scroll"));
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.scroll_at_bottom("scroll"), Some(true));

    rt.set_live_visible(false);
    rt.update(|rows, _| *rows = 75);
    covered_step(&mut rt);
    rt.set_live_visible(true);
    rt.settle_reveal();
    rt.frame(1.0 / 120.0);

    assert_eq!(rt.scroll_at_bottom("scroll"), Some(true), "an already-pinned viewport still lands at the bottom on uncover");
    assert!(!rt.animating, "uncovering lands growth without leftover motion");
}

/// With an active OS screen reader (`system_screen_reader == true`), a covered window refreshes
/// its accessibility tree after the 1.0 s covered coalescing interval without drawing, and then
/// disarms cleanly with no trailing wake deadline.
#[test]
fn a_covered_window_with_screen_reader_refreshes_tree_after_interval_without_drawing() {
    let mut rt = Runtime::new(Chat::default(), view, (200.0, 50.0), Env { system_dark: true, scale: 1.0 });
    rt.poll = Some(|chat, _, _| {
        chat.polls += 1;
        let unread = chat.read < chat.messages;
        chat.read = chat.messages;
        unread
    });
    let start = crate::time::now();
    rt.wall_start = Some(start);
    rt.frame(0.0);
    rt.a11y_activate("Chat");
    rt.set_system_screen_reader(true);
    assert!(rt.a11y_update().is_some(), "initial tree sent");

    rt.set_live_visible(false);
    let (builds, commits) = (BUILDS.get(), rt.stats.commits);

    // A poll-driven update while covered arms the 1.0 s deadline without rebuilding immediately.
    rt.update(|chat, _| chat.messages += 1);
    covered_step(&mut rt);
    assert_eq!(BUILDS.get() - builds, 0, "first dirty covered wake defers until interval");
    assert_eq!(rt.stats.commits, commits, "no commit before interval");
    let due = rt.wake_deadline().expect("covered screen-reader refresh arms a 1.0 s deadline");
    assert!(due >= rt.clock + 0.99 && due <= rt.clock + 1.01, "deadline is ~1.0 s ahead: due={due}, clock={}", rt.clock);

    // Before the 1.0 s interval elapses, another covered wake still does zero builds.
    rt.wall_start = Some(start - Duration::from_millis(400));
    covered_step(&mut rt);
    assert_eq!(BUILDS.get() - builds, 0, "still zero builds before 1.0 s");
    assert_eq!(rt.wake_deadline(), Some(due), "deadline stays pinned");

    // Once the 1.0 s interval elapses, covered_step builds once without drawing and updates the tree.
    rt.wall_start = Some(start - Duration::from_secs_f64(due + 0.05));
    covered_step(&mut rt);
    assert_eq!(BUILDS.get() - builds, 1, "one non-drawing build runs at the 1.0 s deadline");
    assert_eq!(rt.stats.commits, commits + 1, "one commit ran without drawing");
    assert_eq!(shown_text(&rt).as_deref(), Some("1 1"));
    assert_eq!(rt.wake_deadline(), None, "deadline disarms cleanly after catch-up (no spin)");
    let update = rt.a11y_update().expect("covered screen-reader refresh emits TreeUpdate");
    assert!(
        update.nodes.iter().any(|(_, n)| n.value() == Some("1 1") || n.label() == Some("1 1")),
        "a11y tree carries the poll-driven change while still covered"
    );

    // A follow-up clean wake does zero builds and arms no new deadline.
    rt.wall_start = Some(start - Duration::from_secs_f64(due + 1.5));
    covered_step(&mut rt);
    assert_eq!(BUILDS.get() - builds, 1, "no spin builds once clean");
    assert_eq!(rt.wake_deadline(), None);
}

/// With an active OS screen reader and even a frozen animation in flight at cover time, a burst
/// of rapid updates coalesces to one non-drawing build per 1.0 s interval and `update_paced`
/// flushes the resulting `TreeUpdate` immediately instead of deferring into `throttle::State::Defer`.
#[test]
fn a_covered_window_with_screen_reader_coalesces_burst_to_one_build_per_interval() {
    #[derive(Default)]
    struct AnimatedChat {
        x: f32,
        messages: u32,
    }
    fn anim_view(s: &AnimatedChat, _: &mut Cx<AnimatedChat>) -> El {
        BUILDS.set(BUILDS.get() + 1);
        crate::col()
            .child(el().key("mover").absolute(s.x, 0.0).size(10.0, 10.0))
            .child(text(format!("msg={}", s.messages)).key("msg"))
    }

    let mut rt = Runtime::new(
        AnimatedChat::default(),
        anim_view,
        (200.0, 80.0),
        Env { system_dark: true, scale: 1.0 },
    );
    let start = crate::time::now();
    rt.wall_start = Some(start);
    rt.frame(0.0);

    // Activate via AccessibilityLink so we exercise update_paced + throttle::State end-to-end.
    let mut link = crate::AccessibilityLink::new();
    let mut throttle = crate::a11y::throttle::State::default();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "AnimChat");
    assert!(link.update_paced(rt.core_mut(), &mut throttle, start).is_some(), "initial tree sent");
    rt.set_system_screen_reader(true);

    // Start a spring animation and cover the window while it is still in flight (`rt.animating == true`).
    rt.update(|s, tx| {
        s.x = 80.0;
        tx.motion(Spring::new(0.4, 0.0));
    });
    rt.frame(1.0 / 120.0);
    rt.frame(0.05);
    assert!(rt.animating, "animation must be in flight when covered");

    // Put throttle into State::Defer while visible motion runs.
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, start + Duration::from_millis(60)).is_none(),
        "visible motion defers non-urgent updates"
    );
    assert!(throttle.is_deferred(), "visible motion defers non-urgent updates");

    rt.set_live_visible(false);
    let (builds, commits) = (BUILDS.get(), rt.stats.commits);

    // Burst of 20 rapid updates within 400 ms (< 1.0 s): zero builds, deadline pinned to first arm.
    let mut pinned_due = None;
    for k in 1..=20u64 {
        rt.wall_start = Some(start - Duration::from_millis(100 + k * 20));
        rt.update(|s, _| s.messages += 1);
        covered_step(&mut rt);
        let due = rt.wake_deadline().expect("covered burst keeps 1.0 s deadline armed");
        match pinned_due {
            None => pinned_due = Some(due),
            Some(first) => assert_eq!(due, first, "burst must not push or reset the armed deadline"),
        }
    }
    assert_eq!(BUILDS.get() - builds, 0, "20 rapid covered updates produce zero immediate builds");
    assert_eq!(rt.stats.commits, commits, "zero commits during the burst");

    // At due (>= 1.0 s), exactly one build runs and update_paced flushes immediately despite frozen motion.
    let due = pinned_due.unwrap();
    rt.wall_start = Some(start - Duration::from_secs_f64(due + 0.05));
    covered_step(&mut rt);
    assert_eq!(BUILDS.get() - builds, 1, "burst coalesces to exactly one build at 1.0 s");
    assert_eq!(rt.stats.commits, commits + 1);
    assert_eq!(rt.wake_deadline(), None, "no trailing deadline after flush");

    let paced = link
        .update_paced(rt.core_mut(), &mut throttle, start + Duration::from_millis(200))
        .expect("frozen covered motion must not delay the 1 Hz covered TreeUpdate in throttle::State::Defer");
    assert!(
        paced.nodes.iter().any(|(_, n)| n.value() == Some("msg=20") || n.label() == Some("msg=20")),
        "paced TreeUpdate carries the coalesced burst state"
    );
    assert!(!throttle.is_deferred(), "covered turn does not leave throttle stuck in Defer");
}

/// Immediate covered-window exceptions (`Tx::focus`, assistive action, uncover), as well as
/// accessibility deactivation and screen-reader toggle-off, disarm any armed trailing 1.0 s deadline.
#[test]
fn a_covered_window_with_screen_reader_disarms_deadline_on_immediate_exceptions_and_uncover() {
    #[derive(Default)]
    struct ExApp {
        messages: u32,
        clicks: u32,
        ask_focus: bool,
    }
    fn ex_view(s: &ExApp, _: &mut Cx<ExApp>) -> El {
        BUILDS.set(BUILDS.get() + 1);
        crate::col()
            .child(text(format!("m={} c={}", s.messages, s.clicks)).key("status"))
            .child(
                el().key("btn")
                    .size(40.0, 20.0)
                    .focusable(true)
                    .role("button")
                    .label("Act")
                    .on_press(|s: &mut ExApp| s.clicks += 1),
            )
            .child(el().key("target").size(40.0, 20.0).focusable(true).label("Target"))
    }

    let mut rt = Runtime::new(
        ExApp::default(),
        ex_view,
        (200.0, 80.0),
        Env { system_dark: true, scale: 1.0 },
    );
    rt.poll = Some(|s, _, tx| {
        if s.ask_focus {
            s.ask_focus = false;
            tx.focus("target", true);
            return true;
        }
        false
    });
    let start = crate::time::now();
    rt.wall_start = Some(start);
    rt.frame(0.0);
    rt.a11y_activate("Ex");
    rt.set_system_screen_reader(true);
    assert!(rt.a11y_update().is_some());

    // 1. Tx::focus disarms the trailing 1.0 s deadline.
    rt.set_live_visible(false);
    rt.update(|s, _| s.messages += 1);
    covered_step(&mut rt);
    assert!(rt.wake_deadline().is_some(), "armed after dirty covered wake");
    let builds_before_focus = BUILDS.get();
    rt.state.ask_focus = true;
    covered_step(&mut rt);
    assert_eq!(BUILDS.get() - builds_before_focus, 1, "Tx::focus builds immediately");
    assert_eq!(rt.wake_deadline(), None, "Tx::focus disarms trailing 1.0 s deadline");

    // 2. Assistive action disarms the trailing 1.0 s deadline.
    rt.update(|s, _| s.messages += 1);
    covered_step(&mut rt);
    assert!(rt.wake_deadline().is_some(), "re-armed after next dirty covered wake");
    let builds_before_act = BUILDS.get();
    assert!(rt.accessibility_action("btn", rune_a11y::Action::Click, None));
    covered_step(&mut rt);
    assert_eq!(BUILDS.get() - builds_before_act, 1, "assistive action builds immediately");
    assert_eq!(rt.state.clicks, 1);
    assert_eq!(rt.wake_deadline(), None, "assistive action disarms trailing 1.0 s deadline");

    // 3. Uncovering disarms the trailing 1.0 s deadline and never resurrects it on re-cover.
    rt.update(|s, _| s.messages += 1);
    covered_step(&mut rt);
    let armed_due = rt.wake_deadline().expect("re-armed before uncover");
    rt.set_live_visible(true);
    assert!(
        rt.wake_deadline().is_none_or(|d| d < armed_due),
        "uncovering must immediately drop the trailing 1.0 s covered deadline"
    );
    rt.settle_all();
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.wake_deadline(), None, "clean after uncover frame");
    rt.set_live_visible(false);
    assert!(
        rt.wake_deadline().is_none_or(|d| d < armed_due),
        "re-covering clean window must not resurrect pre-uncover 1.0 s deadline"
    );
    covered_step(&mut rt);
    assert_eq!(rt.wake_deadline(), None, "re-covered clean window has no deadline after visibility poll");

    // 4. Screen-reader off and a11y_deactivate both disarm immediately.
    rt.update(|s, _| s.messages += 1);
    covered_step(&mut rt);
    assert!(rt.wake_deadline().is_some());
    rt.set_system_screen_reader(false);
    assert_eq!(rt.wake_deadline(), None, "turning off screen reader disarms deadline");

    rt.set_system_screen_reader(true);
    rt.update(|s, _| s.messages += 1);
    covered_step(&mut rt);
    assert!(rt.wake_deadline().is_some());
    rt.a11y_deactivate();
    assert_eq!(rt.wake_deadline(), None, "deactivating a11y disarms deadline");
}

/// Hiding an armed covered window (so subsequent wakes route through `hidden_wake` rather than
/// `covered_wake`) resets the covered screen-reader pacer immediately so `poll_wake_deadline`
/// never spins on a stale covered deadline.
#[test]
fn hiding_an_armed_covered_window_disarms_screen_reader_deadline_without_spin() {
    let mut rt = Runtime::new(Chat::default(), view, (200.0, 50.0), Env { system_dark: true, scale: 1.0 });
    let start = crate::time::now();
    rt.wall_start = Some(start);
    rt.frame(0.0);
    rt.a11y_activate("Chat");
    rt.set_system_screen_reader(true);
    assert!(rt.a11y_update().is_some());

    rt.set_live_visible(false);
    rt.update(|chat, _| chat.messages += 1);
    covered_step(&mut rt);
    let due = rt.wake_deadline().expect("dirty covered wake arms 1.0 s screen-reader deadline");

    // Window becomes hidden and its due timer runs `hidden_wake` instead of `covered_wake`:
    // the armed covered deadline must disarm immediately (no spin) without rebuilding the view.
    let builds = BUILDS.get();
    rt.wall_start = Some(start - Duration::from_secs_f64(due + 0.05));
    let _ = rt.hidden_wake();
    assert_eq!(BUILDS.get() - builds, 0, "hidden_wake does not build a hidden view");
    assert_eq!(
        rt.wake_deadline(),
        None,
        "hidden_wake disarms covered_a11y so hidden windows never spin on poll_wake_deadline"
    );
}

/// `set_live_visible(true)` itself resets `covered_a11y`, so uncovering and immediately
/// re-covering before any frame commit or accessibility sync cannot resurrect a stale deadline.
#[test]
fn uncover_then_immediate_recover_before_commit_does_not_resurrect_stale_deadline() {
    let mut rt = Runtime::new(Chat::default(), view, (200.0, 50.0), Env { system_dark: true, scale: 1.0 });
    let start = crate::time::now();
    rt.wall_start = Some(start);
    rt.frame(0.0);
    rt.a11y_activate("Chat");
    rt.set_system_screen_reader(true);
    assert!(rt.a11y_update().is_some());

    // Arm a covered deadline at t ~ 0.0 s -> due ~ 1.0 s.
    rt.set_live_visible(false);
    rt.update(|chat, _| chat.messages += 1);
    covered_step(&mut rt);
    let first_due = rt.wake_deadline().expect("dirty covered wake arms 1.0 s deadline");

    // Uncover and immediately re-cover at t ~ 0.4 s WITHOUT drawing, committing, or running a11y_turn.
    rt.wall_start = Some(start - Duration::from_millis(400));
    rt.set_live_visible(true);
    assert_eq!(rt.wake_deadline(), None, "set_live_visible(true) drops covered deadline at once");
    rt.set_live_visible(false);
    assert_eq!(
        rt.wake_deadline(),
        None,
        "re-covering before commit must not resurrect the pre-uncover covered deadline"
    );

    // Next dirty covered wake at t ~ 0.4 s arms a fresh deadline ~1.0 s from now (> first_due).
    covered_step(&mut rt);
    let fresh_due = rt.wake_deadline().expect("new covered wake arms a fresh 1.0 s deadline");
    assert!(
        fresh_due > first_due + 0.3,
        "re-armed deadline must count from re-cover (first_due={first_due}, fresh_due={fresh_due})"
    );
}

/// Regression test for #12918: a covered window whose host still draws settled updates (Windows
/// `CoveredDraw`) keeps `ImageCache` entries held only by the committed view alive across
/// repeated state changes instead of dropping and re-decoding them before each covered redraw.
#[test]
fn covered_window_that_draws_keeps_cached_images_across_state_changes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use crate::ImageCache;

    struct CountedRgba(Arc<AtomicUsize>);
    impl From<CountedRgba> for Arc<[u8]> {
        fn from(c: CountedRgba) -> Self {
            c.0.fetch_add(1, Ordering::SeqCst);
            Arc::from(vec![200u8; 4 * 4 * 4])
        }
    }

    struct Photo {
        cache: ImageCache,
        loads: Arc<AtomicUsize>,
        tick: u32,
        poll_bump: bool,
    }

    fn photo_view(s: &Photo, _: &mut Cx<Photo>) -> El {
        let img = s.cache.rgba_keyed([0x42; 32], 4, 4, CountedRgba(Arc::clone(&s.loads)));
        el()
            .key("root")
            .size(100.0, 100.0)
            .child(el().key("photo").size(32.0, 32.0).pixels(img.pixels()))
            .child(text(format!("{}", s.tick)).key("tick"))
    }

    let loads = Arc::new(AtomicUsize::new(0));
    let state = Photo {
        cache: ImageCache::new(Arc::new(|| {})),
        loads: Arc::clone(&loads),
        tick: 0,
        poll_bump: false,
    };
    let mut rt = Runtime::new(state, photo_view, (100.0, 100.0), Env { system_dark: true, scale: 1.0 });
    rt.poll = Some(|s, _, _| {
        if s.poll_bump {
            s.poll_bump = false;
            s.tick += 1;
            return true;
        }
        false
    });
    rt.frame(0.0);
    assert_eq!(loads.load(Ordering::SeqCst), 1, "initial visible frame loads once");

    // Default hidden/minimized behavior drops retained image handles immediately on state change.
    rt.set_live_visible(false);
    assert!(rt.core().drops_images_on_state_change());
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);
    assert_eq!(loads.load(Ordering::SeqCst), 2, "hidden update drops unpinned cached image");

    // While the host draws settled covered frames, repeated updates, retained updates, and polls
    // keep the committed view's image handle alive until the covered redraw reuses it.
    rt.set_live_visible(false);
    rt.core_mut().set_draws_while_covered(true);
    assert!(!rt.core().drops_images_on_state_change());
    for _ in 0..6 {
        rt.update(|s, _| s.tick += 1);
        rt.core_mut().settle_reveal();
        rt.frame(0.0);
    }
    assert_eq!(loads.load(Ordering::SeqCst), 2, "covered updates must not re-decode the image");

    rt.update_retained(|s, _| s.tick += 1);
    rt.frame(0.0);
    assert_eq!(loads.load(Ordering::SeqCst), 2, "covered update_retained must not re-decode");

    rt.state.poll_bump = true;
    covered_step(&mut rt);
    assert!(!rt.state.poll_bump, "covered_step ran poll");
    rt.frame(0.0);
    assert_eq!(loads.load(Ordering::SeqCst), 2, "covered poll must not re-decode");

    // Calling `set_live_visible` (e.g. hide, minimize, or close) clears `draws_while_covered`.
    rt.set_live_visible(false);
    assert!(rt.core().drops_images_on_state_change());
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);
    assert_eq!(loads.load(Ordering::SeqCst), 3, "hiding again resumes dropping images on update");
}
