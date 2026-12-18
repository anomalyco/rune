//! Lazy `Once`-guarded bridge installing `rune-wgsl` into `rune-gpu::wgsl_hooks` for
//! `rune-media-surface` without introducing a `rune-gpu -> rune-wgsl` dependency edge.
//!
//! Apps that render solely from precompiled built-in shader archives never call `install`, so Thin
//! LTO dead-strips `rune-wgsl` completely even when `wgsl-compiler` is enabled.

#![forbid(unsafe_code)]

use std::sync::Once;

use rune_gpu::wgsl_hooks::{
    HlslEmitRequest, HlslEmitResponse, HookShaderStage, MslEmitRequest, MslEmitResponse,
    ParsedWgsl, SpvEmitRequest, SpvEmitResponse, WgslHookTable, install_wgsl_hooks,
};
use rune_wgsl::{
    HlslOptions, MslBindTarget, MslOptions, SpvOptions, ValidatedModule, WgslCapabilities,
    WgslStage, compile_to_hlsl, compile_to_spv, msl, parse_and_validate_with_caps,
};

static INSTALLED: Once = Once::new();

fn parse_msl(label: &str, source: &str) -> Result<ParsedWgsl, String> {
    let module = parse_and_validate_with_caps(source, WgslCapabilities::all())
        .map_err(|e| format!("{label}: {e}"))?;
    Ok(Box::new(module))
}

fn emit_msl(parsed: &ParsedWgsl, req: &MslEmitRequest<'_>) -> Result<MslEmitResponse, String> {
    let module = parsed
        .downcast_ref::<ValidatedModule>()
        .ok_or_else(|| "unexpected Metal shader IR representation".to_owned())?;
    let stage = match req.stage {
        HookShaderStage::Vertex => WgslStage::Vertex,
        HookShaderStage::Fragment => WgslStage::Fragment,
        HookShaderStage::Compute => WgslStage::Compute,
    };
    let name = match req.entry_point {
        Some(name) => name.to_owned(),
        None => {
            let mut eps = module.entry_points().iter().filter(|e| e.stage == stage);
            match (eps.next(), eps.next()) {
                (Some(ep), None) => ep.name.clone(),
                _ => return Err(format!("no single {:?} entry point", req.stage)),
            }
        }
    };
    let mut opts = MslOptions {
        immediates_buffer: req.immediates_buffer,
        sizes_buffer: req.sizes_buffer,
        entry_point: Some(name.clone()),
        ..Default::default()
    };
    for b in req.bindings {
        opts.binding_map.insert(
            (b.group, b.binding),
            MslBindTarget {
                buffer: b.buffer,
                texture: b.texture,
                sampler: b.sampler,
                external_texture: b.external_texture,
                mutable: b.mutable,
            },
        );
    }
    for &(k, v) in req.constants {
        opts.overrides.insert(k.to_owned(), v);
    }
    let out = msl::emit_msl(module, &opts).map_err(|e| format!("{name}: {e}"))?;
    let (function, workgroup) = out
        .entry_points
        .first()
        .map(|(n, _, wg)| (n.clone(), *wg))
        .unwrap_or((name, [0; 3]));
    Ok(MslEmitResponse {
        source: out.source,
        function,
        sized_bindings: out.sized_bindings,
        workgroup,
        workgroup_memory: out.workgroup_memory,
    })
}

fn emit_hlsl(req: &HlslEmitRequest<'_>) -> Result<HlslEmitResponse, String> {
    let mut opts = HlslOptions {
        entry_point: req.entry_point.map(str::to_owned),
        immediates_register: req.immediates_register,
        special_constants_register: req.special_constants_register,
        ..Default::default()
    };
    for &(k, v) in req.constants {
        opts.overrides.insert(k.to_owned(), v);
    }
    for &(gb, sr) in req.resource_map {
        opts.resource_map.insert(gb, sr);
    }
    for &(g, sr) in req.sampler_index_buffers {
        opts.sampler_index_buffers.insert(g, sr);
    }
    compile_to_hlsl(req.source, &opts)
        .map(|out| HlslEmitResponse { source: out.source })
        .map_err(|e| e.to_string())
}

fn emit_spv(req: &SpvEmitRequest<'_>) -> Result<SpvEmitResponse, String> {
    let mut opts = SpvOptions {
        entry_point: req.entry_point.map(str::to_owned),
        ..Default::default()
    };
    for &(k, v) in req.constants {
        opts.overrides.insert(k.to_owned(), v);
    }
    compile_to_spv(req.source, &opts)
        .map(|words| SpvEmitResponse { words })
        .map_err(|e| e.to_string())
}

#[cold]
#[inline(never)]
pub(crate) fn install() {
    INSTALLED.call_once(|| {
        let _installed = install_wgsl_hooks(WgslHookTable {
            parse_msl,
            emit_msl,
            emit_hlsl,
            emit_spv,
        });
        rune_gpu::register_wgsl_compiler();
    });
}
