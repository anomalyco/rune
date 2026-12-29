use super::{has_standard_sfnt_outlines, resolve_svg_font_fallback};

fn sfnt_with_tag(tag: &[u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(28);
    out.extend_from_slice(b"\x00\x01\x00\x00");
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&[0u8; 6]);
    out.extend_from_slice(tag);
    out.extend_from_slice(&[0u8; 12]);
    out
}

#[test]
fn has_standard_sfnt_outlines_accepts_vector_tables_and_rejects_hvgl_only() {
    assert!(!has_standard_sfnt_outlines(&[]));
    assert!(!has_standard_sfnt_outlines(b"ttcf"));
    assert!(has_standard_sfnt_outlines(&sfnt_with_tag(b"glyf")));
    assert!(has_standard_sfnt_outlines(&sfnt_with_tag(b"CFF ")));
    assert!(has_standard_sfnt_outlines(&sfnt_with_tag(b"CFF2")));
    assert!(!has_standard_sfnt_outlines(&sfnt_with_tag(b"hvgl")));
    assert!(!has_standard_sfnt_outlines(&sfnt_with_tag(b"sbix")));

    // TTC containing an hvgl-only face followed by a glyf face is accepted.
    let hvgl = sfnt_with_tag(b"hvgl");
    let glyf = sfnt_with_tag(b"glyf");
    let mut ttc = Vec::new();
    ttc.extend_from_slice(b"ttcf");
    ttc.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    ttc.extend_from_slice(&2u32.to_be_bytes());
    let off0 = 20u32;
    let off1 = off0 + hvgl.len() as u32;
    ttc.extend_from_slice(&off0.to_be_bytes());
    ttc.extend_from_slice(&off1.to_be_bytes());
    ttc.extend_from_slice(&hvgl);
    ttc.extend_from_slice(&glyf);
    assert!(has_standard_sfnt_outlines(&ttc));
}

#[test]
fn resolve_svg_font_fallback_returns_empty_for_empty_chars() {
    assert!(resolve_svg_font_fallback(&[], "sans-serif").is_empty());
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn resolve_svg_font_fallback_finds_outline_cjk_font_on_desktop() {
    use crate::text::fonts::system_fonts;
    if !system_fonts::system_fonts_enabled() {
        return;
    }
    let chars = ['中', '文'];
    if system_fonts::fallback_family_files(&chars, None).is_empty() {
        return;
    }
    let blobs = resolve_svg_font_fallback(
        &chars,
        "'Microsoft YaHei','PingFang SC','Noto Sans CJK SC',sans-serif",
    );
    assert!(!blobs.is_empty(), "expected an outline-bearing CJK fallback font");
    assert!(blobs.iter().all(|b| has_standard_sfnt_outlines(b.as_ref().as_ref())));
}
