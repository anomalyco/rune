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
        BoundedList<(UberKey, rune_gpu::TextureFormat), rune_gpu::RenderPipeline>,
    pub(super) compact_glyph_unfaded_pipelines:
        BoundedList<(UberKey, rune_gpu::TextureFormat), rune_gpu::RenderPipeline>,
    pub(super) compact_glyph_lcd_pipelines:
        BoundedList<(UberKey, rune_gpu::TextureFormat), rune_gpu::RenderPipeline>,
    pub(super) compact_glyph_lcd_unfaded_pipelines:
        BoundedList<(UberKey, rune_gpu::TextureFormat), rune_gpu::RenderPipeline>,
    pub(super) compact_glyph_lcd_gray_pipelines:
        BoundedList<(UberKey, rune_gpu::TextureFormat), rune_gpu::RenderPipeline>,
    pub(super) backdrop_filter_base: BoundedList<(UberKey, bool), BackdropFilterBase>,
    pub(super) backdrop_filter_pipelines:
        BoundedList<(UberKey, rune_gpu::TextureFormat, bool), BackdropFilterPipelines>,
    #[cfg(target_os = "windows")]
    pub(super) warp_layer_composites:
        BoundedList<(rune_gpu::TextureFormat, rune_gpu::BlendState), rune_gpu::RenderPipeline>,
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
        let count = self.compact_glyph_base.len()
            + self.compact_glyph_pipelines.len()
            + self.compact_glyph_unfaded_pipelines.len()
            + self.compact_glyph_lcd_pipelines.len()
            + self.compact_glyph_lcd_unfaded_pipelines.len()
            + self.compact_glyph_lcd_gray_pipelines.len()
            + self.backdrop_filter_base.len()
            + self.backdrop_filter_pipelines.len();
        #[cfg(target_os = "windows")]
        let count = count + self.warp_layer_composites.len();
        count
    }

    pub(super) fn container_bytes(&self) -> usize {
        let lb = |len: usize, elem: usize| len.saturating_mul(elem);
        let bytes = lb(self.compact_glyph_base.entries.capacity(), std::mem::size_of::<(UberKey, CompactGlyphBase)>())
            .saturating_add(lb(self.compact_glyph_pipelines.entries.capacity(), std::mem::size_of::<((UberKey, rune_gpu::TextureFormat), rune_gpu::RenderPipeline)>()))
            .saturating_add(lb(self.compact_glyph_unfaded_pipelines.entries.capacity(), std::mem::size_of::<((UberKey, rune_gpu::TextureFormat), rune_gpu::RenderPipeline)>()))
            .saturating_add(lb(self.compact_glyph_lcd_pipelines.entries.capacity(), std::mem::size_of::<((UberKey, rune_gpu::TextureFormat), rune_gpu::RenderPipeline)>()))
            .saturating_add(lb(self.compact_glyph_lcd_unfaded_pipelines.entries.capacity(), std::mem::size_of::<((UberKey, rune_gpu::TextureFormat), rune_gpu::RenderPipeline)>()))
            .saturating_add(lb(self.compact_glyph_lcd_gray_pipelines.entries.capacity(), std::mem::size_of::<((UberKey, rune_gpu::TextureFormat), rune_gpu::RenderPipeline)>()))
            .saturating_add(lb(self.backdrop_filter_base.entries.capacity(), std::mem::size_of::<((UberKey, bool), BackdropFilterBase)>()))
            .saturating_add(lb(self.backdrop_filter_pipelines.entries.capacity(), std::mem::size_of::<((UberKey, rune_gpu::TextureFormat, bool), BackdropFilterPipelines)>()));
        #[cfg(target_os = "windows")]
        let bytes = bytes.saturating_add(lb(
            self.warp_layer_composites.entries.capacity(),
            std::mem::size_of::<((rune_gpu::TextureFormat, rune_gpu::BlendState), rune_gpu::RenderPipeline)>(),
        ));
        bytes
    }

    pub(super) fn pipeline_count(&self) -> usize {
        let count = self.compact_glyph_pipelines.entries.len()
            + self.compact_glyph_unfaded_pipelines.entries.len()
            + self.compact_glyph_lcd_pipelines.entries.len()
            + self.compact_glyph_lcd_unfaded_pipelines.entries.len()
            + self.compact_glyph_lcd_gray_pipelines.entries.len()
            + self.backdrop_filter_pipelines.entries.len() * 2;
        #[cfg(target_os = "windows")]
        let count = count + self.warp_layer_composites.entries.len();
        count
    }

    pub(super) fn shader_module_count(&self, count_fn: fn(&dxbc::Shaders) -> usize) -> usize {
        let compact: usize = self
            .compact_glyph_base
            .entries
            .iter()
            .map(|(_, b)| {
                b.shaders.as_ref().map_or(0, count_fn)
                    + b.unfaded_shaders.as_ref().map_or(0, count_fn)
                    + b.lcd_shaders.as_ref().map_or(0, count_fn)
                    + b.lcd_unfaded_shaders.as_ref().map_or(0, count_fn)
                    + b.lcd_gray_shaders.as_ref().map_or(0, count_fn)
            })
            .sum();
        let filter: usize = self
            .backdrop_filter_base
            .entries
            .iter()
            .filter_map(|(_, b)| b.shaders.as_ref())
            .map(count_fn)
            .sum();
        compact + filter
    }

    pub(super) fn layout_count(&self) -> usize {
        self.compact_glyph_base.entries.len() * 2 + self.backdrop_filter_base.entries.len() * 2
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
    compact_glyph_pipelines: get_compact_glyph_pipeline / put_compact_glyph_pipeline (uber: UberKey, format: rune_gpu::TextureFormat) -> rune_gpu::RenderPipeline;
    compact_glyph_unfaded_pipelines: get_compact_glyph_unfaded_pipeline / put_compact_glyph_unfaded_pipeline (uber: UberKey, format: rune_gpu::TextureFormat) -> rune_gpu::RenderPipeline;
    compact_glyph_lcd_pipelines: get_compact_glyph_lcd_pipeline / put_compact_glyph_lcd_pipeline (uber: UberKey, format: rune_gpu::TextureFormat) -> rune_gpu::RenderPipeline;
    compact_glyph_lcd_unfaded_pipelines: get_compact_glyph_lcd_unfaded_pipeline / put_compact_glyph_lcd_unfaded_pipeline (uber: UberKey, format: rune_gpu::TextureFormat) -> rune_gpu::RenderPipeline;
    compact_glyph_lcd_gray_pipelines: get_compact_glyph_lcd_gray_pipeline / put_compact_glyph_lcd_gray_pipeline (uber: UberKey, format: rune_gpu::TextureFormat) -> rune_gpu::RenderPipeline;
    backdrop_filter_base: get_backdrop_filter_base / put_backdrop_filter_base (uber: UberKey, precompiled: bool) -> BackdropFilterBase;
    backdrop_filter_pipelines: get_backdrop_filter_pipeline / put_backdrop_filter_pipeline (uber: UberKey, format: rune_gpu::TextureFormat, precompiled: bool) -> BackdropFilterPipelines;
}

#[cfg(target_os = "windows")]
impl DevicePipelineCache {
    /// Looks up a Windows DX12 WARP `PINNED_SLOT_LAYER` composite pipeline in its dedicated family
    /// (kept separate from `uber_pipelines` so pinned-layer PSOs never alias full uber PSOs).
    #[doc(hidden)]
    pub fn get_warp_layer_composite(
        &self,
        format: rune_gpu::TextureFormat,
        blend: rune_gpu::BlendState,
    ) -> Option<rune_gpu::RenderPipeline> {
        self.read(|s| s.compact.warp_layer_composites.get(&(format, blend))).flatten()
    }

    /// Inserts a Windows DX12 WARP `PINNED_SLOT_LAYER` composite pipeline into its dedicated
    /// bounded family, dropping any displaced handle outside the cache lock.
    #[doc(hidden)]
    pub fn put_warp_layer_composite(
        &self,
        format: rune_gpu::TextureFormat,
        blend: rune_gpu::BlendState,
        value: rune_gpu::RenderPipeline,
    ) {
        let displaced = self.write(|s| {
            s.note_compiled();
            s.compact.warp_layer_composites.insert((format, blend), value)
        });
        drop(displaced);
    }
}
