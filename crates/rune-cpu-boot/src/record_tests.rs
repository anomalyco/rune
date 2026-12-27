use std::borrow::Cow;

use bytemuck::Zeroable;

use super::super::{Image, Scene, Target, paint};
use super::{
    Budget, INSTANCE_BYTES, MAX_FRAME_BYTES, MAX_FRAME_DIM, MAX_GLYPH_PAGES, MAX_IMAGE_BYTES,
    MAX_IMAGE_DIM, MAX_IMAGE_PAGES, MAX_INSTANCES, Recording, charge_budget, checked_frame_bytes,
    checked_image_bytes, encode, glyph_page_bytes, try_copy_instances, try_vec_with_capacity,
};
use rune_paint::{Instance, KIND_RECT, NO_CLIP, SpatialNode};

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn header_prefix(size: (u32, u32), clear: [f32; 4], lcd: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(44);
    out.extend_from_slice(b"RCB1");
    push_u32(&mut out, size.0);
    push_u32(&mut out, size.1);
    for c in clear {
        push_u32(&mut out, c.to_bits());
    }
    push_u32(&mut out, u32::from(lcd));
    out
}

fn minimal_recording(size: (u32, u32)) -> Vec<u8> {
    let mut out = header_prefix(size, [0.0, 0.0, 0.0, 1.0], false);
    push_u32(&mut out, 0); // instances
    push_u32(&mut out, 0); // glyph pages
    push_u32(&mut out, 0); // images
    out
}

fn recording_with_raw_images(count: u32, images: &[(u32, u32, &[u8])]) -> Vec<u8> {
    let mut out = header_prefix((16, 16), [0.0; 4], false);
    push_u32(&mut out, 0); // instances
    push_u32(&mut out, 0); // glyph pages
    push_u32(&mut out, count);
    for &(w, h, data) in images {
        push_u32(&mut out, w);
        push_u32(&mut out, h);
        out.extend_from_slice(data);
    }
    out
}

#[test]
fn round_trip_preserves_valid_playback_and_inactive_image_gaps() {
    let rect = Instance {
        rect: [1.0, 1.0, 5.0, 4.0],
        fill: [0.8, 0.2, 0.1, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    };
    let instances = [rect];
    let px = [10u8, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255];
    let scene = Scene {
        instances: &instances,
        glyph_pages: std::iter::empty().collect(),
        outlines: None,
        images: [
            // Inactive emptied ImageAtlas page retains its width with empty pixel data.
            Image::untracked(1024, Cow::Borrowed(&[])),
            Image::untracked(0, Cow::Borrowed(&[])),
            Image::untracked(2, Cow::Borrowed(&px)),
        ]
        .into_iter()
        .collect(),
        size: (8, 6),
        clear: [0.2, 0.4, 0.6, 1.0],
        lcd: true,
        srgb_blend: true,
        native_surfaces: false,
        compositor: false,
        smoothing: None,
        atlas_resets: 0,
        fade_stops: [0.0; 2],
        backdrop_filters: &[],
        backdrop_filter_offset: 0,
        effect_backdrops: &[],
        root_instances: &instances,
        root_index_offset: 0,
        origin: [0.0; 2],
        in_layer: false,
        effects_unchanged: false,
        cpu_effects: false,
        degraded: false,
        dither: false,
        spatial_nodes: &[SpatialNode::IDENTITY],
        sw_fx: crate::software_fx::SoftwareFx::default(),
    };

    let encoded = encode(&scene);
    // Decode from an unaligned offset to verify alignment-independent instance copy.
    let mut shifted = Vec::with_capacity(encoded.len() + 1);
    shifted.push(0xAA);
    shifted.extend_from_slice(&encoded);
    let decoded = Recording::decode(&shifted[1..]).expect("valid recording decodes");

    assert_eq!(decoded.size(), (8, 6));
    assert!(decoded.lcd);
    assert_eq!(decoded.clear.map(f32::to_bits), scene.clear.map(f32::to_bits));
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(decoded.instances()),
        bytemuck::cast_slice::<Instance, u8>(&instances),
    );
    assert_eq!(decoded.images.len(), 3);
    assert_eq!(decoded.images[0], (1024, Vec::new()));
    assert_eq!(decoded.images[1], (0, Vec::new()));
    assert_eq!(decoded.images[2], (2, px.to_vec()));

    let mut direct = vec![0u8; 8 * 6 * 4];
    let mut replayed = vec![0u8; 8 * 6 * 4];
    let _direct = paint(&scene, &mut Target::new(&mut direct, 8, 6), 1).expect("direct paint");
    let _replayed =
        paint(&decoded.scene(), &mut Target::new(&mut replayed, 8, 6), 1).expect("replayed paint");
    assert_eq!(direct, replayed, "decoded scene paints byte-for-byte identically");
}

#[test]
fn rejects_bad_magic_and_truncated_headers() {
    let valid = minimal_recording((8, 8));
    assert!(Recording::decode(&valid).is_some());
    for len in 0..valid.len() {
        assert!(Recording::decode(&valid[..len]).is_none(), "prefix length {len} must fail");
    }
    for bad in [b"RCB0", b"RCB2", b"\0\0\0\0", b"XXXX"] {
        let mut mutated = valid.clone();
        mutated[..4].copy_from_slice(bad);
        assert!(Recording::decode(&mutated).is_none(), "magic {bad:?} must fail");
    }
}

#[test]
fn rejects_zero_overflow_u32_max_and_huge_frame_dimensions() {
    let invalid = [
        (0, 0),
        (0, 16),
        (16, 0),
        (MAX_FRAME_DIM + 1, 1),
        (1, MAX_FRAME_DIM + 1),
        (MAX_FRAME_DIM, MAX_FRAME_DIM), // 1 GiB > MAX_FRAME_BYTES
        (MAX_FRAME_DIM, 4097),          // 256 MiB + 64 KiB > MAX_FRAME_BYTES
        (0x1_0000, 0x1_0000),           // wraps w * h to 0 in u32
        (0x4000_0000, 1),               // wraps w * h * 4 to 0 in u32
        (1, 0x4000_0000),
        (u32::MAX, 1),
        (1, u32::MAX),
        (u32::MAX, u32::MAX),
    ];
    for dims in invalid {
        let buf = minimal_recording(dims);
        assert!(Recording::decode(&buf).is_none(), "frame size {dims:?} must be rejected");
    }

    // Valid exact boundary dimensions still decode with zero allocations for empty payloads.
    for valid in [(1, 1), (8192, 8192), (MAX_FRAME_DIM, 4096)] {
        assert_eq!(
            checked_frame_bytes(valid.0, valid.1, &Budget::DEFAULT),
            Some(valid.0 as usize * valid.1 as usize * 4),
        );
        let buf = minimal_recording(valid);
        let rec = Recording::decode(&buf).expect("boundary frame size must decode");
        assert_eq!(rec.size(), valid);
    }
    assert_eq!(8192usize * 8192 * 4, MAX_FRAME_BYTES);
}

#[test]
fn rejects_invalid_overflowing_and_oversized_image_dimensions() {
    let dummy = [0x55u8; 16];
    let invalid = [
        (0, 1),
        (0, 16),
        (0, u32::MAX),
        (u32::MAX, 0),
        (MAX_IMAGE_DIM + 1, 0),
        (MAX_IMAGE_DIM + 1, 1),
        (1, MAX_IMAGE_DIM + 1),
        (MAX_IMAGE_DIM, MAX_IMAGE_DIM), // 1 GiB > MAX_IMAGE_BYTES
        (0x1_0000, 0x1_0000),           // wraps w * h to 0 in u32
        (0x4000_0000, 1),               // wraps w * h * 4 to 0 in u32
        (1, 0x4000_0000),
        (65_536, 16_384),               // wraps w * h * 4 to 0 in u32
        (0x4000_0001, 1),               // wraps w * h * 4 to 4 in u32
        (0x8000_0001, 2),               // wraps w * h * 4 to 8 in u32
        (u32::MAX, 1),
        (1, u32::MAX),
        (u32::MAX, u32::MAX),
    ];
    for (w, h) in invalid {
        let buf = recording_with_raw_images(1, &[(w, h, &dummy)]);
        assert!(Recording::decode(&buf).is_none(), "image size ({w}, {h}) must be rejected");
    }

    // Valid first image followed by a malformed or truncated second image must return None.
    let valid_px = [0x11u8; 2 * 2 * 4];
    let mixed = recording_with_raw_images(2, &[(2, 2, &valid_px), (0x1_0000, 0x1_0000, &[])]);
    assert!(Recording::decode(&mixed).is_none());

    let truncated = recording_with_raw_images(2, &[(2, 2, &valid_px), (4, 4, &[0u8; 63])]);
    assert!(Recording::decode(&truncated).is_none());
    assert_eq!(8192usize * 8192 * 4, MAX_IMAGE_BYTES);
}

#[test]
fn checked_dimension_helpers_catch_usize_multiplication_overflow() {
    let unbounded = Budget {
        max_frame_dim: u32::MAX,
        max_frame_bytes: usize::MAX,
        max_image_dim: u32::MAX,
        max_image_bytes: usize::MAX,
        ..Budget::DEFAULT
    };
    // These overflow both 32-bit and 64-bit `usize` during `w * h * 4`.
    for (w, h) in [(u32::MAX, u32::MAX), (1 << 31, 1 << 31), (u32::MAX, 0x4000_0001)] {
        assert_eq!(checked_frame_bytes(w, h, &unbounded), None);
        assert_eq!(checked_image_bytes(w, h, &unbounded), None);
    }
}

#[test]
fn rejects_overflowing_unbounded_and_truncated_section_counts() {
    // Instance count overflow / over-budget / truncated.
    for bad_count in [
        u32::MAX,
        0x0200_0000, // wraps count * 128 to 0 in u32
        0x0200_0001, // wraps count * 128 to 128 in u32
        (MAX_INSTANCES as u32) + 1,
        2,
    ] {
        let mut buf = header_prefix((16, 16), [0.0; 4], false);
        push_u32(&mut buf, bad_count);
        buf.extend_from_slice(&[0u8; INSTANCE_BYTES]);
        push_u32(&mut buf, 0); // glyph pages
        push_u32(&mut buf, 0); // images
        assert!(Recording::decode(&buf).is_none(), "instance count {bad_count} must fail");
    }

    // Exact instance bytes present but trailing glyph/image count headers missing.
    let mut missing_counts = header_prefix((16, 16), [0.0; 4], false);
    push_u32(&mut missing_counts, 1);
    missing_counts.extend_from_slice(&[0u8; INSTANCE_BYTES]);
    push_u32(&mut missing_counts, 0); // only glyph count; image count missing
    assert!(Recording::decode(&missing_counts).is_none());

    // Glyph page count overflow / over-budget / truncated.
    for bad_pages in [
        u32::MAX,
        0x0000_0400, // wraps count * 4 MiB to 0 in u32
        0x0000_0401,
        (MAX_GLYPH_PAGES as u32) + 1,
        1,
    ] {
        let mut buf = header_prefix((16, 16), [0.0; 4], false);
        push_u32(&mut buf, 0); // instances
        push_u32(&mut buf, bad_pages);
        buf.extend_from_slice(&[0u8; 32]);
        push_u32(&mut buf, 0); // images
        assert!(Recording::decode(&buf).is_none(), "glyph pages {bad_pages} must fail");
    }

    // Image page count huge without backing bytes (previously panicked in Vec::with_capacity).
    for bad_images in [u32::MAX, 0x2000_0000, (MAX_IMAGE_PAGES as u32) + 1, 2] {
        let buf = recording_with_raw_images(bad_images, &[(0, 0, &[])]);
        assert!(Recording::decode(&buf).is_none(), "image count {bad_images} must fail");
    }

    // Image page count exceeds MAX_IMAGE_PAGES even when every `(0, 0)` header is present.
    let over_cap = MAX_IMAGE_PAGES + 1;
    let mut spam = header_prefix((16, 16), [0.0; 4], false);
    push_u32(&mut spam, 0); // instances
    push_u32(&mut spam, 0); // glyph pages
    push_u32(&mut spam, over_cap as u32);
    for _ in 0..over_cap {
        push_u32(&mut spam, 0);
        push_u32(&mut spam, 0);
    }
    assert!(Recording::decode(&spam).is_none(), "image count above MAX_IMAGE_PAGES must fail");
}

#[test]
fn glyph_page_round_trip_and_missing_image_count_rejection() {
    let page_bytes = glyph_page_bytes().expect("ATLAS_SIZE^2 fits in usize");
    let mut buf = header_prefix((16, 16), [0.0; 4], false);
    push_u32(&mut buf, 0); // instances
    push_u32(&mut buf, 1); // glyph pages
    let mut page = vec![0u8; page_bytes];
    page[0] = 0x42;
    page[page_bytes - 1] = 0x99;
    buf.extend_from_slice(&page);

    // Truncated before the trailing image_count u32.
    assert!(Recording::decode(&buf).is_none());

    push_u32(&mut buf, 0); // images
    let rec = Recording::decode(&buf).expect("single glyph page decodes");
    assert_eq!(rec.glyph_pages.len(), 1);
    assert_eq!(rec.glyph_pages[0].len(), page_bytes);
    assert_eq!(rec.glyph_pages[0][0], 0x42);
    assert_eq!(rec.glyph_pages[0][page_bytes - 1], 0x99);
}

#[test]
fn enforces_recording_budget_and_fallible_reservations() {
    let px = [7u8; 4 * 4 * 4]; // 64 bytes
    let buf = recording_with_raw_images(1, &[(4, 4, &px)]);
    assert!(Recording::decode_with_budget(&buf, &Budget::DEFAULT).is_some());

    let tight_bytes = Budget { max_bytes: buf.len() - 1, ..Budget::DEFAULT };
    assert!(Recording::decode_with_budget(&buf, &tight_bytes).is_none());

    let tight_img_bytes = Budget { max_image_bytes: px.len() - 1, ..Budget::DEFAULT };
    assert!(Recording::decode_with_budget(&buf, &tight_img_bytes).is_none());

    let tight_img_dim = Budget { max_image_dim: 3, ..Budget::DEFAULT };
    assert!(Recording::decode_with_budget(&buf, &tight_img_dim).is_none());

    let tight_img_pages = Budget { max_image_pages: 0, ..Budget::DEFAULT };
    assert!(Recording::decode_with_budget(&buf, &tight_img_pages).is_none());

    let tight_frame_dim = Budget { max_frame_dim: 15, ..Budget::DEFAULT };
    assert!(Recording::decode_with_budget(&buf, &tight_frame_dim).is_none());

    let tight_frame_bytes = Budget { max_frame_bytes: 16 * 16 * 4 - 1, ..Budget::DEFAULT };
    assert!(Recording::decode_with_budget(&buf, &tight_frame_bytes).is_none());

    let mut two_inst = header_prefix((8, 8), [0.0; 4], false);
    push_u32(&mut two_inst, 2);
    two_inst.extend_from_slice(&[0u8; INSTANCE_BYTES * 2]);
    push_u32(&mut two_inst, 0);
    push_u32(&mut two_inst, 0);
    let tight_inst = Budget { max_instances: 1, ..Budget::DEFAULT };
    assert!(Recording::decode_with_budget(&two_inst, &tight_inst).is_none());
    assert!(Recording::decode_with_budget(&two_inst, &Budget::DEFAULT).is_some());

    let mut used = usize::MAX;
    assert!(charge_budget(&mut used, 1, usize::MAX).is_none());
    assert!(try_vec_with_capacity::<u8>(usize::MAX).is_none());
    assert!(try_vec_with_capacity::<(u32, Vec<u8>)>(isize::MAX as usize).is_none());
    assert!(try_copy_instances(usize::MAX, &[]).is_none());
}

#[test]
fn encode_handles_extreme_image_width_without_overflow_and_decode_rejects_it() {
    let scene = Scene {
        instances: &[],
        glyph_pages: std::iter::empty().collect(),
        outlines: None,
        images: [Image::untracked(u32::MAX, Cow::Borrowed(&[]))]
            .into_iter()
            .collect(),
        size: (8, 8),
        clear: [0.0; 4],
        lcd: false,
        srgb_blend: true,
        native_surfaces: false,
        compositor: false,
        smoothing: None,
        atlas_resets: 0,
        fade_stops: [0.0; 2],
        backdrop_filters: &[],
        backdrop_filter_offset: 0,
        effect_backdrops: &[],
        root_instances: &[],
        root_index_offset: 0,
        origin: [0.0; 2],
        in_layer: false,
        effects_unchanged: false,
        cpu_effects: false,
        degraded: false,
        dither: false,
        spatial_nodes: &[SpatialNode::IDENTITY],
        sw_fx: crate::software_fx::SoftwareFx::default(),
    };
    let encoded = encode(&scene);
    assert!(Recording::decode(&encoded).is_none());
}
