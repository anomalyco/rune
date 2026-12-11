//! Runtime-owned host bridge methods and narrow crate-internal accessors for external modules
//! (`open_url`, `window`, `tooling`, `motion_gate`, `overlay`, `system_material`).
//! Keeping these `impl RuntimeCore` and `impl HostState` blocks inside `runtime` eliminates
//! scattered inherent impls and direct sub-state field reads across the crate.

use super::*;

impl window_requests::HostState {
    /// Opens `link`, or records it off a window, where it counts as taken.
    pub(crate) fn open_link(
        &mut self,
        link: &crate::open_url::Link,
    ) -> Result<(), crate::OpenUrlError> {
        if !self.open_urls_natively {
            self.push_url_request(link.url.clone());
            return Ok(());
        }
        crate::open_url::open_system(link)
    }

    /// Opens `link` on Unix desktop with an optional Wayland `XDG_ACTIVATION_TOKEN`, or records
    /// it off a live window.
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    pub(crate) fn open_link_with_token(
        &mut self,
        link: &crate::open_url::Link,
        token: Option<&str>,
    ) -> Result<(), crate::OpenUrlError> {
        if !self.open_urls_natively {
            self.push_url_request(link.url.clone());
            return Ok(());
        }
        crate::open_url::open_system_with_token(link, token)
    }

    /// Claims each scheme with the system in a live window, or records it in a headless run.
    pub(crate) fn claim_url_schemes(&mut self, claims: Vec<crate::open_url::scheme::Claim>) {
        for crate::open_url::scheme::Claim { scheme, reply } in claims {
            if self.open_urls_natively {
                crate::open_url::scheme::register(scheme, reply);
            } else {
                self.push_url_scheme_request(scheme);
                reply.send(Ok(()));
            }
        }
    }
}

impl RuntimeCore {
    pub(crate) fn open_urls(&mut self, links: Vec<crate::open_url::Link>) {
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
        self.open_urls_with(links, window_requests::HostState::open_link);
    }

    /// `open_urls` with the opener as a seam, for tests: each `Tx::open_url_then` callback is
    /// queued with its link's result.
    pub(crate) fn open_urls_with(
        &mut self,
        links: Vec<crate::open_url::Link>,
        mut open: impl FnMut(
            &mut window_requests::HostState,
            &crate::open_url::Link,
        ) -> Result<(), crate::OpenUrlError>,
    ) {
        for link in links {
            let result = open(&mut self.host, &link);
            if let Some(f) = link.opened.as_ref().and_then(crate::open_url::Opened::take) {
                self.url_opened(f, result);
            }
        }
    }

    /// Steps the minimize the app asked for, saying whether this shell carries it out now. The
    /// one effect is a minimize, run once the window is as the turn leaves it.
    #[inline]
    pub(crate) fn minimize_step(&mut self, event: crate::window::MinimizeEvent) -> bool {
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
    pub(crate) fn clear_window_backdrop(&mut self) {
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
    pub(crate) fn clear_wayland_backdrop(&mut self) {
        self.clear_window_backdrop();
        self.set_wayland_blur_materials(false);
    }

    // --- Motion state accessors (`self.motion` is private to `crate::runtime`) ---

    #[inline]
    pub(crate) fn enable_motion_needs_cause(&mut self) {
        self.motion.enable_motion_needs_cause();
    }

    #[inline]
    pub(crate) fn anim_sources(&self) -> u16 {
        self.motion.anim_sources()
    }

    #[inline]
    pub(crate) fn take_launch_trace_events(&mut self) -> Vec<flights::LaunchTraceEvent> {
        self.motion.take_launch_trace_events()
    }

    #[inline]
    pub(crate) fn rewind(&self) -> Option<&crate::rewind::Rewind> {
        self.motion.rewind()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn text_flight_count(&self) -> usize {
        self.motion.text_flight_count()
    }

    // --- Keyboard state test accessor (`self.kbd` is private to `crate::runtime`) ---

    #[cfg(test)]
    #[inline]
    pub(crate) fn native_view_focus_owner(&self) -> crate::native_view::focus::KeyboardOwner {
        self.kbd.native_view_focus.owner()
    }

    // --- Commit state accessors ---

    #[inline]
    pub(crate) fn take_commit_why(&mut self) -> u16 {
        self.commit.take_commit_why()
    }

    #[inline]
    pub(crate) fn clear_commit_why(&mut self) {
        self.commit.clear_commit_why();
    }

    #[inline]
    pub(crate) fn take_commit_kind(&mut self) -> Option<&'static str> {
        self.commit.take_commit_kind()
    }

    #[inline]
    pub(crate) fn enable_key_warnings(&mut self) {
        self.commit.enable_key_warnings();
    }

    #[inline]
    pub(crate) fn key_warnings(&self) -> Option<&[String]> {
        self.commit.key_warnings()
    }

    #[inline]
    pub(crate) fn duplicate_keys(&self) -> &[crate::input::key_diagnostics::DuplicateKey] {
        self.commit.duplicate_keys()
    }

    #[inline]
    pub(crate) fn take_duplicate_keys(&mut self) -> Vec<crate::input::key_diagnostics::DuplicateKey> {
        self.commit.take_duplicate_keys()
    }

    #[inline]
    pub(crate) fn set_strict_keys(&mut self, strict: bool) {
        self.commit.set_strict_keys(Some(strict));
    }

    #[inline]
    pub(crate) fn is_strict_keys(&self) -> bool {
        self.commit.is_strict_keys()
    }

    // --- Tree state accessors ---

    #[inline]
    pub(crate) fn element_is_secure(&self, path: &str) -> bool {
        self.tree.element_is_secure(path)
    }

    #[inline]
    pub(crate) fn trace_goals(&self) -> impl Iterator<Item = (&str, [f32; 7])> {
        self.tree.trace_goals()
    }

    #[inline]
    pub(crate) fn blank_leaves(&self) -> HashSet<&str> {
        self.tree.blank_leaves()
    }

    #[cfg(feature = "media")]
    #[inline]
    pub(crate) fn videos(&self) -> HashMap<String, crate::video::Snapshot> {
        self.tree.videos()
    }

    #[cfg(target_os = "windows")]
    #[inline]
    pub(crate) fn drag_hit_gen(&self) -> u64 {
        self.tree.drag_hit_gen
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn has_playground(&self) -> bool {
        self.tree.has_playground
    }

    // --- Paint, frame, and host-preference accessors ---

    #[inline]
    pub(crate) fn system_materials(&self) -> &[crate::system_material::MaterialDraw] {
        self.paint.materials()
    }

    #[inline]
    pub(crate) fn icon_aprons(&self) -> &[[u32; 3]] {
        self.paint.icon_aprons()
    }

    #[inline]
    pub(crate) fn enable_paint_rank(&mut self) {
        self.paint.enable_paint_rank();
    }

    #[inline]
    pub(crate) fn trace_channels(&self) -> Option<&HashMap<&'static str, (&'static str, f32)>> {
        self.frame.trace_channels()
    }

    #[inline]
    pub(crate) fn system_reduced_motion(&self) -> bool {
        self.host.system_reduced_motion()
    }

    #[inline]
    pub(crate) fn system_reduced_transparency(&self) -> bool {
        self.host.system_reduced_transparency()
    }
}
