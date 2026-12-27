use super::*;

fn effects(state: &mut SurfaceState, event: SurfaceEvent) -> Vec<SurfaceEffect> {
    step(state, event).into_iter().collect()
}

#[test]
fn prewarmed_xwayland_surface_stays_hidden_and_inert_until_first_show() {
    for input in [OverlayInput::All, OverlayInput::Regions, OverlayInput::None] {
        let mut state = SurfaceState::new(input, true);
        assert!(!state.shown(), "{input:?}: must start unmapped");
        assert_eq!(state.active_input(), OverlayInput::None, "{input:?}: must ignore events while hidden");
        assert!(!state.accepts_regions(), "{input:?}: warm_frame must not publish hit regions while hidden");

        let on_show = effects(&mut state, SurfaceEvent::Show);
        let expected = match input {
            OverlayInput::None => vec![SurfaceEffect::Drain, SurfaceEffect::MapAbove],
            OverlayInput::All | OverlayInput::Regions => vec![
                SurfaceEffect::Drain,
                SurfaceEffect::ApplyInput(input),
                SurfaceEffect::MapAbove,
                SurfaceEffect::StartWatch,
            ],
            OverlayInput::Legacy => unreachable!(),
        };
        assert_eq!(on_show, expected, "{input:?}: show must drain, apply input, map above, and start watch");
        assert!(state.shown());
        assert_eq!(state.active_input(), input);
        assert_eq!(state.accepts_regions(), input == OverlayInput::Regions);

        // Showing an already-shown surface does nothing.
        assert!(effects(&mut state, SurfaceEvent::Show).is_empty());
    }
}

#[test]
fn set_input_while_hidden_defers_to_show_without_touching_x11() {
    let mut state = SurfaceState::new(OverlayInput::Regions, true);
    assert!(effects(&mut state, SurfaceEvent::SetInput(OverlayInput::All)).is_empty());
    assert!(!state.shown());
    assert_eq!(state.active_input(), OverlayInput::None);
    assert!(!state.accepts_regions());

    assert_eq!(
        effects(&mut state, SurfaceEvent::Show),
        vec![
            SurfaceEffect::Drain,
            SurfaceEffect::ApplyInput(OverlayInput::All),
            SurfaceEffect::MapAbove,
            SurfaceEffect::StartWatch,
        ],
    );
    assert_eq!(state.active_input(), OverlayInput::All);

    // Turning input off before show keeps the watch dormant until input turns back on while shown.
    let mut deferred = SurfaceState::new(OverlayInput::Regions, true);
    assert!(effects(&mut deferred, SurfaceEvent::SetInput(OverlayInput::None)).is_empty());
    assert_eq!(effects(&mut deferred, SurfaceEvent::Show), vec![SurfaceEffect::Drain, SurfaceEffect::MapAbove]);
    assert_eq!(deferred.active_input(), OverlayInput::None);
    assert_eq!(
        effects(&mut deferred, SurfaceEvent::SetInput(OverlayInput::Regions)),
        vec![SurfaceEffect::ApplyInput(OverlayInput::Regions), SurfaceEffect::StartWatch],
    );
    assert!(deferred.accepts_regions());
    // Subsequent shown input changes do not start a second watch.
    assert_eq!(
        effects(&mut deferred, SurfaceEvent::SetInput(OverlayInput::All)),
        vec![SurfaceEffect::ApplyInput(OverlayInput::All)],
    );
}

#[test]
fn surface_made_without_input_or_waker_stays_click_through_on_set_input() {
    for (initial, has_wake) in [(OverlayInput::None, true), (OverlayInput::Regions, false)] {
        let mut state = SurfaceState::new(initial, has_wake);
        assert!(effects(&mut state, SurfaceEvent::SetInput(OverlayInput::All)).is_empty());
        assert_eq!(effects(&mut state, SurfaceEvent::Show), vec![SurfaceEffect::Drain, SurfaceEffect::MapAbove]);
        assert_eq!(state.active_input(), OverlayInput::None);
        assert!(effects(&mut state, SurfaceEvent::SetInput(OverlayInput::Regions)).is_empty());
        assert!(!state.accepts_regions());
    }
}

#[test]
fn only_an_opted_in_overlay_takes_the_pointer_on_xwayland() {
    assert!(xwayland_allowed(OverlayInput::None, KeyPolicy::None, false), "a HUD always may");
    assert!(!xwayland_allowed(OverlayInput::All, KeyPolicy::None, false), "off by default");
    assert!(!xwayland_allowed(OverlayInput::Regions, KeyPolicy::None, false));
    assert!(xwayland_allowed(OverlayInput::All, KeyPolicy::None, true));
    assert!(xwayland_allowed(OverlayInput::Regions, KeyPolicy::None, true));
    assert!(!xwayland_allowed(OverlayInput::All, KeyPolicy::OnDemand, true), "never keys");
}

#[test]
fn xwayland_viewport_and_pointer_bounds_cover_full_window_at_gnome_125_scaling() {
    #[derive(Default)]
    struct State {
        moves: Vec<(f32, f32)>,
        presses: u32,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        crate::el()
            .key("canvas")
            .w_full()
            .h_full()
            .hit()
            .on_pointer_move_local(|s: &mut State, p, _| s.moves.push((p.x, p.y)))
            .on_press(|s: &mut State| s.presses += 1)
    }

    let app_spec = AppSpec::new("annotate", (960.0, 600.0), State::default, view);
    let options = OverlayOptions {
        placement: Some(OverlayPlacement::FullScreen),
        input: OverlayInput::Regions,
        xwayland_input: true,
        ..Default::default()
    };
    let (overlay, _) = Overlay::new(
        OverlaySpec::new("annotate", app_spec.size, view).options(options),
        State::default(),
        &app_spec,
    );
    let Overlay { mut core, rt, compositor, setup, on_availability, on_outside_press, on_outside_press_detail, on_placement, on_displays, on_active_space, on_frame_drawn, shared, after_hidden_slot, after_presented_slot, after_committed_slot } = overlay;
    let mut app = app::TypedOverlayApp { rt, compositor, setup, on_availability, on_outside_press, on_outside_press_detail, on_placement, on_displays, on_active_space, on_frame_drawn, shared, after_hidden_slot, after_presented_slot, after_committed_slot, scenes: &[] };
    core.presence = Presence::Shown { occluded: false };

    // Before syncing to XWayland's RandR window (3072x1920 at Xft scale 2.0), the overlay held
    // Wayland's integer-scale size (960x600 -> 1920x1200 px).
    let actual = crate::platform::x11::xwayland::logical_size((3072, 1920), 2.0);
    assert_eq!(actual, (1536.0, 960.0));
    assert!(
        core.sync_xwayland_size((1920, 1200), (960.0, 600.0), 2.0, actual, 2.0, 8192),
        "stale 960x600 viewport and 1920x1200 swapchain must rescale to XWayland's 1536x960 / 3072x1920"
    );
    assert_eq!(core.at.size, (1536.0, 960.0));
    assert_eq!(surface::overlay_surface_size(core.at.size, 2.0, 8192), (3072, 1920));

    // Once rescaled, the layout root and hit regions span the full 1536x960 XWayland window.
    app.rt.set_viewport(core.at.size, 2.0);
    app.rt.frame(0.0);
    assert_eq!(app.rt.presented("canvas").unwrap().0, [0.0, 0.0, 1536.0, 960.0]);
    assert_eq!(app.rt.hit_regions(), &[[0.0, 0.0, 1536.0, 960.0]]);

    // Already-synced surfaces do not trigger redundant swapchain reconfigurations.
    assert!(
        !core.sync_xwayland_size((3072, 1920), app.rt.window_viewport(), 2.0, actual, 2.0, 8192),
        "matching swapchain, viewport, and scale must not rescale again"
    );

    // Pointer events near the right and bottom edges (past 960x600) are accepted and hit the canvas.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        use crate::platform::layer_shell::Input;
        for ev in [Input::Move(1500.0, 940.0), Input::Button(true), Input::Button(false)] {
            core.surface_input(&mut app, ev);
        }
        app.rt.frame(0.0);
        assert!(
            app.rt.state.moves.contains(&(1500.0, 940.0)),
            "pointer at (1500, 940) inside 1536x960 XWayland window must reach the overlay, got {:?}",
            app.rt.state.moves
        );
        assert_eq!(app.rt.state.presses, 1, "press near right/bottom edge must hit the canvas");
    }

    // 100% scaling default (1920x1200 at 1.0x) stays 1920x1200 and needs no rescale when matching.
    let default_100 = crate::platform::x11::xwayland::logical_size((1920, 1200), 1.0);
    assert_eq!(default_100, (1920.0, 1200.0));
    assert!(!xwayland_needs_rescale((1920, 1200), (1920.0, 1200.0), 1.0, default_100, 1.0, 8192));
}
