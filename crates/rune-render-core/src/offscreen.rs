//! Offscreen render targets with optional CPU staging readback.

/// An offscreen render target with optional CPU readback.
///
/// Targets created with [`Offscreen::new`] or [`Offscreen::with_format`] own a GPU texture and a
/// matching staging readback buffer. Targets created with [`Offscreen::from_texture`] wrap a
/// caller-supplied GPU texture without allocating a staging buffer or encoding a readback copy
/// unless opted in via [`Offscreen::with_readback`].
pub struct Offscreen {
    texture: rune_staging::OwnedTexture,
    pub view: rune_gpu::TextureView,
    readback: Option<rune_staging::Readback>,
    pub width: u32,
    pub height: u32,
}

/// Default offscreen target format (`Rgba8Unorm`), matching Rune's default sRGB-encoded blending.
pub const OFFSCREEN_FORMAT: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Rgba8Unorm;

/// Linear-light offscreen target format (`Rgba8UnormSrgb`), where the GPU encodes linear
/// premultiplied fragments to sRGB on write.
pub const OFFSCREEN_FORMAT_LINEAR: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Rgba8UnormSrgb;

impl Offscreen {
    /// Creates an offscreen target in [`OFFSCREEN_FORMAT`] (`Rgba8Unorm`) for sRGB-encoded blending.
    pub fn new(device: &rune_gpu::Device, width: u32, height: u32) -> Offscreen {
        Self::with_format(device, width, height, OFFSCREEN_FORMAT)
    }

    /// Creates an offscreen target in `format` (for example [`OFFSCREEN_FORMAT_LINEAR`] for
    /// linear-light blending, or `wgpu::TextureFormat::Bgra8Unorm`).
    pub fn with_format(
        device: &rune_gpu::Device,
        width: u32,
        height: u32,
        format: rune_gpu::TextureFormat,
    ) -> Offscreen {
        let texture = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("offscreen"),
            size: rune_gpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let bytes_per_pixel = format.block_copy_size(None).unwrap_or(4);
        let readback =
            rune_staging::Readback::new(device, "readback", width, height, bytes_per_pixel);
        Offscreen {
            texture: texture.into(),
            view,
            readback: Some(readback),
            width,
            height,
        }
    }

    /// Wraps a caller-supplied 2D [`wgpu::Texture`] as a GPU-resident offscreen target without
    /// allocating a CPU staging buffer or performing a readback copy.
    ///
    /// # Panics
    ///
    /// Panics if `texture` is not a non-empty 2D texture with
    /// [`wgpu::TextureUsages::RENDER_ATTACHMENT`].
    pub fn from_texture(texture: rune_gpu::Texture) -> Offscreen {
        assert_eq!(
            texture.dimension(),
            rune_gpu::TextureDimension::D2,
            "Offscreen::from_texture requires a 2D texture, got {:?}",
            texture.dimension(),
        );
        let size = texture.size();
        assert!(
            size.width > 0 && size.height > 0,
            "Offscreen::from_texture requires non-zero dimensions, got {}x{}",
            size.width,
            size.height,
        );
        assert!(
            texture
                .usage()
                .contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT),
            "Offscreen::from_texture requires TextureUsages::RENDER_ATTACHMENT (got {:?})",
            texture.usage(),
        );
        let view = texture.create_view(&Default::default());
        Offscreen {
            texture: texture.into(),
            view,
            readback: None,
            width: size.width,
            height: size.height,
        }
    }

    /// Allocates a CPU staging readback buffer for this target if it does not already have one
    /// (for example after [`Offscreen::from_texture`]).
    ///
    /// # Panics
    ///
    /// Panics if the underlying texture lacks [`wgpu::TextureUsages::COPY_SRC`].
    pub fn with_readback(mut self, device: &rune_gpu::Device) -> Offscreen {
        if self.readback.is_none() {
            assert!(
                self.texture.usage().contains(rune_gpu::TextureUsages::COPY_SRC),
                "Offscreen::with_readback requires TextureUsages::COPY_SRC (got {:?})",
                self.texture.usage(),
            );
            let bytes_per_pixel = self.texture.format().block_copy_size(None).unwrap_or(4);
            self.readback = Some(rune_staging::Readback::new(
                device,
                "readback",
                self.width,
                self.height,
                bytes_per_pixel,
            ));
        }
        self
    }

    /// Returns `true` if this target owns a CPU staging readback buffer.
    #[inline]
    pub fn has_readback(&self) -> bool {
        self.readback.is_some()
    }

    /// Texture format this offscreen target was created with.
    pub fn format(&self) -> rune_gpu::TextureFormat {
        self.texture.format()
    }

    /// Encodes a copy from this target's texture into its CPU staging readback buffer when one is
    /// allocated. No-op for [`Offscreen::from_texture`] targets without [`Self::with_readback`].
    pub fn copy(&self, encoder: &mut rune_gpu::CommandEncoder) {
        if let Some(readback) = &self.readback {
            readback.copy_from(encoder, &self.texture);
        }
    }

    /// Returns a reference to the underlying offscreen [`wgpu::Texture`].
    pub fn texture(&self) -> &rune_gpu::Texture {
        &self.texture
    }

    /// Consumes this offscreen target and returns ownership of the underlying [`wgpu::Texture`].
    pub fn into_texture(self) -> rune_gpu::Texture {
        self.texture.into_inner()
    }

    /// Tightly packed pixel bytes (`width * height * bytes_per_pixel`, sRGB RGBA8 for
    /// [`OFFSCREEN_FORMAT`]) after `copy` was submitted.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn read(&self, device: &rune_gpu::Device) -> Vec<u8> {
        let readback = self.readback.as_ref().expect(
            "Offscreen created via Offscreen::from_texture has no CPU readback buffer; call with_readback(device) first",
        );
        readback
            .buffer()
            .slice(..)
            .map_async(rune_gpu::MapMode::Read, |_| {});
        rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
        readback.take_mapped()
    }

    #[cfg(target_arch = "wasm32")]
    pub fn read(&self, _: &rune_gpu::Device) -> Vec<u8> {
        panic!("blocking GPU readback is unsupported on web")
    }
}
