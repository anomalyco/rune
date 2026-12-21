//! XKB keyboard state and virtual-modifier resolution (`libxkbcommon 1.5–1.7` compatible).

#![allow(unsafe_code)]

use std::ffi::{CStr, c_char};
use std::ptr::NonNull;

use rune_xkb::{
    self as xkb, xkb_keycode_t, xkb_keysym_t, xkb_layout_index_t, xkb_mod_mask_t, xkb_state,
    xkb_state_component,
};

use crate::keyboard::{ModifiersState, SmolStr};

#[cfg(feature = "x11")]
use super::xkbxh;
use super::{Keycode, Keysym, XkbKeymap, make_string_with, read_utf8_snprintf, xkbh};

/// Resolved real-modifier bitmasks for virtual modifiers (`Alt`, `Super`, `Hyper`, `Meta`,
/// `AltGraph`, `ScrollLock`) computed by forward-probing a fresh `xkb_state`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ResolvedModMasks {
    pub(crate) alt: xkb_mod_mask_t,
    pub(crate) super_mod: xkb_mod_mask_t,
    pub(crate) hyper: xkb_mod_mask_t,
    pub(crate) meta: xkb_mod_mask_t,
    pub(crate) alt_graph: xkb_mod_mask_t,
    pub(crate) scroll_lock: xkb_mod_mask_t,
}

impl ResolvedModMasks {
    pub(crate) fn from_keymap(keymap: &XkbKeymap) -> Self {
        // SAFETY: `keymap.as_ptr()` is a live `xkb_keymap`.
        let probe = unsafe { (xkbh().xkb_state_new)(keymap.as_ptr()) };
        let mask_for = |name: &[u8]| -> Option<xkb_mod_mask_t> {
            // SAFETY: `keymap.as_ptr()` is live and `name` is a NUL-terminated C string.
            let idx = unsafe {
                (xkbh().xkb_keymap_mod_get_index)(keymap.as_ptr(), name.as_ptr().cast::<c_char>())
            };
            if idx == xkb::XKB_MOD_INVALID {
                return None;
            }
            if idx < 8 {
                return Some(1u32 << idx);
            }
            if probe.is_null() {
                return None;
            }
            let Some(vmod_bit) = 1u32.checked_shl(idx) else {
                return Some(0);
            };
            // Forward-probe: depress the virtual modifier's own bit and read back its effective
            // real-modifier mask. Works across libxkbcommon 1.5–1.7 where
            // `xkb_state_mod_index_is_active` returns 0 for every virtual modifier.
            // SAFETY: `probe` is a non-null `xkb_state` allocated above.
            let effective = unsafe {
                (xkbh().xkb_state_update_mask)(probe, vmod_bit, 0, 0, 0, 0, 0);
                (xkbh().xkb_state_serialize_mods)(
                    probe,
                    xkb_state_component::XKB_STATE_MODS_EFFECTIVE,
                )
            };
            Some(effective & 0xff)
        };
        let raw_alt = mask_for(b"Alt\0");
        let raw_super = mask_for(b"Super\0");
        let raw_hyper = mask_for(b"Hyper\0");
        let raw_meta = mask_for(b"Meta\0");
        let raw_level3 = mask_for(b"LevelThree\0");
        let raw_scroll_lock = mask_for(b"ScrollLock\0");
        let mod1 = mask_for(xkb::XKB_MOD_NAME_ALT).unwrap_or(0);
        let mod4 = mask_for(xkb::XKB_MOD_NAME_LOGO).unwrap_or(0);
        let mod5 = mask_for(b"Mod5\0").unwrap_or(0);
        if !probe.is_null() {
            // SAFETY: `probe` was allocated by `xkb_state_new` and is freed once here.
            unsafe { (xkbh().xkb_state_unref)(probe) };
        }
        let alt = match raw_alt {
            Some(m) => m,
            None => if mod1 != 0 && raw_meta == Some(mod1) { 0 } else { mod1 },
        };
        let super_mod = match raw_super {
            Some(m) => m,
            None => {
                if mod4 != 0 && (raw_hyper == Some(mod4) || raw_meta == Some(mod4)) {
                    0
                } else {
                    mod4
                }
            }
        };
        let hyper = raw_hyper.unwrap_or(0) & !super_mod & !alt;
        let meta = raw_meta.unwrap_or(0) & !alt & !super_mod & !hyper;
        let alt_graph = match raw_level3 {
            Some(m) => m,
            None => {
                if mod5 != 0 && (raw_hyper == Some(mod5) || raw_meta == Some(mod5)) {
                    0
                } else {
                    mod5
                }
            }
        };
        let scroll_lock = raw_scroll_lock.unwrap_or(0);
        Self { alt, super_mod, hyper, meta, alt_graph, scroll_lock }
    }

    #[inline]
    fn active(mask: xkb_mod_mask_t, effective: xkb_mod_mask_t) -> bool {
        mask != 0 && (effective & mask) == mask
    }
}

#[cfg(feature = "x11")]
pub(crate) enum XkbStateSnapshot {
    InPlace {
        depressed: u32,
        latched: u32,
        locked: u32,
        groups: [u32; 3],
    },
    Replaced(Box<XkbState>),
}

/// Owned `xkb_state` handle paired with a retained reference to its [`XkbKeymap`].
#[derive(Debug)]
pub struct XkbState {
    keymap: XkbKeymap,
    state: NonNull<xkb_state>,
    modifiers: ModifiersState,
    mod_masks: ResolvedModMasks,
    #[cfg(feature = "x11")]
    layouts: Option<[u32; 3]>,
}

impl XkbState {
    /// Creates a new `xkb_state` from `keymap`.
    pub fn new(keymap: &XkbKeymap) -> Option<Self> {
        // SAFETY: `keymap.as_ptr()` is a valid live `xkb_keymap`.
        let state = NonNull::new(unsafe { (xkbh().xkb_state_new)(keymap.as_ptr()) })?;
        Some(Self::new_inner(state, keymap))
    }

    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    pub(crate) fn new_wayland(keymap: &XkbKeymap) -> Option<Self> {
        Self::new(keymap)
    }

    #[cfg(feature = "x11")]
    pub(crate) fn new_x11(xcb: *mut std::ffi::c_void, keymap: &XkbKeymap) -> Option<Self> {
        // SAFETY: `xcb` is a valid live `xcb_connection_t*` and `keymap.as_ptr()` is live.
        let state = unsafe {
            (xkbxh().xkb_x11_state_new_from_device)(
                keymap.as_ptr(),
                xcb.cast(),
                keymap.core_keyboard_id,
            )
        };
        Some(Self::new_inner(NonNull::new(state)?, keymap))
    }

    fn new_inner(state: NonNull<xkb_state>, keymap: &XkbKeymap) -> Self {
        let mod_masks = ResolvedModMasks::from_keymap(keymap);
        let mut this = Self {
            keymap: keymap.clone(),
            state,
            modifiers: ModifiersState::empty(),
            mod_masks,
            #[cfg(feature = "x11")]
            layouts: None,
        };
        this.reload_modifiers();
        this
    }

    /// Returns the retained [`XkbKeymap`] backing this state.
    #[inline]
    pub fn keymap(&self) -> &XkbKeymap {
        &self.keymap
    }

    /// Updates modifier and layout masks directly (`xkb_state_update_mask`).
    pub fn update_mask(
        &mut self,
        depressed_mods: u32,
        latched_mods: u32,
        locked_mods: u32,
        depressed_layout: u32,
        latched_layout: u32,
        locked_layout: u32,
    ) {
        self.update_modifiers(
            depressed_mods,
            latched_mods,
            locked_mods,
            depressed_layout,
            latched_layout,
            locked_layout,
        );
    }

    /// Serializes modifier bits matching `components`.
    pub fn serialize_mods(&self, components: xkb_state_component) -> u32 {
        // SAFETY: `self.state` is a live `xkb_state`.
        unsafe { (xkbh().xkb_state_serialize_mods)(self.state.as_ptr(), components) }
    }

    /// Serializes the layout index matching `components`.
    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    pub(crate) fn serialize_layout(&self, components: xkb_state_component) -> u32 {
        // SAFETY: `self.state` is a live `xkb_state`.
        unsafe { (xkbh().xkb_state_serialize_layout)(self.state.as_ptr(), components) }
    }

    /// Returns whether modifier `name` is active in `components`.
    pub fn mod_name_is_active(&self, name: &CStr, components: xkb_state_component) -> bool {
        // SAFETY: `self.state` is live and `name` is NUL-terminated.
        unsafe {
            (xkbh().xkb_state_mod_name_is_active)(self.state.as_ptr(), name.as_ptr(), components)
                == 1
        }
    }

    /// Returns whether LED index `idx` is active (`false` if invalid).
    pub fn led_index_is_active(&self, idx: u32) -> bool {
        // SAFETY: `self.state` is live; libxkbcommon returns 1 if active, 0 if inactive, -1 if invalid.
        unsafe { (xkbh().xkb_state_led_index_is_active)(self.state.as_ptr(), idx) == 1 }
    }

    /// Returns the active layout index for `key`.
    pub fn key_get_layout(&self, key: Keycode) -> u32 {
        // SAFETY: `self.state` is a valid live `xkb_state`.
        unsafe { (xkbh().xkb_state_key_get_layout)(self.state.as_ptr(), key.raw()) }
    }

    /// Returns the single resolved [`Keysym`] for `key`.
    pub fn key_get_one_sym(&self, key: Keycode) -> Keysym {
        // SAFETY: `self.state` is a valid live `xkb_state`.
        Keysym::new(unsafe { (xkbh().xkb_state_key_get_one_sym)(self.state.as_ptr(), key.raw()) })
    }

    /// Returns the UTF-8 string produced by `key` in the current state (empty if none).
    pub fn key_get_utf8(&self, key: Keycode) -> String {
        read_utf8_snprintf(|ptr, len| {
            // SAFETY: `self.state` is live; `read_utf8_snprintf` passes a writable buffer.
            unsafe { (xkbh().xkb_state_key_get_utf8)(self.state.as_ptr(), key.raw(), ptr, len) }
        })
        .unwrap_or_default()
    }

    pub(crate) fn get_one_sym_raw(&mut self, keycode: xkb_keycode_t) -> xkb_keysym_t {
        // SAFETY: `self.state` is a valid live `xkb_state`.
        unsafe { (xkbh().xkb_state_key_get_one_sym)(self.state.as_ptr(), keycode) }
    }

    pub(crate) fn get_utf8_raw(
        &mut self,
        keycode: xkb_keycode_t,
        scratch_buffer: &mut Vec<u8>,
    ) -> Option<SmolStr> {
        make_string_with(scratch_buffer, |ptr, len| {
            // SAFETY: `self.state` is live and `make_string_with` provides `len` writable bytes.
            unsafe { (xkbh().xkb_state_key_get_utf8)(self.state.as_ptr(), keycode, ptr, len) }
        })
    }

    pub(crate) fn layout(&mut self, keycode: xkb_keycode_t) -> xkb_layout_index_t {
        // SAFETY: `self.state` is a valid live `xkb_state`.
        unsafe { (xkbh().xkb_state_key_get_layout)(self.state.as_ptr(), keycode) }
    }

    #[inline]
    pub(crate) fn modifiers(&self) -> ModifiersState {
        self.modifiers
    }

    pub(crate) fn update_modifiers(
        &mut self,
        mods_depressed: xkb_mod_mask_t,
        mods_latched: xkb_mod_mask_t,
        mods_locked: xkb_mod_mask_t,
        depressed_group: xkb_layout_index_t,
        latched_group: xkb_layout_index_t,
        locked_group: xkb_layout_index_t,
    ) {
        // SAFETY: `self.state` is a valid live `xkb_state`.
        let mask = unsafe {
            (xkbh().xkb_state_update_mask)(
                self.state.as_ptr(),
                mods_depressed,
                mods_latched,
                mods_locked,
                depressed_group,
                latched_group,
                locked_group,
            )
        };
        #[cfg(feature = "x11")]
        {
            self.layouts = Some([depressed_group, latched_group, locked_group]);
        }
        if mask.contains(xkb_state_component::XKB_STATE_MODS_EFFECTIVE) {
            self.reload_modifiers();
        }
    }

    /// Temporarily applies `ev_state`'s effective 8-bit X11 modifier mask (`Shift`..`Mod5`) when
    /// it diverges from the current effective mask, preserving active locked/latched component
    /// placement and layout groups. Before the first `XkbStateNotify` (or after keymap reload,
    /// when `self.layouts` is `None`), swaps in a temporary `XkbState` with the event's inferred
    /// group `(ev_state >> 13) & 0x3` so the original device `xkb_state` is never mutated.
    /// Returns `None` when already in sync.
    #[cfg(feature = "x11")]
    pub(crate) fn snapshot_and_apply_x11_state(&mut self, ev_state: u16) -> Option<XkbStateSnapshot> {
        let ev_mods = u32::from(ev_state & 0xff);
        let effective = self.serialize_mods(xkb_state_component::XKB_STATE_MODS_EFFECTIVE) & 0xff;
        if ev_mods == effective {
            return None;
        }
        let depressed = self.serialize_mods(xkb_state_component::XKB_STATE_MODS_DEPRESSED);
        let latched = self.serialize_mods(xkb_state_component::XKB_STATE_MODS_LATCHED);
        let locked = self.serialize_mods(xkb_state_component::XKB_STATE_MODS_LOCKED);
        let next_locked = locked & ev_mods;
        let next_latched = latched & ev_mods & !next_locked;
        let next_depressed = ev_mods & !next_locked & !next_latched;
        if let Some(groups) = self.layouts {
            self.update_modifiers(
                next_depressed,
                next_latched,
                next_locked,
                groups[0],
                groups[1],
                groups[2],
            );
            Some(XkbStateSnapshot::InPlace { depressed, latched, locked, groups })
        } else {
            let mut temp = Self::new(&self.keymap)?;
            let inferred_group = u32::from((ev_state >> 13) & 0x3);
            temp.update_modifiers(next_depressed, next_latched, next_locked, 0, 0, inferred_group);
            let original = core::mem::replace(self, temp);
            Some(XkbStateSnapshot::Replaced(Box::new(original)))
        }
    }

    /// Restores the exact depressed/latched/locked modifier masks and layout groups (or the
    /// untouched pre-`XkbStateNotify` `XkbState`) saved by [`Self::snapshot_and_apply_x11_state`].
    #[cfg(feature = "x11")]
    pub(crate) fn restore_x11_state(&mut self, snap: XkbStateSnapshot) {
        match snap {
            XkbStateSnapshot::InPlace { depressed, latched, locked, groups } => {
                self.update_modifiers(
                    depressed,
                    latched,
                    locked,
                    groups[0],
                    groups[1],
                    groups[2],
                );
            }
            XkbStateSnapshot::Replaced(original) => {
                *self = *original;
            }
        }
    }

    #[cfg(all(test, feature = "x11"))]
    pub(crate) fn clear_cached_layouts_for_test(&mut self) {
        self.layouts = None;
    }

    fn reload_modifiers(&mut self) {
        // SAFETY: `self.state` is a valid live `xkb_state`.
        let effective = unsafe {
            (xkbh().xkb_state_serialize_mods)(
                self.state.as_ptr(),
                xkb_state_component::XKB_STATE_MODS_EFFECTIVE,
            )
        };
        let mut mods = ModifiersState::empty();
        mods.set(ModifiersState::CONTROL, self.mod_bytes_active(xkb::XKB_MOD_NAME_CTRL));
        mods.set(ModifiersState::ALT, ResolvedModMasks::active(self.mod_masks.alt, effective));
        mods.set(ModifiersState::SHIFT, self.mod_bytes_active(xkb::XKB_MOD_NAME_SHIFT));
        mods.set(ModifiersState::CAPS_LOCK, self.mod_bytes_active(xkb::XKB_MOD_NAME_CAPS));
        mods.set(
            ModifiersState::SUPER,
            ResolvedModMasks::active(self.mod_masks.super_mod, effective),
        );
        mods.set(ModifiersState::HYPER, ResolvedModMasks::active(self.mod_masks.hyper, effective));
        mods.set(ModifiersState::XKB_META, ResolvedModMasks::active(self.mod_masks.meta, effective));
        mods.set(ModifiersState::NUM_LOCK, self.mod_bytes_active(xkb::XKB_MOD_NAME_NUM));
        mods.set(
            ModifiersState::SCROLL_LOCK,
            ResolvedModMasks::active(self.mod_masks.scroll_lock, effective),
        );
        mods.set(
            ModifiersState::ALT_GRAPH,
            ResolvedModMasks::active(self.mod_masks.alt_graph, effective),
        );
        self.modifiers = mods;
    }

    fn mod_bytes_active(&self, name: &[u8]) -> bool {
        // SAFETY: `self.state` is live and `name` is a static NUL-terminated XKB mod name.
        unsafe {
            (xkbh().xkb_state_mod_name_is_active)(
                self.state.as_ptr(),
                name.as_ptr().cast::<c_char>(),
                xkb_state_component::XKB_STATE_MODS_EFFECTIVE,
            ) > 0
        }
    }
}

impl Drop for XkbState {
    fn drop(&mut self) {
        // SAFETY: `self.state` is uniquely owned by `XkbState` and unreffed once on drop.
        unsafe { (xkbh().xkb_state_unref)(self.state.as_ptr()) };
    }
}