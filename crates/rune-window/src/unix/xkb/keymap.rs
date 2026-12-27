//! XKB keymap wrapper (`read_exact_at(0)` on Wayland, `libxkbcommon-x11` on X11) and keysym mapping.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString};
use std::ops::Deref;
#[cfg(any(feature = "wayland", feature = "wayland-core"))]
use std::os::fd::OwnedFd;
use std::ptr::{self, NonNull};

use rune_xkb::{
    keysyms, xkb_keycode_t, xkb_keymap, xkb_keymap_compile_flags, xkb_keymap_format,
    xkb_keysym_t, xkb_layout_index_t,
};

use crate::keyboard::{Key, KeyLocation, NamedKey, NativeKey};

#[cfg(feature = "x11")]
use super::xkbxh;
use super::{Keycode, Keysym, MOD_INVALID, XkbContext, xkbh};

#[cfg(any(feature = "wayland", feature = "wayland-core"))]
const MAX_KEYMAP_BYTES: usize = 16 * 1024 * 1024;

#[cfg(any(feature = "wayland", feature = "wayland-core"))]
#[derive(Debug)]
pub(crate) enum KeymapLoadError {
    InvalidSize(usize),
    Read(std::io::Error),
    Compile,
    State,
}

#[cfg(any(feature = "wayland", feature = "wayland-core"))]
impl std::fmt::Display for KeymapLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSize(size) => {
                write!(f, "invalid keymap size {size} (max {MAX_KEYMAP_BYTES})")
            }
            Self::Read(err) => write!(f, "failed to read keymap fd: {err}"),
            Self::Compile => f.write_str("xkb_keymap_new_from_buffer returned null"),
            Self::State => f.write_str("xkb_state_new returned null"),
        }
    }
}

/// Returns whether a `pread` (`FileExt::read_exact_at`) error on a Wayland `wl_keyboard.keymap` fd
/// indicates a non-readable or non-seekable fd (such as a `virtwl` / `dma-buf` fd on ChromeOS
/// Sommelier) where `mmap(PROT_READ, MAP_PRIVATE)` should be tried instead.
#[cfg(any(feature = "wayland", feature = "wayland-core", test))]
#[inline]
pub(crate) fn should_fallback_to_mmap(err: &std::io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(
            libc::ESPIPE
                | libc::EINVAL
                | libc::EOPNOTSUPP
                | libc::ENOSYS
                | libc::EACCES
                | libc::EPERM
        )
    )
}

/// Reads `buf.len()` bytes from a Wayland `wl_keyboard.keymap` fd at `offset` without advancing
/// the shared open file description offset (required for Hyprland/niri).
///
/// Tries `FileExt::read_exact_at` (`pread`) first to avoid `SIGBUS` on truncated regular files,
/// then falls back to `libc::mmap(PROT_READ, MAP_PRIVATE)` (per the Wayland `wl_keyboard.keymap`
/// v7+ contract) when `pread` fails on a non-readable or non-seekable fd (e.g. ChromeOS Sommelier
/// `virtwl` / `dma-buf` fds).
#[cfg(any(feature = "wayland", feature = "wayland-core"))]
#[doc(hidden)]
pub fn read_keymap_fd_at(
    file: &std::fs::File,
    buf: &mut [u8],
    offset: u64,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileExt;

    if buf.is_empty() {
        return Ok(());
    }
    let err = match file.read_exact_at(buf, offset) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };
    if !should_fallback_to_mmap(&err) {
        return Err(err);
    }
    let len = buf.len();
    if len > MAX_KEYMAP_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "keymap size exceeds maximum",
        ));
    }
    let off = libc::off_t::try_from(offset)
        .map_err(|_| std::io::Error::from_raw_os_error(libc::EOVERFLOW))?;
    if len > isize::MAX as usize {
        return Err(std::io::Error::from_raw_os_error(libc::EOVERFLOW));
    }
    // Guard regular files against `SIGBUS` if shorter than `offset + len`; non-regular fds
    // (such as `virtwl` / `dma-buf`) may report `st_size == 0` while still backing `mmap`.
    if let Ok(meta) = file.metadata()
        && meta.file_type().is_file()
        && meta.len().checked_sub(offset).is_none_or(|rem| rem < len as u64)
    {
        return Err(err);
    }
    // SAFETY: `file` is a live owned fd; `len > 0` and `off >= 0`; `PROT_READ | MAP_PRIVATE`
    // maps a private read-only view without mutating the fd or its shared open file offset.
    let raw = unsafe {
        libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            off,
        )
    };
    if raw == libc::MAP_FAILED {
        return Err(std::io::Error::last_os_error());
    }
    struct MunmapGuard {
        ptr: *mut libc::c_void,
        len: usize,
    }
    impl Drop for MunmapGuard {
        fn drop(&mut self) {
            // SAFETY: `(self.ptr, self.len)` was returned by `libc::mmap` above with `len > 0`
            // and is unmapped exactly once when this guard drops.
            unsafe {
                libc::munmap(self.ptr, self.len);
            }
        }
    }
    let _guard = MunmapGuard { ptr: raw, len };
    if raw.is_null() {
        return Err(std::io::Error::other("mmap returned null pointer"));
    }
    // SAFETY: `raw` is a non-null, valid read-only mapping of `len` bytes (`<= isize::MAX`,
    // disjoint from `buf`) that stays mapped until `_guard` drops.
    let mapped = unsafe { std::slice::from_raw_parts(raw.cast::<u8>(), len) };
    buf.copy_from_slice(mapped);
    Ok(())
}

/// Owned `xkb_keymap` handle (`!Send + !Sync`: libxkbcommon refcounts are non-atomic).
#[derive(Debug)]
pub struct XkbKeymap {
    keymap: NonNull<xkb_keymap>,
    #[cfg(feature = "x11")]
    pub(crate) core_keyboard_id: i32,
}

impl XkbKeymap {
    /// Compiles an XKB keymap from UTF-8 text (`XKB_KEYMAP_FORMAT_TEXT_V1`).
    pub fn new_from_str(context: &XkbContext, text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        // SAFETY: `context` is live and `(bytes, len)` is valid for reading.
        let raw = unsafe {
            (xkbh().xkb_keymap_new_from_buffer)(
                context.as_ptr(),
                bytes.as_ptr().cast(),
                len,
                xkb_keymap_format::XKB_KEYMAP_FORMAT_TEXT_V1,
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            )
        };
        Some(Self {
            keymap: NonNull::new(raw)?,
            #[cfg(feature = "x11")]
            core_keyboard_id: 0,
        })
    }

    /// Compiles the default RMLVO XKB keymap (`names = NULL`), used when a Wayland compositor
    /// sends `KeymapFormat::NoKeymap` or fails to supply a usable keymap fd.
    pub fn new_default(context: &XkbContext) -> Option<Self> {
        // SAFETY: `context` is live; passing NULL `names` instructs libxkbcommon to compile its
        // default RMLVO rules (honoring `XKB_DEFAULT_*` env vars).
        let raw = unsafe {
            (xkbh().xkb_keymap_new_from_names)(
                context.as_ptr(),
                ptr::null(),
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            )
        };
        Some(Self {
            keymap: NonNull::new(raw)?,
            #[cfg(feature = "x11")]
            core_keyboard_id: 0,
        })
    }

    /// Reads a Wayland `wl_keyboard.keymap` fd from offset `0` via [`read_keymap_fd_at`]
    /// (`pread` first, falling back to `mmap(PROT_READ, MAP_PRIVATE)` on non-readable or
    /// non-seekable fds) without advancing the shared open file description offset.
    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    pub fn from_fd(context: &XkbContext, fd: OwnedFd, size: usize) -> Option<Self> {
        Self::from_fd_result(context, fd, size).ok()
    }

    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    pub(crate) fn from_fd_result(
        context: &XkbContext,
        fd: OwnedFd,
        size: usize,
    ) -> Result<Self, KeymapLoadError> {
        if size == 0 || size > MAX_KEYMAP_BYTES {
            return Err(KeymapLoadError::InvalidSize(size));
        }
        let file = std::fs::File::from(fd);
        let mut buf = Vec::new();
        buf.try_reserve_exact(size).map_err(|_| KeymapLoadError::InvalidSize(size))?;
        buf.resize(size, 0);
        read_keymap_fd_at(&file, &mut buf, 0).map_err(KeymapLoadError::Read)?;
        let len = buf.iter().position(|&b| b == 0).unwrap_or(size);
        // SAFETY: `context` is valid and `(buf, len)` is readable for the duration of this call.
        let raw = unsafe {
            (xkbh().xkb_keymap_new_from_buffer)(
                context.as_ptr(),
                buf.as_ptr().cast(),
                len,
                xkb_keymap_format::XKB_KEYMAP_FORMAT_TEXT_V1,
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            )
        };
        Ok(Self {
            keymap: NonNull::new(raw).ok_or(KeymapLoadError::Compile)?,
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

    /// Returns the modifier index for `name`, or [`MOD_INVALID`] when absent or invalid.
    pub fn mod_get_index(&self, name: &str) -> u32 {
        let Ok(cname) = CString::new(name) else {
            return MOD_INVALID;
        };
        // SAFETY: `self.keymap` is live and `cname` is NUL-terminated.
        unsafe { (xkbh().xkb_keymap_mod_get_index)(self.keymap.as_ptr(), cname.as_ptr()) }
    }

    /// Returns the LED index for `name`, or [`super::LED_INVALID`] when absent.
    pub fn led_get_index(&self, name: &CStr) -> u32 {
        // SAFETY: `self.keymap` is live and `name` is NUL-terminated.
        unsafe { (xkbh().xkb_keymap_led_get_index)(self.keymap.as_ptr(), name.as_ptr()) }
    }

    /// Returns the keysyms bound to `(key, layout, level)`.
    pub fn key_get_syms_by_level(&self, key: Keycode, layout: u32, level: u32) -> &[Keysym] {
        let mut syms_out: *const xkb_keysym_t = ptr::null();
        // SAFETY: `self.keymap` is live; libxkbcommon writes a pointer to a keymap-owned array.
        let len = unsafe {
            (xkbh().xkb_keymap_key_get_syms_by_level)(
                self.keymap.as_ptr(),
                key.raw(),
                layout,
                level,
                &mut syms_out,
            )
        };
        if syms_out.is_null() || len <= 0 {
            return &[];
        }
        // SAFETY: `syms_out` points to `len` initialized `u32` keysyms valid for `&self`, and
        // `Keysym` is `#[repr(transparent)]` over `u32`.
        unsafe { std::slice::from_raw_parts(syms_out.cast::<Keysym>(), len as usize) }
    }

    /// Returns the number of layouts (groups) defined in this keymap.
    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    pub(crate) fn num_layouts(&self) -> u32 {
        // SAFETY: `self.keymap` is a valid live `xkb_keymap`.
        unsafe { (xkbh().xkb_keymap_num_layouts)(self.keymap.as_ptr()) }
    }

    /// Returns the human-readable name of `layout` (for example `"English (US)"`), if defined.
    pub(crate) fn layout_name(&self, layout: xkb_layout_index_t) -> Option<String> {
        // SAFETY: `self.keymap` is a valid live `xkb_keymap`; the returned pointer is either null
        // or a NUL-terminated string owned by `self.keymap` for the duration of this call.
        let ptr = unsafe { (xkbh().xkb_keymap_layout_get_name)(self.keymap.as_ptr(), layout) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: `ptr` is non-null and NUL-terminated, owned by `self.keymap`.
        let name = unsafe { CStr::from_ptr(ptr) }.to_str().ok()?;
        (!name.is_empty()).then(|| name.to_owned())
    }

    /// Returns whether `key` should repeat when held.
    pub fn key_repeats(&self, key: Keycode) -> bool {
        // SAFETY: `self.keymap` is a valid live `xkb_keymap`.
        unsafe { (xkbh().xkb_keymap_key_repeats)(self.keymap.as_ptr(), key.raw()) != 0 }
    }

    /// Returns the underlying `*mut xkb_keymap` pointer.
    #[inline]
    pub fn as_raw_ptr(&self) -> *mut xkb_keymap {
        self.keymap.as_ptr()
    }

    pub(crate) fn first_keysym_by_level(
        &self,
        layout: xkb_layout_index_t,
        keycode: xkb_keycode_t,
    ) -> xkb_keysym_t {
        self.key_get_syms_by_level(Keycode::new(keycode), layout, 0)
            .first()
            .map_or(0, |s| s.raw())
    }
}

impl Clone for XkbKeymap {
    fn clone(&self) -> Self {
        // SAFETY: `self.keymap` is a live `xkb_keymap`; `xkb_keymap_ref` increments its refcount
        // and returns the same non-null pointer.
        let keymap = unsafe { NonNull::new_unchecked((xkbh().xkb_keymap_ref)(self.keymap.as_ptr())) };
        Self {
            keymap,
            #[cfg(feature = "x11")]
            core_keyboard_id: self.core_keyboard_id,
        }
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