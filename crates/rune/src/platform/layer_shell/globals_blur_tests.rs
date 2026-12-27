//! Background blur on layer-shell overlays: translucent overlays that show again, rest when hidden,
//! follow blur capability changes, and blur without layer shell.

use super::*;

#[test]
fn a_translucent_overlay_shown_again_binds_nothing_for_its_blur() -> std::io::Result<()> {
    use crate::WindowBackdrop;
    use crate::platform::wayland::backdrop::SurfaceBlur;
    use crate::platform::wayland::backdrop::region::RegionSpec;

    let placement = Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    let options = OverlayOptions::default();

    for (label, blur_mode, expected_mgr_binds, expected_active) in [
        ("none", MockBlur::None, 0usize, WindowBackdrop::None),
        ("ext", MockBlur::Ext { initial_caps: 1 }, 1usize, WindowBackdrop::Blur),
        #[cfg(feature = "kde-blur")]
        ("kde", MockBlur::Kde, 1usize, WindowBackdrop::Blur),
        #[cfg(not(feature = "kde-blur"))]
        ("kde", MockBlur::Kde, 0usize, WindowBackdrop::None),
    ] {
        let (client, server) = UnixStream::pair()?;
        let (counts, server_thread) = spawn_counting_compositor_with(server, false, true, blur_mode);
        let Ok(host) = Connection::from_socket(client) else {
            return Ok(());
        };
        let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
            NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
        ));

        let show = || {
            let surface = super::super::super::LayerSurface::new(display, "menu", placement, true, &options, Some(5), false)
                .expect("menu");
            let (raw_display, raw_window) = surface.raw_handles();
            let mut blur = SurfaceBlur::from_raw_handles(raw_display, raw_window).expect("blur controller");
            let outcome = blur.sync_backdrop(
                WindowBackdrop::Blur,
                true,
                Some(rune_gpu::CompositeAlphaMode::PreMultiplied),
                false,
                RegionSpec::from_surface((200, 100), 1.0, 0.0),
                &[],
                false,
                1.0,
                true,
                false,
            );
            assert_eq!(outcome.active, expected_active, "blur mode {label}");
            let holder = surface.globals_handle();
            drop(blur);
            drop(surface);
            holder
        };

        let snapshot = || {
            host.roundtrip().unwrap();
            let c = counts.lock().unwrap();
            let ext_binds = c.binds.get("ext_background_effect_manager_v1").copied().unwrap_or(0);
            let kde_binds = c.binds.get("org_kde_kwin_blur_manager").copied().unwrap_or(0);
            (c.get_registry, c.binds.get("wl_compositor").copied().unwrap_or(0), ext_binds + kde_binds, c.syncs)
        };

        let holder = show();
        let (reg1, comp1, mgr1, sync1) = snapshot();
        assert_eq!((reg1, comp1, mgr1), (1, 1, expected_mgr_binds), "first show counts ({label})");

        for _ in 0..5 {
            let _ = show();
        }
        let (reg6, comp6, mgr6, sync6) = snapshot();
        assert_eq!((reg6, comp6, mgr6), (1, 1, expected_mgr_binds), "six-show counts ({label})");
        // Only the second `snapshot()`'s own `host.roundtrip()` adds a sync; the 5 repeat shows add 0.
        assert_eq!(sync6 - sync1, 1, "repeat shows must send 0 wl_display.sync roundtrips ({label})");

        drop(holder);
        drop(host);
        server_thread.join().unwrap();

        let c = counts.lock().unwrap();
        if matches!(blur_mode, MockBlur::Ext { .. }) {
            assert_eq!(c.ext_blur_destroyed, 1, "ext blur manager destroyed once on last holder drop");
            assert_eq!(c.ext_blur_surfaces_created, 6);
            assert_eq!(c.ext_blur_surfaces_destroyed, 6);
        } else if matches!(blur_mode, MockBlur::Kde) {
            let expected = if cfg!(feature = "kde-blur") { 6 } else { 0 };
            assert_eq!(c.kde_blur_created, expected);
            assert_eq!(c.kde_blur_unset, expected);
        }
    }
    Ok(())
}

#[test]
fn a_hidden_translucent_overlay_rests_after_a_hotplug() -> std::io::Result<()> {
    use crate::platform::wayland::backdrop::SurfaceBlur;
    use crate::window::wayland_wake::{Effect, Event, State, step};

    let placement = Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    let options = OverlayOptions::default();
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (counts, server_thread) = spawn_counting_compositor(server, false);
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));

    // A prewarmed overlay before its first show: a live layer surface, hidden, with its blur.
    let mut hidden = super::super::super::LayerSurface::new(display, "launcher", placement, true, &options, Some(5), false)
        .expect("launcher");
    let (raw_display, raw_window) = hidden.raw_handles();
    let mut blur = SurfaceBlur::from_raw_handles(raw_display, raw_window).expect("blur controller");
    host.roundtrip().unwrap();
    let _ = hidden.drain();
    let _ = blur.poll_capability_change();
    assert!(!hidden.has_pending_events() && !blur.has_pending_events(), "at rest before the hotplug");

    // A display is plugged in: every wl_registry the client made is told of the new wl_output.
    let registries = counts.lock().unwrap().registries.clone();
    assert_eq!(registries.len(), 1, "expected one shared wl_registry");
    for registry in registries {
        let mut global = Vec::new();
        push_u32(&mut global, 9);
        push_str(&mut global, "wl_output");
        push_u32(&mut global, 4);
        send_msg(&mut server_tx, registry, 0, &global)?;
    }
    host.roundtrip().unwrap();

    // 100 turns of the loop in which the compositor says nothing more.
    let (mut wake, mut wakes) = (State::Watching, 0);
    for _ in 0..100 {
        let _ = hidden.drain();
        let _ = blur.poll_capability_change();
        let has_pending_events = hidden.has_pending_events() || blur.has_pending_events();
        for effect in step(&mut wake, Event::AboutToWait { wake_on_read: true, has_pending_events }) {
            if effect == Effect::SendWake {
                wakes += 1;
            }
        }
        let _ = step(&mut wake, Event::WakeReceived);
    }

    drop(blur);
    drop(hidden);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    assert_eq!(wakes, 0, "turns of 100 that sent WakeEvent::LayerPending");
    Ok(())
}

#[test]
fn a_hidden_translucent_overlay_dispatches_blur_capability_changes_and_rests() -> std::io::Result<()> {
    use crate::WindowBackdrop;
    use crate::platform::wayland::backdrop::SurfaceBlur;
    use crate::platform::wayland::backdrop::region::RegionSpec;
    use crate::window::wayland_wake::{Effect, Event, State, step};

    let placement = Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    let options = OverlayOptions::default();
    let (client, server) = UnixStream::pair()?;
    let mut server_tx = server.try_clone()?;
    let (counts, server_thread) =
        spawn_counting_compositor_with(server, false, true, MockBlur::Ext { initial_caps: 1 });
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));

    let mut hidden = super::super::super::LayerSurface::new(display, "prewarm-blur", placement, true, &options, Some(5), false)
        .expect("prewarm-blur");
    let (raw_display, raw_window) = hidden.raw_handles();
    let mut blur = SurfaceBlur::from_raw_handles(raw_display, raw_window).expect("blur controller");
    let sync = |blur: &mut SurfaceBlur| {
        blur.sync_backdrop(
            WindowBackdrop::Blur,
            true,
            Some(rune_gpu::CompositeAlphaMode::PreMultiplied),
            false,
            RegionSpec::from_surface((200, 100), 1.0, 0.0),
            &[],
            false,
            1.0,
            true,
            false,
        )
    };
    assert_eq!(sync(&mut blur).active, WindowBackdrop::Blur);
    host.roundtrip().unwrap();
    let _ = hidden.drain();
    assert!(!hidden.has_pending_events() && !blur.has_pending_events());

    let ext_mgr_id = counts.lock().unwrap().ext_manager_ids[0];

    // 1. Compositor revokes blur capability while the prewarmed overlay is hidden.
    send_msg(&mut server_tx, ext_mgr_id, 0, &0u32.to_ne_bytes())?;
    host.roundtrip().unwrap();
    let _ = hidden.drain();
    // Even after `hidden.drain()` drained the shared globals queue, `blur` must still report
    // pending work until `poll_capability_change` + `sync_backdrop` observe the capability change.
    assert!(blur.has_pending_events(), "surface blur must notice capability change drained by peer");
    assert!(blur.poll_capability_change(), "revoked capability must trigger re-sync");
    assert_eq!(sync(&mut blur).active, WindowBackdrop::None);

    let (mut wake, mut wakes) = (State::Watching, 0);
    for _ in 0..100 {
        let _ = hidden.drain();
        if blur.poll_capability_change() {
            let _ = sync(&mut blur);
        }
        let has_pending_events = hidden.has_pending_events() || blur.has_pending_events();
        for effect in step(&mut wake, Event::AboutToWait { wake_on_read: true, has_pending_events }) {
            if effect == Effect::SendWake {
                wakes += 1;
            }
        }
        let _ = step(&mut wake, Event::WakeReceived);
    }
    assert_eq!(wakes, 0, "hidden overlay must rest after syncing capability revocation");

    // 2. Compositor re-enables blur capability while still hidden; the blur region is re-applied
    //    and flushed ready for the first show, and the hidden loop rests again.
    send_msg(&mut server_tx, ext_mgr_id, 0, &1u32.to_ne_bytes())?;
    host.roundtrip().unwrap();
    let _ = hidden.drain();
    assert!(blur.poll_capability_change(), "restored capability must trigger re-sync");
    assert_eq!(sync(&mut blur).active, WindowBackdrop::Blur);
    assert!(!hidden.has_pending_events() && !blur.has_pending_events());

    host.roundtrip().unwrap();
    {
        let c = counts.lock().unwrap();
        assert_eq!(c.ext_blur_surfaces_created, 2, "blur surface created initially and recreated on re-grant");
        assert_eq!(c.ext_blur_surfaces_destroyed, 1, "blur surface destroyed on capability revocation");
        assert_eq!(c.ext_blur_region_sets, 2, "blur region set initially and re-applied on re-grant");
    }

    drop(blur);
    drop(hidden);
    drop(host);
    drop(server_tx);
    server_thread.join().unwrap();
    Ok(())
}

#[test]
fn blur_works_without_layer_shell_and_tears_down_cleanly_without_shutdown() -> std::io::Result<()> {
    use rune_wayland::globals::{GlobalListContents, registry_queue_init};
    use rune_wayland::protocol::wl_compositor::WlCompositor;
    use rune_wayland::protocol::wl_registry::WlRegistry;
    use rune_wayland::protocol::wl_surface::WlSurface;
    use rune_wayland::{Dispatch, QueueHandle};
    use winit::raw_window_handle::{RawWindowHandle, WaylandWindowHandle};

    use crate::WindowBackdrop;
    use crate::platform::wayland::backdrop::SurfaceBlur;
    use crate::platform::wayland::backdrop::region::RegionSpec;

    struct HostState;
    impl Dispatch<WlRegistry, GlobalListContents> for HostState {
        fn event(_: &mut Self, _: &WlRegistry, _: rune_wayland::protocol::wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WlCompositor, ()> for HostState {
        fn event(_: &mut Self, _: &WlCompositor, _: <WlCompositor as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<WlSurface, ()> for HostState {
        fn event(_: &mut Self, _: &WlSurface, _: <WlSurface as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    let (client, server) = UnixStream::pair()?;
    let (counts, server_thread) =
        spawn_counting_compositor_with(server, false, false, MockBlur::Ext { initial_caps: 1 });
    let Ok(host) = Connection::from_socket(client) else {
        return Ok(());
    };
    let (globals, queue) = registry_queue_init::<HostState>(&host).expect("host registry");
    let compositor = globals.bind::<WlCompositor, _, _>(&queue.handle(), 1..=6, ()).expect("compositor");
    let surface = compositor.create_surface(&queue.handle(), ());
    queue.flush().ok();

    let display = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).unwrap(),
    ));
    let window = RawWindowHandle::Wayland(WaylandWindowHandle::new(
        NonNull::new(surface.id().as_ptr().cast()).unwrap(),
    ));

    let mut blur = SurfaceBlur::from_raw_handles(display, window).expect("blur without layer-shell");
    // Attempting a layer surface on a compositor without zwlr_layer_shell_v1 fails cleanly and
    // reuses SharedGlobals without creating a second registry or re-binding wl_compositor.
    let placement = Placement {
        size: (200.0, 100.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Start,
        inset: 0.0,
    };
    assert!(matches!(
        super::super::super::LayerSurface::new(display, "no-shell", placement, true, &OverlayOptions::default(), None, false),
        Err(super::super::super::NewError::Unavailable),
    ));

    let outcome = blur.sync_backdrop(
        WindowBackdrop::Blur,
        true,
        Some(rune_gpu::CompositeAlphaMode::PreMultiplied),
        false,
        RegionSpec::from_surface((200, 100), 1.0, 0.0),
        &[],
        false,
        1.0,
        false,
        false,
    );
    assert_eq!(outcome.active, WindowBackdrop::Blur);

    // Dropping `blur` without calling `backdrop::shutdown()` tears down the shared controller
    // strictly before `host` closes the display (matching stack-unwind order on panic).
    drop(blur);
    surface.destroy();
    queue.flush().ok();
    drop(compositor);
    drop(globals);
    drop(queue);
    drop(host);
    server_thread.join().unwrap();

    let c = counts.lock().unwrap();
    // 1 registry + 1 compositor from the test harness `host`, plus 1 shared between blur & layer-shell check.
    assert_eq!(c.get_registry, 2);
    assert_eq!(c.binds.get("wl_compositor").copied().unwrap_or(0), 2);
    assert_eq!(c.ext_blur_destroyed, 1);
    assert_eq!(c.ext_blur_surfaces_created, 1);
    assert_eq!(c.ext_blur_surfaces_destroyed, 1);
    assert_eq!(c.ext_blur_region_sets, 1);
    Ok(())
}
