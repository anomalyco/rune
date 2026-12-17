//! Applies material lifecycle transitions and synchronizes the pooled backdrop visuals.

use rune_motion::NodeId;

use super::{
    ClipKind, Effect, EffectsPolicy, Event, MAX_NATIVE_MATERIALS_CAP, MaterialDraw, MaterialInputs,
    Mode, State, SystemMaterial, TintMode, VisualSpec, WindowsMaterialSeam, probe, step,
};
use crate::system_material::assign;

struct PooledSlot {
    id: usize,
    material: SystemMaterial,
    owner: Option<NodeId>,
    last_spec: Option<VisualSpec>,
}

/// Pure controller managing activation, per-frame visual syncing, slot pooling, teardown,
/// device-loss reset, and failure rollback behind [`WindowsMaterialSeam`].
#[doc(hidden)] pub struct Controller {
    mode: Mode,
    clip: ClipKind,
    tint: TintMode,
    #[doc(hidden)] pub state: State,
    host_availability: Option<probe::HostAvailability>,
    had_materials: bool,
    next_slot_id: usize,
    slots: Vec<PooledSlot>,
}

impl Controller {
    #[doc(hidden)] pub fn new(mode: Mode, clip: ClipKind, tint: TintMode) -> Self {
        Self {
            mode,
            clip,
            tint,
            state: State::Idle,
            host_availability: None,
            had_materials: false,
            next_slot_id: 0,
            slots: Vec::new(),
        }
    }

    #[doc(hidden)] pub fn mode(&self) -> Mode { self.mode }

    /// Whether elements should omit their fallback fill and cut shadow holes for native visuals.
    #[doc(hidden)] pub fn native(&self) -> bool { matches!(self.state, State::Active { .. }) }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn state(&self) -> State { self.state }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn host_availability(&self) -> Option<&probe::HostAvailability> { self.host_availability.as_ref() }

    /// Called after layout/paint (before render) to activate or tear down native backdrop visuals.
    ///
    /// Returns `true` when `native()` changed while material elements are mounted (`found == true`),
    /// signalling the host to rebuild the frame with the updated `native_materials` flag before
    /// rendering so neither activation nor deactivation flashes a wrong fill.
    #[doc(hidden)] pub fn update(
        &mut self,
        hwnd: Option<isize>,
        inputs: MaterialInputs,
        found: bool,
        seam: &mut impl WindowsMaterialSeam,
    ) -> bool {
        let was_active = self.native();
        self.had_materials = found;
        let effects = step(&mut self.state, Event::Frame { hwnd, inputs, found });
        let mut rebuild = false;
        for effect in effects {
            match effect {
                Effect::Activate { hwnd } => {
                    if self.host_availability.is_none() {
                        self.host_availability = Some(seam.probe_host());
                    }
                    if let Some(avail @ probe::HostAvailability::Unavailable { .. }) =
                        self.host_availability.as_ref()
                    {
                        let msg = format!(
                            "Windows system material unavailable ({}); using fallback fill",
                            avail.summary()
                        );
                        eprintln!("rune: {msg}");
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Surface,
                            rune_core::diagnostic::DiagnosticSeverity::Degraded,
                            rune_core::diagnostic::DiagnosticCode::SurfaceMaterialFallback,
                            None,
                            &msg,
                        );
                        let fail_effects = step(
                            &mut self.state,
                            Event::HostProbeUnavailable { found: was_active && found },
                        );
                        return fail_effects.into_iter().any(|e| e == Effect::RebuildFrame);
                    }
                    if let Err(err) = self.activate(hwnd, seam) {
                        let msg = format!("Windows system material activation failed: {err}");
                        eprintln!("rune: {msg}");
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Surface,
                            rune_core::diagnostic::DiagnosticSeverity::Degraded,
                            rune_core::diagnostic::DiagnosticCode::SurfaceMaterialFallback,
                            None,
                            &msg,
                        );
                        // Only request a fallback rebuild when we were previously active (switching
                        // HWNDs); a first-time failure from Idle already painted its fallback fill.
                        let fail_effects = step(
                            &mut self.state,
                            Event::ActivationFailed { hwnd, found: was_active && found },
                        );
                        return fail_effects.into_iter().any(|e| e == Effect::RebuildFrame);
                    }
                }
                Effect::Teardown { hwnd } => self.teardown_active(hwnd, seam),
                Effect::RebuildFrame => rebuild = true,
                Effect::RequestRedraw => {}
            }
        }
        rebuild
    }

    /// Handles an OS system-effects policy change event (Transparency effects, Energy/Battery
    /// Saver, `CompositionCapabilities`, High Contrast, or Remote Desktop) without polling.
    ///
    /// Returns `true` when the host must redraw (either an active material host just tore down to
    /// draw fallback fills, or effects came back while material elements are mounted).
    #[doc(hidden)] pub fn on_policy_changed(
        &mut self,
        policy: EffectsPolicy,
        seam: &mut impl WindowsMaterialSeam,
    ) -> bool {
        let effects = step(
            &mut self.state,
            Event::PolicyChanged { policy, had_materials: self.had_materials },
        );
        let mut redraw = false;
        for effect in effects {
            match effect {
                Effect::Teardown { hwnd } => self.teardown_active(hwnd, seam),
                Effect::RequestRedraw => redraw = true,
                Effect::Activate { .. } | Effect::RebuildFrame => {}
            }
        }
        redraw
    }

    /// Presents the swap chain first, then syncs pooled visuals to `draws` (physical pixels) and
    /// requests a composition commit (`Compositor::RequestCommitAsync`).
    ///
    /// Queuing `IDXGISwapChain::Present` before updating `SpriteVisual`s and calling
    /// `RequestCommitAsync` prevents DWM from committing frame N's backdrop ahead of frame N's
    /// swap-chain flip (which caused the blur to lean ~1 frame ahead during fast springs).
    ///
    /// Returns `true` if native materials remain active (or were already idle), or `false` if a
    /// COM/DWM error forced a rollback to fallback fills (caller should clear `native_materials`
    /// and schedule a redraw).
    #[doc(hidden)] pub fn present(
        &mut self,
        draws: &[MaterialDraw],
        dark: bool,
        seam: &mut impl WindowsMaterialSeam,
        present: impl FnOnce(),
    ) -> bool {
        present();
        let State::Active { hwnd } = self.state else {
            return true;
        };
        let draws = &draws[..draws.len().min(MAX_NATIVE_MATERIALS_CAP)];
        if draws.is_empty() {
            self.teardown(seam);
            return true;
        }
        let wanted: Vec<_> = draws.iter().map(|d| (d.material, d.id)).collect();
        let views: Vec<_> = self.slots.iter().map(|s| (s.material, s.owner)).collect();
        let assigned = assign(&views, &wanted);
        let mut taken = vec![false; self.slots.len()];
        let mut changed = false;

        for (draw, (at, &(material, id))) in draws.iter().zip(assigned.into_iter().zip(&wanted)) {
            let k = match at {
                Some(k) => k,
                None => {
                    let slot_id = self.next_slot_id;
                    self.next_slot_id += 1;
                    if let Err(err) = seam.create_visual(slot_id) {
                        self.rollback_and_latch(hwnd, &err, seam);
                        return false;
                    }
                    self.slots.push(PooledSlot {
                        id: slot_id,
                        material,
                        owner: None,
                        last_spec: None,
                    });
                    taken.push(false);
                    self.slots.len() - 1
                }
            };
            taken[k] = true;
            let slot = &mut self.slots[k];
            slot.owner = Some(id);
            let spec = VisualSpec::from_draw(*draw, self.clip, self.tint, dark);
            if slot.last_spec != Some(spec) {
                if let Err(err) = seam.update_visual(slot.id, spec) {
                    self.rollback_and_latch(hwnd, &err, seam);
                    return false;
                }
                slot.last_spec = Some(spec);
                changed = true;
            }
        }

        for (slot, was_taken) in self.slots.iter_mut().zip(taken) {
            if !was_taken && slot.last_spec.is_some() {
                if let Err(err) = seam.hide_visual(slot.id) {
                    self.rollback_and_latch(hwnd, &err, seam);
                    return false;
                }
                slot.last_spec = None;
                slot.owner = None;
                changed = true;
            }
        }

        // Keep at most one spare visual per material kind, matching macOS pooling bounds.
        let mut k = self.slots.len();
        while k > 0 {
            k -= 1;
            let is_spare = |s: &PooledSlot| s.last_spec.is_none();
            if is_spare(&self.slots[k])
                && self.slots[..k].iter().any(|s| is_spare(s) && s.material == self.slots[k].material)
            {
                let removed = self.slots.remove(k);
                seam.remove_visual(removed.id);
                changed = true;
            }
        }

        if changed && let Err(err) = seam.commit() {
            self.rollback_and_latch(hwnd, &err, seam);
            return false;
        }
        true
    }

    /// Cleanly tears down active visuals and restores `Handover` to `topmost = false` when a
    /// window or overlay closes.
    #[doc(hidden)] pub fn teardown(&mut self, seam: &mut impl WindowsMaterialSeam) {
        self.had_materials = false;
        for effect in step(&mut self.state, Event::Teardown) {
            if let Effect::Teardown { hwnd } = effect {
                self.teardown_active(hwnd, seam);
            }
        }
    }

    /// Tears down active visuals on GPU device loss and clears any failure latch so a recovered
    /// hardware GPU can re-evaluate eligibility cleanly (while a WARP fallback stays inactive).
    #[doc(hidden)] pub fn on_device_loss(&mut self, seam: &mut impl WindowsMaterialSeam) {
        self.had_materials = false;
        for effect in step(&mut self.state, Event::DeviceLoss) {
            if let Effect::Teardown { hwnd } = effect {
                self.teardown_active(hwnd, seam);
            }
        }
    }

    fn activate(&mut self, hwnd: isize, seam: &mut impl WindowsMaterialSeam) -> Result<(), String> {
        // 1. Move Rune's DirectComposition swap-chain target to topmost = true first, freeing the
        //    non-topmost slot on this HWND.
        if let Err(err) = seam.set_handover_topmost(hwnd, true) {
            self.state = State::Failed { hwnd };
            return Err(err);
        }
        // 2. Bind Windows.UI.Composition DesktopWindowTarget(isTopmost = false) underneath it.
        if let Err(err) = seam.create_target(hwnd) {
            seam.destroy_target();
            // Best-effort rollback on activation failure; primary error is returned below.
            seam.set_handover_topmost(hwnd, false).ok();
            self.state = State::Failed { hwnd };
            return Err(err);
        }
        // 3. Enable DWMWA_USE_HOSTBACKDROPBRUSH on this HWND.
        if let Err(err) = seam.set_host_backdrop_brush(hwnd, true) {
            seam.destroy_target();
            // Best-effort rollback on activation failure; primary error is returned below.
            seam.set_host_backdrop_brush(hwnd, false).ok();
            seam.set_handover_topmost(hwnd, false).ok();
            self.state = State::Failed { hwnd };
            return Err(err);
        }
        self.state = State::Active { hwnd };
        Ok(())
    }

    fn teardown_active(&mut self, hwnd: isize, seam: &mut impl WindowsMaterialSeam) {
        self.slots.clear();
        // Free the non-topmost DesktopWindowTarget slot first, then clear DWM attribute and move
        // Handover back into the default non-topmost slot (best-effort during close/device-loss).
        seam.destroy_target();
        seam.set_host_backdrop_brush(hwnd, false).ok();
        seam.set_handover_topmost(hwnd, false).ok();
    }

    fn rollback_and_latch(&mut self, hwnd: isize, err: &str, seam: &mut impl WindowsMaterialSeam) {
        let msg = format!("Windows system material failed; falling back to fill: {err}");
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::SurfaceMaterialFallback,
            None,
            &msg,
        );
        self.teardown_active(hwnd, seam);
        self.state = State::Failed { hwnd };
    }
}
