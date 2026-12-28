use std::sync::{Arc, Mutex};

use rune_core::diagnostic::{
    DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics,
};

use super::super::{AppSelector, Reason, is_auto_deferred_info, pick_with_compositor_policy};
use super::{
    CompositorDevice, CompositorPolicy, SelectorRejection, report_selector_rejection,
    resolve_feedback,
};
use crate::selector::AdapterSelector;
use crate::{AdapterInfo, Backend, DeviceType};

fn gpu(name: &str, device_type: DeviceType, pci: &str) -> AdapterInfo {
    AdapterInfo {
        name: name.into(),
        backend: Backend::Vulkan,
        device_pci_bus_id: pci.into(),
        ..AdapterInfo::new(device_type, Backend::Vulkan)
    }
}

fn dev(pci: Option<&str>, driver: &str) -> CompositorDevice {
    CompositorDevice {
        pci: pci.map(str::to_owned),
        driver: Some(driver.to_owned()),
    }
}

#[test]
fn resolve_feedback_v6_uses_first_sampling_as_main_and_dedups_drm_nodes() {
    // card0 (1) and renderD128 (2) share the Intel PCI address; renderD129 (3) is NVIDIA.
    let feedback = resolve_feedback(6, None, &[vec![1], vec![2], vec![3]], |raw| match raw {
        [1] => Some(dev(Some("0000:00:02.0"), "i915")),
        [2] => Some(dev(Some("0000:00:02.0"), "i915")),
        [3] => Some(dev(Some("0000:01:00.0"), "nvidia")),
        _ => None,
    });
    assert_eq!(feedback.dmabuf_version, Some(6));
    assert_eq!(feedback.main, Some(dev(Some("0000:00:02.0"), "i915")));
    assert_eq!(
        feedback.sampling_pci,
        vec!["0000:00:02.0".to_owned(), "0000:01:00.0".to_owned()]
    );
}

#[test]
fn resolve_feedback_v5_ignores_sampling_and_v6_handles_non_pci_soc() {
    let v5 = resolve_feedback(5, Some(&[1]), &[vec![2]], |raw| match raw {
        [1] => Some(dev(Some("0000:00:02.0"), "i915")),
        [2] => Some(dev(Some("0000:01:00.0"), "nvidia")),
        _ => None,
    });
    assert_eq!(v5.main, Some(dev(Some("0000:00:02.0"), "i915")));
    assert!(v5.sampling_pci.is_empty());

    let soc = resolve_feedback(6, None, &[vec![1]], |_| Some(dev(None, "panthor")));
    assert_eq!(soc.main, Some(dev(None, "panthor")));
    assert!(soc.sampling_pci.is_empty());
    assert!(soc.policy().allows_app_selection(""));
}

#[test]
fn app_selector_accepts_v6_sampling_gpu_and_rejects_unadvertised_or_v5_with_reason() {
    let igpu = gpu("Intel Iris Xe", DeviceType::IntegratedGpu, "0000:00:02.0");
    let dgpu = gpu("NVIDIA GeForce RTX 3060", DeviceType::DiscreteGpu, "0000:01:00.0");
    let egpu = gpu("AMD Radeon RX 7600", DeviceType::DiscreteGpu, "0000:04:00.0");
    let sw = gpu("llvmpipe", DeviceType::Cpu, "");
    let mk_enum = || {
        let list = vec![igpu.clone(), dgpu.clone(), egpu.clone(), sw.clone()];
        let infos = list.iter().map(|a| (a.clone(), true)).collect();
        (list, infos)
    };
    let defer_label = |a: &AdapterInfo| is_auto_deferred_info(a).then(|| a.name.clone());
    let pick_dgpu: AdapterSelector = Arc::new(|_| Some(1));
    let pick_egpu: AdapterSelector = Arc::new(|_| Some(2));
    let pick_sw: AdapterSelector = Arc::new(|_| Some(3));

    // linux-dmabuf v6 advertising both Intel and NVIDIA: app-selected NVIDIA is accepted.
    let v6_sampling = vec!["0000:00:02.0".to_owned(), "0000:01:00.0".to_owned()];
    let v6 = CompositorPolicy {
        main: Some("0000:00:02.0"),
        sampling: &v6_sampling,
        dmabuf_version: Some(6),
    };
    let (picked, reason, _, rejection) = pick_with_compositor_policy(
        None, None, AppSelector::Callback(&pick_dgpu), None, None, v6, Vec::new,
        true, true, true, mk_enum, |_| Err("selector wins".into()), defer_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason, rejection), ("NVIDIA GeForce RTX 3060", Reason::AppAdapter, None));

    // Without an app selector on v6 (including inactive DRI_PRIME=0), automatic selection stays on
    // the preferred (first sampling) compositor GPU.
    let (picked, reason, _, rejection) = pick_with_compositor_policy(
        None, Some("0"), AppSelector::None, None, None, v6, Vec::new,
        true, true, true, mk_enum, |_| Err("compositor wins".into()), defer_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason, rejection), ("Intel Iris Xe", Reason::Compositor, None));

    // linux-dmabuf v6: a third GPU not in any sampling tranche is rejected with a clear message.
    let (picked, reason, _, rejection) = pick_with_compositor_policy(
        None, None, AppSelector::Callback(&pick_egpu), None, None, v6, Vec::new,
        true, true, true, mk_enum, |_| Err("compositor wins".into()), defer_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), ("Intel Iris Xe", Reason::Compositor));
    let msg = rejection.expect("expected v6 rejection").format_fallback(&picked, reason);
    assert!(msg.contains("linux-dmabuf v6"), "{msg}");
    assert!(msg.contains("0000:04:00.0"), "{msg}");
    assert!(msg.contains("0000:00:02.0, 0000:01:00.0"), "{msg}");
    assert!(msg.contains("Intel Iris Xe") && msg.contains("the compositor's GPU"), "{msg}");

    // linux-dmabuf v5: app-selected NVIDIA is still rejected conservatively, with a clear reason.
    let v5 = CompositorPolicy {
        main: Some("0000:00:02.0"),
        sampling: &[],
        dmabuf_version: Some(5),
    };
    let (picked, reason, _, rejection) = pick_with_compositor_policy(
        None, None, AppSelector::Callback(&pick_dgpu), None, None, v5, Vec::new,
        true, true, true, mk_enum, |_| Err("compositor wins".into()), defer_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason), ("Intel Iris Xe", Reason::Compositor));
    let rej = rejection.expect("expected v5 rejection");
    assert!(matches!(rej, SelectorRejection::CompositorMismatch { dmabuf_version: Some(5), .. }));
    let msg = rej.format_fallback(&picked, reason);
    assert!(msg.contains("linux-dmabuf v5") && msg.contains("0000:00:02.0"), "{msg}");
    assert!(msg.contains("WGPU_ADAPTER_NAME"), "{msg}");
    assert!(msg.contains("Intel Iris Xe") && msg.contains("the compositor's GPU"), "{msg}");

    // WGPU_ADAPTER_NAME continues to bypass the compositor check on v5 with no rejection.
    let (picked, reason, _, rejection) = pick_with_compositor_policy(
        Some("RTX 3060"), None, AppSelector::Callback(&pick_dgpu), None, None, v5, Vec::new,
        true, true, true, mk_enum, |_| Err("env wins".into()), defer_label,
    ).unwrap();
    assert_eq!((picked.name.as_str(), reason, rejection), ("NVIDIA GeForce RTX 3060", Reason::EnvName, None));

    // Hardware-only rejection is also recorded when a selector picks a software adapter.
    let (_, _, _, rejection) = pick_with_compositor_policy(
        None, None, AppSelector::Callback(&pick_sw), None, None, CompositorPolicy::default(),
        Vec::new, true, true, true, mk_enum, |_| Ok(igpu.clone()), defer_label,
    ).unwrap();
    assert!(matches!(rejection, Some(SelectorRejection::HardwareOnly { index: 3, .. })));
}

#[test]
fn report_selector_rejection_emits_degraded_gpu_adapter_fallback_diagnostic() {
    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push(diag.clone());
        }
    });

    let msg = "app-selected GPU \"RTX 3060\" (index 1, 0000:01:00.0) rejected; using \"Intel Iris Xe\"";
    report_selector_rejection(msg);

    let list = seen.lock().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].subsystem(), DiagnosticSubsystem::Gpu);
    assert_eq!(list[0].severity(), DiagnosticSeverity::Degraded);
    assert_eq!(list[0].code(), DiagnosticCode::GpuAdapterFallback);
    assert_eq!(list[0].window(), None);
    assert_eq!(list[0].message(), msg);
}
