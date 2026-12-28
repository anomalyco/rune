use rune_runtime::runtime::paint::spatial::with_spatial_nodes_enabled;

use super::*;
use crate::el::{col, el, row};
use crate::runtime::Runtime;
use crate::{Color, Cx, El, Env, ScrollSpec};

fn scroll_by<S: 'static>(rt: &mut Runtime<S>, frames: usize) {
    for _ in 0..frames {
        rt.wheel(100.0, 100.0, -4.0);
        rt.frame(1.0 / 120.0);
    }
}

fn filler_rows() -> impl Iterator<Item = El> {
    (0..40).map(|k| {
        row()
            .key(format!("r{k}"))
            .w_full()
            .h(24.0)
            .shrink_by(0.0)
            .fill(Color::WHITE)
    })
}

#[test]
fn backdrop_blur_inside_scroller_warns_once_naming_element_and_reason() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("home-page")
                .size(200.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(el().key("spacer").w_full().h(80.0).shrink_by(0.0).fill(Color::WHITE))
                .child(
                    el()
                        .key("play-button")
                        .size(40.0, 40.0)
                        .shrink_by(0.0)
                        .backdrop_blur(12.0),
                )
                .children(filler_rows()),
        )
    }

    with_spatial_nodes_enabled(true, || {
        take_log();
        let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        scroll_by(&mut rt, 20);
        let log: Vec<_> = take_log()
            .into_iter()
            .filter(|l| l.contains("repainted in full"))
            .collect();
        assert_eq!(log.len(), 1, "{log:?}");
        assert!(
            log[0].contains("home-page")
                && log[0].contains("play-button")
                && log[0].contains("backdrop_blur"),
            "{}",
            log[0]
        );
    });
}

#[test]
fn unfolded_opacity_layer_inside_scroller_warns_once_and_respects_perf_warn_zero() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("feed")
                .size(200.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(el().key("spacer").w_full().h(80.0).shrink_by(0.0).fill(Color::WHITE))
                .child(
                    row()
                        .key("translucent-card")
                        .size(80.0, 32.0)
                        .shrink_by(0.0)
                        .fill(Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 })
                        .opacity(0.5)
                        .child(el().size(40.0, 20.0).fill(Color { r: 0.2, g: 0.2, b: 0.9, a: 1.0 })),
                )
                .children(filler_rows()),
        )
    }

    with_spatial_nodes_enabled(true, || {
        {
            let _off = FakeEnabled::new(false);
            take_log();
            let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
            rt.frame(0.0);
            scroll_by(&mut rt, 20);
            assert!(take_log().into_iter().all(|l| !l.contains("repainted in full")));
        }

        take_log();
        let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        scroll_by(&mut rt, 20);
        let log: Vec<_> = take_log()
            .into_iter()
            .filter(|l| l.contains("repainted in full"))
            .collect();
        assert_eq!(log.len(), 1, "{log:?}");
        assert!(
            log[0].contains("feed")
                && log[0].contains("translucent-card")
                && log[0].contains("opacity layer"),
            "{}",
            log[0]
        );
    });
}

#[test]
fn plain_scroller_and_transient_spill_stay_quiet() {
    fn view(spill: &bool, _: &mut Cx<bool>) -> El {
        let mut vp = col()
            .key("clean-vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false });
        if *spill {
            vp = vp.child(
                el()
                    .key("brief-blur")
                    .size(40.0, 40.0)
                    .shrink_by(0.0)
                    .backdrop_blur(8.0),
            );
        }
        col().size(200.0, 200.0).child(vp.children(filler_rows()))
    }

    with_spatial_nodes_enabled(true, || {
        take_log();
        let mut rt = Runtime::new(false, view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        scroll_by(&mut rt, 20);
        assert!(take_log().into_iter().all(|l| !l.contains("repainted in full")));

        // Transient spill removed before the cooldown re-probe must not warn while draining.
        let mut rt = Runtime::new(true, view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(|s, tx| {
            *s = false;
            tx.instant();
        });
        rt.frame(1.0 / 120.0);
        scroll_by(&mut rt, 20);
        assert!(take_log().into_iter().all(|l| !l.contains("repainted in full")));
    });
}
