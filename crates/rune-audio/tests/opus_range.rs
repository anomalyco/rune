#![forbid(unsafe_code)]

use core::error::Error;

use rune_audio::opus::{
    BITRES, EC_CODE_BITS, EC_CODE_BOT, EC_CODE_EXTRA, EC_CODE_SHIFT, EC_CODE_TOP, EC_MAX_RAW_BITS,
    EC_SYM_BITS, EC_SYM_MAX, EC_UINT_BITS, EC_WINDOW_SIZE, FramePacking, LAPLACE_LOG_MINP,
    LAPLACE_MINP, LAPLACE_NMIN, MAX_FRAME_BYTES, MAX_FRAMES_PER_PACKET, MAX_PACKET_SAMPLES_48K,
    OpusBandwidth, OpusError, OpusFrameSize, OpusMode, OpusPacket, RangeDecoder, SAMPLE_RATE_HZ,
    Toc, parse_packet,
};

const fn ilog(x: u32) -> u32 {
    u32::BITS - x.leading_zeros()
}

fn assert_std_error<E: Error>(_: &E) {}

fn assert_frames(packet: &OpusPacket<'_>, expected: &[&[u8]]) {
    assert_eq!(packet.frames(), expected);
}

struct XorShift32(u32);

impl XorShift32 {
    fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }
}

/// Inline RFC 6716 §4.1 / libopus `entenc.c` range encoder used strictly for round-trip tests.
struct RangeEncoder {
    buf: Vec<u8>,
    end_offs: usize,
    end_window: u32,
    nend_bits: u32,
    nbits_total: i32,
    offs: usize,
    rng: u32,
    val: u32,
    rem: i32,
    ext: u32,
    error: bool,
}

impl RangeEncoder {
    fn new(size: usize) -> Self {
        Self {
            buf: vec![0u8; size],
            end_offs: 0,
            end_window: 0,
            nend_bits: 0,
            nbits_total: (EC_CODE_BITS + 1) as i32,
            offs: 0,
            rng: EC_CODE_TOP,
            val: 0,
            rem: -1,
            ext: 0,
            error: false,
        }
    }

    fn write_byte(&mut self, value: u8) -> bool {
        if self.offs + self.end_offs >= self.buf.len() {
            return true;
        }
        self.buf[self.offs] = value;
        self.offs += 1;
        false
    }

    fn write_byte_at_end(&mut self, value: u8) -> bool {
        if self.offs + self.end_offs >= self.buf.len() {
            return true;
        }
        self.end_offs += 1;
        let idx = self.buf.len() - self.end_offs;
        self.buf[idx] = value;
        false
    }

    fn carry_out(&mut self, c: i32) {
        if c != EC_SYM_MAX as i32 {
            let carry = c >> EC_SYM_BITS;
            if self.rem >= 0 {
                self.error |= self.write_byte((self.rem + carry) as u8);
            }
            if self.ext > 0 {
                let sym = ((EC_SYM_MAX as i32 + carry) & EC_SYM_MAX as i32) as u8;
                while self.ext > 0 {
                    self.error |= self.write_byte(sym);
                    self.ext -= 1;
                }
            }
            self.rem = c & EC_SYM_MAX as i32;
        } else {
            self.ext += 1;
        }
    }

    fn normalize(&mut self) {
        while self.rng <= EC_CODE_BOT {
            self.carry_out((self.val >> EC_CODE_SHIFT) as i32);
            self.val = (self.val << EC_SYM_BITS) & (EC_CODE_TOP - 1);
            self.rng <<= EC_SYM_BITS;
            self.nbits_total += EC_SYM_BITS as i32;
        }
    }

    fn encode(&mut self, fl: u32, fh: u32, ft: u32) {
        let r = self.rng / ft;
        if fl > 0 {
            self.val = self.val.wrapping_add(self.rng - r * (ft - fl));
            self.rng = r * (fh - fl);
        } else {
            self.rng -= r * (ft - fh);
        }
        self.normalize();
    }

    fn encode_bin(&mut self, fl: u32, fh: u32, bits: u32) {
        let r = self.rng >> bits;
        let ft = 1u32 << bits;
        if fl > 0 {
            self.val = self.val.wrapping_add(self.rng - r * (ft - fl));
            self.rng = r * (fh - fl);
        } else {
            self.rng -= r * (ft - fh);
        }
        self.normalize();
    }

    fn bit_logp(&mut self, bit: u32, logp: u32) {
        let mut r = self.rng;
        let mut l = self.val;
        let s = r >> logp;
        r -= s;
        if bit != 0 {
            l = l.wrapping_add(r);
            self.rng = s;
        } else {
            self.rng = r;
        }
        self.val = l;
        self.normalize();
    }

    fn icdf(&mut self, sym: usize, icdf: &[u8], ftb: u32) {
        let r = self.rng >> ftb;
        let cur = u32::from(icdf[sym]);
        if sym > 0 {
            let prev = u32::from(icdf[sym - 1]);
            self.val = self.val.wrapping_add(self.rng - r * prev);
            self.rng = r * (prev - cur);
        } else {
            self.rng -= r * cur;
        }
        self.normalize();
    }

    fn bits(&mut self, fl: u32, bits: u32) {
        if bits == 0 {
            return;
        }
        if bits > EC_MAX_RAW_BITS {
            self.bits(fl & ((1u32 << EC_MAX_RAW_BITS) - 1), EC_MAX_RAW_BITS);
            self.bits(fl >> EC_MAX_RAW_BITS, bits - EC_MAX_RAW_BITS);
            return;
        }
        let mut window = self.end_window;
        let mut used = self.nend_bits;
        if used + bits > EC_WINDOW_SIZE {
            loop {
                self.error |= self.write_byte_at_end((window & EC_SYM_MAX) as u8);
                window >>= EC_SYM_BITS;
                used -= EC_SYM_BITS;
                if used < EC_SYM_BITS {
                    break;
                }
            }
        }
        window |= fl << used;
        used += bits;
        self.end_window = window;
        self.nend_bits = used;
        self.nbits_total += bits as i32;
    }

    fn uint(&mut self, fl: u32, ft: u32) {
        if ft <= 1 {
            return;
        }
        let ft_m1 = ft - 1;
        let ftb = ilog(ft_m1);
        if ftb > EC_UINT_BITS {
            let raw_bits = ftb - EC_UINT_BITS;
            let top = (ft_m1 >> raw_bits) + 1;
            let s = fl >> raw_bits;
            self.encode(s, s + 1, top);
            self.bits(fl & ((1u32 << raw_bits) - 1), raw_bits);
        } else {
            self.encode(fl, fl + 1, ft);
        }
    }

    fn laplace(&mut self, value: i32, mut fs: u32, decay: u32) -> i32 {
        assert!(fs > 0 || value != 0);
        let mut fl = 0u32;
        let mut out = value;
        if value != 0 {
            let neg = value < 0;
            let abs_val = value.unsigned_abs();
            fl = fs;
            let ft = 32_768 - LAPLACE_MINP * (2 * LAPLACE_NMIN) - fs;
            fs = (ft * (16_384 - decay)) >> 15;
            let mut i = 1u32;
            while fs > 0 && i < abs_val {
                fs *= 2;
                fl += fs + 2 * LAPLACE_MINP;
                fs = (fs * decay) >> 15;
                i += 1;
            }
            if fs == 0 {
                let s = if neg { -1i32 } else { 0i32 };
                let ndi_max = ((32_768 - fl) as i32 - s) >> 1;
                let di = ((abs_val - i) as i32).min(ndi_max - 1) as u32;
                fl += 2 * di + u32::from(!neg);
                fs = LAPLACE_MINP.min(32_768 - fl);
                let mag = (i + di) as i32;
                out = if neg { -mag } else { mag };
            } else {
                fs += LAPLACE_MINP;
                if !neg {
                    fl += fs;
                }
            }
        }
        self.encode_bin(fl, fl + fs, 15);
        out
    }

    fn tell(&self) -> i32 {
        self.nbits_total - ilog(self.rng) as i32
    }

    fn tell_frac(&self) -> u32 {
        let nbits = (self.nbits_total as u32) << BITRES;
        let mut l = ilog(self.rng);
        let mut r = self.rng >> (l - 16);
        for _ in 0..BITRES {
            r = (r * r) >> 15;
            let bit = r >> 16;
            l = (l << 1) | bit;
            r >>= bit;
        }
        nbits.wrapping_sub(l)
    }

    fn done(mut self) -> Vec<u8> {
        let mut l = EC_CODE_BITS - ilog(self.rng);
        let mut msk = (EC_CODE_TOP - 1) >> l;
        let mut end = self.val.wrapping_add(msk) & !msk;
        if u64::from(end | msk) >= u64::from(self.val) + u64::from(self.rng) {
            l += 1;
            msk >>= 1;
            end = self.val.wrapping_add(msk) & !msk;
        }
        let mut rem_l = l as i32;
        while rem_l > 0 {
            self.carry_out((end >> EC_CODE_SHIFT) as i32);
            end = (end << EC_SYM_BITS) & (EC_CODE_TOP - 1);
            rem_l -= EC_SYM_BITS as i32;
        }
        if self.rem >= 0 || self.ext > 0 {
            self.carry_out(0);
        }
        let mut window = self.end_window;
        let mut used = self.nend_bits;
        while used >= EC_SYM_BITS {
            self.error |= self.write_byte_at_end((window & EC_SYM_MAX) as u8);
            window >>= EC_SYM_BITS;
            used -= EC_SYM_BITS;
        }
        assert!(!self.error, "range encoder buffer overflow");
        let storage = self.buf.len();
        self.buf[self.offs..storage - self.end_offs].fill(0);
        if used > 0 {
            let ret = (-rem_l) as u32;
            assert!(
                self.end_offs < storage && (self.offs + self.end_offs < storage || ret >= used),
                "range encoder shared-byte overflow"
            );
            self.buf[storage - self.end_offs - 1] |= window as u8;
        }
        self.buf
    }
}

#[test]
fn toc_all_32_configs_and_metadata() {
    use OpusBandwidth::{Fullband, Mediumband, Narrowband, SuperWideband, Wideband};
    use OpusFrameSize::{Ms2_5, Ms5, Ms10, Ms20, Ms40, Ms60};
    use OpusMode::{Celt, Hybrid, Silk};

    assert_eq!(SAMPLE_RATE_HZ, 48_000);
    assert_eq!(MAX_FRAMES_PER_PACKET, 48);
    assert_eq!(MAX_PACKET_SAMPLES_48K, 5_760);
    assert_eq!(MAX_FRAME_BYTES, 1_275);

    let expected: [(OpusMode, OpusBandwidth, OpusFrameSize); 32] = [
        (Silk, Narrowband, Ms10),
        (Silk, Narrowband, Ms20),
        (Silk, Narrowband, Ms40),
        (Silk, Narrowband, Ms60),
        (Silk, Mediumband, Ms10),
        (Silk, Mediumband, Ms20),
        (Silk, Mediumband, Ms40),
        (Silk, Mediumband, Ms60),
        (Silk, Wideband, Ms10),
        (Silk, Wideband, Ms20),
        (Silk, Wideband, Ms40),
        (Silk, Wideband, Ms60),
        (Hybrid, SuperWideband, Ms10),
        (Hybrid, SuperWideband, Ms20),
        (Hybrid, Fullband, Ms10),
        (Hybrid, Fullband, Ms20),
        (Celt, Narrowband, Ms2_5),
        (Celt, Narrowband, Ms5),
        (Celt, Narrowband, Ms10),
        (Celt, Narrowband, Ms20),
        (Celt, Wideband, Ms2_5),
        (Celt, Wideband, Ms5),
        (Celt, Wideband, Ms10),
        (Celt, Wideband, Ms20),
        (Celt, SuperWideband, Ms2_5),
        (Celt, SuperWideband, Ms5),
        (Celt, SuperWideband, Ms10),
        (Celt, SuperWideband, Ms20),
        (Celt, Fullband, Ms2_5),
        (Celt, Fullband, Ms5),
        (Celt, Fullband, Ms10),
        (Celt, Fullband, Ms20),
    ];

    let packings = [
        FramePacking::Single,
        FramePacking::TwoEqual,
        FramePacking::TwoVariable,
        FramePacking::Arbitrary,
    ];
    for byte in 0u8..=255 {
        let toc = Toc::parse(byte);
        let cfg = byte >> 3;
        let (mode, bandwidth, frame_size) = expected[usize::from(cfg)];
        assert_eq!(toc.config, cfg);
        assert_eq!(toc.mode, mode);
        assert_eq!(toc.bandwidth, bandwidth);
        assert_eq!(toc.frame_size, frame_size);
        assert_eq!(toc.stereo, (byte & 0x04) != 0);
        assert_eq!(toc.channels(), if toc.stereo { 2 } else { 1 });
        assert_eq!(toc.packing, packings[usize::from(byte & 0x03)]);
        assert_eq!(toc.packing.code(), byte & 0x03);
        assert_eq!(toc.to_byte(), byte);
    }

    assert_eq!(Narrowband.audio_bandwidth_hz(), 4_000);
    assert_eq!(Mediumband.audio_bandwidth_hz(), 6_000);
    assert_eq!(Wideband.audio_bandwidth_hz(), 8_000);
    assert_eq!(SuperWideband.audio_bandwidth_hz(), 12_000);
    assert_eq!(Fullband.audio_bandwidth_hz(), 20_000);
    assert_eq!(Narrowband.effective_sample_rate_hz(), 8_000);
    assert_eq!(Mediumband.effective_sample_rate_hz(), 12_000);
    assert_eq!(Wideband.effective_sample_rate_hz(), 16_000);
    assert_eq!(SuperWideband.effective_sample_rate_hz(), 24_000);
    assert_eq!(Fullband.effective_sample_rate_hz(), 48_000);

    assert_eq!(Ms2_5.samples_48k(), 120);
    assert_eq!(Ms5.samples_48k(), 240);
    assert_eq!(Ms10.samples_48k(), 480);
    assert_eq!(Ms20.samples_48k(), 960);
    assert_eq!(Ms40.samples_48k(), 1_920);
    assert_eq!(Ms60.samples_48k(), 2_880);
    assert_eq!(Ms2_5.duration_us(), 2_500);
    assert_eq!(Ms5.duration_us(), 5_000);
    assert_eq!(Ms10.duration_us(), 10_000);
    assert_eq!(Ms20.duration_us(), 20_000);
    assert_eq!(Ms40.duration_us(), 40_000);
    assert_eq!(Ms60.duration_us(), 60_000);
    assert_eq!(Ms2_5.samples_at(8_000), 20);
    assert_eq!(Ms20.samples_at(16_000), 320);
    assert_eq!(Ms60.samples_at(48_000), 2_880);
}

#[test]
fn packet_codes_0_1_2_and_length_boundaries() {
    // Code 0: empty DTX frame, normal frame, and exact 1,275-byte frame.
    let toc0 = (31u8 << 3) | 0x04;
    let dtx_bytes = [toc0];
    let dtx = OpusPacket::parse(&dtx_bytes).unwrap();
    assert_eq!(dtx.toc, Toc::parse(toc0));
    assert_eq!(dtx.frame_count(), 1);
    assert_frames(&dtx, &[&[]]);
    assert_eq!(dtx.total_samples_48k(), 960);
    assert!(!dtx.is_vbr);
    assert!(!dtx.has_padding);
    assert!(dtx.padding.is_empty());

    let p0_bytes = [toc0, 1, 2, 3];
    let p0 = parse_packet(&p0_bytes).unwrap();
    assert_frames(&p0, &[&[1, 2, 3]]);

    let mut max0 = vec![0xABu8; 1 + MAX_FRAME_BYTES];
    max0[0] = toc0;
    assert_eq!(parse_packet(&max0).unwrap().frames()[0].len(), 1_275);
    max0.push(0);
    assert_eq!(parse_packet(&max0), Err(OpusError::FrameTooLarge));

    // Code 1: two equal frames (including DTX pair and odd-length rejection).
    let toc1 = (1u8 << 3) | 1;
    assert_frames(&parse_packet(&[toc1]).unwrap(), &[&[], &[]]);
    let p1_bytes = [toc1, 10, 20, 30, 40];
    let p1 = parse_packet(&p1_bytes).unwrap();
    assert_eq!(p1.frame_count(), 2);
    assert_eq!(p1.total_samples_48k(), 1_920);
    assert!(!p1.is_vbr);
    assert_frames(&p1, &[&[10, 20], &[30, 40]]);
    assert_eq!(
        parse_packet(&[toc1, 1, 2, 3]),
        Err(OpusError::InvalidFrameLength)
    );
    let mut max1 = vec![0u8; 1 + 2 * (MAX_FRAME_BYTES + 1)];
    max1[0] = toc1;
    assert_eq!(parse_packet(&max1), Err(OpusError::FrameTooLarge));

    // Code 2: 1-byte and 2-byte frame length encodings across boundaries.
    let toc2 = (14u8 << 3) | 2;
    assert_eq!(parse_packet(&[toc2]), Err(OpusError::TruncatedPacket));
    let p2_zero_bytes = [toc2, 0, 9, 8];
    let p2_zero = parse_packet(&p2_zero_bytes).unwrap();
    assert!(p2_zero.is_vbr);
    assert_frames(&p2_zero, &[&[], &[9, 8]]);

    for len in [251usize, 252, 255, 256, 1_275] {
        let mut raw = vec![toc2];
        if len < 252 {
            raw.push(len as u8);
        } else {
            let b0 = 252 + ((len - 252) % 4);
            let b1 = (len - b0) / 4;
            raw.push(b0 as u8);
            raw.push(b1 as u8);
        }
        raw.extend(core::iter::repeat_n(0x11u8, len));
        raw.extend_from_slice(&[0x22, 0x33]);
        let parsed = parse_packet(&raw).unwrap();
        assert_eq!(parsed.frames()[0].len(), len);
        assert_eq!(parsed.frames()[1], &[0x22u8, 0x33][..]);
    }
    assert_eq!(parse_packet(&[toc2, 252]), Err(OpusError::TruncatedPacket));
    assert_eq!(
        parse_packet(&[toc2, 4, 1, 2, 3]),
        Err(OpusError::TruncatedPacket)
    );
    let mut over2 = vec![toc2, 0];
    over2.resize(over2.len() + MAX_FRAME_BYTES + 1, 0);
    assert_eq!(parse_packet(&over2), Err(OpusError::FrameTooLarge));
}

#[test]
fn packet_code_3_cbr_vbr_padding_and_limits() {
    // 2.5 ms CELT (config 16): allows 48 frames (120 ms), rejects 0 and 49..=63.
    let toc3_2_5 = (16u8 << 3) | 3;
    assert_eq!(parse_packet(&[toc3_2_5]), Err(OpusError::TruncatedPacket));
    assert_eq!(
        parse_packet(&[toc3_2_5, 0]),
        Err(OpusError::InvalidFrameCount)
    );
    for bad in 49u8..=63 {
        assert_eq!(
            parse_packet(&[toc3_2_5, bad]),
            Err(OpusError::InvalidFrameCount)
        );
    }

    // 48 CBR frames of 2 bytes each.
    let mut cbr48 = vec![toc3_2_5, 48];
    cbr48.extend_from_slice(&[0x5A; 96]);
    let p48 = parse_packet(&cbr48).unwrap();
    assert_eq!(p48.frame_count(), 48);
    assert_eq!(p48.total_samples_48k(), 5_760);
    assert!(!p48.is_vbr);
    assert!(!p48.has_padding);
    assert!(p48.frames().iter().all(|&f| f == &[0x5Au8, 0x5A][..]));
    cbr48.push(0);
    assert_eq!(parse_packet(&cbr48), Err(OpusError::InvalidFrameLength));

    // Exact 120 ms limit per frame size (and +1 rejection).
    for (cfg, max_count) in [(16u8, 48u8), (17, 24), (18, 12), (19, 6), (2, 3), (3, 2)] {
        let toc = (cfg << 3) | 3;
        let ok_bytes = [toc, max_count];
        let ok = parse_packet(&ok_bytes).unwrap();
        assert_eq!(ok.total_samples_48k(), 5_760);
        if max_count < 48 {
            assert_eq!(
                parse_packet(&[toc, max_count + 1]),
                Err(OpusError::PacketTooLong)
            );
        }
    }

    // Padding indicator edge cases (RFC 6716 §3.2.5): [0], [254], [255, 0], [255, 1], [255, 255, 0].
    let toc3_20 = (31u8 << 3) | 3;
    let pad0_bytes = [toc3_20, 0x40 | 1, 0, 7, 8];
    let pad0 = parse_packet(&pad0_bytes).unwrap();
    assert!(pad0.has_padding);
    assert!(pad0.padding.is_empty());
    assert_frames(&pad0, &[&[7, 8]]);

    // 255, 0 => 2 indicator bytes + 254 trailing padding bytes (non-zero bytes allowed & preserved).
    let mut pad254 = vec![toc3_20, 0x40 | 1, 255, 0, 0xAA, 0xBB];
    pad254.extend(core::iter::repeat_n(0xCCu8, 254));
    let parsed_pad = parse_packet(&pad254).unwrap();
    assert_frames(&parsed_pad, &[&[0xAA, 0xBB]]);
    assert_eq!(parsed_pad.padding.len(), 254);

    // Truncated right before the terminating 0 byte (255 bytes after header, need 256).
    let mut pad_short = vec![toc3_20, 0x40 | 1, 255];
    pad_short.resize(pad_short.len() + 254, 0);
    assert_eq!(parse_packet(&pad_short), Err(OpusError::TruncatedPacket));
    assert_eq!(
        parse_packet(&[toc3_20, 0x40 | 1]),
        Err(OpusError::TruncatedPacket)
    );
    assert_eq!(
        parse_packet(&[toc3_20, 0x40 | 1, 255]),
        Err(OpusError::TruncatedPacket)
    );

    // Multi-continuation padding [255, 255, 1] => 509 trailing padding bytes + VBR frames.
    let mut vbr_pad = vec![toc3_20, 0xC0 | 3, 255, 255, 1, 252, 0, 0];
    vbr_pad.extend(core::iter::repeat_n(0x01u8, 252));
    vbr_pad.extend_from_slice(&[0x02, 0x03, 0x04]);
    vbr_pad.extend(core::iter::repeat_n(0x00u8, 509));
    let parsed_vp = parse_packet(&vbr_pad).unwrap();
    assert!(parsed_vp.is_vbr);
    assert!(parsed_vp.has_padding);
    assert_eq!(parsed_vp.padding.len(), 509);
    assert_eq!(parsed_vp.frames()[0].len(), 252);
    assert!(parsed_vp.frames()[1].is_empty());
    assert_eq!(parsed_vp.frames()[2], &[0x02u8, 0x03, 0x04][..]);

    // VBR with 1 frame (no length bytes) and oversized/truncated VBR/CBR frames.
    let vbr1_bytes = [toc3_20, 0x80 | 1, 9];
    let vbr1 = parse_packet(&vbr1_bytes).unwrap();
    assert_frames(&vbr1, &[&[9]]);
    assert_eq!(
        parse_packet(&[toc3_20, 0x80 | 2, 5, 1, 2]),
        Err(OpusError::TruncatedPacket)
    );
    let mut over_vbr = vec![toc3_20, 0x80 | 1];
    over_vbr.resize(over_vbr.len() + MAX_FRAME_BYTES + 1, 0);
    assert_eq!(parse_packet(&over_vbr), Err(OpusError::FrameTooLarge));
    let mut over_cbr = vec![toc3_20, 1];
    over_cbr.resize(over_cbr.len() + MAX_FRAME_BYTES + 1, 0);
    assert_eq!(parse_packet(&over_cbr), Err(OpusError::FrameTooLarge));

    // Empty packet and Error trait coverage across all variants.
    assert_eq!(parse_packet(&[]), Err(OpusError::EmptyPacket));
    for err in [
        OpusError::EmptyPacket,
        OpusError::TruncatedPacket,
        OpusError::InvalidFrameCount,
        OpusError::InvalidFrameLength,
        OpusError::FrameTooLarge,
        OpusError::PacketTooLong,
    ] {
        assert_std_error(&err);
        assert!(!format!("{err}").is_empty());
    }
}

#[test]
fn range_constants_and_initial_states() {
    assert_eq!(EC_SYM_BITS, 8);
    assert_eq!(EC_SYM_MAX, 255);
    assert_eq!(EC_CODE_BITS, 32);
    assert_eq!(EC_CODE_SHIFT, 23);
    assert_eq!(EC_CODE_TOP, 1 << 31);
    assert_eq!(EC_CODE_BOT, 1 << 23);
    assert_eq!(EC_CODE_EXTRA, 7);
    assert_eq!(EC_UINT_BITS, 8);
    assert_eq!(EC_WINDOW_SIZE, 32);
    assert_eq!(EC_MAX_RAW_BITS, 25);
    assert_eq!(BITRES, 3);
    assert_eq!(LAPLACE_LOG_MINP, 0);
    assert_eq!(LAPLACE_MINP, 1);
    assert_eq!(LAPLACE_NMIN, 16);

    let mut empty = RangeDecoder::new(&[]);
    assert_eq!(empty.storage(), 0);
    assert_eq!(empty.range(), EC_CODE_TOP);
    assert_eq!(empty.val(), EC_CODE_TOP - 1);
    assert!(!empty.error());
    assert_eq!(empty.tell(), 1);
    assert_eq!(empty.tell_frac(), 8);
    let cloned = empty.clone();
    assert!(!format!("{cloned:?}").is_empty());

    // Virtual trailing zeros on empty and 1-byte truncated inputs.
    assert_eq!(empty.dec_bit_logp(1), 0);
    assert_eq!(empty.dec_bit_logp(1), 0);
    assert_eq!(empty.dec_bits(16), 0);
    assert_eq!(empty.dec_uint(100), 0);
    assert_eq!(empty.dec_uint(1), 0);
    assert_eq!(empty.dec_uint(0), 0);
    assert_eq!(empty.dec_bits(0), 0);
    assert_eq!(empty.tell(), 26);

    let mut short = RangeDecoder::new(&[0x80]);
    assert_eq!(short.val(), 0x3FFF_FFFF);
    assert_eq!(short.dec_bit_logp(1), 1);
    assert_eq!(short.dec_bit_logp(1), 0);
    assert_eq!(short.dec_bits(8), 0x80);
    assert_eq!(short.dec_bits(8), 0);

    let ones = RangeDecoder::new(&[0xFF, 0xFF, 0xFF, 0xFE]);
    assert_eq!(ones.storage(), 4);
    assert_eq!(ones.range(), EC_CODE_TOP);
    assert_eq!(ones.val(), 0);
    assert_eq!(ones.tell(), 1);
    assert_eq!(ones.tell_frac(), 8);

    // Known reference vector: bit_logp(1, 1), bit_logp(0, 2), bit_logp(1, 4), bits(0b10110, 5).
    let mut dec = RangeDecoder::new(&[220, 0, 0, 22]);
    assert_eq!(dec.dec_bit_logp(1), 1);
    assert_eq!(dec.dec_bit_logp(2), 0);
    assert_eq!(dec.dec_bit_logp(4), 1);
    assert_eq!(dec.dec_bits(5), 0b10110);
    assert_eq!(dec.tell(), 12);
    assert_eq!(dec.tell_frac(), 92);

    // Out-of-range dec_uint tail sets error flag and clamps to ft - 1.
    let mut bad_u = RangeDecoder::new(&[255, 0, 0, 1]);
    assert_eq!(bad_u.dec_uint(257), 256);
    assert!(bad_u.error());

    // Direct decode_bin + update exercise.
    let mut enc = RangeEncoder::new(8);
    enc.encode_bin(3, 5, 4);
    let bytes = enc.done();
    let mut dbin = RangeDecoder::new(&bytes);
    let sym = dbin.decode_bin(4);
    assert!(sym >= 3 && sym < 5);
    dbin.update(3, 5, 16);
}

#[test]
fn range_mixed_round_trip_and_tell_frac_parity() {
    enum Op {
        BitLogp(u32, u32),
        Icdf(usize, usize),
        Uint(u32, u32),
        Bits(u32, u32),
        Laplace(u32, u32, i32),
        Raw(u32, u32, u32),
    }

    let tables: &[(u32, &[u8])] = &[
        (8, &[0]),
        (8, &[128, 0]),
        (8, &[255, 0]),
        (8, &[1, 0]),
        (8, &[200, 150, 90, 30, 5, 0]),
        (4, &[11, 6, 2, 0]),
        (7, &[96, 64, 32, 16, 8, 4, 2, 1, 0]),
        (1, &[1, 0]),
    ];
    let special_fts = [
        1u32,
        2,
        3,
        255,
        256,
        257,
        513,
        65_535,
        65_536,
        1 << 20,
        u32::MAX - 1,
        u32::MAX,
    ];

    let mut prng = XorShift32(0x1234_5678);
    let mut enc = RangeEncoder::new(32_768);
    let mut ops = Vec::with_capacity(5_000);
    for _ in 0..5_000 {
        let op = match prng.next_u32() % 6 {
            0 => {
                let logp = (prng.next_u32() % 15) + 1;
                let bit = prng.next_u32() & 1;
                enc.bit_logp(bit, logp);
                Op::BitLogp(logp, bit)
            }
            1 => {
                let idx = (prng.next_u32() as usize) % tables.len();
                let (ftb, tbl) = tables[idx];
                let sym = (prng.next_u32() as usize) % tbl.len();
                enc.icdf(sym, tbl, ftb);
                Op::Icdf(idx, sym)
            }
            2 => {
                let ft = if (prng.next_u32() & 1) != 0 {
                    special_fts[(prng.next_u32() as usize) % special_fts.len()]
                } else {
                    (prng.next_u32() % 1_000_000) + 1
                };
                let val = prng.next_u32() % ft;
                enc.uint(val, ft);
                Op::Uint(ft, val)
            }
            3 => {
                let n = prng.next_u32() % 33;
                let mask = if n == 32 { u32::MAX } else { (1u32 << n) - 1 };
                let val = prng.next_u32() & mask;
                enc.bits(val, n);
                Op::Bits(n, val)
            }
            4 => {
                let fs0 = (prng.next_u32() % (32_768 - 33)) + 1;
                let decay = prng.next_u32() % 11_457;
                let raw = (prng.next_u32() % 401) as i32 - 200;
                let expected = enc.laplace(raw, fs0, decay);
                Op::Laplace(fs0, decay, expected)
            }
            _ => {
                let ft = (prng.next_u32() % 5_000) + 2;
                let fl = prng.next_u32() % ft;
                let fh = fl + 1 + (prng.next_u32() % (ft - fl));
                enc.encode(fl, fh, ft);
                Op::Raw(fl, fh, ft)
            }
        };
        ops.push((op, enc.tell(), enc.tell_frac()));
    }

    let bytes = enc.done();
    let mut dec = RangeDecoder::new(&bytes);
    for (op, exp_tell, exp_tell_frac) in ops {
        match op {
            Op::BitLogp(logp, bit) => assert_eq!(dec.dec_bit_logp(logp), bit),
            Op::Icdf(idx, sym) => {
                let (ftb, tbl) = tables[idx];
                assert_eq!(dec.dec_icdf(tbl, ftb), sym);
            }
            Op::Uint(ft, val) => assert_eq!(dec.dec_uint(ft), val),
            Op::Bits(n, val) => assert_eq!(dec.dec_bits(n), val),
            Op::Laplace(fs0, decay, expected) => assert_eq!(dec.dec_laplace(fs0, decay), expected),
            Op::Raw(fl, fh, ft) => {
                let s = dec.decode(ft);
                assert!(s >= fl && s < fh);
                dec.update(fl, fh, ft);
            }
        }
        assert_eq!(dec.tell(), exp_tell);
        assert_eq!(dec.tell_frac(), exp_tell_frac);
    }
    assert!(!dec.error());
}

#[test]
fn range_laplace_grid_and_tight_shared_byte_packing() {
    let vals = [
        -20_000, -500, -17, -16, -2, -1, 0, 1, 2, 16, 17, 500, 20_000,
    ];
    for fs0 in [1u32, 16, 1_024, 16_384, 32_700, 32_735, 32_736] {
        for decay in [0u32, 1, 100, 4_096, 8_192, 11_456] {
            let mut enc = RangeEncoder::new(4_096);
            let expected: Vec<i32> = vals.iter().map(|&v| enc.laplace(v, fs0, decay)).collect();
            let bytes = enc.done();
            let mut dec = RangeDecoder::new(&bytes);
            for exp in expected {
                assert_eq!(dec.dec_laplace(fs0, decay), exp);
            }
        }
    }

    // Tightly packed buffers where range-coded and raw trailing bits share the final byte.
    let mut prng = XorShift32(0xDEAD_BEEF);
    for _ in 0..200 {
        let mut measure = RangeEncoder::new(64);
        let nb = (prng.next_u32() % 5) + 1;
        let mut seq = Vec::new();
        for _ in 0..nb {
            let b = prng.next_u32() & 1;
            measure.bit_logp(b, 1);
            seq.push(b);
        }
        let nr = (prng.next_u32() % 13) + 1;
        let rv = prng.next_u32() & ((1u32 << nr) - 1);
        measure.bits(rv, nr);
        let need_bytes = (measure.tell() as usize).div_ceil(8);

        let mut tight = RangeEncoder::new(need_bytes);
        for &b in &seq {
            tight.bit_logp(b, 1);
        }
        tight.bits(rv, nr);
        let bytes = tight.done();
        let mut dec = RangeDecoder::new(&bytes);
        for &b in &seq {
            assert_eq!(dec.dec_bit_logp(1), b);
        }
        assert_eq!(dec.dec_bits(nr), rv);
    }

    // Long carry-propagation run (all-1 bits with logp=1 followed by a 0 bit).
    let mut carry_enc = RangeEncoder::new(64);
    for _ in 0..120 {
        carry_enc.bit_logp(1, 1);
    }
    carry_enc.bit_logp(0, 1);
    carry_enc.bits(0x01AB_CD05, 25);
    carry_enc.bits(0xA55A_3C91, 32);
    let carry_bytes = carry_enc.done();
    let mut carry_dec = RangeDecoder::new(&carry_bytes);
    for _ in 0..120 {
        assert_eq!(carry_dec.dec_bit_logp(1), 1);
    }
    assert_eq!(carry_dec.dec_bit_logp(1), 0);
    assert_eq!(carry_dec.dec_bits(25), 0x01AB_CD05);
    assert_eq!(carry_dec.dec_bits(32), 0xA55A_3C91);
}

#[test]
fn range_decoder_guards_invalid_frequencies_shifts_and_degenerate_icdfs() {
    let mut d = RangeDecoder::new(&[0xFF; 8]);
    assert_eq!(d.decode(0), 0);
    assert!(d.error());
    assert!(d.range() >= 1);

    let mut d = RangeDecoder::new(&[0xFF; 8]);
    let sym = d.decode(u32::MAX);
    assert!(sym < u32::MAX);
    assert!(d.error());
    assert!(d.range() >= 1);

    let mut d = RangeDecoder::new(&[0xFF; 8]);
    assert_eq!(d.decode_bin(0), 0);
    assert!(!d.error());
    assert!(d.range() >= 1);

    for bits in [32u32, u32::MAX] {
        let mut d = RangeDecoder::new(&[0xFF; 8]);
        assert_eq!(d.decode_bin(bits), 0);
        assert!(d.error());
    }
    let mut d = RangeDecoder::new(&[0xFF; 8]);
    let _ = d.dec_bit_logp(1);
    assert_eq!(d.range(), 1u32 << 30);
    assert!(!d.error());
    let sym = d.decode_bin(31);
    assert!(sym < (1u32 << 31));
    assert!(d.error());
    assert!(d.range() >= 1);

    for logp in [0u32, 32, u32::MAX] {
        let mut d = RangeDecoder::new(&[0xFF; 8]);
        assert_eq!(d.dec_bit_logp(logp), 0);
        assert!(d.error());
        assert!(d.range() >= 1);
    }

    let mut d = RangeDecoder::new(&[0xFF; 8]);
    assert_eq!(d.dec_icdf(&[], 8), 0);
    assert!(d.error());
    assert!(d.range() >= 1);

    let mut d = RangeDecoder::new(&[0xFF; 8]);
    assert_eq!(d.dec_icdf(&[0], 32), 0);
    assert!(d.error());
    assert!(d.range() >= 1);

    for bad in [&[100u8, 100][..], &[10u8, 20][..]] {
        let mut d = RangeDecoder::new(&[0xFF; 8]);
        let _ = d.dec_icdf(bad, 8);
        assert!(d.error());
        assert!(d.range() >= 1);
    }
}
