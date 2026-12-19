//! Unit tests for WGSL `@builtin` attribute validation.

#![forbid(unsafe_code)]

use crate::{WgslCapabilities, WgslError, parse_and_validate, parse_and_validate_with_caps};

const SUBGROUP_TYPO_SHADER: &str = "\
@group(0) @binding(0) var<storage, read_write> out: array<u32>;
@compute @workgroup_size(64)
fn main(@builtin(local_invocation_index) t: u32, @builtin(subgroup_sizee) n: u32) {
    out[t] = n;
}";

fn assert_builtin_span(src: &str, err: &WgslError, label: &str) {
    let span = err.span.unwrap_or_else(|| panic!("{label}: expected source span in: {err}"));
    assert_eq!(
        src.get(span.start..span.end),
        Some("builtin"),
        "{label}: span {span} should point at `builtin` in:\n{src}",
    );
}

#[test]
fn rejects_unknown_builtin_names_in_all_io_positions() {
    let cases = [
        (
            "entry param",
            "@compute @workgroup_size(1) fn cs(@builtin(bogus) x: u32) { _ = x; }",
        ),
        (
            "entry return",
            "@vertex fn vs() -> @builtin(bogus) vec4<f32> { return vec4<f32>(0.0); }",
        ),
        ("standalone struct field", "struct S { @builtin(bogus) x: u32, }"),
        (
            "input struct field",
            "struct In { @builtin(bogus) x: u32, } \
             @compute @workgroup_size(1) fn cs(i: In) { _ = i; }",
        ),
        (
            "output struct field",
            "struct Out { @builtin(bogus) x: u32, } \
             @vertex fn vs() -> Out { var o: Out; return o; }",
        ),
        ("helper param", "fn h(@builtin(bogus) x: u32) { _ = x; }"),
        ("helper return", "fn h() -> @builtin(bogus) u32 { return 0u; }"),
    ];
    for (label, src) in cases {
        for err in [
            parse_and_validate(src).expect_err(label),
            parse_and_validate_with_caps(src, WgslCapabilities::all()).expect_err(label),
        ] {
            assert_eq!(err.message, "unknown @builtin value 'bogus'", "{label}: {err}");
            assert_builtin_span(src, &err, label);
        }
    }
}

#[test]
fn rejects_builtin_typos_and_unimplemented_wgsl_builtins() {
    for name in [
        "vertex_idx",
        "subgroup_sizee",
        "Position",
        "frag_pos",
        "clip_distances",
        "primitive_index",
    ] {
        let src = format!("@compute @workgroup_size(1) fn cs(@builtin({name}) x: u32) {{ _ = x; }}");
        let err = parse_and_validate(&src).expect_err(name);
        assert_eq!(err.message, format!("unknown @builtin value '{name}'"), "{name}: {err}");
        assert_builtin_span(&src, &err, name);
    }

    let repro_err =
        parse_and_validate(SUBGROUP_TYPO_SHADER).expect_err("issue #10083 repro must fail");
    assert_eq!(repro_err.message, "unknown @builtin value 'subgroup_sizee'");
    assert_builtin_span(SUBGROUP_TYPO_SHADER, &repro_err, "issue #10083 repro");
    let span = repro_err.span.expect("repro error span");
    let first_builtin =
        SUBGROUP_TYPO_SHADER.find("local_invocation_index").expect("first builtin in repro");
    assert_eq!(span.line, 3, "repro span should point to line 3: {repro_err}");
    assert!(span.start > first_builtin, "repro span should point at second @builtin: {repro_err}");

    for name in ["subgroup_size", "subgroup_invocation_id", "subgroup_id", "num_subgroups"] {
        let src = format!("@compute @workgroup_size(1) fn cs(@builtin({name}) x: u32) {{ _ = x; }}");
        for caps in [WgslCapabilities::empty(), WgslCapabilities::all()] {
            let err = parse_and_validate_with_caps(&src, caps).expect_err(name);
            assert!(
                err.message.contains(&format!("unsupported @builtin value '{name}'")),
                "{name}: unexpected message: {err}",
            );
            assert!(
                err.message.contains("not yet implemented"),
                "{name}: missing reason: {err}",
            );
            assert_builtin_span(&src, &err, name);
        }
    }
}

#[test]
fn rejects_malformed_duplicate_and_conflicting_builtin_attrs() {
    let builtin_span_cases = [
        ("empty args", "struct S { @builtin() x: u32, }", "exactly 1 argument"),
        ("missing parens", "struct S { @builtin x: u32, }", "exactly 1 argument"),
        (
            "too many args",
            "struct S { @builtin(position, vertex_index) x: u32, }",
            "exactly 1 argument",
        ),
        ("non-ident arg", "struct S { @builtin(0) x: u32, }", "identifier"),
        (
            "parenthesized ident in struct",
            "struct S { @builtin((position)) x: vec4<f32>, }",
            "identifier",
        ),
        (
            "parenthesized ident in entry return",
            "@vertex fn vs() -> @builtin((position)) vec4<f32> { return vec4<f32>(0.0); }",
            "identifier",
        ),
        (
            "parenthesized ident in helper param",
            "fn h(@builtin((position)) x: vec4<f32>) { _ = x; }",
            "identifier",
        ),
        (
            "duplicate builtin",
            "struct S { @builtin(vertex_index) @builtin(instance_index) x: u32, }",
            "duplicate @builtin",
        ),
        (
            "location with unknown builtin",
            "struct S { @location(0) @builtin(bogus) x: u32, }",
            "unknown @builtin value 'bogus'",
        ),
    ];
    for (label, src, expected) in builtin_span_cases {
        let err = parse_and_validate(src).expect_err(label);
        assert!(err.message.contains(expected), "{label}: expected `{expected}` in: {err}");
        assert_builtin_span(src, &err, label);
    }

    for (label, src) in [
        ("struct field", "struct S { @location(0) @builtin(vertex_index) x: u32, }"),
        ("helper param", "fn h(@location(0) @builtin(vertex_index) x: u32) { _ = x; }"),
        ("helper return", "fn h() -> @location(0) @builtin(vertex_index) u32 { return 0u; }"),
    ] {
        let combined_err = parse_and_validate(src).expect_err(label);
        assert!(
            combined_err.message.contains("cannot combine @location and @builtin"),
            "{label}: unexpected combined error: {combined_err}",
        );
        assert!(
            combined_err.span.is_some(),
            "{label}: combined error must carry a span: {combined_err}",
        );
    }
}

#[test]
fn rejects_direct_builtin_attrs_on_helper_signatures() {
    for (label, src) in [
        ("helper param", "fn h(@builtin(vertex_index) x: u32) { _ = x; }"),
        ("helper return", "fn h() -> @builtin(vertex_index) u32 { return 0u; }"),
    ] {
        let err = parse_and_validate(src).expect_err(label);
        assert!(
            err.message.contains("only valid on entry-point"),
            "{label}: unexpected helper error: {err}",
        );
        assert_builtin_span(src, &err, label);
    }

    let struct_helper = "\
struct S { @builtin(vertex_index) vi: u32, }
fn id(s: S) -> S { return s; }";
    parse_and_validate(struct_helper)
        .unwrap_or_else(|e| panic!("helper passing @builtin struct must remain valid: {e}"));
}

#[test]
fn accepts_all_supported_builtin_names() {
    let src = "\
struct VsIn {
    @builtin(vertex_index) vi: u32,
    @builtin(instance_index) ii: u32,
}
struct VsOut {
    @builtin(position) pos: vec4<f32>,
}
@vertex fn vs(i: VsIn) -> VsOut {
    _ = i.vi;
    _ = i.ii;
    var o: VsOut;
    o.pos = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    return o;
}
@vertex fn vs_bare(
    @builtin(vertex_index) vi: u32,
    @builtin(instance_index) ii: u32,
) -> @builtin(position) vec4<f32> {
    _ = vi;
    _ = ii;
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);
}
@fragment fn fs(
    @builtin(position) pos: vec4<f32>,
    @builtin(front_facing) ff: bool,
    @builtin(sample_index) si: u32,
    @builtin(sample_mask) sm: u32,
) -> @builtin(frag_depth) f32 {
    _ = pos;
    _ = ff;
    _ = si;
    _ = sm;
    return 0.5;
}
@compute @workgroup_size(1) fn cs(
    @builtin(local_invocation_id) lid: vec3<u32>,
    @builtin(local_invocation_index) lidx: u32,
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    _ = lid;
    _ = lidx;
    _ = gid;
    _ = wid;
    _ = nwg;
}";
    parse_and_validate(src)
        .unwrap_or_else(|e| panic!("all supported @builtin values must pass validation: {e}"));
}

#[cfg(any(feature = "msl", feature = "hlsl", feature = "spv"))]
#[test]
fn backends_reject_unknown_builtin_before_codegen() {
    #[cfg(feature = "msl")]
    {
        let err = crate::compile_to_msl(SUBGROUP_TYPO_SHADER, &crate::MslOptions::default())
            .expect_err("MSL must reject unknown @builtin");
        assert_eq!(err.message, "unknown @builtin value 'subgroup_sizee'");
        assert_builtin_span(SUBGROUP_TYPO_SHADER, &err, "msl");
    }
    #[cfg(feature = "hlsl")]
    {
        let err = crate::compile_to_hlsl(SUBGROUP_TYPO_SHADER, &crate::HlslOptions::default())
            .expect_err("HLSL must reject unknown @builtin");
        assert_eq!(err.message, "unknown @builtin value 'subgroup_sizee'");
        assert_builtin_span(SUBGROUP_TYPO_SHADER, &err, "hlsl");
    }
    #[cfg(feature = "spv")]
    {
        let err = crate::compile_to_spv(SUBGROUP_TYPO_SHADER, &crate::SpvOptions::default())
            .expect_err("SPIR-V must reject unknown @builtin");
        assert_eq!(err.message, "unknown @builtin value 'subgroup_sizee'");
        assert_builtin_span(SUBGROUP_TYPO_SHADER, &err, "spv");
    }
}
