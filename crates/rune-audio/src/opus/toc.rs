//! RFC 6716 §3 Opus Table-of-Contents (TOC) byte decoding and packet framing.

use super::{OpusBandwidth, OpusError, OpusFrameSize, OpusMode};

/// Maximum Opus frames in a single packet (48 × 2.5 ms = 120 ms).
pub const MAX_FRAMES_PER_PACKET: usize = 48;
/// Maximum total packet duration in 48 kHz samples (120 ms).
pub const MAX_PACKET_SAMPLES_48K: u32 = 5_760;
/// Maximum encoded size of a single Opus frame in bytes (RFC 6716 §3.2.1).
pub const MAX_FRAME_BYTES: usize = 1_275;

const EMPTY: &[u8] = &[];

/// Two-bit frame-packing code in the lowest two bits of the TOC byte (RFC 6716 §3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FramePacking {
    Single = 0,
    TwoEqual = 1,
    TwoVariable = 2,
    Arbitrary = 3,
}

impl FramePacking {
    /// Returns the 2-bit numeric frame-packing code (`0..=3`).
    pub const fn code(self) -> u8 {
        self as u8
    }
}

/// Decoded RFC 6716 §3.1 Table-of-Contents (TOC) byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Toc {
    pub config: u8,
    pub mode: OpusMode,
    pub bandwidth: OpusBandwidth,
    pub frame_size: OpusFrameSize,
    pub stereo: bool,
    pub packing: FramePacking,
}

impl Toc {
    /// Decodes an RFC 6716 §3.1 TOC byte.
    #[inline]
    pub const fn parse(byte: u8) -> Self {
        use FramePacking::{Arbitrary, Single, TwoEqual, TwoVariable};
        let config = byte >> 3;
        let (mode, bandwidth, frame_size) = decode_config(config);
        let packing = [Single, TwoEqual, TwoVariable, Arbitrary][(byte & 0x03) as usize];
        Self {
            config,
            mode,
            bandwidth,
            frame_size,
            stereo: (byte & 0x04) != 0,
            packing,
        }
    }

    /// Returns the channel count indicated by the stereo flag (`1` or `2`).
    pub const fn channels(self) -> u8 {
        if self.stereo { 2 } else { 1 }
    }

    /// Re-encodes the TOC fields back into a single RFC 6716 TOC byte.
    pub const fn to_byte(self) -> u8 {
        ((self.config & 0x1F) << 3) | ((self.stereo as u8) << 2) | self.packing.code()
    }
}

/// Parsed RFC 6716 §3.2 Opus packet borrowing frame and padding slices directly from the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpusPacket<'a> {
    pub toc: Toc,
    pub is_vbr: bool,
    pub has_padding: bool,
    pub padding: &'a [u8],
    frames: [&'a [u8]; MAX_FRAMES_PER_PACKET],
    frame_count: u8,
}

impl<'a> OpusPacket<'a> {
    /// Parses a complete, non-self-delimiting RFC 6716 Opus packet without allocating.
    pub fn parse(packet: &'a [u8]) -> Result<Self, OpusError> {
        let (&toc_byte, rest) = packet.split_first().ok_or(OpusError::EmptyPacket)?;
        let toc = Toc::parse(toc_byte);
        let mut frames = [EMPTY; MAX_FRAMES_PER_PACKET];
        let (frame_count, is_vbr, has_padding, padding) = match toc.packing {
            FramePacking::Single => {
                parse_cbr(rest, 1, &mut frames)?;
                (1, false, false, EMPTY)
            }
            FramePacking::TwoEqual => {
                parse_cbr(rest, 2, &mut frames)?;
                (2, false, false, EMPTY)
            }
            FramePacking::TwoVariable => {
                parse_vbr(rest, 2, &mut frames)?;
                (2, true, false, EMPTY)
            }
            FramePacking::Arbitrary => parse_code3(toc, rest, &mut frames)?,
        };
        Ok(Self {
            toc,
            is_vbr,
            has_padding,
            padding,
            frames,
            frame_count,
        })
    }

    /// Returns the slice of frame payloads (`1..=48`; empty slices denote DTX frames).
    pub fn frames(&self) -> &[&'a [u8]] {
        &self.frames[..usize::from(self.frame_count)]
    }

    /// Returns the number of frames in the packet (`1..=48`).
    pub const fn frame_count(&self) -> usize {
        self.frame_count as usize
    }

    /// Returns the total packet duration in 48 kHz samples per channel (`120..=5_760`).
    pub const fn total_samples_48k(&self) -> u16 {
        self.frame_count as u16 * self.toc.frame_size.samples_48k()
    }
}

/// Parses a complete, non-self-delimiting RFC 6716 Opus packet without allocating.
#[inline]
pub fn parse_packet(packet: &[u8]) -> Result<OpusPacket<'_>, OpusError> {
    OpusPacket::parse(packet)
}

const fn decode_config(cfg: u8) -> (OpusMode, OpusBandwidth, OpusFrameSize) {
    use OpusBandwidth::{Fullband, Mediumband, Narrowband, SuperWideband, Wideband};
    use OpusFrameSize::{Ms2_5, Ms5, Ms10, Ms20, Ms40, Ms60};
    let i = cfg as usize;
    match cfg {
        0..=11 => (
            OpusMode::Silk,
            [Narrowband, Mediumband, Wideband][i >> 2],
            [Ms10, Ms20, Ms40, Ms60][i & 3],
        ),
        12..=15 => (
            OpusMode::Hybrid,
            [SuperWideband, Fullband][(i >> 1) & 1],
            [Ms10, Ms20][i & 1],
        ),
        _ => (
            OpusMode::Celt,
            [Narrowband, Wideband, SuperWideband, Fullband][(i >> 2) & 3],
            [Ms2_5, Ms5, Ms10, Ms20][i & 3],
        ),
    }
}

fn parse_code3<'a>(
    toc: Toc,
    rest: &'a [u8],
    frames: &mut [&'a [u8]; MAX_FRAMES_PER_PACKET],
) -> Result<(u8, bool, bool, &'a [u8]), OpusError> {
    let (&header, after) = rest.split_first().ok_or(OpusError::TruncatedPacket)?;
    let is_vbr = (header & 0x80) != 0;
    let has_padding = (header & 0x40) != 0;
    let count = usize::from(header & 0x3F);
    if count == 0 || count > MAX_FRAMES_PER_PACKET {
        return Err(OpusError::InvalidFrameCount);
    }
    if count as u32 * u32::from(toc.frame_size.samples_48k()) > MAX_PACKET_SAMPLES_48K {
        return Err(OpusError::PacketTooLong);
    }
    let (body, padding) = if has_padding {
        parse_padding(after)?
    } else {
        (after, EMPTY)
    };
    if is_vbr {
        parse_vbr(body, count, frames)?;
    } else {
        parse_cbr(body, count, frames)?;
    }
    Ok((count as u8, is_vbr, has_padding, padding))
}

fn parse_cbr<'a>(
    mut body: &'a [u8],
    count: usize,
    frames: &mut [&'a [u8]],
) -> Result<(), OpusError> {
    if body.len() % count != 0 {
        return Err(OpusError::InvalidFrameLength);
    }
    let len = body.len() / count;
    if len > MAX_FRAME_BYTES {
        return Err(OpusError::FrameTooLarge);
    }
    for dst in &mut frames[..count] {
        (*dst, body) = body.split_at(len);
    }
    Ok(())
}

fn parse_vbr<'a>(
    mut body: &'a [u8],
    count: usize,
    frames: &mut [&'a [u8]],
) -> Result<(), OpusError> {
    let mut sizes = [0usize; MAX_FRAMES_PER_PACKET];
    let mut total = 0usize;
    for slot in &mut sizes[..count - 1] {
        (*slot, body) = parse_frame_len(body)?;
        total += *slot;
        if total > body.len() {
            return Err(OpusError::TruncatedPacket);
        }
    }
    let last = body.len() - total;
    if last > MAX_FRAME_BYTES {
        return Err(OpusError::FrameTooLarge);
    }
    sizes[count - 1] = last;
    for (dst, &len) in frames[..count].iter_mut().zip(&sizes[..count]) {
        (*dst, body) = body.split_at(len);
    }
    Ok(())
}

fn parse_padding(rest: &[u8]) -> Result<(&[u8], &[u8]), OpusError> {
    let (mut head, mut pad) = (0usize, 0usize);
    loop {
        if head + pad >= rest.len() {
            return Err(OpusError::TruncatedPacket);
        }
        let byte = rest[head];
        head += 1;
        let extra = usize::from(if byte == 255 { 254 } else { byte });
        if rest.len() - head - pad < extra {
            return Err(OpusError::TruncatedPacket);
        }
        pad += extra;
        if byte != 255 {
            break;
        }
    }
    let split = rest.len() - pad;
    Ok((&rest[head..split], &rest[split..]))
}

fn parse_frame_len(data: &[u8]) -> Result<(usize, &[u8]), OpusError> {
    let (&first, rest) = data.split_first().ok_or(OpusError::TruncatedPacket)?;
    if first < 252 {
        return Ok((usize::from(first), rest));
    }
    let (&second, rest) = rest.split_first().ok_or(OpusError::TruncatedPacket)?;
    Ok((usize::from(second) * 4 + usize::from(first), rest))
}
