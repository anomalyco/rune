//! Deferred, per-entry-point SPIR-V shader creation and stage caching for `vulkan::exports`.
//!
//! Runtime WGSL modules are parsed and validated once at [`Device::create_shader_module`] time and
//! emitted to single-entry-point SPIR-V modules on demand at pipeline creation so each
//! `VkShaderModule` contains only the active stage's `OpEntryPoint`, interface variables, and
//! reachable resource globals.

#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};

#[cfg(feature = "wgsl-compiler")]
use crate::builtin_spv::parse_prebuilt_blake3;
use crate::builtin_spv::lookup_builtin_spv_with_constants;
use crate::shader_hash::canonicalize_constants;
use crate::types::{DeviceKey, ShaderModuleDescriptor, ShaderSource};
use crate::wgsl_hooks::HookShaderStage;
#[cfg(feature = "wgsl-compiler")]
use crate::wgsl_hooks::{HookBinding, ParsedWgsl, SpvStageEmitRequest};

use super::Device;
use super::super::pipeline::{ShaderError, VulkanShaderModule};
use super::super::shader_f16::{ShaderF16Mode, check_spv_capabilities};
use super::super::spv_entry::{
    EXEC_MODEL_FRAGMENT, EXEC_MODEL_GL_COMPUTE, EXEC_MODEL_VERTEX, extract_single_entry_point,
    has_multiple_entry_points, needs_separate_entry_points,
};
use super::super::{VulkanError, lock_unpoison};
use super::resources::{BindGroupLayout, ShaderModule, report_vk_error};

const CROSS_DEVICE_ERR: &str = "cross-device Vulkan resource";
const MAX_STAGE_CACHE_ENTRIES: usize = 64;

#[cfg(feature = "wgsl-compiler")]
const MISSING_BUILTIN_ERR: &str = "WGSL source not found in precompiled builtin_spv archive (enable `wgsl-compiler` and call `register_wgsl_compiler()` for runtime compilation)";
#[cfg(not(feature = "wgsl-compiler"))]
const MISSING_BUILTIN_ERR: &str = "WGSL source not found in precompiled builtin_spv archive (enable `rune-gpu/wgsl-compiler` for runtime compilation)";

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct StageCacheKey {
    stage: HookShaderStage,
    entry_point: Option<Arc<str>>,
    constants: Box<[(Arc<str>, u64)]>,
}

impl StageCacheKey {
    fn new(stage: HookShaderStage, entry_point: Option<&str>, canonical: &[(&str, f64)]) -> Self {
        let constants: Box<[(Arc<str>, u64)]> = if canonical.is_empty() {
            Vec::new().into_boxed_slice()
        } else {
            canonical.iter().map(|&(k, v)| (Arc::from(k), v.to_bits())).collect()
        };
        Self { stage, entry_point: entry_point.map(Arc::from), constants }
    }

    fn matches(
        &self,
        stage: HookShaderStage,
        entry_point: Option<&str>,
        canonical: &[(&str, f64)],
    ) -> bool {
        self.stage == stage
            && self.entry_point.as_deref() == entry_point
            && self.constants.len() == canonical.len()
            && self
                .constants
                .iter()
                .zip(canonical)
                .all(|((ak, ab), (bk, bv))| ak.as_ref() == *bk && *ab == bv.to_bits())
    }
}

#[derive(Clone)]
pub(crate) struct CachedStage {
    module: Arc<VulkanShaderModule>,
    entry_point: Arc<str>,
    #[cfg(feature = "wgsl-compiler")]
    bindings: Option<Arc<[HookBinding]>>,
}

pub(super) enum EntryName<'a> {
    Borrowed(&'a str),
    Shared(Arc<str>),
}

impl EntryName<'_> {
    #[inline]
    pub(super) fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Shared(s) => s,
        }
    }
}

pub(crate) enum ShaderModuleInner {
    RawSpv(Arc<VulkanShaderModule>),
    Builtin {
        device_key: DeviceKey,
        base: Option<Arc<VulkanShaderModule>>,
        /// Retained zero-copy archive slice when Android Adreno requires per-entry-point splitting
        /// on demand during pipeline creation.
        split_base: Option<&'static [u32]>,
        wgsl_source: Arc<str>,
        #[cfg(feature = "wgsl-compiler")]
        shader_f16: bool,
        variants: Mutex<Vec<(StageCacheKey, CachedStage)>>,
    },
    #[cfg(feature = "wgsl-compiler")]
    RuntimeWgsl {
        device_key: DeviceKey,
        shader_f16: bool,
        parsed: ParsedWgsl,
        stages: Mutex<Vec<(StageCacheKey, CachedStage)>>,
    },
}

impl ShaderModuleInner {
    #[inline]
    pub(crate) const fn is_valid(&self) -> bool {
        match self {
            Self::RawSpv(_) => true,
            Self::Builtin { base, split_base, .. } => base.is_some() || split_base.is_some(),
            #[cfg(feature = "wgsl-compiler")]
            Self::RuntimeWgsl { .. } => true,
        }
    }

    #[cfg(all(test, feature = "wgsl-compiler"))]
    pub(crate) fn cached_stage_count(&self) -> usize {
        match self {
            Self::RawSpv(_) => 0,
            Self::Builtin { variants, .. } => lock_unpoison(variants).len(),
            Self::RuntimeWgsl { stages, .. } => lock_unpoison(stages).len(),
        }
    }
}

const fn missing_stage_module_err(stage: HookShaderStage) -> &'static str {
    match stage {
        HookShaderStage::Vertex => "RenderPipeline requires a valid vertex shader module",
        HookShaderStage::Fragment => "RenderPipeline requires a valid fragment shader module",
        HookShaderStage::Compute => "ComputePipeline requires a valid compute shader module",
    }
}

#[cfg(feature = "wgsl-compiler")]
fn vk_group_entries(
    layouts: &[Option<BindGroupLayout>],
    group: u32,
) -> Option<&[crate::types::BindGroupLayoutEntry]> {
    layouts.get(group as usize)?.as_ref()?.raw.as_deref().map(|bgl| bgl.entries.as_slice())
}

const fn default_entry_point(stage: HookShaderStage) -> &'static str {
    match stage {
        HookShaderStage::Vertex => "vs_main",
        HookShaderStage::Fragment => "fs_main",
        HookShaderStage::Compute => "main",
    }
}

const fn spv_exec_model(stage: HookShaderStage) -> u32 {
    match stage {
        HookShaderStage::Vertex => EXEC_MODEL_VERTEX,
        HookShaderStage::Fragment => EXEC_MODEL_FRAGMENT,
        HookShaderStage::Compute => EXEC_MODEL_GL_COMPUTE,
    }
}

fn lookup_cached_stage(
    cache: &Mutex<Vec<(StageCacheKey, CachedStage)>>,
    stage: HookShaderStage,
    entry_point: Option<&str>,
    canonical: &[(&str, f64)],
) -> Option<CachedStage> {
    lock_unpoison(cache)
        .iter()
        .find(|(k, _)| k.matches(stage, entry_point, canonical))
        .map(|(_, v)| v.clone())
}

fn insert_cached_stage(
    cache: &Mutex<Vec<(StageCacheKey, CachedStage)>>,
    key: StageCacheKey,
    value: CachedStage,
) -> CachedStage {
    let (chosen, drop_outside) = {
        let mut guard = lock_unpoison(cache);
        if let Some((_, existing)) = guard.iter().find(|(k, _)| k == &key) {
            (existing.clone(), Some(value))
        } else {
            let evicted = (guard.len() >= MAX_STAGE_CACHE_ENTRIES).then(|| guard.remove(0).1);
            guard.push((key, value.clone()));
            (value, evicted)
        }
    };
    drop(drop_outside);
    chosen
}

impl Device {
    #[inline]
    pub(crate) fn needs_builtin_spv_bypass(&self) -> bool {
        let props = &self.0.shared.physical_properties;
        super::super::spv_entry::needs_builtin_spv_bypass(
            props.vendor_id,
            props.device_id,
            props.driver_version,
        )
    }

    pub(super) fn create_shader_module_inner(&self, desc: ShaderModuleDescriptor<'_>) -> ShaderModule {
        let ShaderSource::Wgsl(src) = desc.source else {
            self.0.shared.error_hub.report_validation("unsupported ShaderSource variant on Vulkan");
            return ShaderModule::invalid();
        };
        let src = src.as_ref();
        let f16_mode = ShaderF16Mode::from_features(self.0.shared.features);
        let shader_f16 = f16_mode.allows_arithmetic();
        if let Err(err) = super::super::subgroup::check_wgsl_features(self.0.shared.features, src) {
            report_vk_error(&self.0.shared.error_hub, &err);
            return ShaderModule::invalid();
        }
        let device_key = self.0.shared.key;
        if !self.needs_builtin_spv_bypass()
            && let Some(words) = lookup_builtin_spv_with_constants(src, &[])
        {
            if needs_separate_entry_points(self.0.shared.physical_properties.vendor_id)
                && has_multiple_entry_points(words)
            {
                if let Err(msg) = check_spv_capabilities(
                    words,
                    f16_mode,
                    self.0.shared.has_storage_push_constant_16,
                )
                .and_then(|()| {
                    super::super::multiview::check_spv_multiview(
                        words,
                        self.0.shared.features.contains(crate::types::Features::MULTIVIEW),
                    )
                })
                .and_then(|()| {
                    super::super::subgroup::check_spv_subgroup(
                        words,
                        self.0.shared.features.contains(crate::types::Features::SUBGROUP),
                    )
                }) {
                    report_vk_error(
                        &self.0.shared.error_hub,
                        &VulkanError::Shader(ShaderError::WgslCompile(msg.to_owned())),
                    );
                    return ShaderModule::invalid();
                }
                return ShaderModule::from_inner(ShaderModuleInner::Builtin {
                    device_key,
                    base: None,
                    split_base: Some(words),
                    wgsl_source: Arc::from(src),
                    #[cfg(feature = "wgsl-compiler")]
                    shader_f16,
                    variants: Mutex::new(Vec::new()),
                });
            }
            return match VulkanShaderModule::from_spv(&self.0.shared, words) {
                Ok(m) => ShaderModule::from_inner(ShaderModuleInner::Builtin {
                    device_key,
                    base: Some(Arc::new(m)),
                    split_base: None,
                    wgsl_source: Arc::from(src),
                    #[cfg(feature = "wgsl-compiler")]
                    shader_f16,
                    variants: Mutex::new(Vec::new()),
                }),
                Err(err) => {
                    report_vk_error(&self.0.shared.error_hub, &VulkanError::Shader(err));
                    ShaderModule::invalid()
                }
            };
        }
        #[cfg(feature = "wgsl-compiler")]
        if parse_prebuilt_blake3(src).is_none()
            && let Some(table) = crate::wgsl_hooks::get()
        {
            return match (table.parse_spv)(desc.label.unwrap_or(""), src, shader_f16) {
                Ok(parsed) => ShaderModule::from_inner(ShaderModuleInner::RuntimeWgsl {
                    device_key,
                    shader_f16,
                    parsed,
                    stages: Mutex::new(Vec::new()),
                }),
                Err(err) => {
                    report_vk_error(
                        &self.0.shared.error_hub,
                        &VulkanError::Shader(ShaderError::WgslCompile(err)),
                    );
                    ShaderModule::invalid()
                }
            };
        }
        // Override-specialized built-ins may only exist as specialized variants in `builtin_spv`;
        // retain `wgsl_source` so pipeline creation can resolve `compilation_options.constants`.
        report_vk_error(&self.0.shared.error_hub, &VulkanError::Unsupported(MISSING_BUILTIN_ERR));
        ShaderModule::from_inner(ShaderModuleInner::Builtin {
            device_key,
            base: None,
            split_base: None,
            wgsl_source: Arc::from(src),
            #[cfg(feature = "wgsl-compiler")]
            shader_f16,
            variants: Mutex::new(Vec::new()),
        })
    }

    pub(super) fn create_shader_spv_inner(&self, spirv: &[u32]) -> ShaderModule {
        match self.0.create_shader_spv(spirv) {
            Ok(m) => ShaderModule::from_raw_spv(m),
            Err(err) => {
                report_vk_error(&self.0.shared.error_hub, &VulkanError::Shader(err));
                ShaderModule::invalid()
            }
        }
    }

    pub(super) fn resolve_stage_module<'a>(
        &self,
        label: &str,
        layouts: &[Option<BindGroupLayout>],
        module: &ShaderModule,
        stage: HookShaderStage,
        entry_point: Option<&'a str>,
        constants: &[(&str, f64)],
    ) -> Option<(Arc<VulkanShaderModule>, EntryName<'a>)> {
        match self.resolve_stage_module_inner(label, layouts, module, stage, entry_point, constants) {
            Ok(pair) => Some(pair),
            Err(true) => None,
            Err(false) => {
                self.0.shared.error_hub.report_validation(missing_stage_module_err(stage));
                None
            }
        }
    }

    #[cfg_attr(not(feature = "wgsl-compiler"), allow(unused_variables))]
    fn resolve_stage_module_inner<'a>(
        &self,
        label: &str,
        layouts: &[Option<BindGroupLayout>],
        module: &ShaderModule,
        stage: HookShaderStage,
        entry_point: Option<&'a str>,
        constants: &[(&str, f64)],
    ) -> Result<(Arc<VulkanShaderModule>, EntryName<'a>), bool> {
        match module.inner.as_deref().ok_or(false)? {
            ShaderModuleInner::RawSpv(raw) => {
                Ok((Arc::clone(raw), EntryName::Borrowed(entry_point.unwrap_or(default_entry_point(stage)))))
            }
            ShaderModuleInner::Builtin {
                device_key,
                base,
                split_base,
                wgsl_source,
                #[cfg(feature = "wgsl-compiler")]
                shader_f16,
                variants,
            } => {
                if *device_key != self.0.shared.key {
                    report_vk_error(&self.0.shared.error_hub, &VulkanError::InvalidArgument(CROSS_DEVICE_ERR));
                    return Err(false);
                }
                if constants.is_empty() && split_base.is_none() {
                    let raw = base.as_ref().ok_or(false)?;
                    return Ok((
                        Arc::clone(raw),
                        EntryName::Borrowed(entry_point.unwrap_or(default_entry_point(stage))),
                    ));
                }
                let canonical = canonicalize_constants(constants);
                if let Some(hit) = lookup_cached_stage(variants, stage, entry_point, &canonical) {
                    #[cfg(feature = "wgsl-compiler")]
                    if let Some(bindings) = &hit.bindings
                        && let Err(msg) = crate::wgsl_hooks::validate_stage_bindings(
                            stage,
                            bindings,
                            |g| vk_group_entries(layouts, g),
                        )
                    {
                        self.0.shared.error_hub.report_validation(format!("{label}: {msg}"));
                        return Err(true);
                    }
                    return Ok((hit.module, EntryName::Shared(hit.entry_point)));
                }
                let builtin_words = if self.needs_builtin_spv_bypass() {
                    None
                } else if constants.is_empty() {
                    *split_base
                } else {
                    lookup_builtin_spv_with_constants(wgsl_source, &canonical)
                };
                let compiled = if let Some(words) = builtin_words {
                    self.create_builtin_stage_module(words, stage, entry_point).map_err(|err| {
                        report_vk_error(&self.0.shared.error_hub, &err);
                        false
                    })
                } else {
                    #[cfg(feature = "wgsl-compiler")]
                    {
                        self.compile_builtin_fallback(
                            label,
                            layouts,
                            wgsl_source,
                            *shader_f16,
                            stage,
                            entry_point,
                            &canonical,
                        )
                    }
                    #[cfg(not(feature = "wgsl-compiler"))]
                    {
                        report_vk_error(
                            &self.0.shared.error_hub,
                            &VulkanError::Unsupported(MISSING_BUILTIN_ERR),
                        );
                        Err(false)
                    }
                };
                let stage_mod = compiled?;
                let key = StageCacheKey::new(stage, entry_point, &canonical);
                let chosen = insert_cached_stage(variants, key, stage_mod);
                Ok((chosen.module, EntryName::Shared(chosen.entry_point)))
            }
            #[cfg(feature = "wgsl-compiler")]
            ShaderModuleInner::RuntimeWgsl { device_key, shader_f16, parsed, stages } => {
                if *device_key != self.0.shared.key {
                    report_vk_error(&self.0.shared.error_hub, &VulkanError::InvalidArgument(CROSS_DEVICE_ERR));
                    return Err(false);
                }
                if let Err(msg) = crate::wgsl_hooks::validate_parsed_stage_bindings(
                    parsed,
                    stage,
                    entry_point,
                    |g| vk_group_entries(layouts, g),
                ) {
                    self.0.shared.error_hub.report_validation(format!("{label}: {msg}"));
                    return Err(true);
                }
                let canonical = canonicalize_constants(constants);
                if let Some(hit) = lookup_cached_stage(stages, stage, entry_point, &canonical) {
                    return Ok((hit.module, EntryName::Shared(hit.entry_point)));
                }
                match self.compile_parsed_stage(parsed, *shader_f16, stage, entry_point, &canonical) {
                    Ok(stage_mod) => {
                        let key = StageCacheKey::new(stage, entry_point, &canonical);
                        let chosen = insert_cached_stage(stages, key, stage_mod);
                        Ok((chosen.module, EntryName::Shared(chosen.entry_point)))
                    }
                    Err(err) => {
                        report_vk_error(&self.0.shared.error_hub, &err);
                        Err(false)
                    }
                }
            }
        }
    }

    fn create_builtin_stage_module(
        &self,
        words: &[u32],
        stage: HookShaderStage,
        entry_point: Option<&str>,
    ) -> Result<CachedStage, VulkanError> {
        if needs_separate_entry_points(self.0.shared.physical_properties.vendor_id)
            && let Some((split, resolved)) =
                extract_single_entry_point(words, spv_exec_model(stage), entry_point)
        {
            return VulkanShaderModule::from_spv(&self.0.shared, &split)
                .map(|m| CachedStage {
                    module: Arc::new(m),
                    entry_point: Arc::from(resolved),
                    #[cfg(feature = "wgsl-compiler")]
                    bindings: None,
                })
                .map_err(VulkanError::Shader);
        }
        VulkanShaderModule::from_spv(&self.0.shared, words)
            .map(|m| CachedStage {
                module: Arc::new(m),
                entry_point: Arc::from(entry_point.unwrap_or(default_entry_point(stage))),
                #[cfg(feature = "wgsl-compiler")]
                bindings: None,
            })
            .map_err(VulkanError::Shader)
    }

    #[cfg(feature = "wgsl-compiler")]
    fn compile_parsed_stage(
        &self,
        parsed: &ParsedWgsl,
        shader_f16: bool,
        stage: HookShaderStage,
        entry_point: Option<&str>,
        constants: &[(&str, f64)],
    ) -> Result<CachedStage, VulkanError> {
        let table = crate::wgsl_hooks::get().ok_or(VulkanError::Unsupported(MISSING_BUILTIN_ERR))?;
        let req = SpvStageEmitRequest { stage, entry_point, constants, shader_f16 };
        let resp = (table.emit_spv_stage)(parsed, &req)
            .map_err(|err| VulkanError::Shader(ShaderError::WgslCompile(err)))?;
        let module = VulkanShaderModule::from_spv(&self.0.shared, &resp.words)?;
        let bindings = crate::wgsl_hooks::binding_hooks()
            .and_then(|h| (h.reflect_parsed)(parsed, stage, Some(&resp.entry_point)).ok())
            .map(Arc::from);
        Ok(CachedStage {
            module: Arc::new(module),
            entry_point: Arc::from(resp.entry_point),
            bindings,
        })
    }

    #[cfg(feature = "wgsl-compiler")]
    #[allow(clippy::too_many_arguments)]
    fn compile_builtin_fallback(
        &self,
        label: &str,
        layouts: &[Option<BindGroupLayout>],
        wgsl_source: &str,
        shader_f16: bool,
        stage: HookShaderStage,
        entry_point: Option<&str>,
        constants: &[(&str, f64)],
    ) -> Result<CachedStage, bool> {
        let report = |err: VulkanError| {
            report_vk_error(&self.0.shared.error_hub, &err);
            false
        };
        if parse_prebuilt_blake3(wgsl_source).is_some() {
            return Err(report(VulkanError::Unsupported(MISSING_BUILTIN_ERR)));
        }
        let table = crate::wgsl_hooks::get()
            .ok_or_else(|| report(VulkanError::Unsupported(MISSING_BUILTIN_ERR)))?;
        let parsed = (table.parse_spv)("", wgsl_source, shader_f16)
            .map_err(|err| report(VulkanError::Shader(ShaderError::WgslCompile(err))))?;
        if let Err(msg) = crate::wgsl_hooks::validate_parsed_stage_bindings(
            &parsed,
            stage,
            entry_point,
            |g| vk_group_entries(layouts, g),
        ) {
            self.0.shared.error_hub.report_validation(format!("{label}: {msg}"));
            return Err(true);
        }
        self.compile_parsed_stage(&parsed, shader_f16, stage, entry_point, constants)
            .map_err(report)
    }
}
