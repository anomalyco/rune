use alloc::{string::String, sync::Arc, vec::Vec};

use parking_lot::RwLock;
use windows::Win32::{Foundation, Graphics::Dxgi};

use super::SurfaceTarget;
use crate::{
    auxil,
    dx12::{
        device_creation::DeviceFactory, shader_compilation::CompilerContainer, D3D12Lib, DCompLib,
    },
};

impl crate::Instance for super::Instance {
    type A = super::Api;

    unsafe fn init(desc: &crate::InstanceDescriptor<'_>) -> Result<Self, crate::InstanceError> {
        profiling::scope!("Init DX12 Backend");
        let lib_main = D3D12Lib::new().map_err(|e| {
            crate::InstanceError::with_source(String::from("failed to load d3d12.dll"), e)
        })?;

        // Create DeviceFactory first so we know which debug path to use
        let device_factory =
            DeviceFactory::new(&lib_main, desc.backend_options.dx12.agility_sdk.as_ref())?;

        device_factory.enable_debug_layer(&lib_main, desc.flags);

        let (lib_dxgi, factory) = auxil::dxgi::factory::create_factory(desc.flags)?;

        // Create IDXGIFactoryMedia
        let factory_media = lib_dxgi.create_factory_media().ok();

        let mut supports_allow_tearing = false;
        if let Some(factory5) = factory.as_factory5() {
            let mut allow_tearing = Foundation::FALSE;
            let hr = unsafe {
                factory5.CheckFeatureSupport(
                    Dxgi::DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                    <*mut _>::cast(&mut allow_tearing),
                    size_of_val(&allow_tearing) as u32,
                )
            };

            match hr {
                Err(err) => log::warn!("Unable to check for tearing support: {err}"),
                // Rune: respect the actual BOOL returned by CheckFeatureSupport instead of assuming true.
                Ok(()) => supports_allow_tearing = allow_tearing.as_bool(),
            }
        }

        // Initialize the shader compiler
        let compiler_container = match desc.backend_options.dx12.shader_compiler.clone() {
            wgt::Dx12Compiler::DynamicDxc { dxc_path } => {
                // Rune: fall back to FXC instead of aborting DX12 Instance::init when a shipped
                // or app-configured dxcompiler.dll fails to load or instantiate IDxcCompiler3
                // (corrupt/wrong-arch DLL, missing dependency, or incompatible DXC version).
                match CompilerContainer::new_dynamic_dxc(dxc_path.clone().into()) {
                    Ok(v) => v,
                    Err(e) => {
                        log::warn!(
                            "Failed to initialize dynamic DXC from {dxc_path:?} ({e}); falling back to FXC"
                        );
                        CompilerContainer::new_fxc().map_err(|fxc_err| {
                            crate::InstanceError::with_source(
                                String::from("Failed to load FXC"),
                                fxc_err,
                            )
                        })?
                    }
                }
            }
            wgt::Dx12Compiler::StaticDxc => CompilerContainer::new_static_dxc().map_err(|e| {
                crate::InstanceError::with_source(String::from("Failed to load static DXC"), e)
            })?,
            wgt::Dx12Compiler::Fxc => CompilerContainer::new_fxc().map_err(|e| {
                crate::InstanceError::with_source(String::from("Failed to load FXC"), e)
            })?,
            wgt::Dx12Compiler::Auto => {
                if cfg!(static_dxc) {
                    // Prefer static DXC if its compiled in
                    CompilerContainer::new_static_dxc().map_err(|e| {
                        crate::InstanceError::with_source(
                            String::from("Failed to load static DXC"),
                            e,
                        )
                    })?
                } else {
                    // Rune: fall back to FXC on any dynamic DXC load or instantiation error so a
                    // broken or incompatible dxcompiler.dll never aborts DX12 Instance::init.
                    match CompilerContainer::new_dynamic_dxc("dxcompiler.dll".into()) {
                        Ok(v) => v,
                        Err(e) => {
                            log::warn!(
                                "Failed to initialize dynamic DXC ({e}); falling back to FXC"
                            );
                            CompilerContainer::new_fxc().map_err(|fxc_err| {
                                crate::InstanceError::with_source(
                                    String::from("Failed to load FXC"),
                                    fxc_err,
                                )
                            })?
                        }
                    }
                }
            }
        };

        match compiler_container {
            CompilerContainer::DynamicDxc(..) => {
                log::debug!("Using dynamic DXC for shader compilation")
            }
            CompilerContainer::StaticDxc(..) => {
                log::debug!("Using static DXC for shader compilation")
            }
            CompilerContainer::Fxc(..) => {
                log::debug!("Using FXC for shader compilation")
            }
        }

        Ok(Self {
            // The call to create_factory will only succeed if we get a factory4, so this is safe.
            factory,
            factory_media,
            library: Arc::new(lib_main),
            device_factory: Arc::new(device_factory),
            dcomp_lib: Arc::new(DCompLib::new()),
            presentation_system: desc.backend_options.dx12.presentation_system,
            _lib_dxgi: lib_dxgi,
            supports_allow_tearing,
            flags: desc.flags,
            memory_budget_thresholds: desc.memory_budget_thresholds,
            compiler_container: Arc::new(compiler_container),
            options: desc.backend_options.dx12.clone(),
            telemetry: desc.telemetry,
        })
    }

    unsafe fn create_surface(
        &self,
        display_handle: raw_window_handle::RawDisplayHandle,
        window_handle: raw_window_handle::RawWindowHandle,
    ) -> Result<super::Surface, crate::InstanceError> {
        assert!(matches!(
            display_handle,
            raw_window_handle::RawDisplayHandle::Windows(_)
        ));
        match window_handle {
            raw_window_handle::RawWindowHandle::Win32(handle) => {
                // https://github.com/rust-windowing/raw-window-handle/issues/171
                let handle = Foundation::HWND(handle.hwnd.get() as *mut _);
                let target = match self.presentation_system {
                    wgt::Dx12SwapchainKind::DxgiFromHwnd => SurfaceTarget::WndHandle(handle),
                    wgt::Dx12SwapchainKind::DxgiFromVisual => SurfaceTarget::VisualFromWndHandle {
                        handle,
                        dcomp_state: Default::default(),
                    },
                };

                Ok(super::Surface {
                    factory: self.factory.clone(),
                    factory_media: self.factory_media.clone(),
                    target,
                    supports_allow_tearing: self.supports_allow_tearing,
                    swap_chain: RwLock::new(None),
                    options: self.options.clone(),
                    hdr_source: Some(auxil::dxgi::hdr::DxgiHdrSource::new(handle)),
                })
            }
            _ => Err(crate::InstanceError::new(format!(
                "window handle {window_handle:?} is not a Win32 handle"
            ))),
        }
    }

    unsafe fn enumerate_adapters(
        &self,
        _surface_hint: Option<&super::Surface>,
    ) -> Vec<crate::ExposedAdapter<super::Api>> {
        let adapters = auxil::dxgi::factory::enumerate_adapters(self.factory.clone());

        adapters
            .into_iter()
            .filter_map(|raw| {
                super::Adapter::expose(
                    raw,
                    &self.library,
                    &self.device_factory,
                    &self.dcomp_lib,
                    self.flags,
                    self.memory_budget_thresholds,
                    self.compiler_container.clone(),
                    self.options.clone(),
                    self.telemetry,
                )
            })
            .collect()
    }
}

impl super::Instance {
    /// Exposes one adapter the caller found through DXGI, as `enumerate_adapters` exposes each
    /// one it lists, without creating a device on any other adapter or loading another adapter's
    /// driver. `None` when the adapter is one `enumerate_adapters` skips or can't run D3D12.
    ///
    /// # Safety
    ///
    /// `adapter` must come from a DXGI factory in this process.
    pub unsafe fn expose_adapter(
        &self,
        adapter: &Dxgi::IDXGIAdapter1,
    ) -> Option<crate::ExposedAdapter<super::Api>> {
        use windows::core::Interface as _;
        let desc = unsafe { adapter.GetDesc1() }.ok()?;
        if unsafe {
            self.factory
                .EnumAdapterByLuid::<Dxgi::IDXGIAdapter>(desc.AdapterLuid)
        }
        .is_err()
        {
            log::warn!(
                "Skipping DXGI adapter LUID ({:#x}, {:#x}) absent from instance factory",
                desc.AdapterLuid.HighPart,
                desc.AdapterLuid.LowPart,
            );
            return None;
        }
        if !auxil::dxgi::factory::should_keep_adapter(adapter) {
            return None;
        }
        let raw = match adapter.cast::<Dxgi::IDXGIAdapter4>() {
            Ok(adapter4) => auxil::dxgi::factory::DxgiAdapter::Adapter4(adapter4),
            Err(_) => auxil::dxgi::factory::DxgiAdapter::Adapter3(adapter.cast().ok()?),
        };
        super::Adapter::expose(
            raw,
            &self.library,
            &self.device_factory,
            &self.dcomp_lib,
            self.flags,
            self.memory_budget_thresholds,
            self.compiler_container.clone(),
            self.options.clone(),
            self.telemetry,
        )
    }
}
