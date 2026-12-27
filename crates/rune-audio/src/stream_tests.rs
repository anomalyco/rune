use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;
use core::convert::Infallible;

use crate::{AudioFormat, DecodeLimits, decode};

use super::{AudioSource, StreamDecoder, StreamError};

struct CountingSource<'a> {
    data: &'a [u8],
    bytes_read: &'a Cell<usize>,
}

impl AudioSource for CountingSource<'_> {
    type Error = Infallible;

    fn read_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<usize, Self::Error> {
        let mut slice = self.data;
        let n = slice.read_at(offset, dst)?;
        self.bytes_read.set(self.bytes_read.get() + n);
        Ok(n)
    }

    fn len(&self) -> Option<u64> {
        Some(self.data.len() as u64)
    }
}

fn make_wav_i16_mono(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

fn make_aiff_i16_mono_48k(samples: &[i16]) -> Vec<u8> {
    let ssnd_size = 8 + (samples.len() * 2) as u32;
    let form_size = 4 + (8 + 18) + (8 + ssnd_size);
    let mut out = Vec::new();
    out.extend_from_slice(b"FORM");
    out.extend_from_slice(&form_size.to_be_bytes());
    out.extend_from_slice(b"AIFF");
    out.extend_from_slice(b"COMM");
    out.extend_from_slice(&18u32.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&(samples.len() as u32).to_be_bytes());
    out.extend_from_slice(&16u16.to_be_bytes());
    // IEEE 754 80-bit extended representation of 48000.0 (2^15 * 1.46484375).
    out.extend_from_slice(&[0x40, 0x0E, 0xBB, 0x80, 0, 0, 0, 0, 0, 0]);
    out.extend_from_slice(b"SSND");
    out.extend_from_slice(&ssnd_size.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    for &s in samples {
        out.extend_from_slice(&s.to_be_bytes());
    }
    out
}

fn flac_crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in bytes {
        crc ^= b;
        for _ in 0..8 {
            crc = if (crc & 0x80) != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
        }
    }
    crc
}

fn flac_crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in bytes {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if (crc & 0x8000) != 0 { (crc << 1) ^ 0x8005 } else { crc << 1 };
        }
    }
    crc
}

fn make_flac_const_blocks(values: &[i16], with_seektable: bool, padding_len: usize) -> Vec<u8> {
    let block_size = 16u16;
    let total_samples = (values.len() as u64) * u64::from(block_size);
    let mut frames = Vec::new();
    let mut offsets = Vec::new();
    for (idx, &val) in values.iter().enumerate() {
        offsets.push(frames.len() as u64);
        let start = frames.len();
        // Sync 0xFFF8 (fixed block size), block_code=6 (8-bit size-1), rate_code=10 (48 kHz),
        // chan_code=0 (mono), bps_code=4 (16-bit), frame_number=idx, block_size-1=15.
        frames.extend_from_slice(&[0xFF, 0xF8, 0x6A, 0x08, idx as u8, (block_size - 1) as u8]);
        let c8 = flac_crc8(&frames[start..]);
        frames.push(c8);
        // CONSTANT subframe, 0 wasted bits, 16-bit BE value.
        frames.push(0x00);
        frames.extend_from_slice(&val.to_be_bytes());
        let c16 = flac_crc16(&frames[start..]);
        frames.extend_from_slice(&c16.to_be_bytes());
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");
    let si_last = !with_seektable && padding_len == 0;
    out.push(if si_last { 0x80 } else { 0x00 });
    out.extend_from_slice(&[0, 0, 34]);
    out.extend_from_slice(&block_size.to_be_bytes());
    out.extend_from_slice(&block_size.to_be_bytes());
    out.extend_from_slice(&[0; 6]);
    let packed = (48_000u64 << 44) | (15u64 << 36) | total_samples;
    out.extend_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&[0; 16]);

    if padding_len > 0 {
        let pad_last = !with_seektable;
        out.push(if pad_last { 0x81 } else { 0x01 });
        let len_be = (padding_len as u32).to_be_bytes();
        out.extend_from_slice(&len_be[1..4]);
        out.extend(core::iter::repeat_n(0u8, padding_len));
    }

    if with_seektable {
        let st_len = (values.len() * 18) as u32;
        out.push(0x83);
        let len_be = st_len.to_be_bytes();
        out.extend_from_slice(&len_be[1..4]);
        for (idx, &off) in offsets.iter().enumerate() {
            let sample = (idx as u64) * u64::from(block_size);
            out.extend_from_slice(&sample.to_be_bytes());
            out.extend_from_slice(&off.to_be_bytes());
            out.extend_from_slice(&block_size.to_be_bytes());
        }
    }

    out.extend_from_slice(&frames);
    out
}

#[test]
fn wav_stream_reads_bounded_chunks_and_seeks_exactly() {
    let samples: Vec<i16> = (0..10_000).map(|i| ((i * 17) % 30_000 - 15_000) as i16).collect();
    let wav = make_wav_i16_mono(&samples, 48_000);
    let expected = decode(&wav).unwrap();

    let count = Cell::new(0);
    let mut dec = StreamDecoder::open(CountingSource { data: &wav, bytes_read: &count }).unwrap();
    assert_eq!(dec.info().format, AudioFormat::Wav);
    assert_eq!(dec.info().total_frames, Some(10_000));
    assert!(dec.can_seek());
    assert!(count.get() < 128, "open must not read WAV payload: {}", count.get());

    let mut chunk = Vec::new();
    let first = dec.next_chunk(&mut chunk).unwrap();
    assert_eq!(first, 4_096);
    assert!(count.get() < wav.len(), "first chunk must not read whole file: {}", count.get());

    let mut all = chunk.clone();
    while dec.next_chunk(&mut chunk).unwrap() > 0 {
        all.extend_from_slice(&chunk);
    }
    assert_eq!(all, expected.samples);

    assert_eq!(dec.seek(9_500).unwrap(), 9_500);
    assert_eq!(dec.position(), 9_500);
    assert_eq!(dec.next_chunk(&mut chunk).unwrap(), 500);
    assert_eq!(chunk, expected.samples[9_500..]);
    assert_eq!(dec.next_chunk(&mut chunk).unwrap(), 0);
    assert_eq!(
        dec.seek(10_001),
        Err(StreamError::SeekOutOfRange { target: 10_001, total: 10_000 })
    );
}

#[test]
fn aiff_stream_matches_full_decode_and_seeks() {
    let samples: Vec<i16> = (0..5_000).map(|i| (i * 3 - 7_500) as i16).collect();
    let aiff = make_aiff_i16_mono_48k(&samples);
    let expected = decode(&aiff).unwrap();

    let mut dec = StreamDecoder::open(aiff.as_slice()).unwrap();
    assert_eq!(dec.info().format, AudioFormat::Aiff);
    assert!(dec.can_seek());

    let mut chunk = Vec::new();
    let mut all = Vec::new();
    while dec.next_chunk(&mut chunk).unwrap() > 0 {
        all.extend_from_slice(&chunk);
    }
    assert_eq!(all, expected.samples);

    dec.seek(4_900).unwrap();
    assert_eq!(dec.next_chunk(&mut chunk).unwrap(), 100);
    assert_eq!(chunk, expected.samples[4_900..]);
}

#[test]
fn flac_stream_skips_padding_matches_decode_and_seeks_with_seektable() {
    let flac = make_flac_const_blocks(&[1000, -2000, 3000, -4000], true, 128 * 1024);
    let expected = decode(&flac).unwrap();

    let count = Cell::new(0);
    let mut dec = StreamDecoder::open_with_limits(
        CountingSource { data: &flac, bytes_read: &count },
        DecodeLimits::default(),
    )
    .unwrap();
    assert_eq!(dec.info().format, AudioFormat::Flac);
    assert_eq!(dec.info().total_frames, Some(64));
    assert!(dec.can_seek());
    assert!(count.get() < 1024, "open must skip 128 KiB PADDING block: {}", count.get());

    let mut chunk = Vec::new();
    let mut all = Vec::new();
    while dec.next_chunk(&mut chunk).unwrap() > 0 {
        all.extend_from_slice(&chunk);
    }
    assert_eq!(all, expected.samples);

    // Seek mid-way into block 2 (frame 32 + 5 = 37).
    assert_eq!(dec.seek(37).unwrap(), 37);
    assert_eq!(dec.position(), 37);
    let mut tail = Vec::new();
    while dec.next_chunk(&mut chunk).unwrap() > 0 {
        tail.extend_from_slice(&chunk);
    }
    assert_eq!(tail, expected.samples[37..]);

    // Seek back to 0 and to exact EOF.
    assert_eq!(dec.seek(0).unwrap(), 0);
    assert_eq!(dec.next_chunk(&mut chunk).unwrap(), 16);
    assert_eq!(chunk, expected.samples[..16]);
    assert_eq!(dec.seek(64).unwrap(), 64);
    assert_eq!(dec.next_chunk(&mut chunk).unwrap(), 0);
    assert_eq!(dec.seek(65), Err(StreamError::SeekOutOfRange { target: 65, total: 64 }));
}

#[test]
fn flac_stream_without_seektable_reports_seek_unsupported() {
    let flac = make_flac_const_blocks(&[500, -500], false, 0);
    let mut dec = StreamDecoder::open(flac.as_slice()).unwrap();
    assert!(!dec.can_seek());
    assert_eq!(dec.seek(10), Err(StreamError::SeekUnsupported));
    assert_eq!(dec.seek(0), Ok(0));
    let mut chunk = vec![];
    assert_eq!(dec.next_chunk(&mut chunk).unwrap(), 16);
}