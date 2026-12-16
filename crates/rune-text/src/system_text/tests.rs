use super::{
    SystemFontFamily, SystemFontStyle, SystemTextEngine, rasterize_alpha_mask,
    utf16_to_utf8_offsets,
};

fn live_engine_and_sample() -> Option<(SystemTextEngine, super::ShapedLine)> {
    let style = SystemFontStyle::new(16.0);
    let engine = SystemTextEngine::new();
    #[cfg(target_os = "windows")]
    let mut engine = engine.expect("DirectWrite SystemTextEngine must initialize on Windows");
    #[cfg(not(target_os = "windows"))]
    let mut engine = engine?;

    let line = engine.shape_line("Hello, world!", style);
    #[cfg(target_os = "windows")]
    let line = line.expect("DirectWrite must shape 'Hello, world!' with Segoe UI");
    #[cfg(not(target_os = "windows"))]
    let line = line?;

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
        assert!(g.advance >= 0.0, "negative advance {}", g.advance);
        assert!(
            g.x >= prev_x - 1e-3,
            "non-monotonic x: {} followed {}",
            g.x,
            prev_x
        );
        prev_x = g.x;
        assert!((g.cluster as usize) < text.len(), "cluster {} out of range", g.cluster);

        let mask = rasterize_alpha_mask(&mut engine, g.font_id, g.glyph_id, 16.0)
            .expect("rasterize_alpha_mask should succeed for a shaped glyph");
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
    let Some((mut engine, _)) = live_engine_and_sample() else {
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
fn handles_empty_and_invalid_inputs() {
    let Some((mut engine, _)) = live_engine_and_sample() else {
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
        .shape_line("Mono", SystemFontStyle::new(14.0).with_family(SystemFontFamily::Monospace).with_weight(700).with_italic(true))
        .expect("reshaping after clear_cache should succeed");
    assert!(!again.glyphs.is_empty());
    assert!(engine.rasterize_placement(&again.glyphs[0], 14.0).is_some());
}

#[test]
fn utf16_to_utf8_helper_maps_ascii_and_multibyte() {
    let text = "Aé中🦀!";
    let map = utf16_to_utf8_offsets(text);
    // 'A' (1 byte, 1 u16), 'é' (2 bytes, 1 u16), '中' (3 bytes, 1 u16), '🦀' (4 bytes, 2 u16), '!' (1 byte, 1 u16)
    assert_eq!(map, vec![0, 1, 3, 6, 6, 10, 11]);
}
