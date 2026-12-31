//! Zero-copy CPU-mapped video frames (`MappedByteFrame`) that keep an external read-only buffer
//! (such as a `GST_MAP_READ` GStreamer sample) alive until Rune finishes uploading or replaces it.

#![forbid(unsafe_code)]

use super::types::{
    ByteFrame, ColorInfo, Format, Frame, Orient, Source, checked_strided_plane_len,
    validate_orient,
};
use super::{NativeSurface, gpu_frame};
use std::num::NonZeroUsize;
use std::sync::Arc;

/// Immutable, thread-safe read-only byte backing owned by a [`MappedByteFrame`].
///
/// Implementors must return the same byte slice address and length for the lifetime of `self`.
/// `Drop` may run on any thread once the last internal handle to the published frame is released
/// (never while holding the [`NativeSurface`] mailbox lock).
pub trait MappedBytes: Send + Sync {
    /// Returns the full read-only mapped buffer covering every plane of the frame.
    fn as_bytes(&self) -> &[u8];
}

/// Byte offset and row stride (in bytes) of one plane inside a [`MappedBytes`] backing buffer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MappedPlane {
    /// Byte offset of row 0 from the start of [`MappedBytes::as_bytes`].
    pub offset: usize,
    /// Distance in bytes between consecutive rows (`>= width * bytes_per_element`).
    pub stride: usize,
}

/// CPU-readable single-plane or biplanar 4:2:0 video frame borrowing directly from an owned
/// [`MappedBytes`] backing buffer with explicit per-plane offsets and row strides.
///
/// Unlike [`ByteFrame`], `MappedByteFrame` avoids copying decoded frames into tightly packed
/// `Vec<u8>` planes before GPU upload; the renderer uploads directly from each plane's strided
/// slice and drops `backing` once the frame is replaced, cleared, or its last handle drops.
pub struct MappedByteFrame {
    width: u32,
    height: u32,
    format: Format,
    color: ColorInfo,
    planes: [MappedPlane; 2],
    plane_lens: [usize; 2],
    backing: Arc<dyn MappedBytes>,
}

impl MappedByteFrame {
    /// Validates dimensions, format parity, strides, and plane bounds against `backing`, returning
    /// a frame ready for [`NativeSurface::push_mapped_bytes`].
    ///
    /// For single-plane packed formats, `planes[1]` is ignored. For biplanar 4:2:0 formats
    /// (`NV12` / `P010`), `planes[0]` is luma (`Y`) and `planes[1]` is interleaved chroma (`CbCr`).
    pub fn new(
        width: u32,
        height: u32,
        format: Format,
        color: ColorInfo,
        planes: [MappedPlane; 2],
        backing: Arc<dyn MappedBytes>,
    ) -> Result<Self, String> {
        let plane_lens =
            validate_mapped_planes(width, height, format, planes, backing.as_bytes().len())?;
        Ok(Self {
            width,
            height,
            format,
            color,
            planes,
            plane_lens,
            backing,
        })
    }

    #[inline]
    pub(crate) fn as_planes_ref(&self) -> BytePlanesRef<'_> {
        let data = self.backing.as_bytes();
        let p0 = &data[self.planes[0].offset..self.planes[0].offset + self.plane_lens[0]];
        let p1 = if self.plane_lens[1] == 0 {
            &[]
        } else {
            &data[self.planes[1].offset..self.planes[1].offset + self.plane_lens[1]]
        };
        BytePlanesRef {
            width: self.width,
            height: self.height,
            format: self.format,
            planes: [p0, p1],
            strides: [self.planes[0].stride, self.planes[1].stride],
        }
    }
}

/// Borrowed view over either a [`ByteFrame`] or a [`MappedByteFrame`] for GPU upload.
#[derive(Clone, Copy)]
pub(crate) struct BytePlanesRef<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: Format,
    pub(crate) planes: [&'a [u8]; 2],
    pub(crate) strides: [usize; 2],
}

impl<'a> BytePlanesRef<'a> {
    #[inline]
    pub(crate) fn from_byte_frame(b: &'a ByteFrame, plane0_stride: Option<usize>) -> Self {
        let strides = if let Some(bpp) = b.format.packed_bpp() {
            [plane0_stride.unwrap_or_else(|| (b.width as usize) * bpp), 0]
        } else if let Some(bpc) = b.format.biplanar_bpc() {
            [(b.width as usize) * bpc, ((b.width / 2) as usize) * (bpc * 2)]
        } else {
            [0, 0]
        };
        Self {
            width: b.width,
            height: b.height,
            format: b.format,
            planes: [b.planes[0].as_slice(), b.planes[1].as_slice()],
            strides,
        }
    }
}

fn check_plane(
    width: u32,
    height: u32,
    elem_bytes: usize,
    plane: MappedPlane,
    backing_len: usize,
) -> Result<usize, String> {
    let required = checked_strided_plane_len(width, height, elem_bytes, plane.stride)?;
    let end = plane
        .offset
        .checked_add(required)
        .ok_or_else(|| "video plane offset overflow".to_string())?;
    if end > backing_len {
        return Err("video plane length does not match dimensions".into());
    }
    Ok(required)
}

fn validate_mapped_planes(
    width: u32,
    height: u32,
    format: Format,
    planes: [MappedPlane; 2],
    backing_len: usize,
) -> Result<[usize; 2], String> {
    let size = [width, height];
    gpu_frame::validate_gpu_size(size)?;
    gpu_frame::validate_biplanar_size(format, size)?;
    if let Some(bpp) = format.packed_bpp() {
        let len0 = check_plane(width, height, bpp, planes[0], backing_len)?;
        Ok([len0, 0])
    } else if let Some(bpc) = format.biplanar_bpc() {
        let len0 = check_plane(width, height, bpc, planes[0], backing_len)?;
        let len1 = check_plane(width / 2, height / 2, bpc * 2, planes[1], backing_len)?;
        Ok([len0, len1])
    } else {
        Err("unsupported mapped video pixel format".into())
    }
}

impl NativeSurface {
    /// Publishes a [`MappedByteFrame`] without copying its planes into intermediate `Vec<u8>`
    /// buffers, retaining its [`MappedBytes`] backing until the frame is replaced, cleared, or its
    /// last internal/caller handle drops.
    pub fn push_mapped_bytes(&self, frame: MappedByteFrame, frame_id: u64) -> Result<(), String> {
        self.push_mapped_bytes_oriented(frame, frame_id, Orient::UP)
    }

    /// Like [`Self::push_mapped_bytes`], turning or flipping the frame with `orient` while
    /// sampling. Placement uses `orient.upright([frame.width, frame.height])`; see [`Orient`].
    pub fn push_mapped_bytes_oriented(
        &self,
        frame: MappedByteFrame,
        frame_id: u64,
        orient: Orient,
    ) -> Result<(), String> {
        validate_orient(orient)?;
        let backing_len = frame.backing.as_bytes().len();
        validate_mapped_planes(frame.width, frame.height, frame.format, frame.planes, backing_len)?;
        let size = [frame.width, frame.height];
        let (format, color) = (frame.format, frame.color);
        let p0_stride = NonZeroUsize::new(frame.planes[0].stride);
        let mut published = Frame::from_source(
            frame_id,
            Source::MappedBytes(frame),
            size,
            format,
            color,
            None,
            orient,
            crate::frame::FrameStorageKind::Cpu,
        );
        published.meta.memory = crate::frame::FrameMemory::cpu(backing_len as u64);
        published.plane0_stride = p0_stride;
        self.replace_arc(Arc::new(published));
        Ok(())
    }
}
