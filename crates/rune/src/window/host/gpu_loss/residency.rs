use super::Host;
use crate::window::DriverBridge;

/// Field-split helper clearing cached per-window GPU residency when another `Host` field is borrowed.
pub(in crate::window) fn clear_gpu_residency_fields(
    rt: &crate::runtime::RuntimeCore,
    handle: &crate::window::handle::WindowHandle,
    lost_epoch: Option<u64>,
) {
    let wid = rt.residency_window_id();
    rt.set_gpu_residency(None);
    rt.set_gpu_resource_usage(None);
    rt.clear_shader_statuses();
    handle.sync_gpu_snapshots(None, None);
    crate::render::residency::remove_window_residency(wid);
    if let Some(epoch) = lost_epoch {
        crate::render::residency::purge_lost_device_epoch(epoch);
    }
}

/// Publishes both [`crate::render::WindowResidency`] and [`crate::render::GpuResourceUsage`]
/// snapshots into `rt`, `handle`, and the process-wide residency ledger, with the window's
/// `LayerSurfaces` breakdown from the same walk when it asked for one.
#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
pub(in crate::window) fn publish_gpu_snapshots(
    renderer: &crate::render::Renderer,
    rt: &crate::runtime::RuntimeCore,
    handle: &crate::window::handle::WindowHandle,
) {
    let wid = rt.residency_window_id();
    let sample = renderer.residency_sample(
        wid,
        Some(&rt.text.atlas),
        Some(&rt.images),
        handle.residency_detail(),
    );
    let usage = renderer.gpu_resource_usage_for(wid);
    rt.set_gpu_residency(Some(sample.residency()));
    rt.set_gpu_resource_usage(Some(usage));
    handle.sync_gpu_snapshots(Some(sample), Some(usage));
    crate::render::residency::publish_window_residency(sample.residency());
}

/// Publishes per-frame residency and GPU resource snapshots when opt-in tracking is enabled, with
/// the window's `LayerSurfaces` breakdown from the same walk when it asked for one.
pub(in crate::window) fn publish_frame_gpu_snapshots_if_enabled(
    renderer: &crate::render::Renderer,
    rt: &crate::runtime::RuntimeCore,
    handle: &crate::window::handle::WindowHandle,
) {
    let wid = rt.residency_window_id();
    if let Some(sample) = crate::render::residency::publish_frame_residency_if_enabled(
        renderer,
        wid,
        &rt.text.atlas,
        &rt.images,
        handle.residency_detail(),
    ) {
        let usage = renderer.gpu_resource_usage_for(wid);
        rt.set_gpu_residency(Some(sample.residency()));
        rt.set_gpu_resource_usage(Some(usage));
        handle.sync_gpu_snapshots(Some(sample), Some(usage));
    }
}

impl Host {
    /// Polls settled element-shader compilations from this host's GPU renderer into the runtime
    /// before stepping a frame. Returns `true` when any shader watched by the view changed status.
    pub(in crate::window) fn flush_element_shader_statuses(&mut self) -> bool {
        let Some((gpu, renderer)) = &mut self.gpu else {
            return false;
        };
        crate::frame::host_step::flush_element_shader_statuses(renderer, gpu, self.app.rt_mut())
    }

    /// Clears cached per-window GPU residency across `rt`, `native_handle`, and the global ledger,
    /// purging `lost_epoch` when the torn-down GPU device was lost.
    pub(in crate::window) fn clear_gpu_residency(&self, lost_epoch: Option<u64>) {
        clear_gpu_residency_fields(self.app.rt(), &self.native_handle, lost_epoch);
    }

    /// Applies queued [`crate::Tx::release_damage_copy`] requests and fulfills on-demand
    /// [`crate::Tx::read_gpu_resources`] callbacks against this host's live renderer.
    pub(in crate::window) fn apply_gpu_resource_requests(&mut self) {
        if self.app.rt_mut().take_release_damage_copy()
            && let Some((_, renderer)) = &mut self.gpu
        {
            renderer.release_damage_copy();
        }
        let prewarm = self.app.rt().take_prewarm_shaders();
        if !prewarm.is_empty() {
            let changed = rune_render::element_shader::merge_prewarm_specs(&mut self.prewarm_shaders, prewarm.iter().cloned());
            if let Some((gpu, renderer)) = &mut self.gpu {
                renderer.set_frame_wake(self.app.rt().live_wake());
                if changed { renderer.set_prewarm_shaders(self.prewarm_shaders.iter().cloned()); }
                for spec in &prewarm { renderer.prewarm_shader(&gpu.device, spec); }
                crate::frame::host_step::watch_element_shaders(renderer, gpu, self.app.rt_mut());
            }
        }
        if !self.app.rt().has_pending_gpu_resource_reads() {
            return;
        }
        let usage = self.gpu.as_ref().map(|(_, renderer)| {
            renderer.gpu_resource_usage_for(self.app.rt().residency_window_id())
        });
        self.app.rt().set_gpu_resource_usage(usage);
        self.native_handle.set_gpu_resource_usage(usage);
        if self.app.driver(|rt, app| rt.deliver_gpu_resource_reads(app, usage))
            && let Some(w) = self.shown_win()
        {
            w.request_redraw();
        }
    }

    /// Executes a single post-frame cold-cache trim queued via [`crate::Tx::request_cold_trim`]:
    /// evicts stale text layouts down to `512 KiB`, flushes cold memos and parked virtuals, runs
    /// companion `trim_unused` hooks, and trims `Layers::spare` down to the warm floor without
    /// disturbing mounted views or active loops.
    pub(in crate::window) fn apply_post_frame_cold_trim(&mut self) {
        if !self.app.rt_mut().apply_pending_cold_trim() {
            return;
        }
        if let Some((gpu, renderer)) = &mut self.gpu {
            #[cfg(all(target_os = "macos", feature = "metal-backend"))]
            rune_gpu::metal::reap_completed(&gpu.device);
            let pools = self.retire.trim_spare_to_warm(
                gpu,
                renderer,
                self.app.rt_mut(),
                self.native_handle.residency_detail(),
            );
            self.native_handle.sync_runtime_residency(self.app.rt(), pools);
        } else {
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            if let Some(p) = self.win.as_mut().and_then(|w| w.native.mode.cpu_painter_mut()) {
                p.trim_unused(&mut self.app.rt_mut().text.atlas.resident_caches);
            }
        }
        crate::window::rest::maybe_trim_heap();
    }
}
