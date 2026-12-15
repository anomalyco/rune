//! Lazy System32-only DirectComposition (`dcomp.dll`) hosting for transparent, Mica, and
//! Acrylic Windows swapchains (`CreateSwapChainForComposition`).
//!
//! `dcomp.dll` is loaded exclusively from `System32` (`LOAD_LIBRARY_SEARCH_SYSTEM32`) on first
//! transparent surface configuration, paying zero DLL load or import-table cost for opaque
//! HWND surfaces and headless devices.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;

use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::core::{GUID, HRESULT, Interface, PCSTR};

use crate::d3d11_interop::load_system_dll;

type DCompositionCreateDevice2Fn = unsafe extern "system" fn(
    rendering_device: *mut c_void,
    iid: *const GUID,
    dcomposition_device: *mut *mut c_void,
) -> HRESULT;

static DCOMP_CREATE_FN: OnceLock<Result<DCompositionCreateDevice2Fn, &'static str>> =
    OnceLock::new();

fn load_dcomp_create_fn() -> Result<DCompositionCreateDevice2Fn, &'static str> {
    *DCOMP_CREATE_FN.get_or_init(|| {
        let module: HMODULE = load_system_dll("dcomp.dll").ok_or("dcomp.dll missing in System32")?;
        // SAFETY: `module` is a process-lifetime System32 `HMODULE` and symbol name is NUL-terminated.
        let sym = unsafe { GetProcAddress(module, PCSTR(c"DCompositionCreateDevice2".as_ptr().cast())) }
            .ok_or("DCompositionCreateDevice2 export missing")?;
        // SAFETY: `DCompositionCreateDevice2` matches `DCompositionCreateDevice2Fn` ABI.
        let func: DCompositionCreateDevice2Fn = unsafe { std::mem::transmute_copy(&sym) };
        Ok(func)
    })
}

/// Live DirectComposition objects bound to an `HWND`.
///
/// Field drop order releases visual and target before `IDCompositionDevice`.
pub struct DCompBound {
    pub visual: IDCompositionVisual,
    pub target: IDCompositionTarget,
    pub device: IDCompositionDevice,
    pub hwnd: HWND,
}

// SAFETY: DirectComposition COM pointers and `HWND` are synchronized by `Dx12Surface`'s mutex.
unsafe impl Send for DCompBound {}
// SAFETY: all calls into `DCompBound` occur under `Dx12Surface`'s mutex.
unsafe impl Sync for DCompBound {}

impl DCompBound {
    /// Attaches `swapchain` to this visual and commits the DirectComposition transaction.
    pub fn bind_swapchain(&self, swapchain: &IDXGISwapChain3) -> Result<(), String> {
        // SAFETY: `self.visual` and `swapchain` are live COM interfaces on the same process.
        unsafe {
            self.visual
                .SetContent(swapchain)
                .map_err(|e| format!("IDCompositionVisual::SetContent: {}", e.message()))?;
            self.device
                .Commit()
                .map_err(|e| format!("IDCompositionDevice::Commit: {}", e.message()))?;
        }
        Ok(())
    }

    /// Detaches any swapchain content from the visual and commits.
    pub fn clear_content(&self) {
        // SAFETY: passing `None` detaches the current visual content cleanly.
        unsafe {
            self.visual.SetContent(None).ok();
            self.device.Commit().ok();
        }
    }
}

/// Explicit state machine for lazy DirectComposition binding.
#[derive(Default)]
pub enum DCompState {
    /// `dcomp.dll` has not yet been requested for this surface.
    #[default]
    Cold,
    /// Bound to a live `IDCompositionDevice` / `IDCompositionTarget` / `IDCompositionVisual`.
    Bound(DCompBound),
    /// DirectComposition initialization failed with a diagnostic reason.
    Failed(String),
}

/// Events driving [`DCompState`].
pub enum DCompEvent {
    /// Initialize (or reuse) DirectComposition for `hwnd`.
    Bind { hwnd: HWND },
    /// Release any bound DirectComposition objects and return to `Cold`.
    Reset,
}

/// Side effect requested by [`DCompState::step`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DCompEffect {
    /// Already bound for this `HWND`; reuse existing visual/device.
    ReuseBound,
    /// Caller should initialize `dcomp.dll` and commit the resulting `DCompBound`.
    Initialize { hwnd: HWND },
    /// Binding previously failed or was rejected.
    Failed(String),
    /// State was reset cleanly.
    Cleared,
}

impl DCompState {
    /// Pure transition function separating state policy from COM FFI side effects.
    pub fn step(&mut self, event: DCompEvent) -> DCompEffect {
        match (&*self, event) {
            (Self::Bound(bound), DCompEvent::Bind { hwnd }) if bound.hwnd == hwnd => {
                DCompEffect::ReuseBound
            }
            (Self::Failed(reason), DCompEvent::Bind { .. }) => DCompEffect::Failed(reason.clone()),
            (_, DCompEvent::Bind { hwnd }) => {
                *self = Self::Cold;
                DCompEffect::Initialize { hwnd }
            }
            (_, DCompEvent::Reset) => {
                if let Self::Bound(bound) = self {
                    bound.clear_content();
                }
                *self = Self::Cold;
                DCompEffect::Cleared
            }
        }
    }

    /// Binds DirectComposition to `hwnd` lazily on demand, returning the active [`DCompBound`].
    pub fn get_or_bind(&mut self, hwnd: HWND) -> Result<&DCompBound, String> {
        match self.step(DCompEvent::Bind { hwnd }) {
            DCompEffect::ReuseBound => {}
            DCompEffect::Failed(reason) => return Err(reason),
            DCompEffect::Initialize { hwnd } => match init_dcomp(hwnd) {
                Ok(bound) => *self = Self::Bound(bound),
                Err(err) => {
                    *self = Self::Failed(err.clone());
                    return Err(err);
                }
            },
            DCompEffect::Cleared => unreachable!("Bind never produces Cleared"),
        }
        match self {
            Self::Bound(bound) => Ok(bound),
            Self::Failed(err) => Err(err.clone()),
            Self::Cold => Err("DirectComposition state unexpectedly cold".into()),
        }
    }

    /// Whether DirectComposition is currently bound.
    pub fn is_bound(&self) -> bool {
        matches!(self, Self::Bound(_))
    }
}

fn init_dcomp(hwnd: HWND) -> Result<DCompBound, String> {
    let create_fn = load_dcomp_create_fn().map_err(str::to_owned)?;
    let mut raw_device: *mut c_void = ptr::null_mut();
    // SAFETY: `create_fn` is `DCompositionCreateDevice2` from System32 `dcomp.dll`; null
    // rendering device creates a system-composited DComp device for D3D12 flip swapchains.
    unsafe {
        create_fn(ptr::null_mut(), &IDCompositionDevice::IID, &mut raw_device)
            .ok()
            .map_err(|e| format!("DCompositionCreateDevice2: {}", e.message()))?;
    }
    if raw_device.is_null() {
        return Err("DCompositionCreateDevice2 returned null".into());
    }
    // SAFETY: `raw_device` is a freshly created, non-null `IDCompositionDevice` COM pointer.
    let device = unsafe { IDCompositionDevice::from_raw(raw_device) };
    // SAFETY: `hwnd` is a caller-validated window handle; `false` attaches behind child HWNDs.
    let target = unsafe { device.CreateTargetForHwnd(hwnd, false) }
        .map_err(|e| format!("IDCompositionDevice::CreateTargetForHwnd: {}", e.message()))?;
    // SAFETY: creates a fresh `IDCompositionVisual` on the live `IDCompositionDevice`.
    let visual = unsafe { device.CreateVisual() }
        .map_err(|e| format!("IDCompositionDevice::CreateVisual: {}", e.message()))?;
    // SAFETY: attaches `visual` as the root visual of `target`.
    unsafe { target.SetRoot(&visual) }
        .map_err(|e| format!("IDCompositionTarget::SetRoot: {}", e.message()))?;
    Ok(DCompBound {
        visual,
        target,
        device,
        hwnd,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dcomp_state_transitions() {
        let mut state = DCompState::Cold;
        let hwnd = HWND(ptr::without_provenance_mut(0x1234));
        assert_eq!(
            state.step(DCompEvent::Bind { hwnd }),
            DCompEffect::Initialize { hwnd }
        );
        state = DCompState::Failed("boom".into());
        assert_eq!(
            state.step(DCompEvent::Bind { hwnd }),
            DCompEffect::Failed("boom".into())
        );
        assert_eq!(state.step(DCompEvent::Reset), DCompEffect::Cleared);
        assert_eq!(
            state.step(DCompEvent::Bind { hwnd }),
            DCompEffect::Initialize { hwnd }
        );
    }
}