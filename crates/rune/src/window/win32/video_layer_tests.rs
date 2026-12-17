use super::*;

/// What a fake DirectComposition tree did: the visuals made (by surface handle) and removed.
#[derive(Default)]
struct Tree {
    made: std::cell::RefCell<Vec<usize>>,
    removed: std::cell::RefCell<Vec<u32>>,
}

impl Tree {
    /// `visual_for` with visuals that are just their number in the order they were made.
    fn show(&self, kept: &mut Option<(u32, u64)>, surface: LayerSurface) -> u32 {
        let make = |handle| {
            self.made.borrow_mut().push(handle);
            Ok(self.made.borrow().len() as u32)
        };
        *visual_for(kept, surface, make, |old| self.removed.borrow_mut().push(*old)).unwrap()
    }
}

#[test]
fn a_layer_made_again_gets_a_new_visual_even_with_the_closed_handles_value() {
    let (tree, mut kept) = (Tree::default(), None);
    // The layer the clip plays on.
    let first = LayerSurface { id: 1, handle: 0xbe4 };
    assert_eq!(tree.show(&mut kept, first), 1);
    assert_eq!(tree.show(&mut kept, first), 1, "the same layer keeps its visual");
    // A seek: the decoder closes that layer and makes a new one, and Windows hands its surface
    // the handle value it just closed.
    let second = LayerSurface { id: 2, handle: 0xbe4 };
    assert_eq!(tree.show(&mut kept, second), 2, "the visual for the closed surface stayed");
    assert_eq!(*tree.removed.borrow(), vec![1]);
    assert_eq!(*tree.made.borrow(), vec![0xbe4, 0xbe4]);
    assert_eq!(kept, Some((2, 2)));
}

#[test]
fn a_visual_that_cant_be_made_leaves_none_kept() {
    let mut kept = Some((1u32, 1));
    let removed = std::cell::Cell::new(false);
    let made = visual_for(&mut kept, LayerSurface { id: 2, handle: 8 }, |_| Err("no surface".to_string()), |_| removed.set(true));
    assert_eq!(made.err().as_deref(), Some("no surface"));
    assert!(removed.get() && kept.is_none());
}

fn test_entry(phase: Phase) -> Entry {
    let player = crate::Player::file("missing.mp4");
    let video = crate::video::surface_shared(player.surface()).expect("player surface carries video");
    Entry {
        key: player.surface().key(),
        video,
        phase,
        last: None,
        isolated: false,
        visual: None,
        logged: None,
    }
}

#[test]
fn needs_frame_flags_placing_pending_alpha_and_stopped_layered_clips() {
    let mut layers = VideoLayers::default();
    assert!(!layers.needs_frame(), "empty layers need no frame");

    layers.pending_alpha = Some(true);
    assert!(layers.needs_frame(), "pending swap-chain alpha change needs a frame");
    layers.pending_alpha = None;

    layers.entries.push(test_entry(Phase::Drawn));
    assert!(!layers.needs_frame(), "a Drawn clip needs no extra layer frame");

    layers.entries[0].phase = Phase::Placing { size: (640, 360) };
    assert!(layers.needs_frame(), "a Placing clip must run VideoLayers::frame");

    layers.entries[0].phase = Phase::Layered { size: (640, 360), at: (0, 0) };
    assert!(
        !layers.needs_frame_with(|_, size| size == (640, 360)),
        "a Layered clip that is still running and showing at its size needs no frame"
    );
    assert!(
        layers.needs_frame_with(|_, _| false),
        "a Layered clip that stopped running or showing needs a frame to unlayer"
    );
    // The real Player::file handle is idle (not playing), so needs_frame() itself must return true.
    assert!(layers.needs_frame(), "a layered clip that is no longer playing marks needs_frame");
}

#[test]
fn pending_alpha_requests_immediate_followup_frame_and_stops_after_refusal() {
    let now = crate::time::now();
    let mut layers = VideoLayers::default();
    layers.hold_premultiplied(true);

    // Already premultiplied from initial configuration: no pending switch and no extra frame.
    let mut out = Frame::default();
    layers.finish_frame(false, true, false, Some(now), &mut out);
    assert!(!out.again);
    assert_eq!(layers.take_alpha(), None);

    // If a handed-over surface is not yet premultiplied, finish_frame queues the switch AND
    // marks `again` so the rebind commits immediately rather than waiting for unrelated input.
    let mut out = Frame::default();
    layers.finish_frame(false, false, false, Some(now), &mut out);
    assert!(out.again);
    assert!(layers.needs_frame());
    assert_eq!(layers.take_alpha(), Some(true));

    // If the adapter refuses the premultiplied switch, alpha_failed latches refusal so later
    // frames do not spin in an infinite redraw loop.
    layers.alpha_failed(true);
    let mut out = Frame::default();
    layers.finish_frame(true, false, false, Some(now), &mut out);
    assert!(!out.again);
    assert_eq!(layers.take_alpha(), None);

    // Re-arming hold (e.g. after switching to a new adapter) clears the refusal latch.
    layers.hold_premultiplied(true);
    let mut out = Frame::default();
    layers.finish_frame(false, false, false, Some(now), &mut out);
    assert!(out.again);
    assert_eq!(layers.take_alpha(), Some(true));
}

/// The frames a window draws while a clip wants no layer, `OPAQUE_AFTER` checked the way it was
/// before the window woke for it: only a frame drawn after it switches.
fn reference_frame(unused_since: &mut Option<Instant>, premultiplied: bool, handed: bool, wanted: bool, now: Instant) -> Option<bool> {
    if !handed { return None; }
    if wanted {
        *unused_since = None;
        return (!premultiplied).then_some(true);
    }
    let since = *unused_since.get_or_insert(now);
    (premultiplied && now.saturating_duration_since(since) >= OPAQUE_AFTER).then_some(false)
}

#[test]
fn an_idle_window_wakes_after_opaque_after_and_draws_the_frame_that_drops_premultiplied() {
    let t0 = crate::time::now();
    let mut layers = VideoLayers::default();
    let mut out = Frame::default();

    // The clip's layer went (paused, gone): premultiplied, handed, no clip wanting a layer.
    layers.finish_frame(false, true, false, Some(t0), &mut out);
    assert!(!out.again);
    assert_eq!(layers.take_alpha(), None);
    assert!(!layers.needs_frame(), "nothing to draw until OPAQUE_AFTER");
    assert_eq!(layers.opaque_deadline(), Some(t0 + OPAQUE_AFTER), "the window at rest must wake for the switch");

    // The window draws nothing more. A wake before the deadline does nothing.
    assert!(!layers.opaque_due(|| t0 + OPAQUE_AFTER / 2));
    assert_eq!(layers.opaque_deadline(), Some(t0 + OPAQUE_AFTER));
    // At the deadline the window owes a frame, and stops waking for it.
    assert!(layers.opaque_due(|| t0 + OPAQUE_AFTER));
    assert_eq!(layers.opaque_deadline(), None);
    assert!(layers.needs_frame(), "the owed frame draws even when the UI is unchanged");
    assert!(!layers.opaque_due(|| t0 + OPAQUE_AFTER * 2), "the wake fires once");

    // That frame queues the opaque switch.
    let mut out = Frame::default();
    layers.finish_frame(false, true, false, Some(t0 + OPAQUE_AFTER), &mut out);
    assert!(out.again);
    assert_eq!(layers.take_alpha(), Some(false));
    assert!(!layers.needs_frame());
    assert_eq!(layers.opaque_deadline(), None);

    // Opaque now: nothing more to wait for.
    let mut out = Frame::default();
    layers.finish_frame(false, false, false, Some(t0 + OPAQUE_AFTER * 2), &mut out);
    assert_eq!((layers.opaque_deadline(), layers.take_alpha(), out.again), (None, None, false));
}

#[test]
fn no_opaque_wake_while_a_clip_wants_a_layer_held_released_or_not_handed() {
    let t0 = crate::time::now();
    let mut out = Frame::default();

    // A clip wanting its layer again before the deadline cancels it.
    let mut layers = VideoLayers::default();
    layers.finish_frame(false, true, false, Some(t0), &mut out);
    assert!(layers.opaque_deadline().is_some());
    layers.finish_frame(true, true, false, Some(t0 + OPAQUE_AFTER / 2), &mut out);
    assert_eq!(layers.opaque_deadline(), None);
    assert!(!layers.opaque_due(|| t0 + OPAQUE_AFTER * 2));

    // Held premultiplied (`vrr_guard`): never opaque, never a wake; a hold that comes while
    // waiting cancels the wake.
    let mut layers = VideoLayers::default();
    layers.hold_premultiplied(true);
    layers.finish_frame(false, true, false, Some(t0), &mut out);
    assert_eq!(layers.opaque_deadline(), None);
    let mut layers = VideoLayers::default();
    layers.finish_frame(false, true, false, Some(t0), &mut out);
    layers.hold_premultiplied(true);
    assert_eq!(layers.opaque_deadline(), None);
    assert!(!layers.opaque_due(|| t0 + OPAQUE_AFTER) && !layers.needs_frame());

    // Covered, minimised or gone (`release`): no wake; the next frame drawn switches, as the
    // time since the last clip still counts.
    let mut layers = VideoLayers::default();
    layers.finish_frame(false, true, false, Some(t0), &mut out);
    layers.release(None);
    assert_eq!(layers.opaque_deadline(), None);
    assert!(!layers.opaque_due(|| t0 + OPAQUE_AFTER) && !layers.needs_frame());
    let mut out = Frame::default();
    layers.finish_frame(false, true, false, Some(t0 + OPAQUE_AFTER), &mut out);
    assert_eq!(layers.take_alpha(), Some(false));

    // Opaque already, or not on DirectComposition: nothing to switch.
    for (premultiplied, handed) in [(false, true), (true, false), (false, false)] {
        let mut layers = VideoLayers::default();
        layers.finish_frame(false, premultiplied, false, handed.then_some(t0), &mut out);
        assert_eq!(layers.opaque_deadline(), None, "premultiplied {premultiplied}, handed {handed}");
        assert!(!layers.opaque_due(|| t0 + OPAQUE_AFTER * 2));
    }
}

#[test]
fn drawn_frames_switch_alpha_when_they_did_before_the_wake() {
    use std::time::Duration;
    let t0 = crate::time::now();
    // Every sequence of up to 4 drawn frames over a small alphabet of what each frame saw.
    let alphabet: Vec<(bool, bool, bool, u64)> = [false, true]
        .into_iter()
        .flat_map(|wanted| [false, true].into_iter().flat_map(move |premultiplied| [false, true].into_iter().flat_map(move |handed| [0, 900, 2_000].into_iter().map(move |gap| (wanted, premultiplied, handed, gap)))))
        .collect();
    let mut sequences: Vec<Vec<usize>> = vec![vec![]];
    for _ in 0..4 {
        let mut next = Vec::new();
        for seq in &sequences {
            for i in 0..alphabet.len() {
                let mut s = seq.clone();
                s.push(i);
                next.push(s);
            }
        }
        sequences = next;
        for seq in &sequences {
            let (mut layers, mut since, mut now) = (VideoLayers::default(), None, t0);
            for &i in seq {
                let (wanted, premultiplied, handed, gap) = alphabet[i];
                now += Duration::from_millis(gap);
                let mut out = Frame::default();
                layers.finish_frame(wanted, premultiplied, false, handed.then_some(now), &mut out);
                let want = reference_frame(&mut since, premultiplied, handed, wanted, now);
                assert_eq!(layers.take_alpha(), want, "{seq:?}");
                assert_eq!(out.again, want.is_some(), "{seq:?}");
                // The wake is armed exactly when the reference would switch on a later frame.
                let armed = handed && !wanted && premultiplied && want.is_none();
                assert_eq!(layers.opaque_deadline(), armed.then(|| since.unwrap() + OPAQUE_AFTER), "{seq:?}");
            }
        }
    }
}

#[test]
fn isolated_surfaces_flags_rotated_and_isolated_layers_but_keeps_upright_and_scissor_clips() {
    use crate::el::{El, el, row};
    use crate::native_surface::{NativeSurface, SurfaceFit};
    use crate::runtime::{Cx, Env, Runtime};

    type State = (NativeSurface, crate::Live<f32>);
    fn view((s, live_rot): &State, _: &mut Cx<State>) -> El {
        row()
            .size(200.0, 40.0)
            // 0: plain upright sibling right before a turned layer
            .child(el().size(20.0, 20.0).native_surface(s, SurfaceFit::Fill))
            // 1: El::rotate
            .child(el().size(20.0, 20.0).native_surface(s, SurfaceFit::Fill).rotate(std::f32::consts::FRAC_PI_2))
            // 2: plain upright sibling right after a turned layer
            .child(el().size(20.0, 20.0).native_surface(s, SurfaceFit::Fill))
            // 3: ancestor El::live_rotation
            .child(
                el().size(20.0, 20.0)
                    .live_rotation(live_rot)
                    .child(el().size(20.0, 20.0).native_surface(s, SurfaceFit::Fill)),
            )
            // 4: integer-aligned square clip (scissor-only, stays inline in window pass)
            .child(
                el().size(20.0, 20.0)
                    .clip_soft(0.0)
                    .child(el().size(20.0, 20.0).native_surface(s, SurfaceFit::Fill)),
            )
            // 5: single rounded clip (applied per-draw without opening a layer, so DComp punch still works)
            .child(
                el().size(20.0, 20.0)
                    .clip_rounded(6.0)
                    .child(el().size(20.0, 20.0).native_surface(s, SurfaceFit::Fill)),
            )
            // 6: blurred subtree (isolates into offscreen target)
            .child(
                el().size(20.0, 20.0)
                    .blur(4.0)
                    .child(el().size(20.0, 20.0).native_surface(s, SurfaceFit::Fill)),
            )
            // 7: faded multi-child group (isolates)
            .child(
                el().size(20.0, 20.0)
                    .opacity(0.5)
                    .child(el().size(20.0, 20.0).native_surface(s, SurfaceFit::Fill))
                    .child(el().size(8.0, 8.0).fill(crate::Color::WHITE)),
            )
    }

    let surface = NativeSurface::new();
    let live_rot = crate::Live::new(0.25_f32);
    let mut rt = Runtime::new((surface, live_rot), view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.surfaces.len(), 8);
    assert_eq!(
        crate::render::isolated_surfaces(&rt.surfaces, &rt.instances),
        vec![false, true, false, true, false, false, true, true],
        "rotated, live_rotation, blurred and faded layers isolate; upright, scissor and single rounded clips stay inline"
    );
}

#[test]
fn layered_clip_entering_rotated_layer_unlayers_immediately_and_retires_visual_once_drawn() {
    use crate::el::{El, el};
    use crate::native_surface::{NativeSurface, SurfaceFit};
    use crate::runtime::{Cx, Env, Runtime};

    fn view((s, angle): &(NativeSurface, f32), _: &mut Cx<(NativeSurface, f32)>) -> El {
        el().size(64.0, 36.0).native_surface(s, SurfaceFit::Fill).rotate(*angle)
    }

    let surface = NativeSurface::new();
    let mut rt_upright = Runtime::new((surface.clone(), 0.0), view, (64.0, 36.0), Env::new(true, 1.0));
    rt_upright.frame(0.0);
    let mut rt_turned = Runtime::new((surface, std::f32::consts::FRAC_PI_2), view, (64.0, 36.0), Env::new(true, 1.0));
    rt_turned.frame(0.0);

    // Upright rect of the surface is unchanged under rotation (the turn lives on the enclosing
    // Kind::Layer), so still alone stays true; isolated_surfaces must drop ready on Frame N.
    assert_eq!(rt_upright.surfaces[0].rect, rt_turned.surfaces[0].rect);
    assert_eq!(crate::render::isolated_surfaces(&rt_upright.surfaces, &rt_upright.instances), vec![false]);
    assert_eq!(crate::render::isolated_surfaces(&rt_turned.surfaces, &rt_turned.instances), vec![true]);

    let mut phase = Phase::Layered { size: (64, 36), at: (0, 0) };
    // Still upright: keeps punching.
    let isolated_upright = crate::render::isolated_surfaces(&rt_upright.surfaces, &rt_upright.instances)[0];
    assert_eq!(
        step(&mut phase, Seen { still: true, ready: !isolated_upright, showing: true, size: (64, 36), at: (0, 0) }),
        Effect::Punch
    );
    assert_eq!(phase, Phase::Layered { size: (64, 36), at: (0, 0) });

    // Enters El::rotate on this frame: immediately leaves Phase::Layered with Effect::Ask(None).
    let isolated_turned = crate::render::isolated_surfaces(&rt_turned.surfaces, &rt_turned.instances)[0];
    assert_eq!(
        step(&mut phase, Seen { still: true, ready: !isolated_turned, showing: true, size: (64, 36), at: (0, 0) }),
        Effect::Ask(None)
    );
    assert_eq!(phase, Phase::Drawn);

    // Once back in Phase::Drawn, retiring the kept DirectComposition visual removes it (while
    // Phase::Layered keeps its visual).
    let mut kept = Some((42u32, 7u64));
    let mut removed = Vec::new();
    assert!(!retire_drawn_visual(Phase::Layered { size: (64, 36), at: (0, 0) }, &mut kept, |v| removed.push(*v)));
    assert_eq!(kept, Some((42, 7)));
    assert!(removed.is_empty());

    assert!(retire_drawn_visual(Phase::Drawn, &mut kept, |v| removed.push(*v)));
    assert_eq!(kept, None);
    assert_eq!(removed, vec![42]);

    // Belt-and-suspenders: if drawn() ever observes isolated while still Phase::Layered,
    // needs_frame requests another frame rather than stranding the clip in Phase::Layered.
    let mut layers = VideoLayers::default();
    let mut entry = test_entry(Phase::Layered { size: (64, 36), at: (0, 0) });
    entry.isolated = true;
    layers.entries.push(entry);
    assert!(
        layers.needs_frame_with(|_, size| size == (64, 36)),
        "an isolated Layered clip must request a frame to unlayer"
    );
}

#[test]
fn transparent_dcomp_window_settles_idle_after_opaque_after_without_spinning() {
    use crate::window::win32::handover::hold_premultiplied;
    use rune_gpu::CompositeAlphaMode::PreMultiplied;

    let t0 = crate::time::now();

    // Every GPU vendor (AMD, Intel, NVIDIA, WARP): a transparent DirectComposition window
    // configured with PreMultiplied holds premultiplied alpha and passes fixed_alpha = true.
    for vendor in [0x1002_u32, 0x8086, 0x10DE, 0x1414] {
        let mut layers = VideoLayers::default();
        layers.hold_premultiplied(hold_premultiplied(true, vendor, PreMultiplied));

        // Initial static frame at t0, then idle past OPAQUE_AFTER (2 s) and beyond.
        for step in [0, 1, 2, 3, 5] {
            let now = t0 + OPAQUE_AFTER * step;
            let mut out = Frame::default();
            layers.finish_frame(false, true, true, Some(now), &mut out);
            assert_eq!(layers.opaque_deadline(), None, "vendor {vendor:#x} step {step}");
            assert!(!layers.opaque_due(|| now + OPAQUE_AFTER), "vendor {vendor:#x} step {step}");
            assert!(!layers.needs_frame(), "vendor {vendor:#x} step {step}");
            assert!(!out.again, "vendor {vendor:#x} step {step} must not spin");
            assert_eq!(layers.take_alpha(), None, "vendor {vendor:#x} step {step}");
        }
    }

    // Defense-in-depth: even if hold were false and an opaque switch was previously armed or
    // queued, fixed_alpha = true clears it and settles idle without requesting rebind_alpha.
    let mut layers = VideoLayers::default();
    let mut out = Frame::default();
    layers.finish_frame(false, true, false, Some(t0), &mut out);
    assert!(layers.opaque_deadline().is_some());
    layers.finish_frame(false, true, false, Some(t0 + OPAQUE_AFTER), &mut out);
    assert!(layers.needs_frame());
    let mut out = Frame::default();
    layers.finish_frame(false, true, true, Some(t0 + OPAQUE_AFTER * 2), &mut out);
    assert_eq!(layers.opaque_deadline(), None);
    assert!(!layers.opaque_due(|| t0 + OPAQUE_AFTER * 3));
    assert!(!layers.needs_frame());
    assert!(!out.again);
    assert_eq!(layers.take_alpha(), None);

    // A transparent window that fell back to Opaque (transparency unavailable) must also never
    // request pending_alpha = Some(true) when a video clip wants a layer, since rebind_alpha
    // is a no-op for transparent windows.
    let mut layers = VideoLayers::default();
    let mut out = Frame::default();
    layers.finish_frame(true, false, true, Some(t0), &mut out);
    assert!(!out.again);
    assert!(!layers.needs_frame());
    assert_eq!(layers.take_alpha(), None);

    // Preserves out.again already set by a clip entering Phase::Placing on a transparent window.
    let mut layers = VideoLayers::default();
    layers.hold_premultiplied(true);
    let mut out = Frame { punched: Vec::new(), again: true };
    layers.finish_frame(true, true, true, Some(t0), &mut out);
    assert!(out.again, "fixed_alpha must preserve out.again set by Placing video clips");
    assert_eq!(layers.take_alpha(), None);

    // Enabling hold_premultiplied(true) also cancels an already-queued opaque downgrade.
    let mut layers = VideoLayers::default();
    let mut out = Frame::default();
    layers.finish_frame(false, true, false, Some(t0), &mut out);
    layers.finish_frame(false, true, false, Some(t0 + OPAQUE_AFTER), &mut out);
    layers.hold_premultiplied(true);
    assert!(!layers.needs_frame());
    assert_eq!(layers.opaque_deadline(), None);
    assert_eq!(layers.take_alpha(), None);
}

#[derive(Default)]
struct FakeLayerHost {
    showing: bool,
    asks: Vec<(usize, Option<(u32, u32)>)>,
    unlayered: Vec<usize>,
    shown: Vec<(usize, (i32, i32))>,
    released: Vec<usize>,
    commits: usize,
}

impl FakeLayerHost {
    fn clear_log(&mut self) {
        self.asks.clear();
        self.unlayered.clear();
        self.shown.clear();
        self.released.clear();
        self.commits = 0;
    }

    fn run(&mut self, layers: &mut VideoLayers, draws: &[SurfaceDraw], env: FrameEnv) -> Frame {
        let showing = self.showing;
        let asks = &mut self.asks;
        let unlayered = &mut self.unlayered;
        let shown = &mut self.shown;
        let released = &mut self.released;
        let commits = &mut self.commits;
        layers.frame_with(
            draws,
            &[],
            env,
            |video, ask| {
                asks.push((Arc::as_ptr(video) as usize, ask));
                let active = showing && ask.is_some();
                LayerStatus {
                    running: true,
                    refused: false,
                    showing: active,
                    surface: active.then_some(LayerSurface { id: 1, handle: 1 }),
                }
            },
            |_, surface| unlayered.push(surface.key()),
            |entry, _, at| {
                shown.push((entry.key, at));
                Ok(())
            },
            |entry| released.push(entry.key),
            || *commits += 1,
        )
    }
}

fn test_player_with_frame() -> (crate::Player, usize, usize) {
    use crate::native_surface::{ByteFrame, ColorInfo, Format};

    let player = crate::Player::file("missing.mp4");
    player
        .surface()
        .push_bytes(
            ByteFrame {
                width: 4,
                height: 2,
                format: Format::Bgra,
                color: ColorInfo::default(),
                planes: [vec![0; 32], vec![]],
            },
            1,
        )
        .expect("push synthetic test frame");
    let key = player.surface().key();
    let video_id = Arc::as_ptr(&crate::video::surface_shared(player.surface()).expect("player surface carries video")) as usize;
    (player, key, video_id)
}

fn ready_env(now: Instant) -> FrameEnv {
    FrameEnv {
        handed: Some(now),
        premultiplied: true,
        punch_ready: true,
        fixed_alpha: false,
        enabled: true,
    }
}

fn loupe_draw(surface: &NativeSurface, rect: [f32; 4]) -> SurfaceDraw {
    use crate::el::Align;
    use crate::native_surface::{ImageFilter, SurfacePlace};

    SurfaceDraw::new(surface.clone(), rect)
        .with_place(SurfacePlace { anchor: [Align::Start; 2], unscaled: true })
        .with_image_filter(ImageFilter::Nearest)
}

#[test]
fn drawn_multiple_times_detects_shared_surface_keys_only() {
    let (player_a, key_a, _) = test_player_with_frame();
    let (player_b, key_b, _) = test_player_with_frame();
    let plain = NativeSurface::new();
    let plain_key = plain.key();

    let main_a = SurfaceDraw::new(player_a.surface().clone(), [0.0, 0.0, 64.0, 32.0]);
    let loupe_a = loupe_draw(player_a.surface(), [80.0, 0.0, 32.0, 16.0]);
    let main_b = SurfaceDraw::new(player_b.surface().clone(), [160.0, 0.0, 64.0, 32.0]);
    let plain_draw = SurfaceDraw::new(plain, [240.0, 0.0, 16.0, 16.0]);

    assert!(!drawn_multiple_times(&[], key_a));
    assert!(!drawn_multiple_times(std::slice::from_ref(&main_a), key_a));

    let distinct = [main_a.clone(), main_b.clone()];
    assert!(!drawn_multiple_times(&distinct, key_a));
    assert!(!drawn_multiple_times(&distinct, key_b));

    let mixed = [main_a.clone(), plain_draw, main_b, loupe_a.clone()];
    assert!(drawn_multiple_times(&mixed, key_a));
    assert!(!drawn_multiple_times(&mixed, key_b));
    assert!(!drawn_multiple_times(&mixed, plain_key));

    let triple = [main_a.clone(), main_a, loupe_a];
    assert!(drawn_multiple_times(&triple, key_a));
}

#[test]
fn duplicate_video_draw_never_promotes_or_punches_while_sibling_layers() {
    let t0 = crate::time::now();
    let (player_a, key_a, vid_a) = test_player_with_frame();
    let (player_b, key_b, vid_b) = test_player_with_frame();

    let a_main = SurfaceDraw::new(player_a.surface().clone(), [10.0, 20.0, 64.0, 32.0]);
    let a_loupe = loupe_draw(player_a.surface(), [100.0, 20.0, 32.0, 16.0]);
    let b_main = SurfaceDraw::new(player_b.surface().clone(), [200.0, 20.0, 64.0, 32.0]);
    let draws = [a_main.clone(), b_main, a_loupe.clone()];

    let mut layers = VideoLayers::default();
    let mut host = FakeLayerHost { showing: true, ..FakeLayerHost::default() };

    let f1 = host.run(&mut layers, &draws, ready_env(t0));
    assert!(f1.punched.is_empty());
    assert!(!f1.again);

    let f2 = host.run(&mut layers, &draws, ready_env(t0));
    assert!(f2.punched.is_empty());
    assert!(f2.again, "single-draw sibling enters Phase::Placing");

    let f3 = host.run(&mut layers, &draws, ready_env(t0));
    assert_eq!(f3.punched, vec![key_b], "only the single-draw sibling may be punched");
    assert!(!f3.again);

    let f4 = host.run(&mut layers, &draws, ready_env(t0));
    assert_eq!(f4.punched, vec![key_b]);
    assert!(!f4.again);

    let entry_a = layers.entries.iter().find(|e| e.key == key_a).expect("entry a kept");
    let entry_b = layers.entries.iter().find(|e| e.key == key_b).expect("entry b kept");
    assert_eq!(entry_a.phase, Phase::Drawn);
    assert_eq!(entry_b.phase, Phase::Layered { size: (64, 32), at: (200, 20) });
    assert!(
        host.asks.iter().all(|&(vid, ask)| vid != vid_a || ask.is_none()),
        "duplicated clip must never request a DirectComposition layer"
    );
    assert!(host.asks.iter().any(|&(vid, ask)| vid == vid_b && ask == Some((64, 32))));
    assert_eq!(host.shown, vec![(key_b, (200, 20))]);
    assert!(host.unlayered.is_empty());
    assert!(host.released.is_empty());
    assert_eq!(host.commits, 0);

    // When only a duplicated clip is drawn on an opaque window, it must not request a swap-chain
    // switch to premultiplied alpha.
    let mut opaque_layers = VideoLayers::default();
    let mut opaque_host = FakeLayerHost { showing: true, ..FakeLayerHost::default() };
    let opaque_env = FrameEnv { premultiplied: false, ..ready_env(t0) };
    let dup_only = [a_main, a_loupe];
    for _ in 0..3 {
        let frame = opaque_host.run(&mut opaque_layers, &dup_only, opaque_env);
        assert!(frame.punched.is_empty());
        assert!(!frame.again);
        assert_eq!(opaque_layers.take_alpha(), None);
    }
}

#[test]
fn layered_video_unlayers_immediately_when_second_draw_appears_and_repromotes_when_closed() {
    let t0 = crate::time::now();
    let t1 = t0 + Duration::from_millis(16);
    let (player, key, vid) = test_player_with_frame();
    let main = SurfaceDraw::new(player.surface().clone(), [10.0, 20.0, 64.0, 32.0]);
    let loupe = loupe_draw(player.surface(), [100.0, 20.0, 32.0, 16.0]);

    let mut layers = VideoLayers::default();
    let mut host = FakeLayerHost::default();

    // Frames 1-3: promote single-draw clip to Phase::Layered.
    let f1 = host.run(&mut layers, std::slice::from_ref(&main), ready_env(t0));
    assert!(f1.punched.is_empty());
    let f2 = host.run(&mut layers, std::slice::from_ref(&main), ready_env(t0));
    assert!(f2.punched.is_empty() && f2.again);
    host.showing = true;
    let f3 = host.run(&mut layers, std::slice::from_ref(&main), ready_env(t0));
    assert_eq!(f3.punched, vec![key]);
    assert_eq!(layers.entries[0].phase, Phase::Layered { size: (64, 32), at: (10, 20) });

    // Frame 4: a second draw of the same surface appears while the first draw stays still.
    // The clip must unlayer immediately on this frame without punching either draw.
    host.clear_log();
    let both = [main.clone(), loupe];
    let f4 = host.run(&mut layers, &both, ready_env(t1));
    assert!(f4.punched.is_empty(), "neither draw may be punched when drawn twice");
    assert!(!f4.again);
    assert_eq!(layers.entries[0].phase, Phase::Drawn);
    assert_eq!(host.asks, vec![(vid, Some((64, 32))), (vid, None)]);
    assert_eq!(host.unlayered, vec![key], "unlayer must push the live picture before prepare");
    assert!(host.shown.is_empty());
    assert!(host.released.is_empty());
    assert_eq!(host.commits, 0);
    assert_eq!(layers.opaque_deadline(), Some(t1 + OPAQUE_AFTER));

    // Frame 5: staying on two draws keeps Phase::Drawn with no redundant unlayer or layer ask.
    host.showing = false;
    host.clear_log();
    let f5 = host.run(&mut layers, &both, ready_env(t1));
    assert!(f5.punched.is_empty());
    assert!(!f5.again);
    assert_eq!(layers.entries[0].phase, Phase::Drawn);
    assert_eq!(host.asks, vec![(vid, None)]);
    assert!(host.unlayered.is_empty());

    // Frame 6: closing the second draw lets the still single draw re-enter Phase::Placing.
    host.clear_log();
    let f6 = host.run(&mut layers, std::slice::from_ref(&main), ready_env(t1));
    assert!(f6.punched.is_empty());
    assert!(f6.again);
    assert_eq!(layers.entries[0].phase, Phase::Placing { size: (64, 32) });
    assert_eq!(host.asks, vec![(vid, None), (vid, Some((64, 32)))]);
    assert_eq!(layers.opaque_deadline(), None);

    // Frame 7: once the decoder reports a picture on the new layer, punching resumes.
    host.showing = true;
    host.clear_log();
    let f7 = host.run(&mut layers, std::slice::from_ref(&main), ready_env(t1));
    assert_eq!(f7.punched, vec![key]);
    assert!(!f7.again);
    assert_eq!(layers.entries[0].phase, Phase::Layered { size: (64, 32), at: (10, 20) });
    assert_eq!(host.shown, vec![(key, (10, 20))]);
}

#[test]
fn duplicate_inserted_before_layered_draw_still_unlayers_immediately() {
    let t0 = crate::time::now();
    let (player, key, vid) = test_player_with_frame();
    let main = SurfaceDraw::new(player.surface().clone(), [10.0, 20.0, 64.0, 32.0]);
    let loupe = loupe_draw(player.surface(), [100.0, 20.0, 32.0, 16.0]);

    let mut layers = VideoLayers::default();
    let mut host = FakeLayerHost::default();
    assert!(host.run(&mut layers, std::slice::from_ref(&main), ready_env(t0)).punched.is_empty());
    assert!(host.run(&mut layers, std::slice::from_ref(&main), ready_env(t0)).again);
    host.showing = true;
    let promoted = host.run(&mut layers, std::slice::from_ref(&main), ready_env(t0));
    assert_eq!(promoted.punched, vec![key]);

    host.clear_log();
    let reversed = [loupe, main];
    let frame = host.run(&mut layers, &reversed, ready_env(t0));
    assert!(frame.punched.is_empty());
    assert!(!frame.again);
    assert_eq!(layers.entries[0].phase, Phase::Drawn);
    assert_eq!(host.asks, vec![(vid, Some((64, 32))), (vid, None)]);
    assert_eq!(host.unlayered, vec![key]);
    assert!(host.shown.is_empty());
    assert!(host.released.is_empty());
    assert_eq!(host.commits, 0);
}

#[test]
fn placing_video_aborts_without_showing_or_punching_when_second_draw_appears() {
    let t0 = crate::time::now();
    let (player, _, vid) = test_player_with_frame();
    let main = SurfaceDraw::new(player.surface().clone(), [10.0, 20.0, 64.0, 32.0]);
    let loupe = loupe_draw(player.surface(), [100.0, 20.0, 32.0, 16.0]);

    let mut layers = VideoLayers::default();
    let mut host = FakeLayerHost::default();
    assert!(host.run(&mut layers, std::slice::from_ref(&main), ready_env(t0)).punched.is_empty());
    let placing = host.run(&mut layers, std::slice::from_ref(&main), ready_env(t0));
    assert!(placing.again);
    assert_eq!(layers.entries[0].phase, Phase::Placing { size: (64, 32) });

    // Even if the decoder finishes its first layer picture on this frame, the new duplicate
    // must abort Placing before Show runs.
    host.showing = true;
    host.clear_log();
    let frame = host.run(&mut layers, &[main, loupe], ready_env(t0));
    assert!(frame.punched.is_empty());
    assert!(!frame.again);
    assert_eq!(layers.entries[0].phase, Phase::Drawn);
    assert_eq!(host.asks, vec![(vid, Some((64, 32))), (vid, None)]);
    assert!(host.shown.is_empty());
    assert!(host.unlayered.is_empty());
    assert!(host.released.is_empty());
    assert_eq!(host.commits, 0);
}
