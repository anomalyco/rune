//! XKB state.

use std::os::raw::c_char;
use std::ptr::NonNull;

use smol_str::SmolStr;
#[cfg(x11_platform)]
use x11_dl::xlib_xcb::xcb_connection_t;
use xkbcommon_dl::{
    self as xkb, xkb_keycode_t, xkb_keysym_t, xkb_layout_index_t, xkb_state, xkb_state_component,
};

use crate::platform_impl::common::xkb::keymap::XkbKeymap;
#[cfg(x11_platform)]
use crate::platform_impl::common::xkb::XKBXH;
use crate::platform_impl::common::xkb::{make_string_with, XKBH};

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
struct ResolvedModMasks {
    alt: xkb::xkb_mod_mask_t,
    super_mod: xkb::xkb_mod_mask_t,
    hyper: xkb::xkb_mod_mask_t,
    meta: xkb::xkb_mod_mask_t,
    alt_graph: xkb::xkb_mod_mask_t,
    scroll_lock: xkb::xkb_mod_mask_t,
}

impl ResolvedModMasks {
    fn from_keymap(keymap: &XkbKeymap) -> Self {
        let probe = unsafe { (XKBH.xkb_state_new)(keymap.as_ptr()) };
        let mask_for = |name: &[u8]| -> Option<xkb::xkb_mod_mask_t> {
            let idx =
                unsafe { (XKBH.xkb_keymap_mod_get_index)(keymap.as_ptr(), name.as_ptr() as *const c_char) };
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
            // Probe forward: depress the virtual modifier's own bit and read back its
            // effective real-modifier mask. Works on every libxkbcommon release (1.5–1.7
            // return 0 from xkb_state_mod_index_is_active for every virtual modifier).
            let effective = unsafe {
                (XKBH.xkb_state_update_mask)(probe, vmod_bit, 0, 0, 0, 0, 0);
                (XKBH.xkb_state_serialize_mods)(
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
            unsafe { (XKBH.xkb_state_unref)(probe) };
        }
        let alt = match raw_alt {
            Some(m) => m,
            None => {
                if mod1 != 0 && raw_meta == Some(mod1) { 0 } else { mod1 }
            }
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
    fn active(mask: xkb::xkb_mod_mask_t, effective: xkb::xkb_mod_mask_t) -> bool {
        mask != 0 && (effective & mask) == mask
    }
}

#[derive(Debug)]
pub struct XkbState {
    state: NonNull<xkb_state>,
    modifiers: ModifiersState,
    mod_masks: ResolvedModMasks,
}

impl XkbState {
    #[cfg(wayland_platform)]
    pub fn new_wayland(keymap: &XkbKeymap) -> Option<Self> {
        let state = NonNull::new(unsafe { (XKBH.xkb_state_new)(keymap.as_ptr()) })?;
        Some(Self::new_inner(state, keymap))
    }

    #[cfg(x11_platform)]
    pub fn new_x11(xcb: *mut xcb_connection_t, keymap: &XkbKeymap) -> Option<Self> {
        let state = unsafe {
            (XKBXH.xkb_x11_state_new_from_device)(keymap.as_ptr(), xcb, keymap._core_keyboard_id)
        };
        let state = NonNull::new(state)?;
        Some(Self::new_inner(state, keymap))
    }

    fn new_inner(state: NonNull<xkb_state>, keymap: &XkbKeymap) -> Self {
        let modifiers = ModifiersState::default();
        let mod_masks = ResolvedModMasks::from_keymap(keymap);
        let mut this = Self { state, modifiers, mod_masks };
        this.reload_modifiers();
        this
    }

    pub fn get_one_sym_raw(&mut self, keycode: xkb_keycode_t) -> xkb_keysym_t {
        unsafe { (XKBH.xkb_state_key_get_one_sym)(self.state.as_ptr(), keycode) }
    }

    pub fn layout(&mut self, key: xkb_keycode_t) -> xkb_layout_index_t {
        unsafe { (XKBH.xkb_state_key_get_layout)(self.state.as_ptr(), key) }
    }

    #[cfg(x11_platform)]
    pub fn depressed_modifiers(&mut self) -> xkb::xkb_mod_mask_t {
        unsafe {
            (XKBH.xkb_state_serialize_mods)(
                self.state.as_ptr(),
                xkb_state_component::XKB_STATE_MODS_DEPRESSED,
            )
        }
    }

    #[cfg(x11_platform)]
    pub fn latched_modifiers(&mut self) -> xkb::xkb_mod_mask_t {
        unsafe {
            (XKBH.xkb_state_serialize_mods)(
                self.state.as_ptr(),
                xkb_state_component::XKB_STATE_MODS_LATCHED,
            )
        }
    }

    #[cfg(x11_platform)]
    pub fn locked_modifiers(&mut self) -> xkb::xkb_mod_mask_t {
        unsafe {
            (XKBH.xkb_state_serialize_mods)(
                self.state.as_ptr(),
                xkb_state_component::XKB_STATE_MODS_LOCKED,
            )
        }
    }

    pub fn get_utf8_raw(
        &mut self,
        keycode: xkb_keycode_t,
        scratch_buffer: &mut Vec<u8>,
    ) -> Option<SmolStr> {
        make_string_with(scratch_buffer, |ptr, len| unsafe {
            (XKBH.xkb_state_key_get_utf8)(self.state.as_ptr(), keycode, ptr, len)
        })
    }

    pub fn modifiers(&self) -> ModifiersState {
        self.modifiers
    }

    pub fn update_modifiers(
        &mut self,
        mods_depressed: u32,
        mods_latched: u32,
        mods_locked: u32,
        depressed_group: u32,
        latched_group: u32,
        locked_group: u32,
    ) {
        let mask = unsafe {
            (XKBH.xkb_state_update_mask)(
                self.state.as_ptr(),
                mods_depressed,
                mods_latched,
                mods_locked,
                depressed_group,
                latched_group,
                locked_group,
            )
        };

        if mask.contains(xkb_state_component::XKB_STATE_MODS_EFFECTIVE) {
            // Effective value of mods have changed, we need to update our state.
            self.reload_modifiers();
        }
    }

    /// Reload the modifiers.
    fn reload_modifiers(&mut self) {
        let effective = unsafe {
            (XKBH.xkb_state_serialize_mods)(
                self.state.as_ptr(),
                xkb_state_component::XKB_STATE_MODS_EFFECTIVE,
            )
        };
        self.modifiers.ctrl = self.mod_name_is_active(xkb::XKB_MOD_NAME_CTRL);
        self.modifiers.alt = ResolvedModMasks::active(self.mod_masks.alt, effective);
        self.modifiers.shift = self.mod_name_is_active(xkb::XKB_MOD_NAME_SHIFT);
        self.modifiers.caps_lock = self.mod_name_is_active(xkb::XKB_MOD_NAME_CAPS);
        self.modifiers.logo = ResolvedModMasks::active(self.mod_masks.super_mod, effective);
        self.modifiers.hyper = ResolvedModMasks::active(self.mod_masks.hyper, effective);
        self.modifiers.meta = ResolvedModMasks::active(self.mod_masks.meta, effective);
        self.modifiers.num_lock = self.mod_name_is_active(xkb::XKB_MOD_NAME_NUM);
        self.modifiers.scroll_lock = ResolvedModMasks::active(self.mod_masks.scroll_lock, effective);
        self.modifiers.alt_graph = ResolvedModMasks::active(self.mod_masks.alt_graph, effective);
    }

    /// Check if the modifier is active within xkb.
    fn mod_name_is_active(&mut self, name: &[u8]) -> bool {
        unsafe {
            (XKBH.xkb_state_mod_name_is_active)(
                self.state.as_ptr(),
                name.as_ptr() as *const c_char,
                xkb_state_component::XKB_STATE_MODS_EFFECTIVE,
            ) > 0
        }
    }
}

impl Drop for XkbState {
    fn drop(&mut self) {
        unsafe {
            (XKBH.xkb_state_unref)(self.state.as_ptr());
        }
    }
}

/// Represents the current state of the keyboard modifiers
///
/// Each field of this struct represents a modifier and is `true` if this modifier is active.
///
/// For some modifiers, this means that the key is currently pressed, others are toggled
/// (like caps lock).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ModifiersState {
    /// The "control" key
    pub ctrl: bool,
    /// The "alt" key
    pub alt: bool,
    /// The "shift" key
    pub shift: bool,
    /// The "Caps lock" key
    pub caps_lock: bool,
    /// The "logo" key
    ///
    /// Also known as the "windows" key on most keyboards
    pub logo: bool,
    /// The "Num lock" key
    pub num_lock: bool,
    /// The "Scroll lock" key
    pub scroll_lock: bool,
    /// The "AltGraph" (`ISO_Level3_Shift` / `LevelThree` / `Mod5`) modifier
    pub alt_graph: bool,
    /// The XKB virtual `Hyper` modifier (`Mod3` or `Mod4` when distinct from `Super`)
    pub hyper: bool,
    /// The XKB virtual `Meta` modifier when mapped to a bit distinct from `Alt` and `Super`
    pub meta: bool,
}

impl From<ModifiersState> for crate::keyboard::ModifiersState {
    fn from(mods: ModifiersState) -> crate::keyboard::ModifiersState {
        let mut to_mods = crate::keyboard::ModifiersState::empty();
        to_mods.set(crate::keyboard::ModifiersState::SHIFT, mods.shift);
        to_mods.set(crate::keyboard::ModifiersState::CONTROL, mods.ctrl);
        to_mods.set(crate::keyboard::ModifiersState::ALT, mods.alt);
        to_mods.set(crate::keyboard::ModifiersState::SUPER, mods.logo);
        to_mods.set(crate::keyboard::ModifiersState::CAPS_LOCK, mods.caps_lock);
        to_mods.set(crate::keyboard::ModifiersState::NUM_LOCK, mods.num_lock);
        to_mods.set(crate::keyboard::ModifiersState::SCROLL_LOCK, mods.scroll_lock);
        to_mods.set(crate::keyboard::ModifiersState::ALT_GRAPH, mods.alt_graph);
        to_mods.set(crate::keyboard::ModifiersState::HYPER, mods.hyper);
        to_mods.set(crate::keyboard::ModifiersState::XKB_META, mods.meta);
        to_mods
    }
}
