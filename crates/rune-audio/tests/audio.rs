#[cfg(feature = "std")]
use std::io::ErrorKind;
use std::time::Duration;

use rune_audio::{
    AudioError, AudioFormat, DecodeLimits, OggCodec, OggPacketReader, WavEncoding, decode,
    decode_flac, decode_flac_with_limits, decode_into, decode_wav, decode_wav_with_limits,
    identify_packet, ogg_crc32, parse_opus_head, parse_page, probe, probe_flac, probe_info,
    probe_ogg, probe_wav,
    try_reserve_exact,
};

fn assert_close(actual: &[f32], expected: &[f32], tol: f32) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "length mismatch: {actual:?} vs {expected:?}"
    );
    for (i, (&a, &e)) in actual.iter().zip(expected.iter()).enumerate() {
        assert!(
            (a - e).abs() <= tol,
            "sample {i} mismatch: got {a}, expected {e} (tol {tol})"
        );
    }
}

fn build_wav(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    for (id, payload) in chunks {
        body.extend_from_slice(*id);
        body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        body.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn fmt_chunk(tag: u16, channels: u16, rate: u32, bits: u16) -> Vec<u8> {
    let block_align = channels * (bits / 8);
    fmt_chunk_aligned(tag, channels, rate, bits, block_align)
}

fn fmt_chunk_aligned(tag: u16, channels: u16, rate: u32, bits: u16, block_align: u16) -> Vec<u8> {
    let byte_rate = rate * u32::from(block_align);
    let mut c = Vec::with_capacity(16);
    c.extend_from_slice(&tag.to_le_bytes());
    c.extend_from_slice(&channels.to_le_bytes());
    c.extend_from_slice(&rate.to_le_bytes());
    c.extend_from_slice(&byte_rate.to_le_bytes());
    c.extend_from_slice(&block_align.to_le_bytes());
    c.extend_from_slice(&bits.to_le_bytes());
    c
}

#[derive(Default)]
struct BitWriter {
    buf: Vec<u8>,
    current: u8,
    used: u8,
}

impl BitWriter {
    fn write_bits(&mut self, value: u64, bits: u32) {
        for i in (0..bits).rev() {
            let bit = ((value >> i) & 1) as u8;
            self.current = (self.current << 1) | bit;
            self.used += 1;
            if self.used == 8 {
                self.buf.push(self.current);
                self.current = 0;
                self.used = 0;
            }
        }
    }

    fn write_signed(&mut self, value: i64, bits: u32) {
        let mask = if bits == 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };
        self.write_bits((value as u64) & mask, bits);
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        assert_eq!(self.used, 0);
        self.buf.extend_from_slice(bytes);
    }

    fn write_unary_zeros(&mut self, zeros: u32) {
        for _ in 0..zeros {
            self.write_bits(0, 1);
        }
        self.write_bits(1, 1);
    }

    fn write_rice(&mut self, residual: i64, param: u32) {
        let folded = if residual >= 0 {
            (residual as u64) << 1
        } else {
            (((-residual) as u64) << 1) - 1
        };
        let quotient = (folded >> param) as u32;
        let remainder = folded & ((1u64 << param) - 1);
        self.write_unary_zeros(quotient);
        self.write_bits(remainder, param);
    }

    fn write_utf8(&mut self, value: u64) {
        assert_eq!(self.used, 0);
        if value < 0x80 {
            self.buf.push(value as u8);
        } else if value < 0x800 {
            self.buf.push(0xC0 | ((value >> 6) as u8));
            self.buf.push(0x80 | ((value & 0x3F) as u8));
        } else {
            self.buf.push(0xE0 | ((value >> 12) as u8));
            self.buf.push(0x80 | (((value >> 6) & 0x3F) as u8));
            self.buf.push(0x80 | ((value & 0x3F) as u8));
        }
    }

    fn align_zero(&mut self) {
        if self.used > 0 {
            let pad = 8 - self.used;
            self.buf.push(self.current << pad);
            self.current = 0;
            self.used = 0;
        }
    }

    fn align_ones(&mut self) {
        if self.used > 0 {
            let pad = 8 - self.used;
            self.buf.push((self.current << pad) | ((1u8 << pad) - 1));
            self.current = 0;
            self.used = 0;
        }
    }
}

fn crc8_ref(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if (crc & 0x80) != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16_ref(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if (crc & 0x8000) != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn ogg_crc32_ref(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if (crc & 0x8000_0000) != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn make_streaminfo_payload(sample_rate: u32, channels: u16, bps: u16, total_samples: u64) -> [u8; 34] {
    let mut out = [0u8; 34];
    out[0..2].copy_from_slice(&16u16.to_be_bytes());
    out[2..4].copy_from_slice(&4096u16.to_be_bytes());
    let packed = ((u64::from(sample_rate) & 0xF_FFFF) << 44)
        | ((u64::from(channels - 1) & 0x07) << 41)
        | ((u64::from(bps - 1) & 0x1F) << 36)
        | (total_samples & 0x0F_FFFF_FFFF);
    out[10..18].copy_from_slice(&packed.to_be_bytes());
    out
}

fn begin_flac(
    bw: &mut BitWriter,
    sample_rate: u32,
    channels: u16,
    bps: u16,
    total_samples: u64,
    padding_len: Option<usize>,
) {
    bw.write_bytes(b"fLaC");
    let si = make_streaminfo_payload(sample_rate, channels, bps, total_samples);
    let first_flag = if padding_len.is_some() { 0x00u8 } else { 0x80u8 };
    bw.write_bytes(&[first_flag, 0, 0, 34]);
    bw.write_bytes(&si);
    if let Some(pad) = padding_len {
        let len_bytes = (pad as u32).to_be_bytes();
        bw.write_bytes(&[0x81, len_bytes[1], len_bytes[2], len_bytes[3]]);
        for _ in 0..pad {
            bw.write_bits(0, 8);
        }
    }
}

fn write_flac_frame(
    bw: &mut BitWriter,
    variable: bool,
    block_size: usize,
    chan_code: u8,
    coded_number: u64,
    non_zero_pad: bool,
    write_subframes: impl FnOnce(&mut BitWriter),
) {
    assert!((1..=256).contains(&block_size));
    let frame_start = bw.buf.len();
    bw.write_bytes(&[0xFF, if variable { 0xF9 } else { 0xF8 }]);
    // block_code = 6 (8-bit block_size - 1), rate_code = 0 (from STREAMINFO).
    bw.write_bits(0x60, 8);
    // chan_code in upper nibble, bps_code = 0 (from STREAMINFO), reserved = 0.
    bw.write_bits(u64::from(chan_code << 4), 8);
    bw.write_utf8(coded_number);
    bw.write_bits((block_size - 1) as u64, 8);
    let hcrc = crc8_ref(&bw.buf[frame_start..]);
    bw.write_bits(u64::from(hcrc), 8);

    write_subframes(bw);
    if non_zero_pad {
        bw.align_ones();
    } else {
        bw.align_zero();
    }
    let fcrc = crc16_ref(&bw.buf[frame_start..]);
    bw.write_bits(u64::from(fcrc), 16);
}

fn write_subframe_header(bw: &mut BitWriter, kind: u8, wasted_bits: u32) {
    let has_wasted = u8::from(wasted_bits > 0);
    bw.write_bits(u64::from((kind << 1) | has_wasted), 8);
    if wasted_bits > 0 {
        bw.write_unary_zeros(wasted_bits - 1);
    }
}

fn build_ogg_page(
    header_type: u8,
    granule: u64,
    serial: u32,
    seqno: u32,
    segments: &[u8],
    body: &[u8],
) -> Vec<u8> {
    let sum: usize = segments.iter().map(|&s| usize::from(s)).sum();
    assert_eq!(sum, body.len());
    let mut page = Vec::with_capacity(27 + segments.len() + body.len());
    page.extend_from_slice(b"OggS");
    page.push(0);
    page.push(header_type);
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&seqno.to_le_bytes());
    page.extend_from_slice(&[0, 0, 0, 0]);
    page.push(segments.len() as u8);
    page.extend_from_slice(segments);
    page.extend_from_slice(body);
    let crc = ogg_crc32_ref(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

#[test]
fn probe_detects_supported_and_unknown_magic() {
    assert_eq!(probe(b"RIFF\x04\x00\x00\x00WAVE"), AudioFormat::Wav);
    assert_eq!(probe(b"RF64\xff\xff\xff\xffWAVE"), AudioFormat::Wav);
    assert_eq!(probe(b"RIFF\x04\x00\x00\x00WEBP"), AudioFormat::Unknown);
    assert_eq!(probe(b"fLaC\x80\x00\x00\x22"), AudioFormat::Flac);
    assert_eq!(probe(b"OggS\x00\x02"), AudioFormat::Ogg);
    assert_eq!(probe(b"ID3\x03\x00"), AudioFormat::Mp3);
    assert_eq!(probe(&[0xFF, 0xFB, 0x90, 0x00]), AudioFormat::Mp3);
    assert_eq!(probe(&[0xFF, 0xF3, 0x40, 0x00]), AudioFormat::Mp3);
    assert_eq!(probe(&[0xFF, 0xF1, 0x50, 0x00]), AudioFormat::Unknown);
    assert_eq!(probe(&[0xFF, 0xFB, 0xF0, 0x00]), AudioFormat::Unknown);
    assert_eq!(probe(b"\x00\x00\x00\x1cftypM4A "), AudioFormat::Mp4);
    assert_eq!(probe(b"\x00\x00\x00\x04ftypisom"), AudioFormat::Unknown);
    assert_eq!(probe(b""), AudioFormat::Unknown);
    assert_eq!(probe(b"RIFF"), AudioFormat::Unknown);

    assert_eq!(probe_info(b"ID3\x03\x00"), Err(AudioError::UnsupportedFormat));
    assert_eq!(decode(b"\x00\x00\x00\x1cftypM4A "), Err(AudioError::UnsupportedFormat));
    assert_eq!(decode(b"nope"), Err(AudioError::UnsupportedFormat));
}

#[test]
fn wav_decodes_pcm_float_g711_extensible_odd_pad_and_rf64() {
    // 8-bit unsigned PCM
    let wav8 = build_wav(&[(b"fmt ", &fmt_chunk(1, 1, 8_000, 8)), (b"data", &[0, 128, 192])]);
    assert_eq!(decode_wav(&wav8).unwrap().samples(), &[-1.0, 0.0, 0.5]);

    // 16-bit stereo PCM with odd-length JUNK chunk before data
    let mut data16 = Vec::new();
    for s in [i16::MIN, 0, 16_384, -16_384] {
        data16.extend_from_slice(&s.to_le_bytes());
    }
    let wav16 = build_wav(&[
        (b"fmt ", &fmt_chunk(1, 2, 48_000, 16)),
        (b"JUNK", &[1, 2, 3]),
        (b"data", &data16),
    ]);
    let probed = probe_wav(&wav16).unwrap();
    assert_eq!(probed.encoding, WavEncoding::Pcm);
    assert_eq!((probed.sample_rate, probed.channels, probed.total_frames), (48_000, 2, 2));
    assert!(!probed.is_rf64);
    let info = probe_info(&wav16).unwrap();
    assert_eq!(info.total_samples(), Some(4));
    assert_eq!(info.duration(), Some(Duration::from_nanos(41_666)));
    let dec16 = decode(&wav16).unwrap();
    assert_eq!(dec16.frame_count(), 2);
    assert_eq!(dec16.samples(), &[-1.0, 0.0, 0.5, -0.5]);

    // 24-bit signed PCM (-8388608, 0, +4194304)
    let data24 = [0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40];
    let wav24 = build_wav(&[(b"fmt ", &fmt_chunk(1, 1, 44_100, 24)), (b"data", &data24)]);
    assert_eq!(decode_wav(&wav24).unwrap().samples(), &[-1.0, 0.0, 0.5]);

    // 32-bit signed PCM
    let mut data32 = Vec::new();
    for s in [i32::MIN, 0, 1i32 << 30] {
        data32.extend_from_slice(&s.to_le_bytes());
    }
    let wav32 = build_wav(&[(b"fmt ", &fmt_chunk(1, 1, 48_000, 32)), (b"data", &data32)]);
    assert_eq!(decode_wav(&wav32).unwrap().samples(), &[-1.0, 0.0, 0.5]);

    // 32-bit IEEE float with data before fmt, non-finite sanitization, and clamping
    let mut data_f32 = Vec::new();
    for s in [0.25f32, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 2.5, -2.5, -0.75] {
        data_f32.extend_from_slice(&s.to_le_bytes());
    }
    let wav_f32 = build_wav(&[(b"data", &data_f32), (b"fmt ", &fmt_chunk(3, 1, 48_000, 32))]);
    assert_eq!(
        decode_wav(&wav_f32).unwrap().samples(),
        &[0.25, 0.0, 0.0, 0.0, 1.0, -1.0, -0.75]
    );

    // 64-bit IEEE float
    let mut data_f64 = Vec::new();
    for s in [0.5f64, -0.25, f64::NAN] {
        data_f64.extend_from_slice(&s.to_le_bytes());
    }
    let wav_f64 = build_wav(&[(b"fmt ", &fmt_chunk(3, 1, 96_000, 64)), (b"data", &data_f64)]);
    assert_eq!(decode_wav(&wav_f64).unwrap().samples(), &[0.5, -0.25, 0.0]);

    // WAVE_FORMAT_EXTENSIBLE (IEEE float subtype)
    let mut ext = fmt_chunk(0xFFFE, 1, 48_000, 32);
    ext.extend_from_slice(&22u16.to_le_bytes());
    ext.extend_from_slice(&32u16.to_le_bytes());
    ext.extend_from_slice(&4u32.to_le_bytes());
    ext.extend_from_slice(&[
        0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B,
        0x71,
    ]);
    let wav_ext = build_wav(&[(b"fmt ", &ext), (b"data", &0.75f32.to_le_bytes())]);
    let ext_info = probe_wav(&wav_ext).unwrap();
    assert_eq!(ext_info.encoding, WavEncoding::IeeeFloat);
    assert_eq!(ext_info.channel_mask, 4);
    assert_eq!(decode_wav(&wav_ext).unwrap().samples(), &[0.75]);

    // G.711 A-law and mu-law
    let wav_alaw = build_wav(&[
        (b"fmt ", &fmt_chunk(6, 1, 8_000, 8)),
        (b"data", &[0xD5, 0x55, 0xAA, 0x2A]),
    ]);
    assert_close(
        decode_wav(&wav_alaw).unwrap().samples(),
        &[8.0 / 32_768.0, -8.0 / 32_768.0, 32_256.0 / 32_768.0, -32_256.0 / 32_768.0],
        1e-7,
    );
    let wav_mulaw = build_wav(&[
        (b"fmt ", &fmt_chunk(7, 1, 8_000, 8)),
        (b"data", &[0xFF, 0x7F, 0x80, 0x00, 0xFE]),
    ]);
    assert_close(
        decode_wav(&wav_mulaw).unwrap().samples(),
        &[0.0, 0.0, 32_124.0 / 32_768.0, -32_124.0 / 32_768.0, 8.0 / 32_768.0],
        1e-7,
    );

    // RF64 with ds64 header (sentinel sizes on RF64, JUNK, and data)
    let fmt16 = fmt_chunk(1, 1, 48_000, 16);
    let rf_data: Vec<u8> = [16_384i16, -8_192i16]
        .iter()
        .flat_map(|s| s.to_le_bytes())
        .collect();
    let junk_payload = [0xAAu8, 0xBB, 0xCC];
    let ds64_len = 28 + 12;
    let body_len = 4 + (8 + ds64_len) + (8 + fmt16.len()) + (8 + junk_payload.len() + 1) + (8 + rf_data.len());
    let mut rf64 = Vec::new();
    rf64.extend_from_slice(b"RF64");
    rf64.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    rf64.extend_from_slice(b"WAVE");
    rf64.extend_from_slice(b"ds64");
    rf64.extend_from_slice(&(ds64_len as u32).to_le_bytes());
    rf64.extend_from_slice(&(body_len as u64).to_le_bytes());
    rf64.extend_from_slice(&(rf_data.len() as u64).to_le_bytes());
    rf64.extend_from_slice(&2u64.to_le_bytes());
    rf64.extend_from_slice(&1u32.to_le_bytes());
    rf64.extend_from_slice(b"JUNK");
    rf64.extend_from_slice(&(junk_payload.len() as u64).to_le_bytes());
    rf64.extend_from_slice(b"fmt ");
    rf64.extend_from_slice(&(fmt16.len() as u32).to_le_bytes());
    rf64.extend_from_slice(&fmt16);
    rf64.extend_from_slice(b"JUNK");
    rf64.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    rf64.extend_from_slice(&junk_payload);
    rf64.push(0);
    rf64.extend_from_slice(b"data");
    rf64.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    rf64.extend_from_slice(&rf_data);

    let rf_info = probe_wav(&rf64).unwrap();
    assert!(rf_info.is_rf64);
    assert_eq!(decode_wav(&rf64).unwrap().samples(), &[0.5, -0.25]);

    // Padded block_align > channels * bytes_per_sample and decode_into buffer reuse
    let padded_data = [0x00, 0x40, 0x00, 0xC0, 0xDE, 0xAD];
    let wav_padded = build_wav(&[
        (b"fmt ", &fmt_chunk_aligned(1, 2, 48_000, 16, 6)),
        (b"data", &padded_data),
    ]);
    let mut buf = vec![99.0f32; 16];
    let reused = decode_into(&wav_padded, &DecodeLimits::default(), &mut buf).unwrap();
    assert_eq!(reused.total_frames, Some(1));
    assert_eq!(buf, &[0.5, -0.5]);
}

#[test]
fn flac_decodes_constant_verbatim_fixed_lpc_and_mid_side() {
    // 1. CONSTANT with skipped PADDING metadata block and wasted bits
    let mut bw = BitWriter::default();
    begin_flac(&mut bw, 44_100, 1, 16, 4, Some(5));
    write_flac_frame(&mut bw, false, 4, 0, 0, false, |w| {
        // 16384 = 1024 << 4 (4 wasted bits, 12 coded bits)
        write_subframe_header(w, 0, 4);
        w.write_signed(1024, 12);
    });
    let si = probe_flac(&bw.buf).unwrap();
    assert_eq!((si.sample_rate, si.channels, si.bits_per_sample, si.total_samples), (44_100, 1, 16, 4));
    assert_eq!(decode_flac(&bw.buf).unwrap().samples(), &[0.5, 0.5, 0.5, 0.5]);

    // 2. VERBATIM stereo independent (16-bit) and CRC-8/CRC-16 tampering
    let mut bw = BitWriter::default();
    begin_flac(&mut bw, 48_000, 2, 16, 2, None);
    let frame_offset = bw.buf.len();
    write_flac_frame(&mut bw, false, 2, 1, 0, false, |w| {
        write_subframe_header(w, 1, 0);
        w.write_signed(i64::from(i16::MIN), 16);
        w.write_signed(16_384, 16);
        write_subframe_header(w, 1, 0);
        w.write_signed(0, 16);
        w.write_signed(-8_192, 16);
    });
    assert_eq!(decode(&bw.buf).unwrap().samples(), &[-1.0, 0.0, 0.5, -0.25]);

    let mut bad_crc8 = bw.buf.clone();
    bad_crc8[frame_offset + 6] ^= 0x01;
    assert_eq!(decode_flac(&bad_crc8), Err(AudioError::ChecksumMismatch));

    let mut bad_crc16 = bw.buf.clone();
    let last = bad_crc16.len() - 1;
    bad_crc16[last] ^= 0x80;
    assert_eq!(decode_flac(&bad_crc16), Err(AudioError::ChecksumMismatch));

    // 3. FIXED orders 0..=4 with Rice, Rice2, multi-partition, and escaped residual partitions
    let signals: [&[i64]; 5] = [
        &[0, 1024, -1024, 2048, -2048, 512, -512, 0],
        &[1000, 1000, 1004, 1000, 996, 996, 1000, 1008],
        &[100, 200, 300, 405, 510, 615, 720, 825],
        &[0, 1, 4, 9, 16, 25, 36, 49],
        &[0, 1, 8, 27, 64, 125, 216, 343],
    ];
    for (order, samples) in signals.iter().enumerate() {
        let mut residuals = Vec::new();
        for i in order..samples.len() {
            let pred = match order {
                0 => 0,
                1 => samples[i - 1],
                2 => 2 * samples[i - 1] - samples[i - 2],
                3 => 3 * samples[i - 1] - 3 * samples[i - 2] + samples[i - 3],
                4 => 4 * samples[i - 1] - 6 * samples[i - 2] + 4 * samples[i - 3] - samples[i - 4],
                _ => unreachable!(),
            };
            residuals.push(samples[i] - pred);
        }
        let mut bw = BitWriter::default();
        begin_flac(&mut bw, 48_000, 1, 16, samples.len() as u64, None);
        write_flac_frame(&mut bw, false, samples.len(), 0, 0, false, |w| {
            write_subframe_header(w, 8 + order as u8, 0);
            for &s in &samples[..order] {
                w.write_signed(s, 16);
            }
            if order == 0 {
                // Rice2 (5-bit param) with escaped partition (raw_bits = 14) and zero partition
                w.write_bits(1, 2);
                w.write_bits(1, 4); // 2 partitions of 4
                w.write_bits(0x1F, 5);
                w.write_bits(14, 5);
                for &r in &residuals[..4] {
                    w.write_signed(r, 14);
                }
                w.write_bits(10, 5); // Rice2 param = 10
                for &r in &residuals[4..] {
                    w.write_rice(r, 10);
                }
            } else if order == 4 {
                // Escaped Rice partition with raw_bits = 0 (all residuals implicitly zero)
                w.write_bits(0, 2);
                w.write_bits(0, 4);
                w.write_bits(0x0F, 4);
                w.write_bits(0, 5);
            } else {
                // Rice (4-bit param) single partition
                w.write_bits(0, 2);
                w.write_bits(0, 4);
                w.write_bits(3, 4);
                for &r in &residuals {
                    w.write_rice(r, 3);
                }
            }
        });
        let expected: Vec<f32> = samples.iter().map(|&s| (s as f32) / 32_768.0).collect();
        assert_close(decode_flac(&bw.buf).unwrap().samples(), &expected, 1e-7);
    }

    // 4. LPC order 2 with Rice residuals, negative arithmetic shift, and variable-block UTF-8 #
    let lpc_samples = [100i64, 150, 175, 180, 160, 120, 60, -10];
    let coeffs = [3i64, -1];
    let shift = 1u32;
    let mut bw = BitWriter::default();
    // total_samples = 0 (unknown in STREAMINFO)
    begin_flac(&mut bw, 48_000, 1, 16, 0, None);
    write_flac_frame(&mut bw, true, lpc_samples.len(), 0, 0, false, |w| {
        write_subframe_header(w, 31 + 2, 0);
        w.write_signed(lpc_samples[0], 16);
        w.write_signed(lpc_samples[1], 16);
        w.write_bits(4 - 1, 4); // precision = 4 bits
        w.write_signed(i64::from(shift), 5);
        for &c in &coeffs {
            w.write_signed(c, 4);
        }
        w.write_bits(0, 2); // Rice
        w.write_bits(0, 4); // 1 partition
        w.write_bits(4, 4); // param = 4
        for i in 2..lpc_samples.len() {
            let pred = (coeffs[0] * lpc_samples[i - 1] + coeffs[1] * lpc_samples[i - 2]) >> shift;
            w.write_rice(lpc_samples[i] - pred, 4);
        }
    });
    let lpc_dec = decode_flac(&bw.buf).unwrap();
    assert_eq!(lpc_dec.info.total_frames, Some(8));
    let lpc_expected: Vec<f32> = lpc_samples.iter().map(|&s| (s as f32) / 32_768.0).collect();
    assert_close(lpc_dec.samples(), &lpc_expected, 1e-7);

    // 5. MID_SIDE, LEFT_SIDE, RIGHT_SIDE including extreme i16::MIN/MAX (17-bit side channel)
    let pairs = [
        (i64::from(i16::MIN), i64::from(i16::MAX)),
        (i64::from(i16::MAX), i64::from(i16::MIN)),
        (-3, 2),
        (16_384, -8_192),
    ];
    let stereo_expected: Vec<f32> = pairs
        .iter()
        .flat_map(|&(l, r)| [(l as f32) / 32_768.0, (r as f32) / 32_768.0])
        .collect();
    for chan_code in [8u8, 9, 10] {
        let mut bw = BitWriter::default();
        begin_flac(&mut bw, 48_000, 2, 16, pairs.len() as u64, None);
        write_flac_frame(&mut bw, false, pairs.len(), chan_code, 0, false, |w| {
            let (c0_bps, c1_bps) = if chan_code == 9 { (17, 16) } else { (16, 17) };
            write_subframe_header(w, 1, 0);
            for &(l, r) in &pairs {
                let v = match chan_code {
                    8 => l,
                    9 => l - r,
                    10 => (l + r) >> 1,
                    _ => unreachable!(),
                };
                w.write_signed(v, c0_bps);
            }
            write_subframe_header(w, 1, 0);
            for &(l, r) in &pairs {
                let v = if chan_code == 9 { r } else { l - r };
                w.write_signed(v, c1_bps);
            }
        });
        assert_close(decode_flac(&bw.buf).unwrap().samples(), &stereo_expected, 1e-7);
    }

    // 6. 32-bit FLAC MID_SIDE (33-bit side channel) without integer overflow
    let mut bw = BitWriter::default();
    begin_flac(&mut bw, 48_000, 2, 32, 1, None);
    write_flac_frame(&mut bw, false, 1, 10, 0, false, |w| {
        let l = i64::from(i32::MIN);
        let r = i64::from(i32::MAX);
        write_subframe_header(w, 0, 0);
        w.write_signed((l + r) >> 1, 32);
        write_subframe_header(w, 0, 0);
        w.write_signed(l - r, 33);
    });
    assert_eq!(decode_flac(&bw.buf).unwrap().samples(), &[-1.0, 1.0]);

    // 7. Non-zero padding bits before CRC-16 are rejected
    let mut bw = BitWriter::default();
    begin_flac(&mut bw, 48_000, 1, 12, 1, None);
    write_flac_frame(&mut bw, false, 1, 0, 0, true, |w| {
        write_subframe_header(w, 0, 0);
        w.write_signed(0, 12);
    });
    assert_eq!(decode_flac(&bw.buf), Err(AudioError::InvalidData));
}

#[test]
fn ogg_verifies_crc32_reassembles_multipage_and_identifies_codecs() {
    assert_eq!(ogg_crc32(b"123456789"), ogg_crc32_ref(b"123456789"));

    // Multi-page packet (510 + 255 + 10 = 775 bytes) + exact 255-byte packet + empty packet
    let big: Vec<u8> = (0..775usize).map(|i| (i * 31) as u8).collect();
    let exact255 = [0x5Au8; 255];
    let p0 = build_ogg_page(0x02, u64::MAX, 42, 0, &[255, 255], &big[..510]);
    let p1 = build_ogg_page(0x01, u64::MAX, 42, 1, &[255], &big[510..765]);
    let mut p2_body = Vec::new();
    p2_body.extend_from_slice(&big[765..]);
    p2_body.extend_from_slice(&exact255);
    let p2 = build_ogg_page(0x05, 9_600, 42, 2, &[10, 255, 0, 0], &p2_body);

    let (parsed0, used0) = parse_page(&p0).unwrap();
    assert_eq!(used0, p0.len());
    assert!(parsed0.is_bos());
    assert!(!parsed0.is_continued());
    assert_eq!(parsed0.granule(), None);

    let mut bad_crc = p0.clone();
    bad_crc[28] ^= 0xFF;
    assert_eq!(parse_page(&bad_crc), Err(AudioError::ChecksumMismatch));

    let mut stream = Vec::new();
    stream.extend_from_slice(&p0);
    stream.extend_from_slice(&p1);
    stream.extend_from_slice(&p2);
    let mut reader = OggPacketReader::new(&stream);
    let pkt0 = reader.next_packet().unwrap().unwrap();
    assert_eq!(pkt0.data, big);
    assert!(pkt0.is_bos);
    assert!(!pkt0.is_eos);
    assert_eq!(pkt0.granule_position, None);

    let pkt1 = reader.next_packet().unwrap().unwrap();
    assert_eq!(pkt1.data, exact255);
    assert!(!pkt1.is_bos);
    assert!(!pkt1.is_eos);
    assert_eq!(pkt1.granule_position, None);

    let pkt2 = reader.next_packet().unwrap().unwrap();
    assert!(pkt2.data.is_empty());
    assert!(pkt2.is_eos);
    assert_eq!(pkt2.granule_position, Some(9_600));
    assert_eq!(reader.next_packet().unwrap(), None);

    // Multiplexed 2-stream Ogg (serial 10 spans pages around serial 20)
    let mut mux = Vec::new();
    mux.extend_from_slice(&build_ogg_page(0x02, u64::MAX, 10, 0, &[255], &[1u8; 255]));
    mux.extend_from_slice(&build_ogg_page(0x06, 100, 20, 0, &[3], b"abc"));
    mux.extend_from_slice(&build_ogg_page(0x05, 200, 10, 1, &[2], &[2u8; 2]));
    let mut mux_reader = OggPacketReader::new(&mux);
    let first = mux_reader.next_packet().unwrap().unwrap();
    assert_eq!((first.serial, first.data.as_slice()), (20, b"abc".as_slice()));
    let second = mux_reader.next_packet().unwrap().unwrap();
    assert_eq!((second.serial, second.data.len(), second.is_bos, second.is_eos), (10, 257, true, true));

    // Codec identification: Opus, Vorbis, FLAC-in-Ogg, Unknown
    let mut opus_head = b"OpusHead".to_vec();
    opus_head.extend_from_slice(&[1, 2]);
    opus_head.extend_from_slice(&312u16.to_le_bytes());
    opus_head.extend_from_slice(&44_100u32.to_le_bytes());
    opus_head.extend_from_slice(&0i16.to_le_bytes());
    opus_head.push(0);
    let opus_ogg = build_ogg_page(0x06, 0, 1, 0, &[opus_head.len() as u8], &opus_head);
    let opus_info = probe_ogg(&opus_ogg).unwrap();
    assert_eq!(opus_info.codec, OggCodec::Opus);
    assert_eq!((opus_info.sample_rate, opus_info.channels), (Some(48_000), Some(2)));
    assert_eq!(opus_info.opus.unwrap().pre_skip, 312);

    let mut vorbis_head = b"\x01vorbis".to_vec();
    vorbis_head.extend_from_slice(&0u32.to_le_bytes());
    vorbis_head.push(2);
    vorbis_head.extend_from_slice(&22_050u32.to_le_bytes());
    vorbis_head.extend_from_slice(&0i32.to_le_bytes());
    vorbis_head.extend_from_slice(&64_000i32.to_le_bytes());
    vorbis_head.extend_from_slice(&0i32.to_le_bytes());
    vorbis_head.push(0xBB);
    vorbis_head.push(0x01);
    let vorbis_ogg = build_ogg_page(0x06, 0, 2, 0, &[vorbis_head.len() as u8], &vorbis_head);
    let vorbis_info = probe_info(&vorbis_ogg).unwrap();
    assert_eq!((vorbis_info.format, vorbis_info.sample_rate, vorbis_info.channels), (AudioFormat::Ogg, 22_050, 2));

    let mut oflac_head = b"\x7fFLAC\x01\x00\x00\x01fLaC\x00\x00\x00\x22".to_vec();
    oflac_head.extend_from_slice(&make_streaminfo_payload(44_100, 1, 16, 1_000));
    let oflac_ogg = build_ogg_page(0x06, 0, 3, 0, &[oflac_head.len() as u8], &oflac_head);
    let oflac_info = probe_info(&oflac_ogg).unwrap();
    assert_eq!(
        (oflac_info.sample_rate, oflac_info.channels, oflac_info.bits_per_sample, oflac_info.total_frames),
        (44_100, 1, Some(16), Some(1_000))
    );
    assert_eq!(identify_packet(b"Speex   "), OggCodec::Unknown);
}

#[test]
fn truncation_malformed_and_limit_checks_fail_cleanly() {
    // WAV truncation across every strict prefix
    let wav = build_wav(&[(b"fmt ", &fmt_chunk(1, 2, 48_000, 16)), (b"data", &[0u8; 8])]);
    for cut in 0..wav.len() {
        assert!(decode_wav(&wav[..cut]).is_err(), "expected error at WAV prefix len {cut}");
    }
    assert_eq!(decode_wav(b"NOPE12345678"), Err(AudioError::InvalidSignature));
    assert_eq!(decode_wav(b"RF64\xff\xff\xff\xffWAVEfmt \x10\x00\x00\x00"), Err(AudioError::InvalidChunk));
    let no_data = build_wav(&[(b"fmt ", &fmt_chunk(1, 1, 48_000, 16))]);
    assert_eq!(decode_wav(&no_data), Err(AudioError::MissingData));

    // WAV limits
    let limits_frames = DecodeLimits { max_frames: 1, ..DecodeLimits::default() };
    assert!(matches!(decode_wav_with_limits(&wav, &limits_frames), Err(AudioError::FramesExceeded { frames: 2, max: 1 })));
    let limits_ch = DecodeLimits { max_channels: 1, ..DecodeLimits::default() };
    assert!(matches!(decode_wav_with_limits(&wav, &limits_ch), Err(AudioError::ChannelsExceeded { channels: 2, max: 1 })));
    let limits_rate = DecodeLimits { max_sample_rate: 44_100, ..DecodeLimits::default() };
    assert!(matches!(decode_wav_with_limits(&wav, &limits_rate), Err(AudioError::SampleRateExceeded { sample_rate: 48_000, max: 44_100 })));
    let limits_bytes = DecodeLimits { max_bytes: 8, ..DecodeLimits::default() };
    assert!(matches!(decode_wav_with_limits(&wav, &limits_bytes), Err(AudioError::MemoryLimitExceeded { needed: Some(16), max: 8 })));

    // FLAC truncation & limit exceeded
    let mut bw = BitWriter::default();
    begin_flac(&mut bw, 48_000, 2, 16, 4, None);
    write_flac_frame(&mut bw, false, 4, 1, 0, false, |w| {
        write_subframe_header(w, 0, 0);
        w.write_signed(0, 16);
        write_subframe_header(w, 0, 0);
        w.write_signed(0, 16);
    });
    for cut in [0, 3, 10, 41, 45, bw.buf.len() - 1] {
        assert!(decode_flac(&bw.buf[..cut]).is_err(), "expected error at FLAC prefix len {cut}");
    }
    assert!(matches!(
        decode_flac_with_limits(&bw.buf, &DecodeLimits { max_frames: 3, ..DecodeLimits::default() }),
        Err(AudioError::FramesExceeded { frames: 4, max: 3 })
    ));
    assert!(matches!(
        decode_flac_with_limits(&bw.buf, &DecodeLimits { max_bytes: 16, ..DecodeLimits::default() }),
        Err(AudioError::MemoryLimitExceeded { needed: Some(32), max: 16 })
    ));

    // Ogg negative cases: truncated, continued without BOS, mid-packet EOF, max_bytes exceeded
    let unfinished = build_ogg_page(0x02, u64::MAX, 1, 0, &[255], &[7u8; 255]);
    assert_eq!(parse_page(&unfinished[..26]), Err(AudioError::UnexpectedEof));
    assert_eq!(parse_page(&unfinished[..unfinished.len() - 1]), Err(AudioError::UnexpectedEof));
    let mut r = OggPacketReader::new(&unfinished);
    assert_eq!(r.next_packet(), Err(AudioError::UnexpectedEof));
    assert_eq!(r.next_packet(), Ok(None));

    let bad_bos_cont = build_ogg_page(0x03, 0, 1, 0, &[1], &[0]);
    assert_eq!(OggPacketReader::new(&bad_bos_cont).next_packet(), Err(AudioError::InvalidHeader));

    let small_limits = DecodeLimits { max_bytes: 100, ..DecodeLimits::default() };
    assert!(matches!(
        OggPacketReader::with_limits(&unfinished, small_limits).next_packet(),
        Err(AudioError::MemoryLimitExceeded { needed: Some(255), max: 100 })
    ));

    // Fallible helper & std::io::Error conversion
    let mut v: Vec<u8> = Vec::new();
    assert_eq!(try_reserve_exact(&mut v, 0), Ok(()));
    #[cfg(feature = "std")]
    {
        let io_err: std::io::Error = AudioError::UnexpectedEof.into();
        assert_eq!(io_err.kind(), ErrorKind::UnexpectedEof);
    }
    assert!(!AudioError::ChecksumMismatch.to_string().is_empty());
}

#[test]
fn hardening_regressions_cover_bounds_rf64_order_flac_headers_and_opus_mapping() {
    // P2 #6: f64 values outside f32 range clamp in f64 before casting; non-finite -> 0.0
    let mut f64_bytes = Vec::new();
    for v in [1e300f64, -1e300, f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        f64_bytes.extend_from_slice(&v.to_le_bytes());
    }
    let wav_big = build_wav(&[(b"fmt ", &fmt_chunk(3, 1, 48_000, 64)), (b"data", &f64_bytes)]);
    assert_eq!(decode_wav(&wav_big).unwrap().samples(), &[1.0, -1.0, 0.0, 0.0, 0.0]);

    // P1 #3: RF64 ds64 repeated chunk IDs resolved in occurrence order, including out-of-order table
    let fmt16 = fmt_chunk(1, 1, 48_000, 16);
    let pcm = 16_384i16.to_le_bytes();
    let build_rf64_multi = |entries: &[(&[u8; 4], u64)], chunks: &[(&[u8; 4], &[u8])]| {
        let ds64_len = 28 + entries.len() * 12;
        let mut body = Vec::new();
        body.extend_from_slice(b"WAVEds64");
        body.extend_from_slice(&(ds64_len as u32).to_le_bytes());
        let mut rest = Vec::new();
        rest.extend_from_slice(b"fmt ");
        rest.extend_from_slice(&(fmt16.len() as u32).to_le_bytes());
        rest.extend_from_slice(&fmt16);
        for (id, payload) in chunks {
            rest.extend_from_slice(*id);
            rest.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            rest.extend_from_slice(payload);
            if payload.len() % 2 == 1 {
                rest.push(0);
            }
        }
        rest.extend_from_slice(b"data");
        rest.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        rest.extend_from_slice(&pcm);
        let total_body = (4 + 8 + ds64_len + rest.len()) as u64;
        body.extend_from_slice(&total_body.to_le_bytes());
        body.extend_from_slice(&(pcm.len() as u64).to_le_bytes());
        body.extend_from_slice(&1u64.to_le_bytes());
        body.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (id, sz) in entries {
            body.extend_from_slice(*id);
            body.extend_from_slice(&sz.to_le_bytes());
        }
        body.extend_from_slice(&rest);
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(b"RF64");
        out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        out.extend_from_slice(&body);
        out
    };
    let rf_ooo = build_rf64_multi(
        &[(b"LIST", 2), (b"JUNK", 3), (b"JUNK", 5)],
        &[(b"JUNK", &[1, 2, 3]), (b"LIST", &[9, 8]), (b"JUNK", &[4, 5, 6, 7, 8])],
    );
    assert_eq!(decode_wav(&rf_ooo).unwrap().samples(), &[0.5]);
    let rf_exhausted = build_rf64_multi(
        &[(b"JUNK", 2)],
        &[(b"JUNK", &[1, 2]), (b"JUNK", &[3, 4])],
    );
    assert_eq!(decode_wav(&rf_exhausted), Err(AudioError::InvalidChunk));

    // P1 #2: FLAC i64 scratch accounting (4 frames x 2 ch = 32 B out + 64 B scratch = 96 B)
    let mut bw = BitWriter::default();
    begin_flac(&mut bw, 48_000, 2, 16, 4, None);
    write_flac_frame(&mut bw, false, 4, 1, 0, false, |w| {
        write_subframe_header(w, 0, 0);
        w.write_signed(0, 16);
        write_subframe_header(w, 0, 0);
        w.write_signed(0, 16);
    });
    assert!(matches!(
        decode_flac_with_limits(&bw.buf, &DecodeLimits { max_bytes: 64, ..DecodeLimits::default() }),
        Err(AudioError::MemoryLimitExceeded { needed: Some(96), max: 64 })
    ));
    assert!(decode_flac_with_limits(&bw.buf, &DecodeLimits { max_bytes: 96, ..DecodeLimits::default() }).is_ok());

    // P1 #1: FLAC wasted-bit unary exceeding bps - 2 fails immediately with InvalidData
    let mut bw = BitWriter::default();
    begin_flac(&mut bw, 48_000, 1, 8, 1, None);
    write_flac_frame(&mut bw, false, 1, 0, 0, false, |w| {
        w.write_bits(0x01, 8); // CONSTANT + has_wasted
        w.write_unary_zeros(7); // k = 8 >= bps (8)
        w.write_bits(0, 8);
    });
    assert_eq!(decode_flac(&bw.buf), Err(AudioError::InvalidData));

    // P2 #1: STREAMINFO rate up to 1_048_575 Hz inherited via rate_code = 0
    let mut bw = BitWriter::default();
    begin_flac(&mut bw, 1_048_575, 1, 16, 1, None);
    write_flac_frame(&mut bw, false, 1, 0, 0, false, |w| {
        write_subframe_header(w, 0, 0);
        w.write_signed(16_384, 16);
    });
    assert!(matches!(decode_flac(&bw.buf), Err(AudioError::SampleRateExceeded { sample_rate: 1_048_575, .. })));
    let hi_limits = DecodeLimits { max_sample_rate: 1_048_575, ..DecodeLimits::default() };
    assert_eq!(decode_flac_with_limits(&bw.buf, &hi_limits).unwrap().samples(), &[0.5]);

    // P2 #2: monotonic coded numbers, 2-byte UTF-8, and min_block_size (final frame may be shorter)
    let mut bw = BitWriter::default();
    begin_flac(&mut bw, 48_000, 1, 16, 132, None);
    write_flac_frame(&mut bw, true, 128, 0, 0, false, |w| {
        write_subframe_header(w, 0, 0);
        w.write_signed(0, 16);
    });
    write_flac_frame(&mut bw, true, 4, 0, 128, false, |w| {
        write_subframe_header(w, 0, 0);
        w.write_signed(16_384, 16);
    });
    let var_dec = decode_flac(&bw.buf).unwrap();
    assert_eq!(var_dec.frame_count(), 132);
    assert_eq!(var_dec.samples()[128], 0.5);

    // Non-final frame shorter than min_block_size (16) -> InvalidHeader
    let mut bw = BitWriter::default();
    begin_flac(&mut bw, 48_000, 1, 16, 8, None);
    write_flac_frame(&mut bw, false, 4, 0, 0, false, |w| {
        write_subframe_header(w, 0, 0);
        w.write_signed(0, 16);
    });
    write_flac_frame(&mut bw, false, 4, 0, 1, false, |w| {
        write_subframe_header(w, 0, 0);
        w.write_signed(0, 16);
    });
    assert_eq!(decode_flac(&bw.buf), Err(AudioError::InvalidHeader));

    // P2 #2: skipped frame number -> InvalidHeader
    let mut bw = BitWriter::default();
    begin_flac(&mut bw, 48_000, 1, 16, 32, None);
    write_flac_frame(&mut bw, false, 16, 0, 0, false, |w| {
        write_subframe_header(w, 0, 0);
        w.write_signed(0, 16);
    });
    write_flac_frame(&mut bw, false, 16, 0, 2, false, |w| {
        write_subframe_header(w, 0, 0);
        w.write_signed(0, 16);
    });
    assert_eq!(decode_flac(&bw.buf), Err(AudioError::InvalidHeader));

    // P2 #3: overlong UTF-8 frame number (0xC0 0x80) -> InvalidHeader
    let mut bw = BitWriter::default();
    begin_flac(&mut bw, 48_000, 1, 16, 1, None);
    let fstart = bw.buf.len();
    bw.write_bytes(&[0xFF, 0xF8, 0x60, 0x00, 0xC0, 0x80, 0x00]);
    let hc = crc8_ref(&bw.buf[fstart..]);
    bw.write_bits(u64::from(hc), 8);
    assert_eq!(decode_flac(&bw.buf), Err(AudioError::InvalidHeader));

    // P2 #4: OpusHead channel mapping family validation
    let make_opus = |ch: u8, fam: u8, extra: &[u8]| {
        let mut h = b"OpusHead".to_vec();
        h.extend_from_slice(&[1, ch, 0, 0, 0x80, 0xBB, 0, 0, 0, 0, fam]);
        h.extend_from_slice(extra);
        h
    };
    assert_eq!(parse_opus_head(&make_opus(3, 0, &[])), Err(AudioError::InvalidHeader));
    assert_eq!(parse_opus_head(&make_opus(6, 1, &[4, 2, 0, 4, 1, 2, 3])), Err(AudioError::InvalidHeader));
    assert_eq!(parse_opus_head(&make_opus(2, 1, &[0, 0, 0, 0])), Err(AudioError::InvalidHeader));
    assert_eq!(parse_opus_head(&make_opus(2, 1, &[1, 2, 0, 0])), Err(AudioError::InvalidHeader));
    assert_eq!(parse_opus_head(&make_opus(2, 1, &[1, 0, 0, 1])), Err(AudioError::InvalidHeader));
    assert!(parse_opus_head(&make_opus(6, 1, &[4, 2, 0, 4, 1, 2, 3, 5])).is_ok());
    assert!(parse_opus_head(&make_opus(2, 255, &[1, 0, 0, 255])).is_ok());

    // P2 #5: probe_ogg selects the first BOS page's serial even when another stream finishes first
    let mut oflac = b"\x7fFLAC\x01\x00\x00\x01fLaC\x00\x00\x00\x22".to_vec();
    oflac.extend_from_slice(&make_streaminfo_payload(44_100, 1, 16, 16));
    let mut pad_oflac = oflac;
    pad_oflac.resize(260, 0);
    let opus_s = make_opus(2, 0, &[]);
    let mut mux = Vec::new();
    mux.extend_from_slice(&build_ogg_page(0x02, u64::MAX, 10, 0, &[255], &pad_oflac[..255]));
    mux.extend_from_slice(&build_ogg_page(0x06, 0, 20, 0, &[opus_s.len() as u8], &opus_s));
    mux.extend_from_slice(&build_ogg_page(0x05, 0, 10, 1, &[5], &pad_oflac[255..]));
    let probed = probe_ogg(&mux).unwrap();
    assert_eq!((probed.serial, probed.codec), (10, OggCodec::Flac));
}
