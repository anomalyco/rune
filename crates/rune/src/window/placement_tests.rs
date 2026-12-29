use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, Position, Size};

use super::*;
use crate::window::state::ReopenState;

fn sample_placement(
    position: (i32, i32),
    content_size: (u32, u32),
    scale: f64,
    maximized: bool,
    minimized: bool,
    full_screen: bool,
) -> WindowPlacement {
    WindowPlacement {
        position,
        content_position: position,
        content_size,
        scale,
        maximized,
        minimized,
        full_screen,
        restore: None,
        display: Some(((0, 0), (1920, 1080))),
        work_area: Some(((0, 0), (1920, 1040))),
    }
}

#[test]
fn placement_watch_performs_zero_queries_when_unregistered_or_clean() {
    let mut watch = PlacementWatch::default();
    let mut queries = 0usize;
    watch.mark_dirty();
    for _ in 0..5 {
        assert_eq!(
            watch.poll_if_watched(false, false, || {
                queries += 1;
                Some(sample_placement((10, 20), (800, 600), 1.0, false, false, false))
            }),
            None,
        );
    }
    assert_eq!(queries, 0, "apps without on_placement must never query the native window");

    // Opted-in but clean (no move/resize/state event): still zero native queries on idle turns.
    for _ in 0..5 {
        assert_eq!(
            watch.poll_if_watched(true, false, || {
                queries += 1;
                Some(sample_placement((10, 20), (800, 600), 1.0, false, false, false))
            }),
            None,
        );
    }
    assert_eq!(queries, 0, "clean idle turns must not query the native window");
}

#[test]
fn placement_watch_coalesces_bursts_deduplicates_and_tracks_state_changes() {
    let mut watch = PlacementWatch::default();
    let mut queries = 0usize;

    // Simulate a burst of WindowEvent::Moved notifications before idle.
    for _ in 0..12 {
        watch.mark_dirty();
    }
    let first = sample_placement((100, 200), (1000, 700), 2.0, false, false, false);
    assert_eq!(
        watch.poll_if_watched(true, false, || {
            queries += 1;
            Some(first)
        }),
        Some(first),
    );
    assert_eq!(queries, 1, "burst of move events coalesces into one native query at idle");

    // Redundant move landing on the exact same placement delivers nothing.
    watch.mark_dirty();
    assert_eq!(
        watch.poll_if_watched(true, false, || {
            queries += 1;
            Some(first)
        }),
        None,
    );
    assert_eq!(queries, 2);

    // Move to a new position delivers once.
    watch.mark_dirty();
    let moved = sample_placement((-500, -1300), (1500, 900), 1.0, false, false, false);
    assert_eq!(watch.poll_if_watched(true, false, || Some(moved)), Some(moved));

    // Maximize / minimize / full-screen transitions each deliver once.
    watch.mark_dirty();
    let maximized = sample_placement((-500, -1300), (1500, 900), 1.0, true, false, false);
    assert_eq!(watch.poll_if_watched(true, false, || Some(maximized)), Some(maximized));

    watch.mark_dirty();
    let minimized = sample_placement((-500, -1300), (1500, 900), 1.0, true, true, false);
    assert_eq!(watch.poll_if_watched(true, false, || Some(minimized)), Some(minimized));

    // macOS FullScreenWatch force_dirty catches full-screen flip even if dirty flag was false.
    let full = sample_placement((-500, -1300), (1500, 900), 1.0, false, false, true);
    assert_eq!(watch.poll_if_watched(true, true, || Some(full)), Some(full));
    assert_eq!(watch.last(), Some(full));

    // Wayland (sample returns None) clears dirty and delivers nothing.
    watch.mark_dirty();
    assert_eq!(watch.poll_if_watched(true, false, || None), None);
    assert_eq!(watch.poll_if_watched(true, false, || Some(first)), None);
}

#[test]
fn window_placement_logical_helpers_handle_valid_and_invalid_scales() {
    let mut p = sample_placement((300, 240), (2200, 1400), 2.0, false, false, false);
    p.work_area = Some(((0, 76), (3024, 1748)));
    assert_eq!(p.logical_position(), (150.0, 120.0));
    assert_eq!(p.logical_content_size(), (1100.0, 700.0));
    assert_eq!(p.logical_work_area(), Some(((0.0, 38.0), (1512.0, 874.0))));

    let mut neg = sample_placement((-500, -1300), (1500, 900), 1.0, false, false, false);
    neg.work_area = Some(((-1920, 25), (1920, 1055)));
    assert_eq!(neg.logical_position(), (-500.0, -1300.0));
    assert_eq!(neg.logical_content_size(), (1500.0, 900.0));
    assert_eq!(neg.logical_work_area(), Some(((-1920.0, 25.0), (1920.0, 1055.0))));

    assert_eq!(WindowPlacement::default().logical_work_area(), None);

    for bad_scale in [0.0, -2.0, f64::NAN, f64::INFINITY] {
        let bad = sample_placement((40, 80), (640, 480), bad_scale, false, false, false);
        assert_eq!(bad.logical_position(), (40.0, 80.0));
        assert_eq!(bad.logical_content_size(), (640.0, 480.0));
        assert_eq!(bad.logical_work_area(), Some(((0.0, 0.0), (1920.0, 1040.0))));
    }
}

#[test]
fn macos_physical_position_resolves_stacked_mixed_scale_displays_without_main_screen_error() {
    // Issue #2523 setup: 2x built-in display at (0, 0) and 1x external display above at negative y.
    let screens = [
        MacScreenBounds { origin_pt: (0.0, 0.0), size_pt: (1512.0, 982.0), scale: 2.0 },
        MacScreenBounds { origin_pt: (-500.0, -1440.0), size_pt: (2560.0, 1440.0), scale: 1.0 },
    ];

    // Saved on 1x external display while mainScreen (or current window screen) is 2x:
    // must NOT be halved to (-250, -650).
    let ext = resolve_mac_physical_position((-500, -1300), Some((1500, 900)), &screens, 2.0);
    assert_eq!(ext.logical_position, (-500.0, -1300.0));
    assert_eq!(ext.logical_size, Some((1500.0, 900.0)));

    // Saved on 2x built-in display ((150, 120) pt * 2 = (300, 240)) while mainScreen (or current
    // window screen on set_position) is 1x: must NOT be doubled to (300, 240).
    let builtin = resolve_mac_physical_position((300, 240), Some((2200, 1400)), &screens, 1.0);
    assert_eq!(builtin.logical_position, (150.0, 120.0));
    assert_eq!(builtin.logical_size, Some((1100.0, 700.0)));

    // Slightly off the left edge of the 1x external display picks nearest screen (1x).
    let off_edge = resolve_mac_physical_position((-520, -1300), None, &screens, 2.0);
    assert_eq!(off_edge.logical_position, (-520.0, -1300.0));
}

#[test]
fn macos_physical_position_resolves_side_by_side_overlay_even_in_physical_overlap() {
    // 2x built-in: physical [0..3024, 0..1964). 1x external to right: physical [1512..3432, 0..1080).
    // Note (1512, 0) lies inside BOTH physical rects!
    let screens = [
        MacScreenBounds { origin_pt: (0.0, 0.0), size_pt: (1512.0, 982.0), scale: 2.0 },
        MacScreenBounds { origin_pt: (1512.0, 0.0), size_pt: (1920.0, 1080.0), scale: 1.0 },
    ];

    // WindowOptions::overlay(&external_1x) passes both physical origin and physical size, matching
    // the 1x display exactly even in the physical overlap region.
    let overlay = resolve_mac_physical_position((1512, 0), Some((1920, 1080)), &screens, 2.0);
    assert_eq!(overlay.logical_position, (1512.0, 0.0));
    assert_eq!(overlay.logical_size, Some((1920.0, 1080.0)));

    // A bare overlapping coordinate without size falls back to fallback_scale.
    let ambiguous_2x = resolve_mac_physical_position((2000, 500), None, &screens, 2.0);
    assert_eq!(ambiguous_2x.logical_position, (1000.0, 250.0));
    let ambiguous_1x = resolve_mac_physical_position((2000, 500), None, &screens, 1.0);
    assert_eq!(ambiguous_1x.logical_position, (2000.0, 500.0));

    // Empty screen list falls back cleanly.
    let empty = resolve_mac_physical_position((300, 200), None, &[], 2.0);
    assert_eq!(empty.logical_position, (150.0, 100.0));
}

#[test]
fn apply_initial_position_attrs_handles_logical_macos_physical_and_non_macos() {
    let screens = [
        MacScreenBounds { origin_pt: (0.0, 0.0), size_pt: (1512.0, 982.0), scale: 2.0 },
        MacScreenBounds { origin_pt: (-500.0, -1440.0), size_pt: (2560.0, 1440.0), scale: 1.0 },
    ];

    // Explicit logical position always sets Position::Logical directly.
    let opts = WindowOptions::default();
    let attrs = opts.attributes("Test", (640.0, 480.0), None, true);
    let attrs = apply_initial_position_attrs(attrs, Some((2000.0, 500.0)), &opts, Some((&screens, 2.0)));
    assert_eq!(attrs.position, Some(Position::Logical(LogicalPosition::new(2000.0, 500.0))));

    // macOS physical WindowOptions::position resolves through target screen scale -> Position::Logical.
    let opts = { let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((-500, -1300)); __o.physical_size = Some((1500, 900)); __o };
    let attrs = opts.attributes("Test", (640.0, 480.0), None, true);
    let attrs = apply_initial_position_attrs(attrs, None, &opts, Some((&screens, 2.0)));
    assert_eq!(attrs.position, Some(Position::Logical(LogicalPosition::new(-500.0, -1300.0))));
    assert_eq!(attrs.inner_size, Some(Size::Logical(LogicalSize::new(1500.0, 900.0))));

    // Non-macOS leaves PhysicalPosition untouched.
    let attrs = opts.attributes("Test", (640.0, 480.0), None, true);
    let attrs = apply_initial_position_attrs(attrs, None, &opts, None);
    assert_eq!(attrs.position, Some(Position::Physical(PhysicalPosition::new(-500, -1300))));
}

#[test]
fn placement_to_reopen_state_uses_native_coordinate_space_per_platform() {
    // macOS side-by-side overlap: same physical (2000, 500), different scales -> unambiguous logical points!
    let on_2x = sample_placement((2000, 500), (2200, 1400), 2.0, false, false, false);
    assert_eq!(
        placement_to_reopen_state(on_2x, true, false),
        (
            Some(Position::Logical(LogicalPosition::new(1000.0, 250.0))),
            Some(RestoredSize::Logical(1100.0, 700.0)),
        ),
    );
    let on_1x = sample_placement((2000, 500), (1500, 900), 1.0, false, false, false);
    assert_eq!(
        placement_to_reopen_state(on_1x, true, false),
        (
            Some(Position::Logical(LogicalPosition::new(2000.0, 500.0))),
            Some(RestoredSize::Logical(1500.0, 900.0)),
        ),
    );

    // Windows maximized with OS restore frame: uses restore frame in physical pixels.
    let mut win_max = sample_placement((0, 0), (3840, 2100), 2.0, true, false, false);
    win_max.restore = Some(((1920 + 80, 120), (1200, 800)));
    assert_eq!(
        placement_to_reopen_state(win_max, false, false),
        (
            Some(Position::Physical(PhysicalPosition::new(2000, 120))),
            Some(RestoredSize::Physical(1200, 800)),
        ),
    );

    // Wayland: ignores position, keeps logical size.
    assert_eq!(
        placement_to_reopen_state(on_2x, false, true),
        (None, Some(RestoredSize::Logical(1100.0, 700.0))),
    );

    // Default (zero size): leaves size None so AppSpec::size is kept.
    let zero = WindowPlacement::default();
    assert_eq!(placement_to_reopen_state(zero, true, false).1, None);
    assert_eq!(placement_to_reopen_state(zero, false, false).1, None);

    // ReopenState::seed_initial feeds into create_plan cleanly.
    let mut reopen = ReopenState::new(OpenAs::Maximized);
    let (pos, size) = placement_to_reopen_state(on_2x, true, false);
    reopen.seed_initial(pos, size);
    let plan = reopen.create_plan(true, false);
    assert_eq!(plan.open_as, OpenAs::Maximized);
    assert_eq!(plan.position, Some(Position::Logical(LogicalPosition::new(1000.0, 250.0))));
    assert_eq!(plan.size, Some(RestoredSize::Logical(1100.0, 700.0)));
}

#[test]
fn builders_preserve_hooks_positions_and_override_precedence() {
    let make = || crate::App::new(crate::AppSpec::new("Place", (640.0, 480.0), || (), |_, _| crate::el()));

    // Default opt-in: no hook, no logical position, no initial placement.
    let app = make();
    assert!(app.placement.on_placement.is_none());
    assert!(app.placement.logical_position.is_none());
    assert!(app.placement.initial_placement.is_none());
    assert_eq!(app.placement.offscreen_placement, crate::OffscreenPlacement::Drop);

    // App -> WindowSpec::from_app preserves on_placement, logical_position, window_placement, and
    // offscreen_placement (regardless of builder order).
    let saved = sample_placement((-500, -1300), (1500, 900), 1.0, true, true, false);
    let app = make()
        .offscreen_placement(crate::OffscreenPlacement::ClampToNearest)
        .window_placement(saved)
        .on_placement(|_, _, _| false);
    assert_eq!(app.open_as, OpenAs::Maximized);
    assert!(app.placement.on_placement.is_some());
    assert_eq!(app.placement.initial_placement, Some(saved));
    assert_eq!(app.placement.offscreen_placement, crate::OffscreenPlacement::ClampToNearest);
    let spec = crate::WindowSpec::from_app("main", app);
    assert!(spec.app.placement.on_placement.is_some());
    assert_eq!(spec.app.placement.initial_placement, Some(saved));
    assert_eq!(spec.app.placement.offscreen_placement, crate::OffscreenPlacement::ClampToNearest);
    let spec_drop = spec.offscreen_placement(crate::OffscreenPlacement::Drop);
    assert_eq!(spec_drop.app.placement.offscreen_placement, crate::OffscreenPlacement::Drop);

    // Precedence: logical_position overrides WindowOptions::position, and later WindowOptions::position
    // overrides logical_position, while WindowOptions { position: None, .. } keeps logical_position.
    let app = make()
        .window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((10, 20)); __o })
        .logical_position((-500.0, -1300.0))
        .window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.transparent = true; __o });
    assert_eq!(app.window_options.position, None);
    assert_eq!(app.placement.logical_position, Some((-500.0, -1300.0)));

    let app = app.window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((30, 40)); __o });
    assert_eq!(app.window_options.position, Some((30, 40)));
    assert_eq!(app.placement.logical_position, None);

    // WindowSpec builders mirror App builders.
    let spec = crate::WindowSpec::new("second", crate::AppSpec::new("Second", (640.0, 480.0), || (), |_, _| crate::el()))
        .options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((1, 2)); __o })
        .logical_position((150.0, 120.0))
        .on_placement(|_, _, _| false);
    assert_eq!(spec.options.position, None);
    assert_eq!(spec.app.placement.logical_position, Some((150.0, 120.0)));
    assert!(spec.app.placement.on_placement.is_some());
}

#[test]
fn handle_set_logical_position_queues_and_supersedes_physical_position_and_place() {
    let handle = crate::WindowHandle::new("main");
    handle.set_logical_position((-500.0, -1300.0));
    let taken = handle.take_headless();
    assert!(matches!(taken[..], [crate::window::WakeEvent::LogicalPosition(0, (-500.0, -1300.0))]));

    let app = crate::App::new(crate::AppSpec::new("Place", (640.0, 480.0), || (), |_, _| crate::el()));
    let app_handle = app.handle();
    app_handle.set_position((10, 20));
    app_handle.set_logical_position((150.0, 120.0));
    let req = app.shared.take();
    assert_eq!(req.position, None);
    assert_eq!(req.logical_position, Some((150.0, 120.0)));
    assert!(req.place.is_none());

    app_handle.set_logical_position((150.0, 120.0));
    app_handle.set_position((30, 40));
    let req = app.shared.take();
    assert_eq!(req.position, Some((30, 40)));
    assert_eq!(req.logical_position, None);
}

#[test]
fn centered_builders_preserve_default_and_override_precedence() {
    let make = || crate::App::new(crate::AppSpec::new("Settings", (540.0, 420.0), || (), |_, _| crate::el()));

    // Default does not opt into initial centring.
    let app = make();
    assert!(!app.placement.centered);

    // App::centered clears prior physical and logical positions, and survives later
    // WindowOptions without an explicit position (including platform builders).
    let app = make()
        .window_options(WindowOptions::default().position((10, 20)))
        .logical_position((100.0, 200.0))
        .centered()
        .window_options(WindowOptions::default().transparent(true))
        .window_options(WindowOptions::default().borderless(true).windows(|w| w));
    assert!(app.placement.centered);
    assert_eq!(app.window_options.position, None);
    assert_eq!(app.placement.logical_position, None);

    // App -> WindowSpec::from_app preserves centered.
    let spec = crate::WindowSpec::from_app("settings", app);
    assert!(spec.app.placement.centered);

    // Later explicit physical position, logical_position, or window_placement supersedes centered.
    let phys = make()
        .centered()
        .window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((30, 40)); __o });
    assert!(!phys.placement.centered);
    assert_eq!(phys.window_options.position, Some((30, 40)));

    let logical = make().centered().logical_position((150.0, 120.0));
    assert!(!logical.placement.centered);
    assert_eq!(logical.placement.logical_position, Some((150.0, 120.0)));

    let saved = sample_placement((120, 80), (900, 600), 1.0, false, false, false);
    let restored = make().centered().window_placement(saved);
    assert!(!restored.placement.centered);
    assert_eq!(restored.placement.initial_placement, Some(saved));

    // Calling .centered() after .window_placement(saved) overrides the saved position while
    // keeping saved presentation state (e.g. maximized).
    let saved_max = sample_placement((120, 80), (900, 600), 1.0, true, false, false);
    let override_saved = make().window_placement(saved_max).centered();
    assert!(override_saved.placement.centered);
    assert_eq!(override_saved.open_as, OpenAs::Maximized);

    // WindowSpec::centered mirrors App::centered and clears WindowSpec::options.position.
    let spec = crate::WindowSpec::new("dialog", crate::AppSpec::new("Dialog", (480.0, 320.0), || (), |_, _| crate::el()))
        .options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((5, 6)); __o })
        .centered()
        .options({ let mut __o: crate::WindowOptions = Default::default(); __o.resizable = false; __o });
    assert!(spec.app.placement.centered);
    assert_eq!(spec.options.position, None);

    let spec = spec.options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((7, 8)); __o });
    assert!(!spec.app.placement.centered);
    assert_eq!(spec.options.position, Some((7, 8)));
}

#[test]
fn should_center_on_create_respects_explicit_and_reopen_positions() {
    let reopen = Some(Position::Physical(PhysicalPosition::new(200, 100)));
    assert!(should_center_on_create(true, None, None, false, None));
    assert!(!should_center_on_create(false, None, None, false, None));
    assert!(!should_center_on_create(true, Some((10, 20)), None, false, None));
    assert!(!should_center_on_create(true, None, Some((10.0, 20.0)), false, None));
    assert!(!should_center_on_create(true, None, None, true, None));
    assert!(!should_center_on_create(true, None, None, false, reopen));
}

#[test]
fn centered_physical_position_uses_work_area_scale_limits_and_appkit_vertical_rule() {
    // 1920x1040 work area (40px bottom taskbar) at 1.5x DPI for a 600x400 logical window (900x600 px):
    // x = 0 + floor((1920 - 900) / 2) = 510, y = 0 + floor((1040 - 600) / 4) = 110.
    assert_eq!(
        centered_physical_position(
            Some(Size::Logical(LogicalSize::new(600.0, 400.0))),
            None,
            None,
            (0, 0),
            (1920, 1040),
            1.5,
        ),
        (510, 110),
    );

    // Non-zero work-area origin (left dock 64px, top panel 32px) with PhysicalSize.
    assert_eq!(
        centered_physical_position(
            Some(Size::Physical(winit::dpi::PhysicalSize::new(800, 400))),
            None,
            None,
            (64, 32),
            (1600, 1000),
            1.0,
        ),
        (64 + 400, 32 + 150),
    );

    // Clamps requested size against min/max inner sizes before centring (matching winit X11).
    assert_eq!(
        centered_physical_position(
            Some(Size::Logical(LogicalSize::new(200.0, 900.0))),
            Some(Size::Logical(LogicalSize::new(400.0, 300.0))),
            Some(Size::Logical(LogicalSize::new(800.0, 600.0))),
            (0, 0),
            (1200, 1000),
            1.0,
        ),
        (400, 100),
    );

    // Oversized window pins to the work area's top-left origin without going off-screen.
    assert_eq!(
        centered_physical_position(
            Some(Size::Physical(winit::dpi::PhysicalSize::new(2400, 1600))),
            None,
            None,
            (40, 24),
            (1920, 1056),
            1.0,
        ),
        (40, 24),
    );
}

#[test]
fn shared_window_placement_builders_preserve_hooks_positions_and_override_precedence() {
    fn assert_send<T: Send + 'static>() {}
    fn dummy_view(_: &std::rc::Rc<std::cell::Cell<u32>>, _: &mut crate::Cx<std::rc::Rc<std::cell::Cell<u32>>>) -> crate::El {
        crate::el()
    }
    let make = || crate::SharedWindowSpec::new("inspector", "Inspector", (640.0, 480.0), dummy_view);

    // Default opt-in: no hook, no logical position, no initial placement, not centred, normal mode.
    let spec = make();
    assert!(spec.placement.on_placement.is_none());
    assert!(spec.placement.logical_position.is_none());
    assert!(spec.placement.initial_placement.is_none());
    assert_eq!(spec.placement.offscreen_placement, crate::OffscreenPlacement::Drop);
    assert!(!spec.placement.centered);
    assert_eq!(spec.open_as, OpenAs::Normal);
    let clamped_spec = make().offscreen_placement(crate::OffscreenPlacement::ClampToNearest);
    assert_eq!(clamped_spec.placement.offscreen_placement, crate::OffscreenPlacement::ClampToNearest);

    // window_placement restores position/size/maximized/full_screen, ignores minimized, clears
    // prior position/physical_size/logical_position/centered, and keeps SharedWindowSpec Send
    // even for !Send state.
    let saved = sample_placement((-500, -1300), (1500, 900), 1.0, true, true, false);
    let spec = make()
        .options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((10, 20)); __o.physical_size = Some((800, 600)); __o })
        .logical_position((100.0, 200.0))
        .centered()
        .window_placement(saved)
        .on_placement(|_, _, _| false);
    assert_send::<crate::SharedWindowSpec<std::rc::Rc<std::cell::Cell<u32>>>>();
    assert_eq!(spec.options.position, None);
    assert_eq!(spec.options.physical_size, None);
    assert_eq!(spec.placement.logical_position, None);
    assert!(!spec.placement.centered);
    assert_eq!(spec.placement.initial_placement, Some(saved));
    assert_eq!(spec.open_as, OpenAs::Maximized);
    assert!(spec.placement.on_placement.is_some());

    // Zero-size saved placement keeps explicit physical_size and full_screen state.
    let zero_full = WindowPlacement {
        position: (40, 60),
        full_screen: true,
        ..Default::default()
    };
    let spec_zero = make()
        .options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((1, 2)); __o.physical_size = Some((900, 700)); __o })
        .window_placement(zero_full);
    assert_eq!(spec_zero.options.position, None);
    assert_eq!(spec_zero.options.physical_size, Some((900, 700)));
    assert_eq!(spec_zero.placement.initial_placement, Some(zero_full));
    assert_eq!(spec_zero.open_as, OpenAs::FullScreen { maximized: false });

    // Precedence: logical_position overrides WindowOptions::position and survives later options
    // with position: None; a later explicit WindowOptions::position overrides logical_position.
    let spec = make()
        .options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((10, 20)); __o })
        .logical_position((-500.0, -1300.0))
        .options({ let mut __o: crate::WindowOptions = Default::default(); __o.transparent = true; __o })
        .options(WindowOptions::default().borderless(true).windows(|w| w));
    assert_eq!(spec.options.position, None);
    assert_eq!(spec.placement.logical_position, Some((-500.0, -1300.0)));
    assert!(!spec.placement.centered);

    let spec = spec.options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((30, 40)); __o });
    assert_eq!(spec.options.position, Some((30, 40)));
    assert_eq!(spec.placement.logical_position, None);

    // centered clears prior position/logical_position, keeps saved maximized open_as, survives
    // position-less options, and is superseded by later explicit position or window_placement.
    let spec = make()
        .window_placement(saved)
        .centered()
        .options({ let mut __o: crate::WindowOptions = Default::default(); __o.resizable = false; __o });
    assert!(spec.placement.centered);
    assert_eq!(spec.options.position, None);
    assert_eq!(spec.placement.logical_position, None);
    assert_eq!(spec.open_as, OpenAs::Maximized);

    let spec = spec.options(WindowOptions::default().position((7, 8)).windows(|w| w));
    assert!(!spec.placement.centered);
    assert_eq!(spec.options.position, Some((7, 8)));
}

#[test]
fn shared_window_placement_seeds_reopen_state_across_platforms() {
    fn dummy_view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        crate::el()
    }

    // macOS mixed-scale monitor: restores logical position and logical size from saved placement.
    let mac_saved = sample_placement((2000, 500), (2200, 1400), 2.0, false, false, false);
    let spec = crate::SharedWindowSpec::new("inspector", "Inspector", (640.0, 480.0), dummy_view)
        .window_placement(mac_saved);
    let mut reopen = ReopenState::new(spec.open_as);
    let (pos, size) = placement_to_reopen_state(spec.placement.initial_placement.unwrap(), true, false);
    reopen.seed_initial(
        pos.filter(|_| spec.options.position.is_none() && spec.placement.logical_position.is_none() && !spec.placement.centered),
        size.filter(|_| spec.options.physical_size.is_none() && !spec.fit_content_height),
    );
    let plan = reopen.create_plan(spec.options.resizable, false);
    assert_eq!(plan.open_as, OpenAs::Normal);
    assert_eq!(plan.position, Some(Position::Logical(LogicalPosition::new(1000.0, 250.0))));
    assert_eq!(plan.size, Some(RestoredSize::Logical(1100.0, 700.0)));
    assert!(!should_center_on_create(
        spec.placement.centered,
        spec.options.position,
        spec.placement.logical_position,
        false,
        plan.position,
    ));

    // Windows maximized with restore frame: restores unmaximized physical frame plus OpenAs::Maximized.
    let mut win_saved = sample_placement((0, 0), (3840, 2100), 2.0, true, false, false);
    win_saved.restore = Some(((1980, 120), (1200, 800)));
    let spec = crate::SharedWindowSpec::new("inspector", "Inspector", (640.0, 480.0), dummy_view)
        .window_placement(win_saved);
    let mut reopen = ReopenState::new(spec.open_as);
    let (pos, size) = placement_to_reopen_state(spec.placement.initial_placement.unwrap(), false, false);
    reopen.seed_initial(pos, size);
    let plan = reopen.create_plan(spec.options.resizable, false);
    assert_eq!(plan.open_as, OpenAs::Maximized);
    assert_eq!(plan.position, Some(Position::Physical(PhysicalPosition::new(1980, 120))));
    assert_eq!(plan.size, Some(RestoredSize::Physical(1200, 800)));

    // Wayland: ignores position, keeps logical size.
    let (pos, size) = placement_to_reopen_state(mac_saved, false, true);
    assert_eq!(pos, None);
    assert_eq!(size, Some(RestoredSize::Logical(1100.0, 700.0)));

    // Calling centered() after window_placement() drops saved position so create centres it.
    let spec_centered = crate::SharedWindowSpec::new("inspector", "Inspector", (640.0, 480.0), dummy_view)
        .window_placement(win_saved)
        .centered();
    let mut reopen = ReopenState::new(spec_centered.open_as);
    let (pos, size) = placement_to_reopen_state(spec_centered.placement.initial_placement.unwrap(), false, false);
    reopen.seed_initial(
        pos.filter(|_| spec_centered.options.position.is_none() && spec_centered.placement.logical_position.is_none() && !spec_centered.placement.centered),
        size,
    );
    let plan = reopen.create_plan(spec_centered.options.resizable, false);
    assert_eq!(plan.position, None);
    assert_eq!(plan.open_as, OpenAs::Maximized);
    assert!(should_center_on_create(
        spec_centered.placement.centered,
        spec_centered.options.position,
        spec_centered.placement.logical_position,
        false,
        plan.position,
    ));
}

#[test]
fn shared_window_on_placement_delivers_window_key_and_shared_state_sync() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use crate::runtime::SharedState;
    use crate::window::{TypedWindowApp, WindowApp};

    #[derive(Default)]
    struct SharedModel {
        recorded: Vec<(Option<String>, WindowPlacement)>,
        mark_dirty_next: bool,
        close_next: bool,
        visible_counter: usize,
    }

    fn sec_view(_: &SharedModel, _: &mut crate::Cx<SharedModel>) -> crate::El {
        crate::el().size(320.0, 200.0)
    }

    fn handle_placement(s: &mut SharedModel, placement: WindowPlacement, tx: &mut Tx) -> bool {
        s.recorded.push((tx.window_key().map(str::to_owned), placement));
        if s.close_next {
            s.close_next = false;
            tx.close_window();
            return false;
        }
        if s.mark_dirty_next {
            s.mark_dirty_next = false;
            s.visible_counter += 1;
            true
        } else {
            tx.wake_after(Duration::from_millis(250));
            false
        }
    }

    let primary_wakes = Arc::new(AtomicUsize::new(0));
    let shared_state = SharedState::new(SharedModel::default());
    let w = primary_wakes.clone();
    let _primary_peer = shared_state.subscribe(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    }));

    // Without on_placement registered, watches_placement() is false.
    let unwatched_spec = crate::SharedWindowSpec::new("plain", "Plain", (320.0, 200.0), sec_view);
    let unwatched_app = TypedWindowApp::from_shared_spec(
        unwatched_spec,
        shared_state.clone(),
        Arc::new(|| {}),
    );
    assert!(!unwatched_app.watches_placement());

    // With on_placement registered on a shared secondary window, PlacementWatch delivers moves
    // with Tx::window_key() == Some("inspector"), skips redraws/peer wakes when returning false
    // (while still scheduling wake_after), and wakes peers when returning true.
    let spec = crate::SharedWindowSpec::new("inspector", "Inspector", (320.0, 200.0), sec_view)
        .on_placement(handle_placement);
    let mut app = TypedWindowApp::from_shared_spec(
        spec,
        shared_state.clone(),
        Arc::new(|| {}),
    );
    let shortcuts = crate::shortcuts::Guard::attach(&app.shared, Arc::new(|| {}), true, false);
    let mut menus = crate::native_menu::MenuGuard::attach(&app.shared, true);
    assert!(app.watches_placement());

    let mut watch = PlacementWatch::default();
    let moved = sample_placement((-500, -1300), (1200, 800), 1.0, false, false, false);
    watch.mark_dirty();
    let delivered = watch.poll_if_watched(app.watches_placement(), false, || Some(moved)).unwrap();
    app.queue_on_placement(delivered);
    let (_req, had_updates, updated) = app.drain_window(&shortcuts, &mut menus);
    assert!(had_updates);
    assert!(!updated, "returning false from on_placement must not force a redraw");
    assert_eq!(primary_wakes.load(Ordering::Relaxed), 0, "returning false must not wake peer windows");
    app.rt_mut().schedule_pending_wakes();
    assert!(
        app.rt().wake_deadline().is_some(),
        "returning false must still keep Tx::wake_after debounce timers"
    );
    {
        let st = shared_state.borrow();
        assert_eq!(st.recorded, vec![(Some("inspector".to_owned()), moved)]);
    }

    // Returning true mutates shared state, marks dirty, and wakes peer windows.
    shared_state.borrow_mut().mark_dirty_next = true;
    let maximized = sample_placement((-500, -1300), (1920, 1080), 1.0, true, false, false);
    watch.mark_dirty();
    let delivered = watch.poll_if_watched(app.watches_placement(), false, || Some(maximized)).unwrap();
    app.queue_on_placement(delivered);
    let (_req, had_updates, updated) = app.drain_window(&shortcuts, &mut menus);
    assert!(had_updates);
    assert!(updated);
    assert_eq!(primary_wakes.load(Ordering::Relaxed), 1, "returning true must wake peer windows sharing S");
    assert_eq!(shared_state.borrow().visible_counter, 1);

    // Calling Tx::close_window inside on_placement latches Shell::Close on the secondary window.
    shared_state.borrow_mut().close_next = true;
    let moved_again = sample_placement((100, 120), (800, 600), 1.0, false, false, false);
    watch.mark_dirty();
    let delivered = watch.poll_if_watched(app.watches_placement(), false, || Some(moved_again)).unwrap();
    app.queue_on_placement(delivered);
    let _ = app.drain_window(&shortcuts, &mut menus);
    assert_eq!(app.rt().shell_request, Some(crate::el::Shell::Close));
}