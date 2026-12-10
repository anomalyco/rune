//! Lazy GPU pose uniform buffer allocation and per-page image/glyph bind-group construction for
//! [`super::PoseGpuState`].

#![forbid(unsafe_code)]

use std::ops::Range;

use rune_present::{POSE_MAX_CHROME_QUADS, POSE_PROJECTION_UNIFORM_BYTES};

use super::PoseGpuState;
use crate::{BatchBind, Renderer};

impl Renderer {
    pub(super) fn ensure_pose_state(&mut self, device: &wgpu::Device) -> &mut PoseGpuState {
        let bind_layout = &self.bind_layout;
        let globals = &self.globals;
        let outlines = self.uber.outlines();
        let atlas = &self.atlas;
        let stand_in = &self.stand_in;
        let image_sampler = &self.image_sampler;
        self.pose
            .get_or_insert_with(|| {
                let projection_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("retained pose projection"),
                    size: POSE_PROJECTION_UNIFORM_BYTES,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let base_bind = Self::bind_group(
                    device,
                    bind_layout,
                    globals,
                    outlines,
                    atlas,
                    stand_in,
                    image_sampler,
                    Some(&projection_buf),
                );
                Box::new(PoseGpuState {
                    projection_buf,
                    base_bind,
                    image_binds: Vec::new(),
                    glyph_binds: Vec::new(),
                    armed: None,
                    staged: None,
                    chrome_resident: [None; POSE_MAX_CHROME_QUADS],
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
        device: &wgpu::Device,
        retained_range: Range<u32>,
    ) {
        // Refill last range's per-page vectors in place: their capacity carries over, and the
        // stale bind groups they held are dropped by `clear` instead of by reassignment below.
        let pose = self.ensure_pose_state(device);
        let proj_buf = pose.projection_buf.clone();
        let mut image_binds = std::mem::take(&mut pose.image_binds);
        let mut glyph_binds = std::mem::take(&mut pose.glyph_binds);
        image_binds.clear();
        glyph_binds.clear();
        let outlines = self.uber.outlines();
        let base_bind = Self::bind_group(
            device,
            &self.bind_layout,
            &self.globals,
            outlines,
            &self.atlas,
            &self.stand_in,
            &self.image_sampler,
            Some(&proj_buf),
        );
        let start = self
            .image_batches
            .partition_point(|(batch, _)| batch.end <= retained_range.start);
        for (_batch, bind_kind) in self.image_batches[start..]
            .iter()
            .take_while(|(batch, _)| batch.start < retained_range.end)
        {
            match *bind_kind {
                BatchBind::Image(page) => {
                    if let Some(Some((texture, _))) = self.images.get(page) {
                        if image_binds.len() <= page {
                            image_binds.resize_with(page + 1, || None);
                        }
                        if image_binds[page].is_none() {
                            image_binds[page] = Some(Self::bind_group(
                                device,
                                &self.bind_layout,
                                &self.globals,
                                outlines,
                                &self.atlas,
                                texture,
                                &self.image_sampler,
                                Some(&proj_buf),
                            ));
                        }
                    }
                }
                BatchBind::Glyph(page) => {
                    if let Some((texture, _)) = self.atlas_pages.get(page) {
                        if glyph_binds.len() <= page {
                            glyph_binds.resize_with(page + 1, || None);
                        }
                        if glyph_binds[page].is_none() {
                            glyph_binds[page] = Some(Self::bind_group(
                                device,
                                &self.bind_layout,
                                &self.globals,
                                outlines,
                                texture,
                                texture,
                                &self.image_sampler,
                                Some(&proj_buf),
                            ));
                        }
                    }
                }
            }
        }
        if let Some(pose) = self.pose.as_deref_mut() {
            pose.base_bind = base_bind;
            pose.image_binds = image_binds;
            pose.glyph_binds = glyph_binds;
        }
    }
}
