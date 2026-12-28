//! Unit tests for macOS state machines, keycode/modifier translation, geometry, and gestures.

use rune_objc::app_kit::{NSEventModifierFlags, NSEventPhase, NSWindowStyleMask};
use rune_objc::{NSPoint, NSRect, NSSize};

use super::app::{device_events_allowed, should_activate_window_on_launch};
use super::keyboard::{
    code_to_key, code_to_location, extra_function_key_to_code, modifiers_from_flags,
};
use super::fullscreen::{
    FullscreenHideAction, FullscreenHideEvent, FullscreenHideState,
    clamped_frame_preserving_top_left,
};
use super::gestures::{
    CursorRectKind, PHASE_BEGAN, PHASE_CANCELLED, PHASE_CHANGED, PHASE_ENDED, PHASE_MAY_BEGIN,
    PHASE_NONE, PHASE_STATIONARY, cursor_rect_action, cursor_rect_inset_flags,
    mouse_moved_tracking_options, physical_position_key, scroll_wheel_phase, scroll_wheel_step,
    should_emit_synthetic_mouse_motion, swipe_button,
};
use super::view_ime::{
    ImeState, InputContextAction, InsertTextAction, LazyInputContext, MacosIme, MouseDownAction,
    UnmarkTextAction, byte_of, utf16_of,
};
use crate::dpi::PhysicalPosition;
use crate::event::{DeviceEvents, MouseButton, TouchPhase};
use crate::keyboard::{
    Key, KeyCode, KeyLocation, ModifiersKeyState, ModifiersState, NamedKey, PhysicalKey,
};

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

#[test]
fn fullscreen_hide_windowed_and_simple_order_out_immediately() {
    let mut state = FullscreenHideState::default();
    assert_eq!(
        state.step(FullscreenHideEvent::Hide {
            style_mask_fullscreen: false,
            simple_fullscreen: false,
        }),
        FullscreenHideAction::OrderOut,
    );
    assert_eq!(
        state.step(FullscreenHideEvent::Hide {
            style_mask_fullscreen: false,
            simple_fullscreen: true,
        }),
        FullscreenHideAction::OrderOut,
    );
}

#[test]
fn fullscreen_hide_exits_space_before_ordering_out() {
    let mut state = FullscreenHideState::Windowed;
    assert_eq!(state.step(FullscreenHideEvent::WillEnterFullScreen), FullscreenHideAction::None);
    assert_eq!(state.step(FullscreenHideEvent::DidEnterFullScreen), FullscreenHideAction::None);
    assert_eq!(state, FullscreenHideState::FullScreen);

    assert_eq!(
        state.step(FullscreenHideEvent::Hide {
            style_mask_fullscreen: true,
            simple_fullscreen: false,
        }),
        FullscreenHideAction::ExitFullScreen,
    );
    assert_eq!(state, FullscreenHideState::Exiting { hide_after: true });

    // Idempotent repeated hide during exit.
    assert_eq!(
        state.step(FullscreenHideEvent::Hide {
            style_mask_fullscreen: true,
            simple_fullscreen: false,
        }),
        FullscreenHideAction::None,
    );
    assert_eq!(state.step(FullscreenHideEvent::DidExitFullScreen), FullscreenHideAction::OrderOut);
    assert_eq!(state, FullscreenHideState::Windowed);
}

#[test]
fn fullscreen_hide_show_cancels_pending_hide() {
    let mut state = FullscreenHideState::FullScreen;
    assert_eq!(
        state.step(FullscreenHideEvent::Hide {
            style_mask_fullscreen: true,
            simple_fullscreen: false,
        }),
        FullscreenHideAction::ExitFullScreen,
    );
    assert_eq!(state.step(FullscreenHideEvent::Show), FullscreenHideAction::None);
    assert_eq!(state.step(FullscreenHideEvent::DidExitFullScreen), FullscreenHideAction::None);
    assert_eq!(state, FullscreenHideState::Windowed);
}

#[test]
fn fullscreen_hide_failure_falls_back_without_wedging() {
    let mut state = FullscreenHideState::FullScreen;
    assert_eq!(
        state.step(FullscreenHideEvent::Hide {
            style_mask_fullscreen: true,
            simple_fullscreen: false,
        }),
        FullscreenHideAction::ExitFullScreen,
    );
    assert_eq!(
        state.step(FullscreenHideEvent::DidFailToExitFullScreen),
        FullscreenHideAction::OrderOut,
    );
    assert_eq!(
        state.step(FullscreenHideEvent::DidFailToExitFullScreen),
        FullscreenHideAction::None,
    );
}

#[test]
fn macos_ime_state_machine_handles_commit_direct_and_mouse_down() {
    let mut ime = MacosIme::default();
    assert!(!ime.is_enabled());
    assert!(ime.should_emit_key_up());

    // Direct insert outside keyDown (Emoji & Symbols picker / dictation).
    assert_eq!(ime.insert_text(false, "🎉"), InsertTextAction::CommitDirect);

    // Preedit then commit inside keyDown.
    let old = ime.begin_key_down();
    assert!(ime.set_marked_text(true));
    assert_eq!(ime.state(), ImeState::Preedit);
    assert!(!ime.finish_key_down(old, true));

    let old = ime.begin_key_down();
    assert_eq!(ime.insert_text(true, "日本"), InsertTextAction::CommitMarked);
    assert!(!ime.finish_key_down(old, true));
    assert_eq!(ime.state(), ImeState::Ground);

    // Mouse-down flush with active marked text.
    let old = ime.begin_key_down();
    assert!(!ime.set_marked_text(true));
    assert!(!ime.finish_key_down(old, true));
    assert!(ime.begin_mouse_down(true));
    assert_eq!(ime.finish_mouse_down(true, "ni"), MouseDownAction::ClearAndCommit);
    assert_eq!(ime.state(), ImeState::Ground);
}

#[test]
fn macos_ime_do_command_by_selector_records_non_noop_commands() {
    let mut ime = MacosIme::default();
    let old = ime.begin_key_down();
    assert!(ime.do_command_by_selector(false, false));
    assert!(!ime.do_command_by_selector(false, true));
    assert!(ime.finish_key_down(old, true));
}

#[test]
fn lazy_input_context_defers_creation_until_ime_allowed() {
    let mut ctx = LazyInputContext::default();
    assert!(!ctx.is_created());
    assert!(!ctx.should_expose(false, false));
    assert!(ctx.should_expose(true, false));
    assert!(ctx.should_expose(false, true));
    assert_eq!(ctx.on_ime_allowed_changed(false, true), InputContextAction::None);
    assert_eq!(ctx.on_ime_allowed_changed(true, false), InputContextAction::None);
    assert_eq!(ctx.on_ime_allowed_changed(true, true), InputContextAction::Activate);
    ctx.mark_created();
    assert_eq!(ctx.on_ime_allowed_changed(false, true), InputContextAction::DeactivateIfCurrent);
}

#[test]
fn swipe_button_maps_horizontal_discrete_and_ended_swipes() {
    assert_eq!(swipe_button(1.0, 0.0, PHASE_NONE), Some(MouseButton::Back));
    assert_eq!(swipe_button(-1.0, 0.0, PHASE_NONE), Some(MouseButton::Forward));
    assert_eq!(swipe_button(1.0, 0.0, PHASE_ENDED), Some(MouseButton::Back));
    assert_eq!(swipe_button(-1.0, 0.0, PHASE_ENDED), Some(MouseButton::Forward));
    for phase in [PHASE_MAY_BEGIN, PHASE_BEGAN, PHASE_STATIONARY, PHASE_CHANGED, PHASE_CANCELLED] {
        assert_eq!(swipe_button(1.0, 0.0, phase), None);
    }
    assert_eq!(swipe_button(0.0, 1.0, PHASE_NONE), None);
    assert_eq!(swipe_button(1.0, 1.0, PHASE_NONE), None);
    assert_eq!(swipe_button(f64::NAN, 0.0, PHASE_NONE), None);
}

#[test]
fn cursor_rect_inset_and_visibility_rules() {
    let bounds = rect(0.0, 0.0, 800.0, 600.0);
    assert_eq!(
        cursor_rect_action(true, bounds, false, false),
        Some((CursorRectKind::Custom, bounds)),
    );
    assert_eq!(
        cursor_rect_action(false, bounds, true, true),
        Some((CursorRectKind::Invisible, bounds)),
    );
    assert_eq!(
        cursor_rect_action(true, bounds, true, false),
        Some((CursorRectKind::Custom, rect(4.0, 0.0, 792.0, 596.0))),
    );
    assert_eq!(
        cursor_rect_action(true, bounds, true, true),
        Some((CursorRectKind::Custom, rect(4.0, 4.0, 792.0, 592.0))),
    );
    assert_eq!(cursor_rect_action(true, rect(0.0, 0.0, 8.0, 100.0), true, true), None);
    assert_eq!(cursor_rect_action(true, rect(0.0, 0.0, 8.0, 8.0), true, true), None);

    let titled_resizable = NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable;
    assert_eq!(cursor_rect_inset_flags(titled_resizable), (true, false));
    assert_eq!(
        cursor_rect_inset_flags(titled_resizable | NSWindowStyleMask::FullSizeContentView),
        (true, true),
    );
    assert_eq!(
        cursor_rect_inset_flags(titled_resizable | NSWindowStyleMask::FullScreen),
        (false, false),
    );
}

#[test]
fn scroll_wheel_phase_and_synthetic_motion_dedup() {
    assert_eq!(scroll_wheel_phase(NSEventPhase::None, NSEventPhase::Began), TouchPhase::Started);
    assert_eq!(
        scroll_wheel_phase(NSEventPhase::None, NSEventPhase::Cancelled),
        TouchPhase::Cancelled
    );
    assert_eq!(
        scroll_wheel_phase(NSEventPhase::Cancelled, NSEventPhase::Ended),
        TouchPhase::Cancelled
    );
    assert_eq!(scroll_wheel_step(Some(NSEventPhase::None), Some(NSEventPhase::Began)), (TouchPhase::Started, Some(false)));
    assert_eq!(scroll_wheel_step(Some(NSEventPhase::None), Some(NSEventPhase::Changed)), (TouchPhase::Moved, Some(false)));
    assert_eq!(scroll_wheel_step(Some(NSEventPhase::None), Some(NSEventPhase::Ended)), (TouchPhase::Ended, Some(false)));
    assert_eq!(scroll_wheel_step(Some(NSEventPhase::None), Some(NSEventPhase::None)), (TouchPhase::Moved, Some(false)));
    assert_eq!(scroll_wheel_step(Some(NSEventPhase::Began), Some(NSEventPhase::None)), (TouchPhase::Started, Some(true)));
    assert_eq!(scroll_wheel_step(Some(NSEventPhase::Changed), Some(NSEventPhase::None)), (TouchPhase::Moved, Some(true)));
    assert_eq!(scroll_wheel_step(Some(NSEventPhase::Ended), Some(NSEventPhase::None)), (TouchPhase::Ended, Some(true)));
    assert_eq!(scroll_wheel_step(Some(NSEventPhase::Cancelled), Some(NSEventPhase::None)), (TouchPhase::Cancelled, Some(true)));
    assert_eq!(scroll_wheel_step(None, Some(NSEventPhase::Began)), (TouchPhase::Started, None));

    let p0 = PhysicalPosition::new(100.0, 200.0);
    let p1 = PhysicalPosition::new(101.0, 200.0);
    assert!(should_emit_synthetic_mouse_motion(None, p0));
    assert!(!should_emit_synthetic_mouse_motion(Some(physical_position_key(p0)), p0));
    assert!(should_emit_synthetic_mouse_motion(Some(physical_position_key(p0)), p1));

    let opts = mouse_moved_tracking_options();
    assert!(opts.contains(rune_objc::app_kit::NSTrackingAreaOptions::MouseMoved));
    assert!(opts.contains(rune_objc::app_kit::NSTrackingAreaOptions::ActiveAlways));
    assert!(opts.contains(rune_objc::app_kit::NSTrackingAreaOptions::InVisibleRect));
}

#[test]
fn clamped_frame_preserves_top_left_corner() {
    let frame = rect(100.0, 200.0, 500.0, 400.0);
    let clamped = clamped_frame_preserving_top_left(
        frame,
        NSSize::new(500.0, 372.0),
        NSSize::new(600.0, 472.0),
        NSSize::new(600.0, 500.0),
    )
    .expect("clamped size differs");
    assert_eq!(clamped.origin.x, 100.0);
    assert_eq!(clamped.origin.y + clamped.size.height, frame.origin.y + frame.size.height);
    assert_eq!(
        clamped_frame_preserving_top_left(
            frame,
            NSSize::new(500.0, 372.0),
            NSSize::new(500.0, 372.0),
            NSSize::new(500.0, 400.0),
        ),
        None
    );
}

#[test]
fn keyboard_modifier_and_utf16_conversions() {
    let mods = modifiers_from_flags(
        NSEventModifierFlags::Shift
            | NSEventModifierFlags::Command
            | NSEventModifierFlags::CapsLock
            | NSEventModifierFlags(0x0000_0002)
            | NSEventModifierFlags(0x0000_0008),
    );
    assert!(mods.state().contains(ModifiersState::SHIFT | ModifiersState::SUPER | ModifiersState::CAPS_LOCK));
    assert_eq!(mods.lshift_state(), ModifiersKeyState::Pressed);
    assert_eq!(mods.lsuper_state(), ModifiersKeyState::Pressed);
    assert_eq!(mods.rshift_state(), ModifiersKeyState::Unknown);

    assert_eq!(code_to_key(PhysicalKey::Code(KeyCode::Enter), 0x24), Key::Named(NamedKey::Enter));
    assert_eq!(code_to_location(PhysicalKey::Code(KeyCode::SuperLeft)), KeyLocation::Left);
    assert_eq!(code_to_location(PhysicalKey::Code(KeyCode::NumpadEnter)), KeyLocation::Numpad);
    assert_eq!(extra_function_key_to_code(0, "\u{f718}"), PhysicalKey::Code(KeyCode::F21));

    let s = "a🎉b";
    assert_eq!(utf16_of(s, 0), 0);
    assert_eq!(utf16_of(s, 1), 1);
    assert_eq!(utf16_of(s, 5), 3);
    assert_eq!(byte_of(s, 0), 0);
    assert_eq!(byte_of(s, 1), 1);
    assert_eq!(byte_of(s, 3), 5);
}

#[test]
fn device_events_and_activation_hack_gating() {
    assert!(!device_events_allowed(DeviceEvents::Never, || panic!("must not query")));
    assert!(device_events_allowed(DeviceEvents::Always, || panic!("must not query")));
    assert!(device_events_allowed(DeviceEvents::WhenFocused, || true));
    assert!(!device_events_allowed(DeviceEvents::WhenFocused, || false));

    assert!(should_activate_window_on_launch(true, false, true, true));
    assert!(!should_activate_window_on_launch(true, true, true, true));
    assert!(!should_activate_window_on_launch(false, false, true, true));
    assert!(!should_activate_window_on_launch(true, false, false, true));
    assert!(!should_activate_window_on_launch(true, false, true, false));
}

#[test]
fn cleared_wake_deadline_wakes_immediately_for_pending_redraw() {
    use std::time::Duration;

    use rune_core::time;

    use super::app::cleared_wake_deadline;
    use crate::event_loop::ControlFlow;

    let past = time::now();
    let now = past + Duration::from_millis(5);
    let future = now + Duration::from_millis(25);

    assert_eq!(cleared_wake_deadline(ControlFlow::Wait, now, false), None);
    assert_eq!(cleared_wake_deadline(ControlFlow::Poll, now, false), Some(now));
    assert_eq!(cleared_wake_deadline(ControlFlow::WaitUntil(future), now, false), Some(future));
    assert_eq!(cleared_wake_deadline(ControlFlow::WaitUntil(past), now, false), Some(past));

    assert_eq!(cleared_wake_deadline(ControlFlow::Wait, now, true), Some(now));
    assert_eq!(cleared_wake_deadline(ControlFlow::Poll, now, true), Some(now));
    assert_eq!(cleared_wake_deadline(ControlFlow::WaitUntil(future), now, true), Some(now));
    assert_eq!(cleared_wake_deadline(ControlFlow::WaitUntil(past), now, true), Some(now));
}
#[test]
fn event_loop_singleton_guard_rejects_second_creation() {
    use std::sync::atomic::AtomicBool;
    use super::event_loop::try_claim_event_loop;
    use crate::event_loop::EventLoopError;

    let slot = AtomicBool::new(false);
    assert!(try_claim_event_loop(&slot).is_ok());
    let err = try_claim_event_loop(&slot).unwrap_err();
    assert!(matches!(err, EventLoopError::RecreationAttempt));
}

#[test]
fn ime_utf16_of_clamps_mid_char_and_oob_byte_offsets_without_panicking() {
    let text = "a🎉日本語";
    // Mid-surrogate-pair UTF-8 byte indices inside '🎉' (bytes 1..5) clamp down safely.
    assert_eq!(utf16_of(text, 2), 1);
    assert_eq!(utf16_of(text, 3), 1);
    assert_eq!(utf16_of(text, 4), 1);
    assert_eq!(utf16_of(text, 5), 3);
    // Mid-char byte indices inside '日' (bytes 5..8) clamp down safely.
    assert_eq!(utf16_of(text, 6), 3);
    assert_eq!(utf16_of(text, 7), 3);
    assert_eq!(utf16_of(text, 8), 4);
    // Out-of-bounds offset clamps to end.
    assert_eq!(utf16_of(text, 999), text.encode_utf16().count());

    // Round-trip via MacosImeDocument with intentionally invalid mid-char byte boundaries.
    let doc = crate::platform::macos::MacosImeDocument {
        text: text.to_owned(),
        selection: 2..7,
        start_offset: 10,
    };
    let start = utf16_of(&doc.text, doc.selection.start);
    let end = utf16_of(&doc.text, doc.selection.end);
    assert!(start <= end);
}

#[test]
fn direct_commit_rules_distinguish_ime_substitution_from_raw_keys() {
    use super::hooks::{
        ActiveDirectKeyDown, NX_DEVICELALTKEYMASK, NX_DEVICERALTKEYMASK, option_as_alt_matches,
        should_direct_commit,
    };
    use crate::platform::macos::OptionAsAlt;

    let comma = ActiveDirectKeyDown {
        chars: Some(",".into()),
        chars_ignoring_mods: Some(",".into()),
        ctrl: false,
        cmd: false,
        alt: false,
        option_as_alt: false,
        commit: None,
        replacement: None,
        defer_dead_key_preedit: false, deferred_preedit: None,
    };
    assert!(should_direct_commit(&comma, false, "，", false));
    assert!(!should_direct_commit(&comma, false, ",", false));
    assert!(!should_direct_commit(&comma, true, "，", false));
    assert!(!should_direct_commit(&comma, false, "
", false));

    let alt_shortcut = ActiveDirectKeyDown {
        chars: Some("å".into()),
        chars_ignoring_mods: Some("a".into()),
        ctrl: false,
        cmd: false,
        alt: true,
        option_as_alt: true,
        commit: None,
        replacement: None,
        defer_dead_key_preedit: false, deferred_preedit: None,
    };
    assert!(!should_direct_commit(&alt_shortcut, false, "å", false));

    let ctrl_kd = |chars: Option<&str>, ign: Option<&str>, alt: bool, cmd: bool, option_as_alt: bool| {
        ActiveDirectKeyDown {
            chars: chars.map(Into::into),
            chars_ignoring_mods: ign.map(Into::into),
            ctrl: true,
            cmd,
            alt,
            option_as_alt,
            commit: None,
            replacement: None,
            defer_dead_key_preedit: false, deferred_preedit: None,
        }
    };
    // Russian layout Ctrl+Option+, / . and Ctrl+, emit layout punctuation differing from base key.
    assert!(should_direct_commit(&ctrl_kd(Some(","), Some("б"), true, false, false), false, ",", false));
    assert!(should_direct_commit(&ctrl_kd(Some("."), Some("ю"), true, false, false), false, ".", false));
    assert!(should_direct_commit(&ctrl_kd(Some(","), Some("б"), false, false, false), false, ",", false));
    // Option-as-Alt, Cmd, matching base key (US), whitespace, control bytes, letters, and missing base key stay off.
    assert!(!should_direct_commit(&ctrl_kd(Some(","), Some("б"), true, false, true), false, ",", false));
    assert!(!should_direct_commit(&ctrl_kd(Some(","), Some("б"), true, true, false), false, ",", false));
    assert!(!should_direct_commit(&ctrl_kd(Some(","), Some(","), true, false, false), false, ",", false));
    assert!(!should_direct_commit(&ctrl_kd(Some(" "), Some(" "), true, false, false), false, " ", false));
    assert!(!should_direct_commit(&ctrl_kd(Some(" "), Some("б"), true, false, false), false, " ", false));
    assert!(!should_direct_commit(&ctrl_kd(Some("\u{01}"), Some("a"), false, false, false), false, "\u{01}", false));
    assert!(!should_direct_commit(&ctrl_kd(Some("\u{03}"), Some("c"), false, false, false), false, "\u{03}", false));
    assert!(!should_direct_commit(&ctrl_kd(Some("t"), Some("е"), true, false, false), false, "t", false));
    assert!(!should_direct_commit(&ctrl_kd(Some("c"), Some("c"), false, false, false), false, "ç", false));
    assert!(!should_direct_commit(&ctrl_kd(Some(","), None, true, false, false), false, ",", false));
    assert!(!should_direct_commit(&ctrl_kd(Some(","), None, false, false, false), false, ",", false));

    assert!(!option_as_alt_matches(OptionAsAlt::None, true, NX_DEVICELALTKEYMASK));
    assert!(option_as_alt_matches(OptionAsAlt::OnlyLeft, true, NX_DEVICELALTKEYMASK));
    assert!(!option_as_alt_matches(OptionAsAlt::OnlyLeft, true, NX_DEVICERALTKEYMASK));
    assert!(option_as_alt_matches(OptionAsAlt::OnlyRight, true, NX_DEVICERALTKEYMASK));
    assert!(option_as_alt_matches(OptionAsAlt::Both, true, 0));
    assert!(!option_as_alt_matches(OptionAsAlt::Both, false, NX_DEVICELALTKEYMASK));
}

#[test]
fn standard_menu_selector_table_matches_eight_edit_and_window_actions() {
    use rune_objc::sel;
    use super::hooks::is_standard_menu_selector;

    for s in [
        sel!(undo:),
        sel!(redo:),
        sel!(cut:),
        sel!(copy:),
        sel!(paste:),
        sel!(selectAll:),
        sel!(performMiniaturize:),
        sel!(performClose:),
    ] {
        assert!(is_standard_menu_selector(s));
    }
    assert!(!is_standard_menu_selector(sel!(performZoom:)));
    assert!(!is_standard_menu_selector(sel!(keyDown:)));
}

#[test]
#[allow(unsafe_code)]
fn continue_user_activity_selector_uses_typed_objc_block_encoding() {
    use std::ffi::CStr;
    use std::ptr;
    use rune_objc::sel;
    use super::app::RuneApplicationDelegate;
    use super::ffi;

    // SAFETY: `RuneApplicationDelegate::class()` is a registered Objective-C class.
    let method = unsafe {
        ffi::class_getInstanceMethod(
            ptr::from_ref(RuneApplicationDelegate::class()),
            sel!(application:continueUserActivity:restorationHandler:),
        )
    };
    assert!(!method.is_null(), "RuneApplicationDelegate must declare continueUserActivity:");
    // SAFETY: `method` is a live Objective-C `Method` on `RuneApplicationDelegate`;
    // `method_getTypeEncoding` returns a process-lifetime NUL-terminated C string.
    let raw = unsafe { ffi::method_getTypeEncoding(method) };
    assert!(!raw.is_null(), "method_getTypeEncoding must be non-null");
    // SAFETY: Verified non-null NUL-terminated static type-encoding string from the Obj-C runtime.
    let encoding = unsafe { CStr::from_ptr(raw) }.to_str().expect("valid UTF-8 ObjC type encoding");
    let expected = if cfg!(target_arch = "aarch64") { "B@:@@@?" } else { "c@:@@@?" };
    assert_eq!(
        encoding, expected,
        "restorationHandler parameter must encode as ObjC block (@?), not raw pointer (^v)",
    );
}

#[test]
fn deferred_keyboard_metadata_queue_preserves_fifo_order_without_overwriting() {
    use super::hooks::{KeyEventMetadata, KeyMetadataQueue};

    let mut q = KeyMetadataQueue::default();
    q.push_deferred(KeyEventMetadata {
        key_commands: vec!["moveLeft:".into()],
        direct_commit: Some("，".into()),
        direct_commit_replacement: Some(None),
        dead_key_preedit: None,
    });
    q.push_deferred(KeyEventMetadata {
        key_commands: vec!["moveRight:".into()],
        direct_commit: None,
        direct_commit_replacement: None,
        dead_key_preedit: None,
    });

    let prev1 = q.activate_deferred();
    assert_eq!(q.take_key_commands(), vec!["moveLeft:".to_owned()]);
    assert_eq!(q.take_direct_commit().as_deref(), Some("，"));
    q.restore(prev1);

    let prev2 = q.activate_deferred();
    assert_eq!(q.take_key_commands(), vec!["moveRight:".to_owned()]);
    assert_eq!(q.take_direct_commit(), None);
    q.restore(prev2);

    // Immediate nested dispatch restores outer active metadata cleanly.
    let outer = q.activate_immediate(KeyEventMetadata {
        key_commands: vec!["outer:".into()],
        direct_commit: None,
        direct_commit_replacement: None,
        dead_key_preedit: None,
    });
    let inner = q.activate_immediate(KeyEventMetadata {
        key_commands: vec!["inner:".into()],
        direct_commit: Some("。".into()),
        direct_commit_replacement: Some(None),
        dead_key_preedit: None,
    });
    assert_eq!(q.take_key_commands(), vec!["inner:".to_owned()]);
    assert_eq!(q.take_direct_commit().as_deref(), Some("。"));
    q.restore(inner);
    assert_eq!(q.take_key_commands(), vec!["outer:".to_owned()]);
    q.restore(outer);
}

#[test]
fn fullscreen_retry_generation_cancels_when_hidden_closing_or_superseded() {
    use super::fullscreen::should_retry_initial_fullscreen;

    assert!(should_retry_initial_fullscreen(3, 3, Some(3), true, true, false, false, false));
    // Superseded generation or cleared pending token cancels retry.
    assert!(!should_retry_initial_fullscreen(4, 3, Some(3), true, true, false, false, false));
    assert!(!should_retry_initial_fullscreen(3, 3, Some(4), true, true, false, false, false));
    assert!(!should_retry_initial_fullscreen(3, 3, None, true, true, false, false, false));
    // Hidden, closing, already fullscreen, or mid-transition cancels retry.
    assert!(!should_retry_initial_fullscreen(3, 3, Some(3), false, true, false, false, false));
    assert!(!should_retry_initial_fullscreen(3, 3, Some(3), true, false, false, false, false));
    assert!(!should_retry_initial_fullscreen(3, 3, Some(3), true, true, true, false, false));
    assert!(!should_retry_initial_fullscreen(3, 3, Some(3), true, true, false, true, false));
    assert!(!should_retry_initial_fullscreen(3, 3, Some(3), true, true, false, false, true));
}

#[test]
fn event_loop_proxy_send_sync_requires_send_payload() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<crate::event_loop::EventLoopProxy<u32>>();
    assert_send_sync::<super::event_loop::MacOsProxy<u32>>();
}

#[allow(unsafe_code)]
fn rune_view_declared_methods() -> Vec<*mut rune_objc::Method> {
    use std::ptr;
    use std::slice;
    use super::ffi;
    use super::view::RuneView;

    let mut count = 0u32;
    // SAFETY: `RuneView::class()` is a registered Objective-C class; `class_copyMethodList`
    // returns a `malloc`-allocated array of `count` `Method` pointers freed below.
    let list = unsafe { ffi::class_copyMethodList(ptr::from_ref(RuneView::class()), &raw mut count) };
    if list.is_null() {
        return Vec::new();
    }
    // SAFETY: `list` points to `count` valid `*mut Method` entries allocated by libobjc.
    let copied = unsafe { slice::from_raw_parts(list, count as usize) }.to_vec();
    // SAFETY: `list` was allocated by `class_copyMethodList` and must be freed via `free`.
    unsafe { ffi::free(list.cast()) };
    copied
}

#[test]
#[allow(unsafe_code)]
fn rune_view_declares_native_accessibility_selectors() {
    use std::ffi::CStr;
    use rune_objc::sel;
    use super::ffi;

    let methods = rune_view_declared_methods();
    let bool_enc = if cfg!(target_arch = "aarch64") { "B@:" } else { "c@:" };
    let hit_test_enc = "@@:{CGPoint=dd}";

    for (name, selector, expected_encoding) in [
        ("isAccessibilityElement", sel!(isAccessibilityElement), bool_enc),
        ("accessibilityChildren", sel!(accessibilityChildren), "@@:"),
        ("accessibilityFocusedUIElement", sel!(accessibilityFocusedUIElement), "@@:"),
        ("accessibilityHitTest:", sel!(accessibilityHitTest:), hit_test_enc),
    ] {
        let method = methods
            .iter()
            .copied()
            .find(|&m| {
                // SAFETY: `m` is a live Objective-C `Method` returned by `class_copyMethodList`.
                unsafe { ffi::method_getName(m) == selector }
            })
            .unwrap_or_else(|| {
                panic!("RuneView must directly declare Objective-C selector {name} (not inherit it)")
            });
        // SAFETY: `method` is a live Objective-C `Method` directly declared on `RuneView`;
        // `method_getTypeEncoding` returns a process-lifetime NUL-terminated C string.
        let raw = unsafe { ffi::method_getTypeEncoding(method) };
        assert!(!raw.is_null(), "method_getTypeEncoding must be non-null for {name}");
        // SAFETY: Verified non-null NUL-terminated static type-encoding string from the Obj-C runtime.
        let encoding = unsafe { CStr::from_ptr(raw) }
            .to_str()
            .expect("valid UTF-8 ObjC type encoding");
        assert_eq!(
            encoding, expected_encoding,
            "RuneView::{name} Objective-C type encoding mismatch",
        );
    }
}

#[test]
#[allow(unsafe_code)]
fn rune_view_declares_keyboard_selectors_and_gates_private_key_down() {
    use rune_objc::{Sel, sel};
    use super::ffi;

    let methods = rune_view_declared_methods();
    let declares = |selector: Sel| {
        methods.iter().copied().any(|m| {
            // SAFETY: `m` is a live Objective-C `Method` returned by `class_copyMethodList`.
            unsafe { ffi::method_getName(m) == selector }
        })
    };

    for (name, selector) in [
        ("acceptsFirstResponder", sel!(acceptsFirstResponder)),
        ("becomeFirstResponder", sel!(becomeFirstResponder)),
        ("insertText:", sel!(insertText:)),
        ("insertText:replacementRange:", sel!(insertText:replacementRange:)),
        ("keyDown:", sel!(keyDown:)),
        ("keyUp:", sel!(keyUp:)),
        ("flagsChanged:", sel!(flagsChanged:)),
    ] {
        assert!(declares(selector), "RuneView must directly declare public selector {name}");
    }

    assert_eq!(
        declares(sel!(_wantsKeyDownForEvent:)),
        cfg!(feature = "apple-private-apis"),
        "RuneView must declare _wantsKeyDownForEvent: only when apple-private-apis is enabled",
    );
}

#[test]
fn a11y_handler_token_clear_preserves_newer_registration() {
    use super::a11y::clear_slot_if_token;

    let mut slot = Some((1_u64, "first"));
    // Mismatched token must leave the installed handler untouched.
    assert_eq!(clear_slot_if_token(&mut slot, 2), None);
    assert_eq!(slot, Some((1, "first")));
    // Matching token removes the handler.
    assert_eq!(clear_slot_if_token(&mut slot, 1), Some("first"));
    assert_eq!(slot, None);
    // Replacing with a newer token prevents a stale token from detaching it.
    slot = Some((2, "second"));
    assert_eq!(clear_slot_if_token(&mut slot, 1), None);
    assert_eq!(slot, Some((2, "second")));
    assert_eq!(clear_slot_if_token(&mut slot, 2), Some("second"));
    assert_eq!(slot, None);
}

#[test]
fn a11y_native_hit_test_guard_scopes_and_resets_on_unwind() {
    use super::a11y::{enter_native_hit_test, in_native_hit_test};

    assert!(!in_native_hit_test());
    {
        let _outer = enter_native_hit_test();
        assert!(in_native_hit_test());
        {
            let _inner = enter_native_hit_test();
            assert!(in_native_hit_test());
        }
        assert!(in_native_hit_test(), "dropping a nested guard must keep the outer guard active");
    }
    assert!(!in_native_hit_test());

    let res = std::panic::catch_unwind(|| {
        let _guard = enter_native_hit_test();
        assert!(in_native_hit_test());
        panic!("boom");
    });
    assert!(res.is_err());
    assert!(!in_native_hit_test(), "guard must clear when unwinding");
}

#[test]
fn macos_ime_multiline_dictation_commits_marked_and_direct_text() {
    let samples = [
        "first\nsecond",
        "first\r\nsecond",
        "first\rsecond",
        "第一段\n第二段\r\n第三段",
        "👍\n",
        "\nleading",
    ];

    for sample in samples {
        let mut ime = MacosIme::default();

        // Direct multiline commit outside keyDown: (e.g. dictation or text replacement).
        assert_eq!(ime.insert_text(false, sample), InsertTextAction::CommitDirect);

        // Marked multiline commit outside keyDown: (AppKit dictation commit).
        assert!(ime.set_marked_text(true));
        assert_eq!(ime.state(), ImeState::Preedit);
        assert_eq!(ime.insert_text(true, sample), InsertTextAction::CommitMarked);
        assert_eq!(ime.state(), ImeState::Ground);

        // Marked multiline commit inside keyDown:.
        assert!(!ime.set_marked_text(true));
        let old = ime.begin_key_down();
        assert_eq!(ime.insert_text(true, sample), InsertTextAction::CommitMarked);
        assert_eq!(ime.state(), ImeState::Committed);
        assert!(!ime.finish_key_down(old, true));
        assert_eq!(ime.state(), ImeState::Ground);
    }

    // Empty CommitMarked parity is preserved, while empty CommitDirect remains ignored.
    let mut ime = MacosIme::default();
    assert_eq!(ime.insert_text(false, ""), InsertTextAction::None);
    assert!(ime.set_marked_text(true));
    assert_eq!(ime.insert_text(true, ""), InsertTextAction::CommitMarked);
    assert_eq!(ime.state(), ImeState::Ground);
}

#[test]
fn macos_ime_mouse_down_recovers_multiline_marked_text_without_double_commit() {
    let mut ime = MacosIme::default();

    // Marked multiline text still active after handleEvent commits and clears.
    assert!(ime.set_marked_text(true));
    assert!(ime.begin_mouse_down(true));
    assert_eq!(ime.finish_mouse_down(true, "first\nsecond"), MouseDownAction::ClearAndCommit);
    assert_eq!(ime.state(), ImeState::Ground);

    // Marked multiline text unmarked by AppKit commits once inside unmark_text without double-committing on finish_mouse_down.
    assert!(!ime.set_marked_text(true));
    assert!(ime.begin_mouse_down(true));
    assert_eq!(ime.unmark_text(true, "第一段\r\n第二段"), UnmarkTextAction::ClearAndCommit);
    assert_eq!(ime.finish_mouse_down(false, "第一段\r\n第二段"), MouseDownAction::None);
    assert_eq!(ime.state(), ImeState::Ground);

    // Marked multiline text cleared via empty setMarkedText: without insertText:/unmarkText still commits once.
    assert!(!ime.set_marked_text(true));
    assert!(ime.begin_mouse_down(true));
    assert!(!ime.set_marked_text(false));
    assert_eq!(
        ime.finish_mouse_down(false, "第一段\r\n第二段"),
        MouseDownAction::CommitUnmarked,
    );
    assert_eq!(ime.state(), ImeState::Ground);

    // Native commit during handleEvent takes precedence and never double-commits.
    assert!(!ime.set_marked_text(true));
    assert!(ime.begin_mouse_down(true));
    assert_eq!(ime.insert_text(true, "first\nsecond"), InsertTextAction::CommitMarked);
    assert_eq!(ime.finish_mouse_down(false, "first\nsecond"), MouseDownAction::None);
    assert_eq!(ime.state(), ImeState::Ground);

    // Native commit that leaves stale marked text clears without committing a second time.
    assert!(!ime.set_marked_text(true));
    assert!(ime.begin_mouse_down(true));
    assert_eq!(ime.insert_text(true, "first\r\nsecond"), InsertTextAction::CommitMarked);
    assert_eq!(ime.finish_mouse_down(true, "first\r\nsecond"), MouseDownAction::ClearOnly);
    assert_eq!(ime.state(), ImeState::Ground);
}

#[test]
fn macos_ime_rejects_bare_line_breaks_and_control_sequences_and_keeps_committed_forwarding_strict() {
    let rejected = [
        "\r",
        "\n",
        "\r\n",
        " \r\n ",
        "\t",
        "\x1b",
        "\x7f",
        "\0",
        "first\n\x1b[1m",
        "a\0b",
        "a\u{0085}b",
    ];

    for sample in rejected {
        let mut ime = MacosIme::default();
        assert_eq!(ime.insert_text(false, sample), InsertTextAction::None);

        assert!(ime.set_marked_text(true));
        assert_eq!(ime.insert_text(true, sample), InsertTextAction::None);
        assert_eq!(ime.state(), ImeState::Preedit);

        assert!(ime.begin_mouse_down(true));
        assert_eq!(ime.finish_mouse_down(true, sample), MouseDownAction::ClearOnly);
        assert_eq!(ime.state(), ImeState::Ground);

        assert!(!ime.set_marked_text(true));
        assert!(ime.begin_mouse_down(true));
        assert_eq!(ime.unmark_text(true, sample), UnmarkTextAction::ClearOnly);
        assert_eq!(ime.finish_mouse_down(false, sample), MouseDownAction::None);
        assert_eq!(ime.state(), ImeState::Ground);
    }

    // Follow-up text during KeyDownPhase::Committed keeps strict !has_control forwarding:
    // multiline or control text never forwards the keyDown:, while printable delimiters do.
    let mut ime = MacosIme::default();
    assert!(ime.set_marked_text(true));
    let old = ime.begin_key_down();
    assert_eq!(ime.insert_text(true, "日本"), InsertTextAction::CommitMarked);
    assert_eq!(ime.insert_text(false, "a\nb"), InsertTextAction::None);
    assert!(!ime.finish_key_down(old, true));
    assert_eq!(ime.state(), ImeState::Ground);

    assert!(!ime.set_marked_text(true));
    let old = ime.begin_key_down();
    assert_eq!(ime.insert_text(true, "日本"), InsertTextAction::CommitMarked);
    assert_eq!(ime.insert_text(false, " "), InsertTextAction::None);
    assert!(ime.finish_key_down(old, true));
    assert_eq!(ime.state(), ImeState::Ground);
}

#[test]
fn macos_ime_suppresses_silently_handled_key_down_and_tracks_marked_ranges() {
    use rune_objc::foundation::NSNotFound;
    use rune_objc::{NSRange, NSUInteger};

    use super::hooks::{
        ActiveDirectKeyDown, KeyEventMetadata, KeyMetadataQueue, should_direct_commit,
    };
    use super::view_ime::{compute_marked_origin, compute_marked_range, compute_selected_range};
    use crate::platform::macos::MacosImeDocument;

    // (a) handleEvent: == true with zero callbacks (e.g. PressAndHold repeat) suppresses KeyboardInput.
    let mut ime = MacosIme::default();
    let old = ime.begin_key_down();
    assert!(!ime.finish_key_down(old, true));

    // (b) handleEvent: == true with insertText: (plain key or non-accentable repeat) still forwards.
    let old = ime.begin_key_down();
    assert_eq!(ime.insert_text(false, "e"), InsertTextAction::None);
    assert!(ime.finish_key_down(old, true));

    // (c) handleEvent: == false still forwards even with zero callbacks (e.g. Cmd/Ctrl shortcut).
    let old = ime.begin_key_down();
    assert!(ime.finish_key_down(old, false));

    // (d) should_direct_commit honors explicit replacement_range even when inserted == chars.
    let e_kd = ActiveDirectKeyDown {
        chars: Some("e".into()),
        chars_ignoring_mods: Some("e".into()),
        ctrl: false,
        cmd: false,
        alt: false,
        option_as_alt: false,
        commit: None,
        replacement: None,
        defer_dead_key_preedit: false, deferred_preedit: None,
    };
    assert!(!should_direct_commit(&e_kd, false, "e", false));
    assert!(should_direct_commit(&e_kd, false, "e", true));
    let mut cmd_e = e_kd.clone();
    cmd_e.cmd = true;
    assert!(!should_direct_commit(&cmd_e, false, "e", true));

    // Direct-commit replacement stays paired with KeyEventMetadata across deferred FIFO dispatch.
    let mut q = KeyMetadataQueue::default();
    q.push_deferred(KeyEventMetadata {
        key_commands: Vec::new(),
        direct_commit: Some("é".into()),
        direct_commit_replacement: Some(Some(3..4)),
        dead_key_preedit: None,
    });
    let prev = q.activate_deferred();
    assert_eq!(q.take_direct_commit().as_deref(), Some("é"));
    assert_eq!(q.take_direct_commit_replacement(), Some(Some(3..4)));
    assert_eq!(q.take_direct_commit_replacement(), None);
    q.restore(prev);

    // (e) markedRange / selectedRange preserve non-zero UTF-16 origin ("caf" + "é") and {0, 0} fallback.
    let not_found = NSRange::new(NSNotFound as NSUInteger, 0);
    assert_eq!(compute_marked_range(None, 0), not_found);
    assert_eq!(compute_selected_range(0, None, NSRange::new(0, 0), None, true), NSRange::new(0, 0));
    assert_eq!(compute_selected_range(0, None, NSRange::new(0, 0), None, false), not_found);

    let doc = MacosImeDocument { text: "cafe".into(), selection: 4..4, start_offset: 0 };
    assert_eq!(compute_selected_range(0, None, NSRange::new(0, 0), Some(&doc), true), NSRange::new(4, 0));
    let origin = compute_marked_origin(None, NSRange::new(3, 1), Some(&doc));
    assert_eq!(origin, 3);
    assert_eq!(compute_marked_range(Some(origin), 1), NSRange::new(3, 1));
    assert_eq!(
        compute_selected_range(1, Some(origin), NSRange::new(0, 1), None, true),
        NSRange::new(3, 1),
    );
    // Subsequent setMarkedText: with NSNotFound keeps the active marked origin (3, not 4).
    assert_eq!(compute_marked_origin(Some(origin), not_found, Some(&doc)), 3);
}

#[test]
fn macos_ime_nested_key_down_restores_outer_state_and_isolates_direct_replacement() {
    use super::hooks::{KeyEventMetadata, KeyMetadataQueue};
    use super::view_ime::select_ime_replacement;

    // Nested keyDown: must not erase the outer keyDown:'s phase, callbacks, or forward flag.
    let mut ime = MacosIme::default();
    let outer = ime.begin_key_down();
    assert_eq!(ime.insert_text(false, "a"), InsertTextAction::None);
    assert!(ime.do_command_by_selector(false, false));

    let inner = ime.begin_key_down();
    assert!(!ime.finish_key_down(inner, true), "silently handled inner keyDown suppresses itself");

    // Outer callbacks and forward flag survive the nested keyDown:.
    assert!(ime.finish_key_down(outer, true));

    // Unwind path: restore_key_down puts back the outer frame's saw_insert_or_command.
    let outer2 = ime.begin_key_down();
    assert_eq!(ime.insert_text(false, "b"), InsertTextAction::None);
    let inner2 = ime.begin_key_down();
    ime.restore_key_down(inner2);
    assert!(ime.finish_key_down(outer2, true));

    // A deferred direct commit with `None` replacement must NOT steal a queued shared `ime_replacement`.
    let mut shared = Some(7..9);
    let mut q = KeyMetadataQueue::default();
    q.push_deferred(KeyEventMetadata {
        key_commands: Vec::new(),
        direct_commit: Some("，".into()),
        direct_commit_replacement: Some(None),
        dead_key_preedit: None,
    });
    q.push_deferred(KeyEventMetadata {
        key_commands: Vec::new(),
        direct_commit: Some("é".into()),
        direct_commit_replacement: Some(Some(3..4)),
        dead_key_preedit: None,
    });

    let prev1 = q.activate_deferred();
    assert_eq!(q.take_direct_commit().as_deref(), Some("，"));
    assert_eq!(select_ime_replacement(q.take_direct_commit_replacement(), || shared.take()), None);
    assert_eq!(shared, Some(7..9), "shared ime_replacement must remain untouched");
    q.restore(prev1);

    let prev2 = q.activate_deferred();
    assert_eq!(q.take_direct_commit().as_deref(), Some("é"));
    assert_eq!(select_ime_replacement(q.take_direct_commit_replacement(), || shared.take()), Some(3..4));
    assert_eq!(shared, Some(7..9));
    q.restore(prev2);

    // Without an active direct commit, non-direct Ime events still consume the shared replacement.
    assert_eq!(select_ime_replacement(q.take_direct_commit_replacement(), || shared.take()), Some(7..9));
    assert_eq!(shared, None);
}
