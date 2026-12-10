use super::{
    PrefixEnv, ShadowPrefixStamp, UploadPrefixProof, UploadPrefixStats, assert_prefix_matches_shadow,
    check_release_boundary_guard, next_upload_stats_epoch,
};
use crate::upload::Baseline;
use crate::{Instance, Renderer};

impl Renderer {
    /// Tags the next `prepare` / `prepare_ui` matching `instances`'s `(ptr, len)` as live UI
    /// `paint`, attaching an optional loop-only `patched` slot list or a certified [`UploadPrefixProof`].
    #[doc(hidden)]
    pub fn next_instances_with_prefix(
        &mut self,
        paint: u64,
        patched: Option<Vec<u32>>,
        prefix: Option<UploadPrefixProof>,
        instances: &[Instance],
    ) {
        let id = (instances.as_ptr().addr(), instances.len());
        self.uploads.next = Some((paint, patched, id));
        self.uploads.next_prefix = prefix.map(|p| (p, id));
        crate::damaged::lock(&self.damage)
            .scratch
            .clear_pending_verified_prefix();
    }

    /// Cumulative telemetry for verified same-offset prefix skipping and shadow diffing.
    #[inline]
    pub fn upload_prefix_stats(&self) -> UploadPrefixStats {
        self.uploads.prefix_stats
    }

    /// Monotonic producer epoch for [`Self::upload_prefix_stats`]; advances on renderer creation,
    /// parking reset, [`Self::take_upload_prefix_stats`], and [`Self::reset_upload_prefix_stats`].
    #[inline]
    pub fn upload_stats_epoch(&self) -> u64 {
        self.uploads.stats_epoch
    }

    /// Atomically returns and zeroes [`Self::upload_prefix_stats`].
    #[inline]
    pub fn take_upload_prefix_stats(&mut self) -> UploadPrefixStats {
        self.uploads.stats_epoch = next_upload_stats_epoch();
        std::mem::take(&mut self.uploads.prefix_stats)
    }

    /// Resets [`Self::upload_prefix_stats`] to zero.
    #[inline]
    pub fn reset_upload_prefix_stats(&mut self) {
        self.uploads.stats_epoch = next_upload_stats_epoch();
        self.uploads.prefix_stats = UploadPrefixStats::new();
    }

    /// Forces full bit-for-bit `[0..prefix_len)` shadow comparison whenever a prefix skip fires,
    /// even when `debug_assertions` are disabled.
    #[inline]
    pub fn set_strict_upload_prefix_check(&mut self, strict: bool) {
        self.uploads.strict_prefix_check = strict;
    }

    /// Returns the certified unchanged leading instance count `[0..skip_prefix)` shared between
    /// [`Self::last_instances`] and `instances` when `proof` matches the renderer's currently
    /// held UI shadow generation, or `0` otherwise.
    #[inline]
    pub fn damage_skip_prefix(
        &self,
        proof: Option<UploadPrefixProof>,
        instances: &[Instance],
    ) -> usize {
        let id = (instances.as_ptr().addr(), instances.len());
        let Some(proof) = proof else {
            crate::damaged::lock(&self.damage)
                .scratch
                .clear_pending_verified_prefix();
            return 0;
        };
        let record_cull = |base_gen: u64, verified_prefix: usize| {
            crate::damaged::lock(&self.damage)
                .scratch
                .set_pending_verified_prefix(base_gen, proof.next_stream_gen, id, verified_prefix);
        };
        if proof.prefix_len == 0 || proof.base_stream_gen == 0 {
            record_cull(0, 0);
            return 0;
        }
        let (
            Baseline::Shadow {
                instances: held,
                held_paint,
                ..
            },
            Some(stamp),
        ) = (&self.uploads.baseline, self.uploads.shadow_stamp.as_ref())
        else {
            record_cull(0, 0);
            return 0;
        };
        if *held_paint != Some(proof.base_paint)
            || stamp.stream_gen != proof.base_stream_gen
            || held.len() != proof.base_len
            || proof.prefix_len > instances.len().min(held.len())
            || proof.scale_bits != stamp.scale_bits
            || proof.paint_vp_bits != stamp.paint_vp_bits
            || proof.text_emit_key != stamp.text_emit_key
        {
            record_cull(0, 0);
            return 0;
        }
        if cfg!(debug_assertions) || self.uploads.strict_prefix_check || proof.strict_verify {
            assert_prefix_matches_shadow(instances, held, proof.prefix_len);
        } else if !check_release_boundary_guard(instances, held, proof.prefix_len).0 {
            record_cull(0, 0);
            return 0;
        }
        record_cull(proof.base_stream_gen, proof.prefix_len);
        proof.prefix_len
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::upload) fn build_prefix_env(
        &self,
        target_viewport: (u32, u32),
        srgb_mode: (bool, bool, [u32; 2]),
        buffer_reallocated: bool,
        staging_lost: bool,
        unsubmitted_flush: bool,
        host_lost: bool,
        atlas_reset_or_rebound: bool,
        atlas_gen_before: u64,
    ) -> PrefixEnv {
        let has_surfaces = self.surfaces.as_ref().is_some_and(|s| s.len() > 0);
        let mut first_custom_layer_draw = usize::MAX;
        for l in &self.layers.plan {
            if l.shader.is_some()
                || l.mask.is_some()
                || l.motion_blur.is_some()
                || l.scroll_fade_blur.is_some()
            {
                first_custom_layer_draw = first_custom_layer_draw.min(l.begin as usize);
            }
        }
        for d in &self.layers.pending_shaders {
            first_custom_layer_draw = first_custom_layer_draw.min(d.layer_instance as usize);
        }
        for d in &self.layers.pending_masks {
            first_custom_layer_draw = first_custom_layer_draw.min(d.layer_instance as usize);
        }
        for d in &self.layers.pending_motion_blurs {
            first_custom_layer_draw = first_custom_layer_draw.min(d.layer_instance as usize);
        }
        for d in &self.layers.pending_scroll_fade_blurs {
            first_custom_layer_draw = first_custom_layer_draw.min(d.layer_instance as usize);
        }
        for d in &self.layers.pending_backdrop_filters {
            first_custom_layer_draw = first_custom_layer_draw.min(d.instance as usize);
        }
        let baseline_has_effect_or_backdrop = !self.effects.is_empty() || self.backdrop_used;
        let baseline_nonlayered = !self.uploads.has_layers
            && !baseline_has_effect_or_backdrop
            && self.layers.plan_is_empty();
        PrefixEnv {
            device_key: self.device_key,
            buffer_gen: self.uploads.buffer_gen,
            buffer_size: self.instances.buffer().size(),
            buffer_capacity: self.instances.capacity(),
            buffer_reallocated,
            staging_lost,
            unsubmitted_flush,
            host_lost,
            atlas_reset_or_rebound,
            atlas_gen_before,
            atlas_resets: self.uploads.atlas_resets,
            atlas_binding_gen: self.layers.binding_generation(),
            atlas_page_count: self.atlas_pages.len(),
            lcd_frame: self.lcd_frame,
            image_epoch: self.layers.image_content_gen,
            target_viewport,
            srgb_mode,
            has_surfaces,
            first_custom_layer_draw,
            baseline_nonlayered,
            baseline_has_effect_or_backdrop,
        }
    }

    pub(in crate::upload) fn finalize_shadow_prefix_stamp(
        &mut self,
        installed_proof: Option<UploadPrefixProof>,
        target_viewport: (u32, u32),
        srgb_mode: (bool, bool, [u32; 2]),
    ) {
        crate::damaged::lock(&self.damage)
            .scratch
            .clear_pending_verified_prefix();
        let Some(proof) = installed_proof.filter(|p| p.next_stream_gen != 0) else {
            self.uploads.shadow_stamp = None;
            return;
        };
        if !matches!(self.uploads.baseline, Baseline::Shadow { .. }) {
            self.uploads.shadow_stamp = None;
            return;
        }
        let has_effect_or_backdrop = !self.effects.is_empty() || self.backdrop_used;
        let nonlayered = !self.uploads.has_layers
            && !has_effect_or_backdrop
            && self.layers.plan_is_empty()
            && self.surfaces.as_ref().is_none_or(|s| s.len() == 0)
            && self.layers.pending_shaders.is_empty()
            && self.layers.pending_masks.is_empty()
            && self.layers.pending_motion_blurs.is_empty()
            && self.layers.pending_scroll_fade_blurs.is_empty()
            && self.layers.pending_backdrop_filters.is_empty();
        self.uploads.shadow_stamp = Some(ShadowPrefixStamp {
            device_key: self.device_key,
            buffer_gen: self.uploads.buffer_gen,
            buffer_size: self.instances.buffer().size(),
            buffer_capacity: self.instances.capacity(),
            stream_gen: proof.next_stream_gen,
            atlas_resets: self.uploads.atlas_resets,
            atlas_binding_gen: self.layers.binding_generation(),
            atlas_page_count: self.atlas_pages.len(),
            atlas_content_gen: self.layers.atlas_content_gen,
            lcd_frame: self.lcd_frame,
            text_emit_key: proof.text_emit_key,
            image_epoch: self.layers.image_content_gen,
            scale_bits: proof.scale_bits,
            paint_vp_bits: proof.paint_vp_bits,
            target_viewport,
            srgb_mode,
            nonlayered,
            has_effect_or_backdrop,
        });
    }
}
