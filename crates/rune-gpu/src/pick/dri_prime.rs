//! Mesa `DRI_PRIME` adapter selection for Linux.
//!
//! When `DRI_PRIME` selects another GPU (i.e. [`parse`] returns `Some`), exclusive Vulkan direct
//! driver loading (`compositor_instance`) yields `None` so the full loader runs. Mesa's Vulkan
//! device-select layer only reorders the returned physical devices, so [`select`] interprets the
//! same forms directly against Rune's enumerated adapters:
//! - `1`, `2`, ...: the 1-based `n`-th usable hardware GPU besides the compositor's (or, when no
//!   compositor PCI address is known, besides the default lowest-power hardware GPU);
//! - `pci-dddd_bb_dd_f`: a PCI bus address (case-insensitive);
//! - `vendor:device`: hexadecimal PCI/Vulkan vendor and device IDs (case-insensitive).
//!
//! A single trailing `!` (Mesa's "hide other devices" suffix) is stripped. Empty values, `0`,
//! unrecognized strings, and unmatched selectors return `None` so normal adapter selection stands.

/// Parsed `DRI_PRIME` selector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DriPrime {
    /// 1-based index of a hardware GPU other than the compositor's (or default) GPU.
    Index(usize),
    /// Lowercase `dddd:bb:dd.f` PCI bus address parsed from `pci-dddd_bb_dd_f`.
    Pci(String),
    /// Hexadecimal `(vendor, device)` ID pair.
    VendorDevice(u32, u32),
}

/// Reads `DRI_PRIME` from the process environment on Linux; returns `None` elsewhere.
pub(super) fn from_env() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        rune_core::env::var("DRI_PRIME")
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Parses a `DRI_PRIME` value, returning `None` when empty, `0`, or malformed.
pub(super) fn parse(raw: &str) -> Option<DriPrime> {
    let raw = raw.trim();
    let raw = raw.strip_suffix('!').unwrap_or(raw);
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw
        .get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("pci-"))
        .and_then(|_| raw.get(4..))
    {
        let mut parts = rest.split('_');
        let (domain, bus, device, function) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let hex = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
        if !(hex(domain, 4) && hex(bus, 2) && hex(device, 2) && hex(function, 1)) {
            return None;
        }
        return Some(DriPrime::Pci(
            format!("{domain}:{bus}:{device}.{function}").to_ascii_lowercase(),
        ));
    }
    if let Some((vendor, device)) = raw.split_once(':') {
        let parse_hex = |s: &str| {
            (!s.is_empty() && s.len() <= 8 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| u32::from_str_radix(s, 16).ok())
                .flatten()
        };
        let (vendor, device) = (parse_hex(vendor)?, parse_hex(device)?);
        if vendor == 0 && device == 0 {
            return None;
        }
        return Some(DriPrime::VendorDevice(vendor, device));
    }
    if raw.bytes().all(|b| b.is_ascii_digit()) {
        let index = raw.parse::<usize>().ok()?;
        return (index >= 1).then_some(DriPrime::Index(index));
    }
    None
}

/// Returns the index of the usable adapter in `adapters` matching `spec`, preferring Vulkan.
pub(super) fn select(
    spec: &DriPrime,
    compositor: Option<&str>,
    adapters: &[(crate::AdapterInfo, bool)],
) -> Option<usize> {
    match spec {
        DriPrime::Pci(pci) => super::by_pci(pci, adapters),
        DriPrime::VendorDevice(vendor, device) => {
            let matches = |(info, usable): &(crate::AdapterInfo, bool)| {
                *usable && info.vendor == *vendor && info.device == *device
            };
            adapters
                .iter()
                .position(|a| matches(a) && a.0.backend == crate::Backend::Vulkan)
                .or_else(|| adapters.iter().position(matches))
        }
        DriPrime::Index(n) => select_nth_other(*n, compositor, adapters),
    }
}

fn select_nth_other(
    n: usize,
    compositor: Option<&str>,
    adapters: &[(crate::AdapterInfo, bool)],
) -> Option<usize> {
    let offset = n.checked_sub(1)?;
    let is_hw = |(info, usable): &(crate::AdapterInfo, bool)| {
        *usable && !super::is_software_info(info)
    };
    let has_vulkan_hw = adapters
        .iter()
        .any(|a| is_hw(a) && a.0.backend == crate::Backend::Vulkan);
    let in_pool = |a: &(crate::AdapterInfo, bool)| {
        is_hw(a) && (!has_vulkan_hw || a.0.backend == crate::Backend::Vulkan)
    };
    let compositor = compositor.filter(|pci| !pci.is_empty());
    let default_idx = if compositor.is_none() {
        crate::fallback::pick_best_adapter_filtered(
            crate::PowerPreference::LowPower,
            adapters,
            |info| {
                !super::is_software_info(info)
                    && (!has_vulkan_hw || info.backend == crate::Backend::Vulkan)
            },
        )
    } else {
        None
    };
    let excluded_pci = compositor
        .or_else(|| default_idx.map(|i| adapters[i].0.device_pci_bus_id.as_str()))
        .filter(|pci| !pci.is_empty());
    adapters
        .iter()
        .enumerate()
        .filter(|(i, a)| {
            if !in_pool(a) || default_idx == Some(*i) {
                return false;
            }
            excluded_pci.is_none_or(|pci| !crate::fallback::same_pci(pci, &a.0.device_pci_bus_id))
        })
        .nth(offset)
        .map(|(i, _)| i)
}

#[cfg(test)]
#[path = "dri_prime_tests.rs"]
mod tests;
