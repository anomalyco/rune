//! Unit tests for WGSL `enable` directive validation.

#![forbid(unsafe_code)]

use crate::{WgslCapabilities, parse_and_validate, parse_and_validate_with_caps};

const EMPTY_COMPUTE: &str = "@compute @workgroup_size(1) fn main() {}";

#[test]
fn rejects_unimplemented_subgroups_enable_directives() {
    for ext in ["subgroups", "subgroups_f16"] {
        let src = format!("enable {ext};\n{EMPTY_COMPUTE}");
        for caps in [
            WgslCapabilities::empty(),
            WgslCapabilities::IMMEDIATES | WgslCapabilities::EXTERNAL_TEXTURE,
            WgslCapabilities::all(),
        ] {
            let err = match parse_and_validate_with_caps(&src, caps) {
                Err(err) => err,
                Ok(_) => panic!("`enable {ext};` must be rejected with caps {caps:?}"),
            };
            let expected_prefix = format!("unsupported WGSL enable extension '{ext}'");
            assert!(
                err.message.starts_with(&expected_prefix),
                "unexpected message for `{ext}`: {err}",
            );
            assert!(
                err.message.contains("not yet implemented"),
                "missing reason: {err}"
            );
            assert!(
                err.message.contains("create_shader_metallib")
                    && err.message.contains("create_shader_spv")
                    && err.message.contains("create_shader_dxbc")
                    && err.message.contains("wgsl_hooks"),
                "missing actionable guidance for `{ext}`: {err}",
            );
            assert_eq!(err.span, None, "enable errors omit span: {err}");
        }
    }

    let default_err = parse_and_validate(&format!("enable subgroups;\n{EMPTY_COMPUTE}"))
        .expect_err("`enable subgroups;` must fail default validation");
    assert!(
        default_err
            .message
            .starts_with("unsupported WGSL enable extension 'subgroups'"),
        "unexpected default error: {default_err}",
    );

    let combined = format!("enable f16, subgroups;\n{EMPTY_COMPUTE}");
    let combined_err = parse_and_validate_with_caps(&combined, WgslCapabilities::all())
        .expect_err("comma-separated `subgroups` must fail validation");
    assert!(
        combined_err
            .message
            .starts_with("unsupported WGSL enable extension 'subgroups'"),
        "unexpected combined error: {combined_err}",
    );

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
