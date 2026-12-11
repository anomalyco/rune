//! Windows touch keyboard (`IFrameworkInputPane` / `ITipInvocation`) integration for [`Host`].

use crate::window::host::Host;

impl Host {
    /// Installs the per-window `IFrameworkInputPane` observer during post-frame ready hooks.
    pub(in crate::window) fn install_windows_input_pane(&mut self) {
        use crate::marks::{span_end, span_note, span_start};
        const INPUT_PANE: (&str, &str) = (
            "startup.hook.input_pane.begin",
            "startup.hook.input_pane.end",
        );
        let Some(w) = &mut self.win else {
            return;
        };
        if !w.native.input_pane.is_initialized() {
            let begin = span_start();
            let ok = w.native.input_pane.install(&w.window);
            span_end(begin, INPUT_PANE);
            if begin.is_some() {
                span_note("startup.hook.input_pane", if ok { "installed" } else { "failed" });
            }
        } else {
            span_note("startup.hook.input_pane", "present");
        }
    }

    /// Requests a redraw on `about_to_wait` when `IFrameworkInputPaneHandler::Showing` or `Hiding`
    /// arrived asynchronously.
    pub(in crate::window) fn wake_input_pane_if_pending(&mut self) {
        if self.has_window_script() || self.poll_gpu_loss() {
            return;
        }
        if let Some(l) = self.win.as_ref()
            && let Some(pane) = l.native.input_pane.active()
            && pane.take_wake()
        {
            l.request_redraw();
        }
    }

    /// Recomputes `Cx::keyboard_inset()` from the live Win32 client rect, DPI scale, and cached
    /// `IFrameworkInputPane` screen rect. Returns whether `keyboard_inset` changed.
    pub(in crate::window) fn sync_windows_input_pane_inset(&mut self) -> bool {
        if self.has_window_script() || self.poll_gpu_loss() {
            return false;
        }
        let inset = {
            let Some(l) = self.win.as_ref() else {
                return false;
            };
            let Some(pane) = l.native.input_pane.active() else {
                return false;
            };
            pane.refresh_inset(&l.window)
        };
        self.app.rt_mut().sync_keyboard_inset(inset)
    }

    /// Reconciles focused editable text fields and finger taps with `ITipInvocation`, strictly
    /// outside `FrameStage::Redraw` and DX12 `SurfaceTexture` borrows.
    pub(in crate::window) fn sync_windows_input_pane_focus(&mut self) {
        if self.has_window_script() || self.poll_gpu_loss() {
            return;
        }
        let Some(focused) = self.win.as_ref().map(|l| l.window.has_focus()) else {
            return;
        };
        let (editable, field_tap) = {
            let rt = self.app.rt_mut();
            let editable = rt
                .focused_editable_input()
                .is_some_and(|(mode, _, _)| mode != crate::InputMode::None);
            let field_tap = rt.take_field_tap();
            (editable, field_tap)
        };
        let inset_update = {
            let Some(l) = self.win.as_mut() else {
                return;
            };
            let pane = if field_tap {
                l.native.input_pane.ensure(&l.window)
            } else {
                l.native.input_pane.active()
            };
            pane.and_then(|p| p.sync_focus(&l.window, focused, editable, field_tap))
        };
        if let Some(inset) = inset_update
            && self.app.rt_mut().sync_keyboard_inset(inset)
            && let Some(l) = self.win.as_ref()
        {
            l.request_redraw();
        }
    }

    /// Records a hardware key press so subsequent touch taps do not pop up the software keyboard
    /// while a physical keyboard is driving input.
    pub(in crate::window) fn note_windows_hardware_key(&mut self) {
        if let Some(l) = self.win.as_ref()
            && let Some(pane) = l.native.input_pane.active()
        {
            pane.note_hardware_key();
        }
    }

    /// Clears hardware-keyboard suppression after `WM_SETTINGCHANGE` enters tablet/slate posture.
    pub(in crate::window) fn note_windows_tablet_mode(&mut self) {
        if let Some(l) = self.win.as_ref()
            && let Some(pane) = l.native.input_pane.active()
        {
            pane.note_tablet_mode_entered();
        }
    }

    /// Resets `keyboard_inset` to `0.0` when the window minimizes, closes, or releases.
    pub(in crate::window) fn reset_windows_input_pane_inset(&mut self) {
        self.app.rt_mut().set_keyboard_inset(0.0);
    }
}
