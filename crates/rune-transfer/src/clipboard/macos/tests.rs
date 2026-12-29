use super::super::{ClipboardImage, MAX_IMAGE_BYTES};
use super::imageio::{
    decode_png_slot, encode_with_imageio, image_source_primary, image_to_png, png_to_tiff,
    read_image,
};
use super::{test_pasteboard, *};

const RTF: &str = r"{\rtf1\ansi\ansicpg1252\cocoartf2761
{\fonttbl\f0\fswiss\fcharset0 Helvetica;}
\pard\f0\fs24 Hello \b bold\b0  and \i italic\i0  caf\'e9}";

fn set_pb_data(pb: &NSPasteboard, uti: &str, bytes: &[u8]) {
    pb.clear_contents();
    assert!(pb.set_data_for_type(Some(&NSData::with_bytes(bytes)), &NSString::from_str(uti)));
}

/// Off the main thread, as on the clipboard worker, and bounded so a main-thread wait in
/// AppKit fails the test instead of hanging it.
#[test]
fn rtf_becomes_html_off_the_main_thread() {
    let (send, recv) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        send.send(rtf_to_html(RTF.as_bytes())).ok();
    });
    let html = recv
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("conversion finished")
        .expect("converted");
    let text: String = super::super::sanitize_html(&html);
    assert!(
        text.contains("Hello") && text.contains("bold") && text.contains("café"),
        "{text}"
    );
    assert!(
        html.contains("font-weight: bold") || html.contains("<b>"),
        "{html}"
    );
    assert!(rtf_to_html(b"not rtf").is_none());
    assert!(rtf_to_html(&[]).is_none());
    assert!(
        rtf_to_html(&vec![b'a'; MAX_RTF_CONVERT_BYTES + 1]).is_none(),
        "oversized RTF is refused before AppKit"
    );
}

/// A private pasteboard, never the user's. Skipped where there is no pasteboard server (a
/// build machine's SSH session).
#[test]
fn every_form_round_trips_in_one_change() {
    let Some(pb) = test_pasteboard::unique() else {
        return;
    };
    let before = pb.change_count();
    let content = ClipboardContent::new("Hi there")
        .with_html("<b>Hi</b> there")
        .with_rtf(RTF);
    write(&pb, &content).unwrap();
    assert_eq!(pb.change_count(), before + 1);
    let back = read(&pb, true).unwrap();
    assert_eq!(back.text(), "Hi there");
    assert!(back.html().unwrap().ends_with("<b>Hi</b> there"));
    assert_eq!(back.rtf(), Some(RTF));

    // SAFETY: `NSPasteboardType{RTF,TIFF,String,PNG}` are immutable AppKit statics.
    let (ty_rtf, ty_tiff, ty_string, ty_png) = unsafe {
        (
            static_nsstring(NSPasteboardTypeRTF),
            static_nsstring(NSPasteboardTypeTIFF),
            static_nsstring(NSPasteboardTypeString),
            static_nsstring(NSPasteboardTypePNG),
        )
    };
    pb.clear_contents();
    pb.set_data_for_type(Some(&NSData::with_bytes(RTF.as_bytes())), &ty_rtf);
    let rtf_only = read(&pb, true).unwrap();
    assert_eq!(
        rtf_only.text(),
        "Hello bold and italic café",
        "the pasteboard derives text from RTF"
    );
    assert!(rtf_only.html().unwrap().contains("bold"));

    let tiff = tiff_of(&png_2x3());
    pb.clear_contents();
    pb.set_data_for_type(Some(&NSData::with_bytes(&tiff)), &ty_tiff);
    assert_eq!(
        read(&pb, true).unwrap().image().map(ClipboardImage::size),
        Some((2, 3)),
        "a TIFF image pastes as PNG"
    );
    assert!(
        read(&pb, false).is_none(),
        "an image is read only when asked for"
    );
    pb.clear_contents();
    pb.set_string_for_type(&NSString::from_str("shot.png"), &ty_string);
    pb.set_data_for_type(Some(&NSData::with_bytes(&png_2x3())), &ty_png);
    let both = read(&pb, true).unwrap();
    assert_eq!(
        (both.text(), both.image().map(|i| i.png().to_vec())),
        ("shot.png", Some(png_2x3())),
        "PNG passes through as is"
    );
}

/// An image Rune copies goes on as PNG and TIFF with no empty text beside it; files go on
/// one item each, with every other form on the first.
#[test]
fn images_and_files_are_written_for_other_apps() {
    let Some(pb) = test_pasteboard::unique() else {
        return;
    };
    let before = pb.change_count();
    let image = ClipboardImage::from_png(png_2x3()).unwrap();
    write(&pb, &ClipboardContent::default().with_image(image.clone())).unwrap();
    assert_eq!(pb.change_count(), before + 1);
    // SAFETY: `NSPasteboardType{PNG,TIFF,String,FileURL}` are immutable AppKit statics.
    let (ty_png, ty_tiff, ty_string, ty_file_url) = unsafe {
        (
            static_nsstring(NSPasteboardTypePNG),
            static_nsstring(NSPasteboardTypeTIFF),
            static_nsstring(NSPasteboardTypeString),
            static_nsstring(NSPasteboardTypeFileURL),
        )
    };
    assert_eq!(
        pb.data_for_type(&ty_png).map(|d| d.to_vec()),
        Some(png_2x3())
    );
    assert_eq!(
        pb.data_for_type(&ty_tiff)
            .and_then(|d| {
                // SAFETY: `d` is alive and unmutated while `tiff_to_png` reads it.
                tiff_to_png(unsafe { d.as_bytes() })
            })
            .map(|i| i.size()),
        Some((2, 3))
    );
    assert!(
        pb.string_for_type(&ty_string).is_none(),
        "an empty text isn't written beside the image"
    );
    assert_eq!(
        read(&pb, true).unwrap(),
        ClipboardContent::default().with_image(image),
        "the image pastes back as is"
    );

    let files = [
        PathBuf::from("/fixtures/a.txt"),
        PathBuf::from("/fixtures/b c.png"),
    ];
    write(
        &pb,
        &ClipboardContent::new("a.txt b c.png")
            .with_html("<b>files</b>")
            .with_files(files.clone()),
    )
    .unwrap();
    let items = array_pasteboard_items(&pb);
    assert_eq!(items.len(), 2, "one item per file");
    let url = items[1].string_for_type(&ty_file_url).unwrap().to_string();
    assert_eq!(url, "file:///fixtures/b%20c.png");
    assert!(
        items[1].string_for_type(&ty_string).is_none(),
        "other forms ride on the first item"
    );
    let back = read(&pb, true).unwrap();
    assert_eq!((back.text(), back.files()), ("a.txt b c.png", &files[..]));
    assert!(
        read(&pb, false).unwrap().files().is_empty(),
        "files are read only when asked for"
    );
}

/// Parallel clipboard tests each get their own private named pasteboard, so concurrent writes
/// and reads never overwrite each other's contents or change counts.
#[test]
fn parallel_clipboard_boards_do_not_collide() {
    if !test_pasteboard::available() {
        return;
    }
    const THREADS: usize = 8;
    const ROUNDS: usize = 20;
    for round in 0..ROUNDS {
        let start = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
        std::thread::scope(|scope| {
            for slot in 0..THREADS {
                let start = start.clone();
                scope.spawn(move || {
                    let text = format!("clipboard-test-{round}-{slot}");
                    let content = ClipboardContent::new(text.clone());
                    start.wait();
                    let pb = test_pasteboard::unique().expect("pasteboard available");
                    let before = pb.change_count();
                    write(&pb, &content).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    assert_eq!(pb.change_count(), before + 1);
                    assert_eq!(
                        read(&pb, false).as_ref().map(ClipboardContent::text),
                        Some(text.as_str())
                    );
                });
            }
        });
    }
}

fn png_2x3() -> Vec<u8> {
    let rgba: Vec<u8> = (0..6u8)
        .flat_map(|i| [i * 40, 255 - i * 40, 128, 255])
        .collect();
    crate::drag_out::encode_png(2, 3, &rgba).unwrap()
}

fn tiff_of(png: &[u8]) -> Vec<u8> {
    png_to_tiff(png).unwrap().to_vec()
}

#[test]
fn tiff_becomes_png_off_the_main_thread() {
    let (send, recv) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        send.send(
            tiff_to_png(&tiff_of(&png_2x3())).map(|i| (i.size(), i.png().starts_with(b"\x89PNG"))),
        )
        .ok();
    });
    let converted = recv
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("conversion finished");
    assert_eq!(converted, Some(((2, 3), true)));
    assert!(tiff_to_png(b"not a tiff").is_none());
    assert!(tiff_to_png(&[]).is_none());
    // A tiny TIFF header claiming 65535×65535 pixels (~4.3 GP) is refused before decoding.
    let mut bomb = Vec::from(&b"II\x2a\x00\x08\x00\x00\x00\x02\x00"[..]);
    bomb.extend_from_slice(&[
        0x00, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0xff, 0xff, 0x00, 0x00,
    ]);
    bomb.extend_from_slice(&[
        0x01, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0xff, 0xff, 0x00, 0x00,
    ]);
    bomb.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
    assert!(tiff_to_png(&bomb).is_none());
}

fn png_16x8_red_left_blue_right() -> Vec<u8> {
    let mut rgba = Vec::with_capacity(16 * 8 * 4);
    for _y in 0..8 {
        for x in 0..16 {
            if x < 8 {
                rgba.extend_from_slice(&[255, 0, 0, 255]);
            } else {
                rgba.extend_from_slice(&[0, 0, 255, 255]);
            }
        }
    }
    crate::drag_out::encode_png(16, 8, &rgba).unwrap()
}

fn patch_jpeg_sof_dimensions(jpeg: &mut [u8], width: u16, height: u16) -> bool {
    if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return false;
    }
    let mut i = 2;
    while i + 1 < jpeg.len() {
        if jpeg[i] != 0xFF {
            return false;
        }
        while i < jpeg.len() && jpeg[i] == 0xFF {
            i += 1;
        }
        if i >= jpeg.len() {
            return false;
        }
        let marker = jpeg[i];
        i += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if i + 2 > jpeg.len() {
            return false;
        }
        let seg_len = u16::from_be_bytes([jpeg[i], jpeg[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > jpeg.len() {
            return false;
        }
        if matches!(marker, 0xC0..=0xC3) && seg_len >= 7 {
            jpeg[i + 3..i + 5].copy_from_slice(&height.to_be_bytes());
            jpeg[i + 5..i + 7].copy_from_slice(&width.to_be_bytes());
            return true;
        }
        i += seg_len;
    }
    false
}

#[test]
fn jpeg_heic_gif_only_pasteboards_decode_to_png() {
    let Some(pb) = test_pasteboard::unique() else {
        return;
    };
    let png = png_2x3();

    let jpeg = encode_with_imageio(&png, "public.jpeg", None).expect("encode JPEG");
    set_pb_data(&pb, "public.jpeg", &jpeg);
    assert!(available_formats(&pb).iter().any(|t| t == MIME_PNG));
    let pasted_jpeg = read_image(&pb).expect("JPEG-only pasteboard decodes");
    assert_eq!(pasted_jpeg.size(), (2, 3));
    assert!(pasted_jpeg.png().starts_with(b"\x89PNG"));
    assert_eq!(
        read(&pb, true).unwrap().image().map(ClipboardImage::size),
        Some((2, 3))
    );
    assert!(read_format(&pb, MIME_PNG).is_some_and(|b| b.starts_with(b"\x89PNG")));

    let gif = encode_with_imageio(&png, "com.compuserve.gif", None).expect("encode GIF");
    set_pb_data(&pb, "com.compuserve.gif", &gif);
    assert!(available_formats(&pb).iter().any(|t| t == MIME_PNG));
    let pasted_gif = read_image(&pb).expect("GIF-only pasteboard decodes");
    assert_eq!(pasted_gif.size(), (2, 3));

    if let Some(heic) = encode_with_imageio(&png, "public.heic", None) {
        set_pb_data(&pb, "public.heic", &heic);
        assert!(available_formats(&pb).iter().any(|t| t == MIME_PNG));
        let pasted_heic = read_image(&pb).expect("HEIC-only pasteboard decodes");
        assert_eq!(pasted_heic.size(), (2, 3));
    }

    // PNG takes priority over JPEG when both are offered, passing through untouched.
    // SAFETY: `NSPasteboardTypePNG` is an immutable AppKit static.
    let ty_png = unsafe { static_nsstring(NSPasteboardTypePNG) };
    pb.clear_contents();
    assert!(pb.set_data_for_type(Some(&NSData::with_bytes(&png)), &ty_png));
    assert!(pb.set_data_for_type(
        Some(&NSData::with_bytes(&jpeg)),
        &NSString::from_str("public.jpeg")
    ));
    let preferred = read_image(&pb).expect("PNG preferred");
    assert_eq!(preferred.png(), png.as_slice());
}

#[test]
fn exif_orientation_rotates_jpeg_and_tiff_upright() {
    let Some(pb) = test_pasteboard::unique() else {
        return;
    };
    let src = png_16x8_red_left_blue_right();

    let jpeg_rot6 = encode_with_imageio(&src, "public.jpeg", Some(6)).expect("encode EXIF-6 JPEG");
    assert_eq!(
        image_source_primary(&jpeg_rot6).map(|(_, _, sz)| sz),
        Some((16, 8))
    );
    set_pb_data(&pb, "public.jpeg", &jpeg_rot6);
    let upright_jpeg = read_image(&pb).expect("rotated JPEG decodes");
    assert_eq!(
        upright_jpeg.size(),
        (8, 16),
        "EXIF orientation 6 swaps width and height"
    );
    #[cfg(feature = "png")]
    {
        let decoded_jpeg = rune_image::png_rgba8(upright_jpeg.png()).expect("decode upright JPEG PNG");
        let top = decoded_jpeg.get_pixel(4, 4).0;
        let bottom = decoded_jpeg.get_pixel(4, 12).0;
        assert!(
            top[0] > 200 && top[2] < 50,
            "top half should be red after 90° CW rotation, got {top:?}"
        );
        assert!(
            bottom[2] > 200 && bottom[0] < 50,
            "bottom half should be blue after 90° CW rotation, got {bottom:?}"
        );
    }

    let tiff_rot6 = encode_with_imageio(&src, "public.tiff", Some(6)).expect("encode EXIF-6 TIFF");
    assert_eq!(
        image_source_primary(&tiff_rot6).map(|(_, _, sz)| sz),
        Some((16, 8))
    );
    // SAFETY: `NSPasteboardTypeTIFF` is an immutable AppKit static.
    let ty_tiff = unsafe { static_nsstring(NSPasteboardTypeTIFF) };
    pb.clear_contents();
    assert!(pb.set_data_for_type(Some(&NSData::with_bytes(&tiff_rot6)), &ty_tiff));
    let upright_tiff = read_image(&pb).expect("rotated TIFF decodes");
    assert_eq!(
        upright_tiff.size(),
        (8, 16),
        "TIFF orientation 6 swaps width and height"
    );
    #[cfg(feature = "png")]
    {
        let decoded_tiff = rune_image::png_rgba8(upright_tiff.png()).expect("decode upright TIFF PNG");
        assert_eq!(decoded_tiff.get_pixel(4, 4).0, [255, 0, 0, 255]);
        assert_eq!(decoded_tiff.get_pixel(4, 12).0, [0, 0, 255, 255]);
    }
    assert_eq!(tiff_to_png(&tiff_rot6).map(|i| i.size()), Some((8, 16)));
}

#[test]
fn oversized_headers_and_invalid_bytes_are_rejected_before_decode() {
    let Some(pb) = test_pasteboard::unique() else {
        return;
    };

    // Patch a valid JPEG's SOF header to 9000×9000 (81 MP > 64 MP, within ImageIO's 65500-px JPEG cap).
    let mut jpeg_bomb = encode_with_imageio(&png_2x3(), "public.jpeg", None).expect("encode JPEG");
    assert!(patch_jpeg_sof_dimensions(&mut jpeg_bomb, 9000, 9000));
    assert_eq!(
        image_source_primary(&jpeg_bomb).map(|(_, _, sz)| sz),
        Some((9000, 9000))
    );
    assert!(image_to_png(&jpeg_bomb, MAX_IMAGE_BYTES).is_none());
    set_pb_data(&pb, "public.jpeg", &jpeg_bomb);
    assert!(read_image(&pb).is_none());

    // A valid little-endian TIFF header claiming 100000×100000 pixels (10 GP > 64 MP).
    let mut tiff_100k = Vec::from(&b"II\x2a\x00\x08\x00\x00\x00\x02\x00"[..]);
    let dim = 100_000u32.to_le_bytes();
    tiff_100k.extend_from_slice(&[
        0x00, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, dim[0], dim[1], dim[2], dim[3],
    ]);
    tiff_100k.extend_from_slice(&[
        0x01, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, dim[0], dim[1], dim[2], dim[3],
    ]);
    tiff_100k.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
    assert!(tiff_to_png(&tiff_100k).is_none());

    // Invalid bytes on any image UTI return None safely.
    for uti in [
        "public.png",
        "public.jpeg",
        "public.heic",
        "com.compuserve.gif",
        "public.tiff",
    ] {
        assert!(image_to_png(b"not an image", MAX_IMAGE_BYTES).is_none());
        set_pb_data(&pb, uti, b"not an image");
        assert!(read_image(&pb).is_none(), "corrupt {uti} returns None");
    }
}

#[test]
fn non_png_bytes_under_public_png_decode_via_imageio() {
    let png = png_2x3();
    let passthrough = decode_png_slot(&png).expect("valid PNG passes through");
    assert_eq!(passthrough.png(), png.as_slice());

    let jpeg = encode_with_imageio(&png, "public.jpeg", None).expect("encode JPEG");
    let from_jpeg = decode_png_slot(&jpeg).expect("JPEG under public.png decodes");
    assert_eq!(from_jpeg.size(), (2, 3));
    assert!(from_jpeg.png().starts_with(b"\x89PNG\r\n\x1a\n"));

    let jpeg_rot6 = encode_with_imageio(&png_16x8_red_left_blue_right(), "public.jpeg", Some(6))
        .expect("encode EXIF-6 JPEG");
    let upright = decode_png_slot(&jpeg_rot6).expect("rotated JPEG under public.png decodes");
    assert_eq!(upright.size(), (8, 16));

    let gif = encode_with_imageio(&png, "com.compuserve.gif", None).expect("encode GIF");
    assert_eq!(decode_png_slot(&gif).map(|i| i.size()), Some((2, 3)));

    let mut jpeg_bomb = jpeg.clone();
    assert!(patch_jpeg_sof_dimensions(&mut jpeg_bomb, 9000, 9000));
    assert!(decode_png_slot(&jpeg_bomb).is_none());
    assert!(decode_png_slot(b"").is_none());
    assert!(decode_png_slot(b"not an image").is_none());
    assert!(decode_png_slot(b"\x89PNG\r\n\x1a\ntruncated").is_none());

    let Some(pb) = test_pasteboard::unique() else {
        return;
    };
    // SAFETY: `NSPasteboardTypePNG` is an immutable AppKit static.
    let ty_png = unsafe { static_nsstring(NSPasteboardTypePNG) };
    pb.clear_contents();
    assert!(pb.set_data_for_type(Some(&NSData::with_bytes(&jpeg)), &ty_png));
    let pasted = read_image(&pb).expect("read_image decodes JPEG placed under public.png");
    assert_eq!(pasted.size(), (2, 3));
    assert!(pasted.png().starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(
        read(&pb, true).unwrap().image().map(ClipboardImage::size),
        Some((2, 3))
    );
    assert!(read_format(&pb, MIME_PNG).is_some_and(|b| b.starts_with(b"\x89PNG\r\n\x1a\n")));

    // Oversized non-PNG bytes under public.png are rejected before decoding.
    pb.clear_contents();
    assert!(pb.set_data_for_type(Some(&NSData::with_bytes(&jpeg_bomb)), &ty_png));
    assert!(read_image(&pb).is_none());

    // Corrupt bytes under public.png fall through to a valid sibling image type.
    pb.clear_contents();
    assert!(pb.set_data_for_type(Some(&NSData::with_bytes(b"not an image")), &ty_png));
    assert!(pb.set_data_for_type(
        Some(&NSData::with_bytes(&jpeg)),
        &NSString::from_str("public.jpeg")
    ));
    let fallback = read_image(&pb).expect("falls through from corrupt public.png to public.jpeg");
    assert_eq!(fallback.size(), (2, 3));
    assert!(fallback.png().starts_with(b"\x89PNG\r\n\x1a\n"));
}

#[test]
fn read_all_preserves_offered_types_for_custom_and_undecoded_pasteboards() {
    let Some(pb) = test_pasteboard::unique() else {
        return;
    };
    let custom_uti = "com.example.rune-offered-only";
    let offer = ClipboardOffer::new().mime(custom_uti, b"payload".to_vec());
    write_offer(&pb, &offer).unwrap();
    assert!(
        read(&pb, false).is_none(),
        "all=false omits custom-only pasteboard"
    );
    let custom_only =
        read(&pb, true).expect("all=true preserves offered_types for custom-only pasteboard");
    assert!(custom_only.is_empty());
    assert!(!custom_only.has_plain());
    assert!(custom_only.offered_types().iter().any(|t| t == custom_uti));
    assert_eq!(
        custom_only.offered_types(),
        available_formats(&pb).as_slice()
    );
    assert!(custom_only.text_forms().is_none());
    assert_eq!(
        read_format(&pb, custom_uti).as_deref(),
        Some(b"payload".as_slice())
    );

    let undecoded_png = ClipboardOffer::new().mime(MIME_PNG, b"not-a-png".to_vec());
    write_offer(&pb, &undecoded_png).unwrap();
    assert!(
        read(&pb, false).is_none(),
        "all=false omits undecoded image pasteboard"
    );
    let bad_png = read(&pb, true).expect("all=true preserves offered_types when PNG decode fails");
    assert!(bad_png.image().is_none());
    assert!(bad_png.is_empty());
    assert!(!bad_png.has_plain());
    assert!(bad_png.offered_types().iter().any(|t| t == MIME_PNG));

    pb.clear_contents();
    assert!(read(&pb, true).is_none(), "cleared pasteboard returns None");
}

#[test]
fn web_urls_write_public_url_and_url_name_and_round_trip() {
    assert_eq!(
        validated_web_url_string("https://example.com/docs?q=1#top").map(|s| s.to_string()),
        Some("https://example.com/docs?q=1#top".to_owned()),
    );
    assert_eq!(
        validated_web_url_string("https://example.com/café").map(|s| s.to_string()),
        Some("https://example.com/caf%C3%A9".to_owned()),
    );
    for bad in [
        "",
        "not a url",
        "file:///tmp/a.txt",
        "javascript:alert(1)",
        "https://[bad/",
        "https://example.com/\r\nevil",
    ] {
        assert!(
            validated_web_url_string(bad).is_none(),
            "invalid URL must be safely rejected without crashing: {bad:?}"
        );
    }

    let Some(pb) = test_pasteboard::unique() else {
        return;
    };
    let content = ClipboardContent::default()
        .with_url_and_title("https://example.com/docs", "Example Docs");
    write(&pb, &content).unwrap();

    // SAFETY: `NSPasteboardTypeURL` and `NSPasteboardTypeString` are immutable AppKit statics.
    let (ty_url, ty_string) = unsafe {
        (
            static_nsstring(NSPasteboardTypeURL),
            static_nsstring(NSPasteboardTypeString),
        )
    };
    assert_eq!(
        pb.string_for_type(&ty_url).map(|s| s.to_string()),
        Some("https://example.com/docs".to_owned()),
    );
    assert_eq!(
        pb.string_for_type(&NSString::from_str(UTI_URL_NAME))
            .map(|s| s.to_string()),
        Some("Example Docs".to_owned()),
    );
    assert_eq!(
        pb.string_for_type(&ty_string).map(|s| s.to_string()),
        Some("https://example.com/docs".to_owned()),
    );
    assert!(available_formats(&pb).iter().any(|t| t == MIME_URI_LIST));
    assert_eq!(
        read_format(&pb, MIME_URI_LIST).as_deref(),
        Some(b"https://example.com/docs\r\n".as_slice()),
    );

    let back = read(&pb, true).expect("URL round-trip");
    assert_eq!(back.text(), "https://example.com/docs");
    assert_eq!(back.url(), Some("https://example.com/docs"));
    assert_eq!(back.url_title(), Some("Example Docs"));

    // Raw text/uri-list offer with an https:// line maps to native public.url + plain fallback,
    // without putting a literal "text/uri-list" type on the macOS pasteboard.
    let offer = ClipboardOffer::new().mime(MIME_URI_LIST, b"https://example.com/from-offer\r\n".to_vec());
    write_offer(&pb, &offer).unwrap();
    assert_eq!(
        pb.string_for_type(&ty_url).map(|s| s.to_string()),
        Some("https://example.com/from-offer".to_owned()),
    );
    assert_eq!(
        pb.string_for_type(&ty_string).map(|s| s.to_string()),
        Some("https://example.com/from-offer".to_owned()),
    );
    assert!(
        pb.data_for_type(&NSString::from_str(MIME_URI_LIST)).is_none(),
        "macOS pasteboard should use public.url rather than literal text/uri-list"
    );
    let back_offer = read(&pb, true).expect("offer URL round-trip");
    assert_eq!(back_offer.url(), Some("https://example.com/from-offer"));

    // File copies keep files() populated and url() empty.
    let files = [PathBuf::from("/fixtures/a.txt")];
    write(&pb, &ClipboardContent::default().with_files(files.clone())).unwrap();
    let file_back = read(&pb, true).expect("file round-trip");
    assert_eq!(file_back.files(), &files[..]);
    assert_eq!(file_back.url(), None);
}

#[test]
fn custom_format_uti_mapping_handles_mime_params_apple_utis_and_invalid_names() {
    assert_eq!(
        uti::custom_format_to_uti("com.example.rune-offered-only").map(|s| s.to_string()),
        Some("com.example.rune-offered-only".to_owned()),
    );
    assert_eq!(
        uti::custom_format_to_uti("org.nspasteboard.TransientType").map(|s| s.to_string()),
        Some("org.nspasteboard.TransientType".to_owned()),
    );
    assert_eq!(
        uti::custom_format_to_uti("  com.example.rune-offered-only  ").map(|s| s.to_string()),
        Some("com.example.rune-offered-only".to_owned()),
    );
    assert_eq!(
        uti::uti_to_mime("com.example.rune-offered-only"),
        "com.example.rune-offered-only"
    );
    assert_eq!(
        uti::uti_to_mime("org.nspasteboard.TransientType"),
        "org.nspasteboard.TransientType"
    );

    let app_uti = uti::custom_format_to_uti("application/x-my-app")
        .expect("custom MIME maps to deterministic UTI")
        .to_string();
    assert!(app_uti.starts_with("dyn."), "expected dyn.* UTI, got {app_uti}");
    assert_eq!(uti::uti_to_mime(&app_uti), "application/x-my-app");

    let param_uti = uti::custom_format_to_uti("Application/X-My-App; version=2")
        .expect("parameterized custom MIME maps to UTI")
        .to_string();
    assert_eq!(param_uti, app_uti);
    assert_eq!(uti::uti_to_mime(&param_uti), "application/x-my-app");

    let json_uti = uti::custom_format_to_uti("application/json")
        .expect("registered MIME maps to system UTI")
        .to_string();
    assert_eq!(uti::uti_to_mime(&json_uti), "application/json");

    assert_eq!(uti::uti_to_mime("public.utf8-plain-text"), MIME_TEXT_UTF8);
    assert_eq!(uti::uti_to_mime("public.jpeg"), MIME_PNG);
    assert_eq!(uti::uti_to_mime("public.url"), MIME_URI_LIST);

    assert!(uti::custom_format_to_uti("text/plain").is_some());
    assert!(uti::custom_format_to_uti("text/plain;charset=utf-8").is_some());
    assert!(uti::custom_format_to_uti("text/plain; format=flowed").is_some());

    for bad in [
        "text/plain;charset=iso-8859-1",
        "text/plain;charset=utf-16",
        r#"text/plain; charset="ISO-8859-1""#,
        "TEXT/PLAIN; CHARSET=latin1",
        "",
        "   ",
        "bad:format:no-slash",
        "singleword",
        ".leading",
        "trailing.",
        "a..b",
        "/sub",
        "type/",
        "a/b/c",
        "bad:type/sub",
        "-bad/sub",
    ] {
        assert!(
            uti::custom_format_to_uti(bad).is_none(),
            "invalid format name should map to None: {bad:?}"
        );
    }
}

#[test]
fn custom_mime_offer_and_content_round_trip_on_pasteboard() {
    let Some(pb) = test_pasteboard::unique() else {
        return;
    };

    // Exact #8033 repro via ClipboardOffer: text + custom MIME copy atomically and round-trip.
    let offer = ClipboardOffer::new()
        .text("fallback")
        .mime("application/x-my-app", b"payload".to_vec());
    write_offer(&pb, &offer).expect("offer with text and custom MIME succeeds");
    let back = read(&pb, true).expect("read back custom MIME offer");
    assert_eq!(back.text(), "fallback");
    assert!(back.offered_types().iter().any(|t| t == "application/x-my-app"));
    assert!(available_formats(&pb).iter().any(|t| t == "application/x-my-app"));
    assert_eq!(
        read_format(&pb, "application/x-my-app").as_deref(),
        Some(b"payload".as_slice())
    );
    assert_eq!(
        read_format(&pb, "Application/X-My-App; version=2").as_deref(),
        Some(b"payload".as_slice())
    );

    // Same custom MIME flow through ClipboardContent::with_type.
    let content = ClipboardContent::new("content-fallback")
        .with_type("application/x-my-app", b"content-payload".to_vec());
    write(&pb, &content).expect("content with text and custom MIME succeeds");
    let back_content = read(&pb, true).expect("read back custom MIME content");
    assert_eq!(back_content.text(), "content-fallback");
    assert!(available_formats(&pb).iter().any(|t| t == "application/x-my-app"));
    assert_eq!(
        read_format(&pb, "application/x-my-app").as_deref(),
        Some(b"content-payload".as_slice())
    );

    // Parameterized MIME written on offer strips params and normalizes to lowercase MIME.
    let param_offer = ClipboardOffer::new()
        .text("param-fallback")
        .mime("Application/X-My-App;version=2", b"v2-payload".to_vec());
    write_offer(&pb, &param_offer).expect("parameterized custom MIME succeeds");
    assert!(available_formats(&pb).iter().any(|t| t == "application/x-my-app"));
    assert_eq!(
        read_format(&pb, "application/x-my-app").as_deref(),
        Some(b"v2-payload".as_slice())
    );
    assert_eq!(
        read_format(&pb, "Application/X-My-App; version=2").as_deref(),
        Some(b"v2-payload".as_slice())
    );

    // External app's dyn.* UTI with a different supertype (public.content vs public.data) still
    // resolves through available_formats and read_format's pb.types() scan fallback.
    let ext_mime = "application/x-external-supertype";
    let our_uti = uti::custom_format_to_uti(ext_mime).expect("public.data dyn UTI");
    let ext_uti = uti::mime_to_uti_conforming_to(ext_mime, Some("public.content"))
        .expect("public.content dyn UTI");
    assert_ne!(
        ext_uti.to_string(),
        our_uti.to_string(),
        "different supertype must produce a distinct dyn.* UTI"
    );
    set_pb_data(&pb, &ext_uti.to_string(), b"external-payload");
    assert!(available_formats(&pb).iter().any(|t| t == ext_mime));
    assert_eq!(
        read_format(&pb, ext_mime).as_deref(),
        Some(b"external-payload".as_slice())
    );
    assert_eq!(
        read_format(&pb, "Application/X-External-Supertype; version=1").as_deref(),
        Some(b"external-payload".as_slice())
    );
}

#[test]
fn custom_mime_partial_skip_and_total_refusal_preserve_valid_formats() {
    let Some(pb) = test_pasteboard::unique() else {
        return;
    };

    let partial_offer = ClipboardOffer::new()
        .text("kept")
        .mime("bad:format:no-slash", b"ignored".to_vec());
    write_offer(&pb, &partial_offer).expect("refused custom format must not abort text copy");
    let back = read(&pb, true).expect("kept text survives refused custom format");
    assert_eq!(back.text(), "kept");
    assert!(!available_formats(&pb).iter().any(|t| t == "bad:format:no-slash"));

    let bad_first = ClipboardOffer::new()
        .mime("bad:format:no-slash", b"ignored".to_vec())
        .text("kept-after-bad");
    write_offer(&pb, &bad_first).expect("refused custom format before text still writes text");
    assert_eq!(read(&pb, false).unwrap().text(), "kept-after-bad");

    let partial_content = ClipboardContent::new("kept-content")
        .with_type("bad:format:no-slash", b"ignored".to_vec());
    write(&pb, &partial_content).expect("content write skips unmappable custom format");
    assert_eq!(read(&pb, false).unwrap().text(), "kept-content");

    // Zero writable formats must fail without clearing the previous pasteboard contents.
    let refused_offer = ClipboardOffer::new().mime("bad:format:no-slash", b"only".to_vec());
    let offer_err = write_offer(&pb, &refused_offer).expect_err("total refusal must error");
    assert!(
        offer_err.contains("bad:format:no-slash"),
        "error should name refused format: {offer_err}"
    );
    assert_eq!(
        read(&pb, false).unwrap().text(),
        "kept-content",
        "total refusal must leave previous pasteboard contents intact"
    );

    let refused_content =
        ClipboardContent::default().with_type("bad:format:no-slash", b"only".to_vec());
    let content_err =
        write(&pb, &refused_content).expect_err("content with zero writable formats must error");
    assert!(
        content_err.contains("bad:format:no-slash"),
        "error should name refused format: {content_err}"
    );

    // Reverse-DNS Apple UTIs keep passing through verbatim alongside standard text.
    let passthrough = ClipboardOffer::new()
        .text("with-uti")
        .mime("com.example.rune-offered-only", b"raw-uti".to_vec());
    write_offer(&pb, &passthrough).expect("reverse-DNS Apple UTI passes through");
    assert!(available_formats(&pb).iter().any(|t| t == "com.example.rune-offered-only"));
    assert_eq!(
        read_format(&pb, "com.example.rune-offered-only").as_deref(),
        Some(b"raw-uti".as_slice())
    );
}

#[test]
fn non_utf8_text_plain_read_fallback_and_malformed_image_partial_write() {
    let Some(pb) = test_pasteboard::unique() else {
        return;
    };

    // Catch 1: non-UTF-8 text/plain never aliases onto UTF-8 public.plain-text on write or read.
    let latin1_with_text = ClipboardOffer::new()
        .text("kept-utf8")
        .mime("text/plain;charset=iso-8859-1", b"caf\xe9".to_vec());
    write_offer(&pb, &latin1_with_text).expect("non-UTF-8 text/plain is skipped without failing UTF-8 text");
    assert_eq!(read(&pb, false).unwrap().text(), "kept-utf8");
    assert_eq!(
        read_format(&pb, "text/plain;charset=iso-8859-1"),
        None,
        "non-UTF-8 text/plain query must not read UTF-8 plain text"
    );
    assert_eq!(
        read_format(&pb, "text/plain;charset=utf-16"),
        None,
        "UTF-16 text/plain query must not read UTF-8 plain text"
    );

    let latin1_only = ClipboardOffer::new().mime("text/plain;charset=iso-8859-1", b"caf\xe9".to_vec());
    let err = write_offer(&pb, &latin1_only).expect_err("non-UTF-8 text/plain alone must refuse");
    assert!(err.contains("text/plain;charset=iso-8859-1"), "unexpected error: {err}");

    // Catch 2: standard MIME branches fall through to custom UTI + pb.types() scan when native
    // AppKit types are absent, while never returning raw bytes for aliased corrupt/unsafe types.
    let dyn_uri_uti = uti::mime_to_uti_conforming_to(MIME_URI_LIST, Some("public.content"))
        .expect("public.content dyn UTI for text/uri-list");
    set_pb_data(&pb, &dyn_uri_uti.to_string(), b"https://example.com/dyn-uri\r\n");
    assert_eq!(
        read_format(&pb, MIME_URI_LIST).as_deref(),
        Some(b"https://example.com/dyn-uri\r\n".as_slice()),
        "standard MIME read should fall through to dyn.* UTI when native types are absent"
    );
    set_pb_data(&pb, "public.url", b"javascript:alert(1)");
    assert_eq!(
        read_format(&pb, MIME_URI_LIST),
        None,
        "rejected public.url must not leak raw bytes through fallback scan"
    );
    set_pb_data(&pb, "public.jpeg", b"not-a-jpeg");
    assert_eq!(
        read_format(&pb, MIME_PNG),
        None,
        "corrupt public.jpeg must not leak raw JPEG bytes through image/png fallback scan"
    );

    // Catch 3: valid text paired with a malformed PNG accepted by ClipboardImage::from_png still
    // writes the text instead of aborting the whole copy; malformed PNG alone still fails.
    let mut truncated_png = Vec::from(&b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"[..]);
    truncated_png.extend_from_slice(&2u32.to_be_bytes());
    truncated_png.extend_from_slice(&2u32.to_be_bytes());
    let malformed = ClipboardImage::from_png(truncated_png)
        .expect("24-byte PNG header is accepted by ClipboardImage::from_png");
    assert!(png_to_tiff(malformed.png()).is_none(), "truncated PNG fails TIFF conversion");

    let text_and_bad_png = ClipboardContent::new("kept").with_image(malformed.clone());
    write(&pb, &text_and_bad_png).expect("malformed PNG must not abort sibling text copy");
    let back = read(&pb, true).expect("kept text survives malformed PNG");
    assert_eq!(back.text(), "kept");
    assert!(back.image().is_none());

    let bad_png_only = ClipboardContent::default().with_image(malformed);
    let img_err = write(&pb, &bad_png_only).expect_err("malformed PNG alone must error");
    assert!(img_err.contains("TIFF"), "error should mention TIFF conversion failure: {img_err}");
    assert_eq!(
        read(&pb, false).unwrap().text(),
        "kept",
        "total failure must leave prior pasteboard contents intact"
    );
}
