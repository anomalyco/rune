#![cfg(all(
    feature = "svg-text",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]

use std::sync::{Arc, Mutex, MutexGuard};

use rune_image::{
    Image, ImageCache, ImageId, SurfaceFit, SvgRasterOptions, svg_rgba_cover, svg_rgba_with_options,
};

static SVG_FONTS_TEST_LOCK: Mutex<()> = Mutex::new(());

struct DefaultSvgFontsGuard(MutexGuard<'static, ()>);

impl DefaultSvgFontsGuard {
    fn lock() -> Self {
        let guard = SVG_FONTS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ImageCache::set_default_svg_fonts(&SvgRasterOptions::new(0))
            .expect("clear default SVG fonts before test");
        Self(guard)
    }
}

impl Drop for DefaultSvgFontsGuard {
    fn drop(&mut self) {
        let _reset = ImageCache::set_default_svg_fonts(&SvgRasterOptions::new(0));
    }
}

const TEXT_SVG: &[u8] =
    br##"<svg xmlns="http://www.w3.org/2000/svg" width="96" height="48" viewBox="0 0 96 48">
    <text x="6" y="36" font-family="Arial, sans-serif" font-size="32" fill="#ff0000">Hi</text>
</svg>"##;

fn load_repo_font(name: &str) -> Option<Vec<u8>> {
    let path = format!(
        "{}/../rune-text-fonts/assets/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(path).ok()
}

fn new_cache() -> ImageCache {
    ImageCache::new(Arc::new(|| {}))
}

fn count_non_transparent(rgba: &[u8]) -> usize {
    rgba.chunks_exact(4).filter(|px| px[3] > 0).count()
}

fn wait_rgba(img: &Image) -> Vec<u8> {
    img.wait().expect("image decode should succeed");
    let (_, _, rgba) = img.pixels().to_rgba().expect("decoded image pixels");
    rgba
}

#[test]
fn default_is_unset_and_renders_zero_text_pixels() {
    let _guard = DefaultSvgFontsGuard::lock();
    let cache = new_cache();

    for img in [
        cache.svg(TEXT_SVG, 96.0, 1.0),
        cache.load(TEXT_SVG),
        cache.load_scaled(TEXT_SVG, 96.0, 1.0),
        cache.load_resized(TEXT_SVG, [96.0, 48.0], 1.0, SurfaceFit::Fit),
    ] {
        assert_eq!(
            count_non_transparent(&wait_rgba(&img)),
            0,
            "host OS fonts must never leak into ImageCache SVG decoding"
        );
    }
    let cover = svg_rgba_cover(TEXT_SVG, 64).expect("svg_rgba_cover without fonts");
    assert_eq!(count_non_transparent(&cover), 0);
}

#[test]
fn set_default_svg_fonts_renders_text_and_separates_cache_keys() {
    let _guard = DefaultSvgFontsGuard::lock();
    let Some(inter) = load_repo_font("Inter-Regular.ttf") else {
        return;
    };
    let cache = new_cache();
    let key: ImageId = [0x42u8; 32];
    let tmp_path =
        std::env::temp_dir().join(format!("rune-svg-cache-fonts-{}.svg", std::process::id()));
    std::fs::write(&tmp_path, TEXT_SVG).expect("write temp svg");

    // Keep prior handles alive across set_default_svg_fonts to verify cache-key separation.
    let before_svg = cache.svg(TEXT_SVG, 96.0, 1.0);
    let before_load = cache.load(TEXT_SVG);
    let before_keyed = cache.load_keyed(key, TEXT_SVG);
    let before_resized = cache.load_resized(TEXT_SVG, [96.0, 48.0], 1.0, SurfaceFit::Fit);
    let before_file = cache.file(&tmp_path, 96.0, 1.0);
    let png_before_id = cache.load(b"\x89PNG\r\n\x1a\n".as_slice()).id();

    for img in [
        &before_svg,
        &before_load,
        &before_keyed,
        &before_resized,
        &before_file,
    ] {
        assert_eq!(count_non_transparent(&wait_rgba(img)), 0);
    }

    let opts = SvgRasterOptions::new(0)
        .font_bytes(inter)
        .fallback_family("Inter");
    ImageCache::set_default_svg_fonts(&opts).expect("register default SVG fonts");

    assert_eq!(
        cache.load(b"\x89PNG\r\n\x1a\n".as_slice()).id(),
        png_before_id,
        "non-SVG load() keys must stay unchanged when SVG fonts change"
    );

    let after_svg = cache.svg(TEXT_SVG, 96.0, 1.0);
    let after_load = cache.load(TEXT_SVG);
    let after_keyed = cache.load_keyed(key, TEXT_SVG);
    let after_resized = cache.load_resized(TEXT_SVG, [96.0, 48.0], 1.0, SurfaceFit::Fit);
    let after_file = cache.file(&tmp_path, 96.0, 1.0);

    for (label, before, after) in [
        ("svg", &before_svg, &after_svg),
        ("load", &before_load, &after_load),
        ("load_keyed", &before_keyed, &after_keyed),
        ("load_resized", &before_resized, &after_resized),
        ("file", &before_file, &after_file),
    ] {
        assert_ne!(
            before.id(),
            after.id(),
            "{label}: cache key must change after registering default SVG fonts"
        );
        let ink = count_non_transparent(&wait_rgba(after));
        assert!(ink > 0, "{label}: expected rendered text ink, got {ink}");
    }
    let _removed = std::fs::remove_file(&tmp_path);

    // fetch_keyed continues to share the exact ImageId with load_keyed.
    let fetched = cache.fetch_keyed(key, |_| Ok(Arc::from(TEXT_SVG)));
    assert_eq!(fetched.id(), after_keyed.id());

    let cover = svg_rgba_cover(TEXT_SVG, 64).expect("svg_rgba_cover with fonts");
    assert!(count_non_transparent(&cover) > 0);
}

#[test]
fn svg_rgba_with_options_stays_isolated_from_default_fonts() {
    let _guard = DefaultSvgFontsGuard::lock();
    let Some(inter) = load_repo_font("Inter-Regular.ttf") else {
        return;
    };
    let opts = SvgRasterOptions::new(0)
        .font_bytes(inter)
        .fallback_family("Inter");
    ImageCache::set_default_svg_fonts(&opts).expect("register default SVG fonts");

    // Warm COMPILED_SVG_CACHE with the active default font set first.
    let cache = new_cache();
    let warm = cache.svg(TEXT_SVG, 96.0, 1.0);
    assert!(count_non_transparent(&wait_rgba(&warm)) > 0);

    let (_, _, iso_empty) =
        svg_rgba_with_options(TEXT_SVG, &SvgRasterOptions::new(96)).expect("isolated empty");
    assert_eq!(
        count_non_transparent(&iso_empty),
        0,
        "svg_rgba_with_options with empty options must ignore global default fonts"
    );

    let (_, _, iso_fb) = svg_rgba_with_options(
        TEXT_SVG,
        &SvgRasterOptions::new(96).fallback_family("Inter"),
    )
    .expect("isolated fallback-only");
    assert_eq!(count_non_transparent(&iso_fb), 0);
}

#[test]
fn if_unset_preserves_explicit_fonts_and_seed_skips_invalid() {
    let _guard = DefaultSvgFontsGuard::lock();
    let Some(inter_vec) = load_repo_font("Inter-Regular.ttf") else {
        return;
    };
    let Some(mono_vec) = load_repo_font("IBMPlexMono-Regular.ttf") else {
        return;
    };
    let inter: &'static [u8] = Box::leak(inter_vec.into_boxed_slice());
    let mono: &'static [u8] = Box::leak(mono_vec.into_boxed_slice());

    let inter_opts = SvgRasterOptions::new(0)
        .font_bytes(inter)
        .fallback_family("Inter");
    let mono_opts = SvgRasterOptions::new(0)
        .font_bytes(mono)
        .fallback_family("IBM Plex Mono");

    let cache = new_cache();
    let unset_id = cache.svg(TEXT_SVG, 96.0, 1.0).id();

    ImageCache::set_default_svg_fonts(&inter_opts).expect("set Inter");
    let inter_id = cache.svg(TEXT_SVG, 96.0, 1.0).id();

    assert!(
        !ImageCache::set_default_svg_fonts_if_unset(&mono_opts).expect("if_unset succeeds"),
        "if_unset must not overwrite explicit registration"
    );
    assert!(
        !ImageCache::seed_default_svg_fonts_if_unset(&[mono], "IBM Plex Mono"),
        "seed_if_unset must not overwrite explicit registration"
    );
    assert_eq!(cache.svg(TEXT_SVG, 96.0, 1.0).id(), inter_id);

    // Clear: empty-only slices are rejected without installing a pending seed.
    ImageCache::set_default_svg_fonts(&SvgRasterOptions::new(0)).expect("clear");
    assert!(!ImageCache::seed_default_svg_fonts_if_unset(&[], "Inter"));
    assert!(!ImageCache::seed_default_svg_fonts_if_unset(&[b""], "Inter"));

    // Non-empty slices are queued lazily without reading or validating bytes yet, so `if_unset`
    // callers do not overwrite a pending seed before first read.
    assert!(ImageCache::seed_default_svg_fonts_if_unset(
        &[b"not-a-font", b""],
        "Inter"
    ));
    assert!(
        !ImageCache::seed_default_svg_fonts_if_unset(&[inter], "Inter"),
        "seed_if_unset must not overwrite a pending seed"
    );
    assert!(
        !ImageCache::set_default_svg_fonts_if_unset(&inter_opts).expect("if_unset succeeds"),
        "set_if_unset must not overwrite a pending seed"
    );

    // An explicit set_default_svg_fonts replaces a pending seed before materialization.
    ImageCache::set_default_svg_fonts(&inter_opts).expect("override pending");
    assert_eq!(cache.svg(TEXT_SVG, 96.0, 1.0).id(), inter_id);

    // An all-invalid pending seed resolves to None on first read and resets back to unset.
    ImageCache::set_default_svg_fonts(&SvgRasterOptions::new(0)).expect("clear");
    assert!(ImageCache::seed_default_svg_fonts_if_unset(
        &[b"not-a-font", b""],
        "Inter"
    ));
    let invalid_seed_img = cache.svg(TEXT_SVG, 96.0, 1.0);
    assert_eq!(invalid_seed_img.id(), unset_id);
    assert_eq!(count_non_transparent(&wait_rgba(&invalid_seed_img)), 0);

    // Once collapsed back to unset, seeding mixed invalid + valid slices succeeds lazily and
    // matches the cache key produced by eager set_default_svg_fonts.
    assert!(ImageCache::seed_default_svg_fonts_if_unset(
        &[b"not-a-font", b"", inter],
        "Inter"
    ));
    let seeded_img = cache.svg(TEXT_SVG, 96.0, 1.0);
    assert_eq!(seeded_img.id(), inter_id);
    assert!(count_non_transparent(&wait_rgba(&seeded_img)) > 0);
    assert!(
        !ImageCache::seed_default_svg_fonts_if_unset(&[mono], "IBM Plex Mono"),
        "seed_if_unset must not overwrite a resolved seed"
    );
}

#[test]
fn reset_clears_invalid_preserves_and_switching_changes_output() {
    let _guard = DefaultSvgFontsGuard::lock();
    let Some(inter) = load_repo_font("Inter-Regular.ttf") else {
        return;
    };
    let Some(mono) = load_repo_font("IBMPlexMono-Regular.ttf") else {
        return;
    };
    let cache = new_cache();

    ImageCache::set_default_svg_fonts(
        &SvgRasterOptions::new(0)
            .font_bytes(inter)
            .fallback_family("Inter"),
    )
    .expect("set Inter");
    let img_inter = cache.svg(TEXT_SVG, 96.0, 1.0);
    let rgba_inter = wait_rgba(&img_inter);
    assert!(count_non_transparent(&rgba_inter) > 0);

    // Invalid registration returns Err and leaves the previous font set active.
    assert!(
        ImageCache::set_default_svg_fonts(&SvgRasterOptions::new(0).font_bytes(&b"corrupt"[..]))
            .is_err()
    );
    assert_eq!(cache.svg(TEXT_SVG, 96.0, 1.0).id(), img_inter.id());

    // Switching fonts updates both cache key and raster output.
    ImageCache::set_default_svg_fonts(
        &SvgRasterOptions::new(0)
            .font_bytes(mono)
            .fallback_family("IBM Plex Mono"),
    )
    .expect("set Mono");
    let img_mono = cache.svg(TEXT_SVG, 96.0, 1.0);
    let rgba_mono = wait_rgba(&img_mono);
    assert_ne!(img_inter.id(), img_mono.id());
    assert!(count_non_transparent(&rgba_mono) > 0);
    assert_ne!(rgba_inter, rgba_mono);

    // Empty options reset back to None.
    ImageCache::set_default_svg_fonts(&SvgRasterOptions::new(0)).expect("clear");
    let img_cleared = cache.svg(TEXT_SVG, 96.0, 1.0);
    assert_ne!(img_cleared.id(), img_mono.id());
    assert_eq!(count_non_transparent(&wait_rgba(&img_cleared)), 0);
}

#[test]
fn inflight_fetch_uses_snapshot_captured_at_key_derivation() {
    let _guard = DefaultSvgFontsGuard::lock();
    let Some(inter) = load_repo_font("Inter-Regular.ttf") else {
        return;
    };
    let Some(mono) = load_repo_font("IBMPlexMono-Regular.ttf") else {
        return;
    };
    let cache = new_cache();
    let key: ImageId = [0x99u8; 32];

    // Capture expected unscaled outputs for Inter and IBM Plex Mono separately.
    ImageCache::set_default_svg_fonts(
        &SvgRasterOptions::new(0)
            .font_bytes(inter.clone())
            .fallback_family("Inter"),
    )
    .expect("set Inter");
    let expected_inter = wait_rgba(&cache.load(TEXT_SVG));
    assert!(count_non_transparent(&expected_inter) > 0);

    ImageCache::set_default_svg_fonts(
        &SvgRasterOptions::new(0)
            .font_bytes(mono.clone())
            .fallback_family("IBM Plex Mono"),
    )
    .expect("set Mono");
    let expected_mono = wait_rgba(&cache.load(TEXT_SVG));
    assert_ne!(expected_inter, expected_mono);

    // Queue fetch_keyed while Inter is active; switch global default to Mono while blocked.
    ImageCache::set_default_svg_fonts(
        &SvgRasterOptions::new(0)
            .font_bytes(inter)
            .fallback_family("Inter"),
    )
    .expect("restore Inter");
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let inflight = cache.fetch_keyed(key, move |_| {
        started_tx.send(()).expect("signal fetch started");
        release_rx.recv().expect("wait for release");
        Ok(Arc::from(TEXT_SVG))
    });
    started_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("fetch worker entered closure");

    ImageCache::set_default_svg_fonts(
        &SvgRasterOptions::new(0)
            .font_bytes(mono)
            .fallback_family("IBM Plex Mono"),
    )
    .expect("switch global default to Mono mid-flight");
    release_tx.send(()).expect("release fetch");

    assert_eq!(
        wait_rgba(&inflight),
        expected_inter,
        "in-flight entry must render with the Inter snapshot captured when its ImageId was derived"
    );

    // Also verify switching global default to None mid-flight does not clear an in-flight entry.
    let key_clear: ImageId = [0x9Au8; 32];
    let (started_tx2, started_rx2) = std::sync::mpsc::channel();
    let (release_tx2, release_rx2) = std::sync::mpsc::channel();
    let inflight_mono = cache.fetch_keyed(key_clear, move |_| {
        started_tx2.send(()).expect("signal second fetch started");
        release_rx2.recv().expect("wait for second release");
        Ok(Arc::from(TEXT_SVG))
    });
    started_rx2
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("second fetch worker entered closure");
    ImageCache::set_default_svg_fonts(&SvgRasterOptions::new(0)).expect("clear global default");
    release_tx2.send(()).expect("release second fetch");
    assert_eq!(wait_rgba(&inflight_mono), expected_mono);
}

#[test]
fn icon_cache_keys_separate_when_default_svg_fonts_change() {
    let _guard = DefaultSvgFontsGuard::lock();
    let Some(inter) = load_repo_font("Inter-Regular.ttf") else {
        return;
    };
    let cache = new_cache();
    let app_before = cache
        .app_icon_scaled("rune-nonexistent-app.desktop", 32.0, 1.0)
        .id();
    let themed_before = cache
        .themed_icon(&["rune-nonexistent-icon"], Some("hicolor"), 32.0, 1.0)
        .id();

    ImageCache::set_default_svg_fonts(
        &SvgRasterOptions::new(0)
            .font_bytes(inter)
            .fallback_family("Inter"),
    )
    .expect("set Inter");
    let app_after = cache
        .app_icon_scaled("rune-nonexistent-app.desktop", 32.0, 1.0)
        .id();
    let themed_after = cache
        .themed_icon(&["rune-nonexistent-icon"], Some("hicolor"), 32.0, 1.0)
        .id();
    assert_ne!(app_before, app_after);
    assert_ne!(themed_before, themed_after);
}
