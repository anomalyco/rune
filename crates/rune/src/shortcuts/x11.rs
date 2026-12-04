//! Checked XGrabKey requests on a private connection, with lock-modifier variants. A held
//! chord fires `Pressed` once and `Released` once after its real KeyRelease settles
//! (`x11_repeat`). Modifier double-press subscribes lazily to XInput2 `XI_RawKeyPress` /
//! `XI_RawKeyRelease` on every root window.

use super::{
    Backend, DoublePress, Shortcut, ShortcutError, ShortcutId, ShortcutModifier, ShortcutPhase,
    Sink,
    double_tap::{DoubleTapBank, x11_modifier_keycodes},
    parse::*,
    x11_repeat,
};
use std::{
    collections::HashMap,
    io::{Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    sync::{Arc, Mutex},
    thread::JoinHandle,
};
use rune_core::sync::lock_unpoisoned;
use winit::platform::scancode::PhysicalKeyExtScancode;
use x11rb::{
    connection::Connection,
    errors::ReplyError,
    protocol::{
        ErrorKind, Event,
        xinput::{ConnectionExt as _, Device, EventMask, KeyEventFlags, XIEventMask},
        xproto::*,
    },
    rust_connection::RustConnection,
};

/// Flush timeout (ms) while waiting to confirm an X11 KeyRelease is not part of a synthetic
/// autorepeat `(KeyRelease, KeyPress)` pair.
const REPEAT_FLUSH_MS: libc::c_int = 5;

#[derive(Clone, Copy)]
struct Grab { root: u32, code: u8, mods: u16 }
type Registrations = Arc<Mutex<HashMap<ShortcutId, Vec<Grab>>>>;

struct DoubleTapShared {
    bank: DoubleTapBank,
    mod_keys: HashMap<u8, ShortcutModifier>,
}

pub(super) struct Native {
    connection: Arc<RustConnection>,
    registrations: Registrations,
    double_taps: Arc<Mutex<DoubleTapShared>>,
    xi2_active: bool,
    stop: UnixStream,
    listener: Option<JoinHandle<()>>,
}

fn error(e: impl std::fmt::Display) -> ShortcutError { ShortcutError::Backend(e.to_string()) }
fn reply_error(e: ReplyError) -> ShortcutError {
    match e {
        ReplyError::X11Error(e) if e.error_kind == ErrorKind::Access => ShortcutError::Conflict,
        e => error(e),
    }
}

fn emit_repeat_effects(
    effects: impl IntoIterator<Item = x11_repeat::Effect>,
    active_grabs: &mut HashMap<u8, ShortcutId>,
    keys: &Registrations,
    press_ctx: Option<(u32, u16)>,
    sink: &Sink,
) {
    for effect in effects {
        match effect {
            x11_repeat::Effect::Press(code) => {
                if let Some((root, state)) = press_ctx {
                    let id = lock_unpoisoned(keys).iter().find(|(_, grabs)| {
                        grabs.iter().any(|g| g.root == root && g.code == code && g.mods == state)
                    }).map(|(id, _)| *id);
                    if let Some(id) = id {
                        active_grabs.insert(code, id);
                        sink(id, ShortcutPhase::Pressed, None);
                    }
                }
            }
            x11_repeat::Effect::Release(code) => {
                if let Some(id) = active_grabs.remove(&code) {
                    sink(id, ShortcutPhase::Released, None);
                }
            }
        }
    }
}

impl Native {
    #[allow(unsafe_code)]
    pub(super) fn new(sink: Sink) -> Result<Self, ShortcutError> {
        let (connection, _) = x11rb::connect(None).map_err(|_| ShortcutError::Unsupported)?;
        let connection = Arc::new(connection);
        let registrations: Registrations = Arc::default();
        let double_taps = Arc::new(Mutex::new(DoubleTapShared {
            bank: DoubleTapBank::default(),
            mod_keys: HashMap::new(),
        }));
        let (stop, mut wake) = UnixStream::pair().map_err(error)?;
        let conn = connection.clone();
        let keys = registrations.clone();
        let dt_shared = double_taps.clone();
        let listener = std::thread::Builder::new().name("rune-shortcuts-x11".into()).spawn(move || {
            let mut fds = [
                libc::pollfd { fd: conn.stream().as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            ];
            let mut repeats = x11_repeat::Held::default();
            let mut active_grabs: HashMap<u8, ShortcutId> = HashMap::new();
            let mut raw_repeats = x11_repeat::Held::default();
            let mut last_raw_release_time: u32 = 0;
            loop {
                loop {
                    match conn.poll_for_event() {
                        Ok(Some(Event::KeyRelease(event))) => {
                            let effects = x11_repeat::step(&mut repeats, x11_repeat::Event::Release { code: event.detail, time: event.time });
                            emit_repeat_effects(effects, &mut active_grabs, &keys, None, &sink);
                        }
                        Ok(Some(Event::KeyPress(event))) => {
                            let effects = x11_repeat::step(&mut repeats, x11_repeat::Event::Press { code: event.detail, time: event.time });
                            emit_repeat_effects(effects, &mut active_grabs, &keys, Some((event.root, u16::from(event.state) & 0xff)), &sink);
                        }
                        Ok(Some(Event::XinputRawKeyPress(event))) => {
                            if event.flags.contains(KeyEventFlags::KEY_REPEAT) { continue; }
                            let Ok(code) = u8::try_from(event.detail) else { continue };
                            let effects = x11_repeat::step(&mut raw_repeats, x11_repeat::Event::Press { code, time: event.time });
                            dispatch_raw_effects(effects, event.time, &dt_shared, &sink);
                        }
                        Ok(Some(Event::XinputRawKeyRelease(event))) => {
                            let Ok(code) = u8::try_from(event.detail) else { continue };
                            last_raw_release_time = event.time;
                            let effects = x11_repeat::step(&mut raw_repeats, x11_repeat::Event::Release { code, time: event.time });
                            dispatch_raw_effects(effects, event.time, &dt_shared, &sink);
                        }
                        Ok(Some(_)) => {}
                        Ok(None) => break,
                        Err(_) => return,
                    }
                }
                let timeout = if repeats.awaiting_repeat() || raw_repeats.awaiting_repeat() { REPEAT_FLUSH_MS } else { -1 };
                // SAFETY: Both descriptors stay open for this thread's lifetime; poll only writes revents.
                let polled = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
                if polled < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted { continue; }
                    return;
                }
                if polled == 0 {
                    if repeats.awaiting_repeat() {
                        let effects = x11_repeat::step(&mut repeats, x11_repeat::Event::Flush);
                        emit_repeat_effects(effects, &mut active_grabs, &keys, None, &sink);
                    }
                    if raw_repeats.awaiting_repeat() {
                        let effects = x11_repeat::step(&mut raw_repeats, x11_repeat::Event::Flush);
                        dispatch_raw_effects(effects, last_raw_release_time, &dt_shared, &sink);
                    }
                    continue;
                }
                if fds[1].revents != 0 {
                    let mut byte = [0];
                    if wake.read_exact(&mut byte).is_err() || byte[0] == 0 { return; }
                }
                if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 { return; }
            }
        }).map_err(error)?;
        Ok(Self { connection, registrations, double_taps, xi2_active: false, stop, listener: Some(listener) })
    }

    fn release(&self, grabs: &[Grab]) -> Result<(), ShortcutError> {
        let mut result = Ok(());
        for g in grabs {
            if let Err(error) = self.connection.ungrab_key(g.code, g.root, ModMask::from(g.mods))
                .map_err(error).and_then(|cookie| cookie.check().map_err(reply_error)) {
                result = Err(error);
            }
        }
        result
    }

    fn load_modifier_map(&self) -> Result<HashMap<u8, ShortcutModifier>, ShortcutError> {
        let setup = self.connection.setup();
        let count = super::x11_keyboard_mapping_count(setup.min_keycode, setup.max_keycode);
        if count == 0 { return Ok(HashMap::new()); }
        let mapping = self.connection.get_keyboard_mapping(setup.min_keycode, count)
            .map_err(error)?.reply().map_err(reply_error)?;
        Ok(x11_modifier_keycodes(setup.min_keycode, mapping.keysyms_per_keycode, &mapping.keysyms).into_iter().collect())
    }

    fn set_xi2_raw_keys(&mut self, enabled: bool) -> Result<(), ShortcutError> {
        if self.xi2_active == enabled { return Ok(()); }
        if enabled {
            self.connection.xinput_xi_query_version(2, 0)
                .map_err(|_| ShortcutError::Unsupported)?
                .reply()
                .map_err(|_| ShortcutError::Unsupported)?;
        }
        let mask = if enabled { vec![XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_KEY_RELEASE] } else { Vec::new() };
        for screen in &self.connection.setup().roots {
            self.connection.xinput_xi_select_events(
                screen.root,
                &[EventMask { deviceid: Device::ALL_MASTER.into(), mask: mask.clone() }],
            ).map_err(|_| ShortcutError::Unsupported)?
                .check()
                .map_err(|_| ShortcutError::Unsupported)?;
        }
        self.connection.flush().map_err(error)?;
        self.xi2_active = enabled;
        Ok(())
    }
}

fn dispatch_raw_effects(
    effects: impl IntoIterator<Item = x11_repeat::Effect>,
    raw_time: u32,
    dt_shared: &Arc<Mutex<DoubleTapShared>>,
    sink: &Sink,
) {
    let mut emitted = Vec::new();
    {
        let mut guard = lock_unpoisoned(dt_shared);
        if guard.bank.is_empty() { return; }
        let at_ms = guard.bank.widen_ms(raw_time);
        for effect in effects {
            match effect {
                x11_repeat::Effect::Press(code) => {
                    if let Some(&modifier) = guard.mod_keys.get(&code) {
                        guard.bank.on_modifier_key(modifier, true, at_ms, &mut |id, phase| emitted.push((id, phase)));
                    } else {
                        guard.bank.on_other_key_down(&mut |id, phase| emitted.push((id, phase)));
                    }
                }
                x11_repeat::Effect::Release(code) => {
                    if let Some(&modifier) = guard.mod_keys.get(&code) {
                        guard.bank.on_modifier_key(modifier, false, at_ms, &mut |id, phase| emitted.push((id, phase)));
                    }
                }
            }
        }
    }
    for (id, phase) in emitted {
        sink(id, phase, None);
    }
}

fn x11_keycode(shortcut: &Shortcut, min_keycode: u8, max_keycode: u8) -> Result<u8, ShortcutError> {
    shortcut.physical_key().to_scancode().and_then(|c| u8::try_from(c + 8).ok())
        .filter(|c| (min_keycode..=max_keycode).contains(c))
        .ok_or_else(|| ShortcutError::InvalidAccelerator(shortcut.to_string()))
}

impl Backend for Native {
    fn register(&mut self, id: ShortcutId, shortcut: &Shortcut) -> Result<(), ShortcutError> {
        let conn = &self.connection;
        let setup = conn.setup();
        let count = super::x11_keyboard_mapping_count(setup.min_keycode, setup.max_keycode);
        let numcodes = if count > 0 {
            let mapping = conn.get_keyboard_mapping(setup.min_keycode, count)
                .map_err(error)?.reply().map_err(reply_error)?;
            super::x11_numlock_keycodes(setup.min_keycode, mapping.keysyms_per_keycode, &mapping.keysyms)
        } else {
            Vec::new()
        };
        let code = x11_keycode(shortcut, setup.min_keycode, setup.max_keycode)?;
        let modifiers = conn.get_modifier_mapping().map_err(error)?.reply().map_err(reply_error)?;
        let numlock = super::x11_numlock_mask(&numcodes, modifiers.keycodes_per_modifier(), &modifiers.keycodes);
        let mut base = 0;
        for (bit, x) in [(CTRL, 4), (ALT, 8), (SHIFT, 1), (SUPER, 64)] { if shortcut.mods & bit != 0 { base |= x; } }
        let mut variants = vec![base, base | 2, base | numlock, base | numlock | 2];
        variants.sort_unstable(); variants.dedup();
        let mut grabbed = Vec::new();
        for screen in &setup.roots {
            for &mods in &variants {
                let result = conn.grab_key(false, screen.root, ModMask::from(mods), code, GrabMode::ASYNC, GrabMode::ASYNC)
                    .map_err(error).and_then(|cookie| cookie.check().map_err(reply_error));
                if let Err(e) = result {
                    if let Err(rollback) = self.release(&grabbed) { eprintln!("rune: shortcut rollback: {rollback}"); }
                    return Err(e);
                }
                grabbed.push(Grab { root: screen.root, code, mods });
            }
        }
        lock_unpoisoned(&self.registrations).insert(id, grabbed);
        if let Err(e) = self.stop.write_all(&[1]) {
            let grabbed = lock_unpoisoned(&self.registrations).remove(&id).unwrap();
            if let Err(rollback) = self.release(&grabbed) { eprintln!("rune: shortcut rollback: {rollback}"); }
            return Err(error(e));
        }
        Ok(())
    }

    fn register_double_press(&mut self, id: ShortcutId, trigger: DoublePress, _wants_release: bool) -> Result<(), ShortcutError> {
        let mod_keys = self.load_modifier_map()?;
        {
            let mut guard = lock_unpoisoned(&self.double_taps);
            guard.mod_keys = mod_keys;
            guard.bank.register(id, trigger)?;
        }
        if let Err(err) = self.set_xi2_raw_keys(true) {
            lock_unpoisoned(&self.double_taps).bank.unregister(id).ok();
            return Err(err);
        }
        if let Err(e) = self.stop.write_all(&[1]) {
            lock_unpoisoned(&self.double_taps).bank.unregister(id).ok();
            if lock_unpoisoned(&self.double_taps).bank.is_empty() {
                self.set_xi2_raw_keys(false).ok();
            }
            return Err(error(e));
        }
        Ok(())
    }

    fn unregister(&mut self, id: ShortcutId) -> Result<(), ShortcutError> {
        let is_double = lock_unpoisoned(&self.double_taps).bank.contains(id);
        if is_double {
            let empty = {
                let mut guard = lock_unpoisoned(&self.double_taps);
                guard.bank.unregister(id)?;
                guard.bank.is_empty()
            };
            if empty {
                self.set_xi2_raw_keys(false).ok();
            }
            return Ok(());
        }
        let grabs = lock_unpoisoned(&self.registrations).get(&id).cloned().ok_or(ShortcutError::UnknownId)?;
        self.release(&grabs)?;
        lock_unpoisoned(&self.registrations).remove(&id);
        Ok(())
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        self.stop.write_all(&[0]).ok();
        if let Some(listener) = self.listener.take() { listener.join().ok(); }
        // Closing this dedicated connection releases every passive grab and XI2 selection.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bad_access_is_a_conflict() {
        let native = x11rb::x11_utils::X11Error { error_kind: ErrorKind::Access, error_code: 10,
            sequence: 1, bad_value: 0, minor_opcode: 0, major_opcode: 33, extension_name: None, request_name: None };
        assert_eq!(reply_error(ReplyError::X11Error(native)), ShortcutError::Conflict);
    }

    #[test]
    fn printscreen_resolves_to_evdev_x11_keycode() {
        for accel in ["printscreen", "print", "prtsc", "ctrl+printscreen", "alt+printscreen"] {
            let shortcut: Shortcut = accel.parse().unwrap();
            // Linux evdev KEY_SYSRQ (99) + X11 offset (8) = 107.
            assert_eq!(x11_keycode(&shortcut, 8, 255), Ok(107), "{accel}");
            assert!(matches!(x11_keycode(&shortcut, 8, 100), Err(ShortcutError::InvalidAccelerator(_))), "{accel}");
        }
    }
}
