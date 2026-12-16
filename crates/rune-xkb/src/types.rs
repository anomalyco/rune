//! C ABI opaque handles, scalar typedefs, rule names, flags, and enums for `libxkbcommon`.
//!
//! Layout and discriminants match `xkbcommon/xkbcommon.h` and `xkbcommon-dl` 0.4.2 (MIT).

#![allow(non_camel_case_types)]

use core::ffi::{c_char, c_void};
use core::marker::{PhantomData, PhantomPinned};
use core::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign, BitXor, BitXorAssign};
use core::ptr;

/// Standard Shift modifier name (NUL-terminated).
pub const XKB_MOD_NAME_SHIFT: &[u8] = b"Shift\0";
/// Standard Caps Lock modifier name (NUL-terminated).
pub const XKB_MOD_NAME_CAPS: &[u8] = b"Lock\0";
/// Standard Control modifier name (NUL-terminated).
pub const XKB_MOD_NAME_CTRL: &[u8] = b"Control\0";
/// Standard Alt (`Mod1`) modifier name (NUL-terminated).
pub const XKB_MOD_NAME_ALT: &[u8] = b"Mod1\0";
/// Standard Num Lock (`Mod2`) modifier name (NUL-terminated).
pub const XKB_MOD_NAME_NUM: &[u8] = b"Mod2\0";
/// Standard Logo / Super (`Mod4`) modifier name (NUL-terminated).
pub const XKB_MOD_NAME_LOGO: &[u8] = b"Mod4\0";

/// Standard Caps Lock LED name (NUL-terminated).
pub const XKB_LED_NAME_CAPS: &[u8] = b"Caps Lock\0";
/// Standard Num Lock LED name (NUL-terminated).
pub const XKB_LED_NAME_NUM: &[u8] = b"Num Lock\0";
/// Standard Scroll Lock LED name (NUL-terminated).
pub const XKB_LED_NAME_SCROLL: &[u8] = b"Scroll Lock\0";

/// Opaque `struct xkb_context` handle (`!Send + !Sync`: refcounts are non-atomic).
#[repr(C)]
pub struct xkb_context {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Opaque `struct xkb_keymap` handle (`!Send + !Sync`: refcounts are non-atomic).
#[repr(C)]
pub struct xkb_keymap {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Opaque `struct xkb_state` handle (`!Send + !Sync`: refcounts are non-atomic).
#[repr(C)]
pub struct xkb_state {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Number representing a physical key on a keyboard.
pub type xkb_keycode_t = u32;
/// Number representing a keyboard symbol (keysym).
pub type xkb_keysym_t = u32;
/// Index of a keyboard layout (group).
pub type xkb_layout_index_t = u32;
/// Bitmask of keyboard layouts.
pub type xkb_layout_mask_t = u32;
/// Index of a shift level within a layout.
pub type xkb_level_index_t = u32;
/// Index of a modifier.
pub type xkb_mod_index_t = u32;
/// Bitmask of modifiers.
pub type xkb_mod_mask_t = u32;
/// Index of a keyboard LED.
pub type xkb_led_index_t = u32;
/// Bitmask of keyboard LEDs.
pub type xkb_led_mask_t = u32;
/// Callback invoked by `xkb_keymap_key_for_each`.
pub type xkb_keymap_key_iter_t =
    Option<extern "C" fn(*mut xkb_keymap, xkb_keycode_t, *mut c_void)>;

/// Sentinel indicating an invalid keycode.
pub const XKB_KEYCODE_INVALID: xkb_keycode_t = 0xffff_ffff;
/// Sentinel indicating an invalid layout index.
pub const XKB_LAYOUT_INVALID: xkb_layout_index_t = 0xffff_ffff;
/// Sentinel indicating an invalid shift level index.
pub const XKB_LEVEL_INVALID: xkb_level_index_t = 0xffff_ffff;
/// Sentinel indicating an invalid modifier index.
pub const XKB_MOD_INVALID: xkb_mod_index_t = 0xffff_ffff;
/// Sentinel indicating an invalid LED index.
pub const XKB_LED_INVALID: xkb_led_index_t = 0xffff_ffff;
/// Maximum valid keycode value.
pub const XKB_KEYCODE_MAX: xkb_keycode_t = 0xffff_fffe;

/// RMLVO names used to compile a keymap from rules.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct xkb_rule_names {
    /// Rules file to use (or null for default).
    pub rules: *const c_char,
    /// Keyboard model name (or null for default).
    pub model: *const c_char,
    /// Comma-separated list of layouts (or null for default).
    pub layout: *const c_char,
    /// Comma-separated list of layout variants (or null for default).
    pub variant: *const c_char,
    /// Comma-separated list of options (or null for default).
    pub options: *const c_char,
}

impl Default for xkb_rule_names {
    #[inline]
    fn default() -> Self {
        Self {
            rules: ptr::null(),
            model: ptr::null(),
            layout: ptr::null(),
            variant: ptr::null(),
            options: ptr::null(),
        }
    }
}

/// Flags affecting `xkb_keysym_from_name`.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum xkb_keysym_flags {
    /// Do not apply any flags.
    XKB_KEYSYM_NO_FLAGS = 0,
    /// Match keysym names case-insensitively.
    XKB_KEYSYM_CASE_INSENSITIVE = 1,
}

/// Flags affecting `xkb_context_new`.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum xkb_context_flags {
    /// Do not apply any context flags.
    XKB_CONTEXT_NO_FLAGS = 0,
    /// Create this context with an empty include path.
    XKB_CONTEXT_NO_DEFAULT_INCLUDES = 1,
    /// Do not read default RMLVO names from the environment.
    XKB_CONTEXT_NO_ENVIRONMENT_NAMES = 1 << 1,
}

/// Logging severity thresholds for `xkb_context`.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum xkb_log_level {
    /// Log critical internal errors only.
    XKB_LOG_LEVEL_CRITICAL = 10,
    /// Log all errors.
    XKB_LOG_LEVEL_ERROR = 20,
    /// Log warnings and errors.
    XKB_LOG_LEVEL_WARNING = 30,
    /// Log information, warnings, and errors.
    XKB_LOG_LEVEL_INFO = 40,
    /// Log everything.
    XKB_LOG_LEVEL_DEBUG = 50,
}

/// Flags affecting keymap compilation.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum xkb_keymap_compile_flags {
    /// Do not apply any flags.
    XKB_KEYMAP_COMPILE_NO_FLAGS = 0,
}

/// Serialized keymap format.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum xkb_keymap_format {
    /// Request the original format (cannot be used when creating a keymap).
    XKB_KEYMAP_USE_ORIGINAL_FORMAT = 0,
    /// Classic XKB text format, as produced by `xkbcomp -xkb`.
    XKB_KEYMAP_FORMAT_TEXT_V1 = 1,
}

/// Key press/release direction for `xkb_state_update_key`.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum xkb_key_direction {
    /// The key was released.
    XKB_KEY_UP = 0,
    /// The key was pressed.
    XKB_KEY_DOWN = 1,
}

/// Modifier, layout, and LED components of an `xkb_state`.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct xkb_state_component(u32);

impl xkb_state_component {
    /// Depressed modifiers (physically held).
    pub const XKB_STATE_MODS_DEPRESSED: Self = Self(1);
    /// Latched modifiers (cleared after the next non-modifier key press).
    pub const XKB_STATE_MODS_LATCHED: Self = Self(1 << 1);
    /// Locked modifiers (toggled off by pressing the locking key again).
    pub const XKB_STATE_MODS_LOCKED: Self = Self(1 << 2);
    /// Effective modifiers (combined depressed, latched, and locked modifiers).
    pub const XKB_STATE_MODS_EFFECTIVE: Self = Self(1 << 3);
    /// Depressed layout (physically held).
    pub const XKB_STATE_LAYOUT_DEPRESSED: Self = Self(1 << 4);
    /// Latched layout (cleared after the next non-modifier key press).
    pub const XKB_STATE_LAYOUT_LATCHED: Self = Self(1 << 5);
    /// Locked layout (toggled off by pressing the locking key again).
    pub const XKB_STATE_LAYOUT_LOCKED: Self = Self(1 << 6);
    /// Effective layout (combined depressed, latched, and locked layout).
    pub const XKB_STATE_LAYOUT_EFFECTIVE: Self = Self(1 << 7);
    /// LEDs derived from the other state components.
    pub const XKB_STATE_LEDS: Self = Self(1 << 8);

    const ALL_BITS: u32 = 0x1ff;

    /// Returns an empty component mask.
    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Returns a mask with all known state components set.
    #[inline]
    pub const fn all() -> Self {
        Self(Self::ALL_BITS)
    }

    /// Creates a mask from raw bits, truncating unknown flags.
    #[inline]
    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & Self::ALL_BITS)
    }

    /// Creates a mask from raw bits, preserving all bits unchanged.
    #[inline]
    pub const fn from_bits_retain(bits: u32) -> Self {
        Self(bits)
    }

    /// Returns the raw underlying `u32` bitmask.
    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Returns `true` if no bits are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if every bit set in `other` is also set in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if `self` and `other` share at least one set bit.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Returns the bitwise union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the bitwise intersection of `self` and `other`.
    #[inline]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

impl BitOr for xkb_state_component {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for xkb_state_component {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for xkb_state_component {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for xkb_state_component {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

impl BitXor for xkb_state_component {
    type Output = Self;
    #[inline]
    fn bitxor(self, rhs: Self) -> Self {
        Self(self.0 ^ rhs.0)
    }
}

impl BitXorAssign for xkb_state_component {
    #[inline]
    fn bitxor_assign(&mut self, rhs: Self) {
        self.0 ^= rhs.0;
    }
}
