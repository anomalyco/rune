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

use rune_win32::Win32::Foundation::{HMODULE, HWND};
use rune_win32::Win32::System::LibraryLoader::GetProcAddress;

use crate::win_com::{
    ComInterface, ComUnknown, DxWrapper, Guid, HResult, IDCompositionDevice, IDCompositionTarget,
    IDCompositionVisual, IDXGISwapChain3, hr_message, load_system_dll,
};

type DCompositionCreateDevice2Fn = unsafe extern "system" fn(
    rendering_device: *mut c_void,
    iid: *const Guid,
    dcomposition_device: *mut *mut c_void,
) -> HResult;

static DCOMP_CREATE_FN: OnceLock<Result<DCompositionCreateDevice2Fn, &'static str>> =
    OnceLock::new();

fn load_dcomp_create_fn() -> Result<DCompositionCreateDevice2Fn, &'static str> {
    *DCOMP_CREATE_FN.get_or_init(|| {
        let module: HMODULE = load_system_dll("dcomp.dll").ok_or("dcomp.dll missing in System32")?;
        // SAFETY: `module` is a process-lifetime System32 `HMODULE` and symbol name is NUL-terminated.
        let sym = unsafe { GetProcAddress(module, c"DCompositionCreateDevice2".as_ptr().cast()) }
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
                .map_err(|e| format!("IDCompositionVisual::SetContent: {}", hr_message(e)))?;
            self.device
                .Commit()
                .map_err(|e| format!("IDCompositionDevice::Commit: {}", hr_message(e)))?;
        }
        Ok(())
    }

    /// Detaches any swapchain content and root visual from the target and commits so DWM
    /// releases the composition target before drop (allowing subsequent GDI rendering on opaque `HWND`s).
    pub fn clear_content(&self) {
        // SAFETY: passing `None` detaches the current visual content and target root cleanly.
        unsafe {
            self.visual.SetContent(None::<&ComUnknown>).ok();
            self.target.SetRoot(None).ok();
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

fn plan_dcomp_step(
    bound_hwnd: Option<HWND>,
    failed: Option<&str>,
    event: DCompEvent,
) -> (bool, DCompEffect) {
    match (bound_hwnd, failed, event) {
        (Some(cur), _, DCompEvent::Bind { hwnd }) if cur == hwnd => (false, DCompEffect::ReuseBound),
        (_, Some(reason), DCompEvent::Bind { .. }) => (false, DCompEffect::Failed(reason.to_owned())),
        (_, _, DCompEvent::Bind { hwnd }) => (true, DCompEffect::Initialize { hwnd }),
        (_, _, DCompEvent::Reset) => (true, DCompEffect::Cleared),
    }
}

impl DCompState {
    /// Transitions `DCompState` and detaches any bound visual content before returning to `Cold`
    /// on `Reset` or when rebinding to a different `HWND`.
    pub fn step(&mut self, event: DCompEvent) -> DCompEffect {
        let (bound_hwnd, failed) = match &*self {
            Self::Bound(bound) => (Some(bound.hwnd), None),
            Self::Failed(reason) => (None, Some(reason.as_str())),
            Self::Cold => (None, None),
        };
        let (reset_to_cold, effect) = plan_dcomp_step(bound_hwnd, failed, event);
        if reset_to_cold {
            if let Self::Bound(bound) = self {
                bound.clear_content();
            }
            *self = Self::Cold;
        }
        effect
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
            .map_err(|e| format!("DCompositionCreateDevice2: {}", hr_message(e)))?;
    }
    if raw_device.is_null() {
        return Err("DCompositionCreateDevice2 returned null".into());
    }
    // SAFETY: `raw_device` is a freshly created, non-null `IDCompositionDevice` COM pointer.
    let device = unsafe { IDCompositionDevice::from_raw(raw_device) };
    // SAFETY: `hwnd` is a caller-validated window handle; `false` attaches behind child HWNDs.
    let target = unsafe { device.CreateTargetForHwnd(hwnd, false) }
        .map_err(|e| format!("IDCompositionDevice::CreateTargetForHwnd: {}", hr_message(e)))?;
    // SAFETY: creates a fresh `IDCompositionVisual` on the live `IDCompositionDevice`.
    let visual = unsafe { device.CreateVisual() }
        .map_err(|e| format!("IDCompositionDevice::CreateVisual: {}", hr_message(e)))?;
    // SAFETY: attaches `visual` as the root visual of `target`.
    unsafe { target.SetRoot(Some(&visual)) }
        .map_err(|e| format!("IDCompositionTarget::SetRoot: {}", hr_message(e)))?;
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
        let hwnd: HWND = ptr::without_provenance_mut(0x1234);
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

    #[test]
    fn dcomp_step_plan_detaches_on_hwnd_rebind_and_reset_only() {
        let hwnd1: HWND = ptr::without_provenance_mut(0x1234);
        let hwnd2: HWND = ptr::without_provenance_mut(0x5678);

        assert_eq!(
            plan_dcomp_step(None, None, DCompEvent::Bind { hwnd: hwnd1 }),
            (true, DCompEffect::Initialize { hwnd: hwnd1 })
        );
        assert_eq!(plan_dcomp_step(None, None, DCompEvent::Reset), (true, DCompEffect::Cleared));
        assert_eq!(
            plan_dcomp_step(Some(hwnd1), None, DCompEvent::Bind { hwnd: hwnd1 }),
            (false, DCompEffect::ReuseBound)
        );
        assert_eq!(
            plan_dcomp_step(Some(hwnd1), None, DCompEvent::Bind { hwnd: hwnd2 }),
            (true, DCompEffect::Initialize { hwnd: hwnd2 })
        );
        assert_eq!(
            plan_dcomp_step(Some(hwnd1), None, DCompEvent::Reset),
            (true, DCompEffect::Cleared)
        );
        assert_eq!(
            plan_dcomp_step(None, Some("boom"), DCompEvent::Bind { hwnd: hwnd2 }),
            (false, DCompEffect::Failed("boom".into()))
        );
        assert_eq!(
            plan_dcomp_step(None, Some("boom"), DCompEvent::Reset),
            (true, DCompEffect::Cleared)
        );

        let mut state = DCompState::Failed("boom".into());
        assert_eq!(
            state.step(DCompEvent::Bind { hwnd: hwnd2 }),
            DCompEffect::Failed("boom".into())
        );
        assert_eq!(state.step(DCompEvent::Reset), DCompEffect::Cleared);
        assert!(!state.is_bound());
        assert_eq!(
            state.step(DCompEvent::Bind { hwnd: hwnd2 }),
            DCompEffect::Initialize { hwnd: hwnd2 }
        );
    }
}