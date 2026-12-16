//! Sectioned 2D virtual grids ([`El::virtual_grid_sections`], [`El::virtual_grid_sections_erased`])
//! and full-width grid rows ([`El::virtual_grid_full_rows`]).

use std::borrow::Cow;
use std::rc::Rc;

use crate::El;
use crate::el::virtual_list::GridFullRow;
use crate::states::StateRef;

use super::RowSource;

/// Descriptor for one section in [`El::virtual_grid_sections`] or
/// [`El::virtual_grid_sections_erased`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridSection {
    /// Number of tiles in this section (excluding its full-width header row).
    pub count: usize,
    /// Optional estimated height of this section's full-width header row in logical points.
    /// When `None`, the grid's cell height (`cell_size.1`) is used until the header mounts and
    /// measures its laid-out height.
    pub header_height: Option<f32>,
    /// Whether this section's header sticks to the top of its scroll viewport while its tiles
    /// scroll underneath (matching [`El::virtual_sticky_headers`]).
    pub sticky: bool,
}

impl GridSection {
    /// A section of `count` tiles preceded by a full-width header row using the grid's cell
    /// height (`cell_size.1`) as its initial height estimate.
    #[inline]
    pub const fn new(count: usize) -> Self {
        Self { count, header_height: None, sticky: false }
    }

    /// Sets the initial estimated height of this section's full-width header row in logical
    /// points (non-finite or sub-1.0 values clamp to `1.0`; measured layout height takes
    /// precedence once the header mounts).
    #[inline]
    pub const fn header_height(mut self, height: f32) -> Self {
        self.header_height = Some(height);
        self
    }

    /// Pins this section's full-width header at the top of the scroll viewport while its tiles
    /// scroll underneath.
    #[inline]
    pub const fn sticky(mut self) -> Self {
        self.sticky = true;
        self
    }
}

/// Identifies one item inside [`El::virtual_grid_sections`] or
/// [`El::virtual_grid_sections_erased`]: either a section's full-width header or a tile within
/// that section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GridSectionItem {
    /// Full-width header row for `0`-based section index.
    Header(usize),
    /// Tile at `0`-based `index` inside `0`-based `section`.
    Tile {
        /// 0-based section index.
        section: usize,
        /// 0-based tile index within `section`.
        index: usize,
    },
}

struct CompiledSections {
    total_items: usize,
    header_items: Rc<[usize]>,
    full_rows: Option<Rc<[GridFullRow]>>,
    sticky_headers: Option<Rc<[(usize, u8)]>>,
}

fn compile_sections(sections: impl IntoIterator<Item = GridSection>) -> CompiledSections {
    let iter = sections.into_iter();
    let (lower, _) = iter.size_hint();
    let mut header_items = Vec::with_capacity(lower);
    let mut full_rows = Vec::with_capacity(lower);
    let mut sticky = Vec::new();
    let mut total_items = 0usize;
    for sec in iter {
        let header_item = total_items;
        header_items.push(header_item);
        full_rows.push(GridFullRow {
            item: header_item,
            height: GridFullRow::sanitize_height(sec.header_height),
        });
        if sec.sticky {
            sticky.push((header_item, 0));
        }
        total_items = total_items.saturating_add(1).saturating_add(sec.count);
    }
    CompiledSections {
        total_items,
        header_items: Rc::from(header_items),
        full_rows: (!full_rows.is_empty()).then(|| Rc::from(full_rows)),
        sticky_headers: (!sticky.is_empty()).then(|| Rc::from(sticky)),
    }
}

#[inline]
fn resolve_item(header_items: &[usize], flat_index: usize) -> GridSectionItem {
    if header_items.is_empty() {
        return GridSectionItem::Tile { section: 0, index: flat_index };
    }
    let pos = header_items.partition_point(|&h| h <= flat_index).saturating_sub(1);
    let h = header_items[pos];
    if h == flat_index {
        GridSectionItem::Header(pos)
    } else {
        GridSectionItem::Tile { section: pos, index: flat_index - h - 1 }
    }
}

fn typed_key_fn<S: 'static, F: for<'a> Fn(&'a S, usize) -> Cow<'a, str>>(f: F) -> F {
    f
}

fn erased_key_fn<F: for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str>>(f: F) -> F {
    f
}

impl El {
    /// Marks the given 0-based item indices in an [`El::virtual_grid`] (or
    /// [`El::virtual_grid_erased`]) as full-width rows (section headers, dividers, or banners).
    ///
    /// Each marked item breaks any preceding partial tile row cleanly, occupies its own row
    /// spanning the container's inner width, and starts the next tile on a fresh row in column 0.
    /// Combine with [`El::virtual_sticky_headers`] using the same item indices to pin the active
    /// section header at the top of the scroll viewport while its tiles scroll beneath it.
    ///
    /// Indices may be passed in any order; duplicates and out-of-bounds indices are ignored. May
    /// be called before or after [`El::virtual_grid`].
    pub fn virtual_grid_full_rows(mut self, indices: impl IntoIterator<Item = usize>) -> Self {
        let mut sorted: Vec<usize> = indices.into_iter().collect();
        rune_core::sort::sort_usize(&mut sorted);
        sorted.dedup();
        let entries: Vec<GridFullRow> =
            sorted.into_iter().map(|item| GridFullRow { item, height: None }).collect();
        self.cold_mut().virtual_grid_full_rows = (!entries.is_empty()).then(|| Rc::from(entries));
        self
    }

    /// Sectioned counterpart to [`El::virtual_grid`]: groups equal-sized tiles into sections,
    /// each preceded by a full-width header row.
    ///
    /// Tiles within each section auto-reflow into columns derived from the container width (or
    /// locked via [`El::virtual_grid_cols`]). A partial last tile row in section `i` breaks
    /// cleanly before section `i + 1`'s full-width header rather than placing tiles from section
    /// `i + 1` onto section `i`'s incomplete row. Sections marked with [`GridSection::sticky`]
    /// pin their header at the top of the scroll viewport while their tiles scroll underneath.
    ///
    /// Only visible section headers (plus the active sticky header when scrolled past) and
    /// visible tile rows within the viewport plus overscan are built and mounted.
    ///
    /// ```
    /// # use rune::{El, GridSection, GridSectionItem, ScrollSpec, col, el, row, text};
    /// # struct App { counts: Vec<usize> }
    /// # let s = App { counts: vec![13, 27, 9] };
    /// # let _el: El =
    /// col().key("scroll").size(800.0, 600.0).scroll(ScrollSpec { stick_bottom: false }).child(
    ///     col().key("grid").w_full().gap(8.0).virtual_grid_sections(
    ///         s.counts.iter().map(|&n| GridSection::new(n).header_height(32.0).sticky()),
    ///         (96.0, 96.0),
    ///         |_: &App, item| match item {
    ///             GridSectionItem::Header(sec) => format!("hdr-{sec}").into(),
    ///             GridSectionItem::Tile { section, index } => format!("t-{section}-{index}").into(),
    ///         },
    ///         |_: &App, item| match item {
    ///             GridSectionItem::Header(sec) => row().w_full().h(32.0).child(text(format!("Section {sec}"))),
    ///             GridSectionItem::Tile { section, index } => el().size(96.0, 96.0).child(text(format!("{section}:{index}"))),
    ///         },
    ///     ),
    /// )
    /// # ;
    /// ```
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_grid_sections<S: 'static>(
        mut self,
        sections: impl IntoIterator<Item = GridSection>,
        cell_size: (f32, f32),
        key: impl for<'a> Fn(&'a S, GridSectionItem) -> Cow<'a, str> + 'static,
        build: impl Fn(&S, GridSectionItem) -> El + 'static,
    ) -> Self {
        let compiled = compile_sections(sections);
        let headers_k = Rc::clone(&compiled.header_items);
        let headers_b = compiled.header_items;
        let source = RowSource::new(
            compiled.total_items,
            typed_key_fn::<S, _>(move |s, i| key(s, resolve_item(&headers_k, i))),
            move |s: &S, i| build(s, resolve_item(&headers_b, i)),
        );
        let cold = self.cold_mut();
        cold.virtual_grid_full_rows = compiled.full_rows;
        cold.virtual_sticky_headers = compiled.sticky_headers;
        self.set_virtual_grid(source, cell_size)
    }

    /// Type-erased counterpart to [`El::virtual_grid_sections`], delivering the window's active
    /// state via [`StateRef`] so non-generic component builders can create sectioned 2D grids
    /// without naming `S`.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_grid_sections_erased(
        mut self,
        sections: impl IntoIterator<Item = GridSection>,
        cell_size: (f32, f32),
        key: impl for<'a> Fn(StateRef<'a>, GridSectionItem) -> Cow<'a, str> + 'static,
        build: impl Fn(StateRef<'_>, GridSectionItem) -> El + 'static,
    ) -> Self {
        let compiled = compile_sections(sections);
        let headers_k = Rc::clone(&compiled.header_items);
        let headers_b = compiled.header_items;
        let source = RowSource::new_erased(
            compiled.total_items,
            erased_key_fn(move |s, i| key(s, resolve_item(&headers_k, i))),
            move |s, i| build(s, resolve_item(&headers_b, i)),
        );
        let cold = self.cold_mut();
        cold.virtual_grid_full_rows = compiled.full_rows;
        cold.virtual_sticky_headers = compiled.sticky_headers;
        self.set_virtual_grid(source, cell_size)
    }
}
