use std::path::Path;
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use crate::image::{materialize_temp_file, read_validated_bytes, resolve_local_file_path};
use crate::image::{
    ExpiryTracker, ImageFormat, adler32, crc32, encode_rgba_as_png, expiration_universal_time,
    expiry_millis_i32, expiry_millis_i64, expiry_millis_u32, expiry_nanos_i64, path_to_file_uri,
    resolve_in_memory_encoded, validate_encoded, validate_local_path, validate_rgba,
};
use crate::{MAX_IMAGE_BYTES, MAX_IMAGE_DIMENSION, Notification, NotificationImage};

#[test]
fn mime_and_extension_allowlist_accepts_raster_and_rejects_untrusted() {
    assert_eq!(ImageFormat::from_mime("image/png"), Some(ImageFormat::Png));
    assert_eq!(ImageFormat::from_mime(" IMAGE/PNG "), Some(ImageFormat::Png));
    assert_eq!(ImageFormat::from_mime("image/jpeg"), Some(ImageFormat::Jpeg));
    assert_eq!(ImageFormat::from_mime("image/jpg"), Some(ImageFormat::Jpeg));
    assert_eq!(ImageFormat::from_mime("image/gif"), Some(ImageFormat::Gif));
    assert_eq!(ImageFormat::from_mime("image/webp"), Some(ImageFormat::Webp));

    assert_eq!(ImageFormat::from_mime("image/svg+xml"), None);
    assert_eq!(ImageFormat::from_mime("text/html"), None);
    assert_eq!(ImageFormat::from_mime("application/octet-stream"), None);
    assert_eq!(ImageFormat::from_mime(""), None);

    assert_eq!(ImageFormat::from_extension("PNG"), Some(ImageFormat::Png));
    assert_eq!(ImageFormat::from_extension("jpg"), Some(ImageFormat::Jpeg));
    assert_eq!(ImageFormat::from_extension("JPEG"), Some(ImageFormat::Jpeg));
    assert_eq!(ImageFormat::from_extension("gif"), Some(ImageFormat::Gif));
    assert_eq!(ImageFormat::from_extension("webp"), Some(ImageFormat::Webp));
    assert_eq!(ImageFormat::from_extension("svg"), None);
    assert_eq!(ImageFormat::from_extension("exe"), None);
    assert_eq!(ImageFormat::from_extension(""), None);
}

#[test]
fn local_path_validation_rejects_remote_urls_unc_traversal_and_bad_extensions() {
    assert_eq!(validate_local_path(Path::new("/tmp/avatar.png")), Some(ImageFormat::Png));
    assert_eq!(validate_local_path(Path::new("/Users/me/pic.JPEG")), Some(ImageFormat::Jpeg));
    assert_eq!(
        validate_local_path(Path::new("C:\\Users\\me\\photo.webp")),
        Some(ImageFormat::Webp)
    );
    assert_eq!(validate_local_path(Path::new("D:/media/anim.gif")), Some(ImageFormat::Gif));

    // Remote URLs and schemes must never be accepted.
    assert_eq!(validate_local_path(Path::new("https://example.com/a.png")), None);
    assert_eq!(validate_local_path(Path::new("http://127.0.0.1/a.png")), None);
    assert_eq!(validate_local_path(Path::new("file:///tmp/a.png")), None);
    assert_eq!(validate_local_path(Path::new("data:image/png;base64,AA==")), None);
    assert_eq!(validate_local_path(Path::new("javascript:alert(1).png")), None);

    // UNC network shares, relative paths, traversal, control chars, ADS, and disallowed extensions.
    assert_eq!(validate_local_path(Path::new("\\\\evil-server\\share\\a.png")), None);
    assert_eq!(validate_local_path(Path::new("//evil-server/share/a.png")), None);
    assert_eq!(validate_local_path(Path::new("relative/avatar.png")), None);
    assert_eq!(validate_local_path(Path::new("/tmp/../etc/a.png")), None);
    assert_eq!(validate_local_path(Path::new("C:\\Users\\..\\evil.png")), None);
    assert_eq!(validate_local_path(Path::new("/tmp/bad\0name.png")), None);
    assert_eq!(validate_local_path(Path::new("/tmp/bad\nname.png")), None);
    assert_eq!(validate_local_path(Path::new("C:\\tmp\\evil.png:ads")), None);
    assert_eq!(validate_local_path(Path::new("/tmp/vector.svg")), None);
    assert_eq!(validate_local_path(Path::new("/tmp/noext")), None);
    assert_eq!(validate_local_path(Path::new("")), None);
}

#[test]
fn encoded_and_rgba_size_caps_are_enforced() {
    assert_eq!(validate_encoded("image/png", &[]), None);
    assert_eq!(validate_encoded("image/png", &[1, 2, 3]), Some(ImageFormat::Png));
    assert_eq!(validate_encoded("image/svg+xml", &[1, 2, 3]), None);

    let at_cap = vec![0u8; MAX_IMAGE_BYTES];
    assert_eq!(validate_encoded("image/jpeg", &at_cap), Some(ImageFormat::Jpeg));
    let over_cap = vec![0u8; MAX_IMAGE_BYTES + 1];
    assert_eq!(validate_encoded("image/jpeg", &over_cap), None);

    assert_eq!(validate_rgba(0, 1, &[]), None);
    assert_eq!(validate_rgba(1, 0, &[]), None);
    assert_eq!(validate_rgba(2, 2, &[0u8; 15]), None);
    assert_eq!(validate_rgba(2, 2, &[0u8; 16]), Some(16));
    assert_eq!(validate_rgba(MAX_IMAGE_DIMENSION + 1, 1, &[]), None);
    assert_eq!(validate_rgba(u32::MAX, u32::MAX, &[]), None);
}

#[test]
fn png_encoder_produces_valid_checksums_and_chunks() {
    assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926);
    assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);

    let pixels = vec![255, 0, 0, 255, 0, 255, 0, 255];
    let png = encode_rgba_as_png(2, 1, &pixels).expect("2x1 RGBA must encode");
    assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(&png[12..16], b"IHDR");
    assert_eq!(u32::from_be_bytes([png[16], png[17], png[18], png[19]]), 2);
    assert_eq!(u32::from_be_bytes([png[20], png[21], png[22], png[23]]), 1);
    assert_eq!(png[24], 8);
    assert_eq!(png[25], 6);
    assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");

    let resolved = resolve_in_memory_encoded(&NotificationImage::rgba(2, 1, pixels))
        .expect("in-memory RGBA resolves to PNG");
    assert_eq!(resolved.0, ImageFormat::Png);
    assert_eq!(resolved.1, png);
}

#[test]
fn path_to_file_uri_escapes_hostile_characters() {
    assert_eq!(
        path_to_file_uri(Path::new("C:\\Users\\Alice\\avatar.png")).as_deref(),
        Some("file:///C:/Users/Alice/avatar.png")
    );
    assert_eq!(
        path_to_file_uri(Path::new("/tmp/my avatar.jpg")).as_deref(),
        Some("file:///tmp/my%20avatar.jpg")
    );
    let hostile = path_to_file_uri(Path::new("C:\\Users\\A & B\\pic\"1'<>.png"))
        .expect("local path with punctuation produces escaped URI");
    assert_eq!(hostile, "file:///C:/Users/A%20%26%20B/pic%221%27%3C%3E.png");
    assert!(!hostile.contains('"'));
    assert!(!hostile.contains('\''));
    assert!(!hostile.contains('&'));
    assert!(!hostile.contains('<'));
    assert!(!hostile.contains('>'));
    assert_eq!(path_to_file_uri(Path::new("https://evil.example/a.png")), None);
}

#[test]
fn expiry_clamping_handles_zero_sub_ms_and_overflow() {
    assert_eq!(expiry_millis_i32(None), None);
    assert_eq!(expiry_millis_i32(Some(Duration::ZERO)), None);
    assert_eq!(expiry_millis_i32(Some(Duration::from_nanos(1))), Some(1));
    assert_eq!(expiry_millis_i32(Some(Duration::from_secs(5))), Some(5_000));
    assert_eq!(expiry_millis_i32(Some(Duration::MAX)), Some(i32::MAX));

    assert_eq!(expiry_millis_i64(None), None);
    assert_eq!(expiry_millis_i64(Some(Duration::ZERO)), None);
    assert_eq!(expiry_millis_i64(Some(Duration::from_nanos(500))), Some(1));
    assert_eq!(expiry_millis_i64(Some(Duration::MAX)), Some(i64::MAX));

    assert_eq!(expiry_millis_u32(Some(Duration::from_secs(10))), Some(10_000));
    assert_eq!(expiry_millis_u32(Some(Duration::MAX)), Some(i32::MAX as u32));

    assert_eq!(expiry_nanos_i64(None), None);
    assert_eq!(expiry_nanos_i64(Some(Duration::ZERO)), None);
    assert_eq!(expiry_nanos_i64(Some(Duration::from_nanos(1))), Some(1));
    assert_eq!(expiry_nanos_i64(Some(Duration::MAX)), Some(i64::MAX));

    assert_eq!(expiration_universal_time(1_000, None), None);
    assert_eq!(expiration_universal_time(1_000, Some(Duration::ZERO)), None);
    assert_eq!(
        expiration_universal_time(1_000, Some(Duration::from_secs(2))),
        Some(1_000 + 20_000_000)
    );
    assert_eq!(
        expiration_universal_time(1_000, Some(Duration::from_nanos(1))),
        Some(1_001)
    );
    assert_eq!(
        expiration_universal_time(i64::MAX - 10, Some(Duration::from_secs(10))),
        Some(i64::MAX)
    );
}

#[test]
fn expiry_tracker_cancels_supersedes_and_bounds_entries() {
    let mut tracker = ExpiryTracker::new(2);
    let g1 = tracker.arm("a");
    let g2 = tracker.arm("a");
    assert_ne!(g1, g2);
    assert!(!tracker.complete("a", g1));
    assert!(tracker.complete("a", g2));
    assert!(!tracker.complete("a", g2));

    let ga = tracker.arm("a");
    let gb = tracker.arm("b");
    assert_eq!(tracker.len(), 2);
    let gc = tracker.arm("c");
    assert_eq!(tracker.len(), 2);
    assert!(!tracker.complete("a", ga));
    tracker.cancel("b");
    assert!(!tracker.complete("b", gb));
    assert!(tracker.complete("c", gc));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn materialize_temp_file_writes_validated_extension_and_reads_back() {
    use std::path::PathBuf;
    let rgba = NotificationImage::rgba(1, 1, vec![10, 20, 30, 255]);
    let temp_path = materialize_temp_file(&rgba).expect("RGBA materializes to temp PNG");
    assert_eq!(temp_path.extension().and_then(|e| e.to_str()), Some("png"));
    let (fmt, bytes) = read_validated_bytes(&NotificationImage::path(&temp_path))
        .expect("materialized PNG reads back");
    assert_eq!(fmt, ImageFormat::Png);
    assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");

    let resolved = resolve_local_file_path(&NotificationImage::path(&temp_path));
    assert_eq!(resolved.as_deref(), Some(temp_path.as_path()));

    let missing = PathBuf::from("/nonexistent-rune-notify-path/missing.png");
    assert_eq!(resolve_local_file_path(&NotificationImage::path(missing)), None);
    std::fs::remove_file(&temp_path).ok();
}

#[test]
fn notification_builder_sets_avatar_image_and_expiry_backwards_compatibly() {
    let plain = Notification::new("n-plain", "Title");
    assert_eq!(plain.avatar, None);
    assert_eq!(plain.image, None);
    assert_eq!(plain.expires_after, None);

    let avatar = NotificationImage::png(vec![0x89, b'P', b'N', b'G']);
    let picture = NotificationImage::jpeg(vec![0xFF, 0xD8, 0xFF]);
    let rich = Notification::new("n-rich", "Alice")
        .body("Sent a photo")
        .avatar(avatar.clone())
        .image(picture.clone())
        .expires_after(Duration::from_secs(30));
    assert_eq!(rich.avatar, Some(avatar));
    assert_eq!(rich.image, Some(picture));
    assert_eq!(rich.expires_after, Some(Duration::from_secs(30)));
}