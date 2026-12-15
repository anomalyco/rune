//! Wayland `zwp_text_input_v3` IME protocol handling.

use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::{
    self, ZwpTextInputManagerV3,
};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    self, ContentHint, ContentPurpose, ZwpTextInputV3,
};

use crate::event::{Ime, WindowEvent};
use crate::window::{ImePurpose, WindowId};

use super::super::make_window_id;
use super::super::state::WaylandState;

/// User data attached to each `ZwpTextInputV3`.
#[derive(Debug, Clone)]
pub(crate) struct TextInputData {
    pub(crate) seat: WlSeat,
}

/// Per-seat `zwp_text_input_v3` double-buffered state (kept alive across capability changes).
pub(crate) struct TextInputState {
    pub(crate) proxy: ZwpTextInputV3,
    pub(crate) focused_window: Option<WindowId>,
    pub(crate) enabled: bool,
    pending_preedit: Option<(String, Option<(usize, usize)>)>,
    pending_commit: Option<String>,
    had_preedit: bool,
}

impl TextInputState {
    pub(crate) fn new(proxy: ZwpTextInputV3) -> Self {
        Self {
            proxy,
            focused_window: None,
            enabled: false,
            pending_preedit: None,
            pending_commit: None,
            had_preedit: false,
        }
    }

    pub(crate) fn sync_for_window(
        &mut self,
        allowed: bool,
        purpose: ImePurpose,
        cursor_area: Option<(crate::dpi::LogicalPosition<i32>, crate::dpi::LogicalSize<i32>)>,
    ) {
        if allowed {
            if !self.enabled {
                self.proxy.enable();
                self.enabled = true;
            }
            let (hint, ct_purpose) = match purpose {
                ImePurpose::Normal => (ContentHint::None, ContentPurpose::Normal),
                ImePurpose::Password => {
                    (ContentHint::HiddenText | ContentHint::SensitiveData, ContentPurpose::Password)
                }
                ImePurpose::Terminal => (ContentHint::None, ContentPurpose::Terminal),
            };
            self.proxy.set_content_type(hint, ct_purpose);
            if let Some((pos, sz)) = cursor_area {
                self.proxy.set_cursor_rectangle(pos.x, pos.y, sz.width.max(1), sz.height.max(1));
            }
            self.proxy.commit();
        } else if self.enabled {
            self.proxy.disable();
            self.proxy.commit();
            self.enabled = false;
        }
    }

    /// Updates the IME cursor rectangle without calling `enable()` so active composition is never
    /// reset when the caret moves.
    pub(crate) fn update_cursor_rectangle(
        &self,
        cursor_area: Option<(crate::dpi::LogicalPosition<i32>, crate::dpi::LogicalSize<i32>)>,
    ) {
        if !self.enabled {
            return;
        }
        if let Some((pos, sz)) = cursor_area {
            self.proxy.set_cursor_rectangle(pos.x, pos.y, sz.width.max(1), sz.height.max(1));
            self.proxy.commit();
        }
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
                let Some(win) = state.windows.get(&window_id) else {
                    ti.focused_window = None;
                    return;
                };
                ti.focused_window = Some(window_id);
                let (allowed, purpose, area) = {
                    let mut st = win.lock().unwrap();
                    st.ime_config_dirty = false;
                    st.ime_cursor_dirty = false;
                    (st.ime_allowed, st.ime_purpose, st.ime_cursor_area)
                };
                ti.sync_for_window(allowed, purpose, area);
                if allowed {
                    state.events_sink.push_window_event(WindowEvent::Ime(Ime::Enabled), window_id);
                }
            }
            zwp_text_input_v3::Event::Leave { surface } => {
                let window_id = make_window_id(&surface);
                if ti.focused_window == Some(window_id) {
                    ti.focused_window = None;
                    ti.pending_preedit = None;
                    ti.pending_commit = None;
                    ti.had_preedit = false;
                    if ti.enabled {
                        ti.proxy.disable();
                        ti.proxy.commit();
                        ti.enabled = false;
                        state.events_sink.push_window_event(
                            WindowEvent::Ime(Ime::Disabled),
                            window_id,
                        );
                    }
                }
            }
            zwp_text_input_v3::Event::PreeditString { text, cursor_begin, cursor_end } => {
                let text = text.unwrap_or_default();
                let cursor = if cursor_begin >= 0 && cursor_end >= 0 {
                    let b = (cursor_begin as usize).min(text.len());
                    let e = (cursor_end as usize).min(text.len());
                    Some((b, e))
                } else {
                    None
                };
                ti.pending_preedit = Some((text, cursor));
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                ti.pending_commit = text;
            }
            zwp_text_input_v3::Event::Done { .. } => {
                let Some(window_id) = ti.focused_window else {
                    ti.pending_preedit = None;
                    ti.pending_commit = None;
                    return;
                };
                if let Some(commit) = ti.pending_commit.take() {
                    if ti.had_preedit {
                        state.events_sink.push_window_event(
                            WindowEvent::Ime(Ime::Preedit(String::new(), None)),
                            window_id,
                        );
                        ti.had_preedit = false;
                    }
                    if !commit.is_empty() {
                        state
                            .events_sink
                            .push_window_event(WindowEvent::Ime(Ime::Commit(commit)), window_id);
                    }
                }
                if let Some((preedit, cursor)) = ti.pending_preedit.take() {
                    ti.had_preedit = !preedit.is_empty();
                    state.events_sink.push_window_event(
                        WindowEvent::Ime(Ime::Preedit(preedit, cursor)),
                        window_id,
                    );
                } else if ti.had_preedit {
                    ti.had_preedit = false;
                    state.events_sink.push_window_event(
                        WindowEvent::Ime(Ime::Preedit(String::new(), None)),
                        window_id,
                    );
                }
            }
            _ => {}
        }
    }
}