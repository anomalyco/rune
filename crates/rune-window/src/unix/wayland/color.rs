//! Wayland `wp_color_management_v1` capability tracking, per-surface preferred luminance feedback,
//! and parametric extended-sRGB image-description tagging.
//!
//! Only one `wp_color_management_surface_v1` may exist per `wl_surface`, whereas multiple
//! `wp_color_management_surface_feedback_v1` objects are permitted. Feedback attaches for every
//! window once `wp_color_manager_v1.done` arrives so `edr_headroom` works on both SDR and
//! `wide_color` windows; `wp_color_management_surface_v1` is claimed strictly when the host has
//! configured a `VK_COLOR_SPACE_PASS_THROUGH_EXT` swapchain and released before returning to
//! driver-tagged swapchains.

use std::sync::{Arc, Mutex, PoisonError};

use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::wp::color_management::v1::client::{
    wp_color_management_surface_feedback_v1::{self, WpColorManagementSurfaceFeedbackV1},
    wp_color_management_surface_v1::{self, WpColorManagementSurfaceV1},
    wp_color_manager_v1::{
        self, Feature, Primaries, RenderIntent, TransferFunction, WpColorManagerV1,
    },
    wp_image_description_creator_params_v1::{self, WpImageDescriptionCreatorParamsV1},
    wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
    wp_image_description_v1::{self, WpImageDescriptionV1},
};
use rune_wayland::{Connection, Dispatch, QueueHandle, WEnum};

use crate::platform::wayland_color::{WaylandColorLuminance, WaylandSurfaceTransfer};
use crate::window::WindowId;

use super::WaylandWindow;
use super::state::{WaylandState, WindowObjectData};

/// ITU-R BT.2408 SDR reference white (cd/m²) used before the compositor reports a surface's
/// preferred luminance.
pub(crate) const DEFAULT_SDR_REFERENCE_WHITE_NITS: u32 = 203;

const INTENT_PERCEPTUAL: u8 = 1 << 0;
const INTENT_RELATIVE: u8 = 1 << 1;
const INTENT_SATURATION: u8 = 1 << 2;
const INTENT_ABSOLUTE: u8 = 1 << 3;
const INTENT_RELATIVE_BPC: u8 = 1 << 4;

/// Capabilities advertised by `wp_color_manager_v1` prior to `done`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ColorCapabilities {
    pub(crate) done: bool,
    pub(crate) parametric: bool,
    pub(crate) set_luminances: bool,
    pub(crate) set_mastering_display_primaries: bool,
    pub(crate) extended_target_volume: bool,
    pub(crate) primaries_srgb: bool,
    pub(crate) tf_ext_linear: bool,
    pub(crate) tf_ext_srgb: bool,
    pub(crate) intents: u8,
}

impl ColorCapabilities {
    pub(crate) fn record_intent(&mut self, intent: RenderIntent) {
        self.intents |= match intent {
            RenderIntent::Perceptual => INTENT_PERCEPTUAL,
            RenderIntent::Relative => INTENT_RELATIVE,
            RenderIntent::Saturation => INTENT_SATURATION,
            RenderIntent::Absolute => INTENT_ABSOLUTE,
            RenderIntent::RelativeBpc => INTENT_RELATIVE_BPC,
            _ => 0,
        };
    }

    pub(crate) fn record_feature(&mut self, feature: Feature) {
        match feature {
            Feature::Parametric => self.parametric = true,
            Feature::SetLuminances => self.set_luminances = true,
            Feature::SetMasteringDisplayPrimaries => self.set_mastering_display_primaries = true,
            Feature::ExtendedTargetVolume => self.extended_target_volume = true,
            _ => {}
        }
    }

    pub(crate) fn record_tf(&mut self, tf: TransferFunction) {
        match tf {
            TransferFunction::ExtLinear => self.tf_ext_linear = true,
            TransferFunction::ExtSrgb => self.tf_ext_srgb = true,
            _ => {}
        }
    }

    pub(crate) fn record_primaries(&mut self, primaries: Primaries) {
        if primaries == Primaries::Srgb {
            self.primaries_srgb = true;
        }
    }

    /// Selects the preferred compositor-advertised rendering intent.
    #[must_use]
    pub(crate) const fn preferred_intent(self) -> Option<RenderIntent> {
        if self.intents & INTENT_PERCEPTUAL != 0 {
            Some(RenderIntent::Perceptual)
        } else if self.intents & INTENT_RELATIVE_BPC != 0 {
            Some(RenderIntent::RelativeBpc)
        } else if self.intents & INTENT_RELATIVE != 0 {
            Some(RenderIntent::Relative)
        } else if self.intents & INTENT_ABSOLUTE != 0 {
            Some(RenderIntent::Absolute)
        } else if self.intents & INTENT_SATURATION != 0 {
            Some(RenderIntent::Saturation)
        } else {
            None
        }
    }

    /// Whether the compositor can build a parametric sRGB image description with explicit
    /// luminances for `transfer`.
    #[must_use]
    pub(crate) const fn supports_transfer(self, transfer: WaylandSurfaceTransfer) -> bool {
        let has_tf = match transfer {
            WaylandSurfaceTransfer::ExtendedLinear => self.tf_ext_linear,
            WaylandSurfaceTransfer::ExtendedSrgb => self.tf_ext_srgb,
        };
        self.done
            && self.parametric
            && self.set_luminances
            && self.primaries_srgb
            && has_tf
            && self.preferred_intent().is_some()
    }

    /// Whether `set_mastering_luminance` may exceed the primary color volume's `max_lum`.
    #[must_use]
    pub(crate) const fn supports_extended_mastering_luminance(self) -> bool {
        self.set_mastering_display_primaries && self.extended_target_volume
    }
}

/// Shared `wp_color_manager_v1` global handle and capabilities.
///
/// Lock order: strict leaf lock — never acquire a `WaylandWindowState` mutex while holding this.
#[derive(Default)]
pub(crate) struct ColorManagerShared {
    manager: Option<(u32, WpColorManagerV1)>,
    caps: ColorCapabilities,
}

impl ColorManagerShared {
    pub(crate) fn bind(&mut self, global_name: u32, manager: WpColorManagerV1) {
        if let Some((_, old)) = self.manager.replace((global_name, manager)) {
            old.destroy();
        }
        self.caps = ColorCapabilities::default();
    }

    pub(crate) fn remove_if_matching(&mut self, global_name: u32) -> bool {
        if self.manager.as_ref().is_some_and(|(name, _)| *name == global_name) {
            if let Some((_, mgr)) = self.manager.take() {
                mgr.destroy();
            }
            self.caps = ColorCapabilities::default();
            true
        } else {
            false
        }
    }

    fn snapshot(&self) -> (Option<WpColorManagerV1>, ColorCapabilities) {
        (self.manager.as_ref().map(|(_, m)| m.clone()), self.caps)
    }
}

fn snapshot_shared(
    shared: &Arc<Mutex<ColorManagerShared>>,
) -> (Option<WpColorManagerV1>, ColorCapabilities) {
    shared.lock().unwrap_or_else(PoisonError::into_inner).snapshot()
}

/// In-flight `wp_image_description_info_v1` luminance fields staged until `done`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StagedColorInfo {
    /// `(min_lum_x10000, max_lum_nits, reference_lum_nits)` from `luminances`.
    pub(crate) luminances: Option<(u32, u32, u32)>,
    /// `(min_lum_x10000, max_lum_nits)` from `target_luminance`.
    pub(crate) target_luminance: Option<(u32, u32)>,
}

impl StagedColorInfo {
    /// Resolves staged events into a validated [`WaylandColorLuminance`].
    ///
    /// Prefers `target_luminance` for the display's actual peak luminance because PQ preferred
    /// descriptions advertise a `10_000` cd/m² primary container in `luminances.max_lum` and the
    /// panel's peak in `target_luminance.max_lum`.
    #[must_use]
    pub(crate) const fn resolve_luminance(self) -> Option<WaylandColorLuminance> {
        let Some((min_lum, max_lum, reference_lum)) = self.luminances else {
            return None;
        };
        if reference_lum == 0 {
            return None;
        }
        let (eff_min, peak_nits) = match self.target_luminance {
            Some((tmin, tmax)) if tmax > 0 => (tmin, tmax),
            _ => (min_lum, max_lum),
        };
        if peak_nits == 0 {
            return None;
        }
        Some(WaylandColorLuminance {
            min_lum_x10000: eff_min,
            peak_nits,
            reference_white_nits: reference_lum,
        })
    }
}

/// Parameters uniquely identifying a parametric image description attached to a `wide_color`
/// surface (`0.0` = 0 cd/m², `1.0` = `reference_white_nits`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SurfaceColorSpec {
    pub(crate) transfer: WaylandSurfaceTransfer,
    pub(crate) reference_white_nits: u32,
    pub(crate) mastering_peak_nits: Option<u32>,
    pub(crate) intent: RenderIntent,
}

impl SurfaceColorSpec {
    #[must_use]
    pub(crate) fn from_state(
        caps: ColorCapabilities,
        transfer: WaylandSurfaceTransfer,
        luminance: Option<WaylandColorLuminance>,
        allow_mastering: bool,
    ) -> Option<Self> {
        if !caps.supports_transfer(transfer) {
            return None;
        }
        let intent = caps.preferred_intent()?;
        let reference_white_nits = luminance
            .map_or(DEFAULT_SDR_REFERENCE_WHITE_NITS, |l| l.reference_white_nits)
            .max(1);
        let mastering_peak_nits = if allow_mastering && caps.supports_extended_mastering_luminance()
        {
            luminance.and_then(|l| (l.peak_nits > reference_white_nits).then_some(l.peak_nits))
        } else {
            None
        };
        Some(Self { transfer, reference_white_nits, mastering_peak_nits, intent })
    }
}

/// User data attached to `wp_image_description_v1` proxies.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ImageDescData {
    Preferred { window_id: WindowId, seq: u64 },
    Surface { window_id: WindowId, seq: u64 },
}

/// User data attached to `wp_image_description_info_v1` proxies.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ImageInfoData {
    pub(crate) window_id: WindowId,
    pub(crate) seq: u64,
}

/// Per-window `wp_color_management_v1` state stored inside `WaylandWindowState`.
pub(crate) struct WindowColorState {
    shared: Arc<Mutex<ColorManagerShared>>,
    window_id: WindowId,
    feedback: Option<WpColorManagementSurfaceFeedbackV1>,
    pending_preferred_desc: Option<(u64, WpImageDescriptionV1)>,
    pending_preferred_info: Option<(u64, StagedColorInfo)>,
    last_preferred_identity: Option<u32>,
    luminance: Option<WaylandColorLuminance>,
    surface: Option<WpColorManagementSurfaceV1>,
    desired_transfer: Option<WaylandSurfaceTransfer>,
    applied_spec: Option<SurfaceColorSpec>,
    pending_surface_desc: Option<(u64, SurfaceColorSpec, WpImageDescriptionV1)>,
    next_seq: u64,
    generation: u64,
    pending_commit: bool,
}

impl WindowColorState {
    pub(crate) fn new(
        shared: Arc<Mutex<ColorManagerShared>>,
        window_id: WindowId,
        wl_surface: &WlSurface,
        qh: &QueueHandle<WaylandState>,
    ) -> Self {
        let mut this = Self {
            shared,
            window_id,
            feedback: None,
            pending_preferred_desc: None,
            pending_preferred_info: None,
            last_preferred_identity: None,
            luminance: None,
            surface: None,
            desired_transfer: None,
            applied_spec: None,
            pending_surface_desc: None,
            next_seq: 1,
            generation: 0,
            pending_commit: false,
        };
        let (manager, caps) = snapshot_shared(&this.shared);
        if let Some(mgr) = manager
            && caps.done
        {
            this.attach_feedback(&mgr, caps, wl_surface, qh);
        }
        this
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        seq
    }

    fn attach_feedback(
        &mut self,
        manager: &WpColorManagerV1,
        caps: ColorCapabilities,
        wl_surface: &WlSurface,
        qh: &QueueHandle<WaylandState>,
    ) {
        if self.feedback.is_some() || !caps.done {
            return;
        }
        let fb = manager.get_surface_feedback(wl_surface, qh, WindowObjectData(self.window_id));
        self.feedback = Some(fb);
        self.request_preferred(caps, qh);
    }

    fn request_preferred(&mut self, caps: ColorCapabilities, qh: &QueueHandle<WaylandState>) {
        let Some(fb) = self.feedback.as_ref().cloned() else {
            return;
        };
        if let Some((_, old)) = self.pending_preferred_desc.take() {
            old.destroy();
        }
        let seq = self.alloc_seq();
        let udata = ImageDescData::Preferred { window_id: self.window_id, seq };
        let desc = if caps.parametric {
            fb.get_preferred_parametric(qh, udata)
        } else {
            fb.get_preferred(qh, udata)
        };
        self.pending_preferred_desc = Some((seq, desc));
    }

    fn request_surface_description(
        &mut self,
        manager: &WpColorManagerV1,
        qh: &QueueHandle<WaylandState>,
        caps: ColorCapabilities,
        transfer: WaylandSurfaceTransfer,
        allow_mastering: bool,
    ) {
        if self.surface.is_none() {
            return;
        }
        let Some(spec) =
            SurfaceColorSpec::from_state(caps, transfer, self.luminance, allow_mastering)
        else {
            return;
        };
        if self.pending_surface_desc.as_ref().is_some_and(|(_, s, _)| *s == spec) {
            return;
        }
        if self.pending_surface_desc.is_none() && self.applied_spec == Some(spec) {
            return;
        }
        if let Some((_, _, old)) = self.pending_surface_desc.take() {
            old.destroy();
        }
        let creator = manager.create_parametric_creator(qh, ());
        creator.set_primaries_named(Primaries::Srgb);
        let tf = match spec.transfer {
            WaylandSurfaceTransfer::ExtendedLinear => TransferFunction::ExtLinear,
            WaylandSurfaceTransfer::ExtendedSrgb => TransferFunction::ExtSrgb,
        };
        creator.set_tf_named(tf);
        // Anchor nominal `0.0` at 0 cd/m² and `1.0` at the display's SDR reference white.
        creator.set_luminances(0, spec.reference_white_nits, spec.reference_white_nits);
        if let Some(peak) = spec.mastering_peak_nits {
            creator.set_mastering_luminance(0, peak);
        }
        let seq = self.alloc_seq();
        // `create` is a destructor request; `rune-wayland` destroys `creator` after marshaling.
        let desc = creator.create(qh, ImageDescData::Surface { window_id: self.window_id, seq });
        self.pending_surface_desc = Some((seq, spec, desc));
    }

    fn set_transfer(
        &mut self,
        transfer: Option<WaylandSurfaceTransfer>,
        wl_surface: &WlSurface,
        qh: &QueueHandle<WaylandState>,
        conn: &Connection,
    ) -> bool {
        let Some(tf) = transfer else {
            self.desired_transfer = None;
            self.applied_spec = None;
            self.pending_commit = false;
            let mut destroyed = false;
            if let Some((_, _, desc)) = self.pending_surface_desc.take() {
                desc.destroy();
                destroyed = true;
            }
            if let Some(surf) = self.surface.take() {
                surf.destroy();
                destroyed = true;
            }
            if destroyed {
                conn.flush().ok();
            }
            return true;
        };
        let (manager, caps) = snapshot_shared(&self.shared);
        let Some(manager) = manager else {
            return false;
        };
        if !caps.supports_transfer(tf) {
            return false;
        }
        self.desired_transfer = Some(tf);
        if self.surface.is_none() {
            self.surface = Some(manager.get_surface(wl_surface, qh, ()));
        }
        self.request_surface_description(&manager, qh, caps, tf, true);
        conn.flush().ok();
        true
    }

    /// Destroys all owned `wp_color_management_v1` proxies before `wl_surface.destroy()`.
    pub(crate) fn destroy(&mut self) {
        self.desired_transfer = None;
        self.applied_spec = None;
        self.pending_commit = false;
        self.pending_preferred_info = None;
        if let Some((_, _, desc)) = self.pending_surface_desc.take() {
            desc.destroy();
        }
        if let Some(surf) = self.surface.take() {
            surf.destroy();
        }
        if let Some((_, desc)) = self.pending_preferred_desc.take() {
            desc.destroy();
        }
        if let Some(fb) = self.feedback.take() {
            fb.destroy();
        }
    }
}

impl WaylandWindow {
    pub(crate) fn wayland_color_luminance(&self) -> Option<WaylandColorLuminance> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).color.luminance
    }

    pub(crate) fn wayland_supports_color_transfer(&self, transfer: WaylandSurfaceTransfer) -> bool {
        let shared = Arc::clone(
            &self.state.lock().unwrap_or_else(PoisonError::into_inner).color.shared,
        );
        let (manager, caps) = snapshot_shared(&shared);
        manager.is_some() && caps.supports_transfer(transfer)
    }

    pub(crate) fn wayland_set_color_transfer(
        &self,
        transfer: Option<WaylandSurfaceTransfer>,
    ) -> bool {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let wl_surface = st.wl_surface.clone();
        let qh = st.qh.clone();
        let conn = st.conn.clone();
        st.color.set_transfer(transfer, &wl_surface, &qh, &conn)
    }

    pub(crate) fn wayland_color_generation(&self) -> u64 {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).color.generation
    }

    pub(crate) fn wayland_take_color_pending_commit(&self) -> bool {
        std::mem::take(
            &mut self.state.lock().unwrap_or_else(PoisonError::into_inner).color.pending_commit,
        )
    }
}

impl Dispatch<WpColorManagerV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &WpColorManagerV1,
        event: wp_color_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let ready = {
            let mut shared = state.color.lock().unwrap_or_else(PoisonError::into_inner);
            match event {
                wp_color_manager_v1::Event::SupportedIntent { render_intent: WEnum::Value(v) } => {
                    shared.caps.record_intent(v);
                    None
                }
                wp_color_manager_v1::Event::SupportedFeature { feature: WEnum::Value(v) } => {
                    shared.caps.record_feature(v);
                    None
                }
                wp_color_manager_v1::Event::SupportedTfNamed { tf: WEnum::Value(v) } => {
                    shared.caps.record_tf(v);
                    None
                }
                wp_color_manager_v1::Event::SupportedPrimariesNamed {
                    primaries: WEnum::Value(v),
                } => {
                    shared.caps.record_primaries(v);
                    None
                }
                wp_color_manager_v1::Event::Done => {
                    shared.caps.done = true;
                    Some(shared.snapshot())
                }
                _ => None,
            }
        };
        if let Some((Some(mgr), caps)) = ready {
            for win in state.windows.values() {
                let mut st = win.lock().unwrap_or_else(PoisonError::into_inner);
                let surf = st.wl_surface.clone();
                st.color.attach_feedback(&mgr, caps, &surf, qh);
            }
        }
    }
}

impl Dispatch<WpColorManagementSurfaceV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WpColorManagementSurfaceV1,
        _event: wp_color_management_surface_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpImageDescriptionCreatorParamsV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &WpImageDescriptionCreatorParamsV1,
        _event: wp_image_description_creator_params_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpColorManagementSurfaceFeedbackV1, WindowObjectData> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &WpColorManagementSurfaceFeedbackV1,
        event: wp_color_management_surface_feedback_v1::Event,
        data: &WindowObjectData,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wp_color_management_surface_feedback_v1::Event::PreferredChanged { identity } = event
        else {
            return;
        };
        let (_, caps) = snapshot_shared(&state.color);
        if !caps.done {
            return;
        }
        let Some(win) = state.windows.get(&data.0) else {
            return;
        };
        let mut st = win.lock().unwrap_or_else(PoisonError::into_inner);
        if st.color.last_preferred_identity == Some(identity) {
            return;
        }
        st.color.last_preferred_identity = Some(identity);
        st.color.request_preferred(caps, qh);
    }
}

impl Dispatch<WpImageDescriptionV1, ImageDescData> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &WpImageDescriptionV1,
        event: wp_image_description_v1::Event,
        data: &ImageDescData,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match *data {
            ImageDescData::Preferred { window_id, seq } => {
                let Some(win) = state.windows.get(&window_id) else {
                    proxy.destroy();
                    return;
                };
                let mut st = win.lock().unwrap_or_else(PoisonError::into_inner);
                if !st.color.pending_preferred_desc.as_ref().is_some_and(|(s, _)| *s == seq) {
                    proxy.destroy();
                    return;
                }
                let _ = st.color.pending_preferred_desc.take();
                if matches!(event, wp_image_description_v1::Event::Ready { .. }) {
                    let _info = proxy.get_information(qh, ImageInfoData { window_id, seq });
                    st.color.pending_preferred_info = Some((seq, StagedColorInfo::default()));
                }
                proxy.destroy();
            }
            ImageDescData::Surface { window_id, seq } => {
                let Some(win) = state.windows.get(&window_id) else {
                    proxy.destroy();
                    return;
                };
                let (manager, caps) = snapshot_shared(&state.color);
                let mut wake = false;
                {
                    let mut st = win.lock().unwrap_or_else(PoisonError::into_inner);
                    if !st.color.pending_surface_desc.as_ref().is_some_and(|(s, _, _)| *s == seq) {
                        proxy.destroy();
                        return;
                    }
                    let Some((_, spec, desc)) = st.color.pending_surface_desc.take() else {
                        proxy.destroy();
                        return;
                    };
                    match event {
                        wp_image_description_v1::Event::Ready { .. } => {
                            if let Some(surf) = st.color.surface.as_ref()
                                && st.color.desired_transfer == Some(spec.transfer)
                            {
                                surf.set_image_description(&desc, spec.intent);
                                st.color.applied_spec = Some(spec);
                                st.color.pending_commit = true;
                                st.color.generation = st.color.generation.wrapping_add(1);
                                wake = true;
                            }
                            desc.destroy();
                        }
                        wp_image_description_v1::Event::Failed { .. } => {
                            desc.destroy();
                            // If extended mastering luminance was rejected, retry once with just
                            // the primary reference-white luminance.
                            if spec.mastering_peak_nits.is_some()
                                && st.color.desired_transfer == Some(spec.transfer)
                                && let Some(mgr) = manager.as_ref()
                            {
                                st.color.request_surface_description(
                                    mgr, qh, caps, spec.transfer, false,
                                );
                            }
                        }
                        _ => desc.destroy(),
                    }
                }
                if wake {
                    state.dispatched_events = true;
                    conn.flush().ok();
                }
            }
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, ImageInfoData> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &WpImageDescriptionInfoV1,
        event: wp_image_description_info_v1::Event,
        data: &ImageInfoData,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let Some(win) = state.windows.get(&data.window_id) else {
            return;
        };
        let (manager, caps) = snapshot_shared(&state.color);
        let mut changed = false;
        {
            let mut st = win.lock().unwrap_or_else(PoisonError::into_inner);
            match event {
                wp_image_description_info_v1::Event::Luminances {
                    min_lum,
                    max_lum,
                    reference_lum,
                } => {
                    if let Some((seq, staged)) = st.color.pending_preferred_info.as_mut()
                        && *seq == data.seq
                    {
                        staged.luminances = Some((min_lum, max_lum, reference_lum));
                    }
                }
                wp_image_description_info_v1::Event::TargetLuminance { min_lum, max_lum } => {
                    if let Some((seq, staged)) = st.color.pending_preferred_info.as_mut()
                        && *seq == data.seq
                    {
                        staged.target_luminance = Some((min_lum, max_lum));
                    }
                }
                wp_image_description_info_v1::Event::Done => {
                    if st.color.pending_preferred_info.as_ref().is_some_and(|(s, _)| *s == data.seq)
                        && let Some((_, staged)) = st.color.pending_preferred_info.take()
                    {
                        let next_lum = staged.resolve_luminance();
                        if next_lum != st.color.luminance {
                            st.color.luminance = next_lum;
                            st.color.generation = st.color.generation.wrapping_add(1);
                            changed = true;
                            if let (Some(tf), Some(mgr)) = (st.color.desired_transfer, manager) {
                                st.color.request_surface_description(&mgr, qh, caps, tf, true);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if changed {
            state.dispatched_events = true;
            conn.flush().ok();
        }
    }
}
