//! The allocated backing of [`LayerSlabs`](super::LayerSlabs): both GPU slabs, their CPU
//! mirrors and per-slot descriptor state, and the dirty slot ranges awaiting upload.

use super::QUAD_STRIDE;
use crate::Instance;
use crate::layers::descriptor::{DescriptorCommit, SlotMeta};

#[inline]
fn valid_range(meta: &[SlotMeta]) -> Option<(u32, u32)> {
    let lo = meta.iter().position(SlotMeta::has_bytes)?;
    let hi = meta.iter().rposition(SlotMeta::has_bytes)?;
    Some((lo as u32, hi as u32))
}

#[inline]
pub(super) fn expand_dirty(dirty: &mut Option<(u32, u32)>, slot: u32) {
    *dirty = Some(match *dirty {
        Some((lo, hi)) => (lo.min(slot), hi.max(slot)),
        None => (slot, slot),
    });
}

pub(super) struct AllocatedSlab {
    pub(super) projection: rune_staging::OwnedBuffer,
    pub(super) quad: rune_staging::OwnedBuffer,
    pub(super) proj_stride: u64,
    pub(super) capacity: u32,
    pub(super) proj_values: Vec<[f32; 4]>,
    pub(super) proj_meta: Vec<SlotMeta>,
    pub(super) proj_dirty: Option<(u32, u32)>,
    pub(super) proj_upload: Vec<u8>,
    pub(super) quad_values: Vec<Instance>,
    pub(super) quad_meta: Vec<SlotMeta>,
    pub(super) quad_dirty: Option<(u32, u32)>,
}

impl AllocatedSlab {
    #[cold]
    #[inline(never)]
    pub(super) fn create(device: &rune_gpu::Device, proj_stride: u64, capacity: u32) -> Self {
        let (projection, quad) = create_slab_buffers(device, proj_stride, capacity);
        let cap = capacity as usize;
        Self {
            projection,
            quad,
            proj_stride,
            capacity,
            proj_values: vec![[0.0; 4]; cap],
            proj_meta: (0..cap).map(|_| SlotMeta::new()).collect(),
            proj_dirty: None,
            proj_upload: Vec::new(),
            quad_values: vec![bytemuck::Zeroable::zeroed(); cap],
            quad_meta: (0..cap).map(|_| SlotMeta::new()).collect(),
            quad_dirty: None,
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn grow(&mut self, device: &rune_gpu::Device, new_cap: u32) {
        let (projection, quad) = create_slab_buffers(device, self.proj_stride, new_cap);
        self.projection = projection;
        self.quad = quad;
        self.capacity = new_cap;
        let cap = new_cap as usize;
        self.proj_values.resize(cap, [0.0; 4]);
        for m in &mut self.proj_meta {
            m.on_new_buffer();
        }
        self.proj_meta.resize_with(cap, SlotMeta::new);
        self.quad_values.resize(cap, bytemuck::Zeroable::zeroed());
        for m in &mut self.quad_meta {
            m.on_new_buffer();
        }
        self.quad_meta.resize_with(cap, SlotMeta::new);
        self.mark_all_valid_dirty();
    }

    #[cold]
    #[inline(never)]
    pub(super) fn shrink(&mut self, device: &rune_gpu::Device, new_cap: u32, needed: u32, free_slots: &[u32]) {
        let (projection, quad) = create_slab_buffers(device, self.proj_stride, new_cap);
        self.projection = projection;
        self.quad = quad;
        self.capacity = new_cap;
        let cap = new_cap as usize;
        self.proj_values.truncate(cap);
        self.proj_values.shrink_to_fit();
        self.proj_meta.truncate(cap);
        self.proj_meta.shrink_to_fit();
        self.quad_values.truncate(cap);
        self.quad_values.shrink_to_fit();
        self.quad_meta.truncate(cap);
        self.quad_meta.shrink_to_fit();
        for &slot in free_slots {
            self.reset_slot(slot);
        }
        for slot in (needed as usize)..cap {
            self.proj_meta[slot].reset();
            self.quad_meta[slot].reset();
        }
        for m in &mut self.proj_meta {
            m.on_new_buffer();
        }
        for m in &mut self.quad_meta {
            m.on_new_buffer();
        }
        self.proj_dirty = None;
        self.quad_dirty = None;
        self.mark_all_valid_dirty();
    }

    fn mark_all_valid_dirty(&mut self) {
        if let Some((lo, hi)) = valid_range(&self.proj_meta) {
            expand_dirty(&mut self.proj_dirty, lo);
            expand_dirty(&mut self.proj_dirty, hi);
        }
        if let Some((lo, hi)) = valid_range(&self.quad_meta) {
            expand_dirty(&mut self.quad_dirty, lo);
            expand_dirty(&mut self.quad_dirty, hi);
        }
    }

    #[inline]
    pub(super) fn reset_slot(&mut self, slot: u32) {
        let idx = slot as usize;
        if idx < self.proj_meta.len() {
            self.proj_meta[idx].reset();
            self.quad_meta[idx].reset();
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn write_projection_device_lost_cold(
        &mut self,
        idx: usize,
        slot: u32,
        rect: [f32; 4],
        commit: &mut DescriptorCommit,
    ) {
        self.proj_values[idx] = rect;
        self.proj_meta[idx].mark_unconfirmed_bytes();
        expand_dirty(&mut self.proj_dirty, slot);
        commit.note(true);
    }

    #[cold]
    #[inline(never)]
    pub(super) fn write_quad_device_lost_cold(
        &mut self,
        idx: usize,
        slot: u32,
        quad: &Instance,
        commit: &mut DescriptorCommit,
    ) {
        self.quad_values[idx] = *quad;
        self.quad_meta[idx].mark_unconfirmed_bytes();
        expand_dirty(&mut self.quad_dirty, slot);
        commit.note(true);
    }
}

fn create_slab_buffers(
    device: &rune_gpu::Device,
    proj_stride: u64,
    capacity: u32,
) -> (rune_staging::OwnedBuffer, rune_staging::OwnedBuffer) {
    let proj_size = u64::from(capacity).saturating_mul(proj_stride);
    let quad_size = u64::from(capacity).saturating_mul(QUAD_STRIDE);
    let projection = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("layer projection slab"),
        size: proj_size,
        usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }));
    let quad = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("layer quad slab"),
        size: quad_size,
        usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }));
    (projection, quad)
}
