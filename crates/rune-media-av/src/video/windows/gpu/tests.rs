use super::super::inbox::{Decoded, Inbox, Pic, Pick};
use super::*;
use crate::native_surface::{ByteFrame, ColorInfo, Format};

#[test]
fn a_slot_is_writable_once_its_picture_is_drawn_or_never_will_be() {
    // Written as 7, and Rune has drawn up to 6: a draw of 7 or later frees it.
    assert!(!writable(1, 7, 6));
    assert!(writable(1, 7, 7));
    assert!(writable(1, 7, 9));
    // Handed back undrawn: free with no draw.
    assert!(writable(1, UNREAD, 6));
    // The queue, the surface or a draw in flight still holds the picture.
    assert!(!writable(2, UNREAD, 6));
    assert!(!writable(2, 7, 9));
}

/// A ring's bookkeeping without D3D: the value of the picture in each slot, written and freed
/// by the ring's own rules. A picture's time stands for its value.
struct Slots {
    values: [u64; RING],
    written: u64,
}

impl Slots {
    /// `Ring::take` and `Ring::signal`: a picture goes into a slot nothing in `inbox` holds.
    fn write(&mut self, inbox: &Inbox, released: u64) -> Option<f64> {
        let held = |value: u64| inbox.frames.iter().chain(&inbox.unread).any(|f| f.pts == value as f64);
        let slot = self.values.iter().position(|v| writable(if held(*v) { 2 } else { 1 }, *v, released))?;
        self.written += 1;
        self.values[slot] = self.written;
        Some(self.written as f64)
    }

    /// `Decoder::reclaim` and `Ring::unread`.
    fn reclaim(&mut self, inbox: &mut Inbox) {
        for dropped in inbox.unread.drain(..) {
            if let Some(value) = self.values.iter_mut().find(|v| **v == dropped.pts as u64) {
                *value = UNREAD;
            }
        }
    }
}

fn picture(generation: u32, pts: f64) -> Decoded {
    let bytes = ByteFrame { width: 2, height: 2, format: Format::Nv12Video, color: ColorInfo::default(), planes: [vec![0; 4], vec![0; 2]] };
    Decoded { generation, pts, picture: Pic::Cpu(bytes) }
}

#[test]
fn a_burst_of_seeks_that_draws_nothing_leaves_a_texture_for_the_last_seek() {
    let mut slots = Slots { values: [UNREAD; RING], written: 0 };
    let mut inbox = Inbox::default();
    // Rune drew nothing since the burst began, so the release fence stands still.
    let released = 0;
    for seek in 1..=4 * RING as u32 {
        // The decoder lands the seek and decodes its first pictures.
        inbox.flush();
        slots.reclaim(&mut inbox);
        for _ in 0..2 {
            let pts = slots.write(&inbox, released).unwrap_or_else(|| panic!("no texture for seek {seek}"));
            inbox.push(picture(seek, pts));
        }
        // The window is a seek ahead by then: it drops them as an earlier seek's, undrawn.
        assert!(inbox.take(seek + 1, Pick::First).is_none());
        slots.reclaim(&mut inbox);
    }
}

#[test]
fn publish_slot_keeps_sequence_and_slot_unchanged_when_signal_fails() {
    let mut seq = 4;
    let mut slot_value = UNREAD;
    // DXGI_ERROR_DEVICE_REMOVED (0x887A0005).
    let err = publish_slot(&mut seq, &mut slot_value, 5, Err(HResult(0x887A_0005_u32 as i32)))
        .expect_err("failed D3D11 Signal must fail the publish");
    assert!(err.starts_with("signal video fence:"), "unexpected error: {err}");
    assert_eq!(seq, 4);
    assert_eq!(slot_value, UNREAD);
    assert!(writable(1, slot_value, 4));

    assert_eq!(publish_slot(&mut seq, &mut slot_value, 5, Ok(())), Ok(5));
    assert_eq!(seq, 5);
    assert_eq!(slot_value, 5);
}

#[test]
fn pack_nv12_into_reuses_allocation_and_concatenates_planes() {
    let mut scratch = Vec::new();
    let y1 = [0x11u8; 64];
    let uv1 = [0x22u8; 32];
    pack_nv12_into(&mut scratch, &y1, &uv1);
    assert_eq!(scratch.len(), y1.len() + uv1.len());
    assert_eq!(&scratch[..y1.len()], &y1);
    assert_eq!(&scratch[y1.len()..], &uv1);
    let ptr = scratch.as_ptr();
    let cap = scratch.capacity();

    let y2 = [0x33u8; 64];
    let uv2 = [0x44u8; 32];
    pack_nv12_into(&mut scratch, &y2, &uv2);
    assert_eq!(scratch.as_ptr(), ptr);
    assert_eq!(scratch.capacity(), cap);
    assert_eq!(&scratch[..y2.len()], &y2);
    assert_eq!(&scratch[y2.len()..], &uv2);

    let y3 = [0x55u8; 8];
    let uv3 = [0x66u8; 4];
    pack_nv12_into(&mut scratch, &y3, &uv3);
    assert_eq!(scratch.as_ptr(), ptr);
    assert_eq!(scratch.capacity(), cap);
    assert_eq!(&scratch[..y3.len()], &y3);
    assert_eq!(&scratch[y3.len()..], &uv3);
}

#[test]
fn pack_nv12_into_shrinks_only_above_hysteresis_and_floor() {
    let floor = UPLOAD_SCRATCH_MIN_CAP;
    let big_y = vec![0xA1u8; floor * 4];
    let big_uv = vec![0xB2u8; floor * 2];
    let mut scratch = Vec::new();
    pack_nv12_into(&mut scratch, &big_y, &big_uv);
    let big_ptr = scratch.as_ptr();
    let big_cap = scratch.capacity();
    assert!(big_cap >= big_y.len() + big_uv.len());

    // Stay within 2x of the requested size: capacity and pointer are preserved.
    let mid_y = &big_y[..floor * 3];
    let mid_uv = &big_uv[..floor];
    pack_nv12_into(&mut scratch, mid_y, mid_uv);
    assert_eq!(scratch.as_ptr(), big_ptr);
    assert_eq!(scratch.capacity(), big_cap);
    assert_eq!(&scratch[..mid_y.len()], mid_y);
    assert_eq!(&scratch[mid_y.len()..], mid_uv);

    // Drop below half of current capacity (and still above the 256 KiB floor): shrink to fit.
    let small_y = &big_y[..floor];
    let small_uv = &big_uv[..floor / 2];
    let small_need = small_y.len() + small_uv.len();
    pack_nv12_into(&mut scratch, small_y, small_uv);
    assert!(scratch.capacity() < big_cap);
    assert!(scratch.capacity() >= small_need && scratch.capacity() <= small_need * 2);
    assert_eq!(&scratch[..small_y.len()], small_y);
    assert_eq!(&scratch[small_y.len()..], small_uv);

    // Empty pack drops an allocation above the floor.
    pack_nv12_into(&mut scratch, &[], &[]);
    assert!(scratch.is_empty());
    assert_eq!(scratch.capacity(), 0);

    // At the 256 KiB floor, shrinking to a tiny payload does not reallocate.
    let mut floored = Vec::new();
    pack_nv12_into(&mut floored, &big_y[..floor], &[]);
    let floor_ptr = floored.as_ptr();
    let floor_cap = floored.capacity();
    pack_nv12_into(&mut floored, &[7u8; 12], &[9u8; 4]);
    assert_eq!(floored.as_ptr(), floor_ptr);
    assert_eq!(floored.capacity(), floor_cap);
    assert_eq!(&floored[..12], &[7u8; 12]);
    assert_eq!(&floored[12..], &[9u8; 4]);
}
