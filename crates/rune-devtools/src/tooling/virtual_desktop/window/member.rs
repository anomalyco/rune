//! [`Member`] and [`FrameHost`] implementations for a headless virtual-desktop [`Window`].

use std::sync::Arc;

use rune_json::Value;

use crate::app::WindowRequest;
use crate::desktop::Slot;
use crate::desktop::displays::VirtualDesktop;
use crate::el::Shell;
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{
    self, Acquire, FrameHost, Gate, RenderPrep, StepInfo, draw_ui, prepare_gpu_resources,
};
use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Renderer};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::tooling::{FrameTiming, Kind, Trace};
use crate::window::WakeEvent;
use crate::WindowHandle;

use super::{Changes, DesktopRenderArgs, Member, Window};

impl Member for Window {
    fn key(&self) -> &str { &self.key }
    fn frame(&self) -> [f32; 4] { self.frame }
    fn visible(&self) -> bool { self.life.shown() }
    fn finished(&self) -> bool { self.life.finished() }
    fn enable_key_warnings(&mut self) { self.app.rt_mut().enable_key_warnings(); }
    fn use_clipboard(&mut self, clipboard: &rune_transfer::clipboard::MemoryClipboard) {
        let rt = self.app.rt_mut();
        if !rt.has_memory_clipboard() {
            rt.use_clipboard(clipboard);
        }
    }
    fn run_on_ready(&mut self) -> bool {
        let Some(mut ready) = self.on_ready.take() else { return false };
        let handle = self.handle.clone().unwrap_or_else(|| WindowHandle::new(&self.key));
        ready(&handle);
        true
    }
    fn click_through(&self) -> bool { self.click_through }
    fn opacity(&self) -> f32 { self.opacity.current() }
    fn on_top(&self) -> bool { self.on_top }
    fn radius(&self) -> f32 { self.radius }
    fn shadow(&self) -> bool { self.shadow }
    fn srgb_blend(&self) -> bool { self.app.rt().srgb_blend() }
    fn take_initial_gpu(&mut self) -> Option<Arc<Gpu>> { self.initial_gpu.take() }
    fn take_frame_sink(&mut self) -> Option<Box<dyn crate::tooling::FrameSink>> { self.frame_sink.take() }
    fn features(&self) -> rune_gpu::Features { self.app.compositor_features() }

    fn start(&mut self, desktop: &VirtualDesktop) {
        let display = desktop.display_at(self.position);
        self.visible = display.frame.map(|v| v as f32);
        let (w, mut h) = match self.physical {
            Some((w, h)) => ((f64::from(w) / display.scale) as f32, (f64::from(h) / display.scale) as f32),
            None => (self.frame[2], self.frame[3]),
        };
        if self.fit_height {
            let scale = self.app.rt().window_scale();
            self.app.rt_mut().set_viewport((w, h), scale);
            h = crate::window::frame::clamp_size((w, self.app.content_height()), self.limits.0, self.limits.1).1;
        }
        let rect = if self.centered && self.position.is_none() {
            crate::window::frame::target([self.visible[0], self.visible[1], w, h], None, self.limits.0, true, self.visible, self.resize_anchor, None)
        } else {
            desktop.open_at(self.position, (w, h))
        };
        self.resize(rect);
    }

    fn trace_on(&mut self) {
        let rt = self.app.rt_mut();
        rt.frame.enable_trace_channels(true);
        rt.scene.store_mut().audit_retargets(true);
    }

    fn drain(&mut self, desktop: &VirtualDesktop, t: f64) -> Changes {
        let mut changes = Changes::default();
        self.shortcuts.drain();
        self.menus.drain();
        let _receiving = self.shortcuts.receiving();
        let requests = self.app.drain_updates(&mut self.menus);
        if let Some((order, req)) = requests.app_hide {
            self.app.rt_mut().host.latch_app_hide(order, req);
        }
        if let Some(p) = requests.position { self.move_to(desktop.to_points(p)); }
        if let Some((x, y)) = requests.logical_position { self.move_to((x as f32, y as f32)); }
        if let Some(place) = &requests.place { self.place(desktop, place, t); }
        if let Some(request) = requests.window { self.request(request, &mut changes); }
        if requests.activation == Some(crate::app::Activation::Focus) && self.life.shown() { changes.front = true; changes.keys = true; }
        // `quit` ends a native app; a recording runs to the end of its timeline.
        let queued = self.handle.as_ref().map(WindowHandle::take_headless).unwrap_or_default();
        for event in queued {
            match event {
                WakeEvent::Window(_, request) => self.request(request, &mut changes),
                WakeEvent::Place(_, place) => self.place(desktop, &place, t),
                WakeEvent::Position(_, p) => self.move_to(desktop.to_points(p)),
                WakeEvent::LogicalPosition(_, (x, y)) => self.move_to((x as f32, y as f32)),
                WakeEvent::OuterFrame(_, (x, y), size) => {
                    if self.frame_anim.take().is_some_and(|a| a.notify) {
                        self.app.rt_mut().push_frame_landed(crate::FrameLanded { frame: self.frame, superseded: true });
                    }
                    self.app.rt_mut().host.window_frame = None;
                    let (w, h) = crate::window::frame::clamp_size(size, self.limits.0, self.limits.1);
                    self.resize([x as f32, y as f32, w, h]);
                }
                WakeEvent::Zoom(_) => {}
                WakeEvent::Focus(_) if self.life.shown() => { changes.front = true; changes.keys = true; }
                WakeEvent::Level(_, on) => self.on_top = on,
                #[cfg(not(target_arch = "wasm32"))]
                WakeEvent::ColorScheme(_, scheme) => { self.app.rt_mut().set_color_scheme(scheme); }
                WakeEvent::ResizeAnchor(_, anchor) => { self.resize_anchor = anchor; self.app.rt_mut().host.set_resize_anchor(anchor); }
                WakeEvent::SizeLimits(_, limits) => self.limits = limits.as_tuple(),
                WakeEvent::AspectRatio(_, ratio) => self.aspect_ratio = ratio,
                WakeEvent::KeepAwake(_, on) => {
                    if let Some(h) = &self.handle { h.set_keep_awake_state(on); }
                    self.app.rt_mut().set_keep_awake(on);
                }
                WakeEvent::InhibitShortcuts(_, on) => {
                    if let Some(h) = &self.handle { h.set_inhibit_shortcuts_state(on); }
                    self.app.rt_mut().set_inhibit_shortcuts(on);
                }
                WakeEvent::SystemChrome(_, chrome) => {
                    if let Some(h) = &self.handle { h.set_system_chrome_state(chrome); }
                    _ = self.app.rt_mut().set_system_chrome(chrome);
                    _ = self.app.rt_mut().host.system_chrome.take_change();
                }

                WakeEvent::Frame(_, mut request) => {
                    let rt = self.app.rt_mut();
                    request.spring = request.resolve_handle_spring(rt.reduced_motion);
                    rt.host.window_frame = Some(rt.host.window_frame.unwrap_or_default().merge(request));
                }
                WakeEvent::Opacity(_, r) => {
                    let rt = self.app.rt_mut();
                    rt.host.window_opacity = Some(crate::window::opacity::OpacityRequest::new(r.target, r.spring.filter(|_| !rt.reduced_motion)));
                }
                WakeEvent::BindOpacity(_, bound) => {
                    let rt = self.app.rt_mut();
                    let reduced = rt.reduced_motion;
                    rt.host.window_opacity = None;
                    #[cfg(not(target_arch = "wasm32"))] self.opacity.bind(*bound, t, reduced, self.life.shown(), None);
                    #[cfg(target_arch = "wasm32")] self.opacity.bind(*bound, t, reduced, self.life.shown());
                    if let Some(h) = &self.handle { h.set_opacity_state(self.opacity.current()); }
                }
                _ => {}
            }
        }
        for _ in 0..8 {
            // A headless desktop draws no Dock to minimize into (`Activation::Minimize` too).
            self.app.rt_mut().minimize_step(crate::window::MinimizeEvent::Lost);
            let user_close = self.app.rt_mut().take_user_close_request();
            match self.app.rt_mut().shell_request.take() {
                Some(Shell::Close) => self.close(),
                Some(Shell::Quit | Shell::Relaunch) => {}
                None if user_close => self.close_requested(),
                None => {}
            }
            if self.life.shown() {
                self.app.open_popup_headless();
            } else {
                self.app.cancel_popups();
                self.app.rt_mut().refuse_file_dialog("cannot open a file dialog while the window is hidden");
                self.app.rt_mut().refuse_share("cannot open a share sheet while the window is hidden");
                self.app.rt_mut().refuse_auth_session("cannot open an authentication session while the window is hidden");
                self.app.rt_mut().refuse_user_presence();
                self.app.rt_mut().refuse_payment("cannot open a payment sheet while the window is hidden");
            }
            if self.app.rt().shell_request.is_none() && !self.app.rt().has_user_close_request() { break; }
        }
        changes
    }

    fn pending(&self) -> bool {
        self.shared_core.asks_window()
            || self.app.has_updates()
            || self.app.has_pending_shared_windows()
            || self.has_pending_overlays()
            || self.app.rt().shell_request.is_some()
            || self.app.rt().has_user_close_request()
            || self.handle.as_ref().is_some_and(WindowHandle::headless_pending)
    }

    fn has_pending_shared_windows(&self) -> bool { self.app.has_pending_shared_windows() }

    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> {
        self.app.take_pending_shared_windows()
    }
    fn has_pending_overlays(&self) -> bool {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        { self.overlay_defaults.is_some() && self.shared_core.has_overlays() }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        false
    }
    fn take_pending_overlays(&mut self) -> Vec<crate::AnyWindowSpec> {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            let Some(defaults) = self.overlay_defaults.as_ref() else { return Vec::new() };
            self.shared_core.take_overlays().into_iter().filter_map(|b| b(defaults)).map(|p| crate::AnyWindowSpec::overlay(p.into_overlay_host())).collect()
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        Vec::new()
    }

    fn stale(&self) -> bool {
        self.app.rt().stale() || self.app.is_shared_stale() || self.app.rt().text.families_behind()
    }
    fn advance(&mut self, dt: f64) {
        self.virtual_t += dt;
        self.take_desktop_frame(self.virtual_t);
        self.step_desktop_opacity();
        if !self.idle {
            let scale = self.app.rt().window_scale();
            self.step_desktop_frame(scale);
        }
        {
            let rt = self.app.rt_mut();
            rt.host.window_resting = self.frame_anim.is_none() && rt.host.window_frame.is_none() && !self.opacity.is_animating() && rt.host.window_opacity.is_none();
        }
        let animating = self.app.frame(dt);
        if self.app.rt().host.window_frame.is_some() {
            let shown = if self.app.rt_mut().host.fit.take_held() { 0.0 } else { dt };
            self.take_desktop_frame(self.virtual_t - shown);
        } else {
            if self.app.rt().host.window_opacity.is_some() {
                self.take_desktop_opacity(self.virtual_t - dt);
            }
            let rt = self.app.rt_mut();
            if let Some(anchor) = rt.host.window_resize_anchor.take() { self.resize_anchor = anchor; }
            if let Some(limits) = rt.host.window_size_limits.take() { self.limits = limits.as_tuple(); }
            if let Some(ratio) = rt.host.window_aspect_ratio.take() { self.aspect_ratio = ratio; }
            if let Some(keep_awake) = rt.host.window_keep_awake.take()
                && let Some(h) = &self.handle
            {
                h.set_keep_awake_state(keep_awake);
            }
            if let Some(inhibit) = rt.host.window_inhibit_shortcuts.take()
                && let Some(h) = &self.handle
            {
                h.set_inhibit_shortcuts_state(inhibit);
            }
            if let Some(chrome) = rt.host.system_chrome.take_change().copied()
                && let Some(h) = &self.handle
            {
                h.set_system_chrome_state(chrome);
            }
        }
        self.idle = !animating && self.frame_anim.is_none() && !self.opacity.is_animating();
    }
    fn focus(&mut self, focused: bool) { self.app.window_focus(focused); }

    fn resize_by(&mut self, dw: f32, dh: f32) {
        let rt = self.app.rt_mut();
        let scale = rt.window_scale();
        crate::tooling::step_resize(rt, &mut self.resize_from, (dw, dh), scale);
        let (w, h) = rt.window_viewport();
        self.frame[2] = w;
        self.frame[3] = h;
    }

    fn input(&mut self, kind: &Kind, (x, y): (f32, f32)) {
        let zoom = self.app.rt().zoom();
        self.app.script_input(kind, (x / zoom, y / zoom));
    }

    fn leave(&mut self) { self.app.rt_mut().pointer_leave(); }
    fn find(&self, key: &str) -> Option<(f32, f32)> {
        let rt = self.app.rt();
        let zoom = rt.zoom();
        rt.find(key).map(|(x, y)| (x * zoom, y * zoom))
    }
    fn pointer(&self) -> Option<(f32, f32)> {
        let rt = self.app.rt();
        let zoom = rt.zoom();
        rt.pointer().map(|(x, y)| (x * zoom, y * zoom))
    }
    fn shortcut(&self, shortcut: &rune_el::shortcuts::Shortcut) -> Result<(), rune_el::shortcuts::ShortcutError> { self.shortcuts_core.fire(shortcut) }

    fn reopen_candidate(&self) -> crate::platform::reopen::Candidate {
        crate::platform::reopen::Candidate {
            reopenable: !self.life.finished() && !self.panel,
            visible: self.life.shown(),
            // A headless desktop has no Dock to minimize into.
            minimized: false,
            hidden_at: self.life.hidden_at(),
            main: self.main,
        }
    }

    fn reopen_hook(&mut self, has_visible_windows: bool) -> bool {
        if self.life.finished() { return false; }
        self.app.run_on_reopen(has_visible_windows)
    }

    fn power_hook(&mut self, event: rune_host::app::shell_hooks::PowerEvent) {
        if self.life.finished() { return; }
        self.app.run_on_power(event);
    }

    fn clipboard_change_hook(&mut self) {
        if self.life.finished() { return; }
        self.app.run_on_clipboard_change();
    }

    fn apply_prefs(&mut self, prefs: crate::tooling::LivePrefs) {
        if self.life.finished() { return; }
        prefs.apply_to(self.app.rt_mut());
    }

    fn reopen(&mut self) -> Changes {
        let mut changes = Changes::default();
        self.request(WindowRequest::Open(None), &mut changes);
        changes
    }
    fn close_requested(&mut self) { Window::close_requested(self); }
    fn quit_requested(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        if self.life.finished() { return None; }
        self.app.run_on_quit_request(reason)
    }
    fn menu(&self, item: &str) -> Result<(), rune_host::app::shell_hooks::MenuError> { self.menus.fire(item) }
    fn popup_open(&self) -> bool { self.app.rt().popup_menu().is_some() }
    fn resolve_popup(&mut self, picked: Option<&str>) -> Result<(), rune_el::popup_menu::PopupMenuError> { self.app.resolve_popup(picked) }
    fn file_dialog_open(&self) -> bool { self.app.rt().file_dialog().is_some() }
    fn resolve_file_dialog(&mut self, path: Option<std::path::PathBuf>) -> Result<(), rune_el::file_dialog::FileDialogError> { self.app.rt_mut().resolve_file_dialog(path) }
    fn resolve_file_dialog_files(&mut self, paths: Option<Vec<std::path::PathBuf>>) -> Result<(), rune_el::file_dialog::FileDialogError> { self.app.rt_mut().resolve_file_dialog_files(paths) }
    fn resolve_file_dialog_choice(&mut self, choice: Option<rune_el::file_dialog::FileDialogChoice>) -> Result<(), rune_el::file_dialog::FileDialogError> { self.app.rt_mut().resolve_file_dialog_choice(choice) }
    fn user_presence_open(&self) -> bool { self.app.rt().user_presence().is_some() }
    fn resolve_user_presence(&mut self, result: crate::UserPresenceResult) -> Result<(), crate::UserPresenceError> { self.app.rt_mut().resolve_user_presence(result) }

    fn render(&mut self, gpu: &Gpu, slot: &Slot, px: (u32, u32), dt: f64, update_ms: f64, frame_start: Instant) -> Result<(), String> {
        let mut frame = DesktopFrame {
            window: self,
            gpu,
            slot,
            px,
            dt,
            update_ms,
            frame_start,
            encoded_stamp: None,
            error: None,
        };
        host_step::run(&mut frame);
        match frame.error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn flush_interaction(&mut self) { self.app.rt_mut().interaction_flush(); }

    fn backdrop_dark(&self) -> Option<bool> { self.app.rt().backdrop_dark() }

    fn tree(&self, t: f64) -> Value {
        let mut tree = crate::tooling::tree_json_core(self.app.rt(), t);
        if let Some(placed) = &self.placed { tree["placed"] = placed.clone(); }
        tree
    }

    fn trace(&mut self, trace: &mut Trace, t_ms: f64, cpu_ms: f64) {
        trace.frame_timed_core(self.app.rt_mut(), t_ms, cpu_ms, FrameTiming::default());
    }
    fn summary(&mut self, device: &rune_gpu::Device) -> Option<String> { self.app.compositor_summary(device) }
}

#[doc(hidden)] pub struct DesktopFrame<'a> {
    window: &'a mut Window,
    gpu: &'a Gpu,
    slot: &'a Slot,
    px: (u32, u32),
    dt: f64,
    update_ms: f64,
    frame_start: Instant,
    encoded_stamp: Option<Instant>,
    error: Option<String>,
}

impl DesktopFrame<'_> {
    #[inline]
    fn target_format(&self) -> rune_gpu::TextureFormat {
        if self.window.app.rt().srgb_blend() { OFFSCREEN_FORMAT } else { OFFSCREEN_FORMAT_LINEAR }
    }
}

impl FrameHost for DesktopFrame<'_> {
    type Drawable = ();
    type Prepared = (rune_gpu::CommandEncoder, Option<crate::frame::capture::GpuCaptureBatch>);

    #[inline]
    fn gate(&mut self) -> Gate {
        let animating = self.window.app.rt().animating;
        Gate::PreStepped(StepInfo {
            runtime_animating: animating,
            animating,
            dt: self.dt,
            update_ms: self.update_ms,
            presents_at: None,
        })
    }

    #[inline]
    fn needs_reblend(&self) -> bool {
        let srgb = self.window.app.rt().srgb_blend();
        let format = self.target_format();
        self.window.renderer.as_ref().is_none_or(|r| r.srgb_blend() != srgb || r.format() != format)
    }

    #[inline]
    fn reblend(&mut self) -> bool {
        let format = self.target_format();
        if self.window.renderer.is_none() {
            match Renderer::try_new(&self.gpu.device, format) {
                Ok(mut renderer) => {
                    renderer.attach_gpu(self.gpu);
                    self.window.renderer = Some(renderer);
                }
                Err(err) => {
                    self.error = Some(err);
                    return false;
                }
            }
        }
        let renderer = self.window.renderer.as_mut().unwrap();
        crate::window::rebuild_renderer_core(&self.gpu.device, renderer, format, self.window.app.rt_mut());
        true
    }

    #[inline]
    fn acquire(&mut self) -> Acquire<()> { Acquire::Ready(()) }

    #[inline]
    fn step_runtime(&mut self) -> StepInfo {
        unreachable!("virtual desktop renders through Gate::PreStepped")
    }

    #[inline]
    fn prepare_render(&mut self, _drawable: (), _info: &mut StepInfo) -> RenderPrep<(rune_gpu::CommandEncoder, Option<crate::frame::capture::GpuCaptureBatch>)> {
        let renderer = self.window.renderer.as_mut().expect("renderer ensured by pre-reblend");
        crate::frame::encoded::begin_sampled_surfaces(&self.window.reports, renderer);
        prepare_gpu_resources(renderer, self.gpu, self.window.app.rt_mut(), self.px, false);
        RenderPrep::Ready((self.gpu.device.create_command_encoder(&Default::default()), None))
    }

    #[inline]
    fn render(&mut self, (encoder, capture): &mut (rune_gpu::CommandEncoder, Option<crate::frame::capture::GpuCaptureBatch>), info: &StepInfo) -> bool {
        let srgb = self.window.app.rt().srgb_blend();
        let format = self.target_format();
        let view = if srgb { &self.slot.srgb_blend_view } else { &self.slot.view };
        let renderer = self.window.renderer.as_mut().expect("renderer ensured by pre-reblend");
        let animating = if self.window.app.has_compositor() {
            self.window.app.render_compositor(DesktopRenderArgs {
                device: &self.gpu.device,
                queue: &self.gpu.queue,
                encoder,
                target: view,
                format,
                size: self.px,
                dt: info.dt,
                update_ms: info.update_ms,
                ui: renderer,
            })
        } else {
            let rt = self.window.app.rt_mut();
            let clear = rt.clear_color_for([self.px.0 as f32, self.px.1 as f32]);
            draw_ui(renderer, self.gpu, encoder, view, rt, self.px, clear);
            false
        };
        let captures = self.window.app.rt_mut().take_frame_captures();
        if !captures.is_empty() {
            let scale = self.window.app.rt().env.scale;
            *capture = crate::frame::capture::encode_gpu_captures(
                &self.gpu.device,
                encoder,
                self.slot.texture(),
                true,
                format,
                self.window.app.rt().srgb_blend(),
                self.px,
                scale,
                captures,
                &mut |id, res| self.window.app.rt_mut().answer_frame_capture(id, res),
            );
        }
        animating
    }

    #[inline]
    fn submit_and_present(&mut self, (encoder, capture): (rune_gpu::CommandEncoder, Option<crate::frame::capture::GpuCaptureBatch>), _info: &StepInfo) -> Instant {
        let renderer = self.window.renderer.as_mut().expect("renderer ensured by pre-reblend");
        renderer.submit(&self.gpu.queue, encoder);
        crate::frame::encoded::collect_sampled_surfaces(&mut self.window.reports, renderer);
        if let Some(batch) = capture {
            for (id, res) in batch.finish_blocking(&self.gpu.device) {
                self.window.app.rt_mut().answer_frame_capture(id, res);
            }
        }
        let rt = self.window.app.rt_mut();
        for id in rt.take_after_presented() {
            rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
        }
        self.encoded_stamp = self.window.reports.stamp();
        crate::time::now()
    }

    #[inline]
    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        (None, self.window.app.rt_mut())
    }

    #[inline]
    fn settle(&mut self, _submitted: Instant, info: &StepInfo) {
        self.window.reports.set_cache_counts(self.window.app.rt().cache_counts());
        self.window.reports.drawn(self.encoded_stamp, None, self.frame_start, info.update_ms);
    }
}
