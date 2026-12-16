// SPDX-License-Identifier: MIT
//
// Audited X11/XKB keysym constants and `Keysym` conversion helpers.
//
// Attribution (MIT/X11):
// - Keysym values originate from X11 `keysymdef.h` / `XF86keysym.h` / `Sunkeysym.h`
//   and `libxkbcommon`'s `xkbcommon/xkbcommon-keysyms.h` (Copyright The Open Group /
//   X.Org contributors, MIT/X11 License).
// - Constant names (`BackSpace`, `XF86_Back`, `_3270_Enter`, `SUN_AudioMute`, etc.)
//   and `Keysym` helper semantics match `xkeysym` 0.2.1 (Copyright 2022-2023 John Nunley,
//   MIT OR Apache-2.0 OR Zlib), re-exported by `xkbcommon-dl` 0.4.2 as `keysyms`.
// - `Keysym::key_char` and `Keysym::from_char` match `libxkbcommon`'s `src/keysym-utf.c`
//   (public domain).

//! Audited X11 keysym constants used by Rune, plus the `Keysym` newtype and Unicode mapping.
//!
//! Contains the 220 keysym constants referenced across `rune-window` and `rune`, plus 4 sentinel /
//! range-bound constants (`NoSymbol`, `VoidSymbol`, `ISO_Lock`, `ISO_Level5_Lock`) used by
//! [`Keysym`] classification helpers.

#![allow(non_upper_case_globals)]

use core::fmt;

use crate::keysym_utf::KEYSYMTAB;
use crate::types::xkb_keysym_t;

/// Raw numeric keyboard symbol (`xkb_keysym_t`).
pub type RawKeysym = xkb_keysym_t;

/// The empty keyboard symbol (`NoSymbol`, `0`).
pub const NO_SYMBOL: Keysym = Keysym::NO_SYMBOL;

/// Typed wrapper around an X11/XKB keysym (`xkb_keysym_t`).
#[repr(transparent)]
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Keysym(RawKeysym);

impl fmt::Debug for Keysym {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Keysym({:#x})", self.0)
    }
}

impl Keysym {
    /// The empty keyboard symbol (`0`).
    pub const NO_SYMBOL: Self = Self(NoSymbol);

    /// Wraps a raw XKB keysym value.
    #[inline]
    pub const fn new(raw: RawKeysym) -> Self {
        Self(raw)
    }

    /// Returns the underlying raw keysym value.
    #[inline]
    pub const fn raw(self) -> RawKeysym {
        self.0
    }

    /// Returns `true` if this keysym is a keypad key (`KP_Space..=KP_Equal`).
    #[inline]
    pub const fn is_keypad_key(self) -> bool {
        matches!(self.0, KP_Space..=KP_Equal)
    }

    /// Returns `true` if this keysym lies in the private keypad range (`0x1100_0000..=0x1100_ffff`).
    #[inline]
    pub const fn is_private_keypad_key(self) -> bool {
        matches!(self.0, 0x1100_0000..=0x1100_ffff)
    }

    /// Returns `true` if this keysym is a cursor key (`Home..=Select`).
    #[inline]
    pub const fn is_cursor_key(self) -> bool {
        matches!(self.0, Home..=Select)
    }

    /// Returns `true` if this keysym is a keypad PF key (`KP_F1..=KP_F4`).
    #[inline]
    pub const fn is_pf_key(self) -> bool {
        matches!(self.0, KP_F1..=KP_F4)
    }

    /// Returns `true` if this keysym is a function key (`F1..=F35`).
    #[inline]
    pub const fn is_function_key(self) -> bool {
        matches!(self.0, F1..=F35)
    }

    /// Returns `true` if this keysym is a miscellaneous function key (`Select..=Break`).
    #[inline]
    pub const fn is_misc_function_key(self) -> bool {
        matches!(self.0, Select..=Break)
    }

    /// Returns `true` if this keysym is a modifier key.
    #[inline]
    pub const fn is_modifier_key(self) -> bool {
        matches!(
            self.0,
            Shift_L..=Hyper_R | ISO_Lock..=ISO_Level5_Lock | Mode_switch | Num_Lock
        )
    }

    /// Translates this keysym to its Unicode scalar value, matching `xkb_keysym_to_utf32`.
    pub fn key_char(self) -> Option<char> {
        let keysym = self.0;

        // Latin-1 characters map 1:1.
        if matches!(keysym, 0x0020..=0x007e | 0x00a0..=0x00ff) {
            return char::from_u32(keysym);
        }

        // Historic X11 keypad space encoding.
        if keysym == KP_Space {
            return Some(' ');
        }

        // Special ASCII control and keypad keysyms.
        if matches!(
            keysym,
            BackSpace..=Clear
                | KP_Multiply..=KP_9
                | Return
                | Escape
                | Delete
                | KP_Tab
                | KP_Enter
                | KP_Equal
        ) {
            return char::from_u32(keysym & 0x7f);
        }

        // Directly encoded Unicode scalar values (`char::from_u32` rejects surrogates).
        if matches!(keysym, 0x0100_0000..=0x0110_ffff) {
            return char::from_u32(keysym - 0x0100_0000);
        }

        // Legacy X11 keysyms (all fit in `u16`, sorted ascending).
        let sym16 = u16::try_from(keysym).ok()?;
        let idx = KEYSYMTAB.binary_search_by_key(&sym16, |&(k, _)| k).ok()?;
        char::from_u32(u32::from(KEYSYMTAB[idx].1))
    }

    /// Converts a Unicode scalar value to a keysym, matching `xkb_utf32_to_keysym`.
    pub fn from_char(ch: char) -> Self {
        let ucs = u32::from(ch);

        // Latin-1 characters map 1:1.
        if matches!(ucs, 0x0020..=0x007e | 0x00a0..=0x00ff) {
            return Self(ucs);
        }

        // Control characters encoded in the 0xff00 block.
        if matches!(ucs, 0x08..=0x0b | 0x0d | 0x1b) {
            return Self(ucs | 0xff00);
        }
        if ucs == 0x7f {
            return Self(Delete);
        }

        // Unicode noncharacters have no keysym representation.
        if matches!(ucs, 0xfdd0..=0xfdef) || (ucs & 0xfffe) == 0xfffe {
            return Self::NO_SYMBOL;
        }

        // Prefer legacy X11 keysyms over direct Unicode encoding.
        if let Ok(ucs16) = u16::try_from(ucs) {
            if let Some(&(sym, _)) = KEYSYMTAB.iter().find(|&&(_, u)| u == ucs16) {
                return Self(u32::from(sym));
            }
        }

        Self(ucs | 0x0100_0000)
    }
}

impl From<RawKeysym> for Keysym {
    #[inline]
    fn from(raw: RawKeysym) -> Self {
        Self(raw)
    }
}

impl From<Keysym> for RawKeysym {
    #[inline]
    fn from(keysym: Keysym) -> Self {
        keysym.0
    }
}

// Audited keysym constants (sorted by numeric value; verified against xkeysym 0.2.1).
pub const NoSymbol: xkb_keysym_t = 0x0000;
pub const space: xkb_keysym_t = 0x0020;
pub const _3270_EraseEOF: xkb_keysym_t = 0xfd06;
pub const _3270_Attn: xkb_keysym_t = 0xfd0e;
pub const _3270_Play: xkb_keysym_t = 0xfd16;
pub const _3270_ExSelect: xkb_keysym_t = 0xfd1b;
pub const _3270_CursorSelect: xkb_keysym_t = 0xfd1c;
pub const _3270_PrintScreen: xkb_keysym_t = 0xfd1d;
pub const _3270_Enter: xkb_keysym_t = 0xfd1e;
pub const ISO_Lock: xkb_keysym_t = 0xfe01;
pub const ISO_Level3_Shift: xkb_keysym_t = 0xfe03;
pub const ISO_Level3_Latch: xkb_keysym_t = 0xfe04;
pub const ISO_Level3_Lock: xkb_keysym_t = 0xfe05;
pub const ISO_Next_Group: xkb_keysym_t = 0xfe08;
pub const ISO_Prev_Group: xkb_keysym_t = 0xfe0a;
pub const ISO_First_Group: xkb_keysym_t = 0xfe0c;
pub const ISO_Last_Group: xkb_keysym_t = 0xfe0e;
pub const ISO_Level5_Lock: xkb_keysym_t = 0xfe13;
pub const ISO_Left_Tab: xkb_keysym_t = 0xfe20;
pub const ISO_Enter: xkb_keysym_t = 0xfe34;
pub const dead_acute: xkb_keysym_t = 0xfe51;
pub const dead_cedilla: xkb_keysym_t = 0xfe5b;
pub const BackSpace: xkb_keysym_t = 0xff08;
pub const Tab: xkb_keysym_t = 0xff09;
pub const Clear: xkb_keysym_t = 0xff0b;
pub const Return: xkb_keysym_t = 0xff0d;
pub const Pause: xkb_keysym_t = 0xff13;
pub const Scroll_Lock: xkb_keysym_t = 0xff14;
pub const Sys_Req: xkb_keysym_t = 0xff15;
pub const Escape: xkb_keysym_t = 0xff1b;
pub const Multi_key: xkb_keysym_t = 0xff20;
pub const Kanji: xkb_keysym_t = 0xff21;
pub const Muhenkan: xkb_keysym_t = 0xff22;
pub const Henkan_Mode: xkb_keysym_t = 0xff23;
pub const Romaji: xkb_keysym_t = 0xff24;
pub const Hiragana: xkb_keysym_t = 0xff25;
pub const Hiragana_Katakana: xkb_keysym_t = 0xff27;
pub const Zenkaku: xkb_keysym_t = 0xff28;
pub const Hankaku: xkb_keysym_t = 0xff29;
pub const Zenkaku_Hankaku: xkb_keysym_t = 0xff2a;
pub const Kana_Lock: xkb_keysym_t = 0xff2d;
pub const Kana_Shift: xkb_keysym_t = 0xff2e;
pub const Eisu_Shift: xkb_keysym_t = 0xff2f;
pub const Eisu_toggle: xkb_keysym_t = 0xff30;
pub const Codeinput: xkb_keysym_t = 0xff37;
pub const SingleCandidate: xkb_keysym_t = 0xff3c;
pub const MultipleCandidate: xkb_keysym_t = 0xff3d;
pub const PreviousCandidate: xkb_keysym_t = 0xff3e;
pub const Home: xkb_keysym_t = 0xff50;
pub const Left: xkb_keysym_t = 0xff51;
pub const Up: xkb_keysym_t = 0xff52;
pub const Right: xkb_keysym_t = 0xff53;
pub const Down: xkb_keysym_t = 0xff54;
pub const Page_Up: xkb_keysym_t = 0xff55;
pub const Page_Down: xkb_keysym_t = 0xff56;
pub const End: xkb_keysym_t = 0xff57;
pub const Select: xkb_keysym_t = 0xff60;
pub const Print: xkb_keysym_t = 0xff61;
pub const Execute: xkb_keysym_t = 0xff62;
pub const Insert: xkb_keysym_t = 0xff63;
pub const Undo: xkb_keysym_t = 0xff65;
pub const Redo: xkb_keysym_t = 0xff66;
pub const Menu: xkb_keysym_t = 0xff67;
pub const Find: xkb_keysym_t = 0xff68;
pub const Cancel: xkb_keysym_t = 0xff69;
pub const Help: xkb_keysym_t = 0xff6a;
pub const Break: xkb_keysym_t = 0xff6b;
pub const Mode_switch: xkb_keysym_t = 0xff7e;
pub const Num_Lock: xkb_keysym_t = 0xff7f;
pub const KP_Space: xkb_keysym_t = 0xff80;
pub const KP_Tab: xkb_keysym_t = 0xff89;
pub const KP_Enter: xkb_keysym_t = 0xff8d;
pub const KP_F1: xkb_keysym_t = 0xff91;
pub const KP_F2: xkb_keysym_t = 0xff92;
pub const KP_F3: xkb_keysym_t = 0xff93;
pub const KP_F4: xkb_keysym_t = 0xff94;
pub const KP_Home: xkb_keysym_t = 0xff95;
pub const KP_Left: xkb_keysym_t = 0xff96;
pub const KP_Up: xkb_keysym_t = 0xff97;
pub const KP_Right: xkb_keysym_t = 0xff98;
pub const KP_Down: xkb_keysym_t = 0xff99;
pub const KP_Page_Up: xkb_keysym_t = 0xff9a;
pub const KP_Page_Down: xkb_keysym_t = 0xff9b;
pub const KP_End: xkb_keysym_t = 0xff9c;
pub const KP_Begin: xkb_keysym_t = 0xff9d;
pub const KP_Insert: xkb_keysym_t = 0xff9e;
pub const KP_Delete: xkb_keysym_t = 0xff9f;
pub const KP_Multiply: xkb_keysym_t = 0xffaa;
pub const KP_Add: xkb_keysym_t = 0xffab;
pub const KP_Separator: xkb_keysym_t = 0xffac;
pub const KP_Subtract: xkb_keysym_t = 0xffad;
pub const KP_Decimal: xkb_keysym_t = 0xffae;
pub const KP_Divide: xkb_keysym_t = 0xffaf;
pub const KP_0: xkb_keysym_t = 0xffb0;
pub const KP_1: xkb_keysym_t = 0xffb1;
pub const KP_2: xkb_keysym_t = 0xffb2;
pub const KP_3: xkb_keysym_t = 0xffb3;
pub const KP_4: xkb_keysym_t = 0xffb4;
pub const KP_5: xkb_keysym_t = 0xffb5;
pub const KP_6: xkb_keysym_t = 0xffb6;
pub const KP_7: xkb_keysym_t = 0xffb7;
pub const KP_8: xkb_keysym_t = 0xffb8;
pub const KP_9: xkb_keysym_t = 0xffb9;
pub const KP_Equal: xkb_keysym_t = 0xffbd;
pub const F1: xkb_keysym_t = 0xffbe;
pub const F2: xkb_keysym_t = 0xffbf;
pub const F3: xkb_keysym_t = 0xffc0;
pub const F4: xkb_keysym_t = 0xffc1;
pub const F5: xkb_keysym_t = 0xffc2;
pub const F6: xkb_keysym_t = 0xffc3;
pub const F7: xkb_keysym_t = 0xffc4;
pub const F8: xkb_keysym_t = 0xffc5;
pub const F9: xkb_keysym_t = 0xffc6;
pub const F10: xkb_keysym_t = 0xffc7;
pub const F11: xkb_keysym_t = 0xffc8;
pub const F12: xkb_keysym_t = 0xffc9;
pub const F13: xkb_keysym_t = 0xffca;
pub const F14: xkb_keysym_t = 0xffcb;
pub const F15: xkb_keysym_t = 0xffcc;
pub const F16: xkb_keysym_t = 0xffcd;
pub const F17: xkb_keysym_t = 0xffce;
pub const F18: xkb_keysym_t = 0xffcf;
pub const F19: xkb_keysym_t = 0xffd0;
pub const F20: xkb_keysym_t = 0xffd1;
pub const F21: xkb_keysym_t = 0xffd2;
pub const F22: xkb_keysym_t = 0xffd3;
pub const F23: xkb_keysym_t = 0xffd4;
pub const F24: xkb_keysym_t = 0xffd5;
pub const F25: xkb_keysym_t = 0xffd6;
pub const F26: xkb_keysym_t = 0xffd7;
pub const F27: xkb_keysym_t = 0xffd8;
pub const F28: xkb_keysym_t = 0xffd9;
pub const F29: xkb_keysym_t = 0xffda;
pub const F30: xkb_keysym_t = 0xffdb;
pub const F31: xkb_keysym_t = 0xffdc;
pub const F32: xkb_keysym_t = 0xffdd;
pub const F33: xkb_keysym_t = 0xffde;
pub const F34: xkb_keysym_t = 0xffdf;
pub const F35: xkb_keysym_t = 0xffe0;
pub const Shift_L: xkb_keysym_t = 0xffe1;
pub const Shift_R: xkb_keysym_t = 0xffe2;
pub const Control_L: xkb_keysym_t = 0xffe3;
pub const Control_R: xkb_keysym_t = 0xffe4;
pub const Caps_Lock: xkb_keysym_t = 0xffe5;
pub const Meta_L: xkb_keysym_t = 0xffe7;
pub const Meta_R: xkb_keysym_t = 0xffe8;
pub const Alt_L: xkb_keysym_t = 0xffe9;
pub const Alt_R: xkb_keysym_t = 0xffea;
pub const Super_L: xkb_keysym_t = 0xffeb;
pub const Super_R: xkb_keysym_t = 0xffec;
pub const Hyper_L: xkb_keysym_t = 0xffed;
pub const Hyper_R: xkb_keysym_t = 0xffee;
pub const Delete: xkb_keysym_t = 0xffff;
pub const VoidSymbol: xkb_keysym_t = 0x00ff_ffff;
pub const SUN_Copy: xkb_keysym_t = 0x1005_ff72;
pub const SUN_Open: xkb_keysym_t = 0x1005_ff73;
pub const SUN_Paste: xkb_keysym_t = 0x1005_ff74;
pub const SUN_Cut: xkb_keysym_t = 0x1005_ff75;
pub const SUN_AudioLowerVolume: xkb_keysym_t = 0x1005_ff77;
pub const SUN_AudioMute: xkb_keysym_t = 0x1005_ff78;
pub const SUN_AudioRaiseVolume: xkb_keysym_t = 0x1005_ff79;
pub const SUN_VideoLowerBrightness: xkb_keysym_t = 0x1005_ff7b;
pub const SUN_VideoRaiseBrightness: xkb_keysym_t = 0x1005_ff7c;
pub const XF86_Next_VMode: xkb_keysym_t = 0x1008_fe22;
pub const XF86_MonBrightnessUp: xkb_keysym_t = 0x1008_ff02;
pub const XF86_MonBrightnessDown: xkb_keysym_t = 0x1008_ff03;
pub const XF86_Standby: xkb_keysym_t = 0x1008_ff10;
pub const XF86_AudioLowerVolume: xkb_keysym_t = 0x1008_ff11;
pub const XF86_AudioMute: xkb_keysym_t = 0x1008_ff12;
pub const XF86_AudioRaiseVolume: xkb_keysym_t = 0x1008_ff13;
pub const XF86_AudioPlay: xkb_keysym_t = 0x1008_ff14;
pub const XF86_AudioStop: xkb_keysym_t = 0x1008_ff15;
pub const XF86_AudioPrev: xkb_keysym_t = 0x1008_ff16;
pub const XF86_AudioNext: xkb_keysym_t = 0x1008_ff17;
pub const XF86_HomePage: xkb_keysym_t = 0x1008_ff18;
pub const XF86_Mail: xkb_keysym_t = 0x1008_ff19;
pub const XF86_Search: xkb_keysym_t = 0x1008_ff1b;
pub const XF86_AudioRecord: xkb_keysym_t = 0x1008_ff1c;
pub const XF86_Calculator: xkb_keysym_t = 0x1008_ff1d;
pub const XF86_Calendar: xkb_keysym_t = 0x1008_ff20;
pub const XF86_PowerDown: xkb_keysym_t = 0x1008_ff21;
pub const XF86_Back: xkb_keysym_t = 0x1008_ff26;
pub const XF86_Forward: xkb_keysym_t = 0x1008_ff27;
pub const XF86_Refresh: xkb_keysym_t = 0x1008_ff29;
pub const XF86_PowerOff: xkb_keysym_t = 0x1008_ff2a;
pub const XF86_WakeUp: xkb_keysym_t = 0x1008_ff2b;
pub const XF86_Eject: xkb_keysym_t = 0x1008_ff2c;
pub const XF86_ScreenSaver: xkb_keysym_t = 0x1008_ff2d;
pub const XF86_WWW: xkb_keysym_t = 0x1008_ff2e;
pub const XF86_Sleep: xkb_keysym_t = 0x1008_ff2f;
pub const XF86_Favorites: xkb_keysym_t = 0x1008_ff30;
pub const XF86_AudioPause: xkb_keysym_t = 0x1008_ff31;
pub const XF86_MyComputer: xkb_keysym_t = 0x1008_ff33;
pub const XF86_AudioRewind: xkb_keysym_t = 0x1008_ff3e;
pub const XF86_Calculater: xkb_keysym_t = 0x1008_ff54;
pub const XF86_Close: xkb_keysym_t = 0x1008_ff56;
pub const XF86_Copy: xkb_keysym_t = 0x1008_ff57;
pub const XF86_Cut: xkb_keysym_t = 0x1008_ff58;
pub const XF86_Excel: xkb_keysym_t = 0x1008_ff5c;
pub const XF86_LogOff: xkb_keysym_t = 0x1008_ff61;
pub const XF86_MySites: xkb_keysym_t = 0x1008_ff67;
pub const XF86_New: xkb_keysym_t = 0x1008_ff68;
pub const XF86_Open: xkb_keysym_t = 0x1008_ff6b;
pub const XF86_Paste: xkb_keysym_t = 0x1008_ff6d;
pub const XF86_Phone: xkb_keysym_t = 0x1008_ff6e;
pub const XF86_Reply: xkb_keysym_t = 0x1008_ff72;
pub const XF86_Reload: xkb_keysym_t = 0x1008_ff73;
pub const XF86_Save: xkb_keysym_t = 0x1008_ff77;
pub const XF86_Send: xkb_keysym_t = 0x1008_ff7b;
pub const XF86_Spell: xkb_keysym_t = 0x1008_ff7c;
pub const XF86_SplitScreen: xkb_keysym_t = 0x1008_ff7d;
pub const XF86_Video: xkb_keysym_t = 0x1008_ff87;
pub const XF86_Word: xkb_keysym_t = 0x1008_ff89;
pub const XF86_ZoomIn: xkb_keysym_t = 0x1008_ff8b;
pub const XF86_ZoomOut: xkb_keysym_t = 0x1008_ff8c;
pub const XF86_WebCam: xkb_keysym_t = 0x1008_ff8f;
pub const XF86_MailForward: xkb_keysym_t = 0x1008_ff90;
pub const XF86_Music: xkb_keysym_t = 0x1008_ff92;
pub const XF86_AudioForward: xkb_keysym_t = 0x1008_ff97;
pub const XF86_AudioRandomPlay: xkb_keysym_t = 0x1008_ff99;
pub const XF86_Subtitle: xkb_keysym_t = 0x1008_ff9a;
pub const XF86_AudioCycleTrack: xkb_keysym_t = 0x1008_ff9b;
pub const XF86_Suspend: xkb_keysym_t = 0x1008_ffa7;
pub const XF86_Hibernate: xkb_keysym_t = 0x1008_ffa8;
