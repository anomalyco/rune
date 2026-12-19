use super::*;

#[test]
fn parse_wav_rejects_excessive_sample_rate_and_wav_header_saturates() {
    let make = |rate: u32| {
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes()); // PCM
        b.extend_from_slice(&1u16.to_le_bytes()); // mono
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&rate.saturating_mul(2).to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&2u32.to_le_bytes());
        b.extend_from_slice(&0i16.to_le_bytes());
        b
    };
    assert_eq!(parse_wav(&make(768_000)).unwrap().0, 768_000);
    assert!(parse_wav(&make(768_001)).is_err());
    assert!(parse_wav(&make(0xC000_0000)).is_err());

    let h = wav_header(u32::MAX, u32::MAX);
    assert_eq!(&h[0..4], b"RIFF");
    assert_eq!(u32::from_le_bytes([h[4], h[5], h[6], h[7]]), u32::MAX);
    assert_eq!(u32::from_le_bytes([h[28], h[29], h[30], h[31]]), u32::MAX.saturating_mul(2));
}

#[test]
fn parse_wav_confines_extensible_header_to_fmt_chunk_and_sanitizes_nonfinite_samples() {
    let build_fmt = |tag: u16, ch: u16, rate: u32, block_align: u16, bits: u16, extra: &[u8]| {
        let mut f = Vec::new();
        f.extend_from_slice(&tag.to_le_bytes());
        f.extend_from_slice(&ch.to_le_bytes());
        f.extend_from_slice(&rate.to_le_bytes());
        f.extend_from_slice(&rate.saturating_mul(u32::from(block_align)).to_le_bytes());
        f.extend_from_slice(&block_align.to_le_bytes());
        f.extend_from_slice(&bits.to_le_bytes());
        f.extend_from_slice(extra);
        f
    };
    let make_ext_fmt = |ch: u16, block_align: u16, bits: u16, guid: &[u8; 16]| {
        let mut extra = Vec::with_capacity(24);
        extra.extend_from_slice(&22u16.to_le_bytes());
        extra.extend_from_slice(&bits.to_le_bytes());
        extra.extend_from_slice(&0u32.to_le_bytes());
        extra.extend_from_slice(guid);
        build_fmt(0xFFFE, ch, 48_000, block_align, bits, &extra)
    };
    let build_wav = |fmt_body: &[u8], data_len: u32, data_body: &[u8]| {
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        b.extend_from_slice(&(fmt_body.len() as u32).to_le_bytes());
        b.extend_from_slice(fmt_body);
        if !fmt_body.len().is_multiple_of(2) {
            b.push(0);
        }
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        b.extend_from_slice(data_body);
        b
    };

    // A 16-byte 0xFFFE fmt chunk cannot read a subtype GUID placed at the start of `data`.
    let ext_short = build_wav(
        &build_fmt(0xFFFE, 1, 48_000, 2, 16, &[]),
        SUBTYPE_PCM.len() as u32,
        &SUBTYPE_PCM,
    );
    assert!(parse_wav(&ext_short).is_err());

    let mut extra_39 = vec![0u8; 8];
    extra_39.extend_from_slice(&SUBTYPE_PCM[..15]);
    assert!(parse_wav(&build_wav(&build_fmt(0xFFFE, 1, 48_000, 2, 16, &extra_39), 2, &[0, 0])).is_err());

    // Matching only the first two GUID bytes is rejected when the remaining bytes differ.
    let mut bad_guid = SUBTYPE_PCM;
    bad_guid[15] ^= 0x01;
    assert!(parse_wav(&build_wav(&make_ext_fmt(1, 2, 16, &bad_guid), 2, &[0, 0])).is_err());

    // Full extensible PCM header with padded block_align skips trailing bytes per frame.
    let mut pcm_data = Vec::new();
    for sample in [16_384i16, -16_384, i16::MAX, 16_384, 16_384, i16::MAX] {
        pcm_data.extend_from_slice(&sample.to_le_bytes());
    }
    let ext_pcm = build_wav(&make_ext_fmt(2, 6, 16, &SUBTYPE_PCM), pcm_data.len() as u32, &pcm_data);
    assert_eq!(parse_wav(&ext_pcm).unwrap(), (48_000, vec![0.0, 0.5]));

    // Full extensible IEEE float header sanitizes non-finite inputs and overflowing channel averages.
    let mut float_data = Vec::new();
    for sample in [
        f32::NAN,
        0.5,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::MAX,
        f32::MAX,
        -f32::MAX,
        -f32::MAX,
    ] {
        float_data.extend_from_slice(&sample.to_le_bytes());
    }
    let ext_float =
        build_wav(&make_ext_fmt(2, 8, 32, &SUBTYPE_IEEE_FLOAT), float_data.len() as u32, &float_data);
    assert_eq!(parse_wav(&ext_float).unwrap(), (48_000, vec![0.25, 0.0, 0.0, 0.0]));

    // Invalid bit depths, channel counts, block_align values, and truncated chunks fail cleanly.
    for (ch, align, bits) in [(1, 2, 12), (1, 1, 0), (0, 2, 16), (65, 130, 16), (2, 3, 16)] {
        assert!(parse_wav(&build_wav(&build_fmt(1, ch, 48_000, align, bits, &[]), 0, &[])).is_err());
    }
    let valid_fmt = build_fmt(1, 1, 48_000, 2, 16, &[]);
    assert!(parse_wav(&build_wav(&valid_fmt, 8, &[0; 4])).is_err());
    assert!(parse_wav(&build_wav(&valid_fmt, u32::MAX, &[0; 4])).is_err());

    // Frame counts above MAX_CLIP_SAMPLES are rejected before allocating output samples.
    let over_len = MAX_CLIP_SAMPLES + 1;
    let header = build_wav(&build_fmt(1, 1, 48_000, 1, 8, &[]), over_len as u32, &[]);
    let mut huge = vec![0u8; header.len() + over_len];
    huge[..header.len()].copy_from_slice(&header);
    assert!(parse_wav(&huge).is_err());

    // Fake input and WAV writer replace non-finite parameters and samples with 0.0.
    for (hz, amp) in [(f32::NAN, 0.5), (f32::INFINITY, 0.5), (440.0, f32::NAN), (440.0, f32::INFINITY)] {
        let input = FakeMicrophone::sine(hz, amp).open().unwrap();
        assert_eq!(input.sample(0), 0.0);
        assert_eq!(input.sample(12), 0.0);
    }
    let overflow_phase = Input { rate: RATE, kind: Kind::Sine { hz: f64::MAX, amplitude: 0.5 } };
    assert_eq!(overflow_phase.sample(RATE as u64), 0.0);

    let nonfinite =
        FakeMicrophone::samples(8_000, vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5])
            .open()
            .unwrap();
    assert_eq!((0..4).map(|i| nonfinite.sample(i)).collect::<Vec<_>>(), vec![0.0, 0.0, 0.0, 0.5]);

    let path = std::env::temp_dir().join(format!("rune-fake-wav-nonfinite-{}.wav", std::process::id()));
    write_wav(&path, &nonfinite, 4, false).unwrap();
    let (rate, written) = read_wav(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(rate, 8_000);
    assert_eq!(&written[..3], &[0.0, 0.0, 0.0]);
    assert!((written[3] - 0.5).abs() < 1.0 / 32_768.0);
}
