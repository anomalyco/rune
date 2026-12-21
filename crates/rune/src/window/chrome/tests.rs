fn walk_rs_sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk_rs_sources(&path, out);
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.ends_with(".rs")
            && name != "tests.rs"
            && !name.ends_with("_tests.rs")
        {
            out.push(path);
        }
    }
}

#[test]
fn no_direct_window_chrome_actions_bypassing_win_panel_guard() {
    let host_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune-host/src/window/host");
    let forbidden = [
        "titlebar_double_click(&",
        "toggle_maximized(&",
        "toggle_full_screen(&",
        "set_full_screen(&",
        ".window.drag_window(",
        ".window.set_maximized(",
        ".window.set_fullscreen(",
        ".window.is_maximized(",
    ];
    let mut files = Vec::new();
    walk_rs_sources(&host_dir, &mut files);
    files.sort();
    assert!(
        files.iter().any(|p| p.ends_with("create/mod.rs"))
            && files.iter().any(|p| p.ends_with("events/window/mod.rs"))
            && files.iter().any(|p| p.ends_with("lifecycle/close.rs")),
        "recursive walk must visit split window/host capability subdirectories",
    );
    let mut bad = Vec::new();
    for path in files {
        let rel = path.strip_prefix(&host_dir).unwrap().to_string_lossy().replace('\\', "/");
        let src = std::fs::read_to_string(&path).unwrap();
        for (idx, line) in src.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") { continue; }
            for pat in forbidden {
                if trimmed.contains(pat) {
                    bad.push(format!("src/window/host/{rel}:{}: {trimmed}", idx + 1));
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "window/host must dispatch titlebar and window-state actions through Win's panel-aware methods:\n{}",
        bad.join("\n"),
    );
}

#[test]
fn adopted_panel_titlebar_target_drags_panel_and_ignores_double_click() {
    use super::{TitlebarTarget, titlebar_target};
    use crate::runtime::TitlebarAction;

    assert_eq!(titlebar_target(TitlebarAction::Drag, true), TitlebarTarget::DragPanel);
    assert_eq!(titlebar_target(TitlebarAction::Drag, false), TitlebarTarget::DragWindow);
    assert_eq!(titlebar_target(TitlebarAction::DoubleClick, true), TitlebarTarget::Ignore);
    assert_eq!(titlebar_target(TitlebarAction::DoubleClick, false), TitlebarTarget::DoubleClickWindow);
}

#[test]
fn no_user_close_path_calls_programmatic_close_directly() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let dirs = ["../rune-runtime/src/runtime/input", "../rune-host/src/window/titlebar", "src/native_menu"];
    let mut bad = Vec::new();
    let mut saw_nested_input = false;
    for rel in dirs {
        let dir = manifest.join(rel);
        let mut files = Vec::new();
        walk_rs_sources(&dir, &mut files);
        files.sort();
        for path in files {
            let sub = path.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/");
            if rel == "../rune-runtime/src/runtime/input" && sub.contains('/') {
                saw_nested_input = true;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            for (idx, line) in src.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed.starts_with("//") { continue; }
                if trimmed.contains(".close_window(") {
                    bad.push(format!("{rel}/{sub}:{}: {trimmed}", idx + 1));
                }
            }
        }
    }
    assert!(saw_nested_input, "recursive walk must visit split runtime/input subdirectories");
    assert!(
        bad.is_empty(),
        "user-initiated close paths must call Tx::request_user_close (never programmatic close_window):\n{}",
        bad.join("\n"),
    );

    // Native WindowEvent::CloseRequested must route through Host::close_requested, not Host::close.
    let events_src = std::fs::read_to_string(manifest.join("../rune-host/src/window/host/events/window/mod.rs")).unwrap();
    let mut in_close_req = false;
    let mut brace_depth = 0usize;
    let mut saw_close_requested = false;
    for (idx, line) in events_src.lines().enumerate() {
        let trimmed = line.trim();
        if !in_close_req && trimmed.contains("WindowEvent::CloseRequested =>") {
            in_close_req = true;
            brace_depth = trimmed.matches('{').count().saturating_sub(trimmed.matches('}').count());
            continue;
        }
        if in_close_req {
            if trimmed.starts_with("self.close(") {
                panic!("src/window/host/events/window/mod.rs:{}: WindowEvent::CloseRequested bypassed Host::close_requested", idx + 1);
            }
            if trimmed.contains("self.close_requested(") {
                saw_close_requested = true;
            }
            brace_depth = brace_depth
                .saturating_add(trimmed.matches('{').count())
                .saturating_sub(trimmed.matches('}').count());
            if brace_depth == 0 {
                break;
            }
        }
    }
    assert!(saw_close_requested, "WindowEvent::CloseRequested must dispatch to Host::close_requested");
}

#[test]
fn window_menu_trigger_matches_platform_protocol_requirements() {
    use super::resolve_window_menu_trigger;
    use crate::runtime::WindowMenuTrigger;

    // Wayland opens on secondary press so winit still holds the button-press serial,
    // unless the compositor explicitly reported window_menu == Some(false).
    assert_eq!(resolve_window_menu_trigger(true, None, false), WindowMenuTrigger::OnPress);
    assert_eq!(resolve_window_menu_trigger(true, Some(true), false), WindowMenuTrigger::OnPress);
    assert_eq!(resolve_window_menu_trigger(true, Some(false), false), WindowMenuTrigger::None);
    // X11 with _GTK_SHOW_WINDOW_MENU (Some(true)) and Windows custom frames open on release.
    assert_eq!(resolve_window_menu_trigger(false, Some(true), false), WindowMenuTrigger::OnRelease);
    assert_eq!(resolve_window_menu_trigger(false, None, true), WindowMenuTrigger::OnRelease);
    // X11 without _GTK_SHOW_WINDOW_MENU (Some(false)/None), macOS, and Windows without caption open none.
    assert_eq!(resolve_window_menu_trigger(false, Some(false), false), WindowMenuTrigger::None);
    assert_eq!(resolve_window_menu_trigger(false, None, false), WindowMenuTrigger::None);
}

#[test]
fn gpu_window_create_prepares_renderer_backdrop_placement_and_panel_before_announcing() {
    let create_src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-host/src/window/host/create/mod.rs"
    ))
    .expect("read src/window/host/create/mod.rs");

    let win_idx = create_src.find("self.win = Some(Win {").expect("Win assignment in create/mod.rs");
    let tail = &create_src[win_idx..];

    let prepare_idx = tail.find("first_frame.prepare(").expect("first_frame.prepare before announce_created");
    let renderer_idx = tail
        .find("set_renderer_kind(crate::RendererKind::Gpu)")
        .expect("set_renderer_kind(Gpu) before announce_created");
    let color_scheme_idx = tail
        .find("self.apply_window_color_scheme()")
        .expect("apply_window_color_scheme before announce_created");
    let backdrop_idx = tail
        .find("self.sync_window_backdrop(false)")
        .expect("sync_window_backdrop(false) before announce_created");
    let placement_idx = tail
        .find("self.apply_placement(event_loop)")
        .expect("apply_placement before announce_created");
    let panel_show_idx = tail
        .find("w.native.panel.is_some() { w.show(focus); }")
        .expect("macOS NSPanel show before announce_created");
    let announce_idx = tail
        .find("self.announce_created(true)")
        .expect("announce_created(true) in create/mod.rs");
    let first_frame_idx = tail
        .find("self.first_frame_after_create(")
        .expect("first_frame_after_create after announce_created");

    assert!(prepare_idx < renderer_idx);
    assert!(renderer_idx < color_scheme_idx);
    assert!(color_scheme_idx < backdrop_idx);
    assert!(backdrop_idx < placement_idx);
    assert!(placement_idx < panel_show_idx);
    assert!(panel_show_idx < announce_idx);
    assert!(announce_idx < first_frame_idx);
}

#[test]
fn linux_caption_follows_x11_ewmh_actions_tiled_edges_and_controls() {
    use super::linux_caption;
    use crate::platform::x11::wm_state::{
        ActionAtoms, GTK_EDGE_BOTTOM_TILED, GTK_EDGE_LEFT_TILED, GTK_EDGE_TOP_TILED, RawX11WmState, decode_wm_state,
    };
    use crate::titlebar::CaptionButton::{Close, Maximize, Minimize};
    use crate::titlebar::linux::{ButtonLayout, Sides};
    use crate::{DecorationMode, Titlebar, WindowManagerState};

    let atoms = ActionAtoms {
        gtk_show_window_menu: 101,
        minimize: 102,
        maximize_horz: 103,
        maximize_vert: 104,
        fullscreen: 105,
        close: 106,
        state_maximized_horz: 107,
        state_maximized_vert: 108,
        state_fullscreen: 109,
    };
    let edge_atom = 200;
    let supported = [atoms.gtk_show_window_menu, edge_atom];
    // X11 own-frame window tiled to the left half under a WM that allows maximize + close only.
    let left_half_mask = [GTK_EDGE_TOP_TILED | GTK_EDGE_BOTTOM_TILED | GTK_EDGE_LEFT_TILED];
    let allowed = [atoms.maximize_horz, atoms.maximize_vert, atoms.close];
    let wm = decode_wm_state(RawX11WmState {
        frame_extents: Some(&[0, 0, 0, 0]),
        client_edge_constraints: Some(&left_half_mask),
        allowed_actions: Some(&allowed),
        net_supported: Some(&supported),
        gtk_edge_constraints_atom: edge_atom,
        action_atoms: atoms,
        requested_decorations: false,
        ..Default::default()
    });
    assert_eq!(wm.decoration_mode, DecorationMode::Client);

    let tb = Titlebar::new(42.0).own_frame(true);
    let cap = linux_caption(tb, ButtonLayout::default(), false, false, true, wm);
    assert_eq!(cap.buttons().to_vec(), [Maximize, Close], "disallowed minimize is hidden");
    assert_eq!(cap.edges, Sides { right: true, ..Sides::NONE }, "only the untiled right side has a resize edge");

    // Non-resizable X11 window without _NET_WM_ALLOWED_ACTIONS still hides Maximize and resize edges.
    let fixed = linux_caption(tb, ButtonLayout::default(), false, false, false, WindowManagerState::default());
    assert_eq!(fixed.buttons().to_vec(), [Minimize, Close]);
    assert_eq!(fixed.edges, Sides::NONE);

    // controls(false) hides caption buttons while keeping floating resize edges.
    let no_controls = linux_caption(tb.controls(false), ButtonLayout::default(), false, false, true, WindowManagerState::default());
    assert!(no_controls.buttons().is_empty());
    assert_eq!(no_controls.width(1.0), 0.0);
    assert_eq!(no_controls.edges, Sides::ALL);

    // Full screen hides buttons and suppresses resize edges.
    let full = linux_caption(tb, ButtonLayout::default(), false, true, true, WindowManagerState::default());
    assert!(full.buttons().is_empty());
    assert_eq!(full.edges, Sides::NONE);
}

#[test]
fn sync_chrome_core_reads_wm_state_before_caption_and_x11_paint_skips_unconditional_sync() {
    let chrome_src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-host/src/window/chrome.rs"
    ))
    .expect("read src/window/chrome.rs");
    let sync_start = chrome_src.find("pub fn sync_chrome_core(").expect("sync_chrome_core");
    let sync_body = &chrome_src[sync_start..sync_start + 350];
    let wm_idx = sync_body.find("sync_wm_state_core(").expect("sync_wm_state_core in sync_chrome_core");
    let inner_idx = sync_body.find("sync_chrome_with_wm_state(").expect("sync_chrome_with_wm_state in sync_chrome_core");
    assert!(wm_idx < inner_idx, "sync_wm_state_core must run before building caption");

    let caption_start = chrome_src.find("fn caption(").expect("fn caption");
    let caption_end = chrome_src[caption_start..].find("fn server_resize_edges(").expect("fn server_resize_edges");
    assert!(
        !chrome_src[caption_start..caption_start + caption_end].contains("read_wayland"),
        "caption must read the synced WindowManagerState rather than querying Wayland directly",
    );

    let paint_src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-host/src/window/host/events/paint.rs"
    ))
    .expect("read src/window/host/events/paint.rs");
    assert!(
        !paint_src.contains("titlebar::linux::chosen"),
        "paint.rs must not use process-wide titlebar::linux::chosen() (X11 follows PropertyNotify instead)",
    );
}

#[test]
fn linux_system_caption_respects_wm_actions_tiled_edges_and_full_screen() {
    use super::linux_system_caption;
    use crate::titlebar::CaptionButton::{Close, Maximize, Minimize};
    use crate::titlebar::linux::{ButtonLayout, SYSTEM_HEADERBAR_HEIGHT, Sides};
    use crate::{TiledEdges, WindowActions, WindowManagerState};

    let mut actions = WindowActions::default();
    actions.minimize = Some(false);
    actions.maximize = Some(true);
    let mut wm = WindowManagerState::default();
    wm.tiled_edges = Some(TiledEdges::from_parts(true, true, true, false));
    wm.actions = actions;
    let cap = linux_system_caption(ButtonLayout::default(), false, false, true, wm);
    assert!(cap.system_bar);
    assert_eq!(cap.height, SYSTEM_HEADERBAR_HEIGHT);
    assert_eq!(cap.buttons().to_vec(), [Maximize, Close]);
    assert_eq!(cap.edges, Sides { right: true, ..Sides::NONE });

    let floating = linux_system_caption(ButtonLayout::default(), false, false, true, WindowManagerState::default());
    assert_eq!(floating.buttons().to_vec(), [Minimize, Maximize, Close]);
    assert_eq!(floating.edges, Sides::ALL);

    let full = linux_system_caption(ButtonLayout::default(), false, true, true, WindowManagerState::default());
    assert!(full.system_bar && full.hidden && full.buttons().is_empty());
    assert_eq!(full.edges, Sides::NONE);
}

#[test]
fn can_maximize_window_requires_both_resizable_and_maximize_button() {
    use super::can_maximize_window;
    use winit::window::WindowButtons;

    assert!(can_maximize_window(true, WindowButtons::all()));
    assert!(!can_maximize_window(false, WindowButtons::all()), "Wayland fixed-size window must not maximize");
    assert!(!can_maximize_window(true, WindowButtons::all() - WindowButtons::MAXIMIZE));
    assert!(!can_maximize_window(false, WindowButtons::CLOSE));
}

#[test]
fn wayland_client_decoration_fallback_mounts_chrome_unless_borderless_or_forced_native() {
    use super::{linux_caption, linux_system_caption, linux_uses_own_frame};
    use crate::titlebar::CaptionButton::{Close, Maximize, Minimize};
    use crate::titlebar::linux::{
        ButtonLayout, SYSTEM_HEADERBAR_HEIGHT, Sides, WindowState, server_resize_edges,
    };
    use crate::{DecorationMode, ResizeEdges, Titlebar, WindowManagerState};

    let floating = WindowState {
        maximized: false,
        full_screen: false,
        resizable: true,
        minimizable: true,
        maximizable: true,
        tiled: Sides::NONE,
    };

    // Wayland compositor advertised zxdg_decoration_manager_v1 (own_frame = false at creation).
    let unknown_own = linux_uses_own_frame(false, false, true, false, DecorationMode::Unknown);
    assert!(!unknown_own);
    assert_eq!(
        server_resize_edges(ResizeEdges::Always, true, DecorationMode::Unknown, true, false, unknown_own, floating),
        None,
    );

    let server_own = linux_uses_own_frame(false, false, true, false, DecorationMode::Server);
    assert!(!server_own);
    assert_eq!(
        server_resize_edges(ResizeEdges::Auto, true, DecorationMode::Server, true, false, server_own, floating),
        Some(Sides::ALL),
    );

    // Compositor replies Client (e.g. KWin with no decoration plugin or COSMIC):
    // custom_frame activates, caption mounts for both custom and default titlebars, and
    // server-side resize edges step aside so interior CSD edges take over cleanly.
    let client_own = linux_uses_own_frame(false, false, true, false, DecorationMode::Client);
    assert!(client_own);
    assert_eq!(
        server_resize_edges(ResizeEdges::Always, true, DecorationMode::Client, true, false, client_own, floating),
        None,
    );
    let wm_client = WindowManagerState::default().with_decoration_mode(DecorationMode::Client);
    let custom = linux_caption(Titlebar::new(40.0), ButtonLayout::default(), false, false, true, wm_client);
    assert!(!custom.system_bar && custom.height == 40.0);
    assert_eq!(custom.buttons().to_vec(), [Minimize, Maximize, Close]);
    assert_eq!(custom.edges, Sides::ALL);
    let system = linux_system_caption(ButtonLayout::default(), false, false, true, wm_client);
    assert!(system.system_bar && system.height == SYSTEM_HEADERBAR_HEIGHT);
    assert_eq!(system.buttons().to_vec(), [Minimize, Maximize, Close]);
    assert_eq!(system.edges, Sides::ALL);

    // Returning to Server drops own_frame so no double titlebar appears.
    assert!(!linux_uses_own_frame(false, false, true, false, DecorationMode::Server));

    // Borderless windows never mount Rune's own frame or server resize edges, even on Client.
    for own_frame in [false, true] {
        for mode in [DecorationMode::Unknown, DecorationMode::Server, DecorationMode::Client] {
            assert!(!linux_uses_own_frame(own_frame, false, true, true, mode));
            assert_eq!(
                server_resize_edges(ResizeEdges::Always, true, mode, true, true, own_frame, floating),
                None,
            );
        }
    }

    // Confirmed Wayland Server overrides creation-time own_frame (no double titlebar),
    // whereas X11 preserves creation-time own_frame regardless of reported DecorationMode.
    assert!(!linux_uses_own_frame(true, false, true, false, DecorationMode::Server));
    assert!(linux_uses_own_frame(true, false, false, false, DecorationMode::Server));

    // RUNE_LINUX_FRAME=0 and X11 tiling WMs reporting Client stay off the Wayland fallback.
    assert!(!linux_uses_own_frame(false, true, true, false, DecorationMode::Client));
    assert!(!linux_uses_own_frame(false, false, false, false, DecorationMode::Client));
}
