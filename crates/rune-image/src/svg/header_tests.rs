#![forbid(unsafe_code)]

use std::borrow::Cow;

use super::{MAX_SVG_SIDE, prepare_for_browser, probe_dimensions, raster_target};
use crate::ImageLimits;

fn make_svgz(svg: &[u8]) -> Vec<u8> {
    let crc = !svg.iter().fold(!0u32, |c, &b| {
        (0..8).fold(c ^ u32::from(b), |c, _| {
            (c >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1))
        })
    });
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff, 1];
    out.extend_from_slice(&(svg.len() as u16).to_le_bytes());
    out.extend_from_slice(&(!(svg.len() as u16)).to_le_bytes());
    out.extend_from_slice(svg);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(svg.len() as u32).to_le_bytes());
    out
}

#[test]
fn probes_width_height_viewbox_units_and_svgz() {
    let basic = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="#2060a0"/></svg>"##;
    // Exact 1:1 target borrows zero-copy.
    let exact = prepare_for_browser(basic, 16, ImageLimits::new()).expect("exact svg");
    assert_eq!(exact.intrinsic, [16.0, 8.0]);
    assert_eq!((exact.target_width, exact.target_height), (16, 8));
    assert!(
        matches!(exact.svg_bytes, Cow::Borrowed(_)),
        "exact-size SVG with xmlns borrows zero-copy"
    );

    // 2x default target rewrites root width/height and synthesizes viewBox so browsers rasterize
    // crisp vectors at 32x16 instead of upscaling a 16x8 bitmap.
    let prep = prepare_for_browser(basic, 0, ImageLimits::new()).expect("valid svg");
    assert_eq!(prep.intrinsic, [16.0, 8.0]);
    assert_eq!((prep.target_width, prep.target_height), (32, 16));
    let prep_text = std::str::from_utf8(&prep.svg_bytes).unwrap();
    assert!(prep_text.contains(r#"width="32""#), "{prep_text}");
    assert!(prep_text.contains(r#"height="16""#), "{prep_text}");
    assert!(prep_text.contains(r#"viewBox="0 0 16 8""#), "{prep_text}");
    assert_eq!(probe_dimensions(basic, ImageLimits::new()), Ok((32, 16)));

    let scaled = prepare_for_browser(basic, 64, ImageLimits::new()).expect("scaled svg");
    assert_eq!(scaled.intrinsic, [16.0, 8.0]);
    assert_eq!((scaled.target_width, scaled.target_height), (64, 32));
    let scaled_text = std::str::from_utf8(&scaled.svg_bytes).unwrap();
    assert!(scaled_text.contains(r#"width="64""#), "{scaled_text}");
    assert!(scaled_text.contains(r#"height="32""#), "{scaled_text}");
    assert!(
        scaled_text.contains(r#"viewBox="0 0 16 8""#),
        "{scaled_text}"
    );

    // Huge root dimensions clamp to target size with synthesized viewBox so browser <img> never OOMs.
    let huge = br##"<svg xmlns="http://www.w3.org/2000/svg" width="50000" height="50000"><rect width="50000" height="50000" fill="#2060a0"/></svg>"##;
    let prep_huge = prepare_for_browser(huge, 64, ImageLimits::new()).expect("huge svg");
    assert_eq!(prep_huge.intrinsic, [50000.0, 50000.0]);
    assert_eq!((prep_huge.target_width, prep_huge.target_height), (64, 64));
    let huge_text = std::str::from_utf8(&prep_huge.svg_bytes).unwrap();
    assert!(huge_text.contains(r#"width="64""#), "{huge_text}");
    assert!(huge_text.contains(r#"height="64""#), "{huge_text}");
    assert!(
        huge_text.contains(r#"viewBox="0 0 50000 50000""#),
        "{huge_text}"
    );

    let wide = br##"<svg xmlns="http://www.w3.org/2000/svg" width="5000" height="1"><rect width="5000" height="1" fill="#2060a0"/></svg>"##;
    let prep_wide = prepare_for_browser(wide, 0, ImageLimits::new()).expect("wide svg");
    assert_eq!(prep_wide.intrinsic, [5000.0, 1.0]);
    assert_eq!(
        (prep_wide.target_width, prep_wide.target_height),
        (MAX_SVG_SIDE, 1)
    );

    let frac = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16.5 8.25"><rect width="16.5" height="8.25"/></svg>"##;
    let prep_frac = prepare_for_browser(frac, 0, ImageLimits::new()).expect("fractional viewBox");
    assert_eq!(prep_frac.intrinsic, [16.5, 8.25]);
    assert_eq!((prep_frac.target_width, prep_frac.target_height), (33, 17));
    let rewritten = std::str::from_utf8(&prep_frac.svg_bytes).unwrap();
    assert!(rewritten.contains(r#"width="33""#), "rewritten={rewritten}");
    assert!(
        rewritten.contains(r#"height="17""#),
        "rewritten={rewritten}"
    );

    let units = br##"<svg xmlns="http://www.w3.org/2000/svg" width="1in" height="36pt"/>"##;
    let prep_units = prepare_for_browser(units, 0, ImageLimits::new()).expect("CSS units");
    assert!((prep_units.intrinsic[0] - 96.0).abs() < 1e-3);
    assert!((prep_units.intrinsic[1] - 48.0).abs() < 1e-3);
    assert_eq!(
        (prep_units.target_width, prep_units.target_height),
        (192, 96)
    );

    let svgz = make_svgz(basic);
    let prep_gz = prepare_for_browser(&svgz, 16, ImageLimits::new()).expect("svgz");
    assert_eq!(prep_gz.intrinsic, [16.0, 8.0]);
    assert_eq!((prep_gz.target_width, prep_gz.target_height), (16, 8));
    assert_eq!(prep_gz.svg_bytes.as_ref(), basic);
    assert_eq!(probe_dimensions(&svgz, ImageLimits::new()), Ok((32, 16)));
}

#[test]
fn normalizes_missing_xmlns_percentage_sizes_and_single_axis_aspect() {
    let bare = br##"<svg viewBox="0 0 16 8"><rect width="16" height="8" fill="#f00"/></svg>"##;
    let prep = prepare_for_browser(bare, 48, ImageLimits::new()).expect("bare svg");
    let text = std::str::from_utf8(&prep.svg_bytes).unwrap();
    assert!(
        text.contains(r#"xmlns="http://www.w3.org/2000/svg""#),
        "{text}"
    );
    assert!(text.contains(r#"width="48""#), "{text}");
    assert!(text.contains(r#"height="24""#), "{text}");

    let pct = br##"<svg xmlns="http://www.w3.org/2000/svg" width="100%" height="100%" viewBox="0 0 20 10"><rect width="20" height="10"/></svg>"##;
    let prep_pct = prepare_for_browser(pct, 60, ImageLimits::new()).expect("percentage svg");
    assert_eq!(prep_pct.intrinsic, [20.0, 10.0]);
    assert_eq!((prep_pct.target_width, prep_pct.target_height), (60, 30));
    let pct_text = std::str::from_utf8(&prep_pct.svg_bytes).unwrap();
    assert!(
        !pct_text.contains("100%"),
        "percentage width/height must be replaced: {pct_text}"
    );
    assert!(pct_text.contains(r#"width="60""#), "{pct_text}");
    assert!(pct_text.contains(r#"height="30""#), "{pct_text}");

    // Non-100% percentage scales viewBox dimensions proportionally (matching resvg).
    let half_pct = br##"<svg xmlns="http://www.w3.org/2000/svg" width="50%" height="100%" viewBox="0 0 100 80"><rect width="100" height="80"/></svg>"##;
    let prep_half = prepare_for_browser(half_pct, 0, ImageLimits::new()).expect("50% width svg");
    assert_eq!(prep_half.intrinsic, [50.0, 80.0]);
    assert_eq!(
        (prep_half.target_width, prep_half.target_height),
        (100, 160)
    );
    let half_text = std::str::from_utf8(&prep_half.svg_bytes).unwrap();
    assert!(half_text.contains(r#"width="100""#), "{half_text}");
    assert!(half_text.contains(r#"height="160""#), "{half_text}");
    assert!(half_text.contains(r#"viewBox="0 0 100 80""#), "{half_text}");

    let single_axis = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" viewBox="0 0 16 8"><rect width="16" height="8"/></svg>"##;
    let prep_single = prepare_for_browser(single_axis, 0, ImageLimits::new()).expect("single axis");
    assert_eq!(prep_single.intrinsic, [16.0, 8.0]);
    assert_eq!(
        (prep_single.target_width, prep_single.target_height),
        (32, 16)
    );
    let single_text = std::str::from_utf8(&prep_single.svg_bytes).unwrap();
    assert!(single_text.contains(r#"width="32""#), "{single_text}");
    assert!(single_text.contains(r#"height="16""#), "{single_text}");
}

#[test]
fn handles_xml_prolog_bom_comments_and_doctype() {
    let prolog = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- lead > comment -->\n<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd\" [<!ENTITY a \"x\">]>\n<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox='-4, -2, 24, 12'/>";
    let prep = prepare_for_browser(prolog.as_bytes(), 48, ImageLimits::new()).expect("prolog svg");
    assert_eq!(prep.intrinsic, [24.0, 12.0]);
    assert_eq!((prep.target_width, prep.target_height), (48, 24));
    let out = std::str::from_utf8(&prep.svg_bytes).unwrap();
    assert!(out.ends_with(r#" width="48" height="24"/>"#), "{out}");
}

#[test]
fn rejects_malformed_non_svg_invalid_viewbox_and_over_budget() {
    for bad in [
        b"" as &[u8],
        b"<svg",
        b"<svg width=\"16\"",
        b"<html><body>hi</body></html>",
        b"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 0 16\"/>",
        b"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 -4 16\"/>",
        b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"0\" height=\"8\"/>",
        b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"-8\" height=\"8\"/>",
        b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"bogus\" height=\"8\"/>",
        b"<!-- unclosed",
        b"<?xml version=\"1.0\"",
        b"<!DOCTYPE svg [<!ENTITY x \"unclosed",
        &[0xff, 0xfe, 0xfd],
        &[0x1f, 0x8b, 0x00, 0x00],
    ] {
        assert!(
            prepare_for_browser(bad, 16, ImageLimits::new()).is_err(),
            "expected error for {:?}",
            String::from_utf8_lossy(bad),
        );
    }

    let tight = ImageLimits::new().with_max_side(16);
    assert!(
        raster_target([16.0, 8.0], 0, tight).is_err(),
        "2x of 16 is 32 > 16"
    );
    assert_eq!(raster_target([16.0, 8.0], 16, tight), Ok((16, 8)));
}
