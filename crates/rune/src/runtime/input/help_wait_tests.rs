use crate::{Cx, El, Env, HelpLook, Runtime, col, el};
use super::{Delays, Effect, Event, Over, OverRef, REST_SLOP, Target, TargetRef, Tip, step};

fn wide_row_view(_: &(), cx: &mut Cx<()>) -> El {
    cx.help_look(HelpLook::system(true).delay(0.5));
    col()
        .size(500.0, 200.0)
        .child(el().key("wide-row").size(400.0, 40.0).help("File row tooltip"))
}

#[test]
fn pointer_movement_inside_help_element_resets_wait_timer_until_rest() {
    let mut rt = Runtime::new((), wide_row_view, (500.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_move(20.0, 20.0);
    rt.frame(0.0);
    assert!(rt.help_tooltip().is_none());
    assert!((rt.wake_deadline().expect("initial wait armed") - 0.5).abs() < 1e-6);

    // Moving every 0.15 s across wide-row never lets the pointer rest for 0.50 s.
    for &x in &[80.0f32, 140.0, 200.0, 260.0] {
        assert!(rt.observe_pointer(x, 20.0), "movement past rest slop wakes a host that skips unchanged frames");
        rt.frame(0.15);
        assert!(rt.help_tooltip().is_none(), "tooltip must not open while pointer keeps moving (x={x}, clock={:.2})", rt.clock);
        let due = rt.wake_deadline().expect("wait deadline rescheduled");
        assert!((due - (rt.clock + 0.5)).abs() < 1e-6, "deadline {due} should track last move clock {:.2} + 0.5", rt.clock);
        assert!(rt.frame.wake_deadlines().is_empty(), "rescheduling must not accumulate stale frame wake deadlines");
    }

    // Rest at x = 260.0: still hidden just before 0.50 s, then opens right at 0.50 s.
    rt.frame(0.49);
    assert!(rt.help_tooltip().is_none(), "still hidden 0.49 s after last move");
    rt.frame(0.01);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("File row tooltip"));
}

#[test]
fn sub_deadzone_micro_jitter_does_not_starve_tooltip_while_slow_drift_resets_it() {
    let mut rt = Runtime::new((), wide_row_view, (500.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Bounded micro-jitter within REST_SLOP around (100, 20) does not reset the timer.
    rt.pointer_move(100.0, 20.0);
    rt.frame(0.0);
    for &(dx, dy) in &[(1.0f32, 0.0), (-1.0, 0.5), (0.5, -1.0), (1.4, 1.4), (0.0, 0.0)] {
        assert!((dx.hypot(dy)) <= REST_SLOP);
        assert!(!rt.observe_pointer(100.0 + dx, 20.0 + dy), "jitter ({dx}, {dy}) within REST_SLOP must not wake host");
        rt.frame(0.10);
    }
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("File row tooltip"), "jitter within REST_SLOP must still open at 0.50 s");

    // 2. Leave and re-enter, then drift slowly 1 pt per step past REST_SLOP: cumulative drift resets wait.
    rt.pointer_move(450.0, 150.0);
    rt.frame(0.5);
    assert!(rt.help_tooltip().is_none());

    rt.pointer_move(100.0, 20.0);
    rt.frame(0.01);
    let mut x = 100.0f32;
    for _ in 0..8 {
        x += 1.0;
        rt.pointer_move(x, 20.0);
        rt.frame(0.10);
    }
    assert!(rt.help_tooltip().is_none(), "steady 1 pt/step drift crossing REST_SLOP must keep resetting wait timer");
    rt.frame(0.50);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("File row tooltip"));
}

#[test]
fn open_tooltip_does_not_flicker_or_hide_on_intra_element_movement() {
    let mut rt = Runtime::new((), wide_row_view, (500.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_move(20.0, 20.0);
    rt.frame(0.01);
    rt.frame(0.50);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("File row tooltip"));

    // Large movements across the same element keep the open tooltip steady and quiet.
    for &x in &[80.0f32, 160.0, 240.0, 320.0] {
        assert!(!rt.observe_pointer(x, 20.0), "moving inside an already-open tooltip element needs no extra frame");
        rt.frame(0.10);
        assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("File row tooltip"), "open tooltip must stay shown at x={x}");
    }
}

#[test]
fn pointer_movement_reset_works_with_per_element_help_delay() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.help_look(HelpLook::system(true).delay(0.5));
        col()
            .size(500.0, 200.0)
            .child(el().key("slow").size(400.0, 40.0).help("Slow tip").help_delay(0.9))
            .child(el().key("fast").size(400.0, 40.0).help("Fast tip").help_delay(0.1))
            .child(el().key("zero").size(400.0, 40.0).help("Zero tip").help_delay(0.0))
    }

    let mut rt = Runtime::new((), view, (500.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Slow element (0.9 s): moving at 0.4 s pushes opening out to 0.4 + 0.9 = 1.3 s.
    rt.pointer_move(20.0, 20.0);
    rt.frame(0.0);
    rt.frame(0.4);
    assert!(rt.help_tooltip().is_none());
    rt.pointer_move(120.0, 20.0);
    rt.frame(0.0);
    assert!((rt.wake_deadline().expect("slow wake") - 1.3).abs() < 1e-6);
    rt.frame(0.89);
    assert!(rt.help_tooltip().is_none(), "slow element stays hidden 0.89 s after move");
    rt.frame(0.01);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Slow tip"));

    // Clear skip window, then test fast element (0.1 s): moving every 0.05 s delays opening.
    rt.pointer_move(450.0, 180.0);
    rt.frame(0.5);
    assert!(rt.help_tooltip().is_none());

    rt.pointer_move(20.0, 60.0);
    rt.frame(0.0);
    for &x in &[60.0f32, 100.0, 140.0] {
        rt.pointer_move(x, 60.0);
        rt.frame(0.05);
        assert!(rt.help_tooltip().is_none(), "fast 0.1 s element stays hidden while moving every 0.05 s");
    }
    rt.frame(0.10);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Fast tip"));

    // Zero delay opens immediately and stays open when moving across it.
    rt.pointer_move(450.0, 180.0);
    rt.frame(0.5);
    rt.pointer_move(20.0, 100.0);
    rt.frame(0.0);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Zero tip"));
    rt.pointer_move(200.0, 100.0);
    rt.frame(0.05);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Zero tip"));
}

#[test]
fn leaving_or_dismissing_waiting_tooltip_leaves_no_stale_wake_deadline() {
    let mut rt = Runtime::new((), wide_row_view, (500.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_move(20.0, 20.0);
    rt.frame(0.0);
    assert!(rt.wake_deadline().is_some());

    // Leaving the window clears the wake immediately.
    rt.pointer_leave();
    assert_eq!(rt.wake_deadline(), None, "pointer_leave clears waiting tooltip wake immediately");
    rt.frame(0.01);
    assert_eq!(rt.wake_deadline(), None);

    // Re-enter, then move off element: clears wake on next frame.
    rt.pointer_move(20.0, 20.0);
    rt.frame(0.01);
    assert!(rt.wake_deadline().is_some());
    rt.pointer_move(450.0, 150.0);
    rt.frame(0.01);
    assert_eq!(rt.wake_deadline(), None, "leaving help element leaves no stale wake");

    // Re-enter, then press a key (dismiss): clears wake immediately.
    rt.pointer_move(20.0, 20.0);
    rt.frame(0.01);
    assert!(rt.wake_deadline().is_some());
    rt.core_mut().dismiss_help();
    assert_eq!(rt.wake_deadline(), None, "dismissing a waiting tooltip leaves no stale wake");
}

#[test]
fn step_machine_emits_rescheduled_wake_only_past_rest_slop() {
    let target = Target { path: "row".into(), link: None };
    let delays = Delays { open: 0.5, skip: 0.3 };
    let mut tip = Tip::Idle;

    let eff: Vec<_> = step(&mut tip, Event::Frame { over: Over::Help(target.clone(), (10.0, 10.0)), now: 1.0 }, delays).into_iter().collect();
    assert_eq!(eff, [Effect::WakeAt(1.5)]);
    assert_eq!(tip, Tip::Waiting { target: target.clone(), since: 1.0, open: 0.5, at: (10.0, 10.0) });

    // Exactly at REST_SLOP stays anchored with no new wake.
    let eff = step(&mut tip, Event::Frame { over: Over::Help(target.clone(), (10.0 + REST_SLOP, 10.0)), now: 1.2 }, delays);
    assert!(eff.is_empty());
    assert_eq!(tip, Tip::Waiting { target: target.clone(), since: 1.0, open: 0.5, at: (10.0, 10.0) });

    // Past REST_SLOP resets since, updates anchor, and emits the new wake deadline.
    let eff: Vec<_> = step(&mut tip, Event::Frame { over: Over::Help(target.clone(), (10.0 + REST_SLOP + 0.5, 10.0)), now: 1.3 }, delays).into_iter().collect();
    assert_eq!(eff, [Effect::WakeAt(1.8)]);
    assert_eq!(tip, Tip::Waiting { target: target.clone(), since: 1.3, open: 0.5, at: (10.0 + REST_SLOP + 0.5, 10.0) });

    // Once open, movement emits no effects and keeps Tip::Open intact.
    let eff = step(&mut tip, Event::Frame { over: Over::Help(target.clone(), (10.0 + REST_SLOP + 0.5, 10.0)), now: 1.8 }, delays);
    assert!(eff.is_empty());
    assert_eq!(tip, Tip::Open { target: target.clone(), since: 1.8 });
    let eff = step(&mut tip, Event::Frame { over: Over::Help(target.clone(), (200.0, 10.0)), now: 1.9 }, delays);
    assert!(eff.is_empty());
    assert_eq!(tip, Tip::Open { target, since: 1.8 });
}

fn scrolling_rows_view(_: &(), cx: &mut Cx<()>) -> El {
    cx.help_look(HelpLook::system(true).delay(0.5).fade(0.12, 0.2, 0.96));
    let rows = (0..20).map(|i| el().key(format!("row-{i}")).w_full().h(20.0).help(format!("Row {i}")));
    col().size(300.0, 100.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(col().w_full().children(rows))
}

/// Opens row 1's tooltip in `scrolling_rows_view`.
fn open_row_tooltip() -> Runtime<()> {
    let mut rt = Runtime::new((), scrolling_rows_view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(50.0, 30.0);
    rt.frame(0.01);
    rt.frame(0.5);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Row 1"));
    rt
}

#[test]
fn a_scroll_hides_the_tooltip_at_once_while_a_press_or_key_fades_it_out() {
    // A key fades the tooltip out where it was.
    let mut rt = open_row_tooltip();
    rt.core_mut().dismiss_help();
    assert!(rt.help_tooltip().is_none());
    assert!(rt.core().pointer.help.leaving.is_some(), "a key or press fades the tooltip out");

    // A scroll moves its row away: the tooltip goes at once, with nothing left fading in place.
    let mut rt = open_row_tooltip();
    rt.wheel(50.0, 30.0, -40.0);
    assert!(rt.help_tooltip().is_none());
    assert!(rt.core().pointer.help.leaving.is_none(), "a scroll leaves no tooltip fading where its row was");
    rt.frame(1.0 / 120.0);
    assert!(rt.help_tooltip().is_none(), "rows sliding under the pointer open no tooltip mid-scroll");
    assert!(rt.core().pointer.help.leaving.is_none());

    // A tooltip already fading out from a key goes too when a scroll follows.
    let mut rt = open_row_tooltip();
    rt.core_mut().dismiss_help();
    rt.frame(1.0 / 120.0);
    assert!(rt.core().pointer.help.leaving.is_some());
    rt.wheel(50.0, 30.0, -40.0);
    rt.frame(1.0 / 120.0);
    assert!(rt.core().pointer.help.leaving.is_none(), "a scroll drops a tooltip still fading out");
}

#[test]
fn target_matches_and_over_ref_into_owned_preserve_paths_and_links() {
    let node_target = Target { path: "root/row".into(), link: None };
    let link0 = Target { path: "root/row".into(), link: Some(0) };
    let link1 = Target { path: "root/row".into(), link: Some(1) };

    let node_ref = TargetRef::from_target(&node_target);
    let link0_ref = TargetRef::from_target(&link0);
    let link1_ref = TargetRef::from_target(&link1);

    assert!(node_target.matches(node_ref));
    assert!(!node_target.matches(link0_ref));
    assert!(link0.matches(link0_ref));
    assert!(!link0.matches(link1_ref));
    let other = crate::runtime::types::NodePath::from("root/other");
    assert!(!link0.matches(TargetRef { path: &other, link: Some(0) }));

    assert_eq!(OverRef::Away.into_owned(), Over::Away);
    assert_eq!(OverRef::Nothing.into_owned(), Over::Nothing);
    assert_eq!(OverRef::Help(link0_ref, (12.0, 24.0)).into_owned(), Over::Help(link0.clone(), (12.0, 24.0)));
    assert_eq!(OverRef::Covered(node_ref).into_owned(), Over::Covered(node_target.clone()));
    assert_eq!(OverRef::Focused(link1_ref).into_owned(), Over::Focused(link1.clone()));
    assert_eq!(OverRef::Forced(node_ref).into_owned(), Over::Forced(node_target));
}

#[test]
fn help_changes_and_over_ref_match_element_link_forced_and_suppressed_transitions() {
    #[derive(Default)]
    struct State {
        forced: bool,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.help_look(HelpLook::system(true).delay(0.5));
        let links = crate::text("alpha beta plain")
            .key("links")
            .font(crate::TextStyle::new(14.0, 400.0).lh(20.0))
            .link(crate::Link::new(0..5, "a").help("Alpha tip"))
            .link(crate::Link::new(6..10, "b").help("Beta tip"))
            .link(crate::Link::new(11..16, "plain"))
            .on_link(|_: &mut State, _, _| {});
        col()
            .size(400.0, 200.0)
            .child(el().key("row-a").size(160.0, 30.0).help("Row A tip").help_open(s.forced))
            .child(el().key("row-b").size(160.0, 30.0).help("Row B tip"))
            .child(links)
    }

    let mut rt = Runtime::new(State::default(), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Idle pointer over empty space: OverRef::Nothing and no help change.
    assert!(!rt.observe_pointer(350.0, 180.0));
    assert_eq!(rt.core().help_over_ref().0, OverRef::Nothing);
    assert!(!rt.core().help_changes());

    // Enter row-a: help_changes detects the transition into Waiting; settling opens tooltip.
    assert!(rt.observe_pointer(40.0, 15.0));
    assert!(matches!(rt.core().help_over_ref().0, OverRef::Help(t, _) if t.path.ends_with("row-a") && t.link.is_none()));
    assert!(rt.core().help_changes());
    rt.frame(0.01);
    assert!(!rt.core().help_changes());
    rt.frame(0.50);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Row A tip"));
    assert!(!rt.observe_pointer(60.0, 15.0), "staying inside open row-a keeps help_changes quiet");

    // Dismissing suppresses row-a; staying on row-a stays quiet, switching to row-b wakes.
    rt.core_mut().dismiss_help();
    assert!(!rt.core().help_changes());
    assert!(rt.observe_pointer(40.0, 45.0), "moving from suppressed row-a to row-b changes help target");
    assert!(matches!(rt.core().help_over_ref().0, OverRef::Help(t, _) if t.path.ends_with("row-b") && t.link.is_none()));
    rt.frame(0.01);
    rt.frame(0.50);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Row B tip"));

    // Link targets on the same text node carry distinct link indices in OverRef / help_changes.
    let links_i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("links")).expect("links node");
    let boxes = rt.link_boxes(links_i, rt.drawn_box(links_i));
    let box_for = |idx: usize| boxes.iter().find(|&&(k, _)| k == idx).expect("link box").1;
    let a = box_for(0);
    let b = box_for(1);
    let plain = box_for(2);

    let (ax, ay) = ((a[0] + a[2]) * 0.5, (a[1] + a[3]) * 0.5);
    assert!(rt.observe_pointer(ax, ay), "entering link 0 wakes help");
    assert!(matches!(rt.core().help_over_ref().0, OverRef::Help(t, _) if t.link == Some(0)));
    assert!(rt.core().help_changes());
    rt.frame(0.01);
    rt.frame(0.50);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Alpha tip"));
    assert!(!rt.core().help_changes());

    let (bx, by) = ((b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5);
    assert!(rt.observe_pointer(bx, by), "switching from link 0 to link 1 on same node wakes help");
    assert!(matches!(rt.core().help_over_ref().0, OverRef::Help(t, _) if t.link == Some(1)));
    assert!(rt.core().help_changes());
    rt.frame(0.01);
    rt.frame(0.50);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Beta tip"));

    let (px, py) = ((plain[0] + plain[2]) * 0.5, (plain[1] + plain[3]) * 0.5);
    assert!(rt.observe_pointer(px, py), "moving onto a link without help clears the tooltip target");
    assert_eq!(rt.core().help_over_ref().0, OverRef::Nothing);
    assert!(rt.core().help_changes());
    rt.frame(0.01);
    assert!(rt.help_tooltip().is_none());

    // Forced help (`help_open(true)`) reports OverRef::Forced and settles quietly once open.
    rt.update(|s, _| s.forced = true);
    rt.frame(0.01);
    assert!(matches!(rt.core().help_over_ref().0, OverRef::Forced(t) if t.path.ends_with("row-a") && t.link.is_none()));
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Row A tip"));
    assert!(!rt.core().help_changes());
}

#[test]
fn scaled_tooltip_fade_uses_outline_emit_and_motion_wake_without_poll_timer_or_atlas_churn() {
    use crate::text::outline::{Emit, Support};
    use crate::FontSmoothing;

    #[derive(Clone, Copy)]
    struct Cfg {
        reduced: bool,
        time_scale: f32,
    }

    fn fading_view(c: &Cfg, cx: &mut Cx<Cfg>) -> El {
        cx.reduced_motion(c.reduced);
        cx.time_scale(c.time_scale);
        cx.help_look(HelpLook::system(true).delay(0.5).fade(0.15, 0.15, 0.96));
        col()
            .size(400.0, 200.0)
            .child(el().key("btn").size(160.0, 32.0).help("Fade outline tooltip"))
    }

    let mut rt = Runtime::new(
        Cfg { reduced: false, time_scale: 1.0 },
        fading_view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    rt.text.atlas.outlines.set_support(Support::Drawn);
    assert!(rt.text.draws_outlines(), "WindfoilChromium + Support::Drawn must draw outlines");
    rt.frame(0.0);

    // Rest on the button past the 0.5 s delay so the tooltip starts its scaled fade-in.
    rt.pointer_move(40.0, 16.0);
    rt.frame(0.01);
    rt.frame(0.50);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Fade outline tooltip"));

    let atlas_before_fade = rt.text.atlas.rasterized();
    let commits_before_fade = rt.commit.commits;
    let build_gen_before_fade = rt.tree.build_gen;
    let skips_before_fade = rt.core().idle_skip_counts().0;

    // Mid fade-in frames (scale in 0.96..1.0): outline glyphs only, zero glyph_atlas churn,
    // zero view commits, zero full-tree build() passes (overlay-only idle redraw), and
    // motion-only wakes (no Duration::ZERO poll timer).
    for step in 1..=8u64 {
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.text.emit(), Emit::Atlas, "step {step}: draw_tip_text must restore Emit");
        let glyphs: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).collect();
        assert!(!glyphs.is_empty(), "step {step}: fading tooltip must emit glyphs");
        assert!(
            glyphs.iter().all(|g| g.radii[3] > 0.0),
            "step {step}: scaled tooltip fade (k != 1.0) must emit outline glyphs",
        );
        assert_eq!(
            rt.text.atlas.rasterized(),
            atlas_before_fade,
            "step {step}: scaled tooltip fade must not allocate single-use glyph_atlas masks",
        );
        assert_eq!(
            rt.commit.commits, commits_before_fade,
            "step {step}: tooltip fade must not trigger app view commits",
        );
        assert_eq!(
            rt.tree.build_gen, build_gen_before_fade,
            "step {step}: quiet tooltip fade must take overlay-only path without full-tree build()",
        );
        assert_eq!(
            rt.core().idle_skip_counts().0,
            skips_before_fade + step,
            "step {step}: quiet tooltip fade must count as an idle-skipped build",
        );
        assert!(
            rt.frame.wake_deadlines().is_empty(),
            "step {step}: tooltip fade must not insert unkeyed Duration::ZERO poll timers",
        );
        assert_eq!(
            rt.core().poll_wake_deadline(),
            None,
            "step {step}: tooltip fade must keep poll_wake_deadline clear",
        );
        let motion_due = rt
            .core()
            .motion
            .loop_wake()
            .map(|w| w.0)
            .unwrap_or_else(|| panic!("step {step}: active tooltip fade must arm motion wake"));
        assert!(
            motion_due > rt.clock && motion_due <= rt.clock + crate::frame::clock::RESUME_STEP + 1e-6,
            "step {step}: tooltip fade wake {motion_due} must stay bounded to one frame step",
        );
        assert_eq!(rt.wake_deadline(), Some(motion_due));
    }

    // Finish fade-in: k == 1.0 lands on crisp atlas masks (still via overlay-only redraw) and clears all wakes.
    for _ in 0..5 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.tree.build_gen, build_gen_before_fade, "fade-in landing must stay overlay-only");
    let settled_glyphs: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).collect();
    assert!(!settled_glyphs.is_empty());
    assert!(
        settled_glyphs.iter().all(|g| g.radii[3] == 0.0),
        "settled tooltip (k == 1.0) must land back on Emit::Atlas masks",
    );
    assert_eq!(rt.core().poll_wake_deadline(), None);
    assert_eq!(rt.core().motion.loop_wake(), None);
    assert_eq!(rt.wake_deadline(), None);

    // Dismiss to start scaled fade-out: outline glyphs only, zero atlas churn, no poll wake,
    // and subsequent fade-out ticks stay on the overlay-only path without full-tree build().
    let atlas_before_out = rt.text.atlas.rasterized();
    let commits_before_out = rt.commit.commits;
    rt.core_mut().dismiss_help();
    rt.frame(0.05);
    let out_glyphs: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).collect();
    assert!(!out_glyphs.is_empty(), "fading-out tooltip must still emit glyphs");
    assert!(
        out_glyphs.iter().all(|g| g.radii[3] > 0.0),
        "scaled tooltip fade-out (k != 1.0) must emit outline glyphs",
    );
    assert_eq!(rt.text.atlas.rasterized(), atlas_before_out);
    assert_eq!(rt.commit.commits, commits_before_out);
    assert!(rt.frame.wake_deadlines().is_empty());
    assert_eq!(rt.core().poll_wake_deadline(), None);
    assert!(rt.core().motion.loop_wake().is_some());

    let build_gen_out = rt.tree.build_gen;
    let skips_out = rt.core().idle_skip_counts().0;
    rt.frame(0.04);
    assert_eq!(rt.tree.build_gen, build_gen_out, "fade-out tick must skip full-tree build()");
    assert!(rt.core().idle_skip_counts().0 > skips_out);
    assert_eq!(rt.text.atlas.rasterized(), atlas_before_out);
    assert!(rt.core().motion.loop_wake().is_some());

    // Finish fade-out: overlay-only redraw clears leaving tooltip and disarms all wakes.
    rt.frame(0.20);
    assert_eq!(rt.tree.build_gen, build_gen_out, "fade-out completion must stay overlay-only");
    assert_eq!(rt.wake_deadline(), None);
    assert!(!rt.core().tooltip_waiting());

    // Paused animation time (`time_scale == 0.0`): tooltip fade advances on runtime clock and
    // must NOT discard its motion wake.
    let mut paused = Runtime::new(
        Cfg { reduced: false, time_scale: 0.0 },
        fading_view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    paused.set_font_smoothing(FontSmoothing::WindfoilChromium);
    paused.text.atlas.outlines.set_support(Support::Drawn);
    paused.frame(0.0);
    paused.pointer_move(40.0, 16.0);
    paused.frame(0.01);
    paused.frame(0.50);
    assert_eq!(paused.help_tooltip().map(|(t, _)| t), Some("Fade outline tooltip"));
    assert_eq!(paused.core().poll_wake_deadline(), None);
    assert!(
        paused.core().motion.loop_wake().is_some(),
        "tooltip fade wake must survive time_scale == 0.0",
    );
    assert!(paused.wake_deadline().is_some());
    paused.frame(0.20);
    assert_eq!(paused.wake_deadline(), None, "tooltip fade settles cleanly under time_scale == 0.0");

    // Reduced motion: opens at full scale with zero fade wakes armed.
    let mut reduced = Runtime::new(
        Cfg { reduced: true, time_scale: 1.0 },
        fading_view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    reduced.set_font_smoothing(FontSmoothing::WindfoilChromium);
    reduced.text.atlas.outlines.set_support(Support::Drawn);
    reduced.frame(0.0);
    reduced.pointer_move(40.0, 16.0);
    reduced.frame(0.01);
    reduced.frame(0.50);
    assert_eq!(reduced.help_tooltip().map(|(t, _)| t), Some("Fade outline tooltip"));
    assert_eq!(reduced.wake_deadline(), None, "reduced motion must not arm tooltip fade wakes");
    assert!(!reduced.core().tooltip_waiting());
}

#[test]
fn tooltip_fading_cross_fade_focus_time_scale_and_reduced_motion_advance_digest_without_stale_wakes() {
    use crate::{Key, KeyEvent, Mods};

    // 1. Skip-delay cross-fade (A -> B with constant instances.len()): overlay-only ticks advance
    //    paint_count() & instances_digest_key() while keeping build_gen constant and clearing all wakes.
    fn cross_view(_: &(), cx: &mut Cx<()>) -> El {
        cx.help_look(HelpLook::system(false).delay(0.5).skip_delay(0.5).fade(0.1, 0.1, 1.0));
        col()
            .size(400.0, 200.0)
            .child(el().key("a").size(160.0, 32.0).help("Alpha tip"))
            .child(el().key("b").size(160.0, 32.0).help("Bravo tip"))
    }

    let mut cross = Runtime::new((), cross_view, (400.0, 200.0), Env::new(false, 1.0));
    cross.frame(0.0);
    cross.pointer_move(40.0, 16.0);
    cross.frame(0.01);
    cross.frame(0.50);
    assert_eq!(cross.help_tooltip().map(|(t, _)| t), Some("Alpha tip"));
    cross.frame(0.12);
    assert!(!cross.core().tooltip_fading());
    assert_eq!(cross.core().motion.loop_wake(), None);

    // Move to B within skip_delay: A starts fading out under B fading in.
    cross.pointer_move(40.0, 48.0);
    assert!(!cross.frame(1.0 / 60.0));
    assert_eq!(cross.help_tooltip().map(|(t, _)| t), Some("Bravo tip"));
    assert!(cross.core().tooltip_fading(), "skip-delay cross-fade must report tooltip_fading()");

    let cross_len = cross.instances.len();
    let cross_build_gen = cross.tree.build_gen;
    let mut prev_key = cross.core().instances_digest_key();
    for step in 1..=4u64 {
        let paint_before = cross.core().paint_count();
        assert!(!cross.frame(1.0 / 120.0));
        assert_eq!(cross.instances.len(), cross_len, "step {step}: cross-fade keeps constant instances.len()");
        assert_eq!(cross.tree.build_gen, cross_build_gen, "step {step}: cross-fade stays overlay-only");
        assert_eq!(cross.core().paint_count(), paint_before + 1);
        let key = cross.core().instances_digest_key();
        assert_ne!(key, prev_key, "step {step}: cross-fade must advance instances_digest_key()");
        prev_key = key;
        assert!(cross.core().tooltip_fading());
    }
    cross.frame(0.08);
    assert_eq!(cross.tree.build_gen, cross_build_gen);
    assert!(!cross.core().tooltip_fading());
    assert_eq!(cross.core().motion.loop_wake(), None, "settled cross-fade leaves zero stale loop_wake");
    assert_eq!(cross.wake_deadline(), None);

    // 2. Keyboard focus (`HelpLook::on_focus(true)`) opens with fade, advances paint_count(), and settles cleanly.
    fn focus_view(_: &(), cx: &mut Cx<()>) -> El {
        cx.help_look(HelpLook::system(false).on_focus(true).fade(0.1, 0.1, 1.0));
        el().w_full().h_full().child(
            el().key("save")
                .size(80.0, 28.0)
                .focusable(true)
                .help("Save document"),
        )
    }

    let mut focused = Runtime::new((), focus_view, (320.0, 200.0), Env::new(false, 1.0));
    focused.frame(0.0);
    focused.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    assert!(!focused.frame(1.0 / 60.0));
    assert_eq!(focused.help_tooltip().map(|(t, _)| t), Some("Save document"));
    assert!(focused.core().tooltip_fading(), "on_focus(true) tooltip fade must report tooltip_fading()");

    let focus_build_gen = focused.tree.build_gen;
    let focus_paint0 = focused.core().paint_count();
    let focus_key0 = focused.core().instances_digest_key();
    assert!(!focused.frame(1.0 / 120.0));
    assert_eq!(focused.tree.build_gen, focus_build_gen);
    assert_eq!(focused.core().paint_count(), focus_paint0 + 1);
    assert_ne!(focused.core().instances_digest_key(), focus_key0);
    assert!(focused.core().tooltip_fading());

    assert!(!focused.frame(0.11));
    assert_eq!(focused.tree.build_gen, focus_build_gen);
    assert!(!focused.core().tooltip_fading());
    assert_eq!(focused.core().motion.loop_wake(), None);
    assert_eq!(focused.wake_deadline(), None);

    // 3. `Cx::time_scale(0.0)` still fades on the runtime clock, reports tooltip_fading(), and clears wakes on settle.
    fn paused_view(_: &(), cx: &mut Cx<()>) -> El {
        cx.time_scale(0.0);
        cx.help_look(HelpLook::system(false).delay(0.5).fade(0.1, 0.1, 1.0));
        col()
            .size(320.0, 160.0)
            .child(el().key("btn").size(120.0, 32.0).help("Paused time tooltip"))
    }

    let mut paused = Runtime::new((), paused_view, (320.0, 160.0), Env::new(false, 1.0));
    paused.frame(0.0);
    paused.pointer_move(40.0, 16.0);
    paused.frame(0.01);
    assert!(!paused.frame(0.50));
    assert_eq!(paused.help_tooltip().map(|(t, _)| t), Some("Paused time tooltip"));
    assert!(paused.core().tooltip_fading(), "tooltip_fading() stays true under time_scale(0.0)");
    assert!(paused.core().motion.loop_wake().is_some());

    let paused_build_gen = paused.tree.build_gen;
    let paused_paint0 = paused.core().paint_count();
    assert!(!paused.frame(1.0 / 120.0));
    assert_eq!(paused.tree.build_gen, paused_build_gen);
    assert_eq!(paused.core().paint_count(), paused_paint0 + 1);
    assert!(paused.core().tooltip_fading());

    assert!(!paused.frame(0.11));
    assert_eq!(paused.tree.build_gen, paused_build_gen);
    assert!(!paused.core().tooltip_fading());
    assert_eq!(paused.core().motion.loop_wake(), None);
    assert_eq!(paused.wake_deadline(), None);

    // 4. Toggling `reduced_motion(true)` mid-fade clears tooltip_fading() and leaves zero stale loop_wake.
    fn toggle_view(reduced: &bool, cx: &mut Cx<bool>) -> El {
        cx.reduced_motion(*reduced);
        cx.help_look(HelpLook::system(false).delay(0.5).fade(0.1, 0.1, 1.0));
        col()
            .size(320.0, 160.0)
            .child(el().key("btn").size(120.0, 32.0).help("Reduced motion tooltip"))
    }

    let mut toggled = Runtime::new(false, toggle_view, (320.0, 160.0), Env::new(false, 1.0));
    toggled.frame(0.0);
    toggled.pointer_move(40.0, 16.0);
    toggled.frame(0.01);
    toggled.frame(0.50);
    assert!(toggled.core().tooltip_fading());
    assert!(toggled.core().motion.loop_wake().is_some());

    toggled.state = true;
    toggled.invalidate();
    toggled.frame(1.0 / 60.0);
    assert!(!toggled.core().tooltip_fading(), "reduced_motion(true) must clear tooltip_fading()");
    assert_eq!(toggled.core().motion.loop_wake(), None, "reduced_motion(true) must leave zero stale loop_wake");
    assert_eq!(toggled.wake_deadline(), None);
}

#[test]
fn help_target_ref_shares_node_path_and_native_regions_reuse_capacity() {
    use crate::runtime::types::NodePath;

    // 1. TargetRef::into_owned and OverRef::into_owned clone the shared NodePath without reallocating.
    let src = NodePath::from("root/item");
    let ptr = src.as_str().as_ptr();
    let tref = TargetRef { path: &src, link: Some(2) };
    let owned = tref.into_owned();
    assert_eq!(owned.path.as_str().as_ptr(), ptr);
    assert_eq!(src.strong_count(), 2);
    assert_eq!(owned.link, Some(2));
    assert!(owned.matches(tref));
    assert_eq!(TargetRef::from_target(&owned).path.as_str().as_ptr(), ptr);
    drop(owned);
    assert_eq!(src.strong_count(), 1);
    assert!(matches!(
        &OverRef::Help(tref, (4.0, 8.0)).into_owned(),
        Over::Help(t, pos) if t.path.as_str().as_ptr() == ptr && *pos == (4.0, 8.0)
    ));

    // 2. Live tooltip lookup and Tip state share Node::path across Waiting and Open.
    let mut rt = Runtime::new((), wide_row_view, (500.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let row_ptr = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("wide-row"))
        .expect("wide-row node")
        .path
        .as_str()
        .as_ptr();
    rt.pointer_move(20.0, 20.0);
    assert!(matches!(
        rt.core().help_over_ref().0,
        OverRef::Help(t, _) if t.path.as_str().as_ptr() == row_ptr && t.link.is_none()
    ));
    rt.frame(0.01);
    assert_eq!(
        rt.core().pointer.help.state.target().map(|t| t.path.as_str().as_ptr()),
        Some(row_ptr)
    );
    rt.frame(0.50);
    assert!(matches!(
        &rt.core().pointer.help.state,
        Tip::Open { target, .. } if target.path.as_str().as_ptr() == row_ptr
    ));

    // 3. Native update_help reuses regions capacity across frames and preserves multi-occluder cuts.
    fn native_view(cover: &u8, _: &mut Cx<u8>) -> El {
        let mut root = el()
            .w_full()
            .h_full()
            .child(el().key("box").size(100.0, 100.0).pin(Some(0.0), Some(0.0), None, None).help("Box"));
        if *cover == 1 || *cover == 2 {
            root = root.child(
                el().key("hole").size(20.0, 20.0).pin(Some(40.0), Some(40.0), None, None).on_press(|_: &mut u8| {}),
            );
        }
        if *cover == 2 {
            root = root.child(
                el().key("strip").size(100.0, 40.0).pin(Some(0.0), Some(0.0), None, None).on_press(|_: &mut u8| {}),
            );
        }
        if *cover == 3 {
            root = root.child(
                el().key("full").size(100.0, 100.0).pin(Some(0.0), Some(0.0), None, None).on_press(|_: &mut u8| {}),
            );
        }
        root
    }

    let mut native = Runtime::new(1u8, native_view, (200.0, 200.0), Env::new(true, 1.0));
    native.pointer.help.native = true;
    native.frame(0.0);
    let rects = |r: &Runtime<u8>| r.help_regions().iter().map(|(b, _)| *b).collect::<Vec<_>>();
    assert_eq!(rects(&native).len(), 4);
    let cap = native.core().pointer.help.regions.capacity();
    let buf_ptr = native.core().pointer.help.regions.as_ptr();
    assert!(cap >= 4);

    native.update(|c, _| *c = 2);
    native.frame(0.016);
    assert_eq!(
        rects(&native),
        [[0.0, 60.0, 100.0, 100.0], [0.0, 40.0, 40.0, 60.0], [60.0, 40.0, 100.0, 60.0]]
    );
    assert_eq!(native.core().pointer.help.regions.capacity(), cap);
    assert_eq!(native.core().pointer.help.regions.as_ptr(), buf_ptr);

    native.update(|c, _| *c = 0);
    native.frame(0.016);
    assert_eq!(rects(&native), [[0.0, 0.0, 100.0, 100.0]]);
    assert_eq!(native.core().pointer.help.regions.capacity(), cap);
    assert_eq!(native.core().pointer.help.regions.as_ptr(), buf_ptr);

    native.update(|c, _| *c = 3);
    native.frame(0.016);
    assert!(native.help_regions().is_empty());
    assert_eq!(native.core().pointer.help.regions.capacity(), cap);
    assert_eq!(native.core().pointer.help.regions.as_ptr(), buf_ptr);
}

#[test]
fn tooltip_fade_and_unoccluded_reuse_buffers_and_match_pose() {
    fn tip_view(label: &String, cx: &mut Cx<String>) -> El {
        cx.help_look(HelpLook::system(true).delay(0.5).fade(0.12, 0.2, 0.96));
        col()
            .size(200.0, 100.0)
            .child(el().key("btn").size(100.0, 40.0).help(label.clone()))
    }

    let mut rt = Runtime::new(
        String::from("Longer tooltip label"),
        tip_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_move(20.0, 20.0);
    rt.frame(0.01);
    rt.frame(0.5);
    let (drawn_ptr, drawn_cap) = {
        let d = rt.core().pointer.help.drawn.as_ref().expect("drawn");
        (d.text.as_ptr(), d.text.capacity())
    };
    let (tip_ptr, tip_cap) = {
        let (t, _) = rt.core().pointer.help.tip.as_ref().expect("tip");
        (t.as_ptr(), t.capacity())
    };
    assert!(drawn_cap >= "Longer tooltip label".len());
    assert!(tip_cap >= "Longer tooltip label".len());

    // Fade-in frames with unchanged text reuse both `Drawn::text` and `tip` allocations.
    for _ in 0..3 {
        rt.frame(1.0 / 120.0);
        let d = rt.core().pointer.help.drawn.as_ref().expect("drawn");
        let (t, _) = rt.core().pointer.help.tip.as_ref().expect("tip");
        assert_eq!(
            (d.text.as_str(), d.text.as_ptr(), d.text.capacity()),
            ("Longer tooltip label", drawn_ptr, drawn_cap)
        );
        assert_eq!(
            (t.as_str(), t.as_ptr(), t.capacity()),
            ("Longer tooltip label", tip_ptr, tip_cap)
        );
    }

    // `draw_tooltip_pose` matches `draw_tooltip` with overridden alpha and scale without cloning.
    let sample = rt.core().pointer.help.drawn.clone().expect("drawn");
    let mut pose_rt = Runtime::new(
        String::from("Pose"),
        tip_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    pose_rt.frame(0.0);
    let start_a = pose_rt.instances.len();
    let box_pose = pose_rt.core_mut().draw_tooltip_pose(&sample, 0.45, 0.97);
    let inst_pose = pose_rt.core_mut().instances.split_off(start_a);
    let start_b = pose_rt.instances.len();
    let box_direct = pose_rt.core_mut().draw_tooltip(&super::Drawn {
        alpha: 0.45,
        scale: 0.97,
        ..sample
    });
    let inst_direct = pose_rt.core_mut().instances.split_off(start_b);
    assert_eq!(box_pose, box_direct);
    assert!(!inst_pose.is_empty());
    assert_eq!(inst_pose.len(), inst_direct.len());
    assert!(
        inst_pose
            .iter()
            .zip(&inst_direct)
            .all(|(a, b)| a.rect == b.rect && a.fill == b.fill && a.border == b.border)
    );

    // Updating the open tooltip to shorter text keeps the backing allocations and capacity.
    rt.update(|label, _| *label = "Short".into());
    rt.frame(1.0 / 120.0);
    let d = rt.core().pointer.help.drawn.as_ref().expect("drawn");
    let (t, _) = rt.core().pointer.help.tip.as_ref().expect("tip");
    assert_eq!(
        (d.text.as_str(), d.text.as_ptr(), d.text.capacity()),
        ("Short", drawn_ptr, drawn_cap)
    );
    assert_eq!(
        (t.as_str(), t.as_ptr(), t.capacity()),
        ("Short", tip_ptr, tip_cap)
    );

    // Fade-out keeps `leaving`'s `Drawn` buffer and base pose intact across frames.
    rt.core_mut().dismiss_help();
    let (leave_ptr, leave_alpha, leave_scale) = {
        let (d, _) = rt.core().pointer.help.leaving.as_ref().expect("leaving");
        (d.text.as_ptr(), d.alpha, d.scale)
    };
    assert_eq!(leave_ptr, drawn_ptr);
    assert!(rt.help_tooltip().is_none());
    rt.frame(0.05);
    let (d, _) = rt.core().pointer.help.leaving.as_ref().expect("still leaving");
    assert_eq!(
        (d.text.as_ptr(), d.alpha, d.scale),
        (leave_ptr, leave_alpha, leave_scale)
    );
    assert!(rt.help_tooltip().is_none());
    assert!(rt.core().pointer.help.drawn.is_none());

    // Native `update_help` handles single-rect keycap strings and spills past 8 unoccluded rects.
    fn native_grid_view(split: &bool, _: &mut Cx<bool>) -> El {
        let label = if *split {
            "Grid".to_owned()
        } else {
            format!("Save{}S", crate::el::HELP_KEY)
        };
        let mut root = el().w_full().h_full().child(
            el().key("box")
                .size(100.0, 100.0)
                .pin(Some(0.0), Some(0.0), None, None)
                .help(label),
        );
        if *split {
            for (key, x, y, w, h) in [
                ("h1", 0.0, 20.0, 100.0, 10.0),
                ("h2", 0.0, 60.0, 100.0, 10.0),
                ("v1", 20.0, 0.0, 10.0, 100.0),
                ("v2", 60.0, 0.0, 10.0, 100.0),
            ] {
                root = root.child(
                    el().key(key)
                        .size(w, h)
                        .pin(Some(x), Some(y), None, None)
                        .on_press(|_: &mut bool| {}),
                );
            }
        }
        root
    }

    let mut native = Runtime::new(false, native_grid_view, (200.0, 200.0), Env::new(true, 1.0));
    native.pointer.help.native = true;
    native.frame(0.0);
    assert_eq!(native.help_regions().len(), 1);
    assert_eq!(
        native.help_regions()[0],
        ([0.0, 0.0, 100.0, 100.0], String::from("Save S"))
    );

    native.update(|split, _| *split = true);
    native.frame(0.016);
    assert_eq!(native.help_regions().len(), 9);
    assert!(native.help_regions().iter().all(|(_, text)| text == "Grid"));
    let area: f32 = native
        .help_regions()
        .iter()
        .map(|(r, _)| (r[2] - r[0]) * (r[3] - r[1]))
        .sum();
    assert_eq!(area, 6400.0);
}
