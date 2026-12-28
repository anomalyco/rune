//! Wayland compositor DRM device resolution (`zwp_linux_dmabuf_v1` v4–v6 feedback), X11 DRI3
//! `dev_t` lookup, and app-level adapter selector compatibility/rejection reporting.

use crate::fallback::same_pci;

/// A Linux display server's DRM device (PCI address and kernel driver), resolved via sysfs
/// from Wayland `zwp_linux_dmabuf_v1` feedback or an X11 DRI3 `Open` render-node fd.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompositorDevice {
    /// PCI address (`/sys/dev/char/<maj>:<min>/device`), lowercased; `None` on non-PCI SoCs.
    pub pci: Option<String>,
    /// Kernel driver name (file name of `/sys/dev/char/<maj>:<min>/device/driver`), e.g.
    /// `"i915"`, `"xe"`, `"amdgpu"`, `"nvidia"`, `"msm"`, `"panthor"`, `"v3d"`.
    pub driver: Option<String>,
}

/// Resolved Wayland compositor `zwp_linux_dmabuf_v1` feedback, cached once per process.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CompositorFeedback {
    /// Bound `zwp_linux_dmabuf_v1` protocol version, when reported by a Wayland compositor.
    pub(super) dmabuf_version: Option<u32>,
    /// Preferred compositor device: `main_device` on v4/v5, or the highest-preference `sampling`
    /// tranche device on v6+ (falling back to `main_device` if sent).
    pub(super) main: Option<CompositorDevice>,
    /// Deduplicated lowercased PCI addresses of `sampling` tranche devices in descending
    /// preference order (populated only on `zwp_linux_dmabuf_v1` v6+).
    pub(super) sampling_pci: Vec<String>,
}

impl CompositorFeedback {
    pub(super) fn main_pci(&self) -> Option<&str> {
        self.main.as_ref().and_then(|device| device.pci.as_deref())
    }

    pub(super) fn policy(&self) -> CompositorPolicy<'_> {
        CompositorPolicy {
            main: self.main_pci(),
            sampling: &self.sampling_pci,
            dmabuf_version: self.dmabuf_version,
        }
    }
}

/// Borrowed Wayland compositor device policy used during adapter selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CompositorPolicy<'a> {
    /// Preferred/main compositor PCI address, if known.
    pub(crate) main: Option<&'a str>,
    /// Sampling-capable PCI addresses advertised by `zwp_linux_dmabuf_v1` v6+ feedback.
    pub(crate) sampling: &'a [String],
    /// Bound `zwp_linux_dmabuf_v1` version, if queried from Wayland.
    pub(crate) dmabuf_version: Option<u32>,
}

impl<'a> CompositorPolicy<'a> {
    #[cfg_attr(
        not(any(test, all(target_os = "windows", feature = "dx12-backend"))),
        allow(dead_code)
    )]
    pub(crate) const fn from_main(main: Option<&'a str>) -> Self {
        Self { main, sampling: &[], dmabuf_version: None }
    }

    /// Whether an explicitly app-selected adapter on `pci` may be used with this compositor.
    ///
    /// On `zwp_linux_dmabuf_v1` v6+, any device advertised in a `sampling` tranche (or the main
    /// device) is accepted. On v5 or older, only the compositor's single main device is accepted.
    pub(crate) fn allows_app_selection(self, pci: &str) -> bool {
        if self.dmabuf_version.is_some_and(|v| v >= 6) && !self.sampling.is_empty() {
            return self.sampling.iter().any(|allowed| same_pci(allowed, pci))
                || self.main.is_some_and(|main| same_pci(main, pci));
        }
        super::shows(self.main, pci)
    }
}

/// Why an index returned by an app-configured GPU adapter selector was rejected in favor of
/// automatic selection.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SelectorRejection {
    /// The returned index was outside the enumerated adapter list.
    OutOfBounds { index: usize, count: usize },
    /// The selected adapter cannot present to the target surface.
    SurfaceUnsupported { index: usize, name: String },
    /// The selected adapter is not compatible with the Wayland compositor's reported DRM
    /// device(s) (main device on `linux-dmabuf` v5 or older, or `sampling` tranches on v6+).
    CompositorMismatch {
        index: usize,
        name: String,
        pci: String,
        compositor_pci: Option<String>,
        sampling_pci: Vec<String>,
        dmabuf_version: Option<u32>,
    },
    /// The selected adapter is a software or deferred adapter while hardware-only selection is
    /// active.
    HardwareOnly { index: usize, name: String },
}

impl SelectorRejection {
    /// Human-readable explanation of why the app-selected adapter was rejected.
    pub fn describe(&self) -> String {
        match self {
            Self::OutOfBounds { index, count } => {
                format!("app-selected GPU index {index} rejected: out of bounds ({count} adapter(s) available)")
            }
            Self::SurfaceUnsupported { index, name } => {
                format!("app-selected GPU {name:?} (index {index}) rejected: does not support the target surface")
            }
            Self::CompositorMismatch {
                index,
                name,
                pci,
                compositor_pci,
                sampling_pci,
                dmabuf_version,
            } => {
                let selected = if pci.is_empty() {
                    format!("{name:?} (index {index}, no PCI address)")
                } else {
                    format!("{name:?} (index {index}, {pci})")
                };
                if let Some(version) = *dmabuf_version
                    && version >= 6
                    && !sampling_pci.is_empty()
                {
                    format!(
                        "app-selected GPU {selected} rejected: Wayland compositor (linux-dmabuf v{version}) did not advertise it as a sampling device (advertised: {}); set WGPU_ADAPTER_NAME to override",
                        sampling_pci.join(", ")
                    )
                } else if let (Some(version), Some(main)) = (*dmabuf_version, compositor_pci.as_deref()) {
                    format!(
                        "app-selected GPU {selected} rejected: Wayland compositor uses linux-dmabuf v{version} (requires v6+ for multi-GPU sampling) and only accepts its main device {main}; set WGPU_ADAPTER_NAME to override"
                    )
                } else {
                    let main = compositor_pci.as_deref().unwrap_or("unknown");
                    format!(
                        "app-selected GPU {selected} rejected: does not match the compositor's main device {main}; set WGPU_ADAPTER_NAME to override"
                    )
                }
            }
            Self::HardwareOnly { index, name } => {
                format!(
                    "app-selected GPU {name:?} (index {index}) rejected: software or deferred adapter is excluded during hardware-only selection"
                )
            }
        }
    }

    /// Formats [`Self::describe`] together with the effective fallback adapter and its selection
    /// [`super::Reason`].
    pub fn format_fallback(&self, effective: &crate::AdapterInfo, reason: super::Reason) -> String {
        let eff_pci = if effective.device_pci_bus_id.is_empty() {
            String::new()
        } else {
            format!(", {}", effective.device_pci_bus_id)
        };
        format!(
            "{}; using {:?} ({:?}, {:?}{eff_pci}): {}",
            self.describe(),
            effective.name,
            effective.backend,
            effective.device_type,
            reason.describe(),
        )
    }
}

/// Logs and emits a `GpuAdapterFallback` diagnostic when an app-selected GPU adapter was rejected
/// and selection fell back to another adapter. Callers holding an internal lock (such as
/// `GPU_INIT`) must release it before calling this.
#[doc(hidden)]
pub fn report_selector_rejection(message: &str) {
    rune_core::eprintln_lossy!("rune: {message}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::GpuAdapterFallback,
        None,
        message,
    );
}

/// Resolves raw `zwp_linux_dmabuf_feedback_v1` `dev_t` payloads into a [`CompositorFeedback`].
///
/// Primary and render DRM nodes for the same GPU map to the same PCI address and are deduplicated
/// in descending preference order. On v6+, the first resolved `sampling` tranche device becomes
/// `main` when no `main_device` event was sent, keeping automatic selection and direct Vulkan
/// driver loading pinned to the compositor's preferred GPU without waking secondary GPUs.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(super) fn resolve_feedback(
    version: u32,
    main_raw: Option<&[u8]>,
    sampling_raw: &[Vec<u8>],
    mut resolve: impl FnMut(&[u8]) -> Option<CompositorDevice>,
) -> CompositorFeedback {
    let mut main = main_raw.and_then(&mut resolve);
    let mut sampling_pci: Vec<String> = Vec::new();
    if version >= 6 {
        for raw in sampling_raw {
            let Some(device) = resolve(raw) else { continue };
            if let Some(pci) = device.pci.as_deref()
                && !pci.is_empty()
                && !sampling_pci.iter().any(|seen| same_pci(seen, pci))
            {
                sampling_pci.push(pci.to_ascii_lowercase());
            }
            if main.is_none() {
                main = Some(device);
            }
        }
    }
    CompositorFeedback {
        dmabuf_version: Some(version),
        main,
        sampling_pci,
    }
}

/// Parses sysfs symlink targets for `/sys/dev/char/<maj>:<min>/device` and `.../device/driver`
/// into a [`CompositorDevice`], returning `None` when neither link yields a value.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(super) fn compositor_device_from_links(
    device_link: Option<&std::path::Path>,
    driver_link: Option<&std::path::Path>,
) -> Option<CompositorDevice> {
    let pci = device_link.and_then(pci_address);
    let driver = driver_link.and_then(driver_name);
    (pci.is_some() || driver.is_some()).then_some(CompositorDevice { pci, driver })
}

#[cfg(target_os = "linux")]
fn compositor_device_from_numbers(major: u32, minor: u32) -> Option<CompositorDevice> {
    let device_link = std::fs::read_link(format!("/sys/dev/char/{major}:{minor}/device")).ok();
    let driver_link =
        std::fs::read_link(format!("/sys/dev/char/{major}:{minor}/device/driver")).ok();
    compositor_device_from_links(device_link.as_deref(), driver_link.as_deref())
}

/// Resolves a Linux character-device `dev_t` (such as `fstat(fd).st_rdev` from X11 DRI3 `Open`)
/// through the same `/sys/dev/char/<maj>:<min>` lookup used for Wayland dmabuf feedback.
#[cfg(target_os = "linux")]
pub fn compositor_device_from_dev_t(dev: u64) -> Option<CompositorDevice> {
    let (major, minor) = dev_numbers(&dev.to_ne_bytes())?;
    compositor_device_from_numbers(major, minor)
}

/// The Wayland compositor's resolved `zwp_linux_dmabuf_v1` feedback, queried once per process.
#[cfg(target_os = "linux")]
pub(super) fn compositor_feedback() -> &'static CompositorFeedback {
    static FEEDBACK: std::sync::OnceLock<CompositorFeedback> = std::sync::OnceLock::new();
    FEEDBACK.get_or_init(|| {
        let Some(raw) = super::dmabuf::default_feedback() else {
            return CompositorFeedback::default();
        };
        resolve_feedback(raw.version, raw.main.as_deref(), &raw.sampling, |bytes| {
            let (major, minor) = dev_numbers(bytes)?;
            compositor_device_from_numbers(major, minor)
        })
    })
}

#[cfg(not(target_os = "linux"))]
pub(super) fn compositor_feedback() -> &'static CompositorFeedback {
    static EMPTY: CompositorFeedback = CompositorFeedback {
        dmabuf_version: None,
        main: None,
        sampling_pci: Vec::new(),
    };
    &EMPTY
}

/// The Wayland compositor's preferred DRM device (PCI address and kernel driver), asked once per
/// process (`main_device` on `zwp_linux_dmabuf_v1` v4/v5, or the highest-preference `sampling`
/// tranche device on v6+).
pub fn compositor_device() -> Option<CompositorDevice> {
    compositor_feedback().main.clone()
}

/// The compositor's preferred device as a PCI address, asked once per process.
pub fn compositor_pci() -> Option<String> {
    compositor_device().and_then(|device| device.pci)
}

/// The kernel driver name of the compositor's preferred device, asked once per process.
pub fn compositor_driver() -> Option<String> {
    compositor_device().and_then(|device| device.driver)
}

/// A `dev_t` sent as native-endian bytes, split into major and minor numbers (glibc's and the
/// kernel's encoding).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(super) fn dev_numbers(bytes: &[u8]) -> Option<(u32, u32)> {
    let dev = match bytes.len() {
        8 => u64::from_ne_bytes(bytes.try_into().ok()?),
        4 => u64::from(u32::from_ne_bytes(bytes.try_into().ok()?)),
        _ => return None,
    };
    let major = ((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0x0fff);
    let minor = ((dev >> 12) & 0xffff_ff00) | (dev & 0xff);
    Some((major as u32, minor as u32))
}

/// The PCI address a DRM node's `device` link points at (`../../../0000:01:00.0`), lowercased;
/// None for a device that isn't on PCI.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(super) fn pci_address(link: &std::path::Path) -> Option<String> {
    let name = link.file_name()?.to_str()?;
    let (domain, rest) = name.split_once(':')?;
    let (bus, rest) = rest.split_once(':')?;
    let (device, function) = rest.split_once('.')?;
    let hex = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
    (hex(domain, 4) && hex(bus, 2) && hex(device, 2) && hex(function, 1)).then(|| name.to_ascii_lowercase())
}

/// The kernel driver name a DRM node's `device/driver` link points at
/// (`../../../../bus/pci/drivers/i915` -> `"i915"`).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(super) fn driver_name(link: &std::path::Path) -> Option<String> {
    let name = link.file_name()?.to_str()?;
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
#[path = "compositor_tests.rs"]
mod tests;
