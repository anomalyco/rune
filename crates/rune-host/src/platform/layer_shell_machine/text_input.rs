//! Wayland `zwp_text_input_v3` state machine for layer-shell overlays, kept cross-platform so
//! its tests run headless on every host. Matches winit's Wayland text-input path and Chromium's
//! Ozone Wayland `ZwpTextInputV3Impl` (independent pending preedit/commit buffers, batched
//! enable/content-type/cursor-rectangle commits, cursor-rect replay on `enter`, and silent idle
//! `done` events so resting overlays draw nothing).

use crate::input::host_events::ImeStep;
use crate::machine::Effects;

/// Surface-local logical cursor rectangle for `zwp_text_input_v3.set_cursor_rectangle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct CursorRect {
    #[doc(hidden)] pub x: i32,
    #[doc(hidden)] pub y: i32,
    #[doc(hidden)] pub width: i32,
    #[doc(hidden)] pub height: i32,
}

impl CursorRect {
    /// Converts logical window-point `[x, y, width, height]` into surface-local integers.
    #[doc(hidden)] pub fn from_logical(area: [f32; 4]) -> Self {
        let round = |v: f32| if v.is_finite() { v.round() as i32 } else { 0 };
        let nonneg = |v: f32| if v.is_finite() { v.round().max(0.0) as i32 } else { 0 };
        Self {
            x: round(area[0]),
            y: round(area[1]),
            width: nonneg(area[2]),
            height: nonneg(area[3]),
        }
    }
}

/// Host IME allowance requested while the surface is not yet entered by `zwp_text_input_v3`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Desired {
    #[default]
    Disabled,
    Enabled { cursor_rect: Option<CursorRect> },
}

/// Pending double-buffered preedit received between `done` events.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct Preedit {
    #[doc(hidden)] pub text: String,
    #[doc(hidden)] pub cursor: Option<(usize, usize)>,
}

/// Per-surface `zwp_text_input_v3` mode: surface focus, wire enablement, and double-buffered
/// IME composition state.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum State {
    /// Text-input focus is not on this surface. Remembers desired host state so `enter` can
    /// immediately enable and replay the content purpose and cursor rectangle if IME was already allowed.
    Outside { desired: Desired, purpose: crate::ImePurpose },
    /// Text-input focus is on this surface, and IME is currently disabled on the wire.
    EnteredDisabled { purpose: crate::ImePurpose },
    /// Text-input focus is on this surface, and IME is currently enabled on the wire.
    EnteredEnabled {
        /// Last logical cursor rectangle sent since the latest `enable`, so duplicate updates
        /// (for example after `Ime::Enabled` invalidates `ImeSync`) emit no extra `commit`.
        sent_rect: Option<CursorRect>,
        /// Last content purpose sent since the latest `enable`.
        sent_purpose: crate::ImePurpose,
        /// Double-buffered `preedit_string` received since the previous `done`.
        pending_preedit: Option<Preedit>,
        /// Double-buffered `commit_string` received since the previous `done`.
        pending_commit: Option<String>,
        /// Whether the overlay currently displays a non-empty preedit from this text input.
        composing: bool,
    },
}

impl Default for State {
    fn default() -> Self {
        Self::Outside { desired: Desired::Disabled, purpose: crate::ImePurpose::Normal }
    }
}

/// Events stepping the layer-shell `zwp_text_input_v3` state machine.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum Event {
    /// `zwp_text_input_v3.enter` for this layer surface (`ours = true`) or another surface.
    Enter { ours: bool },
    /// `zwp_text_input_v3.leave` for this layer surface (`ours = true`) or another surface.
    Leave { ours: bool },
    /// `zwp_text_input_v3.preedit_string`.
    Preedit { text: Option<String>, cursor_begin: i32, cursor_end: i32 },
    /// `zwp_text_input_v3.commit_string`.
    Commit { text: Option<String> },
    /// `zwp_text_input_v3.done`.
    Done,
    /// Host IME sync produced by `host_events::ime_sync_step`.
    Sync(ImeStep),
    /// Surface is hidden and draining its queue: disable on the wire without losing enter state.
    Drain,
    /// Display connection failed or proxies are tearing down: drop all state with no wire writes.
    Gone,
}

/// Wire requests and overlay input events requested by one transition, in order.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum Effect {
    Enable,
    Disable,
    SetContentType(crate::ImePurpose),
    SetCursorRectangle(CursorRect),
    Commit,
    Ime(crate::Ime),
    ResetCompose,
}

/// Validates `zwp_text_input_v3.preedit_string` cursor byte offsets against UTF-8 char
/// boundaries in `text`. Negative begin (including `(-1, -1)` hidden cursor) or invalid byte
/// indices yield `None`; an invalid end with a valid begin collapses to a caret at `begin`.
#[doc(hidden)] pub fn validate_preedit_cursor(text: &str, cursor_begin: i32, cursor_end: i32) -> Option<(usize, usize)> {
    if text.is_empty() {
        return None;
    }
    let begin = usize::try_from(cursor_begin).ok().filter(|&i| text.is_char_boundary(i))?;
    let end = usize::try_from(cursor_end).ok().filter(|&i| text.is_char_boundary(i)).unwrap_or(begin);
    Some((begin, end))
}

fn push_enable(effects: &mut Effects<Effect>, purpose: crate::ImePurpose, rect: Option<CursorRect>, emit_ime: bool) {
    effects.push(Effect::Enable);
    effects.push(Effect::SetContentType(purpose));
    if let Some(rect) = rect {
        effects.push(Effect::SetCursorRectangle(rect));
    }
    effects.push(Effect::Commit);
    if emit_ime {
        effects.push(Effect::Ime(crate::Ime::Enabled));
    }
}

/// Advances `state` by `event` and returns the ordered wire requests and IME events to emit.
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match event {
        Event::Enter { ours: true } => match std::mem::take(state) {
            State::Outside { desired: Desired::Disabled, purpose } | State::EnteredDisabled { purpose } => {
                *state = State::EnteredDisabled { purpose };
                Effects::none()
            }
            State::Outside { desired: Desired::Enabled { cursor_rect }, purpose } => {
                *state = State::EnteredEnabled {
                    sent_rect: cursor_rect,
                    sent_purpose: purpose,
                    pending_preedit: None,
                    pending_commit: None,
                    composing: false,
                };
                let mut effects = Effects::none();
                push_enable(&mut effects, purpose, cursor_rect, true);
                effects
            }
            State::EnteredEnabled { sent_rect, sent_purpose, .. } => {
                // Per zwp_text_input_v3, enter invalidates all previous state.
                *state = State::EnteredEnabled {
                    sent_rect,
                    sent_purpose,
                    pending_preedit: None,
                    pending_commit: None,
                    composing: false,
                };
                let mut effects = Effects::none();
                push_enable(&mut effects, sent_purpose, sent_rect, true);
                effects
            }
        },
        Event::Enter { ours: false } | Event::Leave { ours: true } => match std::mem::take(state) {
            State::Outside { desired, purpose } => {
                *state = State::Outside { desired, purpose };
                Effects::none()
            }
            State::EnteredDisabled { purpose } => {
                *state = State::Outside { desired: Desired::Disabled, purpose };
                Effects::none()
            }
            State::EnteredEnabled { sent_rect, sent_purpose, .. } => {
                *state = State::Outside { desired: Desired::Enabled { cursor_rect: sent_rect }, purpose: sent_purpose };
                let mut effects = Effects::two(Effect::Disable, Effect::Commit);
                effects.push(Effect::Ime(crate::Ime::Disabled));
                effects
            }
        },
        Event::Leave { ours: false } => Effects::none(),
        Event::Preedit { text, cursor_begin, cursor_end } => {
            if let State::EnteredEnabled { pending_preedit, .. } = state {
                let text = text.unwrap_or_default();
                let cursor = validate_preedit_cursor(&text, cursor_begin, cursor_end);
                *pending_preedit = Some(Preedit { text, cursor });
            }
            Effects::none()
        }
        Event::Commit { text } => {
            if let State::EnteredEnabled { pending_commit, .. } = state {
                *pending_commit = text.filter(|s| !s.is_empty());
            }
            Effects::none()
        }
        Event::Done => {
            let State::EnteredEnabled { pending_preedit, pending_commit, composing, .. } = state else {
                return Effects::none();
            };
            let commit = pending_commit.take();
            let preedit = pending_preedit.take().filter(|p| !p.text.is_empty());
            let was_composing = *composing;
            let had_commit = commit.is_some();
            let mut effects = Effects::none();
            if had_commit || preedit.is_some() {
                effects.push(Effect::ResetCompose);
            }
            if let Some(text) = commit {
                effects.push(Effect::Ime(crate::Ime::Commit(text)));
            }
            match preedit {
                Some(p) => {
                    *composing = true;
                    effects.push(Effect::Ime(crate::Ime::Preedit(p.text, p.cursor, Vec::new())));
                }
                None => {
                    *composing = false;
                    if was_composing && !had_commit {
                        effects.push(Effect::Ime(crate::Ime::Preedit(String::new(), None, Vec::new())));
                    }
                }
            }
            effects
        }
        Event::Sync(sync) => {
            let rect = sync.cursor_area.map(CursorRect::from_logical);
            match state {
                State::Outside { desired, purpose } => {
                    if let Some(p) = sync.set_purpose { *purpose = p; }
                    match sync.set_allowed {
                        Some(false) => *desired = Desired::Disabled,
                        Some(true) => *desired = Desired::Enabled { cursor_rect: rect },
                        None => {
                            if let Desired::Enabled { cursor_rect } = desired
                                && let Some(r) = rect
                            {
                                *cursor_rect = Some(r);
                            }
                        }
                    }
                    if sync.cancel {
                        Effects::one(Effect::ResetCompose)
                    } else {
                        Effects::none()
                    }
                }
                State::EnteredDisabled { purpose } => {
                    if let Some(p) = sync.set_purpose { *purpose = p; }
                    if sync.set_allowed == Some(true) {
                        let next_purpose = *purpose;
                        *state = State::EnteredEnabled {
                            sent_rect: rect,
                            sent_purpose: next_purpose,
                            pending_preedit: None,
                            pending_commit: None,
                            composing: false,
                        };
                        let mut effects = Effects::none();
                        if sync.cancel {
                            effects.push(Effect::ResetCompose);
                        }
                        push_enable(&mut effects, next_purpose, rect, true);
                        effects
                    } else if sync.cancel {
                        Effects::one(Effect::ResetCompose)
                    } else {
                        Effects::none()
                    }
                }
                State::EnteredEnabled { sent_rect, sent_purpose, pending_preedit, pending_commit, composing } => {
                    let next_purpose = sync.set_purpose.unwrap_or(*sent_purpose);
                    if sync.set_allowed == Some(false) {
                        *state = State::EnteredDisabled { purpose: next_purpose };
                        let mut effects = Effects::none();
                        if sync.cancel {
                            effects.push(Effect::ResetCompose);
                        }
                        effects.push(Effect::Disable);
                        effects.push(Effect::Commit);
                        effects.push(Effect::Ime(crate::Ime::Disabled));
                        effects
                    } else if sync.set_allowed == Some(true) {
                        // Commit disable first so the compositor deactivates the input method and
                        // drops its open preedit, then re-enable with content type and cursor rect
                        // in a single commit.
                        let next_rect = rect.or(*sent_rect);
                        *sent_rect = next_rect;
                        *sent_purpose = next_purpose;
                        *pending_preedit = None;
                        *pending_commit = None;
                        *composing = false;
                        let mut effects = Effects::none();
                        if sync.cancel {
                            effects.push(Effect::ResetCompose);
                        }
                        effects.push(Effect::Disable);
                        effects.push(Effect::Commit);
                        push_enable(&mut effects, next_purpose, next_rect, false);
                        effects
                    } else {
                        let mut effects = Effects::none();
                        if sync.cancel {
                            effects.push(Effect::ResetCompose);
                        }
                        let mut wire = false;
                        if next_purpose != *sent_purpose {
                            *sent_purpose = next_purpose;
                            effects.push(Effect::SetContentType(next_purpose));
                            wire = true;
                        }
                        if let Some(r) = rect && *sent_rect != Some(r) {
                            *sent_rect = Some(r);
                            effects.push(Effect::SetCursorRectangle(r));
                            wire = true;
                        }
                        if wire {
                            effects.push(Effect::Commit);
                        }
                        effects
                    }
                }
            }
        }
        Event::Drain => match state {
            State::Outside { desired, .. } => {
                *desired = Desired::Disabled;
                Effects::none()
            }
            State::EnteredDisabled { .. } => Effects::none(),
            State::EnteredEnabled { sent_purpose, .. } => {
                *state = State::EnteredDisabled { purpose: *sent_purpose };
                Effects::two(Effect::Disable, Effect::Commit)
            }
        },
        Event::Gone => {
            *state = State::default();
            Effects::none()
        }
    }
}
