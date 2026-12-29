//! Precompiled DX12 bytecode for Rune's uber shader on Windows.
//!
//! wgpu 30's DX12 backend translates `shader.wgsl` through Naga to HLSL and compiles it with
//! FXC each time a device makes the uber pipeline: about 250 ms on a desktop CPU, the largest
//! part of a first surface's cost, and paid again by every new device. Rune ships the bytecode
//! FXC makes from that HLSL for the Windfoil variant (render/variant.rs), the one Windows renderers
//! draw with (`uber.vs.dxbc`, `uber.fs.dxbc`), and loads it with
//! `Device::create_shader_module_passthrough`; the pipeline then takes about 2 ms, as the
//! driver caches its own compile across launches. D3D12 takes FXC's DXBC as it takes DXIL.
//!
//! The bytecode must be what wgpu itself would compile: the same HLSL, whose register
//! assignments wgpu's root signature for the uber layout expects. `uber_dxbc_is_fresh`
//! (Windows) compares the HLSL wgpu generates now with the HLSL the general and subpixel bytecode
//! came from, and `cargo run -p rune --example regen_dxbc` rewrites everything, the pinned fragments
//! (`uber.fs-k0/k1/k2/k6/k2-atlas/k7/k8.dxbc`) and the hash of the WGSL each came from included: no other path writes
//! those, and a pinned fragment is used only while the build finds that WGSL and those files (`PINNED_FRESH`). The
//! bytecode is used only while the WGSL hashes as it did when it was compiled, which the build
//! knows (`build.rs` hashes the WGSL with `\r\n` read as `\n`, so a CRLF checkout matches too, and
//! warns when it doesn't match), and while the layout hashes the same. A launch that can't use it
//! says why once; a pipeline the driver refuses falls back to WGSL.

#![forbid(unsafe_code)]

include!("uber/dxbc_hash.rs");
include!("uber/dxbc_pinned_hash.rs");

#[inline]
fn lookup_flat_dxbc(key: &str) -> Option<&'static [u8]> {
    if key.is_empty() {
        return None;
    }
    rune_gpu::builtin_dxbc::lookup_builtin_dxbc_key(key)
}

#[inline]
fn lookup_uber_dxbc(key: &str) -> Option<&'static [u8]> {
    #[cfg(any(feature = "uber-shaders", test))]
    {
        if key.is_empty() {
            return None;
        }
        rune_gpu::register_uber_shader_library();
        rune_gpu::builtin_dxbc::lookup_builtin_dxbc_key(key)
    }
    #[cfg(not(any(feature = "uber-shaders", test)))]
    {
        let _ = key;
        None
    }
}

/// Precompiled Windfoil uber vertex stage, resolved from `rune-gpu`'s lazy `uber_dx12.dxbc`.
pub fn vertex() -> Option<&'static [u8]> {
    lookup_uber_dxbc(super::uber_wgsl::UBER_DXBC_VS_KEY)
}

/// Precompiled 14-vertex core-and-rim vertex stage for `PINNED_SLOT_RECT` (`pinned_classic` `k0`).
pub fn vertex_pinned_rect() -> Option<&'static [u8]> {
    lookup_uber_dxbc(super::uber_wgsl::PINNED_RECT_DXBC_VS_KEY)
}

/// Precompiled Windfoil uber fragment stage, resolved from `rune-gpu`'s lazy `uber_dx12.dxbc`.
pub fn fragment() -> Option<&'static [u8]> {
    lookup_uber_dxbc(super::uber_wgsl::UBER_DXBC_FS_KEY)
}

/// The subpixel variant's vertex stage (`dual_wgsl`), resolved from `rune-gpu`'s `uber_dx12.dxbc`.
pub fn vertex_dual() -> Option<&'static [u8]> {
    lookup_uber_dxbc(super::uber_wgsl::UBER_DUAL_DXBC_VS_KEY)
}

/// The subpixel variant's dual-source fragment stage (`dual_wgsl`), resolved from `uber_dx12.dxbc`.
pub fn fragment_dual() -> Option<&'static [u8]> {
    lookup_uber_dxbc(super::uber_wgsl::UBER_DUAL_DXBC_FS_KEY)
}

/// The pinned fragment stage at `DXBC_PINNED[at]`, resolved from `rune-gpu`'s `uber_dx12.dxbc`:
/// rects, shadows, Windfoil glyphs, triangles, outline-free atlas glyphs, images, and layers.
pub fn fragment_pinned(at: usize) -> Option<&'static [u8]> {
    let key = *super::uber_wgsl::PINNED_DXBC_FS_KEYS.get(at)?;
    lookup_uber_dxbc(key)
}

// `PINNED_DXBC_FS_KEYS` is in `DXBC_PINNED`'s order and its files are named by tag: the two must agree.
const _: () = assert!(
    super::variant::DXBC_PINNED[0].kind == 0
        && !super::variant::DXBC_PINNED[0].classic
        && super::variant::DXBC_PINNED[1].kind == 1
        && !super::variant::DXBC_PINNED[1].classic
        && super::variant::DXBC_PINNED[2].kind == 2
        && !super::variant::DXBC_PINNED[2].classic
        && super::variant::DXBC_PINNED[3].kind == 6
        && !super::variant::DXBC_PINNED[3].classic
        && super::variant::DXBC_PINNED[4].kind == 2
        && super::variant::DXBC_PINNED[4].classic
        && super::variant::DXBC_PINNED[5].kind == 7
        && super::variant::DXBC_PINNED[5].classic
        && super::variant::DXBC_PINNED[6].kind == 8
        && super::variant::DXBC_PINNED[6].classic,
    "render/variant.rs DXBC_PINNED changed: match build.rs DXBC_PINNED_SPECS and run regen_dxbc",
);

mod passes;
mod stub;

pub use passes::*;
#[doc(hidden)]
pub use stub::{
    RenderPipelineSpec, create_render_pipeline_pair, create_render_pipeline_with_shader,
    shader_from_wgsl,
};
#[cfg_attr(not(any(feature = "uber-shaders", test)), allow(unused_imports))]
pub(crate) use stub::compile_windfoil;
pub use stub::{Shaders, pinned_spec_index};

/// What a caller does when its precompiled shader is refused: makes it from WGSL.
pub const WGSL: &str = "compiling WGSL";

/// Whether the bytecode matches the checked-in `uber_wgsl_gen.rs.inc` Windfoil WGSL digest.
/// Runtime callers (`uber_fresh`, `stale`) compare against the live `uber_wgsl::windfoil_blake3()`
/// so editing a `.wgsl` file invalidates stale bytecode immediately without regenerating first.
pub const WGSL_MATCHES: bool = super::uber_wgsl::same(super::uber_wgsl::WINDFOIL_BLAKE3, UBER_DXBC_WGSL_BLAKE3);

/// Whether it was compiled for Windfoil's pipeline layout as this build has it.
pub const ABI_MATCHES: bool = super::variant::windfoil_abi_hash() == UBER_DXBC_ABI_FNV64;

// A build whose layout isn't the bytecode's warns, as uber_wgsl_gen_tests does for the WGSL.
const _: () = Layout::<ABI_MATCHES>::check();
const _: () = if super::uber_wgsl::REQUIRE_PRECOMPILED_SHADERS {
    assert!(
        ABI_MATCHES,
        "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and the precompiled DX12 uber shader was compiled for another pipeline layout: run `cargo run -p rune --example regen_dxbc` on Windows"
    );
    assert!(
        WGSL_MATCHES,
        "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and the precompiled DX12 uber shader was compiled from other WGSL: run `cargo run -p rune --example regen_dxbc` on Windows"
    );
    let mut at = 0;
    while at < PINNED_FRESH.len() {
        assert!(
            PINNED_FRESH[at],
            "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and a pinned precompiled DX12 uber fragment is stale: run `cargo run -p rune --example regen_dxbc` on Windows"
        );
        at += 1;
    }
};

struct Layout<const MATCHES: bool>;

#[allow(dead_code)]
impl Layout<true> {
    const fn check() {}
}

#[allow(dead_code)]
impl Layout<false> {
    #[deprecated(
        note = "the precompiled DX12 uber shader was compiled for another pipeline layout, so it isn't used: \
        run `cargo run -p rune --example regen_dxbc` on Windows"
    )]
    const fn check() {}
}

/// Whether a Windows DX12 device should skip the shipped monolithic Windfoil `uber` DXBC and
/// compile it from WGSL at runtime instead.
///
/// Windows' inbox `d3d10warp.dll` (10.0.26100.x) and WARP 1.0.13 overflow their
/// `ShaderJIT::ReadPointerOperand` table when translating the offline Naga-generated Windfoil
/// `uber.fs` bytecode, reading out of bounds on every draw and crashing with `0xC0000005`.
/// Compiling only `uber` at runtime avoids the overflow while keeping every other precompiled
/// DXBC shader (pinned per-kind fragments, compact/LCD glyphs, and built-in passes) enabled.
#[inline]
pub const fn should_skip_precompiled_uber(is_dx12_warp: bool, can_compile_wgsl: bool) -> bool {
    is_dx12_warp && can_compile_wgsl
}

/// Runtime [`should_skip_precompiled_uber`] check for `device`.
///
/// Returns `false` on hardware DX12 GPUs, non-DX12 backends, and lean builds without both
/// `wgsl-compiler` and `uber-shaders` (where `windfoil_wgsl()` is a `b3:` sentinel or absent).
#[inline]
pub fn skips_precompiled_uber(device: &rune_gpu::Device) -> bool {
    #[cfg(all(feature = "wgsl-compiler", any(feature = "uber-shaders", test)))]
    {
        if !rune_gpu::present_policy::is_dx12_warp(&device.adapter_info()) {
            return false;
        }
        let wgsl = super::uber_wgsl::windfoil();
        should_skip_precompiled_uber(true, !wgsl.is_empty() && !wgsl.starts_with("b3:"))
    }
    #[cfg(not(all(feature = "wgsl-compiler", any(feature = "uber-shaders", test))))]
    {
        let _ = device;
        false
    }
}

/// Cold WARP-only path that installs the runtime WGSL compiler hook and marks Windfoil's WGSL
/// module to bypass `rune_gpu::builtin_dxbc` lookups on every pipeline creation.
#[cold]
#[inline(never)]
#[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
fn windfoil_wgsl_for_warp(device: &rune_gpu::Device, wgsl: &str) -> Shaders {
    crate::register_wgsl_compiler();
    let mut shaders = Shaders::from_wgsl(device, Some("uber"), wgsl);
    shaders.bypass_dxbc_archive = true;
    shaders
}

/// The precompiled Windfoil uber shader and its pipeline on a DX12 device, when the bytecode
/// matches Windfoil's WGSL and layout and the driver takes it (skipped on WARP when runtime WGSL
/// compilation is available; see [`skips_precompiled_uber`]).
pub fn uber<T>(device: &rune_gpu::Device, make_pipeline: impl FnOnce(&Shaders) -> T) -> Option<(Shaders, T)> {
    if !enabled() || skips_precompiled_uber(device) {
        return None;
    }
    load(device, (vertex()?, fragment()?), "uber", uber_fresh, WGSL, make_pipeline)
}

/// [`uber`] for the subpixel variant (also skipped on WARP when runtime WGSL compilation is
/// available; see [`skips_precompiled_uber`]).
pub fn uber_dual<T>(device: &rune_gpu::Device, make_pipeline: impl FnOnce(&Shaders) -> T) -> Option<(Shaders, T)> {
    if !enabled() || skips_precompiled_uber(device) {
        return None;
    }
    load(device, (vertex_dual()?, fragment_dual()?), "subpixel uber", uber_fresh, WGSL, make_pipeline)
}

/// [`uber`] pinned to runtime `slot` (render/variant.rs `DXBC_PINNED`): the shared vertex stage and
/// that slot's fragment, only while that fragment was compiled from the WGSL `pinned_wgsl(spec.kind)`
/// gives now (`pinned_fresh`). Keyed by runtime slot (never raw kind discriminant). A cold or stale
/// fragment isn't used: the general shader draws that kind.
pub fn uber_pinned_slot<T>(
    device: &rune_gpu::Device,
    slot: usize,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    if !enabled() {
        return None;
    }
    let at = pinned_spec_index(slot)?;
    let spec = super::variant::DXBC_PINNED[at];
    let vs = if slot == super::variant::PINNED_SLOT_RECT {
        vertex_pinned_rect()?
    } else {
        vertex()?
    };
    let fragment = fragment_pinned(at).filter(|f| !f.is_empty())?;
    load(
        device,
        (vs, fragment),
        "pinned uber",
        || uber_fresh() && pinned_fresh(at, spec),
        "the general shader draws that kind",
        make_pipeline,
    )
}

/// Pure freshness predicate for pinned fragment slot `at`: requires a non-empty fragment hash,
/// matching WGSL and fragment BLAKE3 against `regen_dxbc`'s recorded hashes, and matching vertex
/// stage BLAKE3.
pub const fn pinned_fresh_at(
    at: usize,
    wgsl_now: &[&str],
    fs_now: &[&str],
    vs_now: &str,
    wgsl_rec: &[&str],
    fs_rec: &[&str],
    vs_rec: &str,
) -> bool {
    use super::uber_wgsl::same;
    if at >= wgsl_now.len() || at >= fs_now.len() || at >= wgsl_rec.len() || at >= fs_rec.len() {
        return false;
    }
    !fs_now[at].is_empty() && same(wgsl_now[at], wgsl_rec[at]) && same(fs_now[at], fs_rec[at]) && same(vs_now, vs_rec)
}

/// Whether each pinned fragment (`DXBC_PINNED` order) is the one `regen_dxbc` compiled from this build's WGSL beside
/// this build's vertex stage: the WGSL hash and both files' BLAKE3 that build.rs takes (render/uber_wgsl.rs) against
/// what `regen_dxbc` recorded with them (`uber/dxbc_pinned_hash.rs`). Settled at compile time, so nothing is hashed
/// at run time. A missing fragment, a fragment left by another shader or beside a regenerated vertex stage (which is
/// how a wgpu or Naga upgrade shows), a hand-edited hash or a swapped file all fail it, and the general shader draws
/// that kind.
pub const PINNED_FRESH: [bool; super::variant::DXBC_PINNED.len()] = {
    let mut fresh = [false; super::variant::DXBC_PINNED.len()];
    let mut at = 0;
    while at < fresh.len() {
        fresh[at] = super::uber_wgsl::same(
            super::uber_wgsl::PINNED_WGSL_BLAKE3[at],
            UBER_DXBC_PINNED_WGSL_BLAKE3[at],
        );
        at += 1;
    }
    fresh
};

pub(super) fn emit_precompiled_fallback(message: &str) {
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Shader,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::ShaderPrecompiledFallback,
        None,
        message,
    );
}

/// Live [`PINNED_FRESH`] combining the checked-in snapshot with `variant::pinned_spec_wgsl_blake3`
/// once via `OnceLock`, so editing a `.wgsl` file falls back to the general uber shader without
/// requiring a prior `uber_wgsl_gen.rs.inc` regeneration.
fn pinned_fresh_live() -> &'static [bool; super::variant::DXBC_PINNED.len()] {
    static FRESH: std::sync::OnceLock<[bool; super::variant::DXBC_PINNED.len()]> =
        std::sync::OnceLock::new();
    FRESH.get_or_init(|| {
        let mut out = PINNED_FRESH;
        for (at, slot) in out.iter_mut().enumerate() {
            if *slot {
                let spec = super::variant::DXBC_PINNED[at];
                *slot = super::variant::pinned_spec_wgsl_blake3(spec).as_deref()
                    == Some(UBER_DXBC_PINNED_WGSL_BLAKE3[at]);
            }
        }
        out
    })
}

/// Live pinned-fragment freshness for slot `at`; says once for each stale slot.
fn pinned_fresh(at: usize, spec: super::variant::DxbcPinnedSpec) -> bool {
    let is_fresh = pinned_fresh_live()[at];
    if !is_fresh {
        static STALE: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
        let first = {
            let mut said = STALE.lock().unwrap_or_else(|e| e.into_inner());
            if !said.contains(&at) {
                said.push(at);
                true
            } else {
                false
            }
        };
        if first {
            let tag = spec.tag;
            let msg = format!(
                "the precompiled DX12 fragment pinned to {tag} (uber.fs-{tag}.dxbc) wasn't compiled from this shader beside this vertex stage, so the general shader draws that kind (scrolling on the slow path); rebuild it with `cargo run -p rune --example regen_dxbc` on Windows"
            );
            rune_core::eprintln_lossy!("rune: {msg}");
            emit_precompiled_fallback(&msg);
        }
    }
    is_fresh
}
#[inline(never)]
fn load_pair_inner(
    device: &rune_gpu::Device,
    (vertex, fragment): (&'static [u8], &'static [u8]),
    entries: [&'static str; 2],
    what: &str,
    fresh: &mut dyn FnMut() -> bool,
    otherwise: &str,
    make_pipeline: &mut dyn FnMut(&Shaders),
) -> Option<Shaders> {
    let mut shaders_out = None;
    let ok = load_modules_inner(
        device,
        &[(vertex, entries[0]), (fragment, entries[1])],
        what,
        fresh,
        otherwise,
        &mut |modules: &[rune_gpu::ShaderModule]| {
            let [vs, fs] = modules else {
                return;
            };
            let shaders = Shaders {
                vertex: vs.clone(),
                fragment: fs.clone(),
                precompiled: true,
                bypass_dxbc_archive: false,
            };
            make_pipeline(&shaders);
            shaders_out = Some(shaders);
        },
    );
    if ok { shaders_out } else { None }
}

#[doc(hidden)]
#[inline]
pub fn load<T>(
    device: &rune_gpu::Device,
    (vertex, fragment): (&'static [u8], &'static [u8]),
    what: &str,
    fresh: impl FnOnce() -> bool,
    otherwise: &str,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    let mut fresh = Some(fresh);
    let mut make_pipeline = Some(make_pipeline);
    let mut pipeline_out = None;
    let shaders = load_pair_inner(
        device,
        (vertex, fragment),
        ["vs", "fs"],
        what,
        &mut || fresh.take().is_some_and(|f| f()),
        otherwise,
        &mut |shaders: &Shaders| {
            if let Some(make) = make_pipeline.take() {
                pipeline_out = Some(make(shaders));
            }
        },
    )?;
    Some((shaders, pipeline_out?))
}

#[inline(never)]
fn load_modules_inner(
    device: &rune_gpu::Device,
    blobs: &[(&'static [u8], &'static str)],
    what: &str,
    fresh: &mut dyn FnMut() -> bool,
    otherwise: &str,
    make_pipelines: &mut dyn FnMut(&[rune_gpu::ShaderModule]),
) -> bool {
    if device.adapter_info().backend != rune_gpu::Backend::Dx12
        || !enabled()
        || blobs.iter().any(|&(blob, _)| blob.is_empty())
        || !fresh()
    {
        return false;
    }
    let modules: Vec<rune_gpu::ShaderModule> = blobs
        .iter()
        .map(|&(blob, _entry)| device.create_shader_dxbc_static(Some(what), blob))
        .collect();
    checked_inner(device, what, otherwise, &mut || make_pipelines(&modules))
}

/// Makes a passthrough module from each `(bytecode, entry point)` and hands them to
/// `make_pipelines`, when this is a DX12 device that takes bytecode and `fresh` says it's this
/// build's; `None` (so the caller does `otherwise`, which a refusal names) when not, or when the driver refuses it.
#[doc(hidden)]
#[inline]
pub fn load_modules<T>(
    device: &rune_gpu::Device,
    blobs: &[(&'static [u8], &'static str)],
    what: &str,
    fresh: impl FnOnce() -> bool,
    otherwise: &str,
    make_pipelines: impl FnOnce(&[rune_gpu::ShaderModule]) -> T,
) -> Option<T> {
    let mut fresh = Some(fresh);
    let mut make_pipelines = Some(make_pipelines);
    let mut out = None;
    let ok = load_modules_inner(
        device,
        blobs,
        what,
        &mut || fresh.take().is_some_and(|f| f()),
        otherwise,
        &mut |modules: &[rune_gpu::ShaderModule]| {
            if let Some(make) = make_pipelines.take() {
                out = Some(make(modules));
            }
        },
    );
    if ok { out } else { None }
}

#[inline(never)]
fn checked_inner(
    device: &rune_gpu::Device,
    what: &str,
    otherwise: &str,
    make: &mut dyn FnMut(),
) -> bool {
    let validation = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let internal = device.push_error_scope(rune_gpu::ErrorFilter::Internal);
    make();
    let refused = rune_core::task::block_on(internal.pop()).or(rune_core::task::block_on(validation.pop()));
    match refused {
        None => true,
        Some(error) => {
            let msg = format!("the precompiled {what} shader was refused ({error}); {otherwise}");
            rune_core::eprintln_lossy!("rune: {msg}");
            emit_precompiled_fallback(&msg);
            false
        }
    }
}

/// `make`'s pipelines from precompiled modules, or `None` (said once on stderr, with what the
/// caller does `otherwise`) when the driver refuses them.
#[inline]
pub fn checked<T>(device: &rune_gpu::Device, what: &str, otherwise: &str, make: impl FnOnce() -> T) -> Option<T> {
    let mut make = Some(make);
    let mut out = None;
    let ok = checked_inner(device, what, otherwise, &mut || {
        if let Some(make) = make.take() {
            out = Some(make());
        }
    });
    if ok { out } else { None }
}
/// Whether the uber bytecode matches this build's Windfoil WGSL and layout; says why once when not.
fn uber_fresh() -> bool {
    let wgsl_ok = super::uber_wgsl::windfoil_blake3() == UBER_DXBC_WGSL_BLAKE3;
    if !wgsl_ok || !ABI_MATCHES {
        stale();
    }
    wgsl_ok && ABI_MATCHES
}

/// Says once why the shipped bytecode can't be used, and how to rebuild it.
pub fn stale() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let mut diag = None;
    ONCE.call_once(|| {
        let live_wgsl = super::uber_wgsl::windfoil_blake3();
        let why = if live_wgsl == UBER_DXBC_WGSL_BLAKE3 {
            format!("the uber pipeline layout changed (it hashes {:#018x}; the bytecode's was {UBER_DXBC_ABI_FNV64:#018x})", super::variant::windfoil_abi_hash())
        } else {
            format!("the WGSL changed (blake3 {live_wgsl}; the bytecode's was {UBER_DXBC_WGSL_BLAKE3})")
        };
        let msg = format!("the precompiled DX12 uber shader doesn't match this build: {why}. FXC compiles the WGSL instead, \
            which takes seconds on every launch; rebuild the bytecode with `cargo run -p rune --example regen_dxbc` on Windows");
        rune_core::eprintln_lossy!("rune: {msg}");
        diag = Some(msg);
    });
    if let Some(msg) = diag {
        emit_precompiled_fallback(&msg);
    }
}

std::thread_local! {
    static FORCE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `RUNE_DISABLE_DXBC=1` compiles the WGSL instead, as before.
pub fn enabled() -> bool {
    FORCE.with(std::cell::Cell::get).unwrap_or_else(|| !rune_core::env::flag("RUNE_DISABLE_DXBC"))
}

/// True inside `with_dxbc_enabled(false, ...)` so tests that capture Naga HLSL always compile
/// WGSL fresh instead of hitting the per-device pipeline cache.
#[cfg(any(test, feature = "test-hooks"))]
pub fn is_forced_off() -> bool {
    FORCE.with(std::cell::Cell::get) == Some(false)
}

/// Current thread-local override from [`with_dxbc_enabled`], propagated into `variant::beside`
/// scoped worker threads on Windows so tests disabling DXBC never observe it enabled off-thread.
#[cfg(any(test, feature = "test-hooks"))]
pub(crate) fn forced_override() -> Option<bool> {
    FORCE.with(std::cell::Cell::get)
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn with_dxbc_enabled<R>(enabled: bool, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            FORCE.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(FORCE.with(|c| c.replace(Some(enabled))));
    rune_gpu::builtin_dxbc::with_enabled(enabled, f)
}
