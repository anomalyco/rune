use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use crate::cursor::{BadImage, Cursor, CursorIcon, CustomCursor, MAX_CURSOR_SIZE};
use crate::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, Position, Size};
use crate::event_loop::EventLoopBuilder;
use crate::icon::{BadIcon, Icon, IconData};
use crate::monitor::{MonitorHandle, MonitorInfo, MonitorNativeId, VideoModeInfo};
use crate::platform::UnixBackendPreference;
use crate::platform::macos::{
    self, ActivationPolicy, EventLoopBuilderExtMacOS, MonitorHandleExtMacOS, OptionAsAlt,
    WindowAttributesExtMacOS,
};
use crate::platform::startup_notify::{self, WindowAttributesExtStartupNotify};
use crate::platform::wayland::{
    EventLoopBuilderExtWayland, MonitorHandleExtWayland, WindowAttributesExtWayland,
};
use crate::platform::web::{
    self, EventLoopBuilderExtWebSys, PollStrategy, WaitUntilStrategy, WebCanvasHandle,
    WindowAttributesExtWebSys,
};
use crate::platform::windows::{
    self, BackdropType, Color as WinColor, CornerPreference, EventLoopBuilderExtWindows,
    IconExtWindows, MonitorHandleExtWindows, WindowAttributesExtWindows,
};
use crate::platform::x11::{
    EventLoopBuilderExtX11, MonitorHandleExtX11, WindowAttributesExtX11, WindowType,
};
use crate::window::{
    ActivationToken, Fullscreen, ResizeDirection, Theme, WaylandTiledEdges,
    WaylandWmCapabilities, WaylandWmState, Window, WindowAttributes, WindowButtons, WindowId,
    WindowLevel,
};

#[test]
fn custom_cursor_and_icon_validation_including_zero_dimensions_and_win_resources() {
    let valid_rgba = vec![255_u8; 4 * 4 * 4];
    let src = CustomCursor::from_rgba(valid_rgba.clone(), 4, 4, 2, 3).expect("valid cursor");
    assert_eq!(src.width(), 4);
    assert_eq!(src.height(), 4);
    assert_eq!(src.hotspot_x(), 2);
    assert_eq!(src.hotspot_y(), 3);
    assert_eq!(src.rgba().len(), 64);

    let cursor = CustomCursor::from_source(src);
    let cursor_clone = cursor.clone();
    assert_eq!(cursor, cursor_clone);
    assert_eq!(Cursor::from(cursor), Cursor::Custom(cursor_clone));

    assert!(matches!(
        CustomCursor::from_rgba(vec![0; 3], 1, 1, 0, 0),
        Err(BadImage::ByteCountNotDivisibleBy4 { byte_count: 3 })
    ));
    assert!(matches!(
        CustomCursor::from_rgba(vec![0; 16], 4, 4, 0, 0),
        Err(BadImage::DimensionsVsPixelCount { width: 4, height: 4, width_x_height: 16, pixel_count: 4 })
    ));
    assert!(matches!(
        CustomCursor::from_rgba(vec![0; 16], 2, 2, 2, 0),
        Err(BadImage::HotspotOutOfBounds { width: 2, height: 2, hotspot_x: 2, hotspot_y: 0 })
    ));
    assert!(matches!(
        CustomCursor::from_rgba(vec![], MAX_CURSOR_SIZE + 1, 1, 0, 0),
        Err(BadImage::TooLarge { .. })
    ));

    // Icon RGBA + zero-dimension rejection
    let icon = Icon::from_rgba(valid_rgba, 4, 4).expect("valid icon");
    assert_eq!((icon.width(), icon.height(), icon.rgba().len()), (4, 4, 64));
    assert!(matches!(
        Icon::from_rgba(vec![], 0, 0),
        Err(BadIcon::ZeroDimensions { width: 0, height: 0 })
    ));
    assert!(matches!(
        Icon::from_rgba(vec![], 0, 16),
        Err(BadIcon::ZeroDimensions { width: 0, height: 16 })
    ));
    assert!(matches!(
        Icon::from_rgba(vec![0; 5], 1, 1),
        Err(BadIcon::ByteCountNotDivisibleBy4 { byte_count: 5 })
    ));
    assert!(matches!(
        Icon::from_rgba(vec![0; 8], 4, 4),
        Err(BadIcon::DimensionsVsPixelCount { width: 4, height: 4, width_x_height: 16, pixel_count: 2 })
    ));

    // Windows resource icon constructors
    let res_icon = Icon::from_resource(1, Some(PhysicalSize::new(32, 32))).unwrap();
    assert_eq!(res_icon.width(), 32);
    assert_eq!(res_icon.height(), 32);
    assert!(res_icon.rgba().is_empty());
    assert_eq!(
        res_icon.data(),
        &IconData::WindowsResource { resource_id: 1, size: Some(PhysicalSize::new(32, 32)) }
    );
    let named_icon = Icon::from_resource_name("APP_ICON", None).unwrap();
    assert_eq!(named_icon.width(), 0);
    assert!(matches!(
        Icon::from_resource(1, Some(PhysicalSize::new(0, 32))),
        Err(BadIcon::ZeroDimensions { width: 0, height: 32 })
    ));
}

#[test]
fn cursor_icon_css_names_and_resize_direction_mapping() {
    assert_eq!(CursorIcon::Default.name(), "default");
    assert_eq!(CursorIcon::Pointer.name(), "pointer");
    assert_eq!(CursorIcon::ColResize.name(), "col-resize");
    assert_eq!(CursorIcon::NwseResize.name(), "nwse-resize");
    assert_eq!(CursorIcon::ZoomOut.name(), "zoom-out");

    assert_eq!(CursorIcon::from(ResizeDirection::NorthEast), CursorIcon::NeResize);
    assert_eq!(CursorIcon::from(ResizeDirection::SouthWest), CursorIcon::SwResize);
    assert_eq!(CursorIcon::from(ResizeDirection::West), CursorIcon::WResize);
}

#[test]
fn window_attributes_defaults_and_all_platform_builders() {
    let defaults = Window::default_attributes();
    assert!(defaults.resizable);
    assert!(defaults.visible);
    assert!(defaults.decorations);
    assert!(defaults.active);
    assert!(!defaults.transparent());
    assert_eq!(defaults.enabled_buttons, WindowButtons::all());
    assert_eq!(defaults.window_level, WindowLevel::Normal);

    let icon = Icon::from_rgba(vec![0_u8; 16], 2, 2).unwrap();
    let canvas_handle = WebCanvasHandle::new(42_u64);
    let attrs = WindowAttributes::new()
        .with_title("Editor")
        .with_inner_size(LogicalSize::new(1280.0_f64, 800.0))
        .with_min_inner_size(LogicalSize::new(400.0_f64, 300.0))
        .with_max_inner_size(PhysicalSize::new(3840_u32, 2160))
        .with_position(LogicalPosition::new(40.0_f64, 60.0))
        .with_resizable(false)
        .with_enabled_buttons(WindowButtons::CLOSE | WindowButtons::MINIMIZE)
        .with_maximized(true)
        .with_visible(false)
        .with_transparent(true)
        .with_blur(true)
        .with_decorations(false)
        .with_window_level(WindowLevel::AlwaysOnTop)
        .with_window_icon(Some(icon.clone()))
        .with_theme(Some(Theme::Dark))
        .with_resize_increments(PhysicalSize::new(8_u32, 16))
        .with_content_protected(true)
        .with_active(false)
        .with_cursor(CursorIcon::Pointer)
        .with_activation_token(ActivationToken::from_raw("xdg-tok".into()))
        .with_fullscreen(Some(Fullscreen::Borderless(None)))
        .with_fullsize_content_view(true)
        .with_titlebar_transparent(true)
        .with_title_hidden(true)
        .with_has_shadow(false)
        .with_tabbing_identifier("main-tabs")
        .with_option_as_alt(OptionAsAlt::Both)
        .with_borderless_game(true)
        .with_skip_taskbar(true)
        .with_no_redirection_bitmap(true)
        .with_drag_and_drop(false)
        .with_system_backdrop(BackdropType::MainWindow)
        .with_corner_preference(CornerPreference::Round)
        .with_border_color(Some(WinColor::from_rgb(0x12, 0x34, 0x56)))
        .with_taskbar_icon(Some(icon))
        .with_override_redirect(true)
        .with_x11_window_type(vec![WindowType::Notification])
        .with_canvas(Some(canvas_handle.clone()))
        .with_canvas_id(Some("rune-canvas".into()))
        .with_prevent_default(false);

    let attrs = WindowAttributesExtWayland::with_name(attrs, "dev.rune.app", "main");
    let attrs = WindowAttributesExtX11::with_name(attrs, "Rune", "rune");

    assert_eq!(attrs.title, "Editor");
    assert_eq!(attrs.inner_size, Some(Size::Logical(LogicalSize::new(1280.0, 800.0))));
    assert_eq!(attrs.position, Some(Position::Logical(LogicalPosition::new(40.0, 60.0))));
    assert!(attrs.transparent());
    assert!(attrs.macos.fullsize_content_view);
    assert_eq!(attrs.macos.tabbing_identifier.as_deref(), Some("main-tabs"));
    assert_eq!(attrs.macos.option_as_alt, OptionAsAlt::Both);
    assert!(attrs.windows.skip_taskbar);
    assert!(attrs.windows.no_redirection_bitmap);
    assert!(!attrs.windows.drag_and_drop);
    assert_eq!(attrs.windows.border_color, Some(WinColor(0x0056_3412)));
    assert_eq!(attrs.wayland.app_id.as_deref(), Some("dev.rune.app"));
    assert_eq!(attrs.x11.general_name.as_deref(), Some("Rune"));
    assert!(attrs.x11.override_redirect);
    assert_eq!(attrs.x11.window_types, vec![WindowType::Notification]);
    assert_eq!(attrs.web.canvas.as_ref().and_then(WebCanvasHandle::downcast_ref::<u64>), Some(&42));
    assert_eq!(attrs.web.canvas_id.as_deref(), Some("rune-canvas"));
    assert!(!attrs.web.prevent_default);
    assert_eq!(attrs.activation_token.as_ref().map(ActivationToken::as_str), Some("xdg-tok"));
    assert_eq!(WindowId::from(7_u64), WindowId(7));
}

#[test]
fn monitor_eq_ord_hash_consistency_and_unix_backend_last_call_wins() {
    let base_info = MonitorInfo {
        name: Some("Primary".into()),
        size: PhysicalSize::new(2560, 1440),
        position: PhysicalPosition::new(0, 0),
        scale_factor: 2.0,
        refresh_rate_millihertz: Some(120_000),
        native_id: MonitorNativeId::Wayland(17),
        video_modes: vec![VideoModeInfo {
            size: PhysicalSize::new(2560, 1440),
            bit_depth: 32,
            refresh_rate_millihertz: 120_000,
        }],
    };
    let mut other_info = base_info.clone();
    other_info.video_modes.push(VideoModeInfo {
        size: PhysicalSize::new(1920, 1080),
        bit_depth: 32,
        refresh_rate_millihertz: 60_000,
    });

    let mon_a = MonitorHandle::new(base_info);
    let mon_b = MonitorHandle::new(other_info);
    assert_ne!(mon_a, mon_b);
    assert_ne!(mon_a.cmp(&mon_b), std::cmp::Ordering::Equal);

    let hash_of = |m: &MonitorHandle| {
        let mut h = DefaultHasher::new();
        m.hash(&mut h);
        h.finish()
    };
    assert_eq!(hash_of(&mon_a), hash_of(&mon_a.clone()));
    assert_eq!(MonitorHandleExtWayland::native_id(&mon_a), 17);
    assert_eq!(MonitorHandleExtX11::native_id(&mon_a), 0);
    assert_eq!(MonitorHandleExtMacOS::native_id(&mon_a), 0);
    assert_eq!(MonitorHandleExtWindows::hmonitor(&mon_a), 0);

    let wm = WaylandWmState {
        server_decorations: false,
        tiled_edges: Some(WaylandTiledEdges::from_array([true, false, true, false])),
        capabilities: Some(WaylandWmCapabilities::MAXIMIZE | WaylandWmCapabilities::MINIMIZE),
    };
    assert_eq!(wm.to_tuple(), (false, Some([true, false, true, false]), Some(0b1010)));

    let mut builder = EventLoopBuilder::<()>::with_user_event();
    assert_eq!(builder.unix.backend, UnixBackendPreference::Auto);
    builder.with_wayland();
    assert_eq!(builder.unix.backend, UnixBackendPreference::Wayland);
    builder.with_x11();
    assert_eq!(builder.unix.backend, UnixBackendPreference::X11);
    EventLoopBuilderExtWayland::with_any_thread(&mut builder, true);
    assert!(builder.unix.any_thread);
    builder
        .with_activation_policy(ActivationPolicy::Accessory)
        .with_default_menu(false)
        .with_dpi_aware(true)
        .with_poll_strategy(PollStrategy::Scheduler)
        .with_wait_until_strategy(WaitUntilStrategy::Worker);
    assert_eq!(builder.macos.activation_policy, ActivationPolicy::Accessory);
    assert_eq!(builder.web.poll_strategy, PollStrategy::Scheduler);
}

#[test]
fn platform_hooks_macos_windows_web_and_startup_notify() {
    // macOS direct view queries return empty / false when no live window matches.
    assert!(macos::take_key_commands(WindowId(9)).is_empty());
    assert_eq!(macos::take_quick_look(WindowId(9)), None);
    assert!(macos::take_fn_key_transitions(WindowId(9)).is_empty());
    assert!(!macos::current_event_is_first_mouse());

    // Windows warm_keyboard_layout hook
    static WARMED_TID: AtomicU32 = AtomicU32::new(0);
    windows::register_keyboard_layout_warmer(|tid| WARMED_TID.store(tid, Ordering::Release));
    windows::warm_keyboard_layout(12345);
    assert_eq!(WARMED_TID.load(Ordering::Acquire), 12345);

    // Web detach_all_web_listeners hook
    static WEB_DETACHED: AtomicBool = AtomicBool::new(false);
    web::register_web_listener_detacher(|| WEB_DETACHED.store(true, Ordering::Release));
    web::detach_all_web_listeners();
    assert!(WEB_DETACHED.load(Ordering::Acquire));

    // Startup notify reset_activation_token_env hook
    static ENV_RESET: AtomicBool = AtomicBool::new(false);
    startup_notify::register_env_reset_hook(|| ENV_RESET.store(true, Ordering::Release));
    startup_notify::reset_activation_token_env();
    assert!(ENV_RESET.load(Ordering::Acquire));
    assert_eq!(startup_notify::read_activation_token_env(true), None);
}

#[test]
fn web_global_window_and_raw_handle_ids_are_monotonic_and_checked() {
    let w1 = web::next_web_window_id();
    let w2 = web::next_web_window_id();
    assert_ne!(w1, WindowId(0));
    assert!(w2.0 > w1.0);

    let r1 = web::next_web_raw_handle_id().expect("first raw handle id");
    let r2 = web::next_web_raw_handle_id().expect("second raw handle id");
    assert_ne!(r1, 0);
    assert!(r2 > r1);

    // Exhaustion at u32::MAX returns u32::MAX once and then errors cleanly without wrapping.
    let counter = AtomicU32::new(u32::MAX);
    assert_eq!(web::next_checked_u32_id(&counter).expect("max id"), u32::MAX);
    assert!(web::next_checked_u32_id(&counter).is_err());
    assert!(web::next_checked_u32_id(&counter).is_err());
}

#[test]
fn refcell_pop_before_dispatch_allows_reentrant_enqueue_and_restore() {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    let app_slot: RefCell<Option<Vec<u32>>> = RefCell::new(Some(Vec::new()));
    let queue: RefCell<VecDeque<u32>> = RefCell::new(VecDeque::from([1, 2]));

    // Binding the temporary outside `if let` releases the RefMut before restoring `app_slot`.
    let taken = app_slot.borrow_mut().take();
    if let Some(mut seen) = taken {
        loop {
            let next = queue.borrow_mut().pop_front();
            let Some(item) = next else { break };
            seen.push(item);
            if item == 1 {
                queue.borrow_mut().push_back(3);
            }
        }
        *app_slot.borrow_mut() = Some(seen);
    }
    assert_eq!(app_slot.borrow().as_deref(), Some(&[1, 2, 3][..]));
}

#[test]
fn monitor_handle_lazy_video_modes_defers_load_and_keeps_identity_stable() {
    static LOAD_CALLS: AtomicUsize = AtomicUsize::new(0);

    fn load_modes(info: &MonitorInfo) -> Vec<VideoModeInfo> {
        LOAD_CALLS.fetch_add(1, Ordering::SeqCst);
        vec![
            VideoModeInfo {
                size: info.size,
                bit_depth: 32,
                refresh_rate_millihertz: info.refresh_rate_millihertz.unwrap_or(60_000),
            },
            VideoModeInfo {
                size: PhysicalSize::new(1920, 1080),
                bit_depth: 32,
                refresh_rate_millihertz: 60_000,
            },
        ]
    }

    let hash_of = |m: &MonitorHandle| {
        let mut h = DefaultHasher::new();
        m.hash(&mut h);
        h.finish()
    };

    LOAD_CALLS.store(0, Ordering::SeqCst);
    let base = MonitorInfo {
        name: Some("\\\\.\\DISPLAY1".into()),
        size: PhysicalSize::new(2560, 1440),
        position: PhysicalPosition::new(0, 0),
        scale_factor: 1.5,
        refresh_rate_millihertz: Some(144_000),
        native_id: MonitorNativeId::Windows {
            hmonitor: 0x1001,
            device_name: "\\\\.\\DISPLAY1".into(),
        },
        video_modes: vec![VideoModeInfo {
            size: PhysicalSize::new(800, 600),
            bit_depth: 32,
            refresh_rate_millihertz: 60_000,
        }],
    };
    let mut other_base = base.clone();
    other_base.native_id = MonitorNativeId::Windows {
        hmonitor: 0x2002,
        device_name: "\\\\.\\DISPLAY2".into(),
    };

    let mon = MonitorHandle::with_lazy_video_modes(base.clone(), load_modes);
    let mon_other = MonitorHandle::with_lazy_video_modes(other_base, load_modes);
    assert!(mon.has_lazy_video_modes());
    assert!(!mon.has_loaded_lazy_video_modes());

    // Metadata accessors, cloning, Debug, Eq, Ord, and Hash must never invoke the lazy loader.
    assert_eq!(mon.name().as_deref(), Some("\\\\.\\DISPLAY1"));
    assert_eq!(mon.size(), PhysicalSize::new(2560, 1440));
    assert_eq!(mon.position(), PhysicalPosition::new(0, 0));
    assert_eq!(mon.refresh_rate_millihertz(), Some(144_000));
    assert_eq!(mon.scale_factor(), 1.5);
    assert_eq!(
        mon.native_id_info(),
        &MonitorNativeId::Windows { hmonitor: 0x1001, device_name: "\\\\.\\DISPLAY1".into() }
    );
    let cloned = mon.clone();
    let debug_before = format!("{mon:?}");
    let hash_before = hash_of(&mon);
    let ord_before = mon.cmp(&mon_other);
    assert_eq!(mon, cloned);
    assert_ne!(mon, mon_other);
    assert_eq!(hash_of(&cloned), hash_before);
    assert_eq!(LOAD_CALLS.load(Ordering::SeqCst), 0);
    assert!(!mon.has_loaded_lazy_video_modes());

    // First video_modes() call invokes the loader exactly once; subsequent video_modes()/info()
    // calls on both original and cloned handles reuse the cached OnceLock value.
    let modes: Vec<_> = mon.video_modes().collect();
    assert_eq!(LOAD_CALLS.load(Ordering::SeqCst), 1);
    assert!(mon.has_loaded_lazy_video_modes());
    assert!(cloned.has_loaded_lazy_video_modes());
    assert_eq!(modes.len(), 2);
    assert_eq!(modes[0].size(), PhysicalSize::new(2560, 1440));
    assert_eq!(modes[0].refresh_rate_millihertz(), 144_000);
    assert_eq!(modes[0].monitor(), mon);
    assert_eq!(mon.video_modes().count(), 2);
    assert_eq!(cloned.video_modes().count(), 2);
    assert_eq!(mon.info().video_modes.len(), 2);
    assert_eq!(cloned.info().video_modes.len(), 2);
    assert_eq!(LOAD_CALLS.load(Ordering::SeqCst), 1);

    // Hash, Eq, Ord, and Debug remain identical before and after lazy loading, even against a
    // fresh unloaded handle built from the same base metadata.
    let mon_unloaded = MonitorHandle::with_lazy_video_modes(base, load_modes);
    assert_eq!(hash_of(&mon), hash_before);
    assert_eq!(hash_of(&cloned), hash_before);
    assert_eq!(hash_of(&mon_unloaded), hash_before);
    assert_eq!(mon, cloned);
    assert_eq!(mon, mon_unloaded);
    assert_eq!(mon.cmp(&mon_other), ord_before);
    assert_eq!(mon.cmp(&mon_unloaded), std::cmp::Ordering::Equal);
    assert_eq!(format!("{mon:?}"), debug_before);
    assert_eq!(LOAD_CALLS.load(Ordering::SeqCst), 1);
    assert!(!mon_unloaded.has_loaded_lazy_video_modes());
}

#[test]
fn macos_ime_key_down_routing_bypasses_idle_repeats_only_for_terminal_purpose() {
    use crate::window::ImePurpose;

    // When IME is disallowed, no keyDown routes through NSTextInputContext regardless of purpose.
    for purpose in [ImePurpose::Normal, ImePurpose::Password, ImePurpose::Terminal] {
        for is_repeat in [false, true] {
            for composing in [false, true] {
                assert!(!macos::should_handle_key_down_with_ime(false, purpose, is_repeat, composing));
            }
        }
    }

    // Normal (default) and Password keep routing repeats through IME so press-and-hold works.
    for purpose in [ImePurpose::Normal, ImePurpose::Password] {
        for is_repeat in [false, true] {
            for composing in [false, true] {
                assert!(macos::should_handle_key_down_with_ime(true, purpose, is_repeat, composing));
            }
        }
    }

    // Terminal routes initial presses and repeats during active composition through IME,
    // while bypassing NSTextInputContext for idle auto-repeat keyDowns so letters repeat.
    assert!(macos::should_handle_key_down_with_ime(true, ImePurpose::Terminal, false, false));
    assert!(!macos::should_handle_key_down_with_ime(true, ImePurpose::Terminal, true, false));
    assert!(macos::should_handle_key_down_with_ime(true, ImePurpose::Terminal, false, true));
    assert!(macos::should_handle_key_down_with_ime(true, ImePurpose::Terminal, true, true));
}