use std::sync::atomic::Ordering;

use crate::{ATLAS_SIZE, ATLAS_START_ROWS, Atlas, Globals, Instance, Renderer, draw};

fn pack((w, h): (u32, u32)) -> u64 {
    u64::from(w) << 32 | u64::from(h)
}

impl Renderer {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_inner_impl(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        instances: &[Instance],
        viewport: (u32, u32),
        byte_source: bool,
        is_ui: bool,
        retain_cpu: bool,
        arming_pose: bool,
    ) -> bool {
        if !arming_pose {
            self.disarm_pose();
        }
        // The pinned pipelines (`variant::start_pinned`): asked for at the first prepare, taken once their thread has them.
        if self.pinned.is_none() && !self.pinned_building.is_building() {
            self.start_pinned(device);
        }
        self.take_pinned();
        self.poll_effect_warm();
        #[cfg(not(target_arch = "wasm32"))]
        self.maybe_drop_startup_shader_modules(device);
        #[cfg(feature = "frame-profile")]
        crate::report_pinned();
        let unsubmitted_flush = self.uploads.unsubmitted_flush.swap(false, Ordering::AcqRel);
        #[cfg(not(target_arch = "wasm32"))]
        let host_lost = self.is_host_lost_or_terminal_failed();
        #[cfg(target_arch = "wasm32")]
        let host_lost = false;
        let staging = self.uploads.staging(device, queue);
        let staging_lost = staging.lost() != self.uploads.lost.0;
        if staging_lost {
            self.uploads.lost.0 = staging.lost();
            crate::damaged::lock(&self.damage)
                .scratch
                .clear_pending_verified_prefix();
            self.resend_uploads(atlas);
        }
        let atlas_work = rune_present::timing::stage::active()
            && ((0..atlas.page_count()).any(|p| atlas.page_needs_upload(p))
                || atlas.has_pending_fills()
                || atlas.page_rows(0) > self.atlas.height()
                || self.atlas_pages.len() != atlas.pages.len()
                || self
                    .atlas_pages
                    .iter()
                    .enumerate()
                    .any(|(i, (t, _))| atlas.page_rows(i + 1) > t.height())
                || self.outlines_need_upload(&atlas.outlines, staging_lost));
        let mut glyph_atlas_stage = if atlas_work {
            rune_present::timing::stage::StageGuard::enter(
                rune_present::timing::stage::FrameStage::GlyphAtlas,
            )
        } else {
            rune_present::timing::stage::StageGuard::default()
        };
        let atlas_gen_before = self.layers.atlas_content_gen;
        let bindings_before = self.layers.binding_generation();
        let atlas_reset = self.uploads.atlas_resets != atlas.resets();
        if atlas_reset {
            self.uploads.atlas_resets = atlas.resets();
            self.uploads.atlas_external_rows.clear();
        }
        let (mut atlas_mutated, mut glyph_dropped_or_replaced, mut atlas_changed) =
            self.adopt_windfoil_for_atlas(device, atlas);
        // The first page's texture grows with what its shelves hold and its pending explicit rows.
        // Pages holding settled `Residency::GpuMask` entries copy existing rows GPU-to-GPU via
        // `COPY_SRC` (preserving promoted masks with zero re-fill); all other growths start empty
        // and resend placed rows / refill pending masks (`rows_uploaded`). Pages 1..N keep theirs.
        let rows = atlas.page_rows(0);
        let filled = self.uber.outlines().is_some();
        if rows > self.atlas.height() {
            self.submit_fills();
            let height = rows.next_power_of_two().clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            let grown = Self::atlas_texture(device, filled, height);
            let old = std::mem::replace(&mut self.atlas, grown);
            let copy_gpu = !staging_lost
                && old.usage().contains(wgpu::TextureUsages::COPY_SRC)
                && atlas.has_gpu_masks_on_page(0)
                && self.uploads.external_atlas_rows(0) == 0
                && atlas.page_data(0).is_none_or(<[u8]>::is_empty);
            if copy_gpu {
                staging.copy_texture_rows(&old, &self.atlas, old.height());
            } else {
                atlas.resend_page(0);
            }
            self.rebind_all(device);
            atlas_mutated = true;
        } else if rows == 0
            && self.uploads.external_atlas_rows(0) == 0
            && self.atlas.height() > ATLAS_START_ROWS
        {
            // Emptied shelf-managed page 0: shrink straight back to `ATLAS_START_ROWS` on all backends (zero `COPY_SRC`).
            self.submit_fills();
            self.atlas = Self::atlas_texture(device, filled, ATLAS_START_ROWS);
            self.rebind_all(device);
            atlas_mutated = true;
        }
        atlas.outlines.set_support(self.uber.support());
        self.lcd_frame = self.lcd_ready(device, atlas.lcd_wanted) && atlas.lcd;
        let wrote0 = Self::upload_atlas_page(
            &staging,
            &self.atlas,
            atlas,
            0,
            false,
            &mut self.uploads.atlas_rect,
        );
        if wrote0 && atlas.page_rows(0) < rows {
            self.uploads.note_external_atlas_rows(0, rows);
        }
        atlas_mutated |= wrote0;
        if self.atlas_pages.len() > atlas.pages.len() {
            self.atlas_pages.truncate(atlas.pages.len());
            self.uploads
                .atlas_external_rows
                .truncate(1 + atlas.pages.len());
            self.layers.truncate_glyph_versions(atlas.pages.len());
            glyph_dropped_or_replaced = true;
            atlas_changed = true;
        }
        for index in 0..atlas.pages.len() {
            let page_rows = atlas.page_rows(index + 1);
            let needed = page_rows
                .next_power_of_two()
                .clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            let mut created = false;
            if index >= self.atlas_pages.len() {
                let texture = Self::atlas_texture(device, filled, needed);
                let bind = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &texture,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                self.atlas_pages.push((texture, bind));
                self.layers.push_glyph_version();
                atlas_changed = true;
                created = true;
            } else if needed > self.atlas_pages[index].0.height() {
                self.submit_fills();
                let texture = Self::atlas_texture(device, filled, needed);
                let bind = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &texture,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                let (old, _) = std::mem::replace(&mut self.atlas_pages[index], (texture, bind));
                let copy_gpu = !staging_lost
                    && old.usage().contains(wgpu::TextureUsages::COPY_SRC)
                    && atlas.has_gpu_masks_on_page(index + 1)
                    && self.uploads.external_atlas_rows(index + 1) == 0
                    && atlas.page_data(index + 1).is_none_or(<[u8]>::is_empty);
                if copy_gpu {
                    staging.copy_texture_rows(&old, &self.atlas_pages[index].0, old.height());
                } else {
                    atlas.resend_page(index + 1);
                }
                self.layers.bump_glyph_version(index);
                atlas_changed = true;
                glyph_dropped_or_replaced = true;
            } else if page_rows == 0
                && self.uploads.external_atlas_rows(index + 1) == 0
                && self.atlas_pages[index].0.height() > ATLAS_START_ROWS
            {
                self.submit_fills();
                let texture = Self::atlas_texture(device, filled, ATLAS_START_ROWS);
                let bind = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &texture,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                self.atlas_pages[index] = (texture, bind);
                self.layers.bump_glyph_version(index);
                atlas_changed = true;
                glyph_dropped_or_replaced = true;
            }
            let wrote = Self::upload_atlas_page(
                &staging,
                &self.atlas_pages[index].0,
                atlas,
                index + 1,
                created,
                &mut self.uploads.atlas_rect,
            );
            if wrote && atlas.page_rows(index + 1) < page_rows {
                self.uploads.note_external_atlas_rows(index + 1, page_rows);
            }
            atlas_mutated |= wrote;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.sync_atlas_used_rows(atlas);
        if !retain_cpu {
            atlas.release_cpu_pages();
        }
        if glyph_dropped_or_replaced {
            self.layers.prune_stale_glyph_bindings();
        }
        let outlines_mutated = self.upload_outlines(device, &staging, atlas);
        let fills_mutated =
            atlas.has_pending_fills() && self.fill_atlas(device, queue, &staging, atlas);
        if atlas_mutated || atlas_changed || atlas_reset || outlines_mutated || fills_mutated {
            self.layers.bump_atlas_content_gen();
        }
        Self::release_cpu_outlines(atlas, retain_cpu);
        glyph_atlas_stage.end();
        let buffer_reallocated = self.instances.ensure(device, instances.len());
        if buffer_reallocated {
            self.forget_instances();
            crate::damaged::lock(&self.damage)
                .scratch
                .clear_pending_verified_prefix();
        }
        let mode = (
            self.srgb_blend,
            byte_source,
            [self.fade_stops[0].to_bits(), self.fade_stops[1].to_bits()],
        );
        let atlas_rebound = atlas_reset
            || atlas_changed
            || glyph_dropped_or_replaced
            || self.layers.binding_generation() != bindings_before;
        let id = (instances.as_ptr().addr(), instances.len());
        let has_prefix_candidate = !self
            .uploads
            .next
            .as_ref()
            .is_some_and(|(_, patched, expected)| *expected == id && patched.is_some())
            && self
                .uploads
                .next_prefix
                .as_ref()
                .is_some_and(|(p, expected)| *expected == id && p.prefix_len > 0);
        let prefix_env = has_prefix_candidate.then(|| {
            self.build_prefix_env(
                viewport,
                mode,
                buffer_reallocated,
                staging_lost,
                unsubmitted_flush,
                host_lost,
                atlas_rebound,
                atlas_gen_before,
            )
        });
        let write_out = self.write_instances(
            device,
            &staging,
            instances,
            is_ui,
            prefix_env.as_ref(),
            !arming_pose,
        );
        #[cfg(not(target_arch = "wasm32"))]
        self.sync_damage_loop_units_after_prepare(self.uploads.patched);
        // Geometry uploads must preserve a presentation timestamp already latched this frame.
        if self
            .uploads
            .viewport
            .swap(pack(viewport), Ordering::Relaxed)
            != pack(viewport)
        {
            staging.write_buffer(
                &self.globals,
                std::mem::offset_of!(Globals, viewport) as u64,
                bytemuck::cast_slice(&[viewport.0 as f32, viewport.1 as f32]),
            );
            #[cfg(any(test, feature = "test-hooks"))]
            {
                self.uploads.globals_writes += 1;
            }
        }
        if self.uploads.srgb.replace(mode) != Some(mode) {
            let flags: [f32; 4] = [
                self.srgb_blend as u8 as f32,
                byte_source as u8 as f32,
                self.fade_stops[0],
                self.fade_stops[1],
            ];
            staging.write_buffer(
                &self.globals,
                std::mem::offset_of!(Globals, flags) as u64,
                bytemuck::cast_slice(&flags),
            );
            #[cfg(any(test, feature = "test-hooks"))]
            {
                self.uploads.globals_writes += 1;
            }
        }
        self.count = instances.len() as u32;
        self.ground = draw::ground::ground_of(instances.first(), viewport, self.srgb_blend);
        if !self.uploads.batched {
            if let Some((fc, prev_len)) = write_out.batch_resume {
                self.batch_from(fc, prev_len, instances);
            } else {
                self.batch(instances);
            }
        } else {
            // Same batches: only the effects' copies of their instances can be out of date.
            for (at, effect) in &mut self.effects {
                *effect = instances[*at as usize];
            }
        }
        let occ_before = self.uploads.occlusion.heap_bytes();
        self.uploads
            .occlusion
            .ensure(instances, self.surfaces.as_ref());
        if self.uploads.occlusion.heap_bytes() != occ_before {
            self.uploads.sync_gauge();
        }
        let has_layers = self.uploads.has_layers;
        // A loop-only frame that draws no layer, or a same-length diff that leaves every layer
        // scope untouched under matching renderer state, keeps the last frame's layer plan.
        let layers_kept = (self.uploads.patched && self.cycle_leaves_layers())
            || (has_layers
                && !write_out.layers_touched
                && self.can_keep_unchanged_layers(instances.len(), viewport, &staging));
        if !layers_kept {
            let scoped = has_layers && write_out.same_layer_structure;
            self.prepare_layers_inner(
                device,
                queue,
                if has_layers { instances } else { &[] },
                viewport,
                scoped,
            );
        } else {
            self.layers.tick_retained_age();
            if atlas_changed || self.layers.binding_generation() != bindings_before {
                self.refresh_layer_bindings(device);
            }
            if self.surfaces.is_some() {
                self.position_layer_surfaces(queue);
            }
            self.sync_kept_layer_reuse(&staging);
        }
        self.sync_resident_caches(&mut atlas.resident_caches);
        self.sync_resident_cache_tiles(&mut atlas.resident_cache_tiles);
        self.prepare_backdrops(device, viewport);
        // Requires `prepare_surfaces` to have run before `prepare` so native-surface draw boundaries are current.
        self.prepare_backdrop_blur(device, queue, instances, viewport);
        self.finalize_shadow_prefix_stamp(write_out.installed_proof, viewport, mode);
        if self.first_frame_submitted.load(Ordering::Acquire) {
            self.warm_effects(device);
        }
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
        write_out.matched_ui
    }
}
