//! [`DriverBridge`]: the calls a non-generic window or overlay host makes into its typed app
//! through `with_driver`, written once for both.

use std::sync::Arc;

use winit::window::Window;

use crate::frame::clock::FrameClock;
use crate::overlay::runtime_hooks::shell_presenters::{FileDialogPresenter, PopupMenuPresenter};
use crate::runtime::{AppDriver, RuntimeCore};
use crate::time::Instant;

/// Runs runtime and input calls against a host's typed app (`WindowApp`, `OverlayApp`), which
/// lends its `RuntimeCore` and `AppDriver` to one closure at a time (`bridge`).
#[doc(hidden)] pub trait DriverBridge {
    fn bridge(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));

    fn driver<R>(&mut self, f: impl FnOnce(&mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
        let mut f = Some(f);
        let mut out = None;
        self.bridge(&mut |core, app| {
            out = Some(f.take().unwrap()(core, app));
        });
        out.unwrap()
    }

    fn frame(&mut self, dt: f64) -> bool {
        self.driver(|rt, app| rt.frame(app, dt))
    }

    fn clock_advance(&mut self, clock: &mut FrameClock, at: Instant, compositing: bool) -> (bool, f64) {
        self.driver(|rt, app| clock.advance_core(rt, app, at, compositing))
    }

    #[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
    fn clock_resample_after_stall(&mut self, clock: &mut FrameClock, at: Instant) -> Option<(bool, f64)> {
        self.driver(|rt, app| clock.resample_after_stall_core(rt, app, at))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn latch_post_acquire_live(&mut self) -> bool {
        self.driver(|rt, app| rt.latch_post_acquire_live(app))
    }

    fn immediate_input_step(&mut self, immediate: bool, clock: &mut FrameClock, now: Instant, compositing: bool) -> bool {
        self.driver(|rt, app| crate::window::step_immediate_input_core(immediate, rt, app, clock, now, compositing))
    }

    fn window_focus(&mut self, focused: bool) {
        self.driver(|rt, app| rt.window_focus(app, focused));
    }

    fn window_focus_keep_app_drag(&mut self, focused: bool) {
        self.driver(|rt, app| rt.window_focus_keep_app_drag(app, focused));
    }

    fn window_focus_keep_pointer(&mut self, focused: bool) {
        self.driver(|rt, app| rt.window_focus_keep_pointer(app, focused));
    }

    fn keys_lost(&mut self) {
        self.driver(|rt, app| rt.keys_lost(app));
    }

    fn set_live_visible(&mut self, visible: bool) {
        self.driver(|rt, app| rt.set_live_visible(app, visible));
    }

    fn set_network_status(&mut self, status: crate::NetworkStatus) -> bool {
        self.driver(|rt, app| rt.set_network_status(app, status))
    }

    fn apply_network_watch_snapshot(&mut self, status: crate::NetworkStatus, watch_gen: u64) -> bool {
        self.driver(|rt, app| rt.apply_network_watch_snapshot(app, status, watch_gen))
    }

    fn apply_input_source_watch_snapshot(&mut self, source: &crate::InputSource, watch_gen: u64) -> bool {
        self.driver(|rt, app| rt.apply_input_source_watch_snapshot(app, source, watch_gen))
    }

    fn popup_answer(&mut self, popup: &mut dyn PopupMenuPresenter) -> bool {
        self.driver(|rt, app| popup.answer_core(rt, app))
    }

    fn popup_open(&mut self, popup: &mut dyn PopupMenuPresenter, window: Option<&Arc<Window>>, paints: bool) -> bool {
        self.driver(|rt, app| popup.open_core(rt, app, window, paints))
    }

    fn popup_cancel(&mut self, popup: &mut dyn PopupMenuPresenter) {
        self.driver(|rt, app| popup.cancel_core(rt, app));
    }

    fn file_dialog_cancel(&mut self, file_dialog: &mut dyn FileDialogPresenter) {
        self.driver(|rt, app| file_dialog.cancel_core(rt, app));
    }

    fn has_pointer_map(&mut self) -> bool {
        self.driver(|_, app| app.has_pointer_map())
    }

    fn has_on_ime(&mut self) -> bool {
        self.driver(|_, app| app.has_on_ime())
    }

    fn map_window_point(&mut self, x: f32, y: f32) -> Option<(f32, f32)> {
        self.driver(|rt, app| rt.map_window_point(app, x, y))
    }

    fn map_physical_point(&mut self, x: f64, y: f64) -> Option<(f32, f32)> {
        self.driver(|rt, app| rt.map_physical_point(app, x, y))
    }

    fn release_off_plane(&mut self, button: crate::PointerButton) -> bool {
        self.driver(|rt, app| rt.release_off_plane(app, button))
    }

    fn observe_pointer(&mut self, x: f32, y: f32) -> bool {
        self.driver(|rt, app| rt.observe_pointer(app, x, y))
    }

    fn pointer_move(&mut self, x: f32, y: f32) {
        self.driver(|rt, app| rt.pointer_move(app, x, y));
    }

    fn handoff_app_drag_to_drag_out(&mut self, x: f32, y: f32) -> bool {
        self.driver(|rt, app| rt.try_handoff_app_drag_to_drag_out(app, (x, y)))
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn peek_app_drag_out_item(&mut self) -> Option<rune_transfer::drag_out::DragItem> {
        self.driver(|rt, app| rt.peek_app_drag_out_item(app))
    }

    fn pointer_down(&mut self, x: f32, y: f32) {
        self.driver(|rt, app| rt.pointer_down(app, x, y));
    }

    fn pointer_up(&mut self, x: f32, y: f32) {
        self.driver(|rt, app| rt.pointer_up(app, x, y));
    }

    fn secondary_up(&mut self, x: f32, y: f32) {
        self.driver(|rt, app| rt.secondary_up(app, x, y));
    }

    fn button_down(&mut self, x: f32, y: f32, button: crate::PointerButton) {
        self.driver(|rt, app| rt.button_down(app, x, y, button));
    }

    fn button_up(&mut self, x: f32, y: f32, button: crate::PointerButton) {
        self.driver(|rt, app| rt.button_up(app, x, y, button));
    }

    fn touch(&mut self, touch: &winit::event::Touch) {
        self.driver(|rt, app| crate::window::touch_core(rt, app, touch));
    }

    fn modifiers(&mut self, mods: &mut winit::keyboard::ModifiersState, next: winit::keyboard::ModifiersState) -> bool {
        self.driver(|rt, app| crate::input::host_events::modifiers(rt, app, mods, next))
    }

    /// Delivers a key press or release; `unhandled` is the platform action (`Cmd+W`, a menu
    /// item) it runs if nothing in the view takes it, and `commands` carries any macOS AppKit
    /// `doCommandBySelector:` text-editing commands resolved during `keyDown:`.
    fn keyboard_with_commands(
        &mut self,
        event: &winit::event::KeyEvent,
        mods: winit::keyboard::ModifiersState,
        unhandled: Option<crate::runtime::Unhandled>,
        suppress_logical: bool,
        commands: crate::edit::KeyCommands,
    ) -> bool {
        self.driver(|rt, app| {
            crate::input::host_events::keyboard_with_commands(
                rt,
                app,
                event,
                mods,
                unhandled,
                suppress_logical,
                commands,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn keyboard_with_pre_mapped(
        &mut self,
        event: &winit::event::KeyEvent,
        mods: winit::keyboard::ModifiersState,
        mapped_mods: crate::Mods,
        pre_mapped_logical: Option<Option<crate::KeyEvent>>,
        unhandled: Option<crate::runtime::Unhandled>,
        suppress_logical: bool,
        commands: crate::edit::KeyCommands,
    ) -> bool {
        self.driver(|rt, app| {
            crate::input::host_events::keyboard_with_pre_mapped(
                rt,
                app,
                event,
                mods,
                mapped_mods,
                pre_mapped_logical,
                unhandled,
                suppress_logical,
                commands,
            )
        })
    }

    #[cfg(target_os = "macos")]
    fn physical_with_fallback(&mut self, event: crate::PhysicalInput, key: Option<crate::KeyEvent>) -> bool {
        self.driver(|rt, app| rt.physical_with_fallback(app, event, key))
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn physical_with_modifier(&mut self, event: crate::PhysicalInput, key: Option<crate::KeyEvent>, logical_modifier: Option<crate::Modifier>) -> bool {
        self.driver(|rt, app| rt.physical_then_with_modifier(app, event, key, None, None, logical_modifier))
    }

    #[cfg(target_os = "macos")]
    fn media_key(&mut self, decoded: crate::input::media_keys::DecodedMediaKey, mods: crate::Mods) -> bool {
        self.driver(|rt, app| crate::input::media_keys::deliver_decoded(rt, app, decoded, mods))
    }
}
