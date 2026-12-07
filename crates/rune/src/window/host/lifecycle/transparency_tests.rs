//! Cross-platform deterministic unit tests for runtime window transparency switching and
//! automatic opaque-to-transparent backdrop promotion (`#4075`).

use std::cell::RefCell;
use std::rc::Rc;

use winit::dpi::{PhysicalPosition, Position};

use super::{
    BackdropTransparencyAction, TransparencyPlatform, TransparencyStrategy, TxAppearancePlan,
    decide_backdrop_transparency_action, decide_transparency_transition, plan_tx_appearance,
};
use crate::window::geometry::WindowHooks;
use crate::window::host::create::{DcompHandoverPlan, dcomp_handover_plan};
use crate::window::host::gpu_loss::{LatchedWakeAction, classify_latched_wake_event};
use crate::window::spec::needs_no_redirection_bitmap;
use crate::window::state::reopen::{LiveWindowState, ReopenState, RestoredSize};
use crate::window::{WakeEvent, WindowHandle};
use crate::windows::OpenAs;
use crate::{Env, Runtime, WindowBackdrop, el};

#[test]
fn transition_strategy_is_noop_when_already_in_target_state() {
    for platform in [
        TransparencyPlatform::Windows,
        TransparencyPlatform::Wayland,
        TransparencyPlatform::X11,
        TransparencyPlatform::MacOs,
        TransparencyPlatform::Other,
    ] {
        for current in [false, true] {
            for has_window in [false, true] {
                for shown in [false, true] {
                    for has_gpu in [false, true] {
                        assert_eq!(
                            decide_transparency_transition(
                                current, current, has_window, shown, has_gpu, platform,
                            ),
                            TransparencyStrategy::NoOp,
                            "platform={platform:?} current={current} has_window={has_window} shown={shown} has_gpu={has_gpu}",
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn transition_strategy_covers_opaque_transparent_opaque_across_platforms() {
    for (from, to) in [(false, true), (true, false)] {
        // Windows and X11 must recreate a shown native window (WS_EX_NOREDIRECTIONBITMAP / X11
        // 24-bit vs 32-bit visual depth).
        assert_eq!(
            decide_transparency_transition(from, to, true, true, true, TransparencyPlatform::Windows),
            TransparencyStrategy::RecreateNative,
        );
        assert_eq!(
            decide_transparency_transition(from, to, true, true, true, TransparencyPlatform::X11),
            TransparencyStrategy::RecreateNative,
        );
        // Hidden live native windows on recreate platforms drop without showing so the next reveal
        // opens directly with the new transparency.
        assert_eq!(
            decide_transparency_transition(from, to, true, false, true, TransparencyPlatform::Windows),
            TransparencyStrategy::DropHiddenWindow,
        );
        assert_eq!(
            decide_transparency_transition(from, to, true, false, true, TransparencyPlatform::X11),
            TransparencyStrategy::DropHiddenWindow,
        );

        // Wayland and macOS GPU surfaces reconfigure in place (whether shown or hidden).
        for shown in [true, false] {
            assert_eq!(
                decide_transparency_transition(from, to, true, shown, true, TransparencyPlatform::Wayland),
                TransparencyStrategy::ReconfigureInPlace,
            );
            assert_eq!(
                decide_transparency_transition(from, to, true, shown, true, TransparencyPlatform::MacOs),
                TransparencyStrategy::ReconfigureInPlace,
            );
        }

        // Without a live GPU surface (CPU-first or CPU fallback), even Wayland/macOS recreate when
        // shown or drop when hidden because software buffers carry fixed alpha format.
        assert_eq!(
            decide_transparency_transition(from, to, true, true, false, TransparencyPlatform::Wayland),
            TransparencyStrategy::RecreateNative,
        );
        assert_eq!(
            decide_transparency_transition(from, to, true, false, false, TransparencyPlatform::MacOs),
            TransparencyStrategy::DropHiddenWindow,
        );

        // Before a native window exists (or after release while hidden), update options only.
        for platform in [
            TransparencyPlatform::Windows,
            TransparencyPlatform::Wayland,
            TransparencyPlatform::X11,
            TransparencyPlatform::MacOs,
        ] {
            assert_eq!(
                decide_transparency_transition(from, to, false, false, false, platform),
                TransparencyStrategy::UpdateOptionsOnly,
            );
        }

        // Unsupported platforms always fall back to NoOp.
        assert_eq!(
            decide_transparency_transition(from, to, true, true, true, TransparencyPlatform::Other),
            TransparencyStrategy::NoOp,
        );
        assert_eq!(
            decide_transparency_transition(from, to, false, false, false, TransparencyPlatform::Other),
            TransparencyStrategy::NoOp,
        );
    }
}

#[test]
fn backdrop_auto_switches_opaque_to_transparent_only_when_supported_and_never_reverts_on_none() {
    // Supported non-None backdrop on an opaque live window promotes to transparent automatically.
    for variant in [
        WindowBackdrop::Mica,
        WindowBackdrop::MicaAlt,
        WindowBackdrop::Acrylic,
        WindowBackdrop::Blur,
    ] {
        assert_eq!(
            decide_backdrop_transparency_action(variant, false, true, true, false),
            BackdropTransparencyAction::SwitchToTransparent,
            "{variant:?}",
        );
        // Unsupported backdrop on an opaque window is a no-op (never recreates).
        assert_eq!(
            decide_backdrop_transparency_action(variant, false, true, false, false),
            BackdropTransparencyAction::Keep,
            "{variant:?}",
        );
        // CpuFirst opaque window awaiting GPU handover defers until handover completes.
        assert_eq!(
            decide_backdrop_transparency_action(variant, false, true, false, true),
            BackdropTransparencyAction::DeferUntilGpuHandover,
            "{variant:?}",
        );
        // Already transparent window keeps transparency as-is.
        assert_eq!(
            decide_backdrop_transparency_action(variant, true, true, true, false),
            BackdropTransparencyAction::Keep,
            "{variant:?}",
        );
        // Unopened/released window without a live native window does not prematurely recreate.
        assert_eq!(
            decide_backdrop_transparency_action(variant, false, false, true, false),
            BackdropTransparencyAction::Keep,
            "{variant:?}",
        );
    }

    // WindowBackdrop::None NEVER switches a transparent window back to opaque (or defers).
    assert_eq!(
        decide_backdrop_transparency_action(WindowBackdrop::None, true, true, true, false),
        BackdropTransparencyAction::Keep,
    );
    assert_eq!(
        decide_backdrop_transparency_action(WindowBackdrop::None, false, true, true, true),
        BackdropTransparencyAction::Keep,
    );
}

#[test]
fn same_turn_tx_appearance_coalesces_into_single_transition() {
    assert_eq!(plan_tx_appearance(None, None), TxAppearancePlan::None);
    assert_eq!(plan_tx_appearance(Some(true), None), TxAppearancePlan::TransparentOnly(true));
    assert_eq!(plan_tx_appearance(Some(false), None), TxAppearancePlan::TransparentOnly(false));
    assert_eq!(
        plan_tx_appearance(None, Some(WindowBackdrop::Mica)),
        TxAppearancePlan::BackdropOnly(WindowBackdrop::Mica),
    );
    assert_eq!(
        plan_tx_appearance(Some(true), Some(WindowBackdrop::Mica)),
        TxAppearancePlan::StoreBackdropThenTransparent {
            backdrop: WindowBackdrop::Mica,
            transparent: true,
        },
    );
    assert_eq!(
        plan_tx_appearance(Some(false), Some(WindowBackdrop::None)),
        TxAppearancePlan::StoreBackdropThenTransparent {
            backdrop: WindowBackdrop::None,
            transparent: false,
        },
    );
    // Explicit transparent(false) wins in the same turn so ResizeSync is restored cleanly.
    assert_eq!(
        plan_tx_appearance(Some(false), Some(WindowBackdrop::Acrylic)),
        TxAppearancePlan::StoreBackdropThenTransparent {
            backdrop: WindowBackdrop::Acrylic,
            transparent: false,
        },
    );
}

#[test]
fn windows_recreation_toggles_no_redirection_bitmap_and_restores_resize_sync_handover() {
    let visual = wgpu::Dx12SwapchainKind::DxgiFromVisual;
    // Opaque initial window: no WS_EX_NOREDIRECTIONBITMAP, ResizeSync gets Handover(topmost=false).
    assert!(!needs_no_redirection_bitmap(false, visual));
    assert_eq!(
        dcomp_handover_plan(false, false, true, false, false, visual),
        DcompHandoverPlan::Create { topmost: false },
    );

    // Switched to transparent: WS_EX_NOREDIRECTIONBITMAP set, ResizeSync handover skipped.
    assert!(needs_no_redirection_bitmap(true, visual));
    assert_eq!(
        dcomp_handover_plan(true, false, true, false, false, visual),
        DcompHandoverPlan::None,
    );

    // Switched back to opaque: WS_EX_NOREDIRECTIONBITMAP cleared, ResizeSync handover restored.
    assert!(!needs_no_redirection_bitmap(false, visual));
    assert_eq!(
        dcomp_handover_plan(false, false, true, false, false, visual),
        DcompHandoverPlan::Create { topmost: false },
    );
}

#[test]
fn recreation_preserves_placement_maximized_hooks_and_in_view_keyboard_focus() {
    // 1. ReopenState preserves normal placement and maximized state + Windows restore frame.
    let mut reopen = ReopenState::new(OpenAs::Normal);
    let normal_pos = Position::Physical(PhysicalPosition::new(140, 90));
    reopen.record_live(
        LiveWindowState {
            maximized: false,
            full_screen: false,
            minimized: false,
            logical_size: Some((800.0, 600.0)),
            physical_size: Some((1200, 900)),
            position: Some(normal_pos),
            restore_frame: None,
        },
        true,
        true,
        true,
    );
    let plan = reopen.create_plan(true, false);
    assert_eq!(plan.open_as, OpenAs::Normal);
    assert_eq!(plan.size, Some(RestoredSize::Physical(1200, 900)));
    assert_eq!(plan.position, Some(normal_pos));

    // Maximized window preserves OpenAs::Maximized and updates restore_frame without overwriting
    // restored bounds with monitor-filling dimensions.
    reopen.record_live(
        LiveWindowState {
            maximized: true,
            full_screen: false,
            minimized: false,
            logical_size: Some((1920.0, 1080.0)),
            physical_size: Some((2880, 1620)),
            position: Some(Position::Physical(PhysicalPosition::new(0, 0))),
            restore_frame: Some(((200, 120), (1280, 720))),
        },
        true,
        true,
        true,
    );
    let max_plan = reopen.create_plan(true, false);
    assert_eq!(max_plan.open_as, OpenAs::Maximized);
    assert_eq!(max_plan.size, Some(RestoredSize::Physical(1280, 720)));
    assert_eq!(max_plan.position, Some(Position::Physical(PhysicalPosition::new(200, 120))));

    // 2. WindowHooks keeps on_window_released -> on_window strictly 1:1 without re-running on_created.
    let events: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let (e_created, e_win, e_rel) = (events.clone(), events.clone(), events.clone());
    let mut hooks = WindowHooks::new(
        Some(Box::new(move |_| e_created.borrow_mut().push("on_created"))),
        Some(Box::new(move |_| e_win.borrow_mut().push("on_window"))),
        Some(Box::new(move |_| e_rel.borrow_mut().push("on_window_released"))),
        None,
    );
    let handle = WindowHandle::new("main");
    hooks.announce(&handle);
    // Opaque -> transparent recreation (same handle, no on_close).
    hooks.release(&handle, true);
    hooks.announce(&handle);
    // Transparent -> opaque recreation (same handle, no on_close).
    hooks.release(&handle, true);
    hooks.announce(&handle);
    assert_eq!(
        *events.borrow(),
        vec![
            "on_created",
            "on_window",
            "on_window_released",
            "on_window",
            "on_window_released",
            "on_window",
        ],
    );

    // 3. In-view keyboard focus survives keys_lost + settle_reveal + transparent toggle.
    let mut rt = Runtime::new(
        (),
        |_: &(), _| el().key("editor").focusable(true).size(120.0, 40.0),
        (320.0, 240.0),
        Env::default(),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("editor", true));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("editor"));

    // Simulate the runtime steps performed across `teardown_native_window_keeping_gpu` + `try_create`.
    rt.core_mut().keys_lost();
    rt.core_mut().cancel_pointer();
    rt.set_transparent(true);
    rt.core_mut().settle_reveal();
    rt.frame(0.0);
    assert!(rt.transparent());
    assert_eq!(rt.presented_focus_key(), Some("editor"));

    rt.core_mut().keys_lost();
    rt.set_transparent(false);
    rt.core_mut().settle_reveal();
    rt.frame(0.0);
    assert!(!rt.transparent());
    assert_eq!(rt.presented_focus_key(), Some("editor"));
}

#[test]
fn latched_gpu_loss_drops_window_transparent_wake_event() {
    assert_eq!(
        classify_latched_wake_event(&WakeEvent::WindowTransparent(0, true)),
        LatchedWakeAction::Drop,
    );
    assert_eq!(
        classify_latched_wake_event(&WakeEvent::WindowTransparent(0, false)),
        LatchedWakeAction::Drop,
    );
}

#[test]
fn create_path_resets_runtime_transparent_when_switching_back_to_opaque() {
    let create_src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/window/host/create/mod.rs"
    ))
    .expect("read src/window/host/create/mod.rs");
    assert!(
        create_src.contains("self.app.rt_mut().set_transparent(actual_transparent)"),
        "try_create must update RuntimeCore::transparent unconditionally so transparent -> opaque clears it",
    );
    assert!(
        create_src.contains("self.recreating_for_transparency"),
        "try_create must suppress transitions / defer X11 map during transparency recreation",
    );
}
