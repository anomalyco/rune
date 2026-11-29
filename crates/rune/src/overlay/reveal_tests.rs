//! What an overlay draws as it shows: an animated reveal, a compositor over prewarmed and
//! rendered frames, and a runtime at rest under an animating compositor.

use super::*;
use super::tests::{FRAME, present, width_overlay};
use std::time::Duration;

/// A card that arrives while the overlay is hidden, in the update that shows it, enters from
/// the first visible frame with `animate_reveal`; without it the overlay shows settled.
#[test]
fn an_animated_reveal_lets_the_first_card_enter() {
    fn view(card: &bool, _: &mut Cx<bool>) -> El {
        let card = card.then(|| crate::el().key("card").size(100.0, 40.0).transition(crate::Transition::offset(0.0, -24.0)));
        crate::el().children(card)
    }
    let app = AppSpec::new("stack", (200.0, 100.0), || false, view);
    for animate in [true, false] {
        let mut spec = OverlaySpec::new("stack", app.size, view).options(Default::default());
        if animate { spec = spec.animate_reveal(); }
        let (mut overlay, _) = Overlay::new(spec, false, &app);
        overlay.rt.wall_start = None;
        let start = crate::time::now();
        present(&mut overlay, start);
        overlay.rt.update(|card, _| *card = true);
        overlay.presence = Presence::Shown { occluded: false };
        overlay.settle_before_reveal();
        present(&mut overlay, start + Duration::from_secs(5));
        let y = overlay.rt.presented("card").unwrap().0[1];
        if animate {
            assert!(y < -10.0 && overlay.rt.animating, "the first frame shows the card entering: y={y}");
            present(&mut overlay, start + Duration::from_secs(5) + FRAME * 6);
            let later = overlay.rt.presented("card").unwrap().0[1];
            assert!(later > y, "and it moves: {y} then {later}");
        } else {
            assert_eq!(y, 0.0, "an ordinary show lands at rest");
        }
    }
}

#[test]
fn overlay_compositor_observes_prewarm_and_each_rendered_frame() {
    use crate::render::{Offscreen, OFFSCREEN_FORMAT};
    struct Trace(Rc<RefCell<Vec<f32>>>);
    impl Compositor<f32> for Trace {
        fn render(&mut self, f: &mut Frame<'_, f32>) {
            f.draw_ui();
            let element = f.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("box")).unwrap();
            self.0.borrow_mut().push(element.rect[2]);
        }
        fn animating(&self) -> bool { self.0.borrow().len() < 3 }
    }
    fn view(width: &f32, _: &mut Cx<f32>) -> El {
        crate::el().size(32.0, 16.0).child(crate::el().key("box").size(*width, 8.0).fill(crate::Color::WHITE))
    }
    let app = AppSpec::new("trace", (32.0, 16.0), || 8.0, view);
    let trace = Rc::new(RefCell::new(Vec::new()));
    let spec = OverlaySpec::new("trace", app.size, view).options(OverlayOptions { prewarm: true, ..Default::default() })
        .compositor(Trace(trace.clone()));
    let (mut overlay, _) = Overlay::new(spec, 8.0, &app);
    let Some(gpu) = Gpu::test_headless().map(Arc::new) else { return };
    overlay.renderer = Some(Renderer::new(&gpu.device, OFFSCREEN_FORMAT));
    overlay.gpu = Some(gpu.clone());
    overlay.rt.transparent = true;
    overlay.rt.frame(0.0);
    overlay.warm_offscreen((32, 16));
    assert_eq!(*trace.borrow(), [8.0], "offscreen prewarm must use the compositor too");
    assert!(!overlay.presence.shown());

    let target = Offscreen::new(&gpu.device, 32, 16);
    for (width, more) in [(12.0, true), (20.0, false)] {
        overlay.rt.update(|s, tx| { *s = width; tx.instant(); });
        overlay.rt.frame(1.0 / 60.0);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        let animating = overlay.render_offscreen(&gpu, &mut enc, &target.view, OFFSCREEN_FORMAT, (32, 16), 1.0 / 60.0);
        assert_eq!(animating, more, "honour compositor-driven animation and stop when it settles");
        target.copy(&mut enc);
        overlay.renderer.as_mut().unwrap().submit(&gpu.queue, enc);
        let pixels = target.read(&gpu.device);
        assert_eq!(&pixels[4..8], &[255; 4], "draw_ui renders the overlay content");
        assert_eq!(&pixels[(15*32+31)*4..(15*32+32)*4], &[0; 4], "draw_ui preserves the transparent clear");
    }
    assert_eq!(*trace.borrow(), [8.0, 12.0, 20.0], "one observation per rendered frame, with current geometry");
}

#[test]
fn a_runtime_at_rest_builds_nothing_while_its_compositor_animates() {
    struct Spin;
    impl Compositor<f32> for Spin {
        fn render(&mut self, _: &mut Frame<'_, f32>) {}
        fn animating(&self) -> bool { true }
    }
    let mut overlay = width_overlay("resting runtime");
    overlay.compositor = Some(Box::new(Spin));
    let start = crate::time::now();
    let (animating, _) = overlay.step_frame(start, false);
    let idle = idle_after(overlay.rt.core(), animating, Some(start + FRAME));
    assert!(idle && overlay.rests_now(idle, false));
    let (commits, instances, t) = (overlay.rt.stats.commits, overlay.rt.instances.len(), overlay.rt.t);
    let (animating, dt) = overlay.rest_frame(start + FRAME);
    assert!(!animating);
    assert!((dt - FRAME.as_secs_f64()).abs() < 1e-6, "the compositor still steps the frame's time: {dt}");
    assert_eq!((overlay.rt.stats.commits, overlay.rt.instances.len()), (commits, instances));
    assert!((overlay.rt.t - t - FRAME.as_secs_f64()).abs() < 1e-6, "a compositor reading `t` sees it move");
    assert!(!overlay.rests_now(false, false), "the runtime asked for the frame");
    assert!(!overlay.rests_now(idle, true), "something marked the overlay dirty");
    overlay.rt.update(|width, _| *width = 20.0);
    assert!(!overlay.rests_now(idle, false), "state changed");
    overlay.rt.frame(0.0);
    overlay.rt.poll = Some(|_, _, _| false);
    assert!(!overlay.rests_now(idle, false), "a poll runs on every frame drawn");
    overlay.rt.poll = None;
    overlay.rt.update(|_, tx| tx.wake_after(std::time::Duration::from_secs(1)));
    overlay.rt.frame(0.0);
    assert!(!overlay.rests_now(idle, false), "a timer is pending");
}
