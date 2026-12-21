//! Vorbis I residue formats 0, 1, and 2 (Vorbis I §8.6).

use alloc::vec::Vec;

use super::VorbisError;
use super::bits::{BitReader, checked_pow_le, reserve_exact};
use super::codebook::Codebook;

/// Residue interleaving variant (Vorbis I §8.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidueKind {
    /// Interleaved within each partition (`residue_type == 0`).
    Format0,
    /// Sequential within each partition (`residue_type == 1`).
    Format1,
    /// Interleaved across all submap channels as one Format 1 vector (`residue_type == 2`).
    Format2,
}

/// Parsed residue header.
#[derive(Clone, Debug)]
pub struct Residue {
    kind: ResidueKind,
    begin: usize,
    end: usize,
    partition_size: usize,
    classifications: usize,
    classbook: u8,
    pass_mask: u8,
    books: Vec<[Option<u8>; 8]>,
}

/// Reusable scratch buffers shared across residue decodes in a [`super::VorbisDecoder`].
#[derive(Clone, Debug, Default)]
pub struct ResidueScratch {
    pub classifications: Vec<u8>,
    pub interleaved: Vec<f32>,
}

impl Residue {
    /// Parses one residue header from the setup packet.
    pub fn parse(reader: &mut BitReader<'_>, codebooks: &[Codebook]) -> Result<Self, VorbisError> {
        let kind = match reader.read_bits(16)? {
            0 => ResidueKind::Format0,
            1 => ResidueKind::Format1,
            2 => ResidueKind::Format2,
            _ => return Err(VorbisError::Unsupported),
        };
        let begin = reader.read_bits(24)? as usize;
        let end = reader.read_bits(24)? as usize;
        if end < begin {
            return Err(VorbisError::InvalidHeader);
        }
        let partition_size = (reader.read_bits(24)? as usize) + 1;
        let classifications = (reader.read_bits(6)? as usize) + 1;
        let classbook = reader.read_bits(8)? as u8;
        let cb = codebooks
            .get(usize::from(classbook))
            .ok_or(VorbisError::InvalidHeader)?;
        // Vorbis I §8.2: `classifications ^ classbook.dimensions` must not exceed `entries`.
        if cb.dimensions() == 0
            || !checked_pow_le(
                classifications as u64,
                cb.dimensions() as u32,
                cb.entries() as u64,
            )
        {
            return Err(VorbisError::InvalidHeader);
        }

        let mut cascades = [0u8; 64];
        let mut pass_mask = 0u8;
        for slot in &mut cascades[..classifications] {
            let low = reader.read_bits(3)?;
            let high = if reader.read_bit()? {
                reader.read_bits(5)?
            } else {
                0
            };
            let cascade = (high * 8 + low) as u8;
            *slot = cascade;
            pass_mask |= cascade;
        }

        let mut books = Vec::new();
        reserve_exact(&mut books, classifications)?;
        for &cascade in &cascades[..classifications] {
            let mut row = [None; 8];
            for (stage, slot) in row.iter_mut().enumerate() {
                if (cascade & (1u8 << stage)) != 0 {
                    let book_idx = reader.read_bits(8)? as u8;
                    let book = codebooks
                        .get(usize::from(book_idx))
                        .ok_or(VorbisError::InvalidHeader)?;
                    if book.dimensions() == 0 || !book.has_vq() {
                        return Err(VorbisError::InvalidHeader);
                    }
                    *slot = Some(book_idx);
                }
            }
            books.push(row);
        }

        Ok(Self {
            kind,
            begin,
            end,
            partition_size,
            classifications,
            classbook,
            pass_mask,
            books,
        })
    }

    /// Decodes residue vectors for the channels listed in `submap_channels` into `spectrum`
    /// (planar rows separated by `stride`, each `half_block` active bins).
    ///
    /// End-of-packet terminates residue decoding cleanly, leaving remaining bins zeroed
    /// (Vorbis I §8.6).
    pub fn decode(
        &self,
        reader: &mut BitReader<'_>,
        codebooks: &[Codebook],
        submap_channels: &[usize],
        do_not_decode: &[bool],
        half_block: usize,
        stride: usize,
        spectrum: &mut [f32],
        scratch: &mut ResidueScratch,
    ) -> Result<(), VorbisError> {
        let ch = submap_channels.len();
        if ch == 0 || do_not_decode.iter().all(|&skip| skip) {
            return Ok(());
        }

        if self.kind == ResidueKind::Format2 {
            if ch == 1 {
                if half_block == 0 {
                    return Ok(());
                }
                // Decode single-channel Format 2 directly into the destination row after clearing
                // it, preserving overwrite semantics without allocating `scratch.interleaved`.
                let row = submap_channels[0]
                    .checked_mul(stride)
                    .and_then(|start| start.checked_add(half_block).map(|end| start..end))
                    .and_then(|range| spectrum.get_mut(range))
                    .ok_or(VorbisError::InvalidPacket)?;
                row.fill(0.0);
                return self.decode_planar(
                    reader,
                    codebooks,
                    ResidueKind::Format1,
                    &[0],
                    &[false],
                    half_block,
                    half_block,
                    row,
                    &mut scratch.classifications,
                );
            }
            let total = half_block
                .checked_mul(ch)
                .ok_or(VorbisError::InvalidPacket)?;
            ensure_zeroed(&mut scratch.interleaved, total, 0.0)?;
            self.decode_planar(
                reader,
                codebooks,
                ResidueKind::Format1,
                &[0],
                &[false],
                total,
                total,
                &mut scratch.interleaved[..total],
                &mut scratch.classifications,
            )?;
            for i in 0..half_block {
                let base = i * ch;
                for (c, &dst_ch) in submap_channels.iter().enumerate() {
                    spectrum[dst_ch * stride + i] = scratch.interleaved[base + c];
                }
            }
            return Ok(());
        }

        self.decode_planar(
            reader,
            codebooks,
            self.kind,
            submap_channels,
            do_not_decode,
            half_block,
            stride,
            spectrum,
            &mut scratch.classifications,
        )
    }

    fn decode_planar(
        &self,
        reader: &mut BitReader<'_>,
        codebooks: &[Codebook],
        kind: ResidueKind,
        channels: &[usize],
        do_not_decode: &[bool],
        max_n: usize,
        stride: usize,
        planes: &mut [f32],
        class_buf: &mut Vec<u8>,
    ) -> Result<(), VorbisError> {
        let actual_begin = self.begin.min(max_n);
        let actual_end = self.end.min(max_n);
        let n_to_read = actual_end.saturating_sub(actual_begin);
        let partitions_to_read = n_to_read / self.partition_size;
        if partitions_to_read == 0 {
            return Ok(());
        }

        let classbook = &codebooks[usize::from(self.classbook)];
        let classwords = classbook.dimensions();
        if classwords == 0 {
            return Err(VorbisError::InvalidPacket);
        }

        let ch = channels.len();
        let needed = ch
            .checked_mul(partitions_to_read)
            .ok_or(VorbisError::InvalidPacket)?;
        ensure_zeroed(class_buf, needed, 0u8)?;

        for pass in 0..8usize {
            // Pass 0 always runs so `classbook` codewords are consumed even when `pass_mask == 0`
            // (Vorbis I §8.6.2).
            if pass != 0 && (self.pass_mask & (1u8 << pass)) == 0 {
                continue;
            }
            let mut partition_count = 0usize;
            while partition_count < partitions_to_read {
                if pass == 0 {
                    for (j, &skip) in do_not_decode.iter().enumerate() {
                        if skip {
                            continue;
                        }
                        let Some(mut temp) = classbook.decode_scalar_or_eof(reader)? else {
                            return Ok(());
                        };
                        if self.classifications > 1 {
                            let radix = self.classifications as u32;
                            let row = j * partitions_to_read;
                            for i in (0..classwords).rev() {
                                if temp == 0 {
                                    break;
                                }
                                let digit = (temp % radix) as u8;
                                temp /= radix;
                                let p_idx = partition_count + i;
                                if p_idx < partitions_to_read {
                                    class_buf[row + p_idx] = digit;
                                }
                            }
                        }
                    }
                }

                let mut word = 0usize;
                while word < classwords && partition_count < partitions_to_read {
                    let offset = actual_begin + partition_count * self.partition_size;
                    for (j, (&ch_idx, &skip)) in channels.iter().zip(do_not_decode).enumerate() {
                        if skip {
                            continue;
                        }
                        let vqclass =
                            usize::from(class_buf[j * partitions_to_read + partition_count]);
                        if let Some(book_idx) = self.books[vqclass][pass] {
                            let book = &codebooks[usize::from(book_idx)];
                            let plane_start = ch_idx * stride + offset;
                            let dst = &mut planes[plane_start..plane_start + self.partition_size];
                            let ok = if kind == ResidueKind::Format0 {
                                decode_format0_partition(reader, book, dst)?
                            } else {
                                decode_format1_partition(reader, book, dst)?
                            };
                            if !ok {
                                return Ok(());
                            }
                        }
                    }
                    partition_count += 1;
                    word += 1;
                }
            }
        }
        Ok(())
    }
}

fn decode_format0_partition(
    reader: &mut BitReader<'_>,
    book: &Codebook,
    dst: &mut [f32],
) -> Result<bool, VorbisError> {
    let dims = book.dimensions();
    let step = dst.len() / dims;
    for i in 0..step {
        if !book.decode_vq_add(reader, &mut dst[i..], dims, step)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn decode_format1_partition(
    reader: &mut BitReader<'_>,
    book: &Codebook,
    dst: &mut [f32],
) -> Result<bool, VorbisError> {
    let dims = book.dimensions();
    let len = dst.len();
    let mut i = 0usize;
    while i < len {
        let take = dims.min(len - i);
        if !book.decode_vq_add(reader, &mut dst[i..], take, 1)? {
            return Ok(false);
        }
        i += dims;
    }
    Ok(true)
}

#[inline]
fn ensure_zeroed<T: Copy>(buf: &mut Vec<T>, len: usize, zero: T) -> Result<(), VorbisError> {
    if buf.len() < len {
        reserve_exact(buf, len - buf.len())?;
        buf.resize(len, zero);
    }
    buf[..len].fill(zero);
    Ok(())
}

/// Applies Vorbis I inverse polar channel coupling in reverse step order (Vorbis I §4.3.5).
pub fn inverse_couple(coupling: &[(u8, u8)], n2: usize, stride: usize, spectrum: &mut [f32]) {
    for &(mag_u8, ang_u8) in coupling.iter().rev() {
        let m_base = usize::from(mag_u8) * stride;
        let a_base = usize::from(ang_u8) * stride;
        for i in 0..n2 {
            let m = spectrum[m_base + i];
            let a = spectrum[a_base + i];
            let (new_m, new_a) = if m > 0.0 {
                if a > 0.0 { (m, m - a) } else { (m + a, m) }
            } else if a > 0.0 {
                (m, m + a)
            } else {
                (m - a, m)
            };
            spectrum[m_base + i] = new_m;
            spectrum[a_base + i] = new_a;
        }
    }
}
