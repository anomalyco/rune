//! A window paint: the system redraw, or one the loop runs for it, and what the frame reads first.

use super::*;

/// Clears any latched quiet timer or resting app wake when an unrequested platform/OS expose
/// arrives (`Redraw::Idle`), so OS expose always draws and presents. On X11, an `Expose`
/// arriving while `Redraw::Asked` coalesces into the same `RedrawRequested` event, so
/// `QuietOrigin::App` is additionally disallowed on X11 (`allows_quiet_app_platform`).
#[inline]
pub(in crate::window) fn clear_quiet_on_expose(
    redraw: crate::window::surface::Redraw,
    timer_frame: &mut crate::window::surface::TimerFrame,
) {
    if redraw == crate::window::surface::Redraw::Idle {
        timer_frame.no_longer_quiet();
    }
}

impl Host {
    #[cfg(target_os = "macos")]
    pub(super) fn sync_macos_full_screen_if_changed(&mut self) {
        if self.win.as_ref().is_some_and(|l| l.native.full_screen.take()) {
            if let Some(l) = self.win.as_mut() {
                l.timer_frame.no_longer_quiet();
                l.loop_frame.touched();
                sync_chrome_core(self.app.rt_mut(), l, self.chrome, self.titlebar);
            }
            self.record_live_window_state();
        }
    }

    /// The system's paint (`RedrawRequested`), or one the loop runs for a window whose paint
    /// the system keeps putting off (`Redraw`).
    pub(in crate::window) fn paint(&mut self, event_loop: &ActiveEventLoop) {
        // An unrequested platform/OS expose arrives while `redraw` is `Idle`: clear any latched
        // quiet flag so OS expose always draws and presents.
        if let Some(l) = &mut self.win {
            clear_quiet_on_expose(l.redraw.get(), &mut l.timer_frame);
            l.timer_frame.drawn();
        }
        #[cfg(target_os = "windows")]
        let win32_satisfied = self.win.as_ref().is_some_and(|l| {
            l.native.compositor_pace.is_enabled()
                && l.redraw.get() == crate::window::surface::Redraw::Satisfied
        });
        // AppKit paints off its own display link; elsewhere a paint holds what it asks for.
        #[cfg(not(target_os = "macos"))]
        if let Some(l) = &self.win { l.redraw_step(RedrawEvent::Paint); }
        // `App::float_on_open`: release fixed min/max size limits on the first paint after the
        // first frame completes (after winit receives the Wayland frame callback confirming the
        // mapping commit was applied).
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(l) = &mut self.win {
            for effect in float_on_open::step(&mut l.native.float_on_open, float_on_open::Event::Paint) {
                match effect {
                    float_on_open::Effect::Release => {
                        float_on_open::release(&l.window, &self.options, self.geometry.min_size);
                        #[cfg(target_os = "linux")]
                        if self.wayland {
                            l.native.mode.commit_surface();
                        }
                    }
                    float_on_open::Effect::RequestRedraw => l.request_redraw(),
                }
            }
        }
        #[cfg(target_os = "macos")]
        let satisfied = self.win.as_ref().is_some_and(Win::take_redraw_on_paint);
        // A new accent, scroller style, light/dark, contrast, reduced-motion or double-click
        // preference asks every window to redraw.
        #[cfg(target_os = "windows")]
        let windows_tablet_changed;
        {
            let rt = self.app.rt_mut();
            rt.set_system_accent(crate::system_accent());
            sync_scroll_bars_if_changed(rt, self.args.scroll_bars);
            rt.set_system_text_scale(crate::platform::text_scale::cached());
            #[cfg(target_os = "macos")]
            rt.sync_os_hour_cycle(crate::platform::hour_cycle::cached());
            #[cfg(target_os = "windows")]
            {
                windows_tablet_changed = rt.sync_windows_tablet_mode_if_changed();
                rt.sync_windows_languages_if_changed();
                rt.sync_windows_hour_cycle_if_changed();
            }
            #[cfg(target_os = "linux")]
            {
                rt.set_system_reduced_motion(crate::platform::preferences::reduced_motion());
                rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
                let has_contrast = rt.system_contrast().is_some();
                rt.set_system_increased_contrast(crate::platform::preferences::increased_contrast_with(has_contrast));
                rt.set_system_double_click_interval(crate::platform::preferences::double_click_interval());
                rt.set_system_caret_blink(crate::platform::caret_blink::current());
                rt.sync_os_hour_cycle(crate::platform::hour_cycle::cached());
            }
            if self.args.theme.is_none() && let Some(dark) = self.win.as_ref().and_then(|l| crate::platform::preferences::desktop_dark(&l.window)) {
                rt.set_system_dark(dark);
            }
        }
        #[cfg(target_os = "windows")]
        if windows_tablet_changed && crate::platform::win32::touch_input::system_tablet_mode() {
            self.note_windows_tablet_mode();
        }
        if self.app.rt().text.needs_subpixel_detection() {
            self.sync_subpixel_order();
        }
        #[cfg(target_os = "linux")]
        self.apply_window_color_scheme();
        #[cfg(target_os = "macos")]
        self.sync_macos_full_screen_if_changed();
        // A `DisplayTick` that already drew and settled the queued work leaves a stale
        // `RedrawRequested` in winit's queue. Skip it while resting with nothing changed so it
        // cannot bump a coasting display link back to `Active` for a duplicate frame.
        #[cfg(target_os = "macos")]
        if satisfied && self.win.as_ref().is_some_and(|l| crate::window::Presented::is_valid(&l.presented) && !l.has_urgent_admission()) {
            let rt = self.app.rt();
            if !rt.stale() && !rt.live_pending() && !rt.text.async_fallbacks_ready() && !rt.has_pending_input() && !rt.has_pending_frame_captures() && !rt.has_pending_after_presented() && !self.window_motion_pending() && !self.opacity_moving() {
                return;
            }
        }
        #[cfg(target_os = "windows")]
        if win32_satisfied && self.win.as_ref().is_some_and(|l| crate::window::Presented::is_valid(&l.presented) && !l.has_urgent_admission() && !crate::platform::win32::repaint_owed(&l.window)) {
            let rt = self.app.rt();
            if !rt.stale() && !rt.live_pending() && !rt.text.async_fallbacks_ready() && !rt.has_pending_input() && !rt.has_pending_frame_captures() && !rt.has_pending_after_presented() && !self.window_motion_pending() && !self.opacity_moving() {
                if let Some(l) = &self.win { l.redraw_step(RedrawEvent::Painted); }
                return;
            }
        }
        // The window procedure asks for this paint when a caption button's hover or
        // press changes.
        #[cfg(target_os = "windows")]
        if let Some(l) = &self.win { sync_chrome_core(self.app.rt_mut(), l, self.chrome, self.titlebar); }
        // Wayland windows refresh chrome, desktop button layout, and configure state (decoration
        // mode, tiled edges, allowed actions, full screen, maximize) from winit's cached state
        // with no IPC.
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && let Some(l) = &self.win { sync_chrome_core(self.app.rt_mut(), l, self.chrome, self.titlebar); }
        // X11 `PropertyNotify` on EWMH/GTK WM-state atoms sets a per-window flag and asks for
        // `RedrawRequested`; sync chrome only when that flag fired, or refresh the caption without
        // an X11 round trip when the desktop's button layout changed (zero IPC on ordinary redraws).
        #[cfg(x11)]
        if !self.wayland && let Some(l) = &self.win {
            if winit::platform::x11::WindowExtX11::take_wm_state_changed(&*l.window) {
                sync_chrome_core(self.app.rt_mut(), l, self.chrome, self.titlebar);
            } else if l.native.own_frame
                && l.native.desktop_layout_gen.get() != crate::titlebar::linux::desktop_layout_generation()
            {
                chrome::sync_chrome_without_wm_query(self.app.rt_mut(), l, self.chrome, self.titlebar);
            }
        }
        #[cfg(target_os = "windows")]
        let _kb_changed = self.sync_windows_input_pane_inset();
        #[cfg(target_os = "windows")]
        let dm_keep_polling = self.flush_direct_manipulation();
        self.redraw();
        self.shell(event_loop);
        #[cfg(target_os = "windows")]
        self.sync_windows_input_pane_focus();
        #[cfg(target_os = "windows")]
        if dm_keep_polling && let Some(l) = &self.win && !l.waits_for_slot() && !l.paced() {
            l.request_redraw();
        }
        // What asked for a frame while it painted waits for the turn's end.
        #[cfg(not(target_os = "macos"))]
        if let Some(l) = &self.win { l.redraw_step(RedrawEvent::Painted); }
    }
}

/// Per-UI-thread cache of the last `scroll_bars::generation()` applied to each window runtime
/// (`RuntimeCore::residency_window_id()`), skipping `scroll_bars::current()` on steady frames via
/// a single atomic generation check.
struct PaintStampCache {
    front: (u64, u64),
    extra: Vec<(u64, u64)>,
    evict_next: usize,
}

impl PaintStampCache {
    const MAX_EXTRA: usize = 64;

    const fn new() -> Self {
        Self { front: (0, 0), extra: Vec::new(), evict_next: 0 }
    }

    #[inline]
    fn matches(&self, window_id: u64, stamp: u64) -> bool {
        if stamp == 0 || window_id == 0 {
            return false;
        }
        if self.front.0 == window_id {
            return self.front.1 == stamp;
        }
        self.extra.iter().any(|&(id, s)| id == window_id && s == stamp)
    }

    fn record(&mut self, window_id: u64, stamp: u64) {
        if stamp == 0 || window_id == 0 {
            return;
        }
        if self.front.0 == 0 || self.front.0 == window_id {
            self.front = (window_id, stamp);
            return;
        }
        if let Some(entry) = self.extra.iter_mut().find(|(id, _)| *id == window_id) {
            entry.1 = stamp;
            return;
        }
        if self.extra.len() >= Self::MAX_EXTRA {
            let slot = self.evict_next % Self::MAX_EXTRA;
            self.evict_next = self.evict_next.wrapping_add(1);
            self.extra[slot] = (window_id, stamp);
        } else {
            self.extra.push((window_id, stamp));
        }
    }
}

thread_local! {
    static SCROLL_BARS_STAMPS: std::cell::RefCell<PaintStampCache> =
        const { std::cell::RefCell::new(PaintStampCache::new()) };
}

fn sync_scroll_bars_if_changed(
    rt: &mut crate::runtime::RuntimeCore,
    override_bars: Option<crate::platform::scroll_bars::ScrollBars>,
) {
    let window_id = rt.residency_window_id();
    let before = crate::platform::scroll_bars::generation();
    if before != 0 && SCROLL_BARS_STAMPS.with(|c| c.borrow().matches(window_id, before)) {
        return;
    }
    rt.set_system_scroll_bars_state(
        crate::platform::scroll_bars::current().with_override(override_bars),
    );
    // Record `before` only if the generation was already non-zero and did not advance while
    // `current()` ran; a concurrent background update leaves the stamp uncached so the next paint
    // picks up the newer value without losing it.
    if before != 0 && crate::platform::scroll_bars::generation() == before {
        SCROLL_BARS_STAMPS.with(|c| c.borrow_mut().record(window_id, before));
    }
}

#[cfg(test)]
mod tests {
    use super::PaintStampCache;

    #[test]
    fn paint_stamp_cache_skips_matching_generation_and_resyncs_on_bump() {
        let mut cache = PaintStampCache::new();
        assert!(!cache.matches(1, 0), "stamp 0 never skips");
        assert!(!cache.matches(1, 1), "cold window must sync on first frame");

        cache.record(1, 1);
        assert!(cache.matches(1, 1), "steady frame skips when generation is unchanged");
        assert!(!cache.matches(1, 2), "bumped generation forces resync");
        assert!(!cache.matches(2, 1), "second window syncs independently");

        cache.record(2, 1);
        assert!(cache.matches(1, 1));
        assert!(cache.matches(2, 1));

        cache.record(1, 2);
        assert!(cache.matches(1, 2));
        assert!(!cache.matches(1, 1));
        assert!(cache.matches(2, 1));
    }

    #[test]
    fn paint_stamp_cache_bounds_extra_entries() {
        let mut cache = PaintStampCache::new();
        cache.record(1, 1);
        for id in 2..=(PaintStampCache::MAX_EXTRA as u64 + 10) {
            cache.record(id, 3);
        }
        assert!(cache.matches(1, 1), "front slot stays pinned");
        assert_eq!(cache.extra.len(), PaintStampCache::MAX_EXTRA);
        assert!(cache.matches(PaintStampCache::MAX_EXTRA as u64 + 10, 3));
    }
}
