//! Virtualized streaming ANSI log view ([`LogView`]) backed by [`El::virtual_rows`].

use std::hash::Hash;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{El, GrowthSpec, ScrollSpec, StateRef, TextHighlight, col, memo, row};

use super::view::{AnsiViewOpts, impl_ansi_view_builders};
use super::{AnsiLine, AnsiLog};
use crate::syntax::hash_of;
use crate::{Kit, ScrollBar};

type LogGetter<S> = Rc<dyn Fn(&S) -> &AnsiLog>;
type LineHighlightsFn<S> = Rc<dyn Fn(&S, usize) -> Vec<TextHighlight>>;
type AtBottomFn<S> = Rc<dyn Fn(&mut S, bool)>;

/// Formats a monotonic log row key (`"l-{seq}"`) into a 22-byte stack buffer (`"l-"` plus up to
/// 20 decimal digits of `u64::MAX`, zero heap allocation) and returns the formatted suffix.
#[inline]
pub(super) fn format_row_key_stack(mut seq: u64, buf: &mut [u8; 22]) -> &str {
    let mut start = buf.len();
    loop {
        start -= 1;
        buf[start] = b'0' + (seq % 10) as u8;
        seq /= 10;
        if seq == 0 {
            break;
        }
    }
    start -= 2;
    buf[start] = b'l';
    buf[start + 1] = b'-';
    std::str::from_utf8(&buf[start..]).expect("ascii row key")
}

fn next_stream_id() -> u64 {
    static NEXT_STREAM_ID: AtomicU64 = AtomicU64::new(1);
    loop {
        let id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// Unique identity for one [`AnsiLog`] instance and clear epoch.
///
/// Intentionally non-`Copy` so `Clone` (and default `clone_from`) always mints a fresh ID and
/// diverging clones never share [`LogView`] virtual-row state or [`rune::memo`] entries.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) struct StreamId(u64);

impl StreamId {
    #[inline]
    pub(super) const fn get(&self) -> u64 {
        self.0
    }
}

impl Default for StreamId {
    #[inline]
    fn default() -> Self {
        Self(next_stream_id())
    }
}

impl Clone for StreamId {
    #[inline]
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Virtualized, selectable streaming ANSI log view backed by [`El::virtual_rows`].
///
/// Only rows in the visible viewport plus overscan are built and resolved, and each row is cached
/// via [`rune::memo`] keyed by its monotonic [`AnsiLine::seq`] and [`AnsiLine::revision`]. Pure
/// line appends ride Rune's `O(new_rows)` [`El::virtual_rows_append_only`] fast path while
/// ring-buffer evictions and [`AnsiLog::clear`] bump [`AnsiLog::structure_version`] for clean
/// rekeying without stale rows.
///
/// Multi-line selection across rows is enabled via [`El::selection_group`]; copying yields clean
/// decoded plain text without ANSI escape codes or line numbers.
///
/// ```
/// # use rune::{Cx, El};
/// # use rune_kit_core::{AnsiLog, Kit, LogView};
/// struct App { log: AnsiLog }
/// fn view(s: &App, _: &mut Cx<App>) -> El {
///     let k = Kit::neutral(true);
///     LogView::new(|s: &App| &s.log)
///         .stick_bottom(true)
///         .line_numbers(true)
///         .height(300.0)
///         .build(s, &k)
/// }
/// ```
pub struct LogView<S> {
    get: LogGetter<S>,
    opts: AnsiViewOpts,
    active_match_at: Option<(usize, usize)>,
    line_highlights: Option<LineHighlightsFn<S>>,
    highlights_version: Option<u64>,
    on_at_bottom: Option<AtBottomFn<S>>,
}

impl<S: 'static> LogView<S> {
    /// Creates a virtualized ANSI log view reading `&AnsiLog` from application state `S`.
    pub fn new(get: impl Fn(&S) -> &AnsiLog + 'static) -> Self {
        Self {
            get: Rc::new(get),
            opts: AnsiViewOpts::default(),
            active_match_at: None,
            line_highlights: None,
            highlights_version: None,
            on_at_bottom: None,
        }
    }

    impl_ansi_view_builders!();

    /// Caps resolved style and decoration entries (`spans + strikes + overlines +
    /// double_underlines`) emitted **per mounted row** (virtualized rows build on demand in
    /// arbitrary scroll order), preserving 100% of decoded plain text on each row once its budget
    /// is exhausted (`None` = unlimited).
    pub fn span_budget(mut self, budget: usize) -> Self {
        self.opts.span_budget = Some(budget);
        self
    }

    /// Marks the active search match at `(retained_line_index, match_byte_start)` (matching
    /// [`AnsiMatch`](super::AnsiMatch)).
    pub fn active_match_at(mut self, target: Option<(usize, usize)>) -> Self {
        self.active_match_at = target;
        self
    }

    /// Supplies custom paint-only [`TextHighlight`]s for retained line index `i` (called only for
    /// mounted rows). Pair with [`Self::highlights_version`] to retain per-row [`rune::memo`] caching.
    pub fn line_highlights(mut self, f: impl Fn(&S, usize) -> Vec<TextHighlight> + 'static) -> Self {
        self.line_highlights = Some(Rc::new(f));
        self
    }

    /// Cache-busting version hash for [`Self::line_highlights`]; change whenever highlights change.
    pub fn highlights_version(mut self, version: impl Hash) -> Self {
        self.highlights_version = Some(hash_of(version));
        self
    }

    /// Notifies `f(state, at_bottom)` when the viewport enters or leaves the bottom edge.
    pub fn on_at_bottom(mut self, f: impl Fn(&mut S, bool) + 'static) -> Self {
        self.on_at_bottom = Some(Rc::new(f));
        self
    }

    /// Builds the virtualized log view [`El`] reading metadata from `s` and tokens from `k`.
    pub fn build(mut self, s: &S, k: &Kit) -> El {
        let log = (self.get)(s);
        let count = log.line_count();
        let stream_id = log.stream_id();
        let structure_version = log.structure_version();
        let evicted = log.evicted_lines();
        let r = self.opts.resolve(log, k);
        let look = Rc::new(self.opts.into_row_look(k, &r, self.active_match_at));

        let key_get = self.get.clone();
        let text_get = self.opts.selectable.then(|| self.get.clone());
        let row_get = self.get;
        let line_hl = self.line_highlights;
        let hl_ver = self.highlights_version;
        let row_look = look.clone();

        let mut list = col()
            .key("rows")
            .w_full()
            .py(self.opts.pad_y)
            .selection_group(self.opts.selectable)
            .growth(GrowthSpec::default())
            .virtual_rows_erased_key_with(
                count,
                r.line_px,
                move |st: StateRef<'_>, i, emit| {
                    let seq = st.cast::<S>().and_then(|s| key_get(s).line(i)).map_or(i as u64, AnsiLine::seq);
                    let mut key_buf = [0u8; 22];
                    emit(format_row_key_stack(seq, &mut key_buf));
                },
                move |st: StateRef<'_>, i| {
                    let Some(st) = st.cast::<S>() else {
                        return row().w_full().min_h(row_look.line_px);
                    };
                    let log = row_get(st);
                    let Some(line) = log.line(i) else {
                        return row().w_full().min_h(row_look.line_px);
                    };
                    let stream_id = log.stream_id();
                    let active_col =
                        row_look.active_match_at.and_then(|(row_idx, col_byte)| (row_idx == i).then_some(col_byte));
                    let display_idx = row_look.first_line.map(|_| i);
                    if let Some(hl_fn) = &line_hl {
                        if let Some(ver) = hl_ver {
                            let mut key_buf = [0u8; 22];
                            let row_key = format_row_key_stack(line.seq(), &mut key_buf);
                            let memo_ver = (stream_id, line.revision(), row_look.hash, active_col, display_idx, i, ver);
                            memo(row_key, memo_ver, || row_look.build_row(line, i, hl_fn(st, i)))
                        } else {
                            row_look.build_row(line, i, hl_fn(st, i))
                        }
                    } else {
                        let mut key_buf = [0u8; 22];
                        let row_key = format_row_key_stack(line.seq(), &mut key_buf);
                        let memo_ver = (stream_id, line.revision(), row_look.hash, active_col, display_idx);
                        memo(row_key, memo_ver, || row_look.build_row(line, i, Vec::new()))
                    }
                },
            )
            .virtual_rows_version((stream_id, structure_version))
            .virtual_rows_append_only()
            .virtual_rows_evicted(stream_id, evicted);
        if let Some(text_get) = text_get {
            list = list.virtual_rows_plain_text_erased("cell/text", Some("text"), move |st, i| {
                st.cast::<S>().and_then(|s| text_get(s).line(i)).map(AnsiLine::text)
            });
        }

        let mut vp = col().key("scroll").w_full();
        let flex_root_grow = match (self.opts.height, self.opts.max_height, self.opts.rows) {
            (Some(h), _, _) => {
                vp = vp.h(h.max(r.line_px + 2.0 * self.opts.pad_y));
                false
            }
            (None, Some(max_h), rows) => {
                let max_h = max_h.max(r.line_px + 2.0 * self.opts.pad_y);
                let min_h = rows.map_or(r.line_px + 2.0 * self.opts.pad_y, |rows| {
                    (rows as f32 * r.line_px + 2.0 * self.opts.pad_y).min(max_h)
                });
                vp = vp.shrink().min_h(min_h).max_h(max_h);
                false
            }
            (None, None, Some(rows)) => {
                vp = vp.h(rows as f32 * r.line_px + 2.0 * self.opts.pad_y);
                false
            }
            (None, None, None) => {
                vp = vp.grow(1.0).shrink().min_h(0.0);
                true
            }
        };

        vp = vp.scroll(ScrollSpec { stick_bottom: self.opts.stick_bottom });
        if !self.opts.wrap {
            vp = vp.scroll_xy();
        }
        if let Some(cb) = self.on_at_bottom {
            vp = vp.on_at_bottom(move |st: &mut S, at| cb(st, at));
        }
        vp = vp.child(list);

        let wrapped = match (r.bar_style, self.opts.wrap) {
            (Some(s), true) => ScrollBar::scroll_bar_styled(vp, s),
            (Some(s), false) => ScrollBar::scroll_bars_xy_styled(vp, s, s.horizontal()),
            (None, _) => vp,
        };

        self.opts.finish_root(wrapped, k, flex_root_grow)
    }
}
