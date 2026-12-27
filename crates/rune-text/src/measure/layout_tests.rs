use super::*;
use crate::Affinity;

#[test]
fn layout_styled_matches_measure_and_reuses_cache() {
    let style = TextStyle::new(14.0, 400.0);
    let opts = RichLayoutOptions::default();
    let sample = "alpha beta gamma delta epsilon";
    let mut bold = Span::new(0, 5);
    bold.weight = Some(700.0);
    let spans = [bold];

    let mut ts = TextSystem::default();
    let (plain, styled, expected_size, expected_lines, shaped_after_first, shaped_after_second) =
        lend(&mut ts, || {
            let plain = layout(sample, &[], style, None);
            let styled = layout_styled(sample, &spans, &[], style, Some(110.0), opts);
            let expected_size = measure_styled(sample, &spans, &[], style, Some(110.0), opts);
            let expected_lines = measure_line_metrics_styled(sample, &spans, style, Some(110.0), opts);
            (plain, styled, expected_size, expected_lines, 0usize, 0usize)
        });
    let _ = (shaped_after_first, shaped_after_second);

    assert_eq!(styled.size(), expected_size);
    assert_eq!(styled.lines(), expected_lines);
    assert!(styled.lines().len() >= 2, "expected wrapped lines: {:?}", styled.lines());

    // Bold span advances the caret past "alpha" relative to plain text.
    let styled_unwrapped = lend(&mut ts, || layout_styled(sample, &spans, &[], style, None, opts));
    let plain_x = plain.caret(5, Affinity::Downstream, 1.5)[0];
    let bold_x = styled_unwrapped.caret(5, Affinity::Downstream, 1.5)[0];
    assert!(bold_x > plain_x, "expected bold caret {bold_x} > plain caret {plain_x}");

    // Repeating the same call hits the existing TextSystem layout cache.
    let shaped_before = ts.shaped;
    let again = lend(&mut ts, || layout_styled(sample, &spans, &[], style, Some(110.0), opts));
    assert_eq!(ts.shaped, shaped_before);
    assert_eq!(again.size(), styled.size());

    // Empty layout matches measure_styled and returns no lines.
    let empty = lend(&mut ts, || layout("", &[], style, None));
    assert_eq!(empty.size(), lend(&mut ts, || measure("", &[], style, None)));
    assert!(empty.lines().is_empty());
    assert_eq!(empty.visual_line(0, Affinity::Downstream), (0, 1));
    assert!(empty.range_boxes(0..0).is_empty());
}

#[test]
fn layout_styled_cursor_hit_line_moves_and_range_boxes() {
    let style = TextStyle::new(14.0, 400.0);
    let sample = "first line words second line words";
    let mut ts = TextSystem::default();
    let laid = lend(&mut ts, || layout_with(sample, &[], style, Some(110.0), RichLayoutOptions::default()));
    let lines = laid.lines();
    assert!(lines.len() >= 2);

    let (line0, total) = laid.visual_line(0, Affinity::Downstream);
    assert_eq!(line0, 0);
    assert_eq!(total, lines.len());

    // Moving up from the first line returns None; moving down reaches line 1.
    assert!(laid.move_line(0, Affinity::Downstream, false, None).is_none());
    let (down_byte, down_aff, goal_x) = laid
        .move_line(0, Affinity::Downstream, true, None)
        .expect("expected second visual line");
    assert_eq!(laid.visual_line(down_byte, down_aff).0, 1);
    assert!(goal_x.is_finite());

    // Line edges preserve visual line membership.
    let (end_byte, end_aff) = laid.line_edge(0, Affinity::Downstream, true);
    assert_eq!(laid.visual_line(end_byte, end_aff).0, 0);
    let (start_byte, start_aff) = laid.line_edge(end_byte, end_aff, false);
    assert_eq!(start_byte, 0);
    assert_eq!(laid.visual_line(start_byte, start_aff).0, 0);

    // Hit-testing the center of the caret returns a valid byte offset.
    let c = laid.caret(3, Affinity::Downstream, 1.0);
    let (hit_byte, _) = laid.hit(c[0], c[1] + c[3] * 0.5);
    assert_eq!(hit_byte, 3);

    // Selection boxes cover a non-empty range with positive dimensions.
    let boxes = laid.range_boxes(0..sample.len());
    assert!(boxes.len() >= 2);
    assert!(boxes.iter().all(|(r, base)| r[2] >= 0.0 && r[3] > 0.0 && base.is_finite()));
}

#[test]
fn layout_glyph_runs_expose_font_coords_and_positions() {
    let style = TextStyle::new(14.0, 400.0);
    let sample = "alpha beta gamma delta";
    let mut ts = TextSystem::default();
    let (laid, empty) = lend(&mut ts, || {
        (layout(sample, &[], style, Some(95.0)), layout("", &[], style, None))
    });

    assert_eq!(empty.glyph_runs().count(), 0);

    let runs: Vec<MeasuredGlyphRun<'_>> = laid.glyph_runs().collect();
    assert!(!runs.is_empty());
    let max_line = laid.lines().len();
    assert!(max_line >= 2);

    let mut seen_glyphs = 0usize;
    let mut prev_line = 0usize;
    for run in &runs {
        assert!(run.line() >= prev_line && run.line() < max_line);
        prev_line = run.line();
        assert!(!run.font_data().is_empty());
        assert_eq!(run.font_data().len(), run.font().data().len());
        assert!(run.font().id() != 0);
        assert_eq!(run.font_size(), 14.0);
        assert!(!run.is_rtl());
        let range = run.text_range();
        assert!(range.start <= range.end && range.end <= sample.len());
        assert!(run.offset().is_finite() && run.baseline().is_finite() && run.advance() >= 0.0);
        for g in run.glyphs() {
            assert!(g.x.is_finite() && g.y.is_finite() && g.advance.is_finite());
            assert!(g.advance >= 0.0);
            seen_glyphs += 1;
        }
    }
    assert!(seen_glyphs > 0);
    assert_eq!(runs.last().unwrap().line() + 1, max_line);
}

#[test]
fn smoothed_glyph_matches_atlas_and_honors_variations() {
    use rune_core::color::Color;
    use rune_font::FontRef;

    use crate::raster::macos::smoothing::{ApplePipeline, Job, Smoothing, radius_for_bucket};
    use crate::{FontSmoothing, MaskPlacement, SmoothingInk, smoothed_glyph};

    // Ink bucketing separates dark and light colours and ignores alpha.
    let dark_ink = SmoothingInk::of(Color::BLACK);
    let light_ink = SmoothingInk::of(Color::WHITE);
    assert_ne!(dark_ink, light_ink);
    assert_eq!(
        light_ink,
        SmoothingInk::of(Color { r: 1.0, g: 1.0, b: 1.0, a: 0.25 })
    );

    // Byte-for-byte parity with Rune's own glyph atlas under FontSmoothing::On.
    let mut ts = TextSystem::default();
    ts.set_font_smoothing(FontSmoothing::On);
    ts.set_apple_pipeline(ApplePipeline::SMOOTHED);
    let ppem = 16.0f32;
    let style = TextStyle::new(ppem, 400.0);
    let laid = lend(&mut ts, || layout("H", &[], style, None));
    let run = laid.glyph_runs().next().expect("expected glyph run for 'H'");
    let glyph = run.glyphs().next().expect("expected glyph for 'H'");
    let gid = u16::try_from(glyph.id).expect("glyph id fits u16");

    for color in [Color::BLACK, Color::WHITE] {
        let mut quads = Vec::new();
        ts.set_glyph_inks(color, &[]);
        ts.glyphs("H", style, 1.0, [0.0, 0.0], &mut quads);
        assert_eq!(quads.len(), 1);
        let mut atlas_mask = Vec::new();
        let (aw, ah) = ts
            .copy_glyph_mask(&quads[0], &mut atlas_mask)
            .expect("expected uploaded atlas mask");

        let (mask, at) = smoothed_glyph(
            run.font_data(),
            run.font_index(),
            run.normalized_coords(),
            gid,
            ppem,
            0.0,
            SmoothingInk::of(color),
        )
        .expect("expected smoothed mask for 'H'");
        assert_eq!((at.width, at.height), (aw, ah));
        assert_eq!(mask, atlas_mask);
    }

    // Subpixel phase and placement match Smoothing::mask directly.
    let font = FontRef::from_index(run.font_data(), run.font_index()).expect("valid font");
    let mut ref_smoothing = Smoothing::default();
    ref_smoothing.set_pipeline(ApplePipeline::SMOOTHED);
    let phase_x = 0.25f32;
    let (want_mask, want_at) = ref_smoothing
        .mask(&Job {
            font: &font,
            key: (1, run.font_index(), 0),
            coords: run.normalized_coords(),
            glyph: gid,
            ppem,
            phase_x,
            shift_y: 0.0,
            radius: radius_for_bucket(ppem as f64, light_ink.bucket()),
            skew: 0,
        })
        .expect("reference mask");
    let (got_mask, got_at) = smoothed_glyph(
        run.font_data(),
        run.font_index(),
        run.normalized_coords(),
        gid,
        ppem,
        phase_x,
        light_ink,
    )
    .expect("smoothed mask at phase 0.25");
    assert_eq!(got_mask, want_mask);
    assert_eq!(
        got_at,
        MaskPlacement {
            left: want_at.left,
            top: want_at.top,
            width: want_at.width,
            height: want_at.height,
        }
    );

    // Variation coordinates change the rasterized mask on a variable font.
    const INTER_VAR: &[u8] =
        include_bytes!("../../../../themes/opencode/assets/fonts/InterVariable.ttf");
    let var_font = FontRef::from_index(INTER_VAR, 0).expect("InterVariable");
    let var_h = var_font.cmap().unwrap().map('H').unwrap().to_u16();
    let (reg_mask, _) =
        smoothed_glyph(INTER_VAR, 0, &[0, 0], var_h, 24.0, 0.0, dark_ink).expect("regular 'H'");
    let (bold_mask, _) = smoothed_glyph(INTER_VAR, 0, &[16384, 16384], var_h, 24.0, 0.0, dark_ink)
        .expect("heavy 'H'");
    assert_ne!(reg_mask, bold_mask);

    // Empty outlines and invalid inputs return None.
    let space_gid = font.cmap().unwrap().map(' ').unwrap().to_u16();
    assert!(smoothed_glyph(run.font_data(), run.font_index(), &[], space_gid, ppem, 0.0, dark_ink).is_none());
    assert!(smoothed_glyph(&[], 0, &[], gid, ppem, 0.0, dark_ink).is_none());
    assert!(smoothed_glyph(run.font_data(), 99, &[], gid, ppem, 0.0, dark_ink).is_none());
    assert!(smoothed_glyph(run.font_data(), run.font_index(), &[], gid, 0.0, 0.0, dark_ink).is_none());
    assert!(smoothed_glyph(run.font_data(), run.font_index(), &[], gid, f32::NAN, 0.0, dark_ink).is_none());
    assert!(smoothed_glyph(run.font_data(), run.font_index(), &[], gid, ppem, f32::NAN, dark_ink).is_none());
}

#[test]
fn layout_is_rtl_and_move_visually() {
    let style = TextStyle::new(14.0, 400.0);
    let mut ts = TextSystem::default();

    // LTR character and word moves, matching the current platform's text_input convention.
    let ltr_text = "hello world";
    let ltr = lend(&mut ts, || layout(ltr_text, &[], style, None));
    assert!(!ltr.is_rtl());
    assert_eq!(ltr.move_visually(0, Affinity::Downstream, false, false), None);
    assert_eq!(
        ltr.move_visually(ltr_text.len(), Affinity::Downstream, true, false),
        None
    );
    assert_eq!(
        ltr.move_visually(0, Affinity::Downstream, true, false).map(|p| p.0),
        Some(1)
    );
    let want_word_right = if rune_core::KeyPlatform::current().mac() { 5 } else { 6 };
    assert_eq!(
        ltr.move_visually(0, Affinity::Downstream, true, true).map(|p| p.0),
        Some(want_word_right)
    );
    assert_eq!(
        ltr.move_visually(ltr_text.len(), Affinity::Downstream, false, true).map(|p| p.0),
        Some(6)
    );

    // Explicit direction overrides and auto-detected RTL.
    let forced_rtl = lend(&mut ts, || {
        layout_with(
            "hello",
            &[],
            style,
            None,
            RichLayoutOptions::new().direction(crate::Direction::Rtl),
        )
    });
    assert!(forced_rtl.is_rtl());

    let rtl_text = "שלום עולם";
    let rtl = lend(&mut ts, || layout(rtl_text, &[], style, None));
    assert!(rtl.is_rtl());
    let forced_ltr = lend(&mut ts, || {
        layout_with(
            rtl_text,
            &[],
            style,
            None,
            RichLayoutOptions::new().direction(crate::Direction::Ltr),
        )
    });
    assert!(!forced_ltr.is_rtl());

    // In RTL and mixed text, stepping right advances monotonically right on screen.
    for sample in [rtl_text, "שלום abc עולם"] {
        let laid = lend(&mut ts, || {
            layout_with(
                sample,
                &[],
                style,
                None,
                RichLayoutOptions::new().direction(crate::Direction::Rtl),
            )
        });
        assert!(laid.is_rtl());
        // Walk to the visual left edge.
        let mut cur = (0usize, Affinity::Downstream);
        let mut guard = 0usize;
        while let Some(prev) = laid.move_visually(cur.0, cur.1, false, false) {
            cur = prev;
            guard += 1;
            assert!(guard <= sample.len() + 2, "left walk did not terminate");
        }
        // Walk back to the visual right edge; caret x must never move left.
        let mut prev_x = laid.caret(cur.0, cur.1, 1.0)[0];
        let mut steps = 0usize;
        while let Some(next) = laid.move_visually(cur.0, cur.1, true, false) {
            let x = laid.caret(next.0, next.1, 1.0)[0];
            assert!(x + 0.01 >= prev_x, "sample={sample:?}: right step moved left ({prev_x} -> {x})");
            prev_x = x;
            cur = next;
            steps += 1;
            assert!(steps <= sample.len() + 2, "right walk did not terminate");
        }
        assert!(steps > 0);
        assert_eq!(laid.move_visually(cur.0, cur.1, true, false), None);
    }
}

#[test]
fn layout_styled_no_wrap_keeps_ranges_whole_and_matches_text_input() {
    let style = TextStyle::new(14.0, 400.0);
    let sample = "A short prefix (Edit description)";
    let suffix_start = sample.find("(Edit").unwrap();
    let suffix = suffix_start..sample.len();
    let mut ts = TextSystem::default();

    // Pick a width between "A short prefix (Edit" and the full string so plain wrapping splits
    // inside "(Edit description)".
    let prefix_edit_w = lend(&mut ts, || {
        measure(&sample[..suffix_start + 5], &[], style, None).0
    });
    let full_w = lend(&mut ts, || measure(sample, &[], style, None).0);
    let wrap_w = (prefix_edit_w + full_w) * 0.5;
    assert!(wrap_w > prefix_edit_w && wrap_w < full_w);

    let opts = RichLayoutOptions::default();
    let plain = lend(&mut ts, || layout_styled(sample, &[], &[], style, Some(wrap_w), opts));
    let empty_nw = lend(&mut ts, || {
        layout_styled_no_wrap(sample, &[], &[], &[], style, Some(wrap_w), opts)
    });
    assert_eq!(plain.lines(), empty_nw.lines());
    assert!(
        plain.lines().iter().any(|l| l.range.start > suffix.start && l.range.start < suffix.end),
        "expected plain layout to break inside suffix: {:?}",
        plain.lines()
    );

    // Overlapping, unsorted, and out-of-bounds ranges normalize to the same whole range.
    let ranges = [suffix_start + 3..sample.len() + 50, suffix_start..suffix_start + 6];
    for wrap_anywhere in [false, true] {
        let o = if wrap_anywhere { opts.wrap_anywhere() } else { opts };
        let kept = lend(&mut ts, || {
            layout_styled_no_wrap(sample, &[], &[], &ranges, style, Some(wrap_w), o)
        });
        assert!(
            kept.lines().iter().all(|l| !(l.range.start > suffix.start && l.range.start < suffix.end)),
            "expected no break inside suffix (wrap_anywhere={wrap_anywhere}): {:?}",
            kept.lines()
        );

        // Matches TextSystem::layout_input with the normalized no_wrap_ranges directly, and hits
        // the layout cache without reshaping.
        let shaped_before = ts.shaped;
        let again = lend(&mut ts, || {
            layout_styled_no_wrap(sample, &[], &[], std::slice::from_ref(&suffix), style, Some(wrap_w), o)
        });
        assert_eq!(ts.shaped, shaped_before);
        assert_eq!(kept.lines(), again.lines());

        let normalized = [(suffix.start as u32, suffix.end as u32)];
        let direct = ts.layout_input(
            &crate::TextInput {
                no_wrap_ranges: &normalized,
                wrap_anywhere,
                ..crate::TextInput::plain(sample, &[], style)
            },
            1.0,
            Some(wrap_w),
            crate::Alignment::Start,
            crate::Keep::Cached,
        );
        let direct_lines = super::widths::collect_layout_line_metrics(&direct, sample.as_bytes());
        assert_eq!(kept.lines(), direct_lines);
    }

    // Non-char-boundary and empty ranges are ignored without panicking.
    let utf8 = "héllo world";
    let ignored = lend(&mut ts, || {
        layout_styled_no_wrap(utf8, &[], &[], &[2..5, 4..4, 100..200], style, None, opts)
    });
    let utf8_plain = lend(&mut ts, || layout(utf8, &[], style, None));
    assert_eq!(ignored.lines(), utf8_plain.lines());
}
