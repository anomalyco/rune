use rune_core::tok::{Family, TextStyle};

use crate::{FontConfig, PositionedItem, TextSystem};

const GEIST_WOFF2: &[u8] = include_bytes!("../../../../site/public/fonts/geist.woff2");
const GEIST_MONO_WOFF2: &[u8] = include_bytes!("../../../../site/public/fonts/geist-mono.woff2");

#[test]
fn woff2_fonts_register_and_shape_in_text_system_and_font_config() {
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .bundled_fonts(false)
            .fonts(&[GEIST_WOFF2])
            .families("Geist", "Geist Mono"),
    );
    assert_eq!(ts.resolved_family(Family::Sans).as_deref(), Some("Geist"));
    let layout = ts.layout_rich("Hello WOFF2 12345", &[], TextStyle::new(15.0, 500.0), 1.0, None);
    assert!(layout.full_width() > 50.0);
    for line in layout.lines() {
        for item in line.items() {
            if let PositionedItem::GlyphRun(run) = item {
                assert!(run.glyphs().all(|g| g.id != 0), "expected zero .notdef glyphs from Geist WOFF2");
            }
        }
    }

    // Dynamic `add_font_bytes` accepts WOFF2 and makes the new family selectable immediately.
    let added = ts.add_font_bytes(GEIST_MONO_WOFF2);
    assert_eq!(added, vec!["Geist Mono"]);
    assert_eq!(ts.resolved_family(Family::Mono).as_deref(), Some("Geist Mono"));

    // Corrupt WOFF2 bytes are cleanly rejected without panicking or registering anything.
    assert!(ts.add_font_bytes(&b"wOF2corrupt_truncated"[..]).is_empty());
}
