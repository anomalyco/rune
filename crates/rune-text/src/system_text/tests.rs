use super::{
    SystemFontFamily, SystemFontStyle, SystemTextEngine, rasterize_alpha_mask, utf16_safe_step,
    utf16_to_utf8_offsets,
};

fn live_engine() -> Option<SystemTextEngine> {
    let engine = SystemTextEngine::new();
    #[cfg(any(target_os = "windows", target_vendor = "apple"))]
    return Some(engine.expect("SystemTextEngine must initialize with the OS text framework"));
    #[cfg(not(any(target_os = "windows", target_vendor = "apple")))]
    engine
}

fn live_engine_and_sample() -> Option<(SystemTextEngine, super::ShapedLine)> {
    let mut engine = live_engine()?;
    let line = engine
        .shape_line("Hello, world!", SystemFontStyle::new(16.0))
        .expect("initialized SystemTextEngine must shape 'Hello, world!'");
    Some((engine, line))
}

#[test]
fn shapes_and_rasterizes_hello_world() {
    let text = "Hello, world!";
    let Some((mut engine, line)) = live_engine_and_sample() else {
        return;
    };

    assert!(line.width > 0.0, "expected positive width, got {}", line.width);
    assert!(line.ascent > 0.0, "expected positive ascent, got {}", line.ascent);
    assert!(line.line_height >= line.ascent + line.descent - 1e-3);
    assert!(
        line.glyphs.len() >= 10,
        "expected >= 10 glyphs for {text:?}, got {}",
        line.glyphs.len()
    );

    let mut prev_x = f32::NEG_INFINITY;
    let mut inked_glyphs = 0usize;
    let mut has_aa_coverage = false;
    for g in &line.glyphs {
        assert!(g.x.is_finite() && g.y.is_finite() && g.advance.is_finite());
        assert!(g.em_size.is_finite() && g.em_size > 0.0, "invalid em_size {}", g.em_size);
        assert!(g.advance >= 0.0, "negative advance {}", g.advance);
        assert!(g.x >= prev_x - 1e-3, "non-monotonic x: {} followed {}", g.x, prev_x);
        prev_x = g.x;
        assert!((g.cluster as usize) < text.len(), "cluster {} out of range", g.cluster);
        assert!(text.is_char_boundary(g.cluster as usize));

        let mask = rasterize_alpha_mask(&mut engine, g.font_id, g.glyph_id, 16.0)
            .expect("rasterize_alpha_mask should succeed for a shaped glyph");
        let placement_mask = engine
            .rasterize_placement(g, 16.0)
            .expect("rasterize_placement should succeed for a shaped glyph");
        assert_eq!(mask, placement_mask);
        assert_eq!(mask.pixels.len(), (mask.width as usize) * (mask.height as usize));
        if mask.width > 0 && mask.height > 0 {
            assert!(mask.pixels.iter().any(|&p| p > 0), "non-empty mask had all-zero coverage");
            inked_glyphs += 1;
            if mask.pixels.iter().any(|&p| p > 0 && p < 255) {
                has_aa_coverage = true;
            }
        }
    }

    assert!(inked_glyphs >= 8, "expected >= 8 inked glyphs, got {inked_glyphs}");
    assert!(has_aa_coverage, "expected anti-aliased intermediate coverage pixels");
}

#[test]
fn wraps_lines_when_max_width_is_narrow() {
    let Some(mut engine) = live_engine() else {
        return;
    };
    let lines = engine
        .shape_lines(
            "Hello, world! This is a narrow wrap check for system text.",
            SystemFontStyle::new(16.0),
            Some(90.0),
        )
        .expect("wrapping shape_lines should succeed");
    assert!(lines.len() >= 2, "expected wrapped lines, got {}", lines.len());
    assert!(lines[1].baseline_y > lines[0].baseline_y);
}

#[test]
fn wraps_emoji_surrogate_pair_at_one_pixel_width() {
    let Some(mut engine) = live_engine() else {
        return;
    };
    let text = "😀";
    let lines = engine
        .shape_lines(text, SystemFontStyle::new(16.0), Some(1.0))
        .expect("wrapping a surrogate-pair emoji at 1 px must succeed");
    assert!(!lines.is_empty());
    let total_glyphs: usize = lines.iter().map(|l| l.glyphs.len()).sum();
    assert!(total_glyphs >= 1, "expected at least one glyph for {text:?}");
    for line in &lines {
        for g in &line.glyphs {
            assert!(
                text.is_char_boundary(g.cluster as usize),
                "cluster {} is not a UTF-8 char boundary in {text:?}",
                g.cluster
            );
            assert!(g.em_size.is_finite() && g.em_size > 0.0);
        }
    }
}

#[test]
fn preserves_trailing_empty_line_on_newline() {
    let Some(mut engine) = live_engine() else {
        return;
    };
    let style = SystemFontStyle::new(16.0);
    for max_width in [None, Some(400.0)] {
        let lines = engine
            .shape_lines("Hello\n", style, max_width)
            .expect("shape_lines with trailing newline should succeed");
        assert_eq!(lines.len(), 2, "expected 2 lines for max_width={max_width:?}");
        assert!(lines[1].glyphs.is_empty());
        assert!(lines[1].baseline_y > lines[0].baseline_y);
    }
}

#[test]
fn handles_empty_and_invalid_inputs() {
    let Some(mut engine) = live_engine() else {
        return;
    };
    let empty = engine
        .shape_line("", SystemFontStyle::new(16.0))
        .expect("empty string should produce one empty line");
    assert!(empty.glyphs.is_empty());
    assert_eq!(empty.width, 0.0);

    for bad_size in [0.0, -12.0, f32::NAN, f32::INFINITY, 4096.0] {
        assert!(engine.shape_line("Hello", SystemFontStyle::new(bad_size)).is_none());
        assert!(engine.rasterize_alpha_mask(0, 1, bad_size).is_none());
    }
    assert!(engine.rasterize_alpha_mask(u32::MAX, 1, 16.0).is_none());
}

#[test]
fn clear_cache_invalidates_old_handles_and_reshapes() {
    let Some((mut engine, line)) = live_engine_and_sample() else {
        return;
    };
    let first = line.glyphs[0];
    engine.clear_cache();
    assert!(engine.rasterize_alpha_mask(first.font_id, first.glyph_id, 16.0).is_none());

    let again = engine
        .shape_line(
            "Mono",
            SystemFontStyle::new(14.0)
                .with_family(SystemFontFamily::Monospace)
                .with_weight(700)
                .with_italic(true),
        )
        .expect("reshaping after clear_cache should succeed");
    assert!(!again.glyphs.is_empty());
    assert!(engine.rasterize_placement(&again.glyphs[0], 14.0).is_some());
}

#[test]
fn utf16_to_utf8_helper_maps_ascii_and_multibyte() {
    let text = "Aé中🦀!";
    let map = utf16_to_utf8_offsets(text);
    assert_eq!(map, vec![0, 1, 3, 6, 6, 10, 11]);
}

#[test]
fn utf16_safe_step_never_splits_surrogate_pair() {
    let emoji: Vec<u16> = "😀A".encode_utf16().collect();
    assert_eq!(utf16_safe_step(&emoji, 0, 0), 2);
    assert_eq!(utf16_safe_step(&emoji, 0, -5), 2);
    assert_eq!(utf16_safe_step(&emoji, 0, 1), 2);
    assert_eq!(utf16_safe_step(&emoji, 0, 2), 2);
    assert_eq!(utf16_safe_step(&emoji, 0, 99), 3);
    assert_eq!(utf16_safe_step(&emoji, 2, 0), 1);
    assert_eq!(utf16_safe_step(&emoji, 3, 0), 0);

    // Unpaired high surrogate still advances by 1 without panicking.
    assert_eq!(utf16_safe_step(&[0xD83D, u16::from(b'A')], 0, 0), 1);
    assert_eq!(utf16_safe_step(&[0xD83D], 0, 0), 1);
}

#[cfg(all(unix, not(target_vendor = "apple")))]
#[test]
fn linux_match_cache_evicts_fifo_and_clears() {
    let Some(mut engine) = live_engine() else {
        return;
    };
    engine.clear_cache();
    let cap = super::linux::MAX_MATCH_CACHE;
    let overflow = 16usize;
    let total = cap + overflow;
    for i in 0..total {
        let weight = 100 + i as u16;
        let style = SystemFontStyle::new(16.0).with_weight(weight);
        assert!(engine.shape_line("A", style).is_some(), "shape_line failed for weight={weight}");
    }
    // Re-querying the oldest retained entry is a cache hit and keeps FIFO order unchanged.
    let oldest = 100 + overflow as u16;
    assert!(engine.shape_line("A", SystemFontStyle::new(16.0).with_weight(oldest)).is_some());
    let expected: Vec<u16> = (oldest..(100 + total as u16)).collect();
    assert_eq!(engine.inner.cached_match_weights(), expected);

    // One more distinct entry evicts the oldest retained entry.
    let extra = 100 + total as u16;
    assert!(engine.shape_line("A", SystemFontStyle::new(16.0).with_weight(extra)).is_some());
    let expected_after: Vec<u16> = ((oldest + 1)..=extra).collect();
    assert_eq!(engine.inner.cached_match_weights(), expected_after);

    engine.clear_cache();
    assert!(engine.inner.cached_match_weights().is_empty());
}

#[cfg(target_os = "windows")]
#[test]
fn win32_format_cache_evicts_fifo_and_clears() {
    let Some(mut engine) = live_engine() else {
        return;
    };
    engine.clear_cache();
    let cap = super::win32::MAX_CACHED_FORMATS;
    let overflow = 16usize;
    let total = cap + overflow;
    for i in 0..total {
        let size = 10.0 + i as f32;
        assert!(
            engine.shape_line("A", SystemFontStyle::new(size)).is_some(),
            "shape_line failed for size={size}"
        );
    }
    // Re-querying the oldest retained entry is a cache hit and keeps FIFO order unchanged.
    assert!(engine.shape_line("A", SystemFontStyle::new(10.0 + overflow as f32)).is_some());
    let expected: Vec<u32> = (overflow..total).map(|i| (10.0 + i as f32).to_bits()).collect();
    assert_eq!(engine.inner.cached_format_size_bits(), expected);

    // One more distinct entry evicts the oldest retained entry.
    let extra_size = 10.0 + total as f32;
    assert!(engine.shape_line("A", SystemFontStyle::new(extra_size)).is_some());
    let expected_after: Vec<u32> = ((overflow + 1)..=total).map(|i| (10.0 + i as f32).to_bits()).collect();
    assert_eq!(engine.inner.cached_format_size_bits(), expected_after);

    engine.clear_cache();
    assert!(engine.inner.cached_format_size_bits().is_empty());
}
