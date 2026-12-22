use alloc::vec;
use alloc::vec::Vec;

use super::{
    SliceReader, add_bytes_in_place, add_bytes_into, patch, patch_into, patch_into_with_limit,
    swar_wrapping_add_bytes,
};
use crate::{Control, PatchError, Writer};

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn fill(&mut self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for byte in &mut out {
            *byte = self.next_u64() as u8;
        }
        out
    }
}

fn encode_patch(records: &[(&[u8], &[u8], i64)]) -> Vec<u8> {
    let mut encoded = Vec::new();
    let mut writer = Writer::new(&mut encoded).expect("patch header write failed");
    for &(add, copy, seek) in records {
        writer
            .write(&Control { add, copy, seek })
            .expect("patch record write failed");
    }
    encoded
}

fn check_add_pair(old: &[u8], diff: &[u8]) {
    let expected: Vec<u8> = old.iter().zip(diff).map(|(&o, &d)| o.wrapping_add(d)).collect();
    let mut dst = vec![0xcd_u8; old.len()];
    add_bytes_into(&mut dst, old, diff);
    assert_eq!(dst, expected);
    let mut in_place = old.to_vec();
    add_bytes_in_place(&mut in_place, diff);
    assert_eq!(in_place, expected);
}

#[test]
fn swar_wrapping_add_exhaustive_pairs_and_carry_boundaries() {
    for a in 0u16..=255 {
        for b in 0u16..=255 {
            let (ab, bb) = (a as u8, b as u8);
            let got = swar_wrapping_add_bytes(
                u64::from_le_bytes([ab; 8]),
                u64::from_le_bytes([bb; 8]),
            );
            assert_eq!(got, u64::from_le_bytes([ab.wrapping_add(bb); 8]));
        }
    }

    let boundaries = [
        (0x7f_u8, 0x01_u8), (0x80, 0x80), (0xff, 0x01),
        (0xff, 0xff), (0xfe, 0x03), (0x00, 0xff),
    ];
    for (ba, bb) in boundaries {
        for fill_a in [0x00_u8, 0x7f, 0x80, 0xff] {
            for fill_b in [0x00_u8, 0x7f, 0x80, 0xff] {
                for lane in 0..8usize {
                    let (mut a_bytes, mut b_bytes) = ([fill_a; 8], [fill_b; 8]);
                    a_bytes[lane] = ba;
                    b_bytes[lane] = bb;
                    let mut expected = [0u8; 8];
                    for idx in 0..8usize {
                        expected[idx] = a_bytes[idx].wrapping_add(b_bytes[idx]);
                    }
                    let got = swar_wrapping_add_bytes(
                        u64::from_le_bytes(a_bytes),
                        u64::from_le_bytes(b_bytes),
                    )
                    .to_le_bytes();
                    assert_eq!(got, expected);
                }
            }
        }
    }
}

#[test]
fn add_bytes_into_and_in_place_lengths_and_patterns() {
    let mut rng = XorShift64(0x9e37_79b9_7f4a_7c15);
    for len in (0usize..=63).chain([64usize, 127, 128]) {
        let rand_old = rng.fill(len);
        let rand_diff = rng.fill(len);
        check_add_pair(&rand_old, &rand_diff);
        check_add_pair(&rand_old, &vec![0u8; len]);
        let all_ff = vec![0xff_u8; len];
        check_add_pair(&all_ff, &all_ff);

        let alt_old: Vec<u8> = (0..len).map(|i| if i % 2 == 0 { 0x55 } else { 0xaa }).collect();
        let mixed_diff: Vec<u8> = (0..len)
            .map(|i| match ((i / 8) % 2, i % 2) {
                (0, _) => 0,
                (_, 0) => 0x7f,
                _ => 0x80,
            })
            .collect();
        check_add_pair(&alt_old, &mixed_diff);
    }
}

#[test]
fn patch_into_with_limit_truncates_on_later_record_error() {
    let mut rng = XorShift64(0x1234_5678_9abc_def0);
    let old = rng.fill(32);
    let diff1 = rng.fill(19);
    let sentinel = [0xaa_u8, 0xbb, 0xcc, 0xdd, 0xee];

    let mut truncated = encode_patch(&[(&diff1, b"hello", -19)]);
    truncated.extend_from_slice(&[10u8, 0x01, 0x02]);
    let over_limit = encode_patch(&[(&diff1, b"hello", -19), (&[1u8; 8], b"", 0)]);
    let bad_seek = encode_patch(&[(&diff1, b"hello", 0), (&[2u8; 4], b"", 1000)]);

    let cases: [(&[u8], usize, PatchError); 3] = [
        (&truncated, 1024, PatchError::UnexpectedEof),
        (&over_limit, 25, PatchError::OutputLimitExceeded { needed: Some(32), max: 25 }),
        (&bad_seek, 1024, PatchError::SeekOutOfBounds),
    ];
    for (delta, limit, expected_err) in cases {
        let mut out = sentinel.to_vec();
        assert_eq!(patch_into_with_limit(&old, delta, &mut out, limit), Err(expected_err));
        assert_eq!(out, sentinel);
    }
}

#[test]
fn patch_into_and_slice_reader_multi_chunk_parity() {
    let mut rng = XorShift64(0xfedc_ba98_7654_3210);
    let old = rng.fill(9000);
    let zero_diff = vec![0u8; 4200];
    let rand_diff = rng.fill(4300);
    let delta = encode_patch(&[
        (&[], b"prefix", 0),
        (&[0x7f], b"!", 0),
        (&rand_diff[..37], b"mid", -38),
        (&zero_diff, b"", 10),
        (&rand_diff, b"tail", -100),
        (&[0xff; 9], b"", 0),
    ]);

    let expected = patch(&old, &delta).expect("patch failed");
    let mut appended = vec![0x42_u8; 3];
    let written = patch_into(&old, &delta, &mut appended).expect("patch_into failed");
    assert_eq!(written, expected.len());
    assert_eq!(&appended[..3], [0x42, 0x42, 0x42].as_slice());
    assert_eq!(&appended[3..], expected.as_slice());

    for cap in [1usize, 7, 8, 9, 13, 64, 4096, 16384] {
        let mut reader = SliceReader::new(&delta, &old).expect("SliceReader::new failed");
        let mut buf = vec![0u8; cap];
        let mut got = Vec::new();
        loop {
            let n = reader.read(&mut buf).expect("SliceReader::read failed");
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(got, expected);
        assert_eq!(reader.bytes_written(), expected.len());
    }
}

#[cfg(feature = "std")]
mod reader_tests {
    use alloc::vec;
    use alloc::vec::Vec;
    use std::io::{self, Cursor, Read, Seek, SeekFrom};

    use self::ReadStep::{Bytes, Eof, Interrupted, WouldBlock};

    use super::{XorShift64, encode_patch};
    use crate::{PatchError, Reader, patch, patch_into};

    #[derive(Clone, Copy)]
    enum ReadStep {
        Bytes(usize),
        WouldBlock,
        Interrupted,
        Eof,
    }

    struct ScriptedBase<'a> {
        data: &'a [u8],
        pos: usize,
        steps: &'a [ReadStep],
        next: usize,
        repeat: bool,
    }

    impl<'a> ScriptedBase<'a> {
        fn new(data: &'a [u8], steps: &'a [ReadStep]) -> Self {
            Self { data, pos: 0, steps, next: 0, repeat: false }
        }

        fn repeating(data: &'a [u8], steps: &'a [ReadStep]) -> Self {
            Self { data, pos: 0, steps, next: 0, repeat: true }
        }
    }

    impl Read for ScriptedBase<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let step = if self.next < self.steps.len() {
                let s = self.steps[self.next];
                self.next += 1;
                Some(s)
            } else if self.repeat && !self.steps.is_empty() {
                let s = self.steps[self.next % self.steps.len()];
                self.next += 1;
                Some(s)
            } else {
                None
            };
            let limit = match step {
                Some(Bytes(max)) => max,
                Some(WouldBlock) => {
                    buf[0] = 0x5a;
                    return Err(io::Error::new(io::ErrorKind::WouldBlock, "wait"));
                }
                Some(Interrupted) => {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "retry"));
                }
                Some(Eof) => return Ok(0),
                None => buf.len(),
            };
            let take = limit.min(buf.len()).min(self.data.len().saturating_sub(self.pos));
            if take == 0 {
                return Ok(0);
            }
            buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
            self.pos += take;
            Ok(take)
        }
    }

    impl Seek for ScriptedBase<'_> {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            let next = match pos {
                SeekFrom::Start(off) => Some(off),
                SeekFrom::End(delta) => (self.data.len() as u64).checked_add_signed(delta),
                SeekFrom::Current(delta) => (self.pos as u64).checked_add_signed(delta),
            };
            let Some(offset) = next else {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
            };
            let Ok(idx) = usize::try_from(offset) else {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek overflow"));
            };
            self.pos = idx;
            Ok(offset)
        }
    }

    fn drain_reader(reader: &mut dyn Read, buf_sizes: &[usize]) -> io::Result<(Vec<u8>, usize)> {
        let mut buf = vec![0u8; buf_sizes.iter().copied().max().unwrap_or(1)];
        let (mut out, mut blocks, mut step) = (Vec::new(), 0usize, 0usize);
        loop {
            let cap = buf_sizes[step % buf_sizes.len()];
            step += 1;
            match reader.read(&mut buf[..cap]) {
                Ok(0) => return Ok((out, blocks)),
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => blocks += 1,
                Err(err) => return Err(err),
            }
        }
    }

    fn assert_patch_err(err: &io::Error, expected: PatchError) {
        let Some(inner) = err.get_ref().and_then(|e| e.downcast_ref::<PatchError>()) else {
            panic!("expected PatchError::{expected:?}, got {err:?}");
        };
        assert_eq!(*inner, expected);
    }

    #[test]
    fn reader_direct_full_chunk_and_zero_diff_parity() {
        let mut rng = XorShift64(0x0102_0304_0506_0708);
        let old = rng.fill(10_000);
        let (zero_diff, rand_diff) = (vec![0u8; 4096], rng.fill(4500));
        let ff_diff = vec![0xff_u8; 1200];
        let delta = encode_patch(&[
            (&zero_diff, b"", 0),
            (&rand_diff, b"gap", -4500),
            (&ff_diff, b"done", 0),
        ]);
        let expected = patch(&old, &delta).expect("patch failed");

        for cap in [4096usize, 16384] {
            let mut reader = Reader::new(Cursor::new(&delta), Cursor::new(&old)).expect("new");
            let (got, blocks) = drain_reader(&mut reader, &[cap]).expect("read failed");
            assert_eq!(blocks, 0);
            assert_eq!(got, expected);
            assert_eq!(reader.bytes_written(), expected.len() as u64);
        }
    }

    #[test]
    fn reader_short_read_wouldblock_and_shrunk_buf_retry() {
        let mut rng = XorShift64(0x1122_3344_5566_7788);
        let (old, diff) = (rng.fill(64), rng.fill(32));
        let delta = encode_patch(&[(&diff, b"end", 0)]);
        let expected = patch(&old, &delta).expect("patch failed");

        let steps = [
            Bytes(1), WouldBlock, Bytes(1), Interrupted, Bytes(3), WouldBlock, Bytes(27),
        ];
        let mut r1 =
            Reader::new(Cursor::new(&delta), ScriptedBase::new(&old, &steps)).expect("new");
        let mut first = [0u8; 32];
        assert_eq!(r1.read(&mut first).expect_err("wouldblock").kind(), io::ErrorKind::WouldBlock);
        let (got, blocks) = drain_reader(&mut r1, &[1, 2, 1, 3]).expect("drain failed");
        assert_eq!(blocks, 1);
        assert_eq!(got, expected);
        assert_eq!(r1.bytes_written(), expected.len() as u64);

        let zero_steps = [WouldBlock, Bytes(32)];
        let mut r2 =
            Reader::new(Cursor::new(&delta), ScriptedBase::new(&old, &zero_steps)).expect("new");
        assert_eq!(r2.read(&mut first).expect_err("wouldblock").kind(), io::ErrorKind::WouldBlock);
        let (got2, blocks2) = drain_reader(&mut r2, &[1]).expect("drain2 failed");
        assert_eq!(blocks2, 0);
        assert_eq!(got2, expected);
    }

    #[test]
    fn reader_interrupted_eof_and_second_chunk_wouldblock() {
        let mut rng = XorShift64(0x55aa_1234_9988_7766);
        let (old, diff) = (rng.fill(20), rng.fill(20));
        let delta = encode_patch(&[(&diff, b"", 0)]);
        let expected = patch(&old, &delta).expect("patch failed");
        let mut buf = [0u8; 32];

        let steps = [Interrupted, Interrupted, Bytes(20)];
        let mut r = Reader::new(Cursor::new(&delta), ScriptedBase::new(&old, &steps)).expect("new");
        assert_eq!(r.read(&mut buf).expect("interrupted read failed"), 20);
        assert_eq!(&buf[..20], expected.as_slice());

        let mut eof_r =
            Reader::new(Cursor::new(&delta), ScriptedBase::new(&old, &[Eof])).expect("new");
        assert_patch_err(&eof_r.read(&mut buf).expect_err("eof"), PatchError::OldOutOfBounds);
        assert_patch_err(&eof_r.read(&mut buf).expect_err("failed"), PatchError::ReaderFailed);

        let short_eof = [Bytes(5), Eof];
        let mut short_r =
            Reader::new(Cursor::new(&delta), ScriptedBase::new(&old, &short_eof)).expect("new");
        assert_patch_err(&short_r.read(&mut buf).expect_err("eof"), PatchError::OldOutOfBounds);

        let mut trunc_r =
            Reader::new(Cursor::new(&delta[..delta.len() - 5]), Cursor::new(&old)).expect("new");
        assert_patch_err(&trunc_r.read(&mut buf).expect_err("eof"), PatchError::UnexpectedEof);

        let (old2, diff2) = (rng.fill(8192), rng.fill(8192));
        let delta2 = encode_patch(&[(&diff2, b"", 0)]);
        let expected2 = patch(&old2, &delta2).expect("patch2 failed");
        let steps2 = [Bytes(4096), WouldBlock, Bytes(4096)];
        let mut r2 =
            Reader::new(Cursor::new(&delta2), ScriptedBase::new(&old2, &steps2)).expect("new");
        let mut big = vec![0xee_u8; 8192];
        assert_eq!(r2.read(&mut big).expect("chunk 1"), 4096);
        assert_eq!(&big[..4096], &expected2[..4096]);
        assert_eq!(r2.read(&mut big).expect("chunk 2"), 4096);
        assert_eq!(&big[..4096], &expected2[4096..]);
        assert_eq!(r2.read(&mut big).expect("eof"), 0);
    }

    #[test]
    fn reader_multi_chunk_parity_with_patch_into() {
        let mut rng = XorShift64(0xdead_beef_cafe_babe);
        let old = rng.fill(12_345);
        let (zero_diff, large_diff, small_diff) = (vec![0u8; 4096], rng.fill(5200), rng.fill(137));
        let delta = encode_patch(&[
            (&zero_diff, b"alpha", 0),
            (&large_diff, b"beta", -3000),
            (&small_diff, b"gamma", 500),
            (&zero_diff[..1000], b"", 0),
        ]);
        let mut expected = Vec::new();
        let written = patch_into(&old, &delta, &mut expected).expect("patch_into");
        assert_eq!(written, expected.len());

        for cap in [1usize, 17, 4095, 4096, 4097, 8192, 16384] {
            let mut reader = Reader::new(Cursor::new(&delta), Cursor::new(&old)).expect("new");
            let (got, blocks) = drain_reader(&mut reader, &[cap]).expect("read failed");
            assert_eq!(blocks, 0);
            assert_eq!(got, expected);
        }

        let pattern = [
            Bytes(1), WouldBlock, Bytes(7), Interrupted, Bytes(64), WouldBlock, Bytes(4096),
        ];
        let mut reader =
            Reader::new(Cursor::new(&delta), ScriptedBase::repeating(&old, &pattern)).expect("new");
        let (got, blocks) = drain_reader(&mut reader, &[4096, 1, 513, 3, 8192]).expect("flaky");
        assert!(blocks > 0);
        assert_eq!(got, expected);
        assert_eq!(reader.bytes_written(), expected.len() as u64);
    }
}
