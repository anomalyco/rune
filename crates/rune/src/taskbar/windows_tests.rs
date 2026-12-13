use super::{DISC, OverlayBadgeKind, overlay_payload, rasterize_badge_bgra};
use crate::taskbar::{AppBadge, Taskbar};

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
