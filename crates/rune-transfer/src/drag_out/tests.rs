use super::*;

#[test]
fn threshold_is_straight_line_travel_beyond_the_platform_distance() {
    let t = DRAG_THRESHOLD;
    assert!(!past_threshold((10.0, 10.0), (10.0, 10.0), t));
    assert!(!past_threshold((10.0, 10.0), (10.0 + t, 10.0), t), "exactly the threshold doesn't start");
    assert!(past_threshold((10.0, 10.0), (10.0 + t + 0.1, 10.0), t));
    let d = t * 0.75;
    assert!(past_threshold((0.0, 0.0), (d, d), t), "diagonal travel counts its length");
}

#[test]
fn a_drag_item_collects_files_image_and_text() {
    let item = DragItem::new().file("/a.png").file("/b.txt").text("hello").png(vec![1, 2, 3]);
    assert_eq!(item.paths(), [PathBuf::from("/a.png"), PathBuf::from("/b.txt")]);
    assert_eq!(item.plain_text(), Some("hello"));
    assert_eq!(item.png_data(), Some(&[1u8, 2, 3][..]));
    assert!(!item.allows_move() && item.drag_image().is_none() && !item.is_empty());
    assert!(DragItem::new().is_empty());
    assert!(DragItem::new().allow_move().allows_move());
}

#[test]
fn a_drag_offers_copy_unless_told_otherwise() {
    let item = DragItem::new();
    assert!(
        item.offers(DragOperation::Copy)
            && !item.offers(DragOperation::Move)
            && !item.offers(DragOperation::Link)
            && !item.offers(DragOperation::Ask)
    );
    let item = DragItem::new().allow_move();
    assert!(item.offers(DragOperation::Copy) && item.offers(DragOperation::Move));
    let item = DragItem::new().operation(DragOperation::Move);
    assert!(!item.offers(DragOperation::Copy) && item.offers(DragOperation::Move) && item.allows_move());
    let item = DragItem::new().operation(DragOperation::Link).allow(DragOperation::Copy);
    assert!(item.offers(DragOperation::Copy) && item.offers(DragOperation::Link) && !item.offers(DragOperation::Move));
    let item = DragItem::new().allow_move().allow(DragOperation::Ask);
    assert!(item.offers(DragOperation::Ask));
    assert_eq!(item.operations(), DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK);
    let ask_only = DragItem::new().operation(DragOperation::Ask);
    assert_eq!(ask_only.operations(), DragOperations::ASK);
    assert!(ask_only.offers(DragOperation::Ask) && !ask_only.offers(DragOperation::Copy));
}

#[test]
fn drag_operations_ask_bitmask_and_resolve_behave_cleanly() {
    assert!(!DragOperations::ASK.is_empty());
    assert!(DragOperations::ASK.contains(DragOperation::Ask));
    assert!(!DragOperations::ALL.contains(DragOperation::Ask));
    assert_eq!(DragOperations::from(DragOperation::Ask), DragOperations::ASK);
    assert_eq!(
        (DragOperations::COPY | DragOperations::ASK).intersection(DragOperations::ASK),
        DragOperations::ASK,
    );
    assert_eq!(DragOperations::ASK.resolve(rune_edit::Mods::default()), Some(DragOperation::Ask));
    assert_eq!(
        (DragOperations::COPY | DragOperations::ASK).resolve(rune_edit::Mods::default()),
        Some(DragOperation::Copy),
    );
    assert_eq!(
        (DragOperations::MOVE | DragOperations::ASK).resolve(rune_edit::Mods { shift: true, ..rune_edit::Mods::default() }),
        Some(DragOperation::Move),
    );
}

#[test]
fn drag_image_frames_start_over_the_element_or_under_the_pointer() {
    let rect = [20.0, 40.0, 200.0, 32.0];
    let press = (50.0, 60.0);
    let image = DragImage::rgba(1, 1, &[0; 4]).unwrap();
    assert_eq!(image.frame(rect, press, (64.0, 64.0)), [18.0, 28.0, 64.0, 64.0], "a supplied picture is centred under the press");
    assert_eq!(image.clone().size(10.0, 20.0).frame(rect, press, (64.0, 64.0)), [45.0, 50.0, 10.0, 20.0]);
    assert_eq!(image.clone().over_element().frame(rect, press, (64.0, 64.0)), rect, "over_element fills the element's bounds");
    assert_eq!(image.clone().size(10.0, 12.0).over_element().frame(rect, press, (64.0, 64.0)), [20.0, 40.0, 10.0, 12.0], "an explicit size wins");
    assert_eq!(image.over_element().frame([5.0, 5.0, 0.0, 0.0], press, (1.0, 1.0)), [5.0, 5.0, 1.0, 1.0], "never an empty frame");
}

#[test]
fn the_snapshot_frame_is_its_pixel_aligned_crop() {
    let mut image = DragImage::rgba(41, 21, &[0; 41 * 21 * 4]).unwrap().size(20.5, 10.5);
    image.placement = Placement::At(10.0, 5.0);
    assert_eq!(image.frame([10.2, 5.3, 20.0, 10.0], (0.0, 0.0), (41.0, 21.0)), [10.0, 5.0, 20.5, 10.5]);
}

#[test]
fn drag_image_frame_preserves_non_finite_sizes_across_placements() {
    let rect = [20.0, 40.0, 200.0, 32.0];
    let press = (50.0, 60.0);
    let natural = (64.0, 64.0);
    let base = DragImage::rgba(1, 1, &[0; 4]).unwrap();

    for (w, h) in [
        (f32::NAN, 10.0),
        (10.0, f32::NAN),
        (f32::INFINITY, 10.0),
        (10.0, f32::NEG_INFINITY),
    ] {
        let sized = base.clone().size(w, h);
        let ptr = sized.frame(rect, press, natural);
        assert_eq!(ptr[2].is_finite(), w.is_finite(), "Pointer width ({w}, {h})");
        assert_eq!(ptr[3].is_finite(), h.is_finite(), "Pointer height ({w}, {h})");

        let elem = sized.clone().over_element().frame(rect, press, natural);
        assert_eq!(elem[2].is_finite(), w.is_finite(), "Element width ({w}, {h})");
        assert_eq!(elem[3].is_finite(), h.is_finite(), "Element height ({w}, {h})");

        let hot = sized.clone().hotspot(4.0, 6.0).frame(rect, press, natural);
        assert_eq!(hot[2].is_finite(), w.is_finite(), "Hotspot width ({w}, {h})");
        assert_eq!(hot[3].is_finite(), h.is_finite(), "Hotspot height ({w}, {h})");

        #[cfg(not(target_arch = "wasm32"))]
        {
            let at = sized.at_origin(10.0, 5.0).frame(rect, press, natural);
            assert_eq!(at[2].is_finite(), w.is_finite(), "At width ({w}, {h})");
            assert_eq!(at[3].is_finite(), h.is_finite(), "At height ({w}, {h})");
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn align_snapshot_to_bounds_shifts_only_after_handoff() {
    let rect = [10.0, 10.0, 80.0, 40.0];
    let mut normal = DragImage::rgba(4, 4, &[255; 64]).unwrap().size(80.0, 40.0);
    normal.placement = Placement::At(10.0, 10.0);
    normal.align_snapshot_to_bounds(rect, rect, (25.0, 25.0));
    assert_eq!(normal.placement, Placement::At(10.0, 10.0), "normal drag keeps pixel-aligned At");

    let mut handed = DragImage::rgba(4, 4, &[255; 64]).unwrap().size(80.0, 40.0);
    handed.placement = Placement::At(10.0, 10.0);
    let handoff_bounds = [225.0, 35.0, 80.0, 40.0];
    handed.align_snapshot_to_bounds(rect, handoff_bounds, (240.0, 50.0));
    assert_eq!(handed.placement, Placement::Element, "handoff moves snapshot to shifted bounds");
    assert_eq!(handed.frame(handoff_bounds, (240.0, 50.0), (80.0, 40.0)), handoff_bounds);
}

#[cfg(feature = "png")]
#[test]
fn an_opaque_backing_fills_transparent_pixels_and_keeps_opaque_ones() {
    let image = DragImage::rgba(3, 1, &[255, 0, 0, 255, 0, 0, 0, 0, 255, 255, 255, 128]).unwrap().size(3.0, 1.0).over_element();
    let flat = image.over(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }).unwrap();
    assert_eq!((flat.points(), flat.placement), (Some((3.0, 1.0)), Placement::Element), "size and placement survive");
    let rgba = rune_image::png_rgba8(flat.png_data()).unwrap();
    assert_eq!(rgba.get_pixel(0, 0).0, [255, 0, 0, 255]);
    assert_eq!(rgba.get_pixel(1, 0).0, [0, 0, 255, 255]);
    let half = rgba.get_pixel(2, 0).0;
    assert_eq!(half[3], 255);
    assert!(half[0] == half[1] && half[0] > 150 && half[2] == 255, "half white over blue, mixed in linear light: {half:?}");
}

#[test]
fn the_picture_is_the_items_image_else_the_snapshot_over_the_backing() {
    let snap = DragImage::rgba(1, 1, &[0, 0, 0, 0]).unwrap();
    let own = DragImage::rgba(1, 1, &[1, 2, 3, 255]).unwrap();
    assert_eq!(picture(&DragItem::new(), Some(snap.clone())), Some(snap.clone()));
    assert_eq!(picture(&DragItem::new().image(own.clone()), Some(snap.clone())), Some(own));
    assert_eq!(picture(&DragItem::new(), None), None);
    #[cfg(feature = "png")]
    {
        let flat = picture(&DragItem::new().opaque(Color::WHITE), Some(snap)).unwrap();
        assert_eq!(rune_image::png_rgba8(flat.png_data()).unwrap().get_pixel(0, 0).0, [255, 255, 255, 255]);
    }
    #[cfg(not(feature = "png"))]
    {
        assert_eq!(picture(&DragItem::new().opaque(Color::WHITE), Some(snap.clone())), Some(snap));
    }
}

#[test]
fn rgba_encodes_png_and_rejects_a_wrong_length() {
    let item = DragItem::new().rgba(1, 1, &[255, 0, 0, 255]);
    let png = item.png_data().unwrap();
    assert_eq!(&png[1..4], b"PNG");
    assert!(DragItem::new().rgba(2, 2, &[0; 4]).png_data().is_none());
    assert!(DragImage::rgba(0, 0, &[]).is_none());
    assert_eq!(DragImage::rgba(1, 1, &[0; 4]).unwrap().size(8.0, 8.0).points(), Some((8.0, 8.0)));
}



#[test]
fn custom_data_preserves_order_and_replaces_in_place() {
    let item = DragItem::new()
        .data("text/uri-list", "sftp://host/a.txt\r\n")
        .data("x-special/gnome-copied-files", "copy\nsftp://host/a.txt")
        .data("application/x-kde-cutselection", b"0".as_slice())
        .data("application/x-app-drag-id", b"id-1".as_slice())
        .data("x-special/gnome-copied-files", "cut\nsftp://host/a.txt");

    assert!(!item.is_empty());
    let entries: Vec<(&str, &[u8])> = item.custom_data().collect();
    assert_eq!(item.custom_data().len(), 4);
    assert_eq!(entries, [
        ("text/uri-list", b"sftp://host/a.txt\r\n".as_slice()),
        ("x-special/gnome-copied-files", b"cut\nsftp://host/a.txt".as_slice()),
        ("application/x-kde-cutselection", b"0".as_slice()),
        ("application/x-app-drag-id", b"id-1".as_slice()),
    ]);
    assert_eq!(item.data_for("x-special/gnome-copied-files"), Some(b"cut\nsftp://host/a.txt".as_slice()));
    assert_eq!(item.data_for("text/plain"), None);

    // An empty byte payload is still a valid custom entry and makes the item non-empty.
    let marker = DragItem::new().data("application/x-marker", b"".as_slice());
    assert!(!marker.is_empty());
    assert_eq!(marker.data_for("application/x-marker"), Some(b"".as_slice()));
}

#[test]
fn custom_data_validates_mime_strings() {
    let max_ok = "a".repeat(255);
    let too_long = "a".repeat(256);
    let item = DragItem::new()
        .data("", b"x".as_slice())
        .data(" text/plain", b"x".as_slice())
        .data("text/plain ", b"x".as_slice())
        .data("text/plain\0", b"x".as_slice())
        .data("text/plain\n", b"x".as_slice())
        .data("text/plain\r", b"x".as_slice())
        .data("text/plain\t", b"x".as_slice())
        .data("text/plain\x1f", b"x".as_slice())
        .data("text/plain\x7f", b"x".as_slice())
        .data("text/caf\u{00e9}", b"x".as_slice())
        .data(too_long, b"x".as_slice());
    assert!(item.is_empty(), "all invalid MIME entries must be ignored");
    assert_eq!(item.custom_data().len(), 0);

    let ok = DragItem::new()
        .data(&max_ok, b"ok".as_slice())
        .data("text/plain; charset=utf-8", b"hello".as_slice());
    assert_eq!(ok.custom_data().len(), 2);
    assert_eq!(ok.data_for(&max_ok), Some(b"ok".as_slice()));
    assert_eq!(ok.data_for("text/plain; charset=utf-8"), Some(b"hello".as_slice()));
}

#[test]
fn custom_data_enforces_entry_and_byte_bounds() {
    let mut item = DragItem::new();
    for i in 0..MAX_CUSTOM_DATA_ENTRIES {
        item = item.data(format!("application/x-entry-{i}"), [i as u8]);
    }
    assert_eq!(item.custom_data().len(), MAX_CUSTOM_DATA_ENTRIES);
    // The 65th distinct entry is ignored, while replacing an existing entry still works.
    item = item.data("application/x-overflow", b"nope".as_slice());
    assert_eq!(item.custom_data().len(), MAX_CUSTOM_DATA_ENTRIES);
    assert_eq!(item.data_for("application/x-overflow"), None);
    item = item.data("application/x-entry-0", b"updated".as_slice());
    assert_eq!(item.data_for("application/x-entry-0"), Some(b"updated".as_slice()));

    // Total byte bound: 32 MiB fits, +1 byte is rejected, in-place replacement subtracts old size.
    let half = MAX_CUSTOM_DATA_BYTES / 2;
    let sized = DragItem::new()
        .data("application/x-a", vec![1u8; half])
        .data("application/x-b", vec![2u8; MAX_CUSTOM_DATA_BYTES - half]);
    assert_eq!(sized.custom_data().len(), 2);
    let rejected_new = sized.clone().data("application/x-c", b"x".as_slice());
    assert_eq!(rejected_new.data_for("application/x-c"), None);
    // Replacing `a` with an oversized payload leaves `a` untouched.
    let rejected_replace = sized.clone().data("application/x-a", vec![9u8; half + 1]);
    assert_eq!(rejected_replace.data_for("application/x-a").map(<[u8]>::len), Some(half));
    assert_eq!(rejected_replace.data_for("application/x-a").unwrap()[0], 1);
    // Replacing `a` with a payload of the same size fits because the old `a` size is subtracted.
    let replaced = sized.data("application/x-a", vec![7u8; half]);
    assert_eq!(replaced.data_for("application/x-a").unwrap()[0], 7);
    assert_eq!(replaced.custom_data().len(), 2);
}

#[test]
fn try_insert_data_reports_rejection_reasons_and_leaves_item_intact() {
    let mut item = DragItem::new();
    let too_long = "a".repeat(256);
    for bad in [
        "",
        " text/plain",
        "text/plain ",
        "text/plain\0",
        "text/plain\n",
        "text/plain\x7f",
        "text/caf\u{00e9}",
        too_long.as_str(),
    ] {
        assert_eq!(item.try_insert_data(bad, b"x".as_slice()), Err(DragDataError::InvalidMime));
    }
    assert!(item.is_empty());

    // Single-entry one-byte overflow leaves the item empty.
    assert_eq!(
        item.try_insert_data("text/uri-list", vec![0u8; MAX_CUSTOM_DATA_BYTES + 1]),
        Err(DragDataError::TooLarge {
            len: MAX_CUSTOM_DATA_BYTES + 1,
            used: 0,
            limit: MAX_CUSTOM_DATA_BYTES,
        })
    );
    assert!(item.is_empty());

    // Exact fit across two entries succeeds; a one-byte third entry fails without losing either.
    let half = MAX_CUSTOM_DATA_BYTES / 2;
    let rest = MAX_CUSTOM_DATA_BYTES - half;
    item.try_insert_data("application/x-a", vec![1u8; half]).unwrap();
    item.try_insert_data("application/x-b", vec![2u8; rest]).unwrap();
    assert_eq!(
        item.try_insert_data("application/x-c", b"x".as_slice()),
        Err(DragDataError::TooLarge {
            len: 1,
            used: MAX_CUSTOM_DATA_BYTES,
            limit: MAX_CUSTOM_DATA_BYTES,
        })
    );
    assert_eq!(item.data_for("application/x-c"), None);

    // Failed replacement of an existing entry preserves its old bytes, order, and sibling entries.
    assert_eq!(
        item.try_insert_data("application/x-a", vec![9u8; half + 1]),
        Err(DragDataError::TooLarge {
            len: half + 1,
            used: rest,
            limit: MAX_CUSTOM_DATA_BYTES,
        })
    );
    let mimes: Vec<&str> = item.custom_data().map(|(m, _)| m).collect();
    assert_eq!(mimes, ["application/x-a", "application/x-b"]);
    assert_eq!(item.data_for("application/x-a").map(<[u8]>::len), Some(half));
    assert_eq!(item.data_for("application/x-a").unwrap()[0], 1);
    assert_eq!(item.data_for("application/x-b").unwrap()[0], 2);

    // Exact-fit replacement succeeds in place, and a zero-byte marker still fits at full budget.
    item.try_insert_data("application/x-a", vec![7u8; half]).unwrap();
    assert_eq!(item.data_for("application/x-a").unwrap()[0], 7);
    item.try_insert_data("application/x-marker", b"".as_slice()).unwrap();
    let mimes: Vec<&str> = item.custom_data().map(|(m, _)| m).collect();
    assert_eq!(mimes, ["application/x-a", "application/x-b", "application/x-marker"]);

    // Entry cap rejects the 65th distinct MIME while still allowing in-place replacement.
    let mut full = DragItem::new();
    for i in 0..MAX_CUSTOM_DATA_ENTRIES {
        full.try_insert_data(format!("application/x-entry-{i}"), [i as u8]).unwrap();
    }
    let err = full.try_insert_data("application/x-overflow", b"nope".as_slice()).unwrap_err();
    assert_eq!(err, DragDataError::TooManyEntries { limit: MAX_CUSTOM_DATA_ENTRIES });
    assert_eq!(full.custom_data().len(), MAX_CUSTOM_DATA_ENTRIES);
    assert_eq!(full.data_for("application/x-overflow"), None);
    full.try_insert_data("application/x-entry-0", b"updated".as_slice()).unwrap();
    assert_eq!(full.data_for("application/x-entry-0"), Some(b"updated".as_slice()));

    // Error messages and std::error::Error conformance.
    let as_err: &dyn std::error::Error = &err;
    assert!(as_err.to_string().contains(&MAX_CUSTOM_DATA_ENTRIES.to_string()));
    assert!(!DragDataError::InvalidMime.to_string().is_empty());
    let size_err = DragDataError::TooLarge { len: 4, used: 10, limit: 12 };
    assert!(size_err.to_string().contains("10/12"));
}

#[test]
fn drag_image_hotspot_places_frame_and_survives_backing() {
    let rect = [20.0, 40.0, 200.0, 32.0];
    let press = (50.0, 60.0);
    let image = DragImage::rgba(4, 4, &[255, 0, 0, 128].repeat(16)).unwrap();
    assert_eq!(image.hotspot_point(), None);
    assert_eq!(image.clone().over_element().hotspot_point(), None);

    let hot = image.clone().size(48.0, 48.0).hotspot(12.0, 18.0);
    assert_eq!(hot.hotspot_point(), Some((12.0, 18.0)));
    assert_eq!(hot.frame(rect, press, (64.0, 64.0)), [38.0, 42.0, 48.0, 48.0]);

    let natural_hot = image.clone().hotspot(5.0, 10.0);
    assert_eq!(natural_hot.frame(rect, press, (64.0, 32.0)), [45.0, 50.0, 64.0, 32.0]);

    let sanitized = image.clone().hotspot(f32::NAN, f32::INFINITY);
    assert_eq!(sanitized.hotspot_point(), Some((0.0, 0.0)));

    #[cfg(feature = "png")]
    {
        let flat = hot.over(Color::WHITE).unwrap();
        assert_eq!(flat.hotspot_point(), Some((12.0, 18.0)));
        assert_eq!(flat.frame(rect, press, (64.0, 64.0)), [38.0, 42.0, 48.0, 48.0]);
    }
    #[cfg(not(feature = "png"))]
    {
        assert!(hot.over(Color::WHITE).is_none());
    }
}


#[test]
fn encode_png_stored_emits_valid_png_chunks_without_codec_deps() {
    assert!(encode_png_stored(0, 1, &[]).is_none());
    assert!(encode_png_stored(1, 0, &[]).is_none());
    assert!(encode_png_stored(2, 2, &[0; 12]).is_none());

    let rgba = [255u8, 0, 128, 255, 10, 20, 30, 128];
    let bytes = encode_png_stored(2, 1, &rgba).expect("encode 2x1 stored PNG");
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(&bytes[12..16], b"IHDR");
    assert_eq!(u32::from_be_bytes(bytes[16..20].try_into().unwrap()), 2);
    assert_eq!(u32::from_be_bytes(bytes[20..24].try_into().unwrap()), 1);
    assert_eq!(bytes[24], 8); // 8-bit depth
    assert_eq!(bytes[25], 6); // RGBA color type

    // Walk top-level PNG chunks and verify sRGB + IDAT + IEND framing.
    let mut chunks = Vec::new();
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = bytes[pos + 4..pos + 8].try_into().unwrap();
        let next = pos + 12 + len;
        assert!(next <= bytes.len(), "truncated chunk {kind:?}");
        chunks.push((kind, &bytes[pos + 8..pos + 8 + len]));
        pos = next;
    }
    assert_eq!(pos, bytes.len());
    assert_eq!(chunks.iter().map(|(k, _)| k).collect::<Vec<_>>(), vec![b"IHDR", b"sRGB", b"IDAT", b"IEND"]);
    assert_eq!(chunks[1].1, &[0]); // Perceptual sRGB intent
    assert!(chunks[2].1.starts_with(&[0x78, 0x01])); // zlib stored header
}

#[cfg(feature = "png")]
#[test]
fn encode_png_stored_roundtrips_small_and_multiblock_rgba_images() {
    assert!(encode_png_stored(0, 1, &[]).is_none());
    assert!(encode_png_stored(1, 0, &[]).is_none());
    assert!(encode_png_stored(2, 2, &[0; 12]).is_none());

    // Small image covering transparent, semi-transparent, and opaque pixels.
    let small: Vec<u8> = vec![
        255, 0, 0, 0,
        0, 255, 0, 128,
        0, 0, 255, 255,
        12, 34, 56, 200,
        90, 120, 150, 255,
        200, 100, 50, 1,
    ];
    let bytes = encode_png_stored(3, 2, &small).expect("encode 3x2 stored PNG");
    let decoded = rune_image::png_rgba8(&bytes).expect("decode 3x2 stored PNG");
    assert_eq!(decoded.dimensions(), (3, 2));
    assert_eq!(decoded.into_raw(), small);

    // Multi-block deflate stream: 200x100 RGBA8 = 80,100 filtered bytes (> 65,535 stored block limit).
    let (w, h) = (200u32, 100u32);
    let mut big = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            big.extend_from_slice(&[
                ((x * 7 + y * 3) & 0xff) as u8,
                ((x * 11 + y * 5) & 0xff) as u8,
                ((x ^ y) & 0xff) as u8,
                if (x + y) % 5 == 0 { 128 } else { 255 },
            ]);
        }
    }
    let big_png = encode_png_stored(w, h, &big).expect("encode 200x100 stored PNG");
    let info = rune_codecs::png::read_info(&big_png, rune_codecs::DecodeLimits::default())
        .expect("read multi-block stored PNG header");
    assert_eq!(info.srgb, Some(rune_codecs::png::SrgbIntent::Perceptual));
    let decoded = rune_image::png_rgba8(&big_png).expect("decode multi-block stored PNG");
    assert_eq!(decoded.dimensions(), (w, h));
    assert_eq!(decoded.into_raw(), big);
}

#[cfg(feature = "png")]
#[test]
fn encode_png_emits_perceptual_srgb_and_roundtrips() {
    let rgba = [255u8, 0, 128, 255, 10, 20, 30, 0];
    let encoded = encode_png(2, 1, &rgba).expect("encode 2x1 PNG");
    let decoded = rune_codecs::png::decode_rgba8(&encoded, rune_codecs::DecodeLimits::default())
        .expect("decode 2x1 PNG");
    assert_eq!((decoded.info.width, decoded.info.height), (2, 1));
    assert_eq!(decoded.info.srgb, Some(rune_codecs::png::SrgbIntent::Perceptual));
    assert_eq!(decoded.pixels, rgba);
}

#[test]
fn on_image_gets_the_items_own_picture_else_the_snapshot() {
    use std::sync::Mutex;
    let seen: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    let sink = seen.clone();
    let item = DragItem::new().text("row").on_image(move |image| sink.lock().unwrap().push(image.png_data().to_vec()));
    item.image_shown(Some(&DragImage::png(vec![2])));
    item.image_shown(None);
    item.clone().image(DragImage::png(vec![1])).image_shown(Some(&DragImage::png(vec![2])));
    assert_eq!(*seen.lock().unwrap(), [vec![2], vec![1]], "the snapshot, nothing without one, then the item's own picture");
    DragItem::new().image_shown(Some(&DragImage::png(vec![3])));
    assert_eq!(seen.lock().unwrap().len(), 2, "an item without on_image hands nothing on");
    assert_eq!(item.clone(), item, "items holding the same callback compare equal");
}


#[cfg(target_os = "macos")]
fn start_nowhere() -> DragOutStart {
    DragOutStart { path: "row".into(), item: DragItem::new().text("hi"), rect: [0.0; 4], bounds: [0.0; 4], press: (0.0, 0.0) }
}

#[cfg(target_os = "macos")]
#[test]
fn drag_out_begin_that_cannot_start_reports_cancelled_once() {
    use std::{cell::RefCell, rc::Rc};
    let log: Rc<RefCell<Vec<DragOutcome>>> = Rc::default();
    let sink = log.clone();
    // Off the main thread, or with no content view on it, the session can't start.
    macos::begin_in(|| None, start_nowhere(), None, Box::new(move |o| sink.borrow_mut().push(o)));
    assert_eq!(*log.borrow(), [DragOutcome::Cancelled]);
}

#[cfg(target_os = "macos")]
#[test]
fn drag_out_begin_early_return_contains_a_panicking_end_callback() {
    // `begin` runs inside winit's `mouseDragged:`; an unwind out of it aborts the app.
    let unwound = std::panic::catch_unwind(|| {
        macos::begin_in(|| None, start_nowhere(), None, Box::new(|_| panic!("boom")));
    });
    assert!(unwound.is_ok(), "the end callback's panic is caught inside begin");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn supported_overlay_reflects_desktop_platforms_and_backing_capabilities() {
    let expected = cfg!(any(
        target_os = "macos",
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android")),
    ));
    assert_eq!(supported_overlay(), expected);

    // XWayland overlays and Wayland toplevel fallbacks always keep drag_out disabled.
    assert!(!supported_overlay_backing(false, true, false));
    assert!(!supported_overlay_backing(false, false, true));

    // Wayland layer-shell overlays support drag_out on desktop Unix (and macOS/Windows ignore the flag).
    assert_eq!(supported_overlay_backing(true, false, false), expected);

    // Window-backed X11 overlays require the x11 feature on desktop Unix.
    let expected_window = cfg!(any(target_os = "macos", target_os = "windows"))
        || (cfg!(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))
            && cfg!(feature = "x11"));
    assert_eq!(supported_overlay_backing(false, false, false), expected_window);
}

#[test]
fn drag_item_url_and_url_with_title_validate_and_track_non_empty() {
    let link = DragItem::new().url("  https://example.com/docs?q=1  ");
    assert!(!link.is_empty());
    assert_eq!(link.url_str(), Some("https://example.com/docs?q=1"));
    assert_eq!(link.url_title(), None);

    let titled = DragItem::new().url_with_title("https://example.com", "  Rune\nDocs\0 ");
    assert!(!titled.is_empty());
    assert_eq!(titled.url_str(), Some("https://example.com"));
    assert_eq!(titled.url_title(), Some("Rune Docs"));

    // Replacing with url() clears the prior title.
    let replaced = titled.url("https://example.org");
    assert_eq!(replaced.url_str(), Some("https://example.org"));
    assert_eq!(replaced.url_title(), None);

    // Invalid, local file://, and script URLs are ignored.
    let bad = DragItem::new()
        .url("file:///etc/passwd")
        .url("javascript:alert(1)")
        .url("https://example.com/\r\nevil")
        .url_with_title("not-a-url", "Ignored");
    assert!(bad.is_empty());
    assert_eq!(bad.url_str(), None);
    assert_eq!(bad.url_title(), None);
}

#[test]
fn promise_name_guards_unicode_whitespace_superscripts_and_post_truncation_reserved() {
    use super::promise::sanitize_promise_name as sanitize;

    // Trailing Unicode whitespace before the extension dot still matches reserved stems.
    assert_eq!(sanitize("con\u{00A0}.txt"), "_con\u{00A0}.txt");
    assert_eq!(sanitize("PRN\u{3000}.pdf"), "_PRN\u{3000}.pdf");
    assert_eq!(sanitize("aux\u{2003}.log"), "_aux\u{2003}.log");

    // Latin-1 superscript COM1..COM3 and LPT1..LPT3 device names are matched case-insensitively.
    for raw in [
        "COM\u{00B9}",
        "com\u{00B2}",
        "Com\u{00B3}",
        "LPT\u{00B9}",
        "lpt\u{00B2}",
        "Lpt\u{00B3}",
        "com\u{00B9}.txt",
        "LPT\u{00B3}\u{00A0}.log",
    ] {
        assert_eq!(sanitize(raw), format!("_{raw}"));
    }
    assert_eq!(sanitize("CON\u{00B9}"), "CON\u{00B9}");
    assert_eq!(sanitize("COM\u{00B0}"), "COM\u{00B0}");
    assert_eq!(sanitize("COM\u{2074}"), "COM\u{2074}");
    assert_eq!(sanitize("COM0"), "COM0");

    // Names that become reserved only after truncation and trailing whitespace trimming are guarded.
    assert_eq!(sanitize(&format!("CON{}a", " ".repeat(252))), "_CON");
    assert_eq!(sanitize(&format!("CON{}a", "\u{3000}".repeat(84))), "_CON");

    let clean_ext = sanitize(&format!("CON{}x.txt", " ".repeat(249)));
    assert_eq!(clean_ext, format!("_CON{}.txt", " ".repeat(247)));
    assert_eq!(clean_ext.len(), 255);

    let clean_sup = sanitize(&format!("com\u{00B2}{}x.txt", " ".repeat(247)));
    assert_eq!(clean_sup, format!("_com\u{00B2}{}.txt", " ".repeat(245)));
    assert_eq!(clean_sup.len(), 255);
    assert!(clean_sup.encode_utf16().count() <= 255);
}

#[test]
fn files_only_defaults_off_and_preserves_explicit_payloads() {
    let plain = DragItem::new().file("/tmp/report.pdf");
    assert!(!plain.is_files_only());
    assert!(!plain.is_empty());

    let only = DragItem::new().file("/tmp/report.pdf").files_only();
    assert!(only.is_files_only());
    assert_ne!(plain, only);
    assert!(DragItem::new().files_only().is_empty());

    let with_text = only.text("report.pdf");
    assert!(with_text.is_files_only());
    assert_eq!(with_text.plain_text(), Some("report.pdf"));
}

#[test]
fn lazy_custom_data_preserves_order_shares_entry_cap_and_defers_execution() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let uri_calls = Arc::new(AtomicUsize::new(0));
    let gnome_calls = Arc::new(AtomicUsize::new(0));
    let u = Arc::clone(&uri_calls);
    let g = Arc::clone(&gnome_calls);

    let mut item = DragItem::new()
        .data_lazy("text/uri-list", move |out| {
            u.fetch_add(1, Ordering::SeqCst);
            out.write_all(b"file:///tmp/a\r\n")
        })
        .data("application/x-kde-cutselection", b"0".as_slice())
        .lazy_data(
            "x-special/gnome-copied-files",
            LazyDragData::bytes(move || {
                g.fetch_add(1, Ordering::SeqCst);
                Ok(b"copy\nfile:///tmp/a".to_vec())
            })
            .max_bytes(usize::MAX),
        );

    assert!(!item.is_empty());
    assert!(item.has_custom_mime("text/uri-list"));
    assert!(item.has_custom_mime("application/x-kde-cutselection"));
    assert!(item.has_custom_mime("x-special/gnome-copied-files"));
    assert!(!item.has_custom_mime("text/plain"));
    assert_eq!(item.data_for("text/uri-list"), None);
    assert_eq!(
        item.lazy_data_for("x-special/gnome-copied-files").unwrap().byte_limit(),
        MAX_CUSTOM_DATA_BYTES
    );
    assert_eq!(item.lazy_data_for("application/x-kde-cutselection"), None);

    let all_mimes: Vec<&str> = item.custom_mimes().collect();
    assert_eq!(
        all_mimes,
        ["text/uri-list", "application/x-kde-cutselection", "x-special/gnome-copied-files"]
    );
    // `custom_data()` stays an ExactSizeIterator over eager entries only.
    let mut eager = item.custom_data();
    assert_eq!(eager.len(), 1);
    assert_eq!(eager.next(), Some(("application/x-kde-cutselection", b"0".as_slice())));
    assert_eq!(eager.len(), 0);
    assert_eq!(eager.next(), None);
    drop(eager);

    // Nothing ran while building or inspecting, and clones compare equal by pointer identity.
    assert_eq!(item.clone(), item);
    assert_eq!(uri_calls.load(Ordering::SeqCst), 0);
    assert_eq!(gnome_calls.load(Ordering::SeqCst), 0);

    // Invalid MIME is rejected without touching the item.
    assert_eq!(
        item.try_insert_lazy_data(" bad/mime", LazyDragData::new(|_| Ok(()))),
        Err(DragDataError::InvalidMime)
    );
    assert_eq!(item.custom_mimes().len(), 3);

    // Replacing a full-budget eager entry with a lazy entry frees the eager byte budget in place.
    let mut budget = DragItem::new();
    budget.try_insert_data("application/x-big", vec![1u8; MAX_CUSTOM_DATA_BYTES]).unwrap();
    budget
        .try_insert_lazy_data("application/x-big", LazyDragData::new(|w| w.write_all(b"lazy")))
        .unwrap();
    budget.try_insert_data("application/x-after", b"fits".as_slice()).unwrap();
    let order: Vec<&str> = budget.custom_mimes().collect();
    assert_eq!(order, ["application/x-big", "application/x-after"]);

    // Lazy and eager entries share MAX_CUSTOM_DATA_ENTRIES.
    let mut full = DragItem::new();
    for i in 0..MAX_CUSTOM_DATA_ENTRIES {
        let mime = format!("application/x-m-{i}");
        if i % 2 == 0 {
            full.try_insert_data(mime, b"e".as_slice()).unwrap();
        } else {
            full.try_insert_lazy_data(mime, LazyDragData::new(|_| Ok(()))).unwrap();
        }
    }
    assert_eq!(
        full.try_insert_lazy_data("application/x-over", LazyDragData::new(|_| Ok(()))),
        Err(DragDataError::TooManyEntries { limit: MAX_CUSTOM_DATA_ENTRIES })
    );
    full.try_insert_lazy_data("application/x-m-0", LazyDragData::new(|_| Ok(()))).unwrap();
    assert!(full.lazy_data_for("application/x-m-0").is_some());
    assert_eq!(full.data_for("application/x-m-0"), None);
}

#[test]
fn lazy_custom_data_materialize_enforces_bounds_and_reports_errors() {
    use std::io;
    use std::sync::Mutex;

    let errors: Arc<Mutex<Vec<io::ErrorKind>>> = Arc::default();
    let e1 = Arc::clone(&errors);
    let e2 = Arc::clone(&errors);
    let e3 = Arc::clone(&errors);

    let item = DragItem::new()
        .data("application/x-eager", b"ok".as_slice())
        .lazy_data(
            "application/x-good",
            LazyDragData::new(|w| w.write_all(b"hello")).max_bytes(5),
        )
        .lazy_data(
            "application/x-overflow",
            LazyDragData::new(|w| {
                let _ = w.write_all(b"123456");
                Ok(())
            })
            .max_bytes(5)
            .on_error(move |err| e1.lock().unwrap().push(err.kind())),
        )
        .lazy_data(
            "application/x-fail",
            LazyDragData::new(|_| Err(io::Error::new(io::ErrorKind::PermissionDenied, "nope")))
                .on_error(move |err| e2.lock().unwrap().push(err.kind())),
        )
        .lazy_data(
            "application/x-panic",
            LazyDragData::new(|_| panic!("boom"))
                .on_error(move |err| e3.lock().unwrap().push(err.kind())),
        );

    let resolved = item.materialize_custom_data();
    let got: Vec<(&str, &[u8])> = resolved.iter().map(|(m, b)| (*m, b.as_ref())).collect();
    assert_eq!(
        got,
        [
            ("application/x-eager", b"ok".as_slice()),
            ("application/x-good", b"hello".as_slice()),
        ]
    );
    assert_eq!(
        *errors.lock().unwrap(),
        [io::ErrorKind::FileTooLarge, io::ErrorKind::PermissionDenied, io::ErrorKind::Other]
    );
}