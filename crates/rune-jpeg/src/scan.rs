//! Entropy-coded MCU and block decoders for baseline/extended sequential (`SOF0`/`SOF1`) and
//! progressive (`SOF2`) scans, including `DRI`/`RST0..=RST7` restart handling.

use alloc::vec::Vec;

use crate::error::JpegError;
use crate::huffman::{BitReader, HuffmanTable, lookup_table};
use crate::idct::ZIGZAG;
use crate::info::{FrameHeader, MAX_COMPONENTS, ScanHeader};

/// Tracks `DRI` restart countdown and cycling `RST0..=RST7` marker index across a scan.
pub(crate) struct RestartState {
    interval: u32,
    remaining: u32,
    next_rst: u8,
}

impl RestartState {
    #[inline]
    pub(crate) fn new(restart_interval: u16) -> Self {
        let interval = u32::from(restart_interval);
        Self { interval, remaining: interval, next_rst: 0 }
    }

    /// Consumes a restart marker and resets DC predictors and `eob_run` whenever an interval has
    /// just completed and more MCUs follow in the scan.
    #[inline]
    pub(crate) fn step_if_due(
        &mut self,
        br: &mut BitReader<'_>,
        dc_preds: &mut [i32; MAX_COMPONENTS],
        eob_run: &mut u32,
        has_more: bool,
    ) -> Result<(), JpegError> {
        if self.interval == 0 {
            return Ok(());
        }
        self.remaining -= 1;
        if self.remaining == 0 && has_more {
            br.consume_restart(self.next_rst)?;
            self.next_rst = (self.next_rst + 1) & 7;
            self.remaining = self.interval;
            *dc_preds = [0; MAX_COMPONENTS];
            *eob_run = 0;
        }
        Ok(())
    }
}

/// Decodes one sequential (`SOF0`/`SOF1`) 8×8 DCT block into natural-order `block` (which is
/// zeroed on entry except for `block[0]`). Returns `true` if all AC coefficients are zero.
#[inline]
pub(crate) fn decode_block_sequential(
    br: &mut BitReader<'_>,
    dc_huff: &HuffmanTable,
    ac_huff: &HuffmanTable,
    dc_pred: &mut i32,
    block: &mut [i16; 64],
) -> Result<bool, JpegError> {
    let s = dc_huff.decode(br)?;
    if s > 15 {
        return Err(JpegError::InvalidHuffmanCode);
    }
    let diff = br.receive_extend(u32::from(s))?;
    *dc_pred = dc_pred.wrapping_add(diff);

    // Peek first AC symbol before clearing the block so DC-only blocks skip the 128-byte memset.
    let first_rs = ac_huff.decode(br)?;
    let first_r = first_rs >> 4;
    let first_s = first_rs & 0x0F;
    if first_s == 0 && first_r != 15 {
        block[0] = *dc_pred as i16;
        return Ok(true);
    }

    *block = [0; 64];
    block[0] = *dc_pred as i16;

    let mut k = 1usize;
    if first_s == 0 {
        // ZRL (0xF0): skip 16 zeros.
        k += 16;
    } else {
        k += usize::from(first_r);
        if k >= 64 {
            return Err(JpegError::InvalidScanData);
        }
        block[ZIGZAG[k]] = br.receive_extend(u32::from(first_s))? as i16;
        k += 1;
    }

    while k < 64 {
        let rs = ac_huff.decode(br)?;
        let r = rs >> 4;
        let s = rs & 0x0F;
        if s == 0 {
            if r == 15 {
                if k + 16 > 63 {
                    return Err(JpegError::InvalidScanData);
                }
                k += 16;
            } else {
                break;
            }
        } else {
            k += usize::from(r);
            if k >= 64 {
                return Err(JpegError::InvalidScanData);
            }
            block[ZIGZAG[k]] = br.receive_extend(u32::from(s))? as i16;
            k += 1;
        }
    }
    Ok(false)
}

/// Decodes the DC coefficient of one sequential (`SOF0`/`SOF1`) 8×8 block and skips its AC
/// coefficients while still validating run lengths and consuming their payload bits, avoiding the
/// 128-byte block clear, zigzag scatter, and sign extension for `1/8` DC-only decodes.
#[inline]
pub(crate) fn decode_block_sequential_dc_only(
    br: &mut BitReader<'_>,
    dc_huff: &HuffmanTable,
    ac_huff: &HuffmanTable,
    dc_pred: &mut i32,
) -> Result<i16, JpegError> {
    let s = dc_huff.decode(br)?;
    if s > 15 {
        return Err(JpegError::InvalidHuffmanCode);
    }
    let diff = br.receive_extend(u32::from(s))?;
    *dc_pred = dc_pred.wrapping_add(diff);

    let mut k = 1usize;
    while k < 64 {
        let rs = ac_huff.decode(br)?;
        let r = rs >> 4;
        let s = rs & 0x0F;
        if s == 0 {
            if r == 15 {
                if k + 16 > 63 {
                    return Err(JpegError::InvalidScanData);
                }
                k += 16;
            } else {
                break;
            }
        } else {
            k += usize::from(r);
            if k >= 64 {
                return Err(JpegError::InvalidScanData);
            }
            br.read_bits(u32::from(s))?;
            k += 1;
        }
    }
    Ok(*dc_pred as i16)
}

#[derive(Clone, Copy)]
enum SingleScanMode<'a> {
    Seq(&'a HuffmanTable, &'a HuffmanTable),
    DcFirst(&'a HuffmanTable),
    DcRefine,
    AcFirst(&'a HuffmanTable),
    AcRefine(&'a HuffmanTable),
}

/// Decodes a full sequential (interleaved or non-interleaved) or progressive (`SOF2`) scan into
/// MCU-padded per-component `i16` coefficient buffers (`padded_bx * padded_by * 64` each).
pub(crate) fn decode_scan_into_coeffs(
    br: &mut BitReader<'_>,
    frame: &FrameHeader,
    scan: &ScanHeader,
    dc_huff: &[Vec<HuffmanTable>; 4],
    ac_huff: &[Vec<HuffmanTable>; 4],
    restart_interval: u16,
    coeffs: &mut [Vec<i16>; MAX_COMPONENTS],
) -> Result<(), JpegError> {
    let mut dc_preds = [0i32; MAX_COMPONENTS];
    let mut eob_run = 0u32;
    let mut restart = RestartState::new(restart_interval);

    let is_progressive = scan.ss > 0 || scan.se < 63 || scan.ah > 0 || scan.al > 0;
    if scan.num_components == 1 {
        let sc = scan.components[0];
        let (bx_count, by_count) = frame.comp_blocks(sc.comp_idx);
        let total_blocks = bx_count * by_count;
        if total_blocks == 0 {
            return Ok(());
        }
        let mode = if !is_progressive {
            SingleScanMode::Seq(
                lookup_table(dc_huff, sc.dc_table, false)?,
                lookup_table(ac_huff, sc.ac_table, true)?,
            )
        } else if scan.ss == 0 && scan.ah == 0 {
            SingleScanMode::DcFirst(lookup_table(dc_huff, sc.dc_table, false)?)
        } else if scan.ss == 0 {
            SingleScanMode::DcRefine
        } else if scan.ah == 0 {
            SingleScanMode::AcFirst(lookup_table(ac_huff, sc.ac_table, true)?)
        } else {
            SingleScanMode::AcRefine(lookup_table(ac_huff, sc.ac_table, true)?)
        };
        let (padded_bx, _) = frame.padded_blocks(sc.comp_idx);
        let buf = &mut coeffs[sc.comp_idx];

        let mut seen = 0usize;
        for by in 0..by_count {
            for bx in 0..bx_count {
                let off = (by * padded_bx + bx) * 64;
                let block: &mut [i16; 64] = (&mut buf[off..off + 64])
                    .try_into()
                    .map_err(|_| JpegError::InvalidScanData)?;

                match mode {
                    SingleScanMode::Seq(dc, ac) => {
                        decode_block_sequential(br, dc, ac, &mut dc_preds[sc.comp_idx], block)?;
                    }
                    SingleScanMode::DcFirst(dc) => {
                        decode_dc_first(br, dc, &mut dc_preds[sc.comp_idx], scan.al, block)?;
                    }
                    SingleScanMode::DcRefine => decode_dc_refine(br, scan.al, block)?,
                    SingleScanMode::AcFirst(ac) => {
                        decode_ac_first(br, ac, scan.ss, scan.se, scan.al, &mut eob_run, block)?;
                    }
                    SingleScanMode::AcRefine(ac) => {
                        decode_ac_refine(br, ac, scan.ss, scan.se, scan.al, &mut eob_run, block)?;
                    }
                }

                seen += 1;
                restart.step_if_due(br, &mut dc_preds, &mut eob_run, seen < total_blocks)?;
            }
        }
        return Ok(());
    }

    // Interleaved scan (`ns >= 2`): sequential, DC-first, or DC-refine.
    let total_mcus = frame.mcus_x * frame.mcus_y;
    if total_mcus == 0 {
        return Ok(());
    }
    let mut cached: [Option<(&HuffmanTable, Option<&HuffmanTable>)>; MAX_COMPONENTS] =
        [None; MAX_COMPONENTS];

    let mut seen = 0usize;
    for my in 0..frame.mcus_y {
        for mx in 0..frame.mcus_x {
            for si in 0..scan.num_components {
                let sc = scan.components[si];
                let comp = frame.components[sc.comp_idx];
                let h = usize::from(comp.h_samp);
                let v = usize::from(comp.v_samp);
                if h == 0 || v == 0 {
                    continue;
                }
                let tbl = if is_progressive && scan.ah != 0 {
                    None
                } else {
                    let t = match cached[si] {
                        Some(t) => t,
                        None => {
                            let dc = lookup_table(dc_huff, sc.dc_table, false)?;
                            let ac = if is_progressive {
                                None
                            } else {
                                Some(lookup_table(ac_huff, sc.ac_table, true)?)
                            };
                            let t = (dc, ac);
                            cached[si] = Some(t);
                            t
                        }
                    };
                    Some(t)
                };
                let (padded_bx, _) = frame.padded_blocks(sc.comp_idx);
                let buf = &mut coeffs[sc.comp_idx];

                for vy in 0..v {
                    let by = my * v + vy;
                    for hx in 0..h {
                        let bx = mx * h + hx;
                        let off = (by * padded_bx + bx) * 64;
                        let block: &mut [i16; 64] = (&mut buf[off..off + 64])
                            .try_into()
                            .map_err(|_| JpegError::InvalidScanData)?;

                        match tbl {
                            Some((dc, Some(ac))) => {
                                decode_block_sequential(
                                    br,
                                    dc,
                                    ac,
                                    &mut dc_preds[sc.comp_idx],
                                    block,
                                )?;
                            }
                            Some((dc, None)) => {
                                decode_dc_first(br, dc, &mut dc_preds[sc.comp_idx], scan.al, block)?;
                            }
                            None => decode_dc_refine(br, scan.al, block)?,
                        }
                    }
                }
            }

            seen += 1;
            restart.step_if_due(br, &mut dc_preds, &mut eob_run, seen < total_mcus)?;
        }
    }
    Ok(())
}

#[inline]
fn decode_dc_first(
    br: &mut BitReader<'_>,
    dc_huff: &HuffmanTable,
    dc_pred: &mut i32,
    al: u8,
    block: &mut [i16; 64],
) -> Result<(), JpegError> {
    let s = dc_huff.decode(br)?;
    if s > 15 {
        return Err(JpegError::InvalidHuffmanCode);
    }
    let diff = br.receive_extend(u32::from(s))?;
    *dc_pred = dc_pred.wrapping_add(diff);
    block[0] = dc_pred.wrapping_shl(u32::from(al)) as i16;
    Ok(())
}

#[inline]
fn decode_dc_refine(
    br: &mut BitReader<'_>,
    al: u8,
    block: &mut [i16; 64],
) -> Result<(), JpegError> {
    let bit = br.read_bit()? as i16;
    block[0] |= bit.wrapping_shl(u32::from(al));
    Ok(())
}

fn decode_ac_first(
    br: &mut BitReader<'_>,
    ac_huff: &HuffmanTable,
    ss: u8,
    se: u8,
    al: u8,
    eob_run: &mut u32,
    block: &mut [i16; 64],
) -> Result<(), JpegError> {
    if *eob_run > 0 {
        *eob_run -= 1;
        return Ok(());
    }
    let mut k = usize::from(ss);
    let se = usize::from(se);
    while k <= se {
        let rs = ac_huff.decode(br)?;
        let r = usize::from(rs >> 4);
        let s = rs & 0x0F;
        if s == 0 {
            if r == 15 {
                if k + 16 > se {
                    return Err(JpegError::InvalidScanData);
                }
                k += 16;
            } else {
                let mut run = 1u32 << r;
                if r > 0 {
                    run += br.read_bits(r as u32)?;
                }
                *eob_run = run - 1;
                break;
            }
        } else {
            k += r;
            if k > se {
                return Err(JpegError::InvalidScanData);
            }
            let val = br.receive_extend(u32::from(s))?;
            block[ZIGZAG[k]] = val.wrapping_shl(u32::from(al)) as i16;
            k += 1;
        }
    }
    Ok(())
}

fn decode_ac_refine(
    br: &mut BitReader<'_>,
    ac_huff: &HuffmanTable,
    ss: u8,
    se: u8,
    al: u8,
    eob_run: &mut u32,
    block: &mut [i16; 64],
) -> Result<(), JpegError> {
    let p1 = 1i16.wrapping_shl(u32::from(al));
    let m1 = (-1i16).wrapping_shl(u32::from(al));
    let mut k = usize::from(ss);
    let se = usize::from(se);

    if *eob_run == 0 {
        while k <= se {
            let rs = ac_huff.decode(br)?;
            let mut r = usize::from(rs >> 4);
            let s = rs & 0x0F;
            let mut new_val = 0i16;
            if s != 0 {
                if s != 1 {
                    return Err(JpegError::InvalidScanData);
                }
                // ITU-T T.81 G.1.2.2: read the new coefficient's sign bit before the correction
                // bits of any skipped nonzero coefficients.
                new_val = if br.read_bit()? != 0 { p1 } else { m1 };
            } else if r != 15 {
                let mut run = 1u32 << r;
                if r > 0 {
                    run += br.read_bits(r as u32)?;
                }
                *eob_run = run;
                break;
            }

            loop {
                if k > se {
                    return Err(JpegError::InvalidScanData);
                }
                let coeff = &mut block[ZIGZAG[k]];
                if *coeff != 0 {
                    refine_nonzero(br, coeff, p1, m1)?;
                } else {
                    if r == 0 {
                        break;
                    }
                    r -= 1;
                }
                k += 1;
            }
            if new_val != 0 {
                block[ZIGZAG[k]] = new_val;
            }
            k += 1;
        }
    }

    if *eob_run > 0 {
        while k <= se {
            let coeff = &mut block[ZIGZAG[k]];
            if *coeff != 0 {
                refine_nonzero(br, coeff, p1, m1)?;
            }
            k += 1;
        }
        *eob_run -= 1;
    }
    Ok(())
}

#[inline]
fn refine_nonzero(br: &mut BitReader<'_>, coeff: &mut i16, p1: i16, m1: i16) -> Result<(), JpegError> {
    if br.read_bit()? != 0 && (*coeff & p1) == 0 {
        *coeff = if *coeff >= 0 { coeff.wrapping_add(p1) } else { coeff.wrapping_add(m1) };
    }
    Ok(())
}
