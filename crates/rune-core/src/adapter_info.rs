//! Pure-data GPU adapter identity types shared between `rune-core`, `rune-gpu`, and `rune`
//! without pulling GPU backend crates into core or element layers.

use core::fmt;

/// Default minimum subgroup size reported when a backend does not supply one.
pub const MINIMUM_SUBGROUP_MIN_SIZE: u32 = 4;

/// Default maximum subgroup size reported when a backend does not supply one.
pub const MAXIMUM_SUBGROUP_MAX_SIZE: u32 = 128;

/// Graphics backend backing a GPU adapter.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Backend {
    Noop = 0,
    Vulkan = 1,
    Metal = 2,
    Dx12 = 3,
    Gl = 4,
    BrowserWebGpu = 5,
}

impl Backend {
    /// All backend variants in discriminant order.
    pub const ALL: [Backend; 6] = [
        Self::Noop,
        Self::Vulkan,
        Self::Metal,
        Self::Dx12,
        Self::Gl,
        Self::BrowserWebGpu,
    ];

    /// Short lowercase identifier for logs, telemetry, and configuration.
    #[must_use]
    pub const fn to_str(self) -> &'static str {
        match self {
            Self::Noop => "noop",
            Self::Vulkan => "vulkan",
            Self::Metal => "metal",
            Self::Dx12 => "dx12",
            Self::Gl => "gl",
            Self::BrowserWebGpu => "webgpu",
        }
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.to_str())
    }
}

/// Hardware class of a GPU adapter.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum DeviceType {
    Other,
    IntegratedGpu,
    DiscreteGpu,
    VirtualGpu,
    Cpu,
}

/// Identifying metadata for an enumerated or active GPU adapter.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct AdapterInfo {
    pub name: String,
    pub vendor: u32,
    pub device: u32,
    pub device_type: DeviceType,
    pub device_pci_bus_id: String,
    pub driver: String,
    pub driver_info: String,
    pub backend: Backend,
    pub subgroup_min_size: u32,
    pub subgroup_max_size: u32,
    pub transient_saves_memory: Option<bool>,
}

impl AdapterInfo {
    /// Creates an `AdapterInfo` with empty metadata strings and default subgroup size bounds.
    pub const fn new(device_type: DeviceType, backend: Backend) -> Self {
        Self {
            name: String::new(),
            vendor: 0,
            device: 0,
            device_type,
            device_pci_bus_id: String::new(),
            driver: String::new(),
            driver_info: String::new(),
            backend,
            subgroup_min_size: MINIMUM_SUBGROUP_MIN_SIZE,
            subgroup_max_size: MAXIMUM_SUBGROUP_MAX_SIZE,
            transient_saves_memory: None,
        }
    }
}
