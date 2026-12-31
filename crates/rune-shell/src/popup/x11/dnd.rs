//! XDND v5 file drag-and-drop for native X11 `override_redirect` popup windows.
//!
//! `X11PopupBackend` owns a private XCB connection separate from `rune-window`, so popup windows
//! advertise `XdndAware` and handle `XdndEnter` / `XdndPosition` / `XdndLeave` / `XdndDrop` /
//! `SelectionNotify` directly here. The protocol state machine compiles on all desktop targets so
//! its unit tests run without a live X server; the XCB wire driver is gated on `feature = "x11"`.

use std::path::PathBuf;

use rune_transfer::clipboard::uri_list::parse as parse_uri_list;
use rune_transfer::drag_out::{DragOperation, DragOperations};

use crate::Mods;
use crate::popup::PopupId;
use crate::window::FileStep;

/// XDND protocol version advertised via `XdndAware`.
#[doc(hidden)] pub const XDND_VERSION: u32 = 5;

/// Hard upper bound on a single `text/uri-list` payload read from `XdndSelection` (1 MiB).
#[doc(hidden)] pub const MAX_XDND_URI_LIST_BYTES: usize = 1024 * 1024;

/// Interned X11 atoms required by XDND v5.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct XdndAtoms {
    pub aware: u32,
    pub enter: u32,
    pub position: u32,
    pub status: u32,
    pub leave: u32,
    pub drop: u32,
    pub finished: u32,
    pub selection: u32,
    pub type_list: u32,
    pub action_copy: u32,
    pub action_move: u32,
    pub action_link: u32,
    pub action_ask: u32,
    pub action_private: u32,
    pub text_uri_list: u32,
}

impl XdndAtoms {
    fn decode_action(&self, version: u32, atom: u32) -> (Option<DragOperation>, bool) {
        if version < 2 || atom == 0 {
            return (Some(DragOperation::Copy), false);
        }
        if atom == self.action_copy {
            (Some(DragOperation::Copy), false)
        } else if atom == self.action_move {
            (Some(DragOperation::Move), false)
        } else if atom == self.action_link {
            (Some(DragOperation::Link), false)
        } else if atom == self.action_ask {
            (Some(DragOperation::Ask), false)
        } else if atom == self.action_private {
            (None, true)
        } else {
            (Some(DragOperation::Copy), false)
        }
    }

    fn action_atom(&self, op: DragOperation) -> u32 {
        match op {
            DragOperation::Copy => self.action_copy,
            DragOperation::Move => self.action_move,
            DragOperation::Link => self.action_link,
            DragOperation::Ask => self.action_ask,
            _ => self.action_copy,
        }
    }
}

/// Decodes the packed `(root_x << 16) | root_y` coordinate from `XdndPosition.data[2]`.
#[inline]
#[doc(hidden)] pub const fn decode_xdnd_root_pos(packed: u32) -> (i32, i32) {
    ((packed >> 16) as i16 as i32, (packed & 0xffff) as i16 as i32)
}

/// Transfer phase of the active `XdndSelection` `text/uri-list` payload.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum XdndPayload {
    Unrequested,
    Fetching,
    /// Source returned `None` during hover; retry once when `XdndDrop` arrives.
    Deferred,
    Ready(Vec<PathBuf>),
    Rejected,
}

/// Data carried by an active XDND session over one popup window.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct XdndActive {
    pub id: PopupId,
    pub target: u32,
    pub source: u32,
    pub version: u32,
    pub has_uri_list: bool,
    pub payload: XdndPayload,
    pub hover_emitted: bool,
    pub last_at: (f32, f32),
    pub source_action: Option<DragOperation>,
    pub source_private: bool,
    pub feedback: Option<(DragOperations, Option<DragOperation>)>,
}

/// Explicit XDND v5 session state machine for one `X11PopupConnection`.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum XdndState {
    #[default]
    Idle,
    Hovering(XdndActive),
    AwaitingDrop(XdndActive),
}

/// Inputs fed into [`step_xdnd`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum XdndEvent {
    Enter {
        id: PopupId,
        target: u32,
        source: u32,
        version: u32,
        has_uri_list: bool,
    },
    Position {
        target: u32,
        source: u32,
        at: (f32, f32),
        time: u32,
        action_atom: u32,
    },
    Leave {
        target: u32,
        source: u32,
    },
    Drop {
        target: u32,
        source: u32,
        time: u32,
    },
    Selection {
        requestor: u32,
        bytes: Option<Vec<u8>>,
    },
    Feedback {
        id: PopupId,
        accepted: DragOperations,
        preferred: Option<DragOperation>,
    },
    TargetRemoved {
        target: u32,
    },
}

/// Effects returned by [`step_xdnd`].
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum XdndEffect {
    ConvertSelection {
        requestor: u32,
        time: u32,
    },
    SendStatus {
        target: u32,
        source: u32,
        accepted: bool,
        action_atom: u32,
    },
    SendFinished {
        target: u32,
        source: u32,
        accepted: bool,
        action_atom: u32,
    },
    Emit {
        id: PopupId,
        step: FileStep,
    },
}

fn allowed_ops(source_action: Option<DragOperation>) -> DragOperations {
    let mut ops = DragOperations::COPY;
    match source_action {
        Some(DragOperation::Move) => ops = ops.union(DragOperations::MOVE),
        Some(DragOperation::Link) => ops = ops.union(DragOperations::LINK),
        Some(DragOperation::Ask) => ops = ops.union(DragOperations::ASK),
        Some(_) | None => {}
    }
    ops
}

fn resolve_action(atoms: &XdndAtoms, active: &XdndActive) -> (bool, Option<DragOperation>, u32) {
    if !active.has_uri_list || matches!(active.payload, XdndPayload::Rejected) {
        return (false, None, 0);
    }
    match active.feedback {
        Some((accepted, _)) if accepted.is_empty() => (false, None, 0),
        Some((accepted, preferred)) => {
            let chosen = preferred
                .filter(|&op| accepted.contains(op))
                .or_else(|| active.source_action.filter(|&op| accepted.contains(op)))
                .or_else(|| {
                    [
                        DragOperation::Copy,
                        DragOperation::Move,
                        DragOperation::Link,
                        DragOperation::Ask,
                    ]
                    .into_iter()
                    .find(|&op| accepted.contains(op))
                })
                .unwrap_or(DragOperation::Copy);
            (true, Some(chosen), atoms.action_atom(chosen))
        }
        None if active.source_private && atoms.action_private != 0 => {
            (true, Some(DragOperation::Copy), atoms.action_private)
        }
        None => {
            let chosen = active.source_action.unwrap_or(DragOperation::Copy);
            (true, Some(chosen), atoms.action_atom(chosen))
        }
    }
}

fn cancel_previous(prev: XdndState, emit_leave: bool, out: &mut Vec<XdndEffect>) {
    match prev {
        XdndState::Idle => {}
        XdndState::Hovering(active) => {
            if emit_leave && active.hover_emitted {
                out.push(XdndEffect::Emit {
                    id: active.id,
                    step: FileStep::Leave,
                });
            }
        }
        XdndState::AwaitingDrop(active) => {
            if emit_leave && active.hover_emitted {
                out.push(XdndEffect::Emit {
                    id: active.id,
                    step: FileStep::Leave,
                });
            }
            out.push(XdndEffect::SendFinished {
                target: active.target,
                source: active.source,
                accepted: false,
                action_atom: 0,
            });
        }
    }
}

/// Advances the XDND v5 session state machine by one event, returning wire and host effects.
#[doc(hidden)] pub fn step_xdnd(
    state: &mut XdndState,
    atoms: &XdndAtoms,
    event: XdndEvent,
) -> Vec<XdndEffect> {
    let mut out = Vec::new();
    match event {
        XdndEvent::Enter {
            id,
            target,
            source,
            version,
            has_uri_list,
        } => {
            if source == 0 || version == 0 || version > XDND_VERSION {
                return out;
            }
            let prev = std::mem::replace(
                state,
                XdndState::Hovering(XdndActive {
                    id,
                    target,
                    source,
                    version,
                    has_uri_list,
                    payload: XdndPayload::Unrequested,
                    hover_emitted: false,
                    last_at: (0.0, 0.0),
                    source_action: Some(DragOperation::Copy),
                    source_private: false,
                    feedback: None,
                }),
            );
            cancel_previous(prev, true, &mut out);
        }

        XdndEvent::Position {
            target,
            source,
            at,
            time,
            action_atom,
        } => {
            let XdndState::Hovering(active) = state else {
                if source != 0 {
                    out.push(XdndEffect::SendStatus {
                        target,
                        source,
                        accepted: false,
                        action_atom: 0,
                    });
                }
                return out;
            };
            if active.target != target || active.source != source {
                if source != 0 {
                    out.push(XdndEffect::SendStatus {
                        target,
                        source,
                        accepted: false,
                        action_atom: 0,
                    });
                }
                return out;
            }
            active.last_at = at;
            let (op, is_private) = atoms.decode_action(active.version, action_atom);
            active.source_action = op;
            active.source_private = is_private;
            if !active.has_uri_list || matches!(active.payload, XdndPayload::Rejected) {
                out.push(XdndEffect::SendStatus {
                    target,
                    source,
                    accepted: false,
                    action_atom: 0,
                });
                return out;
            }
            if matches!(active.payload, XdndPayload::Unrequested) {
                active.payload = XdndPayload::Fetching;
                out.push(XdndEffect::ConvertSelection {
                    requestor: target,
                    time,
                });
            }
            let (accepted, chosen, reply_atom) = resolve_action(atoms, active);
            if active.hover_emitted {
                out.push(XdndEffect::Emit {
                    id: active.id,
                    step: FileStep::MoveWith {
                        at,
                        mods: Mods::default(),
                        allowed: allowed_ops(active.source_action),
                        operation: chosen,
                    },
                });
            }
            out.push(XdndEffect::SendStatus {
                target,
                source,
                accepted,
                action_atom: reply_atom,
            });
        }

        XdndEvent::Selection { requestor, bytes } => match state {
            XdndState::Hovering(active)
                if active.target == requestor
                    && matches!(active.payload, XdndPayload::Fetching) =>
            {
                let Some(raw) = bytes else {
                    active.payload = XdndPayload::Deferred;
                    return out;
                };
                let paths = parse_uri_list(&raw);
                if paths.is_empty() {
                    active.payload = XdndPayload::Rejected;
                    return out;
                }
                active.payload = XdndPayload::Ready(paths.clone());
                if !active.hover_emitted {
                    active.hover_emitted = true;
                    let (_, chosen, _) = resolve_action(atoms, active);
                    out.push(XdndEffect::Emit {
                        id: active.id,
                        step: FileStep::EnterWith {
                            paths,
                            at: active.last_at,
                            mods: Mods::default(),
                            allowed: allowed_ops(active.source_action),
                            operation: chosen,
                        },
                    });
                }
            }
            XdndState::AwaitingDrop(active) if active.target == requestor => {
                let XdndState::AwaitingDrop(active) = std::mem::take(state) else {
                    return out;
                };
                let paths = bytes.as_deref().map(parse_uri_list).unwrap_or_default();
                let (accepted, chosen, reply_atom) = resolve_action(atoms, &active);
                if accepted && !paths.is_empty() {
                    out.push(XdndEffect::Emit {
                        id: active.id,
                        step: FileStep::DropWith {
                            paths,
                            at: active.last_at,
                            mods: Mods::default(),
                            allowed: allowed_ops(active.source_action),
                            operation: chosen,
                        },
                    });
                    out.push(XdndEffect::SendFinished {
                        target: active.target,
                        source: active.source,
                        accepted: true,
                        action_atom: reply_atom,
                    });
                } else {
                    if active.hover_emitted {
                        out.push(XdndEffect::Emit {
                            id: active.id,
                            step: FileStep::Leave,
                        });
                    }
                    out.push(XdndEffect::SendFinished {
                        target: active.target,
                        source: active.source,
                        accepted: false,
                        action_atom: 0,
                    });
                }
            }
            _ => {}
        },

        XdndEvent::Drop {
            target,
            source,
            time,
        } => {
            let matches_active = matches!(
                state,
                XdndState::Hovering(a) if a.target == target && a.source == source
            );
            if !matches_active {
                if source != 0 {
                    out.push(XdndEffect::SendFinished {
                        target,
                        source,
                        accepted: false,
                        action_atom: 0,
                    });
                }
                return out;
            }
            let XdndState::Hovering(mut active) = std::mem::take(state) else {
                return out;
            };
            let (accepted, chosen, reply_atom) = resolve_action(atoms, &active);
            if !accepted {
                if active.hover_emitted {
                    out.push(XdndEffect::Emit {
                        id: active.id,
                        step: FileStep::Leave,
                    });
                }
                out.push(XdndEffect::SendFinished {
                    target,
                    source,
                    accepted: false,
                    action_atom: 0,
                });
                return out;
            }
            match std::mem::replace(&mut active.payload, XdndPayload::Unrequested) {
                XdndPayload::Ready(paths) => {
                    out.push(XdndEffect::Emit {
                        id: active.id,
                        step: FileStep::DropWith {
                            paths,
                            at: active.last_at,
                            mods: Mods::default(),
                            allowed: allowed_ops(active.source_action),
                            operation: chosen,
                        },
                    });
                    out.push(XdndEffect::SendFinished {
                        target,
                        source,
                        accepted: true,
                        action_atom: reply_atom,
                    });
                }
                XdndPayload::Fetching => {
                    active.payload = XdndPayload::Fetching;
                    *state = XdndState::AwaitingDrop(active);
                }
                XdndPayload::Unrequested | XdndPayload::Deferred => {
                    active.payload = XdndPayload::Fetching;
                    *state = XdndState::AwaitingDrop(active);
                    out.push(XdndEffect::ConvertSelection {
                        requestor: target,
                        time,
                    });
                }
                XdndPayload::Rejected => {
                    out.push(XdndEffect::SendFinished {
                        target,
                        source,
                        accepted: false,
                        action_atom: 0,
                    });
                }
            }
        }

        XdndEvent::Leave { target, source } => {
            let matches_active = matches!(
                state,
                XdndState::Hovering(a) | XdndState::AwaitingDrop(a)
                    if a.target == target && a.source == source
            );
            if matches_active {
                let prev = std::mem::take(state);
                cancel_previous(prev, true, &mut out);
            }
        }

        XdndEvent::Feedback {
            id,
            accepted,
            preferred,
        } => {
            if let XdndState::Hovering(active) = state
                && active.id == id
            {
                active.feedback = Some((accepted, preferred));
            }
        }

        XdndEvent::TargetRemoved { target } => {
            let matches_active = matches!(
                state,
                XdndState::Hovering(a) | XdndState::AwaitingDrop(a) if a.target == target
            );
            if matches_active {
                let prev = std::mem::take(state);
                cancel_previous(prev, false, &mut out);
            }
        }
    }
    out
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android")),
    feature = "x11"
))]
mod wire;
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android")),
    feature = "x11"
))]
pub(super) use wire::X11PopupDnd;
