//! Compact glyph and filtered backdrop-blur entries for [`super::DevicePipelineCache`].

use super::{
    BackdropFilterBase, BackdropFilterPipelines, BoundedList, CompactGlyphBase,
    DevicePipelineCache, UberKey,
};
use crate::dxbc;

#[derive(Default)]
pub(super) struct CompactStore {
    pub(super) compact_glyph_base: BoundedList<UberKey, CompactGlyphBase>,
    pub(super) compact_glyph_pipelines:
        BoundedList<(UberKey, wgpu::TextureFormat), wgpu::RenderPipeline>,
    pub(super) compact_glyph_unfaded_pipelines:
        BoundedList<(UberKey, wgpu::TextureFormat), wgpu::RenderPipeline>,
    pub(super) compact_glyph_lcd_pipelines:
        BoundedList<(UberKey, wgpu::TextureFormat), wgpu::RenderPipeline>,
    pub(super) compact_glyph_lcd_unfaded_pipelines:
        BoundedList<(UberKey, wgpu::TextureFormat), wgpu::RenderPipeline>,
    pub(super) compact_glyph_lcd_gray_pipelines:
        BoundedList<(UberKey, wgpu::TextureFormat), wgpu::RenderPipeline>,
    pub(super) backdrop_filter_base: BoundedList<(UberKey, bool), BackdropFilterBase>,
    pub(super) backdrop_filter_pipelines:
        BoundedList<(UberKey, wgpu::TextureFormat, bool), BackdropFilterPipelines>,
}

impl CompactStore {
    pub(super) fn purge_shaders(&mut self, dropped: &mut Vec<dxbc::Shaders>) {
        for (_, b) in &mut self.compact_glyph_base.entries {
            if let Some(sh) = b.shaders.take() {
                dropped.push(sh);
            }
            b.shaders_precompiled = false;
            if let Some(sh) = b.unfaded_shaders.take() {
                dropped.push(sh);
            }
            b.unfaded_shaders_precompiled = false;
            if let Some(sh) = b.lcd_shaders.take() {
                dropped.push(sh);
            }
            b.lcd_shaders_precompiled = false;
            if let Some(sh) = b.lcd_unfaded_shaders.take() {
                dropped.push(sh);
            }
            b.lcd_unfaded_shaders_precompiled = false;
            if let Some(sh) = b.lcd_gray_shaders.take() {
                dropped.push(sh);
            }
            b.lcd_gray_shaders_precompiled = false;
        }
        for (_, b) in &mut self.backdrop_filter_base.entries {
            if let Some(sh) = b.shaders.take() {
                dropped.push(sh);
            }
            b.shaders_precompiled = false;
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn total_entries(&self) -> usize {
        self.compact_glyph_base.len()
            + self.compact_glyph_pipelines.len()
            + self.compact_glyph_unfaded_pipelines.len()
            + self.compact_glyph_lcd_pipelines.len()
            + self.compact_glyph_lcd_unfaded_pipelines.len()
            + self.compact_glyph_lcd_gray_pipelines.len()
            + self.backdrop_filter_base.len()
            + self.backdrop_filter_pipelines.len()
    }
}

macro_rules! compact_accessors {
    ($(
        $field:ident : $get:ident / $put:ident ($($arg:ident : $ty:ty),*) -> $value:ty;
    )*) => {
        impl DevicePipelineCache {
            $(
                pub fn $get(&self, $($arg: $ty),*) -> Option<$value> {
                    self.read(|s| s.compact.$field.get(&($($arg),*))).flatten()
                }
                pub fn $put(&self, $($arg: $ty),*, value: $value) {
                    let displaced = self.write(|s| {
                        s.note_compiled();
                        s.compact.$field.insert(($($arg),*), value)
                    });
                    drop(displaced);
                }
            )*
        }
    };
}

compact_accessors! {
    compact_glyph_base: get_compact_glyph_base / put_compact_glyph_base (uber: UberKey) -> CompactGlyphBase;
    compact_glyph_pipelines: get_compact_glyph_pipeline / put_compact_glyph_pipeline (uber: UberKey, format: wgpu::TextureFormat) -> wgpu::RenderPipeline;
    compact_glyph_unfaded_pipelines: get_compact_glyph_unfaded_pipeline / put_compact_glyph_unfaded_pipeline (uber: UberKey, format: wgpu::TextureFormat) -> wgpu::RenderPipeline;
    compact_glyph_lcd_pipelines: get_compact_glyph_lcd_pipeline / put_compact_glyph_lcd_pipeline (uber: UberKey, format: wgpu::TextureFormat) -> wgpu::RenderPipeline;
    compact_glyph_lcd_unfaded_pipelines: get_compact_glyph_lcd_unfaded_pipeline / put_compact_glyph_lcd_unfaded_pipeline (uber: UberKey, format: wgpu::TextureFormat) -> wgpu::RenderPipeline;
    compact_glyph_lcd_gray_pipelines: get_compact_glyph_lcd_gray_pipeline / put_compact_glyph_lcd_gray_pipeline (uber: UberKey, format: wgpu::TextureFormat) -> wgpu::RenderPipeline;
    backdrop_filter_base: get_backdrop_filter_base / put_backdrop_filter_base (uber: UberKey, precompiled: bool) -> BackdropFilterBase;
    backdrop_filter_pipelines: get_backdrop_filter_pipeline / put_backdrop_filter_pipeline (uber: UberKey, format: wgpu::TextureFormat, precompiled: bool) -> BackdropFilterPipelines;
}

impl DevicePipelineCache {
    /// Resolves the cached [`UberKey`] whose uber `BindGroupLayout` equals `bgl`.
    pub fn uber_key_for_bind_layout(&self, bgl: &wgpu::BindGroupLayout) -> Option<UberKey> {
        self.read(|s| {
            s.ubers
                .entries
                .iter()
                .find(|(_, u)| u.bind_layout == *bgl)
                .map(|(k, _)| *k)
        })
        .flatten()
    }
}
