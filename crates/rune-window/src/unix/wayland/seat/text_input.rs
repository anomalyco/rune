//! Wayland `zwp_text_input_v3` IME protocol handling.

use rune_wayland::protocol::wl_seat::WlSeat;
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
use rune_wayland::wp::text_input::zv3::client::zwp_text_input_manager_v3::{
    self, ZwpTextInputManagerV3,
};
use rune_wayland::wp::text_input::zv3::client::zwp_text_input_v3::{
    self, ContentHint, ContentPurpose, ZwpTextInputV3,
};

use crate::dpi::{LogicalPosition, LogicalSize};
use crate::event::{Ime, WindowEvent};
use crate::platform::wayland::{WaylandTextInputMachine, WaylandTextInputRequests};
use crate::window::{ImePurpose, WindowId};

use super::super::make_window_id;
use super::super::state::WaylandState;

/// User data attached to each `ZwpTextInputV3`.
#[derive(Debug, Clone)]
pub(crate) struct TextInputData {
    pub(crate) seat: WlSeat,
}

#[inline]
fn area_to_rect(
    cursor_area: Option<(LogicalPosition<i32>, LogicalSize<i32>)>,
) -> Option<(i32, i32, i32, i32)> {
    cursor_area.map(|(pos, sz)| (pos.x, pos.y, sz.width, sz.height))
}

/// Maps an [`ImePurpose`] and private-input hint to `zwp_text_input_v3` `content_hint` and
/// `content_purpose`. Setting `private` adds `SensitiveData` without masking visible text or
/// changing `content_purpose` to `Password`.
#[inline]
pub(crate) fn content_type_for(purpose: ImePurpose, private: bool) -> (ContentHint, ContentPurpose) {
    let (hint, ct_purpose) = match purpose {
        ImePurpose::Normal => (ContentHint::None, ContentPurpose::Normal),
        ImePurpose::Password => {
            (ContentHint::HiddenText | ContentHint::SensitiveData, ContentPurpose::Password)
        }
        ImePurpose::Terminal => (ContentHint::None, ContentPurpose::Terminal),
    };
    let hint = if private { hint | ContentHint::SensitiveData } else { hint };
    (hint, ct_purpose)
}

/// Per-seat `zwp_text_input_v3` double-buffered state (kept alive across capability changes).
pub(crate) struct TextInputState {
    pub(crate) proxy: ZwpTextInputV3,
    machine: WaylandTextInputMachine,
    private: bool,
}

impl TextInputState {
    pub(crate) fn new(proxy: ZwpTextInputV3) -> Self {
        Self { proxy, machine: WaylandTextInputMachine::new(), private: false }
    }

    #[inline]
    pub(crate) fn focused_window(&self) -> Option<WindowId> {
        self.machine.focused_window()
    }

    fn apply_request(&self, req: WaylandTextInputRequests) {
        if req.enable {
            self.proxy.enable();
        }
        if req.disable {
            self.proxy.disable();
        }
        if let Some(purpose) = req.content_type {
            let (hint, ct_purpose) = content_type_for(purpose, self.private);
            self.proxy.set_content_type(hint, ct_purpose);
        }
        if let Some((x, y, w, h)) = req.cursor_rectangle {
            self.proxy.set_cursor_rectangle(x, y, w, h);
        }
        if req.commit {
            self.proxy.commit();
        }
    }

    fn apply_requests(&self, requests: &[WaylandTextInputRequests]) {
        for &req in requests {
            self.apply_request(req);
        }
    }

    pub(crate) fn on_enter(
        &mut self,
        window_id: WindowId,
        allowed: bool,
        purpose: ImePurpose,
        private: bool,
        cursor_area: Option<(LogicalPosition<i32>, LogicalSize<i32>)>,
    ) -> Vec<(WindowId, Ime)> {
        self.private = private;
        let step = self.machine.on_enter(window_id, allowed, purpose, area_to_rect(cursor_area));
        self.apply_requests(&step.requests);
        step.events
    }

    pub(crate) fn on_enter_unknown(&mut self) -> Vec<(WindowId, Ime)> {
        let step = self.machine.on_enter_unknown();
        self.apply_requests(&step.requests);
        step.events
    }

    pub(crate) fn on_seat_removed(&mut self) -> Vec<(WindowId, Ime)> {
        self.machine.on_seat_removed()
    }

    pub(crate) fn on_leave(&mut self, window_id: WindowId) -> Vec<(WindowId, Ime)> {
        let step = self.machine.on_leave(window_id);
        self.apply_requests(&step.requests);
        step.events
    }

    pub(crate) fn on_window_closed(&mut self, window_id: WindowId) {
        let step = self.machine.on_window_closed(window_id);
        self.apply_requests(&step.requests);
    }

    pub(crate) fn sync_for_window(
        &mut self,
        allowed: bool,
        reset_pending: bool,
        purpose: ImePurpose,
        private: bool,
        cursor_area: Option<(LogicalPosition<i32>, LogicalSize<i32>)>,
    ) -> Vec<(WindowId, Ime)> {
        self.private = private;
        let step = self.machine.sync_for_window(
            allowed,
            reset_pending,
            purpose,
            area_to_rect(cursor_area),
        );
        self.apply_requests(&step.requests);
        step.events
    }

    /// Updates the IME cursor rectangle without calling `enable()` so active composition is never
    /// reset when the caret moves.
    pub(crate) fn update_cursor_rectangle(
        &mut self,
        cursor_area: Option<(LogicalPosition<i32>, LogicalSize<i32>)>,
    ) {
        let req = self.machine.update_cursor_rectangle(area_to_rect(cursor_area));
        self.apply_request(req);
    }

    pub(crate) fn on_preedit_string(
        &mut self,
        text: Option<String>,
        cursor_begin: i32,
        cursor_end: i32,
    ) {
        self.machine.on_preedit_string(text, cursor_begin, cursor_end);
    }

    pub(crate) fn on_commit_string(&mut self, text: Option<String>) {
        self.machine.on_commit_string(text);
    }

    pub(crate) fn on_done(&mut self, serial: u32) -> Vec<(WindowId, Ime)> {
        self.machine.on_done(serial)
    }
}

impl Dispatch<ZwpTextInputManagerV3, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpTextInputManagerV3,
        _event: zwp_text_input_manager_v3::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTextInputV3, TextInputData> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        data: &TextInputData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let seat_id = data.seat.id();
        let Some(seat) = state.seats.get_mut(&seat_id) else {
            return;
        };
        let Some(ti) = seat.text_input.as_mut() else {
            return;
        };

        match event {
            zwp_text_input_v3::Event::Enter { surface } => {
                let window_id = make_window_id(&surface);
                let events = if let Some(win) = state.windows.get(&window_id) {
                    let (allowed, purpose, private, area) = {
                        let mut st = win.lock().unwrap();
                        st.ime_config_dirty = false;
                        st.ime_reset_pending = false;
                        st.ime_cursor_dirty = false;
                        (st.ime_allowed, st.ime_purpose, st.ime_private, st.ime_cursor_area)
                    };
                    ti.on_enter(window_id, allowed, purpose, private, area)
                } else {
                    ti.on_enter_unknown()
                };
                for (wid, ime) in events {
                    state.events_sink.push_window_event(WindowEvent::Ime(ime), wid);
                }
            }
            zwp_text_input_v3::Event::Leave { surface } => {
                let window_id = make_window_id(&surface);
                for (wid, ime) in ti.on_leave(window_id) {
                    state.events_sink.push_window_event(WindowEvent::Ime(ime), wid);
                }
            }
            zwp_text_input_v3::Event::PreeditString { text, cursor_begin, cursor_end } => {
                ti.on_preedit_string(text, cursor_begin, cursor_end);
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                ti.on_commit_string(text);
            }
            zwp_text_input_v3::Event::Done { serial } => {
                for (wid, ime) in ti.on_done(serial) {
                    state.events_sink.push_window_event(WindowEvent::Ime(ime), wid);
                }
            }
            _ => {}
        }
    }
}