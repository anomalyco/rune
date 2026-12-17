//! Verifies that `NativeSurface`'s `ExternalTexture` types, pure descriptor builder, and accessor
//! methods are publicly reachable from outside `rune_media_surface` without `unsafe`.

#![forbid(unsafe_code)]

use rune_media_surface::native_surface::{
    ColorGamut, ColorInfo, ExternalSurface, ExternalTextureColorSpace, ExternalTextureOptions,
    Format, ImportedSurface, Matrix, NativeSurface, Orient, SurfaceImporter, SurfaceRenderer,
    Transfer, external_texture_descriptor,
};

#[test]
fn public_external_texture_descriptor_and_types() {
    let opts = ExternalTextureOptions::new()
        .with_color_space(ExternalTextureColorSpace::LinearSrgb)
        .with_apply_orient(true);
    let desc = external_texture_descriptor(
        [16, 8],
        Format::Nv12Video,
        ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::DisplayP3 },
        Orient::ROTATE_90_CW,
        false,
        opts,
        Some("public-api-check"),
    )
    .unwrap();
    assert_eq!([desc.width, desc.height], [8, 16]);
    assert_eq!(desc.format, rune_gpu::ExternalTextureFormat::Nv12);

    // Compile-time signature check for every public entry point (no GPU required).
    let _native: fn(&NativeSurface, &mut SurfaceImporter, &rune_gpu::Queue) -> Result<Option<ExternalSurface>, String> =
        NativeSurface::external_texture;
    let _native_with: fn(&NativeSurface, &mut SurfaceImporter, &rune_gpu::Queue, ExternalTextureOptions) -> Result<Option<ExternalSurface>, String> =
        NativeSurface::external_texture_with;
    let _imp: fn(&mut SurfaceImporter, &rune_gpu::Queue, &NativeSurface) -> Result<Option<ExternalSurface>, String> =
        SurfaceImporter::import_external;
    let _imp_with: fn(&mut SurfaceImporter, &rune_gpu::Queue, &NativeSurface, ExternalTextureOptions) -> Result<Option<ExternalSurface>, String> =
        SurfaceImporter::import_external_with;
    let _surf: fn(&ImportedSurface, &rune_gpu::Device) -> Result<ExternalSurface, String> =
        ImportedSurface::external_texture;
    let _surf_with: fn(&ImportedSurface, &rune_gpu::Device, ExternalTextureOptions) -> Result<ExternalSurface, String> =
        ImportedSurface::external_texture_with;
    let _ren: fn(&mut SurfaceRenderer, &rune_gpu::Queue, &NativeSurface) -> Result<Option<ExternalSurface>, String> =
        SurfaceRenderer::surface_external_texture;
    let _ren_with: fn(&mut SurfaceRenderer, &rune_gpu::Queue, &NativeSurface, ExternalTextureOptions) -> Result<Option<ExternalSurface>, String> =
        SurfaceRenderer::surface_external_texture_with;
}
