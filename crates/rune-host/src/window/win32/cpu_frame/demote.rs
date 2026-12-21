//! In-place Windows demotion from a permanently lost GPU surface onto `CpuPainter`.

use super::*;

/// Whether `CpuPainter` already holds a previously painted frame that `KeepPreviousFrame` may
/// safely retain. After [`Host::demote_to_cpu`] installs a fresh empty DIB (`Shown::Nothing`),
/// `Win::first_frame.ready()` remains `true` from the prior GPU frame; requiring
/// `!matches!(shown, Shown::Nothing)` prevents keeping an empty CPU buffer on a blocking
/// `NeedsGpu` frame without disturbing `first_frame` lifecycle or cloak state.
#[doc(hidden)] pub const fn has_previous_cpu_frame(first_frame_ready: bool, shown: Shown) -> bool {
    first_frame_ready && !matches!(shown, Shown::Nothing)
}

impl Host {
    /// Demotes a live opaque GPU window in place onto `CpuPainter` (`GpuJob::Failed`) after
    /// GPU surface recovery is exhausted, keeping the window on screen instead of tearing it down.
    #[doc(hidden)] pub fn demote_to_cpu(&mut self) -> Result<(), String> {
        self.assert_no_live_frame_texture();
        self.release_live_gpu();
        self.shutdown_retained_present();
        let (size, display, scale) = {
            let Some(w) = self.win.as_mut() else {
                return Err("window already closed".into());
            };
            #[cfg(feature = "windows-system-material")]
            {
                let native = &mut w.native;
                native.materials.teardown(native.mode.handover_mut());
            }
            w.native.compositor_pace.disable();
            w.native.slot.reset();
            w.native.dxgi_present.reset();
            w.native.font_redraw_pending = false;
            w.native.lost_handover_topmost = None;
            drop(w.native.mode.take_handover());
            let phys = w.window.inner_size();
            let size = drawable_size(
                Some((w.config.width, w.config.height)),
                (phys.width, phys.height),
                max_surface_dim(None),
            );
            let display = w
                .window
                .current_monitor()
                .map_or((0, 0), |m| (m.size().width, m.size().height));
            (size, display, w.window.scale_factor() as f32)
        };
        if exceeds_dib_limit(size) {
            return Err(format!("{} x {} window exceeds CPU frame buffer cap", size.0, size.1));
        }
        let Some((prefault, capacity, painter)) = self.cpu_side(size, display) else {
            return Err("no memory for the window's CPU frame buffer".into());
        };
        let cpu = Cpu {
            pacing: CpuPacing::default(),
            grid: RefreshGrid::default(),
            buffer: Buffer::Touching(prefault, capacity),
            presenter: AsyncPresenter::with_wake({
                let h = self.native_handle.clone();
                Arc::new(move || h.send(WakeEvent::App))
            }),
            painter,
            shown: Shown::Nothing,
            shown_scale_bits: scale.to_bits(),
            backing_lost: true,
            show: None,
            last_frame: CpuLastFrame::None,
            needs_gpu_log: NeedsGpuLogGate::default(),
        };
        let Some(w) = self.win.as_mut() else {
            let _ = cpu.into_dib();
            return Err("window already closed".into());
        };
        w.surface = None;
        w.alpha = None;
        w.corners = None;
        w.surface_ok = true;
        w.swap_generation = 0;
        w.presented = None;
        w.damage.reset();
        w.backoff_step(BackoffEvent::Lapsed);
        w.config = rune_gpu::SurfaceConfiguration {
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST,
            format: rune_gpu::TextureFormat::Bgra8Unorm,
            width: size.0,
            height: size.1,
            present_mode: rune_gpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: crate::window::surface::FRAME_LATENCY,
            alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            color_space: Default::default(),
        };
        w.native.mode = SurfaceMode::Cpu { cpu, job: GpuJob::Failed };
        w.timer_frame.no_longer_quiet();
        w.loop_frame.touched();
        crate::window::cpu_takes_atlases_back(self.app.rt_mut());
        {
            let rt = self.app.rt_mut();
            crate::window::cpu_first::frame_host::clear_stale_resident_caches(rt);
            rt.set_transparent(false);
            rt.set_viewport((size.0 as f32 / scale, size.1 as f32 / scale), scale);
            rt.set_renderer_kind(crate::RendererKind::Cpu);
            rt.reset_shader_statuses();
            rt.invalidate();
        }
        crate::window::host::create::apply_reattach_failure_render_tier(self.app.rt_mut(), true);
        self.sync_gpu_adapter_info(None);
        self.clear_backdrop_runtime_state();
        self.idle = false;
        if self.life.covered_by(crate::window::state::Cover::Surface) {
            self.life.cover(crate::window::state::Cover::Surface, false);
        }
        if let Some(w) = self.win.as_ref() {
            w.request_redraw();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::has_previous_cpu_frame;
    use crate::CpuFirst;
    use crate::gpu::fallback::Policy;
    use crate::render::cpu_boot::NeedsGpu;
    use crate::window::cpu_first::{CpuGpuState, NeedsGpuEscalation, NeedsGpuPaint};
    use crate::window::win32::cpu_frame::Shown;

    #[test]
    fn give_up_demoted_cpu_buffer_does_not_keep_previous_frame() {
        assert!(!has_previous_cpu_frame(false, Shown::Nothing));
        assert!(!has_previous_cpu_frame(true, Shown::Nothing));
        assert!(!has_previous_cpu_frame(false, Shown::Waiting));
        assert!(has_previous_cpu_frame(true, Shown::Waiting));
        assert!(!has_previous_cpu_frame(false, Shown::Copied((800, 600))));
        assert!(has_previous_cpu_frame(true, Shown::Copied((800, 600))));
        assert!(has_previous_cpu_frame(true, Shown::PendingFull((800, 600))));

        let empty = CpuFirst::Auto.needs_gpu_policy(
            Policy::Automatic,
            CpuGpuState::Failed,
            has_previous_cpu_frame(true, Shown::Nothing),
            NeedsGpu::NativeSurface,
        );
        assert_eq!(empty.paint, NeedsGpuPaint::Unavailable);
        assert_eq!(empty.escalation, NeedsGpuEscalation::GpuUnavailable);

        let painted = CpuFirst::Auto.needs_gpu_policy(
            Policy::Automatic,
            CpuGpuState::Failed,
            has_previous_cpu_frame(true, Shown::Copied((800, 600))),
            NeedsGpu::NativeSurface,
        );
        assert_eq!(painted.paint, NeedsGpuPaint::KeepPreviousFrame);
        assert_eq!(painted.escalation, NeedsGpuEscalation::GpuUnavailable);
    }
}
