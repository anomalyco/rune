//! Instance, backend, and adapter-request option types.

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
        Self { display: Some(display), ..self }
    }
}

#[derive(Clone, Debug, Default)]
pub struct BackendOptions {
    pub dx12: Dx12BackendOptions,
    pub noop: NoopBackendOptions,
}

impl BackendOptions {
    #[must_use]
    pub fn from_env_or_default() -> Self {
        Self {
            dx12: Dx12BackendOptions::from_env_or_default(),
            noop: NoopBackendOptions::from_env_or_default(),
        }
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self {
            dx12: self.dx12.with_env(),
            noop: self.noop.with_env(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Dx12BackendOptions {
    pub shader_compiler: Dx12Compiler,
    pub presentation_system: Dx12SwapchainKind,
    pub latency_waitable_object: Dx12UseFrameLatencyWaitableObject,
}

impl Dx12BackendOptions {
    #[must_use]
    pub fn from_env_or_default() -> Self {
        Self {
            shader_compiler: Dx12Compiler::from_env().unwrap_or_default(),
            presentation_system: Dx12SwapchainKind::from_env().unwrap_or_default(),
            latency_waitable_object: Dx12UseFrameLatencyWaitableObject::from_env()
                .unwrap_or_default(),
        }
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self {
            shader_compiler: self.shader_compiler.with_env(),
            presentation_system: self.presentation_system.with_env(),
            latency_waitable_object: self.latency_waitable_object.with_env(),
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

#[derive(Clone, Debug, Default)]
pub enum Dx12Compiler {
    Fxc,
    DynamicDxc { dxc_path: String },
    StaticDxc,
    #[default]
    Auto,
}

impl Dx12Compiler {
    pub fn default_dynamic_dxc() -> Self {
        Self::DynamicDxc { dxc_path: String::from("dxcompiler.dll") }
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
            _ => return Err("Expected dynamicdxc (alias dxc), staticdxc, fxc, or auto."),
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
        Self { enable: true, ..Default::default() }
    }

    #[must_use]
    pub fn from_env_or_default() -> Self {
        Self { enable: Self::enable_from_env().unwrap_or(false), ..Default::default() }
    }

    #[must_use]
    pub fn with_env(self) -> Self {
        Self { enable: Self::enable_from_env().unwrap_or(self.enable), ..self }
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
    /// A backend failed while initializing or probing adapters (for example out-of-memory or
    /// device-lost errors) rather than confirming that no adapter exists; callers may retry.
    #[doc(hidden)]
    ProbeFailed {
        backend: Backend,
        message: String,
    },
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
            Self::ProbeFailed { backend, message } => {
                write!(f, "Failed to probe {backend} graphics adapters: {message}")?;
            }
        }
        Ok(())
    }
}
