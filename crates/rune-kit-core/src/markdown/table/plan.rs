//! A top-level table split across a document's virtual rows.
use super::*;

/// An immutable snapshot of one GFM table. Cloning shares its parsed cells, source
/// maps, callbacks and resolved geometry. Recreate it when the source, style,
/// font epoch or known text width changes.
///
/// Plan once, then build only mounted rows. Use the document's [`El::scroll_xy`]
/// viewport for horizontal overflow, never one viewport per row. In a flattened
/// document, put selection and copy handling on the document's common ancestor.
///
/// ```
/// # use rune::{GrowthSpec, col};
/// # use rune_kit_core::{Markdown, MarkdownStyle};
/// let plan = Markdown::new("| Name |\n| --- |\n| Ada |").selectable(true)
///     .table_plan(0, &MarkdownStyle::neutral(false)).unwrap();
/// let keys = plan.clone();
/// let rows = plan.clone();
/// let stack = col().growth(GrowthSpec::default()).virtual_rows(
///     plan.body_row_count() + 1, 32.0,
///     move |_: &(), i| keys.row_key(i).into(),
///     move |_: &(), i| if i == 0 { rows.render_header() } else { rows.render_body_row(i - 1) },
/// );
/// let document = col().scroll_xy().child(plan.wrap_rows(stack));
/// ```
#[derive(Clone)]
pub struct TablePlan(Rc<Plan>);

struct Plan {
    cfg: Markdown,
    style: MarkdownStyle,
    doc: cache::Doc,
    meta: cache::Meta,
    index: usize,
    key: Rc<str>,
    geom: Geometry,
    direction: Option<rune::Direction>,
    estimate: Option<Box<[f32]>>,
}

fn rows<'a>(doc: &'a cache::Doc, meta: &'a cache::Meta, index: usize) -> Option<Rows<'a>> {
    let Block::Table(t) = doc.0.get(index)? else { return None };
    let (head_maps, row_maps) = match doc.4.get(index) {
        Some(BlockMap::Table(m)) => (m.head.as_slice(), m.rows.as_slice()),
        _ => (&[][..], &[][..]),
    };
    let pre_block = meta.get(index).map(Rc::as_ref);
    Some(Rows { t, pre_block, pre: pre_block.and_then(memo::PreBlock::table), head_maps, row_maps })
}

impl Markdown {
    /// Resolve the top-level block at `block_index` (zero-based) for row-at-a-time
    /// rendering. Returns `None` for a non-table block or an out-of-range index.
    /// Uses the same source, dialect, transforms and link handlers as [`Self::render`].
    /// Supply [`MarkdownStyle::text_width`] with [`Self::scroll_wide`] to wrap
    /// prose before scrolling long words.
    pub fn table_plan(self, block_index: usize, style: &MarkdownStyle) -> Option<TablePlan> {
        let src = self.src.as_str();
        let (doc, meta, _, _, keys) = self.prepare_document(src, false);
        let data = rows(&doc, &meta, block_index)?;
        let key = if keys.is_empty() {
            format!("b{block_index}")
        } else {
            rendered_keys(doc.0.len(), &keys).swap_remove(block_index)
        };
        let r = self.renderer(src, style, doc.1.clone(), doc.2.clone());
        let geom = r.table_geometry(data, true);
        // As in render/blocks/stack.rs, a neutral block inherits the last
        // strong block, then the tentative direction or the document root.
        let direction = geom
            .dir
            .or_else(|| meta[..block_index].iter().rev().find_map(|block| block.dir))
            .or(self.tentative)
            .or_else(|| meta.iter().find_map(|block| block.dir));
        // Flex tables use the same cheap estimate across all unmounted rows
        // at the known width. The mounted cells still use the original flex rules.
        let estimate = style.text_width.filter(|_| !self.scroll_wide).map(|width| {
            auto_layout(
                &geom.cols.natural,
                &geom.cols.min,
                (width - 2.0 * geom.inset).max(0.0),
                style.table_full_width,
                style.table_shrink,
            )
            .into_boxed_slice()
        });
        Some(TablePlan(Rc::new(Plan {
            estimate,
            direction,
            cfg: self,
            style: style.clone(),
            doc,
            meta,
            index: block_index,
            key: key.into(),
            geom,
        })))
    }
}

impl Plan {
    fn rows(&self) -> Rows<'_> {
        rows(&self.doc, &self.meta, self.index).expect("immutable table block")
    }

    fn renderer(&self) -> Renderer<'_> {
        let r = self.cfg.renderer(self.cfg.src.as_str(), &self.style, self.doc.1.clone(), self.doc.2.clone());
        r.current_top_block.set(self.index);
        r.current_block_key.replace(self.key.clone());
        r
    }
}

impl TablePlan {
    /// Number of rows after the header.
    pub fn body_row_count(&self) -> usize {
        self.0.rows().t.rows.len()
    }

    /// Stable key for a virtual row, **including** the header at index zero.
    pub fn row_key(&self, index: usize) -> String {
        if index == 0 { format!("{}/th", self.0.key) } else { format!("{}/r{}", self.0.key, index - 1) }
    }

    /// Column widths including cell padding. For flex tables these are the
    /// natural widths before the parent distributes its available space.
    pub fn column_widths(&self) -> &[f32] {
        let g = &self.0.geom;
        g.widths().unwrap_or(&g.cols.natural)
    }

    /// Width of all columns and both frame edges, including horizontal overflow.
    pub fn content_width(&self) -> f32 {
        self.column_widths().iter().sum::<f32>() + 2.0 * self.0.geom.inset
    }

    /// Original Markdown for a document-level copy handler.
    pub fn source(&self) -> &str {
        let p = &self.0;
        let src = p.cfg.src.as_str();
        let starts = &p.doc.3;
        let start = starts[p.index];
        let end = starts.get(p.index + 1).copied().unwrap_or(src.len());
        if starts.len() == 1 { src } else { src[start..end].trim_end() }
    }

    /// Header and top frame, also closing the frame for an empty body.
    pub fn render_header(&self) -> El {
        self.piece(None)
    }

    /// Body row at zero-based `row_idx`, including its rule and, for the
    /// last row, the bottom edge. Panics for `row_idx >= body_row_count()`.
    #[track_caller]
    pub fn render_body_row(&self, row_idx: usize) -> El {
        assert!(row_idx < self.body_row_count());
        self.piece(Some(row_idx))
    }

    fn piece(&self, index: Option<usize>) -> El {
        let p = &self.0;
        let r = p.renderer();
        let g = &p.geom;
        let data = p.rows();
        let top = index.is_none();
        let ordinal = index.map_or(0, |i| i + 1);
        let last = ordinal == data.t.rows.len();
        let corners = |radius| {
            let t = if top { radius } else { 0.0 };
            let b = if last { radius } else { 0.0 };
            [t, t, b, b]
        };
        let mut frame = col().key(self.row_key(ordinal)).w_full().px(g.inset);
        if top {
            frame = frame.pt(g.inset);
        }
        if last {
            frame = frame.pb(g.inset);
        }
        if let Some(fill) = g.fill {
            frame = frame.fill(fill);
        }
        if let Some(ring) = g.ring {
            let radii = corners(6.0);
            frame = frame.corners(radii);
            if p.style.table_frame.is_some() {
                // Extend the inset shadow beyond each open end. The piece's
                // clip cuts those two edges away, leaving no horizontal seam.
                let edge = |closed| Some(if closed { 0.0 } else { -2.0 });
                let outline = el()
                    .pin(Some(0.0), edge(top), Some(0.0), edge(last))
                    .corners(radii)
                    .box_shadow(frame_ring(ring))
                    .a11y_hidden();
                frame = frame.clip_corners(radii).child(outline);
            } else {
                let [t, _, b, _] = corners(0.5);
                frame = frame.border_sides([t, 0.5, b, 0.5], ring);
                if !p.cfg.scroll_wide {
                    frame = frame.clip_corners(radii);
                }
            }
        } else if !p.cfg.scroll_wide {
            frame = frame.clip_soft(0.0);
        }
        let row = match index {
            None => data.head(&r, g).row_index(1),
            Some(i) => {
                let row = data.body(&r, g, i).row_index(ordinal + 1);
                if let Some(card) = &p.style.table_body {
                    let top = if i == 0 { card.radius } else { 0.0 };
                    let bottom = if last { card.radius } else { 0.0 };
                    let radii = [top, top, bottom, bottom];
                    let body = col().key("tb").w_full().corners(radii).fill(card.fill);
                    if !card.shadows.is_empty() {
                        // Extend the shadow past open ends and clip it at the
                        // row seams so adjacent rows never cast onto each other.
                        let reach = card
                            .shadows
                            .iter()
                            .map(|s| s.blur * 2.0 + s.spread.abs() + s.y.abs())
                            .fold(0.0f32, f32::max);
                        let shadow = el()
                            .pin(
                                Some(0.0),
                                Some(if i == 0 { 0.0 } else { -reach }),
                                Some(0.0),
                                Some(if last { 0.0 } else { -reach }),
                            )
                            .corners(radii)
                            .a11y_hidden();
                        let shadow = card.shadows.iter().fold(shadow, |e, sh| e.box_shadow(*sh));
                        col().w_full().clip_y().child(shadow).child(body.clip_corners(radii).child(row))
                    } else {
                        body.clip_corners(radii).child(row)
                    }
                } else {
                    frame = frame.child(r.table_rule(Some(i), false));
                    row
                }
            }
        };
        frame = frame.child(row);
        if last && g.ring.is_none() && p.style.table_body.is_none() {
            frame = frame.child(r.table_rule(None, top));
        }
        if p.cfg.scroll_wide {
            frame = frame.w(self.content_width());
        } else if !p.style.table_full_width {
            frame = frame.max_w(self.content_width());
        } else if let Some(pw) = p.style.prose_width.filter(|_| g.center) {
            frame = frame.max_w(pw.max(self.content_width()));
        }
        if g.center {
            frame = frame.self_center();
        }
        let frame = bidi::directed(frame, p.direction);
        table_root_motion(frame, r.has_streaming_motion())
    }

    /// Group a table-only stack for selection and copy. The nearest scroll
    /// ancestor must remain the document viewport so it can window the rows.
    /// For wide content use [`El::scroll_xy`] on that viewport.
    pub fn wrap_rows(&self, stack: El) -> El {
        let p = &self.0;
        let g = &p.geom;
        let width = self.content_width();
        let mut root = col()
            .role("table")
            .row_count(self.body_row_count() + 1)
            .column_count(self.column_widths().len())
            .key(&p.key)
            .selection_group(p.cfg.selectable)
            .w_full();
        if p.cfg.scroll_wide {
            root = root.w(width);
        } else if !p.style.table_full_width {
            root = root.max_w(width);
        }
        if g.center {
            root = root.self_center();
        }
        root = root.child(stack.w_full());
        if p.cfg.selectable && p.cfg.copy_source {
            let plan = self.clone();
            root = root.selection_copy(move |sel| plan.covers_table(sel).then(|| plan.source().to_owned()));
        }
        bidi::directed(root, p.direction)
    }

    /// Virtual copy collection omits unselected and empty cells. Match the
    /// complete sequence of nonempty cells, including both endpoints, rather
    /// than treating every whole-cell selection as a whole table.
    fn covers_table(&self, selection: &rune::TextSelection) -> bool {
        if selection.truncated() {
            return false;
        }
        let table = self.0.rows().t;
        let columns = self.column_widths().len();
        let mut actual = selection.texts().iter().filter(|t| !t.is_empty()).peekable();
        if actual.peek().is_none() {
            return false;
        }
        for (ordinal, cells) in std::iter::once(&table.head).chain(&table.rows).enumerate() {
            for (column, cell) in cells.iter().take(columns).enumerate() {
                if cell.text.is_empty() {
                    continue;
                }
                let Some(text) = actual.next() else { return false };
                // Row and cell keys belong to the shared row builder. Ignore
                // the host's stack path, virtual key and optional card wrappers.
                let mut path = text.path().rsplit('/');
                let (Some(_), Some(cell_key), Some(row_key)) = (path.next(), path.next(), path.next()) else {
                    return false;
                };
                let matches_row = if ordinal == 0 {
                    row_key == "th"
                } else {
                    row_key.strip_prefix('r').and_then(|i| i.parse::<usize>().ok()) == Some(ordinal - 1)
                };
                if !text.is_whole()
                    || !matches_row
                    || cell_key.strip_prefix('c').and_then(|i| i.parse::<usize>().ok()) != Some(column)
                {
                    return false;
                }
            }
        }
        actual.next().is_none()
    }

    /// Estimated outer height in points at the given viewport width. Does no
    /// shaping and builds no elements. Actual mounted heights supersede it.
    /// Returns zero for an out-of-range body row.
    pub fn estimate_row_height(&self, row_idx: usize, width: f32) -> f32 {
        let p = &self.0;
        let rows = p.rows().t;
        let Some(cells) = rows.rows.get(row_idx) else { return 0.0 };
        let s = &p.style;
        let g = &p.geom;
        let font = s.table_font.unwrap_or(s.body);
        let [x, y] = s.table_pad;
        let available = (pts(width) - 2.0 * g.inset).max(0.0);
        let solved;
        let widths = if s.text_width == Some(width) {
            p.estimate.as_deref().unwrap_or_else(|| self.column_widths())
        } else if p.cfg.scroll_wide && s.text_width.is_none() {
            self.column_widths()
        } else {
            let floor = if p.cfg.scroll_wide { &g.cols.fit } else { &g.cols.min };
            solved = auto_layout(&g.cols.natural, floor, available, s.table_full_width, s.table_shrink);
            &solved
        };
        let mut lines = 1.0f32;
        for (j, (cell, &w)) in cells.iter().zip(widths).enumerate() {
            let pad = if j == 0 && s.table_flush_left { x } else { 2.0 * x };
            let inner = (w - pad).max(1.0);
            // Estimate advances only where the column actually shrank. Respect
            // explicit breaks even in an otherwise single-line column.
            let count = cell
                .text
                .split('\n')
                .map(|line| {
                    if w >= g.cols.natural[j]
                        || (!p.cfg.wrap_anywhere && line.is_ascii() && !line.contains(char::is_whitespace))
                    {
                        return 1.0;
                    }
                    (line.chars().count() as f32 * font.size * 0.52 / inner).ceil().max(1.0)
                })
                .sum::<f32>();
            lines = lines.max(count);
        }
        let last = row_idx + 1 == rows.rows.len();
        let rule = if s.table_body.is_none() {
            0.5
        } else if last {
            0.0
        } else {
            1.0
        };
        let bottom = if last && s.table_body.is_none() && g.ring.is_none() {
            0.5
        } else if last {
            g.inset
        } else {
            0.0
        };
        lines * font.line_px() + 2.0 * y + rule + bottom
    }
}
