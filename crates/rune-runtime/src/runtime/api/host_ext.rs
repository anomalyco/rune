//! Inherent `Runtime<S>`, `RuntimeCore`, and `HostState` methods folded back into `runtime`
//! from host modules (`haptics`, `look_up`, `web_image`, `system_material`, `open_path`,
//! `compose`, and `app::shared_runtime`) so `rune-runtime` can extract without `E0116` coherence
//! violations.

use rune_core::NetworkStatus;
use rune_core::runtime_pods::clock::ClockChangeKind;
use rune_core::time::SystemTime;
use rune_el::QuitReason;
use rune_el::haptics::Haptic;
use rune_el::look_up::{LookUpAnchor, LookUpRequest, PendingLookUp};
#[cfg(feature = "desktop-shell")]
use rune_el::open_path::{OpenPathError, OpenWithCallback, OpenWithReply, OpenWithRequest};
use rune_el::open_path::{OpenWithCall, PathRequest, TrashCall, TrashError};
use rune_el::runtime_pods::app::CloseResponse;
use rune_el::runtime_pods::quit::{QuitCleanupStatus, QuitKeyEvent, QuitKeyResponse, QuitResponse};
use rune_el::runtime_pods::system_material::MaterialDraw;
use rune_el::web_image::WebImageDraw;

use super::*;
use crate::runtime::driver::{HeadlessLifecycleDriver, HeadlessSharedDriver};

#[inline(never)]
fn find_effect_slot(instances: &[Instance], mark: u32) -> Option<rune_render_core::EffectSlot<'_>> {
    rune_render_core::effect_slots_in(instances).find(|slot| slot.mark == mark)
}

#[cfg(feature = "desktop-shell")]
impl HostState {
    #[doc(hidden)] pub fn open_paths(&mut self, requests: Vec<PathRequest>) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.defer_open_urls && self.open_urls_natively {
            self.push_pending_open_paths(requests);
            return;
        }
        self.dispatch_paths(requests, crate::runtime::host_hooks::open_path_native);
    }

    #[doc(hidden)] pub fn dispatch_paths(
        &mut self,
        requests: Vec<PathRequest>,
        mut launch: impl FnMut(PathRequest) -> Result<(), OpenPathError>,
    ) {
        for request in requests {
            if self.open_urls_natively {
                let verb = request.action.verb();
                let display = request.path.display().to_string();
                if let Err(e) = launch(request) {
                    eprintln!("rune: {verb}({display}): {e}");
                }
            } else {
                self.push_path_request(request);
            }
        }
    }

    #[doc(hidden)] pub fn quick_look_paths(&mut self, paths: Vec<std::path::PathBuf>) {
        self.dispatch_quick_look_paths(paths, crate::runtime::host_hooks::quick_look_path_native);
    }

    #[doc(hidden)] pub fn dispatch_quick_look_paths(
        &mut self,
        paths: Vec<std::path::PathBuf>,
        mut launch: impl FnMut(std::path::PathBuf) -> Result<(), OpenPathError>,
    ) {
        for path in paths {
            if self.open_urls_natively {
                let display = path.display().to_string();
                if let Err(e) = launch(path) {
                    eprintln!("rune: quick_look_path({display}): {e}");
                }
            } else {
                self.push_quick_look_request(path);
            }
        }
    }

}

impl RuntimeCore {
    #[doc(hidden)] pub fn resolve_look_up_anchor(&self, anchor: &LookUpAnchor) -> Option<[f32; 4]> {
        let view_rect = match anchor {
            LookUpAnchor::Key(key) => self.anchor_rect(key)?,
            &LookUpAnchor::Point(x, y) => {
                if !x.is_finite() || !y.is_finite() {
                    return None;
                }
                [x, y, 0.0, 0.0]
            }
            &LookUpAnchor::Rect([x, y, w, h]) => {
                if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
                    return None;
                }
                [x, y, w.max(0.0), h.max(0.0)]
            }
            _ => return None,
        };
        Some(self.to_window(view_rect))
    }

    #[doc(hidden)] pub fn queue_look_ups(&mut self, pending: Vec<PendingLookUp>) {
        if pending.is_empty() || rune_core::offscreen_latch::offscreen_dialogs_suppressed() {
            return;
        }
        // Drain and discard on non-Apple live hosts so the queue never grows unboundedly.
        if self.host.open_urls_natively && !cfg!(any(target_os = "macos", target_os = "ios")) {
            return;
        }
        for item in pending {
            let rect = self.resolve_look_up_anchor(&item.anchor);
            self.host
                .push_look_up_request(LookUpRequest::new(item.term, item.anchor, rect));
        }
    }

    #[cfg(feature = "desktop-shell")]
    #[inline]
    #[doc(hidden)] pub fn open_paths(&mut self, requests: Vec<PathRequest>) {
        if rune_core::offscreen_latch::offscreen_dialogs_suppressed() {
            return;
        }
        self.host.open_paths(requests);
    }

    #[cfg(not(feature = "desktop-shell"))]
    #[inline(always)]
    #[doc(hidden)] pub fn open_paths(&mut self, _requests: Vec<PathRequest>) {}

    #[cfg(feature = "desktop-shell")]
    #[inline]
    #[doc(hidden)] pub fn quick_look_paths(&mut self, paths: Vec<std::path::PathBuf>) {
        if rune_core::offscreen_latch::offscreen_dialogs_suppressed() {
            return;
        }
        self.host.quick_look_paths(paths);
    }

    #[cfg(not(feature = "desktop-shell"))]
    #[inline(always)]
    #[doc(hidden)] pub fn quick_look_paths(&mut self, _paths: Vec<std::path::PathBuf>) {}

    #[cfg(feature = "desktop-shell")]
    #[inline]
    #[doc(hidden)] pub fn open_paths_with(&mut self, calls: Vec<OpenWithCall>) {
        if rune_core::offscreen_latch::offscreen_dialogs_suppressed() {
            for call in calls {
                if let Some(f) = call.on_result.as_ref().and_then(OpenWithCallback::take) {
                    self.open_with_done(
                        f,
                        Err(OpenPathError::Failed(
                            "offscreen input cannot launch external applications".into(),
                        )),
                    );
                }
            }
            return;
        }
        self.dispatch_open_with(calls, crate::runtime::host_hooks::open_with_path_native);
    }

    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)] pub fn dispatch_open_with(
        &mut self,
        calls: Vec<OpenWithCall>,
        mut launch: impl FnMut(OpenWithRequest, Option<OpenWithReply>) -> Result<(), OpenPathError>,
    ) {
        for call in calls {
            let callback = call.on_result.as_ref().and_then(OpenWithCallback::take);
            let request = call.request;
            if self.host.open_urls_natively {
                let app = request.application.display().to_string();
                let (id, reply) = match callback {
                    Some(f) => {
                        let (id, reply) = self.host.open_with_pending_mut().register(f);
                        (Some(id), Some(reply))
                    }
                    None => (None, None),
                };
                if let Err(e) = launch(request, reply) {
                    eprintln!("rune: open_paths_with({app}): {e}");
                    if let Some(id) = id
                        && let Some(f) = self.host.open_with_pending_mut().cancel(id)
                    {
                        self.open_with_done(f, Err(e));
                    }
                }
            } else {
                let result = self.host.headless_open_with_result();
                self.host.push_open_with_request(request);
                if let Some(f) = callback {
                    self.open_with_done(f, result);
                }
            }
        }
    }

    #[cfg(not(feature = "desktop-shell"))]
    #[inline(always)]
    #[doc(hidden)] pub fn open_paths_with(&mut self, _calls: Vec<OpenWithCall>) {}

    /// Whether an off-thread `Tx::open_paths_with_then` / `Tx::open_with` result awaits draining.
    #[inline]
    #[doc(hidden)] pub fn has_open_with_results(&self) -> bool {
        self.host.has_open_with_results()
    }

    /// Moves completed off-thread `open_paths_with` outcomes into the frame action queue.
    #[doc(hidden)] pub fn take_open_with_results(&mut self) -> bool {
        let queue = &mut self.frame.queue;
        self.host.open_with_pending_mut().drain_completed(|f, result| {
            queue.push(crate::runtime::input::action::Action::OpenWithDone(f, result));
        })
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn trash_paths(&mut self, requests: Vec<TrashCall>) {
        if rune_core::offscreen_latch::offscreen_dialogs_suppressed() {
            for call in requests {
                if let Some(done) = call.done.take() {
                    self.frame.queue.push(crate::runtime::input::action::Action::Trashed(
                        done,
                        Err(TrashError::Failed(
                            "trashing paths is disabled while rendering offscreen".into(),
                        )),
                    ));
                }
            }
            return;
        }
        for call in requests {
            let Some(done) = call.done.take() else {
                continue;
            };
            let (id, reply) = self.host.trash.alloc(done);
            if self.host.open_urls_natively {
                #[cfg(feature = "desktop-shell")]
                if let Err(err) = crate::runtime::host_hooks::trash_paths_native(call.paths, reply)
                {
                    let _ = self.complete_trash(id, Err(err));
                }
                #[cfg(not(feature = "desktop-shell"))]
                {
                    reply.disarm();
                    let _ = call.paths;
                    let _ = self.complete_trash(id, Err(TrashError::Unsupported));
                }
            } else {
                reply.disarm();
                self.host.trash.push_pending(id, call.paths);
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn has_trash_answers(&self) -> bool {
        self.host.trash.has_answers()
    }

    #[doc(hidden)] pub fn take_trash_answers(&mut self) -> bool {
        let queue = &mut self.frame.queue;
        self.host.trash.take_answers(|done, result| {
            queue.push(crate::runtime::input::action::Action::Trashed(done, result));
        })
    }

    #[doc(hidden)] pub fn complete_trash(
        &mut self,
        id: u64,
        result: Result<(), TrashError>,
    ) -> bool {
        let Some(done) = self.host.trash.complete(id) else {
            return false;
        };
        self.frame
            .queue
            .push(crate::runtime::input::action::Action::Trashed(done, result));
        true
    }

    /// Virtual wall-clock override snapshot, exposed for `app::shared_runtime`.
    #[inline(always)]
    #[doc(hidden)] pub fn virtual_wall_now(&self) -> Option<SystemTime> {
        self.frame.virtual_wall_now(self.clock)
    }

    /// Updates live-lane visibility directly, exposed for hidden secondary window setup in
    /// `app::shared_runtime`.
    #[inline(always)]
    #[doc(hidden)] pub fn set_live_lane_visible(&mut self, visible: bool) {
        self.frame.live.set_visible(visible);
    }

    /// Whether the last focus notification recorded for this core reported focus across all
    /// targets (including `wasm32`), exposed for `app::shared_runtime`.
    #[inline(always)]
    #[doc(hidden)] pub fn is_window_focused(&self) -> bool {
        self.host.window_focused == Some(true)
    }

    /// Marks a focused core unfocused when a headless secondary window hides, dirtying the view
    /// only if the last commit read `Cx::window_focused`.
    #[inline(always)]
    #[doc(hidden)] pub fn clear_window_focus_if_focused(&mut self) {
        if self.host.window_focused == Some(true) {
            self.host.window_focused = Some(false);
            if self.window_focused_read() {
                self.commit.dirty = true;
            }
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn window_pixels_for_test(&self) -> Option<(i32, i32)> {
        self.host.window_pixels
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn wake_deadlines_for_test(&self) -> &[f64] {
        self.frame.wake_deadlines()
    }
}

impl<S: 'static> Runtime<S> {
    /// Takes the haptics handlers asked for since the last call, oldest first: for an
    /// embedding host to play after each frame, and for headless tests to assert on.
    ///
    /// At most 32 requests are kept (oldest dropped first), with a 30 ms same-kind cooldown on
    /// the runtime clock. Shown macOS windows and overlays drain and play them automatically via
    /// `NSHapticFeedbackManager`; Android's `RuneView` drains and plays them after each drawn
    /// frame via `View.performHapticFeedback`; Windows, Linux and Web windows drain and discard
    /// them.
    ///
    /// ```
    /// # use rune::{Env, Haptic, Runtime, el};
    /// let mut rt = Runtime::new((), |_, _| el().size(10.0, 10.0), (10.0, 10.0), Env::default());
    /// rt.frame(0.0);
    /// rt.update(|_, tx| tx.haptic(Haptic::Selection));
    /// assert_eq!(rt.take_haptics(), [Haptic::Selection]);
    /// assert!(rt.take_haptics().is_empty());
    /// ```
    pub fn take_haptics(&mut self) -> Vec<Haptic> {
        self.core_mut().host.haptics.take()
    }

    /// Visible [`El::web_image`] / [`El::web_image_fit`] elements from the last built frame, in
    /// paint order and CSS pixels.
    pub fn web_images(&self) -> &[WebImageDraw] {
        self.core().web_images()
    }

    /// The visible [`El::system_material`](crate::El::system_material) elements of the last
    /// built frame, in paint order and physical pixels ([`MaterialDraw`]), for an app that
    /// drives its own backdrop under them where Rune hosts no native material. A window can
    /// read them from `App::on_frame_drawn`; an overlay hears each frame's just before it
    /// presents through [`OverlaySpec::on_materials`](crate::OverlaySpec::on_materials).
    ///
    /// ```
    /// # use rune::{Env, Runtime, SystemMaterial, el};
    /// let view = |_: &(), _: &mut rune::Cx<()>| el().size(100.0, 40.0).radius(20.0).system_material(SystemMaterial::Glass);
    /// let mut rt = Runtime::new((), view, (100.0, 40.0), Env::default());
    /// rt.frame(0.0);
    /// let draw = rt.system_materials()[0];
    /// assert_eq!(draw.points(rt.window_scale()), ([0.0, 0.0, 100.0, 40.0], 20.0));
    /// ```
    pub fn system_materials(&self) -> &[MaterialDraw] {
        self.core().system_materials()
    }

    #[inline]
    pub fn effect_slots(&self) -> impl Iterator<Item = rune_render_core::EffectSlot<'_>> {
        rune_render_core::effect_slots_in(&self.instances)
    }

    #[inline]
    pub fn effect_slot(&self, mark: u32) -> Option<rune_render_core::EffectSlot<'_>> {
        find_effect_slot(&self.instances, mark)
    }

    /// Attaches a headless `AppHandle` and shared-window driver constructed by
    /// [`App::headless_runtime`](crate::App::headless_runtime) and drains any queued startup
    /// shared-window requests.
    #[inline(always)]
    #[doc(hidden)] pub fn attach_headless_shared_windows(
        &mut self,
        shared: Box<dyn HeadlessSharedDriver<S>>,
    ) {
        self.hooks.shared_windows = Some(shared);
        self.drain_headless_shared_windows();
    }

    /// Fast inline guard draining queued `AppHandle` updates and wake requests on a headless
    /// primary runtime before a frame runs. Zero-cost when no headless host is attached.
    #[inline(always)]
    #[doc(hidden)] pub fn drain_headless_handle_updates(&mut self) {
        if let Some(shared) = self.hooks.shared_windows.take() {
            shared.drain_handle_updates(self);
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn headless_handle_woken(&self) -> bool {
        self.hooks.shared_windows.as_deref().is_some_and(|s| s.handle_woken())
    }

    /// Keys of currently open secondary shared windows attached to this headless runtime (from
    /// [`App::shared_window`](crate::App::shared_window),
    /// [`Tx::open_shared_window`](crate::Tx::open_shared_window), or
    /// [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window)), in open order.
    ///
    /// Closed or hidden secondary windows are excluded. Always empty for a standalone
    /// [`Runtime::new`] without shared windows.
    #[inline(always)]
    pub fn shared_window_keys(&self) -> Vec<&str> {
        self.hooks
            .shared_windows
            .as_deref()
            .map_or_else(Vec::new, |s| s.shared_window_keys())
    }

    /// Key of the currently focused open window across the primary window and attached secondary
    /// shared windows, or `None` when no open window holds focus.
    ///
    /// Updated by [`Runtime::window_focus`], [`Tx::focus_window`], and `WindowHandle::focus` on
    /// runtimes built by [`App::headless_runtime`](crate::App::headless_runtime). For a standalone
    /// [`Runtime::new`] without shared windows, returns [`Self::window_key`] while
    /// [`Self::window_focused`] is `true`.
    #[inline(always)]
    pub fn focused_window_key(&self) -> Option<&str> {
        match self.hooks.shared_windows.as_deref() {
            Some(shared) => shared.focused_window_key(self),
            None => self.window_focused().then(|| self.window_key()).flatten(),
        }
    }

    /// Drives the open secondary shared window keyed `key` as a plain `&mut Runtime<S>` borrowing
    /// `self.state`.
    ///
    /// Before calling `f`, pending shared-state revisions from other windows mark `key`'s view
    /// dirty. After `f` returns, peers (including the primary window) are marked dirty only when
    /// a non-`local_only` mutation occurred during `f` (honoring [`Tx::local_only`],
    /// [`El::local_only`](crate::El::local_only), [`Tx::live_only`], and pure-local focus/hover
    /// interactions), and any [`Tx::open_shared_window`], [`Tx::focus_window`], or
    /// [`Tx::close_window`] requests queued during `f` are drained immediately.
    ///
    /// Returns `None` when no open secondary shared window with `key` exists.
    #[inline(always)]
    pub fn with_window<R>(&mut self, key: &str, f: impl FnOnce(&mut Runtime<S>) -> R) -> Option<R> {
        let shared = self.hooks.shared_windows.take()?;
        let mut f = Some(f);
        let mut out = None;
        let mut call = |w: &mut Runtime<S>| {
            if let Some(f) = f.take() {
                out = Some(f(w));
            }
        };
        shared.with_window(self, key, &mut call);
        out
    }

    /// Requests closing the open secondary shared window keyed `key` as if the user clicked its
    /// close button.
    ///
    /// Runs [`SharedWindowSpec::on_close_request`](crate::SharedWindowSpec::on_close_request) in
    /// that window's context (so [`Tx::window_key`] reports `Some(key)`). When allowed (or when no
    /// close-request hook is set), runs
    /// [`SharedWindowSpec::on_close`](crate::SharedWindowSpec::on_close), closes or hides the
    /// window according to [`SharedWindowSpec::keep_running`](crate::SharedWindowSpec::keep_running),
    /// and returns `true`. Returns `false` when vetoed with [`CloseResponse::Defer`] (unless the
    /// hook itself called [`Tx::close_window`]) or when no open secondary window has `key`.
    #[inline(always)]
    pub fn request_close_window(&mut self, key: &str) -> bool {
        let Some(shared) = self.hooks.shared_windows.take() else {
            return false;
        };
        shared.request_close_window(self, key)
    }

    /// Fast inline guard keeping headless multi-window focus mutually exclusive when the primary
    /// window's focus changes. Zero-cost when no headless shared-window host is attached.
    #[inline(always)]
    #[doc(hidden)] pub fn sync_headless_primary_focus(&mut self, focused: bool) {
        if let Some(shared) = self.hooks.shared_windows.take() {
            shared.sync_primary_focus(self, focused);
        }
    }

    /// Fast inline guard draining headless shared-window opens, closes, focus, and handle requests.
    /// Zero-cost when `self` has no headless shared-window host attached.
    #[inline(always)]
    #[doc(hidden)] pub fn drain_headless_shared_windows(&mut self) {
        if let Some(shared) = self.hooks.shared_windows.take() {
            shared.drain_shared_windows(self);
        }
    }

    /// Broadcasts [`Runtime::set_network_status`] across the primary runtime and every attached
    /// headless secondary window, returning whether any window's stored status changed.
    #[inline(always)]
    #[doc(hidden)] pub fn set_network_status_all(&mut self, status: NetworkStatus) -> bool {
        if let Some(shared) = self.hooks.shared_windows.take() {
            return shared.set_network_status_all(self, status);
        }
        if self.window_closed() {
            self.core_mut().sync_network_status(status)
        } else {
            self.with_scoped_driver(|core, app| core.set_network_status(app, status))
        }
    }

    /// Broadcasts [`Runtime::notify_network_path_change`] across the primary runtime and every
    /// attached headless secondary window.
    #[inline(always)]
    #[doc(hidden)] pub fn notify_network_path_change_all(&mut self) {
        if let Some(shared) = self.hooks.shared_windows.take() {
            shared.notify_network_path_change_all(self);
            return;
        }
        if !self.window_closed() {
            self.with_scoped_driver(|core, app| core.notify_network_path_change_with_driver(app));
        }
    }

    /// Broadcasts [`Runtime::notify_clock_change`] across the primary runtime and every attached
    /// headless secondary window.
    #[inline(always)]
    #[doc(hidden)] pub fn notify_clock_change_all(&mut self, kind: ClockChangeKind) {
        if let Some(shared) = self.hooks.shared_windows.take() {
            shared.notify_clock_change_all(self, kind);
            return;
        }
        if !self.window_closed() {
            self.with_scoped_driver(|core, app| core.notify_clock_change_with_driver(app, kind));
        }
    }

    /// Broadcasts [`Runtime::set_wall_time`] across the primary runtime and every attached
    /// headless secondary window.
    #[inline(always)]
    #[doc(hidden)] pub fn set_wall_time_all(&mut self, at: SystemTime) {
        if let Some(shared) = self.hooks.shared_windows.take() {
            shared.set_wall_time_all(self, at);
            return;
        }
        self.core_mut().set_wall_time_core(at);
    }

    /// Broadcasts [`Runtime::advance_wall_time`] across the primary runtime and every attached
    /// headless secondary window.
    #[inline(always)]
    #[doc(hidden)] pub fn advance_wall_time_all(&mut self, by: std::time::Duration) {
        if let Some(shared) = self.hooks.shared_windows.take() {
            shared.advance_wall_time_all(self, by);
            return;
        }
        self.core_mut().advance_wall_time_core(by);
    }

    /// Attaches the main window's close and quit hooks captured by
    /// [`App::headless_runtime`](crate::App::headless_runtime).
    #[inline(always)]
    #[doc(hidden)] pub fn attach_headless_lifecycle(
        &mut self,
        lifecycle: Box<dyn HeadlessLifecycleDriver<S>>,
    ) {
        self.hooks.headless_lifecycle = Some(lifecycle);
    }

    /// Whether the main window's close has been accepted via [`Self::request_close`] (or closed as
    /// part of an accepted [`Self::request_quit`]).
    ///
    /// Returns `false` before close is accepted, while close requests are deferred with
    /// [`CloseResponse::Defer`], and while an accepted interactive quit is still waiting on
    /// [`App::on_quit_cleanup`](crate::App::on_quit_cleanup).
    #[inline(always)]
    pub fn window_closed(&self) -> bool {
        self.hooks.headless_lifecycle.as_deref().is_some_and(|l| l.window_closed())
    }

    /// Whether an application quit has been accepted via [`Self::request_quit`].
    ///
    /// Returns `false` before quit is accepted and while quit requests are deferred with
    /// [`QuitResponse::Defer`].
    #[inline(always)]
    pub fn quitted(&self) -> bool {
        self.hooks.headless_lifecycle.as_deref().is_some_and(|l| l.quitted())
    }

    /// The [`QuitReason`] accepted by [`Self::request_quit`], or `None` while the app is still
    /// running (including after deferred quit requests).
    #[inline(always)]
    pub fn quit_reason(&self) -> Option<QuitReason> {
        self.hooks.headless_lifecycle.as_deref().and_then(|l| l.quit_reason())
    }

    /// Current phase of [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) on this headless
    /// runtime.
    ///
    /// Returns [`QuitCleanupStatus::Idle`] before an accepted interactive quit, after deferred
    /// quit requests, when no `on_quit_cleanup` hook is registered, or when
    /// [`QuitReason::SessionEnd`] skipped cleanup up front. Updated during [`Self::request_quit`]
    /// and on each [`Self::frame`] step against the virtual runtime clock.
    #[inline(always)]
    pub fn quit_cleanup_status(&self) -> QuitCleanupStatus {
        self.hooks
            .headless_lifecycle
            .as_deref()
            .map_or(QuitCleanupStatus::Idle, |l| l.quit_cleanup_status())
    }

    /// Requests closing the main window in-process as if the user clicked its close button or
    /// triggered an unhandled close shortcut.
    ///
    /// Runs [`App::on_close_request`](crate::App::on_close_request) inside a normal update
    /// transaction (so [`Tx::window_key`] reports `Some("main")`, state mutations mark the view
    /// dirty for the next [`Self::frame`], and shared-state peers sync). When allowed—or when no
    /// close-request hook is registered, or when the hook itself calls [`Tx::close_window`]—runs
    /// [`App::on_close`](crate::App::on_close), winds down the main window, records
    /// [`Self::window_closed`] as `true`, and returns [`CloseResponse::Close`]. When vetoed with
    /// [`CloseResponse::Defer`], skips `on_close`, leaves [`Self::window_closed`] `false`, and
    /// returns [`CloseResponse::Defer`].
    ///
    /// Calling `request_close` after the main window is already closed—or while an accepted
    /// interactive [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) phase is already
    /// waiting—returns [`CloseResponse::Close`] without running `on_close_request` or duplicating
    /// `on_close`. For secondary shared windows, call [`Self::request_close_window`] on the
    /// primary runtime instead; calling `request_close` on a secondary runtime lent to
    /// [`Self::with_window`] is a no-op returning [`CloseResponse::Defer`].
    #[inline(always)]
    pub fn request_close(&mut self) -> CloseResponse {
        if self.hooks.shared_windows.as_deref().is_some_and(|s| s.is_secondary()) {
            return CloseResponse::Defer;
        }
        let lifecycle: Box<dyn HeadlessLifecycleDriver<S>> =
            match self.hooks.headless_lifecycle.take() {
                Some(lifecycle) => lifecycle,
                None => Box::<StandaloneHeadlessLifecycle>::default(),
            };
        lifecycle.request_close(self)
    }

    /// Requests quitting the application in-process with `reason`, as if the OS delivered an
    /// application-level quit request (Dock Quit, ⌘Q, or logout/shutdown with
    /// [`QuitReason::SessionEnd`]).
    ///
    /// Runs [`App::on_quit_request`](crate::App::on_quit_request) or
    /// [`App::on_quit_request_with_reason`](crate::App::on_quit_request_with_reason) inside a
    /// normal update transaction with [`crate::quit_reason`] set to `Some(reason)`,
    /// [`crate::session_ending`] set to `reason.is_session_end()`, and [`crate::quitting`]
    /// `false`. When vetoed with [`QuitResponse::Defer`] (and the hook did not call
    /// [`Tx::quit`] or [`Tx::relaunch`]), skips `on_quit`, `on_quit_cleanup`, and `on_close`,
    /// keeps open secondary windows open, leaves [`Self::quitted`] `false` and
    /// [`Self::quit_reason`] `None`, and returns [`QuitResponse::Defer`].
    ///
    /// When allowed—or when no quit-request hook is registered, or when the hook itself calls
    /// [`Tx::quit`] or [`Tx::relaunch`]—records [`Self::quitted`] as `true` and
    /// [`Self::quit_reason`] as `Some(reason)`, then runs [`App::on_quit`](crate::App::on_quit).
    /// When [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) is registered and `reason` is
    /// not [`QuitReason::SessionEnd`], hides the main window unless
    /// [`App::keep_visible_during_quit_cleanup`](crate::App::keep_visible_during_quit_cleanup) is
    /// set, runs `on_quit_cleanup` once with a [`QuitCleanup`](crate::QuitCleanup) completion
    /// token, and tracks its timeout on the virtual runtime clock across [`Self::frame`] steps
    /// (observable via [`Self::quit_cleanup_status`] and [`Self::wake_deadline`]). Main and
    /// secondary window closes (`on_close`, bypassing `on_close_request`) run immediately if the
    /// token finishes synchronously, the timeout is zero, no cleanup hook is registered, or
    /// `reason` is [`QuitReason::SessionEnd`]; otherwise they wait until the token completes, the
    /// timeout expires, or a follow-up `request_quit(QuitReason::SessionEnd)` cuts cleanup short.
    ///
    /// Calling `request_quit` after a quit has already been accepted returns
    /// [`QuitResponse::Quit`] without re-running hooks or extending an active cleanup deadline
    /// (except [`QuitReason::SessionEnd`] arriving during an active wait, which cuts cleanup short
    /// and closes remaining windows immediately). Calling `request_quit` on a secondary runtime
    /// lent to [`Self::with_window`] is a no-op returning [`QuitResponse::Defer`].
    #[inline(always)]
    pub fn request_quit(&mut self, reason: QuitReason) -> QuitResponse {
        if self.hooks.shared_windows.as_deref().is_some_and(|s| s.is_secondary()) {
            return QuitResponse::Defer;
        }
        let lifecycle: Box<dyn HeadlessLifecycleDriver<S>> =
            match self.hooks.headless_lifecycle.take() {
                Some(lifecycle) => lifecycle,
                None => Box::<StandaloneHeadlessLifecycle>::default(),
            };
        lifecycle.request_quit(self, reason)
    }

    /// Runs `App::on_quit_key` for a synthetic macOS pre-menu `⌘Q` event in a headless runtime.
    ///
    /// Returns [`QuitKeyResponse::PassThrough`] when no hook is registered, after the runtime has
    /// quitted, or on a lent secondary window.
    #[inline(always)]
    pub fn quit_key(&mut self, event: QuitKeyEvent) -> QuitKeyResponse {
        if self.hooks.shared_windows.as_deref().is_some_and(|s| s.is_secondary()) {
            return QuitKeyResponse::PassThrough;
        }
        let lifecycle: Box<dyn HeadlessLifecycleDriver<S>> =
            match self.hooks.headless_lifecycle.take() {
                Some(lifecycle) => lifecycle,
                None => Box::<StandaloneHeadlessLifecycle>::default(),
            };
        lifecycle.quit_key(self, event)
    }

    /// Returns the active virtual-clock deadline for an in-progress headless
    /// [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) phase, or `None` when idle/done.
    #[inline(always)]
    #[doc(hidden)] pub fn headless_quit_cleanup_deadline(&self) -> Option<f64> {
        self.hooks.headless_lifecycle.as_deref().and_then(|l| l.quit_cleanup_deadline())
    }

    /// Fast inline guard polling an active headless
    /// [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) barrier and virtual-clock timeout
    /// after each frame. Zero-cost when no cleanup wait is active.
    #[inline(always)]
    #[doc(hidden)] pub fn poll_headless_quit_cleanup(&mut self) {
        if let Some(lifecycle) = self.hooks.headless_lifecycle.take() {
            lifecycle.poll_quit_cleanup(self);
        }
    }

    /// Fast inline guard running [`App::on_ready`](crate::App::on_ready) once after the first
    /// frame on runtimes built with
    /// [`App::headless_runtime_with_on_ready`](crate::App::headless_runtime_with_on_ready).
    /// Zero-cost when no `on_ready` hook is pending.
    #[inline(always)]
    #[doc(hidden)] pub fn run_headless_on_ready(&mut self) {
        if self.hooks.headless_lifecycle.as_deref().is_some_and(|l| l.has_on_ready())
            && let Some(lifecycle) = self.hooks.headless_lifecycle.take()
        {
            lifecycle.run_on_ready(self);
        }
    }
}

/// Minimal close/quit record allocated lazily when a standalone [`Runtime::new`] (with no
/// `App`-attached headless lifecycle driver) receives [`Runtime::request_close`] or
/// [`Runtime::request_quit`].
#[derive(Default)]
struct StandaloneHeadlessLifecycle {
    closed: bool,
    quit_reason: Option<QuitReason>,
}

fn wind_down_standalone_runtime<S: 'static>(rt: &mut Runtime<S>) {
    rt.in_turn_scope(|rt| {
        rt.keys_lost();
        rt.cancel_popups();
        rt.cancel_file_dialogs();
        rt.cancel_shares();
        rt.cancel_auth_sessions();
        rt.cancel_user_presence();
        rt.cancel_payments();
        rt.cancel_pointer();
        rt.set_live_visible(false);
    });
}

fn reject_pending_shared_window_opens<S: 'static>(rt: &mut Runtime<S>) {
    if rt.core().host.pending_shared_windows.is_empty() {
        return;
    }
    let pending = std::mem::take(&mut rt.core_mut().host.pending_shared_windows);
    crate::runtime::host_hooks::reject_shared_window_requests(&pending, "parent window is closed");
}

impl<S: 'static> HeadlessLifecycleDriver<S> for StandaloneHeadlessLifecycle {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn window_closed(&self) -> bool {
        self.closed
    }

    fn quitted(&self) -> bool {
        self.quit_reason.is_some()
    }

    fn quit_reason(&self) -> Option<QuitReason> {
        self.quit_reason
    }

    fn quit_cleanup_status(&self) -> QuitCleanupStatus {
        QuitCleanupStatus::Idle
    }

    fn has_on_ready(&self) -> bool {
        false
    }

    fn quit_cleanup_deadline(&self) -> Option<f64> {
        None
    }

    fn request_close(self: Box<Self>, rt: &mut Runtime<S>) -> CloseResponse {
        rt.hooks.headless_lifecycle = Some(self);
        rt.drain_headless_shared_windows();
        let Some(state) = rt
            .hooks
            .headless_lifecycle
            .as_deref_mut()
            .and_then(|d| d.as_any_mut().downcast_mut::<Self>())
        else {
            return CloseResponse::Close;
        };
        if state.closed {
            return CloseResponse::Close;
        }
        state.closed = true;
        wind_down_standalone_runtime(rt);
        rt.drain_headless_shared_windows();
        CloseResponse::Close
    }

    fn quit_key(self: Box<Self>, rt: &mut Runtime<S>, _event: QuitKeyEvent) -> QuitKeyResponse {
        rt.hooks.headless_lifecycle = Some(self);
        QuitKeyResponse::PassThrough
    }

    fn request_quit(self: Box<Self>, rt: &mut Runtime<S>, reason: QuitReason) -> QuitResponse {
        rt.hooks.headless_lifecycle = Some(self);
        rt.drain_headless_shared_windows();
        let was_closed = {
            let Some(state) = rt
                .hooks
                .headless_lifecycle
                .as_deref_mut()
                .and_then(|d| d.as_any_mut().downcast_mut::<Self>())
            else {
                return QuitResponse::Quit;
            };
            if state.quit_reason.is_some() {
                return QuitResponse::Quit;
            }
            state.quit_reason = Some(reason);
            std::mem::replace(&mut state.closed, true)
        };
        crate::runtime::host_hooks::with_scoped_quitting(reason, || {
            if !was_closed {
                wind_down_standalone_runtime(rt);
            }
            rt.drain_headless_shared_windows();
            reject_pending_shared_window_opens(rt);
        });
        QuitResponse::Quit
    }

    fn poll_quit_cleanup(self: Box<Self>, rt: &mut Runtime<S>) {
        rt.hooks.headless_lifecycle = Some(self);
    }

    fn run_on_ready(self: Box<Self>, rt: &mut Runtime<S>) {
        rt.hooks.headless_lifecycle = Some(self);
    }
}
