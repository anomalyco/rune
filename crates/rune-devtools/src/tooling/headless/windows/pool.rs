//! `WindowPool`'s bookkeeping: z order, which window has the keys, and hosting the windows
//! `rune::open_window` queues while the run goes on.
use super::*;

impl WindowPool {
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn new(
        mut windows: Vec<HostedWindow>,
        args: &Args,
        desktop: &VirtualDesktop,
        scale: f32,
        dark: bool,
        wake: HeadlessWake,
    ) -> Result<Self, crate::tooling::StartError> {
        let clipboard = rune_transfer::clipboard::memory();
        for w in &mut windows {
            let rt = w.app.rt_mut();
            if !rt.has_memory_clipboard() {
                rt.use_clipboard(&clipboard);
            }
            w.start_on_desktop(desktop);
        }
        let target_key = args.window.clone();
        let capture = match &target_key {
            Some(key) => windows.iter().position(|w| !w.finished() && w.key == *key),
            None if !windows.is_empty() => Some(0),
            None => None,
        };
        let mut z: Vec<usize> = (0..windows.len()).collect();
        let rank = |i: usize| {
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
            {
                windows[i].z_rank()
            }
            #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
            {
                u8::from(windows[i].on_top)
            }
        };
        rune_core::sort::small_sort_unstable_by(&mut z, |&a, &b| (rank(a), a) < (rank(b), b));
        let active = capture
            .filter(|&i| windows[i].can_key() || target_key.is_some())
            .or_else(|| z.iter().rev().copied().find(|&i| windows[i].can_key()));
        let mut pool = WindowPool {
            windows,
            z,
            active,
            pointer_captured: None,
            popup_pointer: popup::PopupPointerState::default(),
            capture,
            target_key,
            scale,
            dark,
            wake, clipboard, script_prefs: Default::default(), quit: quit::PoolQuit::default(), consent: quit::PoolConsent::default(),
        };
        // Drain any windows opened during initial state creation (`init`, `--scene`, `setup`).
        if let Err(err) = pool.drain_opened(args, desktop, None, true) {
            pool.shutdown_for_exit(args, desktop, 0.0);
            return Err(err);
        }
        // When `--window KEY` matched a window (initial or opened during startup), ensure it
        // starts active even if registered hidden or click-through.
        if let Some(cap) = pool.capture && pool.can_script_window(cap) {
            if pool.windows[cap].visible() {
                pool.bring_to_front(cap);
            }
            pool.active = Some(cap);
        }
        if !args.list_windows && let Some(initial) = pool.active.take() {
            pool.focus(Some(initial));
        }
        Ok(pool)
    }

    #[doc(hidden)] pub fn take_initial_gpu(&mut self) -> Option<Arc<crate::render::Gpu>> {
        if let Some(cap) = self.capture && let Some(gpu) = self.windows[cap].initial_gpu.take() {
            return Some(gpu);
        }
        self.windows.iter_mut().find_map(|w| w.initial_gpu.take())
    }

    #[doc(hidden)] pub fn take_frame_sink(&mut self) -> Option<Box<dyn crate::tooling::FrameSink>> { self.capture.and_then(|c| self.windows[c].frame_sink.take()).or_else(|| self.windows.iter_mut().find_map(|w| w.frame_sink.take())) }
    #[doc(hidden)] pub fn take_gpu_frame_sink(&mut self) -> Option<Box<dyn crate::tooling::GpuFrameSink>> { self.capture.and_then(|c| self.windows[c].gpu_frame_sink.take()).or_else(|| self.windows.iter_mut().find_map(|w| w.gpu_frame_sink.take())) }

    #[doc(hidden)] pub fn bring_to_front(&mut self, i: usize) {
        self.z.retain(|&j| j != i);
        self.z.push(i);
        sort_z(&mut self.z, &self.windows);
    }

    #[doc(hidden)] pub fn focus(&mut self, next: Option<usize>) {
        if self.active == next { return; }
        if let Some(old) = self.active {
            if self.pointer_captured == Some(old) { self.pointer_captured = None; }
            self.windows[old].app.window_focus(false);
        }
        if let Some(new) = next {
            self.windows[new].app.window_focus(true);
        }
        self.active = next;
    }

    fn topmost_visible(&self) -> Option<usize> {
        self.z.iter().rev().copied().find(|&i| self.windows[i].can_key())
    }

    #[doc(hidden)] pub fn settle_active(&mut self) {
        if self.pointer_captured.is_some_and(|i| !self.can_script_window(i)) {
            self.pointer_captured = None;
        }
        if self.active.is_some_and(|i| self.can_script_window(i)) {
            return;
        }
        let next = self.topmost_visible().or_else(|| self.capture.filter(|&i| self.can_script_window(i)));
        if next != self.active {
            self.focus(next);
        }
    }

    /// Drains any windows queued by `rune::open_window`. Returns true when at least one new
    /// window was hosted.
    fn has_pending_opens(&self) -> bool {
        !self.quitting()
            && (crate::windows::has_opened()
                || self.windows.iter().any(|w| !w.finished() && (w.app.has_pending_shared_windows() || { #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] { w.has_pending_overlays() } #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))] { false } })))
    }

    #[doc(hidden)] pub fn drain_opened(
        &mut self,
        args: &Args,
        desktop: &VirtualDesktop,
        current_frame: Option<usize>,
        startup: bool,
    ) -> Result<bool, crate::tooling::StartError> {
        let mut added = false;
        let mut opened_target = None;
        let mut last_focusable = None;
        while self.has_pending_opens() {
            let mut raw = crate::windows::take_opened();
            for w in &mut self.windows {
                if !w.finished() && w.app.has_pending_shared_windows() { raw.extend(w.app.take_pending_shared_windows()); }
                #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
                if !w.finished() && w.has_pending_overlays() { raw.extend(w.take_pending_overlays()); }
            }
            let specs = crate::windows::flatten_with_overlays(raw);
            if specs.is_empty() { break; }
            for spec in specs {
                if spec.key().is_empty() {
                    eprintln!("rune: empty window key");
                    spec.reject("empty window key".into());
                    continue;
                }
                if self.windows.iter().any(|w| !w.finished() && w.key == spec.key()) {
                    let reason = format!("a window keyed {:?} is already open", spec.key());
                    eprintln!("rune: {reason}");
                    spec.reject(reason);
                    continue;
                }
                let is_target = self.target_key.as_deref() == Some(spec.key());
                let mut win = spec.into_headless(args, is_target, false, self.scale, self.dark, self.wake.clone())?;
                self.script_prefs.apply_to(win.app.rt_mut());
                if !win.app.rt().has_memory_clipboard() {
                    win.app.rt_mut().use_clipboard(&self.clipboard);
                }
                win.start_on_desktop(desktop);
                win.opened_on_frame = current_frame;
                let idx = self.windows.len();
                let visible = win.visible();
                let can_key = win.can_key();
                self.windows.push(win);
                self.z.push(idx);
                sort_z(&mut self.z, &self.windows);
                if is_target {
                    self.capture = Some(idx);
                    opened_target = Some(idx);
                }
                if visible {
                    self.bring_to_front(idx);
                    if !startup && can_key {
                        last_focusable = Some(idx);
                    }
                }
                if current_frame.is_some() {
                    self.windows[idx].app.frame(0.0);
                    self.windows[idx].app.open_popup_headless();
                }
                added = true;
            }
        }
        if let Some(target) = opened_target.filter(|&i| !self.windows[i].finished()) {
            if self.windows[target].visible() {
                self.bring_to_front(target);
            }
            if startup {
                self.active = Some(target);
            } else {
                self.focus(Some(target));
            }
        } else if let Some(idx) = last_focusable.filter(|&i| self.windows[i].can_key()) {
            self.focus(Some(idx));
        }
        Ok(added)
    }

    #[doc(hidden)] pub fn drain_all(
        &mut self,
        args: &Args,
        desktop: &VirtualDesktop,
        t: f64,
        current_frame: Option<usize>,
    ) -> Result<Option<crate::windows::PlaceRequest>, crate::tooling::StartError> {
        if self.poll_quit_cleanup(t) || self.exited() { return Ok(None); }
        let mut capture_place = None;
        for _ in 0..PASSES {
            self.drain_opened(args, desktop, current_frame, false)?;
            let mut i = 0;
            while i < self.windows.len() {
                let (is_capture, was_visible, quitting) = (self.capture == Some(i), self.windows[i].visible(), self.quitting());
                let changes = self.windows[i].drain_requests(desktop, t, is_capture, quitting);
                if was_visible && !self.windows[i].visible() && self.pointer_captured == Some(i) {
                    self.pointer_captured = None;
                }
                if is_capture && let Some(p) = changes.place { capture_place = Some(p); }
                if changes.front && self.windows[i].visible() { self.bring_to_front(i); }
                if changes.keys && self.windows[i].can_key() { self.focus(Some(i)); }
                if let Some(after) = changes.quit {
                    self.handle_programmatic_quit(after, t);
                    if self.exited() { return Ok(capture_place); }
                } else {
                    if let Some(consent) = changes.handle_consent {
                        self.handle_app_consent(consent, t);
                        if self.exited() { return Ok(capture_place); }
                    }
                    if let Some(consent) = changes.tx_consent {
                        self.handle_tx_consent(consent, t);
                        if self.exited() { return Ok(capture_place); }
                    }
                    if changes.user_close_request && !self.quitting() {
                        self.close_requested_at(i, t);
                        if self.exited() { return Ok(capture_place); }
                    }
                }
                i += 1;
            }
            if self.poll_quit_cleanup(t) { return Ok(capture_place); }
            self.settle_active();
            if !self.has_pending_opens() && !self.windows.iter().any(|w| !w.finished() && w.pending()) {
                break;
            }
        }
        Ok(capture_place)
    }

    /// Runs pending `Tx::prepare_text` / `Tx::prepare_text_erased` idle warming for live
    /// windows that have already completed their first frame, matching real window hosts'
    /// post-frame idle turn (`any_host.rs` / `win32/post_frame.rs`).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn run_text_idle_turns(&mut self, k: usize) -> bool {
        let mut ran = false;
        let active = self.active;
        for idx in active.into_iter().chain((0..self.windows.len()).filter(move |&i| active != Some(i))) {
            let w = &mut self.windows[idx];
            if w.finished() {
                continue;
            }
            if w.app.text_idle_owed() {
                let after_first_frame = match w.opened_on_frame {
                    None => k >= 1,
                    Some(opened) => k > opened,
                };
                if after_first_frame {
                    let _stages = w.observability.scope_stages(None);
                    let _ = w.app.text_idle_turn();
                    ran = true;
                } else if active == Some(idx) {
                    // Wait for the active window's own post-first-frame idle turn so a background
                    // window cannot steal an erased `Tx::prepare_text_erased` request.
                    break;
                }
            }
        }
        ran
    }

    #[doc(hidden)] pub fn compositor_features(&self) -> rune_gpu::Features {
        self.windows.iter().fold(rune_gpu::Features::empty(), |f, w| f | w.app.compositor_features())
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn missing_window_error(&self) -> String {
        match &self.target_key {
            Some(key) => format!("no window {key:?}; use --list-windows"),
            None => "the app created no windows".into(),
        }
    }
}

fn sort_z(z: &mut [usize], windows: &[HostedWindow]) {
    let rank = |i: usize| { #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] { windows[i].z_rank() } #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))] { u8::from(windows[i].on_top) } };
    for i in 1..z.len() { let mut j = i; while j > 0 && rank(z[j - 1]) > rank(z[j]) { z.swap(j - 1, j); j -= 1; } }
}
