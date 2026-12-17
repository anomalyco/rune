//! JPEG marker parsing and validation (`SOI`, `EOI`, `SOF0`–`SOF2`, `DQT`, `DHT`, `DRI`, `SOS`,
//! `APP0`/`APP1`/`APP2`/`APP14`, `COM`, `DNL`, and unknown segment skipping).

use alloc::vec::Vec;

use crate::error::{DecodeLimits, JpegError, try_alloc_vec};
use crate::huffman::HuffmanTable;
use crate::idct::ZIGZAG;
use crate::info::{
    AdobeTransform, ComponentInfo, DensityUnit, Encoding, FrameHeader, IccState, JfifInfo,
    JpegInfo, MAX_COMPONENTS, ScanComponent, ScanHeader, infer_color_space,
};

/// Maximum number of blocks in a single interleaved MCU (ITU-T T.81 B.2.3).
const MAX_MCU_BLOCKS: usize = 10;

const MARKER_TEM: u8 = 0x01;
const MARKER_SOF0: u8 = 0xC0;
const MARKER_SOF1: u8 = 0xC1;
const MARKER_SOF2: u8 = 0xC2;
const MARKER_DHT: u8 = 0xC4;
const MARKER_RST0: u8 = 0xD0;
const MARKER_RST7: u8 = 0xD7;
const MARKER_SOI: u8 = 0xD8;
const MARKER_EOI: u8 = 0xD9;
const MARKER_SOS: u8 = 0xDA;
const MARKER_DQT: u8 = 0xDB;
const MARKER_DNL: u8 = 0xDC;
const MARKER_DRI: u8 = 0xDD;
const MARKER_DHP: u8 = 0xDE;
const MARKER_APP0: u8 = 0xE0;
const MARKER_APP1: u8 = 0xE1;
const MARKER_APP2: u8 = 0xE2;
const MARKER_APP14: u8 = 0xEE;
const MARKER_APP15: u8 = 0xEF;
const MARKER_COM: u8 = 0xFE;

/// Mutable decoder table and metadata state accumulated across marker segments.
pub(crate) struct DecoderState {
    pub(crate) frame: Option<FrameHeader>,
    pub(crate) quant: [Option<[u16; 64]>; 4],
    pub(crate) dc_huff: [Vec<HuffmanTable>; 4],
    pub(crate) ac_huff: [Vec<HuffmanTable>; 4],
    pub(crate) restart_interval: u16,
    pub(crate) jfif: Option<JfifInfo>,
    pub(crate) adobe_transform: Option<AdobeTransform>,
    pub(crate) exif_span: Option<(usize, usize)>,
    pub(crate) icc: IccState,
    pub(crate) collect_metadata: bool,
    pub(crate) limits: DecodeLimits,
}

impl DecoderState {
    pub(crate) fn new(limits: DecodeLimits, collect_metadata: bool) -> Self {
        Self {
            frame: None,
            quant: [None; 4],
            dc_huff: [const { Vec::new() }; 4],
            ac_huff: [const { Vec::new() }; 4],
            restart_interval: 0,
            jfif: None,
            adobe_transform: None,
            exif_span: None,
            icc: IccState::Empty,
            collect_metadata,
            limits,
        }
    }

    /// Builds a [`JpegInfo`] from the parsed frame and optional metadata spans.
    pub(crate) fn build_info(&self, data: &[u8]) -> Result<JpegInfo, JpegError> {
        let frame = self.frame.ok_or(JpegError::MissingFrameHeader)?;
        let color_space = infer_color_space(&frame, self.jfif.is_some(), self.adobe_transform);
        let max_meta = self.limits.max_metadata_bytes();

        let exif = if self.collect_metadata {
            match self.exif_span {
                Some((start, end)) if end > start && end - start <= max_meta => {
                    let mut out = try_alloc_vec(end - start, max_meta)?;
                    out.extend_from_slice(&data[start..end]);
                    Some(out)
                }
                _ => None,
            }
        } else {
            None
        };

        let icc_profile = if self.collect_metadata {
            self.icc.assemble(data, max_meta)?
        } else {
            None
        };

        Ok(JpegInfo {
            width: frame.width,
            height: frame.height,
            precision: frame.precision,
            num_components: frame.num_components as u8,
            color_space,
            encoding: frame.encoding,
            components: frame.components,
            icc_profile,
            exif,
            adobe_transform: self.adobe_transform,
            jfif: self.jfif,
            restart_interval: self.restart_interval,
        })
    }
}

/// Outcome of advancing through JPEG markers until the next `SOS` or `EOI`.
pub(crate) enum NextSection {
    Scan { header: ScanHeader, data_start: usize },
    Eoi,
}

/// Reads the mandatory `SOI` marker (`0xFF 0xD8`) at the start of `data`, returning offset `2`.
#[inline]
pub(crate) fn consume_soi(data: &[u8]) -> Result<usize, JpegError> {
    if data.len() < 2 {
        return Err(JpegError::UnexpectedEof);
    }
    if data[0] != 0xFF || data[1] != MARKER_SOI {
        return Err(JpegError::InvalidSignature);
    }
    Ok(2)
}

/// Reads a single marker byte starting at `*pos`, skipping repeated `0xFF` fill bytes.
fn read_marker(data: &[u8], pos: &mut usize) -> Result<Option<u8>, JpegError> {
    if *pos >= data.len() {
        return Ok(None);
    }
    if data[*pos] != 0xFF {
        return Err(JpegError::InvalidMarker);
    }
    while *pos < data.len() && data[*pos] == 0xFF {
        *pos += 1;
    }
    if *pos >= data.len() {
        return Err(JpegError::UnexpectedEof);
    }
    let marker = data[*pos];
    *pos += 1;
    if marker == 0x00 {
        return Err(JpegError::InvalidMarker);
    }
    Ok(Some(marker))
}

/// Processes marker segments into `state`, optionally starting with an already-read `initial`
/// marker byte, until `SOS` or `EOI`. Returns `UnexpectedEof` if input ends first.
pub(crate) fn parse_until_scan(
    data: &[u8],
    pos: &mut usize,
    mut initial: Option<u8>,
    state: &mut DecoderState,
) -> Result<NextSection, JpegError> {
    loop {
        let marker = match initial.take() {
            Some(m) => m,
            None => read_marker(data, pos)?.ok_or(JpegError::UnexpectedEof)?,
        };

        if marker == MARKER_EOI {
            return Ok(NextSection::Eoi);
        }
        if marker == MARKER_SOI {
            return Err(JpegError::InvalidMarker);
        }
        if marker == MARKER_TEM || (MARKER_RST0..=MARKER_RST7).contains(&marker) {
            continue;
        }

        let (payload_start, payload_end) = read_segment_span(data, pos)?;
        let payload = &data[payload_start..payload_end];

        match marker {
            MARKER_SOF0 => parse_sof(data, *pos, payload, Encoding::Baseline, state)?,
            MARKER_SOF1 => parse_sof(data, *pos, payload, Encoding::ExtendedSequential, state)?,
            MARKER_SOF2 => parse_sof(data, *pos, payload, Encoding::Progressive, state)?,
            0xC3 | 0xC5..=0xCB | 0xCD..=0xCF | MARKER_DHP => {
                return Err(JpegError::UnsupportedEncoding(marker));
            }
            MARKER_DQT => parse_dqt(payload, &mut state.quant)?,
            MARKER_DHT => parse_dht(payload, &mut state.dc_huff, &mut state.ac_huff)?,
            MARKER_DRI => {
                if payload.len() != 2 {
                    return Err(JpegError::InvalidMarker);
                }
                state.restart_interval = u16::from_be_bytes([payload[0], payload[1]]);
            }
            MARKER_APP0 => parse_app0(payload, &mut state.jfif),
            MARKER_APP1 => parse_app1(data, payload_start, payload_end, state),
            MARKER_APP2 => parse_app2(data, payload_start, payload_end, state),
            MARKER_APP14 => parse_app14(payload, &mut state.adobe_transform),
            MARKER_DNL => {
                if payload.len() != 2 {
                    return Err(JpegError::InvalidMarker);
                }
                let frame = state.frame.ok_or(JpegError::InvalidMarker)?;
                let lines = u32::from(u16::from_be_bytes([payload[0], payload[1]]));
                if lines == 0 || lines != frame.height {
                    return Err(JpegError::InvalidDimensions);
                }
            }
            0xE3..=0xED | MARKER_APP15 | MARKER_COM | 0xCC | 0xDF => {}
            MARKER_SOS => {
                let header = parse_sos(payload, state)?;
                return Ok(NextSection::Scan { header, data_start: *pos });
            }
            _ => {}
        }
    }
}

fn read_segment_span(data: &[u8], pos: &mut usize) -> Result<(usize, usize), JpegError> {
    let hdr = data.get(*pos..*pos + 2).ok_or(JpegError::UnexpectedEof)?;
    let len = usize::from(u16::from_be_bytes([hdr[0], hdr[1]]));
    if len < 2 {
        return Err(JpegError::InvalidMarker);
    }
    let start = *pos + 2;
    let end = start.checked_add(len - 2).ok_or(JpegError::UnexpectedEof)?;
    if end > data.len() {
        return Err(JpegError::UnexpectedEof);
    }
    *pos = end;
    Ok((start, end))
}

fn parse_sof(
    data: &[u8],
    after_sof_pos: usize,
    payload: &[u8],
    encoding: Encoding,
    state: &mut DecoderState,
) -> Result<(), JpegError> {
    if state.frame.is_some() {
        return Err(JpegError::DuplicateFrameHeader);
    }
    if payload.len() < 6 {
        return Err(JpegError::InvalidFrameHeader);
    }
    let precision = payload[0];
    if precision != 8 {
        return Err(JpegError::UnsupportedPrecision(precision));
    }
    let raw_height = u32::from(u16::from_be_bytes([payload[1], payload[2]]));
    let width = u32::from(u16::from_be_bytes([payload[3], payload[4]]));
    if width == 0 {
        return Err(JpegError::InvalidDimensions);
    }
    if width > state.limits.max_width {
        return Err(JpegError::DimensionsExceeded { width, height: raw_height });
    }
    let height = if raw_height == 0 { find_dnl_height(data, after_sof_pos)? } else { raw_height };
    state.limits.check_dimensions(width, height)?;

    let nc = payload[5];
    if !matches!(nc, 1 | 3 | 4) {
        return Err(JpegError::UnsupportedComponentCount(nc));
    }
    let num_components = usize::from(nc);
    if payload.len() != 6 + num_components * 3 {
        return Err(JpegError::InvalidFrameHeader);
    }

    let mut components = [ComponentInfo::default(); MAX_COMPONENTS];
    let mut max_h = 0usize;
    let mut max_v = 0usize;
    for i in 0..num_components {
        let base = 6 + i * 3;
        let id = payload[base];
        for prev in &components[..i] {
            if prev.id == id {
                return Err(JpegError::InvalidFrameHeader);
            }
        }
        let samp = payload[base + 1];
        let h_samp = samp >> 4;
        let v_samp = samp & 0x0F;
        if !(1..=4).contains(&h_samp) || !(1..=4).contains(&v_samp) {
            return Err(JpegError::InvalidSamplingFactor);
        }
        let quant_table = payload[base + 2];
        if quant_table >= 4 {
            return Err(JpegError::InvalidQuantTable);
        }
        components[i] = ComponentInfo { id, h_samp, v_samp, quant_table };
        max_h = max_h.max(usize::from(h_samp));
        max_v = max_v.max(usize::from(v_samp));
    }

    let mcus_x = (width as usize).div_ceil(max_h * 8);
    let mcus_y = (height as usize).div_ceil(max_v * 8);
    state.frame = Some(FrameHeader {
        encoding,
        precision,
        width,
        height,
        num_components,
        components,
        max_h,
        max_v,
        mcus_x,
        mcus_y,
    });
    Ok(())
}

/// Resolves a deferred `SOF` height (`0`) from the `DNL` marker immediately following the first
/// scan (ITU-T T.81 §B.2.5) without allocating.
fn find_dnl_height(data: &[u8], mut pos: usize) -> Result<u32, JpegError> {
    loop {
        let Some(marker) = read_marker(data, &mut pos)? else {
            return Err(JpegError::InvalidDimensions);
        };
        if marker == MARKER_EOI || marker == MARKER_SOI {
            return Err(JpegError::InvalidDimensions);
        }
        if marker == MARKER_TEM || (MARKER_RST0..=MARKER_RST7).contains(&marker) {
            continue;
        }
        read_segment_span(data, &mut pos)?;
        if marker == MARKER_SOS {
            break;
        }
    }
    while pos < data.len() {
        if data[pos] != 0xFF {
            pos += 1;
            continue;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            return Err(JpegError::InvalidDimensions);
        }
        let marker = data[pos];
        pos += 1;
        if marker == 0x00 || (MARKER_RST0..=MARKER_RST7).contains(&marker) {
            continue;
        }
        if marker != MARKER_DNL {
            return Err(JpegError::InvalidDimensions);
        }
        let (start, end) = read_segment_span(data, &mut pos)?;
        if end - start != 2 {
            return Err(JpegError::InvalidMarker);
        }
        let lines = u32::from(u16::from_be_bytes([data[start], data[start + 1]]));
        return if lines == 0 { Err(JpegError::InvalidDimensions) } else { Ok(lines) };
    }
    Err(JpegError::InvalidDimensions)
}

fn parse_dqt(mut rem: &[u8], tables: &mut [Option<[u16; 64]>; 4]) -> Result<(), JpegError> {
    if rem.is_empty() {
        return Err(JpegError::InvalidQuantTable);
    }
    while !rem.is_empty() {
        let pq_tq = rem[0];
        let precision = pq_tq >> 4;
        let tq = usize::from(pq_tq & 0x0F);
        if tq >= 4 || precision > 1 {
            return Err(JpegError::InvalidQuantTable);
        }
        rem = &rem[1..];
        let mut table = [0u16; 64];
        if precision == 0 {
            if rem.len() < 64 {
                return Err(JpegError::InvalidQuantTable);
            }
            for k in 0..64 {
                table[ZIGZAG[k]] = u16::from(rem[k]);
            }
            rem = &rem[64..];
        } else {
            if rem.len() < 128 {
                return Err(JpegError::InvalidQuantTable);
            }
            for k in 0..64 {
                table[ZIGZAG[k]] = u16::from_be_bytes([rem[k * 2], rem[k * 2 + 1]]);
            }
            rem = &rem[128..];
        }
        tables[tq] = Some(table);
    }
    Ok(())
}

fn parse_dht(
    mut rem: &[u8],
    dc: &mut [Vec<HuffmanTable>; 4],
    ac: &mut [Vec<HuffmanTable>; 4],
) -> Result<(), JpegError> {
    if rem.is_empty() {
        return Err(JpegError::InvalidHuffmanTable);
    }
    while !rem.is_empty() {
        if rem.len() < 17 {
            return Err(JpegError::InvalidHuffmanTable);
        }
        let tc_th = rem[0];
        let class = tc_th >> 4;
        let th = usize::from(tc_th & 0x0F);
        if class > 1 || th >= 4 {
            return Err(JpegError::InvalidHuffmanTable);
        }
        let mut counts = [0u8; 16];
        counts.copy_from_slice(&rem[1..17]);
        let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
        if total > 256 || rem.len() < 17 + total {
            return Err(JpegError::InvalidHuffmanTable);
        }
        let table = HuffmanTable::build(&counts, &rem[17..17 + total])?;
        let slot = if class == 0 { &mut dc[th] } else { &mut ac[th] };
        if let Some(existing) = slot.first_mut() {
            *existing = table;
        } else {
            slot.try_reserve_exact(1).map_err(|_| JpegError::OutOfMemory)?;
            slot.push(table);
        }
        rem = &rem[17 + total..];
    }
    Ok(())
}

fn parse_sos(payload: &[u8], state: &DecoderState) -> Result<ScanHeader, JpegError> {
    let frame = state.frame.ok_or(JpegError::MissingFrameHeader)?;
    if payload.is_empty() {
        return Err(JpegError::InvalidScanHeader);
    }
    let ns = usize::from(payload[0]);
    if ns == 0 || ns > frame.num_components || payload.len() != 1 + ns * 2 + 3 {
        return Err(JpegError::InvalidScanHeader);
    }

    let ss = payload[1 + ns * 2];
    let se = payload[2 + ns * 2];
    let ah_al = payload[3 + ns * 2];
    let ah = ah_al >> 4;
    let al = ah_al & 0x0F;

    if frame.encoding == Encoding::Progressive {
        if ss > se || se > 63 || ah > 13 || al > 13 {
            return Err(JpegError::InvalidScanHeader);
        }
        if ah != 0 && ah != al + 1 {
            return Err(JpegError::InvalidScanHeader);
        }
        if (ss == 0 && se != 0) || (ss > 0 && ns != 1) {
            return Err(JpegError::InvalidScanHeader);
        }
    } else if ss != 0 || se != 63 || ah != 0 || al != 0 {
        return Err(JpegError::InvalidScanHeader);
    }

    let mut components = [ScanComponent::default(); MAX_COMPONENTS];
    let mut seen_mask = 0u8;
    let mut mcu_blocks = 0usize;
    let needs_dc = ss == 0 && ah == 0;
    let needs_ac = se > 0;

    for i in 0..ns {
        let cs = payload[1 + i * 2];
        let td_ta = payload[2 + i * 2];
        let dc_table = usize::from(td_ta >> 4);
        let ac_table = usize::from(td_ta & 0x0F);
        if (needs_dc && dc_table >= 4) || (needs_ac && ac_table >= 4) {
            return Err(JpegError::InvalidScanHeader);
        }
        let comp_idx = (0..frame.num_components)
            .find(|&k| frame.components[k].id == cs)
            .ok_or(JpegError::InvalidScanHeader)?;
        if (seen_mask & (1 << comp_idx)) != 0 {
            return Err(JpegError::InvalidScanHeader);
        }
        seen_mask |= 1 << comp_idx;

        if needs_dc && state.dc_huff[dc_table].is_empty() {
            return Err(JpegError::MissingHuffmanTable { is_ac: false, index: dc_table as u8 });
        }
        if needs_ac && state.ac_huff[ac_table].is_empty() {
            return Err(JpegError::MissingHuffmanTable { is_ac: true, index: ac_table as u8 });
        }
        let c = frame.components[comp_idx];
        mcu_blocks += usize::from(c.h_samp) * usize::from(c.v_samp);
        components[i] = ScanComponent { comp_idx, dc_table, ac_table };
    }

    if ns > 1 && mcu_blocks > MAX_MCU_BLOCKS {
        return Err(JpegError::InvalidSamplingFactor);
    }

    Ok(ScanHeader { num_components: ns, components, ss, se, ah, al })
}

fn parse_app0(payload: &[u8], out: &mut Option<JfifInfo>) {
    if payload.len() >= 14 && &payload[..5] == b"JFIF\0" {
        let units = match payload[7] {
            1 => DensityUnit::DotsPerInch,
            2 => DensityUnit::DotsPerCm,
            _ => DensityUnit::None,
        };
        *out = Some(JfifInfo {
            version_major: payload[5],
            version_minor: payload[6],
            units,
            x_density: u16::from_be_bytes([payload[8], payload[9]]),
            y_density: u16::from_be_bytes([payload[10], payload[11]]),
        });
    }
}

fn parse_app1(data: &[u8], start: usize, end: usize, state: &mut DecoderState) {
    if !state.collect_metadata || state.exif_span.is_some() {
        return;
    }
    let payload = &data[start..end];
    if payload.len() > 6 && &payload[..6] == b"Exif\0\0" {
        let tiff_start = start + 6;
        if end - tiff_start <= state.limits.max_metadata_bytes() {
            state.exif_span = Some((tiff_start, end));
        }
    }
}

fn parse_app2(data: &[u8], start: usize, end: usize, state: &mut DecoderState) {
    if !state.collect_metadata {
        return;
    }
    let payload = &data[start..end];
    if payload.len() >= 14 && &payload[..12] == b"ICC_PROFILE\0" {
        state.icc.push(payload[12], payload[13], start + 14, end, state.limits.max_metadata_bytes());
    }
}

fn parse_app14(payload: &[u8], out: &mut Option<AdobeTransform>) {
    if payload.len() >= 12 && &payload[..5] == b"Adobe" {
        *out = Some(match payload[11] {
            0 => AdobeTransform::Unknown,
            1 => AdobeTransform::YCbCr,
            2 => AdobeTransform::Ycck,
            _ => return,
        });
    }
}
