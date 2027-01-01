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

#[test]
fn plan_parent_move_keeps_reactive_chains_and_dismisses_others_topmost_first() {
    use crate::popup::PopupId;
    use super::{Win32ParentMoveEntry, plan_win32_parent_move};

    let r1 = PopupId::from_raw(1);
    let r1_child_reactive = PopupId::from_raw(2);
    let r1_child_static = PopupId::from_raw(3);
    let s1 = PopupId::from_raw(4);
    let s1_child_reactive = PopupId::from_raw(5);

    let plan = plan_win32_parent_move(&[
        Win32ParentMoveEntry { id: r1, parent_popup: None, reactive: true },
        Win32ParentMoveEntry { id: r1_child_reactive, parent_popup: Some(r1), reactive: true },
        Win32ParentMoveEntry { id: r1_child_static, parent_popup: Some(r1), reactive: false },
        Win32ParentMoveEntry { id: s1, parent_popup: None, reactive: false },
        Win32ParentMoveEntry { id: s1_child_reactive, parent_popup: Some(s1), reactive: true },
    ]);

    assert_eq!(plan.reposition, vec![r1, r1_child_reactive]);
    assert_eq!(plan.dismiss, vec![s1_child_reactive, s1, r1_child_static]);
}

#[test]
fn step_reactive_move_translates_and_reconfigures_on_logical_or_scale_change() {
    use super::step_reactive_move;

    let mut state = Win32PopupState::Closed;
    let logical = PopupAnchorRect::new(20.0, 70.0, 200.0, 100.0);
    let _ = step_lifecycle(
        &mut state,
        Win32PopupEvent::BeginOpen {
            physical_rect: PhysicalRect::new(310, 298, 200, 100),
            logical_rect: logical,
            scale_factor: 1.0,
            configure_serial: 1,
            grab_attached: true,
        },
    );
    let _ = step_lifecycle(&mut state, Win32PopupEvent::FramePresented { configure_serial: 1 });

    // Pure translation moves the HWND without emitting a redundant Configured event.
    let moved_phys = PhysicalRect::new(211, 170, 200, 100);
    let eff: Vec<_> = step_reactive_move(&mut state, moved_phys, logical, 1.0, 0)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![Win32PopupEffect::MoveResizeNoActivate { rect: moved_phys }]);
    assert_eq!(state.physical_rect(), Some(moved_phys));
    assert_eq!(state.logical_rect(), Some(logical));
    assert!(state.grab_attached());

    // Identical geometry and scale is a no-op.
    assert!(step_reactive_move(&mut state, moved_phys, logical, 1.0, 0).is_empty());

    // Flip/slide/resize near a work-area edge updates logical_rect and emits Configured.
    let flipped_phys = PhysicalRect::new(211, 20, 200, 80);
    let flipped_logical = PopupAnchorRect::new(20.0, -80.0, 200.0, 80.0);
    let flip_eff: Vec<_> = step_reactive_move(&mut state, flipped_phys, flipped_logical, 1.0, 2)
        .into_iter()
        .collect();
    assert_eq!(
        flip_eff,
        vec![
            Win32PopupEffect::MoveResizeNoActivate { rect: flipped_phys },
            Win32PopupEffect::EmitConfigured { rect: flipped_logical, serial: 2 },
        ]
    );

    // Moving across mixed-DPI monitors reconfigures even when logical_rect stays unchanged.
    let hidpi_phys = PhysicalRect::new(211, 20, 300, 120);
    let dpi_eff: Vec<_> = step_reactive_move(&mut state, hidpi_phys, flipped_logical, 1.5, 3)
        .into_iter()
        .collect();
    assert_eq!(state.scale_factor(), Some(1.5));
    assert_eq!(
        dpi_eff,
        vec![
            Win32PopupEffect::MoveResizeNoActivate { rect: hidpi_phys },
            Win32PopupEffect::EmitConfigured { rect: flipped_logical, serial: 3 },
        ]
    );
    assert!(state.grab_attached());
}

#[test]
fn step_reactive_move_updates_opening_popup_and_ignores_closed_states() {
    use super::step_reactive_move;

    let mut closed = Win32PopupState::Closed;
    let logical = PopupAnchorRect::new(10.0, 20.0, 100.0, 60.0);
    assert!(
        step_reactive_move(&mut closed, PhysicalRect::new(0, 0, 100, 60), logical, 1.0, 1)
            .is_empty()
    );

    let mut opening = Win32PopupState::Closed;
    let _ = step_lifecycle(
        &mut opening,
        Win32PopupEvent::BeginOpen {
            physical_rect: PhysicalRect::new(100, 100, 100, 60),
            logical_rect: logical,
            scale_factor: 1.0,
            configure_serial: 1,
            grab_attached: false,
        },
    );
    // Pure translation keeps configure_serial = 1 so the initial frame still reveals the popup.
    let eff: Vec<_> =
        step_reactive_move(&mut opening, PhysicalRect::new(50, 60, 100, 60), logical, 1.0, 0)
            .into_iter()
            .collect();
    assert_eq!(
        eff,
        vec![Win32PopupEffect::MoveResizeNoActivate {
            rect: PhysicalRect::new(50, 60, 100, 60),
        }]
    );
    let reveal_eff: Vec<_> =
        step_lifecycle(&mut opening, Win32PopupEvent::FramePresented { configure_serial: 1 })
            .into_iter()
            .collect();
    assert_eq!(reveal_eff, vec![Win32PopupEffect::RevealNoActivate]);

    // Closing popup ignores reactive moves.
    let _ = step_lifecycle(&mut opening, Win32PopupEvent::BeginClose);
    assert!(
        step_reactive_move(&mut opening, PhysicalRect::new(10, 10, 100, 60), logical, 1.0, 3)
            .is_empty()
    );
}

#[test]
fn cpu_popup_window_chrome_uses_layered_without_noredirectionbitmap() {
    use super::{EX_WS_EX_LAYERED, resolve_cpu_popup_window_chrome};

    let cpu = resolve_cpu_popup_window_chrome(false, false);
    assert_eq!(
        cpu.style,
        STYLE_WS_POPUP | STYLE_WS_CLIPSIBLINGS | STYLE_WS_CLIPCHILDREN
    );
    assert_ne!(cpu.ex_style & EX_WS_EX_NOACTIVATE, 0);
    assert_ne!(cpu.ex_style & EX_WS_EX_TOOLWINDOW, 0);
    assert_ne!(cpu.ex_style & EX_WS_EX_LAYERED, 0);
    assert_eq!(cpu.ex_style & EX_WS_EX_NOREDIRECTIONBITMAP, 0);
    assert_eq!(cpu.ex_style & EX_WS_EX_TOPMOST, 0);
    assert_eq!(cpu.ex_style & EX_WS_EX_TRANSPARENT, 0);
    assert_eq!(cpu.dwm, PopupDwmChrome::TransparentLayeredCpu);
    assert!(cpu.dwm.supports_transparency());
    assert_eq!(cpu.dwm.effective_shadow_insets(12.0), 12.0);
    assert!(cpu.disable_transitions);

    let topmost_passive = resolve_cpu_popup_window_chrome(true, true);
    assert_ne!(topmost_passive.ex_style & EX_WS_EX_TOPMOST, 0);
    assert_ne!(topmost_passive.ex_style & EX_WS_EX_TRANSPARENT, 0);
    assert_ne!(topmost_passive.ex_style & EX_WS_EX_LAYERED, 0);
    assert_eq!(topmost_passive.ex_style & EX_WS_EX_NOREDIRECTIONBITMAP, 0);
}
