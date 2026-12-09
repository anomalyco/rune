//! Shared pass binding helpers (`SmallU32`, `BoundGroup`, bind-group activation, immediates, and
//! keep-list recycling) used by render passes, compute passes, and render bundle replay.

#![forbid(unsafe_code)]

use std::sync::Arc;

use parking_lot::Mutex;
use wgpu::custom::DispatchBindGroup;

use crate::lazy_init::Event;
use super::encode::Rec;
use super::layout::GroupRaw;
use super::submit::Keep;

pub(super) const GROUPS: usize = 8;

/// Inline capacity for dynamic bind-group offsets and runtime-sized storage buffer lengths
/// (WebGPU defaults cap dynamic buffers at 12 per pipeline layout).
pub(super) const INLINE_U32: usize = 16;

/// Small-buffer-optimized `u32` list shared by render and compute passes so `set_bind_group`
/// and `flush` perform zero heap allocations on steady-state passes.
#[derive(Debug)]
pub(super) enum SmallU32 {
    Inline { buf: [u32; INLINE_U32], len: u8 },
    Heap(Vec<u32>),
}

impl Default for SmallU32 {
    fn default() -> Self {
        Self::Inline { buf: [0; INLINE_U32], len: 0 }
    }
}

impl SmallU32 {
    #[inline]
    pub(super) fn as_slice(&self) -> &[u32] {
        match self {
            Self::Inline { buf, len } => &buf[..*len as usize],
            Self::Heap(v) => v.as_slice(),
        }
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        match self {
            Self::Inline { len, .. } => *len = 0,
            Self::Heap(v) => v.clear(),
        }
    }

    #[inline]
    pub(super) fn set_slice(&mut self, src: &[u32]) {
        match self {
            Self::Inline { buf, len } if src.len() <= INLINE_U32 => {
                buf[..src.len()].copy_from_slice(src);
                *len = src.len() as u8;
            }
            Self::Inline { .. } => *self = Self::Heap(src.to_vec()),
            Self::Heap(v) => {
                v.clear();
                v.extend_from_slice(src);
            }
        }
    }

    #[inline]
    pub(super) fn push(&mut self, val: u32) {
        match self {
            Self::Inline { buf, len } => {
                let n = *len as usize;
                if n < INLINE_U32 {
                    buf[n] = val;
                    *len = (n + 1) as u8;
                } else {
                    let mut v = Vec::with_capacity(INLINE_U32 * 2);
                    v.extend_from_slice(buf);
                    v.push(val);
                    *self = Self::Heap(v);
                }
            }
            Self::Heap(v) => v.push(val),
        }
    }
}

/// Bind group slot retaining its dynamic offsets storage inline across rebinds.
#[derive(Debug, Default)]
pub(super) struct BoundGroup {
    pub(super) group: Option<Arc<GroupRaw>>,
    pub(super) offsets: SmallU32,
}

pub(super) fn recycle_pass_keep(rec: &Mutex<Rec>, keep: &mut Keep) {
    let mut rec = rec.lock();
    if !rec.is_poisoned() {
        rec.keep.append(keep);
    }
    rec.shared().recycle(std::mem::take(keep));
}

pub(super) fn bind_group(
    rec: &Mutex<Rec>,
    groups: &mut [BoundGroup; GROUPS],
    keep: &mut Keep,
    dirty: &mut u32,
    index: u32,
    group: Option<&DispatchBindGroup>,
    offsets: &[wgpu::DynamicOffset],
) {
    let raw = group
        .and_then(|g| g.as_custom::<super::layout::BindGroup>())
        .map(|g| &g.raw);
    if group.is_some() && raw.is_none() {
        rec.lock().shared_arc().report(
            wgpu::ErrorFilter::Validation,
            "set_bind_group: bind group does not belong to Rune's Metal backend".into(),
        );
        return;
    }
    bind_group_raw(rec, groups, keep, dirty, index, raw, offsets);
}

pub(super) fn bind_group_raw(
    rec: &Mutex<Rec>,
    groups: &mut [BoundGroup; GROUPS],
    keep: &mut Keep,
    dirty: &mut u32,
    index: u32,
    group: Option<&Arc<GroupRaw>>,
    offsets: &[wgpu::DynamicOffset],
) {
    let index = index as usize;
    if index >= GROUPS {
        super::unsupported_call!(rec.lock().shared_arc(), "bind group {index}");
        return;
    }
    let Some(group) = group else {
        groups[index].group = None;
        groups[index].offsets.clear();
        return;
    };
    if groups[index].group.as_ref().is_some_and(|bound| Arc::ptr_eq(bound, group))
        && groups[index].offsets.as_slice() == offsets
    {
        return;
    }
    for (tex, range) in &group.lazy_views {
        if let Some(lazy) = &tex.lazy_init && lazy.has_uninit() {
            let effects = lazy.step(Event::Read(*range));
            if !effects.is_empty() {
                let shared = rec.lock().shared_arc();
                shared.clear_effects(tex, effects);
            }
        }
    }
    keep.push(Arc::clone(group) as Arc<dyn std::any::Any + Send + Sync>);
    for uses in &group.texture_uses {
        keep.use_texture(uses);
    }
    groups[index].group = Some(Arc::clone(group));
    groups[index].offsets.set_slice(offsets);
    *dirty |= 1 << index;
}

pub(super) fn set_immediates(immediates: &mut Vec<u8>, dirty: &mut bool, offset: u32, data: &[u8]) {
    let at = offset as usize;
    let Some(end) = at
        .checked_add(data.len())
        .filter(|&end| end <= super::MAX_IMMEDIATE_SIZE as usize)
    else {
        return;
    };
    if immediates.len() < end {
        immediates.resize(end, 0);
    }
    immediates[at..end].copy_from_slice(data);
    *dirty = true;
}
