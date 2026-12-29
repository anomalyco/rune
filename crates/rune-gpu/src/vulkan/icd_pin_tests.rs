use std::ffi::CString;

use super::VulkanInstance;
use super::icd_pin::{
    MAX_TRACKED_ICDS, PIN_FLAGS, PROBE_FLAGS, collect_loaded_icd_candidates,
    is_vulkan_icd_candidate, pin_loaded_icd, pin_unseen_candidates, pinned_icds_snapshot,
    record_pinned_paths,
};
use super::vk_ffi as vk;
use crate::types::{DeviceDescriptor, InstanceFlags, PowerPreference};

#[test]
fn icd_candidate_filter_matches_known_icds_and_rejects_loader_and_unrelated_libs() {
    let accepted: &[&[u8]] = &[
        b"/usr/lib/x86_64-linux-gnu/libvulkan_lvp.so",
        b"/usr/lib/aarch64-linux-gnu/libvulkan_lvp.so.1",
        b"/nix/store/0000-mesa/lib/libvulkan_lvp.so",
        b"libvulkan_lvp.so",
        b"/usr/lib64/libvulkan_radeon.so",
        b"/usr/lib64/libvulkan_intel.so",
        b"/usr/lib64/libvulkan_intel_hasvk.so",
        b"/usr/lib64/libvulkan_nouveau.so",
        b"/usr/lib/aarch64-linux-gnu/libvulkan_freedreno.so",
        b"/usr/lib/aarch64-linux-gnu/libvulkan_broadcom.so",
        b"/usr/lib/aarch64-linux-gnu/libvulkan_panfrost.so",
        b"/usr/lib64/libvulkan_virtio.so",
        b"/usr/lib/libvk_swiftshader.so",
        b"/usr/lib/libvk_swiftshader.so.1.0",
        b"/usr/lib/x86_64-linux-gnu/amdvlk64.so",
        b"/usr/lib/i386-linux-gnu/amdvlk32.so",
        b"/usr/lib/x86_64-linux-gnu/libGLX_nvidia.so.0",
        b"/usr/lib/libGLX_nvidia.so.565.57.01",
    ];
    for &path in accepted {
        assert!(
            is_vulkan_icd_candidate(path),
            "expected ICD candidate match for {:?}",
            String::from_utf8_lossy(path),
        );
    }

    let rejected: &[&[u8]] = &[
        b"",
        b"/",
        b"/usr/lib/x86_64-linux-gnu/libvulkan.so",
        b"/usr/lib/x86_64-linux-gnu/libvulkan.so.1",
        b"/usr/lib/x86_64-linux-gnu/libvulkan.so.1.4.341",
        b"/usr/lib/libvulkan_.so",
        b"/usr/lib/libvulkan_lvp.so.",
        b"/usr/lib/libvulkan_lvp.so..1",
        b"/usr/lib/libvulkan_lvp.so.1.",
        b"/usr/lib/libvulkan_lvp.so.1..2",
        b"/usr/lib/libvulkan_lvp.so.json",
        b"/usr/share/vulkan/icd.d/lvp_icd.x86_64.json",
        b"/usr/lib/libVkLayer_khronos_validation.so",
        b"/usr/lib/libLLVM.so.20.1",
        b"/usr/lib/x86_64-linux-gnu/libc.so.6",
        b"/usr/lib/libvulkan_lvp.so/not_an_icd",
        b"/usr/lib/libvk_swiftshader_helper.so",
    ];
    for &path in rejected {
        assert!(
            !is_vulkan_icd_candidate(path),
            "expected non-ICD rejection for {:?}",
            String::from_utf8_lossy(path),
        );
    }
}

#[test]
fn pin_flags_never_load_new_objects_or_export_globals() {
    assert_eq!(PROBE_FLAGS & libc::RTLD_NOLOAD, libc::RTLD_NOLOAD);
    assert_eq!(PROBE_FLAGS & libc::RTLD_NODELETE, 0);
    assert_eq!(PROBE_FLAGS & libc::RTLD_GLOBAL, 0);

    assert_eq!(PIN_FLAGS & libc::RTLD_NOLOAD, libc::RTLD_NOLOAD);
    assert_eq!(PIN_FLAGS & libc::RTLD_NODELETE, libc::RTLD_NODELETE);
    assert_eq!(PIN_FLAGS & libc::RTLD_GLOBAL, 0);
}

#[test]
fn pin_unseen_candidates_deduplicates_and_skips_already_pinned() {
    let lvp = CString::new("/usr/lib/libvulkan_lvp.so").unwrap();
    let radv = CString::new("/usr/lib/libvulkan_radeon.so").unwrap();
    let helper = CString::new("/usr/lib/libvulkan_helper.so").unwrap();

    let already = vec![radv.clone()];
    let candidates = vec![
        radv.clone(),
        lvp.clone(),
        helper.clone(),
        lvp.clone(),
        helper.clone(),
    ];

    let mut probed = Vec::new();
    let newly_pinned = pin_unseen_candidates(candidates, &already, |path| {
        probed.push(path.to_owned());
        path == lvp.as_c_str()
    });

    assert_eq!(probed, vec![lvp.clone(), helper]);
    assert_eq!(newly_pinned, vec![lvp]);
}

#[test]
fn record_pinned_paths_deduplicates_and_enforces_cap() {
    let mut tracked = Vec::new();
    let first = CString::new("/usr/lib/libvulkan_lvp.so").unwrap();
    record_pinned_paths(&mut tracked, vec![first.clone(), first.clone()]);
    assert_eq!(tracked, vec![first]);

    let many: Vec<CString> = (0..MAX_TRACKED_ICDS + 10)
        .map(|i| CString::new(format!("/usr/lib/libvulkan_drv{i}.so")).unwrap())
        .collect();
    record_pinned_paths(&mut tracked, many);
    assert_eq!(tracked.len(), MAX_TRACKED_ICDS);
}

#[test]
fn pin_loaded_icd_rejects_unloaded_and_non_icd_libraries() {
    assert!(!pin_loaded_icd(c"lib__rune_nonexistent_vulkan_icd__.so"));
    assert!(!pin_loaded_icd(c"libc.so.6"));
}

#[test]
fn default_instance_keeps_loaded_icds_mapped_after_drop() {
    let mut observed_pinned = Vec::new();
    for _ in 0..4 {
        let Ok(instance) = VulkanInstance::new(InstanceFlags::empty()) else {
            return;
        };
        assert!(!instance.is_direct_driver_instance());
        for path in pinned_icds_snapshot() {
            if !observed_pinned.contains(&path) {
                observed_pinned.push(path);
            }
        }
        for candidate in collect_loaded_icd_candidates() {
            // SAFETY: `RTLD_NOLOAD` only probes an already-loaded candidate without loading code.
            let Some(probe) = (unsafe { vk::DynLib::open(&candidate, PROBE_FLAGS) }) else {
                continue;
            };
            // SAFETY: `probe` is a live `dlopen` handle and the symbol name is NUL-terminated.
            let is_icd = unsafe { probe.sym(c"vk_icdGetInstanceProcAddr") }.is_some();
            if is_icd {
                assert!(
                    observed_pinned.contains(&candidate),
                    "loaded Vulkan ICD {candidate:?} was not pinned by VulkanInstance::new",
                );
            }
        }
        if let Ok(Some(adapter)) = instance.request_adapter(PowerPreference::None, None) {
            if let Ok((device, queue)) = adapter.open(&DeviceDescriptor::default()) {
                drop(queue);
                drop(device);
            }
            drop(adapter);
        }
        drop(instance);
    }

    let still_loaded = collect_loaded_icd_candidates();
    for path in &observed_pinned {
        assert!(
            still_loaded.contains(path),
            "pinned Vulkan ICD {path:?} disappeared after vkDestroyInstance",
        );
        // SAFETY: `RTLD_NOLOAD` only checks whether `path` remains resident without loading it.
        let handle = unsafe { vk::DynLib::open(path, PROBE_FLAGS) };
        assert!(
            handle.is_some(),
            "pinned Vulkan ICD {path:?} could not be reopened with RTLD_NOLOAD after drop",
        );
    }
}
