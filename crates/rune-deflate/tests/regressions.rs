//! Regression tests covering block/member limit configuration, sync-flush streaming,
//! transient reader error recovery, fallible capacity clamping, and zlib CINFO window enforcement.

use rune_deflate::{
    DeflateError, GzipLimits, InflateLimits, InflateScratch, compress_gzip, compress_raw,
    decompress_gzip, decompress_gzip_with_limits, decompress_raw, decompress_zlib,
    inflate_raw_stream_with_limits,
};

struct BitPacker {
    out: Vec<u8>,
    buf: u64,
    len: u32,
}

impl BitPacker {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            buf: 0,
            len: 0,
        }
    }

    fn push(&mut self, val: u32, n: u32) {
        self.buf |= u64::from(val) << self.len;
        self.len += n;
        while self.len >= 8 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.len -= 8;
        }
    }

    fn push_msb(&mut self, val: u32, n: u32) {
        self.push(val.reverse_bits() >> (32 - n), n);
    }

    fn align_byte(&mut self) {
        while self.len >= 8 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.len -= 8;
        }
        if self.len > 0 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf = 0;
            self.len = 0;
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        self.align_byte();
        self.out.extend_from_slice(bytes);
    }

    fn finish(mut self) -> Vec<u8> {
        self.align_byte();
        self.out
    }
}

#[test]
fn deflate_allows_many_non_consecutive_empty_blocks_and_many_stored_blocks() {
    // 1. 80 sync-flushed single-byte stored blocks interleaved with 80 empty stored blocks.
    // Because each non-empty block resets the consecutive empty-block counter, all 80 decode cleanly.
    let mut synced = Vec::new();
    let mut expected = Vec::new();
    for i in 0u8..80 {
        synced.extend_from_slice(&[0x00, 0x01, 0x00, 0xfe, 0xff, i]);
        synced.extend_from_slice(&[0x00, 0x00, 0x00, 0xff, 0xff]); // sync flush
        expected.push(i);
    }
    synced.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]); // final empty block
    assert_eq!(decompress_raw(&synced).unwrap(), expected);

    // Opt-in `max_total_empty_blocks` rejects the same 81 non-consecutive empty blocks.
    let mut out = Vec::new();
    let mut scratch = InflateScratch::new();
    let capped_empty = InflateLimits {
        max_total_empty_blocks: Some(64),
        ..InflateLimits::new(expected.len())
    };
    assert_eq!(
        inflate_raw_stream_with_limits(&synced, 0, &mut out, capped_empty, &mut scratch),
        Err(DeflateError::TooManyBlocks)
    );

    // 2. 4,200 one-byte stored blocks decode cleanly with default `max_blocks: None`.
    let count = 4_200usize;
    let mut many = Vec::with_capacity(count * 6);
    let mut many_expected = Vec::with_capacity(count);
    for i in 0..count {
        let bfinal = u8::from(i + 1 == count);
        let byte = (i & 0xff) as u8;
        many.extend_from_slice(&[bfinal, 0x01, 0x00, 0xfe, 0xff, byte]);
        many_expected.push(byte);
    }
    assert_eq!(decompress_raw(&many).unwrap(), many_expected);

    // 3. Opt-in `max_blocks` cap rejects streams exceeding the configured count.
    let mut out = Vec::new();
    let mut scratch = InflateScratch::new();
    let strict = InflateLimits {
        max_blocks: Some(4_096),
        ..InflateLimits::new(many_expected.len())
    };
    assert_eq!(
        inflate_raw_stream_with_limits(&many, 0, &mut out, strict, &mut scratch),
        Err(DeflateError::TooManyBlocks)
    );

    // 4. Opt-in `max_consecutive_empty_blocks: None` permits >64 consecutive empty blocks.
    let mut empty_run = Vec::new();
    for _ in 0..70 {
        empty_run.extend_from_slice(&[0x00, 0x00, 0x00, 0xff, 0xff]);
    }
    empty_run.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
    assert_eq!(decompress_raw(&empty_run), Err(DeflateError::TooManyBlocks));
    out.clear();
    let permissive = InflateLimits {
        max_consecutive_empty_blocks: None,
        ..InflateLimits::new(64)
    };
    assert_eq!(
        inflate_raw_stream_with_limits(&empty_run, 0, &mut out, permissive, &mut scratch),
        Ok(empty_run.len())
    );
    assert!(out.is_empty());
}

#[test]
fn gzip_allows_non_consecutive_empty_members_and_4097_members_by_default() {
    let empty_m = compress_gzip(b"", 1);
    let one_m = compress_gzip(b"x", 1);

    // 1. 70 empty members separated by non-empty members reset the consecutive counter.
    let mut interleaved = Vec::new();
    for _ in 0..70 {
        interleaved.extend_from_slice(&one_m);
        interleaved.extend_from_slice(&empty_m);
    }
    assert_eq!(decompress_gzip(&interleaved).unwrap(), vec![b'x'; 70]);

    // 2. 4,097 concatenated non-empty members decode cleanly when `max_members` is `None`.
    let count = 4_097usize;
    let mut many = Vec::with_capacity(one_m.len() * count);
    for _ in 0..count {
        many.extend_from_slice(&one_m);
    }
    assert_eq!(decompress_gzip(&many).unwrap(), vec![b'x'; count]);

    // 3. Opt-in `max_members` rejects 4,097 members when capped at 4,096.
    let mut out = Vec::new();
    let mut scratch = InflateScratch::new();
    let strict = GzipLimits {
        max_members: Some(4_096),
        ..GzipLimits::new(count)
    };
    assert_eq!(
        decompress_gzip_with_limits(&many, &mut out, strict, &mut scratch),
        Err(DeflateError::TooManyBlocks)
    );

    // 4. Opt-in `max_consecutive_empty_members: None` permits >64 consecutive empty members.
    let mut empty_flood = Vec::new();
    for _ in 0..70 {
        empty_flood.extend_from_slice(&empty_m);
    }
    assert_eq!(
        decompress_gzip(&empty_flood),
        Err(DeflateError::TooManyBlocks)
    );
    out.clear();
    let permissive = GzipLimits {
        max_consecutive_empty_members: None,
        ..GzipLimits::new(64)
    };
    assert_eq!(
        decompress_gzip_with_limits(&empty_flood, &mut out, permissive, &mut scratch),
        Ok(empty_flood.len())
    );
    assert!(out.is_empty());
}

#[test]
fn zlib_enforces_cinfo_window_size() {
    fn wrap_zlib_cinfo(cinfo: u8, raw: &[u8], payload: &[u8]) -> Vec<u8> {
        let cmf = (cinfo << 4) | 8;
        let rem = (u16::from(cmf) << 8) % 31;
        let flg = if rem == 0 { 0 } else { (31 - rem) as u8 };
        let mut out = vec![cmf, flg];
        out.extend_from_slice(raw);
        out.extend_from_slice(&rune_deflate::adler32(payload).to_be_bytes());
        out
    }

    // Build a raw DEFLATE stream containing 257 distinct/known prefix bytes followed by a
    // fixed-Huffman match of length 3 at distance `dist` (256 vs 257).
    let build_raw_with_dist = |dist: usize| -> (Vec<u8>, Vec<u8>) {
        let mut payload: Vec<u8> = (0..257).map(|i| (i as u8).wrapping_mul(13)).collect();
        let mut p = BitPacker::new();
        // Block 1: non-final stored block emitting the 257-byte prefix.
        p.push(0, 1);
        p.push(0, 2);
        let n = payload.len() as u16;
        p.push_bytes(&n.to_le_bytes());
        p.push_bytes(&(!n).to_le_bytes());
        p.push_bytes(&payload);
        // Block 2: final fixed-Huffman block emitting length=3 (sym 257 -> 7-bit 0000001) at `dist`.
        p.push(1, 1);
        p.push(1, 2);
        p.push_msb(0b000_0001, 7);
        if dist == 256 {
            // Distance code 15: base 193, 6 extra bits -> 256 - 193 = 63.
            p.push_msb(15, 5);
            p.push(63, 6);
        } else {
            assert_eq!(dist, 257);
            // Distance code 16: base 257, 7 extra bits -> 0.
            p.push_msb(16, 5);
            p.push(0, 7);
        }
        p.push_msb(0, 7); // EOB
        let start = payload.len() - dist;
        for i in 0..3 {
            let b = payload[start + i];
            payload.push(b);
        }
        (p.finish(), payload)
    };

    let (raw_256, pay_256) = build_raw_with_dist(256);
    let (raw_257, pay_257) = build_raw_with_dist(257);

    // CINFO = 0 advertises a 256-byte window: dist=256 passes, dist=257 is rejected.
    let z0_ok = wrap_zlib_cinfo(0, &raw_256, &pay_256);
    let z0_bad = wrap_zlib_cinfo(0, &raw_257, &pay_257);
    assert_eq!(decompress_zlib(&z0_ok).unwrap(), pay_256);
    assert_eq!(decompress_zlib(&z0_bad), Err(DeflateError::InvalidDistance));

    // CINFO = 1 advertises a 512-byte window: dist=257 passes.
    let z1_ok = wrap_zlib_cinfo(1, &raw_257, &pay_257);
    assert_eq!(decompress_zlib(&z1_ok).unwrap(), pay_257);
}

#[test]
fn output_limit_clamped_near_isize_max_does_not_panic() {
    let sample = compress_raw(b"hello fallible reserve", 6);
    assert_eq!(
        rune_deflate::decompress_raw_limit(&sample, usize::MAX).unwrap(),
        b"hello fallible reserve"
    );
    // Exact limit matches without overshooting reservation past max_output_bytes.
    let mut out = Vec::new();
    let mut scratch = InflateScratch::new();
    let limits = InflateLimits::new(22);
    inflate_raw_stream_with_limits(&sample, 0, &mut out, limits, &mut scratch).unwrap();
    assert_eq!(out, b"hello fallible reserve");
    assert_eq!(out.capacity(), 22);
}

#[cfg(feature = "std")]
#[test]
fn encoder_flush_emits_sync_flush_before_finish() {
    use rune_deflate::{Encoder, Format};
    use std::cell::RefCell;
    use std::io::{self, Write};
    use std::rc::Rc;

    #[derive(Clone, Default)]
    struct SharedBuf {
        bytes: Rc<RefCell<Vec<u8>>>,
        flushes: Rc<RefCell<usize>>,
    }

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.bytes.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            *self.flushes.borrow_mut() += 1;
            Ok(())
        }
    }

    for level in [0u8, 1, 6, 9] {
        for fmt in [Format::Raw, Format::Zlib, Format::Gzip] {
            let sink = SharedBuf::default();
            let mut enc = Encoder::new(sink.clone(), fmt, level);

            enc.write_all(b"first flushed chunk! ").unwrap();
            assert_eq!(sink.bytes.borrow().len(), 0);

            enc.flush().unwrap();
            let after_first = sink.bytes.borrow().clone();
            assert!(
                !after_first.is_empty(),
                "flush produced no bytes (fmt={fmt:?}, level={level})"
            );
            assert!(
                after_first.ends_with(&[0x00, 0x00, 0xff, 0xff]),
                "missing RFC 1951 sync-flush marker (fmt={fmt:?}, level={level})"
            );
            assert_eq!(*sink.flushes.borrow(), 1);

            // Redundant flush with empty buffer does not emit extra sync-flush bytes.
            enc.flush().unwrap();
            assert_eq!(sink.bytes.borrow().len(), after_first.len());

            // 70 repeated flush cycles verify consecutive-empty-block counter resets cleanly.
            let mut expected = b"first flushed chunk! ".to_vec();
            for i in 0u8..70 {
                let piece = [b'A' + (i % 26); 12];
                enc.write_all(&piece).unwrap();
                enc.flush().unwrap();
                expected.extend_from_slice(&piece);
            }

            let finished_sink = enc.finish().unwrap();
            let wire = finished_sink.bytes.borrow().clone();
            assert!(wire.len() > after_first.len());

            let decoded = match fmt {
                Format::Raw => decompress_raw(&wire).unwrap(),
                Format::Zlib => decompress_zlib(&wire).unwrap(),
                Format::Gzip => decompress_gzip(&wire).unwrap(),
            };
            assert_eq!(decoded, expected, "fmt={fmt:?}, level={level}");
        }
    }
}

#[cfg(feature = "std")]
#[test]
fn decoder_recovers_from_would_block_and_interrupted() {
    use rune_deflate::{Decoder, Format, compress_zlib};
    use std::io::{self, Read};

    struct FlakyReader {
        data: Vec<u8>,
        pos: usize,
        step: usize,
        yields: usize,
    }

    impl Read for FlakyReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.step += 1;
            if self.step == 1 || self.step == 3 || (self.pos == self.data.len() && self.yields < 3) {
                self.yields += 1;
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "try later"));
            }
            if self.step == 4 {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "EINTR"));
            }
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            let take = buf.len().min(7).min(self.data.len() - self.pos);
            buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
            self.pos += take;
            Ok(take)
        }
    }

    let payload = b"transient io recovery across wouldblock and eintr!".repeat(20);
    let wires = [
        (Format::Raw, compress_raw(&payload, 6)),
        (Format::Zlib, compress_zlib(&payload, 6)),
        (Format::Gzip, compress_gzip(&payload, 6)),
    ];

    for (fmt, wire) in wires {
        let reader = FlakyReader {
            data: wire,
            pos: 0,
            step: 0,
            yields: 0,
        };
        let mut dec = Decoder::with_limit(reader, fmt, payload.len());
        let mut out = Vec::new();
        let mut scratch = [0u8; 31];
        let mut would_blocks = 0usize;
        loop {
            match dec.read(&mut scratch) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&scratch[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    would_blocks += 1;
                    assert!(would_blocks < 16, "stuck in WouldBlock loop");
                }
                Err(e) => panic!("unexpected error for {fmt:?}: {e}"),
            }
        }
        assert!(would_blocks >= 2, "expected WouldBlock retries for {fmt:?}");
        assert_eq!(out, payload, "mismatch for {fmt:?}");
    }
}

#[test]
fn zlib_inflater_streams_one_byte_at_a_time_and_checks_trailer_and_limits() {
    use rune_deflate::{DeflateError, ZlibInflater, compress_zlib};

    let mut payload = Vec::with_capacity(80_000);
    for i in 0..80_000u32 {
        payload.push(if i % 17 < 10 { (i / 17) as u8 } else { (i.wrapping_mul(31) >> 3) as u8 });
    }
    for level in [0u8, 1, 6, 9] {
        let compressed = compress_zlib(&payload, level);
        let mut inf = ZlibInflater::new_with_limit(payload.len() as u64);
        let mut out = Vec::with_capacity(payload.len());
        let mut idx = 0usize;
        let mut byte = [0u8; 1];
        while !inf.is_done() {
            let chunk = if idx < compressed.len() { &compressed[idx..idx + 1] } else { &[] };
            let p = inf.decompress(chunk, &mut byte).unwrap();
            idx += p.consumed;
            out.extend_from_slice(&byte[..p.written]);
            if !p.done && p.consumed == 0 && p.written == 0 {
                panic!("stalled at level {level}, idx {idx}/{}", compressed.len());
            }
        }
        assert_eq!(out, payload, "level {level} mismatch");
        assert_eq!(idx, compressed.len());
        assert_eq!(inf.buffered_input(), 0);
        assert_eq!(inf.total_out(), payload.len() as u64);
    }

    // Bad Adler-32 fails.
    let mut bad = compress_zlib(b"hello streaming zlib world!", 6);
    *bad.last_mut().unwrap() ^= 0xff;
    let mut inf = ZlibInflater::new();
    let mut out = vec![0u8; 64];
    let p = inf.decompress(&bad, &mut out);
    assert_eq!(p, Err(DeflateError::ChecksumMismatch));

    // Output limit is enforced before emitting past the cap.
    let z = compress_zlib(&[b'A'; 4096], 6);
    let mut inf = ZlibInflater::new_with_limit(100);
    let mut buf = [0u8; 256];
    let err = inf.decompress(&z, &mut buf).unwrap_err();
    assert!(matches!(err, DeflateError::OutputLimitExceeded { .. }), "got {err:?}");

    // Trailing byte after trailer is reported via remaining input or buffered_input.
    let mut with_tail = compress_zlib(b"abc", 6);
    with_tail.push(0x42);
    let mut inf = ZlibInflater::new();
    let mut buf = [0u8; 3];
    let p = inf.decompress(&with_tail, &mut buf).unwrap();
    assert_eq!(p.written, 3);
    assert!(p.done);
    assert_eq!((with_tail.len() - p.consumed) + inf.buffered_input(), 1);
}

#[test]
fn gzip_limits_enforce_cumulative_empty_members_and_per_member_inflate_limits() {
    use rune_deflate::{crc32, decompress_gzip_stream_with_limits};

    let empty_member = compress_gzip(b"", 0);
    let one_byte_member = compress_gzip(b"x", 0);

    let build_interleaved = |empties: usize| -> Vec<u8> {
        let mut s = Vec::new();
        for _ in 0..empties {
            s.extend_from_slice(&empty_member);
            s.extend_from_slice(&one_byte_member);
        }
        s
    };

    // 64 interleaved empty members succeed; 65 fail when `max_total_empty_members == Some(64)`.
    let ok64 = build_interleaved(64);
    let bad65 = build_interleaved(65);
    let mut scratch = InflateScratch::new();
    let lim = GzipLimits { max_total_empty_members: Some(64), ..GzipLimits::new(1024) };
    let mut out = Vec::new();
    decompress_gzip_stream_with_limits(&ok64, 0, &mut out, lim, &mut scratch).unwrap();
    assert_eq!(out.len(), 64);
    out.clear();
    assert_eq!(
        decompress_gzip_stream_with_limits(&bad65, 0, &mut out, lim, &mut scratch),
        Err(DeflateError::TooManyBlocks)
    );
    // Default GzipLimits leaves `max_total_empty_members: None` and still decodes 65.
    out.clear();
    decompress_gzip_stream_with_limits(&bad65, 0, &mut out, GzipLimits::new(1024), &mut scratch)
        .unwrap();
    assert_eq!(out.len(), 65);

    // Per-member InflateLimits enforces cumulative empty DEFLATE blocks and total blocks.
    let mut raw = Vec::new();
    let mut payload = Vec::new();
    for i in 0..65u8 {
        raw.extend_from_slice(&[0x00, 0x01, 0x00, 0xfe, 0xff, i]);
        payload.push(i);
        raw.extend_from_slice(&[0x00, 0x00, 0x00, 0xff, 0xff]);
    }
    raw.extend_from_slice(&[0x01, 0x01, 0x00, 0xfe, 0xff, 0x7f]);
    payload.push(0x7f);
    let mut gz = vec![0x1f, 0x8b, 0x08, 0, 0, 0, 0, 0, 0, 0xff];
    gz.extend_from_slice(&raw);
    gz.extend_from_slice(&crc32(&payload).to_le_bytes());
    gz.extend_from_slice(&(payload.len() as u32).to_le_bytes());

    let mut ml = InflateLimits::new(1024);
    ml.max_total_empty_blocks = Some(64);
    let lim_empty_blk = GzipLimits { member_inflate_limits: Some(ml), ..GzipLimits::new(1024) };
    out.clear();
    assert_eq!(
        decompress_gzip_stream_with_limits(&gz, 0, &mut out, lim_empty_blk, &mut scratch),
        Err(DeflateError::TooManyBlocks)
    );

    let mut ml_blocks = InflateLimits::new(1024);
    ml_blocks.max_blocks = Some(100);
    let lim_blocks = GzipLimits { member_inflate_limits: Some(ml_blocks), ..GzipLimits::new(1024) };
    out.clear();
    assert_eq!(
        decompress_gzip_stream_with_limits(&gz, 0, &mut out, lim_blocks, &mut scratch),
        Err(DeflateError::TooManyBlocks)
    );
}

#[test]
fn gzip_member_inflate_limits_apply_per_member_and_respect_existing_prefix() {
    let m1 = compress_gzip(b"abcd", 6);
    let m2 = compress_gzip(b"efgh", 6);
    let m3 = compress_gzip(b"ijkl", 6);
    let mut two = Vec::new();
    two.extend_from_slice(&m1);
    two.extend_from_slice(&m2);

    let mut scratch = InflateScratch::new();
    let limits = GzipLimits {
        member_inflate_limits: Some(InflateLimits::new(4)),
        ..GzipLimits::new(10)
    };

    // Each 4-byte member fits within the per-member cap, and 2-byte prefix + 8 decoded == 10.
    let mut out = b"!!".to_vec();
    let consumed = decompress_gzip_with_limits(&two, &mut out, limits, &mut scratch).unwrap();
    assert_eq!(consumed, two.len());
    assert_eq!(&out, b"!!abcdefgh");

    // A single 5-byte member exceeds the per-member cap of 4 despite fitting under 10 cumulative.
    let big = compress_gzip(b"abcde", 6);
    let mut out = Vec::new();
    assert!(matches!(
        decompress_gzip_with_limits(&big, &mut out, limits, &mut scratch),
        Err(DeflateError::OutputLimitExceeded { .. })
    ));

    // A 3-byte prefix + two 4-byte members (11 bytes) hits the cumulative cap of 10.
    let mut out = b"pre".to_vec();
    assert!(matches!(
        decompress_gzip_with_limits(&two, &mut out, limits, &mut scratch),
        Err(DeflateError::OutputLimitExceeded { .. })
    ));
    assert!(out.len() <= 10);

    // Three 4-byte members with an empty prefix (12 bytes) also hit the cumulative cap of 10.
    let mut three = two;
    three.extend_from_slice(&m3);
    let mut out = Vec::new();
    assert!(matches!(
        decompress_gzip_with_limits(&three, &mut out, limits, &mut scratch),
        Err(DeflateError::OutputLimitExceeded { .. })
    ));
    assert!(out.len() <= 10);

    // Pre-existing prefix already exceeding cumulative `max_output_bytes` fails immediately.
    let empty = compress_gzip(b"", 0);
    let mut out = vec![0u8; 11];
    assert_eq!(
        decompress_gzip_with_limits(&empty, &mut out, limits, &mut scratch),
        Err(DeflateError::OutputLimitExceeded { needed: Some(11) })
    );
}

#[test]
fn zlib_inflater_latches_terminal_error() {
    use rune_deflate::{ZlibInflater, compress_zlib};

    let valid = compress_zlib(b"hello", 6);
    let mut inf = ZlibInflater::new();
    let mut out = [0u8; 16];
    assert_eq!(inf.decompress(&[0x00, 0x00], &mut out), Err(DeflateError::InvalidHeader));
    assert!(!inf.is_done());
    assert_eq!(inf.decompress(&valid, &mut out), Err(DeflateError::InvalidHeader));
    assert_eq!(inf.decompress(&[], &mut []), Err(DeflateError::InvalidHeader));

    let mut bad_crc = compress_zlib(b"latch checksum", 6);
    *bad_crc.last_mut().unwrap() ^= 0x01;
    let mut inf = ZlibInflater::new();
    let mut out = [0u8; 32];
    assert_eq!(inf.decompress(&bad_crc, &mut out), Err(DeflateError::ChecksumMismatch));
    assert!(!inf.is_done());
    assert_eq!(inf.decompress(&[], &mut out), Err(DeflateError::ChecksumMismatch));

    let big = compress_zlib(&[b'Z'; 256], 6);
    let mut inf = ZlibInflater::new_with_limit(8);
    let err = inf.decompress(&big, &mut out).unwrap_err();
    assert!(matches!(err, DeflateError::OutputLimitExceeded { .. }), "got {err:?}");
    assert_eq!(inf.decompress(&[], &mut out), Err(err));
}

#[cfg(feature = "std")]
#[test]
fn streaming_decoder_bounds_endless_input_rejects_raw_tail_and_latches_errors() {
    use rune_deflate::{Decoder, Format, compress_zlib, crc32};
    use std::io::{self, Cursor, Read};

    struct CountedRepeat {
        byte: u8,
        reads: usize,
        max_reads: usize,
    }

    impl Read for CountedRepeat {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            assert!(self.reads < self.max_reads, "decoder read past bound ({})", self.max_reads);
            self.reads += 1;
            buf.fill(self.byte);
            Ok(buf.len())
        }
    }

    let deflate_err = |err: &io::Error| {
        err.get_ref().and_then(|e| e.downcast_ref::<DeflateError>()).copied()
    };

    // 1. Endless invalid input fails on the first 8 KiB read and latches without re-reading.
    for fmt in [Format::Raw, Format::Zlib, Format::Gzip] {
        let reader = CountedRepeat { byte: 0xff, reads: 0, max_reads: 1 };
        let mut dec = Decoder::with_limit(reader, fmt, 64);
        let mut out = [0u8; 32];
        let err = dec.read(&mut out).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "fmt={fmt:?}");
        let again = dec.read(&mut out).unwrap_err();
        assert_eq!(deflate_err(&again), deflate_err(&err), "fmt={fmt:?}");
    }

    // 2. Trailing bytes are rejected across raw, zlib, and gzip, and the error is latched.
    let payload = b"no trailing bytes";
    for (fmt, mut wire) in [
        (Format::Raw, compress_raw(payload, 6)),
        (Format::Zlib, compress_zlib(payload, 6)),
        (Format::Gzip, compress_gzip(payload, 6)),
    ] {
        wire.push(0x99);
        let mut dec = Decoder::with_limit(Cursor::new(wire), fmt, payload.len());
        let mut out = [0u8; 64];
        let err = dec.read(&mut out).unwrap_err();
        assert_eq!(deflate_err(&err), Some(DeflateError::TrailingData), "fmt={fmt:?}");
        let again = dec.read(&mut out).unwrap_err();
        assert_eq!(deflate_err(&again), Some(DeflateError::TrailingData), "fmt={fmt:?}");
    }

    // 3. Multi-member gzip with FEXTRA/FNAME/FCOMMENT/FHCRC decodes cleanly, while oversized
    //    FNAME (>1 MiB), >64 consecutive empty members, and cross-member back-refs are rejected.
    let mut m1 = vec![0x1f, 0x8b, 0x08, 0x1e, 0, 0, 0, 0, 0, 0x03];
    m1.extend_from_slice(&2u16.to_le_bytes());
    m1.extend_from_slice(b"AB");
    m1.extend_from_slice(b"file.txt\0");
    m1.extend_from_slice(b"note\0");
    m1.extend_from_slice(&((crc32(&m1) & 0xffff) as u16).to_le_bytes());
    m1.extend_from_slice(&compress_raw(b"first-", 6));
    m1.extend_from_slice(&crc32(b"first-").to_le_bytes());
    m1.extend_from_slice(&6u32.to_le_bytes());
    m1.extend_from_slice(&compress_gzip(b"second", 6));
    let mut dec = Decoder::with_limit(Cursor::new(m1), Format::Gzip, 12);
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(&out, b"first-second");

    let fname_hdr = Cursor::new(vec![0x1f, 0x8b, 0x08, 0x08, 0, 0, 0, 0, 0, 0x03]);
    let endless_fname = fname_hdr.chain(CountedRepeat { byte: b'a', reads: 0, max_reads: 160 });
    let mut dec = Decoder::new(endless_fname, Format::Gzip);
    let err = dec.read(&mut [0u8; 16]).unwrap_err();
    assert_eq!(deflate_err(&err), Some(DeflateError::InvalidHeader));

    let empty_m = compress_gzip(b"", 0);
    let mut flood = Vec::new();
    for _ in 0..65 {
        flood.extend_from_slice(&empty_m);
    }
    let mut dec = Decoder::new(Cursor::new(flood), Format::Gzip);
    let err = dec.read(&mut [0u8; 16]).unwrap_err();
    assert_eq!(deflate_err(&err), Some(DeflateError::TooManyBlocks));

    let mut p = BitPacker::new();
    p.push(1, 1);
    p.push(1, 2);
    p.push_msb(0b000_0001, 7); // len 3
    p.push_msb(0, 5); // dist 1
    p.push_msb(0, 7); // EOB
    let mut cross = compress_gzip(b"abc", 6);
    cross.extend_from_slice(&[0x1f, 0x8b, 0x08, 0, 0, 0, 0, 0, 0, 0x03]);
    cross.extend_from_slice(&p.finish());
    cross.extend_from_slice(&0u64.to_le_bytes());
    let mut dec = Decoder::new(Cursor::new(cross), Format::Gzip);
    let err = dec.read(&mut [0u8; 32]).unwrap_err();
    assert_eq!(deflate_err(&err), Some(DeflateError::InvalidDistance));

    // 4. Already-decoded bytes are returned before calling the underlying reader again.
    struct OnceThenBlock(Option<Vec<u8>>);
    impl Read for OnceThenBlock {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.0.take() {
                Some(data) => {
                    buf[..data.len()].copy_from_slice(&data);
                    Ok(data.len())
                }
                None => Err(io::Error::new(io::ErrorKind::WouldBlock, "wait")),
            }
        }
    }
    let mut dec = Decoder::new(OnceThenBlock(Some(compress_raw(b"streamed", 6))), Format::Raw);
    let mut out = [0u8; 32];
    assert_eq!(dec.read(&mut out).unwrap(), 8);
    assert_eq!(&out[..8], b"streamed");
    assert_eq!(dec.read(&mut out).unwrap_err().kind(), io::ErrorKind::WouldBlock);

    // 5. Reader returning `n > requested` is rejected with InvalidData without panicking.
    struct OverReader;
    impl Read for OverReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            Ok(buf.len() + 1)
        }
    }
    let mut dec = Decoder::new(OverReader, Format::Raw);
    let err = dec.read(&mut [0u8; 16]).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

#[cfg(feature = "std")]
#[test]
fn decoder_latches_io_errors_and_caps_combined_gzip_header() {
    use rune_deflate::{Decoder, Format, crc32};
    use std::io::{self, Cursor, Read};

    const KIB: usize = 1024;
    const MIB: usize = 1024 * 1024;

    struct FailOnce {
        reads: usize,
        over_read: bool,
    }
    impl Read for FailOnce {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            assert_eq!(self.reads, 1, "decoder polled reader after fatal I/O error");
            if self.over_read {
                Ok(buf.len() + 1)
            } else {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "boom"))
            }
        }
    }

    for fmt in [Format::Raw, Format::Zlib, Format::Gzip] {
        for (over_read, expected) in [
            (false, io::ErrorKind::BrokenPipe),
            (true, io::ErrorKind::InvalidData),
        ] {
            let mut dec = Decoder::new(FailOnce { reads: 0, over_read }, fmt);
            let mut out = [0u8; 16];
            assert_eq!(dec.read(&mut out).unwrap_err().kind(), expected, "fmt={fmt:?}");
            assert_eq!(dec.read(&mut out).unwrap_err().kind(), expected, "fmt={fmt:?}");
            assert_eq!(dec.read(&mut []).unwrap_err().kind(), expected, "fmt={fmt:?}");
        }
    }

    struct TransientThenFail(u8);
    impl Read for TransientThenFail {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            self.0 += 1;
            match self.0 {
                1 => Err(io::Error::new(io::ErrorKind::Interrupted, "eintr")),
                2 => Err(io::Error::new(io::ErrorKind::WouldBlock, "wait")),
                3 => Err(io::Error::new(io::ErrorKind::ConnectionReset, "reset")),
                n => panic!("decoder polled reader {n} times after fatal I/O error"),
            }
        }
    }
    let mut dec = Decoder::new(TransientThenFail(0), Format::Gzip);
    assert_eq!(dec.read(&mut [0u8; 16]).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert_eq!(dec.read(&mut [0u8; 16]).unwrap_err().kind(), io::ErrorKind::ConnectionReset);
    assert_eq!(dec.read(&mut [0u8; 16]).unwrap_err().kind(), io::ErrorKind::ConnectionReset);

    let deflate_err = |err: &io::Error| {
        err.get_ref().and_then(|e| e.downcast_ref::<DeflateError>()).copied()
    };
    let make_member = |fname_len: usize, fextra_len: usize, with_hcrc: bool, body: &[u8]| {
        let flg = 0x08
            | if fextra_len > 0 { 0x04 } else { 0 }
            | if with_hcrc { 0x02 } else { 0 };
        let mut m = vec![0x1f, 0x8b, 0x08, flg, 0, 0, 0, 0, 0, 0x03];
        if fextra_len > 0 {
            m.extend_from_slice(&(fextra_len as u16).to_le_bytes());
            m.resize(m.len() + fextra_len, b'x');
        }
        m.resize(m.len() + fname_len, b'a');
        m.push(0);
        if with_hcrc {
            m.extend_from_slice(&((crc32(&m) & 0xffff) as u16).to_le_bytes());
        }
        m.extend_from_slice(&compress_raw(body, 0));
        m.extend_from_slice(&crc32(body).to_le_bytes());
        m.extend_from_slice(&(body.len() as u32).to_le_bytes());
        m
    };

    // Combined FNAME (600 KiB) + FCOMMENT (600 KiB) exceeds the cumulative 1 MiB header cap.
    let mut combined = vec![0x1f, 0x8b, 0x08, 0x18, 0, 0, 0, 0, 0, 0x03];
    combined.resize(combined.len() + 600 * KIB, b'a');
    combined.push(0);
    combined.resize(combined.len() + 600 * KIB, b'b');
    combined.push(0);
    combined.extend_from_slice(&compress_raw(b"no", 0));
    combined.extend_from_slice(&crc32(b"no").to_le_bytes());
    combined.extend_from_slice(&2u32.to_le_bytes());
    let mut dec = Decoder::new(Cursor::new(combined), Format::Gzip);
    let err = dec.read(&mut [0u8; 16]).unwrap_err();
    assert_eq!(deflate_err(&err), Some(DeflateError::InvalidHeader));
    let again = dec.read(&mut [0u8; 16]).unwrap_err();
    assert_eq!(deflate_err(&again), Some(DeflateError::InvalidHeader));

    // Exact 1 MiB (10 base + 12 FEXTRA + FNAME + NUL + 2 FHCRC) succeeds; +1 byte fails on FHCRC.
    let mut out = Vec::new();
    Decoder::new(Cursor::new(make_member(MIB - 25, 10, true, b"ok")), Format::Gzip)
        .read_to_end(&mut out)
        .unwrap();
    assert_eq!(&out, b"ok");
    let mut dec = Decoder::new(Cursor::new(make_member(MIB - 24, 10, true, b"no")), Format::Gzip);
    let err = dec.read(&mut [0u8; 16]).unwrap_err();
    assert_eq!(deflate_err(&err), Some(DeflateError::InvalidHeader));

    // Header byte counter resets between concatenated gzip members.
    let mut two = make_member(600 * KIB, 0, false, b"hi");
    two.extend_from_slice(&make_member(600 * KIB, 0, false, b"!"));
    out.clear();
    Decoder::new(Cursor::new(two), Format::Gzip).read_to_end(&mut out).unwrap();
    assert_eq!(&out, b"hi!");
}

#[test]
fn zlib_deflater_matches_one_shot_across_windows_and_levels() {
    use rune_deflate::{DeflateScratch, ZlibDeflater, compress_zlib, compress_zlib_with_scratch};

    let stream = |data: &[u8], level: u8, chunks: &[usize], scratch: &mut DeflateScratch| {
        let mut out = vec![0xAAu8, 0x55];
        let mut def = ZlibDeflater::new(level);
        let mut pos = 0usize;
        let mut ci = 0usize;
        while pos < data.len() {
            let step = chunks[ci % chunks.len()].max(1);
            let end = (pos + step).min(data.len());
            def.write(&data[pos..end], &mut out, scratch);
            pos = end;
            ci += 1;
        }
        def.finish(&mut out, scratch);
        assert_eq!(&out[..2], &[0xAA, 0x55]);
        out.split_off(2)
    };

    let mut scratch = DeflateScratch::new();

    for level in [0u8, 1, 6, 9, 255] {
        let expected = compress_zlib(&[], level);
        assert_eq!(stream(&[], level, &[1], &mut scratch), expected, "empty level={level}");
        let mut out = Vec::new();
        let mut def = ZlibDeflater::new(level);
        def.write(&[], &mut out, &mut scratch);
        def.finish(&mut out, &mut scratch);
        assert_eq!(out, expected, "empty-write level={level}");
    }

    let mut stored_src = vec![0u8; 140_000];
    let mut seed = 0x1234_5678_9abc_def0u64;
    for b in &mut stored_src {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *b = (seed >> 56) as u8;
    }
    for len in [1usize, 65_534, 65_535, 65_536, 131_069, 131_070, 131_071, 140_000] {
        let slice = &stored_src[..len];
        let expected = compress_zlib(slice, 0);
        for chunks in [&[13usize][..], &[1, 10_240], &[65_535], &[65_536], &[100_000], &[len]] {
            assert_eq!(
                stream(slice, 0, chunks, &mut scratch),
                expected,
                "stored len={len} chunks={chunks:?}"
            );
        }
    }

    let mut mixed = vec![0u8; 600_000];
    for b in &mut mixed {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *b = (seed >> 56) as u8;
    }
    mixed[0..40_000].fill(0x7E);
    for i in 40_000..120_000 {
        mixed[i] = ((i * 7 + (i >> 5)) & 0x0f) as u8;
    }
    mixed.copy_within(120_000..136_000, 245_000);
    mixed.copy_within(245_000..261_000, 245_000 + 32_768);
    mixed[300_000..360_000].fill(0x00);
    mixed.copy_within(40_000..80_000, 500_000);

    // Dirty the caller scratch via one-shot compression before streaming to verify reset.
    let mut warmup = Vec::new();
    compress_zlib_with_scratch(&mixed[..32_768], 6, &mut warmup, &mut scratch);

    for level in [1u8, 2, 3, 6] {
        let expected = compress_zlib(&mixed, level);
        for chunks in [&[1usize, 10_240][..], &[261, 262, 263], &[65_535], &[300_000]] {
            assert_eq!(
                stream(&mixed, level, chunks, &mut scratch),
                expected,
                "mixed level={level} chunks={chunks:?}"
            );
        }
    }

    for len in [261_881usize, 261_882, 262_143, 262_144, 262_145, 310_000] {
        let slice = &mixed[..len];
        let expected = compress_zlib(slice, 3);
        let got = stream(slice, 3, &[1, 10_240], &mut scratch);
        assert_eq!(got, expected, "boundary level=3 len={len}");
        assert_eq!(decompress_zlib(&got).unwrap(), slice);
    }
    let tail = &mixed[..300_000];
    let expected9 = compress_zlib(tail, 9);
    assert_eq!(stream(tail, 9, &[1, 10_240], &mut scratch), expected9);
    assert_eq!(stream(tail, 255, &[262_144], &mut scratch), expected9);
}
