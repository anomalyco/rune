use crate::glass::{Glass, GlassLight, GlassU};
use crate::resolve::{FRAME_FLAG_ALPHA_PREMUL, FRAME_FLAG_ENCODE_SRGB, FRAME_FLAG_RESOLVE_LINEAR, SHOULDER_KNEE};
use crate::{Cascade, FLAG_EMISSIVE, FLAG_GI_HINT, FLAG_OCCLUDER, FLAG_RAISED, FLAG_UNLIT, FrameU, Light, Prim};

#[test]
fn wgsl_uniform_storage_and_flags_match_rust() {
    use rune_gpu::naga::{Expression, Literal, Module, TypeInner, front::wgsl, proc::Layouter, valid::{Capabilities, ValidationFlags, Validator}};

    let parse = |label: &str, source: &str| -> (Module, Layouter) {
        let module = wgsl::parse_str(source).unwrap_or_else(|e| panic!("{label}: {}", e.emit_to_string(source)));
        Validator::new(ValidationFlags::all(), Capabilities::default())
            .validate(&module)
            .unwrap_or_else(|e| panic!("{label}: {e}"));
        let mut layouter = Layouter::default();
        layouter.update(module.to_ctx()).unwrap_or_else(|e| panic!("{label}: {e}"));
        (module, layouter)
    };

    let check_struct = |label: &str, module: &Module, layouter: &Layouter, name: &str, size: usize, expected: &[(&str, usize)]| {
        let (handle, ty) = module
            .types
            .iter()
            .find(|(_, t)| t.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("{label}: WGSL struct {name} not found"));
        assert_eq!(layouter[handle].size as usize, size, "{label} {name} size");
        let TypeInner::Struct { members, span } = &ty.inner else { panic!("{label}: {name} is not a struct") };
        assert_eq!(*span as usize, size, "{label} {name} span");
        assert_eq!(members.len(), expected.len(), "{label} {name} member count");
        for (member, &(field, offset)) in members.iter().zip(expected) {
            assert_eq!(member.name.as_deref(), Some(field), "{label} {name}.{field} name");
            assert_eq!(member.offset as usize, offset, "{label} {name}.{field} offset");
        }
    };

    let check_u32_const = |label: &str, module: &Module, name: &str, expected: u32| {
        let (_, c) = module
            .constants
            .iter()
            .find(|(_, c)| c.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("{label}: WGSL const {name} not found"));
        match module.global_expressions[c.init] {
            Expression::Literal(Literal::U32(val)) => assert_eq!(val, expected, "{label} const {name}"),
            ref other => panic!("{label}: const {name} is {other:?}, expected u32 literal"),
        }
    };

    let gbuf_src = format!("{}\n{}", crate::gpu::COMMON, include_str!("shaders/gbuffer.wgsl"));
    let (gbuf_mod, gbuf_layout) = parse("common+gbuffer.wgsl", &gbuf_src);
    check_struct(
        "common.wgsl",
        &gbuf_mod,
        &gbuf_layout,
        "Frame",
        std::mem::size_of::<FrameU>(),
        &[
            ("sf", std::mem::offset_of!(FrameU, sf)),
            ("gs", std::mem::offset_of!(FrameU, gs)),
            ("ambient", std::mem::offset_of!(FrameU, ambient)),
            ("counts", std::mem::offset_of!(FrameU, counts)),
            ("misc", std::mem::offset_of!(FrameU, misc)),
            ("text", std::mem::offset_of!(FrameU, text)),
            ("gi", std::mem::offset_of!(FrameU, gi)),
            ("bg", std::mem::offset_of!(FrameU, bg)),
            ("ext", std::mem::offset_of!(FrameU, ext)),
        ],
    );
    check_struct(
        "common.wgsl",
        &gbuf_mod,
        &gbuf_layout,
        "Prim",
        std::mem::size_of::<Prim>(),
        &[
            ("rect", std::mem::offset_of!(Prim, rect)),
            ("radii", std::mem::offset_of!(Prim, radii)),
            ("z", std::mem::offset_of!(Prim, z)),
            ("mat", std::mem::offset_of!(Prim, mat)),
            ("emit", std::mem::offset_of!(Prim, emit)),
            ("albedo", std::mem::offset_of!(Prim, albedo)),
        ],
    );
    check_struct(
        "common.wgsl",
        &gbuf_mod,
        &gbuf_layout,
        "Light",
        std::mem::size_of::<Light>(),
        &[
            ("pos", std::mem::offset_of!(Light, pos)),
            ("color", std::mem::offset_of!(Light, color)),
            ("axis", std::mem::offset_of!(Light, axis)),
            ("extra", std::mem::offset_of!(Light, extra)),
        ],
    );
    check_u32_const("common.wgsl", &gbuf_mod, "F_OCC", FLAG_OCCLUDER);
    check_u32_const("common.wgsl", &gbuf_mod, "F_EMIT", FLAG_EMISSIVE);
    check_u32_const("common.wgsl", &gbuf_mod, "F_RAISED", FLAG_RAISED);
    check_u32_const("common.wgsl", &gbuf_mod, "F_HINT", FLAG_GI_HINT);
    check_u32_const("common.wgsl", &gbuf_mod, "F_UNLIT", FLAG_UNLIT);

    let field_src = format!("{}\n{}", crate::gpu::COMMON, include_str!("shaders/field.wgsl"));
    let (field_mod, _) = parse("common+field.wgsl", &field_src);
    check_u32_const("field.wgsl", &field_mod, "MAX_LOCAL", 256);
    let field_ep = field_mod
        .entry_points
        .iter()
        .find(|e| e.name == "main")
        .expect("field.wgsl must define compute entry point main");
    assert_eq!(field_ep.stage, rune_gpu::naga::ShaderStage::Compute);
    assert_eq!(field_ep.workgroup_size, [16, 16, 1]);
    assert_eq!(
        field_ep.workgroup_size[0] * field_ep.workgroup_size[1] * field_ep.workgroup_size[2],
        256,
        "field.wgsl batch streaming requires workgroup size == MAX_LOCAL so local_ids cannot overflow"
    );

    let check_f32_const = |label: &str, module: &Module, name: &str, expected: f32| {
        let (_, c) = module
            .constants
            .iter()
            .find(|(_, c)| c.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("{label}: WGSL const {name} not found"));
        match module.global_expressions[c.init] {
            Expression::Literal(Literal::F32(val)) => {
                assert_eq!(val.to_bits(), expected.to_bits(), "{label} const {name}");
            }
            Expression::Literal(Literal::AbstractFloat(val)) => {
                assert_eq!((val as f32).to_bits(), expected.to_bits(), "{label} const {name}");
            }
            ref other => panic!("{label}: const {name} is {other:?}, expected f32 literal"),
        }
    };

    let comp_src = format!("{}\n{}", crate::gpu::COMMON, include_str!("shaders/composite.wgsl"));
    let (comp_mod, _) = parse("common+composite.wgsl", &comp_src);
    check_u32_const("composite.wgsl", &comp_mod, "F_ENCODE_SRGB", FRAME_FLAG_ENCODE_SRGB);
    check_u32_const("composite.wgsl", &comp_mod, "F_RESOLVE_LINEAR", FRAME_FLAG_RESOLVE_LINEAR);
    check_u32_const("composite.wgsl", &comp_mod, "F_ALPHA_PREMUL", FRAME_FLAG_ALPHA_PREMUL);
    check_f32_const("composite.wgsl", &comp_mod, "SHOULDER_KNEE", SHOULDER_KNEE);

    let gi_src = format!("{}\n{}", crate::gpu::COMMON, crate::gpu::gi_section("cascades"));
    let (gi_mod, gi_layout) = parse("common+gi(cascades).wgsl", &gi_src);
    check_struct(
        "gi.wgsl",
        &gi_mod,
        &gi_layout,
        "Cascade",
        std::mem::size_of::<Cascade>(),
        &[
            ("n", std::mem::offset_of!(Cascade, n)),
            ("count", std::mem::offset_of!(Cascade, count)),
            ("merge", std::mem::offset_of!(Cascade, merge)),
            ("pad1", std::mem::offset_of!(Cascade, pad1)),
        ],
    );

    let glass_src = crate::glass::section("glass");
    let (glass_mod, glass_layout) = parse("glass.wgsl", glass_src);
    check_struct(
        "glass.wgsl",
        &glass_mod,
        &glass_layout,
        "U",
        std::mem::size_of::<GlassU>(),
        &[
            ("size", std::mem::offset_of!(GlassU, size)),
            ("misc", std::mem::offset_of!(GlassU, misc)),
            ("shadow", std::mem::offset_of!(GlassU, shadow)),
        ],
    );
    check_struct(
        "glass.wgsl",
        &glass_mod,
        &glass_layout,
        "Glass",
        std::mem::size_of::<Glass>(),
        &[
            ("a", std::mem::offset_of!(Glass, a)),
            ("b", std::mem::offset_of!(Glass, b)),
            ("r", std::mem::offset_of!(Glass, r)),
            ("p0", std::mem::offset_of!(Glass, p0)),
            ("p1", std::mem::offset_of!(Glass, p1)),
            ("tint", std::mem::offset_of!(Glass, tint)),
        ],
    );
    check_struct(
        "glass.wgsl",
        &glass_mod,
        &glass_layout,
        "GLight",
        std::mem::size_of::<GlassLight>(),
        &[
            ("pos", std::mem::offset_of!(GlassLight, pos)),
            ("color", std::mem::offset_of!(GlassLight, color)),
        ],
    );

    let pyr_src = crate::glass::section("pyramid");
    let (pyr_mod, _) = parse("glass.wgsl (pyramid)", pyr_src);
    assert!(
        pyr_mod.entry_points.iter().any(|e| e.name == "vs_down"),
        "glass.wgsl (pyramid) must define vertex entry point vs_down"
    );
    let fs_down = pyr_mod
        .entry_points
        .iter()
        .find(|e| e.name == "fs_down")
        .expect("glass.wgsl (pyramid) must define fs_down");
    assert!(
        !pyr_src.contains("pos.xy * 2.0"),
        "fs_down must sample via interpolated in.uv rather than pos.xy * 2.0 / sz"
    );
    let has_uv_input = fs_down.function.arguments.iter().any(|arg| {
        matches!(
            &pyr_mod.types[arg.ty].inner,
            TypeInner::Struct { members, .. }
                if members.iter().any(|m| matches!(m.binding, Some(rune_gpu::naga::Binding::Location { location: 0, .. })))
        )
    });
    assert!(has_uv_input, "fs_down must accept interpolated @location(0) uv from vs_down");

    // Ensure crates/rune-gpu/src/metal/shader_tests.rs's prepended `fn vs` wrapper still validates cleanly.
    let legacy_wrapped = format!(
        "@vertex\nfn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {{\n    let uv = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));\n    return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);\n}}\n{pyr_src}"
    );
    let (wrapped_mod, _) = parse("glass.wgsl (pyramid wrapped)", &legacy_wrapped);
    assert_eq!(wrapped_mod.entry_points.len(), 3, "wrapped pyramid module should keep vs, vs_down, and fs_down");

    // Validate the reel example's bloom section uses interpolated UVs for both down and up passes.
    let reel = include_str!("../examples/reel/reel.wgsl");
    let (_, rest) = reel.split_once("// ---- bloom ----").expect("reel bloom section");
    let (bloom, _) = rest.split_once("// ---- per-probe mean of a cascade level ----").expect("reel bloom end");
    let (bloom_mod, _) = parse("reel.wgsl (bloom)", bloom);
    for ep in ["vs_b", "fs_bdown", "fs_bup"] {
        assert!(bloom_mod.entry_points.iter().any(|e| e.name == ep), "reel.wgsl (bloom) missing {ep}");
    }
    assert!(!bloom.contains("pos.xy * 2.0"), "reel fs_bdown must use interpolated in.uv");
    assert!(!bloom.contains("pos.xy * 0.5"), "reel fs_bup must use interpolated in.uv");
}

#[test]
fn cpu_field_keeps_primitives_past_256_and_breaks_ties_by_lowest_index() {
    let mut prims: Vec<Prim> = (0..600)
        .map(|i| Prim::rect(2.0 + (i % 6) as f32, 2.0 + ((i / 6) % 6) as f32, 4.0, 4.0).floating(1.0, 5.0))
        .collect();
    prims[260] = Prim::rect(40.0, 24.0, 20.0, 20.0).floating(7.0, 19.0);
    prims[540] = Prim::rect(40.0, 24.0, 20.0, 20.0).floating(30.0, 50.0);
    assert_eq!(crate::cpu::field(&prims, [49.0, 33.0]), [-9.0, 7.0, 19.0]);
}
