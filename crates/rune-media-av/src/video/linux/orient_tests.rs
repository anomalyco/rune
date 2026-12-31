//! Unit and (on Linux with GStreamer installed) fixture tests for Linux video orientation.

use super::orient::{parse_image_orientation, upright_size};
use crate::native_surface::{ByteFrame, ColorGamut, ColorInfo, Format, Matrix, Orient, Transfer};
use crate::video::nv12;

#[test]
fn parses_all_gstreamer_image_orientation_tags() {
    let cases = [
        ("rotate-0", Orient::UP),
        ("rotate-90", Orient::ROTATE_90_CW),
        ("rotate-180", Orient::ROTATE_180),
        ("rotate-270", Orient::ROTATE_270_CW),
        ("flip-rotate-0", Orient::FLIP_H),
        ("flip-rotate-90", Orient::TRANSVERSE),
        ("flip-rotate-180", Orient::FLIP_V),
        ("flip-rotate-270", Orient::TRANSPOSE),
        ("  rotate-270\n", Orient::ROTATE_270_CW),
    ];
    for (tag, want) in cases {
        assert_eq!(parse_image_orientation(tag), Some(want), "tag {tag:?}");
    }
    for invalid in ["", "   ", "rotate-45", "rotate-360", "auto", "ROTATE-90", "flip"] {
        assert_eq!(parse_image_orientation(invalid), None, "invalid tag {invalid:?}");
    }
}

#[test]
fn upright_size_swaps_only_quarter_turns_and_diagonals() {
    for o in [Orient::UP, Orient::ROTATE_180, Orient::FLIP_H, Orient::FLIP_V] {
        assert_eq!(upright_size(64, 32, o), (64, 32), "{o:?}");
    }
    for o in [Orient::ROTATE_90_CW, Orient::ROTATE_270_CW, Orient::TRANSPOSE, Orient::TRANSVERSE] {
        assert_eq!(upright_size(64, 32, o), (32, 64), "{o:?}");
    }
}

#[test]
fn image_orientation_tags_match_flip_then_clockwise_rotation_pixels() {
    // 4x2 BGRA buffer with distinct quadrants: red TL, green TR, blue BL, white BR.
    let r = [0u8, 0, 255, 255];
    let g = [0u8, 255, 0, 255];
    let b = [255u8, 0, 0, 255];
    let w = [255u8, 255, 255, 255];
    let mut bgra = Vec::with_capacity(4 * 2 * 4);
    for px in [r, r, g, g, b, b, w, w] {
        bgra.extend_from_slice(&px);
    }
    let frame = ByteFrame {
        width: 4,
        height: 2,
        format: Format::Bgra,
        color: ColorInfo {
            matrix: Matrix::Bt709,
            transfer: Transfer::Srgb,
            gamut: ColorGamut::Srgb,
        },
        planes: [bgra, Vec::new()],
    };

    let red = [255u8, 0, 0, 255];
    let green = [0u8, 255, 0, 255];
    let blue = [0u8, 0, 255, 255];
    let white = [255u8, 255, 255, 255];

    // Expected (upright_w, upright_h, [TL, TR, BL, BR]) for each GStreamer tag.
    let cases = [
        ("rotate-0", 4, 2, [red, green, blue, white]),
        ("rotate-90", 2, 4, [blue, red, white, green]),
        ("rotate-180", 4, 2, [white, blue, green, red]),
        ("rotate-270", 2, 4, [green, white, red, blue]),
        ("flip-rotate-0", 4, 2, [green, red, white, blue]),
        ("flip-rotate-90", 2, 4, [white, green, blue, red]),
        ("flip-rotate-180", 4, 2, [blue, white, red, green]),
        ("flip-rotate-270", 2, 4, [red, blue, green, white]),
    ];

    for (tag, want_w, want_h, want_corners) in cases {
        let orient = parse_image_orientation(tag).expect("valid tag");
        let (uw, uh, rgba) = nv12::byte_frame_to_rgba(&frame, orient).expect("convert");
        assert_eq!((uw, uh), (want_w, want_h), "tag {tag}");
        let at = |x: u32, y: u32| {
            let i = (y * uw + x) as usize * 4;
            [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
        };
        let got = [at(0, 0), at(uw - 1, 0), at(0, uh - 1), at(uw - 1, uh - 1)];
        assert_eq!(got, want_corners, "tag {tag}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_headless_player_quadrants_rot90_reports_upright_size_and_orient() {
    use super::thumbnail::is_missing_gstreamer_error;
    use crate::video::{Kind, MediaSource, VirtualFrameRequest, VirtualPicture};

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rune/tests/fixtures/quadrants-rot90.mp4");
    let source = MediaSource::File(path);
    let mut native = super::Native::default();
    let meta = match super::probe(&mut native, &source, &[], Kind::Video) {
        Ok(meta) => meta,
        Err(err) if is_missing_gstreamer_error(&err) => return,
        Err(err) => panic!("probe quadrants-rot90.mp4 failed: {err}"),
    };
    assert_eq!(meta.size, Some((32, 64)), "expected upright natural_size for rotated clip");

    let req = VirtualFrameRequest { at: 0.125, frame_step: 0.25, drawn_px: None };
    let (pic, _pts) = super::decode(&mut native, &source, &[], req).expect("decode rotated frame");
    let VirtualPicture::Bytes { frame, orient } = pic;
    assert_eq!(orient, Orient::ROTATE_270_CW);
    let (uw, uh, rgba) = nv12::byte_frame_to_rgba(&frame, orient).expect("orient frame");
    assert_eq!((uw, uh), (32, 64));

    let sample = |qx: u32, qy: u32| {
        let x = qx * 16 + 8;
        let y = qy * 32 + 16;
        let i = (y * uw + x) as usize * 4;
        [rgba[i], rgba[i + 1], rgba[i + 2]]
    };
    let (tl, tr, bl, br) = (sample(0, 0), sample(1, 0), sample(0, 1), sample(1, 1));
    assert!(tl[1] > 180 && tl[0] < 80 && tl[2] < 80, "top-left should be green: {tl:?}");
    assert!(tr[0] > 180 && tr[1] > 180 && tr[2] > 180, "top-right should be white: {tr:?}");
    assert!(bl[0] > 180 && bl[1] < 80 && bl[2] < 80, "bottom-left should be red: {bl:?}");
    assert!(br[2] > 180 && br[0] < 80 && br[1] < 80, "bottom-right should be blue: {br:?}");
}
