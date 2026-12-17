//! Virtual desktop (`--desktop`) [`Member`] hosting for native overlays.

use std::sync::Arc;

use rune_json::Value;

use crate::desktop::Slot;
use crate::desktop::displays::VirtualDesktop;
use crate::frame::host_step::prepare_gpu_resources;
use crate::overlay::OverlayHost;
use crate::overlay::headless::{HeadlessOverlay, draw_ui_faded};
use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Renderer};
use crate::time::Instant;
use crate::tooling::{Args, FrameTiming, Kind, StartError, Trace};

use super::window::{Changes, Member};

/// One native overlay hosted inside a `--desktop` composite, stacked above all windows with no
/// default window shadow or rounded window corner.
#[doc(hidden)] pub struct DesktopOverlay {
    overlay: HeadlessOverlay,
    renderer: Option<Renderer>,
    virtual_t: f64,
}

impl DesktopOverlay {
    /// Builds a desktop overlay member from an [`OverlayHost`]. When explicitly selected with
    /// `--window <overlay> --scene NAME`, applies the scene and starts shown unless the handle
    /// already queued a hide.
    #[doc(hidden)] pub fn try_new(
        host: OverlayHost,
        args: &Args,
        selected: bool,
        scale: f32,
    ) -> Result<Self, StartError> {
        rune_host::app::headless_run::note_headless_runtime();
        let dark = args.theme.as_deref() != Some("light");
        let start_shown = selected && args.window.is_some() && args.scene.is_some();
        let overlay = HeadlessOverlay::prepare(
            host,
            args,
            selected,
            start_shown,
            None,
            scale,
            dark,
            Arc::new(|| {}),
        )
        .map_err(StartError::Headless)?;
        Ok(Self { overlay, renderer: None, virtual_t: 0.0 })
    }

    fn target_format(&self) -> rune_gpu::TextureFormat {
        if self.overlay.rt().srgb_blend() {
            OFFSCREEN_FORMAT
        } else {
            OFFSCREEN_FORMAT_LINEAR
        }
    }

    fn ensure_renderer(&mut self, gpu: &Gpu) -> Result<(), String> {
        let srgb = self.overlay.rt().srgb_blend();
        let format = self.target_format();
        if self.renderer.as_ref().is_some_and(|r| r.srgb_blend() == srgb && r.format() == format) {
            return Ok(());
        }
        if self.renderer.is_none() {
            let mut renderer = Renderer::try_new(&gpu.device, format)?;
            renderer.attach_gpu(gpu);
            self.renderer = Some(renderer);
        }
        let renderer = self.renderer.as_mut().expect("renderer just initialized");
        crate::window::rebuild_renderer_core(&gpu.device, renderer, format, self.overlay.rt_mut());
        Ok(())
    }
}

impl Member for DesktopOverlay {
    fn key(&self) -> &str { self.overlay.key() }
    fn frame(&self) -> [f32; 4] { self.overlay.frame() }
    fn visible(&self) -> bool { self.overlay.drawing() }
    fn finished(&self) -> bool { self.overlay.finished() }
    fn enable_key_warnings(&mut self) { self.overlay.rt_mut().commit.enable_key_warnings(); }
    fn use_clipboard(&mut self, clipboard: &rune_transfer::clipboard::MemoryClipboard) {
        let rt = self.overlay.rt_mut();
        if !rt.has_memory_clipboard() {
            rt.use_clipboard(clipboard);
        }
    }
    fn click_through(&self) -> bool { self.overlay.click_through() }
    fn hit_local(&self, local: (f32, f32)) -> bool { self.overlay.hit_local(local) }
    fn can_key(&self) -> bool { self.overlay.can_key() }
    fn on_top(&self) -> bool { true }
    fn z_rank(&self) -> u8 { self.overlay.z_rank() }
    fn radius(&self) -> f32 { 0.0 }
    fn shadow(&self) -> bool { false }
    fn srgb_blend(&self) -> bool { self.overlay.rt().srgb_blend() }
    fn features(&self) -> rune_gpu::Features { self.overlay.compositor_features() }

    fn start(&mut self, desktop: &VirtualDesktop) {
        let scale = self.overlay.rt().window_scale();
        self.overlay.resolve_frame(desktop, scale);
    }

    fn trace_on(&mut self) {
        let rt = self.overlay.rt_mut();
        rt.frame.enable_trace_channels(true);
        rt.scene.store_mut().audit_retargets(true);
    }

    fn drain(&mut self, desktop: &VirtualDesktop, t: f64) -> Changes {
        self.virtual_t = t;
        let ov = self.overlay.drain(desktop, t);
        if self.overlay.drawing() {
            self.overlay.with_driver(&mut |rt, app| rt.open_popup_headless(app));
        } else {
            self.overlay.with_driver(&mut |rt, app| {
                rt.cancel_popups(app);
                rt.refuse_file_dialog_unsupported("cannot open a file dialog while the overlay is hidden");
            });
        }
        Changes { front: ov.front, keys: ov.keys, release_keys: ov.release_keys }
    }

    fn pending(&self) -> bool { self.overlay.pending() }

    fn stale(&self) -> bool {
        let rt = self.overlay.rt();
        rt.stale() || rt.text.families_behind() || self.overlay.has_waiting_after_committed()
    }

    fn advance(&mut self, dt: f64) {
        self.virtual_t += dt;
        self.overlay.tick_presence(self.virtual_t);
        if !self.overlay.finished() {
            self.overlay.with_driver(&mut |rt, app| {
                let _anim = rt.frame(app, dt);
            });
        }
    }

    fn focus(&mut self, focused: bool) {
        self.overlay.with_driver(&mut |rt, app| {
            rt.window_focus(app, focused);
        });
    }

    fn resize_by(&mut self, _dw: f32, _dh: f32) {}

    fn input(&mut self, kind: &Kind, (x, y): (f32, f32)) {
        let zoom = self.overlay.rt().zoom().max(1e-4);
        let at = (x / zoom, y / zoom);
        self.overlay.with_driver(&mut |rt, app| {
            crate::tooling::script_input(rt, app, kind, at);
        });
    }

    fn leave(&mut self) { self.overlay.rt_mut().pointer_leave(); }

    fn find(&self, key: &str) -> Option<(f32, f32)> {
        let rt = self.overlay.rt();
        let zoom = rt.zoom();
        rt.find(key).map(|(x, y)| (x * zoom, y * zoom))
    }

    fn pointer(&self) -> Option<(f32, f32)> {
        let rt = self.overlay.rt();
        let zoom = rt.zoom();
        rt.pointer().map(|(x, y)| (x * zoom, y * zoom))
    }

    fn shortcut(&self, _shortcut: &rune_el::shortcuts::Shortcut) -> Result<(), rune_el::shortcuts::ShortcutError> {
        Err(rune_el::shortcuts::ShortcutError::UnknownId)
    }

    fn reopen_candidate(&self) -> crate::platform::reopen::Candidate {
        crate::platform::reopen::Candidate {
            reopenable: false,
            visible: false,
            minimized: false,
            hidden_at: None,
            main: false,
        }
    }

    fn reopen_hook(&mut self, _has_visible_windows: bool) -> bool { false }

    fn apply_prefs(&mut self, prefs: crate::tooling::LivePrefs) {
        if !self.overlay.finished() {
            prefs.apply_to(self.overlay.rt_mut());
        }
    }

    fn reopen(&mut self) -> Changes { Changes::default() }

    fn menu(&self, item: &str) -> Result<(), rune_host::app::shell_hooks::MenuError> {
        Err(rune_host::app::shell_hooks::MenuError::UnknownItem(item.to_owned()))
    }

    fn popup_open(&self) -> bool { self.overlay.rt().popup_menu().is_some() }

    fn resolve_popup(&mut self, picked: Option<&str>) -> Result<(), rune_el::popup_menu::PopupMenuError> {
        let mut out = None;
        self.overlay.with_driver(&mut |rt, app| {
            out = Some(rt.resolve_popup(app, picked));
        });
        out.expect("with_driver invokes closure")
    }

    fn file_dialog_open(&self) -> bool { self.overlay.rt().file_dialog().is_some() }

    fn resolve_file_dialog(&mut self, path: Option<std::path::PathBuf>) -> Result<(), rune_el::file_dialog::FileDialogError> {
        self.overlay.rt_mut().resolve_file_dialog(path)
    }

    fn resolve_file_dialog_files(&mut self, paths: Option<Vec<std::path::PathBuf>>) -> Result<(), rune_el::file_dialog::FileDialogError> {
        self.overlay.rt_mut().resolve_file_dialog_files(paths)
    }
    fn resolve_file_dialog_choice(&mut self, choice: Option<rune_el::file_dialog::FileDialogChoice>) -> Result<(), rune_el::file_dialog::FileDialogError> {
        self.overlay.rt_mut().resolve_file_dialog_choice(choice)
    }

    fn user_presence_open(&self) -> bool { self.overlay.rt().user_presence().is_some() }

    fn resolve_user_presence(&mut self, result: crate::UserPresenceResult) -> Result<(), crate::UserPresenceError> {
        self.overlay.rt_mut().resolve_user_presence(result)
    }

    fn render(
        &mut self,
        gpu: &Gpu,
        slot: &Slot,
        px: (u32, u32),
        dt: f64,
        update_ms: f64,
        _frame_start: Instant,
    ) -> Result<(), String> {
        self.ensure_renderer(gpu)?;
        let srgb = self.overlay.rt().srgb_blend();
        let format = self.target_format();
        let view = if srgb { &slot.srgb_blend_view } else { &slot.view };
        let opacity = self.overlay.opacity();
        let renderer = self.renderer.as_mut().expect("renderer ensured");
        prepare_gpu_resources(renderer, gpu, self.overlay.rt_mut(), px, false);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        if self.overlay.has_compositor() {
            let _anim = self.overlay.render_compositor(crate::frame::compositor::CompositorArgs {
                device: &gpu.device,
                queue: &gpu.queue,
                encoder: &mut encoder,
                target: view,
                format,
                size: px,
                dt,
                update_ms,
                ui: renderer,
            });
        } else {
            let rt = self.overlay.rt_mut();
            let clear = rt.clear_color_for([px.0 as f32, px.1 as f32]);
            draw_ui_faded(renderer, gpu, &mut encoder, view, rt, px, clear, opacity);
        }
        let captures = self.overlay.rt_mut().take_frame_captures();
        let capture = if !captures.is_empty() {
            let scale = self.overlay.rt().env.scale;
            crate::frame::capture::encode_gpu_captures(
                &gpu.device,
                &mut encoder,
                slot.texture(),
                true,
                format,
                srgb,
                px,
                scale,
                captures,
                &mut |id, res| self.overlay.rt_mut().answer_frame_capture(id, res),
            )
        } else {
            None
        };
        renderer.submit(&gpu.queue, encoder);
        if let Some(batch) = capture {
            for (id, res) in batch.finish_blocking(&gpu.device) {
                self.overlay.rt_mut().answer_frame_capture(id, res);
            }
        }
        let rt = self.overlay.rt_mut();
        for id in rt.take_after_presented() {
            rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
        }
        self.overlay.deliver_committed_headless();
        Ok(())
    }

    fn flush_interaction(&mut self) { self.overlay.rt_mut().interaction_flush(); }

    fn backdrop_dark(&self) -> Option<bool> { self.overlay.rt().backdrop_dark() }

    fn tree(&self, t: f64) -> Value {
        let mut tree = crate::tooling::tree_json_core(self.overlay.rt(), t);
        if let Some(placed) = self.overlay.placed() {
            tree["placed"] = placed;
        }
        tree
    }

    fn trace(&mut self, trace: &mut Trace, t_ms: f64, cpu_ms: f64) {
        trace.frame_timed_core(self.overlay.rt_mut(), t_ms, cpu_ms, FrameTiming::default());
    }

    fn summary(&mut self, device: &rune_gpu::Device) -> Option<String> {
        self.overlay.compositor_summary(device)
    }
}
