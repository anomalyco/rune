//! Instance, backend, and adapter-request option types matching `wgpu-types` 30.0.1.

use core::{fmt, mem, str::FromStr};

use super::{Backend, Backends, DeviceType, Features, InstanceFlags, Limits, PowerPreference};

pub trait WgpuHasDisplayHandle:
    raw_window_handle::HasDisplayHandle + fmt::Debug + Send + Sync + 'static
{
}
impl<T: raw_window_handle::HasDisplayHandle + fmt::Debug + Send + Sync + 'static>
    WgpuHasDisplayHandle for T
{
}

#[derive(Default, Clone, Debug, Copy)]
pub struct MemoryBudgetThresholds {
    pub for_resource_creation: Option<u8>,
    pub for_device_loss: Option<u8>,
}

#[derive(Debug)]
pub struct InstanceDescriptor {
    pub backends: Backends,
    pub flags: InstanceFlags,
    pub memory_budget_thresholds: MemoryBudgetThresholds,
    pub backend_options: BackendOptions,
    pub display: Option<Box<dyn WgpuHasDisplayHandle>>,
}

impl InstanceDescriptor {
    #[must_use]
    pub fn new_without_display_handle() -> Self {
        Self {
            backends: Default::default(),
            flags: Default::default(),
            memory_budget_thresholds: Default::default(),
            backend_options: Default::default(),
            display: None,
        }
    }

    #[must_use]
    pub fn new_with_display_handle(display: Box<dyn WgpuHasDisplayHandle>) -> Self {
        Self::new_without_display_handle().with_display_handle(display)
    }

    #[must_use]
    pub fn new_without_display_handle_from_env() -> Self {
        Self::new_without_display_handle().with_env()
    }

    #[must_use]
    pub fn new_with_display_handle_from_env(display: Box<dyn WgpuHasDisplayHandle>) -> Self {
        Self::new_with_display_handle(display).with_env()
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self {
            backends: self.backends.with_env(),
            flags: self.flags.with_env(),
            memory_budget_thresholds: MemoryBudgetThresholds::default(),
            backend_options: self.backend_options.with_env(),
            display: self.display,
        }
    }

    #[must_use]
    pub fn with_display_handle(self, display: Box<dyn WgpuHasDisplayHandle>) -> Self {
        Self {
            display: Some(display),
            ..self
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct BackendOptions {
    pub gl: GlBackendOptions,
    pub dx12: Dx12BackendOptions,
    pub noop: NoopBackendOptions,
}

impl BackendOptions {
    #[must_use]
    pub fn from_env_or_default() -> Self {
        Self {
            gl: GlBackendOptions::from_env_or_default(),
            dx12: Dx12BackendOptions::from_env_or_default(),
            noop: NoopBackendOptions::from_env_or_default(),
        }
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self {
            gl: self.gl.with_env(),
            dx12: self.dx12.with_env(),
            noop: self.noop.with_env(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct GlBackendOptions {
    pub gles_minor_version: Gles3MinorVersion,
    pub fence_behavior: GlFenceBehavior,
    pub debug_fns: GlDebugFns,
}

impl GlBackendOptions {
    #[must_use]
    pub fn from_env_or_default() -> Self {
        Self {
            gles_minor_version: Gles3MinorVersion::from_env().unwrap_or_default(),
            fence_behavior: GlFenceBehavior::Normal,
            debug_fns: GlDebugFns::from_env().unwrap_or_default(),
        }
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self {
            gles_minor_version: self.gles_minor_version.with_env(),
            fence_behavior: self.fence_behavior.with_env(),
            debug_fns: self.debug_fns.with_env(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GlDebugFns {
    #[default]
    Auto,
    ForceEnabled,
    Disabled,
}

impl GlDebugFns {
    #[must_use]
    pub fn from_env() -> Option<Self> {
        match rune_core::env::var("WGPU_GL_DEBUG_FNS")?
            .to_ascii_lowercase()
            .as_str()
        {
            "auto" => Some(Self::Auto),
            "forceenabled" | "force_enabled" | "enabled" => Some(Self::ForceEnabled),
            "disabled" => Some(Self::Disabled),
            _ => None,
        }
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self::from_env().unwrap_or(self)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum Gles3MinorVersion {
    #[default]
    Automatic,
    Version0,
    Version1,
    Version2,
}

impl Gles3MinorVersion {
    #[must_use]
    pub fn from_env() -> Option<Self> {
        match rune_core::env::var("WGPU_GLES_MINOR_VERSION")?
            .to_ascii_lowercase()
            .as_str()
        {
            "automatic" => Some(Self::Automatic),
            "0" => Some(Self::Version0),
            "1" => Some(Self::Version1),
            "2" => Some(Self::Version2),
            _ => None,
        }
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self::from_env().unwrap_or(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GlFenceBehavior {
    #[default]
    Normal,
    AutoFinish,
}

impl GlFenceBehavior {
    pub fn is_auto_finish(&self) -> bool {
        matches!(self, Self::AutoFinish)
    }
    pub fn is_normal(&self) -> bool {
        matches!(self, Self::Normal)
    }

    #[must_use]
    pub fn from_env() -> Option<Self> {
        match rune_core::env::var("WGPU_GL_FENCE_BEHAVIOR")?
            .to_ascii_lowercase()
            .as_str()
        {
            "normal" => Some(Self::Normal),
            "autofinish" => Some(Self::AutoFinish),
            _ => None,
        }
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self::from_env().unwrap_or(self)
    }
}

#[derive(Default, Clone, Debug)]
pub struct ForceShaderModelToken {
    inner: Option<DxcShaderModel>,
}

impl ForceShaderModelToken {
    /// # Safety
    ///
    /// Callers must ensure the driver supports the forced shader model.
    #[allow(unsafe_code)]
    pub unsafe fn with_shader_model(sm: DxcShaderModel) -> Self {
        Self { inner: Some(sm) }
    }

    pub fn get(&self) -> Option<DxcShaderModel> {
        self.inner.clone()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dx12AgilitySDKLoadFailure {
    #[default]
    Fallback,
    Error,
}

impl Dx12AgilitySDKLoadFailure {
    #[must_use]
    pub fn from_env() -> Option<Self> {
        match rune_core::env::var("WGPU_DX12_AGILITY_SDK_REQUIRE")?.as_str() {
            "1" => Some(Self::Error),
            "0" => Some(Self::Fallback),
            _ => None,
        }
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self::from_env().unwrap_or(self)
    }
}

#[derive(Clone, Debug)]
pub struct Dx12AgilitySDK {
    pub sdk_version: u32,
    pub sdk_path: String,
    pub on_load_failure: Dx12AgilitySDKLoadFailure,
}

impl Dx12AgilitySDK {
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let sdk_path = rune_core::env::var("WGPU_DX12_AGILITY_SDK_PATH")?;
        let sdk_version = rune_core::env::var("WGPU_DX12_AGILITY_SDK_VERSION")?
            .parse::<u32>()
            .ok()?;
        let on_load_failure = Dx12AgilitySDKLoadFailure::from_env().unwrap_or_default();
        Some(Self {
            sdk_version,
            sdk_path,
            on_load_failure,
        })
    }

    #[must_use]
    pub fn with_env(mut self) -> Self {
        if let Some(sdk_path) = rune_core::env::var("WGPU_DX12_AGILITY_SDK_PATH") {
            self.sdk_path = sdk_path;
        }
        if let Some(v) = rune_core::env::var("WGPU_DX12_AGILITY_SDK_VERSION")
            && let Ok(sdk_version) = v.parse::<u32>()
        {
            self.sdk_version = sdk_version;
        }
        self.on_load_failure = self.on_load_failure.with_env();
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct Dx12BackendOptions {
    pub shader_compiler: Dx12Compiler,
    pub presentation_system: Dx12SwapchainKind,
    pub latency_waitable_object: Dx12UseFrameLatencyWaitableObject,
    pub force_shader_model: ForceShaderModelToken,
    pub agility_sdk: Option<Dx12AgilitySDK>,
}

impl Dx12BackendOptions {
    #[must_use]
    pub fn from_env_or_default() -> Self {
        Self {
            shader_compiler: Dx12Compiler::from_env().unwrap_or_default(),
            presentation_system: Dx12SwapchainKind::from_env().unwrap_or_default(),
            latency_waitable_object: Dx12UseFrameLatencyWaitableObject::from_env()
                .unwrap_or_default(),
            force_shader_model: ForceShaderModelToken::default(),
            agility_sdk: Dx12AgilitySDK::from_env(),
        }
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self {
            shader_compiler: self.shader_compiler.with_env(),
            presentation_system: self.presentation_system.with_env(),
            latency_waitable_object: self.latency_waitable_object.with_env(),
            force_shader_model: ForceShaderModelToken::default(),
            agility_sdk: self
                .agility_sdk
                .map(Dx12AgilitySDK::with_env)
                .or_else(Dx12AgilitySDK::from_env),
        }
    }
}

#[derive(Clone, Debug, Default, Copy, PartialEq, Eq)]
pub enum Dx12SwapchainKind {
    #[default]
    DxgiFromHwnd,
    DxgiFromVisual,
}

impl Dx12SwapchainKind {
    #[must_use]
    pub fn from_env() -> Option<Self> {
        match rune_core::env::var("WGPU_DX12_PRESENTATION_SYSTEM")?
            .to_ascii_lowercase()
            .as_str()
        {
            "dxgifromvisual" | "visual" => Some(Self::DxgiFromVisual),
            "dxgifromhwnd" | "hwnd" => Some(Self::DxgiFromHwnd),
            _ => None,
        }
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self::from_env().unwrap_or(self)
    }
}

#[derive(Clone, Debug)]
pub enum DxcShaderModel {
    V6_0,
    V6_1,
    V6_2,
    V6_3,
    V6_4,
    V6_5,
    V6_6,
    V6_7,
    V6_8,
    V6_9,
}

impl DxcShaderModel {
    pub fn from_dxc_version(major: u32, minor: u32) -> Self {
        if major > 1 {
            Self::V6_9
        } else {
            Self::from_parts(6, minor)
        }
    }

    pub fn from_parts(major: u32, minor: u32) -> Self {
        if major > 6 || minor > 8 {
            return Self::V6_9;
        }
        match minor {
            0 => Self::V6_0,
            1 => Self::V6_1,
            2 => Self::V6_2,
            3 => Self::V6_3,
            4 => Self::V6_4,
            5 => Self::V6_5,
            6 => Self::V6_6,
            7 => Self::V6_7,
            8 => Self::V6_8,
            _ => Self::V6_9,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub enum Dx12Compiler {
    Fxc,
    DynamicDxc {
        dxc_path: String,
    },
    StaticDxc,
    #[default]
    Auto,
}

impl Dx12Compiler {
    pub fn default_dynamic_dxc() -> Self {
        Self::DynamicDxc {
            dxc_path: String::from("dxcompiler.dll"),
        }
    }

    #[must_use]
    pub fn from_env() -> Option<Self> {
        rune_core::env::var("WGPU_DX12_COMPILER")?.parse().ok()
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self::from_env().unwrap_or(self)
    }
}

impl FromStr for Dx12Compiler {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Ok(match value.to_ascii_lowercase().as_str() {
            "dxc" | "dynamicdxc" => Self::default_dynamic_dxc(),
            "staticdxc" => Self::StaticDxc,
            "fxc" => Self::Fxc,
            "auto" => Self::Auto,
            _ => return Err("Expected `dynamicdxc` (alias `dxc`), `staticdxc`, `fxc`, or `auto`."),
        })
    }
}

#[derive(Clone, Debug, Default)]
pub enum Dx12UseFrameLatencyWaitableObject {
    None,
    #[default]
    Wait,
    DontWait,
}

impl Dx12UseFrameLatencyWaitableObject {
    #[must_use]
    pub fn from_env() -> Option<Self> {
        match rune_core::env::var("WGPU_DX12_USE_FRAME_LATENCY_WAITABLE_OBJECT")?
            .to_ascii_lowercase()
            .as_str()
        {
            "none" => Some(Self::None),
            "wait" => Some(Self::Wait),
            "dontwait" => Some(Self::DontWait),
            _ => None,
        }
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self::from_env().unwrap_or(self)
    }
}

#[derive(Clone, Debug, Default)]
pub struct NoopBackendOptions {
    pub enable: bool,
    pub limits: Option<Limits>,
    pub features: Option<Features>,
    pub device_type: Option<DeviceType>,
    pub subgroup_min_size: Option<u32>,
    pub subgroup_max_size: Option<u32>,
}

impl NoopBackendOptions {
    pub fn enabled() -> Self {
        Self {
            enable: true,
            ..Default::default()
        }
    }

    #[must_use]
    pub fn from_env_or_default() -> Self {
        Self {
            enable: Self::enable_from_env().unwrap_or(false),
            ..Default::default()
        }
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self {
            enable: Self::enable_from_env().unwrap_or(self.enable),
            ..self
        }
    }

    fn enable_from_env() -> Option<bool> {
        match rune_core::env::var("WGPU_NOOP_BACKEND")?.as_str() {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        }
    }
}

#[repr(C)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RequestAdapterOptions<S> {
    pub power_preference: PowerPreference,
    pub force_fallback_adapter: bool,
    pub compatible_surface: Option<S>,
    pub apply_limit_buckets: bool,
}

impl<S> Default for RequestAdapterOptions<S> {
    fn default() -> Self {
        Self {
            power_preference: PowerPreference::default(),
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum RequestAdapterError {
    NotFound {
        active_backends: Backends,
        requested_backends: Backends,
        supported_backends: Backends,
        no_fallback_backends: Backends,
        no_adapter_backends: Backends,
        incompatible_surface_backends: Backends,
    },
    EnvNotSet,
}

impl core::error::Error for RequestAdapterError {}
impl fmt::Display for RequestAdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound {
                active_backends,
                requested_backends,
                supported_backends,
                no_fallback_backends,
                no_adapter_backends,
                incompatible_surface_backends,
            } => {
                write!(f, "No suitable graphics adapter found; ")?;
                let mut first = true;
                for backend in Backend::ALL {
                    let bit = Backends::from(backend);
                    let comma = if mem::take(&mut first) { "" } else { ", " };
                    let why = if !requested_backends.contains(bit) {
                        "not requested"
                    } else if !supported_backends.contains(bit) {
                        "support not compiled in"
                    } else if no_adapter_backends.contains(bit) {
                        "found no adapters"
                    } else if incompatible_surface_backends.contains(bit) {
                        "not compatible with provided surface"
                    } else if no_fallback_backends.contains(bit) {
                        "had no fallback adapters"
                    } else if !active_backends.contains(bit) {
                        if backend == Backend::Noop {
                            "not explicitly enabled"
                        } else {
                            "drivers/libraries could not be loaded"
                        }
                    } else {
                        "[unknown reason]"
                    };
                    write!(f, "{comma}{backend} {why}")?;
                }
            }
            Self::EnvNotSet => f.write_str("WGPU_ADAPTER_NAME not set")?,
        }
        Ok(())
    }
}
