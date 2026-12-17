//! ISO BMFF sample table parsers (`stts`, `stsc`, `stsz`/`stz2`, `stco`/`co64`) with strict
//! count caps and fallible `try_reserve_exact` allocations.

use alloc::vec::Vec;
use core::mem::size_of;

use super::Mp4Error;
use super::boxes::{read_u16_be, read_u32_be, read_u64_be, require_full_box_v0};

/// Error returned when parsing MP4 sample tables under a cumulative heap byte budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TableError {
    Mp4(Mp4Error),
    MemoryLimitExceeded { needed: Option<usize> },
}

impl From<Mp4Error> for TableError {
    #[inline]
    fn from(err: Mp4Error) -> Self {
        Self::Mp4(err)
    }
}

struct TableBudget {
    used: usize,
    max: usize,
}

impl TableBudget {
    #[inline]
    const fn new(max: usize) -> Self {
        Self { used: 0, max }
    }

    #[inline]
    fn reserve_exact<T>(&mut self, buf: &mut Vec<T>, additional: usize) -> Result<(), TableError> {
        if additional == 0 {
            return Ok(());
        }
        let bytes = additional
            .checked_mul(size_of::<T>())
            .ok_or(TableError::MemoryLimitExceeded { needed: None })?;
        let next = self
            .used
            .checked_add(bytes)
            .ok_or(TableError::MemoryLimitExceeded { needed: None })?;
        if next > self.max {
            return Err(TableError::MemoryLimitExceeded { needed: Some(next) });
        }
        buf.try_reserve_exact(additional)
            .map_err(|_| TableError::Mp4(Mp4Error::OutOfMemory))?;
        self.used = next;
        Ok(())
    }
}

/// Maximum entry count accepted in a single `stts`, `stsc`, `stco`, `co64`, or `elst` box.
pub const MAX_TABLE_ENTRIES: usize = 1_048_576;

/// Maximum total sample count accepted in an `stsz` or `stz2` box.
pub const MAX_SAMPLES: usize = 4_194_304;

/// Borrowed raw sample-size box payload awaiting either count inspection or full parsing.
#[derive(Clone, Copy, Debug)]
pub(super) enum RawSampleSizes<'a> {
    Stsz(&'a [u8]),
    Stz2(&'a [u8]),
}

/// Borrowed raw chunk-offset box payload (`stco` 32-bit or `co64` 64-bit).
#[derive(Clone, Copy, Debug)]
pub(super) enum RawChunkOffsets<'a> {
    Stco(&'a [u8]),
    Co64(&'a [u8]),
}

/// One non-empty run-length decoding-time-to-sample entry from `stts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SttsEntry {
    pub(super) sample_count: u32,
    pub(super) sample_delta: u32,
}

/// One sample-to-chunk run from `stsc` (`first_chunk` is 1-based and strictly increasing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StscEntry {
    pub(super) first_chunk: u32,
    pub(super) samples_per_chunk: u32,
}

/// Per-sample byte lengths parsed from `stsz` or `stz2`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SampleSizes {
    /// Uniform byte length for every sample (`stsz` with `sample_size != 0`).
    Fixed(u32),
    /// Explicit per-sample byte lengths (`stsz` with `sample_size == 0`, or `stz2`).
    Variable(Vec<u32>),
}

impl SampleSizes {
    #[inline]
    pub(super) fn get(&self, index: u32) -> Option<u32> {
        match self {
            Self::Fixed(size) => Some(*size),
            Self::Variable(sizes) => {
                let idx = usize::try_from(index).ok()?;
                sizes.get(idx).copied()
            }
        }
    }
}

/// Validated sample-table set backing [`super::Mp4AudioReader`].
#[derive(Clone, Debug)]
pub(super) struct SampleTables {
    pub(super) sample_count: u32,
    pub(super) stts: Vec<SttsEntry>,
    pub(super) stsc: Vec<StscEntry>,
    pub(super) sample_sizes: SampleSizes,
    pub(super) chunk_offsets: Vec<u64>,
}

/// Validates an `stsz` or `stz2` header without allocating and returns its declared `sample_count`.
pub(super) fn read_sample_count(raw: RawSampleSizes<'_>) -> Result<u32, Mp4Error> {
    match raw {
        RawSampleSizes::Stsz(payload) => {
            let body = require_full_box_v0(payload)?;
            let fixed = read_u32_be(body, 0)?;
            let raw_count = read_u32_be(body, 4)?;
            let count = checked_limit(raw_count, MAX_SAMPLES)?;
            if fixed == 0 {
                let entries = body.get(8..).ok_or(Mp4Error::UnexpectedEof)?;
                check_table_bytes(count, 4, entries.len())?;
            }
            Ok(raw_count)
        }
        RawSampleSizes::Stz2(payload) => {
            let body = require_full_box_v0(payload)?;
            if body.len() < 8 {
                return Err(Mp4Error::UnexpectedEof);
            }
            let field_size = body[3];
            let raw_count = read_u32_be(body, 4)?;
            let count = checked_limit(raw_count, MAX_SAMPLES)?;
            let entries = body.get(8..).ok_or(Mp4Error::UnexpectedEof)?;
            match field_size {
                4 => {
                    if count.div_ceil(2) > entries.len() {
                        return Err(Mp4Error::UnexpectedEof);
                    }
                }
                8 => check_table_bytes(count, 1, entries.len())?,
                16 => check_table_bytes(count, 2, entries.len())?,
                _ => return Err(Mp4Error::InvalidBox),
            }
            Ok(raw_count)
        }
    }
}

/// Parses and cross-validates `stts`, `stsc`, `stsz`/`stz2`, and `stco`/`co64` while capping
/// cumulative heap reservations to `max_bytes`, returning the tables and reserved byte count.
pub(super) fn parse_sample_tables_with_limit(
    stts_raw: &[u8],
    stsc_raw: &[u8],
    sizes_raw: RawSampleSizes<'_>,
    chunks_raw: RawChunkOffsets<'_>,
    max_bytes: usize,
) -> Result<(SampleTables, usize), TableError> {
    let mut budget = TableBudget::new(max_bytes);
    let (sample_count, sample_sizes) = match sizes_raw {
        RawSampleSizes::Stsz(payload) => parse_stsz(payload, &mut budget)?,
        RawSampleSizes::Stz2(payload) => parse_stz2(payload, &mut budget)?,
    };
    let (stts, stts_total) = parse_stts(stts_raw, &mut budget)?;
    let stsc = parse_stsc(stsc_raw, &mut budget)?;
    let chunk_offsets = match chunks_raw {
        RawChunkOffsets::Stco(payload) => parse_stco(payload, &mut budget)?,
        RawChunkOffsets::Co64(payload) => parse_co64(payload, &mut budget)?,
    };

    let expected = u64::from(sample_count);
    if stts_total != expected {
        return Err(Mp4Error::InvalidBox.into());
    }
    if sample_count == 0 {
        if !stsc.is_empty() || !chunk_offsets.is_empty() {
            return Err(Mp4Error::InvalidBox.into());
        }
    } else {
        if stts.is_empty() || chunk_offsets.is_empty() {
            return Err(Mp4Error::InvalidBox.into());
        }
        let first_stsc = stsc.first().ok_or(Mp4Error::InvalidBox)?;
        if first_stsc.first_chunk != 1 {
            return Err(Mp4Error::InvalidBox.into());
        }
        let chunk_count = chunk_offsets.len() as u64;
        if let Some(last_stsc) = stsc.last()
            && u64::from(last_stsc.first_chunk) > chunk_count
        {
            return Err(Mp4Error::InvalidBox.into());
        }
        if stsc_covered_samples(&stsc, chunk_count) != Some(expected) {
            return Err(Mp4Error::InvalidBox.into());
        }
    }

    Ok((
        SampleTables {
            sample_count,
            stts,
            stsc,
            sample_sizes,
            chunk_offsets,
        },
        budget.used,
    ))
}

fn stsc_covered_samples(stsc: &[StscEntry], chunk_count: u64) -> Option<u64> {
    let mut covered = 0u64;
    for (idx, entry) in stsc.iter().enumerate() {
        let start = u64::from(entry.first_chunk);
        let end = match stsc.get(idx + 1) {
            Some(next) => u64::from(next.first_chunk),
            None => chunk_count.checked_add(1)?,
        };
        let chunks = end.checked_sub(start)?;
        let run = chunks.checked_mul(u64::from(entry.samples_per_chunk))?;
        covered = covered.checked_add(run)?;
    }
    Some(covered)
}

fn parse_stts(
    payload: &[u8],
    budget: &mut TableBudget,
) -> Result<(Vec<SttsEntry>, u64), TableError> {
    let body = require_full_box_v0(payload)?;
    let raw_count = read_u32_be(body, 0)?;
    let count = checked_limit(raw_count, MAX_TABLE_ENTRIES)?;
    let entries_data = body.get(4..).ok_or(Mp4Error::UnexpectedEof)?;
    check_table_bytes(count, 8, entries_data.len())?;

    let mut out = Vec::new();
    budget.reserve_exact(&mut out, count)?;
    let mut total_samples = 0u64;
    let mut total_duration = 0u64;
    for chunk in entries_data.chunks_exact(8).take(count) {
        let sample_count = read_u32_be(chunk, 0)?;
        let sample_delta = read_u32_be(chunk, 4)?;
        if sample_count == 0 {
            continue;
        }
        total_samples = total_samples
            .checked_add(u64::from(sample_count))
            .ok_or(Mp4Error::InvalidBox)?;
        let run_dur = u64::from(sample_count)
            .checked_mul(u64::from(sample_delta))
            .ok_or(Mp4Error::InvalidBox)?;
        total_duration = total_duration
            .checked_add(run_dur)
            .ok_or(Mp4Error::InvalidBox)?;
        out.push(SttsEntry {
            sample_count,
            sample_delta,
        });
    }
    Ok((out, total_samples))
}

/// Validates `stsc` entry framing and returns the single 1-based `sample_description_index`
/// shared across all entries without allocating (`None` when `stsc` is empty).
pub(super) fn read_stsc_desc_index(payload: &[u8]) -> Result<Option<u32>, Mp4Error> {
    let body = require_full_box_v0(payload)?;
    let raw_count = read_u32_be(body, 0)?;
    let count = checked_limit(raw_count, MAX_TABLE_ENTRIES)?;
    let entries_data = body.get(4..).ok_or(Mp4Error::UnexpectedEof)?;
    check_table_bytes(count, 12, entries_data.len())?;

    let mut selected: Option<u32> = None;
    for chunk in entries_data.chunks_exact(12).take(count) {
        let desc_index = read_u32_be(chunk, 8)?;
        if desc_index == 0 {
            return Err(Mp4Error::InvalidBox);
        }
        match selected {
            None => selected = Some(desc_index),
            Some(prev) if prev != desc_index => return Err(Mp4Error::Unsupported),
            Some(_) => {}
        }
    }
    Ok(selected)
}

fn parse_stsc(payload: &[u8], budget: &mut TableBudget) -> Result<Vec<StscEntry>, TableError> {
    let body = require_full_box_v0(payload)?;
    let raw_count = read_u32_be(body, 0)?;
    let count = checked_limit(raw_count, MAX_TABLE_ENTRIES)?;
    let entries_data = body.get(4..).ok_or(Mp4Error::UnexpectedEof)?;
    check_table_bytes(count, 12, entries_data.len())?;

    let mut out = Vec::new();
    budget.reserve_exact(&mut out, count)?;
    let mut prev_first_chunk = 0u32;
    let mut selected_desc: Option<u32> = None;
    for chunk in entries_data.chunks_exact(12).take(count) {
        let first_chunk = read_u32_be(chunk, 0)?;
        let samples_per_chunk = read_u32_be(chunk, 4)?;
        let desc_index = read_u32_be(chunk, 8)?;
        if first_chunk == 0
            || first_chunk <= prev_first_chunk
            || samples_per_chunk == 0
            || desc_index == 0
        {
            return Err(Mp4Error::InvalidBox.into());
        }
        match selected_desc {
            None => selected_desc = Some(desc_index),
            Some(prev) if prev != desc_index => return Err(Mp4Error::Unsupported.into()),
            Some(_) => {}
        }
        prev_first_chunk = first_chunk;
        out.push(StscEntry {
            first_chunk,
            samples_per_chunk,
        });
    }
    Ok(out)
}

fn parse_stsz(
    payload: &[u8],
    budget: &mut TableBudget,
) -> Result<(u32, SampleSizes), TableError> {
    let body = require_full_box_v0(payload)?;
    let fixed_size = read_u32_be(body, 0)?;
    let raw_count = read_u32_be(body, 4)?;
    let count = checked_limit(raw_count, MAX_SAMPLES)?;
    if fixed_size != 0 {
        return Ok((raw_count, SampleSizes::Fixed(fixed_size)));
    }
    let entries_data = body.get(8..).ok_or(Mp4Error::UnexpectedEof)?;
    check_table_bytes(count, 4, entries_data.len())?;

    let mut sizes = Vec::new();
    budget.reserve_exact(&mut sizes, count)?;
    for chunk in entries_data.chunks_exact(4).take(count) {
        sizes.push(read_u32_be(chunk, 0)?);
    }
    Ok((raw_count, SampleSizes::Variable(sizes)))
}

fn parse_stz2(
    payload: &[u8],
    budget: &mut TableBudget,
) -> Result<(u32, SampleSizes), TableError> {
    let body = require_full_box_v0(payload)?;
    if body.len() < 8 {
        return Err(Mp4Error::UnexpectedEof.into());
    }
    let field_size = body[3];
    let raw_count = read_u32_be(body, 4)?;
    let count = checked_limit(raw_count, MAX_SAMPLES)?;
    let entries_data = body.get(8..).ok_or(Mp4Error::UnexpectedEof)?;

    let mut sizes = Vec::new();
    match field_size {
        4 => {
            let needed = count.div_ceil(2);
            if needed > entries_data.len() {
                return Err(Mp4Error::UnexpectedEof.into());
            }
            budget.reserve_exact(&mut sizes, count)?;
            for &byte in entries_data.iter().take(needed) {
                sizes.push(u32::from(byte >> 4));
                if sizes.len() < count {
                    sizes.push(u32::from(byte & 0x0F));
                }
            }
        }
        8 => {
            check_table_bytes(count, 1, entries_data.len())?;
            budget.reserve_exact(&mut sizes, count)?;
            for &byte in entries_data.iter().take(count) {
                sizes.push(u32::from(byte));
            }
        }
        16 => {
            check_table_bytes(count, 2, entries_data.len())?;
            budget.reserve_exact(&mut sizes, count)?;
            for chunk in entries_data.chunks_exact(2).take(count) {
                sizes.push(u32::from(read_u16_be(chunk, 0)?));
            }
        }
        _ => return Err(Mp4Error::InvalidBox.into()),
    }
    Ok((raw_count, SampleSizes::Variable(sizes)))
}

fn parse_stco(payload: &[u8], budget: &mut TableBudget) -> Result<Vec<u64>, TableError> {
    let body = require_full_box_v0(payload)?;
    let raw_count = read_u32_be(body, 0)?;
    let count = checked_limit(raw_count, MAX_TABLE_ENTRIES)?;
    let entries_data = body.get(4..).ok_or(Mp4Error::UnexpectedEof)?;
    check_table_bytes(count, 4, entries_data.len())?;

    let mut out = Vec::new();
    budget.reserve_exact(&mut out, count)?;
    for chunk in entries_data.chunks_exact(4).take(count) {
        out.push(u64::from(read_u32_be(chunk, 0)?));
    }
    Ok(out)
}

fn parse_co64(payload: &[u8], budget: &mut TableBudget) -> Result<Vec<u64>, TableError> {
    let body = require_full_box_v0(payload)?;
    let raw_count = read_u32_be(body, 0)?;
    let count = checked_limit(raw_count, MAX_TABLE_ENTRIES)?;
    let entries_data = body.get(4..).ok_or(Mp4Error::UnexpectedEof)?;
    check_table_bytes(count, 8, entries_data.len())?;

    let mut out = Vec::new();
    budget.reserve_exact(&mut out, count)?;
    for chunk in entries_data.chunks_exact(8).take(count) {
        out.push(read_u64_be(chunk, 0)?);
    }
    Ok(out)
}

#[inline]
fn checked_limit(raw_count: u32, max: usize) -> Result<usize, Mp4Error> {
    let count = usize::try_from(raw_count).map_err(|_| Mp4Error::LimitExceeded)?;
    if count > max {
        Err(Mp4Error::LimitExceeded)
    } else {
        Ok(count)
    }
}

#[inline]
fn check_table_bytes(count: usize, stride: usize, available: usize) -> Result<(), Mp4Error> {
    let needed = count.checked_mul(stride).ok_or(Mp4Error::InvalidBox)?;
    if needed > available {
        Err(Mp4Error::UnexpectedEof)
    } else {
        Ok(())
    }
}
