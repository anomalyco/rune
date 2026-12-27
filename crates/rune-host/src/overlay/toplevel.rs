//! An overlay's last backing on a Wayland compositor with neither layer-shell nor an XWayland it
//! may use (GNOME without XWayland, or an overlay that takes keys or a pointer its host kept off
//! XWayland): an undecorated, transparent xdg toplevel. The protocol gives a toplevel no position,
//! stacking or way to keep off the dock, so it reports `placement` and `always_on_top` as
//! `Unsupported`; `click_through` stays `Supported` via `wl_surface.set_input_region`. It carries
//! the app's id, so the dock
//! groups it with the app rather than listing it alone. Wayland can't hide a toplevel: hidden
//! means destroyed, as for a layer surface.

use super::*;

impl OverlayCore {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn toplevel(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop) -> Option<Live> {
        let mut attrs = self.base_window_attributes(true);
        if let Some(id) = crate::app::app_id() {
            attrs = winit::platform::wayland::WindowAttributesExtWayland::with_name(attrs, id, id);
        }
        if matches!(self.options.placement, Some(OverlayPlacement::FullScreen)) {
            let monitor = crate::overlay::monitor_at(event_loop, &self.options.display, None);
            attrs = attrs.with_fullscreen(Some(winit::window::Fullscreen::Borderless(monitor)));
        }
        let window = match event_loop.create_window(attrs) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                self.fail(app, format!("could not create its window: {error}"));
                return None;
            }
        };
        self.dark = crate::platform::preferences::window_dark(&window, None);
        app.rt_mut().set_system_dark(self.dark);
        if self.cursor.is_none() { self.cursor = Some(crate::cursor::os::OsCursor::new()); }
        let input = self.options.input.resolved(self.interactive);
        apply_input_regions(&window, input, &[]);
        crate::sync::lock_unpoisoned(&self.shared.native).1 = toplevel_capabilities(input);
        let scale = crate::window::backing_scale(&window);
        self.attach(app, Backing::Window(window), scale)
    }

    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)] pub fn toplevel(&mut self, _app: &mut dyn OverlayApp, _event_loop: &ActiveEventLoop) -> Option<Live> {
        None
    }
}

/// Whether `window` is a Wayland toplevel, which is only ever an overlay's fallback backing.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn is_toplevel(window: &Window) -> bool {
    use winit::platform::wayland::WindowExtWayland;
    window.is_wayland()
}

/// Applies the resolved input mode and surface-local logical hit regions to a Wayland toplevel
/// overlay via `wl_surface.set_input_region`.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn apply_input_regions(window: &Window, input: OverlayInput, regions: &[[f32; 4]]) {
    match input {
        OverlayInput::All => { window.set_input_region(None).ok(); }
        OverlayInput::None | OverlayInput::Legacy => { window.set_input_region(Some(&[])).ok(); }
        OverlayInput::Regions => {
            let rects: Vec<[i32; 4]> = regions
                .iter()
                .filter_map(crate::platform::layer_shell::surface::wayland_input_rect)
                .collect();
            window.set_input_region(Some(&rects)).ok();
        }
    }
}

/// What a toplevel fallback with `input` can do: no capture exclusion, global pointer,
/// placement or stacking, keys only as the compositor focuses it, and full or per-region
/// click-through via `wl_surface.set_input_region`.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub fn toplevel_capabilities(_input: OverlayInput) -> crate::OverlayCapabilities {
    let unsupported = OverlaySupport::Unsupported;
    crate::OverlayCapabilities {
        placement: unsupported,
        always_on_top: unsupported,
        click_through: OverlaySupport::Supported,
        ..crate::OverlayCapabilities::placed(unsupported, unsupported, unsupported)
    }
}
