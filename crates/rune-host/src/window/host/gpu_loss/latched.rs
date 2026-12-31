use std::sync::Arc;

use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::ModifiersState;

use super::Host;
use crate::app::{Activation, WindowRequest};
use crate::window::host::events::window_key_fallback;
use crate::window::keys::map_key_event;
use crate::window::state::MinimizeEvent;
use crate::window::{DriverBridge, chrome};

/// The wake hook a window registers on its terminal latch: publishes the first failure reason
/// into `SharedCore::window_error` before waking the event loop, so `AppHandle::window_error()` is
/// already populated when `AppSpec::poll` runs.
#[doc(hidden)] pub fn publish_and_wake(
    shared: Arc<crate::app::SharedCore>,
    waker: crate::runtime::Waker,
) -> impl Fn(&str) + Send + Sync + 'static {
    let shared = Arc::downgrade(&shared);
    move |reason| {
        if let Some(shared) = shared.upgrade() {
            shared.set_window_error(Some(reason.to_owned()));
        }
        waker();
    }
}

impl Host {
    /// Drains updates, runs one `AppSpec::poll` (`poll_hidden`, no view rebuild/layout/draw) when
    /// woken, and applies non-GPU shell requests (`Tx::set_title`, `close_window`, `quit`,
    /// `set_color_scheme`, clipboard) while latched—never requesting a redraw or creating a GPU.
    #[doc(hidden)] pub fn drain_terminal(&mut self, event_loop: &ActiveEventLoop, wake: bool) {
        let _ = self.clipboard.receive_core(self.app.rt_mut());
        let _ = self.frame_capture.receive_core(self.app.rt_mut());
        let _ = self.app.popup_answer(&mut self.popup)
            | self.file_dialog.answer_core(self.app.rt_mut())
            | self.app.rt_mut().take_open_with_results()
            | self.app.rt_mut().take_open_url_results()
            | self.app.rt_mut().take_trash_answers();
        let (requests, _, _) = self.app.drain_window(&self.shortcuts, &mut self.menus);
        if self.app.rt().has_pending_frame_captures() {
            self.app.frame_capture_cancel(crate::CaptureError::DeviceLost);
        }
        if self.app.rt().has_pending_after_presented() || !self.after_presented.is_empty() {
            self.cancel_window_after_presented();
        }
        self.apply_gpu_resource_requests();
        let _ = self.app.rt_mut().take_hold_frame();
        self.reset_frame_hold();
        self.clipboard.flush_core(self.app.rt_mut());
        if let Some(after) = requests.quit {
            self.quit_from(event_loop, after);
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(visible) = requests.dock {
            crate::platform::macos::set_dock_icon(visible);
        }
        if let Some(scheme) = requests.color_scheme {
            self.set_app_color_scheme(scheme);
        }
        if wake && !event_loop.exiting() {
            // Run `AppSpec::poll` even while `self.shown_win().is_some()` so the app can read
            // `AppHandle::window_error()`, update the window title, or quit with zero drawing.
            let _ = self.app.poll_hidden();
            self.clipboard.flush_core(self.app.rt_mut());
        }
        if let Some(position) = requests.position { self.set_position(event_loop, position); }
        if let Some(position) = requests.logical_position { self.set_logical_position(event_loop, position); }
        if let Some(place) = requests.place { self.place(event_loop, place); }
        if let Some(request) = requests.window {
            match request {
                WindowRequest::Close | WindowRequest::Hide => self.window_request(event_loop, request),
                // Refused permanently once latched.
                WindowRequest::Show | WindowRequest::Open(_) => {}
            }
        }
        if requests.activation == Some(Activation::Focus) { self.focus(event_loop); }
        if requests.activation == Some(Activation::Minimize) {
            self.app.rt_mut().minimize_step(MinimizeEvent::Asked);
        }
        self.shell(event_loop);
        self.idle = true;
    }

    /// Handles `WindowEvent::KeyboardInput` while latched: never delivers keys to app view
    /// handlers, while preserving platform close/window-menu shortcuts (`Cmd+W` / `performClose:`
    /// via `native_menu::take_unhandled`, `Alt+F4` close on Windows, and `Alt+Space` window menu).
    #[doc(hidden)] pub fn handle_latched_keyboard(&mut self, event_loop: &ActiveEventLoop, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        let Some(l) = self.win.as_ref() else { return };
        let logical = map_key_event(event, self.mods);
        let unhandled = crate::overlay::runtime_hooks::shell_presenters::native_menu_take_unhandled(logical.as_ref())
            .or_else(|| window_key_fallback(logical.as_ref(), &l.window))
            .filter(|u| u.fires_on(event.repeat));
        match unhandled {
            Some(crate::runtime::Unhandled::Close) => self.close_requested(event_loop),
            Some(crate::runtime::Unhandled::Minimize) => self.minimize(),
            Some(crate::runtime::Unhandled::Menu(run)) => run(),
            Some(crate::runtime::Unhandled::WindowMenu) => {
                if let Some(w) = self.shown_win() {
                    chrome::window_menu(&w.window, crate::runtime::WindowMenu::Keyboard, None);
                }
            }
            None => {}
        }
    }
}

/// Classification of a `WindowEvent` while a `GpuLossPolicy::Terminal` window is latched and open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LatchedEvent {
    Close,
    ModifiersChanged(ModifiersState),
    Keyboard,
    Drop,
}

#[doc(hidden)] pub fn classify_latched_window_event(event: &WindowEvent) -> LatchedEvent {
    match event {
        WindowEvent::CloseRequested => LatchedEvent::Close,
        WindowEvent::ModifiersChanged(m) => LatchedEvent::ModifiersChanged(m.state()),
        WindowEvent::KeyboardInput { is_synthetic: false, .. } => LatchedEvent::Keyboard,
        _ => LatchedEvent::Drop,
    }
}

/// Pure policy decision for a `WakeEvent` while a `GpuLossPolicy::Terminal` window is latched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LatchedWakeAction {
    DrainApp,
    CloseOrHide,
    NonGpuShell,
    Drop,
}

#[doc(hidden)] pub fn classify_latched_wake_event(event: &crate::window::WakeEvent) -> LatchedWakeAction {
    use crate::window::WakeEvent;
    match event {
        WakeEvent::App(_) => LatchedWakeAction::DrainApp,
        WakeEvent::Window(_, WindowRequest::Close | WindowRequest::Hide) => LatchedWakeAction::CloseOrHide,
        WakeEvent::Focus(_)
        | WakeEvent::Flash(_, _)
        | WakeEvent::Position(_, _)
        | WakeEvent::LogicalPosition(_, _)
        | WakeEvent::OuterFrame(_, _, _)
        | WakeEvent::Zoom(_)
        | WakeEvent::Place(_, _)
        | WakeEvent::FullScreen(_, _)
        | WakeEvent::Level(_, _)
        | WakeEvent::ExcludeFromCapture(_, _)
        | WakeEvent::ClickThrough(_, _)
        | WakeEvent::CollectionBehavior(_, _)
        | WakeEvent::ColorScheme(_, _)
        | WakeEvent::ResizeAnchor(_, _)
        | WakeEvent::SizeLimits(_, _)
        | WakeEvent::AspectRatio(_, _)
        | WakeEvent::KeepAwake(_, _)
        | WakeEvent::InhibitShortcuts(_, _)
        | WakeEvent::SystemChrome(_, _)
        | WakeEvent::Opacity(_, _) => LatchedWakeAction::NonGpuShell,
        _ => LatchedWakeAction::Drop,
    }
}
