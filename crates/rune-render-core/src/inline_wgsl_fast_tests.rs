use crate::{precompiled_check, wgsl_minify};

const CSD_CORNERS_SRC: &str = include_str!("csd_corners.rs");
const PASS_BLIT_SRC: &str = include_str!("pass/blit.rs");
const VARIANT_SRC: &str = include_str!("variant.rs");
const DAMAGED_SRC: &str = include_str!("damaged.rs");
const RETAINED_BLIT_SRC: &str = include_str!("damaged/retained/blit.rs");

const CSD_RAW_MARKER: &str = "Some(\"rounded corners\"),\n                            r#\"";
const CSD_MIN_MARKER: &str = "Some(\"rounded corners\"),\n                            \"";
const CFG_NOT_WASM: &str = "#[cfg(not(target_arch = \"wasm32\"))]";
const CFG_WASM: &str = "#[cfg(target_arch = \"wasm32\")]";

fn assert_minified_parity(name: &str, raw: &str, minified: &str) {
    assert!(
        !minified.bytes().any(|b| matches!(b, b'\\' | b'"' | b'\n' | b'\r')),
        "wasm32 {name} must stay an unescaped single-line string literal"
    );
    assert!(
        !minified.contains("//") && !minified.contains("/*"),
        "wasm32 {name} must not contain WGSL comments"
    );
    assert!(minified.len() < raw.len(), "wasm32 {name} must shrink relative to verbatim");
    assert_eq!(
        minified,
        wgsl_minify::minify(raw),
        "wasm32 {name} drifted from wgsl_minify::minify(verbatim)"
    );
}

fn assert_const_shader_pair(src_raw: &str, vis: &str, name: &str, active: Option<&str>) {
    let src = src_raw.replace("\r\n", "\n");
    let raw_marker = format!("{vis}const {name}: &str = r#\"");
    let min_marker = format!("{vis}const {name}: &str = \"");

    let (head, after_raw) = src
        .split_once(raw_marker.as_str())
        .unwrap_or_else(|| panic!("missing verbatim {name} marker `{raw_marker}`"));
    let expected_not_wasm = format!("{CFG_NOT_WASM}\n");
    assert!(
        head.ends_with(expected_not_wasm.as_str()),
        "verbatim {name} must stay gated on not(wasm32)"
    );
    let (raw, after_close) = after_raw
        .split_once("\"#")
        .unwrap_or_else(|| panic!("unterminated verbatim {name}"));
    let tail = after_close
        .strip_prefix(';')
        .unwrap_or_else(|| panic!("verbatim {name} must end with `\"#;`"));

    let (between, after_min) = tail
        .split_once(min_marker.as_str())
        .unwrap_or_else(|| panic!("missing wasm32 {name} marker after verbatim arm"));
    let expected_wasm = format!("{CFG_WASM}\n");
    assert!(
        between.ends_with(expected_wasm.as_str()),
        "minified {name} must stay gated on wasm32"
    );
    let minified = after_min
        .split_once("\";")
        .unwrap_or_else(|| panic!("unterminated wasm32 {name}"))
        .0;

    assert_minified_parity(name, raw, minified);
    assert_eq!(
        precompiled_check::extract_const(&src, name),
        raw,
        "precompiled_check::extract_const must read verbatim {name}"
    );
    if let Some(value) = active {
        #[cfg(not(target_arch = "wasm32"))]
        assert_eq!(value, raw, "native {name} must match verbatim raw literal");
        #[cfg(target_arch = "wasm32")]
        assert_eq!(value, minified, "wasm32 {name} must match minified literal");
    }
}

#[test]
fn wasm32_inline_const_shaders_match_minified_verbatim() {
    assert_const_shader_pair(
        PASS_BLIT_SRC,
        "pub ",
        "BACKDROP_BLIT_WGSL",
        Some(crate::pass::blit::BACKDROP_BLIT_WGSL),
    );
    assert_const_shader_pair(VARIANT_SRC, "pub ", "DUAL_ENTRY", Some(crate::variant::DUAL_ENTRY));
    assert_const_shader_pair(DAMAGED_SRC, "pub ", "BLIT_WGSL", Some(super::BLIT_WGSL));
    assert_const_shader_pair(RETAINED_BLIT_SRC, "", "CLEAR_WGSL", None);
}

#[test]
fn wasm32_csd_corners_shader_matches_minified_verbatim() {
    let src = CSD_CORNERS_SRC.replace("\r\n", "\n");
    let (head, after_raw) = src
        .split_once(CSD_RAW_MARKER)
        .expect("verbatim rounded corners anchor in csd_corners.rs");
    let raw_call_prefix = format!(
        "                        {CFG_NOT_WASM}\n                        let shader = crate::dxbc::shader_from_wgsl(\n                            device,\n                            "
    );
    assert!(
        head.ends_with(raw_call_prefix.as_str()),
        "verbatim rounded corners shader must stay gated on not(wasm32) at 28-space indent"
    );
    let (raw, after_close) = after_raw
        .split_once("\"#")
        .expect("unterminated verbatim rounded corners shader");
    let tail = after_close
        .strip_prefix(',')
        .expect("verbatim rounded corners shader must end with `\"#,`");

    let (between, after_min) = tail
        .split_once(CSD_MIN_MARKER)
        .expect("wasm32 rounded corners anchor after verbatim arm");
    let min_call_prefix = format!(
        "                        {CFG_WASM}\n                        let shader = crate::dxbc::shader_from_wgsl(\n                            device,\n                            "
    );
    assert!(
        between.ends_with(min_call_prefix.as_str()),
        "minified rounded corners shader must stay gated on wasm32"
    );
    let minified = after_min
        .split_once("\",")
        .expect("unterminated wasm32 rounded corners shader")
        .0;

    assert_minified_parity("csd_corners", raw, minified);
}

#[test]
fn dual_entry_concatenation_keeps_newline_separator() {
    let src = VARIANT_SRC.replace("\r\n", "\n");
    assert!(
        src.contains(r#"["enable dual_source_blending;\n", body.as_str(), "\n", DUAL_ENTRY].concat()"#),
        "dual_wgsl must keep a newline separator before minified DUAL_ENTRY"
    );
}
