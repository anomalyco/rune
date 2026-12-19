//! Pure-Rust lazy-allocated texture and texture-view handles for the headless `noop` GPU backend.
//!
//! Each mip level starts empty (`Vec::new()`) so large metadata-only textures allocate zero bytes;
//! reads of unallocated mips return zeroes, and the first write or copy reserves the mip via
//! `try_reserve_exact`, reporting any `OutOfMemory` error after releasing the mip lock.

use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::types::{
    Extent3d, ImageSubresourceRange, Origin3d, TexelCopyBufferLayout, TexelCopyTextureInfo,
    TextureAspect, TextureDescriptor, TextureDimension, TextureFormat, TextureUsages,
    TextureViewDescriptor, TextureViewDimension,
};

use super::NoopDeviceInner;
use super::resources::{LiveCounter, NoopBuffer};

pub(super) enum CopyError {
    Empty,
    Skip,
    Validation(&'static str),
    Oom(String),
}

pub(super) fn report_copy_error(device: &NoopDeviceInner, op: &str, err: CopyError) {
    match err {
        CopyError::Empty | CopyError::Skip => {}
        CopyError::Validation(msg) => device.hub.report_validation(format!("NoopTexture::{op}: {msg}")),
        CopyError::Oom(msg) => device.hub.report_oom(format!("NoopTexture::{op}: {msg}")),
    }
}

struct MipPlane {
    data: Vec<u8>,
}

impl MipPlane {
    fn ensure_allocated(&mut self, total: usize) -> Result<&mut [u8], usize> {
        if self.data.len() < total {
            self.data.try_reserve_exact(total - self.data.len()).map_err(|_| total)?;
            self.data.resize(total, 0u8);
        }
        Ok(&mut self.data[..total])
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

fn region(ml: MipLayout, origin: Origin3d, size: Extent3d) -> Result<Region, CopyError> {
    if !origin.x.is_multiple_of(ml.block_w) || !origin.y.is_multiple_of(ml.block_h) {
        return Err(CopyError::Validation("copy origin must be aligned to format block dimensions"));
    }
    if !size.width.is_multiple_of(ml.block_w) || !size.height.is_multiple_of(ml.block_h) {
        return Err(CopyError::Validation("copy size must be aligned to format block dimensions"));
    }
    if size.width == 0 || size.height == 0 || size.depth_or_array_layers == 0 {
        return Err(CopyError::Empty);
    }
    let end_x = origin.x.checked_add(size.width).ok_or(CopyError::Skip)?;
    let end_y = origin.y.checked_add(size.height).ok_or(CopyError::Skip)?;
    let end_z = origin.z.checked_add(size.depth_or_array_layers).ok_or(CopyError::Skip)?;
    let phys_w = ml.extent.width.checked_next_multiple_of(ml.block_w).ok_or(CopyError::Skip)?;
    let phys_h = ml.extent.height.checked_next_multiple_of(ml.block_h).ok_or(CopyError::Skip)?;
    if end_x > phys_w || end_y > phys_h || end_z > ml.extent.depth_or_array_layers {
        return Err(CopyError::Skip);
    }
    let bx = usize::try_from(origin.x / ml.block_w).map_err(|_| CopyError::Skip)?;
    let by = usize::try_from(origin.y / ml.block_h).map_err(|_| CopyError::Skip)?;
    let z0 = usize::try_from(origin.z).map_err(|_| CopyError::Skip)?;
    let width_blocks = usize::try_from(size.width / ml.block_w).map_err(|_| CopyError::Skip)?;
    let height_blocks = usize::try_from(size.height / ml.block_h).map_err(|_| CopyError::Skip)?;
    let depth = usize::try_from(size.depth_or_array_layers).map_err(|_| CopyError::Skip)?;
    let copy_row_bytes = width_blocks.checked_mul(ml.block_bytes).ok_or(CopyError::Skip)?;
    let row_end = bx
        .checked_mul(ml.block_bytes)
        .and_then(|o| o.checked_add(copy_row_bytes))
        .ok_or(CopyError::Skip)?;
    if row_end > ml.row_bytes {
        return Err(CopyError::Skip);
    }
    Ok(Region { bx, by, z0, copy_row_bytes, height_blocks, depth })
}

fn row_offset(ml: MipLayout, bx: usize, by: usize, z: usize) -> Option<usize> {
    z.checked_mul(ml.slice_bytes)?
        .checked_add(by.checked_mul(ml.row_bytes)?)?
        .checked_add(bx.checked_mul(ml.block_bytes)?)
}

fn buffer_layout(layout: TexelCopyBufferLayout, reg: Region) -> Result<BufLayout, CopyError> {
    let offset = usize::try_from(layout.offset).map_err(|_| CopyError::Skip)?;
    let row_stride = match layout.bytes_per_row {
        Some(bpr) => {
            let bpr = usize::try_from(bpr).map_err(|_| CopyError::Skip)?;
            if bpr < reg.copy_row_bytes {
                return Err(CopyError::Validation(
                    "bytes_per_row is smaller than the copied row width",
                ));
            }
            bpr
        }
        None if reg.height_blocks == 1 && reg.depth == 1 => reg.copy_row_bytes,
        None => {
            return Err(CopyError::Validation(
                "bytes_per_row is required when copying multiple rows or images",
            ));
        }
    };
    let rows_per_image = match layout.rows_per_image {
        Some(rpi) => {
            let rpi = usize::try_from(rpi).map_err(|_| CopyError::Skip)?;
            if rpi < reg.height_blocks {
                return Err(CopyError::Validation(
                    "rows_per_image is smaller than the copied image height in blocks",
                ));
            }
            rpi
        }
        None if reg.depth == 1 => reg.height_blocks,
        None => {
            return Err(CopyError::Validation(
                "rows_per_image is required when copying multiple layers or depth slices",
            ));
        }
    };
    let slice_stride = row_stride.checked_mul(rows_per_image).ok_or(CopyError::Skip)?;
    Ok(BufLayout { offset, row_stride, slice_stride })
}

fn check_buf_len(bl: BufLayout, reg: Region, buf_len: usize) -> Option<()> {
    let last_slice = (reg.depth - 1).checked_mul(bl.slice_stride)?;
    let last_row = (reg.height_blocks - 1).checked_mul(bl.row_stride)?;
    let end = bl.offset.checked_add(last_slice)?.checked_add(last_row)?.checked_add(reg.copy_row_bytes)?;
    (end <= buf_len).then_some(())
}

fn alloc_staging_vec(reg: Region) -> Result<Vec<u8>, CopyError> {
    let total = reg
        .copy_row_bytes
        .checked_mul(reg.height_blocks)
        .and_then(|n| n.checked_mul(reg.depth))
        .ok_or_else(|| CopyError::Oom("staging copy size exceeds host address space".to_owned()))?;
    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| CopyError::Oom(format!("failed to allocate {total}-byte copy staging buffer")))?;
    Ok(out)
}

fn pack_tex_rows(src: &[u8], ml: MipLayout, reg: Region) -> Result<Vec<u8>, CopyError> {
    let mut out = alloc_staging_vec(reg)?;
    for dz in 0..reg.depth {
        for dy in 0..reg.height_blocks {
            let off = row_offset(ml, reg.bx, reg.by + dy, reg.z0 + dz).ok_or(CopyError::Skip)?;
            let end = off.checked_add(reg.copy_row_bytes).ok_or(CopyError::Skip)?;
            out.extend_from_slice(src.get(off..end).ok_or(CopyError::Skip)?);
        }
    }
    Ok(out)
}

fn pack_buf_rows(src: &[u8], bl: BufLayout, reg: Region) -> Result<Vec<u8>, CopyError> {
    check_buf_len(bl, reg, src.len()).ok_or(CopyError::Skip)?;
    let mut out = alloc_staging_vec(reg)?;
    for dz in 0..reg.depth {
        for dy in 0..reg.height_blocks {
            let off = bl.offset + dz * bl.slice_stride + dy * bl.row_stride;
            out.extend_from_slice(&src[off..off + reg.copy_row_bytes]);
        }
    }
    Ok(out)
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

fn mip_oom(bytes: usize) -> CopyError {
    CopyError::Oom(format!("failed to allocate {bytes}-byte mip plane"))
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
    destroyed: AtomicBool,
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
                destroyed: AtomicBool::new(false),
                _live: LiveCounter::new(&device.counters.textures),
            }),
        }
    }

    fn mip_layout(&self, mip: u32) -> Result<MipLayout, CopyError> {
        if self.inner.destroyed.load(Ordering::Acquire)
            || mip >= self.inner.mip_level_count
            || mip >= 32
        {
            return Err(CopyError::Skip);
        }
        let block_bytes = usize::try_from(self.inner.format.block_copy_size(None).ok_or(CopyError::Skip)?)
            .map_err(|_| CopyError::Skip)?;
        let (block_w, block_h) = self.inner.format.block_dimensions();
        if block_w == 0 || block_h == 0 || block_bytes == 0 {
            return Err(CopyError::Skip);
        }
        let extent = self.inner.size.mip_level_size(mip, self.inner.dimension);
        let overflow = || CopyError::Oom("mip plane size exceeds host address space".to_owned());
        let width_blocks = usize::try_from(extent.width.div_ceil(block_w)).map_err(|_| overflow())?;
        let height_blocks = usize::try_from(extent.height.div_ceil(block_h)).map_err(|_| overflow())?;
        let depth = usize::try_from(extent.depth_or_array_layers).map_err(|_| overflow())?;
        let row_bytes = width_blocks.checked_mul(block_bytes).ok_or_else(overflow)?;
        let slice_bytes = row_bytes.checked_mul(height_blocks).ok_or_else(overflow)?;
        let total_bytes = slice_bytes.checked_mul(depth).ok_or_else(overflow)?;
        Ok(MipLayout { block_w, block_h, block_bytes, extent, row_bytes, slice_bytes, total_bytes })
    }

    fn write_texels_inner(
        &self,
        mip: u32,
        origin: Origin3d,
        data: &[u8],
        layout: TexelCopyBufferLayout,
        size: Extent3d,
    ) -> Result<(), CopyError> {
        let ml = self.mip_layout(mip)?;
        let reg = region(ml, origin, size)?;
        let bl = buffer_layout(layout, reg)?;
        check_buf_len(bl, reg, data.len()).ok_or(CopyError::Skip)?;
        let slot = self.inner.mips.get(mip as usize).ok_or(CopyError::Skip)?;
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if self.inner.destroyed.load(Ordering::Acquire) {
            return Err(CopyError::Skip);
        }
        let dst = guard.ensure_allocated(ml.total_bytes).map_err(mip_oom)?;
        for dz in 0..reg.depth {
            for dy in 0..reg.height_blocks {
                let src_off = bl.offset + dz * bl.slice_stride + dy * bl.row_stride;
                let dst_off = row_offset(ml, reg.bx, reg.by + dy, reg.z0 + dz).ok_or(CopyError::Skip)?;
                let dst_end = dst_off.checked_add(reg.copy_row_bytes).ok_or(CopyError::Skip)?;
                if let Some(dst_row) = dst.get_mut(dst_off..dst_end) {
                    dst_row.copy_from_slice(&data[src_off..src_off + reg.copy_row_bytes]);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn write_texels(
        &self,
        mip: u32,
        origin: Origin3d,
        data: &[u8],
        layout: TexelCopyBufferLayout,
        size: Extent3d,
    ) {
        if let Err(err) = self.write_texels_inner(mip, origin, data, layout, size) {
            report_copy_error(&self.inner.device, "write_texture", err);
        }
    }

    pub(super) fn copy_from_buffer(
        &self,
        src: &NoopBuffer,
        layout: TexelCopyBufferLayout,
        mip: u32,
        origin: Origin3d,
        size: Extent3d,
    ) -> Result<(), CopyError> {
        if !src.inner.valid.load(Ordering::Acquire) || src.inner.destroyed.load(Ordering::Acquire) {
            return Err(CopyError::Skip);
        }
        let ml = self.mip_layout(mip)?;
        let reg = region(ml, origin, size)?;
        let bl = buffer_layout(layout, reg)?;
        let packed = {
            let guard = src.inner.data.lock().unwrap_or_else(|e| e.into_inner());
            if src.inner.destroyed.load(Ordering::Acquire) {
                Err(CopyError::Skip)
            } else {
                pack_buf_rows(&guard, bl, reg)
            }
        }?;
        let slot = self.inner.mips.get(mip as usize).ok_or(CopyError::Skip)?;
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if self.inner.destroyed.load(Ordering::Acquire) {
            return Err(CopyError::Skip);
        }
        let dst = guard.ensure_allocated(ml.total_bytes).map_err(mip_oom)?;
        unpack_tex_rows(dst, ml, reg, &packed);
        Ok(())
    }

    pub(super) fn copy_to_buffer(
        &self,
        mip: u32,
        origin: Origin3d,
        dst: &NoopBuffer,
        layout: TexelCopyBufferLayout,
        size: Extent3d,
    ) -> Result<(), CopyError> {
        if !dst.inner.valid.load(Ordering::Acquire) || dst.inner.destroyed.load(Ordering::Acquire) {
            return Err(CopyError::Skip);
        }
        let ml = self.mip_layout(mip)?;
        let reg = region(ml, origin, size)?;
        let bl = buffer_layout(layout, reg)?;
        let slot = self.inner.mips.get(mip as usize).ok_or(CopyError::Skip)?;
        let snapshot = {
            let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if self.inner.destroyed.load(Ordering::Acquire) {
                Err(CopyError::Skip)
            } else if guard.data.is_empty() {
                Ok(None)
            } else {
                pack_tex_rows(&guard.data, ml, reg).map(Some)
            }
        }?;
        let mut dst_guard = dst.inner.data.lock().unwrap_or_else(|e| e.into_inner());
        if dst.inner.destroyed.load(Ordering::Acquire)
            || check_buf_len(bl, reg, dst_guard.len()).is_none()
        {
            return Err(CopyError::Skip);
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
        Ok(())
    }

    pub(super) fn copy_to_texture(
        &self,
        src_mip: u32,
        src_origin: Origin3d,
        dst: &Self,
        dst_mip: u32,
        dst_origin: Origin3d,
        size: Extent3d,
    ) -> Result<(), CopyError> {
        let sml = self.mip_layout(src_mip)?;
        let dml = dst.mip_layout(dst_mip)?;
        let sreg = region(sml, src_origin, size)?;
        let dreg = region(dml, dst_origin, size)?;
        if sreg.copy_row_bytes != dreg.copy_row_bytes
            || sreg.height_blocks != dreg.height_blocks
            || sreg.depth != dreg.depth
        {
            return Err(CopyError::Skip);
        }
        let src_slot = self.inner.mips.get(src_mip as usize).ok_or(CopyError::Skip)?;
        let dst_slot = dst.inner.mips.get(dst_mip as usize).ok_or(CopyError::Skip)?;
        // Snapshot before locking destination so self-copies (including overlapping regions) and
        // opposite-direction concurrent copies never deadlock or clobber unread source rows.
        let snapshot = {
            let guard = src_slot.lock().unwrap_or_else(|e| e.into_inner());
            if self.inner.destroyed.load(Ordering::Acquire) {
                Err(CopyError::Skip)
            } else if guard.data.is_empty() {
                Ok(None)
            } else {
                pack_tex_rows(&guard.data, sml, sreg).map(Some)
            }
        }?;
        let mut dst_guard = dst_slot.lock().unwrap_or_else(|e| e.into_inner());
        if dst.inner.destroyed.load(Ordering::Acquire) {
            return Err(CopyError::Skip);
        }
        match snapshot {
            Some(packed) => {
                let dst_bytes = dst_guard.ensure_allocated(dml.total_bytes).map_err(mip_oom)?;
                unpack_tex_rows(dst_bytes, dml, dreg, &packed);
            }
            None if !dst_guard.data.is_empty() => zero_tex_rows(&mut dst_guard.data, dml, dreg),
            None => {}
        }
        Ok(())
    }

    pub(crate) fn clear_subresources(&self, range: &ImageSubresourceRange) {
        if self.inner.destroyed.load(Ordering::Acquire) {
            return;
        }
        let mips = range.mip_range(self.inner.mip_level_count);
        let mip_end = mips.end.min(self.inner.mips.len() as u32);
        for mip in mips.start..mip_end {
            let Ok(ml) = self.mip_layout(mip) else { continue; };
            let Some(slot) = self.inner.mips.get(mip as usize) else { continue; };
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if self.inner.destroyed.load(Ordering::Acquire) || guard.data.is_empty() {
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

    pub fn destroy(&self) {
        self.inner.destroyed.store(true, Ordering::Release);
        for slot in &self.inner.mips {
            slot.lock().unwrap_or_else(|e| e.into_inner()).data = Vec::new();
        }
    }

    #[cfg(test)]
    pub(crate) fn allocated_mip_capacity(&self) -> usize {
        self.inner
            .mips
            .iter()
            .map(|slot| slot.lock().unwrap_or_else(|e| e.into_inner()).data.capacity())
            .sum()
    }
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
    pub(crate) fn format(&self) -> TextureFormat {
        self._inner._format
    }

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
