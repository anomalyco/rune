use super::{
    BADGE_GLYPH_SUPERSAMPLE, DISC, OverlayBadgeKind, center_glyph_coverage, overlay_payload,
    rasterize_badge_bgra, rasterize_badge_bgra_styled, rasterize_overlay_icon_bgra,
};
use crate::taskbar::{AppBadge, Taskbar, TaskbarBadgeStyle, TaskbarIcon, TaskbarIconError};
use rune::Color;

fn px(buf: &[u8], size: usize, x: usize, y: usize) -> [u8; 4] {
    let idx = (y * size + x) * 4;
    [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
}

#[test]
fn overlay_badge_kind_normalizes_counts_and_dot() {
    assert_eq!(OverlayBadgeKind::from_badge(AppBadge::Count(0)), None);
    assert_eq!(OverlayBadgeKind::from_badge(AppBadge::Dot), Some(OverlayBadgeKind::Dot));
    assert_eq!(OverlayBadgeKind::Dot.label_utf16(), None);

    for n in 1..=9u32 {
        let kind = OverlayBadgeKind::from_badge(AppBadge::Count(n));
        assert_eq!(kind, Some(OverlayBadgeKind::Count(n as u8)));
        assert_eq!(
            kind.unwrap().label_utf16(),
            Some(([b'0' as u16 + n as u16, 0], 1))
        );
    }

    for n in [10u32, 11, 99, u32::MAX] {
        let kind = OverlayBadgeKind::from_badge(AppBadge::Count(n));
        assert_eq!(kind, Some(OverlayBadgeKind::Count(10)));
        assert_eq!(
            kind.unwrap().label_utf16(),
            Some(([b'9' as u16, b'+' as u16], 2))
        );
    }
}

#[test]
fn overlay_payload_preserves_dot_and_count_accessibility_descriptions() {
    assert_eq!(overlay_payload(&Taskbar::default()), (None, ""));
    assert_eq!(overlay_payload(&Taskbar::new().badge(0, "ignored")), (None, ""));
    assert_eq!(
        overlay_payload(&Taskbar::new().badge(3, "3 unread mentions")),
        (Some(OverlayBadgeKind::Count(3)), "3 unread mentions")
    );
    assert_eq!(
        overlay_payload(&Taskbar::new().dot("Unread messages")),
        (Some(OverlayBadgeKind::Dot), "Unread messages")
    );
    // An empty description on a dot still renders the dot overlay.
    assert_eq!(
        overlay_payload(&Taskbar::new().dot("")),
        (Some(OverlayBadgeKind::Dot), "")
    );
}

#[test]
fn rasterize_dot_disc_produces_symmetric_antialiased_red_disc() {
    for size in [16usize, 24, 32] {
        let mut buf = vec![0u8; size * size * 4];
        rasterize_badge_bgra(size, None, &mut buf);

        // Corners lie outside the disc and remain fully transparent.
        assert_eq!(px(&buf, size, 0, 0), [0, 0, 0, 0]);
        assert_eq!(px(&buf, size, size - 1, 0), [0, 0, 0, 0]);
        assert_eq!(px(&buf, size, 0, size - 1), [0, 0, 0, 0]);
        assert_eq!(px(&buf, size, size - 1, size - 1), [0, 0, 0, 0]);

        // Center is opaque Windows 11 critical red in BGRA order with no white glyph pixels.
        let center = px(&buf, size, size / 2, size / 2);
        assert_eq!(center, [DISC[2], DISC[1], DISC[0], 255]);

        let mut has_aa_edge = false;
        for y in 0..size {
            for x in 0..size {
                let p = px(&buf, size, x, y);
                let [b, g, r, a] = p;
                assert!(b <= a && g <= a && r <= a, "premultiplied invariant at ({x},{y}): {p:?}");
                assert!(b <= DISC[2] && g <= DISC[1] && r <= DISC[0], "no white glyph tint: {p:?}");
                if a > 0 && a < 255 {
                    has_aa_edge = true;
                }
                // 4-way disc symmetry.
                assert_eq!(p, px(&buf, size, size - 1 - x, y));
                assert_eq!(p, px(&buf, size, x, size - 1 - y));
                assert_eq!(p, px(&buf, size, size - 1 - x, size - 1 - y));
            }
        }
        assert!(has_aa_edge, "expected anti-aliased edge pixels at size={size}");
    }
}

#[test]
fn rasterize_count_disc_composites_white_glyph_coverage_over_red_disc() {
    let size = 16usize;
    let mut coverage = vec![0u8; size * size];
    let center_idx = (size / 2) * size + (size / 2);
    let half_idx = (size / 2) * size + (size / 2 - 1);
    // Full glyph coverage at center, half coverage beside it, and full coverage in a transparent corner.
    coverage[center_idx] = 255;
    coverage[half_idx] = 128;
    coverage[0] = 255;

    let mut buf = vec![0u8; size * size * 4];
    rasterize_badge_bgra(size, Some(&coverage), &mut buf);

    // Full glyph coverage on opaque interior becomes pure white.
    assert_eq!(px(&buf, size, size / 2, size / 2), [255, 255, 255, 255]);
    // Uncovered interior stays exact critical red.
    assert_eq!(px(&buf, size, size / 2 + 1, size / 2), [DISC[2], DISC[1], DISC[0], 255]);
    // Half glyph coverage blends halfway from critical red toward white.
    let half = px(&buf, size, size / 2 - 1, size / 2);
    assert_eq!(half[3], 255);
    assert!(half[0] > DISC[2] && half[0] < 255, "blue channel blended: {half:?}");
    assert!(half[1] > DISC[1] && half[1] < 255, "green channel blended: {half:?}");
    assert!(half[2] > DISC[0] && half[2] < 255, "red channel blended: {half:?}");
    // Corner stays clipped to transparent even with full glyph coverage.
    assert_eq!(px(&buf, size, 0, 0), [0, 0, 0, 0]);
}

#[test]
fn center_glyph_coverage_centers_off_center_even_and_odd_ink() {
    let ss = BADGE_GLYPH_SUPERSAMPLE;
    for dst_size in [16usize, 20, 24, 32] {
        let src_size = dst_size * 3;
        // 5×9 logical pixels (odd at 1×, even at 2×) and 6×8 logical pixels, placed far left and
        // too low to mimic Segoe UI's side-bearing and internal-leading bias.
        for (ink_w, ink_h) in [(5 * ss, 9 * ss), (6 * ss, 8 * ss)] {
            let mut src = vec![0u8; src_size * src_size];
            let x0 = 2;
            let y0 = src_size - ink_h - 3;
            for y in y0..y0 + ink_h {
                for x in x0..x0 + ink_w {
                    src[y * src_size + x] = 255;
                }
            }
            let out = center_glyph_coverage(&src, src_size, dst_size, ss);
            assert_eq!(out.len(), dst_size * dst_size);
            // Exact 4-way symmetry in the destination grid, even for odd 1× glyph dimensions.
            for y in 0..dst_size {
                for x in 0..dst_size {
                    assert_eq!(out[y * dst_size + x], out[y * dst_size + (dst_size - 1 - x)]);
                    assert_eq!(out[y * dst_size + x], out[(dst_size - 1 - y) * dst_size + x]);
                }
            }
        }
    }
}

#[test]
fn center_glyph_coverage_handles_empty_fringe_faint_and_oversized_ink() {
    let empty = vec![0u8; 16 * 16];
    assert_eq!(center_glyph_coverage(&empty, 16, 8, 2), vec![0u8; 64]);
    assert_eq!(center_glyph_coverage(&empty, 16, 0, 2), Vec::<u8>::new());
    assert_eq!(center_glyph_coverage(&empty, 16, 8, 0), vec![0u8; 64]);

    // A single faint fringe pixel (< 16) far to the right must not pull a centered 4×4 block left.
    let mut with_fringe = vec![0u8; 24 * 24];
    for y in 2..6 {
        for x in 2..6 {
            with_fringe[y * 24 + x] = 255;
        }
    }
    with_fringe[4 * 24 + 22] = 8;
    let centered = center_glyph_coverage(&with_fringe, 24, 8, 2);
    assert_eq!(centered[3 * 8 + 3], 255);
    assert_eq!(centered[3 * 8 + 4], 255);
    assert_eq!(centered[4 * 8 + 3], 255);
    assert_eq!(centered[4 * 8 + 4], 255);
    assert_eq!(centered[3 * 8 + 2], 0);
    assert_eq!(centered[3 * 8 + 5], 0);

    // An all-faint glyph still falls back to non-zero pixels and centers cleanly.
    let mut faint = vec![0u8; 16 * 16];
    for y in 0..2 {
        for x in 0..2 {
            faint[y * 16 + x] = 10;
        }
    }
    let faint_out = center_glyph_coverage(&faint, 16, 4, 1);
    assert_eq!(faint_out[5], 10);
    assert_eq!(faint_out[6], 10);
    assert_eq!(faint_out[9], 10);
    assert_eq!(faint_out[10], 10);

    // Oversized ink fills the destination without panicking.
    let full = vec![200u8; 32 * 32];
    assert_eq!(center_glyph_coverage(&full, 32, 8, 2), vec![200u8; 64]);
}

#[test]
fn badge_style_defaults_clamping_and_color_conversion() {
    let def = TaskbarBadgeStyle::default();
    assert_eq!(def.fill_srgba(), [DISC[0], DISC[1], DISC[2], 255]);
    assert_eq!(def.text_srgba(), [255, 255, 255, 255]);
    assert_eq!(def.scale_factor(), 1.0);

    let styled = TaskbarBadgeStyle::new()
        .fill(Color::srgb(0x0078D4))
        .text(Color::srgba_u8(16, 32, 48, 200))
        .scale(0.6);
    assert_eq!(styled.fill_srgba(), [0x00, 0x78, 0xD4, 255]);
    assert_eq!(styled.text_srgba(), [16, 32, 48, 200]);
    assert_eq!(styled.scale_factor(), 0.6);

    assert_eq!(TaskbarBadgeStyle::new().scale(f32::NAN), TaskbarBadgeStyle::new().scale(0.0));
    assert_eq!(TaskbarBadgeStyle::new().scale(-0.0), TaskbarBadgeStyle::new().scale(0.0));
    assert_eq!(TaskbarBadgeStyle::new().scale(-2.0).scale_factor(), 0.0);
    assert_eq!(TaskbarBadgeStyle::new().scale(2.5).scale_factor(), 1.0);
}

#[test]
fn rasterize_styled_badge_applies_fill_text_alpha_and_scale() {
    let size = 16usize;
    let style = TaskbarBadgeStyle::new()
        .fill(Color::srgb(0x108040))
        .text(Color::srgb(0x102030))
        .scale(0.5);
    let mut cov = vec![0u8; size * size];
    cov[(size / 2) * size + (size / 2)] = 255;

    let mut buf = vec![0u8; size * size * 4];
    rasterize_badge_bgra_styled(size, Some(&cov), style, &mut buf);

    // At scale 0.5 (radius 4 in a 16×16 slot), the outer ring near x=1 is transparent.
    assert_eq!(px(&buf, size, 1, size / 2), [0, 0, 0, 0]);
    // Center carries the custom text colour in BGRA order; adjacent pixel carries custom fill.
    assert_eq!(px(&buf, size, size / 2, size / 2), [0x30, 0x20, 0x10, 255]);
    assert_eq!(px(&buf, size, size / 2 + 1, size / 2), [0x40, 0x80, 0x10, 255]);

    // Zero scale clears the entire output buffer.
    let mut cleared = vec![99u8; size * size * 4];
    rasterize_badge_bgra_styled(size, Some(&cov), TaskbarBadgeStyle::new().scale(0.0), &mut cleared);
    assert!(cleared.iter().all(|&b| b == 0));

    // Translucent fill preserves the premultiplied invariant.
    let translucent = TaskbarBadgeStyle::new().fill(Color::srgba_u8(200, 100, 50, 128));
    let mut tbuf = vec![0u8; size * size * 4];
    rasterize_badge_bgra_styled(size, None, translucent, &mut tbuf);
    for p in tbuf.chunks_exact(4) {
        assert!(p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3], "not premultiplied: {p:?}");
    }
    assert_eq!(px(&tbuf, size, size / 2, size / 2)[3], 128);
}

#[test]
fn overlay_icon_selects_best_representation_resizes_centers_and_premultiplies() {
    // 16×16 red, 32×32 green, 64×64 blue: target 16 picks red, target 24 picks green (smallest
    // covering), target 96 picks blue (largest fallback).
    let icon = TaskbarIcon::rgba(16, 16, [255, 0, 0, 255].repeat(16 * 16))
        .with_rgba(32, 32, [0, 255, 0, 255].repeat(32 * 32))
        .with_representation(TaskbarIcon::rgba(64, 64, [0, 0, 255, 255].repeat(64 * 64)));
    assert_eq!(icon.representation_count(), 3);

    let mut out16 = vec![0u8; 16 * 16 * 4];
    assert!(rasterize_overlay_icon_bgra(&icon, 16, &mut out16));
    assert_eq!(px(&out16, 16, 8, 8), [0, 0, 255, 255]); // red in BGRA

    let mut out24 = vec![0u8; 24 * 24 * 4];
    assert!(rasterize_overlay_icon_bgra(&icon, 24, &mut out24));
    assert_eq!(px(&out24, 24, 12, 12), [0, 255, 0, 255]); // green in BGRA

    let mut out96 = vec![0u8; 96 * 96 * 4];
    assert!(rasterize_overlay_icon_bgra(&icon, 96, &mut out96));
    assert_eq!(px(&out96, 96, 48, 48), [255, 0, 0, 255]); // blue in BGRA

    // Rectangular 16×8 semi-transparent red icon is centered vertically and premultiplied.
    let wide = TaskbarIcon::rgba(16, 8, [255, 0, 0, 128].repeat(16 * 8));
    let mut out_wide = vec![0u8; 16 * 16 * 4];
    assert!(rasterize_overlay_icon_bgra(&wide, 16, &mut out_wide));
    assert_eq!(px(&out_wide, 16, 8, 0), [0, 0, 0, 0]);
    assert_eq!(px(&out_wide, 16, 8, 15), [0, 0, 0, 0]);
    assert_eq!(px(&out_wide, 16, 8, 8), [0, 0, 128, 128]);

    // Invalid bitmaps are skipped; an icon with only invalid bitmaps returns false.
    let bad = TaskbarIcon::rgba(0, 4, Vec::new()).with_rgba(4, 4, vec![0; 12]);
    assert!(!rasterize_overlay_icon_bgra(&bad, 16, &mut out16));
    let mixed = bad.with_rgba(16, 16, [10, 20, 30, 255].repeat(16 * 16));
    assert!(rasterize_overlay_icon_bgra(&mixed, 16, &mut out16));
    assert_eq!(px(&out16, 16, 0, 0), [30, 20, 10, 255]);
}

#[test]
fn overlay_icon_layers_over_badge_without_clearing_cross_platform_badge() {
    let icon = TaskbarIcon::rgba(4, 4, [255, 255, 255, 255].repeat(16));
    let style = TaskbarBadgeStyle::new().fill(Color::srgb(0x224466)).scale(0.8);
    let tb = Taskbar::new()
        .badge(3, "3 unread")
        .badge_style(style)
        .overlay_icon(icon.clone(), "Custom 3 unread");

    assert_eq!(tb.count(), 3);
    assert_eq!(tb.shown_badge(), Some(AppBadge::Count(3)));
    assert_eq!(tb.badge_description(), "3 unread");
    assert_eq!(tb.shown_badge_style(), style);
    assert_eq!(tb.shown_overlay_icon(), Some(&icon));
    assert_eq!(tb.overlay_icon_description(), "Custom 3 unread");
}

#[cfg(feature = "png")]
#[test]
fn overlay_icon_from_png_and_resized() {
    let rgba = [200u8, 40, 60, 255].repeat(4 * 4);
    let png = rune::encode_png_rgba8(4, 4, &rgba).expect("encode 4x4 PNG");
    let icon = TaskbarIcon::from_png(&png).expect("decode PNG");
    let mut out = vec![0u8; 4 * 4 * 4];
    assert!(rasterize_overlay_icon_bgra(&icon, 4, &mut out));
    assert_eq!(px(&out, 4, 0, 0), [60, 40, 200, 255]);

    let resized = TaskbarIcon::from_png_resized(&png, 16).expect("resize PNG");
    let mut out16 = vec![0u8; 16 * 16 * 4];
    assert!(rasterize_overlay_icon_bgra(&resized, 16, &mut out16));
    assert_eq!(px(&out16, 16, 8, 8), [60, 40, 200, 255]);

    assert!(matches!(TaskbarIcon::from_png(b"not a png"), Err(TaskbarIconError::Invalid(_))));
    assert!(matches!(TaskbarIcon::from_png_resized(&png, 0), Err(TaskbarIconError::Invalid(_))));
    assert!(matches!(TaskbarIcon::from_png_resized(&png, 8193), Err(TaskbarIconError::Invalid(_))));
}

#[cfg(not(feature = "png"))]
#[test]
fn overlay_icon_from_png_unsupported_without_feature() {
    assert_eq!(TaskbarIcon::from_png(b"not a png"), Err(TaskbarIconError::Unsupported));
    assert_eq!(TaskbarIcon::from_png_resized(b"not a png", 16), Err(TaskbarIconError::Unsupported));
}
