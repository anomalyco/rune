//! Mesa `DRI_PRIME` adapter selection for Linux Vulkan.
//!
//! Follows Mesa's `VK_LAYER_MESA_device_select` / `DRI_PRIME` forms:
//! - `1`, `2`, …: 1-based index into usable hardware Vulkan adapters besides the compositor's
//!   GPU (or besides Rune's lowest-power hardware Vulkan adapter when no compositor PCI address
//!   is known). `0` means the default GPU and returns `None`.
//! - `pci-DDDD_BB_DD_F` (for example `pci-0000_64_00_0`): PCI bus address.
//! - `VVVV:DDDD` (for example `10de:2820`): PCI vendor and device IDs in hexadecimal.
//! - A single trailing `!` (Mesa's strict mode, which hides other devices in the layer) is
//!   stripped before matching.
//!
//! When `DRI_PRIME` is empty, `0`, unparseable, or matches no usable Vulkan adapter, selection
//! returns `None` so Rune's normal adapter choice stands.

use crate::fallback::same_pci;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DriPrime {
    /// 1-based index (`>= 1`) into usable hardware Vulkan adapters besides the compositor's.
    Index(usize),
    /// Normalized lowercase PCI bus address (`dddd:bb:dd.f`), parsed from `pci-dddd_bb_dd_f`.
    Pci(String),
    /// PCI `(vendor, device)` IDs parsed from `vvvv:dddd` hex.
    VendorDevice(u32, u32),
}

impl DriPrime {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        let value = raw.strip_suffix('!').unwrap_or(raw);
        if value.is_empty() {
            return None;
        }
        if let Some(rest) = value
            .get(..4)
            .filter(|prefix| prefix.eq_ignore_ascii_case("pci-"))
            .and_then(|_| value.get(4..))
        {
            return parse_pci_tag(rest).map(Self::Pci);
        }
        if let Some((vendor, device)) = value.split_once(':') {
            return Some(Self::VendorDevice(parse_hex_id(vendor)?, parse_hex_id(device)?));
        }
        if value.bytes().all(|b| b.is_ascii_digit()) {
            let index = value.parse::<usize>().ok()?;
            return (index >= 1).then_some(Self::Index(index));
        }
        None
    }

    pub(super) fn pick(
        &self,
        compositor: Option<&str>,
        adapters: &[(crate::AdapterInfo, bool)],
    ) -> Option<usize> {
        match self {
            Self::Pci(pci) => adapters.iter().position(|(info, usable)| {
                *usable
                    && info.backend == crate::Backend::Vulkan
                    && same_pci(pci, &info.device_pci_bus_id)
            }),
            Self::VendorDevice(vendor, device) => adapters.iter().position(|(info, usable)| {
                *usable
                    && info.backend == crate::Backend::Vulkan
                    && info.vendor == *vendor
                    && info.device == *device
            }),
            Self::Index(n) => {
                let compositor_pci = compositor.filter(|pci| !pci.is_empty());
                let default_idx = match compositor_pci {
                    Some(_) => None,
                    None => crate::fallback::pick_best_adapter_filtered(
                        crate::PowerPreference::LowPower,
                        adapters,
                        |info| {
                            info.backend == crate::Backend::Vulkan
                                && !super::is_software_info(info)
                        },
                    ),
                };
                adapters
                    .iter()
                    .enumerate()
                    .filter(|(idx, (info, usable))| {
                        if !*usable
                            || info.backend != crate::Backend::Vulkan
                            || super::is_software_info(info)
                        {
                            return false;
                        }
                        match compositor_pci {
                            Some(pci) => !same_pci(pci, &info.device_pci_bus_id),
                            None => Some(*idx) != default_idx,
                        }
                    })
                    .nth(n - 1)
                    .map(|(idx, _)| idx)
            }
        }
    }
}

fn parse_pci_tag(rest: &str) -> Option<String> {
    let mut parts = rest.split('_');
    let domain = parts.next()?;
    let bus = parts.next()?;
    let device = parts.next()?;
    let function = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let hex = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
    (hex(domain, 4) && hex(bus, 2) && hex(device, 2) && hex(function, 1)).then(|| {
        let mut out = String::with_capacity(12);
        out.push_str(domain);
        out.push(':');
        out.push_str(bus);
        out.push(':');
        out.push_str(device);
        out.push('.');
        out.push_str(function);
        out.make_ascii_lowercase();
        out
    })
}

fn parse_hex_id(s: &str) -> Option<u32> {
    let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

#[cfg(test)]
#[path = "dri_prime_tests.rs"]
mod tests;
