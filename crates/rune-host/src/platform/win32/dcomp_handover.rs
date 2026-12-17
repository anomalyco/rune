//! The DirectComposition target a window's GPU swap chain shows through once the CPU renderer
//! hands it over. Made uncommitted: DWM keeps composing the window's GDI redirection surface (the
//! CPU's frames) under a visual that has a swap chain and no frame yet, for as many refreshes as
//! the GPU takes. Committing after the GPU's first frame is presented and done makes DWM switch
//! to it within one composition. wgpu's own `VisualFromWndHandle` commits inside
//! `Surface::configure`, before anything is presented (an already visible window would show an
//! empty swap chain for a refresh); a surface on a caller's visual
//! (`SurfaceTargetUnsafe::CompositionVisual`) only sets the visual's content.
//!
//! `dcomp.dll` loads here, when the GPU is ready, not at launch.

#![allow(unsafe_code)]

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rune_gpu::win_com::{
    ComInterface, ComUnknown, DxWrapper, Guid, HResult, IDCompositionDevice, IDCompositionTarget,
    IDCompositionVisual,
};

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_generation() -> u64 {
    NEXT_GENERATION.fetch_add(1, Ordering::Relaxed)
}

#[doc(hidden)] pub struct Handover {
    /// The UI's visual, which the wgpu surface goes on.
    visual: IDCompositionVisual,
    /// The target's root: no content of its own; the UI's visual and, under it, any clip's layer.
    root: IDCompositionVisual,
    target: IDCompositionTarget,
    #[doc(hidden)] pub device: IDCompositionDevice,
    /// Which of the HWND's two documented DirectComposition target slots (`topmost = false` or
    /// `topmost = true`) `target` currently occupies.
    topmost: bool,
    /// Monotonic non-zero generation for this composition device/target pair.
    generation: u64,
    /// Latched once `CheckDeviceState` reports invalid or a commit fails, so an old-generation
    /// device/visual is never reused on recovery.
    invalidated: AtomicBool,
}

// SAFETY: DirectComposition objects can be used from any thread one at a time; a `Handover` is
// made on the GPU thread and then used only by the window's thread.
unsafe impl Send for Handover {}

impl Handover {
    /// A device, a target for `hwnd` below its child windows (`topmost = false`), and a root
    /// visual holding the UI's, uncommitted.
    #[doc(hidden)] pub fn new(hwnd: isize) -> Result<Handover, String> {
        Self::new_with_topmost(hwnd, false)
    }

    /// A device, a target for `hwnd` in either the non-topmost (`false`) or topmost (`true`)
    /// DirectComposition slot, and a root visual holding the UI's, uncommitted.
    #[doc(hidden)] pub fn new_with_topmost(hwnd: isize, topmost: bool) -> Result<Handover, String> {
        let device = create_device()?;
        // SAFETY: COM calls on objects made here, for a window of this process.
        unsafe {
            let target = device
                .CreateTargetForHwnd(hwnd as rune_win32::Win32::Foundation::HWND, topmost)
                .map_err(|e| target_err(topmost, e))?;
            let root = device.CreateVisual().map_err(|e| com_err("CreateVisual", e))?;
            let visual = device.CreateVisual().map_err(|e| com_err("CreateVisual", e))?;
            root.AddVisual(&visual, true, None).map_err(|e| com_err("AddVisual", e))?;
            target.SetRoot(Some(&root)).map_err(|e| com_err("SetRoot", e))?;
            Ok(Handover {
                device,
                target,
                root,
                visual,
                topmost,
                generation: next_generation(),
                invalidated: AtomicBool::new(false),
            })
        }
    }

    /// Moves this DirectComposition target between the HWND's non-topmost (`false`, default) and
    /// topmost (`true`) composition target slots so a `Windows.UI.Composition`
    /// `DesktopWindowTarget(isTopmost = false)` can composite host backdrop brushes underneath
    /// Rune's premultiplied UI swap chain.
    #[cfg(feature = "windows-system-material")]
    #[doc(hidden)] pub fn set_topmost(&mut self, hwnd: isize, topmost: bool) -> Result<(), String> {
        if self.topmost == topmost {
            return Ok(());
        }
        // SAFETY: COM calls on our device, visuals, and live HWND of this process. Creating the
        // replacement target in the opposite slot while the old slot is still bound succeeds when
        // the destination slot is free; detaching, attaching, committing, and dropping the old
        // target switches slots without a blank frame and frees the old slot for another target.
        unsafe {
            let next_target = self
                .device
                .CreateTargetForHwnd(hwnd as rune_win32::Win32::Foundation::HWND, topmost)
                .map_err(|e| target_err(topmost, e))?;
            self.target
                .SetRoot(None)
                .map_err(|e| com_err("SetRoot(None)", e))?;
            if let Err(err) = next_target.SetRoot(Some(&self.root)) {
                // Best-effort restore of the previous target root before returning the error.
                drop(self.target.SetRoot(Some(&self.root)));
                return Err(com_err("SetRoot(root)", err));
            }
            self.device
                .Commit()
                .map_err(|e| com_err("IDCompositionDevice::Commit", e))?;
            let old_target = std::mem::replace(&mut self.target, next_target);
            self.topmost = topmost;
            drop(old_target);
            Ok(())
        }
    }

    /// The visual a wgpu surface goes on (`SurfaceTargetUnsafe::CompositionVisual`).
    #[doc(hidden)] pub fn visual(&self) -> *mut std::ffi::c_void { self.visual.as_raw() }

    /// Raw `IDCompositionDevice*` pointer owning this handover's visuals.
    #[doc(hidden)] pub fn device_raw(&self) -> *mut std::ffi::c_void { self.device.as_raw() }

    /// Shared reference to the DirectComposition device owning this handover's visuals.
    #[doc(hidden)] pub fn device(&self) -> &IDCompositionDevice { &self.device }

    /// Monotonic generation identifying this DirectComposition device/target pair.
    #[doc(hidden)] pub fn generation(&self) -> u64 { self.generation }

    /// Which of the HWND's DirectComposition target slots (`topmost = false` or `topmost = true`)
    /// this handover currently occupies.
    #[doc(hidden)] pub fn topmost(&self) -> bool { self.topmost }

    /// Fast, zero-COM check for whether this handover has already been marked old-generation.
    #[doc(hidden)] pub fn is_invalidated(&self) -> bool { self.invalidated.load(Ordering::Acquire) }

    /// Marks this handover as old-generation state so the next recovery tears it down and
    /// reconstructs a fresh composition device/target instead of reusing its visual.
    #[doc(hidden)] pub fn invalidate(&self) { self.invalidated.store(true, Ordering::Release); }

    /// Queries `IDCompositionDevice::CheckDeviceState` to verify that this composition device and
    /// visual tree remain valid in the active DWM/RDP session. Latches `invalidated` on failure.
    #[doc(hidden)] pub fn is_device_valid(&self) -> bool {
        if self.invalidated.load(Ordering::Acquire) {
            return false;
        }
        // SAFETY: COM call on our live `IDCompositionDevice`.
        let valid = unsafe { self.device.CheckDeviceState() }.is_ok_and(|state| state);
        if !valid {
            self.invalidated.store(true, Ordering::Release);
        }
        valid
    }

    /// The visual's swap chain, with the frame it presented, replaces the window's own content
    /// at DWM's next composition.
    #[doc(hidden)] pub fn commit(&self) -> Result<(), String> {
        // SAFETY: a COM call on our device.
        unsafe { self.device.Commit() }.map_err(|e| {
            self.invalidate();
            com_err("IDCompositionDevice::Commit", e)
        })
    }

    /// A visual under the UI's that shows the DirectComposition surface `handle` (a playing clip's
    /// own layer, `video::windows::layer`), uncommitted.
    #[doc(hidden)] pub fn add_under(&self, handle: usize) -> Result<IDCompositionVisual, String> {
        // SAFETY: COM calls on our device and visuals; the handle is a live composition surface
        // handle its owner keeps open while the visual shows it.
        unsafe {
            let surface = self.device.CreateSurfaceFromHandle(handle as rune_win32::Win32::Foundation::HANDLE).map_err(|e| com_err("CreateSurfaceFromHandle", e))?;
            let visual = self.device.CreateVisual().map_err(|e| com_err("CreateVisual", e))?;
            visual.SetContent(&surface).map_err(|e| com_err("SetContent", e))?;
            self.root.AddVisual(&visual, false, Some(&self.visual)).map_err(|e| com_err("AddVisual", e))?;
            Ok(visual)
        }
    }

    /// Inserts `visual` into `self.root` directly beneath `reference_above` (or beneath the UI's
    /// swap-chain visual when `reference_above` is `None`), uncommitted.
    #[doc(hidden)] pub fn insert_under_visual(
        &self,
        visual: &IDCompositionVisual,
        reference_above: Option<&IDCompositionVisual>,
    ) -> Result<(), String> {
        let reference = reference_above.unwrap_or(&self.visual);
        // SAFETY: COM call on our live root and reference visuals from this device.
        unsafe { self.root.AddVisual(visual, false, Some(reference)) }
            .map_err(|e| com_err("AddVisual", e))
    }

    /// Takes a visual `add_under` made out of the tree, uncommitted.
    #[doc(hidden)] pub fn remove(&self, visual: &IDCompositionVisual) {
        // SAFETY: a COM call on our root visual.
        unsafe { self.root.RemoveVisual(visual) }.ok();
    }

    /// Commits, and returns once DWM has taken the commit: a frame presented after this shows
    /// over what it committed.
    #[doc(hidden)] pub fn commit_and_wait(&self) -> Result<(), String> {
        self.commit()?;
        // SAFETY: a COM call on our device.
        unsafe { self.device.WaitForCommitCompletion() }.map_err(|e| {
            self.invalidate();
            com_err("IDCompositionDevice::WaitForCommitCompletion", e)
        })
    }

    /// Detaches the root visual from the window's DirectComposition target and waits for DWM to
    /// take the commit, revealing the HWND's own redirection surface (used during opt-in
    /// synchronized drag resize).
    #[doc(hidden)] pub fn detach_root(&self) -> Result<(), String> {
        // SAFETY: `SetRoot(None)` is documented to detach the visual tree from `target`.
        unsafe { self.target.SetRoot(None) }.map_err(|e| com_err("SetRoot(None)", e))?;
        self.commit_and_wait()
    }

    /// Re-attaches the root visual to the window's DirectComposition target and waits for DWM to
    /// take the commit, restoring normal flip-model DirectComposition presentation.
    #[doc(hidden)] pub fn attach_root(&self) -> Result<(), String> {
        // SAFETY: `self.root` is a live visual created on `self.device`.
        unsafe { self.target.SetRoot(Some(&self.root)) }.map_err(|e| com_err("SetRoot(root)", e))?;
        self.commit_and_wait()
    }
}

/// `what` failed with `e`, as one message; outlined off the COM call paths.
#[cold]
#[inline(never)]
fn com_err(what: &str, e: HResult) -> String {
    format!("{what}: {e}")
}

#[cold]
#[inline(never)]
fn target_err(topmost: bool, e: HResult) -> String {
    format!("CreateTargetForHwnd(topmost={topmost}): {e}")
}

/// Runs the DirectComposition teardown sequence in order: clear visual content, remove child
/// visuals from the root, detach the root from the target, and commit to DWM. Each step is
/// best-effort so an error on one (such as a destroyed HWND or lost device) never skips later
/// cleanup steps.
#[doc(hidden)] pub fn teardown_with<E>(
    clear_content: impl FnOnce() -> Result<(), E>,
    remove_visuals: impl FnOnce() -> Result<(), E>,
    clear_root: impl FnOnce() -> Result<(), E>,
    commit: impl FnOnce() -> Result<(), E>,
) {
    clear_content().ok();
    remove_visuals().ok();
    clear_root().ok();
    commit().ok();
}

impl Drop for Handover {
    fn drop(&mut self) {
        // SAFETY: COM calls on live DirectComposition objects owned by this `Handover`.
        unsafe {
            teardown_with(
                || self.visual.SetContent(None::<&ComUnknown>),
                || self.root.RemoveAllVisuals(),
                || self.target.SetRoot(None),
                || self.device.Commit(),
            );
        }
    }
}

#[doc(hidden)] pub fn load_dll(name: &str) -> rune_win32::Win32::Foundation::HMODULE {
    super::load_system_dll(name)
}

type CreateDeviceFn =
    unsafe extern "system" fn(*mut std::ffi::c_void, *const Guid, *mut *mut std::ffi::c_void) -> HResult;

fn create_device_fn() -> Result<CreateDeviceFn, &'static str> {
    static CREATE_DEVICE: OnceLock<Result<CreateDeviceFn, &'static str>> = OnceLock::new();
    *CREATE_DEVICE.get_or_init(|| {
        // SAFETY: `dcomp.dll` stays loaded in the process-wide cache and
        // `DCompositionCreateDevice2` has the exact signature declared in `dcomp.h`.
        unsafe {
            let lib = load_dll("dcomp.dll");
            if lib.is_null() {
                return Err("dcomp.dll did not load");
            }
            let Some(create) = rune_win32::Win32::System::LibraryLoader::GetProcAddress(
                lib,
                c"DCompositionCreateDevice2".as_ptr().cast(),
            ) else {
                return Err("dcomp.dll has no DCompositionCreateDevice2");
            };
            Ok(std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateDeviceFn>(create))
        }
    })
}

/// `DCompositionCreateDevice2(NULL, ...)`, from `dcomp.dll` loaded once on demand rather than imported.
fn create_device() -> Result<IDCompositionDevice, String> {
    let create = create_device_fn()?;
    // SAFETY: `create` is the cached `DCompositionCreateDevice2` export; the pointer it writes is
    // an owned reference to the interface asked for.
    unsafe {
        let mut raw = std::ptr::null_mut();
        create(std::ptr::null_mut(), &IDCompositionDevice::IID, &mut raw)
            .ok()
            .map_err(|e| com_err("DCompositionCreateDevice2", e))?;
        if raw.is_null() {
            return Err("DCompositionCreateDevice2 returned null".into());
        }
        Ok(IDCompositionDevice::from_raw(raw))
    }
}
