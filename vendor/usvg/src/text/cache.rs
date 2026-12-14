// Copyright 2026 the Resvg Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use std::collections::HashMap;
use std::sync::Arc;

use fontdb::{Database, ID};
use skrifa::bitmap::{BitmapData, BitmapFormat};
use skrifa::instance::{Location, LocationRef, Size as SkrifaSize};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::TableProvider as _;
use skrifa::raw::types::Matrix;
use skrifa::setting::VariationSetting;
use skrifa::string::StringId;
use skrifa::{MetadataProvider as _, Tag};
use svgtypes::Color;
use tiny_skia_path::{NonZeroRect, Size, Transform};
use xmlwriter::XmlWriter;

use super::colr::GlyphPainter;
use super::layout::ResolvedFont;
use crate::parser::OptionLog;
use crate::{
    Font, FontOpticalSizing, FontVariation, GlyphId, Image, ImageKind, ImageRendering, Node,
    Options, Tree,
};

pub(crate) struct FontCache {
    /// This fontdb is initialized from [`Options::fontdb`](crate::Options::fontdb) and then
    /// populated over the course of conversion.
    pub(crate) fontdb: Arc<Database>,
    pub(crate) resolved: HashMap<Font, Arc<ResolvedFont>>,
    // `None` marks faces that failed to load, so they are not read again.
    loaded: HashMap<ID, Option<LoadedFont>>,
}

enum FontData {
    Shared(Arc<dyn AsRef<[u8]> + Send + Sync>),
    Owned(Vec<u8>),
}

impl AsRef<[u8]> for FontData {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Shared(data) => (**data).as_ref(),
            Self::Owned(data) => data.as_slice(),
        }
    }
}

pub(crate) struct LoadedFont {
    data: FontData,
    face_index: u32,
    shaper_data: harfrust::ShaperData,
    instances: HashMap<Vec<FontVariation>, FontInstance>,
    svg: HashMap<GlyphId, Option<Node>>,
    raster: HashMap<GlyphId, Option<BitmapImage>>,
}

pub(crate) struct FontInstance {
    pub(crate) location: Location,
    pub(crate) shaper_instance: Option<harfrust::ShaperInstance>,
    pub(crate) plans: Vec<harfrust::ShapePlan>,
    outlines: HashMap<GlyphId, Option<tiny_skia_path::Path>>,
    colr: HashMap<GlyphId, Option<Tree>>,
}

#[derive(Clone)]
pub(crate) struct BitmapImage {
    pub(crate) image: Image,
    pub(crate) x: i16,
    pub(crate) y: i16,
    pub(crate) pixels_per_em: u16,
    pub(crate) bearing_x: f32,
    pub(crate) bearing_y: f32,
    pub(crate) is_sbix: bool,
}

impl FontCache {
    pub(crate) fn new(fontdb: Arc<Database>) -> Self {
        Self {
            fontdb,
            resolved: HashMap::new(),
            loaded: HashMap::new(),
        }
    }

    pub(crate) fn load(&mut self, id: ID) -> Option<&mut LoadedFont> {
        let fontdb = &self.fontdb;
        self.loaded
            .entry(id)
            .or_insert_with(|| LoadedFont::new(id, fontdb))
            .as_mut()
    }

    pub(crate) fn outline(
        &mut self,
        id: ID,
        glyph: GlyphId,
        variations: impl IntoIterator<Item = FontVariation>,
    ) -> Option<tiny_skia_path::Path> {
        let (font_ref, _, instance) = self.load(id)?.shaper_parts(variations)?;
        let location = &instance.location;
        instance
            .outlines
            .entry(glyph)
            .or_insert_with(|| outline(&font_ref, location, glyph))
            .clone()
    }

    pub(crate) fn colr(
        &mut self,
        id: ID,
        glyph: GlyphId,
        variations: impl IntoIterator<Item = FontVariation>,
    ) -> Option<Tree> {
        let loaded = self.load(id)?;
        if loaded.font_ref()?.colr().is_err() {
            return None;
        }

        let (font_ref, _, instance) = loaded.shaper_parts(variations)?;
        let location = &instance.location;
        instance
            .colr
            .entry(glyph)
            .or_insert_with(|| colr(&font_ref, location, glyph))
            .clone()
    }

    pub(crate) fn svg(&mut self, id: ID, glyph: GlyphId) -> Option<Node> {
        let loaded = self.load(id)?;
        let font_ref = skrifa::FontRef::from_index(loaded.data.as_ref(), loaded.face_index).ok()?;
        if font_ref.svg().is_err() {
            return None;
        }

        loaded
            .svg
            .entry(glyph)
            .or_insert_with(|| svg(&font_ref, glyph))
            .clone()
    }

    pub(crate) fn raster(&mut self, id: ID, glyph: GlyphId) -> Option<BitmapImage> {
        let loaded = self.load(id)?;
        let font_ref = skrifa::FontRef::from_index(loaded.data.as_ref(), loaded.face_index).ok()?;
        if font_ref.bitmap_strikes().is_empty() {
            return None;
        }

        loaded
            .raster
            .entry(glyph)
            .or_insert_with(|| raster(&font_ref, glyph))
            .clone()
    }
}

impl LoadedFont {
    fn new(id: ID, fontdb: &Database) -> Option<Self> {
        // Share the font data if it is already in memory, otherwise copy it.
        let (data, face_index) = match fontdb.face_source(id)? {
            (fontdb::Source::Binary(data), face_index) => (FontData::Shared(data), face_index),
            #[cfg(all(feature = "system-fonts", feature = "memmap-fonts"))]
            (fontdb::Source::SharedFile(_, data), face_index) => {
                (FontData::Shared(data), face_index)
            }
            #[allow(unreachable_patterns)]
            _ => fontdb.with_face_data(id, |data, face_index| {
                (FontData::Owned(data.to_vec()), face_index)
            })?,
        };
        let font_ref = skrifa::FontRef::from_index(data.as_ref(), face_index).ok()?;
        let shaper_data = harfrust::ShaperData::new(&font_ref);

        Some(Self {
            data,
            face_index,
            shaper_data,
            instances: HashMap::new(),
            svg: HashMap::new(),
            raster: HashMap::new(),
        })
    }

    fn font_ref(&self) -> Option<skrifa::FontRef<'_>> {
        skrifa::FontRef::from_index(self.data.as_ref(), self.face_index).ok()
    }

    pub(crate) fn shaper_parts(
        &mut self,
        variations: impl IntoIterator<Item = FontVariation>,
    ) -> Option<(
        skrifa::FontRef<'_>,
        &harfrust::ShaperData,
        &mut FontInstance,
    )> {
        let font_ref = skrifa::FontRef::from_index(self.data.as_ref(), self.face_index).ok()?;
        let key: Vec<FontVariation> = font_ref
            .axes()
            .filter(variations.into_iter().map(to_skrifa_variation))
            .map(|v| FontVariation::new(v.selector.to_be_bytes(), v.value))
            .collect();

        let instance = self.instances.entry(key).or_insert_with_key(|key| {
            let location = font_ref
                .axes()
                .location(key.iter().copied().map(to_skrifa_variation));
            let shaper_instance = (!key.is_empty()).then(|| {
                harfrust::ShaperInstance::from_variations(
                    &font_ref,
                    key.iter().copied().map(to_harfrust_variation),
                )
            });

            FontInstance {
                location,
                shaper_instance,
                plans: Vec::new(),
                outlines: HashMap::new(),
                colr: HashMap::new(),
            }
        });

        Some((font_ref, &self.shaper_data, instance))
    }
}

fn to_skrifa_variation(v: FontVariation) -> VariationSetting {
    VariationSetting::new(Tag::from_be_bytes(v.tag), v.value)
}

fn to_harfrust_variation(v: FontVariation) -> harfrust::Variation {
    harfrust::Variation {
        tag: harfrust::Tag::from_be_bytes(v.tag),
        value: v.value,
    }
}

/// Adds the `opsz` value that `font-optical-sizing: auto` implies, like browsers do.
///
/// It comes first, so that an `opsz` in `variations` overrides it.
pub(crate) fn with_optical_sizing(
    variations: &[FontVariation],
    optical_sizing: FontOpticalSizing,
    font_size: f32,
) -> impl Iterator<Item = FontVariation> + Clone + '_ {
    let auto_opsz = (optical_sizing == FontOpticalSizing::Auto)
        .then(|| FontVariation::new(*b"opsz", font_size));
    auto_opsz.into_iter().chain(variations.iter().copied())
}

#[derive(Default)]
struct PathBuilder {
    builder: tiny_skia_path::PathBuilder,
}

impl OutlinePen for PathBuilder {
    fn move_to(&mut self, x: f32, y: f32) {
        self.builder.move_to(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.builder.line_to(x, y);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.builder.quad_to(cx0, cy0, x, y);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.builder.cubic_to(cx0, cy0, cx1, cy1, x, y);
    }

    fn close(&mut self) {
        self.builder.close();
    }
}

#[inline(never)]
fn outline(
    font: &skrifa::FontRef<'_>,
    location: &Location,
    glyph_id: GlyphId,
) -> Option<tiny_skia_path::Path> {
    let outline = font.outline_glyphs().get(glyph_id.into())?;

    let mut builder = PathBuilder::default();
    outline
        .draw(
            DrawSettings::unhinted(SkrifaSize::unscaled(), location),
            &mut builder,
        )
        .ok()?;

    builder.builder.finish()
}

fn raster(font: &skrifa::FontRef<'_>, glyph_id: GlyphId) -> Option<BitmapImage> {
    let bitmap_strikes = font.bitmap_strikes();
    if bitmap_strikes.format() == Some(BitmapFormat::Sbix) {
        return sbix_raster(font, glyph_id);
    }

    // Unscaled selects the largest image available.
    let image = bitmap_strikes.glyph_for_size(SkrifaSize::unscaled(), glyph_id.into())?;

    // Follows vello:
    // https://github.com/linebender/vello/blob/717a485dabd16249fae739a755a3da3ea4a8f69a/glifo/src/glyph.rs#L1322-L1367
    let (bearing_x, bearing_y) = if is_apple_color_emoji(font) {
        let upem = font
            .metrics(SkrifaSize::unscaled(), LocationRef::default())
            .units_per_em;
        (0.0, -(upem as f32) / 8.0)
    } else {
        (image.bearing_x, image.bearing_y)
    };

    match image.data {
        BitmapData::Png(data) => Some(BitmapImage {
            image: Image {
                id: String::new(),
                visible: true,
                size: Size::from_wh(image.width as f32, image.height as f32)?,
                rendering_mode: ImageRendering::OptimizeQuality,
                kind: ImageKind::PNG(Arc::new(data.to_vec())),
                abs_transform: Transform::default(),
                abs_bounding_box: NonZeroRect::from_xywh(
                    0.0,
                    0.0,
                    image.width as f32,
                    image.height as f32,
                )?,
            },
            x: image.inner_bearing_x as i16,
            y: image.inner_bearing_y as i16,
            pixels_per_em: image.ppem_x as u16,
            bearing_x,
            bearing_y,
            is_sbix: false,
        }),
        // TODO: implement other bitmap formats
        BitmapData::Bgra(_) | BitmapData::Mask(_) => None,
    }
}

/// Resolves the largest `sbix` PNG strike for `glyph_id`, following up to
/// `MAX_SBIX_DUPES` `dupe` indirections (which `skrifa 0.44`'s `BitmapStrikes`
/// skips) while keeping bearings from the originally requested glyph.
fn sbix_raster(font: &skrifa::FontRef<'_>, glyph_id: GlyphId) -> Option<BitmapImage> {
    const MAX_SBIX_DUPES: usize = 8;
    const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

    let sbix = font.sbix().ok()?;
    let requested: skrifa::raw::types::GlyphId = glyph_id.into();
    let strikes = sbix.strikes();
    let mut best: Option<(u16, i16, i16, u32, u32, &[u8])> = None;

    for idx in 0..strikes.len() {
        let Ok(strike) = strikes.get(idx) else {
            continue;
        };
        let ppem = strike.ppem();
        if best.is_some_and(|(best_ppem, ..)| ppem <= best_ppem) {
            continue;
        }

        let mut cur = requested;
        for _ in 0..=MAX_SBIX_DUPES {
            let Some(entry) = strike.glyph_data(cur).ok().flatten() else {
                break;
            };
            let tag = entry.graphic_type();
            if tag == Tag::new(b"dupe") {
                let Some(bytes) = entry
                    .data()
                    .get(..2)
                    .and_then(|s| <[u8; 2]>::try_from(s).ok())
                else {
                    break;
                };
                cur = skrifa::raw::types::GlyphId::new(u32::from(u16::from_be_bytes(bytes)));
                continue;
            }
            if tag == Tag::new(b"png ") {
                let data = entry.data();
                if data.get(..8) != Some(&PNG_SIGNATURE[..]) {
                    break;
                }
                let Some(width) = data
                    .get(16..20)
                    .and_then(|s| <[u8; 4]>::try_from(s).ok())
                    .map(u32::from_be_bytes)
                else {
                    break;
                };
                let Some(height) = data
                    .get(20..24)
                    .and_then(|s| <[u8; 4]>::try_from(s).ok())
                    .map(u32::from_be_bytes)
                else {
                    break;
                };
                if width >= 1 << 16 || height >= 1 << 16 {
                    break;
                }
                best = Some((
                    ppem,
                    entry.origin_offset_x(),
                    entry.origin_offset_y(),
                    width,
                    height,
                    data,
                ));
            }
            break;
        }
    }

    let (ppem, x, y, width, height, data) = best?;
    let (bearing_x, bearing_y) = if is_apple_color_emoji(font) {
        let upem = font
            .metrics(SkrifaSize::unscaled(), LocationRef::default())
            .units_per_em;
        (0.0, -(upem as f32) / 8.0)
    } else {
        let glyph_metrics = font.glyph_metrics(SkrifaSize::unscaled(), LocationRef::default());
        let lsb = glyph_metrics
            .left_side_bearing(requested)
            .unwrap_or_default();
        let y_min = glyph_metrics.bounds(requested).unwrap_or_default().y_min;
        (lsb, y_min)
    };

    Some(BitmapImage {
        image: Image {
            id: String::new(),
            visible: true,
            size: Size::from_wh(width as f32, height as f32)?,
            rendering_mode: ImageRendering::OptimizeQuality,
            kind: ImageKind::PNG(Arc::new(data.to_vec())),
            abs_transform: Transform::default(),
            abs_bounding_box: NonZeroRect::from_xywh(0.0, 0.0, width as f32, height as f32)?,
        },
        x,
        y,
        pixels_per_em: ppem,
        bearing_x,
        bearing_y,
        is_sbix: true,
    })
}

fn is_apple_color_emoji(font: &skrifa::FontRef<'_>) -> bool {
    font.localized_strings(StringId::POSTSCRIPT_NAME)
        .any(|name| name.chars().eq("AppleColorEmoji".chars()))
}

fn svg(font: &skrifa::FontRef<'_>, glyph_id: GlyphId) -> Option<Node> {
    // SEE: https://docs.rs/read-fonts/latest/read_fonts/tables/svg/type.Svg.html

    // TODO: Technically not 100% accurate because the SVG format in a OTF font
    // is actually a subset/superset of a normal SVG, but it seems to work fine
    // for Twitter Color Emoji, so might as well use what we already have.

    // TODO: Glyph records can contain the data for multiple glyphs. We should
    // add a cache so we don't need to reparse the data every time.
    let svg_table = font.svg().ok()?;
    let image_data = svg_table.glyph_data(glyph_id.into()).ok()??;
    let tree = Tree::from_data(image_data, &Options::default()).ok()?;

    // Twitter Color Emoji seems to always have one SVG record per glyph,
    // while Noto Color Emoji sometimes contains multiple ones. It's kind of hacky,
    // but the best we have for now.
    let document_list = svg_table.svg_document_list().ok()?;
    let doc_record = document_list.document_records().iter().find(|r| {
        (r.start_glyph_id.get().to_u32()..=r.end_glyph_id.get().to_u32()).contains(&glyph_id.0)
    })?;
    let node = if doc_record.start_glyph_id == doc_record.end_glyph_id {
        Node::Group(Box::new(tree.root))
    } else {
        tree.node_by_id(&format!("glyph{}", glyph_id.0))
            .log_none(|| {
                log::warn!("Failed to find SVG glyph node for glyph {}", glyph_id.0);
            })
            .cloned()?
    };

    Some(node)
}

fn colr<'a>(
    font: &'a skrifa::FontRef<'a>,
    location: &'a Location,
    glyph_id: GlyphId,
) -> Option<Tree> {
    let color_glyph = font.color_glyphs().get(glyph_id.into())?;

    let mut svg = XmlWriter::new(xmlwriter::Options::default());

    svg.start_element("svg");
    svg.write_attribute("xmlns", "http://www.w3.org/2000/svg");
    svg.write_attribute("xmlns:xlink", "http://www.w3.org/1999/xlink");

    let mut path_buf = String::with_capacity(256);

    svg.start_element("g");

    let mut glyph_painter = GlyphPainter {
        font,
        location: LocationRef::from(location),
        svg: &mut svg,
        path_buf: &mut path_buf,
        gradient_index: 1,
        clip_path_index: 1,
        foreground_color: Color::new_rgba(0, 0, 0, 255),
        transform: Matrix::default(),
        outline_transform: Matrix::default(),
        transforms_stack: vec![Matrix::default()],
        clip_stack: Vec::new(),
    };

    color_glyph.paint(location, &mut glyph_painter).ok()?;
    svg.end_element();

    Tree::from_data(svg.end_document().as_bytes(), &Options::default()).ok()
}
