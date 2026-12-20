//! The chips drawn behind pill labels in a laid-out paragraph, and inline icons.
use crate::*;

/// Each inline icon (a bare pill) in `layout` (device px, at `origin`): its pill's index, its
/// box's top-left corner and its size in px. An icon is a square centred on the letters of the
/// word after it; an image replacing its label fills its box on the baseline.
#[doc(hidden)]
pub fn bare_icons(layout: &BrokenParagraph, pills: &[PillChip], scale: f32, origin: [f32; 2], out: &mut Vec<(usize, [f32; 2], [f32; 2])>) {
    bare_icons_in_lines(layout, 0..layout.len(), pills, scale, origin, out);
}

/// Like [`bare_icons`], restricted to visual lines inside `lines`.
#[doc(hidden)]
pub fn bare_icons_in_lines(
    layout: &BrokenParagraph,
    lines: std::ops::Range<usize>,
    pills: &[PillChip],
    scale: f32,
    origin: [f32; 2],
    out: &mut Vec<(usize, [f32; 2], [f32; 2])>,
) {
    if lines.is_empty() || pills.iter().all(|p| p.bare.is_none()) {
        return;
    }
    for li in lines.start..lines.end.min(layout.len()) {
        let Some(line) = layout.get(li) else { continue };
        let m = line.metrics();
        for item in line.items() {
            let PositionedItem::InlineBox(b) = item else { continue };
            if b.id & PILL_BOX == 0 || b.id & 1 == 1 {
                continue;
            }
            let i = pill_index(b.id);
            let Some((pill, bare)) = pills.get(i).and_then(|p| Some((p, p.bare.as_deref()?))) else { continue };
            if bare.replace.is_some() {
                out.push((i, [origin[0] + b.x, origin[1] + b.y], [b.width, b.height]));
                continue;
            }
            let (mut asc, mut desc, mut gr_x1) = (0.0f32, 0.0f32, f32::NEG_INFINITY);
            for it in line.items() {
                if let PositionedItem::GlyphRun(gr) = it {
                    let r = gr.run().text_range();
                    if r.start < pill.end as usize && (pill.start as usize) < r.end {
                        let fm = gr.run().font_metrics();
                        (asc, desc) = (asc.max(fm.ascent), desc.max(fm.descent.abs()));
                        gr_x1 = gr_x1.max(gr.offset() + gr.advance());
                    }
                }
            }
            let px = (bare.size * scale).round().max(1.0);
            if asc == 0.0 {
                (asc, desc) = (px * 0.95, px * 0.25);
            }
            let y = origin[1] + m.baseline + (desc - asc) * 0.5 - px * 0.5;
            // In right-to-left text the icon's room comes after its word on screen, to its right:
            // the icon takes that room's far side, so the gap stays between it and the word.
            let x = if (b.x - gr_x1).abs() < 1.0 { b.x + b.width - px } else { b.x };
            out.push((i, [(origin[0] + x).round(), y.round()], [px; 2]));
        }
    }
}

/// A leading monochrome icon collected by [`pill_chips_with_images`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct PillIcon {
    pub icon: &'static Icon,
    pub px: u32,
    pub at: [f32; 2],
    pub fg: Option<Color>,
    pub rate: Option<AnimRate>,
    pub playback: Option<AnimPlayback>,
    pub start: u32,
}

/// The chip behind each pill in `layout` (device px, at `origin`), and each leading icon with
/// its size in px and top-left corner. A pill whose label wraps draws one chip per line, the
/// first to its line's end and the rest from the line's start.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn pill_chips(
    layout: &BrokenParagraph,
    pills: &[PillChip],
    size: f32,
    scale: f32,
    origin: [f32; 2],
    bg: Color,
    out: &mut Vec<PaintedDeco>,
    icons: &mut Vec<(&'static Icon, u32, [f32; 2], Option<Color>)>,
) {
    pill_chips_into(layout, 0..layout.len(), pills, size, scale, origin, bg, out, &mut |pi: PillIcon| icons.push((pi.icon, pi.px, pi.at, pi.fg)), None);
}

/// `pill_chips` also collecting any leading full-colour Pixels images and per-pill icon animation
/// sampling rates and playback configs alongside monochrome icons.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn pill_chips_with_images(
    layout: &BrokenParagraph,
    pills: &[PillChip],
    size: f32,
    scale: f32,
    origin: [f32; 2],
    bg: Color,
    out: &mut Vec<PaintedDeco>,
    icons: &mut Vec<PillIcon>,
    images: &mut Vec<(rune_image::pixels::Pixels, f32, [f32; 2])>,
) {
    let mut keyed = Vec::new();
    pill_chips_into(layout, 0..layout.len(), pills, size, scale, origin, bg, out, &mut |pi: PillIcon| icons.push(pi), Some(&mut keyed));
    images.extend(keyed.into_iter().map(|(pixels, px, at, _)| (pixels, px, at)));
}

/// Like [`pill_chips_with_images`], restricted to visual lines inside `lines`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn pill_chips_with_images_in_lines(
    layout: &BrokenParagraph,
    lines: std::ops::Range<usize>,
    pills: &[PillChip],
    size: f32,
    scale: f32,
    origin: [f32; 2],
    bg: Color,
    out: &mut Vec<PaintedDeco>,
    icons: &mut Vec<PillIcon>,
    images: &mut Vec<(rune_image::pixels::Pixels, f32, [f32; 2], u32)>,
) {
    pill_chips_into(layout, lines, pills, size, scale, origin, bg, out, &mut |pi: PillIcon| icons.push(pi), Some(images));
}

struct ChipGeom {
    rect: [f32; 4],
    rtl_lead: bool,
    pad: f32,
    top: f32,
    bot: f32,
    chip_pm: PillMetrics,
    byte: u32,
    start_byte: u32,
    end_byte: u32,
}

#[derive(Clone, Copy)]
struct PillLayout {
    pm: PillMetrics,
    size: f32,
    scale: f32,
    origin: [f32; 2],
}

struct PillGeomScratch<'a> {
    boxes: Vec<InlineBoxView<'a>>,
    starts: Vec<(usize, Option<usize>)>,
}

fn for_each_pill_geom<'a>(
    line: LineView<'a>,
    pills: &[PillChip],
    ctx: PillLayout,
    scratch: &mut PillGeomScratch<'a>,
    f: &mut dyn FnMut(usize, &PillChip, bool, ChipGeom),
) {
    let PillLayout { pm, size, scale, origin } = ctx;
    let m = line.metrics();
    scratch.boxes.clear();
    scratch.boxes.extend(line.items().filter_map(|it| match it {
        PositionedItem::InlineBox(b) if b.id & PILL_BOX != 0 => Some(b),
        _ => None,
    }));
    // Pills whose chip starts on this line, then those whose label wrapped onto it.
    scratch.starts.clear();
    scratch.starts.extend(
        scratch
            .boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.id & 1 == 0)
            .map(|(bi, b)| (pill_index(b.id), Some(bi))),
    );
    let text = line.text_range();
    for (i, p) in pills.iter().enumerate() {
        let inside = (p.start as usize) < text.start && text.start < p.end as usize;
        if inside && !scratch.starts.iter().any(|s| s.0 == i) {
            scratch.starts.push((i, None));
        }
    }
    let line_end = m.inline_min_coord + m.offset + m.advance - m.hanging_advance;
    for &(i, lead_idx) in &scratch.starts {
        let lead = lead_idx.map(|bi| &scratch.boxes[bi]);
        let Some(pill) = pills.get(i).filter(|p| p.bare.is_none()) else { continue };
        let id = PILL_BOX | (i as u64) << 1;
        let trail = scratch.boxes.iter().find(|b| b.id == id | 1);
        let (mut asc, mut desc, mut gr_x0, mut gr_x1) = (0.0f32, 0.0f32, f32::INFINITY, f32::NEG_INFINITY);
        for item in line.items() {
            if let PositionedItem::GlyphRun(gr) = item {
                let r = gr.run().text_range();
                if r.start < pill.end as usize && (pill.start as usize) < r.end {
                    let fm = gr.run().font_metrics();
                    (asc, desc) = (asc.max(fm.ascent), desc.max(fm.descent.abs()));
                    gr_x0 = gr_x0.min(gr.offset());
                    gr_x1 = gr_x1.max(gr.offset() + gr.advance());
                }
            }
        }
        let chip_pm = pm.for_chip(pill);
        let margin = chip_pm.margin * scale;
        let pad = chip_pm.pad * scale;
        let byte = text.end.min(pill.end as usize).saturating_sub(1) as u32;
        let start_byte = text.start.max(pill.start as usize).min(pill.end as usize) as u32;
        let end_byte = text.end.min(pill.end as usize).max(start_byte as usize) as u32;
        let Some(lead) = lead else {
            // A label carried on from the line above: its chip runs from the line's start,
            // flush with the label (no room was made before it), to its trail, or on to the
            // line's end if it wraps again.
            if gr_x0 > gr_x1 {
                continue;
            }
            let x1 = trail.filter(|t| (t.x - gr_x1).abs() < 1.0).map_or(gr_x1 + pad, |t| t.x + t.width - margin.min(t.width));
            let x1 = if trail.is_none() { line_end } else { x1 };
            let base = origin[1] + m.baseline;
            let (top, bot) = ((base - asc - 1.0 * scale).round(), (base + desc + 1.0 * scale).round());
            let x0 = gr_x0.min(m.inline_min_coord + m.offset);
            let rect = [(origin[0] + x0).round(), top, (x1 - x0).max(0.0).round(), bot - top];
            f(i, pill, false, ChipGeom { rect, rtl_lead: false, pad, top, bot, chip_pm, byte, start_byte, end_byte });
            continue;
        };
        let lead_margin = margin.min(lead.width);
        let rtl_lead = gr_x0 <= gr_x1 && (lead.x - gr_x1).abs() < 1.0;
        let x0 = if gr_x0 <= gr_x1 {
            if rtl_lead {
                gr_x0 - pad
            } else {
                (gr_x0 - (lead.width - lead_margin)).max(lead.x + lead_margin)
            }
        } else {
            lead.x + lead_margin
        };
        let x1 = if gr_x0 <= gr_x1 {
            if let Some(t) = trail.filter(|t| (t.x - gr_x1).abs() < 1.0) {
                t.x + t.width - margin.min(t.width)
            } else if rtl_lead {
                lead.x + lead.width - lead_margin
            } else if trail.is_none() {
                line_end
            } else {
                gr_x1 + pad
            }
        } else {
            trail.map_or(line_end, |t| t.x + t.width - margin.min(t.width))
        };
        if asc == 0.0 {
            (asc, desc) = (size * scale * 0.95, size * scale * 0.25);
        }
        let base = origin[1] + m.baseline;
        let top = (base - asc - 1.0 * scale).round();
        let bot = (base + desc + 1.0 * scale).round();
        let rect = [(origin[0] + x0).round(), top, (x1 - x0).max(0.0).round(), bot - top];
        f(i, pill, true, ChipGeom { rect, rtl_lead, pad, top, bot, chip_pm, byte, start_byte, end_byte });
    }
}

/// Drawn chip boxes `(pill_index, [x0, y0, x1, y1])` in device px (at `origin`) for non-bare pills
/// in `pills` across `lines` of `layout`, matching [`pill_chips`]'s horizontal chip bounds
/// (including leading image/icon and padding, excluding outer margin) and covering both the line
/// box and the chip vertically.
#[doc(hidden)]
pub fn pill_chip_boxes(
    layout: &BrokenParagraph,
    lines: std::ops::Range<usize>,
    pills: &[PillChip],
    size: f32,
    scale: f32,
    origin: [f32; 2],
    out: &mut Vec<(usize, [f32; 4])>,
) {
    if lines.is_empty() || pills.iter().all(|p| p.bare.is_some()) {
        return;
    }
    let ctx = PillLayout { pm: PillMetrics::new(size), size, scale, origin };
    let mut scratch = PillGeomScratch { boxes: Vec::new(), starts: Vec::new() };
    for li in lines.start..lines.end.min(layout.len()) {
        let Some(line) = layout.get(li) else { continue };
        let m = line.metrics();
        let line_y0 = origin[1] + m.block_min_coord.min(m.content_block_min_coord);
        let line_y1 = origin[1] + m.block_max_coord.max(m.content_block_max_coord);
        for_each_pill_geom(line, pills, ctx, &mut scratch, &mut |i: usize, _pill: &PillChip, _has_lead: bool, g: ChipGeom| {
            if g.rect[2] > 0.0 && g.rect[3] > 0.0 {
                out.push((
                    i,
                    [
                        g.rect[0],
                        line_y0.min(g.rect[1]),
                        g.rect[0] + g.rect[2],
                        line_y1.max(g.rect[1] + g.rect[3]),
                    ],
                ));
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn pill_chips_into(
    layout: &BrokenParagraph,
    lines: std::ops::Range<usize>,
    pills: &[PillChip],
    size: f32,
    scale: f32,
    origin: [f32; 2],
    bg: Color,
    out: &mut Vec<PaintedDeco>,
    push_icon: &mut dyn FnMut(PillIcon),
    mut images: Option<&mut Vec<(rune_image::pixels::Pixels, f32, [f32; 2], u32)>>,
) {
    if pills.is_empty() || lines.is_empty() {
        return;
    }
    let ctx = PillLayout { pm: PillMetrics::new(size), size, scale, origin };
    let mut scratch = PillGeomScratch { boxes: Vec::new(), starts: Vec::new() };
    for li in lines.start..lines.end.min(layout.len()) {
        let Some(line) = layout.get(li) else { continue };
        for_each_pill_geom(line, pills, ctx, &mut scratch, &mut |_i: usize, pill: &PillChip, has_lead: bool, g: ChipGeom| {
            let radius_pt = pill.radius.map_or(5.0, |r| if r.is_finite() && r > 0.0 { r } else { 0.0 });
            let ring = pill.ring.and_then(|(c, w)| (w > 0.0 && w.is_finite()).then_some((c, w * scale)));
            let radius = (radius_pt * scale).min(g.rect[2].min(g.rect[3]) * 0.5);
            out.push(PaintedDeco::new(Deco { rect: g.rect, color: pill.bg.unwrap_or(bg), radius }, ring, g.byte).with_text_range(g.start_byte, g.end_byte).with_line(li as u32));
            if has_lead && pill.has_lead_visual() {
                let px = (g.chip_pm.icon * scale).round().max(1.0);
                let ix = if g.rtl_lead { g.rect[0] + g.rect[2] - g.pad - px } else { g.rect[0] + g.pad };
                let at = [ix.round(), ((g.top + g.bot - px) * 0.5).round()];
                if let Some(pixels) = &pill.image {
                    if let Some(images) = images.as_deref_mut() {
                        images.push((pixels.clone(), px, at, pill.start));
                    }
                } else if let Some(icon) = pill.icon {
                    push_icon(PillIcon {
                        icon,
                        px: px as u32,
                        at,
                        fg: pill.fg,
                        rate: pill.icon_anim_rate,
                        playback: pill.icon_playback,
                        start: pill.start,
                    });
                }
            }
        });
    }
}
