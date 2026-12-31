//! Per-renderer retained partial-damage planning for embedded surfaces (Android, iOS, and
//! [`crate::platform::embed::LayerHost`]).

#![forbid(unsafe_code)]

use crate::frame::host_step;
use crate::runtime::RuntimeCore;

/// Target metadata used by [`EmbedDamage::prepare`] to plan and arm retained partial redraw.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EmbedDamageTarget {
    pub(crate) size: (u32, u32),
    pub(crate) format: rune_gpu::TextureFormat,
    pub(crate) usage: rune_gpu::TextureUsages,
    pub(crate) swap: u64,
    pub(crate) has_compositor: bool,
    pub(crate) has_alpha: bool,
}

#[cfg(any(target_vendor = "apple", unix, target_os = "windows"))]
impl EmbedDamageTarget {
    /// Builds target metadata directly from an attached swapchain `surface` and `config`.
    #[inline]
    pub(crate) fn for_surface(
        surface: &rune_gpu::Surface<'_>,
        config: &rune_gpu::SurfaceConfiguration,
        has_compositor: bool,
        has_alpha: bool,
    ) -> Self {
        Self {
            size: (config.width, config.height),
            format: config.format,
            usage: config.usage,
            swap: crate::window::surface_generation(surface),
            has_compositor,
            has_alpha,
        }
    }
}

/// Resolved per-frame damage fraction and whole-frame reason from [`EmbedDamage`].
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EmbedDamageReport {
    pub(crate) damage_pct: u8,
    pub(crate) whole_why: Option<&'static str>,
}

impl Default for EmbedDamageReport {
    fn default() -> Self {
        Self { damage_pct: 100, whole_why: Some("whole") }
    }
}

#[inline]
pub(crate) fn resolve_embed_damage_report(
    was_armed: bool,
    planned_damage_pct: u8,
    planned_whole_why: Option<&'static str>,
    drawn: Result<crate::render::KeptDraw, &'static str>,
) -> EmbedDamageReport {
    if !was_armed {
        return EmbedDamageReport {
            damage_pct: 100,
            whole_why: Some(planned_whole_why.unwrap_or("whole")),
        };
    }
    let (damage_pct, whole_why) = match drawn {
        Ok(crate::render::KeptDraw::Partial) => (planned_damage_pct, None),
        Ok(crate::render::KeptDraw::PartialWholePresent) => (100, Some("whole present")),
        Ok(crate::render::KeptDraw::Whole) => (100, Some("kept behind")),
        Err(why) => (100, Some(why)),
    };
    EmbedDamageReport {
        damage_pct,
        whole_why,
    }
}

/// Per-renderer partial-damage tracker shared by embedded [`crate::platform::embed::LayerHost`] surfaces
/// (iOS, macOS, Android embedders) and stacked Android `AndroidSurface` pages.
#[derive(Default)]
pub(crate) struct EmbedDamage {
    damage: crate::window::damage::Damage,
    armed: bool,
    pending: bool,
    planned_damage_pct: u8,
    planned_whole_why: Option<&'static str>,
    last_report: EmbedDamageReport,
    #[cfg(test)]
    last_drawn: Option<Result<crate::render::KeptDraw, &'static str>>,
}

impl EmbedDamage {
    /// Drops the tracked baseline so the next frame draws whole. Leaves `pending` set if a prior
    /// frame panicked before [`Self::finish`] so the next [`Self::prepare`] still drains
    /// `renderer.damage_drawn()`.
    #[inline]
    pub(crate) fn reset(&mut self) {
        self.damage.reset();
        self.armed = false;
    }

    /// Samples dirty image pages before GPU upload clears them, prepares GPU resources, and plans
    /// and arms culled retained partial redraw for `target`.
    ///
    /// Restores via `copy_texture_to_texture` when `damage_restore_via_copy` allows it and via
    /// the fullscreen exact-texel `Blit` render pass otherwise (preserving `framebufferOnly = YES`
    /// / AFBC on Metal when no drawable `COPY_SRC` is needed). Localized dirty image atlas writes
    /// stay on partial or scroll-blit damage when spatial nodes are inactive; active non-identity
    /// spatial nodes consume verified `rt.damage_hints()` (matching the desktop host) and fall back
    /// to a whole frame (`"spatial"`) on entry/exit or whenever hints are unavailable or unusable.
    /// Also falls back to a whole frame on frame 1, resize/scale/swap-chain change, glyph atlas
    /// reset or refill, whole-atlas image resets, active `AlphaSurface`, or custom compositor.
    pub(crate) fn prepare(
        &mut self,
        renderer: &mut crate::render::Renderer,
        gpu: &crate::render::Gpu,
        rt: &mut RuntimeCore,
        target: EmbedDamageTarget,
    ) {
        if std::mem::replace(&mut self.pending, false) {
            renderer.damage_drawn().ok();
            self.reset();
        }
        self.pending = true;
        let dirty_images = rt.images.dirty_images();
        #[cfg(any(feature = "partial-damage", test))]
        let had_spatial_nodes = renderer.has_active_spatial_nodes();
        let had_non_identity_spatial = renderer.has_non_identity_spatial_nodes();
        host_step::prepare_gpu_resources(renderer, gpu, rt, target.size, true);
        renderer.set_spatial_nodes(host_step::flat_fallback_spatial_nodes(rt));
        let prefix_proof = rt.upload_prefix_proof(false);
        rt.note_upload_prefix_submitted(rt.paint_count(), prefix_proof, rt.instances.len());
        renderer.next_instances_with_prefix(rt.paint_count(), None, prefix_proof, &rt.instances);
        renderer.arm_for_compositor(false);
        #[cfg(any(feature = "partial-damage", test))]
        let spatial_active = !rt.spatial_nodes().is_empty();
        #[cfg(any(feature = "partial-damage", test))]
        let renderer_spatial_active = renderer.has_active_spatial_nodes();
        #[cfg(any(feature = "partial-damage", test))]
        let spatial_chunks_ok =
            rt.paint.spatial.is_chunks_valid_for(rt.instances_digest_key());
        #[cfg(any(feature = "partial-damage", test))]
        let spatial_hints = rt.damage_hints();
        #[cfg(any(feature = "partial-damage", test))]
        let spatial_hints_usable = had_spatial_nodes
            && spatial_active
            && renderer_spatial_active
            && spatial_chunks_ok
            && !target.has_compositor
            && rt.surfaces.is_empty()
            && dirty_images.is_none()
            && spatial_hints.is_some_and(|h| h.size == target.size && h.full_reason.is_none());
        #[cfg(not(any(feature = "partial-damage", test)))]
        let spatial_hints_usable = false;
        let spatial_whole = host_step::spatial_forces_whole_frame(
            had_non_identity_spatial,
            rt.has_non_identity_spatial_nodes(),
            renderer.has_non_identity_spatial_nodes(),
            spatial_hints_usable,
        );
        let other_in_place = !target.has_alpha
            && !dirty_images.is_whole()
            && !target.has_compositor
            && !gpu.forces_whole_frames();
        let in_place = other_in_place && !spatial_whole;
        let clear = rt.clear_color_for([target.size.0 as f32, target.size.1 as f32]);
        let atlas = crate::window::damage::GlyphAtlas::of(&rt.text.atlas);
        let copy_dst = crate::render::damage_restore_via_copy(target.usage, gpu.backend());
        let allow_scroll = in_place && crate::render::damage_supports_scroll_blit(
            target.usage,
            gpu.backend(),
            renderer.supports_first_instance(),
            renderer.format(),
        ) && crate::render::scroll_blit_fits(target.size, target.format);
        #[cfg(any(feature = "partial-damage", test))]
        let planned = {
            use rune_render_core::upload::prefix::UploadCleanSpans;
            let clean_spans = if spatial_hints_usable {
                UploadCleanSpans::EMPTY
            } else {
                let skip_prefix = renderer.damage_skip_prefix(prefix_proof, &rt.instances);
                UploadCleanSpans::from_edges_and_spans(skip_prefix, &[], 0, skip_prefix, false)
            };
            let hints_for_plan = spatial_hints.filter(|_| {
                spatial_active && renderer_spatial_active && spatial_chunks_ok && !target.has_compositor
            });
            self.damage.plan_with_images_surfaces_scroll_hint_most_spans_and_hints_inline(
                renderer.last_instances(),
                &rt.instances,
                target.size,
                clear,
                target.swap,
                atlas,
                rt.fade_stops(),
                in_place,
                dirty_images.as_rects(),
                &[],
                clean_spans,
                allow_scroll,
                false,
                crate::window::damage::MOST_PCT,
                hints_for_plan,
            )
        };
        #[cfg(not(any(feature = "partial-damage", test)))]
        let planned = {
            let skip_prefix = renderer.damage_skip_prefix(prefix_proof, &rt.instances);
            self.damage.plan_with_images_inline(
                renderer.last_instances(),
                &rt.instances,
                target.size,
                clear,
                target.swap,
                atlas,
                rt.fade_stops(),
                in_place,
                dirty_images.as_rects(),
                skip_prefix,
                allow_scroll,
            )
        };
        let (armed, planned_pct, planned_why) = match planned.plan {
            crate::window::damage::InlinePlan::All(why) => {
                if spatial_whole && renderer.armed() { renderer.disarm_damage(); }
                let why = if other_in_place && spatial_whole && why == "not in place" { "spatial" } else { why };
                (false, 100, Some(why))
            }
            crate::window::damage::InlinePlan::Part { draw, present } => {
                renderer.arm_damage_culled(
                    &gpu.device,
                    &gpu.queue,
                    &rt.instances,
                    &draw,
                    clear,
                    target.size,
                    target.format,
                    copy_dst,
                );
                renderer.note_armed_dirty_image(&rt.instances, planned.first_dirty_image);
                (true, crate::damage_area_pct(&present, target.size), None)
            }
            crate::window::damage::InlinePlan::ScrollBlit { blit, draw, present } => {
                let armed = renderer.arm_damage_scroll_culled(
                    &gpu.device,
                    &gpu.queue,
                    &rt.instances,
                    blit,
                    &draw,
                    clear,
                    target.size,
                    target.format,
                    copy_dst,
                );
                if armed {
                    (true, crate::damage_area_pct(&present, target.size), None)
                } else {
                    (false, 100, Some("scroll blit"))
                }
            }
        };
        self.armed = armed;
        self.planned_damage_pct = planned_pct;
        self.planned_whole_why = planned_why;
    }

    /// Consumes `renderer.damage_drawn()` after every rendered frame (including custom compositor
    /// frames) so an unarmed or whole-drawn frame leaves the kept texture behind, and any hazard
    /// abort while armed resets `Damage`.
    pub(crate) fn finish(&mut self, renderer: &crate::render::Renderer) {
        self.pending = false;
        let was_armed = std::mem::replace(&mut self.armed, false);
        let drawn = renderer.damage_drawn();
        if was_armed && drawn.is_err() {
            self.damage.reset();
        }
        self.last_report = resolve_embed_damage_report(
            was_armed,
            self.planned_damage_pct,
            self.planned_whole_why,
            drawn,
        );
        #[cfg(test)]
        {
            self.last_drawn = Some(drawn);
        }
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    #[inline]
    pub(crate) fn last_report(&self) -> EmbedDamageReport {
        self.last_report
    }

    #[cfg(test)]
    pub(crate) fn is_armed(&self) -> bool {
        self.armed
    }

    #[cfg(test)]
    pub(crate) fn last_drawn(&self) -> Option<Result<crate::render::KeptDraw, &'static str>> {
        self.last_drawn
    }
}
