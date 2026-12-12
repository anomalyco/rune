//! Visible-idle rest (`REST_AFTER = 10 s`) and sustained active-trim (`SUSTAINED_TRIM_AFTER = 30 s`)
//! execution for [`Running`] web canvases and islands.

use crate::window::{RestEffect, RestEvent};

use super::{Running, panic_hook, web_math};

impl Running {
    /// Steps this canvas's [`crate::window::Rest`] state machine and runs any resulting
    /// [`RestEffect::TrimUnused`] or [`RestEffect::GiveBackUnused`].
    ///
    /// Returns `true` when an app hook (`App::on_rest` / `App::on_active_trim`) marked the view
    /// stale and needs a redraw. (`RestEffect::GiveBackAll` is handled directly by
    /// `Running::commit_hidden`.)
    pub(super) fn step_rest(&mut self, event: RestEvent) -> bool {
        let mut needs_redraw = false;
        for effect in crate::window::rest::step(&mut self.rest, event) {
            match effect {
                RestEffect::TrimUnused => {
                    needs_redraw |= self.trim_unused();
                }
                RestEffect::GiveBackUnused => {
                    needs_redraw |= self.give_back_idle();
                }
                RestEffect::GiveBackAll => {}
            }
        }
        needs_redraw
    }

    /// Executes [`RestEffect::GiveBackUnused`] after 10 s visible & idle: trims runtime caches,
    /// invokes `App::on_rest`, releases unused renderer pools and the retained `"last frame"`
    /// partial-redraw texture (calling `GPUTexture.destroy()` on `wasm32`), and polls WebGL2 if
    /// needed so GPU resources reclaim immediately without triggering a redraw.
    fn give_back_idle(&mut self) -> bool {
        if !crate::window::Presented::is_valid(&self.last_presented) {
            self.last_presented = None;
        }
        self.app.rt_mut().rest();
        let stale = {
            let _phase = panic_hook::enter_phase(crate::PanicPhase::Update);
            self.app.run_on_rest()
        };
        if !stale {
            self.app.rt_mut().schedule_pending_wakes();
        }
        if let Some(cpu) = self.draw.cpu_mut()
            && cpu.give_back(false, &mut self.app.rt_mut().text.atlas.resident_caches)
        {
            self.app.rt_mut().invalidate();
        }
        self.in_canvas.give_back_cpu(false);
        self.in_canvas.give_back_gpu(false);
        if let Some(side) = self.draw.gpu_mut() {
            let caches_before = self.app.rt().text.atlas.resident_caches.len();
            let tiles_before = self.app.rt().text.atlas.resident_cache_tiles.len();
            let rt = self.app.rt_mut();
            side.renderer.core.sync_outline_used_rows(rt.text.atlas.outlines.rows());
            let _ = side.renderer.give_back(false, &mut rt.text.atlas.resident_caches, &rt.images);
            if web_math::needs_device_poll(side.backend) {
                let _ = side.gpu.device.poll(wgpu::PollType::Poll);
            }
            let atlas = &mut rt.text.atlas;
            let resident = &atlas.resident_caches;
            atlas.resident_cache_tiles.retain(|node, _| resident.contains_key(node));
            let evicted = atlas.resident_caches.len() != caches_before
                || atlas.resident_cache_tiles.len() != tiles_before;
            if evicted {
                rt.invalidate();
            }
        }
        stale
    }

    /// Executes [`RestEffect::TrimUnused`] every 30 s during continuous animations: trims unused
    /// runtime caches, invokes `App::on_active_trim`, soft-trims renderer warm pools and stale
    /// retained damage, and polls WebGL2 if needed.
    fn trim_unused(&mut self) -> bool {
        self.app.rt_mut().trim_unused();
        let stale = {
            let _phase = panic_hook::enter_phase(crate::PanicPhase::Update);
            self.app.run_on_active_trim()
        };
        if !stale {
            self.app.rt_mut().schedule_pending_wakes();
        }
        if let Some(cpu) = self.draw.cpu_mut() {
            cpu.trim_unused(&mut self.app.rt_mut().text.atlas.resident_caches);
        }
        self.in_canvas.trim_unused();
        if let Some(side) = self.draw.gpu_mut() {
            let rt = self.app.rt_mut();
            side.renderer.core.sync_outline_used_rows(rt.text.atlas.outlines.rows());
            side.renderer.trim_unused(&mut rt.text.atlas.resident_caches, &rt.images);
            if web_math::needs_device_poll(side.backend) {
                let _ = side.gpu.device.poll(wgpu::PollType::Poll);
            }
            let atlas = &mut rt.text.atlas;
            let resident = &atlas.resident_caches;
            atlas.resident_cache_tiles.retain(|node, _| resident.contains_key(node));
        }
        stale
    }
}
