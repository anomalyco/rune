//! Per-pass WebGPU state deduplication caches for pipelines, bind groups (including inline dynamic
//! offsets), vertex/index buffers, and scissor rectangles.

#![forbid(unsafe_code)]

use std::rc::Rc;

use crate::types::IndexFormat;

/// Number of bind-group and vertex-buffer slots tracked per pass (`0..CACHED_SLOTS`).
pub(crate) const CACHED_SLOTS: usize = 4;

/// Maximum number of dynamic `u32` offsets compared inline per cached bind-group slot.
pub(crate) const MAX_CACHED_OFFSETS: usize = 4;

const _: () = assert!(MAX_CACHED_OFFSETS < u8::MAX as usize);

/// Outcome of probing a cached bind-group slot against `(group, dynamic_offsets)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BgProbe {
    /// Identical `Rc` bind group and identical dynamic offsets; skip retention and JS call.
    Hit,
    /// Identical `Rc` bind group already retained in this pass, with new or uncached offsets
    /// (`> MAX_CACHED_OFFSETS`); skip `retain_bind_group` and forward `setBindGroup`.
    SameGroupNewOffsets,
    /// Empty/out-of-range slot, `None` unbind, or distinct `Rc` allocation; retain and forward.
    Miss,
}

struct CachedBindGroup<G> {
    group: Rc<G>,
    offsets: [u32; MAX_CACHED_OFFSETS],
    /// Active length in `offsets`, or `u8::MAX` when more than `MAX_CACHED_OFFSETS` offsets were
    /// supplied (retains `group` for `SameGroupNewOffsets` while never returning `Hit`).
    offsets_len: u8,
}

impl<G> CachedBindGroup<G> {
    #[inline]
    fn set_offsets(&mut self, offsets: &[u32]) {
        if let Some(dst) = self.offsets.get_mut(..offsets.len()) {
            dst.copy_from_slice(offsets);
            self.offsets_len = offsets.len() as u8;
        } else {
            self.offsets_len = u8::MAX;
        }
    }
}

// Retains `Rc` handles so allocator reuse cannot ABA-alias an active pass slot; `reset()` drops all.
pub(crate) struct ComputePassCache<P, G> {
    pipeline: Option<Rc<P>>,
    bg: [Option<CachedBindGroup<G>>; CACHED_SLOTS],
}

impl<P, G> Default for ComputePassCache<P, G> {
    fn default() -> Self {
        Self { pipeline: None, bg: [const { None }; CACHED_SLOTS] }
    }
}

impl<P, G> ComputePassCache<P, G> {
    #[inline]
    pub(crate) fn reset(&mut self) { *self = Self::default(); }

    #[inline]
    pub(crate) fn same_pipeline(&self, p: &Rc<P>) -> bool {
        self.pipeline.as_ref().is_some_and(|c| Rc::ptr_eq(c, p))
    }

    #[inline]
    pub(crate) fn set_pipeline(&mut self, p: &Rc<P>) { self.pipeline = Some(Rc::clone(p)); }

    #[inline]
    pub(crate) fn probe_bg(&self, slot: u32, g: Option<&Rc<G>>, offsets: &[u32]) -> BgProbe {
        let (Some(g), Some(cached)) = (g, self.bg.get(slot as usize).and_then(Option::as_ref)) else {
            return BgProbe::Miss;
        };
        if !Rc::ptr_eq(&cached.group, g) { return BgProbe::Miss; }
        if cached.offsets.get(..usize::from(cached.offsets_len)) == Some(offsets) {
            BgProbe::Hit
        } else {
            BgProbe::SameGroupNewOffsets
        }
    }

    #[inline]
    pub(crate) fn set_bg(&mut self, slot: u32, g: Option<&Rc<G>>, offsets: &[u32]) {
        let Some(entry) = self.bg.get_mut(slot as usize) else { return; };
        match g {
            None => *entry = None,
            Some(g) => {
                if let Some(cached) = entry.as_mut() {
                    if Rc::ptr_eq(&cached.group, g) {
                        cached.set_offsets(offsets);
                        return;
                    }
                }
                let mut cached = CachedBindGroup {
                    group: Rc::clone(g),
                    offsets: [0; MAX_CACHED_OFFSETS],
                    offsets_len: 0,
                };
                cached.set_offsets(offsets);
                *entry = Some(cached);
            }
        }
    }
}

pub(crate) struct RenderPassCache<P, G, B> {
    pub(crate) common: ComputePassCache<P, G>,
    vb: [Option<(Rc<B>, u64, u64)>; CACHED_SLOTS],
    ib: Option<(Rc<B>, IndexFormat, u64, u64)>,
    pub(crate) scissor: Option<(u32, u32, u32, u32)>,
}

impl<P, G, B> Default for RenderPassCache<P, G, B> {
    fn default() -> Self {
        Self { common: ComputePassCache::default(), vb: [const { None }; CACHED_SLOTS], ib: None, scissor: None }
    }
}

impl<P, G, B> RenderPassCache<P, G, B> {
    #[inline]
    pub(crate) fn reset(&mut self) { *self = Self::default(); }

    #[inline]
    pub(crate) fn same_vb(&self, s: u32, b: &Rc<B>, off: u64, len: u64) -> bool {
        self.vb.get(s as usize).and_then(Option::as_ref).is_some_and(|(c, o, l)| *o == off && *l == len && Rc::ptr_eq(c, b))
    }

    #[inline]
    pub(crate) fn set_vb(&mut self, s: u32, b: &Rc<B>, off: u64, len: u64) {
        if let Some(e) = self.vb.get_mut(s as usize) { *e = Some((Rc::clone(b), off, len)); }
    }

    #[inline]
    pub(crate) fn same_ib(&self, b: &Rc<B>, fmt: IndexFormat, off: u64, len: u64) -> bool {
        self.ib.as_ref().is_some_and(|(c, f, o, l)| *f == fmt && *o == off && *l == len && Rc::ptr_eq(c, b))
    }

    #[inline]
    pub(crate) fn set_ib(&mut self, b: &Rc<B>, fmt: IndexFormat, off: u64, len: u64) {
        self.ib = Some((Rc::clone(b), fmt, off, len));
    }
}
