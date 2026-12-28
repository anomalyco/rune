//! Runtime GPU residency snapshots and queued `Tx::read_gpu_resources` fulfillment.

use super::*;

impl RuntimeCore {
    /// Stable per-runtime window identifier used to key [`crate::render::WindowResidency`].
    #[inline]
    #[doc(hidden)] pub fn residency_window_id(&self) -> u64 {
        self.host.companion.runtime_id()
    }

    /// Stores the latest GPU residency snapshot published by this window's renderer (or `None`
    /// after GPU teardown/loss).
    #[inline]
    #[doc(hidden)] pub fn set_gpu_residency(&self, snapshot: Option<crate::render::WindowResidency>) {
        self.host.companion.set_gpu_residency(snapshot);
    }

    /// Zero-allocation CPU/GPU residency snapshot combining the latest published GPU residency
    /// (if a GPU renderer is attached) with fresh CPU glyph-atlas and outline counters.
    #[doc(hidden)] pub fn residency_snapshot(&self) -> crate::render::WindowResidency {
        let mut snap = crate::render::residency::runtime_cpu_residency(
            &self.text.atlas,
            self.host.companion.gpu_residency(),
        );
        if snap.window_id == 0 {
            snap.window_id = self.host.companion.runtime_id();
        }
        snap
    }

    /// Latest per-kind GPU texture and buffer byte breakdown published by this window's renderer,
    /// or `None` when no GPU renderer snapshot has been published yet.
    #[inline]
    #[doc(hidden)] pub fn gpu_resource_usage(&self) -> Option<crate::render::GpuResourceUsage> {
        self.host.companion.gpu_resources()
    }

    /// Stores the latest per-kind GPU resource snapshot published by this window's renderer (or
    /// `None` after GPU teardown/loss).
    #[inline]
    #[doc(hidden)] pub fn set_gpu_resource_usage(&self, usage: Option<crate::render::GpuResourceUsage>) {
        self.host.companion.set_gpu_resources(usage);
    }

    /// Marks whether a live window host fulfills queued [`Tx::read_gpu_resources`] requests directly
    /// against its GPU renderer.
    #[inline]
    #[doc(hidden)] pub fn set_gpu_resources_hosted(&self, hosted: bool) {
        self.host.companion.set_gpu_resources_hosted(hosted);
    }

    /// Returns `true` and clears the flag when a handler requested [`Tx::release_damage_copy`].
    #[inline]
    #[doc(hidden)] pub fn take_release_damage_copy(&self) -> bool {
        self.host.companion.take_release_damage_copy()
    }

    /// Returns `true` and clears the flag when a handler requested [`Tx::request_cold_trim`].
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn take_cold_trim(&self) -> bool {
        self.host.companion.take_cold_trim()
    }

    /// Whether any [`Tx::read_gpu_resources`] callback is queued for host fulfillment.
    #[inline]
    #[doc(hidden)] pub fn has_pending_gpu_resource_reads(&self) -> bool {
        self.host.companion.has_pending_gpu_resource_reads()
    }

    /// Drains any custom [`ShaderSpec`](crate::ShaderSpec)s queued via [`Tx::prewarm_shader`] or
    /// [`Tx::prewarm_shaders`].
    #[inline]
    #[doc(hidden)] pub fn take_prewarm_shaders(&self) -> Vec<crate::ShaderSpec> {
        self.host.companion.take_prewarm_shaders()
    }

    /// On headless/non-hosted runtimes, fulfills queued [`Tx::read_gpu_resources`] callbacks in
    /// the current dispatch turn with the runtime's cached snapshot (or `None`).
    #[doc(hidden)] pub fn run_headless_gpu_resource_reads(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        ran_shared: &mut bool,
    ) {
        if self.host.companion.gpu_resources_hosted() {
            return;
        }
        let reads = tx.take_cold(|cold| &mut cold.gpu_resource_reads);
        if reads.is_empty() {
            return;
        }
        let usage = self.gpu_resource_usage();
        for read in reads {
            let outer_live = std::mem::replace(&mut tx.live_only, false);
            let outer_local = std::mem::replace(&mut tx.local_only, false);
            let outer_mods = (
                std::mem::replace(&mut tx.mods, self.kbd.held_mods),
                std::mem::replace(&mut tx.key_modifier_state, self.kbd.key_modifier_state),
                std::mem::replace(&mut tx.key_platform, Some(self.kbd.key_platform)),
            );
            let ok = self.run_guarded_handler(app, tx, |this, app, out| {
                if let Some(f) = read.take() {
                    f(app.states(), usage, out);
                    this.commit.dirty = true;
                    this.commit.note_state_mutated();
                }
            });
            let stayed_local = tx.stays_local();
            tx.live_only = outer_live;
            tx.local_only = outer_local;
            (tx.mods, tx.key_modifier_state, tx.key_platform) = outer_mods;
            if !ok {
                *ran_shared = true;
                break;
            }
            if !stayed_local {
                *ran_shared = true;
            }
        }
        let again = tx.take_cold(|cold| &mut cold.gpu_resource_reads);
        if !again.is_empty() {
            self.frame.pending.cold_mut().gpu_resource_reads.extend(again);
        }
    }

    /// Delivers queued [`Tx::read_gpu_resources`] callbacks on a live host with a freshly sampled
    /// `usage` snapshot. Returns `true` when at least one callback ran.
    #[doc(hidden)] pub fn deliver_gpu_resource_reads(
        &mut self,
        app: &mut dyn AppDriver,
        usage: Option<crate::render::GpuResourceUsage>,
    ) -> bool {
        let reads = self.host.companion.take_gpu_resource_reads();
        if reads.is_empty() {
            return false;
        }
        let mut any = false;
        for read in reads {
            let Some(f) = read.take() else { continue };
            let (mut one, stall) = self.begin_update(app);
            if self.panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(
                    self.panic_location_capture_enabled(),
                );
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    f(app.states(), usage, &mut one);
                })) {
                    Ok(()) => {
                        self.finish_update(app, stall, one, true, false);
                    }
                    Err(payload) => {
                        drop(one);
                        stall.end_named("a `read_gpu_resources` callback");
                        self.handle_caught_panic(app, crate::PanicPhase::Update, payload);
                    }
                }
            } else {
                f(app.states(), usage, &mut one);
                self.finish_update(app, stall, one, true, false);
            }
            any = true;
        }
        any
    }
}
