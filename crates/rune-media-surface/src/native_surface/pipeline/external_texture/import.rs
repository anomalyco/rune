//! Wraps imported frame planes in a device-backed external texture.

use super::*;

const DEFAULT_LABEL: rune_gpu::Label<'static> = Some("native surface external texture");

impl ImportedSurface {
    /// Builds the `rune_gpu::ExternalTextureDescriptor` corresponding to this imported frame and
    /// `options`, without allocating any GPU resource.
    pub fn external_texture_descriptor<'a>(
        &self,
        options: ExternalTextureOptions,
        label: rune_gpu::Label<'a>,
    ) -> Result<rune_gpu::ExternalTextureDescriptor<'a>, String> {
        external_texture_descriptor(
            self.size(),
            self.format(),
            self.color(),
            self.orient(),
            self.mirrored(),
            options,
            label,
        )
    }

    /// Wraps this imported frame's plane texture(s) as a `rune_gpu::ExternalTexture` using default
    /// options ([`ExternalTextureColorSpace::LinearSrgb`] with `orient` and `mirrored` applied,
    /// matching [`SurfaceRenderer`]'s own draw).
    ///
    /// `device` must be the same `rune_gpu::Device` this frame was imported onto, and must have
    /// `rune_gpu::Features::EXTERNAL_TEXTURE` enabled.
    pub fn external_texture(&self, device: &rune_gpu::Device) -> Result<ExternalSurface, String> {
        self.external_texture_with(device, ExternalTextureOptions::default())
    }

    /// Like [`Self::external_texture`], with explicit [`ExternalTextureOptions`].
    ///
    /// `device` must be the same `rune_gpu::Device` this frame was imported onto, and must have
    /// `rune_gpu::Features::EXTERNAL_TEXTURE` enabled.
    pub fn external_texture_with(
        &self,
        device: &rune_gpu::Device,
        options: ExternalTextureOptions,
    ) -> Result<ExternalSurface, String> {
        require_external_texture_support(device)?;
        let desc = self.external_texture_descriptor(options, DEFAULT_LABEL)?;
        let texture = match self.planes() {
            [plane0] => {
                let view0 = plane0.create_view(&rune_gpu::TextureViewDescriptor::default());
                device.create_external_texture(&desc, &[&view0])
            }
            [plane0, plane1] => {
                let view0 = plane0.create_view(&rune_gpu::TextureViewDescriptor::default());
                let view1 = plane1.create_view(&rune_gpu::TextureViewDescriptor::default());
                device.create_external_texture(&desc, &[&view0, &view1])
            }
            other => {
                return Err(format!(
                    "unexpected imported plane count {} for {:?}",
                    other.len(),
                    self.format()
                ));
            }
        };
        Ok(ExternalSurface {
            texture,
            surface: self.clone(),
            dimensions: [desc.width, desc.height],
            external_format: desc.format,
            options,
        })
    }
}

impl SurfaceImporter {
    /// Imports `surface`'s current frame onto this importer's device and wraps it as an
    /// [`ExternalSurface`] (`rune_gpu::ExternalTexture`) with default options
    /// ([`ExternalTextureColorSpace::LinearSrgb`], orientation and mirroring applied).
    ///
    /// Returns `Ok(None)` when `surface` has no frame, `Ok(Some(_))` when a frame is present, or
    /// `Err` if the device lacks `rune_gpu::Features::EXTERNAL_TEXTURE`, the frame's transfer curve
    /// is incompatible with the target color space, or frame import fails.
    ///
    /// Feature and option errors do not overwrite [`NativeSurface::last_error`].
    pub fn import_external(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: &NativeSurface,
    ) -> Result<Option<ExternalSurface>, String> {
        self.import_external_with(queue, surface, ExternalTextureOptions::default())
    }

    /// Like [`Self::import_external`], with explicit [`ExternalTextureOptions`].
    pub fn import_external_with(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: &NativeSurface,
        options: ExternalTextureOptions,
    ) -> Result<Option<ExternalSurface>, String> {
        if let Some((frame, _, _)) = surface.latest_snapshot() {
            require_external_texture_support(self.device())?;
            validate_transfer_for_color_space(frame.color.transfer, options.color_space)?;
        }
        let Some(imported) = self.import(queue, surface)? else {
            return Ok(None);
        };
        imported.external_texture_with(self.device(), options).map(Some)
    }
}
