use std::time::Duration;

use super::{Redraw, RedrawEffect, RedrawEvent};

#[test]
fn drew_outside_paint_from_idle_satisfies_initial_macos_paint_and_preserves_other_platforms() {
    let t0 = crate::time::now();
    let (after_draw, effect) = Redraw::Idle.step(RedrawEvent::DrewOutsidePaint);
    assert_eq!(effect, RedrawEffect::None);

    #[cfg(target_os = "macos")]
    {
        // Launch Frame 1 draws synchronously outside `RedrawRequested` from `Redraw::Idle`.
        // Moving to `Satisfied` lets AppKit's initial `WinitView::drawRect:` fast-out cleanly.
        assert_eq!(after_draw, Redraw::Satisfied);
        let (next, satisfied) = after_draw.take_on_paint();
        assert!(
            satisfied,
            "initial macOS RedrawRequested after Frame 1 must fast-out"
        );
        assert_eq!(next, Redraw::Idle);

        // A second unsolicited RedrawRequested once Idle is NOT skipped.
        let (next, satisfied) = next.take_on_paint();
        assert!(!satisfied);
        assert_eq!(next, Redraw::Idle);

        // A new explicit request_redraw after Satisfied clears Satisfied and draws normally.
        let (asked, ask_effect) = after_draw.step(RedrawEvent::Ask(t0 + Duration::from_millis(1)));
        assert_eq!(ask_effect, RedrawEffect::Request);
        assert!(matches!(asked, Redraw::Asked { .. }));
        let (next, satisfied) = asked.take_on_paint();
        assert!(!satisfied);
        assert_eq!(next, Redraw::Idle);
    }

    #[cfg(not(target_os = "macos"))]
    {
        // On non-macOS platforms, `DrewOutsidePaint` from `Idle` preserves `Idle` so unsolicited
        // OS exposes and Wayland configure commits still draw, while `Asked` still becomes
        // `Satisfied`.
        assert_eq!(after_draw, Redraw::Idle);
        let (asked, ask_effect) =
            Redraw::Idle.step(RedrawEvent::Ask(t0 + Duration::from_millis(1)));
        assert_eq!(ask_effect, RedrawEffect::Request);
        let (satisfied_state, draw_effect) = asked.step(RedrawEvent::DrewOutsidePaint);
        assert_eq!(draw_effect, RedrawEffect::None);
        assert_eq!(satisfied_state, Redraw::Satisfied);
        let (next, satisfied) = satisfied_state.take_on_paint();
        assert!(satisfied);
        assert_eq!(next, Redraw::Idle);
    }
}
