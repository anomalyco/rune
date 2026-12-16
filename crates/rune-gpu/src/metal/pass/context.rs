//! Render-pass attachment compatibility signature and inline buffer/bytes binding helpers.

#![allow(unsafe_code)]

use std::num::NonZeroU32;
use std::ptr::NonNull;
use std::sync::Arc;

use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLBuffer, MTLComputeCommandEncoder, MTLRenderCommandEncoder};
use rune_core::sync::Mutex;

use crate::types::{ErrorFilter, TextureFormat};
use super::super::MAX_IMMEDIATE_SIZE;
use super::super::binding::{BoundGroup, SmallU32};
use super::super::encode::Rec;
use super::super::resource::BufferRaw;
use super::super::shader::ResourceBinding;
use super::super::submit::Keep;
use super::super::Obj;

pub(in crate::metal) const MAX_COLOR_ATTACHMENTS: usize = 8;

/// Stack-allocated attachment compatibility signature shared by render passes and pipelines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::metal) struct PassContext {
    colors: [Option<TextureFormat>; MAX_COLOR_ATTACHMENTS],
    color_len: u8,
    pub(in crate::metal) depth_stencil: Option<TextureFormat>,
    pub(in crate::metal) sample_count: u32,
    pub(in crate::metal) multiview: Option<NonZeroU32>,
    pub(in crate::metal) depth_read_only: bool,
    pub(in crate::metal) stencil_read_only: bool,
}

impl Default for PassContext {
    fn default() -> Self {
        Self::new(&[], None, 1, None, false, false)
    }
}

impl PassContext {
    pub(in crate::metal) fn new(
        color_formats: &[Option<TextureFormat>],
        depth_stencil: Option<TextureFormat>,
        sample_count: u32,
        multiview: Option<NonZeroU32>,
        depth_read_only: bool,
        stencil_read_only: bool,
    ) -> Self {
        let mut colors = [None; MAX_COLOR_ATTACHMENTS];
        let count = color_formats.len().min(MAX_COLOR_ATTACHMENTS);
        colors[..count].copy_from_slice(&color_formats[..count]);
        Self {
            colors,
            color_len: count as u8,
            depth_stencil,
            sample_count,
            multiview,
            depth_read_only,
            stencil_read_only,
        }
    }

    pub(in crate::metal) fn color_formats(&self) -> &[Option<TextureFormat>] {
        &self.colors[..usize::from(self.color_len)]
    }
}

/// First Metal vertex buffer slot reserved for WebGPU vertex buffers (matching `metal/pass.rs`).
const VERTEX_BUFFER_BASE: usize = 30;

#[inline]
fn note_vertex_slot_clobber(at: usize, vertex_clobbered: &mut u8) {
    if let Some(rel) = VERTEX_BUFFER_BASE.checked_sub(at)
        && rel < 8
    {
        *vertex_clobbered |= 1u8 << rel;
    }
}

pub(in crate::metal) fn set_render_buffer(
    enc: &Obj<dyn MTLRenderCommandEncoder>,
    stage: usize,
    buf: &ProtocolObject<dyn MTLBuffer>,
    offset: usize,
    at: usize,
    vertex_clobbered: &mut u8,
) {
    // SAFETY: `at` matches the pipeline layout slot and callers retain `buf` in `keep`.
    unsafe {
        if stage == 0 {
            enc.setVertexBuffer_offset_atIndex(Some(buf), offset, at);
            note_vertex_slot_clobber(at, vertex_clobbered);
        } else {
            enc.setFragmentBuffer_offset_atIndex(Some(buf), offset, at);
        }
    }
}

pub(in crate::metal) fn set_render_bytes(
    enc: &Obj<dyn MTLRenderCommandEncoder>,
    stage: usize,
    data: &[u8],
    at: usize,
    vertex_clobbered: &mut u8,
) {
    let ptr = NonNull::from(data).cast();
    // SAFETY: Metal copies `data.len()` bytes before returning (`data.len() <= 4096`).
    unsafe {
        if stage == 0 {
            enc.setVertexBytes_length_atIndex(ptr, data.len(), at);
            note_vertex_slot_clobber(at, vertex_clobbered);
        } else {
            enc.setFragmentBytes_length_atIndex(ptr, data.len(), at);
        }
    }
}

pub(in crate::metal) fn set_compute_bytes(
    enc: &Obj<dyn MTLComputeCommandEncoder>,
    data: &[u8],
    at: usize,
) {
    // SAFETY: Metal copies `data.len()` bytes before returning (`data.len() <= 4096`).
    unsafe { enc.setBytes_length_atIndex(NonNull::from(data).cast(), data.len(), at) };
}

enum SizesPayload<'a> {
    Inline(&'a [u32]),
    Buffer(&'a ProtocolObject<dyn MTLBuffer>),
}

fn upload_sizes(
    rec: &Mutex<Rec>,
    slot: u8,
    groups: &[BoundGroup],
    sized: &[(ResourceBinding, u32)],
    scratch: &mut SmallU32,
    keep: &mut Keep,
    bind: impl FnOnce(SizesPayload<'_>, usize),
) -> bool {
    scratch.clear();
    for &(binding, array_index) in sized {
        let size = groups
            .get(binding.group as usize)
            .and_then(|s| s.group.as_ref())
            .and_then(|g| {
                g.sizes
                    .iter()
                    .find(|&&(at, idx, _)| at == binding.binding && idx == array_index)
            })
            .map_or(0, |&(_, _, size)| size);
        scratch.push(size);
    }
    let data = scratch.as_slice();
    let (byte_len, at) = (std::mem::size_of_val(data), usize::from(slot));
    if byte_len <= MAX_IMMEDIATE_SIZE as usize {
        bind(SizesPayload::Inline(data), at);
        return true;
    }
    let shared = rec.lock().shared_arc();
    let Some(raw) =
        BufferRaw::with_bytes(&shared, bytemuck::cast_slice(data), Some("rune metal sizes"))
    else {
        shared.report(
            ErrorFilter::OutOfMemory,
            format!("Metal could not allocate {byte_len}-byte storage sizes buffer"),
        );
        return false;
    };
    let raw = Arc::new(raw);
    bind(SizesPayload::Buffer(&raw.raw), at);
    keep.push(raw as Arc<dyn std::any::Any + Send + Sync>);
    true
}

#[allow(clippy::too_many_arguments)]
pub(in crate::metal) fn upload_render_sizes(
    rec: &Mutex<Rec>,
    enc: &Obj<dyn MTLRenderCommandEncoder>,
    stage: usize,
    slot: u8,
    groups: &[BoundGroup],
    sized: &[(ResourceBinding, u32)],
    scratch: &mut SmallU32,
    keep: &mut Keep,
    vertex_clobbered: &mut u8,
) -> bool {
    upload_sizes(rec, slot, groups, sized, scratch, keep, |payload, at| match payload {
        SizesPayload::Inline(data) => {
            set_render_bytes(enc, stage, bytemuck::cast_slice(data), at, vertex_clobbered)
        }
        SizesPayload::Buffer(buf) => {
            set_render_buffer(enc, stage, buf, 0, at, vertex_clobbered)
        }
    })
}

pub(in crate::metal) fn upload_compute_sizes(
    rec: &Mutex<Rec>,
    enc: &Obj<dyn MTLComputeCommandEncoder>,
    slot: u8,
    groups: &[BoundGroup],
    sized: &[(ResourceBinding, u32)],
    scratch: &mut SmallU32,
    keep: &mut Keep,
) -> bool {
    upload_sizes(rec, slot, groups, sized, scratch, keep, |payload, at| match payload {
        SizesPayload::Inline(data) => set_compute_bytes(enc, bytemuck::cast_slice(data), at),
        SizesPayload::Buffer(buf) => {
            // SAFETY: `at` matches the compiled sizes buffer slot and `buf` stays alive in `keep`.
            unsafe { enc.setBuffer_offset_atIndex(Some(buf), 0, at) };
        }
    })
}
