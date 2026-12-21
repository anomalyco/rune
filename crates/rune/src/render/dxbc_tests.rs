//! The precompiled DX12 shaders are FXC's compile of the HLSL wgpu generates today. Run
//! `cargo run -p rune --example regen_dxbc` on Windows to rewrite all bytecode and hashes after
//! the WGSL, the uber layout or wgpu changes.

#![allow(unsafe_code)]

use std::sync::{Mutex, OnceLock};

/// HLSL wgpu-hal logged at debug level, with the thread that logged it.
static HLSL: Mutex<Vec<(std::thread::ThreadId, String)>> = Mutex::new(Vec::new());

struct Capture;

impl rune_log::Log for Capture {
    fn enabled(&self, metadata: &rune_log::Metadata<'_>) -> bool { metadata.target().starts_with("wgpu_hal") }
    fn log(&self, record: &rune_log::Record<'_>) {
        let text = record.args().to_string();
        if text.starts_with("Naga generated shader for") {
            HLSL.lock().unwrap().push((std::thread::current().id(), text));
        }
    }
    fn flush(&self) {}
}

pub(super) fn capture() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        rune_log::set_logger(&Capture).expect("no other test installs a logger");
        rune_log::set_max_level(rune_log::LevelFilter::Debug);
    });
}

#[link(name = "d3dcompiler")]
unsafe extern "system" {
    fn D3DCompile(source: *const u8, len: usize, name: *const i8, defines: *const u8, include: *mut u8,
        entry: *const i8, target: *const i8, flags1: u32, flags2: u32, code: *mut *mut Blob, errors: *mut *mut Blob) -> i32;
}

#[repr(C)]
struct Blob { vtbl: *const BlobVtbl }

#[repr(C)]
struct BlobVtbl {
    _query_interface: usize,
    _add_ref: usize,
    release: unsafe extern "system" fn(*mut Blob) -> u32,
    pointer: unsafe extern "system" fn(*mut Blob) -> *const u8,
    size: unsafe extern "system" fn(*mut Blob) -> usize,
}

/// FXC as wgpu-hal calls it: strictness only, shader model 5.1.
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

fn logged_here() -> Vec<String> {
    let me = std::thread::current().id();
    HLSL.lock().unwrap().iter().filter(|(thread, _)| *thread == me).map(|(_, text)| text.clone()).collect()
}

fn stage(logged: &[String], name: &str) -> String {
    let prefix = format!("Naga generated shader for \"{name}\"");
    let text = logged.iter().rev().find(|text| text.starts_with(&prefix))
        .unwrap_or_else(|| panic!("wgpu logged no HLSL for {name}: is the device DX12 with FXC?"));
    text.split_once(":\n").unwrap().1.to_owned()
}

fn stages(logged: &[String], name: &str) -> Vec<String> {
    let prefix = format!("Naga generated shader for \"{name}\"");
    logged.iter().filter(|text| text.starts_with(&prefix)).map(|text| text.split_once(":\n").unwrap().1.to_owned()).collect()
}

fn hlsl_hash(vertex: &str, fragment: &str) -> String {
    rune_core::blake3::hash(format!("{vertex}\0{fragment}").as_bytes()).to_hex().to_string()
}

fn wgsl_hash(wgsl: &str) -> String {
    rune_core::blake3::hash(wgsl.replace("\r\n", "\n").as_bytes()).to_hex().to_string()
}

/// Compiles independent HLSL stages through FXC in parallel across scoped worker threads.
fn fxc_batch(jobs: &[(&str, &str, &str)]) -> Vec<Vec<u8>> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    if jobs.len() <= 1 {
        return jobs.iter().map(|&(src, entry, target)| fxc(src, entry, target)).collect();
    }
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<Vec<u8>>>> = (0..jobs.len()).map(|_| Mutex::new(None)).collect();
    let workers = std::thread::available_parallelism().map_or(4, usize::from).min(jobs.len()).max(1);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= jobs.len() { break; }
                let (src, entry, target) = jobs[i];
                *results[i].lock().unwrap() = Some(fxc(src, entry, target));
            });
        }
    });
    results.into_iter().map(|slot| slot.into_inner().unwrap().unwrap()).collect()
}

/// Extracts the payload of the first DXBC chunk matching `fourcc`, validating container bounds.
fn dxbc_chunk<'a>(bytes: &'a [u8], fourcc: &[u8; 4]) -> Option<&'a [u8]> {
    if bytes.len() < 32 || bytes.get(..4) != Some(b"DXBC".as_slice()) {
        return None;
    }
    let chunk_count = u32::from_le_bytes(bytes[28..32].try_into().ok()?) as usize;
    let table_end = 32usize.checked_add(chunk_count.checked_mul(4)?)?;
    if table_end > bytes.len() {
        return None;
    }
    for i in 0..chunk_count {
        let off_pos = 32 + i * 4;
        let off = u32::from_le_bytes(bytes[off_pos..off_pos + 4].try_into().ok()?) as usize;
        let payload_start = off.checked_add(8)?;
        let len_bytes = bytes.get(off + 4..payload_start)?;
        let len = u32::from_le_bytes(len_bytes.try_into().ok()?) as usize;
        let payload_end = payload_start.checked_add(len)?;
        if bytes.get(off..off + 4) == Some(fourcc.as_slice()) {
            return bytes.get(payload_start..payload_end);
        }
    }
    None
}

/// Compares DXBC executable bytecode (`SHDR`/`SHEX`) and I/O signature (`ISGN`, `OSGN`) chunks
/// byte-for-byte, ignoring the `RDEF` compile-flags byte and container MD5 checksum.
fn dxbc_chunks_match(expected: &[u8], actual: &[u8]) -> bool {
    let (shdr_a, shdr_b) = (dxbc_chunk(expected, b"SHDR"), dxbc_chunk(actual, b"SHDR"));
    let (shex_a, shex_b) = (dxbc_chunk(expected, b"SHEX"), dxbc_chunk(actual, b"SHEX"));
    let has_code = shdr_a.is_some() || shex_a.is_some();
    let isgn_a = dxbc_chunk(expected, b"ISGN");
    let osgn_a = dxbc_chunk(expected, b"OSGN");
    has_code
        && shdr_a == shdr_b
        && shex_a == shex_b
        && isgn_a.is_some()
        && isgn_a == dxbc_chunk(actual, b"ISGN")
        && osgn_a.is_some()
        && osgn_a == dxbc_chunk(actual, b"OSGN")
}

const STALE: &str = "precompiled DX12 shaders are stale: run `cargo run -p rune --example regen_dxbc` on Windows";

#[test]
fn uber_dxbc_is_fresh() {
    capture();
    let Some(gpu) = crate::render::Gpu::test_headless() else { return };
    let start = logged_here().len();
    let mut renderer = super::with_dxbc_enabled(false, || crate::render::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm));
    let uber_end = logged_here().len();
    renderer.compile_subpixel_now(&gpu.device).expect("the subpixel pipeline compiles");
    let dual_end = logged_here().len();
    let mut pinned_spans = Vec::new();
    for &spec in &crate::render::DXBC_PINNED {
        let from = logged_here().len();
        if spec.classic {
            renderer.compile_pinned_classic_now(&gpu.device, spec.kind).expect("the pinned classic pipeline compiles");
        } else {
            renderer.compile_pinned_now(&gpu.device, spec.kind).expect("the pinned pipeline compiles");
        }
        pinned_spans.push((spec, from, logged_here().len()));
    }
    let logged = logged_here();
    let (vertex, fragment) = (stage(&logged[start..uber_end], "vs"), stage(&logged[start..uber_end], "fs"));
    let (dual_vertex, dual_fragment) = (stage(&logged[uber_end..dual_end], "vs"), stage(&logged[uber_end..dual_end], "fs"));
    let pinned_hlsl: Vec<String> = pinned_spans.iter().map(|&(_, from, to)| stage(&logged[from..to], "fs")).collect();
    let mut jobs: Vec<(&str, &str, &str)> = Vec::with_capacity(4 + pinned_hlsl.len());
    jobs.push((&vertex, "vs", "vs_5_1"));
    jobs.push((&fragment, "fs", "ps_5_1"));
    jobs.push((&dual_vertex, "vs", "vs_5_1"));
    jobs.push((&dual_fragment, "fs", "ps_5_1"));
    for hlsl in &pinned_hlsl {
        jobs.push((hlsl.as_str(), "fs", "ps_5_1"));
    }
    let compiled = fxc_batch(&jobs);
    let (vs, fs, vs_dual, fs_dual) = (&compiled[0], &compiled[1], &compiled[2], &compiled[3]);
    let (_, wgsl, abi) = crate::render::uber_shader_identity();
    let hlsl = hlsl_hash(&vertex, &fragment);
    let dual = hlsl_hash(&dual_vertex, &dual_fragment);
    assert_eq!(wgsl, super::UBER_DXBC_WGSL_BLAKE3, "{STALE}");
    assert_eq!(abi, super::UBER_DXBC_ABI_FNV64, "{STALE}");
    assert_eq!(hlsl, super::UBER_DXBC_HLSL_BLAKE3, "{STALE}");
    assert_eq!(dual, super::UBER_DXBC_DUAL_HLSL_BLAKE3, "{STALE}");
    assert!(
        super::vertex().is_some_and(|b| dxbc_chunks_match(vs, b))
            && super::fragment().is_some_and(|b| dxbc_chunks_match(fs, b))
            && super::vertex_dual().is_some_and(|b| dxbc_chunks_match(vs_dual, b))
            && super::fragment_dual().is_some_and(|b| dxbc_chunks_match(fs_dual, b)),
        "{STALE}"
    );
    for (at, &(spec, _, _)) in pinned_spans.iter().enumerate() {
        let fs_pinned = &compiled[4 + at];
        let tag = spec.tag;
        assert!(!fs_pinned.is_empty(), "FXC produced empty bytecode for pinned {tag}");
        let archived = super::fragment_pinned(at).unwrap_or(&[]);
        if archived.is_empty() {
            assert!(!super::PINNED_FRESH[at], "absent uber.fs-{tag}.dxbc must not be marked fresh");
            assert!(
                super::uber_pinned_slot(&gpu.device, spec.slot, |_| ()).is_none(),
                "absent uber.fs-{tag}.dxbc must fall back cleanly",
            );
        } else {
            assert!(super::PINNED_FRESH[at], "pinned {tag}: {STALE}");
            assert_eq!(crate::render::pinned_spec_wgsl_blake3(spec).as_deref(), super::UBER_DXBC_PINNED_WGSL_BLAKE3.get(at).copied(), "pinned {tag}: {STALE}");
            assert!(dxbc_chunks_match(fs_pinned, archived), "uber.fs-{tag}.dxbc: {STALE}");
        }
    }
}

#[test]
fn pass_dxbc_is_fresh() {
    capture();
    let Some(gpu) = crate::render::Gpu::test_headless() else { return };

    assert_eq!(wgsl_hash(crate::render::surface_alpha::WGSL), super::ALPHA_DXBC_WGSL_BLAKE3, "surface_alpha: {STALE}");
    let start = logged_here().len();
    super::with_dxbc_enabled(false, || crate::render::make_straight_alpha(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm));
    let logged = logged_here();
    let (alpha_vs, alpha_fs) = (fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"), fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"));
    assert!(
        super::alpha_vertex().is_some_and(|b| dxbc_chunks_match(&alpha_vs, b))
            && super::alpha_fragment().is_some_and(|b| dxbc_chunks_match(&alpha_fs, b)),
        "alpha.dxbc: {STALE}"
    );

    assert_eq!(wgsl_hash(crate::render::layer_blur::WGSL), super::LAYER_BLUR_DXBC_WGSL_BLAKE3, "layer_blur: {STALE}");
    let start = logged_here().len();
    super::with_dxbc_enabled(false, || crate::render::make_layer_blur(&gpu.device));
    let logged = logged_here();
    let blur_vs_src = stage(&logged[start..], "vs");
    let blur_fragments = stages(&logged[start..], "fs");
    let blur_frags = super::layer_blur_fragments().unwrap_or([&[]; 5]);
    assert_eq!(blur_fragments.len(), blur_frags.len(), "layer_blur pipelines: {STALE}");
    let mut blur_jobs: Vec<(&str, &str, &str)> = Vec::with_capacity(1 + blur_fragments.len());
    blur_jobs.push((&blur_vs_src, "vs", "vs_5_1"));
    for hlsl in &blur_fragments { blur_jobs.push((hlsl.as_str(), "fs", "ps_5_1")); }
    let blur_compiled = fxc_batch(&blur_jobs);
    assert!(super::layer_blur_vertex().is_some_and(|b| dxbc_chunks_match(&blur_compiled[0], b)), "layer_blur.vs.dxbc: {STALE}");
    for (i, got) in blur_compiled[1..].iter().enumerate() {
        assert!(dxbc_chunks_match(got, blur_frags[i]), "layer_blur.fs{i}.dxbc: {STALE}");
    }

    assert_eq!(wgsl_hash(crate::render::backdrop_blur::BLUR_WGSL), super::BACKDROP_BLUR_DXBC_WGSL_BLAKE3, "backdrop_blur: {STALE}");
    assert_eq!(wgsl_hash(&crate::render::backdrop_blur::composite_wgsl()), super::BACKDROP_COMPOSITE_DXBC_WGSL_BLAKE3, "backdrop_composite: {STALE}");
    let renderer = crate::render::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    let start = logged_here().len();
    super::with_dxbc_enabled(false, || renderer.make_backdrop_blur(&gpu.device));
    let logged = logged_here();
    let (vertices, down, up, fragments) = (stages(&logged[start..], "vs"), stages(&logged[start..], "fs_down"), stages(&logged[start..], "fs_up"), stages(&logged[start..], "fs"));
    assert!(vertices.len() >= 2 && down.len() == 1 && up.len() == 1 && !fragments.is_empty());
    let backdrop_blur = super::backdrop_blur_blobs().unwrap_or([&[]; 3]);
    let backdrop_comp = super::backdrop_composite_blobs().unwrap_or([&[]; 2]);
    assert!(dxbc_chunks_match(&fxc(&vertices[0], "vs", "vs_5_1"), backdrop_blur[0]), "backdrop_blur.vs.dxbc: {STALE}");
    assert!(dxbc_chunks_match(&fxc(&down[0], "fs_down", "ps_5_1"), backdrop_blur[1]), "backdrop_blur.fs_down.dxbc: {STALE}");
    assert!(dxbc_chunks_match(&fxc(&up[0], "fs_up", "ps_5_1"), backdrop_blur[2]), "backdrop_blur.fs_up.dxbc: {STALE}");
    assert!(dxbc_chunks_match(&fxc(vertices.last().unwrap(), "vs", "vs_5_1"), backdrop_comp[0]), "backdrop_composite.vs.dxbc: {STALE}");
    for hlsl in &fragments {
        assert!(dxbc_chunks_match(&fxc(hlsl, "fs", "ps_5_1"), backdrop_comp[1]), "backdrop_composite.fs.dxbc: {STALE}");
    }

    let start = logged_here().len();
    super::with_dxbc_enabled(false, || renderer.make_compact_glyph(&gpu.device));
    let logged = logged_here();
    let (compact_vs, compact_fs) = (
        fxc(&stage(&logged[start..], "vs_glyph_compact"), "vs_glyph_compact", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs_glyph_compact"), "fs_glyph_compact", "ps_5_1"),
    );
    assert!(!compact_vs.is_empty() && !compact_fs.is_empty(), "FXC produced empty bytecode for glyph_compact");
    let archived = super::glyph_compact_blobs().unwrap_or([&[]; 2]);
    if archived[0].is_empty() && archived[1].is_empty() {
        assert!(!super::GLYPH_COMPACT_FRESH, "absent glyph_compact DXBC must not be marked fresh");
        assert!(
            super::glyph_compact(&gpu.device, crate::render::uber_wgsl::glyph_compact(), |_| ()).is_none(),
            "absent glyph_compact DXBC must fall back cleanly",
        );
    } else {
        assert!(super::GLYPH_COMPACT_FRESH, "glyph_compact: {STALE}");
        assert_eq!(wgsl_hash(crate::render::uber_wgsl::glyph_compact()), super::GLYPH_COMPACT_DXBC_WGSL_BLAKE3, "glyph_compact WGSL: {STALE}");
        assert_eq!(crate::render::glyph_compact_abi_hash(), super::GLYPH_COMPACT_DXBC_ABI_FNV64, "glyph_compact ABI: {STALE}");
        assert_eq!(rune_core::blake3::hash(archived[0]).to_hex().as_str(), super::GLYPH_COMPACT_DXBC_VS_BLAKE3, "glyph_compact.vs.dxbc hash: {STALE}");
        assert_eq!(rune_core::blake3::hash(archived[1]).to_hex().as_str(), super::GLYPH_COMPACT_DXBC_FS_BLAKE3, "glyph_compact.fs.dxbc hash: {STALE}");
        assert!(dxbc_chunks_match(&compact_vs, archived[0]), "glyph_compact.vs.dxbc: {STALE}");
        assert!(dxbc_chunks_match(&compact_fs, archived[1]), "glyph_compact.fs.dxbc: {STALE}");
    }

    let (_, _, windfoil_abi) = crate::render::uber_shader_identity();
    let start = logged_here().len();
    super::with_dxbc_enabled(false, || renderer.make_rect_opaque(&gpu.device));
    let logged = logged_here();
    let (opaque_vs, opaque_fs) = (
        fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"),
    );
    assert!(!opaque_vs.is_empty() && !opaque_fs.is_empty(), "FXC produced empty bytecode for rect_opaque");
    let archived = super::rect_opaque_blobs().unwrap_or([&[]; 2]);
    if archived[0].is_empty() && archived[1].is_empty() {
        assert!(!super::RECT_OPAQUE_FRESH, "absent rect_opaque DXBC must not be marked fresh");
        assert!(
            super::rect_opaque(&gpu.device, crate::render::variant::rect_opaque_wgsl(), |_| ()).is_none(),
            "absent rect_opaque DXBC must fall back cleanly",
        );
    } else {
        assert!(super::RECT_OPAQUE_FRESH, "rect_opaque: {STALE}");
        assert_eq!(wgsl_hash(crate::render::variant::rect_opaque_wgsl()), super::RECT_OPAQUE_DXBC_WGSL_BLAKE3, "rect_opaque WGSL: {STALE}");
        assert_eq!(windfoil_abi, super::RECT_OPAQUE_DXBC_ABI_FNV64, "rect_opaque ABI: {STALE}");
        assert_eq!(rune_core::blake3::hash(archived[0]).to_hex().as_str(), super::RECT_OPAQUE_DXBC_VS_BLAKE3, "rect_opaque.vs.dxbc hash: {STALE}");
        assert_eq!(rune_core::blake3::hash(archived[1]).to_hex().as_str(), super::RECT_OPAQUE_DXBC_FS_BLAKE3, "rect_opaque.fs.dxbc hash: {STALE}");
        assert!(dxbc_chunks_match(&opaque_vs, archived[0]), "rect_opaque.vs.dxbc: {STALE}");
        assert!(dxbc_chunks_match(&opaque_fs, archived[1]), "rect_opaque.fs.dxbc: {STALE}");
    }

    let start = logged_here().len();
    super::with_dxbc_enabled(false, || renderer.make_rect_fast(&gpu.device));
    let logged = logged_here();
    let (fast_vs, fast_fs) = (
        fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"),
    );
    assert!(!fast_vs.is_empty() && !fast_fs.is_empty(), "FXC produced empty bytecode for rect_fast");
    let archived = super::rect_fast_blobs().unwrap_or([&[]; 2]);
    if archived[0].is_empty() && archived[1].is_empty() {
        assert!(!super::RECT_FAST_FRESH, "absent rect_fast DXBC must not be marked fresh");
        assert!(
            super::rect_fast(&gpu.device, crate::render::variant::rect_fast_wgsl(), |_| ()).is_none(),
            "absent rect_fast DXBC must fall back cleanly",
        );
    } else {
        assert!(super::RECT_FAST_FRESH, "rect_fast: {STALE}");
        assert_eq!(wgsl_hash(crate::render::variant::rect_fast_wgsl()), super::RECT_FAST_DXBC_WGSL_BLAKE3, "rect_fast WGSL: {STALE}");
        assert_eq!(windfoil_abi, super::RECT_FAST_DXBC_ABI_FNV64, "rect_fast ABI: {STALE}");
        assert_eq!(rune_core::blake3::hash(archived[0]).to_hex().as_str(), super::RECT_FAST_DXBC_VS_BLAKE3, "rect_fast.vs.dxbc hash: {STALE}");
        assert_eq!(rune_core::blake3::hash(archived[1]).to_hex().as_str(), super::RECT_FAST_DXBC_FS_BLAKE3, "rect_fast.fs.dxbc hash: {STALE}");
        assert!(dxbc_chunks_match(&fast_vs, archived[0]), "rect_fast.vs.dxbc: {STALE}");
        assert!(dxbc_chunks_match(&fast_fs, archived[1]), "rect_fast.fs.dxbc: {STALE}");
    }

    let start = logged_here().len();
    super::with_dxbc_enabled(false, || renderer.make_blur_atlas(&gpu.device));
    let logged = logged_here();
    let (ba_vs, ba_fs) = (
        fxc(&stage(&logged[start..], "vs_blur_atlas"), "vs_blur_atlas", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs_blur_atlas"), "fs_blur_atlas", "ps_5_1"),
    );
    assert!(!ba_vs.is_empty() && !ba_fs.is_empty(), "FXC produced empty bytecode for blur_atlas");
    let archived = super::blur_atlas_blobs().unwrap_or([&[]; 2]);
    if archived[0].is_empty() && archived[1].is_empty() {
        assert!(!super::BLUR_ATLAS_FRESH, "absent blur_atlas DXBC must not be marked fresh");
        assert!(
            super::blur_atlas(&gpu.device, crate::render::fx_wgsl::blur_atlas(), |_| ()).is_none(),
            "absent blur_atlas DXBC must fall back cleanly",
        );
    } else {
        assert!(super::BLUR_ATLAS_FRESH, "blur_atlas: {STALE}");
        assert_eq!(wgsl_hash(crate::render::fx_wgsl::blur_atlas()), super::BLUR_ATLAS_DXBC_WGSL_BLAKE3, "blur_atlas WGSL: {STALE}");
        assert_eq!(crate::render::blur_atlas_abi_hash(), super::BLUR_ATLAS_DXBC_ABI_FNV64, "blur_atlas ABI: {STALE}");
        assert_eq!(rune_core::blake3::hash(archived[0]).to_hex().as_str(), super::BLUR_ATLAS_DXBC_VS_BLAKE3, "blur_atlas.vs.dxbc hash: {STALE}");
        assert_eq!(rune_core::blake3::hash(archived[1]).to_hex().as_str(), super::BLUR_ATLAS_DXBC_FS_BLAKE3, "blur_atlas.fs.dxbc hash: {STALE}");
        assert!(dxbc_chunks_match(&ba_vs, archived[0]), "blur_atlas.vs.dxbc: {STALE}");
        assert!(dxbc_chunks_match(&ba_fs, archived[1]), "blur_atlas.fs.dxbc: {STALE}");
    }
    let (bac_vs, bac_fs) = (
        fxc(&stage(&logged[start..], "vs_blur_atlas_composite"), "vs_blur_atlas_composite", "vs_5_1"),
        fxc(&stage(&logged[start..], "fs_blur_atlas_composite"), "fs_blur_atlas_composite", "ps_5_1"),
    );
    assert!(!bac_vs.is_empty() && !bac_fs.is_empty(), "FXC produced empty bytecode for blur_atlas_composite");
    let archived = super::blur_atlas_composite_blobs().unwrap_or([&[]; 2]);
    if archived[0].is_empty() && archived[1].is_empty() {
        assert!(!super::BLUR_ATLAS_COMPOSITE_FRESH, "absent blur_atlas_composite DXBC must not be marked fresh");
        assert!(
            super::blur_atlas_composite(&gpu.device, crate::render::fx_wgsl::blur_atlas_composite(), |_| ()).is_none(),
            "absent blur_atlas_composite DXBC must fall back cleanly",
        );
    } else {
        assert!(super::BLUR_ATLAS_COMPOSITE_FRESH, "blur_atlas_composite: {STALE}");
        assert_eq!(wgsl_hash(crate::render::fx_wgsl::blur_atlas_composite()), super::BLUR_ATLAS_COMPOSITE_DXBC_WGSL_BLAKE3, "blur_atlas_composite WGSL: {STALE}");
        assert_eq!(windfoil_abi, super::BLUR_ATLAS_COMPOSITE_DXBC_ABI_FNV64, "blur_atlas_composite ABI: {STALE}");
        assert_eq!(rune_core::blake3::hash(archived[0]).to_hex().as_str(), super::BLUR_ATLAS_COMPOSITE_DXBC_VS_BLAKE3, "blur_atlas_composite.vs.dxbc hash: {STALE}");
        assert_eq!(rune_core::blake3::hash(archived[1]).to_hex().as_str(), super::BLUR_ATLAS_COMPOSITE_DXBC_FS_BLAKE3, "blur_atlas_composite.fs.dxbc hash: {STALE}");
        assert!(dxbc_chunks_match(&bac_vs, archived[0]), "blur_atlas_composite.vs.dxbc: {STALE}");
        assert!(dxbc_chunks_match(&bac_fs, archived[1]), "blur_atlas_composite.fs.dxbc: {STALE}");
    }

    if gpu.device.features().contains(rune_gpu::Features::DUAL_SOURCE_BLENDING) {
        let start = logged_here().len();
        super::with_dxbc_enabled(false, || renderer.make_compact_glyph_lcd(&gpu.device));
        let logged = logged_here();
        let (lcd_vs, lcd_fs) = (
            fxc(&stage(&logged[start..], "vs_glyph_compact_lcd"), "vs_glyph_compact_lcd", "vs_5_1"),
            fxc(&stage(&logged[start..], "fs_glyph_compact_lcd"), "fs_glyph_compact_lcd", "ps_5_1"),
        );
        assert!(!lcd_vs.is_empty() && !lcd_fs.is_empty(), "FXC produced empty bytecode for glyph_compact_lcd");
        let archived = super::glyph_compact_lcd_blobs().unwrap_or([&[]; 2]);
        if archived[0].is_empty() && archived[1].is_empty() {
            assert!(!super::GLYPH_COMPACT_LCD_FRESH, "absent glyph_compact_lcd DXBC must not be marked fresh");
            assert!(
                super::glyph_compact_lcd(&gpu.device, crate::render::uber_wgsl::glyph_compact_lcd(), |_| ()).is_none(),
                "absent glyph_compact_lcd DXBC must fall back cleanly",
            );
        } else {
            assert!(super::GLYPH_COMPACT_LCD_FRESH, "glyph_compact_lcd: {STALE}");
            assert_eq!(wgsl_hash(crate::render::uber_wgsl::glyph_compact_lcd()), super::GLYPH_COMPACT_LCD_DXBC_WGSL_BLAKE3, "glyph_compact_lcd WGSL: {STALE}");
            assert_eq!(crate::render::glyph_compact_abi_hash(), super::GLYPH_COMPACT_LCD_DXBC_ABI_FNV64, "glyph_compact_lcd ABI: {STALE}");
            assert_eq!(rune_core::blake3::hash(archived[0]).to_hex().as_str(), super::GLYPH_COMPACT_LCD_DXBC_VS_BLAKE3, "glyph_compact_lcd.vs.dxbc hash: {STALE}");
            assert_eq!(rune_core::blake3::hash(archived[1]).to_hex().as_str(), super::GLYPH_COMPACT_LCD_DXBC_FS_BLAKE3, "glyph_compact_lcd.fs.dxbc hash: {STALE}");
            assert!(dxbc_chunks_match(&lcd_vs, archived[0]), "glyph_compact_lcd.vs.dxbc: {STALE}");
            assert!(dxbc_chunks_match(&lcd_fs, archived[1]), "glyph_compact_lcd.fs.dxbc: {STALE}");
        }

        let start = logged_here().len();
        super::with_dxbc_enabled(false, || renderer.make_glyph_lcd_atlas(&gpu.device));
        let logged = logged_here();
        let (atlas_vs, atlas_fs) = (
            fxc(&stage(&logged[start..], "vs_glyph_lcd_atlas"), "vs_glyph_lcd_atlas", "vs_5_1"),
            fxc(&stage(&logged[start..], "fs_glyph_lcd_atlas"), "fs_glyph_lcd_atlas", "ps_5_1"),
        );
        assert!(!atlas_vs.is_empty() && !atlas_fs.is_empty(), "FXC produced empty bytecode for glyph_lcd_atlas");
        let archived = super::glyph_lcd_atlas_blobs().unwrap_or([&[]; 2]);
        if archived[0].is_empty() && archived[1].is_empty() {
            assert!(!super::GLYPH_LCD_ATLAS_FRESH, "absent glyph_lcd_atlas DXBC must not be marked fresh");
            assert!(
                super::glyph_lcd_atlas(&gpu.device, crate::render::uber_wgsl::glyph_lcd_atlas(), |_| ()).is_none(),
                "absent glyph_lcd_atlas DXBC must fall back cleanly",
            );
        } else {
            assert!(super::GLYPH_LCD_ATLAS_FRESH, "glyph_lcd_atlas: {STALE}");
            assert_eq!(wgsl_hash(crate::render::uber_wgsl::glyph_lcd_atlas()), super::GLYPH_LCD_ATLAS_DXBC_WGSL_BLAKE3, "glyph_lcd_atlas WGSL: {STALE}");
            assert_eq!(crate::render::variant::windfoil_abi_hash(), super::GLYPH_LCD_ATLAS_DXBC_ABI_FNV64, "glyph_lcd_atlas ABI: {STALE}");
            assert_eq!(rune_core::blake3::hash(archived[0]).to_hex().as_str(), super::GLYPH_LCD_ATLAS_DXBC_VS_BLAKE3, "glyph_lcd_atlas.vs.dxbc hash: {STALE}");
            assert_eq!(rune_core::blake3::hash(archived[1]).to_hex().as_str(), super::GLYPH_LCD_ATLAS_DXBC_FS_BLAKE3, "glyph_lcd_atlas.fs.dxbc hash: {STALE}");
            assert!(dxbc_chunks_match(&atlas_vs, archived[0]), "glyph_lcd_atlas.vs.dxbc: {STALE}");
            assert!(dxbc_chunks_match(&atlas_fs, archived[1]), "glyph_lcd_atlas.fs.dxbc: {STALE}");
        }

    }
}

pub(super) struct PairedDxbcExpect<'a> {
    pub(super) name: &'a str,
    pub(super) vs_entry: &'a str,
    pub(super) fs_entry: &'a str,
    pub(super) wgsl: &'a str,
    pub(super) abi_now: u64,
    pub(super) blobs: [&'a [u8]; 2],
    pub(super) fresh: bool,
    pub(super) rec_wgsl: &'a str,
    pub(super) rec_vs: &'a str,
    pub(super) rec_fs: &'a str,
    pub(super) rec_abi: u64,
}

pub(super) fn verify_paired_dxbc(spec: PairedDxbcExpect<'_>, make: impl FnOnce()) {
    let start = logged_here().len();
    super::with_dxbc_enabled(false, make);
    let logged = logged_here();
    let vs = fxc(&stage(&logged[start..], spec.vs_entry), spec.vs_entry, "vs_5_1");
    let fs = fxc(&stage(&logged[start..], spec.fs_entry), spec.fs_entry, "ps_5_1");
    assert!(!vs.is_empty() && !fs.is_empty(), "FXC produced empty bytecode for {}", spec.name);
    assert!(spec.fresh, "{}: {STALE}", spec.name);
    assert_eq!(wgsl_hash(spec.wgsl), spec.rec_wgsl, "{} WGSL: {STALE}", spec.name);
    assert_eq!(spec.abi_now, spec.rec_abi, "{} ABI: {STALE}", spec.name);
    assert_eq!(rune_core::blake3::hash(spec.blobs[0]).to_hex().as_str(), spec.rec_vs, "{}.vs.dxbc hash: {STALE}", spec.name);
    assert_eq!(rune_core::blake3::hash(spec.blobs[1]).to_hex().as_str(), spec.rec_fs, "{}.fs.dxbc hash: {STALE}", spec.name);
    assert!(dxbc_chunks_match(&vs, spec.blobs[0]), "{}.vs.dxbc: {STALE}", spec.name);
    assert!(dxbc_chunks_match(&fs, spec.blobs[1]), "{}.fs.dxbc: {STALE}", spec.name);
}

#[test]
fn fast_pass_dxbc_is_fresh() {
    capture();
    let Some(gpu) = crate::render::Gpu::test_headless() else { return };
    let renderer = crate::render::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    let compact_abi = crate::render::glyph_compact_abi_hash();
    let windfoil_abi = crate::render::variant::windfoil_abi_hash();

    verify_paired_dxbc(
        PairedDxbcExpect {
            name: "glyph_compact_unfaded",
            vs_entry: "vs_glyph_compact_unfaded",
            fs_entry: "fs_glyph_compact_unfaded",
            wgsl: crate::render::uber_wgsl::glyph_compact_unfaded(),
            abi_now: compact_abi,
            blobs: super::glyph_compact_unfaded_blobs().unwrap_or([&[]; 2]),
            fresh: super::GLYPH_COMPACT_UNFADED_FRESH,
            rec_wgsl: super::GLYPH_COMPACT_UNFADED_DXBC_WGSL_BLAKE3,
            rec_vs: super::GLYPH_COMPACT_UNFADED_DXBC_VS_BLAKE3,
            rec_fs: super::GLYPH_COMPACT_UNFADED_DXBC_FS_BLAKE3,
            rec_abi: super::GLYPH_COMPACT_UNFADED_DXBC_ABI_FNV64,
        },
        || renderer.make_compact_glyph_unfaded(&gpu.device),
    );
    verify_paired_dxbc(
        PairedDxbcExpect {
            name: "glyph_compact_lcd_gray",
            vs_entry: "vs_glyph_compact",
            fs_entry: "fs_glyph_compact_lcd_gray",
            wgsl: crate::render::uber_wgsl::glyph_compact(),
            abi_now: compact_abi,
            blobs: super::glyph_compact_lcd_gray_blobs().unwrap_or([&[]; 2]),
            fresh: super::GLYPH_COMPACT_LCD_GRAY_FRESH,
            rec_wgsl: super::GLYPH_COMPACT_LCD_GRAY_DXBC_WGSL_BLAKE3,
            rec_vs: super::GLYPH_COMPACT_LCD_GRAY_DXBC_VS_BLAKE3,
            rec_fs: super::GLYPH_COMPACT_LCD_GRAY_DXBC_FS_BLAKE3,
            rec_abi: super::GLYPH_COMPACT_LCD_GRAY_DXBC_ABI_FNV64,
        },
        || renderer.make_compact_glyph_lcd_gray(&gpu.device),
    );
    verify_paired_dxbc(
        PairedDxbcExpect {
            name: "image_fast",
            vs_entry: "vs",
            fs_entry: "fs",
            wgsl: crate::render::variant::image_fast_wgsl(),
            abi_now: windfoil_abi,
            blobs: super::image_fast_blobs().unwrap_or([&[]; 2]),
            fresh: super::IMAGE_FAST_FRESH,
            rec_wgsl: super::IMAGE_FAST_DXBC_WGSL_BLAKE3,
            rec_vs: super::IMAGE_FAST_DXBC_VS_BLAKE3,
            rec_fs: super::IMAGE_FAST_DXBC_FS_BLAKE3,
            rec_abi: super::IMAGE_FAST_DXBC_ABI_FNV64,
        },
        || renderer.make_image_fast(&gpu.device),
    );
    let filter_wgsl = crate::render::filter_composite_wgsl();
    verify_paired_dxbc(
        PairedDxbcExpect {
            name: "backdrop_filter_composite",
            vs_entry: "vs",
            fs_entry: "fs",
            wgsl: &filter_wgsl,
            abi_now: crate::render::backdrop_filter_composite_abi_hash(),
            blobs: super::backdrop_filter_composite_blobs().unwrap_or([&[]; 2]),
            fresh: super::BACKDROP_FILTER_COMPOSITE_FRESH,
            rec_wgsl: super::BACKDROP_FILTER_COMPOSITE_DXBC_WGSL_BLAKE3,
            rec_vs: super::BACKDROP_FILTER_COMPOSITE_DXBC_VS_BLAKE3,
            rec_fs: super::BACKDROP_FILTER_COMPOSITE_DXBC_FS_BLAKE3,
            rec_abi: super::BACKDROP_FILTER_COMPOSITE_DXBC_ABI_FNV64,
        },
        || renderer.make_backdrop_filter_composite(&gpu.device),
    );
    if gpu.device.features().contains(rune_gpu::Features::DUAL_SOURCE_BLENDING) {
        verify_paired_dxbc(
            PairedDxbcExpect {
                name: "glyph_compact_lcd_unfaded",
                vs_entry: "vs_glyph_compact_lcd_unfaded",
                fs_entry: "fs_glyph_compact_lcd_unfaded",
                wgsl: crate::render::uber_wgsl::glyph_compact_lcd_unfaded(),
                abi_now: compact_abi,
                blobs: super::glyph_compact_lcd_unfaded_blobs().unwrap_or([&[]; 2]),
                fresh: super::GLYPH_COMPACT_LCD_UNFADED_FRESH,
                rec_wgsl: super::GLYPH_COMPACT_LCD_UNFADED_DXBC_WGSL_BLAKE3,
                rec_vs: super::GLYPH_COMPACT_LCD_UNFADED_DXBC_VS_BLAKE3,
                rec_fs: super::GLYPH_COMPACT_LCD_UNFADED_DXBC_FS_BLAKE3,
                rec_abi: super::GLYPH_COMPACT_LCD_UNFADED_DXBC_ABI_FNV64,
            },
            || renderer.make_compact_glyph_lcd_unfaded(&gpu.device),
        );
    }
}

/// rune-media-surface's video pass (native surfaces): its two stages and the hash of the WGSL they came
/// from, which `native_surface::dxbc` checks before it uses them.
#[cfg(feature = "media")]
#[test]
fn video_dxbc_is_fresh() {
    capture();
    let Some(gpu) = crate::render::Gpu::test_headless() else { return };
    let media = concat!(env!("CARGO_MANIFEST_DIR"), "/../rune-media-surface");
    let wgsl = std::fs::read_to_string(format!("{media}/src/native_surface/video.wgsl")).unwrap();
    let recorded = std::fs::read_to_string(format!("{media}/src/native_surface/dxbc_hash.rs")).unwrap();
    assert!(recorded.contains(&format!("\"{}\"", wgsl_hash(&wgsl))), "video.wgsl: {STALE}");
    let start = logged_here().len();
    crate::native_surface::SurfaceRenderer::compile_wgsl_now(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    let logged = logged_here();
    let (vs, fs) = (fxc(&stage(&logged[start..], "vs"), "vs", "vs_5_1"), fxc(&stage(&logged[start..], "fs"), "fs", "ps_5_1"));
    assert!(rune_gpu::lookup_builtin_dxbc(&wgsl, "vs").is_some_and(|b| dxbc_chunks_match(&vs, b)), "video.vs.dxbc: {STALE}");
    assert!(rune_gpu::lookup_builtin_dxbc(&wgsl, "fs").is_some_and(|b| dxbc_chunks_match(&fs, b)), "video.fs.dxbc: {STALE}");
}

/// A DX12 device loads every precompiled shader (general uber, pinned kinds and built-in passes),
/// and without the passthrough path compiles the WGSL.
#[test]
fn renderers_load_the_precompiled_uber_shader() {
    let Some(gpu) = crate::render::Gpu::test_headless() else { return };
    assert!(super::uber(&gpu.device, |_| ()).is_some(), "a DX12 device takes the uber bytecode");
    for (at, spec) in crate::render::variant::DXBC_PINNED.iter().enumerate() {
        if super::fragment_pinned(at).unwrap_or(&[]).is_empty() {
            assert!(!super::PINNED_FRESH[at], "absent pinned {} must not be fresh", spec.tag);
            assert!(
                super::uber_pinned_slot(&gpu.device, spec.slot, |_| ()).is_none(),
                "absent pinned slot {} ({}) falls back cleanly",
                spec.slot,
                spec.tag,
            );
        } else {
            assert!(
                super::uber_pinned_slot(&gpu.device, spec.slot, |_| ()).is_some(),
                "pinned slot {} (kind {}) loads",
                spec.slot,
                spec.kind,
            );
        }
    }
    assert!(super::surface_alpha(&gpu.device, crate::render::surface_alpha::WGSL, |_| ()).is_some(), "straight alpha loads");
    assert!(super::layer_blur(&gpu.device, crate::render::layer_blur::WGSL, |_| ()).is_some(), "layer blur loads");
    assert!(super::backdrop_blur(&gpu.device, crate::render::backdrop_blur::BLUR_WGSL, |_| ()).is_some(), "backdrop blur loads");
    assert!(super::backdrop_composite(&gpu.device, &crate::render::backdrop_blur::composite_wgsl()).is_some(), "backdrop composite loads");
    if super::glyph_compact_blobs().is_none() {
        assert!(!super::GLYPH_COMPACT_FRESH, "absent glyph_compact must not be fresh");
        assert!(
            super::glyph_compact(&gpu.device, crate::render::uber_wgsl::glyph_compact(), |_| ()).is_none(),
            "absent compact glyph falls back cleanly",
        );
    } else {
        assert!(super::GLYPH_COMPACT_FRESH, "present glyph_compact must be fresh");
        assert!(
            super::glyph_compact(&gpu.device, crate::render::uber_wgsl::glyph_compact(), |_| ()).is_some(),
            "compact glyph loads",
        );
    }
    assert!(super::with_dxbc_enabled(false, || super::uber(&gpu.device, |_| ())).is_none());
    assert!(
        super::with_dxbc_enabled(false, || {
            super::uber_pinned_slot(&gpu.device, crate::render::variant::PINNED_SLOT_TRIANGLE, |_| ())
        })
        .is_none()
    );
    if super::rect_opaque_blobs().is_none() {
        assert!(!super::RECT_OPAQUE_FRESH, "absent rect_opaque must not be fresh");
        assert!(
            super::rect_opaque(&gpu.device, crate::render::variant::rect_opaque_wgsl(), |_| ()).is_none(),
            "absent rect_opaque falls back cleanly",
        );
    } else {
        assert!(super::RECT_OPAQUE_FRESH, "present rect_opaque must be fresh");
        assert!(
            super::rect_opaque(&gpu.device, crate::render::variant::rect_opaque_wgsl(), |_| ()).is_some(),
            "rect_opaque loads",
        );
    }
    if super::rect_fast_blobs().is_none() {
        assert!(!super::RECT_FAST_FRESH, "absent rect_fast must not be fresh");
        assert!(
            super::rect_fast(&gpu.device, crate::render::variant::rect_fast_wgsl(), |_| ()).is_none(),
            "absent rect_fast falls back cleanly",
        );
    } else {
        assert!(super::RECT_FAST_FRESH, "present rect_fast must be fresh");
        assert!(
            super::rect_fast(&gpu.device, crate::render::variant::rect_fast_wgsl(), |_| ()).is_some(),
            "rect_fast loads",
        );
    }
    if super::glyph_compact_lcd_blobs().is_none() {
        assert!(!super::GLYPH_COMPACT_LCD_FRESH, "absent glyph_compact_lcd must not be fresh");
        assert!(
            super::glyph_compact_lcd(&gpu.device, crate::render::uber_wgsl::glyph_compact_lcd(), |_| ()).is_none(),
            "absent compact LCD glyph falls back cleanly",
        );
    } else {
        assert!(super::GLYPH_COMPACT_LCD_FRESH, "present glyph_compact_lcd must be fresh");
        assert!(
            super::glyph_compact_lcd(&gpu.device, crate::render::uber_wgsl::glyph_compact_lcd(), |_| ()).is_some(),
            "compact LCD glyph loads",
        );
    }
    if super::glyph_lcd_atlas_blobs().is_none() {
        assert!(!super::GLYPH_LCD_ATLAS_FRESH, "absent glyph_lcd_atlas must not be fresh");
        assert!(
            super::glyph_lcd_atlas(&gpu.device, crate::render::uber_wgsl::glyph_lcd_atlas(), |_| ()).is_none(),
            "absent LCD atlas glyph falls back cleanly",
        );
    } else {
        assert!(super::GLYPH_LCD_ATLAS_FRESH, "present glyph_lcd_atlas must be fresh");
        assert!(
            super::glyph_lcd_atlas(&gpu.device, crate::render::uber_wgsl::glyph_lcd_atlas(), |_| ()).is_some(),
            "LCD atlas glyph loads",

        );
    }
    assert!(
        super::with_dxbc_enabled(false, || {
            super::glyph_compact(&gpu.device, crate::render::uber_wgsl::glyph_compact(), |_| ())
        })
        .is_none()
    );
    assert!(
        super::with_dxbc_enabled(false, || {
            super::rect_opaque(&gpu.device, crate::render::variant::rect_opaque_wgsl(), |_| ())
        })
        .is_none()
    );
    assert!(
        super::with_dxbc_enabled(false, || {
            super::glyph_compact_lcd(&gpu.device, crate::render::uber_wgsl::glyph_compact_lcd(), |_| ())
        })
        .is_none()
    );
    assert!(
        super::with_dxbc_enabled(false, || {
            super::rect_fast(&gpu.device, crate::render::variant::rect_fast_wgsl(), |_| ())
        })
        .is_none()
    );
    assert!(super::GLYPH_COMPACT_UNFADED_FRESH && super::glyph_compact_unfaded(&gpu.device, crate::render::uber_wgsl::glyph_compact_unfaded(), |_| ()).is_some());
    assert!(super::GLYPH_COMPACT_LCD_UNFADED_FRESH && super::glyph_compact_lcd_unfaded(&gpu.device, crate::render::uber_wgsl::glyph_compact_lcd_unfaded(), |_| ()).is_some());
    assert!(super::GLYPH_COMPACT_LCD_GRAY_FRESH && super::glyph_compact_lcd_gray(&gpu.device, crate::render::uber_wgsl::glyph_compact(), |_| ()).is_some());
    assert!(super::IMAGE_FAST_FRESH && super::image_fast(&gpu.device, crate::render::variant::image_fast_wgsl(), |_| ()).is_some());
    assert!(super::BACKDROP_FILTER_COMPOSITE_FRESH && super::backdrop_filter_composite(&gpu.device, &crate::render::filter_composite_wgsl()).is_some());
    assert!(super::with_dxbc_enabled(false, || super::glyph_lcd_atlas(&gpu.device, crate::render::uber_wgsl::glyph_lcd_atlas(), |_| ())).is_none());
    assert!(super::with_dxbc_enabled(false, || super::glyph_compact_unfaded(&gpu.device, crate::render::uber_wgsl::glyph_compact_unfaded(), |_| ())).is_none());
    assert!(super::with_dxbc_enabled(false, || super::glyph_compact_lcd_unfaded(&gpu.device, crate::render::uber_wgsl::glyph_compact_lcd_unfaded(), |_| ())).is_none());
    assert!(super::with_dxbc_enabled(false, || super::glyph_compact_lcd_gray(&gpu.device, crate::render::uber_wgsl::glyph_compact(), |_| ())).is_none());
    assert!(super::with_dxbc_enabled(false, || super::image_fast(&gpu.device, crate::render::variant::image_fast_wgsl(), |_| ())).is_none());
    assert!(super::with_dxbc_enabled(false, || super::backdrop_filter_composite(&gpu.device, &crate::render::filter_composite_wgsl())).is_none());
    drop(crate::render::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm));
}

#[test]
fn layer_effect_dxbc_is_fresh() {
    capture();
    let Some(gpu) = crate::render::Gpu::test_headless() else { return };
    let renderer = crate::render::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
    verify_paired_dxbc(
        PairedDxbcExpect {
            name: "affine",
            vs_entry: "vs",
            fs_entry: "fs",
            wgsl: &crate::render::affine_layer_wgsl(),
            abi_now: crate::render::variant::windfoil_abi_hash(),
            blobs: super::affine_blobs().unwrap_or([&[]; 2]),
            fresh: super::AFFINE_FRESH,
            rec_wgsl: super::AFFINE_DXBC_WGSL_BLAKE3,
            rec_vs: super::AFFINE_DXBC_VS_BLAKE3,
            rec_fs: super::AFFINE_DXBC_FS_BLAKE3,
            rec_abi: super::AFFINE_DXBC_ABI_FNV64,
        },
        || renderer.make_affine_layer(&gpu.device),
    );
    verify_paired_dxbc(
        PairedDxbcExpect {
            name: "layer_mask",
            vs_entry: "vs",
            fs_entry: "fs",
            wgsl: &crate::render::layer_mask_wgsl(),
            abi_now: crate::render::layer_mask_abi_hash(),
            blobs: super::layer_mask_blobs().unwrap_or([&[]; 2]),
            fresh: super::LAYER_MASK_FRESH,
            rec_wgsl: super::LAYER_MASK_DXBC_WGSL_BLAKE3,
            rec_vs: super::LAYER_MASK_DXBC_VS_BLAKE3,
            rec_fs: super::LAYER_MASK_DXBC_FS_BLAKE3,
            rec_abi: super::LAYER_MASK_DXBC_ABI_FNV64,
        },
        || renderer.make_layer_mask(&gpu.device),
    );
    verify_paired_dxbc(
        PairedDxbcExpect {
            name: "scroll_fade_blur_pass1",
            vs_entry: "vs",
            fs_entry: "fs",
            wgsl: &crate::render::scroll_fade_blur_pass1_wgsl(),
            abi_now: crate::render::scroll_fade_blur_pass1_abi_hash(),
            blobs: super::scroll_fade_blur_pass1_blobs().unwrap_or([&[]; 2]),
            fresh: super::SCROLL_FADE_BLUR_PASS1_FRESH,
            rec_wgsl: super::SCROLL_FADE_BLUR_PASS1_DXBC_WGSL_BLAKE3,
            rec_vs: super::SCROLL_FADE_BLUR_PASS1_DXBC_VS_BLAKE3,
            rec_fs: super::SCROLL_FADE_BLUR_PASS1_DXBC_FS_BLAKE3,
            rec_abi: super::SCROLL_FADE_BLUR_PASS1_DXBC_ABI_FNV64,
        },
        || renderer.make_scroll_fade_blur_pass1(&gpu.device),
    );
    verify_paired_dxbc(
        PairedDxbcExpect {
            name: "scroll_fade_blur_composite",
            vs_entry: "vs",
            fs_entry: "fs",
            wgsl: &crate::render::scroll_fade_blur_composite_wgsl(),
            abi_now: crate::render::scroll_fade_blur_composite_abi_hash(),
            blobs: super::scroll_fade_blur_composite_blobs().unwrap_or([&[]; 2]),
            fresh: super::SCROLL_FADE_BLUR_COMPOSITE_FRESH,
            rec_wgsl: super::SCROLL_FADE_BLUR_COMPOSITE_DXBC_WGSL_BLAKE3,
            rec_vs: super::SCROLL_FADE_BLUR_COMPOSITE_DXBC_VS_BLAKE3,
            rec_fs: super::SCROLL_FADE_BLUR_COMPOSITE_DXBC_FS_BLAKE3,
            rec_abi: super::SCROLL_FADE_BLUR_COMPOSITE_DXBC_ABI_FNV64,
        },
        || renderer.make_scroll_fade_blur_composite(&gpu.device),
    );
}

#[test]
fn layer_effect_dxbc_loads_and_respects_disable_toggle() {
    let Some(gpu) = crate::render::Gpu::test_headless() else { return };
    let cases: [(&str, bool, fn(&rune_gpu::Device, &str) -> Option<super::Shaders>, String); 4] = [
        ("affine", super::AFFINE_FRESH, super::affine, crate::render::affine_layer_wgsl()),
        ("layer_mask", super::LAYER_MASK_FRESH, super::layer_mask, crate::render::layer_mask_wgsl()),
        ("scroll_fade_blur_pass1", super::SCROLL_FADE_BLUR_PASS1_FRESH, super::scroll_fade_blur_pass1, crate::render::scroll_fade_blur_pass1_wgsl()),
        ("scroll_fade_blur_composite", super::SCROLL_FADE_BLUR_COMPOSITE_FRESH, super::scroll_fade_blur_composite, crate::render::scroll_fade_blur_composite_wgsl()),
    ];
    for (name, fresh, load, wgsl) in cases {
        assert!(fresh, "{name} DXBC must be fresh");
        assert!(load(&gpu.device, &wgsl).is_some(), "{name} DXBC must load");
        assert!(super::with_dxbc_enabled(false, || load(&gpu.device, &wgsl)).is_none(), "{name} must honor disable toggle");
    }
}

#[test]
fn dxbc_pinned_slot_keying_never_collides_with_raw_kind_or_vulkan_slots() {
    use crate::render::variant::{
        DXBC_PINNED, PINNED_SLOT_GLYPH, PINNED_SLOT_GLYPH_ATLAS, PINNED_SLOT_IMAGE,
        PINNED_SLOT_IMAGE_FAST, PINNED_SLOT_LAYER, PINNED_SLOT_RECT, PINNED_SLOT_RECT_FAST,
        PINNED_SLOT_RECT_OPAQUE, PINNED_SLOT_SHADOW, PINNED_SLOT_TRIANGLE, PINNED_SLOTS,
    };

    // Public 3-kind table stays intact; internal DXBC table adds Triangle on slot 7 (not kind 6)
    // and outline-free Classic GlyphAtlas (slot 5), Image (slot 3), and Layer (slot 6).
    assert_eq!(crate::render::PINNED_KINDS, [0, 1, 2]);
    assert_eq!(crate::render::DXBC_PINNED_KINDS, &[0, 1, 2, 6, 2, 7, 8]);
    assert_eq!(DXBC_PINNED.len(), 7);
    assert_eq!(super::pinned_spec_index(PINNED_SLOT_RECT), Some(0));
    assert_eq!(super::pinned_spec_index(PINNED_SLOT_SHADOW), Some(1));
    assert_eq!(super::pinned_spec_index(PINNED_SLOT_GLYPH), Some(2));
    assert_eq!(super::pinned_spec_index(PINNED_SLOT_TRIANGLE), Some(3));
    assert_eq!(super::pinned_spec_index(PINNED_SLOT_GLYPH_ATLAS), Some(4));
    assert_eq!(super::pinned_spec_index(PINNED_SLOT_IMAGE), Some(5));
    assert_eq!(super::pinned_spec_index(PINNED_SLOT_LAYER), Some(6));
    assert_eq!(DXBC_PINNED[3].kind, crate::render::Kind::Triangle.as_u32());
    assert_ne!(PINNED_SLOT_TRIANGLE, crate::render::Kind::Triangle.as_u32() as usize);
    assert_eq!(DXBC_PINNED[4].kind, crate::render::Kind::Glyph.as_u32());
    assert!(DXBC_PINNED[4].classic);
    assert!(!DXBC_PINNED[2].classic);
    assert_eq!(DXBC_PINNED[5].kind, crate::render::Kind::Image.as_u32());
    assert!(DXBC_PINNED[5].classic);
    assert_eq!(DXBC_PINNED[5].tag, "k7");
    assert_eq!(DXBC_PINNED[6].kind, crate::render::Kind::Layer.as_u32());
    assert!(DXBC_PINNED[6].classic);
    assert_eq!(DXBC_PINNED[6].tag, "k8");
    assert_ne!(PINNED_SLOT_LAYER, crate::render::Kind::Layer.as_u32() as usize);

    // Vulkan-only `ImageFast`, standalone rect passes, and out-of-range indices must never
    // resolve to a DXBC uber pinned fragment.
    for non_dxbc_slot in [
        PINNED_SLOT_IMAGE_FAST,
        PINNED_SLOT_RECT_OPAQUE,
        PINNED_SLOT_RECT_FAST,
        PINNED_SLOTS,
    ] {
        assert_eq!(super::pinned_spec_index(non_dxbc_slot), None, "slot {non_dxbc_slot} must not map to DXBC");
    }

    if let Some(gpu) = crate::render::Gpu::test_headless() {
        assert!(super::uber_pinned_slot(&gpu.device, PINNED_SLOT_IMAGE_FAST, |_| ()).is_none());
        for (at, slot) in [(5, PINNED_SLOT_IMAGE), (6, PINNED_SLOT_LAYER)] {
            let loaded = super::uber_pinned_slot(&gpu.device, slot, |_| ()).is_some();
            assert_eq!(loaded, !super::fragment_pinned(at).unwrap_or(&[]).is_empty());
        }
        assert!(super::uber_pinned_slot(&gpu.device, PINNED_SLOT_RECT_OPAQUE, |_| ()).is_none());
        assert!(super::uber_pinned_slot(&gpu.device, PINNED_SLOT_RECT_FAST, |_| ()).is_none());
    }
}

#[test]
fn pinned_fresh_at_rejects_cold_missing_or_stale_hashes() {
    let wgsl = ["w0", "w1", "w2", "w6", "w2_atlas", "w7", "w8"];
    let fs = ["f0", "f1", "f2", "f6", "f2_atlas", "f7", "f8"];
    let vs = "vs";

    for at in 0..7 {
        assert!(super::pinned_fresh_at(at, &wgsl, &fs, vs, &wgsl, &fs, vs));
    }
    // Cold / pre-regen recorded list with 5 entries leaves slots 5..7 (k7, k8) stale while 0..5 stay fresh.
    for at in 0..5 {
        assert!(super::pinned_fresh_at(at, &wgsl, &fs, vs, &wgsl[..5], &fs[..5], vs));
    }
    assert!(!super::pinned_fresh_at(5, &wgsl, &fs, vs, &wgsl[..5], &fs[..5], vs));
    assert!(!super::pinned_fresh_at(6, &wgsl, &fs, vs, &wgsl[..5], &fs[..5], vs));

    // Missing files produce empty FS hashes and must fail closed even if recorded matches empty.
    let missing_fs = ["f0", "f1", "f2", "f6", "f2_atlas", "", ""];
    assert!(!super::pinned_fresh_at(5, &wgsl, &missing_fs, vs, &wgsl, &missing_fs, vs));
    assert!(!super::pinned_fresh_at(6, &wgsl, &missing_fs, vs, &wgsl, &missing_fs, vs));

    // Mismatched WGSL or FS hash invalidates only the affected slot; mismatched VS invalidates all slots.
    let stale_wgsl = ["w0", "w1", "w2", "w6", "w2_atlas", "w7_old", "w8_old"];
    let stale_fs = ["f0", "f1", "f2", "f6", "f2_atlas", "f7_old", "f8_old"];
    assert!(super::pinned_fresh_at(0, &wgsl, &fs, vs, &stale_wgsl, &fs, vs));
    assert!(!super::pinned_fresh_at(5, &wgsl, &fs, vs, &stale_wgsl, &fs, vs));
    assert!(!super::pinned_fresh_at(6, &wgsl, &fs, vs, &stale_wgsl, &fs, vs));
    assert!(!super::pinned_fresh_at(5, &wgsl, &fs, vs, &wgsl, &stale_fs, vs));
    assert!(!super::pinned_fresh_at(6, &wgsl, &fs, vs, &wgsl, &stale_fs, vs));
    for at in 0..7 {
        assert!(!super::pinned_fresh_at(at, &wgsl, &fs, vs, &wgsl, &fs, "vs_old"));
    }
}

#[test]
fn glyph_compact_ready_degrades_cleanly_when_absent_or_unrecorded() {
    assert!(!super::glyph_compact_ready(b"", b"fs", "w", "v", "f", 1));
    assert!(!super::glyph_compact_ready(b"vs", b"", "w", "v", "f", 1));
    assert!(!super::glyph_compact_ready(b"vs", b"fs", "", "v", "f", 1));
    assert!(!super::glyph_compact_ready(b"vs", b"fs", "w", "", "f", 1));
    assert!(!super::glyph_compact_ready(b"vs", b"fs", "w", "v", "", 1));
    assert!(!super::glyph_compact_ready(b"vs", b"fs", "w", "v", "f", 0));
    assert!(super::glyph_compact_ready(b"vs", b"fs", "w", "v", "f", 1));
}

#[test]
fn glyph_compact_fresh_for_verifies_stage_blobs_wgsl_and_compact_abi() {
    let vs = b"compact_vs_blob";
    let fs = b"compact_fs_blob";
    let wgsl = "line1\nline2\n";
    let wgsl_crlf = "line1\r\nline2\r\n";
    let wgsl_h = rune_core::blake3::hash(wgsl.as_bytes()).to_hex().to_string();
    let vs_h = rune_core::blake3::hash(vs).to_hex().to_string();
    let fs_h = rune_core::blake3::hash(fs).to_hex().to_string();
    let compact_abi = crate::render::glyph_compact_abi_hash();
    let uber_abi = crate::render::variant::windfoil_abi_hash();

    assert_ne!(compact_abi, 0);
    assert_ne!(compact_abi, uber_abi, "compact-glyph ABI must be distinct from uber ABI");
    assert!(super::glyph_compact_fresh_for(vs, fs, wgsl, compact_abi, &wgsl_h, &vs_h, &fs_h, compact_abi));
    assert!(super::glyph_compact_fresh_for(vs, fs, wgsl_crlf, compact_abi, &wgsl_h, &vs_h, &fs_h, compact_abi));
    assert!(!super::glyph_compact_fresh_for(b"stale_vs", fs, wgsl, compact_abi, &wgsl_h, &vs_h, &fs_h, compact_abi));
    assert!(!super::glyph_compact_fresh_for(vs, b"stale_fs", wgsl, compact_abi, &wgsl_h, &vs_h, &fs_h, compact_abi));
    assert!(!super::glyph_compact_fresh_for(vs, fs, "changed\n", compact_abi, &wgsl_h, &vs_h, &fs_h, compact_abi));
    assert!(!super::glyph_compact_fresh_for(vs, fs, wgsl, compact_abi, &wgsl_h, &vs_h, &fs_h, uber_abi));

    // Mutating group 1 dynamic-offset binding or 24 B vertex stride must change the compact ABI hash.
    let g0 = crate::render::variant::windfoil_bind_entries();
    let mut g1_changed = crate::render::draw::compact_glyph::compact_glyph_style_bind_entries();
    g1_changed[0].ty = rune_gpu::BindingType::Buffer {
        ty: rune_gpu::BufferBindingType::Uniform,
        has_dynamic_offset: false,
        min_binding_size: std::num::NonZeroU64::new(crate::render::COMPACT_STYLE_BLOCK_BYTES),
    };
    let vtx = crate::render::draw::compact_glyph::compact_glyph_vertex_layout();
    let mut vtx_changed = crate::render::draw::compact_glyph::compact_glyph_vertex_layout();
    vtx_changed.array_stride = 32;
    let g1 = crate::render::draw::compact_glyph::compact_glyph_style_bind_entries();
    assert_ne!(
        crate::render::metallib::multi_group_descriptor_hash(&[g0.as_slice(), g1_changed.as_slice()], &vtx, crate::render::metallib::uber_primitive(), 0),
        compact_abi,
    );
    assert_ne!(
        crate::render::metallib::multi_group_descriptor_hash(&[g0.as_slice(), g1.as_slice()], &vtx_changed, crate::render::metallib::uber_primitive(), 0),
        compact_abi,
    );
}

#[test]
fn compact_glyph_second_format_retries_wgsl_when_precompiled_fails() {
    let Some(gpu) = crate::render::Gpu::test_headless() else { return };
    let uber_bgl = gpu.device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("windfoil test bgl"),
        entries: &crate::render::variant::windfoil_bind_entries(),
    });
    let bad_shaders = super::Shaders::from_wgsl(
        &gpu.device,
        Some("bad precompiled compact glyph"),
        "@vertex fn wrong_vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }",
    );
    let key = crate::render::pipelines::cache::UberKey::Windfoil { precompiled: true };
    crate::render::pipelines::cache::without_cache(|| {
        let mut precompiled_base = crate::render::draw::compact_glyph::pipeline::new_base_for_test(
            &gpu.device,
            &uber_bgl,
            bad_shaders.clone(),
            true,
        );
        let retried = crate::render::draw::compact_glyph::pipeline::build_pipeline_with_base_for_test(
            &gpu.device,
            key,
            &mut precompiled_base,
            rune_gpu::TextureFormat::Bgra8UnormSrgb,
        );
        assert!(retried.is_some(), "second format must fall back and retry live WGSL when cached DXBC fails");
        assert!(!precompiled_base.shaders_precompiled, "fallback must switch cached shaders to live WGSL");

        let mut wgsl_base = crate::render::draw::compact_glyph::pipeline::new_base_for_test(
            &gpu.device,
            &uber_bgl,
            bad_shaders,
            false,
        );
        let rejected = crate::render::draw::compact_glyph::pipeline::build_pipeline_with_base_for_test(
            &gpu.device,
            key,
            &mut wgsl_base,
            rune_gpu::TextureFormat::Bgra8UnormSrgb,
        );
        assert!(rejected.is_none(), "non-precompiled WGSL failure must still return None");
    });
}
