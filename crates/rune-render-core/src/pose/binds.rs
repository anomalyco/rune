//! Lazy GPU pose uniform buffer allocation and per-page image/glyph bind-group construction for
//! [`super::PoseGpuState`].

#![forbid(unsafe_code)]

use std::ops::Range;

use rune_present::{POSE_MAX_CHROME_QUADS, POSE_MAX_FADE_QUADS, POSE_PROJECTION_UNIFORM_BYTES};

use super::PoseGpuState;
use crate::{BatchBind, Renderer};

impl Renderer {
    pub(super) fn ensure_pose_state(&mut self, device: &rune_gpu::Device) -> &mut PoseGpuState {
        let (layout, globals, spatial, atlas) = (&self.bind_layout, &self.globals, &self.spatial_buf, &self.atlas);
        let (outlines, stand_in, sampler) =
            (self.uber.outlines(), &self.stand_in, &self.image_sampler);
        self.pose
            .get_or_insert_with(|| {
                let projection_buf = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
                    label: Some("retained pose projection"),
                    size: POSE_PROJECTION_UNIFORM_BYTES,
                    usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
                let target = Some(&*projection_buf);
                let base_bind = Self::bind_group(
                    device, layout, globals, spatial, outlines, atlas, stand_in, sampler, target,
                );
                Box::new(PoseGpuState {
                    projection_buf,
                    base_bind,
                    image_binds: Vec::new(),
                    glyph_binds: Vec::new(),
                    armed: None,
                    targets_encoded: false,
                    staged: None,
                    chrome_resident: [None; POSE_MAX_CHROME_QUADS],
                    fade_resident: [None; POSE_MAX_FADE_QUADS],
                    last_submit: None,
                    pose_16b_writes: 0,
                    pose_chrome_quad_writes: 0,
                    pose_chrome_bytes: 0,
                    pose_draws: 0,
                })
            })
            .as_mut()
    }

    /// Lazily builds pose projection bind groups ONLY for the image/glyph atlas pages referenced
    /// by `self.image_batches` overlapping `retained_range`.
    pub(super) fn rebuild_pose_binds_for_range(
        &mut self,
        device: &rune_gpu::Device,
        retained_range: Range<u32>,
    ) {
        // Refill last range's per-page vectors in place: their capacity carries over, and the
        // stale bind groups they held are dropped by `clear` instead of by reassignment below.
        let pose = self.ensure_pose_state(device);
        let proj_buf = pose.projection_buf.clone_handle();
        let mut image_binds = std::mem::take(&mut pose.image_binds);
        let mut glyph_binds = std::mem::take(&mut pose.glyph_binds);
        image_binds.clear();
        glyph_binds.clear();
        let (layout, globals, spatial, sampler) = (&self.bind_layout, &self.globals, &self.spatial_buf, &self.image_sampler);
        let outlines = self.uber.outlines();
        let bind = |atlas: &rune_gpu::Texture, image: &rune_gpu::Texture, is_image_atlas: bool, mip: u32| {
            let target = Some(&proj_buf);
            if is_image_atlas {
                Self::image_bind_group_mip(
                    device, layout, globals, spatial, outlines, atlas, image, sampler, target, mip,
                )
            } else {
                Self::bind_group(
                    device, layout, globals, spatial, outlines, atlas, image, sampler, target,
                )
            }
        };
        let base_bind = bind(&self.atlas, &self.stand_in, false, 0);
        let start = self
            .image_batches
            .partition_point(|(b, _)| b.end <= retained_range.start);
        let batches = self.image_batches[start..].iter();
        for (_, kind) in batches.take_while(|(b, _)| b.start < retained_range.end) {
            let (binds, page, atlas, image, is_image_atlas, mip) = match *kind {
                BatchBind::Image(page) => match self.images.get(page) {
                    Some(Some((texture, _))) => {
                        let mip = self.uploads.block_images.mip_levels.get(page).copied().unwrap_or(0);
                        (&mut image_binds, page, &*self.atlas, &**texture, true, mip)
                    }
                    _ => continue,
                },
                BatchBind::Glyph(page) => match self.atlas_pages.get(page) {
                    Some((texture, _)) => (&mut glyph_binds, page, &**texture, &**texture, false, 0),
                    None => continue,
                },
            };
            if binds.len() <= page {
                binds.resize_with(page + 1, || None);
            }
            if binds[page].is_none() {
                binds[page] = Some(bind(atlas, image, is_image_atlas, mip));
            }
        }
        if let Some(pose) = self.pose.as_deref_mut() {
            pose.base_bind = base_bind;
            pose.image_binds = image_binds;
            pose.glyph_binds = glyph_binds;
        }
    }
}
