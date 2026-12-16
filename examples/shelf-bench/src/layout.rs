//! Shelf layout modes (`masonry` and `uniform`), strip-indexed masonry placement, and card view.

use rune::{
    Color, Cursor, El, Pixels, SurfaceFit, TextStyle, Tx, col, el, oklch, oklcha, row, text,
};

use crate::tiles::{Catalog, CatalogItem, tile_mask_bit};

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
pub const SHELF_OVERSCAN_VP: f32 = 2.0;
/// Frame-0 prewarm and initial mount overscan (`1.15x` viewport) so Frame 0 displays 100% of
/// initial visible tiles plus a safety guard with zero synchronous UI-thread tile rasterization,
/// before promoting to `SHELF_OVERSCAN_VP` (`2.0x`) once Frame 0 presents.
pub const SHELF_FRAME0_PREWARM_OVERSCAN_VP: f32 = 0.15;
pub const SHELF_OVERSCAN_EDGE: f32 = 0.5;

/// Explicit launch-overscan state machine for the shelf's virtual list and grid.
///
/// Both Masonry (`virtual_row_heights`) and Uniform (`virtual_grid`) mount their full target
/// window synchronously on Frame 0, so keeping overscan at `SHELF_FRAME0_PREWARM_OVERSCAN_VP`
/// until Frame 0 presents ensures every mounted Frame-0 card hits the parallel prewarm cache,
/// then promotes to `SHELF_OVERSCAN_VP` for post-launch scrolling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LaunchOverscanState {
    #[default]
    Frame0Pending,
    Frame0Armed,
    Runtime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchOverscanEvent {
    PollFrame0,
    FirstFramePresented,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchOverscanEffect {
    ArmAfterPresented,
    PromoteOverscan,
}

impl LaunchOverscanState {
    #[inline]
    pub const fn overscan_vp(self) -> f32 {
        match self {
            Self::Frame0Pending | Self::Frame0Armed => SHELF_FRAME0_PREWARM_OVERSCAN_VP,
            Self::Runtime => SHELF_OVERSCAN_VP,
        }
    }

    #[inline]
    pub const fn fill_mode(self) -> rune::VirtualFill {
        match self {
            Self::Frame0Pending | Self::Frame0Armed => rune::VirtualFill::Budgeted,
            Self::Runtime => rune::VirtualFill::Lazy,
        }
    }

    pub fn step(&mut self, event: LaunchOverscanEvent) -> Option<LaunchOverscanEffect> {
        match (*self, event) {
            (Self::Frame0Pending, LaunchOverscanEvent::PollFrame0) => {
                *self = Self::Frame0Armed;
                Some(LaunchOverscanEffect::ArmAfterPresented)
            }
            (Self::Frame0Pending | Self::Frame0Armed, LaunchOverscanEvent::FirstFramePresented) => {
                *self = Self::Runtime;
                Some(LaunchOverscanEffect::PromoteOverscan)
            }
            _ => None,
        }
    }
}

/// `Send` launch bundle prewarmed off the UI thread via `App::init_send`.
pub struct PrewarmedShelf {
    pub catalog: Catalog,
    pub visible: Vec<usize>,
    pub masonry: MasonryPlan,
}

impl PrewarmedShelf {
    pub fn build(mode: LayoutMode) -> Self {
        let catalog = Catalog::build();
        let visible: Vec<usize> = (0..catalog.items.len()).collect();
        let mut masonry = MasonryPlan::empty();
        if mode == LayoutMode::Masonry {
            masonry.ensure(&catalog, &visible, WINDOW_W - SHELF_PAD * 2.0, 1);
        }
        let initial_tiles = tile_mask_for_band(
            &catalog,
            &visible,
            mode,
            &masonry,
            (WINDOW_W, WINDOW_H),
            0.0,
            SHELF_FRAME0_PREWARM_OVERSCAN_VP,
        );
        catalog.prewarm_tiles(initial_tiles);
        Self {
            catalog,
            visible,
            masonry,
        }
    }
}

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
    let cols = ((inner + CARD_GAP) / (230.0 + CARD_GAP))
        .floor()
        .clamp(2.0, 6.0) as usize;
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
    /// Empty placeholder plan kept until masonry mode is first rendered (zero allocations).
    pub const fn empty() -> Self {
        Self {
            cols: 0,
            width_bucket: 0,
            filter_version: 0,
            version: 0,
            cards: Vec::new(),
            strips: Vec::new(),
        }
    }

    /// Whether this plan has been built for a concrete viewport width and filter version.
    #[cfg(test)]
    #[inline]
    pub const fn is_built(&self) -> bool {
        self.width_bucket != 0
    }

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
            raw.push(PlacedCard {
                catalog_idx,
                x,
                y,
                w: col_w,
                media_h,
            });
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
    pub fn ensure(
        &mut self,
        catalog: &Catalog,
        visible: &[usize],
        avail_w: f32,
        filter_version: u64,
    ) {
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

/// Bitmask of procedural tile indices intersecting the shelf viewport expanded by `overscan_vp`
/// viewport heights. At `0.0`, matches strictly visible cards for idle pruning; at
/// `SHELF_FRAME0_PREWARM_OVERSCAN_VP`, matches the initial Frame-0 viewport plus guard for parallel
/// prewarm without rasterizing the full `SHELF_OVERSCAN_VP` scroll window before first pixels.
pub fn tile_mask_for_band(
    catalog: &Catalog,
    visible: &[usize],
    mode: LayoutMode,
    plan: &MasonryPlan,
    viewport: (f32, f32),
    scroll_y: f32,
    overscan_vp: f32,
) -> u128 {
    let (win_w, win_h) = viewport;
    let vp_h = (win_h - HEADER_H - FILTER_BAR_H).max(0.0);
    let scroll_y = scroll_y.max(0.0);
    let pad_vp = vp_h * overscan_vp.max(0.0);
    let vis_top = scroll_y - pad_vp - SHELF_PAD;
    let vis_bot = scroll_y + vp_h + pad_vp - SHELF_PAD;
    if vis_bot <= 0.0 || visible.is_empty() {
        return 0;
    }
    let mut mask = 0u128;
    match mode {
        LayoutMode::Masonry => {
            let first = ((vis_top.max(0.0) / STRIP_H).floor() as usize).min(plan.strips.len());
            let last = ((vis_bot / STRIP_H).ceil() as usize).min(plan.strips.len());
            let strip_start = if overscan_vp == 0.0 {
                first.saturating_sub(1)
            } else {
                first
            };
            for strip in &plan.strips[strip_start..last] {
                for placed in &plan.cards[strip.start..strip.end] {
                    if overscan_vp > 0.0
                        || (placed.y < vis_bot
                            && placed.y + placed.media_h + CARD_FOOTER_H > vis_top)
                    {
                        mask |= tile_mask_bit(catalog.items[placed.catalog_idx].tile_index);
                    }
                }
            }
        }
        LayoutMode::Uniform => {
            let avail_w = (win_w - SHELF_PAD * 2.0).max(320.0);
            let (cols, _) = shelf_columns(avail_w);
            let stride = UNIFORM_CARD_H + CARD_GAP;
            let total_rows = visible.len().div_ceil(cols);
            let first =
                (((vis_top - UNIFORM_CARD_H).max(0.0) / stride).floor() as usize).min(total_rows);
            let last = ((vis_bot / stride).ceil() as usize).min(total_rows);
            for row in first..last {
                let row_top = row as f32 * stride;
                if overscan_vp > 0.0 || (row_top < vis_bot && row_top + UNIFORM_CARD_H > vis_top) {
                    let start = row * cols;
                    let end = (start + cols).min(visible.len());
                    for &cat_idx in &visible[start..end] {
                        mask |= tile_mask_bit(catalog.items[cat_idx].tile_index);
                    }
                }
            }
        }
    }
    mask
}

/// Builds one segmented layout-mode pill button for the header bar.
pub fn mode_pill<S: 'static>(
    label: &'static str,
    active: bool,
    target: LayoutMode,
    p: Palette,
    on_select: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let key = if target == LayoutMode::Masonry {
        "mode-masonry"
    } else {
        "mode-uniform"
    };
    row()
        .key(key)
        .h(28.0)
        .px(12.0)
        .center()
        .radius(6.0)
        .fill(if active {
            p.pill_active
        } else {
            Color::TRANSPARENT
        })
        .hover(if active {
            Color::TRANSPARENT
        } else {
            oklcha(1.0, 0.0, 0.0, 0.06)
        })
        .cursor(Cursor::Pointer)
        .on_press(on_select)
        .child(
            text(label)
                .font(TextStyle::new(12.0, if active { 600.0 } else { 500.0 }))
                .color(if active {
                    oklch(0.99, 0.0, 0.0)
                } else {
                    p.text_muted
                }),
        )
}

/// Builds one category filter chip for the filter bar.
pub fn tag_chip<S: 'static>(
    key: &'static str,
    label: &'static str,
    active: bool,
    p: Palette,
    on_toggle: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .h(24.0)
        .px(10.0)
        .center()
        .radius(12.0)
        .fill(if active {
            p.accent.alpha(0.22)
        } else {
            p.pill_bg
        })
        .border(1.0, if active { p.accent } else { p.card_border })
        .hover(oklcha(1.0, 0.0, 0.0, 0.05))
        .cursor(Cursor::Pointer)
        .on_press(on_toggle)
        .child(
            text(label)
                .font(TextStyle::new(11.0, if active { 600.0 } else { 500.0 }))
                .color(if active { p.text } else { p.text_muted }),
        )
}

/// Builds the empty-results view shown when search/tag filters match zero cards.
pub fn empty_shelf_state<S: 'static>(
    p: Palette,
    on_reset: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    col()
        .key("empty-state")
        .w_full()
        .h(360.0)
        .center()
        .gap(12.0)
        .child(
            text("No matching cards")
                .font(TextStyle::new(15.0, 600.0))
                .color(p.text),
        )
        .child(
            row()
                .key("reset-filters")
                .h(32.0)
                .px(14.0)
                .center()
                .radius(8.0)
                .fill(p.accent)
                .cursor(Cursor::Pointer)
                .on_press(on_reset)
                .child(
                    text("Reset filters")
                        .font(TextStyle::new(12.0, 600.0))
                        .color(oklch(0.99, 0.0, 0.0)),
                ),
        )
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
    let border_col = if selected {
        palette.accent
    } else {
        palette.card_border
    };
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
        .hover_border(if selected {
            palette.accent
        } else {
            palette.card_hover_border
        })
        .cursor(Cursor::Pointer)
        .on_press(on_select)
        .child(media)
        .child(footer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiles::{ITEM_COUNT, TILE_POOL_SIZE};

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
    fn masonry_plan_empty_stays_unbuilt_until_first_ensure() {
        let catalog = Catalog::build();
        let visible: Vec<usize> = (0..ITEM_COUNT).collect();
        let mut plan = MasonryPlan::empty();
        assert!(!plan.is_built());
        assert!(plan.cards.is_empty());
        assert!(plan.strips.is_empty());

        plan.ensure(&catalog, &visible, WINDOW_W - SHELF_PAD * 2.0, 1);
        assert!(plan.is_built());
        assert_eq!(plan.version, 1);
        assert_eq!(plan.cards.len(), ITEM_COUNT);

        plan.ensure(&catalog, &visible, WINDOW_W - SHELF_PAD * 2.0, 1);
        assert_eq!(
            plan.version, 1,
            "unchanged width and filter must reuse cached plan"
        );
    }

    #[test]
    fn layout_mode_parses_both_variants() {
        assert_eq!(LayoutMode::parse("masonry"), Some(LayoutMode::Masonry));
        assert_eq!(LayoutMode::parse("UNIFORM"), Some(LayoutMode::Uniform));
        assert_eq!(LayoutMode::parse("other"), None);
    }

    #[test]
    fn frame0_prewarm_mask_stays_bounded_and_visible_mask_prunes_overscan_in_both_modes() {
        let mut uniform_catalog = Catalog::build();
        let visible: Vec<usize> = (0..uniform_catalog.items.len()).collect();
        let empty_masonry = MasonryPlan::empty();
        let uniform_full_overscan = tile_mask_for_band(
            &uniform_catalog,
            &visible,
            LayoutMode::Uniform,
            &empty_masonry,
            (WINDOW_W, WINDOW_H),
            0.0,
            SHELF_OVERSCAN_VP,
        );
        let uniform_prewarm = tile_mask_for_band(
            &uniform_catalog,
            &visible,
            LayoutMode::Uniform,
            &empty_masonry,
            (WINDOW_W, WINDOW_H),
            0.0,
            SHELF_FRAME0_PREWARM_OVERSCAN_VP,
        );
        let uniform_vis = tile_mask_for_band(
            &uniform_catalog,
            &visible,
            LayoutMode::Uniform,
            &empty_masonry,
            (WINDOW_W, WINDOW_H),
            0.0,
            0.0,
        );
        assert!(
            !empty_masonry.is_built(),
            "uniform launch must leave MasonryPlan unbuilt"
        );
        assert_eq!(
            uniform_vis & !uniform_prewarm,
            0,
            "visible tiles must be a subset of Frame-0 prewarm"
        );
        assert_eq!(
            uniform_prewarm & !uniform_full_overscan,
            0,
            "Frame-0 prewarm must stay within runtime scroll overscan"
        );
        assert!(
            uniform_prewarm.count_ones() >= 15
                && uniform_prewarm.count_ones() < uniform_full_overscan.count_ones()
                && (uniform_prewarm.count_ones() as usize) < TILE_POOL_SIZE
        );
        uniform_catalog.prewarm_tiles(uniform_prewarm);
        assert_eq!(
            uniform_catalog.materialized_tile_count(),
            uniform_prewarm.count_ones() as usize
        );
        let pruned_u = uniform_catalog.prune_unshown_tiles(uniform_vis);
        assert!(
            pruned_u > 0,
            "idle prune must reclaim overscan-only uniform tiles"
        );
        assert_eq!(
            uniform_catalog.materialized_tile_count(),
            uniform_vis.count_ones() as usize
        );

        let mut masonry_catalog = Catalog::build();
        let mut masonry = MasonryPlan::empty();
        masonry.ensure(&masonry_catalog, &visible, WINDOW_W - SHELF_PAD * 2.0, 1);
        let masonry_full_overscan = tile_mask_for_band(
            &masonry_catalog,
            &visible,
            LayoutMode::Masonry,
            &masonry,
            (WINDOW_W, WINDOW_H),
            0.0,
            SHELF_OVERSCAN_VP,
        );
        let masonry_prewarm = tile_mask_for_band(
            &masonry_catalog,
            &visible,
            LayoutMode::Masonry,
            &masonry,
            (WINDOW_W, WINDOW_H),
            0.0,
            SHELF_FRAME0_PREWARM_OVERSCAN_VP,
        );
        let masonry_vis = tile_mask_for_band(
            &masonry_catalog,
            &visible,
            LayoutMode::Masonry,
            &masonry,
            (WINDOW_W, WINDOW_H),
            0.0,
            0.0,
        );
        assert_eq!(
            masonry_vis & !masonry_prewarm,
            0,
            "visible masonry tiles must be a subset of Frame-0 prewarm"
        );
        assert_eq!(
            masonry_prewarm & !masonry_full_overscan,
            0,
            "Frame-0 masonry prewarm must stay within runtime scroll overscan"
        );
        assert!(
            masonry_prewarm.count_ones() >= 15
                && masonry_prewarm.count_ones() < masonry_full_overscan.count_ones()
                && (masonry_prewarm.count_ones() as usize) < TILE_POOL_SIZE
        );
        masonry_catalog.prewarm_tiles(masonry_prewarm);
        assert_eq!(
            masonry_catalog.materialized_tile_count(),
            masonry_prewarm.count_ones() as usize
        );
        let pruned_m = masonry_catalog.prune_unshown_tiles(masonry_vis);
        assert!(
            pruned_m > 0,
            "idle prune must reclaim overscan-only masonry tiles"
        );
        assert_eq!(
            masonry_catalog.materialized_tile_count(),
            masonry_vis.count_ones() as usize
        );
    }

    #[test]
    fn launch_overscan_state_and_prewarmed_shelf_cover_frame0_without_ui_thread_misses() {
        let mut state = LaunchOverscanState::default();
        assert_eq!(state.overscan_vp(), SHELF_FRAME0_PREWARM_OVERSCAN_VP);
        assert_eq!(
            state.step(LaunchOverscanEvent::PollFrame0),
            Some(LaunchOverscanEffect::ArmAfterPresented)
        );
        assert_eq!(state, LaunchOverscanState::Frame0Armed);
        assert_eq!(state.overscan_vp(), SHELF_FRAME0_PREWARM_OVERSCAN_VP);
        assert_eq!(state.step(LaunchOverscanEvent::PollFrame0), None);
        assert_eq!(
            state.step(LaunchOverscanEvent::FirstFramePresented),
            Some(LaunchOverscanEffect::PromoteOverscan)
        );
        assert_eq!(state, LaunchOverscanState::Runtime);
        assert_eq!(state.overscan_vp(), SHELF_OVERSCAN_VP);
        assert_eq!(state.step(LaunchOverscanEvent::FirstFramePresented), None);

        for mode in [LayoutMode::Uniform, LayoutMode::Masonry] {
            let prewarmed = PrewarmedShelf::build(mode);
            let frame0_mask = tile_mask_for_band(
                &prewarmed.catalog,
                &prewarmed.visible,
                mode,
                &prewarmed.masonry,
                (WINDOW_W, WINDOW_H),
                0.0,
                LaunchOverscanState::Frame0Armed.overscan_vp(),
            );
            assert_eq!(
                prewarmed.catalog.materialized_tile_count(),
                frame0_mask.count_ones() as usize,
                "PrewarmedShelf::build({mode:?}) must prewarm 100% of Frame-0 mounted tiles",
            );
        }
    }
}
