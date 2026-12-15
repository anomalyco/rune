//! XKB keymap wrapper (`libc::mmap` on Wayland, `libxkbcommon-x11` on X11) and keysym mapping.

#![allow(unsafe_code)]

use std::ops::Deref;
#[cfg(feature = "wayland")]
use std::os::fd::{AsRawFd, OwnedFd};
use std::ptr::{self, NonNull};

#[cfg(feature = "wayland")]
use xkbcommon_dl as xkb;
use xkbcommon_dl::{
    keysyms, xkb_keycode_t, xkb_keymap, xkb_keymap_compile_flags, xkb_keysym_t, xkb_layout_index_t,
};

use crate::keyboard::{Key, KeyLocation, NamedKey, NativeKey};

#[cfg(feature = "x11")]
use super::xkbxh;
use super::{XkbContext, xkbh};

#[derive(Debug)]
pub(crate) struct XkbKeymap {
    keymap: NonNull<xkb_keymap>,
    #[cfg(feature = "x11")]
    pub(crate) core_keyboard_id: i32,
}

impl XkbKeymap {
    #[cfg(feature = "wayland")]
    pub(crate) fn from_fd(context: &XkbContext, fd: OwnedFd, size: usize) -> Option<Self> {
        if size == 0 || size > isize::MAX as usize {
            return None;
        }
        // Validate backing file length with fstat(2) so a short fd never causes SIGBUS during read.
        let mut st: libc::stat = {
            // SAFETY: `libc::stat` is a plain C struct safe to zero-initialize.
            unsafe { std::mem::zeroed() }
        };
        // SAFETY: `fd` is a valid open file descriptor and `st` is writable.
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
            return None;
        }
        if st.st_size < 0 || (st.st_size as u64) < (size as u64) {
            return None;
        }
        // SAFETY: `fd` has at least `size` backing bytes; mapped read-only with `MAP_PRIVATE`
        // and unmapped immediately after `xkb_keymap_new_from_buffer` parses it.
        let map_ptr = unsafe {
            libc::mmap(ptr::null_mut(), size, libc::PROT_READ, libc::MAP_PRIVATE, fd.as_raw_fd(), 0)
        };
        if map_ptr == libc::MAP_FAILED {
            return None;
        }
        // Strip trailing NUL if present so `xkb_keymap_new_from_buffer` accepts both NUL-terminated
        // and exact-length Wayland keymaps safely.
        // SAFETY: `map_ptr` points to `size` readable mapped bytes.
        let bytes = unsafe { std::slice::from_raw_parts(map_ptr.cast::<u8>(), size) };
        let len = bytes.iter().position(|&b| b == 0).unwrap_or(size);
        // SAFETY: `context` is valid and `(map_ptr, len)` is readable for the duration of this call.
        let raw = unsafe {
            (xkbh().xkb_keymap_new_from_buffer)(
                context.as_ptr(),
                map_ptr.cast(),
                len,
                xkb::xkb_keymap_format::XKB_KEYMAP_FORMAT_TEXT_V1,
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            )
        };
        // SAFETY: `map_ptr` was returned by `libc::mmap` with length `size`.
        unsafe { libc::munmap(map_ptr, size) };
        let keymap = NonNull::new(raw)?;
        Some(Self {
            keymap,
            #[cfg(feature = "x11")]
            core_keyboard_id: 0,
        })
    }

    #[cfg(feature = "x11")]
    pub(crate) fn from_x11_keymap(
        context: &XkbContext,
        xcb: *mut std::ffi::c_void,
        core_keyboard_id: i32,
    ) -> Option<Self> {
        // SAFETY: `context` and `xcb` are live pointers.
        let raw = unsafe {
            (xkbxh().xkb_x11_keymap_new_from_device)(
                context.as_ptr(),
                xcb.cast(),
                core_keyboard_id,
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            )
        };
        Some(Self { keymap: NonNull::new(raw)?, core_keyboard_id })
    }

    pub(crate) fn first_keysym_by_level(
        &mut self,
        layout: xkb_layout_index_t,
        keycode: xkb_keycode_t,
    ) -> xkb_keysym_t {
        let mut syms = ptr::null();
        // SAFETY: `self.keymap` is live and `syms` receives a borrowed libxkbcommon pointer.
        let count = unsafe {
            (xkbh().xkb_keymap_key_get_syms_by_level)(
                self.keymap.as_ptr(),
                keycode,
                layout,
                0,
                &mut syms,
            )
        };
        if count > 0 && !syms.is_null() {
            // SAFETY: `count > 0` guarantees at least one `xkb_keysym_t` at `syms`.
            unsafe { *syms }
        } else {
            0
        }
    }

    #[cfg(feature = "wayland")]
    pub(crate) fn key_repeats(&mut self, keycode: xkb_keycode_t) -> bool {
        // SAFETY: `self.keymap` is a valid live `xkb_keymap`.
        unsafe { (xkbh().xkb_keymap_key_repeats)(self.keymap.as_ptr(), keycode) == 1 }
    }
}

impl Deref for XkbKeymap {
    type Target = NonNull<xkb_keymap>;
    fn deref(&self) -> &Self::Target {
        &self.keymap
    }
}

impl Drop for XkbKeymap {
    fn drop(&mut self) {
        // SAFETY: `self.keymap` is uniquely owned by `XkbKeymap` and unreffed once on drop.
        unsafe { (xkbh().xkb_keymap_unref)(self.keymap.as_ptr()) };
    }
}

/// Maps an XKB keysym to a logical [`Key`], including `Meta_L`/`Meta_R -> NamedKey::Meta`.
pub(crate) fn keysym_to_key(keysym: u32) -> Key {
    Key::Named(match keysym {
        keysyms::BackSpace => NamedKey::Backspace,
        keysyms::Tab | keysyms::KP_Tab | keysyms::ISO_Left_Tab => NamedKey::Tab,
        keysyms::Clear => NamedKey::Clear,
        keysyms::Return | keysyms::KP_Enter | keysyms::ISO_Enter | keysyms::_3270_Enter => {
            NamedKey::Enter
        }
        keysyms::Pause | keysyms::Break => NamedKey::Pause,
        keysyms::Scroll_Lock => NamedKey::ScrollLock,
        keysyms::Sys_Req | keysyms::Print | keysyms::_3270_PrintScreen => NamedKey::PrintScreen,
        keysyms::Escape => NamedKey::Escape,
        keysyms::Delete | keysyms::KP_Delete => NamedKey::Delete,

        keysyms::Multi_key => NamedKey::Compose,
        keysyms::Codeinput => NamedKey::CodeInput,
        keysyms::SingleCandidate => NamedKey::SingleCandidate,
        keysyms::MultipleCandidate => NamedKey::AllCandidates,
        keysyms::PreviousCandidate => NamedKey::PreviousCandidate,

        keysyms::Kanji => NamedKey::KanjiMode,
        keysyms::Muhenkan => NamedKey::NonConvert,
        keysyms::Henkan_Mode => NamedKey::Convert,
        keysyms::Romaji => NamedKey::Romaji,
        keysyms::Hiragana => NamedKey::Hiragana,
        keysyms::Hiragana_Katakana => NamedKey::HiraganaKatakana,
        keysyms::Zenkaku => NamedKey::Zenkaku,
        keysyms::Hankaku => NamedKey::Hankaku,
        keysyms::Zenkaku_Hankaku => NamedKey::ZenkakuHankaku,
        keysyms::Kana_Lock | keysyms::Kana_Shift => NamedKey::KanaMode,
        keysyms::Eisu_Shift | keysyms::Eisu_toggle => NamedKey::Alphanumeric,

        keysyms::Home | keysyms::KP_Home => NamedKey::Home,
        keysyms::Left | keysyms::KP_Left => NamedKey::ArrowLeft,
        keysyms::Up | keysyms::KP_Up => NamedKey::ArrowUp,
        keysyms::Right | keysyms::KP_Right => NamedKey::ArrowRight,
        keysyms::Down | keysyms::KP_Down => NamedKey::ArrowDown,
        keysyms::Page_Up | keysyms::KP_Page_Up => NamedKey::PageUp,
        keysyms::Page_Down | keysyms::KP_Page_Down => NamedKey::PageDown,
        keysyms::End | keysyms::KP_End => NamedKey::End,

        keysyms::Select => NamedKey::Select,
        keysyms::Execute => NamedKey::Execute,
        keysyms::Insert | keysyms::KP_Insert => NamedKey::Insert,
        keysyms::Undo => NamedKey::Undo,
        keysyms::Redo => NamedKey::Redo,
        keysyms::Menu => NamedKey::ContextMenu,
        keysyms::Find => NamedKey::Find,
        keysyms::Cancel => NamedKey::Cancel,
        keysyms::Help => NamedKey::Help,
        keysyms::Mode_switch => NamedKey::ModeChange,
        keysyms::Num_Lock => NamedKey::NumLock,

        keysyms::F1 | keysyms::KP_F1 => NamedKey::F1,
        keysyms::F2 | keysyms::KP_F2 => NamedKey::F2,
        keysyms::F3 | keysyms::KP_F3 => NamedKey::F3,
        keysyms::F4 | keysyms::KP_F4 => NamedKey::F4,
        keysyms::F5 => NamedKey::F5,
        keysyms::F6 => NamedKey::F6,
        keysyms::F7 => NamedKey::F7,
        keysyms::F8 => NamedKey::F8,
        keysyms::F9 => NamedKey::F9,
        keysyms::F10 => NamedKey::F10,
        keysyms::F11 => NamedKey::F11,
        keysyms::F12 => NamedKey::F12,
        keysyms::F13 => NamedKey::F13,
        keysyms::F14 => NamedKey::F14,
        keysyms::F15 => NamedKey::F15,
        keysyms::F16 => NamedKey::F16,
        keysyms::F17 => NamedKey::F17,
        keysyms::F18 => NamedKey::F18,
        keysyms::F19 => NamedKey::F19,
        keysyms::F20 => NamedKey::F20,
        keysyms::F21 => NamedKey::F21,
        keysyms::F22 => NamedKey::F22,
        keysyms::F23 => NamedKey::F23,
        keysyms::F24 => NamedKey::F24,
        keysyms::F25 => NamedKey::F25,
        keysyms::F26 => NamedKey::F26,
        keysyms::F27 => NamedKey::F27,
        keysyms::F28 => NamedKey::F28,
        keysyms::F29 => NamedKey::F29,
        keysyms::F30 => NamedKey::F30,
        keysyms::F31 => NamedKey::F31,
        keysyms::F32 => NamedKey::F32,
        keysyms::F33 => NamedKey::F33,
        keysyms::F34 => NamedKey::F34,
        keysyms::F35 => NamedKey::F35,

        keysyms::Shift_L | keysyms::Shift_R => NamedKey::Shift,
        keysyms::Control_L | keysyms::Control_R => NamedKey::Control,
        keysyms::Caps_Lock => NamedKey::CapsLock,
        keysyms::Meta_L | keysyms::Meta_R => NamedKey::Meta,
        keysyms::Alt_L | keysyms::Alt_R => NamedKey::Alt,
        keysyms::Super_L | keysyms::Super_R => NamedKey::Super,
        keysyms::Hyper_L | keysyms::Hyper_R => NamedKey::Hyper,

        keysyms::ISO_Level3_Shift | keysyms::ISO_Level3_Latch | keysyms::ISO_Level3_Lock => {
            NamedKey::AltGraph
        }
        keysyms::ISO_Next_Group => NamedKey::GroupNext,
        keysyms::ISO_Prev_Group => NamedKey::GroupPrevious,
        keysyms::ISO_First_Group => NamedKey::GroupFirst,
        keysyms::ISO_Last_Group => NamedKey::GroupLast,

        keysyms::_3270_EraseEOF => NamedKey::EraseEof,
        keysyms::_3270_Attn => NamedKey::Attn,
        keysyms::_3270_Play => NamedKey::Play,
        keysyms::_3270_ExSelect => NamedKey::ExSel,
        keysyms::_3270_CursorSelect => NamedKey::CrSel,

        keysyms::space => NamedKey::Space,

        keysyms::XF86_MonBrightnessUp | keysyms::SUN_VideoRaiseBrightness => NamedKey::BrightnessUp,
        keysyms::XF86_MonBrightnessDown | keysyms::SUN_VideoLowerBrightness => {
            NamedKey::BrightnessDown
        }
        keysyms::XF86_Standby | keysyms::XF86_Sleep | keysyms::XF86_Suspend => NamedKey::Standby,
        keysyms::XF86_AudioLowerVolume | keysyms::SUN_AudioLowerVolume => NamedKey::AudioVolumeDown,
        keysyms::XF86_AudioRaiseVolume | keysyms::SUN_AudioRaiseVolume => NamedKey::AudioVolumeUp,
        keysyms::XF86_AudioMute | keysyms::SUN_AudioMute => NamedKey::AudioVolumeMute,
        keysyms::XF86_AudioPlay => NamedKey::MediaPlay,
        keysyms::XF86_AudioStop => NamedKey::MediaStop,
        keysyms::XF86_AudioPause => NamedKey::MediaPause,
        keysyms::XF86_AudioPrev => NamedKey::MediaTrackPrevious,
        keysyms::XF86_AudioNext => NamedKey::MediaTrackNext,
        keysyms::XF86_AudioRecord => NamedKey::MediaRecord,
        keysyms::XF86_AudioRewind => NamedKey::MediaRewind,
        keysyms::XF86_AudioForward => NamedKey::MediaFastForward,
        keysyms::XF86_AudioRandomPlay => NamedKey::RandomToggle,
        keysyms::XF86_AudioCycleTrack => NamedKey::MediaAudioTrack,
        keysyms::XF86_HomePage => NamedKey::BrowserHome,
        keysyms::XF86_Mail => NamedKey::LaunchMail,
        keysyms::XF86_Search => NamedKey::BrowserSearch,
        keysyms::XF86_Calculator | keysyms::XF86_Calculater => NamedKey::LaunchApplication2,
        keysyms::XF86_Calendar => NamedKey::LaunchCalendar,
        keysyms::XF86_PowerDown | keysyms::XF86_PowerOff => NamedKey::Power,
        keysyms::XF86_Back => NamedKey::BrowserBack,
        keysyms::XF86_Forward => NamedKey::BrowserForward,
        keysyms::XF86_Refresh | keysyms::XF86_Reload => NamedKey::BrowserRefresh,
        keysyms::XF86_WakeUp => NamedKey::WakeUp,
        keysyms::XF86_Eject => NamedKey::Eject,
        keysyms::XF86_ScreenSaver => NamedKey::LaunchScreenSaver,
        keysyms::XF86_WWW => NamedKey::LaunchWebBrowser,
        keysyms::XF86_Favorites | keysyms::XF86_MySites => NamedKey::BrowserFavorites,
        keysyms::XF86_MyComputer => NamedKey::LaunchApplication1,
        keysyms::XF86_Close => NamedKey::Close,
        keysyms::XF86_Copy | keysyms::SUN_Copy => NamedKey::Copy,
        keysyms::XF86_Cut | keysyms::SUN_Cut => NamedKey::Cut,
        keysyms::XF86_Paste | keysyms::SUN_Paste => NamedKey::Paste,
        keysyms::XF86_Open | keysyms::SUN_Open => NamedKey::Open,
        keysyms::XF86_Excel => NamedKey::LaunchSpreadsheet,
        keysyms::XF86_LogOff => NamedKey::LogOff,
        keysyms::XF86_New => NamedKey::New,
        keysyms::XF86_Phone => NamedKey::LaunchPhone,
        keysyms::XF86_Reply => NamedKey::MailReply,
        keysyms::XF86_Save => NamedKey::Save,
        keysyms::XF86_Send => NamedKey::MailSend,
        keysyms::XF86_Spell => NamedKey::SpellCheck,
        keysyms::XF86_SplitScreen => NamedKey::SplitScreenToggle,
        keysyms::XF86_Video => NamedKey::LaunchMediaPlayer,
        keysyms::XF86_Word => NamedKey::LaunchWordProcessor,
        keysyms::XF86_ZoomIn => NamedKey::ZoomIn,
        keysyms::XF86_ZoomOut => NamedKey::ZoomOut,
        keysyms::XF86_WebCam => NamedKey::LaunchWebCam,
        keysyms::XF86_MailForward => NamedKey::MailForward,
        keysyms::XF86_Music => NamedKey::LaunchMusicPlayer,
        keysyms::XF86_Subtitle => NamedKey::Subtitle,
        keysyms::XF86_Hibernate => NamedKey::Hibernate,
        keysyms::XF86_Next_VMode => NamedKey::VideoModeNext,

        0 => return Key::Unidentified(NativeKey::Unidentified),
        _ => return Key::Unidentified(NativeKey::Xkb(keysym)),
    })
}

/// Maps an XKB keysym to its keyboard [`KeyLocation`].
pub(crate) fn keysym_location(keysym: u32) -> KeyLocation {
    match keysym {
        keysyms::Shift_L
        | keysyms::Control_L
        | keysyms::Meta_L
        | keysyms::Alt_L
        | keysyms::Super_L
        | keysyms::Hyper_L => KeyLocation::Left,
        keysyms::Shift_R
        | keysyms::Control_R
        | keysyms::Meta_R
        | keysyms::Alt_R
        | keysyms::Super_R
        | keysyms::Hyper_R => KeyLocation::Right,
        keysyms::KP_0
        | keysyms::KP_1
        | keysyms::KP_2
        | keysyms::KP_3
        | keysyms::KP_4
        | keysyms::KP_5
        | keysyms::KP_6
        | keysyms::KP_7
        | keysyms::KP_8
        | keysyms::KP_9
        | keysyms::KP_Space
        | keysyms::KP_Tab
        | keysyms::KP_Enter
        | keysyms::KP_F1
        | keysyms::KP_F2
        | keysyms::KP_F3
        | keysyms::KP_F4
        | keysyms::KP_Home
        | keysyms::KP_Left
        | keysyms::KP_Up
        | keysyms::KP_Right
        | keysyms::KP_Down
        | keysyms::KP_Page_Up
        | keysyms::KP_Page_Down
        | keysyms::KP_End
        | keysyms::KP_Begin
        | keysyms::KP_Insert
        | keysyms::KP_Delete
        | keysyms::KP_Equal
        | keysyms::KP_Multiply
        | keysyms::KP_Add
        | keysyms::KP_Separator
        | keysyms::KP_Subtract
        | keysyms::KP_Decimal
        | keysyms::KP_Divide => KeyLocation::Numpad,
        _ => KeyLocation::Standard,
    }
}