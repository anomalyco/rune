//! Regression tests for Win32 coalesced pointer frame history (`PT_TOUCH` and `PT_PEN`).

use std::cell::{Cell, RefCell};

use rune_win32::Win32::Foundation::RECT;
use rune_win32::Win32::UI::Input::Pointer::{
    POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_UPDATE, POINTER_INFO, POINTER_PEN_INFO,
    POINTER_TOUCH_INFO,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    POINTER_INPUT_TYPE, PT_MOUSE, PT_PEN, PT_TOUCH, PT_TOUCHPAD,
};
use rune_win32::core::BOOL;

use crate::dpi::{LogicalSize, PhysicalPosition};
use crate::event::{Force, TouchPhase, WindowEvent};
use crate::platform::windows::{Win32PenInfo, Win32PointerSample, Win32TouchInfo};
use crate::win32::event_loop::InternalEvent;
use crate::win32::hooks::{current_pointer_sample_for, with_live_window};
use crate::win32::hwnd_to_window_id;
use crate::win32::wndproc_tests::{HandlerGuard, WndProcTestLoop};
use crate::window::WindowAttributes;

use super::{
    INLINE_POINTER_BATCH, PointerFrame, PointerFrameHistory, dispatch_pointer_sample_batch,
    originating_handled_pointer_type, read_pointer_frame_history, resolve_pointer_telemetry,
};

fn pointer_info(
    pointer_type: POINTER_INPUT_TYPE,
    pointer_id: u32,
    frame_id: u32,
    perf_count: u64,
    flags: u32,
) -> POINTER_INFO {
    POINTER_INFO {
        pointerType: pointer_type,
        pointerId: pointer_id,
        frameId: frame_id,
        pointerFlags: flags,
        PerformanceCount: perf_count,
        ..Default::default()
    }
}

fn touch_record(
    pointer_id: u32,
    frame_id: u32,
    perf_count: u64,
    pressure: u32,
    contact: (i32, i32),
) -> POINTER_TOUCH_INFO {
    POINTER_TOUCH_INFO {
        pointerInfo: pointer_info(
            PT_TOUCH,
            pointer_id,
            frame_id,
            perf_count,
            POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT,
        ),
        touchMask: 0x5, // TOUCH_MASK_CONTACTAREA | TOUCH_MASK_PRESSURE
        rcContact: RECT { left: 10, top: 20, right: 10 + contact.0, bottom: 20 + contact.1 },
        pressure,
        ..Default::default()
    }
}

fn pen_record(
    pointer_id: u32,
    frame_id: u32,
    perf_count: u64,
    pressure: u32,
    tilt: (i32, i32),
    rotation: u32,
) -> POINTER_PEN_INFO {
    POINTER_PEN_INFO {
        pointerInfo: pointer_info(
            PT_PEN,
            pointer_id,
            frame_id,
            perf_count,
            POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT,
        ),
        penFlags: 0x1, // PEN_FLAG_BARREL
        penMask: 0xF,  // pressure | rotation | tilt_x | tilt_y
        pressure,
        rotation,
        tiltX: tilt.0,
        tiltY: tilt.1,
    }
}

#[test]
fn read_pointer_frame_history_uses_inline_buffer_and_spills_for_large_batches() {
    unsafe extern "system" fn fake_touch_history(
        pointer_id: u32,
        entries: *mut u32,
        pointers: *mut u32,
        out: *mut POINTER_TOUCH_INFO,
    ) -> BOOL {
        // SAFETY: `read_pointer_frame_history` passes valid out pointers and `entries * pointers` slots.
        let (e, p) = unsafe { (*entries as usize, *pointers as usize) };
        let total = e * p;
        for i in 0..total {
            // SAFETY: `i < total` stays within the caller-allocated slice.
            unsafe {
                out.add(i).write(touch_record(
                    pointer_id,
                    (total - i) as u32,
                    1000 + (total - i) as u64,
                    200 + (i as u32) * 50,
                    (12 + i as i32, 16 + i as i32),
                ));
            }
        }
        1
    }

    let mut stack = [POINTER_TOUCH_INFO::default(); INLINE_POINTER_BATCH];
    let mut heap = Vec::new();
    let inline = read_pointer_frame_history(
        Some(fake_touch_history),
        7,
        4,
        1,
        &mut stack,
        &mut heap,
    );
    assert_eq!(inline.len(), 4);
    assert_eq!(inline[0].pressure, 200);
    assert_eq!(inline[3].pressure, 350);
    assert_eq!(heap.capacity(), 0, "small coalesced batches must stay on the stack");

    let mut stack_large = [POINTER_TOUCH_INFO::default(); INLINE_POINTER_BATCH];
    let mut heap_large = Vec::new();
    let spilled = read_pointer_frame_history(
        Some(fake_touch_history),
        7,
        12,
        1,
        &mut stack_large,
        &mut heap_large,
    );
    assert_eq!(spilled.len(), 12);
    assert_eq!(spilled[0].pressure, 200);
    assert_eq!(spilled[11].pressure, 750);
    assert!(heap_large.len() >= 12);
}

#[test]
fn read_pointer_frame_history_returns_empty_on_missing_failed_or_mismatched_call() {
    unsafe extern "system" fn failing_history(
        _: u32,
        _: *mut u32,
        _: *mut u32,
        _: *mut POINTER_PEN_INFO,
    ) -> BOOL {
        0
    }

    unsafe extern "system" fn shrinking_history(
        _: u32,
        entries: *mut u32,
        _: *mut u32,
        _: *mut POINTER_PEN_INFO,
    ) -> BOOL {
        // SAFETY: `entries` is a valid mutable pointer provided by `read_pointer_frame_history`.
        unsafe {
            *entries = 1;
        }
        1
    }

    let mut stack = [POINTER_PEN_INFO::default(); INLINE_POINTER_BATCH];
    let mut heap = Vec::new();
    assert!(read_pointer_frame_history(None, 1, 3, 1, &mut stack, &mut heap).is_empty());
    assert!(
        read_pointer_frame_history(Some(failing_history), 1, 3, 1, &mut stack, &mut heap)
            .is_empty()
    );
    assert!(
        read_pointer_frame_history(Some(shrinking_history), 1, 3, 1, &mut stack, &mut heap)
            .is_empty()
    );
    assert!(
        read_pointer_frame_history(Some(failing_history), 1, 0, 1, &mut stack, &mut heap)
            .is_empty()
    );
    assert!(
        read_pointer_frame_history(
            Some(failing_history),
            1,
            u32::MAX,
            u32::MAX,
            &mut stack,
            &mut heap,
        )
        .is_empty()
    );
}

#[test]
fn resolve_pointer_telemetry_uses_per_sample_touch_and_pen_history_and_falls_back_on_mismatch() {
    // Coalesced 2-finger touch across 2 frames (reverse chronological: frame 20 then frame 19).
    let touch_records = [
        touch_record(11, 20, 2000, 896, (24, 28)),
        touch_record(12, 20, 2000, 768, (20, 22)),
        touch_record(11, 19, 1900, 256, (10, 12)),
        touch_record(12, 19, 1900, 384, (14, 16)),
    ];
    let touch_history = PointerFrameHistory::Touch(&touch_records);
    let fallback_calls = Cell::new(0u32);
    for (idx, rec) in touch_records.iter().enumerate() {
        let (force, sample) = resolve_pointer_telemetry(
            &rec.pointerInfo,
            idx,
            &touch_history,
            |_| {
                fallback_calls.set(fallback_calls.get() + 1);
                None
            },
            |_| unreachable!("pen fallback must not run for PT_TOUCH"),
        );
        assert_eq!(force, Some(Force::Normalized(f64::from(rec.pressure) / 1024.0)));
        assert_eq!(
            sample,
            Some(Win32PointerSample::Touch(Some(Win32TouchInfo {
                pointer_id: rec.pointerInfo.pointerId,
                touch_mask: rec.touchMask,
                contact_width_px: rec.rcContact.right - rec.rcContact.left,
                contact_height_px: rec.rcContact.bottom - rec.rcContact.top,
                pressure: rec.pressure,
            })))
        );
    }
    assert_eq!(fallback_calls.get(), 0);

    // Mismatched frameId / PerformanceCount / pointerId falls back to single-sample query.
    let mut shifted = touch_records[2].pointerInfo;
    shifted.frameId = 999;
    let fallback_touch = touch_record(11, 999, 1900, 512, (18, 18));
    let (force, sample) = resolve_pointer_telemetry(
        &shifted,
        2,
        &touch_history,
        |id| {
            assert_eq!(id, 11);
            fallback_calls.set(fallback_calls.get() + 1);
            Some(fallback_touch)
        },
        |_| unreachable!(),
    );
    assert_eq!(fallback_calls.get(), 1);
    assert_eq!(force, Some(Force::Normalized(0.5)));
    assert_eq!(
        sample,
        Some(Win32PointerSample::Touch(Some(Win32TouchInfo {
            pointer_id: 11,
            touch_mask: fallback_touch.touchMask,
            contact_width_px: 18,
            contact_height_px: 18,
            pressure: 512,
        })))
    );

    // Coalesced pen history preserves per-sample pressure, tilt, and rotation.
    let pen_records = [
        pen_record(33, 52, 5200, 1024, (30, -15), 180),
        pen_record(33, 51, 5100, 512, (15, -5), 90),
        pen_record(33, 50, 5000, 128, (5, 0), 45),
    ];
    let pen_history = PointerFrameHistory::Pen(&pen_records);
    let pen_fallback_calls = Cell::new(0u32);
    for (idx, rec) in pen_records.iter().enumerate() {
        let (force, sample) = resolve_pointer_telemetry(
            &rec.pointerInfo,
            idx,
            &pen_history,
            |_| unreachable!("touch fallback must not run for PT_PEN"),
            |_| {
                pen_fallback_calls.set(pen_fallback_calls.get() + 1);
                None
            },
        );
        assert_eq!(force, Some(Force::Normalized(f64::from(rec.pressure) / 1024.0)));
        assert_eq!(
            sample,
            Some(Win32PointerSample::Pen(Some(Win32PenInfo {
                pointer_id: 33,
                pen_flags: rec.penFlags,
                pen_mask: rec.penMask,
                pressure: rec.pressure,
                rotation: rec.rotation,
                tilt_x: rec.tiltX,
                tilt_y: rec.tiltY,
            })))
        );
    }
    assert_eq!(pen_fallback_calls.get(), 0);

    // Uncoalesced (`PointerFrameHistory::None`) uses fallback; mouse/touchpad remain unchanged.
    let mut uncoalesced_pen = pen_records[0];
    uncoalesced_pen.pressure = 640;
    let (force, _) = resolve_pointer_telemetry(
        &uncoalesced_pen.pointerInfo,
        0,
        &PointerFrameHistory::None,
        |_| unreachable!(),
        |_| {
            pen_fallback_calls.set(pen_fallback_calls.get() + 1);
            Some(uncoalesced_pen)
        },
    );
    assert_eq!(pen_fallback_calls.get(), 1);
    assert_eq!(force, Some(Force::Normalized(640.0 / 1024.0)));

    let mouse = pointer_info(PT_MOUSE, 1, 1, 1, POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT);
    let touchpad = pointer_info(PT_TOUCHPAD, 2, 1, 1, POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT);
    assert_eq!(
        resolve_pointer_telemetry(&mouse, 0, &PointerFrameHistory::None, |_| None, |_| None),
        (None, Some(Win32PointerSample::Mouse))
    );
    assert_eq!(
        resolve_pointer_telemetry(&touchpad, 0, &PointerFrameHistory::None, |_| None, |_| None),
        (None, Some(Win32PointerSample::Touchpad))
    );
}

#[test]
fn originating_handled_pointer_type_skips_hover_and_identifies_contact_type() {
    let hover_pen = [pointer_info(PT_PEN, 4, 10, 100, POINTER_FLAG_UPDATE)];
    assert_eq!(originating_handled_pointer_type(&hover_pen, 1, 4), None);

    let active_pen = [pointer_info(PT_PEN, 4, 11, 110, POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT)];
    assert_eq!(originating_handled_pointer_type(&active_pen, 1, 4), Some(PT_PEN));

    let active_touch = [pointer_info(PT_TOUCH, 9, 12, 120, POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT)];
    assert_eq!(originating_handled_pointer_type(&active_touch, 1, 9), Some(PT_TOUCH));
}

#[test]
fn dispatch_pointer_sample_batch_delivers_coalesced_pressures_oldest_to_newest() {
    let mut lp = WndProcTestLoop::new();
    let win = lp.create_window(WindowAttributes::default().with_inner_size(LogicalSize::new(200.0, 120.0)));
    let hwnd = win.hwnd();
    let window_id = hwnd_to_window_id(hwnd);

    // Reverse chronological order as returned by `GetPointerFrameInfoHistory` / `GetPointerFrameTouchInfoHistory`.
    let records = [
        touch_record(50, 103, 3000, 940, (26, 26)),
        touch_record(50, 102, 2000, 520, (18, 18)),
        touch_record(50, 101, 1000, 170, (10, 10)),
    ];
    let infos = [records[0].pointerInfo, records[1].pointerInfo, records[2].pointerInfo];
    let history = PointerFrameHistory::Touch(&records);

    let delivered = RefCell::new(Vec::<(TouchPhase, Option<f64>, Option<u32>, Option<i32>)>::new());
    let skipped = Cell::new(0u32);
    {
        let _guard = HandlerGuard(&lp.active.runner_shared);
        // SAFETY: `_guard` clears the handler before `delivered` drops.
        unsafe {
            lp.active.runner_shared.set_event_handler(|ev| {
                if let InternalEvent::WindowEvent { event: WindowEvent::Touch(t), .. } = ev {
                    let force = match t.force {
                        Some(Force::Normalized(p)) => Some(p),
                        _ => None,
                    };
                    let (raw_p, width) = match current_pointer_sample_for(t.id as u32) {
                        Some(Win32PointerSample::Touch(Some(ti))) => {
                            (Some(ti.pressure), Some(ti.contact_width_px))
                        }
                        _ => (None, None),
                    };
                    delivered.borrow_mut().push((t.phase, force, raw_p, width));
                }
            });
        }
        let handled = with_live_window(hwnd as isize, |wd| {
            dispatch_pointer_sample_batch(
                window_id,
                PointerFrame { infos: &infos, pointers_per_frame: 1, pointer_id: 50, is_pointer_down: false },
                wd,
                |idx, info| {
                    let (force, sample) = resolve_pointer_telemetry(
                        info,
                        idx,
                        &history,
                        |_| Some(records[0]),
                        |_| None,
                    );
                    Some((PhysicalPosition::new(40.0 + idx as f64, 30.0), force, sample))
                },
                |id| skipped.set(id),
            )
        })
        .expect("live window");
        assert!(handled);
    }

    assert_eq!(skipped.get(), 50);
    assert_eq!(
        *delivered.borrow(),
        [
            (TouchPhase::Moved, Some(170.0 / 1024.0), Some(170), Some(10)),
            (TouchPhase::Moved, Some(520.0 / 1024.0), Some(520), Some(18)),
            (TouchPhase::Moved, Some(940.0 / 1024.0), Some(940), Some(26)),
        ]
    );
}
