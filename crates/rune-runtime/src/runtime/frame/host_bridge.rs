//! Runtime-owned host bridge methods and narrow crate-internal accessors for external modules
//! (`open_url`, `window`, `tooling`, `motion_gate`, `overlay`, `system_material`).
//! Keeping these `impl RuntimeCore` and `impl HostState` blocks inside `runtime` eliminates
//! scattered inherent impls and direct sub-state field reads across the crate.

use super::*;

impl window_requests::HostState {
    /// Opens `link`, or records it off a window, where it counts as taken.
    #[doc(hidden)] pub fn open_link(
        &mut self,
        link: &crate::open_url::Link,
    ) -> Result<(), crate::OpenUrlError> {
        if !self.open_urls_natively {
            self.push_url_request(link.url.clone());
            return Ok(());
        }
        crate::runtime::host_hooks::open_url_system(link)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn set_open_url_waker(&mut self, wake: rune_core::Waker) {
        self.open_url_pending.set_waker(wake);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn has_open_url_results(&self) -> bool {
        self.open_url_pending.has_completed()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn open_url_pending_mut(&mut self) -> &mut rune_el::open_url::OpenUrlPending {
        &mut self.open_url_pending
    }

    #[cfg(all(feature = "desktop-shell", not(target_arch = "wasm32")))]
    #[inline]
    #[doc(hidden)] pub fn push_pending_open_paths(&mut self, requests: Vec<crate::open_path::PathRequest>) {
        self.pending_open_paths.extend(requests);
    }

    #[cfg(all(feature = "desktop-shell", not(target_arch = "wasm32")))]
    #[cfg_attr(
        not(any(any(test, feature = "test-helpers"), all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn take_pending_open_paths(&mut self) -> Vec<crate::open_path::PathRequest> {
        std::mem::take(&mut self.pending_open_paths)
    }

    /// Handles URL scheme status, claim, register, and restore requests natively in a live window,
    /// or against the headless in-memory handler map in headless runs and tests.
    #[doc(hidden)] pub fn handle_url_scheme_requests(
        &mut self,
        requests: Vec<crate::open_url::scheme::Request>,
    ) {
        for request in requests {
            if self.open_urls_natively {
                crate::runtime::host_hooks::url_scheme_dispatch_native(request);
            } else {
                crate::runtime::host_hooks::url_scheme_dispatch_headless(self, request);
            }
        }
    }
}

impl RuntimeCore {
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn open_urls(&mut self, links: Vec<crate::open_url::Link>) {
        if crate::compose::offscreen_dialogs_suppressed() {
            if !links.is_empty() {
                self.host.note_offscreen_url_refused();
            }
            for link in links {
                if let Some(f) = link.opened.as_ref().and_then(crate::open_url::Opened::take) {
                    self.host.push_offscreen_url_refusal(f);
                }
            }
            return;
        }
        if self.host.defer_open_urls && self.host.open_urls_natively {
            self.host.push_pending_open_urls(links);
            return;
        }
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        if self.host.open_urls_natively {
            for link in links {
                let _ = self.open_url_with_token(link, None);
            }
            return;
        }
        self.open_urls_with(links, window_requests::HostState::open_link);
    }

    /// Launches `link` off the UI thread on Unix desktop with an optional Wayland
    /// `XDG_ACTIVATION_TOKEN`, or records it in headless runs. Returns `true` when a callback was
    /// queued synchronously (headless or immediate dispatch failure).
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn open_url_with_token(
        &mut self,
        link: crate::open_url::Link,
        token: Option<&str>,
    ) -> bool {
        self.dispatch_open_url_async(
            link,
            token,
            crate::runtime::host_hooks::open_url_system_with_token,
        )
    }

    /// Launches a local path request off the UI thread on Unix desktop with an optional Wayland
    /// `xdg_activation_v1` token, or records it in headless runs.
    #[cfg(all(
        feature = "desktop-shell",
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn open_path_with_token(
        &mut self,
        request: crate::open_path::PathRequest,
        token: Option<&str>,
    ) {
        if !self.host.open_urls_natively {
            self.host.push_path_request(request);
            return;
        }
        let verb = request.action.verb();
        let display = request.path.display().to_string();
        if let Err(e) = crate::runtime::host_hooks::open_path_native_with_token(request, token) {
            eprintln!("rune: {verb}({display}): {e}");
        }
    }

    /// Dispatches an outgoing link through an asynchronous launcher with a drop-safe
    /// [`OpenUrlReply`](rune_el::open_url::OpenUrlReply). Returns `true` when a callback was
    /// queued synchronously onto the frame action queue.
    #[cfg(not(target_arch = "wasm32"))]
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn dispatch_open_url_async(
        &mut self,
        link: crate::open_url::Link,
        token: Option<&str>,
        launch: impl FnOnce(
            &crate::open_url::Link,
            Option<&str>,
            Option<rune_el::open_url::OpenUrlReply>,
        ) -> Result<(), crate::OpenUrlError>,
    ) -> bool {
        let callback = link.opened.as_ref().and_then(crate::open_url::Opened::take);
        if !self.host.open_urls_natively {
            self.host.push_url_request(link.url.clone());
            if let Some(f) = callback {
                self.url_opened(f, Ok(()));
                return true;
            }
            return false;
        }
        let (id, reply) = match callback {
            Some(f) => {
                let (id, reply) = self.host.open_url_pending_mut().register(f);
                (Some(id), Some(reply))
            }
            None => (None, None),
        };
        if let Err(e) = launch(&link, token, reply)
            && let Some(id) = id
            && let Some(f) = self.host.open_url_pending_mut().cancel(id)
        {
            self.url_opened(f, Err(e));
            return true;
        }
        false
    }

    /// Whether an off-thread `Tx::open_url_then` result awaits draining.
    #[inline]
    #[doc(hidden)] pub fn has_open_url_results(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.host.has_open_url_results()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// Moves completed off-thread `Tx::open_url_then` outcomes into the frame action queue.
    #[doc(hidden)] pub fn take_open_url_results(&mut self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let queue = &mut self.frame.queue;
            self.host.open_url_pending_mut().drain_completed(|f, result| {
                queue.push(crate::runtime::input::action::Action::UrlOpened(f, result));
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// `open_urls` with the opener as a seam, for tests: each `Tx::open_url_then` callback is
    /// queued with its link's result.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn open_urls_with(
        &mut self,
        links: Vec<crate::open_url::Link>,
        mut open: impl FnMut(
            &mut window_requests::HostState,
            &crate::open_url::Link,
        ) -> Result<(), crate::OpenUrlError>,
    ) {
        for link in links {
            let result = open(&mut self.host, &link);
            #[cfg(target_arch = "wasm32")]
            if link.same_tab && result.is_ok() && self.host.open_urls_natively
                && let Some(href) = crate::runtime::host_hooks::web_current_url()
            {
                self.sync_programmatic_url(&href);
            }
            if let Some(f) = link.opened.as_ref().and_then(crate::open_url::Opened::take) {
                self.url_opened(f, result);
            }
        }
    }

    /// Applies queued `Tx::push_url` / `Tx::replace_url` requests: mutates browser history on
    /// live `wasm32` pages, resolves and records them in headless runs, and no-ops on live native
    /// windows or offscreen renders.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn apply_history_urls(&mut self, requests: Vec<crate::open_url::HistoryRequest>) {
        if crate::compose::offscreen_dialogs_suppressed() {
            return;
        }
        for req in requests {
            if !self.host.open_urls_natively {
                if let Some(resolved) = crate::runtime::host_hooks::resolve_same_origin(
                    self.host.current_url(),
                    &req.url,
                ) {
                    self.set_current_url(Some(&resolved));
                    self.host.push_history_request(crate::open_url::HistoryRequest {
                        url: resolved,
                        action: req.action,
                    });
                }
                continue;
            }
            #[cfg(target_arch = "wasm32")]
            {
                let res = match req.action {
                    crate::open_url::HistoryAction::Push => crate::runtime::host_hooks::web_push_url_resolved(&req.url),
                    crate::open_url::HistoryAction::Replace => crate::runtime::host_hooks::web_replace_url_resolved(&req.url),
                };
                match res {
                    Ok(resolved) => {
                        self.sync_programmatic_url(&resolved);
                    }
                    Err(err) => {
                        eprintln!("{}", crate::open_url::format_failure_log(&req.url, false, &err));
                    }
                }
            }
        }
    }

    /// Applies queued `Tx::history_back` requests: calls `history.back()` on live `wasm32` pages,
    /// records them in headless runs, and no-ops on live native windows or offscreen renders.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn apply_history_backs(&mut self, count: u32) {
        if crate::compose::offscreen_dialogs_suppressed() {
            return;
        }
        if !self.host.open_urls_natively {
            self.host.add_history_back_requests(count);
            return;
        }
        #[cfg(target_arch = "wasm32")]
        for _ in 0..count {
            crate::runtime::host_hooks::web_history_back();
        }
    }

    /// Steps the minimize the app asked for, saying whether this shell carries it out now. The
    /// one effect is a minimize, run once the window is as the turn leaves it.
    #[inline]
    #[doc(hidden)] pub fn minimize_step(&mut self, event: crate::window::MinimizeEvent) -> bool {
        self.host.minimize.apply(event)
    }

    /// No OS backdrop behind the surface: `Cx::window_backdrop()` reads `WindowBackdrop::None`,
    /// and no backdrop is supported.
    #[cfg(any(
        target_os = "windows",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    ))]
    #[doc(hidden)] pub fn clear_window_backdrop(&mut self) {
        self.set_window_backdrop(crate::WindowBackdrop::None);
        self.set_window_backdrop_supported_mask(0);
    }

    /// [`Self::clear_window_backdrop`], and no compositor blur behind Wayland materials.
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    #[doc(hidden)] pub fn clear_wayland_backdrop(&mut self) {
        self.clear_window_backdrop();
        self.set_wayland_blur_materials(false);
    }

    // --- Motion state accessors (`self.motion` is private to `crate::runtime`) ---

    #[inline]
    #[doc(hidden)] pub fn enable_motion_needs_cause(&mut self) {
        self.motion.enable_motion_needs_cause();
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn anim_sources(&self) -> u16 {
        self.motion.anim_sources()
    }

    /// Whether the last frame stayed animating solely because deferred text shaping
    /// (`AnimSource::TEXT_FILL`) still has waiting offscreen paragraphs, with no other flagged or
    /// unflagged animation source active.
    #[inline]
    #[doc(hidden)] pub fn text_fill_only_animating(&self) -> bool {
        self.animating
            && self.motion.anim_sources() == AnimSource::TEXT_FILL
            && !self.motion.non_text_fill_animating()
    }

    /// Whether per-frame background work (`fill_text`, `step_retired_text`, and
    /// `materialize_eager_scroll_culls`) slices against real wall-clock budgets.
    ///
    /// Live window, overlay, web, and embed hosts set `wall_start` and keep their interactive
    /// frame budgets. Headless runtimes (`wall_start.is_none()`) run those passes without
    /// wall-clock slicing so `Runtime::frame` settles in the same number of frames regardless of
    /// CPU speed or CI load.
    #[inline]
    #[doc(hidden)] pub fn uses_wall_clock_budgets(&self) -> bool {
        #[cfg(any(test, feature = "test-helpers"))]
        if self.motion.force_wall_clock_budgets {
            return true;
        }
        self.wall_start.is_some()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn set_force_wall_clock_budgets(&mut self, force: bool) {
        self.motion.force_wall_clock_budgets = force;
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn take_launch_trace_events(&mut self) -> Vec<flights::LaunchTraceEvent> {
        self.motion.take_launch_trace_events()
    }

    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn rewind(&self) -> Option<&crate::rewind::Rewind> {
        self.motion.rewind()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn text_flight_count(&self) -> usize {
        self.motion.text_flight_count()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn set_anim_state_for_test(
        &mut self,
        animating: bool,
        sources: u16,
        non_text_fill: bool,
    ) {
        self.animating = animating;
        self.motion.set_anim_sources(sources);
        self.motion.set_non_text_fill_animating(non_text_fill);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn set_relayout_for_test(&mut self, relayout: bool) {
        self.commit.relayout = relayout;
    }

    // --- Keyboard state test accessor (`self.kbd` is private to `crate::runtime`) ---

    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn native_view_focus_owner(&self) -> crate::native_view::focus::KeyboardOwner {
        self.kbd.native_view_focus.owner()
    }

    // --- Commit state accessors ---

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn take_commit_why(&mut self) -> u16 {
        self.commit.take_commit_why()
    }

    /// Reset once per recorded frame, across all its timer and settle passes.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn begin_motion_gate_frame(&mut self) {
        self.commit.clear_commit_why();
        for st in self.scroll.scrolls.values_mut() {
            st.frame_keep_y = 0.0;
            st.frame_scroll_motion = st.user_direct;
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn take_commit_kind(&mut self) -> Option<&'static str> {
        self.commit.take_commit_kind()
    }

    #[inline]
    #[doc(hidden)] pub fn enable_key_warnings(&mut self) {
        self.commit.enable_key_warnings();
    }

    #[inline]
    #[doc(hidden)] pub fn key_warnings(&self) -> Option<&[String]> {
        self.commit.key_warnings()
    }

    #[inline]
    #[doc(hidden)] pub fn duplicate_keys(&self) -> &[crate::input::key_diagnostics::DuplicateKey] {
        self.commit.duplicate_keys()
    }

    #[inline]
    #[doc(hidden)] pub fn take_duplicate_keys(&mut self) -> Vec<crate::input::key_diagnostics::DuplicateKey> {
        self.commit.take_duplicate_keys()
    }

    #[inline]
    #[doc(hidden)] pub fn set_strict_keys(&mut self, strict: bool) {
        self.commit.set_strict_keys(Some(strict));
    }

    #[inline]
    #[doc(hidden)] pub fn is_strict_keys(&self) -> bool {
        self.commit.is_strict_keys()
    }

    #[inline]
    #[doc(hidden)] pub fn virtual_row_cold_budget(&self) -> (u64, usize) {
        self.commit.memo.virtual_row_cold_budget()
    }

    #[inline]
    #[doc(hidden)] pub fn set_virtual_row_cold_budget(&mut self, max_bytes: u64, max_entries: usize) {
        if self.commit.memo.set_virtual_row_cold_budget(max_bytes, max_entries) {
            self.commit.memo_reuse.prune_against(&self.commit.memo, Some(&mut self.commit.layout), Some(&mut self.tree), Some(&mut self.scene));
        }
    }

    // --- Tree state accessors ---

    #[inline]
    #[doc(hidden)] pub fn element_is_secure(&self, path: &str) -> bool {
        self.tree.element_is_secure(path)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn trace_goals(&self) -> impl Iterator<Item = (&str, [f32; 7])> {
        self.tree.trace_goals(&self.commit.layout)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn blank_leaves(&self) -> HashSet<&str> {
        self.tree.blank_leaves()
    }

    #[cfg(feature = "media")]
    #[inline]
    #[doc(hidden)] pub fn videos(&self) -> HashMap<String, crate::native_surface::Snapshot> {
        self.tree.videos()
    }

    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub fn drag_hit_gen(&self) -> u64 {
        self.tree.drag_hit_gen
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn has_playground(&self) -> bool {
        self.tree.has_playground
    }

    // --- Paint, frame, and host-preference accessors ---

    #[inline]
    #[doc(hidden)] pub fn system_materials(&self) -> &[crate::system_material::MaterialDraw] {
        self.paint.materials()
    }

    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn icon_aprons(&self) -> &[[u32; 3]] {
        self.paint.icon_aprons()
    }

    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn enable_paint_rank(&mut self) {
        self.paint.enable_paint_rank();
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn trace_channels(&self) -> Option<&HashMap<&'static str, (&'static str, f32)>> {
        self.frame.trace_channels()
    }

    #[inline]
    #[doc(hidden)] pub fn system_reduced_motion(&self) -> bool {
        self.host.system_reduced_motion()
    }

    #[inline]
    #[doc(hidden)] pub fn system_reduced_transparency(&self) -> bool {
        self.host.system_reduced_transparency()
    }
}
