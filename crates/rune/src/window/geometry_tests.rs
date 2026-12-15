use std::sync::Arc;

use super::*;
use crate::window::host::app::TypedWindowApp;

fn sample(physical_size: (u32, u32), scale_factor: f64, has_output: bool) -> WindowGeometry {
    sample_state(physical_size, scale_factor, has_output, false, false)
}

fn sample_state(
    physical_size: (u32, u32),
    scale_factor: f64,
    has_output: bool,
    maximized: bool,
    full_screen: bool,
) -> WindowGeometry {
    WindowGeometry { physical_size, scale_factor, has_output, maximized, full_screen }
}

#[test]
fn creation_always_reports_and_idle_reports_only_changes() {
    let mut watch = GeometryWatch::default();
    let off = sample((600, 400), 1.0, false);
    assert_eq!(watch.observe(off, true), Some(off), "creation reports");
    assert_eq!(watch.observe(off, false), None, "an unchanged idle sample runs nothing");
    // Entering an output at scale 1 changes neither size nor scale.
    let on = sample((600, 400), 1.0, true);
    assert_eq!(watch.observe(on, false), Some(on), "output entry alone is a change");
    let zero = sample((0, 400), 1.0, true);
    assert_eq!(watch.observe(zero, false), Some(zero));
    let scaled = sample((750, 500), 1.25, true);
    assert_eq!(watch.observe(scaled, false), Some(scaled));
    assert_eq!(watch.observe(scaled, true), Some(scaled), "a recreated window reports its equal first sample");
    assert_eq!(watch.observe(scaled, false), None);
}

#[test]
fn the_hook_is_opt_in_and_a_window_spec_keeps_it() {
    let app = crate::App::new(crate::AppSpec::new("geometry", (20.0, 20.0), || (), |_, _| crate::el()));
    assert!(app.on_window_geometry.is_none());
    let spec = crate::WindowSpec::from_app("second", app.on_window_geometry(|_, _, _| false));
    assert!(spec.app.on_window_geometry.is_some());
    let spec = crate::WindowSpec::new("third", crate::AppSpec::new("third", (20.0, 20.0), || (), |_, _| crate::el()))
        .on_window_geometry(|_, _, _| false);
    assert!(spec.app.on_window_geometry.is_some());
}

#[test]
fn app_without_hook_performs_zero_native_queries() {
    let mut watch = GeometryWatch::default();
    let mut queries = 0usize;
    assert_eq!(
        sample_if_watched(false, &mut watch, true, || {
            queries += 1;
            sample((640, 420), 1.0, false)
        }),
        None,
    );
    for _ in 0..10 {
        assert_eq!(
            sample_if_watched(false, &mut watch, false, || {
                queries += 1;
                sample((640, 420), 1.0, true)
            }),
            None,
        );
    }
    assert_eq!(queries, 0, "apps without on_window_geometry must not query the native window");

    // Once opted in, creation queries once and unchanged idle still queries for change detection
    // without emitting a callback.
    let first = sample_if_watched(true, &mut watch, true, || {
        queries += 1;
        sample((640, 420), 1.0, false)
    });
    assert_eq!(first, Some(sample((640, 420), 1.0, false)));
    assert_eq!(queries, 1);
    let same = sample_if_watched(true, &mut watch, false, || {
        queries += 1;
        sample((640, 420), 1.0, false)
    });
    assert_eq!(same, None);
    assert_eq!(queries, 2);
}

#[test]
fn wayland_output_removal_re_entry_and_multi_output_transitions() {
    let mut watch = GeometryWatch::default();
    let mk = |entered: &[u32], live: &[u32]| {
        sample((640, 420), 1.0, select_live_output(entered, live).is_some())
    };

    // 1. Creation before wl_surface.enter: has_output = false.
    assert_eq!(watch.observe(mk(&[], &[1]), true), Some(sample((640, 420), 1.0, false)));

    // 2. wl_surface.enter(1) at scale 1: has_output flips false -> true.
    assert_eq!(watch.observe(mk(&[1], &[1]), false), Some(sample((640, 420), 1.0, true)));

    // 3. Single output disabled (global_remove(1), NO wl_surface.leave): entered still holds [1]
    //    while live becomes []. Must report has_output: false.
    assert_eq!(select_live_output(&[1], &[]), None);
    assert_eq!(watch.observe(mk(&[1], &[]), false), Some(sample((640, 420), 1.0, false)));
    assert_eq!(watch.observe(mk(&[1], &[]), false), None, "unchanged idle after removal does nothing");

    // 4a. Output re-enabled: wl_surface.enter(2) arrives before wl_output.done adds 2 to live:
    //     entered is [1, 2], live is still [] -> stays has_output: false until new_output runs.
    assert_eq!(select_live_output(&[1, 2], &[]), None);
    assert_eq!(watch.observe(mk(&[1, 2], &[]), false), None);

    // 4b. Output 2 finishes wl_output.done (new_output wakes AboutToWait): live becomes [2] while
    //     SurfaceData::outputs still has stale output 1 at index 0 -> [1, 2]. Must skip 1 and
    //     report has_output: true.
    assert_eq!(select_live_output(&[1, 2], &[2]), Some(2));
    assert_eq!(watch.observe(mk(&[1, 2], &[2]), false), Some(sample((640, 420), 1.0, true)));

    // 5. Two outputs [2, 3], surface on both [1, 2, 3], output 2 removed -> live is [3].
    //    Surface is still on output 3, so has_output remains true with no spurious callback.
    assert_eq!(select_live_output(&[1, 2, 3], &[3]), Some(3));
    assert_eq!(watch.observe(mk(&[1, 2, 3], &[3]), false), None);

    // 6. Two outputs [3, 4], surface ONLY on output 4, output 3 removed -> still on output 4.
    assert_eq!(select_live_output(&[4], &[4]), Some(4));
    assert_eq!(watch.observe(mk(&[4], &[4]), false), None);

    // 7. Two outputs [3, 4], surface ONLY on output 3, output 3 removed -> live is [4],
    //    surface is on no live output -> flips to has_output: false.
    assert_eq!(select_live_output(&[3], &[4]), None);
    assert_eq!(watch.observe(mk(&[3], &[4]), false), Some(sample((640, 420), 1.0, false)));
}

/// Structural seam guard: every native window open path (GPU creation/recreation, Linux
/// CPU-first, macOS CPU, Windows CPU-first, and any future open path) must announce creation through
/// `Host::announce_created`, which runs `on_created`, `on_window`, and `creation_geometry`
/// before the first focus and frame. Fails immediately if an open path forgets it.
#[test]
fn every_window_open_path_announces_creation_and_samples_geometry() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && name.ends_with(".rs")
                && name != "tests.rs"
                && !name.ends_with("_tests.rs")
            {
                out.push(path);
            }
        }
    }

    let window_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/window");
    let mut files = Vec::new();
    walk(&window_dir, &mut files);

    let mut open_paths = Vec::new();
    let mut bypasses = Vec::new();
    for path in files {
        let rel = path.strip_prefix(&window_dir).unwrap().to_string_lossy().replace('\\', "/");
        let src = std::fs::read_to_string(&path).unwrap();
        if src.contains("self.win = Some(") || src.contains("install_cpu_win(self,") {
            open_paths.push(rel.clone());
            assert!(
                src.contains("self.announce_created("),
                "src/window/{rel} creates a native window without calling `self.announce_created(...)`",
            );
        }
        if rel != "geometry.rs" {
            for (idx, line) in src.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed.starts_with("//") { continue; }
                if trimmed.contains("marks::mark(\"window.created\")")
                    || trimmed.contains("self.hooks.announce(")
                    || trimmed.contains("self.hooks.on_window")
                {
                    bypasses.push(format!("src/window/{rel}:{}: {trimmed}", idx + 1));
                }
            }
        }
    }
    open_paths.sort();
    assert_eq!(
        open_paths,
        vec!["host/create/mod.rs", "linux/cpu_frame.rs", "macos.rs", "win32/cpu_frame.rs"],
        "expected every native window open path (GPU, Linux CPU-first, macOS CPU, Windows CPU-first) to be covered",
    );
    assert!(
        bypasses.is_empty(),
        "creation callbacks must route through Host::announce_created so creation_geometry cannot be skipped:\n{}",
        bypasses.join("\n"),
    );
}

#[test]
fn wayland_duplicate_monitor_insertion_and_destruction() {
    fn upsert(monitors: &mut Vec<u32>, output: u32) {
        if let Some(pos) = monitors.iter().position(|&m| m == output) {
            monitors[pos] = output;
            let mut idx = pos + 1;
            while idx < monitors.len() {
                if monitors[idx] == output { monitors.remove(idx); } else { idx += 1; }
            }
        } else {
            monitors.push(output);
        }
    }
    fn remove_all(monitors: &mut Vec<u32>, output: u32) -> bool {
        let before = monitors.len();
        monitors.retain(|&m| m != output);
        monitors.len() != before
    }

    let mut watch = GeometryWatch::default();
    let mk = |entered: &[u32], live: &[u32]| {
        sample((640, 420), 1.0, select_live_output(entered, live).is_some())
    };

    // Sway 1.12 startup: WinitState::new seeds [58], then sctk invokes new_output(58).
    // Deduplicating in new_output keeps a single entry instead of [58, 58].
    let mut live = vec![58u32];
    upsert(&mut live, 58);
    assert_eq!(live, vec![58]);

    assert_eq!(watch.observe(mk(&[], &live), true), Some(sample((640, 420), 1.0, false)));
    assert_eq!(watch.observe(mk(&[58], &live), false), Some(sample((640, 420), 1.0, true)));

    // output HEADLESS-1 disable: global_remove(58) with no wl_surface.leave.
    assert!(remove_all(&mut live, 58));
    assert!(live.is_empty());
    assert_eq!(select_live_output(&[58], &live), None);
    assert_eq!(watch.observe(mk(&[58], &live), false), Some(sample((640, 420), 1.0, false)));

    // output HEADLESS-1 enable: global(59) + wl_surface.enter(59) with stale 58 still at index 0.
    upsert(&mut live, 59);
    assert_eq!(live, vec![59]);
    assert_eq!(select_live_output(&[58, 59], &live), Some(59));
    assert_eq!(watch.observe(mk(&[58, 59], &live), false), Some(sample((640, 420), 1.0, true)));

    // Defense in depth: even if duplicates pre-existed, retain removes every matching entry.
    let mut dup_live = vec![58u32, 58];
    assert!(remove_all(&mut dup_live, 58));
    assert!(dup_live.is_empty());
    assert_eq!(select_live_output(&[58], &dup_live), None);

    let mut mixed_dup = vec![58u32, 59, 58];
    assert!(remove_all(&mut mixed_dup, 58));
    assert_eq!(mixed_dup, vec![59]);
    assert_eq!(select_live_output(&[58], &mixed_dup), None);
    assert_eq!(select_live_output(&[58, 59], &mixed_dup), Some(59));
}

/// Structural seam guard: vendored winit's Wayland `WinitState` must deduplicate `monitors` on
/// `new_output` and remove every matching entry with `retain` on `output_destroyed`, so an output
/// seeded in `WinitState::new` and re-announced by `new_output` can never leave a stale duplicate
/// behind when Sway destroys the global without `wl_surface.leave`.
#[test]
fn vendored_winit_wayland_monitors_dedup_and_retain_on_destroy() {
    let state_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/state.rs"
    ))
    .expect("read vendor/winit Wayland state.rs");

    let output_handler = state_rs
        .split("impl OutputHandler for WinitState")
        .nth(1)
        .and_then(|s| s.split("impl CompositorHandler for WinitState").next())
        .expect("OutputHandler impl in vendor/winit Wayland state.rs");

    assert!(
        !output_handler.contains(".push(MonitorHandle::new(output))"),
        "WinitState::new_output must deduplicate instead of unconditionally pushing MonitorHandle",
    );
    assert!(
        output_handler.contains("upsert_monitor(&mut monitors, output, same_monitor)"),
        "WinitState::new_output must route through upsert_monitor",
    );
    assert!(
        output_handler.contains("remove_monitor(&mut monitors, &removed, same_monitor)"),
        "WinitState::output_destroyed must route through remove_monitor",
    );
    assert!(
        !output_handler.contains("monitors.remove(pos)"),
        "WinitState::output_destroyed must not remove only the first matching monitor entry",
    );
    assert!(
        state_rs.contains("monitors.retain(|existing| !same(existing, removed))"),
        "remove_monitor must use Vec::retain so duplicate entries can never survive destruction",
    );
}

#[test]
fn maximized_and_full_screen_changes_report_even_with_identical_size() {
    let mut watch = GeometryWatch::default();
    let normal = sample_state((1920, 1080), 1.0, true, false, false);
    assert_eq!(watch.observe(normal, true), Some(normal));
    assert_eq!(watch.observe(normal, false), None);

    // Maximizing without a size change still fires the hook.
    let maximized = sample_state((1920, 1080), 1.0, true, true, false);
    assert_eq!(watch.observe(maximized, false), Some(maximized));
    assert_eq!(watch.observe(maximized, false), None);

    // Entering full screen while keeping the same size still fires the hook.
    let full = sample_state((1920, 1080), 1.0, true, false, true);
    assert_eq!(watch.observe(full, false), Some(full));
    assert_eq!(watch.observe(full, false), None);

    // Returning to normal at the same size fires again.
    assert_eq!(watch.observe(normal, false), Some(normal));
}

#[test]
fn maximized_launch_reports_maximized_on_first_creation_sample_for_primary_and_secondary_windows() {
    #[derive(Default)]
    struct State {
        samples: Vec<(WindowGeometry, bool)>,
        view_flags: std::cell::Cell<(bool, bool)>,
    }

    fn view(s: &State, cx: &mut crate::Cx<State>) -> crate::El {
        s.view_flags.set((cx.is_maximized(), cx.is_full_screen()));
        crate::el()
    }

    fn on_geom(s: &mut State, geometry: WindowGeometry, tx: &mut Tx) -> bool {
        s.samples.push((geometry, tx.window_maximized()));
        false
    }

    // Primary window launched maximized.
    let primary_app = crate::App::new(crate::AppSpec::new("primary", (800.0, 600.0), State::default, view))
        .maximized(true)
        .on_window_geometry(on_geom);
    let mut primary = TypedWindowApp::from_app(primary_app, Arc::new(|| {}));
    let mut primary_watch = GeometryWatch::default();
    let max_sample = sample_state((2560, 1440), 2.0, true, true, false);
    deliver_creation_geometry(&mut primary, &mut primary_watch, || max_sample);
    assert_eq!(primary.rt.state.samples, vec![(max_sample, true)]);
    primary.rt.frame(0.0);
    assert_eq!(primary.rt.state.view_flags.get(), (true, false));

    // Secondary window launched maximized + full screen via WindowSpec.
    let secondary_spec = crate::WindowSpec::new(
        "secondary",
        crate::AppSpec::new("secondary", (640.0, 480.0), State::default, view),
    )
    .maximized(true)
    .full_screen(true)
    .on_window_geometry(on_geom);
    let mut secondary = TypedWindowApp::from_app(secondary_spec.app, Arc::new(|| {}));
    let mut secondary_watch = GeometryWatch::default();
    let fs_sample = sample_state((2560, 1440), 2.0, true, true, true);
    deliver_creation_geometry(&mut secondary, &mut secondary_watch, || fs_sample);
    assert_eq!(secondary.rt.state.samples, vec![(fs_sample, true)]);
    secondary.rt.frame(0.0);
    assert_eq!(secondary.rt.state.view_flags.get(), (true, true));
}

#[test]
fn idle_state_only_transition_delivers_geometry_and_syncs_tx_window_maximized() {
    #[derive(Default)]
    struct State {
        samples: Vec<(WindowGeometry, bool)>,
        view_flags: std::cell::Cell<(bool, bool)>,
    }

    fn view(s: &State, cx: &mut crate::Cx<State>) -> crate::El {
        s.view_flags.set((cx.is_maximized(), cx.is_full_screen()));
        crate::el()
    }

    let app = crate::App::new(crate::AppSpec::new("idle-state", (800.0, 600.0), State::default, view))
        .on_window_geometry(|s, geometry, tx| {
            s.samples.push((geometry, tx.window_maximized()));
            false
        });
    let mut host_app = TypedWindowApp::from_app(app, Arc::new(|| {}));
    let mut watch = GeometryWatch::default();

    let initial = sample_state((1920, 1080), 1.0, true, false, false);
    deliver_creation_geometry(&mut host_app, &mut watch, || initial);
    assert_eq!(host_app.rt.state.samples, vec![(initial, false)]);

    // Flip maximized to true without changing size, scale, or output.
    let maximized = sample_state((1920, 1080), 1.0, true, true, false);
    assert!(queue_idle_geometry(&mut host_app, &mut watch, || maximized));
    host_app.shared.drain_window(&mut host_app.rt, |_| {});
    assert_eq!(host_app.rt.state.samples, vec![(initial, false), (maximized, true)]);
    host_app.rt.frame(0.0);
    assert_eq!(host_app.rt.state.view_flags.get(), (true, false));

    // Repeating the same maximized sample queues nothing.
    assert!(!queue_idle_geometry(&mut host_app, &mut watch, || maximized));

    // Flipping full_screen at the same size queues and syncs full_screen.
    let full = sample_state((1920, 1080), 1.0, true, false, true);
    assert!(queue_idle_geometry(&mut host_app, &mut watch, || full));
    host_app.shared.drain_window(&mut host_app.rt, |_| {});
    assert_eq!(host_app.rt.state.samples, vec![(initial, false), (maximized, true), (full, false)]);
    host_app.rt.frame(0.0);
    assert_eq!(host_app.rt.state.view_flags.get(), (false, true));
}

/// Structural seam guard: `Host::announce_created` must sync chrome/window state before
/// `creation_geometry`, and `WindowGeometry::sample` must read maximized/full-screen state
/// through `Win`'s panel- and macOS-safe accessors rather than raw winit methods.
#[test]
fn announce_created_syncs_chrome_before_creation_geometry() {
    let geometry_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/window/geometry.rs"
    ))
    .expect("read src/window/geometry.rs");

    let announce = geometry_rs
        .split("fn announce_created(")
        .nth(1)
        .and_then(|s| s.split("fn closing_at_creation(").next())
        .expect("Host::announce_created body");
    let sync_pos = announce
        .find("sync_chrome_core(")
        .expect("announce_created must call sync_chrome_core");
    let geom_pos = announce
        .find("self.creation_geometry();")
        .expect("announce_created must call self.creation_geometry");
    assert!(
        sync_pos < geom_pos,
        "sync_chrome_core must run before self.creation_geometry() inside Host::announce_created",
    );

    let sample_fn = geometry_rs
        .split("fn sample(")
        .nth(1)
        .and_then(|s| s.split("type OnWindowGeometry").next())
        .expect("WindowGeometry::sample body");
    assert!(sample_fn.contains("w.is_maximized()"), "WindowGeometry::sample must use Win::is_maximized");
    assert!(sample_fn.contains("w.is_full_screen()"), "WindowGeometry::sample must use Win::is_full_screen");
    assert!(!sample_fn.contains(".window.is_maximized("), "WindowGeometry::sample must not bypass Win::is_maximized");
    assert!(!sample_fn.contains(".window.fullscreen("), "WindowGeometry::sample must not bypass Win::is_full_screen");
}

#[test]
fn windows_window_options_composition_topmost_defaults_false_and_forwards() {
    let default = crate::WindowsWindowOptions::default();
    assert!(!default.composition_topmost);

    let enabled = crate::WindowsWindowOptions::default().composition_topmost(true);
    assert!(enabled.composition_topmost);
    assert!(!enabled.clone().composition_topmost(false).composition_topmost);

    let configured = crate::WindowOptions::default()
        .transparent(true)
        .windows(|_| enabled.clone());
    assert!(configured.windows_options().composition_topmost);

    let spec = || crate::AppSpec::new("Shell", (320.0, 200.0), || (), |_, _| crate::el());
    let app = crate::App::new(spec()).window_options(configured);
    assert!(app.windows_window.composition_topmost);

    let via_spec = crate::WindowSpec::new("dock", spec()).windows_window(enabled);
    assert!(via_spec.app.windows_window.composition_topmost);
}

#[test]
fn dcomp_handover_plan_selects_topmost_only_for_transparent_dxgi_from_visual() {
    use crate::window::host::create::{DcompHandoverPlan, dcomp_handover_plan};
    let visual = rune_gpu::Dx12SwapchainKind::DxgiFromVisual;
    let hwnd = rune_gpu::Dx12SwapchainKind::DxgiFromHwnd;

    // Transparent + composition_topmost claims topmost = true even without windows-system-material.
    assert_eq!(
        dcomp_handover_plan(true, false, false, true, false, visual),
        DcompHandoverPlan::Create { topmost: true },
    );
    assert_eq!(
        dcomp_handover_plan(true, true, false, true, true, visual),
        DcompHandoverPlan::Create { topmost: true },
    );
    // Opaque windows ignore composition_topmost.
    assert_eq!(
        dcomp_handover_plan(false, false, false, true, false, visual),
        DcompHandoverPlan::None,
    );
    assert_eq!(
        dcomp_handover_plan(false, false, true, true, false, visual),
        DcompHandoverPlan::Create { topmost: false },
    );
    // Default composition_topmost = false preserves existing behavior.
    assert_eq!(
        dcomp_handover_plan(true, false, false, false, false, visual),
        DcompHandoverPlan::None,
    );
    assert_eq!(
        dcomp_handover_plan(true, false, false, false, true, visual),
        DcompHandoverPlan::Create { topmost: false },
    );
    // Non-DirectComposition swap chain never creates a Handover.
    assert_eq!(
        dcomp_handover_plan(true, false, true, true, true, hwnd),
        DcompHandoverPlan::None,
    );
}

#[test]
fn window_hooks_fire_on_window_released_symmetrically_one_to_one_with_on_window() {
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let e_created = events.clone();
    let e_win = events.clone();
    let e_rel = events.clone();
    let e_ready = events.clone();
    let mut hooks = WindowHooks::new(
        Some(Box::new(move |h| e_created.borrow_mut().push(format!("created:{}", h.key())))),
        Some(Box::new(move |h| e_win.borrow_mut().push(format!("window:{}", h.key())))),
        Some(Box::new(move |h| e_rel.borrow_mut().push(format!("released:{}", h.key())))),
        Some(Box::new(move |h| e_ready.borrow_mut().push(format!("ready:{}", h.key())))),
    );
    let handle = crate::WindowHandle::new("shell");

    // Releasing before any creation (e.g. failed create) fires nothing.
    hooks.release(&handle, true);
    assert!(events.borrow().is_empty());

    // First creation -> ready -> release; double release is idempotent.
    hooks.announce(&handle);
    hooks.run_ready(&handle);
    hooks.release(&handle, false); // no live window: must not fire
    assert_eq!(events.borrow().len(), 3);
    hooks.release(&handle, true);
    hooks.release(&handle, true);

    // Recreation -> on_created does not re-run; on_window and on_window_released stay 1:1.
    hooks.announce(&handle);
    hooks.release(&handle, true);

    assert_eq!(
        *events.borrow(),
        vec![
            "created:shell",
            "window:shell",
            "ready:shell",
            "released:shell",
            "window:shell",
            "released:shell",
        ],
    );

    // Works even when on_window is unset and only on_window_released is registered.
    let rel_only = std::rc::Rc::new(std::cell::RefCell::new(0u32));
    let rel_c = rel_only.clone();
    let mut only_released = WindowHooks::new(
        None,
        None,
        Some(Box::new(move |_| *rel_c.borrow_mut() += 1)),
        None,
    );
    only_released.announce(&handle);
    only_released.release(&handle, true);
    only_released.release(&handle, true);
    assert_eq!(*rel_only.borrow(), 1);
}

/// Structural seam guard: every native window destruction path (`self.win = None`,
/// `destroy_window_now`, and `impl Drop for Host`) must call `self.notify_window_released()`
/// before the native handle is destroyed or dropped.
#[test]
fn every_window_destroy_path_notifies_window_released() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && name.ends_with(".rs")
                && name != "tests.rs"
                && !name.ends_with("_tests.rs")
            {
                out.push(path);
            }
        }
    }

    let window_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/window");
    let mut files = Vec::new();
    walk(&window_dir, &mut files);

    let mut destroy_files = Vec::new();
    for path in files {
        let rel = path.strip_prefix(&window_dir).unwrap().to_string_lossy().replace('\\', "/");
        let src = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = src.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") { continue; }
            if trimmed.contains("self.win = None") || trimmed.contains("destroy_window_now(") {
                destroy_files.push(format!("{rel}:{}", idx + 1));
                let min_start = idx.saturating_sub(32);
                let fn_start = (min_start..idx)
                    .rev()
                    .find(|&k| {
                        let t = lines[k].trim_start();
                        !t.starts_with("//") && (t.starts_with("fn ") || t.contains(" fn "))
                    })
                    .unwrap_or(min_start);
                let preceded = lines[fn_start..idx]
                    .iter()
                    .any(|prev| prev.contains("self.notify_window_released()"));
                assert!(
                    preceded,
                    "src/window/{rel}:{} destroys native window without preceding self.notify_window_released()",
                    idx + 1,
                );
            }
        }
        if src.contains("impl Drop for Host") {
            let drop_body = src.split("impl Drop for Host").nth(1).unwrap();
            assert!(
                drop_body.contains("self.notify_window_released()"),
                "src/window/{rel}: impl Drop for Host must call self.notify_window_released()",
            );
        }
    }
    assert!(
        destroy_files.len() >= 4,
        "expected release, Wayland hide, destroy_window_now, and release_wayland_surface sites; found {destroy_files:?}",
    );
}
