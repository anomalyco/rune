//! Glyph atlas, Windfoil outline storage and filling, SVG icon rasterization, platform glyph
//! rasterizers, and [`raster::RasterState`] for Rune.

#[doc(hidden)]
pub mod atlas;
#[cfg(any(feature = "icons", test))]
#[doc(hidden)]
pub mod icon;
#[cfg(not(any(feature = "icons", test)))]
#[doc(hidden)]
#[path = "icon/stub.rs"]
pub mod icon;
#[doc(hidden)]
pub mod outline;
mod paint_impl;
#[doc(hidden)]
pub mod raster;

#[cfg(target_os = "windows")]
use rune_core::dwrite_com;
use rune_core::hash_usable_cap;
use rune_svg::path_stroke;
use rune_text_fonts as fonts;
use rune_text_types::profile;

use {
    atlas::{
        ATLAS_SIZE, Atlas, AtlasBacking, AtlasGlyph, ColorGlyph, GlyphKey, GlyphQuad, IconKey,
        Rasterized, fill::QueuedFill, place::Face,
    },
    fonts::collection::FontCollection as Collection,
    icon::{
        Icon, IconCacheKey,
        anim::{AnimatedQuad, PlaybackInput},
        color::IconKind,
    },
    outline::Outline,
    raster::{
        coretext_match::{self, FontSmoothing},
        effects::GlyphEffect,
        macos::{self, smoothing::ApplePipeline},
        subpixel::SubpixelOrder,
        windows,
    },
    rune_core::{HashMap as FxHashMap, HashSet as FxHashSet},
    rune_motion::{AnimPlayback, AnimRate},
    rune_text_types::span::{ColorSpan, Span},
    std::collections::HashMap,
};
