//! Live Windows DirectComposition under-visual integration tests for [`El::native_view_under`].
//!
//! Exercises [`Handover`], [`NativeViews::sync_with_handover`], [`NativeView::dcomp_visual`],
//! [`NativeView::dcomp_device`], [`NativeView::dcomp_generation`], unmounted parking, handover
//! generation rotation, `Above <-> Under` switching, cleanup on `clear_under_visuals` /
//! `detach_all`, and safe child-`HWND` fallback to `Above`.

#![allow(unsafe_code)]

use std::ptr;

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::System::LibraryLoader::GetModuleHandleW;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GWL_STYLE, IsWindow, WS_CHILD, WS_CLIPCHILDREN, WS_POPUP,
    WS_VISIBLE,
};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::platform::win32::dcomp_handover::Handover;
use crate::render::KIND_LAYER;
use crate::{BlendMode, Env, NativeView, NativeViewPlacement, Runtime, el};

use super::NativeViews;
use super::wndproc::get_window_long_ptr;

struct TestParent(HWND);

impl TestParent {
    fn new() -> Self {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: creates a hidden `STATIC` popup window on this thread for DirectComposition tests.
        let hwnd = unsafe {
            let hinst = GetModuleHandleW(ptr::null());
            CreateWindowExW(
                0,
                class.as_ptr(),
                ptr::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                400,
                300,
                ptr::null_mut(),
                ptr::null_mut(),
                hinst,
                ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW for DirectComposition test parent failed");
        Self(hwnd)
    }

    fn hwnd(&self) -> HWND {
        self.0
    }
}

impl Drop for TestParent {
    fn drop(&mut self) {
        // SAFETY: destroys the test window if still alive.
        unsafe {
            if !self.0.is_null() && IsWindow(self.0) != 0 {
                DestroyWindow(self.0);
            }
        }
    }
}

#[test]
fn dcomp_under_visual_lifecycle_parking_generation_rotation_and_switch() {
    let parent = TestParent::new();
    let Ok(handover1) = Handover::new(parent.hwnd() as isize) else {
        // Headless CI / environments without DWM composition may decline `CreateTargetForHwnd`.
        return;
    };

    let slot = NativeView::new();
    assert!(NativeView::under_supported());
    assert_eq!(slot.dcomp_visual(), None);
    assert_eq!(slot.dcomp_device(), None);
    assert_eq!(slot.dcomp_generation(), 0);
    assert!(!slot.in_window());

    struct State {
        slot: NativeView,
        mounted: bool,
        under: bool,
        opacity: f32,
    }
    let mut rt = Runtime::new(
        State {
            slot: slot.clone(),
            mounted: true,
            under: true,
            opacity: 1.0,
        },
        |s, _| {
            if !s.mounted {
                return el().size(400.0, 300.0);
            }
            let box_el = el()
                .key("host")
                .absolute(20.0, 30.0)
                .size(200.0, 120.0)
                .radius(12.0)
                .opacity(s.opacity);
            let box_el = if s.under {
                box_el.native_view_under(&s.slot)
            } else {
                box_el.native_view(&s.slot)
            };
            el().size(400.0, 300.0).child(box_el)
        },
        (400.0, 300.0),
        Env::new(true, 1.0),
    );

    let mut host = NativeViews::default();
    rt.frame(0.0);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].placement, NativeViewPlacement::Under);

    assert!(!host.sync_with_handover(parent.hwnd(), rt.native_views(), Some(&handover1), false));
    let vis1 = slot.dcomp_visual().expect("dcomp_visual bound on first sync");
    let gen1 = slot.dcomp_generation();
    assert_ne!(gen1, 0);
    assert_eq!(slot.dcomp_device(), Some(handover1.device_raw()));
    assert!(slot.in_window());
    assert!(host.has_active_under_visuals());

    // Applying translucent opacity with defer_commit=true reports dirty without committing early.
    rt.state.opacity = 0.5;
    rt.invalidate();
    rt.frame(0.0);
    assert!(host.sync_with_handover(parent.hwnd(), rt.native_views(), Some(&handover1), true));
    handover1.commit().ok();
    assert_eq!(slot.dcomp_visual(), Some(vis1));
    assert_eq!(slot.dcomp_generation(), gen1);

    // Unmounting parks the clip visual while keeping container_visual and dcomp_generation alive.
    rt.state.mounted = false;
    rt.invalidate();
    rt.frame(0.0);
    assert!(!host.sync_with_handover(parent.hwnd(), rt.native_views(), Some(&handover1), false));
    assert!(!host.has_active_under_visuals());
    assert_eq!(slot.dcomp_visual(), Some(vis1));
    assert_eq!(slot.dcomp_generation(), gen1);
    assert!(slot.in_window());

    // Re-mounting reuses the same container_visual and generation.
    rt.state.mounted = true;
    rt.state.opacity = 1.0;
    rt.invalidate();
    rt.frame(0.0);
    assert!(!host.sync_with_handover(parent.hwnd(), rt.native_views(), Some(&handover1), false));
    assert!(host.has_active_under_visuals());
    assert_eq!(slot.dcomp_visual(), Some(vis1));
    assert_eq!(slot.dcomp_generation(), gen1);

    // Switching Under -> Above parks the under-visual and shows the HWND container.
    let clip_hwnd = slot.downgrade().upgrade().unwrap().backend.clip_hwnd();
    rt.state.under = false;
    rt.invalidate();
    rt.frame(0.0);
    assert!(!host.sync_with_handover(parent.hwnd(), rt.native_views(), Some(&handover1), false));
    assert!(!host.has_active_under_visuals());
    // SAFETY: read-only style query on live `clip_hwnd` owned by this thread.
    assert_ne!(unsafe { get_window_long_ptr(clip_hwnd, GWL_STYLE) as u32 & WS_VISIBLE }, 0);

    // Switching back Above -> Under hides the HWND and re-attaches the under-visual.
    rt.state.under = true;
    rt.invalidate();
    rt.frame(0.0);
    assert!(!host.sync_with_handover(parent.hwnd(), rt.native_views(), Some(&handover1), false));
    assert!(host.has_active_under_visuals());
    // SAFETY: read-only style query on live `clip_hwnd` owned by this thread.
    assert_eq!(unsafe { get_window_long_ptr(clip_hwnd, GWL_STYLE) as u32 & WS_VISIBLE }, 0);

    // Clearing and re-syncing on the SAME Handover creates a new visual with a strictly higher gen.
    host.clear_under_visuals(Some(&handover1));
    assert_eq!(slot.dcomp_visual(), None);
    assert_eq!(slot.dcomp_device(), None);
    assert_eq!(slot.dcomp_generation(), 0);
    assert!(!host.sync_with_handover(parent.hwnd(), rt.native_views(), Some(&handover1), false));
    let gen2 = slot.dcomp_generation();
    assert!(gen2 > gen1, "recreated visual on same handover must advance dcomp_generation");

    // Reparenting to a second host and then clearing the old host must never clobber the new binding.
    let parent2 = TestParent::new();
    if let Ok(handover2) = Handover::new(parent2.hwnd() as isize) {
        let mut host2 = NativeViews::default();
        assert!(!host2.sync_with_handover(parent2.hwnd(), rt.native_views(), Some(&handover2), false));
        let _ = slot.dcomp_visual().expect("reparented visual bound");
        let gen3 = slot.dcomp_generation();
        assert!(gen3 > gen2);

        // Round-trip A -> B -> A while host A still has its parked slot must advance
        // dcomp_generation() strictly monotonically (gen_a1 < gen_b < gen_a2) without rolling back.
        assert!(!host.sync_with_handover(parent.hwnd(), rt.native_views(), Some(&handover1), false));
        let vis4 = slot.dcomp_visual().expect("round-trip visual bound");
        let gen4 = slot.dcomp_generation();
        assert!(gen4 > gen3, "A -> B -> A reparenting must advance dcomp_generation monotonically");

        // Clearing host2 (which still holds gen3) must not wipe host1's newer gen4 binding.
        host2.clear_under_visuals(Some(&handover2));
        assert_eq!(slot.dcomp_visual(), Some(vis4), "clearing old host must not wipe newer binding");
        assert_eq!(slot.dcomp_generation(), gen4);

        // Move back to host2 so both clear paths are verified cleanly.
        assert!(!host2.sync_with_handover(parent2.hwnd(), rt.native_views(), Some(&handover2), false));
        let vis5 = slot.dcomp_visual().expect("second reparent visual bound");
        let gen5 = slot.dcomp_generation();
        assert!(gen5 > gen4);
        host.clear_under_visuals(Some(&handover1));
        assert_eq!(slot.dcomp_visual(), Some(vis5), "clearing host1 must not wipe host2 binding");
        assert_eq!(slot.dcomp_generation(), gen5);

        host2.detach_all();
        assert_eq!(slot.dcomp_visual(), None);
        assert_eq!(slot.dcomp_device(), None);
        assert_eq!(slot.dcomp_generation(), 0);
    } else {
        host.detach_all();
        assert_eq!(slot.dcomp_visual(), None);
        assert_eq!(slot.dcomp_device(), None);
        assert_eq!(slot.dcomp_generation(), 0);
    }
}

#[test]
fn windows_child_hwnd_forces_native_view_under_to_degrade_to_above() {
    let slot = NativeView::new();
    let Ok(wh) = slot.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(h) = wh.as_raw() else {
        panic!("expected Win32WindowHandle");
    };
    let container = h.hwnd.get() as HWND;
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    // SAFETY: creates a child HWND inside the slot's live container window on this thread.
    let child = unsafe {
        let hinst = GetModuleHandleW(ptr::null());
        CreateWindowExW(
            0,
            class.as_ptr(),
            ptr::null(),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            60,
            40,
            container,
            ptr::null_mut(),
            hinst,
            ptr::null(),
        )
    };
    assert!(!child.is_null());
    assert!(slot.has_windows_hwnd_child());

    let mut rt = Runtime::new(
        slot.clone(),
        |s, _| el().size(200.0, 120.0).native_view_under(s),
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(
        rt.native_views()[0].placement,
        NativeViewPlacement::Above,
        "classic Win32 child HWND must degrade native_view_under to Above"
    );
    assert!(
        !rt.instances
            .iter()
            .any(|q| q.params[1] == KIND_LAYER && q.layer_blend_mode() == BlendMode::DstOut),
        "degraded child-HWND slot must never emit a DstOut hole punch"
    );

    // SAFETY: destroys the test child window before dropping `slot`.
    unsafe {
        DestroyWindow(child);
    }
}

#[test]
fn dcomp_under_visual_applies_and_clears_rounded_ancestor_clip() {
    use crate::{NativeViewDraw, NativeViewRoundedClip};

    let parent = TestParent::new();
    let Ok(handover) = Handover::new(parent.hwnd() as isize) else {
        return;
    };
    let slot = NativeView::new();
    let card = NativeViewRoundedClip { rect: [10.0, 10.0, 200.0, 120.0], radii: [8.0, 12.0, 16.0, 6.0] };
    let base = NativeViewDraw::from_parts(
        rune_motion::NodeId(9),
        slot.id(),
        [10.0, 10.0, 200.0, 120.0],
        None,
        4.0,
        false,
        1.0,
        NativeViewPlacement::Under,
        false,
        true,
        Vec::new(),
        slot.downgrade(),
        None,
    );
    let mut host = NativeViews::default();
    assert!(!host.sync_with_handover(parent.hwnd(), &[base.clone().with_rounded_clip(Some(card))], Some(&handover), false));
    let vis = slot.dcomp_visual().expect("under visual bound");
    let gen1 = slot.dcomp_generation();
    // Updating radii and clearing rounded_clip mark dirty without recreating container_visual.
    let updated = NativeViewRoundedClip { rect: card.rect, radii: [20.0; 4] };
    assert!(host.sync_with_handover(parent.hwnd(), &[base.clone().with_rounded_clip(Some(updated))], Some(&handover), true));
    handover.commit().ok();
    assert!(host.sync_with_handover(parent.hwnd(), &[base], Some(&handover), true));
    handover.commit().ok();
    assert_eq!(slot.dcomp_visual(), Some(vis));
    assert_eq!(slot.dcomp_generation(), gen1);
    host.detach_all();
}
