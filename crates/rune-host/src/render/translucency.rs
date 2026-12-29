//! Picking a GPU that composites translucent pixels on a surface. Some surfaces are opaque only:
//! a Win32 Vulkan surface on AMD's integrated GPUs, and any DXGI swapchain made from an HWND. A
//! transparent window or overlay drawn there shows black where it should be clear. Rune makes
//! DX12 surfaces through DirectComposition (`Gpu::instance`), which composites alpha on every
//! GPU, and gives a translucent surface the lowest-power adapter that composites it.
//!
//! On Windows only that DirectComposition swapchain composites alpha. A Vulkan surface there is
//! a swapchain on the HWND, whatever alpha modes its driver reports: a transparent window,
//! which has no redirection bitmap, shows it black or not at all (Hex #499, #510, on hybrid
//! laptops whose integrated GPU's Vulkan driver claimed premultiplied alpha).

/// The alpha mode that composites translucent pixels on `surface` through `adapter`, if any.
#[doc(hidden)] pub fn mode(surface: &rune_gpu::Surface<'_>, adapter: &rune_gpu::Adapter) -> Option<rune_gpu::CompositeAlphaMode> {
    if cfg!(target_os = "windows") && adapter.get_info().backend != rune_gpu::Backend::Dx12 { return None; }
    mode_of(&surface.get_capabilities(adapter), adapter)
}

/// `mode`, for a surface whose capabilities through `adapter` (`caps`) the caller already asked
/// for: asking is a round of calls into the driver, and on Wayland into the compositor.
#[doc(hidden)] pub fn mode_of(caps: &rune_gpu::SurfaceCapabilities, adapter: &rune_gpu::Adapter) -> Option<rune_gpu::CompositeAlphaMode> {
    if cfg!(target_os = "windows") && adapter.get_info().backend != rune_gpu::Backend::Dx12 { return None; }
    [rune_gpu::CompositeAlphaMode::PreMultiplied, rune_gpu::CompositeAlphaMode::PostMultiplied, rune_gpu::CompositeAlphaMode::Inherit]
        .into_iter()
        .find(|mode| caps.alpha_modes.contains(mode))
}

/// Whether a device with `device_features` opened on an adapter advertising `adapter_features`
/// already enables every effective (experimental-filtered) feature in `wanted` that the adapter
/// supports.
#[doc(hidden)] pub fn device_serves_features(
    device_features: rune_gpu::Features,
    adapter_features: rune_gpu::Features,
    wanted: rune_gpu::Features,
) -> bool {
    let wanted = crate::gpu::experimental::filter(wanted);
    device_features.contains(wanted & adapter_features)
}

/// Whether `gpu` already enables every effective feature in `wanted` that its adapter supports and
/// its backend can serve `wanted`.
#[doc(hidden)] pub fn serves_features(gpu: &crate::render::Gpu, wanted: rune_gpu::Features) -> bool {
    let wanted = crate::gpu::experimental::filter(wanted);
    gpu.device.features().contains(wanted & gpu.adapter.features())
        && crate::gpu::backend::serves(&gpu.device, wanted)
}

/// Whether `gpu` can draw `surface` with `wanted`'s features its adapter supports, and, for a
/// `translucent` surface, composite translucent pixels on it.
#[doc(hidden)] pub fn serves(gpu: &crate::render::Gpu, surface: &rune_gpu::Surface<'_>, wanted: rune_gpu::Features, translucent: bool) -> bool {
    gpu.adapter.is_surface_supported(surface)
        && serves_features(gpu, wanted)
        && (!translucent || mode(surface, &gpu.adapter).is_some())
}

/// `pick`'s adapter when it composites translucent pixels on `surface`; otherwise the adapter
/// on `instance` that does on the compositor's GPU (`gpu_pick`), then the lowest-power one that
/// does, or `pick`'s adapter when none can. When the compositor named its GPU, adapters on
/// others are never candidates, however their drivers answer: on GNOME with an NVIDIA card, whose
/// XWayland surfaces are opaque only, RADV and lavapipe claim premultiplied alpha for an overlay's
/// XWayland window but can't make its swapchain (hex#979, #982). It draws opaque there instead.
/// A software adapter never replaces a hardware one: on X11 with NVIDIA, whose surfaces are
/// opaque only, lavapipe claims premultiplied alpha, but its swapchain sends DRI3 requests
/// NVIDIA's Xorg refuses, and the X error lands in whichever window is next (hex#1216). The
/// hardware adapter draws opaque there, and an X compositor still blends its ARGB window.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn prefer(instance: &rune_gpu::Instance, surface: &rune_gpu::Surface<'_>, pick: &crate::gpu::pick::Pick) -> rune_gpu::Adapter {
    if mode(surface, &pick.adapter).is_some() {
        return pick.adapter.clone();
    }
    // `get_info()` clones the adapter's name and driver strings: read the picked one's once, and
    // each candidate's once (rank computed alongside the filter), not per comparison of a sort.
    let picked_type = pick.adapter.get_info().device_type;
    // `min_by_key` keeps the first of equal ranks, as the stable sort's first element did.
    rune_core::task::block_on(instance.enumerate_adapters(enumerate_backends()))
        .into_iter()
        .filter_map(|candidate| {
            let info = candidate.get_info();
            let able = pick.shows(&info)
                && takes_over(picked_type, info.device_type)
                && candidate.is_surface_supported(surface)
                && mode(surface, &candidate).is_some();
            able.then(|| {
                let rank = (
                    !pick.on_compositor_device(&info),
                    crate::gpu::fallback::backend_rank(info.backend),
                    crate::gpu::pick::power_rank(info.device_type),
                );
                (rank, candidate)
            })
        })
        .min_by_key(|(rank, _)| *rank)
        .map_or_else(|| pick.adapter.clone(), |(_, candidate)| candidate)
}

/// Backends [`prefer`] enumerates when searching for a translucent-capable adapter: DX12 alone
/// on Windows (the only backend that composites DirectComposition alpha), all backends elsewhere.
#[cfg(not(target_arch = "wasm32"))]
const fn enumerate_backends() -> rune_gpu::Backends {
    crate::render::Gpu::default_backends()
}

/// Whether an adapter of type `candidate` may draw a translucent surface in place of `pick`'s:
/// any but a software adapter, which may only stand in for another.
#[cfg(not(target_arch = "wasm32"))]
fn takes_over(pick: rune_gpu::DeviceType, candidate: rune_gpu::DeviceType) -> bool {
    candidate != rune_gpu::DeviceType::Cpu || pick == rune_gpu::DeviceType::Cpu
}

#[cfg(test)]
mod tests {
    /// lavapipe never takes a translucent overlay from a hardware adapter (hex#1216), but a
    /// hardware adapter may still take one from software, and GPUs from each other.
    #[test]
    fn software_never_takes_over_from_hardware() {
        use super::takes_over;
        use rune_gpu::DeviceType::*;
        for hardware in [DiscreteGpu, IntegratedGpu, VirtualGpu, Other] {
            assert!(!takes_over(hardware, Cpu), "{hardware:?}");
            assert!(takes_over(Cpu, hardware), "{hardware:?}");
        }
        assert!(takes_over(DiscreteGpu, IntegratedGpu));
        assert!(takes_over(Cpu, Cpu));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn prefer_enumerates_only_default_backends() {
        let backends = super::enumerate_backends();
        assert_eq!(backends, crate::render::Gpu::default_backends());
        #[cfg(target_os = "windows")]
        {
            assert_eq!(backends, rune_gpu::Backends::DX12);
            assert!(!backends.contains(rune_gpu::Backends::VULKAN));
            assert!(!backends.contains(rune_gpu::Backends::GL));
        }
        #[cfg(not(target_os = "windows"))]
        assert_eq!(backends, rune_gpu::Backends::all());
    }

    #[test]
    fn device_serves_features_checks_only_adapter_supported_wanted_bits() {
        use super::device_serves_features;
        use rune_gpu::Features;

        let adapter_with_imm = Features::IMMEDIATES | Features::TIMESTAMP_QUERY;
        // Cached device opened with empty features must not serve a compositor wanting IMMEDIATES
        // when the adapter advertises it.
        assert!(!device_serves_features(Features::empty(), adapter_with_imm, Features::IMMEDIATES));
        // Once enabled on the device, it serves both IMMEDIATES and empty requests.
        assert!(device_serves_features(Features::IMMEDIATES, adapter_with_imm, Features::IMMEDIATES));
        assert!(device_serves_features(Features::IMMEDIATES, adapter_with_imm, Features::empty()));
        // A feature the adapter does not advertise cannot be gained by recreating the device.
        assert!(device_serves_features(Features::empty(), Features::TIMESTAMP_QUERY, Features::IMMEDIATES));
    }

    #[test]
    fn erased_window_specs_preserve_compositor_features() {
        use crate::compose::{Compositor, Frame};
        use crate::{App, AppSpec, Cx, El, SharedWindowSpec, WindowSpec};

        struct Wants(rune_gpu::Features);
        impl Compositor<()> for Wants {
            fn features(&self) -> rune_gpu::Features { self.0 }
            fn render(&mut self, f: &mut Frame<'_, ()>) { f.draw_ui(); }
        }
        fn view(_: &(), _: &mut Cx<()>) -> El { crate::el::el() }

        let plain: crate::AnyWindowSpec =
            WindowSpec::new("plain", AppSpec::new("Plain", (320.0, 240.0), || (), view)).into();
        assert_eq!(plain.compositor_features(), rune_gpu::Features::empty());

        let app = App::new(AppSpec::new("Imm", (320.0, 240.0), || (), view))
            .compositor(Wants(rune_gpu::Features::IMMEDIATES));
        let with_imm: crate::AnyWindowSpec = WindowSpec::from_app("imm", app).into();
        assert_eq!(with_imm.compositor_features(), rune_gpu::Features::IMMEDIATES);

        let shared_spec = SharedWindowSpec::new("shared", "Shared", (320.0, 240.0), view)
            .compositor(Wants(rune_gpu::Features::POLYGON_MODE_LINE));
        assert_eq!(
            shared_spec.compositor.as_ref().map(|c| c.features()),
            Some(rune_gpu::Features::POLYGON_MODE_LINE),
        );
    }
}
