//! Native window creation, surface parking/unparking, and `release_gpu_when_hidden` /
//! `release_gpu_after` GPU return for overlays.

use crate::overlay::*;

impl OverlayCore {
    /// Shared undecorated always-on-top window attributes for every window-backed overlay path.
    #[doc(hidden)] pub fn base_window_attributes(&self, transparent: bool) -> winit::window::WindowAttributes {
        Window::default_attributes()
            .with_title(self.name)
            .with_inner_size(LogicalSize::new(self.at.size.0 as f64, self.at.size.1 as f64))
            .with_decorations(false)
            .with_resizable(false)
            .with_transparent(transparent)
            .with_active(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
    }

    /// Makes the native window: on macOS with its GPU surface (`live`), which binds winit's view
    /// before the view moves into the panel; elsewhere without one (`parked`).
    #[doc(hidden)] pub fn window(&mut self, app: &mut dyn OverlayApp, event_loop: &ActiveEventLoop) -> Option<()> {
        let mut attrs = self.base_window_attributes(true).with_visible(false);
        if let Some(p) = position(event_loop, self.at, &self.options, self.pointer_edge) {
            attrs = attrs.with_position(p);
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        {
            use winit::platform::x11::{WindowAttributesExtX11, WindowType};
            attrs = attrs.with_override_redirect(true).with_x11_window_type(vec![WindowType::Notification]);
            if let Some(id) = crate::app::app_id() {
                attrs = attrs.with_name(id, id);
            }
        }
        #[cfg(target_os = "windows")]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            // DirectComposition draws the overlay (`Gpu::instance`); without a redirection bitmap
            // nothing under it paints the window black.
            attrs = attrs.with_skip_taskbar(true).with_undecorated_shadow(false).with_no_redirection_bitmap(true).with_drag_and_drop(false);
        }
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::WindowAttributesExtMacOS;
            attrs = attrs.with_has_shadow(false);
        }
        #[cfg(target_os = "windows")]
        let created = crate::platform::win32::dark_mode::with_system_theme_query(|| event_loop.create_window(attrs));
        #[cfg(not(target_os = "windows"))]
        let created = event_loop.create_window(attrs);
        let window = match created {
            Ok(window) => Arc::new(window),
            Err(error) => {
                self.fail(app, format!("could not create its window: {error}"));
                return None;
            }
        };
        crate::window::displays::track(&window);
        #[cfg(target_os = "macos")]
        crate::overlay::runtime_hooks::shell_presenters::native_menu_adopt_standard_view();
        self.dark = crate::platform::preferences::window_dark(&window, None);
        app.rt_mut().set_system_dark(self.dark);
        #[cfg(target_os = "macos")]
        {
            let dark = self.dark;
            self.accent_changed(app.rt_mut(), crate::platform::accent::current_for(dark));
        }
        if self.cursor.is_none() { self.cursor = Some(crate::cursor::os::OsCursor::new()); }
        // The surface first: on macOS it binds winit's view and its layer, which then move
        // into the panel.
        #[cfg(target_os = "macos")]
        let live = self.attach(app, Backing::Window(window.clone()), crate::window::backing_scale(&window))?;
        #[cfg(target_os = "macos")]
        {
            let wake = crate::sync::lock_unpoisoned(&self.shared.wake).clone();
            let Some(panel) = crate::platform::macos::Panel::adopt(&window, self.at, self.interactive, &self.options, self.pointer_edge, self.macos_color_space, self.wide_color, wake) else {
                crate::overlay::surface::clear_detached_render_tier(app.rt_mut());
                return None;
            };
            self.panel = Some(panel);
            let panel = self.panel.as_ref().unwrap();
            if let Some(level) = self.macos_level { panel.set_level(level); }
            let native = (Some(panel.window_number()), crate::OverlayCapabilities::placed(
                panel.capture_exclusion(), keys::keys_support(self.options.keys, true), OverlaySupport::Supported,
            ));
            *crate::sync::lock_unpoisoned(&self.shared.native) = native;
        }
        #[cfg(not(target_os = "macos"))]
        {
            window.set_cursor_hittest(self.options.input.resolved(self.interactive) == OverlayInput::All).ok();
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            {
                let wake = crate::sync::lock_unpoisoned(&self.shared.wake).clone();
                self.x11 = crate::platform::x11::overlay::InputWindow::new(
                    &window,
                    wake,
                    self.options.input.resolved(self.interactive),
                    crate::input::pointer_observer::FollowMode::from_options(&self.options),
                    self.options.keys,
                );
                if self.options.input == OverlayInput::Regions && self.x11.is_none() { return None; }
                self.x11_drag_window = crate::platform::x11::drag_source::WindowGuard::register(&window);
                crate::sync::lock_unpoisoned(&self.shared.native).1 = crate::OverlayCapabilities::placed(
                    OverlaySupport::Unsupported, keys::keys_support(self.options.keys, self.x11.is_some()), OverlaySupport::Supported,
                );
            }
            #[cfg(target_os = "windows")]
            {
                let wake = crate::sync::lock_unpoisoned(&self.shared.wake).clone();
                match crate::platform::win32::OverlayWindow::new(&window, self.interactive, &self.options, wake.clone()) {
                    Ok(native) => self.native = Some(native),
                    Err(error) => {
                        self.fail(app, error);
                        return None;
                    }
                }
                if self.options.keys.takes_keys() {
                    crate::platform::win32::wm_paste::install(&window, move || {
                        if let Some(w) = &wake {
                            w();
                        }
                    });
                }
                crate::sync::lock_unpoisoned(&self.shared.native).1 = crate::OverlayCapabilities::placed(
                    self.native.as_ref().unwrap().capture_exclusion(), keys::keys_support(self.options.keys, true), OverlaySupport::Supported,
                );
            }
        }
        self.place_window(app.rt_mut(), event_loop, &window);
        #[cfg(target_os = "macos")]
        self.surface.made(live);
        #[cfg(not(target_os = "macos"))]
        self.surface.park(Backing::Window(window));
        self.sync_raw_handles();
        Some(())
    }

    /// The parked window's GPU surface, and the device for the first surface. Failing, the
    /// window stays parked for the next show to try again.
    #[doc(hidden)] pub fn unpark(&mut self, app: &mut dyn OverlayApp) -> Option<Live> {
        let Some(Backing::Window(window)) = self.surface.take_parked() else { return None };
        let live = self.attach(app, Backing::Window(window.clone()), crate::window::backing_scale(&window));
        if live.is_none() { self.surface.park(Backing::Window(window)); }
        live
    }

    /// `release_gpu_when_hidden` or `release_gpu_after` (see `Release::new`).
    #[doc(hidden)] pub fn defers_gpu(&self) -> bool { self.release != Release::Keep }

    /// Whether this non-prewarmed overlay is hidden with its GPU surface given back, so CPU
    /// glyph/icon masks placed by a hidden commit should be dropped again.
    #[doc(hidden)] pub fn masks_released(&self) -> bool {
        !self.options.prewarm && self.presence.gpu_released(self.release)
    }

    /// `release_gpu_when_hidden`: the hidden overlay gives back its surface, swapchain and
    /// renderer, and its hold on the GPU device, which waits a while for the next surface
    /// (`render::park_gpu`) once no other surface draws with it. The
    /// window stays parked on X11 only. On Windows a hidden topmost window, often
    /// display-sized, in a process that draws with DXGI is enough for game capture tools such
    /// as NVIDIA's Instant Replay to take the app for the running game; on macOS 27 hidden
    /// screen-sized panels that join every Space empty Mission Control's Space thumbnails.
    /// There the window goes too, and the next show makes a new one.
    #[doc(hidden)] pub fn park(&mut self) {
        self.assert_no_live_frame_texture();
        self.rest = crate::window::Rest::Rested;
        #[cfg(target_os = "windows")]
        if self.has_cpu() {
            self.release();
            return;
        }
        if let Some(live) = self.surface.live() {
            if !matches!(live.backing, Backing::Window(_)) { return; }
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            self.release();
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            {
                let Some(Live {
                    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                    wayland_present,
                    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                    native_views,
                    alpha, surface, backing, ..
                }) = self.surface.take_live() else { return };
                // The surface goes before the device that made it and the window it draws into.
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                drop((native_views, wayland_present));
                drop(alpha);
                drop(surface);
                self.surface.park(backing);
                self.sync_raw_handles();
            }
        }
        // The device goes to the next surface rather than with this one; one another
        // surface still draws with stays there, polled without waiting so finished frames
        // retire now and anything still in flight retires on a later turn.
        let latch = self.terminal_loss.latch().cloned();
        match (self.gpu.take(), self.renderer.take()) {
            (Some(gpu), Some(renderer)) => match Arc::try_unwrap(gpu) {
                Ok(gpu) => {
                    self.retire.clear();
                    if let Some(latch) = &latch {
                        // Never park a Terminal-latch-bound (or failed) GPU into the global warm
                        // slot: 5-minute expiry would falsely trip the latch or hand it to another
                        // owner. Detach cleanly and drop it instead.
                        gpu.prepare_clean_drop_for(latch, true);
                        drop((renderer, gpu));
                    } else {
                        crate::render::park_gpu(gpu, renderer);
                    }
                }
                Err(gpu) => {
                    if let Some(latch) = &latch {
                        gpu.detach_terminal_latch(latch);
                    }
                    drop(renderer);
                    self.retire.retire_now(&gpu, crate::time::now());
                }
            },
            (Some(gpu), None) => {
                if Arc::strong_count(&gpu) > 1 {
                    if let Some(latch) = &latch {
                        gpu.detach_terminal_latch(latch);
                    }
                    self.retire.retire_now(&gpu, crate::time::now());
                } else {
                    if let Some(latch) = &latch {
                        gpu.prepare_clean_drop_for(latch, true);
                    }
                    self.retire.clear();
                }
            }
            (None, renderer) => drop(renderer),
        }
        *crate::sync::lock_unpoisoned(&self.shared.surface) = None;
    }
}
