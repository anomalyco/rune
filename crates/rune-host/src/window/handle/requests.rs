//! Window requests on [`WindowHandle`]: stacking level, capture exclusion, keep-awake,
//! position, size, visibility, activation, and raw native handles.

use super::*;

const CLICK_THROUGH_FALSE: u8 = 1;
const CLICK_THROUGH_TRUE: u8 = 2;

/// Desired vs last committed click-through state guarded by a monotonic generation counter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ClickThroughState {
    generation: u64,
    committed_gen: u64,
    desired: u8,
    committed: u8,
}

#[cfg(any(test, feature = "test-hooks"))]
impl ClickThroughState {
    #[doc(hidden)] pub const fn generation(self) -> u64 { self.generation }
}

const fn encode_click_through_slot(click_through: bool) -> u8 {
    if click_through { CLICK_THROUGH_TRUE } else { CLICK_THROUGH_FALSE }
}

const fn decode_click_through_slot(raw: u8) -> Option<bool> {
    match raw {
        CLICK_THROUGH_FALSE => Some(false),
        CLICK_THROUGH_TRUE => Some(true),
        _ => None,
    }
}

/// Resolves an optional macOS `NSWindow.CollectionBehavior` mask for runtime application on an
/// ordinary window (`None` restores `NSWindowCollectionBehavior::Default`, i.e. `0`).
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub const fn resolve_window_collection_behavior(behavior: Option<usize>) -> usize {
    match behavior {
        Some(bits) => crate::window::spec::options::sanitize_collection_behavior(bits),
        None => 0,
    }
}

impl NativeWindow {
    #[doc(hidden)] pub fn gpu_adapter_info(&self) -> Option<rune_gpu::AdapterInfo> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        crate::sync::lock_unpoisoned(&self.gpu_adapter_info).as_deref().cloned()
    }
}

impl WindowHandle {
    /// Identity of the live GPU adapter currently backing this window, or `None` when drawing on
    /// `CpuPainter`, in headless runs, before a GPU attaches, or while the GPU is released or
    /// lost. Safe to call from any thread.
    pub fn gpu_adapter_info(&self) -> Option<rune_gpu::AdapterInfo> {
        self.native.gpu_adapter_info()
    }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn set_gpu_adapter_info(&self, info: Option<Arc<rune_gpu::AdapterInfo>>) {
        *crate::sync::lock_unpoisoned(&self.native.gpu_adapter_info) = info;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn native_for_test(&self) -> &Arc<NativeWindow> {
        &self.native
    }
    pub fn set_always_on_top(&self, on: bool) { self.send(move |slot| WakeEvent::Level(slot, on)); }
    /// Sets whether this window is excluded from screen captures, retained across native
    /// recreation and overriding any creation-time `exclude_from_capture` option.
    ///
    /// On Windows, calls `SetWindowDisplayAffinity` with `WDA_EXCLUDEFROMCAPTURE` (`true`) or
    /// `WDA_NONE` (`false`). On macOS, sets `NSWindow.sharingType` to `NSWindowSharingNone`
    /// (`true`) or `NSWindowSharingReadOnly` (`false`), or updates a nonactivating panel's
    /// presence state (applied while shown). On Android, adds or clears
    /// `WindowManager.LayoutParams.FLAG_SECURE` on the hosting `Activity` window and updates
    /// `RuneView`'s `SurfaceView.setSecure` flag live without recreating the `Activity` (active
    /// while any visible in-activity page requests it). Ignored on Linux, iOS, and web.
    ///
    /// Safe to call from any thread; requests made before the window starts apply once it does.
    /// Capture exclusion is native best effort, not a security boundary; on macOS, capture
    /// clients should also filter [`Self::window_number`].
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("notes", AppSpec::new("Notes", (480.0, 360.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.set_exclude_from_capture(true));
    /// let _ = spec;
    /// ```
    pub fn set_exclude_from_capture(&self, exclude: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        self.send(move |slot| WakeEvent::ExcludeFromCapture(slot, exclude));
        #[cfg(target_arch = "wasm32")]
        let _ = exclude;
    }
    /// Sets or clears this window's macOS `NSWindow.collectionBehavior` bit mask at runtime,
    /// retained across native recreation and overriding
    /// [`MacWindowOptions::collection_behavior`](crate::MacWindowOptions::collection_behavior).
    ///
    /// Passing `Some(bits)` replaces the existing mask (clearing `CanJoinAllSpaces` when both
    /// `CanJoinAllSpaces` (`1 << 0`) and `MoveToActiveSpace` (`1 << 1`) are set). Passing `None`
    /// restores `NSWindowCollectionBehavior::Default` (`0`) for ordinary windows, or Rune's
    /// default panel mask for non-activating panels.
    ///
    /// Safe to call from any thread; requests made before the window starts apply before first
    /// order-in. Ignored when closed and on non-macOS, headless, and web runs.
    pub fn set_collection_behavior(&self, behavior: Option<usize>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.is_closed() {
                return;
            }
            *crate::sync::lock_unpoisoned(&self.native.collection_behavior) = Some(behavior);
            self.send(move |slot| WakeEvent::CollectionBehavior(slot, behavior));
        }
        #[cfg(target_arch = "wasm32")]
        let _ = behavior;
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn collection_behavior_override(&self) -> Option<Option<usize>> {
        *crate::sync::lock_unpoisoned(&self.native.collection_behavior)
    }
    fn read_click_through_state(&self) -> ClickThroughState {
        *crate::sync::lock_unpoisoned(&self.native.click_through_state)
    }
    #[doc(hidden)] pub fn record_click_through_pending(&self, click_through: bool) -> ClickThroughState {
        let mut st = crate::sync::lock_unpoisoned(&self.native.click_through_state);
        st.generation = st.generation.wrapping_add(1);
        st.desired = encode_click_through_slot(click_through);
        self.native.click_through.store(click_through, Ordering::Release);
        *st
    }
    fn record_click_through_committed(&self, click_through: bool) {
        let mut st = crate::sync::lock_unpoisoned(&self.native.click_through_state);
        let slot = encode_click_through_slot(click_through);
        st.generation = st.generation.wrapping_add(1);
        st.committed_gen = st.generation;
        st.desired = slot;
        st.committed = slot;
        self.native.click_through.store(click_through, Ordering::Release);
    }
    fn commit_click_through(&self, expected_gen: u64, click_through: bool) -> Option<ClickThroughState> {
        let mut st = crate::sync::lock_unpoisoned(&self.native.click_through_state);
        if expected_gen >= st.committed_gen {
            st.committed = encode_click_through_slot(click_through);
            st.committed_gen = expected_gen;
        }
        if st.generation == expected_gen {
            self.native.click_through.store(click_through, Ordering::Release);
            None
        } else {
            Some(*st)
        }
    }
    #[doc(hidden)] pub fn fail_click_through(&self, expected_gen: u64) -> Option<ClickThroughState> {
        let mut st = crate::sync::lock_unpoisoned(&self.native.click_through_state);
        if st.generation != expected_gen {
            return Some(*st);
        }
        if st.desired != st.committed {
            st.desired = st.committed;
            st.generation = st.generation.wrapping_add(1);
        }
        self.native.click_through.store(
            decode_click_through_slot(st.committed).unwrap_or(false),
            Ordering::Release,
        );
        None
    }
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn mark_click_through_committed(&self, click_through: bool) {
        let mut st = crate::sync::lock_unpoisoned(&self.native.click_through_state);
        st.committed = encode_click_through_slot(click_through);
        st.committed_gen = st.generation;
    }
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn seed_click_through(&self, default: bool) -> bool {
        let mut st = crate::sync::lock_unpoisoned(&self.native.click_through_state);
        if let Some(existing) = decode_click_through_slot(st.desired) {
            return existing;
        }
        let slot = encode_click_through_slot(default);
        st.generation = st.generation.wrapping_add(1);
        st.committed_gen = st.generation;
        st.desired = slot;
        st.committed = slot;
        self.native.click_through.store(default, Ordering::Release);
        default
    }
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn resolve_click_through(&self, fallback: bool) -> bool {
        decode_click_through_slot(self.read_click_through_state().desired).unwrap_or(fallback)
    }
    fn converge_click_through_with(
        &self,
        mut st: ClickThroughState,
        fallback: bool,
        mut apply: impl FnMut(bool) -> Result<(), String>,
    ) -> Result<bool, String> {
        loop {
            let target = decode_click_through_slot(st.desired).unwrap_or(fallback);
            match apply(target) {
                Ok(()) => match self.commit_click_through(st.generation, target) {
                    None => return Ok(target),
                    Some(latest) => st = latest,
                },
                Err(err) => match self.fail_click_through(st.generation) {
                    None => return Err(err),
                    Some(latest) => st = latest,
                },
            }
        }
    }
    /// Publishes `click_through` before invoking `apply` (without holding a lock across `apply`),
    /// converges onto any newer generation written in flight, and on a stable-generation failure
    /// restores the last committed state (never an uncommitted concurrent write) and returns `Err`.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn apply_click_through_with(
        &self,
        click_through: bool,
        apply: impl FnMut(bool) -> Result<(), String>,
    ) -> Result<(), String> {
        let initial = self.record_click_through_pending(click_through);
        self.converge_click_through_with(initial, click_through, apply).map(|_| ())
    }
    /// Applies the latest recorded click-through state (or `fallback` when unset), retrying until
    /// the generation stops advancing so a stale wake cannot overwrite a concurrent setter.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn sync_click_through_with(
        &self,
        fallback: bool,
        apply: impl FnMut(bool) -> Result<(), String>,
    ) -> Result<bool, String> {
        self.converge_click_through_with(self.read_click_through_state(), fallback, apply)
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn apply_cursor_hittest(&self, window: &Window, click_through: bool) -> Result<(), String> {
        let hittest = appearance::accepts_pointer_hittest_for(
            click_through,
            self.native.concealed.load(Ordering::Acquire),
            self.opacity(),
        );
        window.set_cursor_hittest(hittest).map_err(|e| e.to_string())?;
        self.reapply_win32_styles(window);
        Ok(())
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn apply_click_through_to_window(&self, window: &Window, click_through: bool) -> Result<(), String> {
        self.apply_click_through_with(click_through, |target| self.apply_cursor_hittest(window, target))
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn sync_click_through_to_window(&self, window: &Window, fallback: bool) -> Result<bool, String> {
        self.sync_click_through_with(fallback, |target| self.apply_cursor_hittest(window, target))
    }
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn should_queue_click_through_off_thread(&self) -> bool {
        *crate::sync::lock_unpoisoned(&self.native.owner_thread) != Some(std::thread::current().id())
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[doc(hidden)] pub fn queue_click_through_with(&self, click_through: bool, dispatch: impl FnOnce() -> bool) -> Result<(), String> {
        if self.is_closed() {
            return Err("window is closed".into());
        }
        let st = self.record_click_through_pending(click_through);
        if dispatch() {
            Ok(())
        } else {
            let _superseded = self.fail_click_through(st.generation);
            Err("window is closed".into())
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn queue_click_through(&self, click_through: bool) -> Result<(), String> {
        #[cfg(not(target_arch = "wasm32"))]
        { self.queue_click_through_with(click_through, || self.try_send(move |slot| WakeEvent::ClickThrough(slot, click_through))) }
        #[cfg(target_arch = "wasm32")]
        { self.queue_click_through_with(click_through, || true) }
    }
    /// Disables (`true`) or enables (`false`) pointer hit-testing for this window, retained across
    /// native recreation.
    ///
    /// Applies synchronously when the native window is already attached (on Windows, calls from
    /// outside the owning event-loop thread publish the latest state and queue a wake so an older
    /// posted update cannot overtake a newer inline UI-thread call). Before native creation (or
    /// while temporarily hidden/released under `keep_running`), records the latest requested state
    /// and queues application so it takes effect before initial order-in on macOS and once the
    /// host runs. Returns `Err("window is closed")` after the handle permanently closes (and on
    /// unsupported mobile winit paths).
    pub fn set_click_through(&self, click_through: bool) -> Result<(), String> {
        if self.is_closed() {
            return Err("window is closed".into());
        }
        if self.native.non_winit.load(Ordering::Acquire) {
            self.record_click_through_committed(click_through);
            return Ok(());
        }
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            let _ = click_through;
            Err("window is closed".into())
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            if let Ok(window) = self.window() {
                #[cfg(target_os = "windows")]
                if self.should_queue_click_through_off_thread() {
                    return self.queue_click_through(click_through);
                }
                #[cfg(target_os = "macos")]
                {
                    let res = self.apply_click_through_to_window(&window, click_through);
                    if res.is_ok() && self.native.panel.load(Ordering::Acquire) {
                        let _sent = self.try_send(move |slot| WakeEvent::ClickThrough(slot, click_through));
                    }
                    return res;
                }
                #[cfg(not(target_os = "macos"))]
                return self.apply_click_through_to_window(&window, click_through);
            }
            self.queue_click_through(click_through)
        }
    }
    /// Requests (`true`) or releases (`false`) display idle inhibition while this window is
    /// shown, retained across native window recreation and overriding any creation-time
    /// [`App::keep_awake`](crate::App::keep_awake) option.
    ///
    /// Safe to call from any thread; requests made before the window starts apply once it
    /// shows. Read the latest requested state immediately with [`Self::keeps_awake`].
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("wall", AppSpec::new("Wall", (1280.0, 720.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.set_keep_awake(true));
    /// let _ = spec;
    /// ```
    pub fn set_keep_awake(&self, keep_awake: bool) {
        if self.is_closed() { return; }
        self.set_keep_awake_state(keep_awake);
        self.send(move |slot| WakeEvent::KeepAwake(slot, keep_awake));
    }
    /// Whether display idle inhibition is currently requested for this window
    /// ([`App::keep_awake`](crate::App::keep_awake), [`Self::set_keep_awake`], or
    /// [`crate::Tx::set_keep_awake`]).
    pub fn keeps_awake(&self) -> bool {
        self.native.keep_awake.load(Ordering::Acquire) == 2
    }
    #[doc(hidden)] pub fn seed_keep_awake(&self, keep_awake: bool) {
        let encoded = if keep_awake { 2 } else { 1 };
        self.native.keep_awake.compare_exchange(0, encoded, Ordering::AcqRel, Ordering::Acquire).ok();
    }
    #[doc(hidden)] pub fn set_keep_awake_state(&self, keep_awake: bool) {
        self.native.keep_awake.store(if keep_awake { 2 } else { 1 }, Ordering::Release);
    }
    /// Requests (`true`) or releases (`false`) system keyboard shortcut inhibition while this
    /// window is focused and visible, overriding [`App::inhibit_shortcuts`](crate::App::inhibit_shortcuts).
    ///
    /// Safe to call from any thread; read the latest requested toggle immediately with
    /// [`Self::inhibits_shortcuts`].
    pub fn set_inhibit_shortcuts(&self, inhibit: bool) {
        if self.is_closed() { return; }
        self.set_inhibit_shortcuts_state(inhibit);
        self.send(move |slot| WakeEvent::InhibitShortcuts(slot, inhibit));
    }
    /// Whether system keyboard shortcut inhibition is currently requested for this window
    /// ([`App::inhibit_shortcuts`](crate::App::inhibit_shortcuts), [`Self::set_inhibit_shortcuts`],
    /// or [`crate::Tx::set_inhibit_shortcuts`]).
    pub fn inhibits_shortcuts(&self) -> bool {
        self.native.inhibit_shortcuts.load(Ordering::Acquire) == 2
    }
    #[doc(hidden)] pub fn seed_inhibit_shortcuts(&self, inhibit: bool) {
        let encoded = if inhibit { 2 } else { 1 };
        self.native.inhibit_shortcuts.compare_exchange(0, encoded, Ordering::AcqRel, Ordering::Acquire).ok();
    }
    #[doc(hidden)] pub fn set_inhibit_shortcuts_state(&self, inhibit: bool) {
        self.native.inhibit_shortcuts.store(if inhibit { 2 } else { 1 }, Ordering::Release);
    }
    /// Physical desktop pixels; retained across recreation. On macOS, resolved against connected
    /// displays' backing scales; for unambiguous mixed-scale moves when physical display rects
    /// overlap, use [`Self::set_logical_position`]. Unsupported on Wayland.
    pub fn set_position(&self, position: (i32, i32)) {
        self.send(move |slot| WakeEvent::Position(slot, position));
    }
    /// Outer position in logical desktop points (top-left origin; negative coordinates are valid).
    /// On macOS this moves the window directly in AppKit global points, unaffected by the
    /// window's current display scale. Retained across recreation. Unsupported on Wayland.
    pub fn set_logical_position(&self, position: (f64, f64)) {
        self.send(move |slot| WakeEvent::LogicalPosition(slot, position));
    }
    pub fn place(&self, display: crate::DisplayTarget, placement: crate::OverlayPlacement) {
        let place = crate::windows::PlaceRequest::new(display, placement);
        self.send(move |slot| WakeEvent::Place(slot, Box::new(place)));
    }
    /// Enters (`true`) or exits (`false`) borderless full screen on the window's current display.
    /// Retained across native window recreation. Adopted macOS panels ignore it.
    pub fn set_full_screen(&self, full_screen: bool) {
        let target = if full_screen {
            crate::window::wake::FullScreenTarget::Enter(None)
        } else {
            crate::window::wake::FullScreenTarget::Exit
        };
        self.send(move |slot| WakeEvent::FullScreen(slot, target));
    }
    /// Enters borderless full screen on `display`. If `display` is disconnected or unknown when
    /// applied, falls back to the primary or compositor-chosen display (matching
    /// [`DisplayTarget`](crate::DisplayTarget)). Retained across native window recreation.
    pub fn set_full_screen_on(&self, display: crate::DisplayTarget) {
        let target = crate::window::wake::FullScreenTarget::Enter(Some(Box::new(display)));
        self.send(move |slot| WakeEvent::FullScreen(slot, target));
    }
    /// Sets which edge or corner of this window stays fixed when Rune resizes it
    /// ([`App::resize_anchor`](crate::App::resize_anchor),
    /// [`Tx::set_resize_anchor`](crate::Tx::set_resize_anchor)). Retained across native window
    /// recreation.
    ///
    /// ```no_run
    /// use rune::{AppSpec, ResizeAnchor, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("launcher", AppSpec::new("Launcher", (600.0, 400.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.set_resize_anchor(ResizeAnchor::Bottom));
    /// let _ = spec;
    /// ```
    pub fn set_resize_anchor(&self, anchor: crate::ResizeAnchor) {
        self.send(move |slot| WakeEvent::ResizeAnchor(slot, anchor));
    }
    /// Updates this window's minimum and maximum content sizes in logical points while it runs
    /// ([`Tx::set_window_size_limits`](crate::Tx::set_window_size_limits) from outside a handler).
    ///
    /// Passing `None` (or non-positive / non-finite axes) for `min` removes the minimum floor;
    /// passing `None` (or a non-positive / non-finite axis) for `max` removes the maximum cap.
    /// When `min` exceeds `max` on an axis, `min` clamps to `max`. Requests are delivered in
    /// order, so a [`Self::resize`] or [`Self::resize_instant`] called next sees the new limits.
    /// Retained across native window recreation; ignored on web.
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("device", AppSpec::new("Device", (420.0, 560.0), || (), |_, _| el()))
    ///     .on_created(|handle| {
    ///         handle.set_size_limits(Some((200.0, 240.0)), None);
    ///         handle.resize((200.0, 240.0));
    ///     });
    /// let _ = spec;
    /// ```
    pub fn set_size_limits(&self, min: Option<(f32, f32)>, max: Option<(f32, f32)>) {
        let limits = crate::window::spec::WindowSizeLimits::new(min, max);
        self.send(move |slot| WakeEvent::SizeLimits(slot, limits));
    }
    /// Constrains this window's content area to `ratio = Some((width, height))`, or clears the
    /// constraint with `None` (or any non-positive / non-finite ratio). Retained across native
    /// window recreation.
    ///
    /// Enforced during user resizes on macOS (`NSWindow.contentAspectRatio`), Windows
    /// (`WM_SIZING` content-area adjustment, composing with `min_size`/`max_size`), and X11
    /// (`WM_NORMAL_HINTS` `PAspect`); Wayland exposes no toplevel aspect-ratio protocol for user
    /// drags. Programmatic resizes ([`Self::resize`], [`Self::resize_instant`],
    /// [`crate::Tx::resize_window`]) that overflow the screen's usable area (or `max_size`)
    /// scale their content area down proportionally at `ratio` without shrinking below
    /// `min_size`. Safe to call from any thread; requests made before the window starts apply
    /// once it does. Ignored on iOS, Android, web, and headless runs without a desktop.
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("device", AppSpec::new("Device", (360.0, 780.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.set_aspect_ratio(Some((9.0, 19.5))));
    /// let _ = spec;
    /// ```
    pub fn set_aspect_ratio(&self, ratio: Option<(f32, f32)>) {
        let ratio = crate::window::spec::sanitize_aspect_ratio(ratio);
        self.send(move |slot| WakeEvent::AspectRatio(slot, ratio));
    }
    /// [`crate::Tx::resize_window`] from outside a handler, on `tok::motion::DEFAULT`.
    pub fn resize(&self, size: (f32, f32)) {
        self.frame(crate::window::frame::FrameRequest { size: Some(size), animate: true, ..Default::default() });
    }
    /// [`crate::Tx::resize_window_instant`] from outside a handler.
    pub fn resize_instant(&self, size: (f32, f32)) {
        self.frame(crate::window::frame::FrameRequest { size: Some(size), ..Default::default() });
    }
    /// [`crate::Tx::center_window`] from outside a handler.
    pub fn center(&self) {
        self.frame(crate::window::frame::FrameRequest { center: true, ..Default::default() });
    }
    #[doc(hidden)] pub fn frame(&self, request: crate::window::frame::FrameRequest) {
        self.send(move |slot| WakeEvent::Frame(slot, request));
    }
    /// Show/recreate, or hide while keeping state. A launcher takes keys and reveals cached
    /// pixels; an ordinary window shows without requesting focus.
    pub fn set_visible(&self, visible: bool) {
        self.record_queued_visibility(visible);
        let request = if visible { WindowRequest::Show } else { WindowRequest::Hide };
        self.send(move |slot| WakeEvent::Window(slot, request));
    }
    pub fn show(&self) { self.set_visible(true); }
    pub fn hide(&self) { self.set_visible(false); }
    /// Releases the initial presentation hold configured by
    /// [`WindowOptions::defer_first_present`](crate::WindowOptions::defer_first_present),
    /// revealing the window and scheduling a redraw with the latest application state.
    ///
    /// Safe to call from any thread, before the event loop starts, or from `on_created`.
    /// No-op when no hold is active, the window was already released or hidden, or on platforms
    /// without deferred first presentation (web, iOS, Android).
    pub fn release_first_present(&self) { self.send(WakeEvent::ReleaseFirstPresent); }
    /// [`hide`](Self::hide), with the native window off the screen before this returns, so a
    /// screen grab made next in the same handler doesn't see it. Call it on the UI thread.
    ///
    /// On Windows the window hides with DWM's fade turned off (`DWMWA_TRANSITIONS_FORCEDISABLED`
    /// around `ShowWindow(SW_HIDE)`) and this returns after `DwmFlush`, once DWM has composed a
    /// frame without it; it blocks for up to one refresh. On macOS (when called on the UI thread)
    /// the window (or its adopting `NSPanel`) detaches from any AppKit parent window and calls
    /// `orderOut:` before returning. Elsewhere (or off the UI thread on macOS) it is
    /// [`hide`](Self::hide). Either way the window's host still takes the hide on its next turn
    /// (keys released, frames stopped), as with [`hide`](Self::hide), and earlier queued
    /// [`show`](Self::show) calls are fenced so they cannot re-show it.
    pub fn hide_now(&self) {
        #[cfg(target_os = "windows")]
        let synced = self.window().ok().is_some_and(|window| crate::platform::win32::hide_now(&window));
        #[cfg(target_os = "macos")]
        let synced = crate::platform::macos::is_main_thread()
            && self.window().ok().is_some_and(|window| crate::platform::macos::transient::hide_now(&window));
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let synced = false;
        if synced {
            self.record_sync_hide();
            self.send(|slot| WakeEvent::Window(slot, WindowRequest::Hide));
        } else {
            self.hide();
        }
    }
    /// Focus/activate an already-visible window, restoring it if minimized.
    /// On Wayland this requests attention; use [`activate`](Self::activate) for compositor-authorized focus.
    pub fn focus(&self) { self.send(WakeEvent::Focus); }
    /// Show, restore and activate, creating the window if needed (see `AppHandle::open`).
    /// A default close destroys its host; use App::keep_running to reopen.
    /// Windows added with `App::window` always reopen. Requests made before the loop runs
    /// apply once the window's host starts.
    pub fn open(&self) {
        self.record_queued_open();
        self.send(|slot| WakeEvent::Window(slot, WindowRequest::Open(None)));
    }
    /// Show, restore and focus the window with an activation token another process forwarded
    /// (`XDG_ACTIVATION_TOKEN` on Wayland, `DESKTOP_STARTUP_ID` on X11), so the compositor
    /// lets it take focus (see [`AppHandle::activate`](crate::AppHandle::activate)).
    /// An empty token or a platform without activation tokens behaves like [`open`](Self::open).
    pub fn activate(&self, token: impl Into<String>) {
        self.record_queued_open();
        let token = Some(token.into()).filter(|t| !t.is_empty());
        self.send(move |slot| WakeEvent::Window(slot, WindowRequest::Open(token)));
    }
    pub fn close(&self) { self.send(|slot| WakeEvent::Window(slot, WindowRequest::Close)); }
    /// Borrow a raw native handle while alive. Platform thread restrictions still apply;
    /// do not retain an extracted pointer beyond the callback.
    pub fn with_raw_handle<R>(&self, f: impl for<'a> FnOnce(crate::raw_window_handle::WindowHandle<'a>) -> R) -> Result<R, String> {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        { let _ = f; Err("window is closed".into()) }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            let window = self.window()?;
            let handle = window.window_handle().map_err(|e| e.to_string())?;
            Ok(f(handle))
        }
    }
    /// Borrow the display's raw native handle while the window is alive.
    ///
    /// Platform thread restrictions still apply (call on the UI thread). The borrowed
    /// [`DisplayHandle`](crate::raw_window_handle::DisplayHandle) names winit's native display
    /// connection (`wl_display` on Wayland, the Xlib display or XCB connection on X11, etc.), so
    /// protocol objects or event queues attached to the window's surface belong on this display.
    ///
    /// The display connection stays alive only while the event loop runs, not after
    /// [`App::run`](crate::App::run) or [`App::try_run`](crate::App::try_run) returns; closing an
    /// individual window does not close the shared display while other windows or `keep_running`
    /// keep the loop alive. Register [`App::on_display_close`](crate::App::on_display_close) to
    /// destroy foreign proxies or queues bound on this display before the event loop drops windows
    /// and closes the native display.
    ///
    /// Returns `Err("window is closed")` before the native window exists or after it closes, and
    /// on headless or web runs.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Display", (320.0, 200.0), || (), |_, _| el()))
    ///     .on_window(|window| {
    ///         let _ = window.with_raw_display_handle(|display| format!("{:?}", display.as_raw()));
    ///     })
    ///     .run();
    /// ```
    pub fn with_raw_display_handle<R>(
        &self,
        f: impl for<'a> FnOnce(crate::raw_window_handle::DisplayHandle<'a>) -> R,
    ) -> Result<R, String> {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        { let _ = f; Err("window is closed".into()) }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            use crate::raw_window_handle::HasDisplayHandle;
            let window = self.window()?;
            let handle = window.display_handle().map_err(|e| e.to_string())?;
            Ok(f(handle))
        }
    }
}
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
thread_local! {
    static BOUND_CAPTURE: RefCell<Option<Vec<(BoundSink, usize, WakeEvent)>>> =
        const { RefCell::new(None) };
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn should_capture_bound(event: &WakeEvent) -> bool {
    matches!(
        event,
        WakeEvent::Window(_, _)
            | WakeEvent::Focus(_)
            | WakeEvent::ReleaseFirstPresent(_)
            | WakeEvent::Position(_, _)
            | WakeEvent::LogicalPosition(_, _)
            | WakeEvent::OuterFrame(_, _, _)
            | WakeEvent::Place(_, _)
            | WakeEvent::Frame(_, _)
    )
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(super) fn send_bound(sink: &BoundSink, slot: usize, event: WakeEvent) -> bool {
    if should_capture_bound(&event) {
        let mut pending = Some(event);
        let captured = BOUND_CAPTURE
            .try_with(|cell| {
                let mut guard = cell.borrow_mut();
                if let Some(queue) = guard.as_mut()
                    && let Some(ev) = pending.take()
                {
                    queue.push((sink.clone(), slot, ev));
                    return true;
                }
                false
            })
            .unwrap_or(false);
        if captured {
            return true;
        }
        return pending.is_none_or(|ev| sink.try_send(ev));
    }
    sink.try_send(event)
}

/// Captures `WindowHandle` visibility, focus, and placement requests sent on the current thread
/// so a synchronous turn (such as `Windows::reopen`) can apply them before inspecting live window
/// state. Any events not taken via [`Self::take`] are forwarded to their original sinks on drop.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
pub struct BoundRequestCapture {
    prev: Option<Vec<(BoundSink, usize, WakeEvent)>>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl BoundRequestCapture {
    #[doc(hidden)]
    pub fn start() -> Self {
        let prev = BOUND_CAPTURE.with(|cell| cell.borrow_mut().replace(Vec::new()));
        Self { prev }
    }

    #[doc(hidden)]
    pub fn take(&self) -> Vec<(BoundSink, usize, WakeEvent)> {
        BOUND_CAPTURE.with(|cell| {
            cell.borrow_mut()
                .as_mut()
                .map(std::mem::take)
                .unwrap_or_default()
        })
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl Drop for BoundRequestCapture {
    fn drop(&mut self) {
        let remaining = BOUND_CAPTURE
            .try_with(|cell| std::mem::replace(&mut *cell.borrow_mut(), self.prev.take()))
            .ok()
            .flatten()
            .unwrap_or_default();
        for (sink, slot, event) in remaining {
            send_bound(&sink, slot, event);
        }
    }
}
