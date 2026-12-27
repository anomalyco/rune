use std::path::Path;
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use crate::image::{materialize_temp_file, read_validated_bytes, resolve_local_file_path};
use crate::image::{
    EXPIRY_TRACKER_MAX, ExpiryTracker, ImageFormat, adler32, crc32, encode_rgba_as_png,
    expiration_universal_time, expiry_millis_i32, expiry_millis_i64, expiry_millis_u32,
    expiry_nanos_i64, path_to_file_uri, probe_encoded_dimensions, resolve_in_memory_encoded,
    validate_encoded, validate_encoded_dimensions, validate_local_path, validate_rgba,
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

fn minimal_png_header(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out
}

fn minimal_jpeg_header(sof_marker: u8, width: u16, height: u16) -> Vec<u8> {
    let mut out = Vec::new();
    // SOI
    out.extend_from_slice(&[0xFF, 0xD8]);
    // Preceding APP0 segment (length 4 = 2 length bytes + 2 payload bytes)
    out.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00]);
    // Extra 0xFF fill bytes before SOF marker, then SOF segment (length 11: P, Y, X, Nf, 1 comp)
    out.extend_from_slice(&[0xFF, 0xFF, sof_marker, 0x00, 0x0B, 0x08]);
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
    out
}

fn minimal_gif_header(width: u16, height: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out
}

fn minimal_webp_vp8x_header(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(30);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&22u32.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(b"VP8X");
    out.extend_from_slice(&10u32.to_le_bytes());
    out.extend_from_slice(&[0u8; 4]);
    let w = width - 1;
    let h = height - 1;
    out.extend_from_slice(&[(w & 0xFF) as u8, ((w >> 8) & 0xFF) as u8, ((w >> 16) & 0xFF) as u8]);
    out.extend_from_slice(&[(h & 0xFF) as u8, ((h >> 8) & 0xFF) as u8, ((h >> 16) & 0xFF) as u8]);
    out
}

#[test]
fn encoded_dimension_probe_accepts_valid_and_rejects_oversized_headers() {
    // PNG: valid bounds, generated RGBA PNG, oversized bomb, zero, truncated, and mismatched format.
    let valid_png = minimal_png_header(MAX_IMAGE_DIMENSION, MAX_IMAGE_DIMENSION);
    assert_eq!(
        validate_encoded_dimensions(ImageFormat::Png, &valid_png),
        Some((MAX_IMAGE_DIMENSION, MAX_IMAGE_DIMENSION))
    );
    let encoded_rgba = encode_rgba_as_png(3, 2, &[0u8; 24]).expect("3x2 RGBA encodes to PNG");
    assert_eq!(validate_encoded_dimensions(ImageFormat::Png, &encoded_rgba), Some((3, 2)));

    let bomb_png = minimal_png_header(65_535, 65_535);
    assert_eq!(probe_encoded_dimensions(ImageFormat::Png, &bomb_png), Some((65_535, 65_535)));
    assert_eq!(validate_encoded_dimensions(ImageFormat::Png, &bomb_png), None);
    assert_eq!(
        validate_encoded_dimensions(ImageFormat::Png, &minimal_png_header(MAX_IMAGE_DIMENSION + 1, 1)),
        None
    );
    assert_eq!(
        validate_encoded_dimensions(ImageFormat::Png, &minimal_png_header(1, MAX_IMAGE_DIMENSION + 1)),
        None
    );
    assert_eq!(validate_encoded_dimensions(ImageFormat::Png, &minimal_png_header(0, 16)), None);
    assert_eq!(validate_encoded_dimensions(ImageFormat::Png, b"\x89PNG\r\n\x1a\n"), None);
    assert_eq!(validate_encoded_dimensions(ImageFormat::Jpeg, &valid_png), None);

    // JPEG: baseline SOF0 (0xC0) & progressive SOF2 (0xC2), oversized bomb, zero, SOS-before-SOF.
    let valid_jpg = minimal_jpeg_header(0xC0, 1920, 1080);
    assert_eq!(validate_encoded_dimensions(ImageFormat::Jpeg, &valid_jpg), Some((1920, 1080)));
    let valid_prog_jpg = minimal_jpeg_header(0xC2, MAX_IMAGE_DIMENSION as u16, 512);
    assert_eq!(
        validate_encoded_dimensions(ImageFormat::Jpeg, &valid_prog_jpg),
        Some((MAX_IMAGE_DIMENSION, 512))
    );
    let bomb_jpg = minimal_jpeg_header(0xC0, (MAX_IMAGE_DIMENSION + 1) as u16, 64);
    assert_eq!(
        probe_encoded_dimensions(ImageFormat::Jpeg, &bomb_jpg),
        Some((MAX_IMAGE_DIMENSION + 1, 64))
    );
    assert_eq!(validate_encoded_dimensions(ImageFormat::Jpeg, &bomb_jpg), None);
    assert_eq!(
        validate_encoded_dimensions(ImageFormat::Jpeg, &minimal_jpeg_header(0xC2, 64, 5000)),
        None
    );
    assert_eq!(
        validate_encoded_dimensions(ImageFormat::Jpeg, &minimal_jpeg_header(0xC0, 0, 64)),
        None
    );
    assert_eq!(
        validate_encoded_dimensions(ImageFormat::Jpeg, &[0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02]),
        None
    );

    // GIF & WebP: valid and oversized headers.
    assert_eq!(
        validate_encoded_dimensions(ImageFormat::Gif, &minimal_gif_header(640, 480)),
        Some((640, 480))
    );
    assert_eq!(
        validate_encoded_dimensions(ImageFormat::Gif, &minimal_gif_header(5000, 64)),
        None
    );
    assert_eq!(
        validate_encoded_dimensions(ImageFormat::Webp, &minimal_webp_vp8x_header(800, 600)),
        Some((800, 600))
    );
    assert_eq!(
        validate_encoded_dimensions(ImageFormat::Webp, &minimal_webp_vp8x_header(10_000, 10_000)),
        None
    );
}

#[test]
fn expiry_tracker_cancels_and_supersedes_generations() {
    let mut tracker = ExpiryTracker::default();
    let (g1, exp1) = tracker.arm_at("a", 1_000, Duration::from_secs(30));
    assert!(exp1.is_empty());
    let (g2, exp2) = tracker.arm_at("a", 2_000, Duration::from_secs(60));
    assert!(exp2.is_empty());
    assert_ne!(g1, g2);
    assert!(!tracker.complete("a", g1));
    assert!(tracker.complete("a", g2));
    assert!(!tracker.complete("a", g2));

    let (gb, _) = tracker.arm_at("b", 3_000, Duration::MAX);
    assert_eq!(tracker.len(), 1);
    tracker.cancel("b");
    assert!(!tracker.complete("b", gb));
    assert_eq!(tracker.len(), 0);
}

#[test]
fn expiry_tracker_preserves_over_512_active_timers_and_sweeps_only_expired() {
    let mut tracker = ExpiryTracker::default();
    let base_ms: u64 = 1_000;
    let total = EXPIRY_TRACKER_MAX + 88;

    // Arm >512 concurrently active timers; none may be evicted while still live.
    let mut armed = Vec::with_capacity(total);
    for i in 0..total {
        let id = format!("live-{i}");
        let (seq, expired) = tracker.arm_at(&id, base_ms, Duration::from_secs(60));
        assert!(expired.is_empty(), "live timers must never be swept before their deadline");
        armed.push((id, seq));
    }
    assert_eq!(tracker.len(), total);

    // Every single active timer — including the earliest IDs (0..88) — must still expire cleanly.
    for (id, seq) in armed {
        assert!(tracker.complete(&id, seq), "active notification {id} must not be evicted");
    }
    assert_eq!(tracker.len(), 0);

    // Now verify past-deadline entries ARE swept once over EXPIRY_TRACKER_MAX without touching
    // still-live entries or a re-armed ID.
    let mut short_lived = Vec::with_capacity(EXPIRY_TRACKER_MAX);
    for i in 0..EXPIRY_TRACKER_MAX {
        let id = format!("short-{i}");
        let (seq, expired) = tracker.arm_at(&id, base_ms, Duration::from_secs(5));
        assert!(expired.is_empty());
        short_lived.push((id, seq));
    }
    let mut long_lived = Vec::with_capacity(10);
    for i in 0..10 {
        let id = format!("long-{i}");
        let (seq, expired) = tracker.arm_at(&id, base_ms, Duration::from_secs(60));
        assert!(expired.is_empty());
        long_lived.push((id, seq));
    }

    // Re-arm one already-past-deadline ID ("short-0") at base_ms + 10s: it must NOT appear in
    // `expired` (which would cancel the brand-new post), while the other 511 overdue entries are
    // swept and the 10 still-live long timers stay intact.
    let after_short_ms = base_ms + 10_000;
    let (rearmed_seq, swept) = tracker.arm_at("short-0", after_short_ms, Duration::from_secs(60));
    assert_eq!(swept.len(), EXPIRY_TRACKER_MAX - 1);
    assert!(!swept.iter().any(|id| id.as_str() == "short-0"));
    assert_eq!(tracker.len(), 11);

    // Late callbacks for swept entries must not trigger duplicate removals.
    for (id, seq) in short_lived {
        assert!(!tracker.complete(&id, seq));
    }
    // Re-armed entry and all 10 long-lived entries still complete cleanly.
    assert!(tracker.complete("short-0", rearmed_seq));
    for (id, seq) in long_lived {
        assert!(tracker.complete(&id, seq));
    }
    assert_eq!(tracker.len(), 0);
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

#[test]
fn resolve_in_memory_encoded_rejects_oversized_and_truncated_headers() {
    let oversized_png = minimal_png_header(5000, 5000);
    assert_eq!(resolve_in_memory_encoded(&NotificationImage::png(oversized_png)), None);
    assert_eq!(
        resolve_in_memory_encoded(&NotificationImage::png(minimal_png_header(
            MAX_IMAGE_DIMENSION + 1,
            1
        ))),
        None
    );
    assert_eq!(
        resolve_in_memory_encoded(&NotificationImage::png(minimal_png_header(0, 16))),
        None
    );
    assert_eq!(
        resolve_in_memory_encoded(&NotificationImage::png(b"\x89PNG\r\n\x1a\n".to_vec())),
        None
    );
    let valid_png = minimal_png_header(MAX_IMAGE_DIMENSION, MAX_IMAGE_DIMENSION);
    assert_eq!(
        resolve_in_memory_encoded(&NotificationImage::png(valid_png.clone())),
        Some((ImageFormat::Png, valid_png))
    );
    assert_eq!(
        resolve_in_memory_encoded(&NotificationImage::jpeg(minimal_jpeg_header(0xC0, 5000, 16))),
        None
    );
    let valid_jpg = minimal_jpeg_header(0xC0, 32, 24);
    assert_eq!(
        resolve_in_memory_encoded(&NotificationImage::jpeg(valid_jpg.clone())),
        Some((ImageFormat::Jpeg, valid_jpg))
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn file_image_helpers_reject_oversized_and_truncated_headers() {
    let dir = std::env::temp_dir();
    let pid = std::process::id();
    let oversized_png_path = dir.join(format!("rune-notify-oversized-{pid}.png"));
    let truncated_png_path = dir.join(format!("rune-notify-truncated-{pid}.png"));
    let valid_png_path = dir.join(format!("rune-notify-valid-{pid}.png"));
    let oversized_jpg_path = dir.join(format!("rune-notify-oversized-{pid}.jpg"));
    let valid_jpg_path = dir.join(format!("rune-notify-valid-{pid}.jpg"));

    let oversized_png = minimal_png_header(5000, 5000);
    let valid_png = minimal_png_header(16, 16);
    let oversized_jpg = minimal_jpeg_header(0xC0, 5000, 16);
    let valid_jpg = minimal_jpeg_header(0xC0, 32, 24);

    assert_eq!(read_validated_bytes(&NotificationImage::png(oversized_png.clone())), None);
    assert_eq!(resolve_local_file_path(&NotificationImage::png(oversized_png.clone())), None);
    assert_eq!(materialize_temp_file(&NotificationImage::png(oversized_png.clone())), None);

    std::fs::write(&oversized_png_path, &oversized_png).expect("write oversized png");
    std::fs::write(&truncated_png_path, b"\x89PNG\r\n\x1a\n").expect("write truncated png");
    std::fs::write(&valid_png_path, &valid_png).expect("write valid png");
    std::fs::write(&oversized_jpg_path, &oversized_jpg).expect("write oversized jpg");
    std::fs::write(&valid_jpg_path, &valid_jpg).expect("write valid jpg");

    assert_eq!(read_validated_bytes(&NotificationImage::path(&oversized_png_path)), None);
    assert_eq!(resolve_local_file_path(&NotificationImage::path(&oversized_png_path)), None);
    assert_eq!(materialize_temp_file(&NotificationImage::path(&oversized_png_path)), None);
    assert_eq!(read_validated_bytes(&NotificationImage::path(&truncated_png_path)), None);
    assert_eq!(resolve_local_file_path(&NotificationImage::path(&truncated_png_path)), None);
    assert_eq!(read_validated_bytes(&NotificationImage::path(&oversized_jpg_path)), None);
    assert_eq!(resolve_local_file_path(&NotificationImage::path(&oversized_jpg_path)), None);

    assert_eq!(
        read_validated_bytes(&NotificationImage::path(&valid_png_path)),
        Some((ImageFormat::Png, valid_png.clone()))
    );
    assert_eq!(
        resolve_local_file_path(&NotificationImage::path(&valid_png_path)).as_deref(),
        Some(valid_png_path.as_path())
    );
    assert_eq!(
        read_validated_bytes(&NotificationImage::path(&valid_jpg_path)),
        Some((ImageFormat::Jpeg, valid_jpg))
    );
    assert_eq!(
        resolve_local_file_path(&NotificationImage::path(&valid_jpg_path)).as_deref(),
        Some(valid_jpg_path.as_path())
    );
    let materialized = resolve_local_file_path(&NotificationImage::png(valid_png))
        .expect("valid encoded PNG materializes");
    std::fs::remove_file(&materialized).ok();

    for path in [
        &oversized_png_path,
        &truncated_png_path,
        &valid_png_path,
        &oversized_jpg_path,
        &valid_jpg_path,
    ] {
        std::fs::remove_file(path).ok();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn private_temp_dir_uses_unique_non_symlink_directory() {
    use crate::image::{create_private_temp_dir_in, verify_private_dir};

    let base = std::env::temp_dir().join(format!("rune-notify-dir-test-{}", std::process::id()));
    std::fs::remove_dir_all(&base).ok();
    std::fs::create_dir_all(&base).expect("create test base");

    let first = create_private_temp_dir_in(&base).expect("first private dir");
    let second = create_private_temp_dir_in(&base).expect("second private dir");
    assert_ne!(first, second);
    let predictable = base.join(format!("rune-notify-img-{}", std::process::id()));
    assert_ne!(first, predictable);

    let file_path = base.join("not-a-dir");
    std::fs::write(&file_path, b"x").expect("write file");

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let id = verify_private_dir(&first, None).expect("valid 0700 dir");
        assert_eq!(verify_private_dir(&first, Some(id)), Some(id));
        assert_eq!(verify_private_dir(&first, Some((id.0, id.1, id.2.wrapping_add(1)))), None);
        assert_eq!(verify_private_dir(&file_path, None), None);

        let victim = base.join("victim");
        std::fs::create_dir(&victim).expect("create victim");
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        assert_eq!(verify_private_dir(&victim, None), None);

        symlink(&victim, &predictable).expect("symlink predictable");
        assert_eq!(verify_private_dir(&predictable, None), None);
        let third = create_private_temp_dir_in(&base).expect("third private dir");
        assert_ne!(third, predictable);
        let victim_mode = std::fs::symlink_metadata(&victim).expect("stat victim").permissions().mode() & 0o777;
        assert_eq!(victim_mode, 0o755);
    }
    #[cfg(not(unix))]
    {
        assert!(verify_private_dir(&first));
        assert!(!verify_private_dir(&file_path));
    }

    std::fs::remove_dir_all(&base).ok();
}
