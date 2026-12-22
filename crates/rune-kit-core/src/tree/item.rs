use std::cell::{Cell, RefCell};
use std::f32::consts::FRAC_PI_2;
use std::fmt::Write as _;

use rune::{Color, El, Icon, Span, TextStyle, TxHandler, el, icon, rich, row, text};
use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use crate::Kit;
use crate::overlays::combobox::builder_setters;
use crate::search::{Fold, FoldScratch, FoldSearcher, eq_byte, read_u64_le};

use super::{FileNode, TreeRow};

/// What a standard tree row shows after its indent and chevron: an optional leading element
/// (such as a checkbox), an icon, a label and trailing content (change counts, a status dot, a
/// badge, or any element).
pub struct TreeItem {
    label: String,
    leading: Option<El>,
    icon: Option<&'static Icon>,
    icon_color: Option<Color>,
    label_color: Option<Color>,
    highlight: Option<String>,
    changes: Option<(u32, u32)>,
    dot: Option<Color>,
    badge: Option<String>,
    trailing: Vec<El>,
}

impl TreeItem {
    pub fn new(label: impl Into<String>) -> TreeItem {
        TreeItem {
            label: label.into(), leading: None, icon: None, icon_color: None, label_color: None,
            highlight: None, changes: None, dot: None, badge: None, trailing: Vec::new(),
        }
    }
    /// A file tree's row: the node's name and its folder or file icon ([`super::file_icon`]). A
    /// tree styled [`TreeStyle::chevron_only_folders`] leaves the folder icon out.
    pub fn file<D>(node: &FileNode<D>, row: &TreeRow) -> TreeItem {
        TreeItem::new(node.name.clone()).icon(node.icon(row.expanded == Some(true)))
    }
    pub(super) fn label_str(&self) -> &str {
        &self.label
    }
    pub(super) fn prepend_leading(mut self, e: El, gap: f32) -> Self {
        self.leading = Some(match self.leading.take() {
            Some(rest) => row().role("none").gap(gap).center_y().child(e).child(rest),
            None => e,
        });
        self
    }
    /// Lines added and removed, as `+12 −3` (a zero side is left out; both zero shows nothing).
    pub fn changes(mut self, added: u32, removed: u32) -> Self {
        self.changes = (added > 0 || removed > 0).then_some((added, removed));
        self
    }
    builder_setters! {
        /// An element placed between the disclosure chevron and the icon (or label when there is no
        /// icon), vertically centred and indented with the row. Presses on it go to the leading
        /// element only and never select, open or toggle the row.
        ///
        /// ```
        /// # use rune_kit_core::{Checkbox, Kit, TreeItem};
        /// # let kit = Kit::neutral(true);
        /// # let _ =
        /// TreeItem::new("src")
        ///     .leading(Checkbox::new(true).build(&kit))
        /// # ;
        /// ```
        [some] leading(e: El) => leading;
        [some] icon(i: &'static Icon) => icon;
        [some] icon_color(c: Color) => icon_color;
        /// The label's colour (the theme's text colour by default): dimmed for an ignored file, say.
        [some] label_color(c: Color) => label_color;
        /// Marks the first case-insensitive occurrence of `query` in the label, as a search does.
        [non_empty] highlight(query: impl Into<String>) => highlight;
        /// A small status dot at the end of the row.
        [some] dot(c: Color) => dot;
        /// A short status letter or count at the end of the row (`M`, `3`).
        [some_into] badge(b: impl Into<String>) => badge;
        /// Any element at the end of the row.
        [push] trailing(e: El) => trailing;
    }

    /// The row as [`super::Tree`] draws it, without handlers: indent guides, chevron, icon, label
    /// and trailing content, `style.row_height` tall. A sidebar can draw its rows with this.
    pub fn build(self, k: &Kit, r: &TreeRow, style: &TreeStyle) -> El {
        self.build_inner(TreeRowTokens::from_kit(k), r, style, None)
    }

    /// Like [`Self::build`], reading pre-extracted `Copy` tokens so virtual row builders never
    /// clone [`Kit`].
    pub(super) fn build_with_tokens(self, t: TreeRowTokens, r: &TreeRow, style: &TreeStyle) -> El {
        self.build_inner(t, r, style, None)
    }

    /// Builds the row with `editor` in the label lane while keeping indent guides, chevron,
    /// leading, and icon lanes identical to [`Self::build`].
    pub(super) fn build_editing_with_tokens(self, t: TreeRowTokens, r: &TreeRow, style: &TreeStyle, editor: El) -> El {
        self.build_inner(t, r, style, Some(editor))
    }

    fn build_inner(self, t: TreeRowTokens, r: &TreeRow, style: &TreeStyle, editor: Option<El>) -> El {
        let pad = style.padding;
        let chevron_w = t.icon_size;
        let mut e = rune_headless::tree::TreeItemAria::from_row(r)
            .label(&self.label)
            .apply(row())
            .w_full()
            .h(style.row_height)
            .pl(pad + r.depth as f32 * style.indent)
            .pr(pad)
            .gap(style.gap)
            .center_y()
            .radius(style.radius)
            .motion(t.motion_control);
        if editor.is_none() {
            // What the trailing counts and badge show, said in words; the glyphs and dot stay out.
            let mut said = String::new();
            if let Some((add, del)) = self.changes {
                if add > 0 {
                    write!(said, "{add} added").ok();
                }
                if del > 0 {
                    if !said.is_empty() {
                        said.push_str(", ");
                    }
                    write!(said, "{del} removed").ok();
                }
            }
            if let Some(badge) = self.badge.as_deref() {
                if !said.is_empty() {
                    said.push_str(", ");
                }
                said.push_str(badge);
            }
            e = e.description(said);
        }
        e = if r.selected {
            e.fill(style.selected)
        } else if editor.is_some() || r.is_disabled() {
            e.disabled(r.is_disabled())
        } else {
            let h = e.hover(style.hover);
            match t.hover_motion {
                Some((enter, exit)) => h.token_hover_motion(enter, exit),
                None => h,
            }
        };
        if r.cursor && r.is_multi() && editor.is_none() {
            e = e.outline(1.0, -1.0, t.border_focus);
        }
        if style.guides {
            let mut key_buf = [0u8; 32];
            for level in 0..r.depth {
                let x = pad + level as f32 * style.indent + chevron_w * 0.5 - 0.5;
                let key = fmt_guide_key(&mut key_buf, level);
                let mut guide = el().key(key).pin(Some(x), Some(0.0), None, Some(0.0)).w(1.0).fill(style.guide).a11y_hidden();
                if let Some(o) = style.guides_hover {
                    guide = guide.group_opacity(0.0, o);
                }
                e = e.child(guide);
            }
        }
        let folder = r.expanded.is_some();
        // A file's icon takes the chevron's lane in a chevron-only tree, unless a leading
        // element sits after the chevron and needs every sibling at the same depth to line up.
        let icon_in_lane = style.chevron_only && !folder && self.icon.is_some() && self.leading.is_none();
        let chevron = el().key("chevron").size(chevron_w, chevron_w).center().a11y_hidden();
        if let Some(open) = r.expanded {
            e = e.child(
                chevron.child(
                    icon(style.chevron.unwrap_or(t.chevron_down), chevron_w)
                        .key("glyph")
                        .color(if r.selected { style.chevron_selected } else { style.chevron_rest })
                        .icon_rotation(if open { 0.0 } else { -FRAC_PI_2 })
                        // A closed folder's chevron points along the line: left, right to left.
                        .mirror_in_rtl()
                        .motion(t.motion_control)
                        .offset(0.0, style.chevron_nudge),
                ),
            );
        } else if !icon_in_lane {
            e = e.child(chevron);
        }
        if let Some(leading) = self.leading {
            e = e.child(leading_slot(leading));
        }
        if let Some(i) = self.icon.filter(|_| !(style.chevron_only && folder)) {
            e = e.child(icon(i, t.icon_size).key("icon").color(self.icon_color.unwrap_or(t.icon_muted)).a11y_hidden());
        }
        if let Some(editor_el) = editor {
            return e.child(editor_el);
        }
        let color = self.label_color.unwrap_or(if r.selected { style.label_selected } else { style.label_rest });
        let font = style.label;
        let spans = self
            .highlight
            .as_deref()
            .and_then(|q| find_ci(&self.label, q))
            .map(|(a, b)| vec![Span { color: Some(t.text_base), weight: Some(650.0), bg: Some(t.highlight_bg), bg_pad: 1.0, ..Span::new(a, b) }])
            .unwrap_or_default();
        let label = if spans.is_empty() { text(self.label.as_str()) } else { rich(self.label.as_str(), spans) };
        let label = label.key("label").font(font).color(color).grow(1.0).shrink().min_w(0.0);
        let font_px = if font.size.is_finite() && font.size >= 1.0 { font.size } else { 1.0 };
        let label = match style.label_fade {
            Some(w) => label.truncate_fade_width(w / font_px),
            None => label.truncate(),
        };
        e = e.child(label.help_when_truncated(self.label).a11y_hidden());
        if let Some((add, del)) = self.changes {
            let mut counts = row().key("changes").gap(4.0).center_y().a11y_hidden();
            if add > 0 {
                counts = counts.child(text(format_args!("+{add}")).key("added").font(t.changes_font).color(t.success_icon));
            }
            if del > 0 {
                counts = counts.child(text(format_args!("\u{2212}{del}")).key("removed").font(t.changes_font).color(t.danger_icon));
            }
            e = e.child(counts);
        }
        if let Some(b) = self.badge {
            e = e.child(text(b).key("badge").font(t.badge_font).color(t.text_muted).a11y_hidden());
        }
        if let Some(d) = self.dot {
            e = e.child(el().key("dot").size(6.0, 6.0).radius(3.0).fill(d).ml(5.0).mr(5.0).a11y_hidden());
        }
        e.children(self.trailing)
    }
}

#[derive(Clone, Copy)]
pub(super) struct TreeRowTokens {
    border_focus: Color,
    icon_muted: Color,
    text_base: Color,
    text_muted: Color,
    highlight_bg: Color,
    success_icon: Color,
    danger_icon: Color,
    chevron_down: &'static Icon,
    icon_size: f32,
    motion_control: rune::Spring,
    hover_motion: Option<(rune::Anim, rune::Anim)>,
    changes_font: TextStyle,
    badge_font: TextStyle,
}

impl TreeRowTokens {
    pub(super) fn from_kit(k: &Kit) -> Self {
        let c = &k.c;
        Self {
            border_focus: c.border_focus,
            icon_muted: c.icon_muted,
            text_base: c.text_base,
            text_muted: c.text_muted,
            highlight_bg: k.alpha(c.text_accent, 0.22),
            success_icon: c.success.icon,
            danger_icon: c.danger.icon,
            chevron_down: k.glyph.chevron_down,
            icon_size: k.text_size(16.0),
            motion_control: k.motion.control,
            hover_motion: k.motion.hover,
            changes_font: k.ty.text_xsmall.features("'tnum' 1"),
            badge_font: k.ty.text_xsmall_medium,
        }
    }
}

fn fmt_guide_key(buf: &mut [u8; 32], mut level: u32) -> &str {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (level % 10) as u8;
        level /= 10;
        if level == 0 {
            break;
        }
    }
    const PREFIX: &[u8] = b"guide";
    i -= PREFIX.len();
    buf[i..i + PREFIX.len()].copy_from_slice(PREFIX);
    std::str::from_utf8(&buf[i..]).expect("ASCII guide key")
}

/// Wraps a row's leading element so presses anywhere inside it go to that element only (never
/// falling through to the row's selection, open or toggle handlers), while keeping the wrapper
/// transparent in the accessibility tree so the leading element keeps its own role and label.
fn leading_slot(leading: El) -> El {
    row()
        .key("leading")
        .role("none")
        .center_y()
        .on_press(TxHandler::any(|tx| tx.live_only()))
        .focusable(false)
        .preserve_focus_on_press(true)
        .child(leading)
}

/// ASCII case bit (`0x20`) replicated across every byte lane.
const SWAR_CASE: u64 = 0x2020_2020_2020_2020;
/// Maximum retained `query` byte capacity after an active thread trim hook fires.
const ACTIVE_TRIM_QUERY_CAP: usize = 256;
/// Maximum retained `query` byte capacity between calls in steady state.
const MAX_RETAINED_QUERY_CAP: usize = 1024;
/// Maximum folded label length (in UTF-8 bytes) whose `FoldScratch` stays retained after trim.
const ACTIVE_TRIM_SCRATCH_BYTES: usize = 4 * 1024;
/// Maximum folded label length (in UTF-8 bytes) whose `FoldScratch` stays retained in steady state.
const MAX_RETAINED_SCRATCH_BYTES: usize = 64 * 1024;

#[derive(Default)]
struct TreeFindCache {
    query: String,
    searcher: Option<FoldSearcher>,
    scratch: FoldScratch,
    scratch_peak: usize,
}

rune_core::tls::thread_local! {
    static TREE_FIND_CACHE: RefCell<Option<TreeFindCache>> = const { RefCell::new(None) };
    static TREE_FIND_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static TREE_FIND_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn cap_tree_find_cache(cache: &mut TreeFindCache, max_query_cap: usize, max_scratch_bytes: usize) -> bool {
    if cache.query.len() > max_query_cap {
        cache.query = String::new();
        cache.searcher = None;
    } else if cache.query.capacity() > max_query_cap {
        cache.query.shrink_to(max_query_cap);
        if cache.query.capacity() > max_query_cap {
            cache.query = String::new();
            cache.searcher = None;
        }
    }
    if cache.scratch_peak > max_scratch_bytes {
        cache.scratch = FoldScratch::new();
        cache.scratch_peak = 0;
    }
    cache.searcher.is_some() || cache.query.capacity() > 0 || cache.scratch_peak > 0
}

fn park_tree_find_cache(cache: TreeFindCache, expected_epoch: u64) {
    let stale_epoch = expected_epoch.wrapping_add(1);
    let mut incoming = Some(cache);
    TREE_FIND_CACHE
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && TREE_FIND_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

fn trim_tree_find_cache() {
    let epoch = TREE_FIND_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok();
    let taken = TREE_FIND_CACHE
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    let Some(mut cache) = taken else {
        return;
    };
    let Some(epoch) = epoch else {
        drop(cache);
        return;
    };
    if cap_tree_find_cache(&mut cache, ACTIVE_TRIM_QUERY_CAP, ACTIVE_TRIM_SCRATCH_BYTES) {
        park_tree_find_cache(cache, epoch);
    }
}

fn release_tree_find_cache() {
    TREE_FIND_REST_EPOCH
        .try_with(|epoch| epoch.set(epoch.get().wrapping_add(1)))
        .ok();
    let evicted = TREE_FIND_CACHE
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_tree_find_hooks() {
    register_thread_trim_hook(trim_tree_find_cache);
    register_thread_rest_hook(release_tree_find_cache);
}

struct TreeFindCacheGuard {
    cache: Option<TreeFindCache>,
    rest_epoch: u64,
}

impl Drop for TreeFindCacheGuard {
    fn drop(&mut self) {
        let Some(mut cache) = self.cache.take() else {
            return;
        };
        if std::thread::panicking() {
            return;
        }
        let stale_epoch = self.rest_epoch.wrapping_add(1);
        if TREE_FIND_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
            return;
        }
        if cap_tree_find_cache(&mut cache, MAX_RETAINED_QUERY_CAP, MAX_RETAINED_SCRATCH_BYTES) {
            park_tree_find_cache(cache, self.rest_epoch);
        }
    }
}

/// Runs `f` with this thread's cached [`TreeFindCache`], or a fresh fallback when entered
/// re-entrantly, under borrow contention, or during TLS teardown.
fn with_tree_find_cache<R>(f: impl FnOnce(&mut TreeFindCache) -> R) -> R {
    if !TREE_FIND_HOOKS_REGISTERED
        .try_with(|flag| flag.replace(true))
        .unwrap_or(true)
    {
        register_tree_find_hooks();
    }
    let rest_epoch = TREE_FIND_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let cache = TREE_FIND_CACHE
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut guard = TreeFindCacheGuard { cache: Some(cache), rest_epoch };
    let out = f(guard.cache.get_or_insert_default());
    drop(guard);
    out
}

/// Sets bit 7 of each byte lane iff that lane matches `target` under ASCII case folding.
///
/// Only ASCII alphabetic targets apply `SWAR_CASE` (`0x20`), so non-letters such as `[` (`0x5b`)
/// and `{` (`0x7b`) or `@` (`0x40`) and `` ` `` (`0x60`) never collide.
#[inline]
const fn match_lane(w: u64, target: u8) -> u64 {
    if target.is_ascii_alphabetic() { eq_byte(w | SWAR_CASE, target | 0x20) } else { eq_byte(w, target) }
}

/// Returns the byte range of the first ASCII case-insensitive match of `needle` in `hay`.
fn find_first_ascii_ci(hay: &[u8], needle: &[u8]) -> Option<(usize, usize)> {
    let m = needle.len();
    if m == 0 {
        return Some((0, 0));
    }
    let end = hay.len().checked_sub(m)?;
    let n_first = needle[0];
    if m == 1 {
        let (chunks, tail) = hay.as_chunks::<8>();
        for (chunk_idx, chunk) in chunks.iter().enumerate() {
            let mask = match_lane(u64::from_le_bytes(*chunk), n_first);
            if mask != 0 {
                let pos = chunk_idx * 8 + (mask.trailing_zeros() >> 3) as usize;
                return Some((pos, pos + 1));
            }
        }
        let base = chunks.len() * 8;
        for (offset, &b) in tail.iter().enumerate() {
            if b.eq_ignore_ascii_case(&n_first) {
                let pos = base + offset;
                return Some((pos, pos + 1));
            }
        }
        return None;
    }
    let n_last = needle[m - 1];
    let n_mid = &needle[1..m - 1];
    let mut i = 0;
    if let Some(swar_end) = end.checked_sub(7) {
        while i <= swar_end {
            let w_first = read_u64_le(&hay[i..i + 8]);
            let w_last = read_u64_le(&hay[i + m - 1..i + m + 7]);
            let mut mask = match_lane(w_first, n_first) & match_lane(w_last, n_last);
            while mask != 0 {
                let pos = i + (mask.trailing_zeros() >> 3) as usize;
                if hay[pos + 1..pos + m - 1].eq_ignore_ascii_case(n_mid) {
                    return Some((pos, pos + m));
                }
                mask &= mask - 1;
            }
            i += 8;
        }
    }
    while i <= end {
        if hay[i..i + m].eq_ignore_ascii_case(needle) {
            return Some((i, i + m));
        }
        i += 1;
    }
    None
}

fn first_fold_match(searcher: &FoldSearcher, s: &str, scratch: &mut FoldScratch) -> Option<(usize, usize)> {
    let mut first = None;
    searcher.for_each_match(s, scratch, |r| {
        if first.is_none() {
            first = Some((r.start, r.end));
        }
    });
    first
}

/// The byte range of the first case-insensitive match of `q` in `s`, on valid UTF-8 boundaries.
fn find_ci(s: &str, q: &str) -> Option<(usize, usize)> {
    if q.is_empty() {
        return Some((0, 0));
    }
    if s.is_empty() {
        return None;
    }
    // ASCII folds byte for byte, so a search never has to fold a whole row: every mounted row
    // runs this on every build.
    if s.is_ascii() && q.is_ascii() {
        return find_first_ascii_ci(s.as_bytes(), q.as_bytes());
    }
    let found = with_tree_find_cache(|cache| {
        let matched = if q.len() > MAX_RETAINED_QUERY_CAP {
            let searcher = FoldSearcher::new(Fold::default(), q);
            first_fold_match(&searcher, s, &mut cache.scratch)
        } else {
            if cache.searcher.is_none() || cache.query != q {
                cache.searcher = None;
                cache.query.clear();
                cache.query.push_str(q);
                cache.searcher = Some(FoldSearcher::new(Fold::default(), q));
            }
            let scratch = &mut cache.scratch;
            cache.searcher.as_ref().and_then(|searcher| first_fold_match(searcher, s, scratch))
        };
        cache.scratch_peak = cache.scratch_peak.max(s.len());
        matched
    });
    found
        .or_else(|| s.find(q).map(|a| (a, a + q.len())))
        .filter(|&(a, b)| a <= b && b <= s.len() && s.is_char_boundary(a) && s.is_char_boundary(b))
}

/// A tree's metrics and colours. [`TreeStyle::from_kit`] takes them from the theme; the builder
/// methods set the rest (an editor's file tree, say, with folders that show only a chevron).
#[derive(Clone, Copy, Debug)]
pub struct TreeStyle {
    pub row_height: f32,
    /// Points each level steps in.
    pub indent: f32,
    /// Space at the row's ends.
    pub padding: f32,
    /// Hairlines down each level's indent.
    pub guides: bool,
    pub guide: Color,
    pub selected: Color,
    pub(super) hover: Color,
    pub(super) gap: f32,
    pub(super) radius: f32,
    pub(super) label: TextStyle,
    pub(super) label_rest: Color,
    pub(super) label_selected: Color,
    pub(super) label_fade: Option<f32>,
    pub(super) chevron_only: bool,
    pub(super) chevron: Option<&'static Icon>,
    pub(super) chevron_nudge: f32,
    pub(super) chevron_rest: Color,
    pub(super) chevron_selected: Color,
    pub(super) guides_hover: Option<f32>,
}

impl TreeStyle {
    pub fn from_kit(k: &Kit) -> TreeStyle {
        TreeStyle {
            row_height: k.text_size(24.0),
            indent: k.text_size(14.0),
            padding: 6.0,
            guides: true,
            guide: k.c.border_muted,
            selected: k.alpha(k.c.text_accent, if k.dark { 0.24 } else { 0.2 }),
            hover: k.c.hover,
            gap: 4.0,
            radius: k.radius.sm,
            label: k.ty.ui,
            label_rest: k.c.text_base,
            label_selected: k.c.text_base,
            label_fade: None,
            chevron_only: false,
            chevron: None,
            chevron_nudge: 0.0,
            chevron_rest: k.c.icon_muted,
            chevron_selected: k.c.icon_muted,
            guides_hover: None,
        }
    }
    builder_setters! {
        /// The overlay a row shows under the pointer (the theme's hover colour by default). A
        /// selected row keeps its selected fill instead.
        [set] hover(c: Color) => hover;
        /// Space between the chevron, the icon and the label (4 points by default).
        [set] gap(gap: f32) => gap;
        /// The rows' corner radius (the theme's small radius by default).
        [set] radius(r: f32) => radius;
        /// Folders show only their chevron, and a file's icon takes the chevron's place, as a file
        /// tree whose folders need no glyph of their own does. Off, every row keeps a chevron lane
        /// and folders show their folder icon ([`TreeItem::file`]).
        [set] chevron_only_folders(on: bool) => chevron_only;
        /// The disclosure glyph, drawn as it is on an open folder and turned a quarter
        /// anticlockwise on a closed one (the theme's `chevron_down` by default).
        [some] chevron(glyph: &'static Icon) => chevron;
        /// Moves the chevron down `dy` points, open or closed, to sit on the label's baseline.
        [set] chevron_nudge(dy: f32) => chevron_nudge;
    }
    /// The labels' font, and their colour at rest and on a selected row (the theme's UI font in
    /// its text colour by default). A [`TreeItem::label_color`] still wins.
    pub fn label(mut self, font: TextStyle, rest: Color, selected: Color) -> Self {
        (self.label, self.label_rest, self.label_selected) = (font, rest, selected);
        self
    }
    /// The chevron's colour at rest and on a selected row (the theme's muted icon colour for both
    /// by default).
    pub fn chevron_colors(mut self, rest: Color, selected: Color) -> Self {
        (self.chevron_rest, self.chevron_selected) = (rest, selected);
        self
    }
    /// A label too long for its row fades out over its last `width` points instead of ending in
    /// an ellipsis.
    pub fn fade_long_labels(mut self, width: f32) -> Self {
        if width.is_finite() {
            self.label_fade = Some(width.max(0.0));
        }
        self
    }
    /// The indent guides hide until the pointer is over the tree, then show at `opacity`.
    pub fn guides_on_hover(mut self, opacity: f32) -> Self {
        if opacity.is_finite() {
            self.guides_hover = Some(opacity.clamp(0.0, 1.0));
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use crate::Kit;

    use super::{TreeStyle, find_ci};

    #[test]
    fn a_highlight_finds_ascii_case_insensitively() {
        assert_eq!(find_ci("Hello", "ell"), Some((1, 4)));
        assert_eq!(find_ci("Hello", "ELL"), Some((1, 4)));
        assert_eq!(find_ci("Hello", ""), Some((0, 0)));
        assert_eq!(find_ci("Hello", "zzz"), None);
        assert_eq!(find_ci("Hi", "hello"), None, "a label shorter than the query never matches");
    }

    #[test]
    fn a_highlight_maps_a_non_ascii_match_to_its_source_bytes() {
        assert_eq!(find_ci("Ärger", "ger"), Some((3, 6)));
        assert_eq!(find_ci("Ärger", "ÄR"), Some((0, 3)), "Ä and r are three bytes together");
    }

    #[test]
    fn find_ci_preserves_utf8_boundaries_across_expanding_and_shrinking_unicode() {
        let cases = [
            ("İ_Ω_main.rs", "MAIN", Some((7, 11)), Some("main")),
            ("İ_Ω_main.rs", "ω", Some((3, 6)), Some("Ω")),
            ("İ_Ω_main.rs", "i_ω", Some((0, 6)), Some("İ_Ω")),
            ("İ_Ω_main.rs", "_", Some((2, 3)), Some("_")),
            ("İstanbul.rs", "istanbul", Some((0, 9)), Some("İstanbul")),
            ("İstanbul.rs", "BUL", Some((6, 9)), Some("bul")),
            ("Straße.rs", "ss", Some((4, 6)), Some("ß")),
            ("Straße.rs", "strasse", Some((0, 7)), Some("Straße")),
            ("Straße.rs", "SE", Some((4, 7)), Some("ße")),
            ("Kelvin.rs", "kelvin", Some((0, 8)), Some("Kelvin")),
            ("Kelvin.rs", "ELV", Some((3, 6)), Some("elv")),
        ];
        for (label, query, expected, slice) in cases {
            let got = find_ci(label, query);
            assert_eq!(got, expected, "label={label:?} query={query:?}");
            if let Some((a, b)) = got {
                assert!(label.is_char_boundary(a) && label.is_char_boundary(b));
                assert_eq!(Some(&label[a..b]), slice);
            }
        }
    }

    #[test]
    fn tree_style_ignores_non_finite_hover_opacity_and_fade_width() {
        let kit = Kit::neutral(true);
        let base = TreeStyle::from_kit(&kit);
        assert_eq!(base.guides_hover, None);
        assert_eq!(base.label_fade, None);

        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let s = base.guides_on_hover(bad).fade_long_labels(bad);
            assert_eq!(s.guides_hover, None);
            assert_eq!(s.label_fade, None);
        }

        let valid = base.guides_on_hover(0.6).fade_long_labels(18.0);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let s = valid.guides_on_hover(bad).fade_long_labels(bad);
            assert_eq!(s.guides_hover, Some(0.6));
            assert_eq!(s.label_fade, Some(18.0));
        }

        assert_eq!(base.guides_on_hover(-0.5).guides_hover, Some(0.0));
        assert_eq!(base.guides_on_hover(2.5).guides_hover, Some(1.0));
        assert_eq!(base.fade_long_labels(-8.0).label_fade, Some(0.0));
    }
}

#[cfg(test)]
fn tree_find_cache_stats() -> Option<(usize, usize, bool, usize)> {
    TREE_FIND_CACHE
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let c = slot.as_ref()?;
            Some((c.query.len(), c.query.capacity(), c.searcher.is_some(), c.scratch_peak))
        })
        .ok()
        .flatten()
}

#[cfg(test)]
fn tree_find_cache_rest_epoch() -> u64 {
    TREE_FIND_REST_EPOCH.try_with(Cell::get).unwrap_or(0)
}

#[cfg(test)]
#[path = "item_fast_tests.rs"]
mod item_fast_tests;
