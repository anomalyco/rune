use super::*;
use super::prefix::BackdropBlurPrefixFxExt as _;
#[cfg(not(target_arch = "wasm32"))]
use crate::effect_warm::hooks::EffectWarmHooks2FxExt as _;
#[cfg(target_arch = "wasm32")]
use crate::effect_warm::worker::EffectWarmWorkerFxExt as _;
use crate::layers::LayersFxSlotExt as _;

impl BackdropBlurDrawFxExt for crate::Renderer {
    fn set_backdrop_filters(&mut self, filters: &[BackdropFilterDraw]) {
        self.layers.pending_backdrop_filters.clear();
        self.layers.pending_backdrop_filters.extend_from_slice(filters);
        if !self.layers.pending_backdrop_filters.is_sorted_by_key(|f| f.instance) {
            rune_core::sort::small_sort_unstable_by(
                &mut self.layers.pending_backdrop_filters,
                |a, b| a.instance < b.instance,
            );
        }
    }

    /// Whether root-pass occlusion culling may skip a `Kind::BackdropBlur` at `at`.
    #[inline]
    fn root_blur_occluded(&self, at: u32, cull_root_blurs: bool) -> bool {
        cull_root_blurs
            && !self.layer_has_shader(None)
            && self.layer_blend(None) != Blend::PlusLighter
            && self.uploads.occlusion.is_occluded_within(at, self.count)
    }

    fn has_backdrop_blur(&self) -> bool {
        self.backdrop_blur.blur_ref().is_some_and(|b| !b.records.is_empty())
    }

    fn has_backdrop_blur_at(&self, at: u32) -> bool {
        self.backdrop_blur.blur_ref().is_some_and(|b| b.records.binary_search_by_key(&at, |r| r.at).is_ok())
    }

    fn is_backdrop_blur_single_batch(&self) -> bool {
        self.backdrop_blur.blur_ref().is_some_and(|b| b.batches.len() == 1)
    }

    fn backdrop_blur_pyramid_epoch(&self) -> Option<u64> {
        let pyr = self.backdrop_blur.blur_ref()?.pyramid.as_ref()?;
        pyr.encoded.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|e| e.epoch)
    }

    fn has_cached_backdrop_blur(&self, at: u32, format: rune_gpu::TextureFormat, expected_epoch: u64) -> bool {
        let Some(blur) = self.backdrop_blur.blur_ref() else { return false };
        let Ok(k) = blur.records.binary_search_by_key(&at, |r| r.at) else { return false };
        blur.record_matches_pyramid(&blur.records[k], format, expected_epoch, self.partial_blur_residency_ctx())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn backdrop_blur_encoded_passes(&self) -> u64 {
        self.backdrop_blur.blur_ref().map_or(0, |b| b.encoded_passes.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Builds what this frame's backdrop blur records need, batches independent sibling blurs
    /// within each pass, packs their pyramid tiles, and writes their dynamic uniforms.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn prepare_backdrop_blur(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        instances: &[Instance],
        viewport: (u32, u32),
        byte_source: bool,
        unsubmitted_flush: bool,
        cull_root_blurs: bool,
    ) {
        if let Some(h) = super::hooks::get() {
            (h.prepare_backdrop_blur)(
                self,
                device,
                queue,
                instances,
                viewport,
                byte_source,
                unsubmitted_flush,
                cull_root_blurs,
            );
        } else {
            debug_assert!(
                !self.effects.iter().any(|(_, i)| i.kind() == Some(Kind::BackdropBlur)),
                "Kind::BackdropBlur prepared without BACKDROP_BLUR_HOOK registered"
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_backdrop_blur_impl(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        instances: &[Instance],
        (vw, vh): (u32, u32),
        byte_source: bool,
        unsubmitted_flush: bool,
        cull_root_blurs: bool,
    ) {
        self.layers.encode_tracker.prune_finished();
        let cur_prepare_seq = self.uploads.prepare_seq;
        let mut inputs = if let Some(b) = self.backdrop_blur.blur_mut() {
            b.records.clear(); b.batches.clear(); b.batch_members.clear(); b.batch_regions.clear();
            b.prepared_prefix_sig = None; b.prev_unsubmitted_flush = unsubmitted_flush;
            std::mem::take(&mut b.inputs)
        } else {
            Vec::new()
        };
        inputs.clear();
        if vw > 0 && vh > 0 {
            for (at, i) in &self.effects {
                if i.kind() != Some(Kind::BackdropBlur) { continue; }
                let Some((target, _)) = self.effect_target(*at) else { continue };
                if target.is_none() && self.root_blur_occluded(*at, cull_root_blurs) { continue; }
                let Some(plan) = plan_region(i, (vw, vh)) else { continue };
                let batchable = target.is_none() || {
                    let (origin, size) = self.target_frame(target);
                    plan::composite_within_viewport(i, origin, size, (vw, vh))
                };
                inputs.push(plan::PreparedInput { at: *at, target, batchable, plan });
            }
        }
        if inputs.is_empty() {
            if let Some(blur) = self.backdrop_blur.blur_mut() {
                blur.inputs = inputs;
                blur.prefix_sig_cache = None; blur.prefix_sig_prepare_seq = cur_prepare_seq;
                if unsubmitted_flush || blur_pyramid_in_flight(blur) {
                    blur.white_uploaded = false;
                }
                if blur.pyramid.is_some()
                    && blur.pyramid_retention.step(pass::BackdropRetentionEvent::Unused)
                        == pass::BackdropRetentionEffect::Release
                {
                    blur.drop_pyramid();
                } else {
                    blur.sync_cpu_gauge();
                }
            }
            return;
        }
        let mut surface_positions = self
            .backdrop_blur
            .blur_mut()
            .map_or_else(Vec::new, |b| std::mem::take(&mut b.surface_positions));
        surface_positions.clear();
        #[cfg(feature = "media")]
        if let Some(s) = &self.surfaces {
            surface_positions.extend((0..s.len()).map(|i| s.before_instance(i)));
        }
        let staging = self.uploads.staging(device, queue);
        let layer_fmt = self.layer_format();
        let created_blur = self.backdrop_blur.is_none();
        if created_blur {
            let mut blur = match self.harvest_warmed_backdrop_blur() {
                Some(warmed) if warmed.format == layer_fmt => BackdropBlur::from_warmed(device, warmed),
                _ => BackdropBlur::new(device, &self.bind_layout, self.uber_key, layer_fmt),
            };
            for bd in &self.backdrops { blur.bind_backdrop(device, bd.format, &bd.view); }
            self.backdrop_blur = Some(Box::new(blur));
        } else if let Some(blur) = self.backdrop_blur.blur_mut() {
            for bd in &self.backdrops {
                if !blur.first.iter().any(|(f, _)| *f == bd.format) {
                    blur.bind_backdrop(device, bd.format, &bd.view);
                }
            }
        }
        let allow_batching = true;
        let max_tex_dim = device.limits().max_texture_dimension_2d;
        let (max_dim, max_area) = plan::pack_area_limit(vw, vh, max_tex_dim);
        let layers = &self.layers;
        let bind_layout = &self.bind_layout;
        let extra = &self.extra;
        let main_format = self.format;
        let (corner, held) = self
            .backdrops
            .iter()
            .find(|b| b.format == main_format && b.retention == pass::BackdropRetention::Active)
            .or_else(|| self.backdrops.iter().find(|b| b.retention == pass::BackdropRetention::Active))
            .or_else(|| self.backdrops.first())
            .map_or(([0.0; 2], [vw as f32, vh as f32]), |b| {
                ([b.origin[0] as f32, b.origin[1] as f32], [b.texture.width() as f32, b.texture.height() as f32])
            });
        let Some(blur) = self.backdrop_blur.blur_mut() else { return };
        blur.prev_unsubmitted_flush = unsubmitted_flush;
        blur.prepared_prefix_sig = None;
        let prev_pyramid_size = blur.pyramid.as_ref().map(|p| p.size);
        let rotate_in_flight = !created_blur && (unsubmitted_flush || blur_pyramid_in_flight(blur));
        if !blur.white_uploaded || rotate_in_flight {
            staging.write_texture_rect(&blur.white, 0, 0, 1, 1, &[255, 255, 255, 255]);
            blur.white_uploaded = true;
        }
        blur.ensure_composite(device, main_format);
        for (format, _) in extra { blur.ensure_composite(device, *format); }
        // `layers` is a shared borrow for the whole pass, so one scan serves both composite sets.
        let any_layer_target = layers.fx.layers_ref().is_some_and(|fx| fx.targets.iter().any(Option::is_some));
        if any_layer_target { blur.ensure_composite(device, layer_fmt); }
        let slots = if rotate_in_flight {
            recreate_uniforms_cold(blur, device, inputs.len(), &self.backdrops)
        } else {
            blur.ensure_capacity(device, inputs.len(), &self.backdrops)
        };
        inputs.truncate(slots);
        if inputs.is_empty() {
            blur.inputs = inputs; blur.surface_positions = surface_positions;
            blur.prefix_sig_cache = None; blur.prefix_sig_prepare_seq = cur_prepare_seq;
            blur.sync_cpu_gauge(); return;
        }
        let element_bounds_only = layers.backdrop_blur_batching.uses_element_bounds(layers.mobile_tbdr);
        let groups = plan::plan_batches_with_bounds(
            &inputs,
            instances,
            &surface_positions,
            allow_batching,
            max_dim,
            max_area,
            element_bounds_only,
            |begin| layers.layer_step_at(begin),
        );
        let mut need = [STEP; 2];
        for g in &groups {
            need[0] = need[0].max(g.total_size[0]);
            need[1] = need[1].max(g.total_size[1]);
        }
        let cap = plan::pyramid_cap(need, max_dim);
        let _retention = blur.pyramid_retention.step(pass::BackdropRetentionEvent::Used);
        if rotate_in_flight {
            let size = plan::pyramid_target_size(prev_pyramid_size, need, cap);
            blur.rebuild_pyramid_cold(device, size);
        } else {
            blur.ensure_pyramid(device, need, cap);
        }
        let Some(pyramid_size) = blur.pyramid.as_ref().map(|p| p.size) else {
            blur.inputs = inputs; blur.surface_positions = surface_positions;
            blur.prefix_sig_cache = None; blur.prefix_sig_prepare_seq = cur_prepare_seq;
            blur.sync_cpu_gauge(); return;
        };
        blur.records.resize(
            inputs.len(),
            Record {
                at: 0,
                slot: 0,
                batch: 0,
                batch_pos: 0,
                levels: 1,
                share: 0.0,
                region: [0.0; 4],
                origin: [0.0; 2],
                tile_origin: [0; 2],
                tile_size: [STEP; 2],
                batched: false,
                filter_slot: None,
                filter_preserves_alpha: true,
            },
        );
        blur.levels.clear();
        blur.levels.resize(inputs.len() * SLOTS * SLOT as usize, 0);
        let pending_filters = &layers.pending_backdrop_filters;
        let mut filtered = blur
            .filter
            .as_mut()
            .map_or_else(Vec::new, |f| std::mem::take(&mut f.pending_records));
        filtered.clear();
        for (batch_idx, group) in groups.iter().enumerate() {
            let batched = group.members.len() > 1;
            for (&input_idx, &tile) in group.members.iter().zip(&group.tiles) {
                let inp = inputs[input_idx];
                let batch_pos = blur.batch_members.len() as u32;
                blur.batch_members.push(input_idx as u32);
                blur.batch_regions.push(inp.plan.region);
                let rec = Record {
                    at: inp.at,
                    slot: input_idx,
                    batch: batch_idx as u32,
                    batch_pos,
                    levels: inp.plan.levels,
                    share: inp.plan.share,
                    region: inp.plan.region,
                    origin: tile.origin,
                    tile_origin: tile.tile_origin,
                    tile_size: tile.tile_size,
                    batched,
                    filter_slot: None,
                    filter_preserves_alpha: true,
                };
                blur.records[input_idx] = rec;
                let place = write_record_uniforms(&mut blur.levels, &rec, inp.plan.share, pyramid_size, corner, held);
                if !pending_filters.is_empty()
                    && instances.get(inp.at as usize).is_some_and(|inst| inst.params[2] == BACKDROP_FILTER_PARAM)
                    && let Ok(fi) = pending_filters.binary_search_by_key(&inp.at, |f| f.instance)
                {
                    let draw = pending_filters[fi];
                    if draw.matrix.is_finite() && !draw.matrix.is_identity() {
                        filtered.push((input_idx, BackdropCompositeUniform::from_matrix(place, draw.matrix)));
                    }
                }
            }
            blur.batches.push(Batch { end: blur.batch_members.len() as u32 });
        }
        let filter_existed = blur.filter.is_some();
        if !filtered.is_empty() {
            let filter_gpu = blur.filter.get_or_insert_with(|| {
                filter::BackdropFilterGpu::new(device, bind_layout, blur.warmed.uber_key)
            });
            let force_recreate = (rotate_in_flight && filter_existed) || filter_gpu.rotate_pending;
            let cap = filter_gpu.ensure_capacity_or_recreate(device, filtered.len(), force_recreate);
            filtered.truncate(cap);
            filter_gpu.ensure_composite(device, main_format);
            for (format, _) in extra { filter_gpu.ensure_composite(device, *format); }
            if any_layer_target { filter_gpu.ensure_composite(device, layer_fmt); }
            if let Some(pyr) = &blur.pyramid {
                filter_gpu.ensure_result(device, pyr.generation, &pyr.up[0], &blur.warmed.sampler);
            }
            filter_gpu.scratch.clear();
            filter_gpu.scratch.resize(filtered.len() * SLOT as usize, 0);
            for (slot_idx, (rec_idx, uniform)) in filtered.drain(..).enumerate() {
                let rec = &mut blur.records[rec_idx];
                rec.filter_slot = Some(slot_idx);
                rec.filter_preserves_alpha = uniform.preserves_alpha();
                let at = slot_idx * SLOT as usize;
                filter_gpu.scratch[at..at + std::mem::size_of::<BackdropCompositeUniform>()]
                    .copy_from_slice(bytemuck::bytes_of(&uniform));
            }
            staging.write_buffer(&filter_gpu.uniforms, 0, &filter_gpu.scratch);
        } else if rotate_in_flight
            && let Some(filter_gpu) = &mut blur.filter
        {
            filter_gpu.rotate_pending = true;
        }
        if let Some(filter_gpu) = &mut blur.filter {
            filter_gpu.pending_records = filtered;
        }
        blur.inputs = inputs;
        blur.surface_positions = surface_positions;
        staging.write_buffer(&blur.uniforms, 0, &blur.levels);
        #[cfg(any(test, feature = "test-hooks"))]
        let (prefix_sig, prefix_sig_cache, prefix_sig_hit) = self.resolve_backdrop_prefix_sig_inner(instances, (vw, vh), byte_source, true);
        #[cfg(not(any(test, feature = "test-hooks")))]
        let (prefix_sig, prefix_sig_cache) = self.resolve_backdrop_prefix_sig(instances, (vw, vh), byte_source);
        let image_gen = self.layers.page_bindings.image_mutation_gen();
        if let Some(blur) = self.backdrop_blur.blur_mut() {
            blur.prepared_prefix_sig = prefix_sig; blur.prepared_image_gen = image_gen;
            blur.prefix_sig_cache = prefix_sig_cache; blur.prefix_sig_prepare_seq = cur_prepare_seq;
            #[cfg(any(test, feature = "test-hooks"))]
            match prefix_sig_hit {
                prefix::PrefixSigHit::Full => blur.prefix_sig_hits.0 += 1,
                prefix::PrefixSigHit::InstancePrefix => blur.prefix_sig_hits.1 += 1,
                prefix::PrefixSigHit::Miss => {}
            }
            blur.sync_cpu_gauge();
        }
    }

    /// Draws the backdrop blur record at `at`: if its batch has not been encoded in this pass yet,
    /// splits the pass once to copy and blur the remaining members of its batch, then composites
    /// this record inside its rounded rect and clip. Draws nothing (the element shows only its
    /// fill) when the pass can't be split, the record is fully occluded in this pass, or the record
    /// wasn't prepared.
    #[inline]
    fn draw_backdrop_blur(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        at: u32,
        instance: &Instance,
        target: Option<usize>,
        cull_end: u32,
    ) {
        if let Some(h) = super::hooks::get() {
            (h.draw_backdrop_blur)(self, pass, format, at, instance, target, cull_end);
        } else {
            debug_assert!(
                false,
                "Kind::BackdropBlur drawn without BACKDROP_BLUR_HOOK registered"
            );
        }
    }

    fn draw_backdrop_blur_impl(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        at: u32,
        instance: &Instance,
        target: Option<usize>,
        cull_end: u32,
    ) {
        if target.is_none()
            && !self.layer_has_shader(None)
            && self.layer_blend(None) != Blend::PlusLighter
            && self.uploads.occlusion.is_occluded_within(at, cull_end)
        {
            return;
        }
        let Some(blur) = self.backdrop_blur.blur_ref() else {
            if crate::gpu_log_enabled()
                && self.effect_target(at).is_some()
                && plan_region(instance, self.layers.viewport).is_some()
            {
                log_draw_fallback("backdrop_blur state missing", at, format, target.is_some());
            }
            return;
        };
        let Ok(k) = blur.records.binary_search_by_key(&at, |r| r.at) else {
            if crate::gpu_log_enabled()
                && self.effect_target(at).is_some()
                && plan_region(instance, self.layers.viewport).is_some()
            {
                log_draw_record_missing(at, format, target.is_some(), blur.records.len());
            }
            return;
        };
        let record = &blur.records[k];
        let Some((_, composite)) = blur.warmed.composites.iter().find(|(f, _)| *f == format) else {
            if crate::gpu_log_enabled() {
                log_draw_missing_composite(at, format, target.is_some(), &blur.warmed.composites);
            }
            return;
        };
        let Some(pyramid) = &blur.pyramid else {
            if crate::gpu_log_enabled() {
                log_draw_fallback("missing blur pyramid", at, format, target.is_some());
            }
            return;
        };
        let (origin, size) = self.target_frame(target);
        let pass_size = active_pass_size(pass, size);
        if pass_size[0] == 0 || pass_size[1] == 0 {
            return;
        }
        let Some(([sx, sy, sw, sh], restore_scope)) = clamp_blur_scissor(
            instance.rect,
            instance.clip,
            origin,
            pass_size,
            pass.scissor(),
            pass.bound(),
        ) else {
            return;
        };
        let mut reuse_cached = false;
        if let Some(epoch) = pass.cached_blur_epoch() {
            let residency = if pass.is_owned() {
                let c = self.live_descriptor_ctx();
                (c.lost_gen, c.error_gen, c.device_lost)
            } else {
                self.partial_blur_residency_ctx()
            };
            if target.is_none() && blur.record_matches_pyramid(record, format, epoch, residency) {
                reuse_cached = true;
                pass.mark_reused_blur();
            } else if !pass.is_owned() {
                if crate::gpu_log_enabled() {
                    log_draw_epoch_mismatch(at, format, target.is_some(), epoch, blur);
                }
                return;
            }
        }
        if !reuse_cached && pass.blur_batch() != Some(record.batch) {
            let batch_end = blur.batches[record.batch as usize].end as usize;
            let start = record.batch_pos as usize;
            let members = &blur.batch_members[start..batch_end];
            let regions = &blur.batch_regions[start..batch_end];
            let clear_bits = if target.is_none() { pass.root_clear_bits() } else { None };
            let prefix_sig = if target.is_none() && clear_bits.is_some() {
                blur.prepared_prefix_sig
            } else {
                None
            };
            let ctx = self.live_descriptor_ctx();
            // `split_raw` re-opens with `owned.scissor` before our clamped restore runs;
            // clamp the stored scope first so the re-opened pass stays inside `pass_size`.
            if let ActivePass::Owned(owned) = &mut *pass {
                owned.scissor = restore_scope;
            }
            let mut encoded = false;
            if pass
                .split_raw(
                    self,
                    format,
                    origin,
                    size,
                    target.is_some(),
                    Some(regions),
                    |encoder, backdrop| {
                        encoded = blur.encode_batch(
                            encoder,
                            &self.layers.encode_tracker,
                            backdrop.format,
                            target.is_some(),
                            members,
                            clear_bits,
                            prefix_sig,
                            ctx,
                        );
                    },
                )
                .is_none()
            {
                let err = pass.diagnose_split_failure(
                    self,
                    format,
                    origin,
                    size,
                    Some(regions),
                );
                if err.is_missing_target_copy_usage() {
                    pass::report_missing_backdrop_copy_usage(
                        "backdrop_blur",
                        err,
                        format,
                        target.is_some(),
                        &self.backdrops,
                    );
                } else if crate::gpu_log_enabled() {
                    log_draw_split_fallback(
                        err,
                        at,
                        format,
                        target.is_some(),
                        pass.is_opaque(),
                        record.batch,
                        record.filter_slot,
                        &self.backdrops,
                    );
                }
                return;
            }
            if !encoded {
                return;
            }
            pass.set_blur_batch(Some(record.batch));
        }
        let bind = match target {
            Some(index) => &self.layers.fx.layers_ref().unwrap().targets[index].as_ref().unwrap().base,
            None => &self.bind_group,
        };
        let offset = [((record.slot * SLOTS) as u64 * SLOT) as u32];
        pass.set_scissor_rect(sx, sy, sw, sh);
        pass.set_bind_group(0, bind, &[]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        if let Some(fslot) = record.filter_slot {
            let Some(filter_gpu) = &blur.filter else {
                if crate::gpu_log_enabled() {
                    log_draw_filter_fallback("missing filter gpu state", at, format, target.is_some(), fslot);
                }
                pass.set_scissor(restore_scope, pass_size);
                return;
            };
            let Some((_, fcomp)) = filter_gpu.composites.iter().find(|(f, _)| *f == format) else {
                if crate::gpu_log_enabled() {
                    log_draw_filter_fallback("missing filter composite pipeline", at, format, target.is_some(), fslot);
                }
                pass.set_scissor(restore_scope, pass_size);
                return;
            };
            let Some(fresult) = &filter_gpu.result else {
                if crate::gpu_log_enabled() {
                    log_draw_filter_fallback("missing filter result bind", at, format, target.is_some(), fslot);
                }
                pass.set_scissor(restore_scope, pass_size);
                return;
            };
            let foffset = [(fslot as u64 * SLOT) as u32];
            if target.is_none() && pass.is_opaque() && record.filter_preserves_alpha {
                pass.set_pipeline(&fcomp.source_over);
                pass.set_bind_group(1, fresult, &foffset);
                pass.draw(0..4, at..at + 1);
            } else {
                pass.set_pipeline(&composite.erase);
                pass.set_bind_group(1, &pyramid.mask, &offset);
                pass.draw(0..4, at..at + 1);
                pass.set_pipeline(&fcomp.add);
                pass.set_bind_group(1, fresult, &foffset);
                pass.draw(0..4, at..at + 1);
            }
        } else if target.is_none() && pass.is_opaque() {
            pass.set_pipeline(&composite.source_over);
            pass.set_bind_group(1, &pyramid.result, &offset);
            pass.draw(0..4, at..at + 1);
        } else {
            // Translucent targets (transparent windows, isolated layers, loaded surfaces):
            // SourceOver leaves `(1 - col.a * cov) * dst`, leaking sharp underlying pixels
            // and inflating alpha when `dst.a < 1`. Attenuate destination RGBA by `1 - cov`
            // first, then add premultiplied `col * cov` for exact `mix(dst, col, cov)`.
            pass.set_pipeline(&composite.erase);
            pass.set_bind_group(1, &pyramid.mask, &offset);
            pass.draw(0..4, at..at + 1);
            pass.set_pipeline(&composite.add);
            pass.set_bind_group(1, &pyramid.result, &offset);
            pass.draw(0..4, at..at + 1);
        }
        pass.set_scissor(restore_scope, pass_size);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait BackdropBlurDrawFxExt {
    fn set_backdrop_filters(&mut self, p0: &[BackdropFilterDraw]);
    fn root_blur_occluded(&self, p0: u32, p1: bool) -> bool;
    fn has_backdrop_blur(&self) -> bool;
    fn has_backdrop_blur_at(&self, p0: u32) -> bool;
    fn is_backdrop_blur_single_batch(&self) -> bool;
    fn backdrop_blur_pyramid_epoch(&self) -> Option<u64>;
    fn has_cached_backdrop_blur(&self, p0: u32, p1: rune_gpu::TextureFormat, p2: u64) -> bool;
    #[cfg(any(test, feature = "test-hooks"))]
    fn backdrop_blur_encoded_passes(&self) -> u64;
    fn prepare_backdrop_blur(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: bool, p5: bool, p6: bool);
    fn prepare_backdrop_blur_impl(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: bool, p5: bool, p6: bool);
    fn draw_backdrop_blur(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: u32, p3: &Instance, p4: Option<usize>, p5: u32);
    fn draw_backdrop_blur_impl(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: u32, p3: &Instance, p4: Option<usize>, p5: u32);
}

#[inline]
fn blur_pyramid_in_flight(blur: &BackdropBlur) -> bool {
    blur.pyramid.as_ref().is_some_and(|p| {
        p.encode_sync.has_unsubmitted() || p.encode_sync.has_unsubmitted_readers()
    })
}

#[cold]
#[inline(never)]
pub(super) fn recreate_uniforms_cold(
    blur: &mut BackdropBlur,
    device: &rune_gpu::Device,
    count: usize,
    backdrops: &[pass::Backdrop],
) -> usize {
    let target = blur.resolve_target_capacity(device, count);
    if target == 0 {
        blur.pyramid = None;
        return 0;
    }
    blur.replace_uniforms(device, target);
    for bd in backdrops { blur.bind_backdrop(device, bd.format, &bd.view); }
    blur.capacity
}

#[inline]
pub(super) fn active_pass_size(pass: &ActivePass<'_, '_>, size: [u32; 2]) -> [u32; 2] {
    match pass {
        ActivePass::Owned(owned) => {
            let t = owned.view.texture();
            [size[0].min(t.width()), size[1].min(t.height())]
        }
        ActivePass::Borrowed { .. } | ActivePass::Parked => size,
    }
}

#[inline]
pub(super) fn clamp_blur_scissor(
    rect: [f32; 4],
    clip: [f32; 4],
    origin: [f32; 2],
    pass_size: [u32; 2],
    scope: Option<[u32; 4]>,
    bound: Option<[u32; 4]>,
) -> Option<([u32; 4], Option<[u32; 4]>)> {
    if pass_size[0] == 0 || pass_size[1] == 0 {
        return None;
    }
    let (rx0, ry0) = (rect[0].max(clip[0]), rect[1].max(clip[1]));
    let (rx1, ry1) = ((rect[0] + rect[2]).min(clip[2]), (rect[1] + rect[3]).min(clip[3]));
    if !(rx1 > rx0 && ry1 > ry0) {
        return None;
    }
    let edge = |v: f32, o: f32, max: u32| ((v - o).clamp(0.0, max as f32) as u32).min(max);
    let (mut x0, mut y0) = (edge(rx0.floor(), origin[0], pass_size[0]), edge(ry0.floor(), origin[1], pass_size[1]));
    let (mut x1, mut y1) = (edge(rx1.ceil(), origin[0], pass_size[0]), edge(ry1.ceil(), origin[1], pass_size[1]));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    for [sx, sy, sw, sh] in [scope, bound].into_iter().flatten() {
        (x0, y0, x1, y1) = (
            x0.max(sx),
            y0.max(sy),
            x1.min(sx.saturating_add(sw)),
            y1.min(sy.saturating_add(sh)),
        );
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let restore_scope = scope.map(|s| pass::clamp_scissor(s, Some([0, 0, pass_size[0], pass_size[1]])));
    Some(([x0, y0, x1 - x0, y1 - y0], restore_scope))
}

#[cold]
#[inline(never)]
fn log_draw_fallback(reason: &'static str, at: u32, format: rune_gpu::TextureFormat, in_layer: bool) {
    crate::gpu_log_fallback_once(("backdrop_blur::draw", reason, format, in_layer), || {
        format!(
            "rune: backdrop_blur degraded to fill-only ({reason}: at={at}, format={format:?}, in_layer={in_layer})"
        )
    });
}

#[cold]
#[inline(never)]
fn log_draw_record_missing(at: u32, format: rune_gpu::TextureFormat, in_layer: bool, prepared: usize) {
    crate::gpu_log_fallback_once(("backdrop_blur::draw::record_missing", format, in_layer), || {
        format!(
            "rune: backdrop_blur degraded to fill-only (record not prepared: at={at}, format={format:?}, in_layer={in_layer}, prepared_records={prepared})"
        )
    });
}

#[cold]
#[inline(never)]
fn log_draw_missing_composite(
    at: u32,
    format: rune_gpu::TextureFormat,
    in_layer: bool,
    composites: &[(rune_gpu::TextureFormat, crate::pipelines::cache::BackdropCompositePipelines)],
) {
    crate::gpu_log_fallback_once(("backdrop_blur::draw::missing_composite", format, in_layer), || {
        let available: Vec<rune_gpu::TextureFormat> = composites.iter().map(|(f, _)| *f).collect();
        format!(
            "rune: backdrop_blur degraded to fill-only (missing composite pipeline: at={at}, format={format:?}, in_layer={in_layer}, composites={available:?})"
        )
    });
}

#[cold]
#[inline(never)]
fn log_draw_epoch_mismatch(
    at: u32,
    format: rune_gpu::TextureFormat,
    in_layer: bool,
    expected_epoch: u64,
    blur: &BackdropBlur,
) {
    crate::gpu_log_fallback_once(("backdrop_blur::draw::epoch_mismatch", format, in_layer), || {
        let encoded = blur.pyramid.as_ref().and_then(|p| {
            let g = p.encoded.lock().unwrap_or_else(|e| e.into_inner());
            g.as_ref().map(|e| (e.epoch, e.format, e.in_layer, e.records.len()))
        });
        format!(
            "rune: backdrop_blur degraded to fill-only (cached pyramid epoch mismatch: at={at}, format={format:?}, in_layer={in_layer}, expected_epoch={expected_epoch}, batches={}, encoded={encoded:?})",
            blur.batches.len(),
        )
    });
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn log_draw_split_fallback(
    err: pass::SplitFailure,
    at: u32,
    format: rune_gpu::TextureFormat,
    in_layer: bool,
    opaque: bool,
    batch: u32,
    filter_slot: Option<usize>,
    backdrops: &[pass::Backdrop],
) {
    crate::gpu_log_fallback_once(("backdrop_blur::draw::split", err, format, in_layer, opaque), || {
        let pool: Vec<rune_gpu::TextureFormat> = backdrops.iter().map(|b| b.format).collect();
        format!(
            "rune: backdrop_blur degraded to fill-only (split failed: {}; at={at}, opaque={opaque}, batch={batch}, filter_slot={filter_slot:?})",
            err.describe(format, in_layer, &pool),
        )
    });
}

#[cold]
#[inline(never)]
fn log_draw_filter_fallback(
    reason: &'static str,
    at: u32,
    format: rune_gpu::TextureFormat,
    in_layer: bool,
    filter_slot: usize,
) {
    crate::gpu_log_fallback_once(("backdrop_blur::draw::filter", reason, format, in_layer), || {
        format!(
            "rune: backdrop_blur degraded to fill-only ({reason}: at={at}, format={format:?}, in_layer={in_layer}, filter_slot={filter_slot})"
        )
    });
}
