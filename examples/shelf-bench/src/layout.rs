//! Shelf layout modes (`masonry` and `uniform`), strip-indexed masonry placement, and card view.

use rune::{Color, Cursor, El, Pixels, SurfaceFit, TextStyle, col, el, oklch, oklcha, row, text};

use crate::tiles::{Catalog, CatalogItem};

pub const WINDOW_W: f32 = 1280.0;
pub const WINDOW_H: f32 = 820.0;
pub const HEADER_H: f32 = 58.0;
pub const FILTER_BAR_H: f32 = 42.0;
pub const SHELF_PAD: f32 = 20.0;
pub const CARD_GAP: f32 = 14.0;
pub const CARD_FOOTER_H: f32 = 52.0;
pub const UNIFORM_MEDIA_H: f32 = 196.0;
pub const UNIFORM_CARD_H: f32 = UNIFORM_MEDIA_H + CARD_FOOTER_H;
pub const STRIP_H: f32 = 480.0;

/// Visual layout mode for the 7,300-item image shelf.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LayoutMode {
    #[default]
    Masonry,
    Uniform,
}

impl LayoutMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Masonry => "masonry",
            Self::Uniform => "uniform",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("masonry") {
            Some(Self::Masonry)
        } else if trimmed.eq_ignore_ascii_case("uniform") {
            Some(Self::Uniform)
        } else {
            None
        }
    }
}

/// Computes responsive shelf column count and exact card width for an available inner width.
pub fn shelf_columns(avail_w: f32) -> (usize, f32) {
    let inner = avail_w.max(320.0);
    let cols = ((inner + CARD_GAP) / (230.0 + CARD_GAP)).floor().clamp(2.0, 6.0) as usize;
    let total_gaps = CARD_GAP * (cols.saturating_sub(1) as f32);
    let col_w = ((inner - total_gaps) / cols as f32).floor().max(120.0);
    (cols, col_w)
}

/// Exact global position and size of one card in the masonry shelf.
#[derive(Clone, Copy, Debug)]
pub struct PlacedCard {
    pub catalog_idx: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub media_h: f32,
}

/// One horizontal strip mounted by `El::virtual_rows` in masonry mode.
#[derive(Clone, Copy, Debug)]
pub struct MasonryStrip {
    pub y: f32,
    pub h: f32,
    pub start: usize,
    pub end: usize,
}

/// Cached shortest-column masonry layout partitioned into uniform-band virtual strips.
#[derive(Clone, Debug)]
pub struct MasonryPlan {
    pub cols: usize,
    pub width_bucket: u32,
    pub filter_version: u64,
    pub version: u64,
    pub cards: Vec<PlacedCard>,
    pub strips: Vec<MasonryStrip>,
}

impl MasonryPlan {
    /// Builds a global gapless shortest-column masonry plan for `visible` catalog items.
    pub fn build(
        catalog: &Catalog,
        visible: &[usize],
        avail_w: f32,
        filter_version: u64,
        version: u64,
    ) -> Self {
        let width_bucket = avail_w.round().max(320.0) as u32;
        let (cols, col_w) = shelf_columns(width_bucket as f32);
        let mut col_y = vec![0.0_f32; cols];
        let mut raw = Vec::with_capacity(visible.len());

        for &catalog_idx in visible {
            let item = &catalog.items[catalog_idx];
            let mut best_col = 0usize;
            let mut best_y = col_y[0];
            for (c, &cy) in col_y.iter().enumerate().skip(1) {
                if cy < best_y {
                    best_y = cy;
                    best_col = c;
                }
            }
            let media_h = (col_w / item.aspect_ratio).clamp(132.0, 340.0).round();
            let h = media_h + CARD_FOOTER_H;
            let x = best_col as f32 * (col_w + CARD_GAP);
            let y = best_y;
            col_y[best_col] = y + h + CARD_GAP;
            raw.push(PlacedCard { catalog_idx, x, y, w: col_w, media_h });
        }

        let total_height = col_y.into_iter().fold(0.0_f32, f32::max).max(1.0);
        let strip_count = (total_height / STRIP_H).ceil().max(1.0) as usize;
        let mut counts = vec![0usize; strip_count];
        for card in &raw {
            let idx = ((card.y / STRIP_H).floor() as usize).min(strip_count - 1);
            counts[idx] += 1;
        }

        let mut strips = Vec::with_capacity(strip_count);
        let mut cursor = vec![0usize; strip_count];
        let mut offset = 0usize;
        for s in 0..strip_count {
            let y = s as f32 * STRIP_H;
            let h = if s + 1 == strip_count {
                (total_height - y).max(1.0)
            } else {
                STRIP_H
            };
            let start = offset;
            let end = start + counts[s];
            cursor[s] = start;
            offset = end;
            strips.push(MasonryStrip { y, h, start, end });
        }

        let placeholder = PlacedCard {
            catalog_idx: 0,
            x: 0.0,
            y: 0.0,
            w: col_w,
            media_h: UNIFORM_MEDIA_H,
        };
        let mut cards = vec![placeholder; raw.len()];
        for card in raw {
            let idx = ((card.y / STRIP_H).floor() as usize).min(strip_count - 1);
            let slot = cursor[idx];
            cards[slot] = card;
            cursor[idx] = slot + 1;
        }

        Self {
            cols,
            width_bucket,
            filter_version,
            version,
            cards,
            strips,
        }
    }

    /// Rebuilds the plan only when the rounded viewport width or filter version changed.
    pub fn ensure(&mut self, catalog: &Catalog, visible: &[usize], avail_w: f32, filter_version: u64) {
        let bucket = avail_w.round().max(320.0) as u32;
        if self.width_bucket == bucket && self.filter_version == filter_version {
            return;
        }
        *self = Self::build(catalog, visible, avail_w, filter_version, self.version + 1);
    }
}

/// Surface colors shared by shelf cards and header chrome.
#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color,
    pub bar: Color,
    pub card: Color,
    pub card_border: Color,
    pub card_hover_border: Color,
    pub text: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub pill_bg: Color,
    pub pill_active: Color,
}

impl Palette {
    pub fn dark() -> Self {
        Self {
            bg: oklch(0.145, 0.005, 265.0),
            bar: oklch(0.182, 0.006, 265.0),
            card: oklch(0.205, 0.006, 265.0),
            card_border: oklcha(1.0, 0.0, 0.0, 0.075),
            card_hover_border: oklcha(1.0, 0.0, 0.0, 0.22),
            text: oklch(0.955, 0.003, 265.0),
            text_muted: oklch(0.69, 0.008, 265.0),
            accent: oklch(0.68, 0.16, 248.0),
            pill_bg: oklcha(1.0, 0.0, 0.0, 0.055),
            pill_active: oklch(0.62, 0.16, 248.0),
        }
    }
}

/// Builds one image card with rounded artwork media, title, subtitle, tag, and selection ring.
pub fn build_card<S: 'static>(
    item: &CatalogItem,
    pixels: &Pixels,
    width: f32,
    media_h: f32,
    selected: bool,
    palette: Palette,
    on_select: impl Fn(&mut S) + 'static,
) -> El {
    let border_w = if selected { 1.5 } else { 1.0 };
    let border_col = if selected { palette.accent } else { palette.card_border };
    let card_h = media_h + CARD_FOOTER_H;

    let media = el()
        .key("media")
        .w(width)
        .h(media_h)
        .corners([10.0, 10.0, 0.0, 0.0])
        .pixels_fit(pixels, SurfaceFit::Fill);

    let mut title_buf = [0u8; 32];
    let title = item.format_title_into(&mut title_buf);
    let title_row = row()
        .w_full()
        .gap(6.0)
        .items_center()
        .child(
            text(title)
                .font(TextStyle::new(12.5, 600.0))
                .color(palette.text)
                .truncate()
                .grow(1.0),
        )
        .child(el().size(6.0, 6.0).radius(3.0).fill(item.accent));

    let meta_row = row()
        .w_full()
        .gap(6.0)
        .items_center()
        .child(
            text(item.subtitle)
                .font(TextStyle::new(10.5, 400.0))
                .color(palette.text_muted)
                .truncate()
                .grow(1.0),
        )
        .child(
            text(item.tag)
                .font(TextStyle::new(10.5, 500.0))
                .color(item.accent),
        );

    let footer = col()
        .w_full()
        .h(CARD_FOOTER_H)
        .px(10.0)
        .py(8.0)
        .gap(3.0)
        .child(title_row)
        .child(meta_row);

    col()
        .size(width, card_h)
        .radius(10.0)
        .fill(palette.card)
        .border(border_w, border_col)
        .hover_border(if selected { palette.accent } else { palette.card_hover_border })
        .cursor(Cursor::Pointer)
        .on_press(on_select)
        .child(media)
        .child(footer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiles::ITEM_COUNT;

    #[test]
    fn masonry_plan_places_all_7300_items_without_dropping_any() {
        let catalog = Catalog::build();
        let visible: Vec<usize> = (0..ITEM_COUNT).collect();
        let plan = MasonryPlan::build(&catalog, &visible, WINDOW_W - SHELF_PAD * 2.0, 1, 1);
        assert_eq!(plan.cards.len(), ITEM_COUNT);
        assert!((2..=6).contains(&plan.cols));
        let covered: usize = plan.strips.iter().map(|s| s.end - s.start).sum();
        assert_eq!(covered, ITEM_COUNT);
        let strip_sum: f32 = plan.strips.iter().map(|s| s.h).sum();
        assert!(strip_sum > 10_000.0);
    }

    #[test]
    fn layout_mode_parses_both_variants() {
        assert_eq!(LayoutMode::parse("masonry"), Some(LayoutMode::Masonry));
        assert_eq!(LayoutMode::parse("UNIFORM"), Some(LayoutMode::Uniform));
        assert_eq!(LayoutMode::parse("other"), None);
    }
}