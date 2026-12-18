//! Regression tests for `Tx::forward_wheel_event_to` gesture continuity (subpixel diagonal
//! accumulation and axis-lock preservation across forwarded deltas).

use super::*;
use crate::{Env, GesturePhase, ScrollSpec, WheelEvent, col, el, row};

const DT: f64 = 1.0 / 60.0;

struct State {
    calls: usize,
    target: &'static str,
    take: bool,
}

fn node_id<S>(rt: &Runtime<S>, key: &str) -> crate::NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key}"))
        .id
}

#[test]
fn forward_wheel_event_to_preserves_subpixel_accumulation_and_axis_lock() {
    fn view(_: &State, _: &mut crate::Cx<State>) -> El {
        row()
            .size(350.0, 300.0)
            .child(
                el().key("proxy")
                    .size(50.0, 300.0)
                    .on_wheel(|s: &mut State, ev, tx| {
                        s.calls += 1;
                        if s.take {
                            return true;
                        }
                        tx.forward_wheel_event_to(s.target, ev);
                        false
                    }),
            )
            .child(
                col()
                    .key("page")
                    .size(300.0, 300.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        col().w_full().h(1000.0).child(
                            col()
                                .key("strip")
                                .w_full()
                                .h(100.0)
                                .scroll_x()
                                .child(el().w(900.0).h(100.0)),
                        ),
                    ),
            )
    }

    for horizontal in [false, true] {
        let mut rt = Runtime::new(
            State {
                calls: 0,
                target: "strip",
                take: false,
            },
            view,
            (350.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.core_mut().set_trackpad_momentum(false);
        rt.frame(0.0);
        let strip = node_id(&rt, "strip");
        let page = node_id(&rt, "page");

        // First two subpixel diagonal deltas stay below the 1.0pt threshold without scrolling.
        let (dx, dy) = if horizontal {
            (-0.4, -0.1)
        } else {
            (-0.1, -0.4)
        };
        for phase in [GesturePhase::Began, GesturePhase::Moved] {
            rt.wheel_event(
                WheelEvent::new(dx, dy)
                    .at(25.0, 50.0)
                    .precise(true)
                    .phase(phase),
            );
            rt.frame(DT);
            assert_eq!(
                (
                    rt.scroll.scrolls[&strip].x.offset,
                    rt.scroll.scrolls[&page].offset
                ),
                (0.0, 0.0),
                "horizontal={horizontal}: subpixel delta must accumulate before scrolling"
            );
        }

        // Third delta crosses 1.0pt (1.2pt total), retaining all opening subpixel motion and
        // establishing the axis lock.
        rt.wheel_event(
            WheelEvent::new(dx, dy)
                .at(25.0, 50.0)
                .precise(true)
                .phase(GesturePhase::Moved),
        );
        rt.frame(DT);
        let (sx, sy) = (
            rt.scroll.scrolls[&strip].x.offset,
            rt.scroll.scrolls[&page].offset,
        );
        let moved = if horizontal { sx } else { sy };
        assert!(
            (moved - 1.2).abs() < 0.01,
            "horizontal={horizontal}: expected 1.2pt accumulated scroll, got {moved}"
        );
        assert_eq!(if horizontal { sy } else { sx }, 0.0);

        // A later strongly-skewed diagonal delta must keep the established axis lock.
        let (skew_x, skew_y) = if horizontal {
            (-2.0, -25.0)
        } else {
            (-25.0, -2.0)
        };
        rt.wheel_event(
            WheelEvent::new(skew_x, skew_y)
                .at(25.0, 50.0)
                .precise(true)
                .phase(GesturePhase::Moved),
        );
        rt.frame(DT);
        let (sx2, sy2) = (
            rt.scroll.scrolls[&strip].x.offset,
            rt.scroll.scrolls[&page].offset,
        );
        let moved2 = if horizontal { sx2 } else { sy2 };
        assert!(
            (moved2 - 3.2).abs() < 0.01,
            "horizontal={horizontal}: expected axis-locked 3.2pt scroll, got {moved2}"
        );
        assert_eq!(
            if horizontal { sy2 } else { sx2 },
            0.0,
            "horizontal={horizontal}: cross-axis must stay locked"
        );
        assert_eq!(
            rt.state.calls, 4,
            "every delta must still pass through on_wheel"
        );

        // Ending the gesture and waiting past MOMENTUM_GAP (50ms) lets the next touch repick.
        rt.wheel_event(
            WheelEvent::new(0.0, 0.0)
                .at(25.0, 50.0)
                .precise(true)
                .phase(GesturePhase::Ended),
        );
        rt.frame(0.2);
        let (next_x, next_y) = if horizontal {
            (-0.1, -5.0)
        } else {
            (-5.0, -0.1)
        };
        rt.wheel_event(
            WheelEvent::new(next_x, next_y)
                .at(25.0, 50.0)
                .precise(true)
                .phase(GesturePhase::Began),
        );
        rt.frame(DT);
        let (sx3, sy3) = (
            rt.scroll.scrolls[&strip].x.offset,
            rt.scroll.scrolls[&page].offset,
        );
        let other = if horizontal { sy3 } else { sx3 };
        assert!(
            (other - 5.0).abs() < 0.01,
            "horizontal={horizontal}: new gesture must repick axis afresh, got {other}"
        );
    }
}
