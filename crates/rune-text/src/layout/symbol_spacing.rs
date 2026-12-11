//! Non-overlap guards for adjacent discrete symbols (math operators, arrows, dingbats, keyboard
//! glyphs) and stacked combining diacritics in fonts lacking complete `mark`/`mkmk` GPOS anchors.

use std::ops::Range;

use parley::{GlyphRun, Layout, PositionedLayoutItem};
use skrifa::instance::{LocationRef, NormalizedCoord, Size};
use skrifa::outline::{DrawSettings, OutlineGlyphCollection, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};

use crate::Ink;
use crate::fonts::fallback;

/// Minimum visual ink clearance between adjacent guarded symbols, as a fraction of font size.
const MIN_SYMBOL_GAP_EM: f32 = 0.08;
/// Minimum vertical ink clearance between stacked combining marks, as a fraction of font size.
const MIN_MARK_GAP_EM: f32 = 0.06;
/// Minimum overlap (in device px) required before triggering a retry spacing adjustment.
const OVERLAP_EPS_PX: f32 = 0.25;
/// Above-mark threshold (`bbox.y_min >= 0.48 em`, strictly above x-height; excludes dagesh/overlays).
const ABOVE_MARK_MIN_EM: f32 = 0.48;
/// Below-mark threshold (`bbox.y_max <= 0.02 em`, strictly at/below baseline).
const BELOW_MARK_MAX_EM: f32 = 0.02;

struct BoundsPen {
    x_min: f32,
    y_min: f32,
    x_max: f32,
    y_max: f32,
    any: bool,
}

impl BoundsPen {
    fn new() -> Self {
        Self {
            x_min: f32::INFINITY,
            y_min: f32::INFINITY,
            x_max: f32::NEG_INFINITY,
            y_max: f32::NEG_INFINITY,
            any: false,
        }
    }

    #[inline]
    fn add(&mut self, x: f32, y: f32) {
        self.x_min = self.x_min.min(x);
        self.y_min = self.y_min.min(y);
        self.x_max = self.x_max.max(x);
        self.y_max = self.y_max.max(y);
        self.any = true;
    }

    fn finish(self) -> Option<[f32; 4]> {
        self.any.then_some([self.x_min, self.y_min, self.x_max, self.y_max])
    }
}

impl OutlinePen for BoundsPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.add(cx0, cy0);
        self.add(x, y);
    }
    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        self.add(c0x, c0y);
        self.add(c1x, c1y);
        self.add(x, y);
    }
    fn close(&mut self) {}
}

fn glyph_bounds(
    outlines: &OutlineGlyphCollection<'_>,
    gid: u32,
    size: f32,
    coords: &[NormalizedCoord],
) -> Option<[f32; 4]> {
    let outline = outlines.get(GlyphId::new(gid))?;
    let mut pen = BoundsPen::new();
    outline
        .draw(DrawSettings::unhinted(Size::new(size), LocationRef::new(coords)), &mut pen)
        .ok()?;
    pen.finish()
}

struct ClusterBox {
    range: Range<usize>,
    ink_left: f32,
    ink_right: f32,
    font_size: f32,
    guarded: bool,
}

fn has_whitespace_between(text: &str, a: &Range<usize>, b: &Range<usize>) -> bool {
    let between = if a.end <= b.start {
        text.get(a.end..b.start)
    } else if b.end <= a.start {
        text.get(b.end..a.start)
    } else {
        None
    };
    between.is_some_and(|s| s.chars().any(char::is_whitespace))
}

/// Inspects `layout` for adjacent discrete symbols whose outline ink boxes collide or crowd
/// tighter than `max(0.08 em, 1.0 px)` (for example `≤≥→⇒`, `∑∫√∞`, `✂✈✉`, `⌫⏎⇥⎋`, or
/// cross-fallback transitions), and appends coalesced `LetterSpacing` adjustments into `exact`.
pub(crate) fn merge_symbol_spacing(
    layout: &Layout<Ink>,
    text: &str,
    scale: f32,
    exact: &mut Vec<(Range<usize>, f32)>,
    base_at: impl Fn(usize) -> f32,
) {
    if text.is_ascii()
        || !scale.is_finite()
        || scale <= 0.0
        || !text.chars().any(fallback::is_collision_guarded_symbol)
    {
        return;
    }
    let mut clusters: Vec<ClusterBox> = Vec::new();
    let mut extras: Vec<(Range<usize>, f32)> = Vec::new();
    for line in layout.lines() {
        clusters.clear();
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(glyph_run) = item else { continue };
            let run = glyph_run.run();
            let font_size = run.font_size();
            if crate::is_hidden_size(font_size) || font_size <= 0.0 {
                continue;
            }
            let font = run.font();
            let Ok(font_ref) = FontRef::from_index(font.data.as_ref(), font.index) else {
                continue;
            };
            let coords: Vec<NormalizedCoord> = run
                .normalized_coords()
                .iter()
                .map(|c| NormalizedCoord::from_bits(c.to_bits()))
                .collect();
            let outlines = font_ref.outline_glyphs();
            let mut pen_x = glyph_run.offset();
            for cl in run.visual_clusters() {
                let range = cl.text_range();
                let adv = cl.advance();
                let slice = text.get(range.clone()).unwrap_or_default();
                let is_ws = slice.is_empty() || slice.chars().all(char::is_whitespace);
                let mut ink_left = f32::INFINITY;
                let mut ink_right = f32::NEG_INFINITY;
                let mut gx = pen_x;
                if !is_ws {
                    for g in cl.glyphs() {
                        if let Some([x_min, _, x_max, _]) =
                            glyph_bounds(&outlines, g.id, font_size, &coords)
                        {
                            ink_left = ink_left.min(gx + g.x + x_min);
                            ink_right = ink_right.max(gx + g.x + x_max);
                        }
                        gx += g.advance;
                    }
                }
                pen_x += adv;
                if !is_ws && ink_left.is_finite() && ink_right.is_finite() && ink_left < ink_right {
                    clusters.push(ClusterBox {
                        guarded: slice.chars().any(fallback::is_collision_guarded_symbol),
                        range,
                        ink_left,
                        ink_right,
                        font_size,
                    });
                }
            }
        }
        for pair in clusters.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if (!a.guarded && !b.guarded)
                || a.range.is_empty()
                || a.range == b.range
                || !text.is_char_boundary(a.range.start)
                || !text.is_char_boundary(a.range.end)
                || has_whitespace_between(text, &a.range, &b.range)
            {
                continue;
            }
            let min_gap = (MIN_SYMBOL_GAP_EM * a.font_size.min(b.font_size)).max(1.0);
            let overlap = (a.ink_right + min_gap) - b.ink_left;
            if overlap > OVERLAP_EPS_PX {
                let current = exact
                    .iter()
                    .rev()
                    .find(|(r, _)| r.contains(&a.range.start))
                    .map_or_else(|| base_at(a.range.start), |(_, v)| *v);
                extras.push((a.range.clone(), current + overlap / scale));
            }
        }
    }
    if !extras.is_empty() {
        exact.extend(extras);
    }
}

/// Computes adjusted Y-down glyph offsets for `glyph_run` when stacked above/below combining marks
/// vertically collide in a font lacking `mark`/`mkmk` GPOS anchors (such as `a\u{0308}\u{0304}` or
/// `\u{00E4}\u{0304}` in monospace faces).
///
/// Returns `None` on runs without zero-advance marks, RTL runs, or runs whose marks are already
/// cleanly separated by GPOS, paying zero outline-inspection cost on ordinary text.
pub(crate) fn run_mark_y_offsets(glyph_run: &GlyphRun<'_, Ink>) -> Option<Vec<f32>> {
    let run = glyph_run.run();
    let font_size = run.font_size();
    if run.is_rtl() || crate::is_hidden_size(font_size) || font_size <= 0.0 {
        return None;
    }
    let mut has_zero_adv = false;
    let mut count = 0usize;
    for g in glyph_run.glyphs() {
        count += 1;
        if g.advance == 0.0 {
            has_zero_adv = true;
        }
    }
    if !has_zero_adv || count < 2 {
        return None;
    }
    let font = run.font();
    let font_ref = FontRef::from_index(font.data.as_ref(), font.index).ok()?;
    let coords: Vec<NormalizedCoord> = run
        .normalized_coords()
        .iter()
        .map(|c| NormalizedCoord::from_bits(c.to_bits()))
        .collect();
    let outlines = font_ref.outline_glyphs();
    let min_gap = (MIN_MARK_GAP_EM * font_size).max(1.0);
    let above_thresh = ABOVE_MARK_MIN_EM * font_size;
    let below_thresh = BELOW_MARK_MAX_EM * font_size;

    let mut ys = Vec::with_capacity(count);
    let mut any_adjusted = false;
    // Current cluster's vertical ink envelope `(top, bottom)` in Y-down px relative to baseline.
    let mut env: Option<(f32, f32)> = None;
    for g in glyph_run.glyphs() {
        let b = glyph_bounds(&outlines, g.id, font_size, &coords);
        if g.advance > 0.0 {
            env = b.map(|[_, y_min, _, y_max]| (g.y - y_max, g.y - y_min));
            ys.push(g.y);
            continue;
        }
        let mut y = g.y;
        if let (Some([_, y_min, _, y_max]), Some((env_top, env_bot))) = (b, env) {
            let m_top = y - y_max;
            let m_bot = y - y_min;
            if y_min >= above_thresh {
                if m_bot + min_gap > env_top && m_top < env_bot && env_top < -above_thresh {
                    y += (env_top - min_gap) - m_bot;
                    any_adjusted = true;
                }
                env = Some((env_top.min(y - y_max), env_bot));
            } else if y_max <= below_thresh {
                if m_top - min_gap < env_bot && m_bot > env_top && env_bot > -below_thresh {
                    y += (env_bot + min_gap) - m_top;
                    any_adjusted = true;
                }
                env = Some((env_top, env_bot.max(y - y_min)));
            }
        }
        ys.push(y);
    }
    any_adjusted.then_some(ys)
}

#[cfg(test)]
mod tests {
    use parley::PositionedLayoutItem;
    use rune_core::tok::TextStyle;
    use skrifa::instance::NormalizedCoord;
    use skrifa::{FontRef, MetadataProvider};

    use super::{glyph_bounds, run_mark_y_offsets};
    use crate::TextSystem;

    const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

    #[test]
    fn adjacent_math_symbols_in_mono_keep_clear_ink_gap() {
        let mut ts = TextSystem::new_local(&[PLEX], ("IBM Plex Mono", "IBM Plex Mono"));
        let text = "∑∫√∞≠≤≥→";
        let scale = 1.5;
        let layout = ts.layout_rich(text, &[], TextStyle::new(13.0, 400.0).mono(), scale, None);

        let mut boxes: Vec<(f32, f32)> = Vec::new();
        for line in layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                let run = gr.run();
                let font = run.font();
                let font_ref = FontRef::from_index(font.data.as_ref(), font.index).unwrap();
                let coords: Vec<NormalizedCoord> = run
                    .normalized_coords()
                    .iter()
                    .map(|c| NormalizedCoord::from_bits(c.to_bits()))
                    .collect();
                let outlines = font_ref.outline_glyphs();
                let mut x = gr.offset();
                for g in gr.glyphs() {
                    let [x_min, _, x_max, _] =
                        glyph_bounds(&outlines, g.id, run.font_size(), &coords).unwrap();
                    boxes.push((x + g.x + x_min, x + g.x + x_max));
                    x += g.advance;
                }
            }
        }
        assert_eq!(boxes.len(), text.chars().count());
        for (i, pair) in boxes.windows(2).enumerate() {
            assert!(
                pair[0].1 + 0.5 <= pair[1].0,
                "symbol pair {i} collided: left_max={}, right_min={}",
                pair[0].1,
                pair[1].0
            );
        }
    }

    #[test]
    fn stacked_combining_marks_lift_cleanly_above_earlier_diacritic() {
        let mut ts = TextSystem::new_local(&[PLEX], ("IBM Plex Mono", "IBM Plex Mono"));
        for sample in ["a\u{0308}\u{0304}", "\u{00E4}\u{0304}"] {
            let layout = ts.layout_rich(sample, &[], TextStyle::new(14.0, 400.0).mono(), 1.5, None);
            let mut found_run = false;
            for line in layout.lines() {
                for item in line.items() {
                    let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                    let ys = run_mark_y_offsets(&gr).expect("stacked marks in IBM Plex Mono should adjust y");
                    let run = gr.run();
                    let font = run.font();
                    let font_ref = FontRef::from_index(font.data.as_ref(), font.index).unwrap();
                    let outlines = font_ref.outline_glyphs();
                    let glyphs: Vec<_> = gr.glyphs().collect();
                    assert_eq!(ys.len(), glyphs.len());
                    assert!(glyphs.len() >= 2);
                    let last = glyphs.len() - 1;
                    let prev_b = glyph_bounds(&outlines, glyphs[last - 1].id, run.font_size(), &[]).unwrap();
                    let mark_b = glyph_bounds(&outlines, glyphs[last].id, run.font_size(), &[]).unwrap();
                    let prev_top = ys[last - 1] - prev_b[3];
                    let mark_bot = ys[last] - mark_b[1];
                    assert!(
                        mark_bot <= prev_top - 0.5,
                        "stacked mark overlapped for {sample:?}: mark_bot={mark_bot}, prev_top={prev_top}"
                    );
                    found_run = true;
                }
            }
            assert!(found_run, "expected shaped glyph run for {sample:?}");
        }
    }
    #[test]
    fn box_drawing_characters_are_not_collision_guarded() {
        assert!(!crate::fonts::fallback::is_collision_guarded_symbol('─'));
        assert!(!crate::fonts::fallback::is_collision_guarded_symbol('│'));
        assert!(!crate::fonts::fallback::is_collision_guarded_symbol('┌'));
        assert!(!crate::fonts::fallback::is_collision_guarded_symbol('⣿'));
        assert!(crate::fonts::fallback::is_collision_guarded_symbol('≤'));
        assert!(crate::fonts::fallback::is_collision_guarded_symbol('✂'));
        assert!(crate::fonts::fallback::is_collision_guarded_symbol('⌫'));
    }
}
