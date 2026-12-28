//! Unit and cross-backend (WGSL -> MSL / HLSL / SPIR-V) tests for `rune_wgsl::sksl`.

#![forbid(unsafe_code)]

use super::*;

fn compile_all_backends(src: &str) -> SkslProgram {
    let prog = translate_to_wgsl(src).unwrap_or_else(|e| panic!("translate failed: {e}\nsrc:\n{src}"));
    // Verify generated struct layout matches our reported `uniform_buffer_bytes` and offsets.
    let validated = crate::parse_and_validate(&prog.wgsl).expect("re-validate");
    let layout = crate::struct_layout(&validated, "SkslUniforms").expect("SkslUniforms layout");
    assert_eq!(layout.size, prog.uniform_buffer_bytes, "uniform struct size mismatch");
    for (idx, u) in prog.uniforms.iter().enumerate() {
        let field_name = if matches!(u.ty, SkslType::Mat(..)) {
            format!("sk_u{idx}_c0")
        } else {
            format!("sk_u{idx}")
        };
        let f = layout.fields.iter().find(|f| f.name == field_name).expect("uniform field");
        assert_eq!(f.offset, u.offset, "offset mismatch for {}", u.name);
    }
    #[cfg(feature = "msl")]
    {
        crate::compile_to_msl(&prog.wgsl, &crate::MslOptions::default())
            .unwrap_or_else(|e| panic!("MSL failed: {e}\nwgsl:\n{}", prog.wgsl));
    }
    #[cfg(feature = "hlsl")]
    {
        crate::compile_to_hlsl(&prog.wgsl, &crate::HlslOptions::default())
            .unwrap_or_else(|e| panic!("HLSL failed: {e}\nwgsl:\n{}", prog.wgsl));
    }
    #[cfg(feature = "spv")]
    {
        crate::compile_to_spv(&prog.wgsl, &crate::SpvOptions::default())
            .unwrap_or_else(|e| panic!("SPV failed: {e}\nwgsl:\n{}", prog.wgsl));
    }
    prog
}

#[test]
fn android_docs_color_and_gradient_agsl_samples() {
    // Classic Android AGSL docs sample: solid/gradient with `layout(color)` and `iResolution`.
    let color_src = r#"
        layout(color) uniform half4 iColor;
        uniform float2 iResolution;

        half4 main(float2 fragCoord) {
            float2 uv = fragCoord / iResolution.xy;
            half3 col = mix(iColor.rgb, half3(uv, 0.5), 0.5);
            return half4(col * iColor.a, iColor.a);
        }
    "#;
    let prog = compile_all_backends(color_src);
    assert_eq!(prog.uniforms.len(), 2);
    assert_eq!(prog.uniform("iColor").unwrap().ty, SkslType::FLOAT4);
    assert!(prog.uniform("iColor").unwrap().is_color);
    assert_eq!(prog.uniform("iResolution").unwrap().ty, SkslType::FLOAT2);
    assert!(!prog.uniform("iResolution").unwrap().is_color);
    assert_eq!(prog.user_uniform_offset, HEADER_BYTES);
    assert_eq!(prog.uniform_buffer_bytes, HEADER_BYTES + 32);

    // GLSL-style alias sample (`vec2`/`vec4`, `in` qualifier, precision statement).
    let glsl_src = r#"
        precision mediump float;
        uniform vec2 resolution;
        layout(color) uniform vec4 color;
        layout(color) uniform vec4 color2;
        vec4 main(in vec2 fragCoord) {
            vec2 uv = fragCoord / resolution.xy;
            float mixValue = distance(uv, vec2(0, 1));
            return mix(color, color2, clamp(mixValue, 0, 1));
        }
    "#;
    let prog2 = compile_all_backends(glsl_src);
    assert_eq!(prog2.uniforms.len(), 3);
}

#[test]
fn child_shader_eval_and_uniform_packing() {
    let src = r#"
        uniform shader inputShader;
        uniform shader maskShader;
        uniform float uScale;
        uniform int2 uCount;
        uniform bool uFlip;
        uniform float3x3 uMat;

        half4 sampleOffset(float2 p, float2 d) {
            return inputShader.eval(p + d);
        }

        half4 main(float2 fragCoord) {
            float3 hp = uMat * float3(fragCoord, 1.0);
            float2 p = hp.xy * uScale;
            if (uFlip) {
                p = p.yx;
            }
            half4 c = sampleOffset(p, float2(float(uCount.x), float(uCount.y)));
            half4 m = maskShader.eval(fragCoord);
            return c * m.a;
        }
    "#;
    let prog = compile_all_backends(src);
    assert_eq!(prog.children.len(), 2);
    assert_eq!(prog.children[0].binding, 1);
    assert_eq!(prog.children[1].binding, 2);
    assert_eq!(prog.user_uniform_offset, HEADER_BYTES + 2 * CHILD_META_BYTES);

    let mut buf = vec![0u8; prog.uniform_buffer_bytes as usize];
    assert!(prog.write_header(&mut buf, [1.0, 2.0], [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]]));
    assert!(prog.write_child_meta(&mut buf, 0, [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]], [8, 8], [0.0, 0.0], 0, 1, 1, true));
    let u_mat = prog.uniform("uMat").unwrap();
    assert_eq!(u_mat.size, 48);
    assert!(prog.write_floats(&mut buf, u_mat, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]));
    // Column 1 row 0 lives at offset + 16.
    let off = u_mat.offset as usize + 16;
    assert_eq!(f32::from_le_bytes(buf[off..off + 4].try_into().unwrap()), 4.0);
    assert!(prog.write_ints(&mut buf, prog.uniform("uCount").unwrap(), &[-2, 5]));
    assert!(prog.write_bools(&mut buf, prog.uniform("uFlip").unwrap(), &[true]));
    // Wrong arity/type rejected cleanly.
    assert!(!prog.write_floats(&mut buf, u_mat, &[1.0, 2.0]));
    assert!(!prog.write_ints(&mut buf, u_mat, &[1]));
}

#[test]
fn builtins_swizzles_matrices_and_control_flow() {
    let src = r#"
        const float PI = 3.14159265;
        float gAccum = 0.0;

        float helper(float x);
        float helper(float x) {
            x = x * 2.0; // mutable parameter
            return saturate(x);
        }
        float helper(float2 v) {
            return length(v);
        }

        half4 main(float2 fragCoord) {
            float2 uv = fragCoord * .01 + 1. - 1.0f;
            float2 st = uv.st;
            float a = sin(st.x * PI) + cos(st.y) + tan(0.1) + atan(0.5) + atan(st.y, st.x);
            float b = pow(max(abs(a), 0.01), 2.0) + sqrt(4.0) + inversesqrt(4.0) + exp(0.0) + log(1.0);
            float c = floor(1.7) + ceil(1.2) + fract(1.25) + mod(-0.25, 1.0) + sign(-2.0);
            float d = min(b, 10.0) + clamp(c, -1, 5) + step(0.5, st.x) + smoothstep(0.0, 1.0, st.y);
            float3 v = normalize(float3(1.0, 2.0, 3.0));
            float3 cr = cross(v, float3(0.0, 1.0, 0.0));
            float3 rf = reflect(v, cr) + refract(v, cr, 0.5) + faceforward(cr, v, cr);
            float3 m = mod(rf, 1.0);
            m = clamp(m, 0.0, 1.0);
            m = smoothstep(0.0, 1.0, m);
            m = step(0.2, m);
            m = min(max(m, 0.0), 1.0);
            m = mix(m, float3(1.0), lessThan(m, float3(0.5)));

            // Diagonal matrix ctors, matrixCompMult, transpose, determinant, mat / scalar.
            mat2 m2 = mat2(2.0);
            mat2 m2b = matrixCompMult(m2, float2x2(1.0, 0.0, 0.0, 3.0)) / 2.0;
            float det = determinant(transpose(m2b));
            mat3 m3 = half3x3(1.0);
            mat4 m4 = float4x4(1.0);
            float3 mv = m3 * m + vec3(m4 * vec4(1.0));

            // Loops: for (with multi-var init, ++, continue, break), while, do-while.
            float sum = 0.0;
            for (int i = 0, j = 2; i < 6; ++i) {
                if (i == 1) continue;
                if (i == 5) break;
                sum += float(i + j) * 0.01;
            }
            int k = 0;
            while (k < 3) {
                sum += 0.01;
                k++;
            }
            do {
                k--;
            } while (k > 0);

            // Bitwise, shifts, logical xor, vector equality, ternary, swizzle assignment.
            int bits = ((0x0f & 3) | 4) ^ 1;
            int shifted = (bits << 1) >> 1;
            bool eq = (st == uv) && !(st != uv);
            bool lx = eq ^^ (shifted > 0);
            half4 col = half4(0.2, 0.4, 0.6, 0.5);
            col.rgb = lx ? mv : float3(0.0);
            col.xy += float2(helper(d), helper(st)) * 0.01;
            half4 up = unpremul(half4(col.rgb * 0.5, 0.5));
            half3 lin = toLinearSrgb(up.rgb);
            half3 srgb = fromLinearSrgb(lin);
            gAccum = sum + det;
            return half4(srgb + gAccum * 0.001, 1.0);
        }
    "#;
    let prog = compile_all_backends(src);
    assert!(prog.wgsl.contains("sksl_g_"));
    assert!(prog.wgsl.contains("sksl_unpremul"));
    assert!(prog.wgsl.contains("sksl_to_linear_srgb"));
    assert!(prog.wgsl.contains("sksl_from_linear_srgb"));
}

#[test]
fn keyword_identifiers_and_inout_params() {
    let src = r#"
        void bump(inout float x, out float y) {
            x += 0.25;
            y = x * 2.0;
        }
        half4 main(float2 fragCoord) {
            float var = 0.1;
            float let = 0.0;
            float target = 0.2;
            float device = 0.3;
            bump(var, let);
            return half4(var, let, target, device + fragCoord.x * 0.0);
        }
    "#;
    let prog = translate_to_wgsl(src).expect("translate with keywords and inout");
    assert!(prog.wgsl.contains("sk_v_var"));
    assert!(prog.wgsl.contains("sk_v_let"));
    #[cfg(feature = "msl")]
    crate::compile_to_msl(&prog.wgsl, &crate::MslOptions::default()).expect("msl inout");
    #[cfg(feature = "hlsl")]
    crate::compile_to_hlsl(&prog.wgsl, &crate::HlslOptions::default()).expect("hlsl inout");
}

#[test]
fn rejects_invalid_and_unbounded_inputs() {
    // Missing main / wrong main signature.
    assert!(translate_to_wgsl("float f() { return 1.0; }").is_err());
    assert!(translate_to_wgsl("half4 main() { return half4(1.0); }").is_err());
    assert!(translate_to_wgsl("float main(float2 p) { return p.x; }").is_err());
    // layout(color) on non-color type.
    assert!(translate_to_wgsl("layout(color) uniform float x; half4 main(float2 p) { return half4(x); }").is_err());
    // Preprocessor & unterminated comment.
    assert!(translate_to_wgsl("#define X 1\nhalf4 main(float2 p) { return half4(1.0); }").is_err());
    assert!(translate_to_wgsl("/* oops").is_err());
    // Duplicate uniform, assign to uniform, duplicate swizzle LHS, unknown fn, break outside loop.
    assert!(translate_to_wgsl("uniform float a; uniform float a; half4 main(float2 p) { return half4(a); }").is_err());
    assert!(translate_to_wgsl("uniform float a; half4 main(float2 p) { a = 1.0; return half4(a); }").is_err());
    assert!(translate_to_wgsl("half4 main(float2 p) { p.xx = float2(1.0); return half4(1.0); }").is_err());
    assert!(translate_to_wgsl("half4 main(float2 p) { return nope(p); }").is_err());
    assert!(translate_to_wgsl("half4 main(float2 p) { break; return half4(1.0); }").is_err());
    // Overflowing float literal.
    assert!(translate_to_wgsl("half4 main(float2 p) { return half4(1e100); }").is_err());
    // Recursion rejected by rune-wgsl validation.
    assert!(translate_to_wgsl("float r(float x) { return r(x); } half4 main(float2 p) { return half4(r(1.0)); }").is_err());
    // Oversized source.
    let huge = " ".repeat(MAX_SOURCE_BYTES + 1);
    assert!(translate_to_wgsl(&huge).is_err());
    // Excessive nesting.
    let deep = format!(
        "half4 main(float2 p) {{ float x = {}1.0{}; return half4(x); }}",
        "(".repeat(MAX_NESTING_DEPTH + 4),
        ")".repeat(MAX_NESTING_DEPTH + 4),
    );
    assert!(translate_to_wgsl(&deep).is_err());
    // Too many child shaders.
    let mut many_children = String::new();
    for i in 0..=MAX_CHILD_SHADERS {
        many_children.push_str(&format!("uniform shader s{i};\n"));
    }
    many_children.push_str("half4 main(float2 p) { return half4(0.0); }");
    assert!(translate_to_wgsl(&many_children).is_err());
    // Too many uniforms.
    let mut many_u = String::new();
    for i in 0..=MAX_UNIFORMS {
        many_u.push_str(&format!("uniform float u{i};\n"));
    }
    many_u.push_str("half4 main(float2 p) { return half4(0.0); }");
    assert!(translate_to_wgsl(&many_u).is_err());
}
