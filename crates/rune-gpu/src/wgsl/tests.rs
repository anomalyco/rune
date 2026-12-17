use super::{
    FieldBinding, HlslOptions, MslOptions, SpvOptions, Type, WgslCapabilities, WgslStage,
    compile_to_hlsl, compile_to_msl, compile_to_spv, parse_and_validate,
    parse_and_validate_with_caps, register_runtime_hooks, runtime_hooks, struct_layout,
};

const SPIRV_MAGIC: u32 = 0x0723_0203;
const SPIRV_VERSION_1_3: u32 = 0x0001_0300;

const GPU_COMPUTE_SHADER: &str = r#"
struct Params { size: vec2<u32>, time: f32, pad: f32 }
@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read_write> counts: array<u32, 3>;
@group(0) @binding(2) var image: texture_storage_2d<rgba8unorm, write>;

@compute @workgroup_size(1)
fn size() {
    counts[0] = (params.size.x + 7u) / 8u;
    counts[1] = (params.size.y + 7u) / 8u;
    counts[2] = 1u;
}

@compute @workgroup_size(8, 8)
fn draw(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= params.size) { return; }
    let p = vec2<f32>(id.xy) / f32(params.size.y);
    let t = params.time;
    let v = sin(p.x * 9.0 + t) + sin((p.y * 7.0 - t) * 1.3) + sin((p.x + p.y) * 6.0 + t * 0.7);
    let c = 0.5 + 0.5 * cos(vec3<f32>(0.0, 2.1, 4.2) + v * 1.7);
    textureStore(image, vec2<i32>(id.xy), vec4<f32>(c, 1.0));
}
"#;

const GPU_COMPUTE_PAINT: &str = r#"
struct Place { rect: vec4<f32>, viewport: vec2<f32>, encoded: f32, pad: f32 }
var<immediate> place: Place;
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var filtering: sampler;

struct Out { @builtin(position) position: vec4<f32>, @location(0) uv: vec2<f32> }

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let corner = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let at = (place.rect.xy + corner * place.rect.zw) / place.viewport * 2.0 - 1.0;
    return Out(vec4<f32>(at.x, -at.y, 0.0, 1.0), corner);
}

@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    let c = textureSample(image, filtering, in.uv).rgb;
    return vec4<f32>(select(pow(c, vec3<f32>(2.2)), c, place.encoded > 0.5), 1.0);
}
"#;

const PINS_SHADER: &str = r#"
struct Layer {
    view: vec4<f32>,
    scale: vec4<f32>,
};

@group(0) @binding(0) var<uniform> layer: Layer;

struct PinIn {
    @location(0) origin: vec2<f32>,
    @location(1) u: vec2<f32>,
    @location(2) v: vec2<f32>,
    @location(3) color: vec4<f32>,
};

struct PinOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) st: vec2<f32>,
    @location(1) span: vec2<f32>,
    @location(2) tint: vec4<f32>,
};

@vertex
fn pins_vs(@builtin(vertex_index) vi: u32, i: PinIn) -> PinOut {
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    let scale = layer.scale.x;
    let du = i.u * scale;
    let dv = i.v * scale;
    let area = max(abs(du.x * dv.y - du.y * dv.x), 1e-4);
    let span = vec2<f32>(area / max(length(dv), 1e-4), area / max(length(du), 1e-4));
    let st = mix(-1.0 / span, 1.0 + 1.0 / span, corner);
    let p = (i.origin - layer.view.xy) * scale + du * st.x + dv * st.y;
    var o: PinOut;
    o.pos = vec4<f32>(p.x / layer.view.z * 2.0 - 1.0, 1.0 - p.y / layer.view.w * 2.0, 0.0, 1.0);
    o.st = st;
    o.span = span;
    o.tint = i.color;
    return o;
}

@fragment
fn pins_fs(i: PinOut) -> @location(0) vec4<f32> {
    let d = i.st * i.span;
    let c = clamp(min(d + 0.5, i.span) - max(d - 0.5, vec2<f32>(0.0)), vec2<f32>(0.0), vec2<f32>(1.0));
    return i.tint * (c.x * c.y);
}
"#;

const OFFICE_BLIT_SHADER: &str = r#"
struct Slot {
    rect: vec4<f32>,
    clip: vec4<f32>,
    frame: vec4<f32>,
    fade: vec4<u32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> slot: Slot;
@group(0) @binding(1) var page: texture_2d<f32>;
@group(0) @binding(2) var page_sampler: sampler;

struct Out {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let corner = vec2<f32>(f32(i & 1u), f32((i >> 1u) & 1u));
    let p = slot.rect.xy + corner * slot.rect.zw;
    let ndc = vec2<f32>(p.x / slot.frame.z * 2.0 - 1.0, 1.0 - p.y / slot.frame.w * 2.0);
    var out: Out;
    out.position = vec4<f32>(ndc, 0.0, 1.0);
    out.uv = corner * slot.flags.yz;
    return out;
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    let texel = textureSample(page, page_sampler, in.uv);
    let rgb = select(to_linear(texel.rgb), texel.rgb, slot.flags.x > 0.5);
    return vec4<f32>(rgb * texel.a, texel.a);
}
"#;

const CUSTOM_ELEMENT_SHADER: &str = r#"
struct Uniforms {
    rect: vec4<f32>,
    time: f32,
    opacity: f32,
    _pad0: f32,
    _pad1: f32,
};
@group(0) @binding(0) var<uniform> u: Uniforms;

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let pts = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(pts[vi], 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = (pos.xy - u.rect.xy) / max(u.rect.zw, vec2<f32>(1.0));
    let wave = 0.5 + 0.5 * sin(uv.x * 6.28318 + u.time);
    return vec4<f32>(wave, uv.y, 1.0 - wave, 1.0) * u.opacity;
}
"#;

const EGG_BLIT_SHADER: &str = r#"
struct Slot {
    frame: vec4<f32>,
    clip: vec4<f32>,
    fade: vec4<u32>,
    flags: vec4<f32>,
    dest: vec4<f32>,
};
@group(0) @binding(0) var<uniform> slot: Slot;
@group(0) @binding(1) var layer_tex: texture_2d<f32>;
@group(0) @binding(2) var layer_sampler: sampler;

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn out_color(c: vec4<f32>) -> vec4<f32> {
    if (slot.flags.x > 0.5 || c.a <= 0.0) { return c; }
    return vec4<f32>(to_linear(c.rgb / c.a) * c.a, c.a);
}

fn ndc(p: vec2<f32>) -> vec4<f32> {
    let q = p - slot.frame.xy;
    return vec4<f32>(q.x / slot.frame.z * 2.0 - 1.0, 1.0 - q.y / slot.frame.w * 2.0, 0.0, 1.0);
}

struct BlitOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn blit_vs(@builtin(vertex_index) vi: u32) -> BlitOut {
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    var o: BlitOut;
    o.pos = ndc(slot.dest.xy + corner * slot.dest.zw);
    o.uv = corner * slot.flags.yz;
    return o;
}

@fragment
fn blit_fs(i: BlitOut) -> @location(0) vec4<f32> {
    return out_color(textureSample(layer_tex, layer_sampler, i.uv));
}
"#;

const DOUBLE_COMPUTE_SHADER: &str = r#"
@group(0) @binding(0) var<storage, read_write> v: array<u32>;
@compute @workgroup_size(4)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    v[id.x] = v[id.x] * 2u + 1u;
}
"#;

#[test]
fn parses_validates_layouts_constants_and_capabilities() {
    let src = r#"
        enable dual_source_blending;
        const F_OCC: u32 = 1u << 2u;
        const NEG: f32 = -1.5;
        override MODE: u32 = 0;
        override ADDITIVE: bool = false;
        struct U {
            a: vec2<f32>,
            b: f32,
            c: vec4<f32>,
            taps: array<vec4<f32>, 8>,
        };
        struct DualOut {
            @location(0) @blend_src(0) color: vec4<f32>,
            @location(0) @blend_src(1) blend: vec4<f32>,
        };
        @fragment fn fs() -> DualOut {
            return DualOut(vec4<f32>(1.0), vec4<f32>(1.0));
        }
    "#;
    // Fails without DUAL_SOURCE_BLENDING capability
    assert!(parse_and_validate_with_caps(src, WgslCapabilities::empty()).is_err());

    let m = parse_and_validate_with_caps(src, WgslCapabilities::DUAL_SOURCE_BLENDING)
        .expect("dual-source shader validates");
    assert_eq!(m.const_u32("F_OCC"), Some(4));
    assert_eq!(m.const_f32("NEG"), Some(-1.5));
    assert_eq!(m.override_u32("MODE"), Some(0));
    assert_eq!(m.override_bool("ADDITIVE"), Some(false));

    let u = struct_layout(&m, "U").expect("U layout");
    assert_eq!(u.fields[0].offset, 0);
    assert_eq!(u.fields[1].offset, 8);
    assert_eq!(u.fields[2].offset, 16);
    assert_eq!(u.fields[3].offset, 32);
    assert_eq!(u.size, 32 + 8 * 16);
    assert!(matches!(u.fields[3].ty, Type::Array { len: Some(8), .. }));

    let d = struct_layout(&m, "DualOut").expect("DualOut layout");
    assert_eq!(
        d.fields[1].binding,
        Some(FieldBinding::Location { location: 0, blend_src: Some(1) })
    );
}

#[test]
fn translates_custom_shaders_to_msl_hlsl_and_spirv_and_verifies_native_toolchains() {
    let shaders = [
        ("gpu_compute", GPU_COMPUTE_SHADER),
        ("gpu_compute_paint", GPU_COMPUTE_PAINT),
        ("pins", PINS_SHADER),
        ("office_blit", OFFICE_BLIT_SHADER),
        ("egg_blit", EGG_BLIT_SHADER),
        ("element_shader", CUSTOM_ELEMENT_SHADER),
        ("double_compute", DOUBLE_COMPUTE_SHADER),
    ];

    std::thread::scope(|s| {
        let handles: Vec<_> = shaders
            .into_iter()
            .map(|(name, src)| {
                s.spawn(move || {
                    let parsed = parse_and_validate(src)
                        .unwrap_or_else(|e| panic!("{name}: parse_and_validate failed: {e}"));
                    assert!(!parsed.entry_points().is_empty(), "{name}: missing entry points");

                    // 1. MSL translation
                    let msl = compile_to_msl(src, &MslOptions::default())
                        .unwrap_or_else(|e| panic!("{name}: compile_to_msl failed: {e}"));
                    assert!(msl.source.contains("#include <metal_stdlib>"), "{name}: MSL missing header");

                    // 2. HLSL SM 5.1 translation
                    let hlsl = compile_to_hlsl(src, &HlslOptions::default())
                        .unwrap_or_else(|e| panic!("{name}: compile_to_hlsl failed: {e}"));
                    assert!(!hlsl.entry_points.is_empty(), "{name}: HLSL missing entry points");

                    // 3. SPIR-V 1.3 binary emission
                    let spv = compile_to_spv(src, &SpvOptions::default())
                        .unwrap_or_else(|e| panic!("{name}: compile_to_spv failed: {e}"));
                    assert!(spv.len() >= 10, "{name}: SPIR-V too short");
                    assert_eq!(spv[0], SPIRV_MAGIC, "{name}: bad SPIR-V magic");
                    assert_eq!(spv[1], SPIRV_VERSION_1_3, "{name}: bad SPIR-V version");

                    // Differential native toolchain validation when available on the host OS:
                    verify_spirv_with_spirv_val(name, &spv);
                    verify_msl_with_xcrun(name, &msl.source);
                    verify_hlsl_with_fxc(name, &hlsl.source, &hlsl.entry_points);
                })
            })
            .collect();
        for handle in handles {
            if let Err(payload) = handle.join() {
                std::panic::resume_unwind(payload);
            }
        }
    });
}

#[test]
fn runtime_hooks_register_idempotently() {
    let _ = register_runtime_hooks();
    let hooks = runtime_hooks().expect("runtime hooks installed");
    let spv = (hooks.to_spv)(DOUBLE_COMPUTE_SHADER, &SpvOptions::default())
        .expect("hook to_spv succeeded");
    assert_eq!(spv[0], SPIRV_MAGIC);

    let table = super::hooks::wgsl_hooks().expect("pure-data wgsl hook table installed");
    assert!(!super::hooks::install_wgsl_hooks(table), "first hook install must win");
    let parsed = (table.parse_msl)("double", DOUBLE_COMPUTE_SHADER).expect("hook parse_msl");
    let msl_req = super::hooks::MslEmitRequest {
        stage: super::hooks::HookShaderStage::Compute,
        entry_point: None,
        constants: &[],
        bindings: &[],
        immediates_buffer: None,
        sizes_buffer: None,
    };
    let msl = (table.emit_msl)(&parsed, &msl_req).expect("hook emit_msl");
    assert!(!msl.source.is_empty() && !msl.function.is_empty() && msl.workgroup == [4, 1, 1]);
    let wrong_stage =
        super::hooks::MslEmitRequest { stage: super::hooks::HookShaderStage::Vertex, ..msl_req };
    assert!(
        (table.emit_msl)(&parsed, &wrong_stage)
            .expect_err("missing vertex stage")
            .contains("no single Vertex entry point")
    );
    let bogus: super::hooks::ParsedWgsl = Box::new(0u8);
    assert!((table.emit_msl)(&bogus, &msl_req).is_err());
    let hlsl_req = super::hooks::HlslEmitRequest {
        source: DOUBLE_COMPUTE_SHADER,
        entry_point: Some("main"),
        resource_map: &[],
        sampler_index_buffers: &[],
        immediates_register: None,
        constants: &[],
    };
    assert!(!(table.emit_hlsl)(&hlsl_req).expect("hook emit_hlsl").source.is_empty());
    let spv_req = super::hooks::SpvEmitRequest {
        source: DOUBLE_COMPUTE_SHADER,
        constants: &[],
        entry_point: None,
    };
    let hook_spv = (table.emit_spv)(&spv_req).expect("hook emit_spv");
    assert_eq!(hook_spv.words[0], SPIRV_MAGIC);
}

pub(super) fn verify_spirv_with_spirv_val(label: &str, words: &[u32]) {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let Ok(mut child) = Command::new("spirv-val")
        .args(["--target-env", "vulkan1.1", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return;
    };
    {
        let mut stdin = child.stdin.take().expect("spirv-val stdin");
        let mut bytes = Vec::with_capacity(words.len() * 4);
        for &w in words {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        stdin.write_all(&bytes).expect("write SPIR-V to spirv-val");
    }
    let out = child.wait_with_output().expect("wait spirv-val");
    assert!(
        out.status.success(),
        "{label}: spirv-val --target-env vulkan1.1 failed:\n{}{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout),
    );
}

#[cfg(target_os = "macos")]
pub(super) fn verify_msl_with_xcrun(label: &str, msl_src: &str) {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;

    static HAS_METAL: OnceLock<bool> = OnceLock::new();
    if !*HAS_METAL.get_or_init(|| {
        Command::new("xcrun")
            .args(["-sdk", "macosx", "metal", "--version"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }) {
        // When Xcode's offline MetalToolchain CLI is not downloaded, compile MSL directly
        // through macOS Metal.framework's live runtime compiler.
        #[cfg(feature = "metal-backend")]
        {
            use rune_objc::NSString;
            use rune_objc::metal::{MTLCompileOptions, create_system_default_device};
            if let Some(device) = create_system_default_device() {
                let opts = MTLCompileOptions::new();
                device
                    .new_library_with_source(&NSString::from_str(msl_src), Some(&opts))
                    .unwrap_or_else(|e| {
                        panic!(
                            "{label}: Metal runtime compiler rejected MSL:\n{}\n--- MSL ---\n{msl_src}",
                            crate::metal::error_string(e)
                        )
                    });
            }
        }
        return;
    }
    static AIR_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let out_air = std::env::temp_dir().join(format!(
        "rune_wgsl_{label}_{}_{}.air",
        std::process::id(),
        AIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    ));
    let mut child = Command::new("xcrun")
        .args([
            "-sdk",
            "macosx",
            "metal",
            "-x",
            "metal",
            "-std=metal3.0",
            "-Wno-unused-variable",
            "-c",
            "-",
            "-o",
        ])
        .arg(&out_air)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn xcrun metal");
    child.stdin.take().unwrap().write_all(msl_src.as_bytes()).unwrap();
    let out = child.wait_with_output().expect("wait xcrun metal");
    drop(std::fs::remove_file(&out_air));
    assert!(
        out.status.success(),
        "{label}: xcrun metal failed:\n{}{}\n--- MSL ---\n{msl_src}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout),
    );
}

#[cfg(not(target_os = "macos"))]
pub(super) fn verify_msl_with_xcrun(_label: &str, _msl_src: &str) {}

#[cfg(target_os = "windows")]
pub(super) fn verify_hlsl_with_fxc(label: &str, hlsl_src: &str, eps: &[(String, WgslStage, &'static str)]) {
    for (entry, _stage, profile) in eps {
        let bytes = crate::dx12::shader::compile_hlsl_fxc(hlsl_src, entry, profile)
            .unwrap_or_else(|e| panic!("{label}::{entry} ({profile}) FXC failed: {e}\n--- HLSL ---\n{hlsl_src}"));
        const DXBC_MAGIC: &[u8; 4] = b"DXBC";
        assert_eq!(&bytes[..4], DXBC_MAGIC);
    }
}

#[cfg(not(target_os = "windows"))]
pub(super) fn verify_hlsl_with_fxc(_label: &str, _hlsl_src: &str, _eps: &[(String, WgslStage, &'static str)]) {}

const REAL_ELEMENT_SHADER_PRELUDE_AND_USER: &str = r#"
struct RuneShaderTex {
    atlas_uv: vec4<f32>,
    place_rect: vec4<f32>,
    size: vec2<f32>,
    flags: u32,
    _pad: u32,
};

struct RuneShaderUniforms {
    size: vec2<f32>,
    pixel_size: vec2<f32>,
    layer_offset: vec2<f32>,
    layer_size: vec2<f32>,
    scale: f32,
    time: f32,
    param_count: u32,
    srgb_blend: u32,
    params: array<vec4<f32>, 16>,
    tex: array<RuneShaderTex, 4>,
};

struct RuneShaderIn {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var t_src: texture_2d<f32>;
@group(0) @binding(1) var s_src: sampler;
@group(0) @binding(2) var<uniform> u_rune: RuneShaderUniforms;
@group(0) @binding(3) var t_tex0: texture_2d<f32>;

@vertex
fn rune_vs_main(@builtin(vertex_index) vi: u32) -> RuneShaderIn {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    let layer_uv = vec2<f32>(x, 1.0 - y);
    let el_px = layer_uv * u_rune.layer_size + u_rune.layer_offset;
    let safe_size = max(u_rune.pixel_size, vec2<f32>(1.0));
    var out: RuneShaderIn;
    out.pos = vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
    out.uv = el_px / safe_size;
    return out;
}

fn rune_tex_sample(tex: texture_2d<f32>, slot: RuneShaderTex, uv: vec2<f32>) -> vec4<f32> {
    if (slot.atlas_uv.z <= 0.0 || slot.place_rect.z <= 0.0) {
        return vec4<f32>(0.0);
    }
    let tex_dim = vec2<f32>(textureDimensions(tex, 0));
    let sample_uv = clamp(uv * slot.atlas_uv.zw, vec2<f32>(0.5), tex_dim - vec2<f32>(0.5)) / tex_dim;
    return textureSampleLevel(tex, s_src, sample_uv, 0.0);
}

fn rune_tex0(uv: vec2<f32>) -> vec4<f32> {
    return rune_tex_sample(t_tex0, u_rune.tex[0], uv);
}

@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let base = textureSampleLevel(t_src, s_src, in.uv, 0.0);
    let extra = rune_tex0(in.uv);
    return mix(base, extra, clamp(u_rune.time, 0.0, 1.0));
}
"#;

const NON_CONST_LOOPS_AND_CONTINUING_SHADER: &str = r#"
struct LoopUniforms {
    count: u32,
    step: f32,
    _pad0: u32,
    _pad1: u32,
};
@group(0) @binding(0) var<uniform> u: LoopUniforms;
@group(0) @binding(1) var<storage> src_data: array<u32>;
@group(0) @binding(2) var<storage, read_write> dst_data: array<u32>;

@compute @workgroup_size(1)
fn loop_main(@builtin(global_invocation_id) id: vec3<u32>) {
    var acc = 0u;
    for (var i = 0u; i < u.count; i++) {
        acc += src_data[i];
    }
    var rem = u.step;
    while (rem > 0.0) {
        rem -= 1.0;
        acc += 1u;
    }
    var k = 0u;
    loop {
        if (k == 1u) {
            continue;
        }
        acc += k;
        continuing {
            k += 1u;
            break if k >= u.count;
        }
    }
    dst_data[id.x] = acc;
}
"#;

const NESTED_VEC3_BUFFER_LAYOUT_SHADER: &str = r#"
struct Inner {
    dir: vec3<f32>,
    weight: f32,
};
struct Outer {
    tag: u32,
    inner: Inner,
    color: vec3<f32>,
    alpha: f32,
};
@group(0) @binding(0) var<uniform> u: Outer;

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(vi & 1u), f32(vi >> 1u), 0.0, 1.0);
}

@fragment
fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(u.inner.dir * u.inner.weight + u.color, u.alpha);
}
"#;

#[test]
fn translates_real_element_shader_prelude_loops_raw_storage_and_nested_vec3_layouts() {
    let cases = [
        ("real_element_shader_prelude", REAL_ELEMENT_SHADER_PRELUDE_AND_USER),
        ("non_const_loops_and_continuing", NON_CONST_LOOPS_AND_CONTINUING_SHADER),
        ("nested_vec3_buffer_layout", NESTED_VEC3_BUFFER_LAYOUT_SHADER),
    ];

    for (name, src) in cases {
        let msl = compile_to_msl(src, &MslOptions::default())
            .unwrap_or_else(|e| panic!("{name}: MSL failed: {e}"));
        let hlsl = compile_to_hlsl(src, &HlslOptions::default())
            .unwrap_or_else(|e| panic!("{name}: HLSL failed: {e}"));
        let spv = compile_to_spv(src, &SpvOptions::default())
            .unwrap_or_else(|e| panic!("{name}: SPIR-V failed: {e}"));

        if name == "non_const_loops_and_continuing" {
            // P1.8: verify DX12 raw buffer views (`ByteAddressBuffer` / `RWByteAddressBuffer`)
            assert!(hlsl.source.contains("ByteAddressBuffer src_data"), "HLSL:\n{}", hlsl.source);
            assert!(hlsl.source.contains("RWByteAddressBuffer dst_data"), "HLSL:\n{}", hlsl.source);
            assert!(hlsl.source.contains("src_data.Load("), "HLSL:\n{}", hlsl.source);
            assert!(hlsl.source.contains("dst_data.Store("), "HLSL:\n{}", hlsl.source);
            // P2.3: verify continuing guard emitted on continue
            assert!(msl.source.contains("_rune_cont = true; break;"), "MSL:\n{}", msl.source);
            assert!(hlsl.source.contains("_rune_cont = true; break;"), "HLSL:\n{}", hlsl.source);
        }
        if name == "nested_vec3_buffer_layout" {
            // P1.7: MSL must pack vec3<f32> as packed_float3 + explicit padding
            assert!(msl.source.contains("packed_float3 dir;"), "MSL:\n{}", msl.source);
            assert!(msl.source.contains("uint8_t _pad_"), "MSL:\n{}", msl.source);
            // P1.7: SPIR-V must emit OpDecorate Block ONLY once (top-level Outer, not nested Inner)
            let mut block_count = 0usize;
            let mut idx = 5usize;
            while idx < spv.len() {
                let word = spv[idx];
                let op = (word & 0xFFFF) as u16;
                let wc = (word >> 16) as usize;
                if op == 71 && wc >= 3 && spv[idx + 2] == 2 {
                    block_count += 1;
                }
                idx += wc.max(1);
            }
            assert_eq!(block_count, 1, "SPIR-V Block must only decorate top-level Outer struct");
        }
        if name == "real_element_shader_prelude" {
            // P2.2: verify mip-level argument passed through textureDimensions(tex, 0)
            assert!(msl.source.contains("get_width(0)"), "MSL:\n{}", msl.source);
            assert!(hlsl.source.contains("_rune_tex_dims_2d_lod("), "HLSL:\n{}", hlsl.source);
        }

        verify_spirv_with_spirv_val(name, &spv);
        verify_msl_with_xcrun(name, &msl.source);
        verify_hlsl_with_fxc(name, &hlsl.source, &hlsl.entry_points);
    }
}

#[test]
fn rejects_invalid_bodies_immutability_capabilities_depth_and_layout_overflow() {
    // Undefined identifier
    assert!(parse_and_validate("@fragment fn fs() -> @location(0) vec4<f32> { return nope; }").is_err());
    // Assigning to immutable `let`
    assert!(parse_and_validate("@compute @workgroup_size(1) fn f() { let x = 1u; x = 2u; }").is_err());
    // Assigning to `var<uniform>`
    assert!(parse_and_validate("@group(0) @binding(0) var<uniform> u: vec4<f32>; @compute @workgroup_size(1) fn f() { u.x = 1.0; }").is_err());
    // Assigning to default read-only `var<storage>`
    assert!(parse_and_validate("@group(0) @binding(0) var<storage> s: array<u32>; @compute @workgroup_size(1) fn f() { s[0] = 1u; }").is_err());
    // Return type mismatch / returning value from void fn
    assert!(parse_and_validate("@compute @workgroup_size(1) fn f() { return 1u; }").is_err());
    assert!(parse_and_validate("fn f() -> vec4<f32> { return 1.0; }").is_err());
    // Wrong call arity
    assert!(parse_and_validate("fn h(a: f32) -> f32 { return a; } @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(h(1.0, 2.0)); }").is_err());
    // Capability gating for IMMEDIATES and EXTERNAL_TEXTURE
    assert!(parse_and_validate_with_caps("var<immediate> p: vec4<f32>; @compute @workgroup_size(1) fn f() {}", WgslCapabilities::empty()).is_err());
    assert!(parse_and_validate_with_caps("@group(0) @binding(0) var t: texture_external; @compute @workgroup_size(1) fn f() {}", WgslCapabilities::empty()).is_err());
    // P1.9: deeply nested expressions > MAX_PARSE_DEPTH return Err cleanly instead of stack overflow
    let deep = format!(
        "@fragment fn fs() -> @location(0) vec4<f32> {{ return vec4<f32>({}1.0{}); }}",
        "(".repeat(200),
        ")".repeat(200),
    );
    let err = parse_and_validate(&deep).expect_err("200-deep parens must fail cleanly");
    assert!(err.message.contains("nesting depth"), "unexpected error: {err}");
    // P1.9: overflowing array byte size returns Err cleanly instead of panicking/wrapping
    let huge = "struct Huge { data: array<vec4<f32>, 0x40000000u> }; @compute @workgroup_size(1) fn f() {}";
    let err = parse_and_validate(huge).expect_err("huge array layout must return overflow Err");
    assert!(err.message.contains("overflow"), "unexpected error: {err}");
}

fn verbatim_element_shader_prelude() -> &'static str {
    let src = include_str!("../../../rune-paint/src/shader_spec.rs");
    let rest = src
        .split_once("pub const ELEMENT_SHADER_PRELUDE_WGSL: &str = r#\"")
        .expect("ELEMENT_SHADER_PRELUDE_WGSL marker in shader_spec.rs")
        .1;
    rest.split_once("\"#").expect("unterminated ELEMENT_SHADER_PRELUDE_WGSL").0
}

const SIZE_ATTR_AND_RAW_STRUCT_RMW_SHADER: &str = r#"
struct PaddedUniform {
    @size(16) a: f32,
    b: f32,
    _pad0: f32,
    _pad1: f32,
};
struct StorageItem {
    pos: vec2<f32>,
    count: u32,
    flags: u32,
};
@group(0) @binding(0) var<uniform> u: PaddedUniform;
@group(0) @binding(1) var<storage> ro_items: array<StorageItem>;
@group(0) @binding(2) var<storage, read_write> rw_items: array<StorageItem>;
@group(0) @binding(3) var<storage, read_write> counters: array<u32>;

@compute @workgroup_size(1)
fn main_rmw(@builtin(global_invocation_id) id: vec3<u32>) {
    var item = ro_items[id.x];
    item.pos = item.pos + vec2<f32>(u.a, u.b);
    rw_items[id.x] = item;
    rw_items[id.x].count++;
    counters[id.x]++;
    counters[id.x]--;
    var k = 0u;
    loop {
        switch (k) {
            case 1u: {
                continue;
            }
            default: {
                counters[id.x] += k;
            }
        }
        continuing {
            k += 1u;
            break if k >= 4u;
        }
    }
}
"#;

#[test]
fn translates_verbatim_element_shader_prelude_size_attr_raw_struct_rmw_and_switch_continuing() {
    let verbatim_el = format!(
        "{}\n@fragment fn fs_user(in: RuneShaderIn) -> @location(0) vec4<f32> {{\n    let a = rune_sample(in.uv);\n    let b = rune_tex0(in.uv);\n    let c = rune_from_srgb(rune_tex1_srgb(in.uv));\n    let s = rune_tex0_size() + rune_tex_size(2u);\n    let p = rune_param(0u);\n    return mix(a, b + c * 0.0, clamp(p + s.x * 0.0, 0.0, 1.0));\n}}\n",
        verbatim_element_shader_prelude()
    );

    let cases: [(&str, &str); 2] = [
        ("verbatim_element_shader_prelude", &verbatim_el),
        ("size_attr_raw_struct_rmw_switch_continuing", SIZE_ATTR_AND_RAW_STRUCT_RMW_SHADER),
    ];

    for (name, src) in cases {
        let msl = compile_to_msl(src, &MslOptions::default())
            .unwrap_or_else(|e| panic!("{name}: MSL failed: {e}"));
        let hlsl = compile_to_hlsl(src, &HlslOptions::default())
            .unwrap_or_else(|e| panic!("{name}: HLSL failed: {e}"));
        let spv = compile_to_spv(src, &SpvOptions::default())
            .unwrap_or_else(|e| panic!("{name}: SPIR-V failed: {e}"));

        if name == "size_attr_raw_struct_rmw_switch_continuing" {
            // P1.4: `@size(16) a: f32, b: f32` must emit 12 bytes of gap padding between a and b!
            assert!(
                msl.source.contains("uint8_t _pad_0[12];"),
                "MSL missing @size(16) pad:\n{}",
                msl.source
            );
            assert!(
                hlsl.source.contains("uint _pad_0;") && hlsl.source.contains("uint _pad_2;"),
                "HLSL missing @size(16) pad:\n{}",
                hlsl.source
            );
            // P1.5: Raw storage struct helpers & RMW `++`/`--` lowered to .Store/.Load
            assert!(hlsl.source.contains("_rune_load_ro_StorageItem("), "HLSL:\n{}", hlsl.source);
            assert!(hlsl.source.contains("_rune_store_StorageItem("), "HLSL:\n{}", hlsl.source);
            assert!(
                !hlsl.source.contains("counters[id.x]++"),
                "HLSL must lower ++ on raw storage:\n{}",
                hlsl.source
            );
            // P2.1: `continue` inside `switch` inside `continuing` loop propagates out of switch
            assert!(msl.source.contains("if (_rune_cont) { break; }"), "MSL:\n{}", msl.source);
            assert!(hlsl.source.contains("if (_rune_cont) { break; }"), "HLSL:\n{}", hlsl.source);
        }

        verify_spirv_with_spirv_val(name, &spv);
        verify_msl_with_xcrun(name, &msl.source);
        verify_hlsl_with_fxc(name, &hlsl.source, &hlsl.entry_points);
    }
}

#[test]
fn body_type_checks_parser_depth_and_vulkan_hook_compile() {
    // P1.3: type mismatches in initializers, conditions, assignments, and function call args
    assert!(parse_and_validate("@compute @workgroup_size(1) fn f() { let x: u32 = 1.0; }").is_err());
    assert!(parse_and_validate("@compute @workgroup_size(1) fn f() { var x: f32 = true; }").is_err());
    assert!(parse_and_validate("@compute @workgroup_size(1) fn f() { var x: u32 = 0u; x = 1.5; }").is_err());
    assert!(parse_and_validate("@compute @workgroup_size(1) fn f() { if (42) {} }").is_err());
    assert!(parse_and_validate("@compute @workgroup_size(1) fn f() { while (1.0) {} }").is_err());
    assert!(parse_and_validate("fn h(a: u32) -> u32 { return a; } @compute @workgroup_size(1) fn f() { let _x = h(1.5); }").is_err());

    // P1.6: deep `else if` chain and deep `[index]` nesting hit MAX_PARSE_DEPTH cleanly
    let mut deep_else_if = String::from("@compute @workgroup_size(1) fn f() { if (true) {} ");
    for _ in 0..160 {
        deep_else_if.push_str("else if (false) {} ");
    }
    deep_else_if.push('}');
    let err = parse_and_validate(&deep_else_if).expect_err("160-deep else-if must fail cleanly");
    assert!(err.message.contains("nesting depth"), "unexpected error: {err}");

    let mut deep_idx = String::from(
        "@group(0) @binding(0) var<storage> a: array<u32>; @compute @workgroup_size(1) fn f() { let x = ",
    );
    for _ in 0..160 {
        deep_idx.push_str("a[");
    }
    deep_idx.push_str("0u");
    for _ in 0..160 {
        deep_idx.push(']');
    }
    deep_idx.push_str("; }");
    let err = parse_and_validate(&deep_idx).expect_err("160-deep index must fail cleanly");
    assert!(err.message.contains("nesting depth"), "unexpected error: {err}");

    // P1.1: Vulkan custom-shader hook compiles non-builtin WGSL with overrides via compile_wgsl_to_spirv
    let _ = register_runtime_hooks();
    let custom = r#"
        override SCALE: f32 = 1.0;
        @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
            return vec4<f32>(f32(i & 1u) * SCALE, f32(i >> 1u), 0.0, 1.0);
        }
        @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(SCALE, 0.0, 0.0, 1.0); }
    "#;
    assert!(crate::builtin_spv::lookup_builtin_spv(custom).is_none());
    let words = super::compile_wgsl_to_spirv(custom, &[("SCALE", 2.0)])
        .expect("runtime hook must be registered")
        .expect("custom WGSL must compile to SPIR-V");
    verify_spirv_with_spirv_val("vulkan_custom_hook", &words);
}
#[test]
fn translates_workgroup_threadgroup_and_atomics_to_msl() {
    let field_src = r#"
const MAX_LOCAL: u32 = 256u;

struct Frame { counts: vec4<u32>, size: vec2<u32>, pad: vec2<u32> }
@group(0) @binding(0) var<uniform> F: Frame;
@group(0) @binding(1) var<storage, read> prims: array<u32>;
@group(0) @binding(2) var out_field: texture_storage_2d<rgba16float, write>;

var<workgroup> local_ids: array<u32, MAX_LOCAL>;
var<workgroup> local_n: atomic<u32>;

@compute @workgroup_size(16, 16)
fn main(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_index) li: u32,
    @builtin(workgroup_id) wid: vec3<u32>,
) {
    if (li == 0u) {
        atomicStore(&local_n, 0u);
    }
    workgroupBarrier();
    let i = wid.x * MAX_LOCAL + li;
    if (i < F.counts.x) {
        let k = atomicAdd(&local_n, 1u);
        if (k < MAX_LOCAL) {
            local_ids[k] = prims[i];
        }
    }
    workgroupBarrier();
    let count = min(atomicLoad(&local_n), MAX_LOCAL);
    if (gid.x < F.size.x && gid.y < F.size.y) {
        var acc = 0.0;
        for (var k = 0u; k < count; k = k + 1u) {
            acc = acc + f32(local_ids[k]);
        }
        textureStore(out_field, gid.xy, vec4<f32>(acc, 0.0, 0.0, 1.0));
    }
}
"#;
    let msl = compile_to_msl(field_src, &MslOptions::default())
        .expect("field.wgsl with var<workgroup> must translate to MSL");
    assert!(
        msl.source.contains("threadgroup metal::array<uint, 256>* _tg_local_ids [[threadgroup(0)]]"),
        "expected threadgroup array param in MSL:\n{}",
        msl.source
    );
    assert!(
        msl.source.contains("threadgroup atomic_uint* _tg_local_n [[threadgroup(1)]]"),
        "expected threadgroup atomic_uint param in MSL:\n{}",
        msl.source
    );
    assert!(msl.source.contains("atomic_store_explicit((&local_n), 0u, memory_order_relaxed)"));
    assert!(msl.source.contains("atomic_fetch_add_explicit((&local_n), 1u, memory_order_relaxed)"));
    assert!(msl.source.contains("atomic_load_explicit((&local_n), memory_order_relaxed)"));
    assert!(msl.source.contains("threadgroup_barrier(mem_flags::mem_threadgroup)"));

    verify_msl_with_xcrun("field_workgroup", &msl.source);
}
