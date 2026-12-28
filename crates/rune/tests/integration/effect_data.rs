//! What a compositor's hook learns about each effect slot: its `El::effect` tag
//! (`EffectSite::mark`), its `El::effect_data` payload (`EffectSite::data`) frozen with the
//! element through its exit, and where the presented element is, transforms included.
use rune::render::{EffectSite, Gpu, Instance, KIND_LAYER, KIND_LAYER_END, OFFSCREEN_FORMAT, Offscreen, Renderer};
use rune::runtime::ElementInfo;
use rune::{Cx, El, Env, Runtime, Transition, effect, el, memo};

#[derive(Clone, Copy, Debug)]
struct Seen {
    mark: u32,
    data: [f32; 4],
    rect: [f32; 4],
    scale: f32,
    in_layer: bool,
    /// Product of the opacities of the isolated layers open around the slot.
    opacity: f32,
    /// Turn of the innermost turned layer around the slot, in radians.
    turn: f32,
}

/// Draws the frame through `Renderer::draw_with` and records every slot the hook sees.
fn draw<S: 'static>(gpu: &Gpu, renderer: &mut Renderer, rt: &mut Runtime<S>, size: (u32, u32)) -> Vec<Seen> {
    let target = Offscreen::new(&gpu.device, size.0, size.1);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    let instances: &[Instance] = &rt.instances;
    let mut seen = Vec::new();
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw_with(&mut encoder, &target.view, [0.0; 4], &mut |_, s: &EffectSite<'_>| {
        let mut open = Vec::new();
        for i in &instances[..s.index as usize] {
            if i.params[1] == KIND_LAYER { open.push(*i); }
            if i.params[1] == KIND_LAYER_END { open.pop(); }
        }
        seen.push(Seen {
            mark: s.mark,
            data: s.data,
            rect: s.instance.rect,
            scale: s.scale,
            in_layer: s.in_layer,
            opacity: open.iter().map(|l| l.fill[3]).product(),
            turn: open.iter().rev().map(|l| l.border[1]).find(|t| *t != 0.0).unwrap_or(0.0),
        });
    });
    gpu.queue.submit([encoder.finish()]);
    seen
}

fn bits(data: [f32; 4]) -> [u32; 4] {
    data.map(f32::to_bits)
}

fn one(seen: &[Seen], mark: u32) -> Seen {
    let hits: Vec<_> = seen.iter().filter(|s| s.mark == mark).collect();
    assert_eq!(hits.len(), 1, "mark {mark} in {seen:?}");
    *hits[0]
}

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key:?}"))
}

fn near(a: [f32; 4], b: [f32; 4], what: &str) {
    assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.01), "{what}: {a:?} vs {b:?}");
}

/// Within a device pixel: slot rects snap to the pixel grid like the rest of the paint.
fn snapped(a: [f32; 4], b: [f32; 4], what: &str) {
    assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 1.0), "{what}: {a:?} vs {b:?}");
}

const ID: f32 = f32::from_bits(0xDEAD_BEEF);
const NAN: f32 = f32::from_bits(0x7FC0_1234);

struct Pair { version: u32, other: u32 }

fn pair_slots(version: u32) -> El {
    el().size(96.0, 40.0)
        .child(effect(7).absolute(8.0, 8.0).size(16.0, 16.0).effect_data([1.0, 2.0, 3.0, version as f32]))
        .child(effect(70_000).absolute(40.0, 8.0).size(16.0, 16.0).effect_data([ID, -0.5, NAN, 0.0]))
}

fn pair(s: &Pair, _: &mut Cx<Pair>) -> El {
    let v = s.version;
    el().size(96.0, 96.0)
        .child(el().key("plain").child(pair_slots(0)))
        .child(el().key("cached").absolute(0.0, 48.0).cache().child(memo("slots", v, move || pair_slots(v))))
        .child(el().key("tick").size(s.other as f32, 1.0))
}

#[test]
fn sibling_slots_each_hand_the_hook_their_own_mark_and_payload() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new(Pair { version: 1, other: 1 }, pair, (96.0, 96.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let check = |seen: &[Seen], version: f32| {
        let marks: Vec<u32> = seen.iter().map(|s| s.mark).collect();
        assert_eq!(marks, [7, 70_000, 7, 70_000], "painter order, in and out of a memo under .cache()");
        for (k, s) in seen.iter().enumerate() {
            let want = if s.mark == 7 { [1.0, 2.0, 3.0, if k < 2 { 0.0 } else { version }] } else { [ID, -0.5, NAN, 0.0] };
            assert_eq!(bits(s.data), bits(want), "slot {k} payload, bit for bit");
            assert!(!s.in_layer && s.opacity == 1.0, "slot {k}: {s:?}");
        }
    };
    check(&draw(&gpu, &mut renderer, &mut rt, (96, 96)), 1.0);
    // A rebuild that reuses the memoized slots keeps their payload.
    rt.update(|s, _| s.other = 2);
    rt.frame(1.0 / 60.0);
    check(&draw(&gpu, &mut renderer, &mut rt, (96, 96)), 1.0);
    // A new version rebuilds them with the new payload.
    rt.update(|s, _| s.version = 5);
    rt.frame(1.0 / 60.0);
    check(&draw(&gpu, &mut renderer, &mut rt, (96, 96)), 5.0);
}

struct Pages { page: u32, phase: f32 }

fn pages(s: &Pages, _: &mut Cx<Pages>) -> El {
    let x = if s.page.is_multiple_of(2) { 48.0 } else { 8.0 };
    el().size(96.0, 96.0).child(
        effect(100 + s.page).key(format!("hud{}", s.page)).absolute(x, 8.0).size(32.0, 32.0)
            .effect_data([s.page as f32, s.phase, 0.0, 0.0]).transition(Transition::opacity()),
    )
}

#[test]
fn an_exiting_slot_keeps_its_mark_and_payload_while_its_replacement_enters() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new(Pages { page: 1, phase: 0.25 }, pages, (96.0, 96.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let seen = draw(&gpu, &mut renderer, &mut rt, (96, 96));
    assert_eq!(seen.len(), 1);
    assert_eq!((seen[0].mark, seen[0].data, seen[0].in_layer), (101, [1.0, 0.25, 0.0, 0.0], false));

    rt.update(|s, _| {
        s.page = 2;
        s.phase = 0.75;
    });
    let mut both = 0;
    for frame in 0..60 {
        rt.frame(1.0 / 60.0);
        let seen = draw(&gpu, &mut renderer, &mut rt, (96, 96));
        let new = one(&seen, 102);
        assert_eq!(new.data, [2.0, 0.75, 0.0, 0.0], "frame {frame}: the new slot's payload");
        let Some(old) = seen.iter().find(|s| s.mark == 101) else { continue };
        both += 1;
        assert_eq!(old.data, [1.0, 0.25, 0.0, 0.0], "frame {frame}: the exiting slot keeps the payload it left with");
        assert!(find(&rt, "hud1").exiting, "frame {frame}");
        assert!(old.in_layer && old.opacity < 1.0, "frame {frame}: the exit fade applies through the slot's layer: {old:?}");
        assert!((old.opacity - find(&rt, "hud1").opacity).abs() < 1e-4, "frame {frame}: at the presented opacity");
        assert_eq!(old.rect, [8.0, 8.0, 32.0, 32.0], "frame {frame}: where it was");
        assert_eq!(new.rect, [48.0, 8.0, 32.0, 32.0], "frame {frame}: beside it");
        if frame == 0 {
            assert!(new.in_layer && new.opacity < 1.0, "the new slot fades in: {new:?}");
        }
    }
    assert!(both >= 3, "the exit played over {both} frames");
    let seen = draw(&gpu, &mut renderer, &mut rt, (96, 96));
    assert_eq!(seen.len(), 1, "the exited slot is gone: {seen:?}");
    assert!(!seen[0].in_layer && seen[0].opacity == 1.0);
}

struct Moves { extra: bool }

fn moves(s: &Moves, _: &mut Cx<Moves>) -> El {
    let mut root = el().size(160.0, 160.0)
        .child(effect(1).key("scaled").absolute(8.0, 8.0).size(16.0, 16.0).scale(1.5))
        .child(effect(2).key("offset").absolute(40.0, 8.0).size(16.0, 16.0).offset(5.0, 3.0))
        .child(effect(3).key("rotated").absolute(8.0, 40.0).size(16.0, 16.0).rotate(0.5))
        .child(el().key("parent").absolute(40.0, 40.0).size(32.0, 32.0).scale(2.0)
            .child(effect(4).key("child").absolute(8.0, 8.0).size(8.0, 8.0)));
    if s.extra {
        root = root.child(effect(5).key("moving").absolute(96.0, 96.0).size(32.0, 32.0)
            .transition(Transition::scale(0.5).combined(Transition::offset(0.0, 24.0))));
    }
    root
}

/// The slot's rect and `scale` are the presented element's, in device pixels.
fn presented(seen: &Seen, e: &ElementInfo, k: f32, what: &str) {
    snapped(seen.rect, e.rect.map(|v| v * k), what);
    assert!((seen.scale - e.scale * k).abs() < 1e-4, "{what}: scale {} vs {}", seen.scale, e.scale * k);
}

#[test]
fn slots_follow_scale_offset_and_transitions_and_turn_in_a_layer() {
    let k = 2.0;
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new(Moves { extra: false }, moves, (160.0, 160.0), Env::new(true, k));
    let size = (320, 320);
    rt.frame(0.0);
    let seen = draw(&gpu, &mut renderer, &mut rt, size);

    let scaled = one(&seen, 1);
    near(scaled.rect, [4.0 * k, 4.0 * k, 24.0 * k, 24.0 * k], "El::scale grows the rect about its centre");
    assert_eq!(scaled.scale, 1.5 * k);
    presented(&scaled, &find(&rt, "scaled"), k, "scaled");
    let offset = one(&seen, 2);
    near(offset.rect, [45.0 * k, 11.0 * k, 16.0 * k, 16.0 * k], "El::offset moves the rect");
    assert_eq!(offset.scale, k);
    let child = one(&seen, 4);
    assert_eq!(child.scale, 2.0 * k, "an ancestor's scale reaches the slot");
    presented(&child, &find(&rt, "child"), k, "child of a scaled parent");

    // Rotation isn't in the slot's record: the slot stays upright inside a turned layer.
    let rotated = one(&seen, 3);
    near(rotated.rect, [8.0 * k, 40.0 * k, 16.0 * k, 16.0 * k], "upright rect");
    assert_eq!(rotated.scale, k);
    assert!(rotated.in_layer && (rotated.turn - 0.5).abs() < 1e-4, "{rotated:?}");

    rt.update(|s, _| s.extra = true);
    let mut entering = 0;
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
        let seen = draw(&gpu, &mut renderer, &mut rt, size);
        let slot = one(&seen, 5);
        let e = find(&rt, "moving");
        presented(&slot, &e, k, "entering");
        if e.scale < 0.999 {
            entering += 1;
            assert!(slot.rect[1] > 96.0 * k, "slides in from below: {slot:?}");
            assert!(slot.in_layer && (slot.opacity - e.opacity).abs() < 1e-4, "fades in through its layer: {slot:?}");
        }
    }
    assert!(entering >= 3, "the entrance played over {entering} frames");

    rt.update(|s, _| s.extra = false);
    let mut exiting = 0;
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
        let seen = draw(&gpu, &mut renderer, &mut rt, size);
        let Some(slot) = seen.iter().find(|s| s.mark == 5) else { continue };
        let e = find(&rt, "moving");
        assert!(e.exiting);
        presented(slot, &e, k, "exiting");
        if e.scale < 0.999 { exiting += 1; }
    }
    assert!(exiting >= 3, "the exit played over {exiting} frames");
}

#[test]
fn live_effect_data_updates_lanes_without_view_or_layout_and_restores_on_unbind() {
    use std::cell::Cell;
    use rune::{Live, MotionElement};

    struct State {
        phase: Live<f32>,
        amp: Live<f32>,
        replaced: Live<f32>,
        bound: bool,
        views: Cell<u32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let mut plain = effect(11)
            .key("plain")
            .absolute(8.0, 8.0)
            .size(24.0, 24.0)
            .effect_data([9.0, 42.0, -1.5, 7.0]);
        // Call-order independence + backdrop/self-opacity emission path (`push_backdrop_effect`).
        let mut glass = effect(12)
            .key("glass")
            .absolute(40.0, 8.0)
            .size(24.0, 24.0)
            .opacity(0.5)
            .effect_backdrop(true)
            .effect_applies_opacity(true);
        if s.bound {
            plain = plain
                .live_effect_data(0, &s.replaced)
                .live_effect_data(0, &s.phase)
                .live_effect_data(2, &s.amp);
            glass = glass.live_effect_data(3, &s.phase);
        }
        glass = glass.effect_data([1.0, 2.0, 3.0, 4.0]);
        el().size(96.0, 96.0).child(plain).child(glass)
    }

    let state = State {
        // Initial 0.0 must still override the non-zero static lane (9.0 / 4.0).
        phase: Live::new(0.0),
        amp: Live::new(0.25),
        replaced: Live::new(999.0),
        bound: true,
        views: Cell::new(0),
    };
    let mut rt = Runtime::new(state, view, (96.0, 96.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.effect_slot(11).unwrap().data, [0.0, 42.0, 0.25, 7.0]);
    assert_eq!(rt.effect_slot(12).unwrap().data, [1.0, 2.0, 3.0, 0.0]);

    // Paint-only bindings must not report geometric live_intent or MotionElement::LIVE.
    let mut motion_els = Vec::new();
    rt.motion_elements(&mut motion_els);
    for key in ["plain", "glass"] {
        assert_eq!(find(&rt, key).live_intent, 0, "{key} must not declare geometric live_intent");
        let m = motion_els
            .iter()
            .find(|m| rt.element_path(m.id).and_then(|p| p.1) == Some(key))
            .unwrap();
        assert!(!m.is(MotionElement::LIVE), "{key} must not set MotionElement::LIVE");
    }

    let before = (rt.state.views.get(), rt.stats.commits, rt.stats.rebuilds, rt.stats.relayouts);
    rt.state.phase.set(0.625);
    rt.state.amp.set(3.5);
    assert!(rt.live_pending());
    assert!(!rt.frame(1.0 / 120.0), "unsmoothed Live::set lands in one frame");
    assert_eq!(
        (rt.state.views.get(), rt.stats.commits, rt.stats.rebuilds, rt.stats.relayouts),
        before,
        "live_effect_data must repaint without running view or layout",
    );
    assert_eq!(rt.effect_slot(11).unwrap().data, [0.625, 42.0, 3.5, 7.0]);
    assert_eq!(rt.effect_slot(12).unwrap().data, [1.0, 2.0, 3.0, 0.625]);

    if let Some(gpu) = Gpu::test_headless() {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let seen = draw(&gpu, &mut renderer, &mut rt, (96, 96));
        assert_eq!(one(&seen, 11).data, [0.625, 42.0, 3.5, 7.0]);
        assert_eq!(one(&seen, 12).data, [1.0, 2.0, 3.0, 0.625]);
    }

    // An unrelated rebuild keeps the last latched live lanes.
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.effect_slot(11).unwrap().data, [0.625, 42.0, 3.5, 7.0]);
    assert_eq!(rt.effect_slot(12).unwrap().data, [1.0, 2.0, 3.0, 0.625]);

    // Removing the bindings immediately restores the static effect_data lanes.
    rt.update(|s, _| s.bound = false);
    rt.frame(0.0);
    assert_eq!(rt.effect_slot(11).unwrap().data, [9.0, 42.0, -1.5, 7.0]);
    assert_eq!(rt.effect_slot(12).unwrap().data, [1.0, 2.0, 3.0, 4.0]);
}

#[test]
fn live_effect_data_supports_smooth_reduced_motion_and_tween() {
    use std::cell::Cell;
    use std::time::Duration;
    use rune::{Live, Spring, Tween};

    struct State {
        phase: Live<f32>,
        tween: Tween<f32>,
        views: Cell<u32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        el().size(96.0, 96.0).child(
            effect(21)
                .key("anim")
                .size(32.0, 32.0)
                .effect_data([0.0, 5.0, 0.0, 8.0])
                .live_effect_data(0, s.phase.smooth(Spring::new(0.25, 0.0)))
                .live_effect_data(2, &s.tween),
        )
    }

    let state = State {
        phase: Live::new(0.0),
        tween: Tween::linear(0.0, 10.0, Duration::from_secs(1)),
        views: Cell::new(0),
    };
    let mut rt = Runtime::new(state, view, (96.0, 96.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let before = (rt.state.views.get(), rt.stats.commits, rt.stats.relayouts);

    rt.state.phase.set(4.0);
    assert!(rt.frame(0.05));
    let mid = rt.effect_slot(21).unwrap().data;
    assert!(mid[0] > 0.0 && mid[0] < 4.0, "smoothed lane mid-spring: {mid:?}");
    assert_eq!(mid[1], 5.0);
    assert!(mid[2] > 0.0 && mid[2] < 10.0, "tween lane mid-flight: {mid:?}");
    assert_eq!(mid[3], 8.0);
    assert_eq!((rt.state.views.get(), rt.stats.commits, rt.stats.relayouts), before);

    for _ in 0..180 {
        rt.frame(1.0 / 120.0);
    }
    assert_eq!((rt.state.views.get(), rt.stats.commits, rt.stats.relayouts), before);
    let done = rt.effect_slot(21).unwrap().data;
    assert!((done[0] - 4.0).abs() < 1e-3, "settled smooth lane: {done:?}");
    assert!((done[2] - 10.0).abs() < 1e-2, "settled tween lane: {done:?}");

    // Under reduced motion, smoothed effect_data lands immediately.
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    let before_rm = (rt.state.views.get(), rt.stats.commits, rt.stats.relayouts);
    rt.state.phase.set(1.5);
    rt.frame(1.0 / 120.0);
    assert_eq!((rt.state.views.get(), rt.stats.commits, rt.stats.relayouts), before_rm);
    assert!((rt.effect_slot(21).unwrap().data[0] - 1.5).abs() < 1e-4);
}

#[test]
fn live_effect_data_freezes_on_exit_and_carries_into_drag_preview() {
    use rune::Live;

    #[derive(Clone)]
    struct Item;

    struct State {
        phase: Live<f32>,
        show_exit: bool,
        custom_preview: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut src = effect(31)
            .key("drag-src")
            .absolute(10.0, 10.0)
            .size(40.0, 40.0)
            .effect_data([0.0, 7.0, 0.0, 0.0])
            .live_effect_data(0, &s.phase)
            .drag_payload(Item)
            .drag_threshold(4.0);
        if s.custom_preview {
            src = src.drag_preview(|s: &State| {
                effect(32)
                    .size(40.0, 40.0)
                    .effect_data([0.0, 9.0, 0.0, 0.0])
                    .live_effect_data(0, &s.phase)
            });
        }
        let mut root = el().size(240.0, 240.0).child(src);
        if s.show_exit {
            root = root.child(
                effect(33)
                    .key("leaving")
                    .absolute(10.0, 80.0)
                    .size(32.0, 32.0)
                    .effect_data([0.0, 3.0, 0.0, 0.0])
                    .live_effect_data(0, &s.phase)
                    .transition(Transition::opacity()),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State { phase: Live::new(0.5), show_exit: true, custom_preview: false },
        view,
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.state.phase.set(2.75);
    rt.frame(1.0 / 60.0);

    // Default source-snapshot drag preview captures the presented live lane (preview nodes emit mark 0).
    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(120.0, 120.0);
    rt.frame(1.0 / 60.0);
    let preview_slots: Vec<[f32; 4]> =
        rt.effect_slots().filter(|s| s.mark == 0).map(|s| s.data).collect();
    assert_eq!(preview_slots, vec![[2.75, 7.0, 0.0, 0.0]]);
    rt.pointer_up(120.0, 120.0);
    rt.frame(1.0 / 60.0);

    // Custom drag_preview element with live_effect_data also carries the current live lane.
    rt.update(|s, _| s.custom_preview = true);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(25.0, 25.0);
    rt.pointer_move(120.0, 120.0);
    rt.frame(1.0 / 60.0);
    let custom_slots: Vec<[f32; 4]> =
        rt.effect_slots().filter(|s| s.mark == 0).map(|s| s.data).collect();
    assert_eq!(custom_slots, vec![[2.75, 9.0, 0.0, 0.0]]);
    rt.pointer_up(120.0, 120.0);
    rt.frame(1.0 / 60.0);

    // Exiting slot keeps the last presented live value after removal, even if phase advances.
    rt.update(|s, _| s.show_exit = false);
    rt.state.phase.set(9.25);
    rt.frame(1.0 / 60.0);
    assert!(find(&rt, "leaving").exiting);
    assert_eq!(rt.effect_slot(33).unwrap().data, [2.75, 3.0, 0.0, 0.0]);
    assert_eq!(rt.effect_slot(31).unwrap().data, [9.25, 7.0, 0.0, 0.0]);
}
