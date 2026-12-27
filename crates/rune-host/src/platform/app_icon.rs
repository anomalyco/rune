//! The app's icon: the bundle's own, image bytes, or a light/dark pair (the Dock's on macOS, its
//! windows' and the taskbar's on Windows, its windows' on Linux), so an app needs no platform glue
//! of its own.

#[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
use std::sync::Mutex;

/// What the app's icon is: the bundle's (or executable's) own, one image, or a light/dark pair
/// that follows the app's Appearance. Pass it to [`set_app_icon_choice`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppIcon {
    /// The icon the app was built with. On macOS this hands the Dock back the bundle's compiled
    /// icon (`setApplicationIconImage(nil)`), so a layered icon keeps the system's dark and tinted
    /// styles.
    Bundle,
    /// One image, whatever the Appearance.
    Image(Vec<u8>),
    /// `light` under a light Appearance and `dark` under a dark one.
    Pair { light: Vec<u8>, dark: Vec<u8> },
}

impl AppIcon {
    /// The image shown when the app's Appearance is dark (`dark`) or light: `None` for the
    /// bundle's own icon. Pure, so a test can check the choice without AppKit.
    pub fn shown(&self, dark: bool) -> Option<&[u8]> {
        match self {
            AppIcon::Bundle => None,
            AppIcon::Image(bytes) => Some(bytes.as_slice()),
            AppIcon::Pair { light, dark: night } => Some(if dark { night.as_slice() } else { light.as_slice() }),
        }
    }

    /// Whether the shown icon changes with the Appearance.
    pub fn follows_appearance(&self) -> bool {
        matches!(self, AppIcon::Pair { .. })
    }

    /// The images it holds, to check before showing any.
    #[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn images(&self) -> impl Iterator<Item = &[u8]> {
        let (a, b): (Option<&[u8]>, Option<&[u8]>) = match self {
            AppIcon::Bundle => (None, None),
            AppIcon::Image(bytes) => (Some(bytes.as_slice()), None),
            AppIcon::Pair { light, dark } => (Some(light.as_slice()), Some(dark.as_slice())),
        };
        a.into_iter().chain(b)
    }
}

/// The icon the app asked for and how many times it has asked, newest wins. `None` until it
/// asks, so Rune leaves the Dock alone.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub static CURRENT: Mutex<Option<(u64, AppIcon)>> = Mutex::new(None);
/// The event loop has started, so AppKit is ours to call.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub static LAUNCHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The app's icon while it runs, in place of the bundle's or executable's. Call it from any
/// thread. A headless run sets nothing. Fails when the bytes aren't an image. The same as
/// `set_app_icon_choice(AppIcon::Image(bytes))`.
///
/// - **macOS:** `bytes` is an `.icns`, PNG, TIFF or anything else `NSImage` reads, shown as the
///   Dock and app-switcher icon. Before `run`, Rune sets it once the app finishes launching; a
///   later call replaces it. (`AppHandle::set_dock_icon` shows or hides the Dock icon instead.)
/// - **Windows:** `bytes` is a PNG or JPEG, best square and 256 px or more. Open windows update
///   at once, and each window opened afterwards shows it in its title bar, on the taskbar and in
///   Alt+Tab.
/// - **Linux:** `bytes` is a PNG or JPEG, best square and 256 px or more. Open windows update at
///   once, and each window opened afterwards carries it: on Wayland through
///   `xdg-toplevel-icon-v1` where the compositor has it (KWin, Labwc, Muffin; elsewhere the
///   compositor keeps using the desktop entry), on X11 as `_NET_WM_ICON`. Either way the window
///   shows it in title bars and window switchers when no desktop entry matches the app id.
/// - Does nothing elsewhere.
pub fn set_app_icon(bytes: impl Into<Vec<u8>>) -> Result<(), String> {
    set_app_icon_choice(AppIcon::Image(bytes.into())).map_err(|e| e.replacen("set_app_icon_choice", "set_app_icon", 1))
}

/// The app's icon: the bundle's own, one image, or a light/dark pair. Call it from any thread,
/// before `run` or later; a later call replaces the earlier one. A headless run sets nothing.
/// Fails when any of the bytes aren't an image.
///
/// - **macOS:** the Dock and app-switcher icon, set once the app finishes launching (AppKit
///   paints the bundle's icon over an earlier one). `AppIcon::Bundle` gives back the bundle's
///   compiled icon exactly as macOS shows it. `AppIcon::Pair` follows the app's
///   `effectiveAppearance`, with or without a window open, so an app that forces Light or Dark
///   gets the matching side. Finder's icon for the bundle doesn't change.
/// - **Windows:** as [`set_app_icon`] for `Image`. `Pair` checks both images and shows `light`
///   (Rune doesn't follow the taskbar's theme). `Bundle` drops the image on open and future
///   windows: they show the icon resource given to `set_app_icon_resource` if the app gave
///   one, else Windows' default window icon (Rune doesn't load the executable's icon by itself).
/// - **Linux:** as [`set_app_icon`] for `Image`. `Pair` checks both images and shows `light`.
///   `Bundle` clears the image on open and future windows so the compositor or window manager
///   finds one through the app's desktop entry.
/// - Does nothing elsewhere.
pub fn set_app_icon_choice(icon: AppIcon) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        use std::sync::atomic::Ordering;
        if icon.images().any(|bytes| decode_image(bytes).is_none()) {
            return Err("set_app_icon_choice: the bytes aren't an image AppKit reads".into());
        }
        let prev = {
            let mut current = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
            let asked = current.as_ref().map_or(0, |(n, _)| n + 1);
            current.replace((asked, icon))
        };
        drop(prev);
        if LAUNCHED.load(Ordering::SeqCst) { crate::platform::main_queue::on_main(apply); }
    }
    #[cfg(target_os = "windows")]
    {
        match icon {
            AppIcon::Bundle => {
                let resource = *RESOURCE.lock().unwrap_or_else(|e| e.into_inner());
                let prev = std::mem::replace(
                    &mut *WINDOWS.lock().unwrap_or_else(|e| e.into_inner()),
                    resource.map(WindowsIcon::Resource),
                );
                drop(prev);
            }
            #[cfg(feature = "png")]
            AppIcon::Image(bytes) => {
                let (w, h, rgba) = decode_icon_rgba(&bytes)?;
                let (small, big) = resize::resize_icon_pair(w, h, &rgba, SMALL, BIG);
                let prev = WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).replace(WindowsIcon::Pixels { small, big });
                drop(prev);
            }
            #[cfg(feature = "png")]
            AppIcon::Pair { light, dark } => {
                decode_icon_rgba(&dark)?;
                let (w, h, rgba) = decode_icon_rgba(&light)?;
                let (small, big) = resize::resize_icon_pair(w, h, &rgba, SMALL, BIG);
                let prev = WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).replace(WindowsIcon::Pixels { small, big });
                drop(prev);
            }
            #[cfg(not(feature = "png"))]
            AppIcon::Image(_) | AppIcon::Pair { .. } => {
                return Err("set_app_icon_choice: decoding icon images needs rune's `png` feature".into());
            }
        }
        notify_changed();
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        match icon {
            AppIcon::Bundle => {
                let prev = LINUX.lock().unwrap_or_else(|e| e.into_inner()).take();
                drop(prev);
            }
            #[cfg(feature = "png")]
            AppIcon::Image(bytes) => {
                let (w, h, rgba) = decode_icon_rgba(&bytes)?;
                let pixels = linux_pixels(w, h, &rgba);
                let prev = LINUX.lock().unwrap_or_else(|e| e.into_inner()).replace(pixels);
                drop(prev);
            }
            #[cfg(feature = "png")]
            AppIcon::Pair { light, dark } => {
                decode_icon_rgba(&dark)?;
                let (w, h, rgba) = decode_icon_rgba(&light)?;
                let pixels = linux_pixels(w, h, &rgba);
                let prev = LINUX.lock().unwrap_or_else(|e| e.into_inner()).replace(pixels);
                drop(prev);
            }
            #[cfg(not(feature = "png"))]
            AppIcon::Image(_) | AppIcon::Pair { .. } => {
                return Err("set_app_icon_choice: decoding icon images needs rune's `png` feature".into());
            }
        }
        notify_changed();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
    let _ = icon;
    #[allow(unreachable_code)]
    Ok(())
}

/// Decodes app-icon bytes into straight-alpha sRGB RGBA8 directly through `rune_image` (PNG via
/// `png_rgba8` at native dimensions; other enabled raster formats such as JPEG via
/// `raster_rgba_cover` at 256×256).
#[cfg(all(feature = "png", any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
fn decode_icon_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let img = crate::image::png_rgba8(bytes).map_err(|e| icon_err(&e))?;
        let (w, h) = img.dimensions();
        Ok((w, h, img.into_raw()))
    } else {
        let rgba = crate::image::raster_rgba_cover(bytes, 256, crate::image::ImageLimits::new())
            .map_err(|e| icon_err(&e))?;
        Ok((256, 256, rgba))
    }
}

/// `set_app_icon_choice`'s decode error, built off the hot path only when the bytes don't decode.
#[cfg(all(feature = "png", any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
#[cold]
#[inline(never)]
fn icon_err(e: &dyn std::fmt::Display) -> String {
    format!("set_app_icon_choice: {e}")
}

/// Windows: the app's icon from the executable's own icon resource `id` (the one Explorer shows),
/// in place of `set_app_icon`'s bytes: each window loads it at the size it shows with
/// `LoadImageW`, so nothing is decoded or resized at launch. Give the resource bitmap images up to
/// 128 px (a PNG-compressed image larger than that is never asked for). Call it before `run` or
/// later; open windows update at once.
#[cfg(target_os = "windows")]
pub fn set_app_icon_resource(id: u16) {
    *RESOURCE.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);
    let prev = WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).replace(WindowsIcon::Resource(id));
    drop(prev);
    notify_changed();
}

#[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
type IconWaker = std::sync::Arc<dyn Fn() + Send + Sync>;

#[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
static WAKER: Mutex<Option<IconWaker>> = Mutex::new(None);

/// Clears the installed app-icon event-loop waker when the native loop exits.
#[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)]
pub struct WakerGuard(());

#[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
impl Drop for WakerGuard {
    fn drop(&mut self) {
        let prev = WAKER.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(prev);
    }
}

/// Registers the native event-loop waker notified after `set_app_icon`, `set_app_icon_choice`, or
/// `set_app_icon_resource` stores a new icon so already-open windows pick it up.
#[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)]
pub fn install_waker(waker: IconWaker) -> WakerGuard {
    let prev = WAKER.lock().unwrap_or_else(|e| e.into_inner()).replace(waker);
    drop(prev);
    WakerGuard(())
}

#[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
fn notify_changed() {
    let waker = WAKER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(wake) = waker {
        wake();
    }
}

/// Windows: where each new window's `HICON`s come from. The small one draws in the title bar and
/// the taskbar's small mode; the big one on the taskbar and in Alt+Tab, where Windows scales it to
/// the display's DPI.
#[cfg(target_os = "windows")]
#[derive(Clone)]
#[doc(hidden)] pub enum WindowsIcon {
    /// Pixels at the two sizes, from `set_app_icon`.
    #[cfg_attr(not(feature = "png"), allow(dead_code))]
    Pixels { small: Vec<u8>, big: Vec<u8> },
    /// The executable's icon resource, from `set_app_icon_resource`.
    Resource(u16),
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub static WINDOWS: Mutex<Option<WindowsIcon>> = Mutex::new(None);
/// The icon resource `set_app_icon_resource` named, which `AppIcon::Bundle` goes back to.
#[cfg(target_os = "windows")]
static RESOURCE: Mutex<Option<u16>> = Mutex::new(None);
#[cfg(target_os = "windows")]
#[doc(hidden)] pub const SMALL: u32 = 32;
#[cfg(target_os = "windows")]
#[cfg_attr(not(feature = "png"), allow(dead_code))]
#[doc(hidden)] pub const BIG: u32 = 256;
/// The big icon taken from the exe's resources: the largest size an icon resource keeps as a
/// bitmap. Its 256 px image is a PNG, which `LoadImageW` decodes through WIC (`WindowsCodecs.dll`
/// and `IconCodecService.dll` loaded on the UI thread before the first frame); 128 px still
/// covers the taskbar and Alt+Tab at 400%.
#[cfg(target_os = "windows")]
const BIG_RESOURCE: u32 = 128;

#[cfg(target_os = "windows")]
fn current_windows_icons() -> Option<(Option<winit::window::Icon>, Option<winit::window::Icon>)> {
    use winit::platform::windows::IconExtWindows;
    use winit::window::Icon;
    let icon = WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    Some(match icon {
        WindowsIcon::Pixels { small, big } => (Icon::from_rgba(small, SMALL, SMALL).ok(), Icon::from_rgba(big, BIG, BIG).ok()),
        WindowsIcon::Resource(id) => {
            let at = |px: u32| Icon::from_resource(id, Some(winit::dpi::PhysicalSize::new(px, px))).ok();
            (at(SMALL), at(BIG_RESOURCE))
        }
    })
}

/// Windows: `attrs` with the app's icon, once `set_app_icon` has one.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn with_icon(attrs: winit::window::WindowAttributes) -> winit::window::WindowAttributes {
    use winit::platform::windows::WindowAttributesExtWindows;
    let Some((small, big)) = current_windows_icons() else { return attrs; };
    attrs.with_window_icon(small).with_taskbar_icon(big)
}

/// Windows: applies the current app icon (or clears it for `AppIcon::Bundle` with no resource) to
/// an already-open window.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn apply_to_window(window: &winit::window::Window) {
    use winit::platform::windows::WindowExtWindows;
    let (small, big) = current_windows_icons().unwrap_or((None, None));
    window.set_window_icon(small);
    window.set_taskbar_icon(big);
}

/// Linux: the icon's square RGBA pixels, `LINUX_SIZE` on a side.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub static LINUX: Mutex<Option<Vec<u8>>> = Mutex::new(None);
/// Linux: one size serves both protocols; the compositor or window manager scales it down.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub const LINUX_SIZE: u32 = 256;

#[cfg(all(feature = "png", unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
fn linux_pixels(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    resize::resize_icon_rgba(w, h, rgba, LINUX_SIZE, LINUX_SIZE)
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
fn current_linux_icon() -> Option<winit::window::Icon> {
    let rgba = LINUX.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    winit::window::Icon::from_rgba(rgba, LINUX_SIZE, LINUX_SIZE).ok()
}

/// Linux: `attrs` with the app's icon, once `set_app_icon` has one. winit sends it as
/// `xdg-toplevel-icon-v1` on Wayland (before the window's first commit) and `_NET_WM_ICON` on X11.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn with_icon(attrs: winit::window::WindowAttributes) -> winit::window::WindowAttributes {
    match current_linux_icon() {
        None => attrs,
        Some(icon) => attrs.with_window_icon(Some(icon)),
    }
}

/// Linux: applies the current app icon (or clears it for `AppIcon::Bundle`) to an already-open
/// window.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn apply_to_window(window: &winit::window::Window) {
    window.set_window_icon(current_linux_icon());
}

/// Whether the app has asked for a custom icon (`AppIcon::Image` or `AppIcon::Pair`) rather
/// than leaving the bundle's/executable's default icon in place.
#[cfg(all(target_os = "macos", any(test, feature = "test-hooks")))]
#[doc(hidden)] pub fn has_custom_icon() -> bool {
    CURRENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|(_, icon)| !matches!(icon, AppIcon::Bundle))
}

/// The event loop exists: registers a one-shot `NSApplicationDidFinishLaunchingNotification`
/// observer so an icon asked for before `run` (or during launch) is applied only after AppKit
/// finishes launching and winit has set the activation policy for bare executables, instead of
/// racing `-[NSApplication finishLaunching]` via an earlier main-queue dispatch.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn launched() {
    mac::observe_launch();
}

/// Each turn of the event loop: fallback if AppKit had already finished launching before
/// `launched()` registered its notification observer. Once launch has settled this is one
/// atomic load.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn settle() {
    if LAUNCHED.load(std::sync::atomic::Ordering::Acquire) || crate::platform::macos::launching() {
        return;
    }
    mac::finish_launch();
}

#[cfg(target_os = "macos")]
fn decode_image(bytes: &[u8]) -> Option<rune_objc::Retained<rune_objc::app_kit::NSImage>> {
    use rune_objc::app_kit::NSImage;
    use rune_objc::foundation::NSData;
    // NSImage may be created and read on any thread; it's nil for data it can't read.
    let image = NSImage::with_data(&NSData::with_bytes(bytes))?;
    // An image with no readable representation has no size.
    let size = image.size();
    (size.width > 0.0 && size.height > 0.0).then_some(image)
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn decode(bytes: &[u8]) -> Option<rune_objc::Retained<rune_objc::app_kit::NSImage>> {
    decode_image(bytes)
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod mac;
#[cfg(target_os = "macos")]
use mac::apply;
#[cfg(any(feature = "png", target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod resize;
