use super::*;
use crate::{decode, probe, probe_info};

const RATE_44100: [u8; 10] = [0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0];
const RATE_48000: [u8; 10] = [0x40, 0x0E, 0xBB, 0x80, 0, 0, 0, 0, 0, 0];

fn build_form(form_type: &[u8; 4], chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(form_type);
    for (id, payload) in chunks {
        body.extend_from_slice(*id);
        body.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        body.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"FORM");
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

fn comm_chunk(
    channels: u16,
    frames: u32,
    bits: u16,
    rate: [u8; 10],
    compression: Option<&[u8; 4]>,
) -> Vec<u8> {
    let mut c = Vec::new();
    c.extend_from_slice(&channels.to_be_bytes());
    c.extend_from_slice(&frames.to_be_bytes());
    c.extend_from_slice(&bits.to_be_bytes());
    c.extend_from_slice(&rate);
    if let Some(tag) = compression {
        c.extend_from_slice(tag);
        c.push(0); // Empty Pascal compression name.
    }
    c
}

fn ssnd_chunk(offset: u32, data: &[u8]) -> Vec<u8> {
    let mut c = Vec::with_capacity(8 + offset as usize + data.len());
    c.extend_from_slice(&offset.to_be_bytes());
    c.extend_from_slice(&0u32.to_be_bytes());
    c.resize(8 + offset as usize, 0xEE);
    c.extend_from_slice(data);
    c
}

#[test]
fn extended_f80_parses_rates_rounding_and_rejects_invalid() {
    assert_eq!(parse_extended_f80(RATE_44100), Ok(44_100));
    assert_eq!(parse_extended_f80(RATE_48000), Ok(48_000));
    assert_eq!(
        parse_extended_f80([0x40, 0x0B, 0xFA, 0, 0, 0, 0, 0, 0, 0]),
        Ok(8_000)
    );
    assert_eq!(
        parse_extended_f80([0x40, 0x0F, 0xBB, 0x80, 0, 0, 0, 0, 0, 0]),
        Ok(96_000)
    );
    assert_eq!(
        parse_extended_f80([0x40, 0x10, 0xBB, 0x80, 0, 0, 0, 0, 0, 0]),
        Ok(192_000)
    );
    assert_eq!(
        parse_extended_f80([0x3F, 0xFF, 0x80, 0, 0, 0, 0, 0, 0, 0]),
        Ok(1)
    );
    assert_eq!(
        parse_extended_f80([0x40, 0x0E, 0xAC, 0x44, 0x80, 0, 0, 0, 0, 0]),
        Ok(44_100)
    );
    assert_eq!(
        parse_extended_f80([0x40, 0x0E, 0xAC, 0x45, 0x80, 0, 0, 0, 0, 0]),
        Ok(44_102)
    );
    assert_eq!(
        parse_extended_f80([0x40, 0x0E, 0xAC, 0x44, 0xC0, 0, 0, 0, 0, 0]),
        Ok(44_101)
    );

    for bad in [
        [0u8; 10],
        [0xC0, 0x0E, 0xBB, 0x80, 0, 0, 0, 0, 0, 0], // negative
        [0x7F, 0xFF, 0x80, 0, 0, 0, 0, 0, 0, 0],    // +Inf
        [0x7F, 0xFF, 0xC0, 0, 0, 0, 0, 0, 0, 0],    // NaN
        [0x40, 0x0E, 0x00, 0x80, 0, 0, 0, 0, 0, 0], // unnormal
        [0x3F, 0xFE, 0x80, 0, 0, 0, 0, 0, 0, 0],    // 0.5 Hz
        [0x40, 0x1F, 0x80, 0, 0, 0, 0, 0, 0, 0],    // 2^32
        [0x40, 0x1E, 0xFF, 0xFF, 0xFF, 0xFF, 0x80, 0, 0, 0], // u32::MAX + 0.5
    ] {
        assert_eq!(parse_extended_f80(bad), Err(AudioError::InvalidHeader));
    }
}

#[test]
fn decodes_aiff_pcm_and_aifc_variants() {
    // 8-bit signed PCM with odd-length unknown chunk before SSND.
    let aiff8 = build_form(
        b"AIFF",
        &[
            (b"COMM", &comm_chunk(1, 3, 8, RATE_44100, None)),
            (b"ANNO", &[1, 2, 3]),
            (b"SSND", &ssnd_chunk(0, &[0x80, 0x00, 0x40])),
        ],
    );
    assert_eq!(probe(&aiff8), AudioFormat::Aiff);
    assert_eq!(probe(b"FORM\x00\x00\x00\x04AIFC"), AudioFormat::Aiff);
    assert_eq!(probe(b"FORM\x00\x00\x00\x04ILBM"), AudioFormat::Unknown);
    assert_eq!(decode(&aiff8).unwrap().samples(), &[-1.0, 0.0, 0.5]);

    // 16-bit big-endian stereo with SSND before COMM and non-zero SSND offset.
    let mut d16_be = Vec::new();
    for s in [i16::MIN, 0, 16_384, -16_384] {
        d16_be.extend_from_slice(&s.to_be_bytes());
    }
    let aiff16 = build_form(
        b"AIFF",
        &[
            (b"SSND", &ssnd_chunk(4, &d16_be)),
            (b"COMM", &comm_chunk(2, 2, 16, RATE_48000, None)),
        ],
    );
    let info = probe_info(&aiff16).unwrap();
    assert_eq!(
        (
            info.format,
            info.sample_rate,
            info.channels,
            info.bits_per_sample,
            info.total_frames
        ),
        (AudioFormat::Aiff, 48_000, 2, Some(16), Some(2))
    );
    assert_eq!(
        decode_aiff(&aiff16).unwrap().samples(),
        &[-1.0, 0.0, 0.5, -0.5]
    );

    // 24-bit big-endian signed PCM (-8388608, 0, +4194304).
    let d24_be = [0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00];
    let aiff24 = build_form(
        b"AIFF",
        &[
            (b"COMM", &comm_chunk(1, 3, 24, RATE_44100, None)),
            (b"SSND", &ssnd_chunk(0, &d24_be)),
        ],
    );
    assert_eq!(decode_aiff(&aiff24).unwrap().samples(), &[-1.0, 0.0, 0.5]);

    // 32-bit signed big-endian PCM via AIFC `twos`.
    let mut d32_be = Vec::new();
    for s in [i32::MIN, 0, 1i32 << 30] {
        d32_be.extend_from_slice(&s.to_be_bytes());
    }
    let aifc_twos = build_form(
        b"AIFC",
        &[
            (b"COMM", &comm_chunk(1, 3, 32, RATE_48000, Some(b"twos"))),
            (b"SSND", &ssnd_chunk(0, &d32_be)),
        ],
    );
    let probed = probe_aiff(&aifc_twos).unwrap();
    assert!(probed.is_aifc);
    assert_eq!(
        (probed.encoding, &probed.compression),
        (AiffEncoding::PcmBe, b"twos")
    );
    assert_eq!(
        decode_aiff(&aifc_twos).unwrap().samples(),
        &[-1.0, 0.0, 0.5]
    );

    // 16-bit little-endian via AIFC `sowt`.
    let mut d16_le = Vec::new();
    for s in [16_384i16, -8_192i16] {
        d16_le.extend_from_slice(&s.to_le_bytes());
    }
    let aifc_sowt = build_form(
        b"AIFC",
        &[
            (b"COMM", &comm_chunk(1, 2, 16, RATE_44100, Some(b"sowt"))),
            (b"SSND", &ssnd_chunk(0, &d16_le)),
        ],
    );
    assert_eq!(
        probe_aiff(&aifc_sowt).unwrap().encoding,
        AiffEncoding::PcmLe
    );
    assert_eq!(decode_aiff(&aifc_sowt).unwrap().samples(), &[0.5, -0.25]);

    // 32-bit IEEE float via AIFC `fl32` and `FL32`, clamping and sanitizing non-finite values.
    let mut df32 = Vec::new();
    for s in [0.25f32, f32::NAN, f32::INFINITY, 2.0, -3.0] {
        df32.extend_from_slice(&s.to_be_bytes());
    }
    for tag in [b"fl32", b"FL32"] {
        let aifc_fl = build_form(
            b"AIFC",
            &[
                (b"COMM", &comm_chunk(1, 5, 32, RATE_48000, Some(tag))),
                (b"SSND", &ssnd_chunk(0, &df32)),
            ],
        );
        assert_eq!(
            probe_aiff(&aifc_fl).unwrap().encoding,
            AiffEncoding::IeeeFloatBe
        );
        assert_eq!(
            decode_aiff(&aifc_fl).unwrap().samples(),
            &[0.25, 0.0, 0.0, 1.0, -1.0]
        );
    }

    // Zero-frame AIFF may omit SSND per specification.
    let empty = build_form(
        b"AIFF",
        &[(b"COMM", &comm_chunk(2, 0, 16, RATE_48000, None))],
    );
    assert!(decode_aiff(&empty).unwrap().samples().is_empty());
}

#[test]
fn rejects_invalid_truncated_and_over_limit_aiff() {
    assert_eq!(probe_aiff(b""), Err(AudioError::UnexpectedEof));
    assert_eq!(probe_aiff(b"RIFF"), Err(AudioError::InvalidSignature));
    assert_eq!(
        probe_aiff(b"FORM\x00\x00\x00\x04ILBM"),
        Err(AudioError::InvalidSignature)
    );
    assert_eq!(
        probe_aiff(b"FORM\x00\x00\x00\x02AIFF"),
        Err(AudioError::InvalidChunk)
    );

    let no_comm = build_form(b"AIFF", &[(b"SSND", &ssnd_chunk(0, &[0, 0]))]);
    assert_eq!(probe_aiff(&no_comm), Err(AudioError::MissingData));

    let no_ssnd = build_form(
        b"AIFF",
        &[(b"COMM", &comm_chunk(1, 1, 16, RATE_48000, None))],
    );
    assert_eq!(probe_aiff(&no_ssnd), Err(AudioError::MissingData));

    let unsup = build_form(
        b"AIFC",
        &[
            (b"COMM", &comm_chunk(1, 0, 16, RATE_48000, Some(b"ima4"))),
            (b"SSND", &ssnd_chunk(0, &[])),
        ],
    );
    assert_eq!(probe_aiff(&unsup), Err(AudioError::UnsupportedFormat));

    let short_ssnd = build_form(
        b"AIFF",
        &[
            (b"COMM", &comm_chunk(1, 4, 16, RATE_48000, None)),
            (b"SSND", &ssnd_chunk(0, &[0, 0, 0, 0])),
        ],
    );
    assert_eq!(probe_aiff(&short_ssnd), Err(AudioError::UnexpectedEof));

    let bad_off = build_form(
        b"AIFF",
        &[
            (b"COMM", &comm_chunk(1, 0, 16, RATE_48000, None)),
            (b"SSND", &[0, 0, 0, 99, 0, 0, 0, 0]),
        ],
    );
    assert_eq!(probe_aiff(&bad_off), Err(AudioError::InvalidChunk));

    let valid = build_form(
        b"AIFF",
        &[
            (b"COMM", &comm_chunk(1, 4, 16, RATE_48000, None)),
            (b"SSND", &ssnd_chunk(0, &[0u8; 8])),
        ],
    );
    let limits = DecodeLimits {
        max_frames: 2,
        ..DecodeLimits::default()
    };
    assert_eq!(
        decode_aiff_with_limits(&valid, &limits),
        Err(AudioError::FramesExceeded { frames: 4, max: 2 })
    );
    for cut in 0..valid.len() {
        assert!(probe_aiff(&valid[..cut]).is_err());
    }
}
