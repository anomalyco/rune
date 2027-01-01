//! Placement math, optical seam padding, sticky-column fills, and cell element helpers for
//! [`super::super::TableShrink::Optimal`] and [`super::TableBleed`].

use std::hash::{Hash, Hasher};

use rune::{Align, Color, El, ScrollFade, Shadow, TextStyle};

use super::END_BLEED_CAP;
use super::classify::collect_no_wrap_ranges;
use super::latch::Regime;
use super::profile::code_font_for;
use crate::markdown::memo::PairHasher;
use crate::markdown::shortcuts::ShortcutHit;
use crate::markdown::table::measure::Geometry;
use crate::markdown::{Inline, MarkdownStyle};

/// Computes the signed LTR nudge from the centre of a `text`-wide column for
/// [`super::TableBleed::EndFirst`]. Callers negate the result for [`rune::Direction::Rtl`].
///
/// Always clamps so `card + 2 * |nudge| <= text` (never pushing the card outside `text`).
pub(in crate::markdown::table) fn end_first_nudge(
    text: f32,
    measure: f32,
    card: f32,
    hang: f32,
    regime: Option<Regime>,
) -> f32 {
    let pw = measure.min(text);
    let g = ((text - pw) * 0.5).max(0.0);
    let end_wall = pw + g.min(END_BLEED_CAP);
    let start_anchored = match regime {
        Some(Regime::Centered) => false,
        Some(Regime::InColumn | Regime::BleedEnd) => card <= pw + g + 0.5,
        None => card <= end_wall + 0.5,
    };
    if !start_anchored {
        return 0.0;
    }
    let hang = if card < pw { hang.clamp(0.0, g) } else { 0.0 };
    let max_nudge = ((text - card) * 0.5).max(0.0);
    ((card - pw) * 0.5 - hang).clamp(-max_nudge, max_nudge)
}

/// Computes per-column `(pad_l, pad_r)` including optical `End -> Start` seam padding.
pub(in crate::markdown::table) fn compute_pads(
    n: usize,
    pad_x: f32,
    flush_left: bool,
    align: &[Align],
    use_align: bool,
    compact: bool,
) -> (Box<[f32]>, Box<[f32]>) {
    let mut pad_l = vec![pad_x; n];
    let mut pad_r = vec![pad_x; n];
    if flush_left && n > 0 {
        pad_l[0] = 0.0;
    }
    if use_align && n >= 2 {
        let boost = if compact || pad_x <= 9.0 { 3.0 } else { 4.0 };
        for j in 0..(n - 1) {
            let cur = align.get(j).copied().unwrap_or(Align::Start);
            let next = align.get(j + 1).copied().unwrap_or(Align::Start);
            if cur == Align::End && next == Align::Start {
                pad_r[j] += boost;
                pad_l[j + 1] += boost;
            }
        }
    }
    (pad_l.into_boxed_slice(), pad_r.into_boxed_slice())
}

#[inline]
fn composite_over_opaque(src: Color, dst: Color) -> Color {
    let a = src.a.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    Color {
        r: src.r * a + dst.r * inv,
        g: src.g * a + dst.g * inv,
        b: src.b * a + dst.b * inv,
        a: 1.0,
    }
}

/// Whether `s` has opaque surface fills that allow [`super::super::TableShrink::Optimal`] to pin
/// the first column.
#[inline]
pub(in crate::markdown::table) fn has_sticky_fills(s: &MarkdownStyle) -> bool {
    sticky_fills(s).is_some()
}

/// Appends non-interactive outline overlays after the horizontal scroll viewport so an opaque
/// sticky first column cannot paint over the frame's inset ring or the body card's outer and inset
/// shadows.
///
/// Kept mounted whenever [`has_sticky_fills`] holds (not only while overflowing) so crossing the
/// overflow threshold during streaming or resize never retreats and double-blends the shadows.
#[allow(clippy::too_many_arguments)]
pub(in crate::markdown::table) fn append_outline_overlays(
    mut decor: El,
    s: &MarkdownStyle,
    ring: Option<Color>,
    inset: f32,
    has_rows: bool,
    growing: bool,
    live_cols: bool,
    outer_live: bool,
) -> El {
    if let Some(c) = ring.filter(|c| c.a > 0.0) {
        let overlay = rune::el()
            .key("frame-ring")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .radius(s.table_radius)
            .box_shadow(super::super::frame_ring(c))
            .occludes(false)
            .inert()
            .a11y_hidden();
        let overlay = if growing {
            overlay.growth_card(0.0, 38.0)
        } else if !live_cols {
            overlay.instant_changes()
        } else {
            overlay
        };
        decor = decor.child(super::super::outer_motion(overlay, outer_live));
    }
    if has_rows
        && let Some(body) = &s.table_body
        && body.shadows.iter().any(|sh| sh.color.a > 0.0)
    {
        let overlay = rune::el()
            .key("tb-ring")
            .pin(Some(inset), Some(0.0), Some(inset), None)
            .span_y_of("tbc")
            .radius(body.radius)
            .shadow_outside()
            .occludes(false)
            .inert()
            .a11y_hidden();
        let overlay = body.shadows.iter().fold(overlay, |e, sh| e.box_shadow(*sh));
        let overlay = if growing {
            overlay.growth_card(inset, 0.0)
        } else if !live_cols {
            overlay.instant_changes()
        } else {
            overlay
        };
        decor = decor.child(super::super::outer_motion(overlay, live_cols));
    }
    decor
}

/// Resolves opaque `(header_fill, body_fill)` for a sticky first column, or `None` when the
/// table surface is translucent/unfilled (e.g. hairline tables).
pub(super) fn sticky_fills(s: &MarkdownStyle) -> Option<(Color, Color)> {
    if let Some(body) = &s.table_body {
        let head_fill = s.table_frame?.fill;
        return (body.fill.a >= 0.99 && head_fill.a >= 0.99).then_some((head_fill, body.fill));
    }
    if let Some(frame) = s.table_frame
        && frame.fill.a >= 0.99
    {
        let head = if s.table_head_fill.a >= 0.99 {
            s.table_head_fill
        } else {
            composite_over_opaque(s.table_head_fill, frame.fill)
        };
        return Some((head, frame.fill));
    }
    None
}

pub(super) fn geom_digest(
    sticky_first: bool,
    compact: bool,
    over: bool,
    pad_l: &[f32],
    pad_r: &[f32],
) -> u64 {
    let mut h = PairHasher::new();
    (sticky_first, compact, over, pad_l.len()).hash(&mut h);
    for (&l, &r) in pad_l.iter().zip(pad_r) {
        (l.to_bits(), r.to_bits()).hash(&mut h);
    }
    h.finish()
}

/// Returns `(pad_l, pad_r)` for column `j`, using `geom.optimal` when present.
#[inline]
pub(in crate::markdown::table) fn cell_pads(
    geom: &Geometry,
    j: usize,
    default_l: f32,
    default_r: f32,
) -> (f32, f32) {
    match geom.optimal.as_deref() {
        Some(opt) => (
            opt.pad_l.get(j).copied().unwrap_or(default_l),
            opt.pad_r.get(j).copied().unwrap_or(default_r),
        ),
        None => (default_l, default_r),
    }
}

/// Applies wrapping mode (`TextWrap::Balance` on optimal headers, greedy elsewhere),
/// `wrap_anywhere`, and non-mutating `no_wrap_ranges` to a table cell's text element.
#[allow(clippy::too_many_arguments)]
pub(in crate::markdown::table) fn apply_cell_text(
    el: El,
    geom: &Geometry,
    s: &MarkdownStyle,
    inl: &Inline,
    shortcuts: &[ShortcutHit],
    font: TextStyle,
    j: usize,
    is_head: bool,
    live_cols: bool,
    wrap_anywhere: bool,
) -> El {
    let Some(opt) = geom.optimal.as_deref() else {
        let el = el.wrap_greedy();
        return if wrap_anywhere { el.wrap_anywhere() } else { el };
    };
    let el = if is_head {
        let el = el.text_wrap(rune::text::TextWrap::Balance);
        if live_cols { el } else { el.instant_changes() }
    } else {
        el.wrap_greedy()
    };
    let el = el.wrap_anywhere();
    let col_w = geom.widths().and_then(|w| w.get(j)).copied().unwrap_or(0.0);
    let pl = opt.pad_l.get(j).copied().unwrap_or(0.0);
    let pr = opt.pad_r.get(j).copied().unwrap_or(0.0);
    let ranges = collect_no_wrap_ranges(
        inl,
        shortcuts,
        col_w - pl - pr,
        font,
        code_font_for(s, font),
        s.inline_code_pad,
    );
    if ranges.is_empty() { el } else { el.no_wrap_ranges(ranges) }
}

/// Applies bottom-aligned header styling and sticky first-column styling directly on `c{j}`
/// without inserting any wrapper element (preserving key paths).
///
/// Note: `El::stuck_shadow` automatically mirrors `Shadow.x` under `Direction::Rtl`.
#[inline]
pub(in crate::markdown::table) fn apply_cell_box(
    cell: El,
    geom: &Geometry,
    s: &MarkdownStyle,
    j: usize,
    is_head: bool,
) -> El {
    let Some(opt) = geom.optimal.as_deref() else { return cell };
    let cell = if is_head { cell.justify_end() } else { cell };
    if j == 0 && opt.sticky_first {
        let fill = if is_head { opt.sticky_head_fill } else { opt.sticky_body_fill };
        cell.sticky_left(0.0).fill(fill).stuck_shadow(Shadow {
            x: 0.5,
            y: 0.0,
            blur: 0.0,
            spread: 0.0,
            color: s.table_rule,
            ..Shadow::default()
        })
    } else {
        cell
    }
}

/// Applies horizontal scroll-edge fade, keeping a sticky first column unfaded (trailing edge only).
#[inline]
pub(in crate::markdown::table) fn apply_scroll_fade(
    viewport: El,
    fade: f32,
    sticky_first: bool,
) -> El {
    if fade <= 0.0 {
        return viewport;
    }
    if sticky_first {
        viewport.scroll_fade(ScrollFade::strength(fade).below_sticky().end_only())
    } else {
        viewport.scroll_edge_fade(fade)
    }
}

/// Zero-shaping guard for a live `hold_tail` streaming row: widens a column when a completed cell
/// (`j + 1 < tail_row.len()`) contains a printable-ASCII word (or the active last cell contains a
/// whitespace-terminated printable-ASCII word) that would otherwise split mid-word.
///
/// Takes free room up to `max_card_w` first; when the table is already flush, borrows from the
/// widest `Prose`/`Mixed` column that stays at or above `lo_k.max(180.0)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn bump_for_open_tail(
    tail_row: &[Inline],
    widths: &mut [f32],
    pad_l: &[f32],
    pad_r: &[f32],
    col_kinds: &[super::classify::ColKind],
    prof: Option<&super::profile::OptimalProfile>,
    body_font: TextStyle,
    code_pad: f32,
    inset: f32,
    max_card_w: f32,
    token_cap: f32,
) -> bool {
    use super::classify::ColKind;
    use crate::markdown::Style;

    let check_cells = tail_row.len().min(widths.len());
    if check_cells == 0 {
        return false;
    }
    let Some((adv, _, _)) = rune::text::ascii_metrics(body_font) else {
        return false;
    };
    let mut sum: f32 = widths.iter().sum();
    let max_inner = (max_card_w - 2.0 * inset).max(0.0);
    let mut bumped = false;
    for j in 0..check_cells {
        let inl = &tail_row[j];
        let text = inl.text.as_str();
        if text.is_empty() {
            continue;
        }
        let is_active_last = j + 1 == tail_row.len();
        let mut max_word = 0.0f32;
        let mut cur = 0.0f32;
        let mut valid = true;
        for b in text.bytes() {
            if matches!(b, b' ' | b'\t' | b'\n') {
                if valid && cur > max_word {
                    max_word = cur;
                }
                cur = 0.0;
                valid = true;
            } else if b == b'-' {
                if !is_active_last && valid && cur > max_word {
                    max_word = cur;
                }
                cur = 0.0;
                valid = true;
            } else if (0x20..0x7f).contains(&b) {
                cur += adv[(b - 0x20) as usize];
            } else {
                // Skip non-ASCII tokens (zero shaping calls on the open tail row).
                valid = false;
            }
        }
        if !is_active_last && valid && cur > max_word {
            max_word = cur;
        }
        if max_word <= 0.0 {
            continue;
        }
        let has_code = inl.spans.iter().any(|s| s.2 == Style::Code);
        let has_strong = inl.spans.iter().any(|s| s.2 == Style::Strong);
        let want_inner = if has_code {
            max_word * 1.12 + 2.0 * code_pad + 4.0
        } else if has_strong || !inl.spans.is_empty() {
            max_word * 1.12 + 4.0
        } else {
            max_word * 1.05 + 3.0
        }
        .min(token_cap);
        let want = want_inner + pad_l[j] + pad_r[j];
        if want <= widths[j] + 0.5 {
            continue;
        }
        let add = want - widths[j];
        let free = (max_inner - sum).max(0.0);
        if add <= free + 0.01 {
            widths[j] = want;
            sum += add;
            bumped = true;
            continue;
        }
        // Flush-table borrow from the widest Prose/Mixed column that stays >= lo_k.max(180.0).
        let rem = add - free;
        let donor = (0..widths.len())
            .filter(|&k| {
                if k == j || !matches!(col_kinds.get(k), Some(ColKind::Prose | ColKind::Mixed)) {
                    return false;
                }
                let lo_k = prof.and_then(|p| p.cols.get(k)).map_or(180.0, |c| c.lo).max(180.0);
                widths[k] - rem >= lo_k
            })
            .max_by(|&a, &b| widths[a].total_cmp(&widths[b]));
        if let Some(k) = donor {
            widths[k] -= rem;
            widths[j] = want;
            sum += free;
            bumped = true;
        }
    }
    bumped
}
