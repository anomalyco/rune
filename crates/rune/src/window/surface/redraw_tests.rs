use std::time::Duration;

use super::{Redraw, RedrawEffect, RedrawEvent, macos_draw_redraw_event};

#[test]
fn macos_launch_out_of_paint_satisfies_initial_paint_while_in_paint_preserves_os_exposes() {
    let t0 = crate::time::now();

    // 1. Out-of-paint launch Frame 1 (`in_paint == false, launch_frame == true`):
    //    `DrewLaunchOutsidePaint` moves `Idle -> Satisfied` so AppKit's impending initial
    //    `WinitView::drawRect:` (`RedrawRequested`) fast-outs cleanly without a duplicate Frame 2.
    let launch_ev = macos_draw_redraw_event(false, true);
    assert!(matches!(launch_ev, RedrawEvent::DrewLaunchOutsidePaint));
    let (after_launch, effect) = Redraw::Idle.step(launch_ev);
    assert_eq!(effect, RedrawEffect::None);
    assert_eq!(after_launch, Redraw::Satisfied);
    let (next, satisfied) = after_launch.take_on_paint();
    assert!(
        satisfied,
        "initial macOS RedrawRequested after out-of-paint Frame 1 must fast-out"
    );
    assert_eq!(next, Redraw::Idle);

    // A new explicit `Ask` after `Satisfied` clears `Satisfied` and draws normally.
    let (asked, ask_effect) = after_launch.step(RedrawEvent::Ask(t0 + Duration::from_millis(1)));
    assert_eq!(ask_effect, RedrawEffect::Request);
    assert!(matches!(asked, Redraw::Asked { .. }));
    let (next, satisfied) = asked.take_on_paint();
    assert!(!satisfied);
    assert_eq!(next, Redraw::Idle);

    // 2. Ordinary in-paint `RedrawRequested` (`in_paint == true`, whether or not launch flags
    //    were still set): `DrewInPaint` keeps `Idle -> Idle` so any subsequent unsolicited OS
    //    expose ALWAYS draws, and preserves an `Asked` queued during the paint.
    for launch_frame in [false, true] {
        let in_paint_ev = macos_draw_redraw_event(true, launch_frame);
        assert!(matches!(in_paint_ev, RedrawEvent::DrewInPaint));
        let (after_paint, effect) = Redraw::Idle.step(in_paint_ev);
        assert_eq!(effect, RedrawEffect::None);
        assert_eq!(
            after_paint,
            Redraw::Idle,
            "in-paint draw must stay Idle so subsequent unsolicited OS exposes draw"
        );
        let (next, satisfied) = after_paint.take_on_paint();
        assert!(
            !satisfied,
            "subsequent unsolicited OS expose must not be skipped"
        );
        assert_eq!(next, Redraw::Idle);

        let (asked, _) = Redraw::Idle.step(RedrawEvent::Ask(t0 + Duration::from_millis(2)));
        let (still_asked, effect) = asked.step(in_paint_ev);
        assert_eq!(effect, RedrawEffect::None);
        assert_eq!(
            still_asked, asked,
            "in-paint draw must preserve a redraw requested during paint"
        );
    }

    // 3. Post-launch out-of-paint draw (`DisplayTick` / sync resize: `in_paint == false,
    //    launch_frame == false`): `DrewOutsidePaint` satisfies an already-queued `Asked` without
    //    turning `Idle` into a dangling `Satisfied` that could swallow a later OS expose.
    let outside_ev = macos_draw_redraw_event(false, false);
    assert!(matches!(outside_ev, RedrawEvent::DrewOutsidePaint));
    let (idle_after_tick, effect) = Redraw::Idle.step(outside_ev);
    assert_eq!(effect, RedrawEffect::None);
    assert_eq!(
        idle_after_tick,
        Redraw::Idle,
        "steady out-of-paint draw from Idle must stay Idle so future OS exposes draw"
    );
    let (asked, _) = Redraw::Idle.step(RedrawEvent::Ask(t0 + Duration::from_millis(3)));
    let (satisfied_after_tick, effect) = asked.step(outside_ev);
    assert_eq!(effect, RedrawEffect::None);
    assert_eq!(satisfied_after_tick, Redraw::Satisfied);
    let (next, satisfied) = satisfied_after_tick.take_on_paint();
    assert!(satisfied);
    assert_eq!(next, Redraw::Idle);
}
