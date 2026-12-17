use crate::popup::PopupAnchorRect;

use super::{
    EX_WS_EX_NOACTIVATE, EX_WS_EX_NOREDIRECTIONBITMAP, EX_WS_EX_TOOLWINDOW, EX_WS_EX_TOPMOST,
    EX_WS_EX_TRANSPARENT, HoverTrackEffect, HoverTrackEvent, HoverTrackState, PhysicalRect,
    PopupDwmChrome, STYLE_WS_CLIPCHILDREN, STYLE_WS_CLIPSIBLINGS, STYLE_WS_POPUP, TeardownPhase,
    WIN11_CORNER_BUILD, Win32PopupEffect, Win32PopupEvent, Win32PopupState,
    resolve_popup_window_chrome, step_hover_track, step_lifecycle,
};

fn sample_phys() -> PhysicalRect {
    PhysicalRect::new(240, 180, 300, 220)
}

fn sample_logical() -> PopupAnchorRect {
    PopupAnchorRect::new(40.0, 60.0, 200.0, 146.0)
}

#[test]
fn lifecycle_open_present_reposition_close_enforces_strict_surface_before_hwnd_order() {
    let mut state = Win32PopupState::Closed;
    assert!(!state.is_live());
    assert!(!state.is_open());

    let eff = step_lifecycle(
        &mut state,
        Win32PopupEvent::BeginOpen {
            physical_rect: sample_phys(),
            logical_rect: sample_logical(),
            scale_factor: 1.5,
            configure_serial: 1,
            grab_attached: true,
        },
    );
    assert!(matches!(state, Win32PopupState::Opening { .. }));
    assert!(state.is_live());
    assert!(
        !state.is_open(),
        "HWND stays hidden until first frame presents"
    );
    assert_eq!(
        eff.into_iter().collect::<Vec<_>>(),
        vec![Win32PopupEffect::EmitConfigured {
            rect: sample_logical(),
            serial: 1,
        }]
    );

    // Stale configure serial cannot reveal the window early.
    let stale = step_lifecycle(
        &mut state,
        Win32PopupEvent::FramePresented {
            configure_serial: 99,
        },
    );
    assert!(stale.is_empty());
    assert!(matches!(state, Win32PopupState::Opening { .. }));

    // Matching first frame present transitions Opening -> Open and reveals without activating.
    let reveal = step_lifecycle(
        &mut state,
        Win32PopupEvent::FramePresented {
            configure_serial: 1,
        },
    );
    assert!(state.is_open());
    assert!(state.grab_attached());
    assert_eq!(
        reveal.into_iter().collect::<Vec<_>>(),
        vec![Win32PopupEffect::RevealNoActivate]
    );

    // Subsequent FramePresented while Open is a no-op (no redundant ShowWindow).
    let again = step_lifecycle(
        &mut state,
        Win32PopupEvent::FramePresented {
            configure_serial: 1,
        },
    );
    assert!(again.is_empty());

    // Reposition moves atomically, emits Repositioned, then Configured.
    let next_phys = PhysicalRect::new(300, 90, 320, 240);
    let next_log = PopupAnchorRect::new(80.0, 10.0, 213.0, 160.0);
    let repos = step_lifecycle(
        &mut state,
        Win32PopupEvent::Reposition {
            physical_rect: next_phys,
            logical_rect: next_log,
            scale_factor: 1.5,
            token: 7,
            configure_serial: 2,
        },
    );
    assert_eq!(state.physical_rect(), Some(next_phys));
    assert_eq!(
        repos.into_iter().collect::<Vec<_>>(),
        vec![
            Win32PopupEffect::MoveResizeNoActivate { rect: next_phys },
            Win32PopupEffect::EmitRepositioned { token: 7 },
            Win32PopupEffect::EmitConfigured {
                rect: next_log,
                serial: 2,
            },
        ]
    );

    // BeginClose hides and requests DropGpuSurface FIRST — never DestroyHwnd yet!
    let close = step_lifecycle(&mut state, Win32PopupEvent::BeginClose);
    assert_eq!(
        state,
        Win32PopupState::Closing {
            phase: TeardownPhase::AwaitingSurfaceDrop
        }
    );
    assert_eq!(
        close.into_iter().collect::<Vec<_>>(),
        vec![
            Win32PopupEffect::HideWindow,
            Win32PopupEffect::DropGpuSurface,
        ]
    );

    // Duplicate BeginClose or HwndDestroyed before SurfaceDropped is ignored.
    assert!(step_lifecycle(&mut state, Win32PopupEvent::BeginClose).is_empty());
    assert!(step_lifecycle(&mut state, Win32PopupEvent::HwndDestroyed).is_empty());

    // Only once SurfaceDropped arrives does DestroyHwnd emit.
    let after_surf = step_lifecycle(&mut state, Win32PopupEvent::SurfaceDropped);
    assert_eq!(
        state,
        Win32PopupState::Closing {
            phase: TeardownPhase::AwaitingHwndDestroy
        }
    );
    assert_eq!(
        after_surf.into_iter().collect::<Vec<_>>(),
        vec![Win32PopupEffect::DestroyHwnd]
    );

    let done = step_lifecycle(&mut state, Win32PopupEvent::HwndDestroyed);
    assert!(done.is_empty());
    assert_eq!(state, Win32PopupState::Closed);
}

#[test]
fn external_hwnd_destroy_drops_surface_without_double_destroy() {
    let mut state = Win32PopupState::Closed;
    let _ = step_lifecycle(
        &mut state,
        Win32PopupEvent::BeginOpen {
            physical_rect: sample_phys(),
            logical_rect: sample_logical(),
            scale_factor: 1.0,
            configure_serial: 1,
            grab_attached: false,
        },
    );

    let eff = step_lifecycle(&mut state, Win32PopupEvent::ExternalHwndDestroyed);
    assert_eq!(
        state,
        Win32PopupState::Closing {
            phase: TeardownPhase::ExternalSurfaceOnly
        }
    );
    assert_eq!(
        eff.into_iter().collect::<Vec<_>>(),
        vec![Win32PopupEffect::DropGpuSurface]
    );

    // Dropping the surface transitions directly to Closed without emitting DestroyHwnd.
    let finish = step_lifecycle(&mut state, Win32PopupEvent::SurfaceDropped);
    assert!(finish.is_empty());
    assert_eq!(state, Win32PopupState::Closed);
}

#[test]
fn scale_changed_updates_both_opening_and_open_states_and_sanitizes_scale() {
    let mut state = Win32PopupState::Closed;
    let _ = step_lifecycle(
        &mut state,
        Win32PopupEvent::BeginOpen {
            physical_rect: sample_phys(),
            logical_rect: sample_logical(),
            scale_factor: f32::NAN,
            configure_serial: 1,
            grab_attached: false,
        },
    );
    assert_eq!(state.scale_factor(), Some(1.0));

    let scaled_phys = PhysicalRect::new(240, 180, 400, 292);
    let eff = step_lifecycle(
        &mut state,
        Win32PopupEvent::ScaleChanged {
            physical_rect: scaled_phys,
            logical_rect: sample_logical(),
            scale_factor: 2.0,
            configure_serial: 2,
        },
    );
    assert_eq!(state.scale_factor(), Some(2.0));
    assert_eq!(
        eff.into_iter().collect::<Vec<_>>(),
        vec![
            Win32PopupEffect::MoveResizeNoActivate { rect: scaled_phys },
            Win32PopupEffect::EmitConfigured {
                rect: sample_logical(),
                serial: 2,
            },
        ]
    );
}

#[test]
fn hover_track_state_arms_tme_leave_once_until_leave() {
    let mut hover = HoverTrackState::Outside;
    let enter = step_hover_track(&mut hover, HoverTrackEvent::Move { x: 10.0, y: 20.0 });
    assert_eq!(hover, HoverTrackState::Inside);
    assert_eq!(
        enter.into_iter().collect::<Vec<_>>(),
        vec![
            HoverTrackEffect::ArmTrackMouseLeave,
            HoverTrackEffect::EmitEnter { x: 10.0, y: 20.0 },
        ]
    );

    let motion = step_hover_track(&mut hover, HoverTrackEvent::Move { x: 15.0, y: 22.0 });
    assert_eq!(
        motion.into_iter().collect::<Vec<_>>(),
        vec![HoverTrackEffect::EmitMotion { x: 15.0, y: 22.0 }]
    );

    let leave = step_hover_track(&mut hover, HoverTrackEvent::Leave);
    assert_eq!(hover, HoverTrackState::Outside);
    assert_eq!(
        leave.into_iter().collect::<Vec<_>>(),
        vec![HoverTrackEffect::EmitLeave]
    );

    // Duplicate leave while Outside is ignored.
    assert!(step_hover_track(&mut hover, HoverTrackEvent::Leave).is_empty());
}

#[test]
fn sync_physical_size_resizes_opening_hwnd_before_reveal_on_dpi_change() {
    let mut state = Win32PopupState::Closed;
    let _ = step_lifecycle(
        &mut state,
        Win32PopupEvent::BeginOpen {
            physical_rect: sample_phys(),
            logical_rect: sample_logical(),
            scale_factor: 1.0,
            configure_serial: 1,
            grab_attached: false,
        },
    );
    assert!(
        step_lifecycle(
            &mut state,
            Win32PopupEvent::SyncPhysicalSize {
                width: 300,
                height: 220,
            },
        )
        .is_empty()
    );
    let eff = step_lifecycle(
        &mut state,
        Win32PopupEvent::SyncPhysicalSize {
            width: 450,
            height: 330,
        },
    );
    assert_eq!(
        state.physical_rect(),
        Some(PhysicalRect::new(240, 180, 450, 330))
    );
    assert_eq!(
        eff.into_iter().collect::<Vec<_>>(),
        vec![Win32PopupEffect::MoveResizeNoActivate {
            rect: PhysicalRect::new(240, 180, 450, 330),
        }]
    );
}

#[test]
fn popup_window_chrome_sets_noactivate_toolwindow_and_os_version_dwm_policy() {
    let dcomp_win11 = resolve_popup_window_chrome(Some(WIN11_CORNER_BUILD), true, false, false);
    assert_eq!(
        dcomp_win11.style,
        STYLE_WS_POPUP | STYLE_WS_CLIPSIBLINGS | STYLE_WS_CLIPCHILDREN
    );
    assert_ne!(dcomp_win11.ex_style & EX_WS_EX_NOACTIVATE, 0);
    assert_ne!(dcomp_win11.ex_style & EX_WS_EX_TOOLWINDOW, 0);
    assert_ne!(dcomp_win11.ex_style & EX_WS_EX_NOREDIRECTIONBITMAP, 0);
    assert_eq!(dcomp_win11.ex_style & EX_WS_EX_TOPMOST, 0);
    assert_eq!(dcomp_win11.ex_style & EX_WS_EX_TRANSPARENT, 0);
    assert_eq!(
        dcomp_win11.dwm,
        PopupDwmChrome::TransparentDirectComposition
    );
    assert!(dcomp_win11.disable_transitions);

    let passive_tooltip = resolve_popup_window_chrome(Some(22621), true, false, true);
    assert_ne!(passive_tooltip.ex_style & EX_WS_EX_TRANSPARENT, 0);

    let opaque_win11 = resolve_popup_window_chrome(Some(22621), false, true, false);
    assert_eq!(opaque_win11.ex_style & EX_WS_EX_NOREDIRECTIONBITMAP, 0);
    assert_ne!(opaque_win11.ex_style & EX_WS_EX_TOPMOST, 0);
    assert_eq!(opaque_win11.dwm, PopupDwmChrome::OpaqueWin11RoundSmall);

    let opaque_win10 = resolve_popup_window_chrome(Some(19045), false, false, false);
    assert_eq!(opaque_win10.dwm, PopupDwmChrome::OpaqueWin10DropShadow);
}
