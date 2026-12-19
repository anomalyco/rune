//! Warming an overlay's glyphs, pipelines and retained alpha-zero surface before its first show.

use super::*;
use crate::window::DriverBridge;

impl OverlayCore {
    #[doc(hidden)] pub fn warm(&mut self, app: &mut dyn OverlayApp) {
        if self.poll_terminal_gpu_loss(app) { return; }
        app.frame(0.0);
        app.rt_mut().settle_reveal();
        app.frame(0.0);
        self.clock.hold(crate::time::now());
        self.warm_frame(app);
    }

    #[doc(hidden)] pub fn warm_frame(&mut self, app: &mut dyn OverlayApp) {
        if self.poll_terminal_gpu_loss(app) { return; }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.sync_layer_drop_interest(app.rt());
        self.publish_regions(app.rt());
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel {
            let _prewarm = panel.prewarm();
            self.dirty = true;
            self.draw_frame(app, None, true);
            if let Some(gpu) = &self.gpu { rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).ok(); }
            let _ = self.poll_terminal_gpu_loss(app);
            return;
        }
        let Some(live) = self.surface.live() else { return };
        self.warm_offscreen(app, (live.config.width, live.config.height));
    }

    #[doc(hidden)] pub fn warm_offscreen(&mut self, app: &mut dyn OverlayApp, size: (u32, u32)) {
        if self.poll_device_for_terminal_loss(app) { return; }
        let (enc, _target) = {
            let (Some(renderer), Some(gpu)) = (&mut self.renderer, &self.gpu) else { return };
            let target = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some("overlay prewarm"), size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1, sample_count: 1, dimension: rune_gpu::TextureDimension::D2,
                format: renderer.format(), usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
            });
            let view = target.create_view(&Default::default());
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            render_frame(app, OverlayRenderArgs {
                device: &gpu.device, queue: &gpu.queue, encoder: &mut enc,
                target: &view, format: renderer.format(), size,
                dt: 0.0, update_ms: 0.0, ui: renderer,
            });
            renderer.damage_drawn().ok();
            (enc, target)
        };
        // Pre-submit poll so a validation/destroy error inside `render_compositor` aborts before
        // `renderer.submit`, then post-submit wait + poll catches async submission failure.
        if self.poll_device_for_terminal_loss(app) { return; }
        if let (Some(renderer), Some(gpu)) = (&mut self.renderer, &self.gpu) {
            renderer.submit(&gpu.queue, enc);
            rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).ok();
        }
        let _ = self.poll_terminal_gpu_loss(app);
    }
}

/// Backing scale (device pixels per window point) to pass to `OverlayCore::rescale` when a
/// layer-shell surface resizes without a scale change. `rescale` sizes the surface buffer and
/// updates the runtime via `RuntimeCore::set_viewport`, both of which take `window_scale()`
/// rather than `env.scale` (`window_scale * zoom`).
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn layer_resize_scale(rt: &RuntimeCore) -> f32 {
    rt.window_scale()
}

/// Routes a layer-shell IME event into the runtime, invalidating `ImeSync`'s cached cursor area
/// on `Enabled`/`Disabled` just like `host_events::ime` does for winit windows.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn deliver_layer_ime(
    rt: &mut RuntimeCore,
    ime_sync: &mut crate::input::host_events::ImeSync,
    ime: crate::Ime,
) {
    if matches!(ime, crate::Ime::Enabled | crate::Ime::Disabled) {
        ime_sync.invalidate_area();
    }
    ime_sync.note_ime(&ime);
    crate::input::host_events::ime_core(rt, None, ime);
}

/// Computes the next `ImeStep` for a layer-shell overlay, hands it to `apply`, and forwards any
/// immediate `Ime::Enabled`/`Disabled` transition into `rt`.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn sync_layer_ime(
    rt: &mut RuntimeCore,
    ime_sync: &mut crate::input::host_events::ImeSync,
    focused: bool,
    compose_active: bool,
    apply: impl FnOnce(crate::input::host_events::ImeStep) -> Option<crate::Ime>,
) -> bool {
    let step = crate::input::host_events::ime_sync_step_with_compose(
        rt,
        ime_sync,
        focused,
        compose_active,
    );
    if let Some(ime) = apply(step) {
        ime_sync.note_ime(&ime);
        crate::input::host_events::ime_core(rt, None, ime);
        return true;
    }
    false
}
