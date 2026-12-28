//! Tests for animated AVIF (`avis`) sequence probing, validation, timing, orientation, and
//! multi-frame alpha decoding.

use super::orientation::AvifOrientation;
use crate::decode::orient::Orientation;
use crate::header::bmff::{is_avif, is_avif_sequence};

/// Clean-room 2-frame 8x8 RGBA `avis` (4 fps, 250 ms/frame, infinite loop):
/// - frame 0: red, left half alpha ~128, right half alpha ~0
/// - frame 1: green, left half alpha ~255, right half alpha ~64
const ALPHA_AVIS_B64: &str = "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";

fn alpha_avis() -> Vec<u8> {
    let val = |b: u8| -> u8 {
        match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("invalid base64 byte {b}"),
        }
    };
    let raw = ALPHA_AVIS_B64.as_bytes();
    let mut out = Vec::with_capacity(raw.len() * 3 / 4);
    for chunk in raw.chunks_exact(4) {
        let a = val(chunk[0]);
        let b = val(chunk[1]);
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2]);
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3]);
                out.push((c << 6) | d);
            }
        }
    }
    out
}

#[test]
fn sniffs_avis_and_maps_tkhd_d4_matrices() {
    let bytes = alpha_avis();
    assert!(is_avif(&bytes));
    assert!(is_avif_sequence(&bytes));
    assert!(!is_avif_sequence(b"\x00\x00\x00\x14ftypavif\x00\x00\x00\x00avif"));
    assert!(is_avif_sequence(b"\x00\x00\x00\x18ftypavif\x00\x00\x00\x00avifavis"));

    const ONE: i32 = 0x0001_0000;
    const NEG: i32 = -0x0001_0000;
    const W: i32 = 0x4000_0000;
    let cases = [
        ([ONE, 0, 0, 0, ONE, 0, 0, 0, W], Orientation::NoTransforms, false),
        ([0, ONE, 0, NEG, 0, 0, 0, 0, W], Orientation::Rotate90, true),
        ([NEG, 0, 0, 0, NEG, 0, 0, 0, W], Orientation::Rotate180, false),
        ([0, NEG, 0, ONE, 0, 0, 0, 0, W], Orientation::Rotate270, true),
        ([NEG, 0, 0, 0, ONE, 0, 0, 0, W], Orientation::FlipHorizontal, false),
        ([0, ONE, 0, ONE, 0, 0, 0, 0, W], Orientation::Rotate90FlipH, true),
        ([ONE, 0, 0, 0, NEG, 0, 0, 0, W], Orientation::FlipVertical, false),
        ([0, NEG, 0, NEG, 0, 0, 0, 0, W], Orientation::Rotate270FlipH, true),
    ];
    for (mat, want, swaps) in cases {
        let o = AvifOrientation::from_tkhd_matrix(mat);
        assert_eq!(o.to_image_orientation(), want);
        assert_eq!(o.swaps_axes(), swaps);
    }
}

#[cfg(not(all(
    feature = "avif",
    feature = "animated",
    not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))
)))]
#[test]
fn avif_sequences_available_is_false_without_avif_and_animated() {
    assert!(!crate::avif_sequences_available());
}

#[cfg(all(
    feature = "avif",
    not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))
))]
mod native {
    use std::sync::Arc;

    use super::alpha_avis;
    use crate::animated::Motion;
    use crate::avif::{AvifFrames, is_codec_unavailable, scan_sequence_ends, sequence_dimensions_with_limits};
    use crate::{ImageLimits, decode};

    #[test]
    fn scans_timing_and_enforces_predecode_limits() {
        let bytes = alpha_avis();
        assert_eq!(
            sequence_dimensions_with_limits(&bytes, ImageLimits::new()),
            Ok((8, 8))
        );
        let ends = scan_sequence_ends(&bytes).expect("scan ends");
        assert_eq!(ends.len(), 2);
        assert!((ends[0] - 0.25).abs() < 1e-6, "ends={ends:?}");
        assert!((ends[1] - 0.50).abs() < 1e-6, "ends={ends:?}");

        let tight_side = ImageLimits::new().with_max_side(7);
        assert!(sequence_dimensions_with_limits(&bytes, tight_side).is_err());
        let tight_px = ImageLimits::new().with_max_pixels(63);
        assert!(sequence_dimensions_with_limits(&bytes, tight_px).is_err());
        let tight_enc = ImageLimits::new().with_max_encoded_bytes((bytes.len() - 1) as u64);
        assert!(sequence_dimensions_with_limits(&bytes, tight_enc).is_err());

        // Malformed avis (missing moov) fails fatally before backend lookup.
        let no_moov = b"\x00\x00\x00\x14ftypavis\x00\x00\x00\x00avis";
        let err = AvifFrames::open(Arc::from(no_moov.as_slice()), ImageLimits::new(), false)
            .err()
            .expect("missing moov must fail");
        assert!(!is_codec_unavailable(&err), "unexpected error: {err}");
    }

    #[test]
    fn decodes_multiframe_alpha_timing_first_frame_and_streaming() {
        let bytes = alpha_avis();
        let shared: Arc<[u8]> = Arc::from(bytes.as_slice());
        let (mut frames, size, plays) = match AvifFrames::open(Arc::clone(&shared), ImageLimits::new(), false) {
            Ok(v) => v,
            Err(e) if is_codec_unavailable(&e) => return,
            Err(e) => panic!("unexpected AvifFrames::open error: {e}"),
        };
        assert_eq!(size, (8, 8));
        assert_eq!(plays, None, "loop=0 must loop forever");

        let f0 = frames.next_frame().expect("frame 0").expect("decode frame 0");
        let f1 = frames.next_frame().expect("frame 1").expect("decode frame 1");
        assert!(frames.next_frame().is_none());
        assert_eq!((f0.width, f0.height), (8, 8));
        assert_eq!((f1.width, f1.height), (8, 8));
        assert!((f0.delay_ms - 250.0).abs() < 1e-3);
        assert!((f1.delay_ms - 250.0).abs() < 1e-3);

        // Frame 0: red, left half semi-transparent (~128), right half transparent (~0).
        let px = |rgba: &[u8], x: usize, y: usize| -> [u8; 4] {
            let i = (y * 8 + x) * 4;
            [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
        };
        let f0_l = px(&f0.rgba, 1, 4);
        let f0_r = px(&f0.rgba, 6, 4);
        assert!(f0_l[0] > 180 && f0_l[1] < 60 && f0_l[2] < 60, "f0 left={f0_l:?}");
        assert!((100..=156).contains(&f0_l[3]), "f0 left alpha={f0_l:?}");
        assert!(f0_r[3] <= 24, "f0 right alpha={f0_r:?}");

        // Frame 1: green, left half opaque (~255), right half translucent (~64).
        let f1_l = px(&f1.rgba, 1, 4);
        let f1_r = px(&f1.rgba, 6, 4);
        assert!(f1_l[1] > 180 && f1_l[0] < 60 && f1_l[2] < 60, "f1 left={f1_l:?}");
        assert!(f1_l[3] >= 230, "f1 left alpha={f1_l:?}");
        assert!((36..=92).contains(&f1_r[3]), "f1 right alpha={f1_r:?}");

        // Full decode path produces an eager 2-frame animation.
        let decoded = decode::decode_with_limits_alive(Arc::clone(&shared), ImageLimits::new(), &|| true)
            .expect("alive")
            .expect("decode eager");
        let motion = decoded.motion.as_deref().expect("animated motion");
        assert!(matches!(motion, Motion::Eager(_)));
        assert_eq!(motion.effective_ends().len(), 2);

        // first_frame_only returns a still frame 0.
        let still = decode::decode_with_limits_alive(
            Arc::clone(&shared),
            ImageLimits::new().with_first_frame_only(true),
            &|| true,
        )
        .expect("alive")
        .expect("decode first frame");
        assert!(still.motion.is_none());
        assert_eq!(still.mips.first().map(|m| (m.width, m.height)), Some((8, 8)));

        // Streaming threshold below total frame bytes returns a StreamMotion that can decode frame 1.
        let streamed = decode::decode_with_limits_alive(
            Arc::clone(&shared),
            ImageLimits::new().with_stream_animations_over(1),
            &|| true,
        )
        .expect("alive")
        .expect("decode streamed");
        let sm = streamed.motion.as_deref().expect("stream motion");
        assert!(sm.is_stream_backed());
        let (sw, sh, srgba) = sm.frame_rgba(&streamed.mips, 1).expect("stream frame 1");
        assert_eq!((sw, sh), (8, 8));
        assert!(px(&srgba, 1, 4)[1] > 180);

        // Cancellation returns None.
        assert!(decode::decode_with_limits_alive(Arc::clone(&shared), ImageLimits::new(), &|| false).is_none());

        // raster_rgba_contain decodes frame 0 of an avis sequence cleanly.
        let (cw, ch, _) = crate::raster_rgba_contain(&bytes, 4, 4, ImageLimits::new()).expect("contain");
        assert_eq!((cw, ch), (4, 4));
    }

    #[test]
    fn applies_tkhd_rotation_and_elst_finite_play_count() {
        let mut bytes = alpha_avis();
        // Flip first track's elst repeat flag (1 -> 0) to request a single play.
        let elst_pos = bytes.windows(4).position(|w| w == b"elst").unwrap();
        assert_eq!(bytes[elst_pos + 7], 1);
        bytes[elst_pos + 7] = 0;

        // Rotate first track's v1 tkhd matrix by 180 degrees so left/right alpha halves swap.
        let tkhd_pos = bytes.windows(4).position(|w| w == b"tkhd").unwrap();
        assert_eq!(bytes[tkhd_pos + 4], 1, "expected v1 tkhd");
        let mat_off = tkhd_pos + 4 + 4 + 32 + 16;
        let neg_one = (-0x0001_0000i32).to_be_bytes();
        bytes[mat_off..mat_off + 4].copy_from_slice(&neg_one); // a = -1
        bytes[mat_off + 16..mat_off + 20].copy_from_slice(&neg_one); // d = -1

        let (mut frames, _, plays) = match AvifFrames::open(Arc::from(bytes.as_slice()), ImageLimits::new(), false) {
            Ok(v) => v,
            Err(e) if is_codec_unavailable(&e) => return,
            Err(e) => panic!("unexpected error: {e}"),
        };
        assert_eq!(plays, Some(1));
        let f0 = frames.next_frame().unwrap().unwrap();
        let left_a = f0.rgba[(4 * 8 + 1) * 4 + 3];
        let right_a = f0.rgba[(4 * 8 + 6) * 4 + 3];
        assert!(left_a <= 24, "rotated left alpha={left_a}");
        assert!((100..=156).contains(&right_a), "rotated right alpha={right_a}");
    }
}
