//! Cross-platform active keyboard input source and IME conversion mode monitor driving
//! [`Cx::input_source`](crate::Cx::input_source) and
//! [`App::on_input_source_change`](crate::App::on_input_source_change).

#[cfg(target_os = "macos")]
mod macos;
#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "redox"
    ))
))]
mod unix;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(test)]
mod tests;

use crate::{InputConversionMode, InputSource};

/// Win32 `IME_CMODE_NATIVE` bit, mirrored here so `decode_imm_conversion` is unit-tested on every
/// host OS and compile-time checked against `rune_win32` on Windows.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) const WINDOWS_IME_CMODE_NATIVE: u32 = 1;

/// Maps macOS TIS `uses_ime` and `kTISPropertyInputSourceIsASCIICapable` to a normalized
/// [`InputConversionMode`].
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) const fn classify_macos_conversion(
    uses_ime: bool,
    ascii_capable: Option<bool>,
) -> InputConversionMode {
    match (uses_ime, ascii_capable) {
        (_, Some(true)) => InputConversionMode::Alphanumeric,
        (true, Some(false)) => InputConversionMode::Native,
        _ => InputConversionMode::Unknown,
    }
}

/// Maps Win32 IMM32 `ImmGetOpenStatus` and `ImmGetConversionStatus` results to a normalized
/// [`InputConversionMode`].
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) const fn decode_imm_conversion(
    open: bool,
    got_status: bool,
    conv_flags: u32,
) -> InputConversionMode {
    if !open {
        return InputConversionMode::Alphanumeric;
    }
    if !got_status {
        return InputConversionMode::Unknown;
    }
    if (conv_flags & WINDOWS_IME_CMODE_NATIVE) != 0 {
        InputConversionMode::Native
    } else {
        InputConversionMode::Alphanumeric
    }
}

/// Formats the canonical low 32 bits of a Win32 `HKL` as `0xXXXXXXXX` (avoiding 64-bit
/// sign-extension noise on IME handles such as `0xffffffffe0010804`).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn format_windows_hkl(raw_hkl: usize) -> String {
    format!("0x{:08x}", raw_hkl as u32)
}

/// Normalizes a locale/language tag (such as `zh_CN`) to BCP-47 hyphen form (`zh-CN`).
#[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "dbus"), test)), allow(dead_code))]
pub(crate) fn normalize_bcp47(tag: &str) -> Option<String> {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.replace('_', "-"))
}

/// Builds an [`InputSource`] from an Fcitx5 `CurrentInputMethod` name and optional `State`
/// (`0` = closed/no input context, `1` = inactive/ASCII, `2` = active).
#[cfg_attr(not(any(all(target_os = "linux", feature = "dbus"), test)), allow(dead_code))]
pub(crate) fn classify_fcitx5(im_name: &str, state: Option<i32>) -> Option<InputSource> {
    let name = im_name.trim();
    if name.is_empty() {
        return None;
    }
    let mut src = InputSource::new().with_source_id(name);
    if name.starts_with("keyboard-") {
        src.uses_ime = false;
        if name == "keyboard-us" {
            src.ascii_capable = Some(true);
            src.conversion_mode = InputConversionMode::Alphanumeric;
        } else if state == Some(1) {
            src.conversion_mode = InputConversionMode::Alphanumeric;
        }
    } else {
        src.uses_ime = true;
        src.conversion_mode = match state {
            Some(1) => InputConversionMode::Alphanumeric,
            Some(2) => InputConversionMode::Native,
            _ => InputConversionMode::Unknown,
        };
    }
    Some(src)
}

/// Builds an [`InputSource`] from an IBus `IBusEngineDesc` name and optional language code.
#[cfg_attr(not(any(all(target_os = "linux", feature = "dbus"), test)), allow(dead_code))]
pub(crate) fn classify_ibus(engine_name: &str, language: Option<&str>) -> Option<InputSource> {
    let name = engine_name.trim();
    if name.is_empty() {
        return None;
    }
    let mut src = InputSource::new().with_source_id(name);
    src.language = language.and_then(normalize_bcp47);
    if name.starts_with("xkb:") {
        src.uses_ime = false;
        if name.starts_with("xkb:us:") {
            src.ascii_capable = Some(true);
            src.conversion_mode = InputConversionMode::Alphanumeric;
        }
    } else {
        src.uses_ime = true;
        // IBus `GlobalEngine` does not expose per-engine internal EN/native sub-mode toggles.
        src.conversion_mode = InputConversionMode::Unknown;
    }
    Some(src)
}

/// Builds a baseline [`InputSource`] from an active XKB layout name.
#[cfg_attr(
    not(any(
        all(
            unix,
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox"
            ))
        ),
        test
    )),
    allow(dead_code)
)]
pub(crate) fn from_xkb_layout_name(name: Option<String>) -> InputSource {
    match name {
        Some(name) if !name.is_empty() => InputSource::new().with_source_id(name),
        _ => InputSource::UNKNOWN,
    }
}

/// Called from the Win32 IME hook on `WM_INPUTLANGCHANGE` and `WM_IME_NOTIFY`
/// (`IMN_SETCONVERSIONMODE` / `IMN_SETOPENSTATUS`) to wake the event loop and re-query the active
/// input source when a watcher is running.
#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn notify_windows_change() {
    windows::notify_dirty();
}

/// Marks the active input source for re-query on the current event-loop turn (Windows focus,
/// text-field IME attach/detach, and `Shift`/`CapsLock` transitions; Linux Fcitx5 D-Bus refresh).
#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
#[inline]
pub(crate) fn mark_dirty_in_turn() {
    #[cfg(target_os = "windows")]
    windows::mark_dirty_in_turn();
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    unix::request_dbus_refresh();
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[allow(dead_code)] // Variants own RAII platform monitors for their Drop impls.
enum PlatformInputSourceWatch {
    #[default]
    None,
    #[cfg(target_os = "macos")]
    MacOS(macos::MacInputSourceWatch),
    #[cfg(target_os = "windows")]
    Win32(windows::Win32InputSourceWatch),
    #[cfg(all(
        unix,
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "android",
            target_os = "redox"
        ))
    ))]
    Unix(unix::UnixInputSourceWatch),
}

/// Desktop event-loop subsystem owning the lazy OS keyboard input source / IME monitor.
///
/// Starts only when at least one live host registers `App::on_input_source_change` or commits a
/// view that reads `Cx::input_source`, caches the latest observed snapshot with a monotonic
/// generation for newly opened hosts, and tears down cleanly when no live host watches it or when
/// the event loop exits.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[doc(hidden)] pub struct InputSourceWatch {
    started: bool,
    latest: Option<(InputSource, u64)>,
    next_gen: u64,
    platform: PlatformInputSourceWatch,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl InputSourceWatch {
    /// Returns the most recent OS-reported `(&InputSource, watch_gen)` snapshot, or `None` before
    /// the monitor starts or after [`Self::shutdown`].
    #[inline]
    #[doc(hidden)] pub fn latest_snapshot(&self) -> Option<(&InputSource, u64)> {
        self.latest.as_ref().map(|(src, g)| (src, *g))
    }

    fn record(&mut self, source: InputSource) {
        let clean = source.sanitized();
        if self.latest.as_ref().is_some_and(|(cur, _)| *cur == clean) {
            return;
        }
        let mut next = self.next_gen.wrapping_add(1);
        if next == 0 {
            next = 1;
        }
        self.next_gen = next;
        self.latest = Some((clean, next));
    }

    /// Starts the platform monitor once any live host watches input source changes, polls cheap
    /// dirty/generation flags while running, or tears it down once no live host remains interested.
    #[doc(hidden)] pub fn sync(
        &mut self,
        hosts: &[Option<Box<dyn crate::window::AnyHost>>],
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
        let needed = hosts
            .iter()
            .flatten()
            .any(|h| !h.finished() && h.wants_input_source_watch());
        if !needed {
            self.shutdown();
            return;
        }
        if !self.started {
            self.started = true;
            self.start_platform(proxy);
            return;
        }
        self.poll_platform();
    }

    /// Re-queries the platform monitor in response to `WakeEvent::InputSourceChanged`.
    #[doc(hidden)] pub fn refresh(&mut self) {
        if !self.started {
            return;
        }
        let next = match &mut self.platform {
            PlatformInputSourceWatch::None => None,
            #[cfg(target_os = "macos")]
            PlatformInputSourceWatch::MacOS(w) => Some(w.refresh()),
            #[cfg(target_os = "windows")]
            PlatformInputSourceWatch::Win32(w) => Some(w.refresh()),
            #[cfg(all(
                unix,
                not(any(
                    target_os = "macos",
                    target_os = "ios",
                    target_os = "android",
                    target_os = "redox"
                ))
            ))]
            PlatformInputSourceWatch::Unix(w) => w.poll(),
        };
        if let Some(src) = next {
            self.record(src);
        }
    }

    fn poll_platform(&mut self) {
        let next = match &mut self.platform {
            PlatformInputSourceWatch::None => None,
            #[cfg(target_os = "macos")]
            PlatformInputSourceWatch::MacOS(w) => w.poll(),
            #[cfg(target_os = "windows")]
            PlatformInputSourceWatch::Win32(w) => w.poll(),
            #[cfg(all(
                unix,
                not(any(
                    target_os = "macos",
                    target_os = "ios",
                    target_os = "android",
                    target_os = "redox"
                ))
            ))]
            PlatformInputSourceWatch::Unix(w) => w.poll(),
        };
        if let Some(src) = next {
            self.record(src);
        }
    }

    fn start_platform(
        &mut self,
        _proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
        #[cfg(target_os = "macos")]
        {
            if let Some((watch, initial)) = macos::MacInputSourceWatch::new(_proxy.clone()) {
                self.platform = PlatformInputSourceWatch::MacOS(watch);
                self.record(initial);
            }
        }
        #[cfg(target_os = "windows")]
        {
            let (watch, initial) = windows::Win32InputSourceWatch::new(_proxy.clone());
            self.platform = PlatformInputSourceWatch::Win32(watch);
            self.record(initial);
        }
        #[cfg(all(
            unix,
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox"
            ))
        ))]
        {
            let (watch, initial) = unix::UnixInputSourceWatch::new(_proxy.clone());
            self.platform = PlatformInputSourceWatch::Unix(watch);
            self.record(initial);
        }
    }

    /// Tears down the platform monitor cleanly before the event loop closes.
    ///
    /// Keeps `next_gen` monotonic so a later restart never reuses a generation already seen by a
    /// live host.
    #[doc(hidden)] pub fn shutdown(&mut self) {
        self.platform = PlatformInputSourceWatch::None;
        self.started = false;
        self.latest = None;
    }
}
