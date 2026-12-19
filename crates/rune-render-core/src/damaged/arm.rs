//! Arming partial-frame rectangles: the plain, culled, cycle and loop entry points.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArmKind { Normal, ScrollBlit, SyntheticEmpty }

impl Renderer {
    /// Whether non-scroll partial-damage arming is currently suppressed while unfocused
    /// (`ColdUnfocused`, `PrimingUnfocused`, or `PrimedUnfocused`). Unfocused scroll-blit arming
    /// (`arm_damage_scroll_culled`) remains eligible.
    #[inline]
    pub fn is_damage_suppressed_unfocused(&self) -> bool {
        lock(&self.damage).retained.is_suppressed_unfocused()
    }

    /// Whether `"last frame"` is currently allocated in [`RetainedState::Behind`] and matches
    /// `spec` (never `Cold`, `Priming`, `Primed`, `TbdrGate`, or `Current`).
    #[inline]
    pub fn is_damage_behind_for(&self, spec: RetainedSpec) -> bool {
        lock(&self.damage).retained.is_behind_for(spec)
    }

    /// Arms a whole-frame catch-up draw against a matching focused [`RetainedState::Behind`]
    /// texture without running `cull_instances` (since `draw_armed` discards culled runs when
    /// `!retained.is_current()`), returning `false` without mutating state when a policy cap,
    /// small-area TBDR gate, or unfocused state applies.
    #[allow(clippy::too_many_arguments)]
    pub fn arm_damage_behind_catchup(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        instances: &[Instance],
        clear: [f32; 4],
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
        copy_dst: bool,
    ) -> bool {
        if !supports_clear(clear) || size.0 == 0 || size.1 == 0 {
            return false;
        }
        let spec = RetainedSpec { size, format, view_format: self.format, needs_blit: !copy_dst };
        let ready = {
            let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
            d.retained.is_behind_for(spec)
                && d.retained.unfocused_since().is_none()
                && !d.policy.exceeds_cap_for(size, format)
                && !d.policy.gates_small_area_for(size, format)
        };
        if !ready {
            return false;
        }
        let whole = [[0, 0, size.0, size.1]];
        let target = DamageTarget { clear, size, format, copy_dst };
        self.arm_damage_target(device, queue, &whole, target, None, ArmKind::Normal);
        let mut d = lock(&self.damage);
        if d.armed.is_empty() {
            return false;
        }
        d.record_armed_prefix(instances);
        d.sync_gauge();
        true
    }

    /// Static policy rejection reason when `(size, format)` exceeds the active retained-damage
    /// size cap (`"apple tbdr size"` / `"mobile tbdr size"`), or `None` when within cap.
    #[inline]
    pub fn damage_size_cap_reason(
        &self,
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
    ) -> Option<&'static str> {
        let policy = lock(&self.damage).policy;
        policy
            .exceeds_cap_for(size, format)
            .then(|| policy.reject_reason(true))
    }

    /// The next `draw` may redraw only `rects` (`[x, y, width, height]` each, target pixels, at
    /// most `MAX_RECTS`) of a `size` drawable of `format`, cleared to `clear`. `copy_dst` is
    /// whether the presentation target supports `COPY_DST`; when false, a fullscreen exact-texel
    /// blit pipeline is prepared instead.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn arm_damage(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        rects: &[[u32; 4]],
        clear: [f32; 4],
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
        copy_dst: bool,
    ) {
        self.arm_damage_target(
            device,
            queue,
            rects,
            DamageTarget {
                clear,
                size,
                format,
                copy_dst,
            },
            None,
            ArmKind::Normal,
        );
    }

    fn arm_damage_target(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        rects: &[[u32; 4]],
        target: DamageTarget,
        precomputed_pixels: Option<u64>,
        kind: ArmKind,
    ) {
        let scroll_blit = kind == ArmKind::ScrollBlit;
        let synthetic_present = kind == ArmKind::SyntheticEmpty;
        let DamageTarget {
            clear,
            size,
            format,
            copy_dst,
        } = target;
        let mut d = lock(&self.damage);
        if !supports_clear(clear) {
            d.armed.clear();
            d.loop_armed = false;
            d.drawn = Some(Err("clear"));
            return;
        }
        if size.0 == 0 || size.1 == 0 {
            d.armed.clear();
            d.loop_armed = false;
            d.drawn = Some(Err("size"));
            return;
        }
        let clear_transparent = clear == [0.0; 4];
        let needs_blit = !copy_dst;
        let spec = RetainedSpec {
            size,
            format,
            view_format: self.format,
            needs_blit,
        };
        let policy = d.policy;
        let event = if scroll_blit {
            RetainedEvent::ArmScroll { spec }
        } else {
            let armed_pixels = if !policy.exceeds_cap_for(size, format)
                && policy.gates_small_area_for(size, format)
            {
                precomputed_pixels.unwrap_or_else(|| armed_rect_pixels(rects, size))
            } else {
                0
            };
            RetainedEvent::Arm { spec, armed_pixels, synthetic_present }
        };
        let (effect, retired) = d.retained.step_with_policy(event, policy);
        let cold_synthetic = effect == RetainedEffect::PrimeDirect
            && (synthetic_present || d.retained.priming_spec().is_none());
        if effect == RetainedEffect::None || cold_synthetic {
            (d.loop_armed, d.layers_reached, d.use_copy) = (false, false, false);
            d.armed.clear();
            d.hazard_scratch.reset_armed();
            let old_runs = d.runs.take();
            d.scratch.stash_runs(old_runs);
            let reason = if cold_synthetic { "synthetic cold" } else {
                policy.reject_reason_for(policy.exceeds_cap_for(size, format), d.retained.is_suppressed_unfocused())
            };
            d.drawn = Some(Err(reason));
            #[cfg(not(target_arch = "wasm32"))]
            d.present_baseline.begin_frame();
            d.sync_gauge();
            drop((d, retired));
            return;
        }
        if effect != RetainedEffect::PrimeDirect {
            if clear_transparent
                && d.clear_transparent
                    .as_ref()
                    .is_none_or(|c| c.format != self.format)
            {
                d.clear_transparent = Some(Clear::new(device, self.format));
            }
            if needs_blit && d.blit.as_ref().is_none_or(|b| b.format != self.format) {
                d.blit = Some(Blit::new(device, self.format));
            }
            if effect == RetainedEffect::Allocate {
                let view_formats = if self.format != format {
                    &[self.format][..]
                } else {
                    &[]
                };
                let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT
                    | rune_gpu::TextureUsages::COPY_SRC
                    | if needs_blit {
                        rune_gpu::TextureUsages::TEXTURE_BINDING
                    } else {
                        rune_gpu::TextureUsages::COPY_DST
                    };
                let texture = device.create_texture(&rune_gpu::TextureDescriptor {
                    label: Some("last frame"),
                    size: rune_gpu::Extent3d {
                        width: size.0,
                        height: size.1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: rune_gpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats,
                });
                let view = texture.create_view(&rune_gpu::TextureViewDescriptor {
                    format: (self.format != format).then_some(self.format),
                    ..Default::default()
                });
                let blit_bind =
                    needs_blit.then(|| d.blit.as_ref().expect("blit prepared").bind(device, &view));
                d.retained.install(Retained {
                    texture: texture.into(),
                    view,
                    view_format: self.format,
                    blit_bind,
                    hazards: RetainedHazards::default(),
                    scroll_back: None,
                });
            }
            if !clear_transparent && d.retained.is_current() {
                let fill_count = rects.len().min(MAX_RECTS);
                let mut fills: [Instance; MAX_RECTS] = [bytemuck::Zeroable::zeroed(); MAX_RECTS];
                for (dst, &[x, y, w, h]) in fills[..fill_count].iter_mut().zip(rects) {
                    *dst = Instance {
                        rect: [x as f32, y as f32, w as f32, h as f32],
                        radii: [0.0; 4],
                        fill: clear,
                        border: [0.0; 4],
                        params: [0.0; 4],
                        uv: [0.0; 4],
                        clip: [x as f32, y as f32, (x + w) as f32, (y + h) as f32],
                        fade: [0; 4],
                    };
                }
                let existed = self.clear_quad.get().is_some();
                let quads = self.clear_quad.get_or_init(|| {
                    rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
                        label: Some("damage clear"),
                        size: (std::mem::size_of::<Instance>() * MAX_RECTS) as u64,
                        usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }))
                });
                if !existed {
                    d.clear_quad_cache.invalidate();
                }
                // Through the renderer's staging, as a layer's quad: `Queue::write_buffer` makes a buffer each call.
                if fill_count > 0 {
                    let (device_lost, error_gen) = match &self.host_hooks {
                        Some(h) => (h.is_lost(), h.error_gen()),
                        None => (true, 0),
                    };
                    let cached_ctx = self.uploads.staging.as_ref().map(|s| {
                        crate::layers_core::descriptor::DescriptorCtx {
                            lost_gen: s.lost(),
                            error_gen,
                            device_lost,
                        }
                    });
                    if cached_ctx.is_none_or(|ctx| {
                        d.clear_quad_cache.needs_upload(&fills[..fill_count], ctx)
                    }) {
                        let staging = self.uploads.staging(device, queue);
                        let ctx = crate::layers_core::descriptor::DescriptorCtx {
                            lost_gen: staging.lost(),
                            error_gen,
                            device_lost,
                        };
                        staging.write_buffer(quads, 0, bytemuck::cast_slice(&fills[..fill_count]));
                        d.clear_quad_cache.record_upload(
                            &fills[..fill_count],
                            ctx,
                            &mut self.layers.descriptor_commit,
                        );
                    }
                }
            }
        }
        d.armed.clear();
        d.hazard_scratch.reset_armed();
        d.armed.extend(rects.iter().take(MAX_RECTS).copied());
        let old_runs = d.runs.take();
        d.scratch.stash_runs(old_runs);
        (
            d.layers_reached,
            d.loop_armed,
            d.use_copy,
            d.clear,
            d.last_restore,
            d.last_copy_plan,
        ) = (
            false,
            false,
            copy_dst,
            clear,
            Default::default(),
            Default::default(),
        );
        d.scroll_blit = None;
        d.last_scroll_blit = Default::default();
        d.drawn = Some(Err("drawn by the compositor"));
        #[cfg(not(target_arch = "wasm32"))]
        d.present_baseline.begin_frame();
        d.sync_gauge();
        drop(d);
        drop(retired);
    }

    /// Like [`Self::arm_damage`], additionally culling `instances` and isolated layers per armed
    /// rectangle (`units` + `cull_runs`) so untouched instances and offscreen layers are skipped
    /// during the partial pass. Falls back to unculled arming if layers are unbalanced.
    #[allow(clippy::too_many_arguments)]
    pub fn arm_damage_culled(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        instances: &[Instance],
        rects: &[[u32; 4]],
        clear: [f32; 4],
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
        copy_dst: bool,
    ) {
        self.arm_damage_culled_inner(device, queue, instances, rects, clear, size, format, copy_dst, ArmKind::Normal);
    }

    /// Like [`Self::arm_damage_culled`], passing explicit empty-damage `synthetic_present` provenance.
    #[allow(clippy::too_many_arguments)]
    pub fn arm_damage_culled_with_synthetic(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, instances: &[Instance],
        rects: &[[u32; 4]], clear: [f32; 4], size: (u32, u32), format: rune_gpu::TextureFormat,
        copy_dst: bool, synthetic_present: bool,
    ) {
        let kind = if synthetic_present { ArmKind::SyntheticEmpty } else { ArmKind::Normal };
        self.arm_damage_culled_inner(device, queue, instances, rects, clear, size, format, copy_dst, kind);
    }

    #[allow(clippy::too_many_arguments)]
    fn arm_damage_culled_inner(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, instances: &[Instance],
        rects: &[[u32; 4]], clear: [f32; 4], size: (u32, u32), format: rune_gpu::TextureFormat,
        copy_dst: bool, kind: ArmKind,
    ) {
        let scroll_blit = kind == ArmKind::ScrollBlit;
        let target = DamageTarget { clear, size, format, copy_dst };
        let (policy, suppressed_unfocused, has_allocated, is_current) = {
            let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
            (
                d.policy,
                d.retained.is_suppressed_unfocused(),
                d.retained.as_allocated().is_some(),
                d.retained.is_current(),
            )
        };
        let gate_cap = policy.exceeds_cap_for(size, format);
        let gate_pixels = (!scroll_blit && !gate_cap && policy.gates_small_area_for(size, format))
            .then(|| armed_rect_pixels(rects, size));
        let gate_skip = gate_cap
            || (kind == ArmKind::SyntheticEmpty && !has_allocated)
            || (!scroll_blit && suppressed_unfocused)
            || (kind != ArmKind::SyntheticEmpty
                && gate_pixels.is_some_and(|px| !RetainedSpec::is_small_area_for(size, px)));
        if !supports_clear(clear) || size.0 == 0 || size.1 == 0 || gate_skip {
            self.arm_damage_target(device, queue, rects, target, gate_pixels, kind);
            return;
        }
        let (mut draw, mut armed_count) = ([[0u32; 4]; MAX_RECTS], 0usize);
        let culled = is_current
            .then(|| {
                let rect_count = rects.len().min(MAX_RECTS);
                let mut i32_rects = [[0i32; 4]; MAX_RECTS];
                for (k, &rect) in rects.iter().take(rect_count).enumerate() {
                    let r = u32_rect_to_i32(rect);
                    (i32_rects[k], draw[k]) = (r, rect_to_u32(&r));
                }
                armed_count = rect_count;
                let mut guard = lock(&self.damage);
                let d = &mut *guard;
                d.scratch
                    .cull_instances(&mut d.runs, instances, size, &i32_rects[..rect_count])
            })
            .flatten();
        let armed_rects = if culled.is_some() {
            &draw[..armed_count]
        } else {
            rects
        };
        self.arm_damage_target(device, queue, armed_rects, target, gate_pixels, kind);
        let mut d = lock(&self.damage);
        if d.armed.is_empty() {
            if let Some((runs, _)) = culled {
                d.scratch.stash_runs(Some(runs));
                d.sync_gauge();
            }
            return;
        }
        if let Some((runs, layers)) = culled {
            (d.runs, d.layers_reached) = (Some(runs), layers);
        }
        d.record_armed_prefix(instances);
        d.sync_gauge();
    }

    /// Arms a validated GPU [`ScrollBlit`] shift paired with culled dirty strip rectangles `rects`.
    ///
    /// Lazily allocates [`ScrollBack`] (and `OffsetBlit` when `!copy_dst`) only once `Retained`
    /// is `Current`; fails closed when `!copy_dst` lacks `BASE_VERTEX`, float-sampleable
    /// `self.format`, or a packable offset, or when `blit` / compositor / size cap disallow it.
    #[allow(clippy::too_many_arguments)]
    pub fn arm_damage_scroll_culled(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        instances: &[Instance],
        blit: ScrollBlit,
        rects: &[[u32; 4]],
        clear: [f32; 4],
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
        copy_dst: bool,
    ) -> bool {
        let needs_blit = !copy_dst;
        if !supports_clear(clear)
            || size.0 == 0
            || size.1 == 0
            || !blit.is_valid_for(size)
            || RetainedSpec::logical_bytes_for(size, format) > SCROLL_BACK_MAX_BYTES
            || (needs_blit
                && (!self.supports_first_instance
                    || !crate::pass::blit::supports_render_pass_blit(self.format)
                    || blit.pack_render_pass_offset().is_none()))
            || lock(&self.damage).slots != Slots::Off
        {
            return false;
        }
        self.arm_damage_culled_inner(
            device, queue, instances, rects, clear, size, format, copy_dst, ArmKind::ScrollBlit,
        );
        let mut retired_scroll = None;
        let armed = {
            let mut d = lock(&self.damage);
            if d.armed.is_empty() || d.slots != Slots::Off {
                d.armed.clear();
                d.scroll_blit = None;
                false
            } else {
                retired_scroll = scroll_blit::ensure_scroll_back(
                    &mut d, device, size, format, self.format, needs_blit,
                );
                d.scroll_blit = Some(blit);
                true
            }
        };
        drop(retired_scroll);
        armed
    }

    fn cached_by_paint<T: Clone>(
        &self,
        key: PaintKey,
        slot: fn(&mut DamageState) -> &mut PaintCache<T>,
        build: impl FnOnce() -> T,
    ) -> T {
        if let Some((_, value)) = slot(&mut lock(&self.damage))
            .as_ref()
            .filter(|c| c.0 == key)
        {
            return value.clone();
        }
        let value = build();
        *slot(&mut lock(&self.damage)) = Some((key, value.clone()));
        value
    }

    fn arm_culled<C: std::borrow::Borrow<Cull>, R>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        target: DamageTarget,
        plan: impl FnOnce(&Self) -> Result<(C, R), &'static str>,
    ) -> Result<R, &'static str> {
        if !supports_clear(target.clear) {
            return Err("clear");
        }
        let (policy, suppressed_unfocused) = {
            let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
            (d.policy, d.retained.is_suppressed_unfocused())
        };
        let exceeded_cap = policy.exceeds_cap_for(target.size, target.format);
        if exceeded_cap || suppressed_unfocused {
            self.arm_damage_target(device, queue, &[], target, None, ArmKind::Normal);
            return Err(policy.reject_reason_for(exceeded_cap, suppressed_unfocused));
        }
        let (cull, out) = plan(self)?;
        let (draw, runs, layers) = cull.borrow();
        self.arm_damage_target(device, queue, draw, target, None, ArmKind::Normal);
        let mut d = lock(&self.damage);
        if d.armed.is_empty() {
            return Err(d
                .drawn
                .and_then(Result::err)
                .unwrap_or_else(|| d.policy.reject_reason(false)));
        }
        (d.runs, d.layers_reached, d.loop_armed) =
            (Some(std::sync::Arc::clone(runs)), *layers, true);
        Ok(out)
    }

    /// A loop-only frame (`runtime/paint/cycle.rs`): only the instances at `slots` changed since
    /// the frame the kept texture holds, and only in colour. Arms the rectangles they draw in,
    /// each with only the instances whose quads reach it (what the rest drew there stays as
    /// drawn). `Err` says why this frame draws whole.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn arm_cycle(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        paint: u64,
        instances: &[Instance],
        slots: &[u32],
        clear: [f32; 4],
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
        copy_dst: bool,
    ) -> Result<(), &'static str> {
        self.arm_culled(
            device,
            queue,
            DamageTarget {
                clear,
                size,
                format,
                copy_dst,
            },
            |this| {
                if slots.is_empty() {
                    return Err("no slots");
                }
                let compositor = this.armed_for_compositor();
                this.check_cycle_slots(compositor, slots, instances)?;
                // A patched `Kind::Layer` slot can cross the `is_plain_inline_layer` boundary
                // (e.g. `opacity 1.0 <-> 0.5`) within the same `paint`, changing unit topology
                // and `layers_reached`; invalidate `d.cycle` and recompute rather than reusing
                // a stale cached cull.
                let has_layer_slot = slots
                    .iter()
                    .any(|&s| instances.get(s as usize).is_some_and(|i| i.kind() == Some(Kind::Layer)));
                let cull = if has_layer_slot {
                    lock(&this.damage).cycle = None;
                    cycle_cull(instances, slots, size).map(std::sync::Arc::new)?
                } else {
                    this.cached_by_paint(
                        (paint, size),
                        |d| &mut d.cycle,
                        || cycle_cull(instances, slots, size).map(std::sync::Arc::new),
                    )?
                };
                this.check_u32_rects_in_place(compositor, &cull.0, size, hazards::min_slot(slots))?;
                Ok((cull, ()))
            },
        )?;
        lock(&self.damage).record_armed_prefix(instances);
        Ok(())
    }

    /// Zero-allocation variant of [`Self::arm_loop`] returning inline [`RectList`] present
    /// rectangles and reusing `DamageState::filtered_patched` across frames on native targets.
    #[allow(clippy::too_many_arguments)]
    pub fn arm_loop_inline(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        paint: u64,
        instances: &[Instance],
        patched: &[u32],
        clear: [f32; 4],
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
        copy_dst: bool,
    ) -> Result<RectList<[i32; 4]>, &'static str> {
        self.arm_loop_inline_damage(
            device, queue, paint, instances, patched, clear, size, format, copy_dst,
        )
        .map(|(rects, _)| rects)
    }

    /// Arms the loop draw and returns its present rectangles and whether the only rectangle
    /// was synthesized for an empty diff. A real one-pixel change is not synthetic.
    #[allow(clippy::too_many_arguments)]
    pub fn arm_loop_inline_damage(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        paint: u64,
        instances: &[Instance],
        patched: &[u32],
        clear: [f32; 4],
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
        copy_dst: bool,
    ) -> Result<(RectList<[i32; 4]>, bool), &'static str> {
        let target = DamageTarget {
            clear,
            size,
            format,
            copy_dst,
        };
        if !supports_clear(clear) {
            return Err("clear");
        }
        let (policy, suppressed_unfocused) = {
            let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
            (d.policy, d.retained.is_suppressed_unfocused())
        };
        let exceeded_cap = policy.exceeds_cap_for(size, format);
        if exceeded_cap || suppressed_unfocused {
            self.arm_damage_target(device, queue, &[], target, None, ArmKind::Normal);
            return Err(policy.reject_reason_for(exceeded_cap, suppressed_unfocused));
        }
        let compositor = self.armed_for_compositor();
        self.non_spatial_in_place(compositor)?;
        #[cfg(not(target_arch = "wasm32"))]
        let mut filtered = std::mem::take(&mut lock(&self.damage).filtered_patched);
        #[cfg(target_arch = "wasm32")]
        let mut filtered = Vec::with_capacity(patched.len());
        let res = self.arm_loop_inline_with(
            device,
            queue,
            paint,
            instances,
            patched,
            &mut filtered,
            target,
            compositor,
        );
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut d = lock(&self.damage);
            filtered.clear();
            d.filtered_patched = filtered;
            d.sync_gauge();
        }
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn arm_loop_inline_with(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        paint: u64,
        instances: &[Instance],
        patched: &[u32],
        filtered: &mut Vec<u32>,
        target: DamageTarget,
        compositor: bool,
    ) -> Result<(RectList<[i32; 4]>, bool), &'static str> {
        let DamageTarget { size, format, .. } = target;
        let id = (instances.as_ptr().addr(), instances.len());
        let pending_prefix = self
            .uploads
            .next_prefix
            .as_ref()
            .filter(|(_, expected)| *expected == id)
            .map(|(p, _)| p);
        if !self.uploads.patched_loop_stream_matches(pending_prefix) {
            return Err("stream");
        }
        let held = self
            .held_instances(paint, instances.len())
            .ok_or("buffer")?;
        // Only what differs from what the buffer holds, which is what the last frame drew (a
        // frame that missed its drawable uploaded nothing): a stepped spinner's dots between their
        // steps, while the shine drives frames, aren't redrawn; a dot a missed frame stepped is.
        filtered.clear();
        filtered.extend(patched.iter().copied().filter(|&i| {
            bytemuck::bytes_of(&held[i as usize]) != bytemuck::bytes_of(&instances[i as usize])
        }));
        #[cfg(not(target_arch = "wasm32"))]
        let geom_changed = filtered
            .iter()
            .any(|&i| loop_instance_geom_changed(&held[i as usize], &instances[i as usize]));
        // Also catch a `Kind::Layer` / `Kind::LayerEnd` marker replaced by a non-marker.
        #[cfg(not(target_arch = "wasm32"))]
        let held_has_layer = geom_changed
            && filtered
                .iter()
                .any(|&i| cull::is_layer_marker(&held[i as usize]));
        if let Err(e) =
            hazards::check_patched_slots(filtered, instances, Some(held), &self.layers.hazards)
        {
            #[cfg(not(target_arch = "wasm32"))]
            if geom_changed {
                lock(&self.damage).loop_units.recycle();
            }
            return Err(e);
        }
        let (w, h) = (size.0 as i32, size.1 as i32);
        let Some(mut rects) = gather_bounds_inline(
            || {
                filtered.iter().flat_map(|&i| {
                    [
                        patched_bounds(held, i as usize, w, h),
                        patched_bounds(instances, i as usize, w, h),
                    ]
                })
            },
            size,
        ) else {
            #[cfg(not(target_arch = "wasm32"))]
            if geom_changed {
                lock(&self.damage).loop_units.recycle();
            }
            return Err("rects");
        };
        // Nothing on screen changed: one pixel keeps the present, which DWM composes again as is.
        let synthetic_present = rects.is_empty();
        if synthetic_present && !rects.try_push([0, 0, 1, 1]) {
            #[cfg(not(target_arch = "wasm32"))]
            if geom_changed {
                lock(&self.damage).loop_units.recycle();
            }
            return Err("rects");
        }
        let rect_count = rects.len();
        let mut draw = [[0u32; 4]; MAX_RECTS];
        for (dst, r) in draw[..rect_count].iter_mut().zip(rects.as_slice()) {
            *dst = rect_to_u32(r);
        }
        let policy = self
            .damage
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .policy;
        let arm_kind = if synthetic_present { ArmKind::SyntheticEmpty } else { ArmKind::Normal };
        let gate_pixels = policy
            .gates_small_area_for(size, format)
            .then(|| armed_rect_pixels(&draw[..rect_count], size));
        if !synthetic_present
            && gate_pixels.is_some_and(|px| !RetainedSpec::is_small_area_for(size, px))
        {
            #[cfg(not(target_arch = "wasm32"))]
            if geom_changed {
                lock(&self.damage).loop_units.recycle();
            }
            self.arm_damage_target(device, queue, &draw[..rect_count], target, gate_pixels, arm_kind);
            return Err(policy.reject_reason(false));
        }
        if let Err(e) = self.check_i32_rects_in_place(
            compositor,
            rects.as_slice(),
            size,
            Some(hazards::min_slot(filtered).unwrap_or(usize::MAX)),
        ) {
            #[cfg(not(target_arch = "wasm32"))]
            if geom_changed {
                lock(&self.damage).loop_units.recycle();
            }
            return Err(e);
        }
        let (runs, layers) = {
            let mut guard = lock(&self.damage);
            let d = &mut *guard;
            #[cfg(not(target_arch = "wasm32"))]
            {
                let units_ref = d.loop_units.sync_for_loop(
                    (paint, size),
                    instances,
                    filtered,
                    geom_changed,
                    held_has_layer,
                )?;
                d.scratch.cull_into(
                    &mut d.runs,
                    instances,
                    units_ref,
                    rects.as_slice(),
                    filtered,
                )
            }
            #[cfg(target_arch = "wasm32")]
            {
                d.scratch.cull_instances_always(
                    &mut d.runs,
                    instances,
                    size,
                    rects.as_slice(),
                    filtered,
                )?
            }
        };
        self.arm_damage_target(device, queue, &draw[..rect_count], target, gate_pixels, arm_kind);
        {
            let mut d = lock(&self.damage);
            if d.armed.is_empty() {
                #[cfg(not(target_arch = "wasm32"))]
                d.loop_units.recycle();
                d.scratch.stash_runs(Some(runs));
                d.sync_gauge();
                return Err(d
                    .drawn
                    .and_then(Result::err)
                    .unwrap_or_else(|| d.policy.reject_reason(false)));
            }
            (d.runs, d.layers_reached, d.loop_armed) = (Some(runs), layers, true);
            d.record_armed_prefix(instances);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if crate::pixel_check::on() {
            self.pixel_check_arm(device, size, format);
        }
        Ok((rects, synthetic_present))
    }

    /// A window's loop-only frame (`Runtime::loop_step`): only the instances at `patched`
    /// (ascending) changed since the frame the kept texture and the instance buffer hold, both
    /// paint `paint`'s. Arms the pixels they drew on and draw on now, each with only the instances
    /// that reach it (what the rest drew there stays as drawn). Returns those rectangles (x0, y0,
    /// x1, y1) to present, or why this frame draws whole.
    #[allow(clippy::too_many_arguments)]
    pub fn arm_loop(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        paint: u64,
        instances: &[Instance],
        patched: &[u32],
        clear: [f32; 4],
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
        copy_dst: bool,
    ) -> Result<Vec<[i32; 4]>, &'static str> {
        self.arm_loop_inline(
            device, queue, paint, instances, patched, clear, size, format, copy_dst,
        )
        .map(|r| r.to_vec())
    }
}

mod bounds;
pub use bounds::gather_bounds_inline;
