//! Lazy per-seat XKB keymap, modifier decoding, and fallback physical-key translation for Wayland
//! `xdg_popup` surfaces.
//!
//! Reuses Rune's canonical `layer_shell::xkb`, `layer_shell_machine::{keyboard, keymap_cache}`,
//! `input::xkb_mods`, `input::key_table::mods_from_keys`, `shortcuts::us_char`,
//! `window::consumed_from`, and winit's `PhysicalKeyExtScancode` in pure safe Rust.

use std::cell::RefCell;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;

use winit::platform::scancode::PhysicalKeyExtScancode;

use crate::input::key_table::mods_from_keys;
use crate::input::xkb_mods::{ResolvedModMasks, resolve_keymap_masks};
use crate::platform::layer_shell::xkb;
use crate::platform::layer_shell_machine::keyboard::{
    ComposeOutcome, ModState, decode_keymap, key_event_from, physical_text, xkb_keycode,
};
use crate::platform::layer_shell_machine::keymap_cache::KeymapCache;
use crate::{Key, KeyEvent, KeyModifierState, MediaKey, Modifier, Mods, PhysicalKeyCode};

#[derive(Clone)]
struct CompiledPopupKeymap {
    keymap: xkb::Keymap,
    mod_masks: ResolvedModMasks,
}

thread_local! {
    /// One-entry thread-local keymap cache reusing the compiled `xkb_keymap` across popup open /
    /// close cycles (libxkbcommon refcounts are not atomic, so the cache stays UI-thread-local).
    static POPUP_KEYMAP_CACHE: RefCell<KeymapCache<CompiledPopupKeymap>> =
        const { RefCell::new(KeymapCache::new()) };
}

fn compile_cached_keymap(text: String) -> Option<CompiledPopupKeymap> {
    POPUP_KEYMAP_CACHE.with(|cell| {
        cell.borrow_mut().get_or_compile(text, |map| {
            let context = xkb::Context::new()?;
            let keymap = xkb::Keymap::new_from_str(&context, &map)?;
            let mod_masks = resolve_keymap_masks(&keymap);
            Some(CompiledPopupKeymap { keymap, mod_masks })
        })
    })
}

/// Reads a `wl_keyboard.keymap` fd from offset `0` via `read_exact_at` without moving the shared
/// open file description offset used by compositors such as Hyprland and niri.
fn read_keymap_fd(fd: OwnedFd, size: u32) -> Option<String> {
    let file = std::fs::File::from(fd);
    decode_keymap(size, |buf, offset| file.read_exact_at(buf, offset))
}

/// Decoded Wayland `wl_keyboard.key` payload ready to emit as a `WirePopupEvent::KeyboardKey`.
pub(super) struct TranslatedKey {
    pub(super) physical: Option<PhysicalKeyCode>,
    pub(super) logical: Option<KeyEvent>,
    pub(super) text: Option<String>,
    pub(super) consumed_mods: Mods,
    pub(super) logical_modifier: Option<Modifier>,
    pub(super) mods: Mods,
    pub(super) modifier_state: KeyModifierState,
}

/// Per-seat lazy XKB state and last `wl_keyboard.modifiers` snapshot.
pub(super) struct SeatKeymap {
    xkb: Option<xkb::State>,
    mod_masks: ResolvedModMasks,
    mod_state: Option<ModState>,
}

impl Default for SeatKeymap {
    fn default() -> Self {
        Self {
            xkb: None,
            mod_masks: ResolvedModMasks::fallback(),
            mod_state: None,
        }
    }
}

impl SeatKeymap {
    pub(super) fn clear(&mut self) {
        self.xkb = None;
        self.mod_masks = ResolvedModMasks::fallback();
        self.mod_state = None;
    }

    pub(super) fn clear_xkb(&mut self) {
        self.xkb = None;
        self.mod_masks = ResolvedModMasks::fallback();
    }

    pub(super) const fn has_mod_state(&self) -> bool {
        self.mod_state.is_some()
    }

    pub(super) fn apply_keymap_fd(&mut self, fd: OwnedFd, size: u32) {
        let Some(map) = read_keymap_fd(fd, size) else {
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
    }

    pub(super) fn apply_modifiers(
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
    }

    pub(super) fn current_mods(&self) -> (Mods, KeyModifierState) {
        if let Some(xkb) = &self.xkb {
            let masks = self.mod_masks;
            let active =
                |name: &std::ffi::CStr| xkb.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE);
            let eff = xkb.serialize_mods(xkb::STATE_MODS_EFFECTIVE);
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
        let eff = m.depressed | m.latched | m.locked;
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

    pub(super) fn translate_key(&self, raw_key: u32, pressed: bool) -> TranslatedKey {
        let physical = match PhysicalKeyCode::from_scancode(raw_key) {
            winit::keyboard::PhysicalKey::Code(code) => Some(code),
            _ => None,
        };
        let (mods, modifier_state) = self.current_mods();
        if let (Some(xkb), Some(code_raw)) = (&self.xkb, xkb_keycode(raw_key)) {
            let code = xkb::Keycode::new(code_raw);
            let sym = xkb.key_get_one_sym(code);
            let base_sym = xkb
                .keymap()
                .key_get_syms_by_level(code, xkb.key_get_layout(code), 0)
                .first()
                .copied();
            let named = named_keysym(sym.raw());
            let logical_modifier = modifier_keysym(sym.raw(), base_sym.map(xkb::Keysym::raw));
            let state_utf8 = xkb.key_get_utf8(code);
            let sym_utf8 = xkb::keysym_to_utf8(sym);
            let text = physical_text(pressed, &ComposeOutcome::Nothing, &state_utf8, &sym_utf8);
            let unmodified = base_sym
                .map(xkb::keysym_to_utf8)
                .filter(|t| !t.is_empty() && !t.chars().any(char::is_control));
            let consumed_mods =
                crate::window::consumed_from(false, mods, text.as_deref(), unmodified.as_deref());
            let logical =
                key_event_from(named, xkb::keysym_to_utf32(sym), state_utf8, mods, physical);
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

/// Mirrors `platform::layer_shell::keymap::modifier_keysym` (`pub(super)` inside `layer_shell`).
fn modifier_keysym(symbol: u32, base_symbol: Option<u32>) -> Option<Modifier> {
    match symbol {
        0xfe03..=0xfe05 => Some(Modifier::AltGraph),
        0xffed => Some(Modifier::HyperLeft),
        0xffee => Some(Modifier::HyperRight),
        0xffe7 => (!matches!(base_symbol, Some(0xffe9 | 0xffea))).then_some(Modifier::MetaLeft),
        0xffe8 => (!matches!(base_symbol, Some(0xffe9 | 0xffea))).then_some(Modifier::MetaRight),
        _ => None,
    }
}

/// Mirrors `platform::layer_shell::keymap::named_keysym` (`pub(super)` inside `layer_shell`).
fn named_keysym(symbol: u32) -> Option<Key> {
    Some(match symbol {
        0xff1b => Key::Escape,
        0xff0d | 0xff8d => Key::Enter,
        0xff08 => Key::Backspace,
        0xffff | 0xff9f => Key::Delete,
        0xff09 | 0xfe20 | 0xff89 => Key::Tab,
        0xff50 | 0xff95 => Key::Home,
        0xff57 | 0xff9c => Key::End,
        0xff55 | 0xff9a => Key::PageUp,
        0xff56 | 0xff9b => Key::PageDown,
        0xff51 | 0xff96 => Key::Left,
        0xff52 | 0xff97 => Key::Up,
        0xff53 | 0xff98 => Key::Right,
        0xff54 | 0xff99 => Key::Down,
        0xffbe..=0xffd5 => Key::Function((symbol - 0xffbe + 1) as u8),
        0xff91..=0xff94 => Key::Function((symbol - 0xff91 + 1) as u8),
        0xff67 => Key::ContextMenu,
        0xff63 | 0xff9e => Key::Insert,
        0xff61 | 0xff15 => Key::PrintScreen,
        0xffe5 => Key::CapsLock,
        0xff7f => Key::NumLock,
        0xff14 => Key::ScrollLock,
        0xff7e => Key::ModeChange,
        0xfe08 => Key::GroupNext,
        0xff13 | 0xff6b => Key::Pause,
        0x1008_ff14 => Key::Media(MediaKey::Play),
        0x1008_ff31 => Key::Media(MediaKey::Pause),
        0x1008_ff17 => Key::Media(MediaKey::Next),
        0x1008_ff16 => Key::Media(MediaKey::Previous),
        0x1008_ff15 => Key::Media(MediaKey::Stop),
        0x1008_ff97 => Key::Media(MediaKey::FastForward),
        0x1008_ff3e => Key::Media(MediaKey::Rewind),
        0x1008_ff26 => Key::BrowserBack,
        0x1008_ff27 => Key::BrowserForward,
        _ => return None,
    })
}

/// Fallback key translation from winit's canonical `PhysicalKeyCode` when no `wl_keyboard.keymap`
/// has been delivered yet or `libxkbcommon` cannot be loaded at runtime.
fn fallback_key_from_physical(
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
        let logical = key_event_from(None, ch as u32, s.clone(), mods, Some(code));
        return (logical, pressed.then_some(s));
    }
    (None, None)
}
