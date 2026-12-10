//! Line span layering (syntax colours under word-change highlights) and tab/wrap expansion.

use std::borrow::Cow;
use std::cell::RefCell;
use std::ops::Range;

use rune::{Color, Span, TextHighlight};

use super::marks::clamp_char_range;
use crate::tokens::legible::{legible, opaque_over};

/// Surface and contrast parameters for layering syntax runs over a diff line and optional
/// word-change highlights.
#[derive(Clone, Copy, Debug)]
pub(super) struct LineSurface {
    /// Opaque background fill of the line row (base, change tint, selected, or cursor fill).
    pub(super) line_fill: Color,
    /// Default code text colour on `line_fill` (before word-highlight adjustment).
    pub(super) base_ink: Color,
    /// Optional word-change highlight fill (composited over `line_fill` when translucent).
    pub(super) word_fill: Option<Color>,
    /// Active WCAG body-text contrast floor (`4.5` normal, `7.0` under Increase Contrast).
    pub(super) contrast_floor: f32,
}

/// Expands tabs in `code` to four-column stops identically to `tabbed(code, ..., false)`, for
/// measuring unwrapped line widths without allocating spans or pad ranges.
pub(crate) fn expand_tabs(code: &str) -> Cow<'_, str> {
    if !code.contains('\t') {
        return Cow::Borrowed(code);
    }
    let mut shown = String::with_capacity(code.len() + 8);
    let mut col = 0usize;
    for ch in code.chars() {
        shown.push(ch);
        col += 1;
        if ch == '\t' {
            let pad = 3 - (col - 1) % 4;
            shown.extend(std::iter::repeat_n(' ', pad));
            col += pad;
        }
    }
    Cow::Owned(shown)
}

/// Maximum capacity (in `u32` endpoints, 2 KiB) retained by the thread-local `cuts` scratch
/// buffer between lines so a giant minified line cannot pin idle heap slack.
const CUTS_SCRATCH_MAX_CAP: usize = 512;

fn clear_cuts_scratch() {
    CUTS_SCRATCH
        .try_with(|c| {
            if let Ok(mut buf) = c.try_borrow_mut() {
                buf.clear();
                buf.shrink_to_fit();
            }
        })
        .ok();
}

thread_local! {
    static CUTS_SCRATCH: RefCell<Vec<u32>> = {
        rune::register_thread_rest_hook(clear_cuts_scratch);
        rune::register_thread_trim_hook(clear_cuts_scratch);
        RefCell::new(Vec::new())
    };
}

/// Spans for a line from its syntax colours and the byte ranges given `surface.word_fill` (word
/// changes): cut where either starts or ends, so each piece has one colour and one opaque
/// background, and every foreground colour (syntax token or fallback text) meets
/// `surface.contrast_floor` on the fill it lands on.
///
/// Returns `(line_ink, spans)`, where `line_ink` is `surface.base_ink` held to
/// `surface.contrast_floor` on `surface.line_fill` (leaving colours that already clear the floor
/// untouched).
pub(super) fn layer(
    len: usize,
    syntax: &[(Range<usize>, Color)],
    words: &[Range<usize>],
    surface: LineSurface,
) -> (Color, Vec<Span>) {
    let line_fill = Color { a: 1.0, ..surface.line_fill };
    let floor = surface.contrast_floor;
    let line_ink = legible(surface.base_ink, line_fill, floor);
    if syntax.is_empty() && words.is_empty() {
        return (line_ink, Vec::new());
    }
    let word_fill = surface.word_fill.map(|w| opaque_over(w, line_fill));
    let word_ink = word_fill.map(|wb| legible(surface.base_ink, wb, floor));
    let max_end = len.min(u32::MAX as usize);
    let out = CUTS_SCRATCH.with_borrow_mut(|cuts| {
        cuts.clear();
        cuts.reserve(syntax.len().saturating_add(words.len()).saturating_mul(2));
        for (r, _) in syntax {
            if r.start <= max_end {
                cuts.push(r.start as u32);
            }
            if r.end <= max_end {
                cuts.push(r.end as u32);
            }
        }
        for r in words {
            if r.start <= max_end {
                cuts.push(r.start as u32);
            }
            if r.end <= max_end {
                cuts.push(r.end as u32);
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        let mut out: Vec<Span> = Vec::new();
        let (mut si, mut wi) = (0usize, 0usize);
        for w in cuts.windows(2) {
            let (a_u32, b_u32) = (w[0], w[1]);
            let (a, b) = (a_u32 as usize, b_u32 as usize);
            while si < syntax.len() && syntax[si].0.end <= a {
                si += 1;
            }
            let raw_color = syntax.get(si).filter(|(r, _)| r.start <= a).map(|(_, c)| *c);
            while wi < words.len() && words[wi].end <= a {
                wi += 1;
            }
            let on = words.get(wi).is_some_and(|r| r.start <= a);
            let bg = word_fill.filter(|_| on);
            let color = match (raw_color, bg) {
                (Some(c), Some(wb)) => Some(legible(c, wb, floor)),
                (Some(c), None) => Some(legible(c, line_fill, floor)),
                (None, Some(_)) => word_ink.filter(|&wi| wi != line_ink),
                (None, None) => None,
            };
            if color.is_none() && bg.is_none() {
                continue;
            }
            match out.last_mut() {
                Some(last) if last.end == a_u32 && last.color == color && last.bg == bg => last.end = b_u32,
                _ => {
                    let mut sp = Span::new(a, b);
                    sp.color = color;
                    sp.bg = bg;
                    out.push(sp);
                }
            }
        }
        cuts.clear();
        if cuts.capacity() > CUTS_SCRATCH_MAX_CAP {
            cuts.shrink_to(CUTS_SCRATCH_MAX_CAP);
        }
        out
    });
    (line_ink, out)
}

/// Byte-offset shift recorded right after an inserted tab pad or wrap soft-break.
#[derive(Clone, Copy)]
struct Shift {
    /// Byte offset in `code` immediately after the character that triggered the insertion.
    raw_after: usize,
    /// Cumulative inserted bytes before this insertion.
    prev_total: usize,
    /// Cumulative inserted bytes including this insertion.
    total: usize,
    /// Include the inserted bytes when a highlight range ends exactly at `raw_after` (true for
    /// tab-stop padding so a highlighted `\t` covers its full visual width; false for wrap
    /// zero-width spaces so trailing breaks stay outside the highlight box).
    include_at_end: bool,
}

/// `code` as drawn: text layout draws a tab as one space, so each tab is followed by spaces up
/// to the next four-column stop; and when `wrap`, a zero-width space after `.`, `(`, `[` and
/// `/` lets a long call chain or path break there. Returns the text, `spans` and clamped
/// `highlights` moved to match, and the inserted ranges (drawn, never copied).
pub(super) fn tabbed(
    code: &str,
    mut spans: Vec<Span>,
    highlights: Vec<TextHighlight>,
    wrap: bool,
) -> (String, Vec<Span>, Vec<TextHighlight>, Vec<Range<usize>>) {
    if !code.contains('\t') && !(wrap && code.contains(['.', '(', '[', '/'])) {
        let mapped = if highlights.is_empty() {
            Vec::new()
        } else {
            highlights
                .into_iter()
                .filter_map(|h| clamp_char_range(code, h.range()).map(|r| h.with_range(r)))
                .collect()
        };
        return (code.to_owned(), spans, mapped, Vec::new());
    }
    let mut shown = String::with_capacity(code.len() + 8);
    let mut shifts: Vec<Shift> = Vec::new();
    let mut pads = Vec::new();
    let mut col = 0;
    let mut chars = code.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        shown.push(ch);
        col += 1;
        let start = shown.len();
        let mut is_tab = false;
        if ch == '\t' {
            let pad = 3 - (col - 1) % 4;
            shown.extend(std::iter::repeat_n(' ', pad));
            col += pad;
            is_tab = true;
        } else if wrap && matches!(ch, '.' | '(' | '[' | '/') && chars.peek().is_some_and(|(_, c)| !c.is_whitespace()) {
            shown.push('\u{200B}');
        }
        if shown.len() > start {
            pads.push(start..shown.len());
            let prev_total = shifts.last().map_or(0, |s| s.total);
            shifts.push(Shift {
                raw_after: i + ch.len_utf8(),
                prev_total,
                total: prev_total + shown.len() - start,
                include_at_end: is_tab,
            });
        }
    }
    let shift_start = |b: usize| match shifts.partition_point(|s| s.raw_after <= b) {
        0 => b,
        n => b + shifts[n - 1].total,
    };
    let shift_end = |b: usize| match shifts.partition_point(|s| s.raw_after <= b) {
        0 => b,
        n => {
            let s = shifts[n - 1];
            let added = if s.raw_after == b && !s.include_at_end { s.prev_total } else { s.total };
            b + added
        }
    };
    if !shifts.is_empty() {
        for sp in &mut spans {
            (sp.start, sp.end) = (shift_start(sp.start as usize) as u32, shift_start(sp.end as usize) as u32);
        }
    }
    let mapped = if highlights.is_empty() {
        Vec::new()
    } else if shifts.is_empty() {
        highlights
            .into_iter()
            .filter_map(|h| clamp_char_range(code, h.range()).map(|r| h.with_range(r)))
            .collect()
    } else {
        highlights
            .into_iter()
            .filter_map(|h| {
                let r = clamp_char_range(code, h.range())?;
                Some(h.with_range(shift_start(r.start)..shift_end(r.end)))
            })
            .collect()
    };
    (shown, spans, mapped, pads)
}

#[cfg(test)]
mod tests {
    use rune::color::hex;

    use super::*;
    use super::super::look::{Look, LookSpec};
    use crate::syntax::{Syntax, SyntaxTheme};
    use crate::tokens::palette::contrast;
    use crate::{Kit, PaletteSeed};

    const ALL_SYNTAX: [Syntax; Syntax::COUNT] = [
        Syntax::Keyword,
        Syntax::String,
        Syntax::Number,
        Syntax::Comment,
        Syntax::Type,
        Syntax::Function,
        Syntax::Property,
        Syntax::Punctuation,
        Syntax::Inserted,
        Syntax::Deleted,
        Syntax::Parameter,
        Syntax::Heading,
        Syntax::Link,
        Syntax::Operator,
        Syntax::Regex,
        Syntax::Attribute,
        Syntax::Variable,
    ];

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn word_backgrounds_cut_syntax_colours() {
        let red = Color::WHITE;
        let green = Color::BLACK;
        let surface = LineSurface {
            line_fill: Color::BLACK,
            base_ink: Color::WHITE,
            word_fill: Some(green),
            contrast_floor: 4.5,
        };
        // "let total = 1;" with `let` and `1` coloured, `total` changed.
        let (ink, spans) = layer(14, &[(0..3, red), (12..13, red)], &[4..9], surface);
        assert_eq!(ink, Color::WHITE);
        let got: Vec<(u32, u32, Option<Color>, Option<Color>)> = spans.iter().map(|s| (s.start, s.end, s.color, s.bg)).collect();
        assert_eq!(got, vec![(0, 3, Some(red), None), (4, 9, None, Some(green)), (12, 13, Some(red), None)]);
        // A change across a coloured token splits it.
        let (_, spans) = layer(10, &[(0..6, red)], &[3..8], surface);
        let got: Vec<(u32, u32, Option<Color>, Option<Color>)> = spans.iter().map(|s| (s.start, s.end, s.color, s.bg)).collect();
        assert_eq!(got, vec![(0, 3, Some(red), None), (3, 6, Some(red), Some(green)), (6, 8, None, Some(green))]);
    }

    fn opencode_like_kit(dark: bool) -> Kit {
        let mut k = Kit::from_palette(PaletteSeed {
            bg: hex(if dark { "#161616" } else { "#ffffff" }).unwrap(),
            fg: hex(if dark { "#fafafa" } else { "#161616" }).unwrap(),
            accent: hex(if dark { "#fabbff" } else { "#912a9a" }).unwrap(),
        });
        k.c.success.icon = hex(if dark { "#25ff18" } else { "#197414" }).unwrap();
        k.c.danger.icon = hex(if dark { "#f17471" } else { "#b82d35" }).unwrap();
        k.c.info.icon = hex(if dark { "#fabbff" } else { "#912a9a" }).unwrap();
        k
    }

    #[test]
    fn layer_holds_every_syntax_token_to_floor_on_diff_tints_and_preserves_plain_surface() {
        let kits = [
            ("neutral-light", Kit::neutral(false)),
            ("neutral-dark", Kit::neutral(true)),
            ("neutral-light-hc", Kit::neutral(false).increased_contrast()),
            ("neutral-dark-hc", Kit::neutral(true).increased_contrast()),
            ("opencode-light", opencode_like_kit(false)),
            ("opencode-dark", opencode_like_kit(true)),
            ("opencode-light-hc", opencode_like_kit(false).increased_contrast()),
            ("opencode-dark-hc", opencode_like_kit(true).increased_contrast()),
            (
                "seed-light",
                Kit::from_palette(PaletteSeed {
                    bg: hex("#fdf6e3").unwrap(),
                    fg: hex("#1f2937").unwrap(),
                    accent: hex("#268bd2").unwrap(),
                }),
            ),
            (
                "seed-dark-hc",
                Kit::from_palette(PaletteSeed {
                    bg: hex("#0a0a0a").unwrap(),
                    fg: hex("#ededed").unwrap(),
                    accent: hex("#e5484d").unwrap(),
                })
                .increased_contrast(),
            ),
        ];

        for (label, k) in &kits {
            let look = Look::new(k, LookSpec::default());
            let theme = SyntaxTheme::from_kit(k);
            let floor = k.text_floor();
            assert_eq!(look.text_floor, floor, "{label}");

            // Plain context surface leaves every SyntaxTheme token untouched.
            for kind in ALL_SYNTAX {
                let raw = theme.color(kind);
                let (_, spans) = layer(
                    4,
                    &[(0..4, raw)],
                    &[],
                    LineSurface {
                        line_fill: look.bg,
                        base_ink: look.text,
                        word_fill: None,
                        contrast_floor: floor,
                    },
                );
                assert_eq!(spans.len(), 1);
                assert_eq!(spans[0].color, Some(raw), "{label} {kind:?} on plain bg must stay unchanged");
            }

            // Added, removed, and selected line + word surfaces hold every token to `floor`
            // while keeping opaque backgrounds and preserving chromatic hue identity.
            let cases = [
                ("add-line+word", look.add.line, Some(look.add.word)),
                ("del-line+word", look.del.line, Some(look.del.word)),
                ("selected-add-word", look.selected, Some(look.add.word)),
                ("selected-del-word", look.selected, Some(look.del.word)),
                ("selected-context", look.selected, None),
            ];
            for (case_name, line_fill, word_fill) in cases {
                assert_eq!(line_fill.a, 1.0, "{label} {case_name} line_fill must be opaque");
                if let Some(wf) = word_fill {
                    assert_eq!(wf.a, 1.0, "{label} {case_name} word_fill must be opaque");
                }
                let word_range = 2..6;
                for kind in ALL_SYNTAX {
                    let raw = theme.color(kind);
                    let words: &[Range<usize>] = if word_fill.is_some() { std::slice::from_ref(&word_range) } else { &[] };
                    let (line_ink, spans) = layer(
                        8,
                        &[(0..4, raw)],
                        words,
                        LineSurface {
                            line_fill,
                            base_ink: look.text,
                            word_fill,
                            contrast_floor: floor,
                        },
                    );
                    assert!(
                        contrast(line_ink, line_fill) >= floor,
                        "{label} {case_name} line_ink contrast {} < {floor}",
                        contrast(line_ink, line_fill),
                    );
                    for sp in &spans {
                        let bg = sp.bg.unwrap_or(line_fill);
                        assert_eq!(bg.a, 1.0, "{label} {case_name} span bg must be opaque");
                        let fg = sp.color.unwrap_or(line_ink);
                        assert_eq!(fg.a, 1.0, "{label} {case_name} {kind:?} span fg must be opaque");
                        let ratio = contrast(fg, bg);
                        assert!(
                            ratio >= floor,
                            "{label} {case_name} {kind:?} range {}..{}: contrast {ratio} < {floor}",
                            sp.start,
                            sp.end,
                        );
                        // For syntax token spans, verify OKLab hue angle stays aligned whenever
                        // both source and adjusted colours remain chromatic.
                        if sp.start < 4 {
                            let oa = raw.to_oklab();
                            let ob = fg.to_oklab();
                            if oa[1].hypot(oa[2]) >= 0.01 && ob[1].hypot(ob[2]) >= 0.01 {
                                let ha = oa[2].atan2(oa[1]);
                                let hb = ob[2].atan2(ob[1]);
                                let mut delta = (ha - hb).abs().to_degrees();
                                if delta > 180.0 {
                                    delta = 360.0 - delta;
                                }
                                assert!(
                                    delta < 1.0,
                                    "{label} {case_name} {kind:?} hue drifted by {delta:.3} deg",
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn layer_composites_translucent_word_tint_and_lifts_unhighlighted_word_ink() {
        let line_fill = hex("#18241c").unwrap();
        let muted_ink = hex("#9aa69e").unwrap();
        let word_range = 2..7;

        // A translucent word tint whose composited luminance leaves 7.0:1 headroom composites
        // opaquely over `line_fill` and lifts unhighlighted word text independently of `line_ink`.
        let translucent_word = hex("#4ade80").unwrap().alpha(0.14);
        let composited = opaque_over(translucent_word, line_fill);
        let (line_ink, spans) = layer(
            10,
            &[],
            std::slice::from_ref(&word_range),
            LineSurface {
                line_fill,
                base_ink: muted_ink,
                word_fill: Some(translucent_word),
                contrast_floor: 7.0,
            },
        );
        assert!(contrast(line_ink, line_fill) >= 7.0);
        assert!(contrast(line_ink, composited) < 7.0, "line_ink alone must fall short on word tint");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].bg, Some(composited));
        assert_eq!(spans[0].bg.unwrap().a, 1.0);
        assert!(spans[0].color.is_some(), "word span must lift unhighlighted ink over line_ink");
        let fg = spans[0].color.unwrap_or(line_ink);
        assert!(contrast(fg, composited) >= 7.0, "word span ink contrast {} < 7.0", contrast(fg, composited));

        // When a caller passes a mid-luminance translucent word tint where neither white nor black
        // can reach 7.0:1 (linear luminance inside (0.10, 0.30)), `layer` still composites the
        // highlight opaquely and picks the higher-contrast pole.
        let mid_word = hex("#4ade80").unwrap().alpha(0.35);
        let mid_composited = opaque_over(mid_word, line_fill);
        let (_, mid_spans) = layer(
            10,
            &[],
            std::slice::from_ref(&word_range),
            LineSurface {
                line_fill,
                base_ink: muted_ink,
                word_fill: Some(mid_word),
                contrast_floor: 7.0,
            },
        );
        assert_eq!(mid_spans.len(), 1);
        assert_eq!(mid_spans[0].bg, Some(mid_composited));
        assert_eq!(mid_spans[0].bg.unwrap().a, 1.0);
        let best_pole = if contrast(Color::BLACK, mid_composited) >= contrast(Color::WHITE, mid_composited) {
            Color::BLACK
        } else {
            Color::WHITE
        };
        assert_eq!(mid_spans[0].color, Some(best_pole));
    }

    #[test]
    fn tabs_pad_to_four_columns_without_copying_the_padding() {
        let (shown, spans, _, pads) = tabbed("a\tb\t\tc", vec![Span::new(2, 3)], Vec::new(), false);
        assert_eq!(shown, "a\t  b\t  \t   c");
        assert_eq!(pads, vec![2..4, 6..8, 9..12]);
        assert_eq!(&shown[spans[0].start as usize..spans[0].end as usize], "b");
        let copied: String = shown.char_indices().filter(|(i, _)| !pads.iter().any(|r| r.contains(i))).map(|(_, c)| c).collect();
        assert_eq!(copied, "a\tb\t\tc");
    }

    #[test]
    fn wrapped_lines_can_break_inside_call_chains() {
        let (shown, spans, _, pads) = tabbed("a.b(c) x/ y", vec![Span::new(2, 3)], Vec::new(), true);
        assert_eq!(shown, "a.\u{200B}b(\u{200B}c) x/ y");
        assert_eq!(&shown[spans[0].start as usize..spans[0].end as usize], "b");
        let copied: String = shown.char_indices().filter(|(i, _)| !pads.iter().any(|r| r.contains(i))).map(|(_, c)| c).collect();
        assert_eq!(copied, "a.b(c) x/ y");
    }

    #[test]
    fn layer_reuses_and_bounds_cuts_scratch_buffer() {
        let surface = LineSurface {
            line_fill: Color::BLACK,
            base_ink: Color::WHITE,
            word_fill: Some(Color::BLACK),
            contrast_floor: 4.5,
        };
        let huge_syntax: Vec<(Range<usize>, Color)> = (0..1_024).map(|i| (i * 2..i * 2 + 1, Color::WHITE)).collect();
        let (_, spans) = layer(2_048, &huge_syntax, &[], surface);
        assert_eq!(spans.len(), 1_024);
        CUTS_SCRATCH.with_borrow(|buf| {
            assert!(buf.is_empty(), "scratch buffer must be cleared after layer()");
            assert!(
                buf.capacity() <= CUTS_SCRATCH_MAX_CAP,
                "giant line must not pin cuts scratch past CUTS_SCRATCH_MAX_CAP: cap={}",
                buf.capacity(),
            );
        });

        let (_, small) = layer(10, &[(0..3, Color::WHITE)], &[2..6], surface);
        assert_eq!(small.len(), 3);
        CUTS_SCRATCH.with_borrow(|buf| {
            assert!(buf.is_empty());
            assert!(buf.capacity() > 0 && buf.capacity() <= CUTS_SCRATCH_MAX_CAP);
        });

        clear_cuts_scratch();
        CUTS_SCRATCH.with_borrow(|buf| assert_eq!(buf.capacity(), 0));
    }
}
