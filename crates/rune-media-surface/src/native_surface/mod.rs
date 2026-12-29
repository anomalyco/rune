//! Latest-wins video frames. macOS imports IOSurface-backed CoreVideo buffers without a copy;
//! Windows reads D3D shared textures from another process or API (`windows`), Linux dmabufs
//! (`linux`), and Android `AHardwareBuffer`s (`android`).
//! CPU byte frames provide a portable source and a reference for headless verification.

#[cfg(target_os = "android")]
pub mod android;
#[cfg(all(test, not(target_os = "android")))]
#[path = "android/abi.rs"]
mod android_abi;
#[cfg(test)]
mod android_tests;
#[cfg(test)]
mod completion_tests;
#[cfg(any(target_os = "linux", target_os = "android", test))]
mod dmabuf_barrier;
#[cfg(test)]
mod dmabuf_barrier_tests;
#[cfg(any(target_os = "linux", test))]
mod dmabuf_format;
#[cfg(test)]
mod dmabuf_format_tests;
mod draw;
#[cfg(target_os = "windows")]
mod dxbc;
mod fence;
#[cfg(test)]
mod fence_tests;
mod gpu_frame;
#[cfg(test)]
mod gpu_frame_tests;
#[cfg(test)]
#[path = "tests.rs"]
mod gpu_tests;
mod hdr;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod hdr_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod importer_tests;
#[cfg(target_os = "linux")]
pub mod linux;
#[doc(hidden)]
pub mod lock;
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub mod macos;
mod mapped;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface", test))]
mod metal;
#[cfg(test)]
mod metal_tests;
#[cfg(test)]
mod observer_tests;
#[cfg(test)]
mod orient_tests;
mod pipeline;
#[cfg(test)]
mod place_tests;
mod reference;
mod release;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod read_worker_tests;
#[cfg(test)]
mod release_tests;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface", test))]
mod spv;
#[cfg(test)]
mod spv_tests;
#[cfg(test)]
mod surface_tests;
#[cfg(test)]
mod transfer_tests;
mod types;
mod video_source;

/// Lazily registers `rune-media-surface`'s precompiled native-surface shader archives (Metal, DXBC,
/// SPIR-V) so standalone video pipelines resolve without `wgsl-compiler`.
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
pub(crate) fn register_builtin_libraries() {
    metal::register_builtin_library();
    spv::register_builtin_library();
    crate::dxbc_archive::register_builtin_library();
}
#[cfg(any(target_os = "linux", target_os = "android"))]
mod vk_sync_fd;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub mod web;
#[cfg(all(
    test,
    not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))
))]
#[path = "web/state.rs"]
mod web_state;
#[cfg(test)]
mod web_tests;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "windows/format.rs"]
mod win_format;
#[cfg(test)]
mod win_format_tests;
#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(test)]
pub(crate) use draw::NO_CLIP;
#[doc(hidden)]
pub use draw::SurfaceStamp;
pub use draw::{SURFACE_FLAG_INVERT, SurfaceDraw};
pub use fence::{FenceWaitMode, ProducerFence};
pub use gpu_frame::{GpuFrame, GpuFrameContract, GpuFrameHandle};
pub(crate) use hdr::sanitize_peak_nits;
pub use hdr::{
    DEFAULT_HDR_PEAK_NITS, PQ_PEAK_NITS, SDR_REFERENCE_WHITE_NITS, hlg_to_linear_edr_rgb, pq_eotf,
    pq_inv_eotf, tone_map_bt2390,
};
#[doc(hidden)]
pub use pipeline::Building;
#[doc(hidden)]
pub use pipeline::{ImportedToken, SurfaceFrameOverride, SurfaceOverrideFn};
pub use pipeline::{
    ExternalSurface, ExternalTextureColorSpace, ExternalTextureOptions, ImportResidency,
    ImportedSurface, SurfaceImporter, SurfaceRenderer, external_texture_descriptor,
};
#[doc(hidden)]
pub use reference::{gamut_to_linear_srgb, matrix_kr_kb};
pub use reference::{linear, nv12_reference, p010_reference, synthetic};
pub(crate) use release::replace as replace_release;
pub use rune_core::hosted_surface::{NativeSurfaceId, SampledSurfaceFrame};
pub use rune_image::ColorGamut;
#[doc(hidden)]
pub use rune_image::place;
pub use rune_image::place::ImageFilter;
pub use rune_image::place::SurfaceFit;
pub use rune_image::place::SurfacePlace;
#[doc(hidden)]
pub use types::Frame;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(crate) use types::WebVideoFrame;
pub use types::{
    ByteFrame, ByteFrameDelta, ColorInfo, DirtyByteFrame, Format, Matrix, Orient, PlaneRecycler,
    StridedByteFrame, SurfaceImportPath, Transfer,
};
pub(crate) use mapped::BytePlanesRef;
pub use mapped::{MappedByteFrame, MappedBytes, MappedPlane};
pub(crate) use types::Source;
#[doc(hidden)]
pub use types::validate_orient;
#[doc(hidden)]
pub use video_source::{
    Clock, Kind, PlayerState, Pulled, Snapshot, SurfaceVideoSource, WAKE_MIN, fold,
};

use rune_core::time::Instant;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Monotonic revisions across all `NativeSurface` instances, so each new surface and each visible
/// mutation gets a unique value without holding `Arc<Frame>` alive or risking pointer ABA reuse.
static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);

fn next_revision() -> u64 {
    NEXT_REVISION.fetch_add(1, Ordering::Relaxed)
}

/// Submit is a CPU monotonic timestamp. Completion is callback-observed CPU time;
/// GPU start/end are render-pass timestamp-query seconds on the GPU clock, not `Instant`
/// or display time. Their difference is GPU duration; the epoch is backend-specific.
/// GPU times are absent when unsupported, overridden by caller timing, all timing slots are
/// in flight, or no drawn surface has an observer (`set_observer`). CPU submission/completion
/// notifications are still delivered.
#[derive(Clone, Debug)]
pub struct FrameTiming {
    pub frame_id: u64,
    pub submitted_at: Instant,
    pub completed_at: Option<Instant>,
    pub gpu_start_seconds: Option<f64>,
    pub gpu_end_seconds: Option<f64>,
}

pub type FrameObserver = Arc<dyn Fn(FrameTiming) + Send + Sync>;

struct State {
    id: NativeSurfaceId,
    latest: Option<Arc<Frame>>,
    /// Owned incremental delta bound to `latest` under the mailbox lock (zero global registry).
    latest_byte_delta: Option<ByteFrameDelta>,
    revision: u64,
    waker: Option<rune_core::Waker>,
    observer: Option<FrameObserver>,
    timing: Option<FrameTiming>,
    submitted: u64,
    completed: u64,
    error: Option<String>,
    import_path: Option<SurfaceImportPath>,
    mirrored: bool,
    /// The player feeding this surface, pulled once per frame that draws it.
    video: Option<Arc<dyn SurfaceVideoSource>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            id: NativeSurfaceId::next(),
            latest: None,
            latest_byte_delta: None,
            revision: next_revision(),
            waker: None,
            observer: None,
            timing: None,
            submitted: 0,
            completed: 0,
            error: None,
            import_path: None,
            mirrored: false,
            video: None,
        }
    }
}

/// Clones share a single bounded slot; pushing never queues frames behind the decoder.
///
/// Pure retained frame handle: per-draw placement ([`SurfacePlace`]) and sampling filter
/// ([`ImageFilter`]) live on [`SurfaceDraw`], so multiple draws share one handle independently
/// without duplicating GPU frames.
#[derive(Clone, Default)]
pub struct NativeSurface(Arc<Mutex<State>>);

impl std::fmt::Debug for NativeSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("NativeSurface").field(&self.key()).finish()
    }
}

impl NativeSurface {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        lock::lock(&self.0)
    }

    #[doc(hidden)]
    pub fn with_video_source(video: Arc<dyn SurfaceVideoSource>) -> Self {
        let surface = Self::default();
        surface.state().video = Some(video);
        surface
    }

    #[doc(hidden)]
    pub fn video_source(&self) -> Option<Arc<dyn SurfaceVideoSource>> {
        self.state().video.clone()
    }

    #[doc(hidden)]
    pub fn has_video_source(&self) -> bool {
        self.state().video.is_some()
    }

    pub fn set_waker(&self, waker: rune_core::Waker) {
        // The replaced waker's captures drop after the lock: one may read this surface's counts
        // and would deadlock here.
        let old = self.state().waker.replace(waker);
        drop(old);
    }

    pub fn set_observer(&self, observer: FrameObserver) {
        let old = self.state().observer.replace(observer);
        drop(old);
    }

    /// Whether an observer listens: only then does a draw read GPU times.
    #[doc(hidden)]
    pub fn observed(&self) -> bool {
        self.state().observer.is_some()
    }

    pub fn timing(&self) -> Option<FrameTiming> {
        self.state().timing.clone()
    }

    /// Counts draws submitted/completed (the same source frame may be drawn more than once).
    pub fn counts(&self) -> (u64, u64) {
        let s = self.state();
        (s.submitted, s.completed)
    }

    pub fn last_error(&self) -> Option<String> {
        self.state().error.clone()
    }

    /// GPU import path used for this surface's most recently imported frame, or `None` before any
    /// frame is imported or after [`Self::clear`].
    #[must_use]
    pub fn last_import_path(&self) -> Option<SurfaceImportPath> {
        self.state().import_path
    }

    pub(crate) fn set_import_path(&self, path: Option<SurfaceImportPath>) {
        self.state().import_path = path;
    }

    pub fn clear(&self) {
        let (old, old_delta, wake) = {
            let mut s = self.state();
            let old = s.latest.take();
            let old_delta = s.latest_byte_delta.take();
            s.import_path = None;
            if old.is_some() {
                s.revision = next_revision();
            }
            (old, old_delta, s.waker.clone())
        };
        drop((old, old_delta));
        if let Some(wake) = wake {
            wake();
        }
    }

    /// Flip the image horizontally at draw time, about its centre, for a front-camera preview.
    /// Pixels are untouched, so stills taken from the same buffers stay unmirrored. Clones
    /// share the flag. A change wakes the app and redraws the current frame; no push is needed.
    ///
    /// ```
    /// let preview = rune_media_surface::NativeSurface::new();
    /// preview.set_mirrored(true); // front camera
    /// // el().native_surface(&preview, rune_media_surface::SurfaceFit::Fill) fills and crops, mirrored.
    /// assert!(preview.is_mirrored());
    /// ```
    pub fn set_mirrored(&self, mirrored: bool) {
        let wake = {
            let mut s = self.state();
            if s.mirrored == mirrored {
                return;
            }
            s.mirrored = mirrored;
            s.revision = next_revision();
            s.waker.clone()
        };
        if let Some(wake) = wake {
            wake();
        }
    }

    pub fn is_mirrored(&self) -> bool {
        self.state().mirrored
    }

    pub fn push_bytes(&self, frame: ByteFrame, frame_id: u64) -> Result<(), String> {
        self.push_bytes_inner(frame, None, None, frame_id, Orient::UP, None, None)
    }

    /// Like [`Self::push_bytes`], returning `frame.planes` to `recycler` once the last internal
    /// handle to the published frame drops (after it is replaced, cleared, or the surface drops
    /// and any importer/GPU upload handle is released), or immediately if validation rejects it.
    /// `recycle` runs outside the surface mailbox lock and may be invoked from any thread.
    pub fn push_bytes_with_recycler(
        &self,
        frame: ByteFrame,
        frame_id: u64,
        recycler: Arc<dyn PlaneRecycler>,
    ) -> Result<(), String> {
        self.push_bytes_inner(frame, None, None, frame_id, Orient::UP, None, Some(recycler))
    }

    /// Like [`Self::push_bytes_with_recycler`], also attaching an explicit HDR content peak
    /// luminance in `cd/m²` (nits) for BT.2390 tone mapping of `Transfer::Pq` and `Transfer::Hlg`
    /// frames, sanitized like [`Self::push_bytes_with_peak_nits`].
    pub fn push_bytes_with_recycler_and_peak_nits(
        &self,
        frame: ByteFrame,
        frame_id: u64,
        recycler: Arc<dyn PlaneRecycler>,
        peak_nits: f32,
    ) -> Result<(), String> {
        let peak = Some(hdr::sanitize_peak_nits(peak_nits));
        self.push_bytes_inner(frame, None, None, frame_id, Orient::UP, peak, Some(recycler))
    }

    /// Pushes a [`DirtyByteFrame`] carrying owned incremental sub-rectangle upload metadata.
    pub fn push_dirty_bytes(&self, frame: DirtyByteFrame, frame_id: u64) -> Result<(), String> {
        let (frame, delta) = frame.into_parts();
        self.push_bytes_with_delta(frame, delta, frame_id)
    }

    /// Like [`Self::push_bytes`], attaching owned [`ByteFrameDelta`] sub-rectangle upload metadata.
    pub fn push_bytes_with_delta(
        &self,
        frame: ByteFrame,
        delta: ByteFrameDelta,
        frame_id: u64,
    ) -> Result<(), String> {
        self.push_bytes_oriented_with_delta(frame, delta, frame_id, Orient::UP)
    }

    /// Like [`Self::push_bytes_oriented`], attaching owned [`ByteFrameDelta`] metadata.
    pub fn push_bytes_oriented_with_delta(
        &self,
        frame: ByteFrame,
        delta: ByteFrameDelta,
        frame_id: u64,
        orient: Orient,
    ) -> Result<(), String> {
        let opt = (!delta.is_none()).then_some(delta);
        self.push_bytes_inner(frame, None, opt, frame_id, orient, None, None)
    }

    /// Like [`Self::push_bytes`], attaching an explicit HDR content peak luminance in `cd/m²`
    /// (nits) for BT.2390 tone mapping of `Transfer::Pq` and `Transfer::Hlg` frames.
    pub fn push_bytes_with_peak_nits(
        &self,
        frame: ByteFrame,
        frame_id: u64,
        peak_nits: f32,
    ) -> Result<(), String> {
        self.push_bytes_inner(
            frame,
            None,
            None,
            frame_id,
            Orient::UP,
            Some(hdr::sanitize_peak_nits(peak_nits)),
            None,
        )
    }

    /// Like [`Self::push_bytes`], turning or flipping the frame with `orient` while sampling.
    /// Placement uses `orient.upright([frame.width, frame.height])`; see [`Orient`].
    pub fn push_bytes_oriented(
        &self,
        frame: ByteFrame,
        frame_id: u64,
        orient: Orient,
    ) -> Result<(), String> {
        self.push_bytes_inner(frame, None, None, frame_id, orient, None, None)
    }

    /// Like [`Self::push_bytes_oriented`], attaching optional HDR peak luminance in `cd/m²`.
    #[doc(hidden)]
    pub fn push_bytes_oriented_with_peak_nits(
        &self,
        frame: ByteFrame,
        frame_id: u64,
        orient: Orient,
        peak_nits: Option<f32>,
    ) -> Result<(), String> {
        let peak = peak_nits.map(hdr::sanitize_peak_nits);
        self.push_bytes_inner(frame, None, None, frame_id, orient, peak, None)
    }

    pub(super) fn push_bytes_inner(
        &self,
        frame: ByteFrame,
        stride_bytes: Option<usize>,
        delta: Option<ByteFrameDelta>,
        frame_id: u64,
        orient: Orient,
        hdr_peak_nits: Option<f32>,
        recycler: Option<Arc<dyn PlaneRecycler>>,
    ) -> Result<(), String> {
        let validation = validate_orient(orient).and_then(|()| match stride_bytes {
            Some(stride) => types::validate_strided_byte_frame(&frame, stride).map(|_| ()),
            None => types::validate_byte_frame(&frame),
        });
        if let Err(err) = validation {
            if let Some(recycler) = recycler {
                types::recycle_planes_guarded(recycler, frame.planes);
            }
            return Err(err);
        }
        let size = [frame.width, frame.height];
        let (format, color) = (frame.format, frame.color);
        let cpu_bytes = (frame.planes[0].len() as u64).saturating_add(frame.planes[1].len() as u64);
        let mut published = Frame::from_source(
            frame_id,
            Source::Bytes(frame),
            size,
            format,
            color,
            hdr_peak_nits,
            orient,
            crate::frame::FrameStorageKind::Cpu,
        );
        if stride_bytes.is_some() {
            published.meta.memory = crate::frame::FrameMemory::cpu(cpu_bytes);
            published.plane0_stride = stride_bytes.and_then(std::num::NonZeroUsize::new);
        }
        published.recycler = recycler;
        self.replace_with_delta(published, delta);
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub fn push(&self, buffer: macos::PixelBuffer, frame_id: u64) -> Result<(), String> {
        self.push_oriented(buffer, frame_id, Orient::UP)
    }

    /// Like [`Self::push`], turning or flipping the frame with `orient` while sampling.
    /// Placement uses `orient.upright(size)`; see [`Orient`].
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub fn push_oriented(
        &self,
        buffer: macos::PixelBuffer,
        frame_id: u64,
        orient: Orient,
    ) -> Result<(), String> {
        validate_orient(orient)?;
        let (size, format, color) = buffer.info()?;
        let hdr_peak_nits = matches!(color.transfer, Transfer::Pq | Transfer::Hlg)
            .then(|| buffer.hdr_peak_nits())
            .flatten();
        self.replace(Frame::from_source(
            frame_id,
            Source::PixelBuffer(buffer),
            size,
            format,
            color,
            hdr_peak_nits,
            orient,
            crate::frame::FrameStorageKind::Gpu,
        ));
        Ok(())
    }

    /// Shows the frame in a D3D shared texture (`windows::SharedTexture`), read on Rune's D3D12
    /// device the first time it draws.
    #[cfg(target_os = "windows")]
    pub fn push_shared(
        &self,
        texture: windows::SharedTexture,
        frame_id: u64,
    ) -> Result<(), String> {
        self.push_shared_oriented(texture, frame_id, Orient::UP)
    }

    /// Like [`Self::push_shared`], turning or flipping the frame with `orient` while sampling.
    /// Placement uses `orient.upright(size)`; see [`Orient`].
    #[cfg(target_os = "windows")]
    pub fn push_shared_oriented(
        &self,
        texture: windows::SharedTexture,
        frame_id: u64,
        orient: Orient,
    ) -> Result<(), String> {
        validate_orient(orient)?;
        let (size, format, color) = (texture.size(), texture.format(), texture.color());
        gpu_frame::validate_gpu_size(size)?;
        gpu_frame::validate_biplanar_size(format, size)?;
        let hdr_peak_nits =
            gpu_frame::resolve_hdr_peak_nits(color.transfer, texture.hdr_peak_nits(), || None);
        self.replace(Frame::from_source(
            frame_id,
            Source::Shared(texture),
            size,
            format,
            color,
            hdr_peak_nits,
            orient,
            crate::frame::FrameStorageKind::Gpu,
        ));
        Ok(())
    }

    /// Shows the frame in a dmabuf (`linux::Dmabuf`), read on Rune's Vulkan device the first time
    /// it draws.
    #[cfg(target_os = "linux")]
    pub fn push_dmabuf(&self, frame: linux::Dmabuf, frame_id: u64) -> Result<(), String> {
        self.push_dmabuf_oriented(frame, frame_id, Orient::UP)
    }

    /// Like [`Self::push_dmabuf`], turning or flipping the frame with `orient` while sampling.
    /// Placement uses `orient.upright(size)`; see [`Orient`].
    #[cfg(target_os = "linux")]
    pub fn push_dmabuf_oriented(
        &self,
        frame: linux::Dmabuf,
        frame_id: u64,
        orient: Orient,
    ) -> Result<(), String> {
        validate_orient(orient)?;
        let (size, format, color) = (frame.size(), frame.format(), frame.color());
        gpu_frame::validate_gpu_size(size)?;
        let hdr_peak_nits =
            gpu_frame::resolve_hdr_peak_nits(color.transfer, frame.hdr_peak_nits(), || None);
        self.replace(Frame::from_source(
            frame_id,
            Source::Dmabuf(frame),
            size,
            format,
            color,
            hdr_peak_nits,
            orient,
            crate::frame::FrameStorageKind::Gpu,
        ));
        Ok(())
    }

    /// Shows a decoded NV12 or P010 picture (`video::windows`), sampled in place once its fence
    /// reaches `value`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn push_decoded(
        &self,
        planes: Arc<windows::DecodedPlanes>,
        value: u64,
        frame_id: u64,
        format: Format,
        color: ColorInfo,
        hdr_peak_nits: Option<f32>,
        orient: Orient,
    ) {
        let (size, crop) = (planes.size, planes.crop);
        let peak = gpu_frame::resolve_hdr_peak_nits(color.transfer, hdr_peak_nits, || None);
        let mut frame = Frame::from_source(
            frame_id, Source::Decoded(planes, value), size, format, color, peak, orient,
            crate::frame::FrameStorageKind::Gpu,
        );
        windows::apply_decoded_crop(&mut frame, crop);
        self.replace(frame);
    }

    /// Shows the current decoded frame of a browser `<video>` element (`video::web`), copied into
    /// a pooled `Rgba8Unorm` GPU texture when imported.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    #[doc(hidden)]
    pub fn push_web_video(
        &self,
        video: web_sys::HtmlVideoElement,
        size: [u32; 2],
        frame_id: u64,
    ) -> Result<Option<rune_core::Waker>, String> {
        if size.contains(&0) || size.iter().any(|v| *v > 16384) {
            return Err("video size must be 1..16384".into());
        }
        // The player calls the waker after releasing its locks.
        Ok(self.publish_arc(Arc::new(Frame::from_source(
            frame_id,
            Source::WebVideo(WebVideoFrame(video)),
            size,
            Format::Bgra,
            ColorInfo::default(),
            None,
            Orient::UP,
            crate::frame::FrameStorageKind::Gpu,
        ))))
    }

    fn replace(&self, frame: Frame) {
        self.replace_with_delta(frame, None);
    }

    fn replace_with_delta(&self, frame: Frame, delta: Option<ByteFrameDelta>) {
        if let Some(wake) = self.publish_arc_with_delta(Arc::new(frame), delta) {
            wake();
        }
    }

    pub(crate) fn replace_arc(&self, frame: Arc<Frame>) {
        if let Some(wake) = self.publish_arc_with_delta(frame, None) {
            wake();
        }
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    fn publish_arc(&self, frame: Arc<Frame>) -> Option<rune_core::Waker> {
        self.publish_arc_with_delta(frame, None)
    }

    fn publish_arc_with_delta(
        &self,
        frame: Arc<Frame>,
        delta: Option<ByteFrameDelta>,
    ) -> Option<rune_core::Waker> {
        let clean = delta.filter(|d| !d.is_none());
        let (old, old_delta, wake) = {
            let mut s = self.state();
            s.revision = next_revision();
            let old_delta = std::mem::replace(&mut s.latest_byte_delta, clean);
            (s.latest.replace(frame), old_delta, s.waker.clone())
        };
        drop((old, old_delta)); // CoreVideo release never runs under the mailbox lock.
        wake
    }

    #[doc(hidden)]
    pub fn latest(&self) -> Option<Arc<Frame>> {
        self.state().latest.clone()
    }

    /// Returns the latest pushed frame's transfer function and upright display size without
    /// cloning the frame handle.
    #[inline]
    #[doc(hidden)]
    pub fn latest_transfer_and_display_size(&self) -> Option<(Transfer, [u32; 2])> {
        self.state()
            .latest
            .as_ref()
            .map(|f| (f.color.transfer, f.meta.display.display_size()))
    }

    pub(crate) fn latest_snapshot(&self) -> Option<(Arc<Frame>, bool, u64)> {
        let s = self.state();
        s.latest.clone().map(|f| (f, s.mirrored, s.revision))
    }

    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-surface")), allow(dead_code))]
    pub(crate) fn latest_draw_snapshot(
        &self,
    ) -> Option<(Arc<Frame>, bool, u64, Option<ByteFrameDelta>)> {
        let s = self.state();
        s.latest
            .clone()
            .map(|f| (f, s.mirrored, s.revision, s.latest_byte_delta.clone()))
    }

    #[doc(hidden)]
    pub fn set_error(&self, error: Option<String>) {
        self.state().error = error;
    }

    /// Stable, monotonic identifier for this surface, shared by all clones and never reused after
    /// drop.
    #[inline]
    #[must_use]
    pub fn id(&self) -> NativeSurfaceId {
        self.state().id
    }

    #[doc(hidden)]
    pub fn key(&self) -> usize {
        Arc::as_ptr(&self.0).addr()
    }
}

impl rune_core::hosted_surface::AsHostedSurface for NativeSurface {
    #[inline]
    fn to_hosted_surface(&self) -> rune_core::hosted_surface::HostedSurface {
        rune_core::hosted_surface::HostedSurface::new(self.clone(), self.key())
    }
}

impl NativeSurface {

    /// Monotonic revision of the picture this surface shows (its latest frame and mirror flag),
    /// unique across surfaces and bumped whenever what draws changes.
    #[doc(hidden)]
    pub fn revision(&self) -> u64 {
        self.state().revision
    }

    #[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
    fn report(&self, timing: FrameTiming) {
        let (observer, submitted_video) = {
            // Called from wgpu's work-done callbacks, where a panic could abort the process.
            let mut s = self.state();
            let submitted_video = if timing.completed_at.is_some() {
                s.completed += 1;
                None
            } else {
                s.submitted += 1;
                #[cfg(target_os = "linux")]
                {
                    s.video.clone()
                }
                #[cfg(not(target_os = "linux"))]
                {
                    None::<Arc<dyn SurfaceVideoSource>>
                }
            };
            if s.timing
                .as_ref()
                .is_none_or(|old| old.submitted_at <= timing.submitted_at)
            {
                s.timing = Some(timing.clone());
            }
            (s.observer.clone(), submitted_video)
        };
        #[cfg(target_os = "linux")]
        if let Some(video) = submitted_video {
            video.note_surface_submitted(timing.frame_id);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = submitted_video;
        if let Some(f) = observer {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || f(timing))).ok();
        }
    }
}

/// Deferred adapter-publication callbacks returned by [`note_device_deferred`]; call
/// [`Self::dispatch`] after releasing caller locks (such as `GPU_INIT`).
#[doc(hidden)]
#[must_use = "dispatch pending device notifications after releasing caller locks"]
pub struct PendingDeviceNotify {
    #[cfg(target_os = "windows")]
    windows: Option<windows::PendingAdapterNotify>,
    #[cfg(target_os = "linux")]
    linux: Option<linux::PendingDeviceUuidNotify>,
    _private: (),
}

impl PendingDeviceNotify {
    /// Runs deferred publication callbacks outside `GPU_INIT` and any lock listeners may re-enter.
    pub fn dispatch(self) {
        #[cfg(target_os = "windows")]
        if let Some(pending) = self.windows {
            pending.dispatch();
        }
        #[cfg(target_os = "linux")]
        if let Some(pending) = self.linux {
            pending.dispatch();
        }
    }
}

/// A device Rune made, `presented` when it draws a window: its GPU is the one shared-texture
/// producers render on (`windows::adapter_luid`, `linux::device_uuid`, `linux::import_target`).
/// Callers holding `GPU_INIT` must use [`note_device_deferred`] and dispatch after releasing it.
#[doc(hidden)]
pub fn note_device(device: &rune_gpu::Device, presented: bool) {
    note_device_deferred(device, presented).dispatch();
}

/// Like [`note_device`], waking `wait_adapter_luid` waiters immediately while returning callbacks
/// to dispatch after caller locks (such as `GPU_INIT`) are dropped.
#[doc(hidden)]
pub fn note_device_deferred(device: &rune_gpu::Device, presented: bool) -> PendingDeviceNotify {
    #[cfg(target_os = "windows")]
    let windows = if presented { windows::note_adapter(device) } else { None };
    #[cfg(target_os = "linux")]
    let linux = if presented { linux::note_device(device) } else { None };
    #[cfg(target_os = "android")]
    if presented { android::note_device(device); }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
    let _ = (device, presented);
    PendingDeviceNotify {
        #[cfg(target_os = "windows")]
        windows,
        #[cfg(target_os = "linux")]
        linux,
        _private: (),
    }
}

#[cfg(target_os = "windows")]
static REMOVED_DEVICE_HOOK: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn register_removed_device_hook(hook: fn()) {
    let _ = REMOVED_DEVICE_HOOK.get_or_init(|| hook);
}

/// Lets go of a removed D3D12 device that video decoding still holds (the last window's, and
/// the decoders' D3D11 device on it), so a new device can be made on its adapter: D3D12 gives
/// a process one device per adapter, and the removed one again while anything holds it. Rune
/// calls it before it makes a device. Nothing off Windows.
#[doc(hidden)]
pub fn release_removed_device() {
    #[cfg(target_os = "windows")]
    {
        windows::release_removed_device();
        if let Some(&hook) = REMOVED_DEVICE_HOOK.get() {
            hook();
        }
    }
}
