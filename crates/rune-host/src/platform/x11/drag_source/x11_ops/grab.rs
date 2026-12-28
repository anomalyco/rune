//! Acquires the source window, input grabs, and offers for an XDND session.

use std::sync::Arc;

use rune_x11::{
    self as x11, XcbConn,
    xproto::{
        AtomEnum, CreateWindowAux, EventMask, GrabMode, GrabStatus, KeyButMask, PropMode,
        WindowClass,
    },
};

use super::super::icon::PreparedX11Icon;
use super::super::icon::window::DragIconWindow;
use super::super::protocol::{TARGET_XDS, XdndAction, XdndAtoms};
use super::super::setup::{
    GrabSessionOps, PointerGrabOutcome, SourceWindowSpec, acquire_drag_session,
};
use super::{
    SessionSetup, XdsState, acquire_timestamp, find_escape_keycode, intern_xdnd_atoms,
    mods_from_mask, ungrab_winit_pointer,
};
use crate::Mods;

struct X11GrabOps<'a> {
    conn: &'a XcbConn,
    window: &'a winit::window::Window,
    root: u32,
    atoms: &'a XdndAtoms,
    offered_ops: rune_transfer::drag_out::DragOperations,
    offers: &'a [(u32, Arc<[u8]>)],
}

impl GrabSessionOps for X11GrabOps<'_> {
    fn create_source_window(&mut self, spec: SourceWindowSpec) -> Option<u32> {
        let source_window = self.conn.generate_id().ok()?;
        let mut aux = CreateWindowAux::new()
            .event_mask(EventMask::PROPERTY_CHANGE | EventMask::KEY_PRESS | EventMask::KEY_RELEASE);
        if spec.override_redirect {
            aux = aux.override_redirect(1);
        }
        let class = if spec.input_only {
            WindowClass::INPUT_ONLY
        } else {
            WindowClass::INPUT_OUTPUT
        };
        self.conn
            .create_window(
                0,
                source_window,
                self.root,
                spec.x,
                spec.y,
                spec.width,
                spec.height,
                0,
                class,
                0,
                &aux,
            )
            .ok()?
            .check()
            .ok()?;
        Some(source_window)
    }

    fn write_xdnd_properties(&mut self, source_window: u32) {
        let type_atoms: Vec<u32> = self.offers.iter().map(|(a, _)| *a).collect();
        self.conn
            .change_property32(
                PropMode::REPLACE,
                source_window,
                self.atoms.type_list,
                AtomEnum::ATOM,
                &type_atoms,
            )
            .ok();
        let (action_atoms, action_desc) = XdndAction::action_list(self.offered_ops, self.atoms);
        if !action_atoms.is_empty() {
            self.conn
                .change_property32(
                    PropMode::REPLACE,
                    source_window,
                    self.atoms.action_list,
                    AtomEnum::ATOM,
                    &action_atoms,
                )
                .ok();
            self.conn
                .change_property8(
                    PropMode::REPLACE,
                    source_window,
                    self.atoms.action_description,
                    AtomEnum::STRING,
                    &action_desc,
                )
                .ok();
        }
    }

    fn acquire_timestamp(&mut self, source_window: u32) -> u32 {
        acquire_timestamp(self.conn, source_window, self.atoms.timestamp)
    }

    fn claim_selection(&mut self, source_window: u32, timestamp: u32) -> bool {
        if self.conn.set_selection_owner(source_window, self.atoms.selection, timestamp).is_err() {
            return false;
        }
        self.conn
            .get_selection_owner(self.atoms.selection)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.owner == source_window)
    }

    fn map_source_window(&mut self, source_window: u32) -> bool {
        self.conn
            .map_window(source_window)
            .ok()
            .and_then(|c| c.check().ok())
            .is_some()
    }

    fn ungrab_origin_pointer(&mut self) {
        ungrab_winit_pointer(self.window);
    }

    fn grab_pointer(&mut self, grab_window: u32) -> PointerGrabOutcome {
        let status = self
            .conn
            .grab_pointer(
                false,
                grab_window,
                EventMask::POINTER_MOTION | EventMask::BUTTON_RELEASE | EventMask::BUTTON_PRESS,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                x11::NONE,
                x11::NONE,
                x11::CURRENT_TIME,
            )
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.status);
        match status {
            Some(GrabStatus::SUCCESS) => PointerGrabOutcome::Success,
            Some(GrabStatus::NOT_VIEWABLE) => PointerGrabOutcome::NotViewable,
            Some(GrabStatus::ALREADY_GRABBED) => PointerGrabOutcome::AlreadyGrabbed,
            _ => PointerGrabOutcome::Other,
        }
    }

    fn grab_keyboard(&mut self, grab_window: u32) {
        self.conn
            .grab_keyboard(
                false,
                grab_window,
                x11::CURRENT_TIME,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .ok();
    }

    fn query_root_pointer(&mut self) -> Option<(i16, i16, Mods, bool)> {
        let ptr = self.conn.query_pointer(self.root).ok()?.reply().ok()?;
        Some((
            ptr.root_x,
            ptr.root_y,
            mods_from_mask(ptr.mask),
            ptr.mask.contains(KeyButMask::BUTTON1),
        ))
    }

    fn ungrab_input(&mut self) {
        self.conn.ungrab_pointer(x11::CURRENT_TIME).ok();
        self.conn.ungrab_keyboard(x11::CURRENT_TIME).ok();
    }

    fn destroy_source_window(&mut self, source_window: u32) {
        self.conn.unmap_window(source_window).ok();
        self.conn.destroy_window(source_window).ok();
        self.conn.flush().ok();
    }
}

#[doc(hidden)] pub fn setup_session(
    window: &winit::window::Window,
    _origin_window: u32,
    screen_hint: Option<usize>,
    offered_ops: rune_transfer::drag_out::DragOperations,
    offers_raw: &[crate::platform::wayland::drag_source::mime::OfferedMime],
    single_promise: Option<rune_transfer::drag_out::PromisedFile>,
    icon: Option<&PreparedX11Icon>,
) -> Option<SessionSetup> {
    let (conn, default_screen) = x11::connect(None).ok()?;
    let screen_index = screen_hint
        .filter(|&s| s < conn.setup().roots.len())
        .unwrap_or(default_screen);
    let root = conn.setup().roots.get(screen_index)?.root;

    let atoms = intern_xdnd_atoms(&conn)?;
    let text_plain_cookie = conn.intern_atom(false, b"text/plain").ok()?;

    // Intern all offered MIME/target atoms in one pipelined batch.
    let offer_cookies: Vec<_> = offers_raw
        .iter()
        .map(|o| conn.intern_atom(false, o.mime.as_bytes()))
        .collect::<Result<_, _>>()
        .ok()?;
    let text_plain_atom = text_plain_cookie.reply().ok()?.atom;
    let mut offers = Vec::with_capacity(offers_raw.len());
    let mut lazy_offers = Vec::new();
    let mut stream_offers = Vec::new();
    let mut xds_atom = None;
    for (cookie, offer) in offer_cookies.into_iter().zip(offers_raw.iter()) {
        let atom = cookie.reply().ok()?.atom;
        if atom != 0 && !offers.iter().any(|(a, _)| *a == atom) {
            offers.push((atom, offer.bytes.clone()));
            if let Some(stream) = &offer.stream {
                stream_offers.push((atom, stream.clone()));
            } else if let Some(lazy) = &offer.lazy {
                lazy_offers.push((atom, lazy.clone()));
            }
            if offer.mime == TARGET_XDS {
                xds_atom = Some(atom);
            }
        }
    }
    if offers.is_empty() {
        return None;
    }

    let mut ops = X11GrabOps {
        conn: &conn,
        window,
        root,
        atoms: &atoms,
        offered_ops,
        offers: &offers,
    };
    let acquired = acquire_drag_session(&mut ops)?;

    let xds = if let (Some(atom), Some(promise)) = (xds_atom, single_promise)
        && text_plain_atom != 0
    {
        // Per XDS v0, initialize the source window's `XdndDirectSave0` property with the sanitized
        // leaf filename so XDS-capable file managers can rewrite it with the full destination URI.
        conn.change_property8(
            PropMode::REPLACE,
            acquired.source_window,
            atom,
            text_plain_atom,
            promise.name().as_bytes(),
        )
        .ok();
        Some(XdsState { xds_atom: atom, text_plain_atom, promise })
    } else {
        None
    };

    let escape_keycode = find_escape_keycode(&conn);
    let (root_x, root_y, _) = acquired.initial_pointer;
    let icon_window = icon.and_then(|img| {
        DragIconWindow::create(&conn, screen_index, img, root_x, root_y)
    });
    let max_direct_bytes = (conn.maximum_request_bytes() / 4).clamp(4096, 262_144);
    conn.flush().ok();

    Some(SessionSetup {
        conn,
        root,
        source_window: acquired.source_window,
        atoms,
        offers,
        lazy_offers,
        stream_offers,
        xds,
        timestamp: acquired.timestamp,
        max_direct_bytes,
        escape_keycode,
        icon_window,
        initial_pointer: acquired.initial_pointer,
    })
}
