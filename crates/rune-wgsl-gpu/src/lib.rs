//! Lazy `Once`-guarded bridge installing `rune-wgsl` into `rune-gpu::wgsl_hooks` without
//! introducing a `rune-gpu -> rune-wgsl` or `rune-wgsl -> rune-gpu` dependency edge.
//!
//! Keeping this bridge in its own leaf-adjacent crate lets `rune-wgsl` remain a zero-dependency
//! leaf compiled in parallel with `rune-core` and `rune-gpu`, while giving standalone compute
//! callers, `rune-render-core`, and `rune-media-surface` a single public entry point
//! ([`install`]).
//!
//! Apps that render solely from precompiled built-in shader archives never call [`install`], so
//! Thin LTO dead-strips `rune-wgsl` completely even when `wgsl-compiler` is enabled. On `wasm32`,
//! WebGPU consumes WGSL directly and [`install`] is a no-op with zero `rune-wgsl` imports. On
//! native targets, only the active platform's backend (`msl` on Apple, `hlsl` on Windows, `spv`
//! elsewhere) is wired; inactive hooks return an unsupported-target error.

#![forbid(unsafe_code)]

/// Installs the first-party `rune-wgsl` runtime WGSL compiler hooks into `rune-gpu` at most once
/// per process and wires them into the active native backend adapters via
/// `rune_gpu::register_wgsl_compiler`.
///
/// On `wasm32`, WebGPU consumes WGSL directly and this is an inline no-op.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn install() {}

/// Installs the first-party `rune-wgsl` runtime WGSL compiler hooks into `rune-gpu` at most once
/// per process and wires them into the active native backend adapters via
/// `rune_gpu::register_wgsl_compiler`.
///
/// On `wasm32`, WebGPU consumes WGSL directly and this is an inline no-op. On native targets, only
/// the active platform's translator (`msl` on Apple, `hlsl` on Windows, `spv` elsewhere) is wired;
/// inactive hooks return an unsupported-target error.
#[cfg(not(target_arch = "wasm32"))]
pub use native::install;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::sync::Once;

    #[cfg(not(target_os = "windows"))]
    use rune_gpu::wgsl_hooks::HookShaderStage;
    use rune_gpu::wgsl_hooks::{
        HlslEmitRequest, HlslEmitResponse, MslEmitRequest, MslEmitResponse, ParsedWgsl,
        SpvEmitRequest, SpvEmitResponse, SpvStageEmitRequest, SpvStageEmitResponse, WgslHookTable,
        install_wgsl_hooks,
    };
    #[cfg(target_os = "windows")]
    use rune_wgsl::{HlslOptions, WgslCapabilities, hlsl, parse_and_validate_with_caps};
    #[cfg(target_vendor = "apple")]
    use rune_wgsl::{
        MslBindTarget, MslOptions, ValidatedModule, WgslCapabilities, WgslStage, msl,
        parse_and_validate_with_caps,
    };
    #[cfg(not(any(target_vendor = "apple", target_os = "windows")))]
    use rune_wgsl::{
        SpvOptions, ValidatedModule, WgslCapabilities, WgslStage, parse_and_validate_with_caps, spv,
    };

    static INSTALLED: Once = Once::new();

    #[cfg(not(target_os = "windows"))]
    const fn map_stage(stage: HookShaderStage) -> WgslStage {
        match stage {
            HookShaderStage::Vertex => WgslStage::Vertex,
            HookShaderStage::Fragment => WgslStage::Fragment,
            HookShaderStage::Compute => WgslStage::Compute,
        }
    }

    #[cfg(target_vendor = "apple")]
    fn parse_msl(label: &str, source: &str) -> Result<ParsedWgsl, String> {
        let module = parse_and_validate_with_caps(source, WgslCapabilities::all())
            .map_err(|e| format!("{label}: {e}"))?;
        Ok(Box::new(module))
    }

    #[cfg(not(target_vendor = "apple"))]
    fn parse_msl(_label: &str, _source: &str) -> Result<ParsedWgsl, String> {
        Err("runtime WGSL->MSL translation is unsupported on this target".to_owned())
    }

    #[cfg(target_vendor = "apple")]
    fn emit_msl(parsed: &ParsedWgsl, req: &MslEmitRequest<'_>) -> Result<MslEmitResponse, String> {
        let module = parsed
            .downcast_ref::<ValidatedModule>()
            .ok_or_else(|| "unexpected Metal shader IR representation".to_owned())?;
        let stage = map_stage(req.stage);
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

    #[cfg(not(target_vendor = "apple"))]
    fn emit_msl(
        _parsed: &ParsedWgsl,
        _req: &MslEmitRequest<'_>,
    ) -> Result<MslEmitResponse, String> {
        Err("runtime WGSL->MSL translation is unsupported on this target".to_owned())
    }

    #[cfg(target_os = "windows")]
    fn emit_hlsl(req: &HlslEmitRequest<'_>) -> Result<HlslEmitResponse, String> {
        let module = parse_and_validate_with_caps(req.source, WgslCapabilities::all())
            .map_err(|e| e.to_string())?;
        let vertex_outputs = match req.paired_vertex {
            Some((vs_src, vs_ep)) if vs_src == req.source => {
                hlsl::vertex_output_signature(&module, vs_ep)
            }
            Some((vs_src, vs_ep)) => {
                let vs_mod = parse_and_validate_with_caps(vs_src, WgslCapabilities::all())
                    .map_err(|e| e.to_string())?;
                hlsl::vertex_output_signature(&vs_mod, vs_ep)
            }
            None => None,
        };
        let mut opts = HlslOptions {
            entry_point: req.entry_point.map(str::to_owned),
            immediates_register: req.immediates_register,
            special_constants_register: req.special_constants_register,
            vertex_outputs,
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
        hlsl::emit_hlsl(&module, &opts)
            .map(|out| HlslEmitResponse { source: out.source })
            .map_err(|e| e.to_string())
    }

    #[cfg(not(target_os = "windows"))]
    fn emit_hlsl(_req: &HlslEmitRequest<'_>) -> Result<HlslEmitResponse, String> {
        Err("runtime WGSL->HLSL translation is unsupported on this target".to_owned())
    }

    #[cfg(not(any(target_vendor = "apple", target_os = "windows")))]
    const F16_DISABLED_ERR: &str =
        "shader uses `enable f16;`, which requires `Features::SHADER_F16` on the device";

    #[cfg(not(any(target_vendor = "apple", target_os = "windows")))]
    fn emit_spv(req: &SpvEmitRequest<'_>) -> Result<SpvEmitResponse, String> {
        let module = parse_and_validate_with_caps(req.source, WgslCapabilities::all())
            .map_err(|e| e.to_string())?;
        if !req.shader_f16 && module.enables_f16() {
            return Err(F16_DISABLED_ERR.to_owned());
        }
        let mut opts = SpvOptions {
            entry_point: req.entry_point.map(str::to_owned),
            shader_f16: req.shader_f16,
            ..Default::default()
        };
        for &(k, v) in req.constants {
            opts.overrides.insert(k.to_owned(), v);
        }
        spv::emit_spv(&module, &opts)
            .map(|words| SpvEmitResponse { words })
            .map_err(|e| e.to_string())
    }

    #[cfg(not(any(target_vendor = "apple", target_os = "windows")))]
    fn parse_spv(label: &str, source: &str, shader_f16: bool) -> Result<ParsedWgsl, String> {
        let module = parse_and_validate_with_caps(source, WgslCapabilities::all()).map_err(|e| {
            if label.is_empty() { e.to_string() } else { format!("{label}: {e}") }
        })?;
        if !shader_f16 && module.enables_f16() {
            return Err(F16_DISABLED_ERR.to_owned());
        }
        Ok(Box::new(module))
    }

    #[cfg(not(any(target_vendor = "apple", target_os = "windows")))]
    fn emit_spv_stage(
        parsed: &ParsedWgsl,
        req: &SpvStageEmitRequest<'_>,
    ) -> Result<SpvStageEmitResponse, String> {
        let module = parsed
            .downcast_ref::<ValidatedModule>()
            .ok_or_else(|| "unexpected SPIR-V shader IR representation".to_owned())?;
        if !req.shader_f16 && module.enables_f16() {
            return Err(F16_DISABLED_ERR.to_owned());
        }
        let stage = map_stage(req.stage);
        let entry_point = match req.entry_point {
            Some(name) => {
                let Some(ep) = module.entry_points().iter().find(|e| e.name == name) else {
                    return Err(format!("SPIR-V: entry point '{name}' not found"));
                };
                if ep.stage != stage {
                    return Err(format!(
                        "SPIR-V: entry point '{name}' is {:?}, expected {:?}",
                        ep.stage, req.stage
                    ));
                }
                name.to_owned()
            }
            None => {
                let mut eps = module.entry_points().iter().filter(|e| e.stage == stage);
                match (eps.next(), eps.next()) {
                    (Some(ep), None) => ep.name.clone(),
                    _ => return Err(format!("no single {:?} entry point", req.stage)),
                }
            }
        };
        let mut opts = SpvOptions {
            entry_point: Some(entry_point.clone()),
            shader_f16: req.shader_f16,
            ..Default::default()
        };
        for &(k, v) in req.constants {
            opts.overrides.insert(k.to_owned(), v);
        }
        let words = spv::emit_spv(module, &opts).map_err(|e| format!("{entry_point}: {e}"))?;
        Ok(SpvStageEmitResponse { words, entry_point })
    }

    #[cfg(any(target_vendor = "apple", target_os = "windows"))]
    const SPV_UNSUPPORTED_ERR: &str =
        "runtime WGSL->SPIR-V translation is unsupported on this target";

    #[cfg(any(target_vendor = "apple", target_os = "windows"))]
    fn emit_spv(_req: &SpvEmitRequest<'_>) -> Result<SpvEmitResponse, String> {
        Err(SPV_UNSUPPORTED_ERR.to_owned())
    }

    #[cfg(any(target_vendor = "apple", target_os = "windows"))]
    fn parse_spv(_label: &str, _source: &str, _shader_f16: bool) -> Result<ParsedWgsl, String> {
        Err(SPV_UNSUPPORTED_ERR.to_owned())
    }

    #[cfg(any(target_vendor = "apple", target_os = "windows"))]
    fn emit_spv_stage(
        _parsed: &ParsedWgsl,
        _req: &SpvStageEmitRequest<'_>,
    ) -> Result<SpvStageEmitResponse, String> {
        Err(SPV_UNSUPPORTED_ERR.to_owned())
    }

    #[cold]
    #[inline(never)]
    pub fn install() {
        INSTALLED.call_once(|| {
            let _installed = install_wgsl_hooks(WgslHookTable {
                parse_msl,
                emit_msl,
                emit_hlsl,
                emit_spv,
                parse_spv,
                emit_spv_stage,
            });
            rune_gpu::register_wgsl_compiler();
        });
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod wgsl_bridge_tests;
