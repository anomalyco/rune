use super::super::*;

/// Reference-counted web GPU plane owner shared by a `ByteSlot` and/or `Imported` entries
/// reusing the same underlying texture(s). Once the last strong holder drops, destroys each
/// distinct plane via `rune_staging::retire_texture` unless disarmed by `mark_exported`.
#[cfg(target_arch = "wasm32")]
pub(crate) struct OwnedPlanes {
    textures: [rune_gpu::Texture; 2],
    exported: std::sync::atomic::AtomicBool,
}

#[cfg(target_arch = "wasm32")]
impl OwnedPlanes {
    #[cfg_attr(all(target_os = "unknown", not(feature = "web-surface")), allow(dead_code))]
    pub(crate) fn new(textures: [rune_gpu::Texture; 2], exported: bool) -> Arc<Self> {
        Arc::new(Self {
            textures,
            exported: std::sync::atomic::AtomicBool::new(exported),
        })
    }

    #[cfg_attr(all(target_os = "unknown", not(feature = "web-surface")), allow(dead_code))]
    pub(crate) fn mark_exported(&self) {
        self.exported.store(true, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for OwnedPlanes {
    fn drop(&mut self) {
        if self.exported.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let [t0, t1] = self.textures.clone();
        let same = t0 == t1;
        rune_staging::retire_texture(t0);
        if !same {
            rune_staging::retire_texture(t1);
        }
    }
}

pub(crate) struct Imported {
    pub(super) frame: Arc<Frame>,
    pub(super) textures: [rune_gpu::Texture; 2],
    /// Whether `textures` come from a bounded pool or decoder ring that may be returned again,
    /// so caching their bind group in `Prepared::binds` avoids per-frame reallocation without
    /// retaining one-shot textures.
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-surface")), allow(dead_code))]
    pub(super) reusable: bool,
    /// Keeps a pooled copy target reserved while this `Imported` is live (in `cache`,
    /// `Prepared`, `ImportedSurface`, or an in-flight submission callback).
    pub(super) _lease: Option<Arc<()>>,
    /// Diagnostic GPU import path taken when producing `textures`.
    pub(super) import_path: SurfaceImportPath,
    /// Present when `textures[0]` is a direct-sampled Android YCbCr / `VkExternalFormatANDROID`
    /// `AHardwareBuffer` requiring an immutable-sampler `COMBINED_IMAGE_SAMPLER` pipeline.
    #[cfg(target_os = "android")]
    pub(super) ycbcr: Option<android::DirectYcbcrBinding>,
    /// Explicit `wasm32` GPU texture owner destroyed when zero strong holders remain (unless
    /// exported to an external caller via `ImportedSurface`).
    #[cfg(target_arch = "wasm32")]
    pub(super) owned: Option<Arc<OwnedPlanes>>,
}

#[cfg(target_arch = "wasm32")]
impl Imported {
    #[cfg_attr(all(target_os = "unknown", not(feature = "web-surface")), allow(dead_code))]
    pub(super) fn mark_exported(&self) {
        if let Some(owned) = &self.owned {
            owned.mark_exported();
        }
    }
}

/// A [`NativeSurface`]'s current frame imported onto a `rune_gpu::Device` as GPU texture plane(s).
///
/// Cloning is cheap (reference-counted). Holding an `ImportedSurface` keeps any underlying
/// platform mapping or pooled copy slot reserved; when obtained through Rune's compositor
/// (`Frame::surface_texture`, `Renderer::surface_texture`, or [`SurfaceRenderer::surface_texture`]),
/// Rune also retains pooled slots until the frame's GPU submission completes.
/// Non-owning weak token identifying an [`ImportedSurface`]'s backing frame without retaining its
/// GPU texture handles.
#[doc(hidden)]
#[derive(Clone)]
pub struct ImportedToken(std::sync::Weak<Imported>);

impl ImportedToken {
    #[doc(hidden)]
    #[inline]
    pub fn is_alive(&self) -> bool {
        self.0.strong_count() > 0
    }

    #[doc(hidden)]
    #[inline]
    pub fn matches(&self, surface: &ImportedSurface) -> bool {
        self.0.strong_count() > 0 && std::ptr::eq(self.0.as_ptr(), Arc::as_ptr(&surface.imported))
    }
}

#[derive(Clone)]
pub struct ImportedSurface {
    pub(super) imported: Arc<Imported>,
    pub(super) mirrored: bool,
    pub(super) revision: u64,
}

impl std::fmt::Debug for ImportedSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportedSurface")
            .field("frame_id", &self.frame_id())
            .field("revision", &self.revision)
            .field("size", &self.size())
            .field("format", &self.format())
            .field("color", &self.color())
            .field("orient", &self.orient())
            .field("mirrored", &self.mirrored)
            .field("planes", &self.planes().len())
            .finish()
    }
}

impl ImportedSurface {
    /// The imported GPU texture plane(s):
    /// - [`Format::Bgra`] / [`Format::Bgrx`]: 1 RGB plane (`Bgra8Unorm` natively or `Rgba8Unorm`
    ///   with `web-surface`; `Bgrx` forces alpha to `1.0`).
    /// - [`Format::Rgbx`]: 1 RGB plane (`Rgba8Unorm`, alpha forced to `1.0`).
    /// - [`Format::Rgba16Float`]: 1 half-float RGBA plane (`Rgba16Float`).
    /// - [`Format::Nv12Video`] / [`Format::Nv12Full`]: 2 planes: plane 0 is luma (`R8Unorm`,
    ///   `size()`) and plane 1 is interleaved chroma (`Rg8Unorm`, half width and height).
    /// - [`Format::P010Video`] / [`Format::P010Full`]: 2 planes: plane 0 is 10-bit left-aligned
    ///   luma (`R16Unorm`, `size()`) and plane 1 is interleaved chroma (`Rg16Unorm`, half width
    ///   and height).
    /// - [`Format::AyuvVideo`] / [`Format::AyuvFull`]: 1 packed 4:4:4 plane (`AYUV` on DX12 shared
    ///   imports, `Rgba8Unorm` for `ByteFrame` and Linux dmabuf; sampled as `[V, U, Y, A]`).
    /// - [`Format::Y410Video`] / [`Format::Y410Full`]: 1 packed 4:4:4 plane (`Y410` on DX12 shared
    ///   imports, `Rgb10a2Unorm` for `ByteFrame` and Linux dmabuf; sampled as `[U, Y, V, A]`).
    pub fn planes(&self) -> &[rune_gpu::Texture] {
        match self.imported.frame.format {
            Format::Bgra
            | Format::Rgbx
            | Format::Bgrx
            | Format::Rgba16Float
            | Format::AyuvVideo
            | Format::AyuvFull
            | Format::Y410Video
            | Format::Y410Full => &self.imported.textures[..1],
            Format::Nv12Video | Format::Nv12Full | Format::P010Video | Format::P010Full => {
                &self.imported.textures[..2]
            }
        }
    }

    /// Plane 0: the sole RGB texture for [`Format::Bgra`] / [`Format::Rgbx`] / [`Format::Bgrx`] /
    /// [`Format::Rgba16Float`], the `R8Unorm` luma (Y) plane for NV12 formats, or the `R16Unorm`
    /// luma plane for P010 formats.
    pub fn texture(&self) -> &rune_gpu::Texture {
        &self.imported.textures[0]
    }

    /// Plane 1: the interleaved chroma (CbCr) plane (`Rg8Unorm` for NV12, `Rg16Unorm` for P010),
    /// or `None` for single-plane RGB formats.
    pub fn chroma(&self) -> Option<&rune_gpu::Texture> {
        match self.imported.frame.format {
            Format::Bgra
            | Format::Rgbx
            | Format::Bgrx
            | Format::Rgba16Float
            | Format::AyuvVideo
            | Format::AyuvFull
            | Format::Y410Video
            | Format::Y410Full => None,
            Format::Nv12Video | Format::Nv12Full | Format::P010Video | Format::P010Full => {
                Some(&self.imported.textures[1])
            }
        }
    }

    /// Buffer dimensions `[width, height]` in pixels, before applying crop, SAR, or [`Self::orient`].
    pub fn size(&self) -> [u32; 2] {
        self.imported.frame.size
    }

    /// Upright display dimensions `[display_width, display_height]` in pixels after applying crop,
    /// sample aspect ratio, and [`Self::orient`].
    pub fn upright_size(&self) -> [u32; 2] {
        self.imported.frame.meta.display.display_size()
    }

    /// Final upright display dimensions `[display_width, display_height]` in pixels.
    pub fn display_size(&self) -> [u32; 2] {
        self.imported.frame.meta.display.display_size()
    }

    /// Final upright display width in pixels.
    pub fn display_width(&self) -> u32 {
        self.imported.frame.meta.display.display_width()
    }

    /// Final upright display height in pixels.
    pub fn display_height(&self) -> u32 {
        self.imported.frame.meta.display.display_height()
    }

    /// Full normalized display geometry (coded size, crop, sample aspect ratio, and orientation).
    pub fn display_geometry(&self) -> crate::frame::DisplayGeometry {
        self.imported.frame.meta.display
    }

    /// Active clean-aperture crop rectangle in coded buffer pixels.
    pub fn crop(&self) -> crate::frame::CropRect {
        self.imported.frame.meta.display.crop()
    }

    /// Normalized sample aspect ratio.
    pub fn sample_aspect(&self) -> crate::frame::SampleAspect {
        self.imported.frame.meta.display.sample_aspect()
    }

    /// Pixel format and range of the imported plane(s).
    pub fn format(&self) -> Format {
        self.imported.frame.format
    }

    /// YCbCr matrix and transfer function for converting the plane(s) to RGB.
    pub fn color(&self) -> ColorInfo {
        self.imported.frame.color
    }

    /// Orientation matrix mapping centred upright coordinates to centred buffer coordinates.
    pub fn orient(&self) -> Orient {
        self.imported.frame.orient
    }

    /// Whether [`NativeSurface::set_mirrored`] requests a horizontal flip when sampling.
    pub fn mirrored(&self) -> bool {
        self.mirrored
    }

    /// Producer-supplied `frame_id` from the push call that published this frame.
    pub fn frame_id(&self) -> u64 {
        self.imported.frame.id
    }

    /// Monotonic revision of the surface's visible state (frame identity and mirror flag).
    /// Changes on every push, clear, or mirror toggle even if a producer reuses `frame_id`.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether the underlying textures belong to a bounded pool or decoder ring that may be
    /// returned again (as opposed to a one-shot exported frame).
    #[doc(hidden)]
    #[inline]
    pub fn is_reusable(&self) -> bool {
        self.imported.reusable
    }

    /// Logical texel byte footprint across the active plane(s) and their mip chain.
    #[doc(hidden)]
    #[inline]
    pub fn logical_bytes(&self) -> u64 {
        self.imported.logical_plane_bytes().0
    }

    /// Optional HDR peak luminance in nits carried by the underlying frame.
    #[doc(hidden)]
    #[inline]
    pub fn hdr_peak_nits(&self) -> Option<f32> {
        self.imported.frame.hdr_peak_nits
    }

    /// Whether the underlying frame's RGB channels are premultiplied by alpha.
    #[doc(hidden)]
    #[inline]
    pub fn premultiplied_alpha(&self) -> bool {
        self.imported.frame.premultiplied_alpha
    }

    /// Returns a non-owning token matching this exact imported frame while it remains alive.
    #[doc(hidden)]
    #[inline]
    pub fn weak_token(&self) -> ImportedToken {
        ImportedToken(Arc::downgrade(&self.imported))
    }

    /// Whether the underlying frame carried a [`ProducerFence`].
    pub fn has_producer_fence(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if let Source::PixelBuffer(b) = &self.imported.frame.source { return b.has_producer_fence(); }
        #[cfg(target_os = "linux")]
        if let Source::Dmabuf(d) = &self.imported.frame.source { return d.has_producer_fence(); }
        #[cfg(target_os = "android")]
        if let Source::HardwareBuffer(b) = &self.imported.frame.source { return b.has_producer_fence(); }
        #[cfg(target_os = "windows")]
        if let Source::Shared(t) = &self.imported.frame.source { return t.has_producer_fence(); }
        false
    }

    /// Encodes this frame's producer acquire-fence wait directly onto `encoder` when required by
    /// the active backend (Rune's native Metal backend on macOS) and not yet signaled.
    ///
    /// Call before opening the pass that samples [`Self::texture`] / [`Self::planes`]. On Windows
    /// D3D12, Linux Vulkan, and `wgpu` Metal, waits are staged on the queue automatically during
    /// import or [`SurfaceImporter::submit`] and this returns `false`.
    pub fn encode_wait(&self, encoder: &mut rune_gpu::CommandEncoder) -> bool {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if let Source::PixelBuffer(b) = &self.imported.frame.source {
            return b.encode_native_wait(encoder);
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let _ = encoder;
        false
    }
}

pub use rune_image::place::ImportResidency;

impl Imported {
    #[inline]
    pub(super) fn is_direct_ycbcr(&self) -> bool {
        #[cfg(target_os = "android")]
        { self.ycbcr.is_some() }
        #[cfg(not(target_os = "android"))]
        { false }
    }

    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-surface")), allow(dead_code))]
    #[inline]
    pub(super) fn ycbcr_id(&self) -> Option<u64> {
        #[cfg(target_os = "android")]
        { self.ycbcr.as_ref().map(android::DirectYcbcrBinding::id) }
        #[cfg(not(target_os = "android"))]
        { None }
    }

    /// Exact logical mip-chain texel bytes and plane count for this imported frame.
    pub(super) fn logical_plane_bytes(&self) -> (u64, u32) {
        let planes: &[rune_gpu::Texture] = match self.frame.format {
            Format::Bgra
            | Format::Rgbx
            | Format::Bgrx
            | Format::Rgba16Float
            | Format::AyuvVideo
            | Format::AyuvFull
            | Format::Y410Video
            | Format::Y410Full => &self.textures[..1],
            Format::Nv12Video | Format::Nv12Full | Format::P010Video | Format::P010Full => &self.textures[..2],
        };
        let mut total = 0u64;
        for t in planes {
            let bpp = u64::from(t.format().block_copy_size(None).unwrap_or(4));
            let layers = u64::from(t.depth_or_array_layers().max(1));
            let mut mip_sum = 0u64;
            for m in 0..t.mip_level_count().max(1) {
                let mw = u64::from(t.width().checked_shr(m).unwrap_or(0).max(1));
                let mh = u64::from(t.height().checked_shr(m).unwrap_or(0).max(1));
                mip_sum = mip_sum.saturating_add(mw.saturating_mul(mh).saturating_mul(bpp));
            }
            total = total.saturating_add(mip_sum.saturating_mul(layers));
        }
        (total, planes.len() as u32)
    }
}

/// Exact logical bytes and distinct plane count for one pooled `CopySlot::textures` pair.
/// Single-plane slots store `[t0.clone(), t0]`; count `textures[1]` only when distinct.
#[cfg(any(target_os = "windows", target_os = "linux", test))]
pub(crate) fn copy_slot_bytes(textures: &[rune_gpu::Texture; 2]) -> (u64, u32) {
    let tex_bytes = |t: &rune_gpu::Texture| {
        let bpp = u64::from(t.format().block_copy_size(None).unwrap_or(4));
        u64::from(t.width()).saturating_mul(u64::from(t.height())).saturating_mul(bpp)
    };
    let b0 = tex_bytes(&textures[0]);
    if textures[0] == textures[1] {
        (b0, 1)
    } else {
        (b0.saturating_add(tex_bytes(&textures[1])), 2)
    }
}

pub(super) fn needs_submit_tracking(imported: &Imported) -> bool {
    if imported._lease.is_some() {
        return true;
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    if let Source::PixelBuffer(b) = &imported.frame.source && b.needs_gpu_wait() {
        return true;
    }
    #[cfg(target_os = "windows")]
    if matches!(imported.frame.source, Source::Decoded(..)) {
        return true;
    }
    #[cfg(target_os = "windows")]
    if let Source::Shared(t) = &imported.frame.source && t.is_direct_sampled() {
        return true;
    }
    #[cfg(target_os = "linux")]
    if matches!(imported.frame.source, Source::Dmabuf(..)) {
        return true;
    }
    #[cfg(target_os = "android")]
    if matches!(imported.frame.source, Source::HardwareBuffer(..)) {
        return true;
    }
    false
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(super) fn stage_wgpu_waits<'a>(
    queue: &rune_gpu::Queue,
    frames: impl IntoIterator<Item = &'a Arc<Imported>>,
) {
    let mut seen: Vec<usize> = Vec::new();
    for imp in frames {
        let ptr = Arc::as_ptr(&imp.frame).addr();
        if seen.contains(&ptr) { continue; }
        if let Source::PixelBuffer(b) = &imp.frame.source && b.stage_wgpu_wait(queue) {
            seen.push(ptr);
        }
    }
}

/// Platform-specific Vulkan direct-sample barrier command buffers bracketing a render or
/// standalone compositor submission (Linux dmabuf and Android `AHardwareBuffer`).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) struct DirectSubmitBarriers {
    #[cfg(target_os = "linux")]
    inner: Option<linux::DirectBarriers>,
    #[cfg(target_os = "android")]
    inner: Option<android::DirectBarriers>,
}

/// Keeps staged binary `sync_file` wait semaphores alive until the GPU submission completes.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) struct DirectSubmitSems(#[allow(dead_code)] Option<Box<dyn Send + 'static>>);

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn prepare_direct_submit<'a>(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    frames: impl IntoIterator<Item = &'a Arc<Imported>>,
) -> (DirectSubmitBarriers, DirectSubmitSems) {
    #[cfg(target_os = "linux")]
    {
        let (inner, sems) = linux::prepare_direct_submit(
            device,
            queue,
            frames.into_iter().filter_map(|imp| match &imp.frame.source {
                Source::Dmabuf(d) => Some(d),
                _ => None,
            }),
        );
        (
            DirectSubmitBarriers { inner },
            DirectSubmitSems(sems.map(|g| Box::new(g) as Box<dyn Send + 'static>)),
        )
    }
    #[cfg(target_os = "android")]
    {
        let (inner, sems) = android::prepare_direct_submit(
            device,
            queue,
            frames.into_iter().filter_map(|imp| match &imp.frame.source {
                Source::HardwareBuffer(b) => Some(b),
                _ => None,
            }),
        );
        (
            DirectSubmitBarriers { inner },
            DirectSubmitSems(sems.map(|g| Box::new(g) as Box<dyn Send + 'static>)),
        )
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn submit_with_direct_barriers(
    queue: &rune_gpu::Queue,
    encoder: rune_gpu::CommandEncoder,
    barriers: DirectSubmitBarriers,
) -> rune_gpu::SubmissionIndex {
    #[cfg(target_os = "linux")]
    {
        linux::submit_with_barriers(queue, encoder, barriers.inner)
    }
    #[cfg(target_os = "android")]
    {
        android::submit_with_barriers(queue, encoder, barriers.inner)
    }
}
