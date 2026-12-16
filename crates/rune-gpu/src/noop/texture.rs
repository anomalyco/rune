//! Pure-Rust lazy-allocated texture and texture-view handles for the headless `noop` GPU backend.
//!
//! Each mip level starts empty (`Vec::new()`) so large metadata-only textures allocate zero bytes;
//! reads of unallocated mips return zeroes, and the first write or copy reserves the mip via
//! `try_reserve_exact`.

use core::fmt;
use core::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use crate::types::{
    Extent3d, ImageSubresourceRange, Origin3d, TexelCopyBufferLayout, TexelCopyTextureInfo,
    TextureAspect, TextureDescriptor, TextureDimension, TextureFormat, TextureUsages,
    TextureViewDescriptor, TextureViewDimension,
};

use super::NoopDeviceInner;
use super::resources::{LiveCounter, NoopBuffer};

struct MipPlane {
    data: Vec<u8>,
}

impl MipPlane {
    fn ensure_allocated(&mut self, total: usize) -> Option<&mut [u8]> {
        if self.data.len() < total {
            self.data.try_reserve_exact(total - self.data.len()).ok()?;
            self.data.resize(total, 0u8);
        }
        Some(&mut self.data[..total])
    }
}

#[derive(Clone, Copy)]
struct MipLayout {
    block_w: u32,
    block_h: u32,
    block_bytes: usize,
    extent: Extent3d,
    row_bytes: usize,
    slice_bytes: usize,
    total_bytes: usize,
}

#[derive(Clone, Copy)]
struct Region {
    bx: usize,
    by: usize,
    z0: usize,
    copy_row_bytes: usize,
    height_blocks: usize,
    depth: usize,
}

#[derive(Clone, Copy)]
struct BufLayout {
    offset: usize,
    row_stride: usize,
    slice_stride: usize,
}

fn region(ml: MipLayout, origin: Origin3d, size: Extent3d) -> Option<Region> {
    if size.width == 0 || size.height == 0 || size.depth_or_array_layers == 0 {
        return None;
    }
    if !origin.x.is_multiple_of(ml.block_w) || !origin.y.is_multiple_of(ml.block_h) {
        return None;
    }
    let end_x = origin.x.checked_add(size.width)?;
    let end_y = origin.y.checked_add(size.height)?;
    let end_z = origin.z.checked_add(size.depth_or_array_layers)?;
    let phys_w = ml.extent.width.checked_next_multiple_of(ml.block_w)?;
    let phys_h = ml.extent.height.checked_next_multiple_of(ml.block_h)?;
    if end_x > phys_w || end_y > phys_h || end_z > ml.extent.depth_or_array_layers {
        return None;
    }
    let bx = usize::try_from(origin.x / ml.block_w).ok()?;
    let by = usize::try_from(origin.y / ml.block_h).ok()?;
    let z0 = usize::try_from(origin.z).ok()?;
    let width_blocks = usize::try_from(size.width.div_ceil(ml.block_w)).ok()?;
    let height_blocks = usize::try_from(size.height.div_ceil(ml.block_h)).ok()?;
    let depth = usize::try_from(size.depth_or_array_layers).ok()?;
    let copy_row_bytes = width_blocks.checked_mul(ml.block_bytes)?;
    if bx.checked_mul(ml.block_bytes)?.checked_add(copy_row_bytes)? > ml.row_bytes {
        return None;
    }
    Some(Region { bx, by, z0, copy_row_bytes, height_blocks, depth })
}

fn row_offset(ml: MipLayout, bx: usize, by: usize, z: usize) -> Option<usize> {
    z.checked_mul(ml.slice_bytes)?
        .checked_add(by.checked_mul(ml.row_bytes)?)?
        .checked_add(bx.checked_mul(ml.block_bytes)?)
}

fn buffer_layout(layout: TexelCopyBufferLayout, reg: Region) -> Option<BufLayout> {
    let offset = usize::try_from(layout.offset).ok()?;
    let row_stride = match layout.bytes_per_row {
        Some(bpr) => {
            let bpr = usize::try_from(bpr).ok()?;
            if bpr < reg.copy_row_bytes {
                return None;
            }
            bpr
        }
        None if reg.height_blocks == 1 && reg.depth == 1 => reg.copy_row_bytes,
        None => return None,
    };
    let rows_per_image = match layout.rows_per_image {
        Some(rpi) => {
            let rpi = usize::try_from(rpi).ok()?;
            if rpi < reg.height_blocks {
                return None;
            }
            rpi
        }
        None => reg.height_blocks,
    };
    let slice_stride = row_stride.checked_mul(rows_per_image)?;
    Some(BufLayout { offset, row_stride, slice_stride })
}

fn check_buf_len(bl: BufLayout, reg: Region, buf_len: usize) -> Option<()> {
    let last_slice = (reg.depth - 1).checked_mul(bl.slice_stride)?;
    let last_row = (reg.height_blocks - 1).checked_mul(bl.row_stride)?;
    let end = bl.offset.checked_add(last_slice)?.checked_add(last_row)?.checked_add(reg.copy_row_bytes)?;
    (end <= buf_len).then_some(())
}

fn pack_tex_rows(src: &[u8], ml: MipLayout, reg: Region) -> Option<Vec<u8>> {
    let total = reg.copy_row_bytes.checked_mul(reg.height_blocks)?.checked_mul(reg.depth)?;
    let mut out = Vec::new();
    out.try_reserve_exact(total).ok()?;
    for dz in 0..reg.depth {
        for dy in 0..reg.height_blocks {
            let off = row_offset(ml, reg.bx, reg.by + dy, reg.z0 + dz)?;
            out.extend_from_slice(src.get(off..off.checked_add(reg.copy_row_bytes)?)?);
        }
    }
    Some(out)
}

fn pack_buf_rows(src: &[u8], bl: BufLayout, reg: Region) -> Option<Vec<u8>> {
    check_buf_len(bl, reg, src.len())?;
    let total = reg.copy_row_bytes.checked_mul(reg.height_blocks)?.checked_mul(reg.depth)?;
    let mut out = Vec::new();
    out.try_reserve_exact(total).ok()?;
    for dz in 0..reg.depth {
        for dy in 0..reg.height_blocks {
            let off = bl.offset + dz * bl.slice_stride + dy * bl.row_stride;
            out.extend_from_slice(&src[off..off + reg.copy_row_bytes]);
        }
    }
    Some(out)
}

fn unpack_tex_rows(dst: &mut [u8], ml: MipLayout, reg: Region, packed: &[u8]) {
    let mut cursor = 0usize;
    for dz in 0..reg.depth {
        for dy in 0..reg.height_blocks {
            let Some(off) = row_offset(ml, reg.bx, reg.by + dy, reg.z0 + dz) else { return; };
            let Some(end) = off.checked_add(reg.copy_row_bytes) else { return; };
            let Some(dst_row) = dst.get_mut(off..end) else { return; };
            let Some(src_end) = cursor.checked_add(reg.copy_row_bytes) else { return; };
            let Some(src_row) = packed.get(cursor..src_end) else { return; };
            dst_row.copy_from_slice(src_row);
            cursor = src_end;
        }
    }
}

fn zero_tex_rows(dst: &mut [u8], ml: MipLayout, reg: Region) {
    for dz in 0..reg.depth {
        for dy in 0..reg.height_blocks {
            let Some(off) = row_offset(ml, reg.bx, reg.by + dy, reg.z0 + dz) else { return; };
            let Some(end) = off.checked_add(reg.copy_row_bytes) else { return; };
            if let Some(dst_row) = dst.get_mut(off..end) {
                dst_row.fill(0);
            }
        }
    }
}

struct TextureInner {
    device: Arc<NoopDeviceInner>,
    size: Extent3d,
    mip_level_count: u32,
    sample_count: u32,
    dimension: TextureDimension,
    format: TextureFormat,
    usage: TextureUsages,
    mips: Vec<Mutex<MipPlane>>,
    _live: LiveCounter,
}

/// Headless noop texture handle storing full descriptor metadata and lazy per-mip texel bytes.
#[derive(Clone)]
pub struct NoopTexture {
    inner: Arc<TextureInner>,
}

impl PartialEq for NoopTexture {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}
impl Eq for NoopTexture {}

impl fmt::Debug for NoopTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoopTexture")
            .field("size", &self.inner.size)
            .field("format", &self.inner.format)
            .finish()
    }
}

impl NoopTexture {
    pub(crate) fn new(
        device: &Arc<NoopDeviceInner>,
        desc: &TextureDescriptor<crate::types::Label<'_>, &[TextureFormat]>,
    ) -> Self {
        let mip_level_count = desc.mip_level_count.max(1);
        let mips = if desc.format.block_copy_size(None).is_some() {
            (0..mip_level_count.min(32))
                .map(|_| Mutex::new(MipPlane { data: Vec::new() }))
                .collect()
        } else {
            Vec::new()
        };
        Self {
            inner: Arc::new(TextureInner {
                device: Arc::clone(device),
                size: desc.size,
                mip_level_count,
                sample_count: desc.sample_count.max(1),
                dimension: desc.dimension,
                format: desc.format,
                usage: desc.usage,
                mips,
                _live: LiveCounter::new(&device.counters.textures),
            }),
        }
    }

    fn mip_layout(&self, mip: u32) -> Option<MipLayout> {
        if mip >= self.inner.mip_level_count || mip >= 32 {
            return None;
        }
        let block_bytes = usize::try_from(self.inner.format.block_copy_size(None)?).ok()?;
        let (block_w, block_h) = self.inner.format.block_dimensions();
        if block_w == 0 || block_h == 0 || block_bytes == 0 {
            return None;
        }
        let extent = self.inner.size.mip_level_size(mip, self.inner.dimension);
        let width_blocks = usize::try_from(extent.width.div_ceil(block_w)).ok()?;
        let height_blocks = usize::try_from(extent.height.div_ceil(block_h)).ok()?;
        let depth = usize::try_from(extent.depth_or_array_layers).ok()?;
        let row_bytes = width_blocks.checked_mul(block_bytes)?;
        let slice_bytes = row_bytes.checked_mul(height_blocks)?;
        let total_bytes = slice_bytes.checked_mul(depth)?;
        Some(MipLayout { block_w, block_h, block_bytes, extent, row_bytes, slice_bytes, total_bytes })
    }

    pub(crate) fn write_texels(
        &self,
        mip: u32,
        origin: Origin3d,
        data: &[u8],
        layout: TexelCopyBufferLayout,
        size: Extent3d,
    ) {
        let Some(ml) = self.mip_layout(mip) else { return; };
        let Some(reg) = region(ml, origin, size) else { return; };
        let Some(bl) = buffer_layout(layout, reg) else { return; };
        if check_buf_len(bl, reg, data.len()).is_none() {
            return;
        }
        let Some(slot) = self.inner.mips.get(mip as usize) else { return; };
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        let Some(dst) = guard.ensure_allocated(ml.total_bytes) else { return; };
        for dz in 0..reg.depth {
            for dy in 0..reg.height_blocks {
                let src_off = bl.offset + dz * bl.slice_stride + dy * bl.row_stride;
                let Some(dst_off) = row_offset(ml, reg.bx, reg.by + dy, reg.z0 + dz) else { return; };
                let Some(dst_end) = dst_off.checked_add(reg.copy_row_bytes) else { return; };
                if let Some(dst_row) = dst.get_mut(dst_off..dst_end) {
                    dst_row.copy_from_slice(&data[src_off..src_off + reg.copy_row_bytes]);
                }
            }
        }
    }

    pub(crate) fn copy_from_buffer(
        &self,
        src: &NoopBuffer,
        layout: TexelCopyBufferLayout,
        mip: u32,
        origin: Origin3d,
        size: Extent3d,
    ) {
        if !src.inner.valid.load(Ordering::Acquire) || src.inner.destroyed.load(Ordering::Acquire) {
            return;
        }
        let Some(ml) = self.mip_layout(mip) else { return; };
        let Some(reg) = region(ml, origin, size) else { return; };
        let Some(bl) = buffer_layout(layout, reg) else { return; };
        let packed = {
            let guard = src.inner.data.lock().unwrap_or_else(|e| e.into_inner());
            pack_buf_rows(&guard, bl, reg)
        };
        let Some(packed) = packed else { return; };
        let Some(slot) = self.inner.mips.get(mip as usize) else { return; };
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        let Some(dst) = guard.ensure_allocated(ml.total_bytes) else { return; };
        unpack_tex_rows(dst, ml, reg, &packed);
    }

    pub(crate) fn copy_to_buffer(
        &self,
        mip: u32,
        origin: Origin3d,
        dst: &NoopBuffer,
        layout: TexelCopyBufferLayout,
        size: Extent3d,
    ) {
        if !dst.inner.valid.load(Ordering::Acquire) || dst.inner.destroyed.load(Ordering::Acquire) {
            return;
        }
        let Some(ml) = self.mip_layout(mip) else { return; };
        let Some(reg) = region(ml, origin, size) else { return; };
        let Some(bl) = buffer_layout(layout, reg) else { return; };
        let Some(slot) = self.inner.mips.get(mip as usize) else { return; };
        let snapshot = {
            let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if guard.data.is_empty() {
                None
            } else {
                let Some(packed) = pack_tex_rows(&guard.data, ml, reg) else { return; };
                Some(packed)
            }
        };
        let mut dst_guard = dst.inner.data.lock().unwrap_or_else(|e| e.into_inner());
        if dst.inner.destroyed.load(Ordering::Acquire)
            || check_buf_len(bl, reg, dst_guard.len()).is_none()
        {
            return;
        }
        let mut cursor = 0usize;
        for dz in 0..reg.depth {
            for dy in 0..reg.height_blocks {
                let off = bl.offset + dz * bl.slice_stride + dy * bl.row_stride;
                let dst_row = &mut dst_guard[off..off + reg.copy_row_bytes];
                match &snapshot {
                    Some(packed) => {
                        dst_row.copy_from_slice(&packed[cursor..cursor + reg.copy_row_bytes]);
                        cursor += reg.copy_row_bytes;
                    }
                    None => dst_row.fill(0),
                }
            }
        }
    }

    pub(crate) fn copy_to_texture(
        &self,
        src_mip: u32,
        src_origin: Origin3d,
        dst: &Self,
        dst_mip: u32,
        dst_origin: Origin3d,
        size: Extent3d,
    ) {
        let Some(sml) = self.mip_layout(src_mip) else { return; };
        let Some(dml) = dst.mip_layout(dst_mip) else { return; };
        let Some(sreg) = region(sml, src_origin, size) else { return; };
        let Some(dreg) = region(dml, dst_origin, size) else { return; };
        if sreg.copy_row_bytes != dreg.copy_row_bytes
            || sreg.height_blocks != dreg.height_blocks
            || sreg.depth != dreg.depth
        {
            return;
        }
        let Some(src_slot) = self.inner.mips.get(src_mip as usize) else { return; };
        let Some(dst_slot) = dst.inner.mips.get(dst_mip as usize) else { return; };
        // Snapshot before locking destination so self-copies (including overlapping regions) and
        // opposite-direction concurrent copies never deadlock or clobber unread source rows.
        let snapshot = {
            let guard = src_slot.lock().unwrap_or_else(|e| e.into_inner());
            if guard.data.is_empty() {
                None
            } else {
                let Some(packed) = pack_tex_rows(&guard.data, sml, sreg) else { return; };
                Some(packed)
            }
        };
        let mut dst_guard = dst_slot.lock().unwrap_or_else(|e| e.into_inner());
        match snapshot {
            Some(packed) => {
                let Some(dst_bytes) = dst_guard.ensure_allocated(dml.total_bytes) else { return; };
                unpack_tex_rows(dst_bytes, dml, dreg, &packed);
            }
            None if !dst_guard.data.is_empty() => zero_tex_rows(&mut dst_guard.data, dml, dreg),
            None => {}
        }
    }

    pub(crate) fn clear_subresources(&self, range: &ImageSubresourceRange) {
        let mips = range.mip_range(self.inner.mip_level_count);
        let mip_end = mips.end.min(self.inner.mips.len() as u32);
        for mip in mips.start..mip_end {
            let Some(ml) = self.mip_layout(mip) else { continue; };
            let Some(slot) = self.inner.mips.get(mip as usize) else { continue; };
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if guard.data.is_empty() {
                continue;
            }
            if self.inner.dimension == TextureDimension::D3 {
                guard.data.fill(0);
                continue;
            }
            let layers = range.layer_range(ml.extent.depth_or_array_layers);
            let layer_end = layers.end.min(ml.extent.depth_or_array_layers);
            if layers.start == 0 && layer_end == ml.extent.depth_or_array_layers {
                guard.data.fill(0);
                continue;
            }
            for layer in layers.start..layer_end {
                let Some(off) = (layer as usize).checked_mul(ml.slice_bytes) else { break; };
                let Some(end) = off.checked_add(ml.slice_bytes) else { break; };
                if let Some(slice) = guard.data.get_mut(off..end) {
                    slice.fill(0);
                }
            }
        }
    }

    #[inline] #[must_use] pub fn size(&self) -> Extent3d { self.inner.size }
    #[inline] #[must_use] pub fn width(&self) -> u32 { self.inner.size.width }
    #[inline] #[must_use] pub fn height(&self) -> u32 { self.inner.size.height }
    #[inline] #[must_use] pub fn depth_or_array_layers(&self) -> u32 { self.inner.size.depth_or_array_layers }
    #[inline] #[must_use] pub fn mip_level_count(&self) -> u32 { self.inner.mip_level_count }
    #[inline] #[must_use] pub fn sample_count(&self) -> u32 { self.inner.sample_count }
    #[inline] #[must_use] pub fn dimension(&self) -> TextureDimension { self.inner.dimension }
    #[inline] #[must_use] pub fn format(&self) -> TextureFormat { self.inner.format }
    #[inline] #[must_use] pub fn usage(&self) -> TextureUsages { self.inner.usage }

    #[must_use]
    pub fn as_image_copy(&self) -> TexelCopyTextureInfo<&Self> {
        TexelCopyTextureInfo {
            texture: self,
            mip_level: 0,
            origin: Origin3d::ZERO,
            aspect: TextureAspect::All,
        }
    }

    #[must_use]
    pub fn create_view(&self, desc: &TextureViewDescriptor<crate::types::Label<'_>>) -> NoopTextureView {
        let format = desc.format.unwrap_or(self.inner.format);
        let dimension = desc.dimension.unwrap_or(match self.inner.dimension {
            TextureDimension::D1 => TextureViewDimension::D1,
            TextureDimension::D2 if self.inner.size.depth_or_array_layers > 1 => {
                TextureViewDimension::D2Array
            }
            TextureDimension::D2 => TextureViewDimension::D2,
            TextureDimension::D3 => TextureViewDimension::D3,
        });
        NoopTextureView {
            texture: self.clone(),
            _inner: Arc::new(TextureViewInner {
                _format: format,
                _dimension: dimension,
                _live: LiveCounter::new(&self.inner.device.counters.texture_views),
            }),
        }
    }

    pub fn destroy(&self) {}
}

struct TextureViewInner {
    _format: TextureFormat,
    _dimension: TextureViewDimension,
    _live: LiveCounter,
}

#[derive(Clone)]
pub struct NoopTextureView {
    texture: NoopTexture,
    _inner: Arc<TextureViewInner>,
}

impl PartialEq for NoopTextureView {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self._inner, &other._inner)
    }
}
impl Eq for NoopTextureView {}

impl NoopTextureView {
    #[inline]
    #[must_use]
    pub fn texture(&self) -> &NoopTexture {
        &self.texture
    }
}

impl fmt::Debug for NoopTextureView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NoopTextureView")
    }
}
