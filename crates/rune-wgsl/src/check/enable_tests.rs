//! Unit tests for WGSL `enable` directive validation.

#![forbid(unsafe_code)]

use crate::{WgslCapabilities, parse_and_validate, parse_and_validate_with_caps};

const EMPTY_COMPUTE: &str = "@compute @workgroup_size(1) fn main() {}";

#[test]
fn gates_subgroups_and_rejects_removed_subgroups_f16() {
    let sg_src = format!("enable subgroups;\n{EMPTY_COMPUTE}");
    for caps in [
        WgslCapabilities::empty(),
        WgslCapabilities::IMMEDIATES | WgslCapabilities::EXTERNAL_TEXTURE,
    ] {
        let err = parse_and_validate_with_caps(&sg_src, caps)
            .expect_err("`enable subgroups;` must fail without WgslCapabilities::SUBGROUPS");
        assert!(err.message.contains("subgroups"), "unexpected message: {err}");
        assert!(err.message.contains("WgslCapabilities::SUBGROUPS"), "missing cap hint: {err}");
        assert_eq!(err.span, None, "enable errors omit span: {err}");
    }

    let default_err = parse_and_validate(&sg_src)
        .expect_err("`enable subgroups;` must fail default validation");
    assert!(default_err.message.contains("subgroups"), "unexpected default error: {default_err}");

    let m = parse_and_validate_with_caps(&sg_src, WgslCapabilities::SUBGROUPS)
        .expect("`enable subgroups;` must pass with WgslCapabilities::SUBGROUPS");
    assert!(m.enables_subgroups());

    let combined = format!("enable f16, subgroups;\n{EMPTY_COMPUTE}");
    let combined_mod = parse_and_validate_with_caps(&combined, WgslCapabilities::all())
        .expect("comma-separated `f16, subgroups` must pass with all caps");
    assert!(combined_mod.enables_f16() && combined_mod.enables_subgroups());
    assert!(parse_and_validate(&combined).is_err());

    let f16_sg = format!("enable subgroups_f16;\n{EMPTY_COMPUTE}");
    for caps in [WgslCapabilities::empty(), WgslCapabilities::all()] {
        let err = parse_and_validate_with_caps(&f16_sg, caps)
            .expect_err("`enable subgroups_f16;` must remain rejected");
        assert!(
            err.message.starts_with("unsupported WGSL enable extension 'subgroups_f16'"),
            "unexpected message: {err}",
        );
        assert!(err.message.contains("enable f16;") && err.message.contains("enable subgroups;"));
    }

    let unknown_err = parse_and_validate(&format!("enable nonexistent_ext;\n{EMPTY_COMPUTE}"))
        .expect_err("unknown enable extension must fail validation");
    assert_eq!(
        unknown_err.message,
        "unsupported WGSL enable extension 'nonexistent_ext'",
    );
}

#[test]
fn accepts_supported_enable_directives() {
    for directive in [
        "enable f16;",
        "enable clip_distances;",
        "enable f16, clip_distances;",
    ] {
        let src = format!("{directive}\n{EMPTY_COMPUTE}");
        parse_and_validate(&src)
            .unwrap_or_else(|e| panic!("`{directive}` should pass default validation: {e}"));
    }

    let dual_src = "enable dual_source_blending;\n\
                    @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }";
    let missing_cap = parse_and_validate_with_caps(dual_src, WgslCapabilities::empty())
        .expect_err("`dual_source_blending` requires capability");
    assert!(
        missing_cap.message.contains("dual_source_blending"),
        "unexpected capability error: {missing_cap}",
    );
    parse_and_validate_with_caps(dual_src, WgslCapabilities::DUAL_SOURCE_BLENDING)
        .expect("`dual_source_blending` should pass with capability");
}
