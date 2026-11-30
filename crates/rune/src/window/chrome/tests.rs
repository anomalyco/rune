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
    let host_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/window/host");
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
    let dirs = ["src/runtime/input", "src/window/titlebar", "src/native_menu"];
    let mut bad = Vec::new();
    let mut saw_nested_input = false;
    for rel in dirs {
        let dir = manifest.join(rel);
        let mut files = Vec::new();
        walk_rs_sources(&dir, &mut files);
        files.sort();
        for path in files {
            let sub = path.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/");
            if rel == "src/runtime/input" && sub.contains('/') {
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
    let events_src = std::fs::read_to_string(manifest.join("src/window/host/events/window/mod.rs")).unwrap();
    let mut in_close_req = false;
    let mut saw_close_requested = false;
    for (idx, line) in events_src.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.contains("WindowEvent::CloseRequested =>") {
            in_close_req = true;
            continue;
        }
        if in_close_req {
            if trimmed.starts_with("self.close(") {
                panic!("src/window/host/events/window/mod.rs:{}: WindowEvent::CloseRequested bypassed Host::close_requested", idx + 1);
            }
            if trimmed.contains("self.close_requested(") {
                saw_close_requested = true;
            }
            if trimmed == "}" {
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
        "/src/window/host/create/mod.rs"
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
