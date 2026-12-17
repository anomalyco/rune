//! Lazy per-seat XKB keymap, modifier decoding, XKB dead-key compose, post-transition dual-modifier
//! tracking, and fallback physical-key translation for Wayland `xdg_popup` surfaces.
//!
//! Reuses Rune's canonical `layer_shell::xkb`, `layer_shell_machine::{compose_cache, keyboard,
//! keymap_cache}`, `input::{xkb_mods, key_table::mods_from_keys}`, `shortcuts::us_char`,
//! `window::consumed_from`, and winit's `PhysicalKeyExtScancode` in pure safe Rust.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;

use winit::platform::scancode::PhysicalKeyExtScancode;

use crate::input::key_table::mods_from_keys;
use crate::input::xkb_mods::{ResolvedModMasks, resolve_keymap_masks};
use crate::platform::layer_shell::{modifier_keysym, named_keysym, xkb};
use crate::platform::layer_shell_machine::compose_cache::{
    Compiled, ComposePool, Lookup, MAX_LOCALES, compile_for_locale,
};
use crate::platform::layer_shell_machine::keyboard::{
    ComposeAction, ComposeOutcome, ModState, compose_action, compose_locale, decode_keymap,
    key_event_from, key_event_with_compose, physical_text, xkb_keycode,
};
use crate::platform::layer_shell_machine::keymap_cache::KeymapCache;
use crate::{Key, KeyEvent, KeyModifierState, Modifier, Mods, PhysicalKeyCode};

// Per-side modifier bits so releasing one side (e.g. `ShiftLeft` while `ShiftRight` is still held)
// keeps the modifier active until the peer releases or authoritative `wl_keyboard.modifiers` clears
// it.
#[doc(hidden)] pub const HELD_SHIFT_L: u16 = 1 << 0;
#[doc(hidden)] pub const HELD_SHIFT_R: u16 = 1 << 1;
#[doc(hidden)] pub const HELD_CTRL_L: u16 = 1 << 2;
#[doc(hidden)] pub const HELD_CTRL_R: u16 = 1 << 3;
#[doc(hidden)] pub const HELD_ALT_L: u16 = 1 << 4;
#[doc(hidden)] pub const HELD_ALT_R: u16 = 1 << 5;
#[doc(hidden)] pub const HELD_SUPER_L: u16 = 1 << 6;
#[doc(hidden)] pub const HELD_SUPER_R: u16 = 1 << 7;
#[doc(hidden)] pub const HELD_HYPER_L: u16 = 1 << 8;
#[doc(hidden)] pub const HELD_HYPER_R: u16 = 1 << 9;
#[doc(hidden)] pub const HELD_META_L: u16 = 1 << 10;
#[doc(hidden)] pub const HELD_META_R: u16 = 1 << 11;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ModKey {
    Shift(u16, u16),
    Ctrl(u16, u16),
    Alt(u16, u16),
    Super(u16, u16),
    AltGraph,
    Hyper(u16, u16),
    Meta(u16, u16),
}

#[doc(hidden)] pub fn mod_key_from_xkb(
    sym: u32,
    base_sym: Option<u32>,
    logical_modifier: Option<Modifier>,
) -> Option<ModKey> {
    match logical_modifier {
        // Predict press/release only for momentary `ISO_Level3_Shift` (0xfe03); latch/lock
        // (`0xfe04`/`0xfe05`) remain governed by authoritative `wl_keyboard.modifiers`.
        Some(Modifier::AltGraph) if sym == 0xfe03 => return Some(ModKey::AltGraph),
        Some(Modifier::HyperLeft) => return Some(ModKey::Hyper(HELD_HYPER_L, HELD_HYPER_R)),
        Some(Modifier::HyperRight) => return Some(ModKey::Hyper(HELD_HYPER_R, HELD_HYPER_L)),
        Some(Modifier::MetaLeft) => return Some(ModKey::Meta(HELD_META_L, HELD_META_R)),
        Some(Modifier::MetaRight) => return Some(ModKey::Meta(HELD_META_R, HELD_META_L)),
        _ => {}
    }
    // `Shift+Alt_L` / `Shift+Alt_R` produce `Meta_L` / `Meta_R` while level 0 stays `Alt_L`/`Alt_R`.
    let lookup = match (sym, base_sym) {
        (0xffe7 | 0xffe8, Some(base @ (0xffe9 | 0xffea))) => base,
        _ => sym,
    };
    Some(match lookup {
        0xffe1 => ModKey::Shift(HELD_SHIFT_L, HELD_SHIFT_R),
        0xffe2 => ModKey::Shift(HELD_SHIFT_R, HELD_SHIFT_L),
        0xffe3 => ModKey::Ctrl(HELD_CTRL_L, HELD_CTRL_R),
        0xffe4 => ModKey::Ctrl(HELD_CTRL_R, HELD_CTRL_L),
        0xffe9 => ModKey::Alt(HELD_ALT_L, HELD_ALT_R),
        0xffea => ModKey::Alt(HELD_ALT_R, HELD_ALT_L),
        0xffeb => ModKey::Super(HELD_SUPER_L, HELD_SUPER_R),
        0xffec => ModKey::Super(HELD_SUPER_R, HELD_SUPER_L),
        _ => return None,
    })
}

#[doc(hidden)] pub fn mod_key_from_physical(physical: Option<PhysicalKeyCode>) -> Option<ModKey> {
    Some(match physical? {
        PhysicalKeyCode::ShiftLeft => ModKey::Shift(HELD_SHIFT_L, HELD_SHIFT_R),
        PhysicalKeyCode::ShiftRight => ModKey::Shift(HELD_SHIFT_R, HELD_SHIFT_L),
        PhysicalKeyCode::ControlLeft => ModKey::Ctrl(HELD_CTRL_L, HELD_CTRL_R),
        PhysicalKeyCode::ControlRight => ModKey::Ctrl(HELD_CTRL_R, HELD_CTRL_L),
        PhysicalKeyCode::AltLeft => ModKey::Alt(HELD_ALT_L, HELD_ALT_R),
        PhysicalKeyCode::AltRight => ModKey::Alt(HELD_ALT_R, HELD_ALT_L),
        PhysicalKeyCode::SuperLeft => ModKey::Super(HELD_SUPER_L, HELD_SUPER_R),
        PhysicalKeyCode::SuperRight => ModKey::Super(HELD_SUPER_R, HELD_SUPER_L),
        _ => return None,
    })
}
#[doc(hidden)] pub fn reconcile_held_mod_sides(held: &mut u16, mods: Mods, ext: KeyModifierState) {
    if !mods.shift {
        *held &= !(HELD_SHIFT_L | HELD_SHIFT_R);
    }
    if !mods.ctrl {
        *held &= !(HELD_CTRL_L | HELD_CTRL_R);
    }
    if !mods.alt {
        *held &= !(HELD_ALT_L | HELD_ALT_R);
    }
    if !mods.logo {
        *held &= !(HELD_SUPER_L | HELD_SUPER_R);
    }
    if !ext.hyper() {
        *held &= !(HELD_HYPER_L | HELD_HYPER_R);
    }
    if !ext.xkb_meta() {
        *held &= !(HELD_META_L | HELD_META_R);
    }
}

#[doc(hidden)] pub fn step_side(held: &mut u16, side: u16, peer: u16, pressed: bool) -> bool {
    if pressed {
        *held |= side;
        true
    } else {
        *held &= !side;
        (*held & peer) != 0
    }
}

#[doc(hidden)] pub fn xkb_mod_mask(keymap: &xkb::Keymap, masks: ResolvedModMasks, key: ModKey) -> u32 {
    let bit = |name| 1u32.checked_shl(keymap.mod_get_index(name)).unwrap_or(0);
    match key {
        ModKey::Shift(..) => bit("Shift"),
        ModKey::Ctrl(..) => bit("Control"),
        ModKey::Alt(..) => masks.alt,
        ModKey::Super(..) => masks.super_mod,
        ModKey::AltGraph => masks.alt_graph,
        ModKey::Hyper(..) => masks.hyper,
        ModKey::Meta(..) => masks.meta,
    }
}

#[doc(hidden)] pub fn apply_mod_transition(
    (mods, ext): (Mods, KeyModifierState),
    key: ModKey,
    pressed: bool,
    held: &mut u16,
) -> (Mods, KeyModifierState) {
    let mut shift = mods.shift;
    let mut ctrl = mods.ctrl;
    let mut alt = mods.alt;
    let mut logo = mods.logo;
    let mut next_ext = ext;
    match key {
        ModKey::Shift(s, p) => shift = step_side(held, s, p, pressed),
        ModKey::Ctrl(s, p) => ctrl = step_side(held, s, p, pressed),
        ModKey::Alt(s, p) => alt = step_side(held, s, p, pressed),
        ModKey::Super(s, p) => logo = step_side(held, s, p, pressed),
        ModKey::AltGraph => next_ext = ext.with_alt_graph(pressed),
        ModKey::Hyper(s, p) => next_ext = ext.with_hyper(step_side(held, s, p, pressed)),
        ModKey::Meta(s, p) => next_ext = ext.with_xkb_meta(step_side(held, s, p, pressed)),
    }
    (mods_from_keys(shift, ctrl, alt, logo), next_ext)
}

#[derive(Clone)]
#[doc(hidden)] pub struct CompiledPopupKeymap {
    #[doc(hidden)] pub keymap: xkb::Keymap,
    #[doc(hidden)] pub mod_masks: ResolvedModMasks,
}

thread_local! {
    /// One-entry thread-local keymap cache reusing the compiled `xkb_keymap` across popup open /
    /// close cycles (libxkbcommon refcounts are not atomic, so the cache stays UI-thread-local).
    #[doc(hidden)] pub static POPUP_KEYMAP_CACHE: RefCell<KeymapCache<CompiledPopupKeymap>> =
        const { RefCell::new(KeymapCache::new()) };
    /// Bounded thread-local XKB compose-table pool matching `platform::layer_shell::compose`.
    #[doc(hidden)] pub static POPUP_COMPOSE_POOL: RefCell<ComposePool<xkb::compose::Table, xkb::compose::OwnedSendTable>> =
        RefCell::new(ComposePool::new(MAX_LOCALES));
}

#[doc(hidden)] pub fn compile_cached_keymap(text: String) -> Option<CompiledPopupKeymap> {
    POPUP_KEYMAP_CACHE.with(|cell| {
        cell.borrow_mut().get_or_compile(text, |map| {
            let context = xkb::Context::new()?;
            let keymap = xkb::Keymap::new_from_str(&context, &map)?;
            let mod_masks = resolve_keymap_masks(&keymap);
            Some(CompiledPopupKeymap { keymap, mod_masks })
        })
    })
}

#[doc(hidden)] pub fn current_compose_locale() -> String {
    compose_locale(rune_core::env::var)
}

#[doc(hidden)] pub fn compile_compose_table(locale: &str) -> Option<xkb::compose::Table> {
    let context = xkb::Context::new()?;
    xkb::compose::Table::new_from_locale(&context, OsStr::new(locale))
}

#[doc(hidden)] pub fn compose_worker(locale: &str, try_c: bool) -> Compiled<xkb::compose::OwnedSendTable> {
    compile_for_locale(locale, try_c, |loc| {
        xkb::compose::OwnedSendTable::new_from_locale(OsStr::new(loc))
    })
}

#[doc(hidden)] pub fn compose_state_from(table: Option<xkb::compose::Table>) -> Option<xkb::compose::State> {
    table.and_then(|t| xkb::compose::State::new(&t))
}

#[derive(Default)]
#[doc(hidden)] pub enum PopupComposeSlot {
    #[default]
    None,
    Pending(String),
    Ready(xkb::compose::State),
    Unavailable,
}

impl PopupComposeSlot {
    #[doc(hidden)] pub fn on_keymap(&mut self, has_xkb: bool) {
        if !has_xkb {
            *self = Self::None;
            return;
        }
        match self {
            Self::Ready(compose) => compose.reset(),
            Self::Unavailable => {}
            Self::None | Self::Pending(_) => {
                let locale = match self {
                    Self::Pending(loc) => std::mem::take(loc),
                    _ => current_compose_locale(),
                };
                let lookup = POPUP_COMPOSE_POOL.with(|cell| {
                    cell.borrow_mut().try_get(
                        &locale,
                        xkb::compose::OwnedSendTable::into_table,
                        compose_worker,
                        compile_compose_table,
                    )
                });
                *self = match lookup {
                    Lookup::Ready(table) => match compose_state_from(table) {
                        Some(state) => Self::Ready(state),
                        None => Self::Unavailable,
                    },
                    Lookup::Pending => Self::Pending(locale),
                };
            }
        }
    }

    #[doc(hidden)] pub fn for_key(&mut self, action: ComposeAction) -> Option<&mut xkb::compose::State> {
        if action == ComposeAction::Feed
            && let Self::Pending(locale) = self
        {
            let locale = std::mem::take(locale);
            let table = POPUP_COMPOSE_POOL.with(|cell| {
                cell.borrow_mut().wait(
                    &locale,
                    xkb::compose::OwnedSendTable::into_table,
                    compile_compose_table,
                )
            });
            *self = match compose_state_from(table) {
                Some(state) => Self::Ready(state),
                None => Self::Unavailable,
            };
        }
        match self {
            Self::Ready(compose) => Some(compose),
            Self::None | Self::Pending(_) | Self::Unavailable => None,
        }
    }

    #[doc(hidden)] pub fn reset(&mut self) {
        if let Self::Ready(compose) = self {
            compose.reset();
        }
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        *self = Self::None;
    }
}

#[doc(hidden)] pub fn feed_compose(compose: &mut xkb::compose::State, sym: xkb::Keysym) -> ComposeOutcome {
    use xkb::compose::{FeedResult, Status};
    match compose.feed(sym) {
        FeedResult::Ignored => ComposeOutcome::Nothing,
        FeedResult::Accepted => match compose.status() {
            Status::Nothing => ComposeOutcome::Nothing,
            Status::Composing => ComposeOutcome::Composing,
            Status::Composed => {
                let text = compose.utf8();
                compose.reset();
                ComposeOutcome::Composed(text)
            }
            Status::Cancelled => {
                compose.reset();
                ComposeOutcome::Cancelled
            }
        },
    }
}

#[doc(hidden)] pub fn physical_from_raw(raw_key: u32) -> Option<PhysicalKeyCode> {
    match PhysicalKeyCode::from_scancode(raw_key) {
        winit::keyboard::PhysicalKey::Code(code) => Some(code),
        _ => None,
    }
}

/// Reads a `wl_keyboard.keymap` fd from offset `0` via `read_exact_at` without moving the shared
/// open file description offset used by compositors such as Hyprland and niri.
#[doc(hidden)] pub fn read_keymap_fd(fd: OwnedFd, size: u32) -> Option<String> {
    let file = std::fs::File::from(fd);
    decode_keymap(size, |buf, offset| file.read_exact_at(buf, offset))
}

/// Decoded Wayland `wl_keyboard.key` payload ready to emit as a `WirePopupEvent::KeyboardKey`.
#[doc(hidden)] pub struct TranslatedKey {
    #[doc(hidden)] pub physical: Option<PhysicalKeyCode>,
    #[doc(hidden)] pub logical: Option<KeyEvent>,
    #[doc(hidden)] pub text: Option<String>,
    #[doc(hidden)] pub consumed_mods: Mods,
    #[doc(hidden)] pub logical_modifier: Option<Modifier>,
    #[doc(hidden)] pub mods: Mods,
    #[doc(hidden)] pub modifier_state: KeyModifierState,
}

/// Per-seat lazy XKB state, compose slot, and last `wl_keyboard.modifiers` snapshot.
#[doc(hidden)] pub struct SeatKeymap {
    #[doc(hidden)] pub xkb: Option<xkb::State>,
    #[doc(hidden)] pub mod_masks: ResolvedModMasks,
    #[doc(hidden)] pub mod_state: Option<ModState>,
    /// Post-transition modifier snapshot predicted from modifier `wl_keyboard.key` events (or
    /// `wl_keyboard.enter.keys`) until the next authoritative `wl_keyboard.modifiers` arrives.
    #[doc(hidden)] pub pending_mods: Option<(Mods, KeyModifierState)>,
    #[doc(hidden)] pub held_mod_sides: u16,
    #[doc(hidden)] pub compose: PopupComposeSlot,
}

impl Default for SeatKeymap {
    fn default() -> Self {
        Self {
            xkb: None,
            mod_masks: ResolvedModMasks::fallback(),
            mod_state: None,
            pending_mods: None,
            held_mod_sides: 0,
            compose: PopupComposeSlot::None,
        }
    }
}

impl SeatKeymap {
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn from_in_memory_for_test(
        keymap_src: &str,
        compose_src: Option<&str>,
    ) -> Option<Self> {
        let context = xkb::Context::new()?;
        let keymap = xkb::Keymap::new_from_str(&context, keymap_src)?;
        let mod_masks = resolve_keymap_masks(&keymap);
        let state = xkb::State::new(&keymap)?;
        let compose = match compose_src {
            Some(src) => {
                let table =
                    xkb::compose::Table::new_from_buffer(&context, src.as_bytes(), "en_US.UTF-8")?;
                PopupComposeSlot::Ready(xkb::compose::State::new(&table)?)
            }
            None => PopupComposeSlot::Unavailable,
        };
        Some(Self {
            xkb: Some(state),
            mod_masks,
            mod_state: None,
            pending_mods: None,
            held_mod_sides: 0,
            compose,
        })
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.xkb = None;
        self.mod_masks = ResolvedModMasks::fallback();
        self.mod_state = None;
        self.pending_mods = None;
        self.held_mod_sides = 0;
        self.compose.clear();
    }

    #[doc(hidden)] pub fn clear_xkb(&mut self) {
        self.xkb = None;
        self.mod_masks = ResolvedModMasks::fallback();
        self.pending_mods = None;
        self.compose.clear();
        let (mods, ext) = self.decoded_mods();
        reconcile_held_mod_sides(&mut self.held_mod_sides, mods, ext);
    }

    #[doc(hidden)] pub fn reset_compose(&mut self) {
        self.compose.reset();
    }

    #[doc(hidden)] pub fn clear_pending_modifiers(&mut self) {
        let had_pending = self.pending_mods.take().is_some();
        self.held_mod_sides = 0;
        if had_pending && let Some(xkb) = &mut self.xkb {
            let (dep, lat, lock, grp) = self
                .mod_state
                .map_or((0, 0, 0, 0), |m| (m.depressed, m.latched, m.locked, m.group));
            xkb.update_mask(dep, lat, lock, 0, 0, grp);
        }
    }

    #[doc(hidden)] pub fn sync_xkb_depressed(&mut self, depressed: u32) {
        if let Some(xkb) = &mut self.xkb {
            let latched = xkb.serialize_mods(xkb::xkb_state_component::XKB_STATE_MODS_LATCHED);
            let locked = xkb.serialize_mods(xkb::xkb_state_component::XKB_STATE_MODS_LOCKED);
            let group = self.mod_state.map_or(0, |m| m.group);
            xkb.update_mask(depressed, latched, locked, 0, 0, group);
        }
    }

    #[doc(hidden)] pub const fn has_mod_state(&self) -> bool {
        self.mod_state.is_some() || self.pending_mods.is_some()
    }

    #[doc(hidden)] pub fn allow_mod_key(&self, key: ModKey) -> bool {
        if self.xkb.is_none() {
            return true;
        }
        match key {
            ModKey::AltGraph => self.mod_masks.alt_graph != 0,
            ModKey::Hyper(..) => self.mod_masks.hyper != 0,
            ModKey::Meta(..) => self.mod_masks.meta != 0,
            _ => true,
        }
    }

    #[doc(hidden)] pub fn apply_mod_key(&mut self, key: ModKey, pressed: bool) {
        if !self.allow_mod_key(key) {
            return;
        }
        let next =
            apply_mod_transition(self.current_mods(), key, pressed, &mut self.held_mod_sides);
        self.pending_mods = Some(next);
    }

    #[doc(hidden)] pub fn resolve_mod_key(&self, raw_key: u32, physical: Option<PhysicalKeyCode>) -> Option<ModKey> {
        if let (Some(xkb), Some(code_raw)) = (&self.xkb, xkb_keycode(raw_key)) {
            let code = xkb::Keycode::new(code_raw);
            let sym = xkb.key_get_one_sym(code);
            let base_raw = xkb
                .keymap()
                .key_get_syms_by_level(code, xkb.key_get_layout(code), 0)
                .first()
                .map(|s| s.raw());
            let logical_modifier = modifier_keysym(sym.raw(), base_raw);
            mod_key_from_xkb(sym.raw(), base_raw, logical_modifier)
        } else {
            mod_key_from_physical(physical)
        }
    }

    /// Recomputes depressed held-modifier tracking from `wl_keyboard.enter`'s `keys` `wl_array`
    /// (native-endian `u32` evdev scancodes) while preserving latched and locked modifier bits
    /// (such as Caps Lock and Num Lock), so stale depressed modifiers clear immediately on enter
    /// before the following `wl_keyboard.modifiers` event arrives.
    #[doc(hidden)] pub fn note_entered_keys(&mut self, keys: &[u8]) {
        let had_mod_state = self.has_mod_state();
        if had_mod_state {
            self.sync_xkb_depressed(0);
        }
        let mut snapshot = self.decoded_mods_with_depressed(false);
        self.held_mod_sides = 0;
        let mut depressed = 0u32;
        let mut saw_mod = false;
        for chunk in keys.chunks_exact(4) {
            let raw_key = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            let physical = physical_from_raw(raw_key);
            if let Some(mk) = self.resolve_mod_key(raw_key, physical)
                && self.allow_mod_key(mk)
            {
                snapshot = apply_mod_transition(snapshot, mk, true, &mut self.held_mod_sides);
                if let Some(xkb) = &self.xkb {
                    depressed |= xkb_mod_mask(xkb.keymap(), self.mod_masks, mk);
                }
                saw_mod = true;
            }
        }
        if depressed != 0 {
            self.sync_xkb_depressed(depressed);
        }
        self.pending_mods = (saw_mod || had_mod_state).then_some(snapshot);
    }

    #[doc(hidden)] pub fn apply_keymap_fd(&mut self, fd: OwnedFd, size: u32) {
        let Some(map) = read_keymap_fd(fd, size) else {
            self.clear_xkb();
            return;
        };
        self.xkb = compile_cached_keymap(map).and_then(|compiled| {
            let mut state = xkb::State::new(&compiled.keymap)?;
            self.mod_masks = compiled.mod_masks;
            if let Some(m) = self.mod_state {
                state.update_mask(m.depressed, m.latched, m.locked, 0, 0, m.group);
            }
            Some(state)
        });
        if self.xkb.is_none() {
            self.mod_masks = ResolvedModMasks::fallback();
        }
        self.pending_mods = None;
        let (mods, ext) = self.decoded_mods();
        reconcile_held_mod_sides(&mut self.held_mod_sides, mods, ext);
        self.compose.on_keymap(self.xkb.is_some());
    }

    #[doc(hidden)] pub fn apply_modifiers(
        &mut self,
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    ) {
        self.mod_state = Some(ModState {
            depressed,
            latched,
            locked,
            group,
        });
        if let Some(xkb) = &mut self.xkb {
            xkb.update_mask(depressed, latched, locked, 0, 0, group);
        }
        self.pending_mods = None;
        let (mods, ext) = self.decoded_mods();
        reconcile_held_mod_sides(&mut self.held_mod_sides, mods, ext);
    }

    #[doc(hidden)] pub fn decoded_mods(&self) -> (Mods, KeyModifierState) {
        self.decoded_mods_with_depressed(true)
    }

    #[doc(hidden)] pub fn decoded_mods_with_depressed(&self, include_depressed: bool) -> (Mods, KeyModifierState) {
        if let Some(xkb) = &self.xkb {
            let masks = self.mod_masks;
            let components = if include_depressed {
                xkb::STATE_MODS_EFFECTIVE
            } else {
                xkb::xkb_state_component::XKB_STATE_MODS_LATCHED
                    | xkb::xkb_state_component::XKB_STATE_MODS_LOCKED
            };
            let active = |name: &std::ffi::CStr| xkb.mod_name_is_active(name, components);
            let eff = xkb.serialize_mods(components);
            let mods = mods_from_keys(
                active(xkb::MOD_NAME_SHIFT),
                active(xkb::MOD_NAME_CTRL),
                masks.alt_active(eff),
                masks.super_active(eff),
            );
            let scroll_led = xkb.keymap().led_get_index(xkb::LED_NAME_SCROLL);
            let scroll_lock = masks.scroll_lock_active(eff)
                || (scroll_led != xkb::LED_INVALID && xkb.led_index_is_active(scroll_led));
            let ext = KeyModifierState::default()
                .with_caps_lock(active(xkb::MOD_NAME_CAPS))
                .with_num_lock(active(xkb::MOD_NAME_NUM))
                .with_scroll_lock(scroll_lock)
                .with_alt_graph(masks.alt_graph_active(eff))
                .with_hyper(masks.hyper_active(eff))
                .with_xkb_meta(masks.meta_active(eff));
            return (mods, ext);
        }
        let Some(m) = self.mod_state else {
            return (Mods::default(), KeyModifierState::default());
        };
        let eff = if include_depressed {
            m.depressed | m.latched | m.locked
        } else {
            m.latched | m.locked
        };
        let masks = ResolvedModMasks::fallback();
        let mods = mods_from_keys(
            (eff & (1 << 0)) != 0,
            (eff & (1 << 2)) != 0,
            masks.alt_active(eff),
            masks.super_active(eff),
        );
        let ext = KeyModifierState::default()
            .with_caps_lock((eff & (1 << 1)) != 0)
            .with_num_lock((eff & (1 << 4)) != 0)
            .with_alt_graph(masks.alt_graph_active(eff));
        (mods, ext)
    }

    #[doc(hidden)] pub fn current_mods(&self) -> (Mods, KeyModifierState) {
        self.pending_mods.unwrap_or_else(|| self.decoded_mods())
    }

    #[doc(hidden)] pub fn translate_key(
        &mut self,
        raw_key: u32,
        pressed: bool,
        repeat: bool,
    ) -> TranslatedKey {
        let physical = physical_from_raw(raw_key);
        let xkb_lookup = self
            .xkb
            .as_ref()
            .zip(xkb_keycode(raw_key))
            .map(|(xkb, code_raw)| {
                let code = xkb::Keycode::new(code_raw);
                let sym = xkb.key_get_one_sym(code);
                let base_sym = xkb
                    .keymap()
                    .key_get_syms_by_level(code, xkb.key_get_layout(code), 0)
                    .first()
                    .copied();
                let state_utf8 = xkb.key_get_utf8(code);
                (sym, base_sym, state_utf8)
            });
        if let Some((sym, base_sym, state_utf8)) = xkb_lookup {
            let base_raw = base_sym.map(xkb::Keysym::raw);
            let named = named_keysym(sym.raw());
            let logical_modifier = modifier_keysym(sym.raw(), base_raw);
            // Keep pre-transition modifiers for `compose_action` so tapping `Control` alone does
            // not abort an in-progress dead-key sequence, while exposing post-transition modifiers
            // on the emitted event before `wl_keyboard.modifiers` arrives.
            let (pre_mods, _) = self.current_mods();
            if !repeat && let Some(mk) = mod_key_from_xkb(sym.raw(), base_raw, logical_modifier) {
                self.apply_mod_key(mk, pressed);
            }
            let (mods, modifier_state) = self.current_mods();
            let is_escape = named == Some(Key::Escape);
            let action = compose_action(pressed, repeat, pre_mods);
            let outcome = if is_escape
                && matches!(action, ComposeAction::Feed | ComposeAction::ResetAndBypass)
            {
                // Cancel any pending dead-key composition while still delivering `Key::Escape` so
                // the popup dismisses immediately on the first `Escape` press.
                self.compose.reset();
                ComposeOutcome::Nothing
            } else {
                match (self.compose.for_key(action), action) {
                    (Some(compose), ComposeAction::Feed) => feed_compose(compose, sym),
                    (Some(compose), ComposeAction::ResetAndBypass) => {
                        compose.reset();
                        ComposeOutcome::Nothing
                    }
                    (_, ComposeAction::Bypass) | (None, _) => ComposeOutcome::Nothing,
                }
            };
            let sym_utf8 = xkb::keysym_to_utf8(sym);
            let text = physical_text(pressed, &outcome, &state_utf8, &sym_utf8);
            let unmodified = base_sym.map(xkb::keysym_to_utf8).filter(|t| {
                !t.is_empty()
                    && !if t.is_ascii() {
                        t.as_bytes().iter().any(u8::is_ascii_control)
                    } else {
                        t.chars().any(char::is_control)
                    }
            });
            let consumed_mods =
                crate::window::consumed_from(false, mods, text.as_deref(), unmodified.as_deref());
            let logical = key_event_with_compose(
                outcome,
                named,
                xkb::keysym_to_utf32(sym),
                state_utf8,
                mods,
                physical,
            );
            return TranslatedKey {
                physical,
                logical,
                text,
                consumed_mods,
                logical_modifier,
                mods,
                modifier_state,
            };
        }
        if !repeat && let Some(mk) = mod_key_from_physical(physical) {
            self.apply_mod_key(mk, pressed);
        }
        let (mods, modifier_state) = self.current_mods();
        let (logical, text) = fallback_key_from_physical(physical, raw_key, mods, pressed);
        TranslatedKey {
            physical,
            logical,
            text,
            consumed_mods: Mods::default(),
            logical_modifier: None,
            mods,
            modifier_state,
        }
    }
}

/// Fallback key translation from winit's canonical `PhysicalKeyCode` when no `wl_keyboard.keymap`
/// has been delivered yet or `libxkbcommon` cannot be loaded at runtime.
#[doc(hidden)] pub fn fallback_key_from_physical(
    physical: Option<PhysicalKeyCode>,
    raw_key: u32,
    mods: Mods,
    pressed: bool,
) -> (Option<KeyEvent>, Option<String>) {
    const EVDEV_KEY_ESC: u32 = 1;
    let Some(code) = physical else {
        let is_esc = raw_key == EVDEV_KEY_ESC;
        return (
            is_esc.then_some(KeyEvent {
                key: Key::Escape,
                mods,
            }),
            (pressed && is_esc).then(|| "\x1b".to_owned()),
        );
    };
    let named = match code {
        PhysicalKeyCode::Escape => Some(Key::Escape),
        PhysicalKeyCode::Enter | PhysicalKeyCode::NumpadEnter => Some(Key::Enter),
        PhysicalKeyCode::Tab => Some(Key::Tab),
        PhysicalKeyCode::Backspace => Some(Key::Backspace),
        PhysicalKeyCode::Delete => Some(Key::Delete),
        PhysicalKeyCode::Insert => Some(Key::Insert),
        PhysicalKeyCode::Home => Some(Key::Home),
        PhysicalKeyCode::End => Some(Key::End),
        PhysicalKeyCode::PageUp => Some(Key::PageUp),
        PhysicalKeyCode::PageDown => Some(Key::PageDown),
        PhysicalKeyCode::ArrowLeft => Some(Key::Left),
        PhysicalKeyCode::ArrowUp => Some(Key::Up),
        PhysicalKeyCode::ArrowRight => Some(Key::Right),
        PhysicalKeyCode::ArrowDown => Some(Key::Down),
        PhysicalKeyCode::ContextMenu => Some(Key::ContextMenu),
        PhysicalKeyCode::F1 => Some(Key::Function(1)),
        PhysicalKeyCode::F2 => Some(Key::Function(2)),
        PhysicalKeyCode::F3 => Some(Key::Function(3)),
        PhysicalKeyCode::F4 => Some(Key::Function(4)),
        PhysicalKeyCode::F5 => Some(Key::Function(5)),
        PhysicalKeyCode::F6 => Some(Key::Function(6)),
        PhysicalKeyCode::F7 => Some(Key::Function(7)),
        PhysicalKeyCode::F8 => Some(Key::Function(8)),
        PhysicalKeyCode::F9 => Some(Key::Function(9)),
        PhysicalKeyCode::F10 => Some(Key::Function(10)),
        PhysicalKeyCode::F11 => Some(Key::Function(11)),
        PhysicalKeyCode::F12 => Some(Key::Function(12)),
        _ => None,
    };
    if let Some(key) = named {
        let text = pressed
            .then(|| match key {
                Key::Enter => Some("\r".to_owned()),
                Key::Tab if !mods.shift => Some("\t".to_owned()),
                Key::Escape => Some("\x1b".to_owned()),
                Key::Backspace => Some("\x08".to_owned()),
                Key::Delete => Some("\x7f".to_owned()),
                _ => None,
            })
            .flatten();
        return (Some(KeyEvent { key, mods }), text);
    }
    if code == PhysicalKeyCode::Space {
        return (
            Some(KeyEvent {
                key: Key::Text(" ".to_owned()),
                mods,
            }),
            pressed.then(|| " ".to_owned()),
        );
    }
    if let Some(ch) = crate::shortcuts::us_char(code) {
        let out_ch = if mods.shift && ch.is_ascii_alphabetic() {
            ch.to_ascii_uppercase()
        } else {
            ch
        };
        let s = out_ch.to_string();
        let text = pressed.then(|| s.clone());
        let logical = key_event_from(None, ch as u32, s, mods, Some(code));
        return (logical, text);
    }
    (None, None)
}
