#[cfg(feature = "text-edit")]
use crate::edit::Ime;
use crate::edit::TextEdit;
#[cfg(feature = "text-edit")]
use crate::el::{El, el};
use crate::el::{LineFill, text_input};
#[cfg(feature = "text-edit")]
use crate::text::SpanFamily;
use crate::text::{LineHeightMode, SpanStyle, TextDecoration};
#[cfg(feature = "text-edit")]
use crate::Tx;
use crate::{Color, Span, TextStyle};

const RED: Color = Color { r: 1.0, g: 0.2, b: 0.2, a: 1.0 };
const BLUE: Color = Color { r: 0.2, g: 0.4, b: 1.0, a: 1.0 };
const GREEN: Color = Color { r: 0.2, g: 0.8, b: 0.3, a: 1.0 };

// `edit_stub` keeps concealed ranges and IME preedit intentionally inert without `text-edit`.
#[cfg(feature = "text-edit")]
#[test]
fn sync_input_rich_matches_per_span_mapping_for_512_concealed_ranges_and_styled_spans_in_preedit() {
    let count = 512usize;
    let mut text = String::with_capacity(count * 8);
    let mut concealed = Vec::with_capacity(count);
    let mut span_ranges = Vec::with_capacity(count);
    for _ in 0..count {
        let base = text.len();
        text.push_str("**tok**\n");
        concealed.push(base..base + 2);
        span_ranges.push(base + 2..base + 5);
    }

    let mut edit = TextEdit::new(text).with_concealed(concealed);
    // Place an active IME preedit strictly inside the middle styled span so spans fall before,
    // straddling, and after the composition.
    let mid_span = span_ranges[256].clone();
    edit.set_caret(mid_span.start + 1);
    edit.ime(&Ime::Preedit("日本語".into(), Some((0, 9)), Vec::new()));

    let spans: Vec<Span> = span_ranges
        .iter()
        .map(|r| Span::new(r.start, r.end).color(RED))
        .collect();
    let strikes: Vec<(usize, usize, Option<Color>)> = span_ranges
        .iter()
        .take(64)
        .map(|r| (r.start, r.end, Some(BLUE)))
        .collect();
    let double_strikes: Vec<(usize, usize, Option<Color>)> = span_ranges
        .iter()
        .skip(240)
        .take(32)
        .map(|r| (r.start, r.end, Some(RED)))
        .collect();
    let double_underlines: Vec<(usize, usize, Option<Color>)> = span_ranges
        .iter()
        .skip(240)
        .take(32)
        .map(|r| (r.start, r.end, Some(GREEN)))
        .collect();
    let overlines: Vec<(usize, usize, Option<Color>)> = span_ranges
        .iter()
        .skip(240)
        .take(32)
        .map(|r| (r.start, r.end, Some(BLUE)))
        .collect();
    let text_decos: Vec<TextDecoration> = span_ranges
        .iter()
        .skip(240)
        .take(32)
        .map(|r| TextDecoration::underline(r.clone()).wavy().color(RED))
        .collect();
    let fills: Vec<LineFill> = span_ranges
        .iter()
        .skip(250)
        .take(16)
        .map(|r| LineFill::new(r.start, r.end).bg(BLUE))
        .collect();
    let no_wraps: Vec<std::ops::Range<usize>> = span_ranges
        .iter()
        .skip(250)
        .take(16)
        .cloned()
        .collect();
    let span_styles: Vec<SpanStyle> = span_ranges
        .iter()
        .skip(250)
        .take(16)
        .map(|r| SpanStyle::new(r.start, r.end).family(SpanFamily::named("IBM Plex Mono")).feature(*b"zero", 1))
        .collect();
    let widget_before = span_ranges[10].start;
    let widget_after = span_ranges[400].start;

    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let field = text_input(&edit, style)
        .spans(spans)
        .strikes(strikes.clone())
        .double_strikes(double_strikes.clone())
        .double_underlines(double_underlines.clone())
        .overlines(overlines.clone())
        .text_decorations(text_decos.clone())
        .line_fills(fills.clone())
        .no_wrap_ranges(no_wraps.clone())
        .span_styles(span_styles.clone())
        .line_widget(widget_before, 20.0, el())
        .line_widget(widget_after, 20.0, el());

    let ts = field.text.as_ref().expect("text_input carries TextSpec");

    // Verify spans parity: every non-straddling span maps to 1 segment and the straddling middle
    // span splits around the 9-byte preedit.
    let mut expected_spans = Vec::new();
    for r in &span_ranges {
        for (ds, de) in edit.map_range_to_display(r.start, r.end) {
            expected_spans.push(Span::new(ds as usize, de as usize).color(RED));
        }
    }
    let expected_flat = crate::text::flatten_spans(&expected_spans);
    assert_eq!(ts.spans, expected_flat);
    assert_eq!(
        ts.spans.len(),
        count + 1,
        "middle span must split around active IME preedit",
    );

    let expected_strikes: Vec<(u32, u32, Option<Color>)> = strikes
        .iter()
        .flat_map(|&(s, e, c)| edit.map_range_to_display(s, e).into_iter().map(move |(ds, de)| (ds, de, c)))
        .collect();
    assert_eq!(ts.cold.strikes, expected_strikes);

    let expected_double_strikes: Vec<(u32, u32, Option<Color>)> = double_strikes
        .iter()
        .flat_map(|&(s, e, c)| edit.map_range_to_display(s, e).into_iter().map(move |(ds, de)| (ds, de, c)))
        .collect();
    assert_eq!(ts.cold.double_strikes, expected_double_strikes);

    let expected_double_underlines: Vec<(u32, u32, Option<Color>)> = double_underlines
        .iter()
        .flat_map(|&(s, e, c)| edit.map_range_to_display(s, e).into_iter().map(move |(ds, de)| (ds, de, c)))
        .collect();
    assert_eq!(ts.cold.double_underlines, expected_double_underlines);

    let expected_overlines: Vec<(u32, u32, Option<Color>)> = overlines
        .iter()
        .flat_map(|&(s, e, c)| edit.map_range_to_display(s, e).into_iter().map(move |(ds, de)| (ds, de, c)))
        .collect();
    assert_eq!(ts.cold.overlines, expected_overlines);

    let expected_text_decos: Vec<TextDecoration> = text_decos
        .iter()
        .flat_map(|&d| {
            edit.map_range_to_display(d.start as usize, d.end as usize)
                .into_iter()
                .map(move |(ds, de)| d.with_range(ds as usize..de as usize))
        })
        .collect();
    assert_eq!(ts.cold.text_decorations, expected_text_decos);

    let expected_fills: Vec<LineFill> = fills
        .iter()
        .filter_map(|&fill| {
            let mapped = edit.map_range_to_display(fill.start as usize, fill.end as usize);
            let (&(ds, _), &(_, de)) = (mapped.first()?, mapped.last()?);
            (ds < de).then_some(LineFill { start: ds, end: de, ..fill })
        })
        .collect();
    assert_eq!(ts.cold.line_fills, expected_fills);

    let mut expected_no_wraps: Vec<(u32, u32)> = no_wraps
        .iter()
        .flat_map(|r| edit.map_range_to_display(r.start, r.end))
        .collect();
    super::wrap::merge_no_wrap_ranges(&mut expected_no_wraps);
    assert_eq!(ts.cold.no_wrap_ranges, expected_no_wraps);

    let expected_span_styles: Vec<SpanStyle> = span_styles
        .iter()
        .flat_map(|s| {
            edit.map_range_to_display(s.start() as usize, s.end() as usize)
                .into_iter()
                .map(move |(ds, de)| s.with_range(ds, de))
        })
        .collect();
    assert_eq!(ts.cold.span_styles, expected_span_styles);
    assert_eq!(
        ts.cold.span_styles.len(),
        span_styles.len() + 1,
        "middle span_style must split around active IME preedit",
    );

    let dmap = edit.display_map();
    assert_eq!(ts.cold.line_widgets.len(), 2);
    assert_eq!(ts.cold.line_widgets[0].at, dmap.model_to_display(widget_before) as u32);
    assert_eq!(ts.cold.line_widgets[1].at, dmap.model_to_display(widget_after) as u32);

    // Confirm core layout size budgets remain untouched.
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn sync_input_rich_drops_mapped_decorations_when_masked_and_keeps_them_when_revealed() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let hidden_edit = TextEdit::new("secret token").secure();
    let hidden = text_input(&hidden_edit, style)
        .spans([Span::new(0, 6).color(RED)])
        .strikes([(0, 6, Some(BLUE))])
        .double_strikes([(0, 6, Some(RED))])
        .double_underlines([(0, 6, Some(GREEN))])
        .overlines([(0, 6, Some(BLUE))])
        .text_decorations([TextDecoration::underline(0..6).color(RED)])
        .line_fill(LineFill::new(0, 6).bg(BLUE))
        .no_wrap_range(0..6)
        .span_family(0..6, "IBM Plex Mono");
    let hts = hidden.text.as_ref().expect("hidden text_input carries TextSpec");
    assert!(hts.spans.is_empty());
    assert!(hts.cold.strikes.is_empty());
    assert!(hts.cold.double_strikes.is_empty());
    assert!(hts.cold.double_underlines.is_empty());
    assert!(hts.cold.overlines.is_empty());
    assert!(hts.cold.text_decorations.is_empty());
    assert!(hts.cold.line_fills.is_empty());
    assert!(hts.cold.no_wrap_ranges.is_empty());
    assert!(hts.cold.span_styles.is_empty());

    let plain_edit = TextEdit::new("secret token");
    let masked_after = text_input(&plain_edit, style)
        .span_family(0..6, "IBM Plex Mono")
        .secure();
    assert!(masked_after.text.as_ref().unwrap().cold.span_styles.is_empty());

    let revealed_edit = TextEdit::new("secret token").secure().revealed(true);
    let revealed = text_input(&revealed_edit, style)
        .spans([Span::new(0, 6).color(RED)])
        .no_wrap_range(0..6)
        .span_style(
            SpanStyle::new(0, 6)
                .family("IBM Plex Mono")
                .baseline_offset(4.0)
                .line_height_mode(LineHeightMode::Absolute),
        );
    let rts = revealed.text.as_ref().expect("revealed text_input carries TextSpec");
    assert_eq!(rts.spans.len(), 1);
    assert_eq!((rts.spans[0].start, rts.spans[0].end), (0, 6));
    assert_eq!(rts.cold.no_wrap_ranges, vec![(0, 6)]);
    assert_eq!(
        rts.cold.span_styles,
        vec![SpanStyle::new(0, 6).family("IBM Plex Mono")],
    );
    assert!(
        SpanStyle::new(0, 6)
            .baseline_offset(4.0)
            .expand_line_height(true)
            .line_height_mode(LineHeightMode::Absolute)
            .for_text_input()
            .is_none()
    );
    assert!(!SpanStyle::new(3, 3).family("IBM Plex Mono").has_effect());
    assert!(SpanStyle::new(3, 3).family("IBM Plex Mono").for_text_input().is_none());
}

#[test]
fn plain_text_input_sync_input_rich_leaves_text_cold_unallocated() {
    let edit = TextEdit::new("hello");
    let field = text_input(&edit, TextStyle::new(14.0, 400.0))
        .rich_style(crate::edit::RichStyle::default())
        .code_block_style(crate::edit::CodeBlockStyle::DEFAULT);
    let ts = field.text.as_ref().expect("text_input carries TextSpec");
    assert!(ts.cold.is_empty(), "plain text_input should not allocate TextCold");
    assert_eq!(ts.rich_style(), crate::edit::RichStyle::default());
    assert_eq!(ts.cold.code_block_style, crate::edit::CodeBlockStyle::DEFAULT);

    let custom = crate::edit::RichStyle { link: RED, ..crate::edit::RichStyle::default() };
    let styled = field.rich_style(custom);
    let sts = styled.text.as_ref().expect("text_input carries TextSpec");
    assert_eq!(sts.rich_style(), custom);
    let reset = styled.rich_style(crate::edit::RichStyle::default());
    let rts = reset.text.as_ref().expect("text_input carries TextSpec");
    assert_eq!(rts.cold.rich_style, None);
    assert_eq!(rts.rich_style(), crate::edit::RichStyle::default());
}
