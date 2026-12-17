use crate::Atlas;
use crate::raster::windows::direct_write::*;
use rune_font::FontRef;

#[test]
fn idle_rest_preserves_warm_faces_up_to_soft_cap_and_retires_above_cap() {
    let mut text = crate::TextSystem::default();
    text.set_font_smoothing(crate::FontSmoothing::DirectWrite);
    text.set_glyph_inks(rune_core::color::Color::WHITE, &[]);
    let style = crate::TextStyle::new(16.0, 400.0);
    let layout = text.layout_rich("Hello DirectWrite", &[], style, 1.0, None);
    let mut quads = Vec::new();
    text.glyphs_in_band(&layout, [0.0, 0.0], 1.0, false, 0.0..100.0, &mut quads);
    assert!(!quads.is_empty());

    let (initial_faces, initial_sources) = text.raster.windows.direct_write_cached_counts();
    let initial_files = text.raster.windows.direct_write_loader_file_count();
    assert!(initial_faces > 0 && initial_faces <= SOFT_TRIM_MAX_FACES);
    assert!(initial_sources > 0 && initial_sources <= SOFT_TRIM_MAX_FACES);
    assert!(initial_files > 0);

    // Both active soft trim (`trim_unused`) and idle `rest()` preserve warm COM faces/sources
    // and the registered loader while within `SOFT_TRIM_MAX_FACES` (64).
    text.trim_unused();
    assert_eq!(text.raster.windows.direct_write_cached_counts(), (initial_faces, initial_sources));
    assert_eq!(text.raster.windows.direct_write_loader_file_count(), initial_files);

    text.rest();
    assert_eq!(
        text.raster.windows.direct_write_cached_counts(),
        (initial_faces, initial_sources),
        "idle rest must preserve warm DirectWrite faces/sources within SOFT_TRIM_MAX_FACES",
    );
    assert_eq!(
        text.raster.windows.direct_write_loader_file_count(),
        initial_files,
        "idle rest must keep the DirectWrite in-memory loader warm within SOFT_TRIM_MAX_FACES",
    );

    // Exceeding `SOFT_TRIM_MAX_FACES` (64) retires faces, sources, and loader on idle rest too.
    text.raster.windows.direct_write_insert_dummy_faces_for_test(SOFT_TRIM_MAX_FACES + 1);
    assert!(text.raster.windows.direct_write_cached_counts().0 > SOFT_TRIM_MAX_FACES);
    text.rest();
    assert_eq!(text.raster.windows.direct_write_cached_counts(), (0, 0));
    assert_eq!(text.raster.windows.direct_write_loader_file_count(), 0);
}

#[test]
fn trim_shrinks_scratch_while_clear_and_drop_release_loader_and_owner_blobs() {
    let Some(mut dw) = DirectWrite::new() else {
        return;
    };
    let mut text = crate::TextSystem::default();
    let style = crate::TextStyle::new(16.0, 400.0);
    let layout = text.layout_rich("Hello DirectWrite", &[], style, 1.0, None);
    let (font_blob, font_index, glyph_id) = layout
        .lines()
        .flat_map(|line| line.items())
        .find_map(|item| match item {
            crate::PositionedItem::GlyphRun(run) => {
                let r = run.run();
                let font = r.font();
                let g = run.glyphs().next()?;
                Some((font.blob.clone(), font.index, g.id as u16))
            }
            _ => None,
        })
        .expect("layout has a glyph run with at least one glyph");
    let font_ref = FontRef::from_index(font_blob.as_ref(), font_index).expect("valid font blob");
    let baseline_refs = font_blob.strong_count();

    let mut atlas = Atlas::new();
    let job = Job {
        font: &font_ref,
        blob: &font_blob,
        key: (1, font_index, 0),
        coords: &[],
        glyph: glyph_id,
        ppem: 16.0,
        phase_x: 0.0,
        shift_y: 0.0,
        skew: 0,
        lum: 0,
        lcd: false,
        bgr: false,
    };
    assert!(dw.rasterize(&mut atlas, &job).is_some());
    assert_eq!(dw.cached_counts(), (1, 1));
    assert_eq!(dw.loader_file_count(), 1);
    assert!(font_blob.strong_count() > baseline_refs);

    // Active trim keeps warm face + loader and caps scratch at 4096 B.
    dw.scratch.reserve(16_384);
    dw.trim(false);
    assert_eq!(dw.cached_counts(), (1, 1));
    assert_eq!(dw.loader_file_count(), 1);
    assert!(dw.scratch.capacity() <= 4096);

    // Idle rest keeps warm face + loader while shrinking scratch to 0 B.
    dw.trim(true);
    assert_eq!(dw.cached_counts(), (1, 1));
    assert_eq!(dw.loader_file_count(), 1);
    assert_eq!(dw.scratch.capacity(), 0);

    // Explicit `clear()` retires the loader and releases every `Owner` blob ref cleanly.
    dw.clear();
    assert_eq!(dw.cached_counts(), (0, 0));
    assert_eq!(dw.loader_file_count(), 0);
    assert_eq!(font_blob.strong_count(), baseline_refs);

    // Lazy reload after `clear()` works, and `Drop` releases the `Owner` blob ref cleanly.
    assert!(dw.rasterize(&mut atlas, &job).is_some());
    assert_eq!(dw.cached_counts(), (1, 1));
    assert_eq!(dw.loader_file_count(), 1);
    assert!(font_blob.strong_count() > baseline_refs);
    drop(dw);
    assert_eq!(font_blob.strong_count(), baseline_refs);
}
