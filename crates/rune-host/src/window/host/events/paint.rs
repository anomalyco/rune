//! A window paint: the system redraw, or one the loop runs for it, and what the frame reads first.

use super::*;

/// Clears any latched quiet timer or resting app wake when an unrequested platform/OS expose
/// arrives (`Redraw::Idle`), so OS expose always draws and presents. On X11, an `Expose`
/// arriving while `Redraw::Asked` coalesces into the same `RedrawRequested` event, so
/// `QuietOrigin::App` is additionally disallowed on X11 (`allows_quiet_app_platform`).
#[inline]
#[doc(hidden)] pub fn clear_quiet_on_expose(
    redraw: crate::window::surface::Redraw,
    timer_frame: &mut crate::window::surface::TimerFrame,
) {
    if redraw == crate::window::surface::Redraw::Idle {
        timer_frame.no_longer_quiet();
    }
}

impl Host {
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn sync_macos_full_screen_if_changed(&mut self) {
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
    /// Returns `true` while `Host::paint` is servicing an unsolicited OS/Wayland redraw
    /// (`Redraw::Idle` on paint entry, such as a Wayland configure commit or OS expose).
    #[inline]
    #[doc(hidden)] pub fn in_unsolicited_os_paint(&self) -> bool {
        PAINT_PROVENANCE.get() == PaintProvenance::UnsolicitedOs
    }

    /// Returns `true` while `Host::paint` is servicing a `RedrawRequested` callback (as opposed
    /// to an out-of-paint draw such as `first_frame_after_create`, `DisplayTick`, or a
    /// synchronous resize draw).
    #[cfg(target_os = "macos")]
    #[inline]
    #[doc(hidden)] pub fn in_paint(&self) -> bool {
        PAINT_PROVENANCE.get() != PaintProvenance::Outside
    }

    #[doc(hidden)] pub fn paint(&mut self, event_loop: &ActiveEventLoop) {
        // An unrequested platform/OS expose or Wayland configure arrives while `redraw` is `Idle`:
        // record unsolicited OS provenance for the duration of this paint and clear any latched
        // quiet flag so OS expose and Wayland configure commits always draw and present.
        let unsolicited_os = self
            .win
            .as_ref()
            .is_some_and(|l| l.redraw.get() == crate::window::surface::Redraw::Idle);
        let _paint_provenance = PaintProvenanceGuard::enter(if unsolicited_os {
            PaintProvenance::UnsolicitedOs
        } else {
            PaintProvenance::Requested
        });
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
            if self.args.theme.is_none() && let Some(dark) = self.win.as_ref().and_then(|l| crate::platform::preferences::desktop_dark(&l.window)) {
                rt.set_system_dark(dark);
            }
            let dark = rt.env.system_dark;
            rt.set_system_accent(crate::platform::accent::current_for_scheme(self.color_scheme, dark));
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
            #[cfg(not(any(target_os = "linux", target_arch = "wasm32")))]
            crate::platform::caret_blink::sync_if_overridden(rt);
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
        }
        #[cfg(target_os = "windows")]
        if windows_tablet_changed && crate::platform::win32::touch_input::system_tablet_mode() {
            self.note_windows_tablet_mode();
        }
        #[cfg(target_os = "windows")]
        let font_smoothing_gen_changed = self.app.rt_mut().sync_system_font_smoothing_if_changed();
        #[cfg(not(target_os = "windows"))]
        let font_smoothing_gen_changed = false;
        if font_smoothing_gen_changed || self.app.rt().text.needs_subpixel_detection() {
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
        let demote_skip = unsolicited_os
            && self.rest == crate::window::Rest::Idle
            && self.win.as_mut().is_some_and(|l| l.native.demote_expose.consume_if_within(crate::time::now()));
        #[cfg(target_os = "macos")]
        if !demote_skip && let Some(l) = self.win.as_mut() {
            l.native.demote_expose.clear();
        }
        #[cfg(target_os = "macos")]
        if (satisfied || demote_skip) && self.win.as_ref().is_some_and(|l| crate::window::Presented::is_valid(&l.presented) && !l.has_urgent_admission() && !l.native.momentum_pace.has_pending()) {
            let rt = self.app.rt();
            if !rt.stale() && !rt.live_pending() && !rt.text.async_fallbacks_ready() && !rt.has_pending_input() && !rt.drag_ends_pending() && !rt.has_pending_frame_captures() && !rt.has_pending_after_presented() && !self.window_motion_pending() && !self.opacity_moving() {
                return;
            }
        }
        #[cfg(target_os = "windows")]
        if win32_satisfied && self.win.as_ref().is_some_and(|l| crate::window::Presented::is_valid(&l.presented) && !l.has_urgent_admission() && !crate::platform::win32::repaint_owed(&l.window)) {
            let rt = self.app.rt();
            if !rt.stale() && !rt.live_pending() && !rt.text.async_fallbacks_ready() && !rt.has_pending_input() && !rt.drag_ends_pending() && !rt.has_pending_frame_captures() && !rt.has_pending_after_presented() && !self.window_motion_pending() && !self.opacity_moving() {
                if let Some(l) = &self.win { l.redraw_step(RedrawEvent::Painted); }
                return;
            }
        }
        // The window procedure asks for this paint when a caption button's hover or
        // press changes; skip full chrome sync when caption, maximize/fullscreen, scale, and
        // titlebar state are unchanged since the previous paint.
        #[cfg(target_os = "windows")]
        if let Some(l) = &self.win {
            sync_windows_chrome_if_changed(self.app.rt_mut(), l, self.chrome, self.titlebar);
        }
        // Wayland windows refresh chrome, desktop button layout, and configure state (decoration
        // mode, tiled edges, allowed actions, full screen, maximize) from winit's cached state
        // with no IPC; skip full chrome sync when none of those inputs changed.
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland
            && let Some(l) = &self.win
            && sync_wayland_chrome_if_changed(self.app.rt_mut(), l, self.chrome, self.titlebar)
        {
            self.sync_corner_radius_points(l);
        }
        // X11 `PropertyNotify` on EWMH/GTK WM-state atoms sets a per-window flag and asks for
        // `RedrawRequested`; sync chrome only when that flag fired, or refresh the caption without
        // an X11 round trip when the desktop's button layout changed (zero IPC on ordinary redraws).
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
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
            let mut pace = l.native.settle_pace.get();
            let had = pace.unchanged_cooldown_until.is_some();
            let deferred = had && pace.defer_unchanged_cooldown(crate::time::now());
            if had {
                l.native.settle_pace.set(pace);
            }
            if !deferred {
                l.request_redraw();
            }
        }
        // What asked for a frame while it painted waits for the turn's end.
        #[cfg(not(target_os = "macos"))]
        if let Some(l) = &self.win { l.redraw_step(RedrawEvent::Painted); }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PaintProvenance {
    #[default]
    Outside,
    Requested,
    UnsolicitedOs,
}

thread_local! {
    static PAINT_PROVENANCE: std::cell::Cell<PaintProvenance> =
        const { std::cell::Cell::new(PaintProvenance::Outside) };
}

struct PaintProvenanceGuard(PaintProvenance);

impl PaintProvenanceGuard {
    #[inline]
    fn enter(provenance: PaintProvenance) -> Self {
        Self(PAINT_PROVENANCE.replace(provenance))
    }
}

impl Drop for PaintProvenanceGuard {
    #[inline]
    fn drop(&mut self) {
        PAINT_PROVENANCE.set(self.0);
    }
}

/// Bounded per-UI-thread cache keyed by `RuntimeCore::residency_window_id()` (`0` never caches),
/// skipping redundant per-paint platform queries when the window's observed key is unchanged.
struct PaintKeyCache<K> {
    front: Option<(u64, K)>,
    extra: Vec<(u64, K)>,
    evict_next: usize,
}

impl<K: Copy + PartialEq> PaintKeyCache<K> {
    const MAX_EXTRA: usize = 64;

    const fn new() -> Self {
        Self { front: None, extra: Vec::new(), evict_next: 0 }
    }

    #[inline]
    fn matches(&self, window_id: u64, key: K) -> bool {
        if window_id == 0 {
            return false;
        }
        if let Some((id, k)) = self.front
            && id == window_id
        {
            return k == key;
        }
        self.extra.iter().any(|&(id, k)| id == window_id && k == key)
    }

    fn record(&mut self, window_id: u64, key: K) {
        if window_id == 0 {
            return;
        }
        if self.front.is_none() || matches!(self.front, Some((id, _)) if id == window_id) {
            self.front = Some((window_id, key));
            return;
        }
        if let Some(entry) = self.extra.iter_mut().find(|(id, _)| *id == window_id) {
            entry.1 = key;
            return;
        }
        if self.extra.len() >= Self::MAX_EXTRA {
            let slot = self.evict_next % Self::MAX_EXTRA;
            self.evict_next = self.evict_next.wrapping_add(1);
            self.extra[slot] = (window_id, key);
        } else {
            self.extra.push((window_id, key));
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
type PaintStampCache = PaintKeyCache<u64>;

thread_local! {
    static SCROLL_BARS_STAMPS: std::cell::RefCell<PaintKeyCache<u64>> =
        const { std::cell::RefCell::new(PaintKeyCache::new()) };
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

#[cfg(target_os = "windows")]
#[derive(Clone, Copy, PartialEq)]
struct WinChromeKey {
    full_screen: bool,
    maximized: bool,
    scale_bits: u32,
    titlebar_set: crate::titlebar::TitlebarSet,
    caption: Option<crate::titlebar::Caption>,
    rtl: bool,
}

#[cfg(target_os = "windows")]
thread_local! {
    static WIN_CHROME_STAMPS: std::cell::RefCell<PaintKeyCache<WinChromeKey>> =
        const { std::cell::RefCell::new(PaintKeyCache::new()) };
}

#[cfg(target_os = "windows")]
fn win_chrome_key(rt: &crate::runtime::RuntimeCore, l: &crate::window::surface::Win) -> WinChromeKey {
    WinChromeKey {
        full_screen: l.is_full_screen(),
        maximized: l.is_maximized(),
        scale_bits: (l.window.scale_factor() as f32).to_bits(),
        titlebar_set: rt.titlebar_set(),
        caption: l.native.frame.as_ref().map(|f| f.caption(&l.window)),
        rtl: crate::labels::rtl(),
    }
}

#[cfg(target_os = "windows")]
fn sync_windows_chrome_if_changed(
    rt: &mut crate::runtime::RuntimeCore,
    l: &crate::window::surface::Win,
    chrome: crate::app::Chrome,
    titlebar: Option<crate::Titlebar>,
) {
    let window_id = rt.residency_window_id();
    let key = win_chrome_key(rt, l);
    if WIN_CHROME_STAMPS.with(|c| c.borrow().matches(window_id, key)) {
        return;
    }
    sync_chrome_core(rt, l, chrome, titlebar);
    let after = win_chrome_key(rt, l);
    WIN_CHROME_STAMPS.with(|c| c.borrow_mut().record(window_id, after));
}

#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[derive(Clone, Copy, PartialEq)]
struct WaylandChromeKey {
    wm: crate::WindowManagerState,
    maximized: bool,
    full_screen: bool,
    resizable: bool,
    scale_bits: u32,
    layout_gen: u64,
    own_frame: bool,
    csd_alpha: bool,
    titlebar_set: crate::titlebar::TitlebarSet,
    resize_edges: (crate::ResizeEdges, bool),
    rtl: bool,
}

#[cfg(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
impl WaylandChromeKey {
    fn from_parts(
        wm: crate::WindowManagerState,
        maximized: bool,
        full_screen: bool,
        resizable: bool,
        scale_factor: f32,
        layout_gen: u64,
        own_frame: bool,
        forced_native_frame: bool,
        alpha_mode: rune_gpu::CompositeAlphaMode,
        titlebar_set: crate::titlebar::TitlebarSet,
        resize_edges: (crate::ResizeEdges, bool),
        rtl: bool,
    ) -> Self {
        Self {
            wm,
            maximized,
            full_screen,
            resizable,
            scale_bits: scale_factor.to_bits(),
            layout_gen,
            own_frame: crate::titlebar::linux::effective_own_frame(
                own_frame,
                forced_native_frame,
                true,
                wm.decoration_mode,
            ),
            csd_alpha: crate::window::surface::corners::surface_has_csd_alpha(alpha_mode),
            titlebar_set,
            resize_edges,
            rtl,
        }
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
thread_local! {
    static WAYLAND_CHROME_STAMPS: std::cell::RefCell<PaintKeyCache<WaylandChromeKey>> =
        const { std::cell::RefCell::new(PaintKeyCache::new()) };
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
fn sync_wayland_chrome_if_changed(
    rt: &mut crate::runtime::RuntimeCore,
    l: &crate::window::surface::Win,
    chrome: crate::app::Chrome,
    titlebar: Option<crate::Titlebar>,
) -> bool {
    let window_id = rt.residency_window_id();
    let wm = chrome::linux_wm_state::read_wayland(&l.window);
    let key = WaylandChromeKey::from_parts(
        wm,
        l.is_maximized(),
        l.is_full_screen(),
        l.window.is_resizable(),
        l.window.scale_factor() as f32,
        crate::titlebar::linux::desktop_layout_generation(),
        l.native.own_frame,
        l.native.forced_native_frame,
        l.config.alpha_mode,
        rt.titlebar_set(),
        rt.resize_edges_config(),
        crate::labels::rtl(),
    );
    if WAYLAND_CHROME_STAMPS.with(|c| c.borrow().matches(window_id, key)) {
        return false;
    }
    sync_chrome_core(rt, l, chrome, titlebar);
    WAYLAND_CHROME_STAMPS.with(|c| c.borrow_mut().record(window_id, key));
    true
}

#[cfg(test)]
mod tests {
    use super::{
        PAINT_PROVENANCE, PaintKeyCache, PaintProvenance, PaintProvenanceGuard, PaintStampCache,
        WaylandChromeKey,
    };

    #[test]
    fn paint_provenance_guard_tracks_unsolicited_os_and_restores_on_drop() {
        assert_eq!(PAINT_PROVENANCE.get(), PaintProvenance::Outside);
        {
            let _outer = PaintProvenanceGuard::enter(PaintProvenance::UnsolicitedOs);
            assert_eq!(PAINT_PROVENANCE.get(), PaintProvenance::UnsolicitedOs);
            {
                let _inner = PaintProvenanceGuard::enter(PaintProvenance::Requested);
                assert_eq!(PAINT_PROVENANCE.get(), PaintProvenance::Requested);
            }
            assert_eq!(PAINT_PROVENANCE.get(), PaintProvenance::UnsolicitedOs);
        }
        assert_eq!(PAINT_PROVENANCE.get(), PaintProvenance::Outside);
    }

    #[test]
    fn paint_stamp_cache_skips_matching_generation_and_resyncs_on_bump() {
        let mut cache = PaintStampCache::new();
        assert!(!cache.matches(0, 1), "window_id 0 never skips");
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

    #[test]
    fn wayland_chrome_key_invalidates_on_decoration_mode_and_csd_alpha_changes() {
        use crate::titlebar::TitlebarSet;
        use crate::{DecorationMode, ResizeEdges, WindowManagerState};
        use rune_gpu::CompositeAlphaMode::{Auto, Inherit, Opaque, PostMultiplied, PreMultiplied};

        let make = |own_frame: bool, forced_native: bool, mode: DecorationMode, alpha| {
            WaylandChromeKey::from_parts(
                WindowManagerState::default().with_decoration_mode(mode),
                false,
                false,
                true,
                1.0,
                1,
                own_frame,
                forced_native,
                alpha,
                TitlebarSet::default(),
                (ResizeEdges::Auto, false),
                false,
            )
        };

        let mut cache = PaintKeyCache::new();
        let initial_server = make(false, false, DecorationMode::Server, Opaque);
        assert!(!initial_server.own_frame);
        assert!(!initial_server.csd_alpha);
        cache.record(1, initial_server);

        let client_opaque = make(false, false, DecorationMode::Client, Opaque);
        assert!(client_opaque.own_frame);
        assert!(!client_opaque.csd_alpha);
        assert!(!cache.matches(1, client_opaque));
        cache.record(1, client_opaque);

        // Vulkan `Auto` stays opaque for CSD corner rounding so an optimistic-SSD GPU surface
        // never gets rounded corner clears onto an opaque swapchain.
        let client_auto = make(false, false, DecorationMode::Client, Auto);
        assert!(!client_auto.csd_alpha);
        assert!(cache.matches(1, client_auto));

        // CPU-first (`Opaque`) -> GPU (`PreMultiplied`) handover invalidates the chrome key so
        // `caption.csd_radius` and the floating border ring resync on the next paint.
        for alpha in [PreMultiplied, PostMultiplied, Inherit] {
            let client_alpha = make(false, false, DecorationMode::Client, alpha);
            assert!(client_alpha.csd_alpha);
            assert!(!cache.matches(1, client_alpha));
        }
        let client_pre = make(false, false, DecorationMode::Client, PreMultiplied);
        cache.record(1, client_pre);

        // Live Client -> Server transition clears effective own_frame and invalidates the cache.
        let back_to_server = make(false, false, DecorationMode::Server, PreMultiplied);
        assert!(!back_to_server.own_frame);
        assert!(!cache.matches(1, back_to_server));

        // Confirmed Wayland Server overrides creation-time own_frame; Unknown preserves it.
        assert!(!make(true, false, DecorationMode::Server, PreMultiplied).own_frame);
        assert!(make(true, false, DecorationMode::Unknown, PreMultiplied).own_frame);

        // RUNE_LINUX_FRAME=0 suppresses the Wayland Client fallback.
        let forced_native = make(false, true, DecorationMode::Client, PreMultiplied);
        assert!(!forced_native.own_frame);
    }
}
