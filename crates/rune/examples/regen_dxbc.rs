//! Rewrites the precompiled DX12 uber shader (`uber.vs.dxbc`, `uber.fs.dxbc`, the subpixel
//! variant's `uber.vs-dual.dxbc` and `uber.fs-dual.dxbc`, the fragments pinned to one kind each
//! (`uber.fs-k0.dxbc`, `-k1`, `-k2`, `-k6`, `-k2-atlas`, `-k7`, `-k8`), and `src/uber/dxbc_hash.rs`), the
//! compact gray-glyph pass (`glyph_compact.{vs,fs}.dxbc`), and the core/FX passes in
//! `src/uber/pass_dxbc_hash.rs` and `src/uber/fx_pass_dxbc_hash.rs`, after `shader.wgsl`, `clip.wgsl`, `outline.wgsl`, `glyph_compact.wgsl`, the uber layout or wgpu
//! changes, without building Rune's unit tests: `cargo run -p rune --example regen_dxbc` on
//! Windows: the one way to regenerate them, since it writes every file, the pinned fragments and
//! their hashes (`src/render/uber/dxbc_pinned_hash.rs`) included. It makes the uber pipeline from
//! WGSL on a DX12 device, takes the HLSL wgpu-hal logs, and compiles it with FXC as wgpu-hal does.
//! `uber_dxbc_is_fresh` and `pass_dxbc_is_fresh` check the full set of bytecode and hashes;
//! the build also checks pinned fragments (`render/dxbc.rs` `PINNED_FRESH`) so one compiled from
//! other WGSL, or beside another vertex stage, isn't used.

#![allow(unsafe_code)]

#[cfg(target_os = "windows")]
fn main() {
    // The bytecode in the tree may match nothing now; make the pipeline from WGSL either way.
    // SAFETY: set before any other thread starts.
    unsafe { std::env::set_var("RUNE_DISABLE_DXBC", "1") };
    rune_log::set_logger(&Capture).expect("the only logger");
    rune_log::set_max_level(rune_log::LevelFilter::Debug);
    let gpu = rune::render::Gpu::headless();
    let mut renderer = rune::render::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    let uber_logged = HLSL.lock().unwrap().len();
    // The subpixel variant (render/variant.rs `dual_wgsl`): FXC takes about a minute for it.
    renderer.compile_subpixel_now(&gpu.device).expect("the subpixel pipeline compiles");
    // The frame pass's pipelines pinned to one kind each (render/variant.rs `DXBC_PINNED`),
    // including outline-free Classic atlas-glyph (`k2-atlas`), image (`k7`), and layer (`k8`).
    let pinned_logged: Vec<(_, usize)> = rune::render::DXBC_PINNED.iter().map(|&spec| {
        let at = HLSL.lock().unwrap().len();
        if spec.classic {
            renderer.compile_pinned_classic_now(&gpu.device, spec.kind).expect("the pinned classic pipeline compiles");
        } else {
            renderer.compile_pinned_now(&gpu.device, spec.kind).expect("the pinned pipeline compiles");
        }
        (spec, at)
    }).collect();
    drop(renderer);
    let logged = HLSL.lock().unwrap();
    let stage = |logged: &[String], name: &str| {
        let text = logged.iter().rev().find(|text| text.starts_with(&format!("Naga generated shader for \"{name}\"")))
            .unwrap_or_else(|| panic!("wgpu logged no HLSL for {name}: is the device DX12 with FXC?"));
        text.split_once(":\n").unwrap().1.to_owned()
    };
    let (vertex, fragment) = (stage(&logged[..uber_logged], "vs"), stage(&logged[..uber_logged], "fs"));
    let dual_end = pinned_logged.first().map_or(logged.len(), |p| p.1);
    let (dual_vertex, dual_fragment) = (stage(&logged[uber_logged..dual_end], "vs"), stage(&logged[uber_logged..dual_end], "fs"));
    let (vs, fs) = (fxc(&vertex, "vs", "vs_5_1"), fxc(&fragment, "fs", "ps_5_1"));
    let started = rune::time::now();
    let (_vs_dual, fs_dual) = (fxc(&dual_vertex, "vs", "vs_5_1"), fxc(&dual_fragment, "fs", "ps_5_1"));
    println!("FXC took {:.1} s for the subpixel variant", started.elapsed().as_secs_f64());
    // The hash the build took of the WGSL it joined, CRLF read as LF (crates/rune/build.rs).
    let (_, wgsl, abi) = rune::render::uber_shader_identity();
    let hlsl = rune_core::blake3::hash(format!("{vertex}\0{fragment}").as_bytes()).to_hex();
    let root = env!("CARGO_MANIFEST_DIR");
    let core_root = format!("{root}/../rune-render-core");
    let fx_root = format!("{root}/../rune-render-fx");
    let dxbc_dir = format!("{core_root}/shaders/dxbc");
    let fx_dxbc_dir = format!("{fx_root}/shaders/dxbc");
    std::fs::create_dir_all(&dxbc_dir).unwrap();
    std::fs::create_dir_all(&fx_dxbc_dir).unwrap();
    // Uber and pinned DXBC bytecode now lives solely in `crates/rune-gpu/src/shaders/uber_dx12.dxbc`
    // (regenerated via `scripts/precompile-dxbc-shaders.ps1`); only the metadata hashes below are updated.
    // Each pinned fragment beside the shared vertex stage (render/dxbc.rs `uber_pinned_slot`), and its file's BLAKE3.
    let mut pinned_fs = Vec::new();
    for (n, &(spec, at)) in pinned_logged.iter().enumerate() {
        let end = pinned_logged.get(n + 1).map_or(logged.len(), |p| p.1);
        let started = rune::time::now();
        let fs_pinned = fxc(&stage(&logged[at..end], "fs"), "fs", "ps_5_1");
        let tag = spec.tag;
        pinned_fs.push(format!("\"{}\"", rune_core::blake3::hash(&fs_pinned).to_hex()));
        println!("pinned {tag} {} bytes (FXC {:.1} s)", fs_pinned.len(), started.elapsed().as_secs_f64());
    }
    let dual = rune_core::blake3::hash(format!("{dual_vertex}\0{dual_fragment}").as_bytes()).to_hex();
    std::fs::write(format!("{core_root}/src/uber/dxbc_hash.rs"), format!(
        "// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:\n\
         // it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.\n\
         pub const UBER_DXBC_WGSL_BLAKE3: &str = \"{wgsl}\";\n\
         pub const UBER_DXBC_ABI_FNV64: u64 = {abi:#018x};\n\
         #[cfg(any(test, feature = \"test-hooks\"))]\npub const UBER_DXBC_HLSL_BLAKE3: &str = \"{hlsl}\";\n\
         #[cfg(any(test, feature = \"test-hooks\"))]\npub const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = \"{dual}\";\n")).unwrap();
    // What each pinned fragment was compiled from, and the bytes it was compiled beside: render/dxbc.rs uses one only
    // while build.rs finds the same WGSL hash and the same two files (`PINNED_FRESH`).
    let pinned_wgsl: Vec<String> = pinned_logged.iter()
        .map(|&(spec, _)| format!("\"{}\"", rune::render::pinned_spec_wgsl_blake3(spec).expect("shader.wgsl's PINNED_KIND"))).collect();
    let pinned_vs = rune_core::blake3::hash(&vs).to_hex();
    let pinned_names: Vec<String> = pinned_logged.iter().map(|&(spec, _)| spec.tag.to_owned()).collect();
    std::fs::write(format!("{core_root}/src/uber/dxbc_pinned_hash.rs"), format!(
        "// Written by `cargo run -p rune --example regen_dxbc` on Windows with uber.fs-{names}.dxbc; nothing else writes them.\n\
         /// BLAKE3 of the WGSL each pinned fragment was compiled from (render/variant.rs `DXBC_PINNED` order).\n\
         pub const UBER_DXBC_PINNED_WGSL_BLAKE3: [&str; {n}] = [{}];\n\
         /// BLAKE3 of each pinned fragment's file, and of the `uber.vs.dxbc` it was compiled beside.\n\
         pub const UBER_DXBC_PINNED_FS_BLAKE3: [&str; {n}] = [{}];\n\
         pub const UBER_DXBC_PINNED_VS_BLAKE3: &str = \"{pinned_vs}\";\n",
        pinned_wgsl.join(", "), pinned_fs.join(", "), names = pinned_names.join("/"), n = pinned_wgsl.len())).unwrap();
    println!("uber.vs.dxbc {} bytes, uber.fs.dxbc {} bytes, uber.fs-dual.dxbc {} bytes, WGSL {wgsl}", vs.len(), fs.len(), fs_dual.len());
    drop(logged);

    // The other built-in passes, each made once from its WGSL (render/dxbc.rs loads them).
    let start = HLSL.lock().unwrap().len();
    rune::render::make_straight_alpha(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    let logged = HLSL.lock().unwrap();
    let (alpha_vs, alpha_fs) = (fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"), fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"));
    std::fs::write(format!("{dxbc_dir}/alpha.vs.dxbc"), &alpha_vs).unwrap();
    std::fs::write(format!("{dxbc_dir}/alpha.fs.dxbc"), &alpha_fs).unwrap();
    let alpha_wgsl = rune_core::blake3::hash(std::fs::read_to_string(format!("{core_root}/src/shaders/surface_alpha.wgsl")).unwrap().replace("\r\n", "\n").as_bytes()).to_hex();
    println!("alpha.vs.dxbc {} bytes, alpha.fs.dxbc {} bytes, WGSL {alpha_wgsl}", alpha_vs.len(), alpha_fs.len());
    drop(logged);

    // The layer blur: one vertex stage, and a fragment stage per `layer_blur::MODES` entry, in its order.
    let start = HLSL.lock().unwrap().len();
    rune::render::make_layer_blur(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let fragments: Vec<&String> = logged[start..].iter().filter(|text| text.starts_with("Naga generated shader for \"fs\"")).collect();
    assert_eq!(fragments.len(), 5, "the layer blur makes five pipelines");
    let blur_vs = fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1");
    std::fs::write(format!("{fx_dxbc_dir}/layer_blur.vs.dxbc"), &blur_vs).unwrap();
    for (i, text) in fragments.iter().enumerate() {
        let fs = fxc(text.split_once(":\n").unwrap().1, "fs", "ps_5_1");
        std::fs::write(format!("{fx_dxbc_dir}/layer_blur.fs{i}.dxbc"), &fs).unwrap();
    }
    let blur_wgsl = rune_core::blake3::hash(std::fs::read_to_string(format!("{fx_root}/src/shaders/layer_blur.wgsl")).unwrap().replace("\r\n", "\n").as_bytes()).to_hex();
    println!("layer_blur.vs.dxbc {} bytes and 5 fragment variants, WGSL {blur_wgsl}", blur_vs.len());

    drop(logged);

    // The backdrop blur: its down and up passes (one vertex stage, `fs_down`, `fs_up`), then its
    // composite (`vs`, `fs`), made after a renderer whose own uber logs come first.
    let renderer = rune::render::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    let start = HLSL.lock().unwrap().len();
    renderer.make_backdrop_blur(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let named = |name: &str| logged[start..].iter().filter(|text| text.starts_with(&format!("Naga generated shader for \"{name}\""))).map(|text| text.split_once(":\n").unwrap().1.to_owned()).collect::<Vec<_>>();
    let (vertices, down, up, fragments) = (named("vs"), named("fs_down"), named("fs_up"), named("fs"));
    assert!(vertices.len() >= 2 && down.len() == 1 && up.len() == 1 && !fragments.is_empty(), "the backdrop blur logged {} vs, {} fs_down, {} fs_up, {} fs", vertices.len(), down.len(), up.len(), fragments.len());
    let backdrop = [("backdrop_blur.vs", fxc(&vertices[0], "vs", "vs_5_1")), ("backdrop_blur.fs_down", fxc(&down[0], "fs_down", "ps_5_1")),
        ("backdrop_blur.fs_up", fxc(&up[0], "fs_up", "ps_5_1")), ("backdrop_composite.vs", fxc(vertices.last().unwrap(), "vs", "vs_5_1")),
        ("backdrop_composite.fs", fxc(&fragments[0], "fs", "ps_5_1"))];
    for (name, blob) in &backdrop {
        std::fs::write(format!("{fx_dxbc_dir}/{name}.dxbc"), blob).unwrap();
    }
    let read = |path: &str| {
        let dir = if matches!(path, "layer_blur.wgsl" | "backdrop_blur.wgsl" | "backdrop_composite.wgsl" | "blur_atlas.wgsl" | "blur_atlas_composite.wgsl") {
            &fx_root
        } else {
            &core_root
        };
        std::fs::read_to_string(format!("{dir}/src/shaders/{path}")).unwrap().replace("\r\n", "\n")
    };
    let blur_wgsl_hash = rune_core::blake3::hash(read("backdrop_blur.wgsl").as_bytes()).to_hex();
    let composite_wgsl_hash = rune_core::blake3::hash(format!("{}\n{}", read("clip.wgsl"), read("backdrop_composite.wgsl")).as_bytes()).to_hex();
    println!("backdrop blur: {} bytes in 5 stages, WGSL {blur_wgsl_hash} and {composite_wgsl_hash}", backdrop.iter().map(|(_, b)| b.len()).sum::<usize>());

    drop(logged);

    // The 24 B compact gray-glyph pass (`clip.wgsl` + `glyph_compact.wgsl`), sharing Windfoil's group 0 layout.
    let start = HLSL.lock().unwrap().len();
    renderer.make_compact_glyph(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (compact_vs, compact_fs) = (
        fxc(&stage(&logged[start..], "vs_glyph_compact"), "vs_glyph_compact", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs_glyph_compact"), "fs_glyph_compact", "ps_5_1"),
    );
    std::fs::write(format!("{dxbc_dir}/glyph_compact.vs.dxbc"), &compact_vs).unwrap();
    std::fs::write(format!("{dxbc_dir}/glyph_compact.fs.dxbc"), &compact_fs).unwrap();
    let clip_src = read("clip.wgsl");
    let glyph_compact_wgsl =
        rune_core::blake3::hash(format!("{clip_src}\n{}", read("glyph_compact.wgsl")).as_bytes()).to_hex();
    let glyph_compact_vs = rune_core::blake3::hash(&compact_vs).to_hex();
    let glyph_compact_fs = rune_core::blake3::hash(&compact_fs).to_hex();
    let glyph_compact_abi = rune::render::glyph_compact_abi_hash();
    println!("glyph_compact.vs.dxbc {} bytes, glyph_compact.fs.dxbc {} bytes, WGSL {glyph_compact_wgsl}, ABI {glyph_compact_abi:#018x}", compact_vs.len(), compact_fs.len());

    drop(logged);

    // Single-source grayscale fallback for packed 3-texel LCD runs (`fs_glyph_compact_lcd_gray`),
    // sharing `glyph_compact.vs.dxbc`.
    let start = HLSL.lock().unwrap().len();
    renderer.make_compact_glyph_lcd_gray(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let compact_lcd_gray_fs = fxc(
        &stage(&logged[start..], "fs_glyph_compact_lcd_gray"),
        "fs_glyph_compact_lcd_gray",
        "ps_5_1",
    );
    std::fs::write(format!("{dxbc_dir}/glyph_compact_lcd_gray.fs.dxbc"), &compact_lcd_gray_fs).unwrap();
    let glyph_compact_lcd_gray_fs = rune_core::blake3::hash(&compact_lcd_gray_fs).to_hex();
    println!("glyph_compact_lcd_gray.fs.dxbc {} bytes, WGSL {glyph_compact_wgsl}, ABI {glyph_compact_abi:#018x}", compact_lcd_gray_fs.len());

    drop(logged);

    // Standalone SIMD32 unfaded 24 B compact gray-glyph pass (`glyph_compact_unfaded.wgsl`).
    let start = HLSL.lock().unwrap().len();
    renderer.make_compact_glyph_unfaded(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (compact_unfaded_vs, compact_unfaded_fs) = (
        fxc(&stage(&logged[start..], "vs_glyph_compact_unfaded"), "vs_glyph_compact_unfaded", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs_glyph_compact_unfaded"), "fs_glyph_compact_unfaded", "ps_5_1"),
    );
    std::fs::write(format!("{dxbc_dir}/glyph_compact_unfaded.vs.dxbc"), &compact_unfaded_vs).unwrap();
    std::fs::write(format!("{dxbc_dir}/glyph_compact_unfaded.fs.dxbc"), &compact_unfaded_fs).unwrap();
    let glyph_compact_unfaded_wgsl = rune_core::blake3::hash(read("glyph_compact_unfaded.wgsl").as_bytes()).to_hex();
    let glyph_compact_unfaded_vs = rune_core::blake3::hash(&compact_unfaded_vs).to_hex();
    let glyph_compact_unfaded_fs = rune_core::blake3::hash(&compact_unfaded_fs).to_hex();
    println!("glyph_compact_unfaded.vs.dxbc {} bytes, glyph_compact_unfaded.fs.dxbc {} bytes, WGSL {glyph_compact_unfaded_wgsl}, ABI {glyph_compact_abi:#018x}", compact_unfaded_vs.len(), compact_unfaded_fs.len());

    drop(logged);

    // The write-only flat opaque rect pass (`rect_opaque.wgsl`), sharing Windfoil's group 0 layout.
    let start = HLSL.lock().unwrap().len();
    renderer.make_rect_opaque(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (rect_opaque_vs, rect_opaque_fs) = (
        fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"),
    );
    std::fs::write(format!("{dxbc_dir}/rect_opaque.vs.dxbc"), &rect_opaque_vs).unwrap();
    std::fs::write(format!("{dxbc_dir}/rect_opaque.fs.dxbc"), &rect_opaque_fs).unwrap();
    let rect_opaque_wgsl = rune_core::blake3::hash(read("rect_opaque.wgsl").as_bytes()).to_hex();
    let rect_opaque_vs_hash = rune_core::blake3::hash(&rect_opaque_vs).to_hex();
    let rect_opaque_fs_hash = rune_core::blake3::hash(&rect_opaque_fs).to_hex();
    println!("rect_opaque.vs.dxbc {} bytes, rect_opaque.fs.dxbc {} bytes, WGSL {rect_opaque_wgsl}, ABI {abi:#018x}", rect_opaque_vs.len(), rect_opaque_fs.len());

    drop(logged);

    // The fast solid/circular-rounded rect pass (`rect_fast.wgsl`), sharing Windfoil's group 0 layout.
    let start = HLSL.lock().unwrap().len();
    renderer.make_rect_fast(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (rect_fast_vs, rect_fast_fs) = (
        fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"),
    );
    std::fs::write(format!("{dxbc_dir}/rect_fast.vs.dxbc"), &rect_fast_vs).unwrap();
    std::fs::write(format!("{dxbc_dir}/rect_fast.fs.dxbc"), &rect_fast_fs).unwrap();
    let rect_fast_wgsl = rune_core::blake3::hash(read("rect_fast.wgsl").as_bytes()).to_hex();
    let rect_fast_vs_hash = rune_core::blake3::hash(&rect_fast_vs).to_hex();
    let rect_fast_fs_hash = rune_core::blake3::hash(&rect_fast_fs).to_hex();
    println!("rect_fast.vs.dxbc {} bytes, rect_fast.fs.dxbc {} bytes, WGSL {rect_fast_wgsl}, ABI {abi:#018x}", rect_fast_vs.len(), rect_fast_fs.len());

    drop(logged);

    // The fast clamped premultiplied `Kind::Image` pass (`image_fast.wgsl`), sharing Windfoil's group 0 layout.
    let start = HLSL.lock().unwrap().len();
    renderer.make_image_fast(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (image_fast_vs, image_fast_fs) = (
        fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"),
    );
    std::fs::write(format!("{dxbc_dir}/image_fast.vs.dxbc"), &image_fast_vs).unwrap();
    std::fs::write(format!("{dxbc_dir}/image_fast.fs.dxbc"), &image_fast_fs).unwrap();
    let image_fast_wgsl = rune_core::blake3::hash(read("image_fast.wgsl").as_bytes()).to_hex();
    let image_fast_vs_hash = rune_core::blake3::hash(&image_fast_vs).to_hex();
    let image_fast_fs_hash = rune_core::blake3::hash(&image_fast_fs).to_hex();
    println!("image_fast.vs.dxbc {} bytes, image_fast.fs.dxbc {} bytes, WGSL {image_fast_wgsl}, ABI {abi:#018x}", image_fast_vs.len(), image_fast_fs.len());

    drop(logged);

    // The 24 B compact dual-source LCD-glyph pass (`glyph_compact_lcd.wgsl`).
    let start = HLSL.lock().unwrap().len();
    renderer.make_compact_glyph_lcd(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (compact_lcd_vs, compact_lcd_fs) = (
        fxc(&stage(&logged[start..], "vs_glyph_compact_lcd"), "vs_glyph_compact_lcd", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs_glyph_compact_lcd"), "fs_glyph_compact_lcd", "ps_5_1"),
    );
    std::fs::write(format!("{dxbc_dir}/glyph_compact_lcd.vs.dxbc"), &compact_lcd_vs).unwrap();
    std::fs::write(format!("{dxbc_dir}/glyph_compact_lcd.fs.dxbc"), &compact_lcd_fs).unwrap();
    let glyph_compact_lcd_wgsl = rune_core::blake3::hash(
        format!("enable dual_source_blending;\n{clip_src}\n{}", read("glyph_compact_lcd.wgsl"))
            .as_bytes(),
    )
    .to_hex();
    let glyph_compact_lcd_vs = rune_core::blake3::hash(&compact_lcd_vs).to_hex();
    let glyph_compact_lcd_fs = rune_core::blake3::hash(&compact_lcd_fs).to_hex();
    println!("glyph_compact_lcd.vs.dxbc {} bytes, glyph_compact_lcd.fs.dxbc {} bytes, WGSL {glyph_compact_lcd_wgsl}, ABI {glyph_compact_abi:#018x}", compact_lcd_vs.len(), compact_lcd_fs.len());

    drop(logged);

    // Standalone SIMD32 unfaded 24 B compact dual-source LCD pass (`glyph_compact_lcd_unfaded.wgsl`).
    let start = HLSL.lock().unwrap().len();
    renderer.make_compact_glyph_lcd_unfaded(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (compact_lcd_unfaded_vs, compact_lcd_unfaded_fs) = (
        fxc(&stage(&logged[start..], "vs_glyph_compact_lcd_unfaded"), "vs_glyph_compact_lcd_unfaded", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs_glyph_compact_lcd_unfaded"), "fs_glyph_compact_lcd_unfaded", "ps_5_1"),
    );
    std::fs::write(format!("{dxbc_dir}/glyph_compact_lcd_unfaded.vs.dxbc"), &compact_lcd_unfaded_vs).unwrap();
    std::fs::write(format!("{dxbc_dir}/glyph_compact_lcd_unfaded.fs.dxbc"), &compact_lcd_unfaded_fs).unwrap();
    let glyph_compact_lcd_unfaded_wgsl = rune_core::blake3::hash(
        format!("enable dual_source_blending;\n{}", read("glyph_compact_lcd_unfaded.wgsl"))
            .as_bytes(),
    )
    .to_hex();
    let glyph_compact_lcd_unfaded_vs = rune_core::blake3::hash(&compact_lcd_unfaded_vs).to_hex();
    let glyph_compact_lcd_unfaded_fs = rune_core::blake3::hash(&compact_lcd_unfaded_fs).to_hex();
    println!("glyph_compact_lcd_unfaded.vs.dxbc {} bytes, glyph_compact_lcd_unfaded.fs.dxbc {} bytes, WGSL {glyph_compact_lcd_unfaded_wgsl}, ABI {glyph_compact_abi:#018x}", compact_lcd_unfaded_vs.len(), compact_lcd_unfaded_fs.len());

    drop(logged);

    // The 5x4 color-matrix filtered backdrop composite pass (`backdrop_blur::filter`).
    let start = HLSL.lock().unwrap().len();
    renderer.make_backdrop_filter_composite(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (backdrop_filter_vs, backdrop_filter_fs) = (
        fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"),
    );
    std::fs::write(format!("{fx_dxbc_dir}/backdrop_filter_composite.vs.dxbc"), &backdrop_filter_vs).unwrap();
    std::fs::write(format!("{fx_dxbc_dir}/backdrop_filter_composite.fs.dxbc"), &backdrop_filter_fs).unwrap();
    let backdrop_filter_src = rune::render::filter_composite_wgsl().replace("\r\n", "\n");
    let backdrop_filter_wgsl = rune_core::blake3::hash(backdrop_filter_src.as_bytes()).to_hex();
    let backdrop_filter_vs_hash = rune_core::blake3::hash(&backdrop_filter_vs).to_hex();
    let backdrop_filter_fs_hash = rune_core::blake3::hash(&backdrop_filter_fs).to_hex();
    let backdrop_filter_abi = rune::render::backdrop_filter_composite_abi_hash();
    println!("backdrop_filter_composite.vs.dxbc {} bytes, backdrop_filter_composite.fs.dxbc {} bytes, WGSL {backdrop_filter_wgsl}, ABI {backdrop_filter_abi:#018x}", backdrop_filter_vs.len(), backdrop_filter_fs.len());

    drop(logged);

    // Affine/perspective layer composite (`layers::affine`).
    let start = HLSL.lock().unwrap().len();
    renderer.make_affine_layer(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (affine_vs, affine_fs) = (
        fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"),
    );
    std::fs::write(format!("{fx_dxbc_dir}/affine.vs.dxbc"), &affine_vs).unwrap();
    std::fs::write(format!("{fx_dxbc_dir}/affine.fs.dxbc"), &affine_fs).unwrap();
    let affine_wgsl = rune_core::blake3::hash(rune::render::affine_layer_wgsl().replace("\r\n", "\n").as_bytes()).to_hex();
    let affine_vs_hash = rune_core::blake3::hash(&affine_vs).to_hex();
    let affine_fs_hash = rune_core::blake3::hash(&affine_fs).to_hex();
    println!("affine.vs.dxbc {} bytes, affine.fs.dxbc {} bytes, WGSL {affine_wgsl}, ABI {abi:#018x}", affine_vs.len(), affine_fs.len());

    drop(logged);

    // Linear-gradient alpha-masked layer composite (`layers::mask`).
    let start = HLSL.lock().unwrap().len();
    renderer.make_layer_mask(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (layer_mask_vs, layer_mask_fs) = (
        fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"),
    );
    std::fs::write(format!("{fx_dxbc_dir}/layer_mask.vs.dxbc"), &layer_mask_vs).unwrap();
    std::fs::write(format!("{fx_dxbc_dir}/layer_mask.fs.dxbc"), &layer_mask_fs).unwrap();
    let layer_mask_wgsl = rune_core::blake3::hash(rune::render::layer_mask_wgsl().replace("\r\n", "\n").as_bytes()).to_hex();
    let layer_mask_vs_hash = rune_core::blake3::hash(&layer_mask_vs).to_hex();
    let layer_mask_fs_hash = rune_core::blake3::hash(&layer_mask_fs).to_hex();
    let layer_mask_abi = rune::render::layer_mask_abi_hash();
    println!("layer_mask.vs.dxbc {} bytes, layer_mask.fs.dxbc {} bytes, WGSL {layer_mask_wgsl}, ABI {layer_mask_abi:#018x}", layer_mask_vs.len(), layer_mask_fs.len());

    drop(logged);

    // `ScrollFade::blur` Pass 1 (fade-axis strip Gaussian) and Pass 2 (cross-axis blur + fade composite).
    let start = HLSL.lock().unwrap().len();
    renderer.make_scroll_fade_blur_pass1(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (sfb_pass1_vs, sfb_pass1_fs) = (
        fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"),
    );
    std::fs::write(format!("{fx_dxbc_dir}/scroll_fade_blur_pass1.vs.dxbc"), &sfb_pass1_vs).unwrap();
    std::fs::write(format!("{fx_dxbc_dir}/scroll_fade_blur_pass1.fs.dxbc"), &sfb_pass1_fs).unwrap();
    let sfb_pass1_wgsl = rune_core::blake3::hash(rune::render::scroll_fade_blur_pass1_wgsl().replace("\r\n", "\n").as_bytes()).to_hex();
    let sfb_pass1_vs_hash = rune_core::blake3::hash(&sfb_pass1_vs).to_hex();
    let sfb_pass1_fs_hash = rune_core::blake3::hash(&sfb_pass1_fs).to_hex();
    let sfb_pass1_abi = rune::render::scroll_fade_blur_pass1_abi_hash();
    println!("scroll_fade_blur_pass1.vs.dxbc {} bytes, scroll_fade_blur_pass1.fs.dxbc {} bytes, WGSL {sfb_pass1_wgsl}, ABI {sfb_pass1_abi:#018x}", sfb_pass1_vs.len(), sfb_pass1_fs.len());

    drop(logged);

    let start = HLSL.lock().unwrap().len();
    renderer.make_scroll_fade_blur_composite(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (sfb_comp_vs, sfb_comp_fs) = (
        fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"),
    );
    std::fs::write(format!("{fx_dxbc_dir}/scroll_fade_blur_composite.vs.dxbc"), &sfb_comp_vs).unwrap();
    std::fs::write(format!("{fx_dxbc_dir}/scroll_fade_blur_composite.fs.dxbc"), &sfb_comp_fs).unwrap();
    let sfb_comp_wgsl = rune_core::blake3::hash(rune::render::scroll_fade_blur_composite_wgsl().replace("\r\n", "\n").as_bytes()).to_hex();
    let sfb_comp_vs_hash = rune_core::blake3::hash(&sfb_comp_vs).to_hex();
    let sfb_comp_fs_hash = rune_core::blake3::hash(&sfb_comp_fs).to_hex();
    let sfb_comp_abi = rune::render::scroll_fade_blur_composite_abi_hash();
    println!("scroll_fade_blur_composite.vs.dxbc {} bytes, scroll_fade_blur_composite.fs.dxbc {} bytes, WGSL {sfb_comp_wgsl}, ABI {sfb_comp_abi:#018x}", sfb_comp_vs.len(), sfb_comp_fs.len());

    drop(logged);

    let compile_inline_pass = |stem: &str, wgsl: &str, abi_hash: u64, make: &dyn Fn()| {
        let start = HLSL.lock().unwrap().len();
        make();
        let logged = HLSL.lock().unwrap();
        let (vs_blob, fs_blob) = (
            fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"),
            fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"),
        );
        std::fs::write(format!("{fx_dxbc_dir}/{stem}.vs.dxbc"), &vs_blob).unwrap();
        std::fs::write(format!("{fx_dxbc_dir}/{stem}.fs.dxbc"), &fs_blob).unwrap();
        let wgsl_h = rune_core::blake3::hash(wgsl.replace("\r\n", "\n").as_bytes()).to_hex();
        let vs_h = rune_core::blake3::hash(&vs_blob).to_hex();
        let fs_h = rune_core::blake3::hash(&fs_blob).to_hex();
        println!(
            "{stem}.vs.dxbc {} bytes, {stem}.fs.dxbc {} bytes, WGSL {wgsl_h}, ABI {abi_hash:#018x}",
            vs_blob.len(),
            fs_blob.len()
        );
        (wgsl_h, vs_h, fs_h, abi_hash)
    };
    let (ds_blur_wgsl, ds_blur_vs, ds_blur_fs, ds_blur_abi) = compile_inline_pass(
        "drop_shadow_alpha_blur",
        rune::render::drop_shadow_alpha_blur_wgsl,
        rune::render::drop_shadow_alpha_blur_abi_hash(),
        &|| renderer.make_drop_shadow_alpha_blur(&gpu.device),
    );
    let (ds_comp_wgsl, ds_comp_vs, ds_comp_fs, ds_comp_abi) = compile_inline_pass(
        "drop_shadow_composite",
        &rune::render::drop_shadow_composite_wgsl(),
        rune::render::drop_shadow_composite_abi_hash(),
        &|| renderer.make_drop_shadow_composite(&gpu.device),
    );
    let (cutout_wgsl, cutout_vs, cutout_fs, cutout_abi) = compile_inline_pass(
        "cutout",
        &rune::render::cutout_wgsl(),
        rune::render::cutout_abi_hash(),
        &|| renderer.make_cutout(&gpu.device),
    );
    let (mb_wgsl, mb_vs, mb_fs, mb_abi) = compile_inline_pass(
        "motion_blur",
        &rune::render::motion_blur_wgsl(),
        rune::render::motion_blur_abi_hash(),
        &|| renderer.make_motion_blur(&gpu.device),
    );

    // The outline-free wide dual-source LCD atlas glyph pass (`glyph_lcd_atlas.wgsl`).
    let start = HLSL.lock().unwrap().len();
    renderer.make_glyph_lcd_atlas(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (lcd_atlas_vs, lcd_atlas_fs) = (
        fxc(&stage(&logged[start..], "vs_glyph_lcd_atlas"), "vs_glyph_lcd_atlas", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs_glyph_lcd_atlas"), "fs_glyph_lcd_atlas", "ps_5_1"),
    );
    std::fs::write(format!("{dxbc_dir}/glyph_lcd_atlas.vs.dxbc"), &lcd_atlas_vs).unwrap();
    std::fs::write(format!("{dxbc_dir}/glyph_lcd_atlas.fs.dxbc"), &lcd_atlas_fs).unwrap();
    let glyph_lcd_atlas_wgsl = rune_core::blake3::hash(
        format!("enable dual_source_blending;\n{clip_src}\n{}", read("glyph_lcd_atlas.wgsl"))
            .as_bytes(),
    )
    .to_hex();
    let glyph_lcd_atlas_vs = rune_core::blake3::hash(&lcd_atlas_vs).to_hex();
    let glyph_lcd_atlas_fs = rune_core::blake3::hash(&lcd_atlas_fs).to_hex();
    println!("glyph_lcd_atlas.vs.dxbc {} bytes, glyph_lcd_atlas.fs.dxbc {} bytes, WGSL {glyph_lcd_atlas_wgsl}, ABI {abi:#018x}", lcd_atlas_vs.len(), lcd_atlas_fs.len());


    drop(logged);

    // The batched blur-atlas pass (`blur_atlas.wgsl`) and composite (`clip.wgsl` + `blur_atlas_composite.wgsl`).
    let start = HLSL.lock().unwrap().len();
    renderer.make_blur_atlas(&gpu.device);
    let logged = HLSL.lock().unwrap();
    let (blur_atlas_vs, blur_atlas_fs) = (
        fxc(&stage(&logged[start..], "vs_blur_atlas"), "vs_blur_atlas", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs_blur_atlas"), "fs_blur_atlas", "ps_5_1"),
    );
    std::fs::write(format!("{fx_dxbc_dir}/blur_atlas.vs.dxbc"), &blur_atlas_vs).unwrap();
    std::fs::write(format!("{fx_dxbc_dir}/blur_atlas.fs.dxbc"), &blur_atlas_fs).unwrap();
    let blur_atlas_wgsl = rune_core::blake3::hash(read("blur_atlas.wgsl").as_bytes()).to_hex();
    let blur_atlas_vs_hash = rune_core::blake3::hash(&blur_atlas_vs).to_hex();
    let blur_atlas_fs_hash = rune_core::blake3::hash(&blur_atlas_fs).to_hex();
    let blur_atlas_abi = rune::render::blur_atlas_abi_hash();
    println!("blur_atlas.vs.dxbc {} bytes, blur_atlas.fs.dxbc {} bytes, WGSL {blur_atlas_wgsl}, ABI {blur_atlas_abi:#018x}", blur_atlas_vs.len(), blur_atlas_fs.len());

    let (blur_atlas_comp_vs, blur_atlas_comp_fs) = (
        fxc(&stage(&logged[start..], "vs_blur_atlas_composite"), "vs_blur_atlas_composite", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs_blur_atlas_composite"), "fs_blur_atlas_composite", "ps_5_1"),
    );
    std::fs::write(format!("{fx_dxbc_dir}/blur_atlas_composite.vs.dxbc"), &blur_atlas_comp_vs).unwrap();
    std::fs::write(format!("{fx_dxbc_dir}/blur_atlas_composite.fs.dxbc"), &blur_atlas_comp_fs).unwrap();
    let blur_atlas_comp_wgsl = rune_core::blake3::hash(format!("{clip_src}\n{}", read("blur_atlas_composite.wgsl")).as_bytes()).to_hex();
    let blur_atlas_comp_vs_hash = rune_core::blake3::hash(&blur_atlas_comp_vs).to_hex();
    let blur_atlas_comp_fs_hash = rune_core::blake3::hash(&blur_atlas_comp_fs).to_hex();
    println!("blur_atlas_composite.vs.dxbc {} bytes, blur_atlas_composite.fs.dxbc {} bytes, WGSL {blur_atlas_comp_wgsl}, ABI {abi:#018x}", blur_atlas_comp_vs.len(), blur_atlas_comp_fs.len());
    drop(logged);

    // rune-media-surface's video pass (native surfaces: browser pages, video frames), written into rune-media-surface.
    let start = HLSL.lock().unwrap().len();
    rune::native_surface::SurfaceRenderer::compile_wgsl_now(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    let logged = HLSL.lock().unwrap();
    let (video_vs, video_fs) = (fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"), fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"));
    let media = format!("{root}/../rune-media-surface");
    std::fs::create_dir_all(format!("{media}/shaders/dxbc")).unwrap();
    std::fs::write(format!("{media}/shaders/dxbc/video.vs.dxbc"), &video_vs).unwrap();
    std::fs::write(format!("{media}/shaders/dxbc/video.fs.dxbc"), &video_fs).unwrap();
    let video_wgsl = rune_core::blake3::hash(std::fs::read_to_string(format!("{media}/src/native_surface/video.wgsl")).unwrap().replace("\r\n", "\n").as_bytes()).to_hex();
    std::fs::write(format!("{media}/src/native_surface/dxbc_hash.rs"), format!(
        "// Written by `cargo run -p rune --example regen_dxbc` on Windows.\n\
         pub(super) const VIDEO_DXBC_WGSL_BLAKE3: &str = \"{video_wgsl}\";\n")).unwrap();
    println!("video.vs.dxbc {} bytes, video.fs.dxbc {} bytes, WGSL {video_wgsl}", video_vs.len(), video_fs.len());

    std::fs::write(format!("{core_root}/src/uber/pass_dxbc_hash.rs"), format!(
        "// Written by `cargo run -p rune --example regen_dxbc` on Windows (core passes; FX passes live in `fx_pass_dxbc_hash.rs`).\n\
         pub const ALPHA_DXBC_WGSL_BLAKE3: &str = \"{alpha_wgsl}\";\n\
         pub const GLYPH_COMPACT_DXBC_WGSL_BLAKE3: &str = \"{glyph_compact_wgsl}\";\n\
         pub const GLYPH_COMPACT_DXBC_VS_BLAKE3: &str = \"{glyph_compact_vs}\";\n\
         pub const GLYPH_COMPACT_DXBC_FS_BLAKE3: &str = \"{glyph_compact_fs}\";\n\
         pub const GLYPH_COMPACT_DXBC_ABI_FNV64: u64 = {glyph_compact_abi:#018x};\n\
         pub const RECT_OPAQUE_DXBC_WGSL_BLAKE3: &str = \"{rect_opaque_wgsl}\";\n\
         pub const RECT_OPAQUE_DXBC_VS_BLAKE3: &str = \"{rect_opaque_vs_hash}\";\n\
         pub const RECT_OPAQUE_DXBC_FS_BLAKE3: &str = \"{rect_opaque_fs_hash}\";\n\
         pub const RECT_OPAQUE_DXBC_ABI_FNV64: u64 = {abi:#018x};\n\
         pub const RECT_FAST_DXBC_WGSL_BLAKE3: &str = \"{rect_fast_wgsl}\";\n\
         pub const RECT_FAST_DXBC_VS_BLAKE3: &str = \"{rect_fast_vs_hash}\";\n\
         pub const RECT_FAST_DXBC_FS_BLAKE3: &str = \"{rect_fast_fs_hash}\";\n\
         pub const RECT_FAST_DXBC_ABI_FNV64: u64 = {abi:#018x};\n\
         pub const GLYPH_COMPACT_LCD_DXBC_WGSL_BLAKE3: &str = \"{glyph_compact_lcd_wgsl}\";\n\
         pub const GLYPH_COMPACT_LCD_DXBC_VS_BLAKE3: &str = \"{glyph_compact_lcd_vs}\";\n\
         pub const GLYPH_COMPACT_LCD_DXBC_FS_BLAKE3: &str = \"{glyph_compact_lcd_fs}\";\n\
         pub const GLYPH_COMPACT_LCD_DXBC_ABI_FNV64: u64 = {glyph_compact_abi:#018x};\n\
         pub const GLYPH_LCD_ATLAS_DXBC_WGSL_BLAKE3: &str = \"{glyph_lcd_atlas_wgsl}\";\n\
         pub const GLYPH_LCD_ATLAS_DXBC_VS_BLAKE3: &str = \"{glyph_lcd_atlas_vs}\";\n\
         pub const GLYPH_LCD_ATLAS_DXBC_FS_BLAKE3: &str = \"{glyph_lcd_atlas_fs}\";\n\
         pub const GLYPH_LCD_ATLAS_DXBC_ABI_FNV64: u64 = {abi:#018x};\n\
         pub const GLYPH_COMPACT_UNFADED_DXBC_WGSL_BLAKE3: &str = \"{glyph_compact_unfaded_wgsl}\";\n\
         pub const GLYPH_COMPACT_UNFADED_DXBC_VS_BLAKE3: &str = \"{glyph_compact_unfaded_vs}\";\n\
         pub const GLYPH_COMPACT_UNFADED_DXBC_FS_BLAKE3: &str = \"{glyph_compact_unfaded_fs}\";\n\
         pub const GLYPH_COMPACT_UNFADED_DXBC_ABI_FNV64: u64 = {glyph_compact_abi:#018x};\n\
         pub const GLYPH_COMPACT_LCD_UNFADED_DXBC_WGSL_BLAKE3: &str = \"{glyph_compact_lcd_unfaded_wgsl}\";\n\
         pub const GLYPH_COMPACT_LCD_UNFADED_DXBC_VS_BLAKE3: &str = \"{glyph_compact_lcd_unfaded_vs}\";\n\
         pub const GLYPH_COMPACT_LCD_UNFADED_DXBC_FS_BLAKE3: &str = \"{glyph_compact_lcd_unfaded_fs}\";\n\
         pub const GLYPH_COMPACT_LCD_UNFADED_DXBC_ABI_FNV64: u64 = {glyph_compact_abi:#018x};\n\
         pub const GLYPH_COMPACT_LCD_GRAY_DXBC_WGSL_BLAKE3: &str = \"{glyph_compact_wgsl}\";\n\
         pub const GLYPH_COMPACT_LCD_GRAY_DXBC_VS_BLAKE3: &str = \"{glyph_compact_vs}\";\n\
         pub const GLYPH_COMPACT_LCD_GRAY_DXBC_FS_BLAKE3: &str = \"{glyph_compact_lcd_gray_fs}\";\n\
         pub const GLYPH_COMPACT_LCD_GRAY_DXBC_ABI_FNV64: u64 = {glyph_compact_abi:#018x};\n\
         pub const IMAGE_FAST_DXBC_WGSL_BLAKE3: &str = \"{image_fast_wgsl}\";\n\
         pub const IMAGE_FAST_DXBC_VS_BLAKE3: &str = \"{image_fast_vs_hash}\";\n\
         pub const IMAGE_FAST_DXBC_FS_BLAKE3: &str = \"{image_fast_fs_hash}\";\n\
         pub const IMAGE_FAST_DXBC_ABI_FNV64: u64 = {abi:#018x};\n")).unwrap();
    std::fs::write(format!("{fx_root}/src/uber/fx_pass_dxbc_hash.rs"), format!(
        "// Written by `cargo run -p rune --example regen_dxbc` on Windows (FX passes; core passes live in `pass_dxbc_hash.rs`).\n\
         pub const LAYER_BLUR_DXBC_WGSL_BLAKE3: &str = \"{blur_wgsl}\";\n\
         pub const BACKDROP_BLUR_DXBC_WGSL_BLAKE3: &str = \"{blur_wgsl_hash}\";\n\
         pub const BACKDROP_COMPOSITE_DXBC_WGSL_BLAKE3: &str = \"{composite_wgsl_hash}\";\n\
         pub const BLUR_ATLAS_DXBC_WGSL_BLAKE3: &str = \"{blur_atlas_wgsl}\";\n\
         pub const BLUR_ATLAS_DXBC_VS_BLAKE3: &str = \"{blur_atlas_vs_hash}\";\n\
         pub const BLUR_ATLAS_DXBC_FS_BLAKE3: &str = \"{blur_atlas_fs_hash}\";\n\
         pub const BLUR_ATLAS_DXBC_ABI_FNV64: u64 = {blur_atlas_abi:#018x};\n\
         pub const BLUR_ATLAS_COMPOSITE_DXBC_WGSL_BLAKE3: &str = \"{blur_atlas_comp_wgsl}\";\n\
         pub const BLUR_ATLAS_COMPOSITE_DXBC_VS_BLAKE3: &str = \"{blur_atlas_comp_vs_hash}\";\n\
         pub const BLUR_ATLAS_COMPOSITE_DXBC_FS_BLAKE3: &str = \"{blur_atlas_comp_fs_hash}\";\n\
         pub const BLUR_ATLAS_COMPOSITE_DXBC_ABI_FNV64: u64 = {abi:#018x};\n\
         pub const BACKDROP_FILTER_COMPOSITE_DXBC_WGSL_BLAKE3: &str = \"{backdrop_filter_wgsl}\";\n\
         pub const BACKDROP_FILTER_COMPOSITE_DXBC_VS_BLAKE3: &str = \"{backdrop_filter_vs_hash}\";\n\
         pub const BACKDROP_FILTER_COMPOSITE_DXBC_FS_BLAKE3: &str = \"{backdrop_filter_fs_hash}\";\n\
         pub const BACKDROP_FILTER_COMPOSITE_DXBC_ABI_FNV64: u64 = {backdrop_filter_abi:#018x};\n\
         pub const AFFINE_DXBC_WGSL_BLAKE3: &str = \"{affine_wgsl}\";\n\
         pub const AFFINE_DXBC_VS_BLAKE3: &str = \"{affine_vs_hash}\";\n\
         pub const AFFINE_DXBC_FS_BLAKE3: &str = \"{affine_fs_hash}\";\n\
         pub const AFFINE_DXBC_ABI_FNV64: u64 = {abi:#018x};\n\
         pub const LAYER_MASK_DXBC_WGSL_BLAKE3: &str = \"{layer_mask_wgsl}\";\n\
         pub const LAYER_MASK_DXBC_VS_BLAKE3: &str = \"{layer_mask_vs_hash}\";\n\
         pub const LAYER_MASK_DXBC_FS_BLAKE3: &str = \"{layer_mask_fs_hash}\";\n\
         pub const LAYER_MASK_DXBC_ABI_FNV64: u64 = {layer_mask_abi:#018x};\n\
         pub const SCROLL_FADE_BLUR_PASS1_DXBC_WGSL_BLAKE3: &str = \"{sfb_pass1_wgsl}\";\n\
         pub const SCROLL_FADE_BLUR_PASS1_DXBC_VS_BLAKE3: &str = \"{sfb_pass1_vs_hash}\";\n\
         pub const SCROLL_FADE_BLUR_PASS1_DXBC_FS_BLAKE3: &str = \"{sfb_pass1_fs_hash}\";\n\
         pub const SCROLL_FADE_BLUR_PASS1_DXBC_ABI_FNV64: u64 = {sfb_pass1_abi:#018x};\n\
         pub const SCROLL_FADE_BLUR_COMPOSITE_DXBC_WGSL_BLAKE3: &str = \"{sfb_comp_wgsl}\";\n\
         pub const SCROLL_FADE_BLUR_COMPOSITE_DXBC_VS_BLAKE3: &str = \"{sfb_comp_vs_hash}\";\n\
         pub const SCROLL_FADE_BLUR_COMPOSITE_DXBC_FS_BLAKE3: &str = \"{sfb_comp_fs_hash}\";\n\
         pub const SCROLL_FADE_BLUR_COMPOSITE_DXBC_ABI_FNV64: u64 = {sfb_comp_abi:#018x};\n\
         pub const DROP_SHADOW_ALPHA_BLUR_DXBC_WGSL_BLAKE3: &str = \"{ds_blur_wgsl}\";\n\
         pub const DROP_SHADOW_ALPHA_BLUR_DXBC_VS_BLAKE3: &str = \"{ds_blur_vs}\";\n\
         pub const DROP_SHADOW_ALPHA_BLUR_DXBC_FS_BLAKE3: &str = \"{ds_blur_fs}\";\n\
         pub const DROP_SHADOW_ALPHA_BLUR_DXBC_ABI_FNV64: u64 = {ds_blur_abi:#018x};\n\
         pub const DROP_SHADOW_COMPOSITE_DXBC_WGSL_BLAKE3: &str = \"{ds_comp_wgsl}\";\n\
         pub const DROP_SHADOW_COMPOSITE_DXBC_VS_BLAKE3: &str = \"{ds_comp_vs}\";\n\
         pub const DROP_SHADOW_COMPOSITE_DXBC_FS_BLAKE3: &str = \"{ds_comp_fs}\";\n\
         pub const DROP_SHADOW_COMPOSITE_DXBC_ABI_FNV64: u64 = {ds_comp_abi:#018x};\n\
         pub const CUTOUT_DXBC_WGSL_BLAKE3: &str = \"{cutout_wgsl}\";\n\
         pub const CUTOUT_DXBC_VS_BLAKE3: &str = \"{cutout_vs}\";\n\
         pub const CUTOUT_DXBC_FS_BLAKE3: &str = \"{cutout_fs}\";\n\
         pub const CUTOUT_DXBC_ABI_FNV64: u64 = {cutout_abi:#018x};\n\
         pub const MOTION_BLUR_DXBC_WGSL_BLAKE3: &str = \"{mb_wgsl}\";\n\
         pub const MOTION_BLUR_DXBC_VS_BLAKE3: &str = \"{mb_vs}\";\n\
         pub const MOTION_BLUR_DXBC_FS_BLAKE3: &str = \"{mb_fs}\";\n\
         pub const MOTION_BLUR_DXBC_ABI_FNV64: u64 = {mb_abi:#018x};\n")).unwrap();

}

#[cfg(not(target_os = "windows"))]
fn main() {
    eprintln!("regen_dxbc runs on Windows, where FXC is");
}

/// HLSL wgpu-hal logged at debug level.
#[cfg(target_os = "windows")]
static HLSL: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(target_os = "windows")]
struct Capture;

#[cfg(target_os = "windows")]
impl rune_log::Log for Capture {
    fn enabled(&self, metadata: &rune_log::Metadata<'_>) -> bool { metadata.target().starts_with("wgpu_hal") }
    fn log(&self, record: &rune_log::Record<'_>) {
        let text = record.args().to_string();
        if text.starts_with("Naga generated shader for") {
            HLSL.lock().unwrap().push(text);
        }
    }
    fn flush(&self) {}
}

#[cfg(target_os = "windows")]
#[link(name = "d3dcompiler")]
unsafe extern "system" {
    fn D3DCompile(source: *const u8, len: usize, name: *const i8, defines: *const u8, include: *mut u8,
        entry: *const i8, target: *const i8, flags1: u32, flags2: u32, code: *mut *mut Blob, errors: *mut *mut Blob) -> i32;
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct Blob { vtbl: *const BlobVtbl }

#[cfg(target_os = "windows")]
#[repr(C)]
struct BlobVtbl {
    _query_interface: usize,
    _add_ref: usize,
    release: unsafe extern "system" fn(*mut Blob) -> u32,
    pointer: unsafe extern "system" fn(*mut Blob) -> *const u8,
    size: unsafe extern "system" fn(*mut Blob) -> usize,
}

/// FXC as wgpu-hal calls it: strictness only, shader model 5.1.
#[cfg(target_os = "windows")]
fn fxc(source: &str, entry: &str, target: &str) -> Vec<u8> {
    const D3DCOMPILE_ENABLE_STRICTNESS: u32 = 1 << 11;
    let entry = std::ffi::CString::new(entry).unwrap();
    let target = std::ffi::CString::new(target).unwrap();
    let (mut code, mut errors) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: D3DCompile reads `source` and fills two COM blobs, each read and released once.
    unsafe {
        let hr = D3DCompile(source.as_ptr(), source.len(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut(),
            entry.as_ptr(), target.as_ptr(), D3DCOMPILE_ENABLE_STRICTNESS, 0, &mut code, &mut errors);
        let read = |blob: *mut Blob| {
            let bytes = std::slice::from_raw_parts(((*(*blob).vtbl).pointer)(blob), ((*(*blob).vtbl).size)(blob)).to_vec();
            ((*(*blob).vtbl).release)(blob);
            bytes
        };
        if hr < 0 {
            panic!("FXC failed ({hr:#x}): {}", String::from_utf8_lossy(&read(errors)));
        }
        if !errors.is_null() { read(errors); }
        read(code)
    }
}
