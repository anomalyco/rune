//! Type-erased [`IosApp`] interface held by `RuneView` so Objective-C callbacks drive any
//! `App<S>` without knowing `S`.

use std::ffi::c_void;
use std::path::PathBuf;
#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
use std::sync::Arc;

use rune_transfer::drag_out::{DragOperation, DragOperations, DragOutStart, DragOutcome};

use crate::file_dialog::DialogOutcome;
use crate::platform::embed_frame::FrameSummary;
use crate::popup_menu::Show as PopupShow;
#[cfg(feature = "accessibility")]
use crate::runtime::RuntimeCore;
use crate::runtime::selection::touch_ui::{Handle, TouchSelectionSnapshot};
use crate::runtime::{KeyboardEdit, KeyboardTarget, Waker};
use crate::time::Instant;
#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
use crate::ColorScheme;
use crate::{Haptic, KeyModifierState, Mods, SystemAccent, TouchPhase};

use crate::platform::ios::drag_drop::DropSessionKind;
use crate::platform::ios::edit_actions::EditAction;
use crate::platform::ios::keys::MappedKey;
use crate::platform::ios::picker::IosModalPick;
use crate::platform::ios::text::session::{ActiveSession, SessionSnapshot};
use crate::platform::ios::trackpad::TrackpadOutput;

/// Type-erased interface held by `RuneView` so Objective-C callbacks drive any `App<S>` without
/// knowing `S`.
pub(in crate::platform::ios) trait IosApp {
    fn connect_waker(&mut self, wake: Waker);
    #[allow(clippy::too_many_arguments)]
    unsafe fn attach_layer(
        &mut self,
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        safe_area: [f32; 4],
        keyboard_inset: f32,
        visible: bool,
        active: bool,
        wake: Waker,
    ) -> Result<(), String>;
    fn detach_layer(&mut self);
    fn resize(&mut self, viewport: (f32, f32), scale: f32);
    fn set_dark(&mut self, dark: bool);
    fn set_accent(&mut self, accent: SystemAccent);
    fn set_reduced_motion(&mut self, reduced: bool);
    fn set_increased_contrast(&mut self, increased: bool);
    fn set_reduced_transparency(&mut self, reduced: bool);
    fn set_bold_text(&mut self, enabled: bool);
    fn set_button_shapes(&mut self, enabled: bool);
    fn set_differentiate_without_color(&mut self, enabled: bool);
    fn set_invert_colors(&mut self, enabled: bool);
    fn set_text_scale(&mut self, scale: f32);
    fn set_hour_cycle(&mut self, cycle: crate::HourCycle);
    fn set_large_content_viewer_enabled(&mut self, enabled: bool);
    fn set_safe_area(&mut self, insets: [f32; 4]);
    fn set_keyboard_inset(&mut self, points: f32);
    fn animate_keyboard_inset(
        &mut self,
        target: f32,
        duration_secs: f32,
        curve: crate::KeyboardCurve,
    );
    fn take_keyboard_dismiss_request(&mut self) -> bool;
    fn has_interactive_keyboard_dismiss_at(&self, _x: f32, _y: f32) -> bool { false }
    fn set_display_features(&mut self, features: Vec<crate::DisplayFeature>);
    fn set_network_status(&mut self, status: crate::NetworkStatus) -> bool;
    fn notify_network_path_change(&mut self);
    fn sync_edr_headroom(&mut self, headroom: crate::EdrHeadroom);
    fn set_visible(&mut self, visible: bool);
    fn set_active(&mut self, active: bool);
    fn set_keep_awake_lifecycle(&mut self, signal: crate::platform::idle_inhibit::ios::LifecycleSignal);
    /// Releases caches and invokes `on_rest` (and `on_memory_warning` when `memory_warning` is
    /// true). Returns `true` when the runtime is stale and should redraw once visible.
    fn trim_memory(&mut self, all: bool, memory_warning: bool) -> bool;
    fn notify_clock_change(&mut self, kind: crate::ClockChangeKind);
    /// Scrolls the focused or primary vertical scrollable container to the top.
    fn scroll_to_top(&mut self) -> bool;
    fn has_on_screenshot(&self) -> bool;
    fn shake(&mut self) -> bool;
    fn screenshot(&mut self) -> bool;
    fn will_terminate(&mut self);
    fn touch(
        &mut self,
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time_secs: f64,
        telemetry: crate::el::PointerTelemetry,
    );
    fn pointer_hover(
        &mut self,
        x: f32,
        y: f32,
        telemetry: crate::el::PointerTelemetry,
    ) -> bool;
    fn pointer_leave(&mut self) -> bool;
    fn trackpad(&mut self, output: TrackpadOutput, mods: Mods);
    fn pointer_target_at(&self, x: f32, y: f32) -> crate::runtime::PointerTarget;
    fn current_pointer_target(&self) -> crate::runtime::PointerTarget;
    fn system_context_menu_at(&self, x: f32, y: f32) -> Option<crate::SystemContextMenuTarget>;
    fn invoke_system_context_menu_action(&mut self, path: &str, action_id: &str) -> bool;
    fn cancel_pointer(&mut self);
    fn large_content_item_at(&self, x: f32, y: f32) -> Option<crate::runtime::LargeContentItem>;
    fn activate_large_content_item(&mut self, id: rune_motion::NodeId, point: (f32, f32)) -> bool;
    fn has_drop_targets(&self) -> bool;
    fn drop_hover_enter(
        &mut self,
        kind: &DropSessionKind,
        at: (f32, f32),
        allowed: DragOperations,
    ) -> Option<DragOperation>;
    fn drop_hover_move(
        &mut self,
        at: (f32, f32),
        allowed: DragOperations,
    ) -> (bool, Option<DragOperation>);
    fn drop_hover_leave(&mut self);
    fn deliver_drop(
        &mut self,
        paths: Vec<PathBuf>,
        text: Option<String>,
        at: (f32, f32),
        allowed: DragOperations,
        operation: Option<DragOperation>,
    );
    fn begin_drag_out_at(&mut self, x: f32, y: f32) -> Option<DragOutStart>;
    fn finish_drag_out(&mut self, path: String, outcome: DragOutcome);
    fn key(&mut self, key: MappedKey, pressed: bool, repeat: bool);
    fn modifiers_changed(&mut self, mods: Mods, modifier_state: KeyModifierState);
    fn keys_lost(&mut self);
    fn can_perform_edit_action(&mut self, action: EditAction) -> bool;
    fn perform_edit_action(&mut self, action: EditAction) -> bool;
    fn perform_responder_paste(&mut self, from_open_popup: bool) -> bool;
    fn wants_system_paste_shortcut(&mut self) -> bool;
    fn touch_selection_snapshot(&self) -> Option<TouchSelectionSnapshot>;
    fn focus_gen(&self) -> u64 { 0 }
    fn touch_long_press(&self) -> f64 { crate::platform::ios::field_touch::CARET_TAP_MAX_SECS }
    fn touch_handle_grab(&mut self, handle: Handle, x: f32, y: f32) -> bool;
    fn touch_handle_drag(&mut self, x: f32, y: f32) -> bool;
    fn touch_handle_release(&mut self);
    fn take_text_menu(&mut self) -> Option<PopupShow>;
    fn has_open_text_menu(&self) -> bool;
    fn open_selection_text_menu(&mut self) -> bool;
    fn resolve_text_menu(&mut self, picked: Option<&str>);
    fn sample_text_session(&mut self, previous: Option<&ActiveSession>) -> Option<SessionSnapshot>;
    fn rebind_text_session(&self, _sessions: &crate::platform::ios::text::session::SessionManager, _id: crate::platform::ios::text::session::SessionId) {}
    fn queue_keyboard_edit(&mut self, target: KeyboardTarget, edit: KeyboardEdit);
    fn queue_keyboard_closed(&mut self, target: KeyboardTarget);
    fn frame_at(&mut self, at: Instant) -> Option<FrameSummary>;
    /// Runs a non-drawing background `poll` turn (zero Metal / layout work) and returns
    /// `(dirty, wake_after_secs)` from `poll_wake_deadline`.
    fn background_tick(&mut self) -> (bool, Option<f64>);
    /// Drains queued remote-notification callbacks without drawing or touching Metal (used when
    /// UIKit wakes the app in the background for a silent push or APNs token callback).
    fn drain_background_remote_notifications(&mut self);
    fn take_haptics(&mut self) -> Vec<Haptic>;
    fn native_view_draws(&self) -> (&[crate::NativeViewDraw], f32);
    fn take_native_view_focus_command(
        &mut self,
    ) -> Option<crate::native_view::focus::ResponderCommand>;
    fn apply_native_view_focus_events(
        &mut self,
        events: Vec<crate::native_view::focus::PlatformFocusEvent>,
    ) -> bool;
    #[cfg(feature = "accessibility")]
    fn runtime_core_mut(&mut self) -> Option<(&mut RuntimeCore, &str)>;
    #[cfg(feature = "accessibility")]
    fn send_escape(&mut self) -> bool;
    #[cfg(feature = "accessibility")]
    fn perform_magic_tap(&mut self, target: Option<rune_a11y::NodeId>) -> bool;
    fn take_file_dialog(&mut self) -> Option<IosModalPick>;
    fn answer_file_dialog(&mut self, id: u64, outcome: DialogOutcome);
    fn cancel_file_dialogs(&mut self);
    fn take_share(&mut self, waker: Waker) -> Option<crate::share::Shown>;
    fn take_look_up(&mut self) -> Option<crate::LookUpRequest>;
    fn cancel_shares(&mut self);
    fn take_auth_session(&mut self, waker: Waker) -> Option<crate::auth_session::Shown>;
    fn cancel_auth_sessions(&mut self);
    #[cfg(feature = "pay")]
    fn take_payment(&mut self) -> Option<(u64, crate::PaymentRequest)>;
    #[cfg(feature = "pay")]
    fn answer_payment(&mut self, id: u64, result: crate::PaymentResult);
    fn cancel_payments(&mut self);
    fn current_system_chrome(&self) -> crate::SystemChrome;
    fn take_system_chrome_change(&mut self) -> Option<crate::SystemChrome>;
    fn take_inspect_socket(&mut self) -> Option<String>;
    fn receive_frame_captures(&mut self) -> bool;
    fn cancel_frame_captures(&mut self, error: crate::CaptureError);
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_key(&self) -> &str;
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_input_denied(&self) -> bool;
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_has_surface(&self) -> bool;
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_presented_counter(&self) -> Arc<std::sync::atomic::AtomicU64>;
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_rt(&self) -> Option<&crate::runtime::RuntimeCore>;
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_with_driver(&mut self, f: &mut dyn FnMut(&mut crate::runtime::RuntimeCore, &mut dyn crate::runtime::AppDriver));
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_set_color_scheme(&mut self, scheme: ColorScheme);
    fn shutdown(&mut self);
}