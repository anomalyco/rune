//! Unit tests for Win32 `WM_POINTER*` frame history capping and truncation.

use super::{
    INLINE_POINTER_BATCH, MAX_POINTER_HISTORY, plan_pointer_history_batch,
    read_pointer_frame_history,
};

#[test]
fn plan_pointer_history_batch_caps_rows_and_rejects_invalid_dimensions() {
    assert_eq!(plan_pointer_history_batch(0, 0, MAX_POINTER_HISTORY), None);
    assert_eq!(plan_pointer_history_batch(0, 4, MAX_POINTER_HISTORY), None);
    assert_eq!(plan_pointer_history_batch(4, 0, MAX_POINTER_HISTORY), None);
    assert_eq!(
        plan_pointer_history_batch(1, MAX_POINTER_HISTORY as u32 + 1, MAX_POINTER_HISTORY),
        None,
    );
    assert_eq!(plan_pointer_history_batch(0x1_0000, 0x1_0000, MAX_POINTER_HISTORY), None);

    assert_eq!(plan_pointer_history_batch(1, 1, MAX_POINTER_HISTORY), Some((1, 1)));
    assert_eq!(plan_pointer_history_batch(3, 2, MAX_POINTER_HISTORY), Some((3, 6)));
    assert_eq!(
        plan_pointer_history_batch(MAX_POINTER_HISTORY as u32, 1, MAX_POINTER_HISTORY),
        Some((MAX_POINTER_HISTORY as u32, MAX_POINTER_HISTORY)),
    );

    // Oversized row counts cap to the newest rows that fit without overflowing `u32 * u32`.
    let cap_two = (MAX_POINTER_HISTORY / 2) as u32;
    assert_eq!(
        plan_pointer_history_batch(MAX_POINTER_HISTORY as u32 + 10, 2, MAX_POINTER_HISTORY),
        Some((cap_two, (cap_two as usize) * 2)),
    );
    assert_eq!(
        plan_pointer_history_batch(u32::MAX, 2, MAX_POINTER_HISTORY),
        Some((cap_two, (cap_two as usize) * 2)),
    );
    let cap_three = (MAX_POINTER_HISTORY / 3) as u32;
    assert_eq!(
        plan_pointer_history_batch(2000, 3, MAX_POINTER_HISTORY),
        Some((cap_three, (cap_three as usize) * 3)),
    );
}

#[test]
fn read_pointer_frame_history_inline_and_heap_paths() {
    let mut stack = [0u32; INLINE_POINTER_BATCH];
    let mut heap = Vec::new();
    let mut calls = 0usize;
    let (infos, pointers_per_frame) =
        read_pointer_frame_history(&mut stack, &mut heap, |entries, pointers, buf| {
            calls += 1;
            match buf {
                None => {
                    *entries = 2;
                    *pointers = 2;
                    true
                }
                Some(slice) => {
                    assert_eq!((*entries, *pointers, slice.len()), (2, 2, 4));
                    slice.copy_from_slice(&[10, 20, 30, 40]);
                    true
                }
            }
        })
        .expect("inline history batch must succeed");
    assert_eq!(calls, 2);
    assert_eq!(pointers_per_frame, 2);
    assert_eq!(infos, &[10, 20, 30, 40]);
    assert_eq!(heap.capacity(), 0);

    // Spills to heap when `total > INLINE_POINTER_BATCH` and accepts exact `MAX_POINTER_HISTORY`.
    let mut stack = [0u32; INLINE_POINTER_BATCH];
    let mut heap = Vec::new();
    let (infos, pointers_per_frame) =
        read_pointer_frame_history(&mut stack, &mut heap, |entries, pointers, buf| match buf {
            None => {
                *entries = 6;
                *pointers = 2;
                true
            }
            Some(slice) => {
                assert_eq!(slice.len(), 12);
                for (idx, slot) in slice.iter_mut().enumerate() {
                    *slot = (idx as u32) + 1;
                }
                true
            }
        })
        .expect("heap history batch must succeed");
    assert_eq!(pointers_per_frame, 2);
    assert_eq!(infos.len(), 12);
    assert_eq!(infos[0], 1);
    assert_eq!(infos[11], 12);
    assert!(heap.capacity() >= 12);

    let mut stack = [0u32; INLINE_POINTER_BATCH];
    let mut heap = Vec::new();
    let (infos, pointers_per_frame) =
        read_pointer_frame_history(&mut stack, &mut heap, |entries, pointers, buf| match buf {
            None => {
                *entries = (MAX_POINTER_HISTORY / 2) as u32;
                *pointers = 2;
                true
            }
            Some(slice) => {
                assert_eq!(slice.len(), MAX_POINTER_HISTORY);
                slice[0] = 77;
                slice[MAX_POINTER_HISTORY - 1] = 88;
                true
            }
        })
        .expect("exact MAX_POINTER_HISTORY batch must succeed");
    assert_eq!(pointers_per_frame, 2);
    assert_eq!(infos.len(), MAX_POINTER_HISTORY);
    assert_eq!(infos[0], 77);
    assert_eq!(infos[MAX_POINTER_HISTORY - 1], 88);
}

#[test]
fn read_pointer_frame_history_caps_oversized_history_to_newest_rows() {
    let available_rows = MAX_POINTER_HISTORY as u32 + 10;
    let expected_rows = (MAX_POINTER_HISTORY / 2) as u32;
    let mut stack = [0u32; INLINE_POINTER_BATCH];
    let mut heap = Vec::new();
    let (infos, pointers_per_frame) =
        read_pointer_frame_history(&mut stack, &mut heap, |entries, pointers, buf| match buf {
            None => {
                *entries = available_rows;
                *pointers = 2;
                true
            }
            Some(slice) => {
                assert_eq!(*entries, expected_rows);
                assert_eq!(*pointers, 2);
                assert_eq!(slice.len(), (expected_rows as usize) * 2);
                for (idx, slot) in slice.iter_mut().enumerate() {
                    *slot = (idx as u32) + 100;
                }
                // `GetPointerFrameInfoHistory` sets `*entries` to total rows available.
                *entries = available_rows;
                *pointers = 2;
                true
            }
        })
        .expect("oversized history must keep the newest rows that fit");
    assert_eq!(pointers_per_frame, 2);
    assert_eq!(infos.len(), (expected_rows as usize) * 2);
    assert_eq!(infos[0], 100);
    assert_eq!(infos[infos.len() - 1], 100 + (infos.len() as u32) - 1);

    // Also caps `u32::MAX` rows x 2 pointers without overflowing on 32-bit targets.
    let mut stack = [0u32; INLINE_POINTER_BATCH];
    let mut heap = Vec::new();
    let (infos, pointers_per_frame) =
        read_pointer_frame_history(&mut stack, &mut heap, |entries, pointers, buf| match buf {
            None => {
                *entries = u32::MAX;
                *pointers = 2;
                true
            }
            Some(slice) => {
                assert_eq!(*entries, expected_rows);
                assert_eq!(*pointers, 2);
                assert_eq!(slice.len(), (expected_rows as usize) * 2);
                slice[0] = 55;
                *entries = u32::MAX;
                *pointers = 2;
                true
            }
        })
        .expect("u32::MAX rows with 2 pointers must cap cleanly");
    assert_eq!(pointers_per_frame, 2);
    assert_eq!(infos.len(), (expected_rows as usize) * 2);
    assert_eq!(infos[0], 55);
}

#[test]
fn read_pointer_frame_history_truncates_or_clamps_to_buffer_rows() {
    // Query reports 4 entries x 2 pointers (8 slots), second call writes only 2 entries x 2 pointers.
    let mut stack = [999u32; INLINE_POINTER_BATCH];
    let mut heap = Vec::new();
    let (infos, pointers_per_frame) =
        read_pointer_frame_history(&mut stack, &mut heap, |entries, pointers, buf| match buf {
            None => {
                *entries = 4;
                *pointers = 2;
                true
            }
            Some(slice) => {
                assert_eq!(slice.len(), 8);
                slice[..4].copy_from_slice(&[1, 2, 3, 4]);
                *entries = 2;
                *pointers = 2;
                true
            }
        })
        .expect("short write must succeed with truncated slice");
    assert_eq!(pointers_per_frame, 2);
    assert_eq!(infos, &[1, 2, 3, 4]);

    // Also truncates cleanly when both `entries` and `pointers` shrink on a heap-spilled buffer.
    let mut stack = [0u32; INLINE_POINTER_BATCH];
    let mut heap = Vec::new();
    let (infos, pointers_per_frame) =
        read_pointer_frame_history(&mut stack, &mut heap, |entries, pointers, buf| match buf {
            None => {
                *entries = 5;
                *pointers = 2;
                true
            }
            Some(slice) => {
                assert_eq!(slice.len(), 10);
                slice[..3].copy_from_slice(&[11, 22, 33]);
                *entries = 3;
                *pointers = 1;
                true
            }
        })
        .expect("heap short write must succeed with truncated slice");
    assert_eq!(pointers_per_frame, 1);
    assert_eq!(infos, &[11, 22, 33]);

    // When the second call reports more available rows than the buffer holds (without growing the
    // column count), the slice is clamped to the buffer's rows rather than rejected.
    for (label, reported_entries) in [("slightly_more", 3u32), ("overflow_32bit_rows", 0x1_0000)] {
        let mut stack = [0u32; INLINE_POINTER_BATCH];
        let mut heap = Vec::new();
        let (infos, pointers_per_frame) =
            read_pointer_frame_history(&mut stack, &mut heap, |entries, pointers, buf| match buf {
                None => {
                    *entries = 2;
                    *pointers = 2;
                    true
                }
                Some(slice) => {
                    assert_eq!(slice.len(), 4, "{label}: allocated slice length mismatch");
                    slice.copy_from_slice(&[5, 6, 7, 8]);
                    *entries = reported_entries;
                    *pointers = 2;
                    true
                }
            })
            .unwrap_or_else(|| panic!("{label}: expected Some clamped to buffer rows"));
        assert_eq!(pointers_per_frame, 2, "{label}: pointers_per_frame mismatch");
        assert_eq!(infos, &[5, 6, 7, 8], "{label}: slice content mismatch");
    }
}

#[test]
fn read_pointer_frame_history_rejects_invalid_first_and_second_call_counts() {
    // First-call failures, zero counts, and single frames wider than `MAX_POINTER_HISTORY` must
    // stop before allocating or invoking the second call.
    for (label, first_ok, q_entries, q_pointers) in [
        ("query_failed", false, 2, 2),
        ("zero_entries", true, 0, 2),
        ("zero_pointers", true, 2, 0),
        ("pointers_above_cap", true, 1, MAX_POINTER_HISTORY as u32 + 1),
        ("overflow_32bit_square", true, 0x1_0000, 0x1_0000),
    ] {
        let mut stack = [0u32; INLINE_POINTER_BATCH];
        let mut heap = Vec::new();
        let mut calls = 0usize;
        let res = read_pointer_frame_history(&mut stack, &mut heap, |entries, pointers, buf| {
            calls += 1;
            assert!(buf.is_none(), "{label}: second call must not run");
            *entries = q_entries;
            *pointers = q_pointers;
            first_ok
        });
        assert_eq!(res, None, "{label}: expected None");
        assert_eq!(calls, 1, "{label}: expected single query call");
        assert_eq!(heap.capacity(), 0, "{label}: must not allocate heap");
    }

    // Second-call failure, zero written dimensions, or a column count wider than requested must
    // return `None` because the row stride no longer matches the allocated buffer.
    for (label, second_ok, w_entries, w_pointers) in [
        ("fill_failed", false, 2, 2),
        ("written_zero_entries", true, 0, 2),
        ("written_zero_pointers", true, 2, 0),
        ("written_pointers_grew", true, 2, 3),
        ("written_pointers_overflow_32bit", true, 0x1_0000, 0x1_0000),
    ] {
        let mut stack = [0u32; INLINE_POINTER_BATCH];
        let mut heap = Vec::new();
        let res = read_pointer_frame_history(&mut stack, &mut heap, |entries, pointers, buf| {
            match buf {
                None => {
                    *entries = 2;
                    *pointers = 2;
                    true
                }
                Some(slice) => {
                    assert_eq!(slice.len(), 4, "{label}: allocated slice length mismatch");
                    *entries = w_entries;
                    *pointers = w_pointers;
                    second_ok
                }
            }
        });
        assert_eq!(res, None, "{label}: expected None");
    }
}
