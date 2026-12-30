//! Unit and (when runtime `libvpx` is present) live-decode tests for WebM `V_VP9` + alpha.
#![forbid(unsafe_code)]

use super::demux::{demux, vp9_packet_has_visible_frame};
use super::yuv::{AlphaPlane, ColorMatrix, YuvFrame, yuv_to_rgba8};
use super::{WebmError, checked_plane_len, checked_rgba_bytes_with, webm_available, webm_release};
use crate::header::webm_probe::{
    MAX_EBML_HEADER_BYTES, MAX_WEBM_FRAMES, is_webm, parse_header,
};
use crate::{ImageLimits, RasterFormat, RasterInfo, probe_raster, probe_raster_with_format};

/// Real 32x32, 3-frame, 10 fps, lossless `V_VP9` + `AlphaMode = 1` (`BlockAdditions`) WebM clip
/// generated with `ffmpeg -c:v libvpx-vp9 -pix_fmt yuva420p -lossless 1 -auto-alt-ref 0 -an`.
/// Outer 4 px border: transparent (`a = 0`). Next 4 px ring: semi-transparent (`a = 128`).
/// Inner 16x16 square: opaque (`a = 255`), red (frame 0), green (frame 1), blue (frame 2).
#[rustfmt::skip]
const VP9_ALPHA_WEBM: &[u8] = &[
    0x1a, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x86, 0x81, 0x01, 0x42, 0xf7, 0x81, 0x01, 0x42, 0xf2, 0x81,
    0x04, 0x42, 0xf3, 0x81, 0x08, 0x42, 0x82, 0x84, 0x77, 0x65, 0x62, 0x6d, 0x42, 0x87, 0x81, 0x02,
    0x42, 0x85, 0x81, 0x02, 0x18, 0x53, 0x80, 0x67, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xc7,
    0x11, 0x4d, 0x9b, 0x74, 0xba, 0x4d, 0xbb, 0x8b, 0x53, 0xab, 0x84, 0x15, 0x49, 0xa9, 0x66, 0x53,
    0xac, 0x81, 0xa1, 0x4d, 0xbb, 0x8b, 0x53, 0xab, 0x84, 0x16, 0x54, 0xae, 0x6b, 0x53, 0xac, 0x81,
    0xd8, 0x4d, 0xbb, 0x8c, 0x53, 0xab, 0x84, 0x12, 0x54, 0xc3, 0x67, 0x53, 0xac, 0x82, 0x01, 0x38,
    0x4d, 0xbb, 0x8c, 0x53, 0xab, 0x84, 0x1c, 0x53, 0xbb, 0x6b, 0x53, 0xac, 0x82, 0x03, 0xb1, 0xec,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x59, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x15, 0x49, 0xa9, 0x66, 0xb2, 0x2a, 0xd7, 0xb1, 0x83, 0x0f, 0x42, 0x40, 0x4d, 0x80, 0x8d,
    0x4c, 0x61, 0x76, 0x66, 0x36, 0x33, 0x2e, 0x31, 0x36, 0x2e, 0x31, 0x30, 0x30, 0x57, 0x41, 0x8d,
    0x4c, 0x61, 0x76, 0x66, 0x36, 0x33, 0x2e, 0x31, 0x36, 0x2e, 0x31, 0x30, 0x30, 0x44, 0x89, 0x88,
    0x40, 0x72, 0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x16, 0x54, 0xae, 0x6b, 0xdb, 0xae, 0x01, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x52, 0xd7, 0x81, 0x01, 0x73, 0xc5, 0x88, 0x17, 0x81, 0x8d, 0xcd,
    0x19, 0xf6, 0x9c, 0x09, 0x9c, 0x81, 0x00, 0x22, 0xb5, 0x9c, 0x83, 0x75, 0x6e, 0x64, 0x88, 0x81,
    0x00, 0x86, 0x85, 0x56, 0x5f, 0x56, 0x50, 0x39, 0x83, 0x81, 0x01, 0x23, 0xe3, 0x83, 0x84, 0x05,
    0xf5, 0xe1, 0x00, 0xe0, 0x94, 0xb0, 0x81, 0x20, 0xba, 0x81, 0x20, 0x9a, 0x81, 0x02, 0x53, 0xc0,
    0x81, 0x01, 0x55, 0xb0, 0x84, 0x55, 0xb9, 0x81, 0x01, 0x55, 0xee, 0x81, 0x01, 0xec, 0x01, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x12, 0x54, 0xc3, 0x67, 0x40, 0x80, 0x73, 0x73,
    0xa0, 0x63, 0xc0, 0x80, 0x67, 0xc8, 0x9a, 0x45, 0xa3, 0x87, 0x45, 0x4e, 0x43, 0x4f, 0x44, 0x45,
    0x52, 0x44, 0x87, 0x8d, 0x4c, 0x61, 0x76, 0x66, 0x36, 0x33, 0x2e, 0x31, 0x36, 0x2e, 0x31, 0x30,
    0x30, 0x73, 0x73, 0xda, 0x63, 0xc0, 0x8b, 0x63, 0xc5, 0x88, 0x17, 0x81, 0x8d, 0xcd, 0x19, 0xf6,
    0x9c, 0x09, 0x67, 0xc8, 0xa5, 0x45, 0xa3, 0x87, 0x45, 0x4e, 0x43, 0x4f, 0x44, 0x45, 0x52, 0x44,
    0x87, 0x98, 0x4c, 0x61, 0x76, 0x63, 0x36, 0x33, 0x2e, 0x32, 0x34, 0x2e, 0x31, 0x30, 0x30, 0x20,
    0x6c, 0x69, 0x62, 0x76, 0x70, 0x78, 0x2d, 0x76, 0x70, 0x39, 0x67, 0xc8, 0xa1, 0x45, 0xa3, 0x88,
    0x44, 0x55, 0x52, 0x41, 0x54, 0x49, 0x4f, 0x4e, 0x44, 0x87, 0x93, 0x30, 0x30, 0x3a, 0x30, 0x30,
    0x3a, 0x30, 0x30, 0x2e, 0x33, 0x30, 0x30, 0x30, 0x30, 0x30, 0x30, 0x30, 0x30, 0x00, 0x1f, 0x43,
    0xb6, 0x75, 0x41, 0xed, 0xe7, 0x81, 0x00, 0xa0, 0x40, 0xb8, 0xa1, 0xfd, 0x81, 0x00, 0x00, 0x00,
    0x82, 0x49, 0x83, 0x42, 0x00, 0x01, 0xf0, 0x01, 0xf6, 0x00, 0x38, 0x24, 0x1c, 0x18, 0x00, 0x00,
    0x01, 0x00, 0x7d, 0x8e, 0xbd, 0xa3, 0xc0, 0xfe, 0x8e, 0xaa, 0x70, 0xe0, 0x6a, 0xce, 0x1f, 0x93,
    0x40, 0x00, 0x74, 0x9e, 0x61, 0x37, 0x59, 0xe4, 0xf2, 0x67, 0x54, 0x85, 0xae, 0xbf, 0xd9, 0x69,
    0x79, 0xdf, 0x92, 0xfe, 0xdd, 0x30, 0x94, 0x49, 0x40, 0x09, 0x8f, 0x64, 0xa4, 0x7c, 0x09, 0x37,
    0x1f, 0x65, 0x5c, 0x02, 0x6c, 0x91, 0xe1, 0x26, 0xf7, 0x86, 0xfd, 0x49, 0x71, 0x3f, 0x6e, 0xe2,
    0xf8, 0x23, 0xe3, 0xf1, 0x11, 0x6b, 0x8a, 0x13, 0xde, 0xb6, 0xc7, 0x2a, 0x82, 0x6e, 0x9f, 0x82,
    0x3c, 0x59, 0xd5, 0x47, 0x8b, 0xe2, 0x16, 0xdd, 0xe2, 0xc9, 0xa2, 0x02, 0xff, 0x66, 0x34, 0x52,
    0x0f, 0x4d, 0x75, 0xad, 0x62, 0xde, 0xae, 0xc0, 0x00, 0x75, 0xa1, 0xb6, 0xa6, 0xb4, 0xee, 0x81,
    0x01, 0xa5, 0xaf, 0x82, 0x49, 0x83, 0x42, 0x00, 0x01, 0xf0, 0x01, 0xf6, 0x00, 0x38, 0x24, 0x1c,
    0x18, 0x00, 0x00, 0x00, 0x60, 0x7d, 0x8e, 0xbd, 0xa0, 0x00, 0x00, 0x63, 0x7b, 0xeb, 0x77, 0x1c,
    0xb5, 0x94, 0xf8, 0xe1, 0x12, 0xa4, 0xb8, 0xba, 0x08, 0x55, 0x23, 0x7c, 0x28, 0x8f, 0xb5, 0x9a,
    0xc0, 0x00, 0xa0, 0x40, 0x9f, 0xa1, 0x40, 0x81, 0x81, 0x00, 0x64, 0x00, 0x86, 0x00, 0x40, 0x92,
    0xf0, 0x01, 0x00, 0x00, 0x00, 0x24, 0x7a, 0x8c, 0x1c, 0x5d, 0xcd, 0x28, 0x1a, 0x00, 0x00, 0x7a,
    0x98, 0x6a, 0x49, 0xcf, 0x8e, 0x50, 0x83, 0xea, 0x9a, 0x0b, 0xfe, 0x78, 0x05, 0x6f, 0x68, 0x9a,
    0xe2, 0x07, 0xeb, 0x89, 0xd9, 0x4e, 0x59, 0xf5, 0x38, 0xa7, 0xa4, 0x1c, 0x73, 0x74, 0xc7, 0xee,
    0x4c, 0x53, 0x29, 0x14, 0x24, 0xb0, 0xf2, 0x0d, 0x2a, 0x3b, 0xb9, 0xef, 0x4a, 0x93, 0xa2, 0x88,
    0xd0, 0xfa, 0x0a, 0xe1, 0x10, 0x8e, 0x54, 0x5a, 0x00, 0xd5, 0x94, 0xab, 0xa9, 0xac, 0x35, 0x98,
    0xeb, 0x83, 0xfa, 0x71, 0xc2, 0x10, 0x27, 0xf8, 0xc3, 0x46, 0x21, 0x21, 0x14, 0x58, 0x63, 0xc9,
    0x7d, 0xdc, 0xc6, 0x83, 0xd8, 0x16, 0x00, 0x7a, 0x64, 0x23, 0x0d, 0xb4, 0xda, 0xc2, 0xf7, 0x36,
    0xc2, 0x07, 0xe5, 0xba, 0x4d, 0xde, 0xef, 0x19, 0x80, 0x75, 0xa1, 0x95, 0xa6, 0x93, 0xee, 0x81,
    0x01, 0xa5, 0x8e, 0x86, 0x00, 0x40, 0x92, 0x9c, 0x00, 0x40, 0x00, 0x00, 0x02, 0x00, 0x00, 0x43,
    0x40, 0xfb, 0x81, 0x9c, 0xa0, 0x40, 0x8a, 0xa1, 0xed, 0x81, 0x00, 0xc8, 0x00, 0x86, 0x00, 0x40,
    0x92, 0xf0, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x01, 0x0b, 0xe2, 0x51, 0x7c, 0x11, 0x6d,
    0x47, 0x44, 0xe3, 0x7e, 0x95, 0x29, 0x04, 0xaf, 0x81, 0xb6, 0x58, 0x98, 0xc3, 0x12, 0x14, 0xd0,
    0x64, 0x12, 0x81, 0xb0, 0x5b, 0x70, 0xcd, 0xff, 0x17, 0xe7, 0x9f, 0x09, 0x2e, 0x3a, 0xe1, 0x30,
    0xa5, 0x5e, 0x59, 0xd6, 0xbc, 0x5c, 0x45, 0x1d, 0xd6, 0x59, 0x96, 0x5e, 0x8b, 0x55, 0x85, 0x68,
    0x3c, 0xd1, 0x96, 0x9d, 0x29, 0xf6, 0xc3, 0xdd, 0x77, 0x4e, 0xa9, 0x2f, 0x5a, 0x11, 0x70, 0x44,
    0x58, 0xb8, 0xa0, 0x72, 0x66, 0x83, 0x39, 0xe4, 0x60, 0x2a, 0xc9, 0x9a, 0x0c, 0xe7, 0x92, 0x16,
    0x77, 0x31, 0x7c, 0x35, 0x07, 0x80, 0x75, 0xa1, 0x95, 0xa6, 0x93, 0xee, 0x81, 0x01, 0xa5, 0x8e,
    0x86, 0x00, 0x40, 0x92, 0x9c, 0x00, 0x40, 0x00, 0x00, 0x02, 0x00, 0x00, 0x43, 0x40, 0xfb, 0x81,
    0x9c, 0x1c, 0x53, 0xbb, 0x6b, 0x91, 0xbb, 0x8f, 0xb3, 0x81, 0x00, 0xb7, 0x8a, 0xf7, 0x81, 0x01,
    0xf1, 0x82, 0x01, 0xbe, 0xf0, 0x81, 0x03,
];

fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + 4 + payload.len());
    out.extend_from_slice(id);
    // 4-byte EBML VINT size (marker bit 0x10_00_00_00), supports up to 2^28 - 2 bytes.
    let len = u32::try_from(payload.len()).expect("test payload fits in u32");
    assert!(len < 0x0FFF_FFFF);
    out.extend_from_slice(&(0x1000_0000 | len).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn ebml_unknown(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + 1 + payload.len());
    out.extend_from_slice(id);
    out.push(0xFF); // 1-byte unknown-size VINT
    out.extend_from_slice(payload);
    out
}

fn webm_ebml_hdr(doc_type: &[u8]) -> Vec<u8> {
    ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &ebml_elem(&[0x42, 0x82], doc_type))
}

fn vp9_track(track_no: u8, w: u16, h: u16, alpha_mode: Option<u8>, codec: &[u8]) -> Vec<u8> {
    let mut video = Vec::new();
    video.extend(ebml_elem(&[0xB0], &w.to_be_bytes()));
    video.extend(ebml_elem(&[0xBA], &h.to_be_bytes()));
    if let Some(am) = alpha_mode {
        video.extend(ebml_elem(&[0x53, 0xC0], &[am]));
    }
    let mut entry = Vec::new();
    entry.extend(ebml_elem(&[0xD7], &[track_no]));
    entry.extend(ebml_elem(&[0x83], &[1])); // video
    entry.extend(ebml_elem(&[0x86], codec));
    entry.extend(ebml_elem(&[0xE0], &video));
    ebml_elem(&[0xAE], &entry)
}

fn audio_track(track_no: u8) -> Vec<u8> {
    let mut entry = Vec::new();
    entry.extend(ebml_elem(&[0xD7], &[track_no]));
    entry.extend(ebml_elem(&[0x83], &[2])); // audio
    entry.extend(ebml_elem(&[0x86], b"A_OPUS"));
    ebml_elem(&[0xAE], &entry)
}

fn block_bytes(track_no: u8, rel_ts: i16, flags: u8, payload: &[u8]) -> Vec<u8> {
    assert!(track_no > 0 && track_no < 127);
    let mut out = Vec::with_capacity(4 + payload.len());
    out.push(0x80 | track_no);
    out.extend_from_slice(&rel_ts.to_be_bytes());
    out.push(flags);
    out.extend_from_slice(payload);
    out
}

fn block_group(
    track_no: u8,
    rel_ts: i16,
    flags: u8,
    color: &[u8],
    duration: Option<u32>,
    additions: &[(Option<u8>, &[u8])],
) -> Vec<u8> {
    let mut body = ebml_elem(&[0xA1], &block_bytes(track_no, rel_ts, flags, color));
    if let Some(d) = duration {
        body.extend(ebml_elem(&[0x9B], &d.to_be_bytes()));
    }
    if !additions.is_empty() {
        let mut adds = Vec::new();
        for &(add_id, data) in additions {
            let mut more = Vec::new();
            if let Some(id) = add_id {
                more.extend(ebml_elem(&[0xEE], &[id]));
            }
            more.extend(ebml_elem(&[0xA5], data));
            adds.extend(ebml_elem(&[0xA6], &more));
        }
        body.extend(ebml_elem(&[0x75, 0xA1], &adds));
    }
    ebml_elem(&[0xA0], &body)
}

/// Minimal synthetic VP9 profile-0 byte with `frame_marker=0b10`, `show_existing=0`, `show_frame`.
fn fake_vp9(show_frame: bool, keyframe: bool) -> [u8; 2] {
    // bits: 10 (marker) | 00 (profile 0) | 0 (show_existing) | frame_type | show_frame | 0
    let ft = u8::from(!keyframe) << 2;
    let sf = u8::from(show_frame) << 1;
    [0x80 | ft | sf, 0x00]
}

fn build_webm(info_body: &[u8], tracks_body: &[u8], clusters: &[u8]) -> Vec<u8> {
    let mut seg = Vec::new();
    seg.extend(ebml_elem(&[0x15, 0x49, 0xA9, 0x66], info_body));
    seg.extend(ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], tracks_body));
    seg.extend_from_slice(clusters);
    let mut out = webm_ebml_hdr(b"webm");
    out.extend(ebml_elem(&[0x18, 0x53, 0x80, 0x67], &seg));
    out
}

#[test]
fn is_webm_sniffs_doctype_and_rejects_matroska_or_malformed() {
    assert!(is_webm(VP9_ALPHA_WEBM));
    assert!(is_webm(&webm_ebml_hdr(b"webm\0\0")));
    assert!(!is_webm(&webm_ebml_hdr(b"matroska")));
    assert!(!is_webm(&webm_ebml_hdr(b"")));
    assert!(!is_webm(b"\x1a\x45\xdf\xa3"));
    assert!(!is_webm(b"\x89PNG\r\n\x1a\n"));
    assert!(!is_webm(b"RIFF\x00\x00\x00\x00WEBP"));

    let valid = webm_ebml_hdr(b"webm");
    assert!(!is_webm(&valid[..valid.len() - 1]), "truncated EBML header");

    let mut huge_payload = ebml_elem(&[0x42, 0x82], b"webm");
    huge_payload.extend(ebml_elem(&[0xEC], &vec![0u8; MAX_EBML_HEADER_BYTES + 1]));
    let huge = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &huge_payload);
    assert!(!is_webm(&huge), "oversized EBML header must be rejected");
}

#[test]
fn probe_raster_recognizes_webm_and_web_header_check_refuses_it() {
    let expected = RasterInfo {
        encoded_size: [32, 32],
        upright_size: Some([32, 32]),
    };
    assert_eq!(probe_raster(VP9_ALPHA_WEBM, ImageLimits::new()), Ok(expected));
    assert_eq!(
        probe_raster_with_format(VP9_ALPHA_WEBM, ImageLimits::new()),
        Ok((expected, RasterFormat::Webm))
    );
    assert!(
        crate::header::check(VP9_ALPHA_WEBM).is_err(),
        "web header preflight must refuse WebM"
    );

    let tight = ImageLimits::new().with_max_side(16);
    assert!(probe_raster(VP9_ALPHA_WEBM, tight).is_err());

    let zero = build_webm(&[], &vp9_track(1, 0, 32, Some(1), b"V_VP9"), &[]);
    assert!(probe_raster(&zero, ImageLimits::new()).is_err());

    let vp8 = build_webm(&[], &vp9_track(1, 64, 64, None, b"V_VP8"), &[]);
    let err = probe_raster(&vp8, ImageLimits::new()).unwrap_err();
    assert!(err.0.contains("V_VP8"), "{err}");
}

#[test]
fn demux_real_fixture_extracts_alpha_mode_and_three_paired_frames() {
    let hdr = parse_header(VP9_ALPHA_WEBM).expect("parse header");
    assert_eq!((hdr.track.width, hdr.track.height), (32, 32));
    assert!(hdr.track.alpha_mode);

    let d = demux(VP9_ALPHA_WEBM, ImageLimits::new(), false).expect("demux");
    assert_eq!(d.packets.len(), 3);
    assert_eq!(d.visible_delays_ms.len(), 3);
    for (i, pkt) in d.packets.iter().enumerate() {
        assert!(pkt.visible, "frame {i} should be visible");
        assert!(pkt.alpha.is_some(), "frame {i} should carry BlockAdditional alpha");
        assert!((d.visible_delays_ms[i] - 100.0).abs() < 1.0, "delay {i}: {:?}", d.visible_delays_ms);
    }

    let first_only = demux(VP9_ALPHA_WEBM, ImageLimits::new(), true).expect("first_frame_only");
    assert_eq!(first_only.packets.len(), 1);
}

#[test]
fn demux_handles_block_add_id_default_audio_tracks_and_alpha_mode_off() {
    let mut tracks = audio_track(1);
    tracks.extend(vp9_track(2, 16, 16, Some(1), b"V_VP9"));

    let c0 = fake_vp9(true, true);
    let c1 = fake_vp9(true, false);
    let mut cluster = ebml_elem(&[0xE7], &[0]);
    // Audio packet on track 1 must be skipped.
    cluster.extend(ebml_elem(&[0xA3], &block_bytes(1, 0, 0x80, b"opus")));
    // Explicit BlockAddID=2 ignored, omitted BlockAddID defaults to 1.
    cluster.extend(block_group(2, 0, 0, &c0, None, &[(Some(2), b"hdr"), (None, b"a0")]));
    // Explicit BlockAddID=1 selected, plus BlockDuration=50.
    cluster.extend(block_group(2, 33, 0, &c1, Some(50), &[(Some(1), b"a1")]));
    // SimpleBlock without alpha stays None (opaque fallback).
    cluster.extend(ebml_elem(&[0xA3], &block_bytes(2, 83, 0, &c1)));

    let data = build_webm(&[], &tracks, &ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster));
    let d = demux(&data, ImageLimits::new(), false).expect("demux");
    assert_eq!(d.packets.len(), 3);
    assert_eq!(&data[d.packets[0].alpha.clone().unwrap()], b"a0");
    assert_eq!(&data[d.packets[1].alpha.clone().unwrap()], b"a1");
    assert!(d.packets[2].alpha.is_none());
    assert_eq!(d.visible_delays_ms, vec![33.0, 50.0, 50.0]);

    // With AlphaMode = 0, BlockAdditional is ignored.
    let opaque_tracks = vp9_track(2, 16, 16, Some(0), b"V_VP9");
    let opaque = build_webm(&[], &opaque_tracks, &ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster));
    let d_opaque = demux(&opaque, ImageLimits::new(), false).expect("demux opaque");
    assert!(d_opaque.packets.iter().all(|p| p.alpha.is_none()));
}

#[test]
fn demux_supports_unknown_size_segment_and_clusters() {
    let kf = fake_vp9(true, true);
    let pf = fake_vp9(true, false);
    let mut cl1 = ebml_elem(&[0xE7], &[0]);
    cl1.extend(ebml_elem(&[0xA3], &block_bytes(1, 0, 0x80, &kf)));
    let mut cl2 = ebml_elem(&[0xE7], &[40]);
    cl2.extend(ebml_elem(&[0xA3], &block_bytes(1, 0, 0, &pf)));

    let mut seg = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &[]);
    seg.extend(ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &vp9_track(1, 8, 8, None, b"V_VP9")));
    seg.extend(ebml_unknown(&[0x1F, 0x43, 0xB6, 0x75], &cl1));
    seg.extend(ebml_unknown(&[0x1F, 0x43, 0xB6, 0x75], &cl2));
    seg.extend(ebml_elem(&[0x1C, 0x53, 0xBB, 0x6B], &[])); // Cues terminates cl2

    let mut data = webm_ebml_hdr(b"webm");
    data.extend(ebml_unknown(&[0x18, 0x53, 0x80, 0x67], &seg));
    let d = demux(&data, ImageLimits::new(), false).expect("demux unknown size");
    assert_eq!(d.packets.len(), 2);
    assert_eq!(d.visible_delays_ms, vec![40.0, 40.0]);
}

#[test]
fn demux_rejects_lacing_excess_frames_and_excess_duration() {
    let kf = fake_vp9(true, true);
    let mut laced_cl = ebml_elem(&[0xE7], &[0]);
    laced_cl.extend(ebml_elem(&[0xA3], &block_bytes(1, 0, 0x02, &kf)));
    let laced = build_webm(
        &[],
        &vp9_track(1, 8, 8, None, b"V_VP9"),
        &ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &laced_cl),
    );
    assert!(matches!(demux(&laced, ImageLimits::new(), false), Err(WebmError::InvalidInput(_))));

    let mut many_cl = ebml_elem(&[0xE7], &[0]);
    for i in 0..=MAX_WEBM_FRAMES {
        many_cl.extend(ebml_elem(&[0xA3], &block_bytes(1, i as i16, 0x80, &kf)));
    }
    let many = build_webm(
        &[],
        &vp9_track(1, 8, 8, None, b"V_VP9"),
        &ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &many_cl),
    );
    assert!(matches!(demux(&many, ImageLimits::new(), false), Err(WebmError::InvalidInput(_))));

    let long_info = ebml_elem(&[0x44, 0x89], &301_000.0f64.to_be_bytes());
    let mut one_cl = ebml_elem(&[0xE7], &[0]);
    one_cl.extend(ebml_elem(&[0xA3], &block_bytes(1, 0, 0x80, &kf)));
    let too_long = build_webm(
        &long_info,
        &vp9_track(1, 8, 8, None, b"V_VP9"),
        &ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &one_cl),
    );
    assert!(matches!(demux(&too_long, ImageLimits::new(), false), Err(WebmError::InvalidInput(_))));
    // first_frame_only still accepts a long clip's poster frame.
    assert!(demux(&too_long, ImageLimits::new(), true).is_ok());
}

#[test]
fn vp9_visibility_check_handles_alt_ref_show_existing_profile3_and_superframe() {
    assert!(vp9_packet_has_visible_frame(&fake_vp9(true, true)));
    assert!(!vp9_packet_has_visible_frame(&fake_vp9(false, false)));
    // show_existing_frame = 1 (profile 0: 10 | 00 | 1 | 000)
    assert!(vp9_packet_has_visible_frame(&[0b1000_1000]));
    // profile 3 (10 | 11 | 0 | 0 | 1 | 0 -> invisible, ... | 1 -> visible)
    assert!(!vp9_packet_has_visible_frame(&[0b1011_0010]));
    assert!(vp9_packet_has_visible_frame(&[0b1011_0011]));

    // Superframe: 2 frames of 2 bytes each (mag=1 -> 0, count=2 -> 1 => marker 0xC1).
    let inv = fake_vp9(false, false);
    let vis = fake_vp9(true, false);
    let sf_vis = [inv[0], inv[1], vis[0], vis[1], 0xC1, 2, 2, 0xC1];
    assert!(vp9_packet_has_visible_frame(&sf_vis));
    let sf_inv = [inv[0], inv[1], inv[0], inv[1], 0xC1, 2, 2, 0xC1];
    assert!(!vp9_packet_has_visible_frame(&sf_inv));
}

#[test]
fn yuv_to_rgba8_converts_ranges_matrices_odd_dims_high_bd_and_alpha() {
    let limits = ImageLimits::new();
    // Studio-range BT.601 black (16, 128, 128) and white (235, 128, 128) with alpha [0, 128].
    let f = YuvFrame {
        width: 2,
        height: 1,
        bit_depth: 8,
        x_shift: 1,
        y_shift: 0,
        matrix: ColorMatrix::Bt601,
        full_range: false,
        y: &[16, 235],
        u: &[128],
        v: &[128],
    };
    let a = AlphaPlane {
        bit_depth: 8,
        data: &[0, 128],
    };
    assert_eq!(yuv_to_rgba8(&f, Some(&a), limits).unwrap(), vec![0, 0, 0, 0, 255, 255, 255, 128]);

    // sRGB identity (G=Y, B=U, R=V), no alpha -> 255.
    let srgb = YuvFrame {
        width: 1,
        height: 1,
        bit_depth: 8,
        x_shift: 0,
        y_shift: 0,
        matrix: ColorMatrix::Srgb,
        full_range: true,
        y: &[20],
        u: &[30],
        v: &[10],
    };
    assert_eq!(yuv_to_rgba8(&srgb, None, limits).unwrap(), vec![10, 20, 30, 255]);

    // Odd 3x3 4:2:0 uses 2x2 chroma planes.
    let odd = YuvFrame {
        width: 3,
        height: 3,
        bit_depth: 8,
        x_shift: 1,
        y_shift: 1,
        matrix: ColorMatrix::Bt709,
        full_range: true,
        y: &[100; 9],
        u: &[128; 4],
        v: &[128; 4],
    };
    let out = yuv_to_rgba8(&odd, None, limits).unwrap();
    assert_eq!(out.len(), 36);
    assert_eq!(&out[0..4], &[100, 100, 100, 255]);

    // 10-bit full-range white (1023) with 10-bit half alpha (512 -> 128).
    let y10 = 1023u16.to_le_bytes();
    let c10 = 512u16.to_le_bytes();
    let a10 = 512u16.to_le_bytes();
    let hi = YuvFrame {
        width: 1,
        height: 1,
        bit_depth: 10,
        x_shift: 0,
        y_shift: 0,
        matrix: ColorMatrix::Bt2020,
        full_range: true,
        y: &y10,
        u: &c10,
        v: &c10,
    };
    let ha = AlphaPlane {
        bit_depth: 10,
        data: &a10,
    };
    assert_eq!(yuv_to_rgba8(&hi, Some(&ha), limits).unwrap(), vec![255, 255, 255, 128]);

    // Matrix resolution prefers bitstream, then container CICP, then SD/HD heuristic.
    assert_eq!(ColorMatrix::resolve(4, Some(1), 64, 64), ColorMatrix::Smpte240);
    assert_eq!(ColorMatrix::resolve(0, Some(7), 64, 64), ColorMatrix::Smpte240);
    assert_eq!(ColorMatrix::resolve(0, None, 512, 512), ColorMatrix::Bt601);
    assert_eq!(ColorMatrix::resolve(0, None, 1280, 720), ColorMatrix::Bt709);

    // Checked helpers reject bad strides and zero dims.
    assert!(checked_rgba_bytes_with(0, 4, limits).is_err());
    assert!(checked_plane_len(8, 4, 7, 1).is_err());
    assert_eq!(checked_plane_len(8, 4, 16, 1).unwrap(), (8, 56));
}

#[test]
fn webm_feature_is_opt_in_in_manifests() {
    let img_toml = include_str!("../../Cargo.toml");
    let default_line = img_toml
        .lines()
        .find(|l| l.starts_with("default = ["))
        .expect("default line");
    assert!(!default_line.contains("\"webm\""), "webm must be opt-in in rune-image");
    assert!(img_toml.lines().any(|l| l.trim() == "webm = [\"runtime\", \"dep:libc\"]"));

    let rune_toml = include_str!("../../../rune/Cargo.toml");
    let rune_default = rune_toml
        .lines()
        .find(|l| l.starts_with("default = ["))
        .expect("rune default line");
    assert!(!rune_default.contains("\"webm\""), "webm must be opt-in in rune");
    assert!(rune_toml.lines().any(|l| l.trim() == "webm = [\"rune-image?/webm\"]"));
}

#[cfg(not(all(feature = "webm", any(unix, windows))))]
#[test]
fn webm_disabled_reports_unavailable_and_feature_error() {
    assert!(!webm_available());
    assert!(!webm_release());
    let Err(err) = crate::decode::decode(VP9_ALPHA_WEBM) else { panic!("expected feature-disabled error"); };
    assert!(err.0.contains("webm"), "{err}");
}

#[cfg(all(feature = "webm", any(unix, windows)))]
#[test]
fn live_libvpx_decodes_vp9_alpha_fixture_and_manages_lifecycle() {
    let _guard = super::abi::test_lifecycle_lock();
    if !webm_available() {
        eprintln!("skipping live libvpx test: libvpx not available");
        return;
    }

    let mut opened =
        super::WebmFrames::open_slice(VP9_ALPHA_WEBM, ImageLimits::new(), false).expect("open");
    assert_eq!(opened.size, (32, 32));
    assert_eq!(opened.plays, None);
    // Active decoder pins libvpx, so release must return false.
    assert!(!webm_release(), "webm_release must not unload while decoder is alive");

    let mut frames = Vec::new();
    while let Some(item) = opened.frames.next_frame() {
        frames.push(item.expect("decode frame"));
    }
    drop(opened);
    assert_eq!(frames.len(), 3);

    let px = |rgba: &[u8], x: usize, y: usize| -> [u8; 4] {
        let i = (y * 32 + x) * 4;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    };

    for (i, f) in frames.iter().enumerate() {
        assert_eq!((f.width, f.height), (32, 32));
        assert!((f.delay_ms - 100.0).abs() < 1.0);
        let corner = px(&f.rgba, 0, 0);
        let ring = px(&f.rgba, 5, 5);
        let center = px(&f.rgba, 16, 16);
        assert!(corner[3] <= 2, "frame {i} corner alpha: {corner:?}");
        assert!((124..=132).contains(&ring[3]), "frame {i} ring alpha: {ring:?}");
        assert!(center[3] >= 253, "frame {i} center alpha: {center:?}");
        match i {
            0 => assert!(center[0] > 200 && center[1] < 50 && center[2] < 50, "red: {center:?}"),
            1 => assert!(center[1] > 180 && center[0] < 50 && center[2] < 50, "green: {center:?}"),
            2 => assert!(center[2] > 200 && center[0] < 50 && center[1] < 70, "blue: {center:?}"),
            _ => unreachable!(),
        }
    }

    // Eager animated decode via top-level `decode`.
    let eager = crate::decode::decode(VP9_ALPHA_WEBM).expect("eager decode");
    assert!(matches!(eager.motion.as_deref(), Some(crate::animated::Motion::Eager(_))));
    assert!(!eager.opaque);

    // Streaming animated decode when over threshold.
    let stream_limits = ImageLimits::new().with_stream_animations_over(1);
    let streamed = crate::decode::decode_with_limits_alive(
        std::sync::Arc::from(VP9_ALPHA_WEBM),
        stream_limits,
        &|| true,
    )
    .expect("alive")
    .expect("stream decode");
    assert!(matches!(streamed.motion.as_deref(), Some(crate::animated::Motion::Stream(_))));
    drop(streamed);

    // First-frame-only still decode.
    let still = crate::decode::decode_with_limits_alive(
        std::sync::Arc::from(VP9_ALPHA_WEBM),
        ImageLimits::new().with_first_frame_only(true),
        &|| true,
    )
    .expect("alive")
    .expect("still decode");
    assert!(still.motion.is_none());

    // Contain & cover helpers decode frame 0.
    let (cw, ch, crgba) = crate::raster_rgba_contain(VP9_ALPHA_WEBM, 16, 16, ImageLimits::new())
        .expect("contain");
    assert_eq!((cw, ch), (16, 16));
    assert_eq!(crgba.len(), 16 * 16 * 4);
    let krgba =
        crate::raster_rgba_cover(VP9_ALPHA_WEBM, 16, ImageLimits::new()).expect("cover");
    assert_eq!(krgba.len(), 16 * 16 * 4);

    // Release unloads libvpx once all decoders are dropped; cached probe does not reload.
    assert!(webm_release(), "expected libvpx to unload");
    assert!(webm_available(), "cached probe stays true");
    assert!(!webm_release(), "cached probe must not reload libvpx");
}
