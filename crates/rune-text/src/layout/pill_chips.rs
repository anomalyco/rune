//! The chips drawn behind pill labels in a laid-out paragraph, and inline icons.
use crate::*;
use rune_core::fx::{FxBuildHasher, FxHashMap, FxHashSet};

/// Maximum slice length scanned linearly before switching to indexed lookup.
const LINEAR_SCAN_MAX: usize = 8;

/// Returns `true` when walking every line item in `start..end` is strictly cheaper than scanning
/// all `pill_count` entries upfront (keeping narrow visible line windows off full-slice scans).
fn within_line_work_budget(layout: &BrokenParagraph, start: usize, end: usize, pill_count: usize) -> bool {
    let mut budget = pill_count;
    for li in start..end {
        let Some(line) = layout.get(li) else { continue };
        let cost = line.len().saturating_add(1);
        if cost >= budget {
            return false;
        }
        budget -= cost;
    }
    true
}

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
    let end_line = lines.end.min(layout.len());
    if lines.start >= end_line || pills.is_empty() || layout.shaped.inline_boxes.is_empty() {
        return;
    }
    if !within_line_work_budget(layout, lines.start, end_line, pills.len())
        && pills.iter().all(|p| p.bare.is_none())
    {
        return;
    }
    let mut runs = LineRunCache::default();
    for li in lines.start..end_line {
        let Some(line) = layout.get(li) else { continue };
        runs.reset();
        let mut baseline = None;
        let mut queries = 0usize;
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
            if !runs.loaded {
                runs.load(line, false);
            }
            queries += 1;
            if queries == LINEAR_SCAN_MAX + 1 {
                runs.ensure_indexed();
            }
            let (mut asc, mut desc, _, gr_x1) = runs.query(pill.start as usize, pill.end as usize);
            let px = (bare.size * scale).round().max(1.0);
            if asc == 0.0 {
                (asc, desc) = (px * 0.95, px * 0.25);
            }
            let line_baseline = *baseline.get_or_insert_with(|| line.metrics().baseline);
            let y = origin[1] + line_baseline + (desc - asc) * 0.5 - px * 0.5;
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
#[inline]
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
    let mut push_icon = |pi: PillIcon| icons.push((pi.icon, pi.px, pi.at, pi.fg));
    let sinks = PillChipSinks { out, push_icon: &mut push_icon, push_image: None };
    pill_chips_into(layout, 0..layout.len(), pills, PillChipStyle { size, scale, origin, bg }, sinks);
}

/// `pill_chips` also collecting any leading full-colour Pixels images and per-pill icon animation
/// sampling rates and playback configs alongside monochrome icons.
#[inline]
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
    let mut push_icon = |pi: PillIcon| icons.push(pi);
    let mut push_image = |pixels: rune_image::pixels::Pixels, px: f32, at: [f32; 2], _start: u32| {
        images.push((pixels, px, at));
    };
    let sinks = PillChipSinks { out, push_icon: &mut push_icon, push_image: Some(&mut push_image) };
    pill_chips_into(layout, 0..layout.len(), pills, PillChipStyle { size, scale, origin, bg }, sinks);
}

/// Like [`pill_chips_with_images`], restricted to visual lines inside `lines`.
#[inline]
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
    let mut push_icon = |pi: PillIcon| icons.push(pi);
    let mut push_image = |pixels: rune_image::pixels::Pixels, px: f32, at: [f32; 2], start: u32| {
        images.push((pixels, px, at, start));
    };
    let sinks = PillChipSinks { out, push_icon: &mut push_icon, push_image: Some(&mut push_image) };
    pill_chips_into(layout, lines, pills, PillChipStyle { size, scale, origin, bg }, sinks);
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
    has_inline_boxes: bool,
}

#[derive(Clone, Copy)]
struct PillChipStyle {
    size: f32,
    scale: f32,
    origin: [f32; 2],
    bg: Color,
}

struct PillChipSinks<'a> {
    out: &'a mut Vec<PaintedDeco>,
    push_icon: &'a mut dyn FnMut(PillIcon),
    push_image: Option<&'a mut dyn FnMut(rune_image::pixels::Pixels, f32, [f32; 2], u32)>,
}

/// Summary of one `PositionedItem::GlyphRun` on the current line, extracted once per line.
#[derive(Clone, Copy)]
struct RunSummary {
    start: usize,
    end: usize,
    max_end: usize,
    ascent: f32,
    descent: f32,
    x0: f32,
    x1: f32,
}

/// Lazily populated per-line glyph-run cache shared across pill queries on that line.
#[derive(Default)]
struct LineRunCache {
    runs: Vec<RunSummary>,
    loaded: bool,
    indexed: bool,
}

impl LineRunCache {
    #[inline]
    fn reset(&mut self) {
        self.loaded = false;
        self.indexed = false;
    }

    fn load(&mut self, line: LineView<'_>, sort_unsorted: bool) {
        self.runs.clear();
        let mut sorted = true;
        let mut prev_start = 0usize;
        let mut max_end = 0usize;
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let r = run.text_range();
            let fm = run.font_metrics();
            let x0 = gr.offset();
            let x1 = x0 + gr.advance();
            if r.start < prev_start {
                sorted = false;
            }
            prev_start = r.start;
            max_end = max_end.max(r.end);
            self.runs.push(RunSummary {
                start: r.start,
                end: r.end,
                max_end,
                ascent: fm.ascent,
                descent: fm.descent.abs(),
                x0,
                x1,
            });
        }
        self.loaded = true;
        self.indexed = sorted;
        if sort_unsorted {
            self.ensure_indexed();
        }
    }

    fn ensure_indexed(&mut self) {
        if self.indexed || self.runs.len() <= LINEAR_SCAN_MAX {
            return;
        }
        rune_core::sort::small_sort_unstable_by(&mut self.runs, |a, b| a.start < b.start);
        let mut max_end = 0usize;
        for r in &mut self.runs {
            max_end = max_end.max(r.end);
            r.max_end = max_end;
        }
        self.indexed = true;
    }

    #[inline]
    fn query(&self, start: usize, end: usize) -> (f32, f32, f32, f32) {
        let (mut asc, mut desc, mut x0, mut x1) = (0.0f32, 0.0f32, f32::INFINITY, f32::NEG_INFINITY);
        let slice = if self.indexed && self.runs.len() > LINEAR_SCAN_MAX {
            let lo = self.runs.partition_point(|r| r.max_end <= start);
            &self.runs[lo..]
        } else {
            &self.runs
        };
        for r in slice {
            if self.indexed && r.start >= end {
                break;
            }
            if r.start < end && start < r.end {
                asc = asc.max(r.ascent);
                desc = desc.max(r.descent);
                x0 = x0.min(r.x0);
                x1 = x1.max(r.x1);
            }
        }
        (asc, desc, x0, x1)
    }
}

/// Strategy for finding every non-bare pill index `i` with `p.start < pos < p.end` in ascending
/// index order, lazily initialized only when at least one line with `text.start > 0` is visited.
enum PillStraddle {
    Uninit,
    Empty,
    Linear,
    SortedDisjoint,
    SortedOverlapping(Vec<u32>),
}

impl PillStraddle {
    fn build(pills: &[PillChip]) -> Self {
        let mut disjoint = true;
        let mut has_non_bare = false;
        let mut prev_start = 0u32;
        let mut prev_end = 0u32;
        for p in pills {
            if p.start < prev_start {
                return Self::Linear;
            }
            prev_start = p.start;
            if p.start < prev_end || p.end < p.start {
                disjoint = false;
            }
            prev_end = prev_end.max(p.end);
            if p.bare.is_none() && p.start < p.end {
                has_non_bare = true;
            }
        }
        if !has_non_bare {
            return Self::Empty;
        }
        if disjoint {
            return Self::SortedDisjoint;
        }
        let mut max_ends = Vec::with_capacity(pills.len());
        let mut cur = 0u32;
        for p in pills {
            if p.bare.is_none() && p.start < p.end {
                cur = cur.max(p.end);
            }
            max_ends.push(cur);
        }
        Self::SortedOverlapping(max_ends)
    }

    fn for_each_at(
        &mut self,
        pills: &[PillChip],
        pos: usize,
        remaining: usize,
        on_match: &mut dyn FnMut(usize),
    ) {
        if matches!(self, Self::Uninit) {
            *self = if remaining <= 1 || pills.len() <= LINEAR_SCAN_MAX {
                Self::Linear
            } else {
                Self::build(pills)
            };
        }
        let lo = match self {
            Self::Uninit | Self::Empty => return,
            Self::Linear => {
                for (i, p) in pills.iter().enumerate() {
                    if p.bare.is_none() && (p.start as usize) < pos && pos < p.end as usize {
                        on_match(i);
                    }
                }
                return;
            }
            Self::SortedDisjoint => pills.partition_point(|p| (p.end as usize) <= pos),
            Self::SortedOverlapping(max_ends) => max_ends.partition_point(|&me| (me as usize) <= pos),
        };
        for (off, p) in pills[lo..].iter().enumerate() {
            if (p.start as usize) >= pos {
                break;
            }
            if p.bare.is_none() && pos < p.end as usize {
                on_match(lo + off);
            }
        }
    }
}

#[inline]
fn has_lead(
    leads: &[(usize, Option<usize>)],
    seen: &mut FxHashSet<usize>,
    seen_built: &mut bool,
    pill_idx: usize,
) -> bool {
    if leads.is_empty() {
        return false;
    }
    if leads.len() <= LINEAR_SCAN_MAX {
        return leads.iter().any(|&(idx, _)| idx == pill_idx);
    }
    if !*seen_built {
        seen.clear();
        seen.extend(leads.iter().map(|&(idx, _)| idx));
        *seen_built = true;
    }
    seen.contains(&pill_idx)
}

/// Stack-local scratch buffers reused across lines within a single call (dropped on return).
struct PillGeomScratch<'a> {
    boxes: Vec<InlineBoxView<'a>>,
    starts: Vec<(usize, Option<usize>)>,
    lead_seen: FxHashSet<usize>,
    trails: FxHashMap<u64, usize>,
    runs: LineRunCache,
    straddle: PillStraddle,
}

impl PillGeomScratch<'_> {
    fn new() -> Self {
        Self {
            boxes: Vec::new(),
            starts: Vec::new(),
            lead_seen: FxHashSet::with_hasher(FxBuildHasher),
            trails: FxHashMap::with_hasher(FxBuildHasher),
            runs: LineRunCache::default(),
            straddle: PillStraddle::Uninit,
        }
    }
}

#[inline(never)]
fn for_each_pill_geom<'a>(
    line: LineView<'a>,
    pills: &[PillChip],
    ctx: PillLayout,
    remaining: usize,
    scratch: &mut PillGeomScratch<'a>,
    f: &mut dyn FnMut(usize, &PillChip, bool, ChipGeom),
) {
    let PillLayout { pm, size, scale, origin, has_inline_boxes } = ctx;
    scratch.boxes.clear();
    scratch.starts.clear();
    scratch.runs.reset();
    let mut has_trail = false;
    let mut non_bare_count = 0usize;
    // Pills whose chip starts on this line, then those whose label wrapped onto it.
    if has_inline_boxes {
        for item in line.items() {
            let PositionedItem::InlineBox(b) = item else { continue };
            if b.id & PILL_BOX == 0 {
                continue;
            }
            let bi = scratch.boxes.len();
            scratch.boxes.push(b);
            if b.id & 1 == 0 {
                let i = pill_index(b.id);
                scratch.starts.push((i, Some(bi)));
                if pills.get(i).is_some_and(|p| p.bare.is_none()) {
                    non_bare_count += 1;
                }
            } else {
                has_trail = true;
            }
        }
    }
    let text = line.text_range();
    if text.start > 0 {
        let lead_count = scratch.starts.len();
        let starts = &mut scratch.starts;
        let lead_seen = &mut scratch.lead_seen;
        let straddle = &mut scratch.straddle;
        let mut seen_built = false;
        straddle.for_each_at(pills, text.start, remaining, &mut |i| {
            if !has_lead(&starts[..lead_count], lead_seen, &mut seen_built, i) {
                starts.push((i, None));
                non_bare_count += 1;
            }
        });
    }
    if non_bare_count == 0 {
        return;
    }
    let use_trail_map = has_trail && scratch.boxes.len() > LINEAR_SCAN_MAX && non_bare_count > 1;
    if use_trail_map {
        scratch.trails.clear();
        for (bi, b) in scratch.boxes.iter().enumerate() {
            if b.id & 1 == 1 {
                scratch.trails.entry(b.id).or_insert(bi);
            }
        }
    }
    scratch.runs.load(line, non_bare_count > LINEAR_SCAN_MAX);
    let m = line.metrics();
    let line_end = m.inline_min_coord + m.offset + m.advance - m.hanging_advance;
    for &(i, lead_idx) in &scratch.starts {
        let lead = lead_idx.map(|bi| &scratch.boxes[bi]);
        let Some(pill) = pills.get(i).filter(|p| p.bare.is_none()) else { continue };
        let id = PILL_BOX | (i as u64) << 1;
        let trail = if !has_trail {
            None
        } else if use_trail_map {
            scratch.trails.get(&(id | 1)).map(|&bi| &scratch.boxes[bi])
        } else {
            scratch.boxes.iter().find(|b| b.id == id | 1)
        };
        let (mut asc, mut desc, gr_x0, gr_x1) = scratch.runs.query(pill.start as usize, pill.end as usize);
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
    let end_line = lines.end.min(layout.len());
    if lines.start >= end_line || pills.is_empty() {
        return;
    }
    if !within_line_work_budget(layout, lines.start, end_line, pills.len())
        && pills.iter().all(|p| p.bare.is_some())
    {
        return;
    }
    let ctx = PillLayout {
        pm: PillMetrics::new(size),
        size,
        scale,
        origin,
        has_inline_boxes: !layout.shaped.inline_boxes.is_empty(),
    };
    let mut scratch = PillGeomScratch::new();
    for li in lines.start..end_line {
        let Some(line) = layout.get(li) else { continue };
        let m = line.metrics();
        let line_y0 = origin[1] + m.block_min_coord.min(m.content_block_min_coord);
        let line_y1 = origin[1] + m.block_max_coord.max(m.content_block_max_coord);
        let remaining = end_line - li;
        for_each_pill_geom(line, pills, ctx, remaining, &mut scratch, &mut |i: usize, _pill: &PillChip, _has_lead: bool, g: ChipGeom| {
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

#[inline(never)]
fn pill_chips_into(
    layout: &BrokenParagraph,
    lines: std::ops::Range<usize>,
    pills: &[PillChip],
    style: PillChipStyle,
    mut sinks: PillChipSinks<'_>,
) {
    let end_line = lines.end.min(layout.len());
    if lines.start >= end_line || pills.is_empty() {
        return;
    }
    if !within_line_work_budget(layout, lines.start, end_line, pills.len())
        && pills.iter().all(|p| p.bare.is_some())
    {
        return;
    }
    let PillChipStyle { size, scale, origin, bg } = style;
    let ctx = PillLayout {
        pm: PillMetrics::new(size),
        size,
        scale,
        origin,
        has_inline_boxes: !layout.shaped.inline_boxes.is_empty(),
    };
    let mut scratch = PillGeomScratch::new();
    for li in lines.start..end_line {
        let Some(line) = layout.get(li) else { continue };
        let remaining = end_line - li;
        for_each_pill_geom(line, pills, ctx, remaining, &mut scratch, &mut |_i: usize, pill: &PillChip, has_lead: bool, g: ChipGeom| {
            let radius_pt = pill.radius.map_or(5.0, |r| if r.is_finite() && r > 0.0 { r } else { 0.0 });
            let ring = pill.ring.and_then(|(c, w)| (w > 0.0 && w.is_finite()).then_some((c, w * scale)));
            let radius = (radius_pt * scale).min(g.rect[2].min(g.rect[3]) * 0.5);
            sinks.out.push(
                PaintedDeco::new(Deco { rect: g.rect, color: pill.bg.unwrap_or(bg), radius }, ring, g.byte)
                    .with_text_range(g.start_byte, g.end_byte)
                    .with_line(li as u32),
            );
            if has_lead && pill.has_lead_visual() {
                let px = (g.chip_pm.icon * scale).round().max(1.0);
                let ix = if g.rtl_lead { g.rect[0] + g.rect[2] - g.pad - px } else { g.rect[0] + g.pad };
                let at = [ix.round(), ((g.top + g.bot - px) * 0.5).round()];
                if let Some(pixels) = &pill.image {
                    if let Some(push_image) = sinks.push_image.as_deref_mut() {
                        push_image(pixels.clone(), px, at, pill.start);
                    }
                } else if let Some(icon) = pill.icon {
                    (sinks.push_icon)(PillIcon {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::span::BareIcon;

    fn make_pill(start: u32, end: u32, bare: bool) -> PillChip {
        PillChip {
            start,
            end,
            icon: None,
            icon_anim_rate: None,
            icon_playback: None,
            image: None,
            bg: None,
            fg: None,
            ring: None,
            radius: None,
            pad_x: None,
            margin_x: None,
            bare: bare.then(|| {
                Box::new(BareIcon {
                    size: 14.0,
                    gap: 4.0,
                    radius: 0.0,
                    image: None,
                    replace: None,
                    label: None,
                    help: None,
                })
            }),
        }
    }

    fn make_cache(raw: &[(usize, usize, f32, f32, f32, f32)]) -> LineRunCache {
        let mut runs = Vec::with_capacity(raw.len());
        let mut sorted = true;
        let mut prev_start = 0usize;
        let mut max_end = 0usize;
        for &(start, end, ascent, descent, x0, x1) in raw {
            if start < prev_start {
                sorted = false;
            }
            prev_start = start;
            max_end = max_end.max(end);
            runs.push(RunSummary { start, end, max_end, ascent, descent, x0, x1 });
        }
        LineRunCache { runs, loaded: true, indexed: sorted }
    }

    fn brute_runs(raw: &[(usize, usize, f32, f32, f32, f32)], start: usize, end: usize) -> (f32, f32, f32, f32) {
        let (mut asc, mut desc, mut x0, mut x1) = (0.0f32, 0.0f32, f32::INFINITY, f32::NEG_INFINITY);
        for &(rs, re, ra, rd, rx0, rx1) in raw {
            if rs < end && start < re {
                asc = asc.max(ra);
                desc = desc.max(rd);
                x0 = x0.min(rx0);
                x1 = x1.max(rx1);
            }
        }
        (asc, desc, x0, x1)
    }

    #[test]
    fn pill_straddle_matches_linear_oracle() {
        let cases = [
            vec![make_pill(0, 10, false), make_pill(5, 20, false), make_pill(2, 12, true)],
            (0..16u32).map(|k| make_pill(k * 10, k * 10 + 6, k % 5 == 0)).collect(),
            vec![
                make_pill(0, 100, true),
                make_pill(0, 12, false),
                make_pill(0, 40, false),
                make_pill(5, 5, false),
                make_pill(10, 6, false),
                make_pill(10, 25, false),
                make_pill(10, 18, false),
                make_pill(15, 30, false),
                make_pill(20, 50, false),
                make_pill(20, 20, false),
                make_pill(35, 35, false),
                make_pill(40, u32::MAX, false),
            ],
            (0..16u32).rev().map(|k| make_pill(k * 4, k * 4 + 20, k % 7 == 0)).collect(),
            (0..14u32).map(|k| make_pill(k * 3, k * 3 + 10, true)).collect(),
        ];
        let queries = [0usize, 1, 5, 6, 10, 12, 15, 20, 25, 40, 99, u32::MAX as usize - 1, u32::MAX as usize];
        for pills in &cases {
            for remaining in [1usize, 4usize] {
                let mut straddle = PillStraddle::Uninit;
                for &pos in &queries {
                    let mut got = Vec::new();
                    straddle.for_each_at(pills, pos, remaining, &mut |i| got.push(i));
                    let want: Vec<usize> = pills
                        .iter()
                        .enumerate()
                        .filter(|(_, p)| p.bare.is_none() && (p.start as usize) < pos && pos < p.end as usize)
                        .map(|(i, _)| i)
                        .collect();
                    assert_eq!(got, want, "pos={pos} remaining={remaining}");
                }
            }
        }
    }

    #[test]
    fn line_run_cache_matches_linear_oracle() {
        let sorted_large: Vec<_> = (0..16)
            .map(|k| (k * 5, k * 5 + 8, 10.0 + k as f32 * 0.25, 3.0, k as f32 * 10.0, k as f32 * 10.0 + 7.5))
            .collect();
        let rtl_large: Vec<_> = sorted_large.iter().copied().rev().collect();
        let edge_cases = [
            (0, 20, 12.0, 3.0, 1.0, 50.0),
            (5, 5, 18.0, 4.0, 2.0, 60.0),
            (8, 5, 15.0, 2.0, 0.5, 40.0),
            (10, 15, 11.0, 5.0, 10.0, 30.0),
            (10, 12, 13.0, 1.0, 12.0, 22.0),
            (20, 25, 9.0, 2.0, 55.0, 70.0),
            (25, 30, 14.0, 6.0, 70.0, 90.0),
            (30, 35, 16.0, 3.0, 90.0, 110.0),
            (35, 40, 17.0, 2.0, 110.0, 130.0),
            (40, 45, 19.0, 1.0, 130.0, 150.0),
        ];
        let edge_unsorted: Vec<_> = edge_cases.iter().copied().rev().collect();
        let probes = [(0, 0), (0, 10), (5, 5), (10, 5), (10, 12), (12, 14), (20, 20), (30, 60), (200, 250)];
        for raw in [&sorted_large[..4], &sorted_large, &rtl_large[..4], &rtl_large, &edge_cases[..], &edge_unsorted] {
            let mut cache = make_cache(raw);
            for pass in 0..2 {
                if pass == 1 {
                    cache.ensure_indexed();
                }
                for &(qs, qe) in &probes {
                    let g = cache.query(qs, qe);
                    let w = brute_runs(raw, qs, qe);
                    assert_eq!(
                        (g.0.to_bits(), g.1.to_bits(), g.2.to_bits(), g.3.to_bits()),
                        (w.0.to_bits(), w.1.to_bits(), w.2.to_bits(), w.3.to_bits()),
                        "pass={pass} query={qs}..{qe}"
                    );
                }
            }
        }
    }

    #[test]
    fn has_lead_matches_any_below_and_above_threshold() {
        let mut seen = FxHashSet::with_hasher(FxBuildHasher);
        for len in [0usize, 8, 16] {
            let leads: Vec<(usize, Option<usize>)> = (0..len).map(|k| ((k * 3) % 11, Some(k))).collect();
            let mut built = false;
            for probe in 0..16usize {
                let got = has_lead(&leads, &mut seen, &mut built, probe);
                let want = leads.iter().any(|&(idx, _)| idx == probe);
                assert_eq!(got, want, "len={len} probe={probe}");
            }
            assert_eq!(built, len > LINEAR_SCAN_MAX);
        }
    }

    #[test]
    fn pill_chips_streaming_and_windows_match() {
        static DOT: Icon = Icon { name: "dot", view: 24.0, body: "<circle cx=\"12\" cy=\"12\" r=\"8\"/>" };
        let mut content = String::new();
        let mut pills = Vec::new();
        for k in 0..12usize {
            if k > 0 {
                content.push(' ');
            }
            let start = content.len() as u32;
            content.push_str(&format!("@p{k:02}"));
            let end = content.len() as u32;
            let mut p = make_pill(start, end, k == 9);
            if k == 2 || k == 11 {
                p.image = Some(rune_image::pixels::Pixels::new());
            } else if k == 5 || k == 9 {
                p.icon = Some(&DOT);
            }
            pills.push(p);
        }
        let mut text = TextSystem::default();
        let style = TextStyle::new(14.0, 400.0);
        let layout = text.layout_blocks(&content, &[], &[], &pills, style, 2.0, Some(220.0), Alignment::Start);

        let (mut chips_a, mut icons_a, mut images_a) = (Vec::new(), Vec::new(), vec![(rune_image::pixels::Pixels::new(), 7.0, [1.0, 2.0])]);
        pill_chips_with_images(&layout, &pills, 14.0, 2.0, [0.5, 1.5], Color::BLACK, &mut chips_a, &mut icons_a, &mut images_a);

        let (mut chips_b, mut icons_b, mut images_b) = (Vec::new(), Vec::new(), Vec::new());
        pill_chips_with_images_in_lines(&layout, 0..layout.len(), &pills, 14.0, 2.0, [0.5, 1.5], Color::BLACK, &mut chips_b, &mut icons_b, &mut images_b);

        assert_eq!(chips_a.len(), chips_b.len());
        for (a, b) in chips_a.iter().zip(&chips_b) {
            assert_eq!((a.deco.rect, a.byte, a.start_byte, a.end_byte, a.line_index), (b.deco.rect, b.byte, b.start_byte, b.end_byte, b.line_index));
        }
        assert_eq!(icons_a.len(), icons_b.len());
        for (a, b) in icons_a.iter().zip(&icons_b) {
            assert_eq!((a.px, a.at, a.start), (b.px, b.at, b.start));
        }
        assert_eq!(images_a.len(), 1 + images_b.len());
        assert_eq!((images_a[0].1, images_a[0].2), (7.0, [1.0, 2.0]));
        for (k, b) in images_b.iter().enumerate() {
            assert_eq!((images_a[k + 1].1, images_a[k + 1].2), (b.1, b.2));
        }

        let (mut win_chips, mut win_icons, mut win_images) = (Vec::new(), Vec::new(), Vec::new());
        let (mut all_bare, mut win_bare) = (Vec::new(), Vec::new());
        let (mut all_boxes, mut win_boxes) = (Vec::new(), Vec::new());
        bare_icons(&layout, &pills, 2.0, [0.5, 1.5], &mut all_bare);
        pill_chip_boxes(&layout, 0..layout.len(), &pills, 14.0, 2.0, [0.5, 1.5], &mut all_boxes);
        for li in 0..layout.len() {
            pill_chips_with_images_in_lines(&layout, li..li + 1, &pills, 14.0, 2.0, [0.5, 1.5], Color::BLACK, &mut win_chips, &mut win_icons, &mut win_images);
            bare_icons_in_lines(&layout, li..li + 1, &pills, 2.0, [0.5, 1.5], &mut win_bare);
            pill_chip_boxes(&layout, li..li + 1, &pills, 14.0, 2.0, [0.5, 1.5], &mut win_boxes);
        }
        assert_eq!(win_chips.len(), chips_b.len());
        assert_eq!(win_icons.len(), icons_b.len());
        assert_eq!(win_images.len(), images_b.len());
        assert_eq!(win_bare, all_bare);
        assert_eq!(win_boxes, all_boxes);

        let (mut plain_chips, mut plain_icons) = (Vec::new(), Vec::new());
        pill_chips(&layout, &pills, 14.0, 2.0, [0.5, 1.5], Color::BLACK, &mut plain_chips, &mut plain_icons);
        assert_eq!(plain_chips.len(), chips_b.len());
        assert_eq!(plain_icons.len(), icons_b.len());

        let (hi, lo) = (layout.len() + 3, layout.len() + 1);
        for empty in [layout.len()..layout.len() + 2, hi..lo] {
            bare_icons_in_lines(&layout, empty.clone(), &pills, 2.0, [0.0, 0.0], &mut win_bare);
            pill_chip_boxes(&layout, empty, &pills, 14.0, 2.0, [0.0, 0.0], &mut win_boxes);
        }
        assert_eq!(win_bare, all_bare);
        assert_eq!(win_boxes, all_boxes);

        let plain = text.layout_blocks(&content, &[], &[], &[], style, 2.0, None, Alignment::Start);
        let mut plain_bare = Vec::new();
        bare_icons_in_lines(&plain, 0..plain.len(), &pills, 2.0, [0.0, 0.0], &mut plain_bare);
        assert!(plain_bare.is_empty());
    }
}
