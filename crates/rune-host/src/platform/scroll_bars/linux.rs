use super::SystemScrollBars;

#[cfg(feature = "dbus")]
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[cfg(feature = "dbus")]
#[doc(hidden)] pub fn generation() -> u64 {
    GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

#[cfg(feature = "dbus")]
#[doc(hidden)] pub fn bump_generation() {
    GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
}

#[cfg(feature = "dbus")]
#[doc(hidden)] pub fn current() -> SystemScrollBars {
    SystemScrollBars {
        bars: crate::platform::portal_appearance::scroll_bars(),
        ..SystemScrollBars::DEFAULT
    }
}

#[cfg(not(feature = "dbus"))]
static CACHED: crate::platform::preferences::CachedPref<super::ScrollBars> =
    crate::platform::preferences::CachedPref::new(SystemScrollBars::DEFAULT.bars);

#[cfg(not(feature = "dbus"))]
#[doc(hidden)] pub fn current() -> SystemScrollBars {
    let bars = CACHED.get_or_init_with(
        "rune-scroll-bars",
        crate::platform::preferences::CachedPref::<super::ScrollBars>::FIRST_ANSWER,
        || super::from_linux_overlay_scrolling(super::read_linux_fallback()),
        crate::platform::preferences::redraw_fallback_windows,
    );
    SystemScrollBars { bars, ..SystemScrollBars::DEFAULT }
}

#[cfg(not(feature = "dbus"))]
#[doc(hidden)] pub fn late_changed() -> bool {
    CACHED.late_changed()
}

#[doc(hidden)] pub fn reread() -> SystemScrollBars {
    current()
}

#[doc(hidden)] pub fn watch() {
    #[cfg(feature = "dbus")]
    crate::platform::portal_appearance::begin();
}

#[allow(unsafe_code)]
#[doc(hidden)] pub fn gnome_overlay_scrolling() -> Option<bool> {
    use std::ffi::{c_char, c_void};
    // SAFETY: `g_settings_get_boolean` matches GIO's C ABI; `with_gsettings` verifies schema and
    // key existence before instantiation, checks every pointer for null, and unrefs GLib objects.
    unsafe {
        crate::platform::preferences::with_gsettings(
            c"org.gnome.desktop.interface",
            c"overlay-scrolling",
            |gio, settings, key| {
                let get = gio
                    .get::<unsafe extern "C" fn(*mut c_void, *const c_char) -> i32>(
                        c"g_settings_get_boolean",
                    )
                    .ok()?;
                Some(get(settings, key) != 0)
            },
        )
    }
}
