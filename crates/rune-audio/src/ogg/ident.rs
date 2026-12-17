//! Ogg stream identification and BOS identification-header parsing for Opus, Vorbis, and FLAC.

use crate::error::{AudioError, DecodeLimits};
use crate::flac::{FlacStreamInfo, parse_stream_info};

use super::{OggPacketReader, parse_page};

/// Codec identified from an Ogg logical bitstream's beginning-of-stream identification packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OggCodec {
    /// Opus (`OpusHead`, RFC 7845).
    Opus,
    /// Vorbis (`\x01vorbis`, Vorbis I).
    Vorbis,
    /// Native FLAC encapsulated in Ogg (`\x7fFLAC`, RFC 9639 §10).
    Flac,
    /// Unrecognized payload signature.
    Unknown,
}

/// Parsed RFC 7845 §5.1 `OpusHead` identification header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OpusHead {
    /// Encapsulation version (`1..=15`; major version `0`).
    pub version: u8,
    /// Output channel count (`1..=255`).
    pub channels: u8,
    /// Leading 48 kHz samples to discard before playback.
    pub pre_skip: u16,
    /// Original input sample rate in hertz (informational; Opus decodes at 48 kHz).
    pub input_sample_rate: u32,
    /// Output gain in Q7.8 dB.
    pub output_gain: i16,
    /// Channel mapping family (`0` = mono/stereo RTP mapping).
    pub channel_mapping_family: u8,
}

/// Parsed Vorbis I §4.2.2 identification header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VorbisHead {
    /// Channel count (`1..=255`).
    pub channels: u8,
    /// Sample rate in hertz.
    pub sample_rate: u32,
    /// Maximum bitrate hint (bits per second).
    pub bitrate_maximum: i32,
    /// Nominal bitrate hint (bits per second).
    pub bitrate_nominal: i32,
    /// Minimum bitrate hint (bits per second).
    pub bitrate_minimum: i32,
    /// Short-window block size (`64..=8192`).
    pub blocksize_0: u16,
    /// Long-window block size (`blocksize_0..=8192`).
    pub blocksize_1: u16,
}

/// Stream summary derived from the first beginning-of-stream packet in an Ogg container.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OggStreamInfo {
    /// Logical bitstream serial number.
    pub serial: u32,
    /// Codec identified from the BOS packet.
    pub codec: OggCodec,
    /// Output sample rate in hertz (`48_000` for Opus), when known.
    pub sample_rate: Option<u32>,
    /// Channel count, when known.
    pub channels: Option<u16>,
    /// Bits per sample, when known (FLAC-in-Ogg).
    pub bits_per_sample: Option<u16>,
    /// Parsed `OpusHead` header when `codec == OggCodec::Opus`.
    pub opus: Option<OpusHead>,
    /// Parsed Vorbis identification header when `codec == OggCodec::Vorbis`.
    pub vorbis: Option<VorbisHead>,
    /// Parsed FLAC `STREAMINFO` when `codec == OggCodec::Flac`.
    pub flac: Option<FlacStreamInfo>,
}


/// Identifies the codec of an Ogg beginning-of-stream packet from its magic signature.
#[inline]
pub fn identify_packet(packet: &[u8]) -> OggCodec {
    if packet.starts_with(b"OpusHead") {
        OggCodec::Opus
    } else if packet.starts_with(b"\x01vorbis") {
        OggCodec::Vorbis
    } else if packet.starts_with(b"\x7fFLAC") {
        OggCodec::Flac
    } else {
        OggCodec::Unknown
    }
}

/// Parses an RFC 7845 §5.1 `OpusHead` packet.
pub fn parse_opus_head(packet: &[u8]) -> Result<OpusHead, AudioError> {
    if packet.len() < 19 {
        return Err(AudioError::InvalidHeader);
    }
    if !packet.starts_with(b"OpusHead") {
        return Err(AudioError::InvalidSignature);
    }
    let version = packet[8];
    if version == 0 || (version & 0xF0) != 0 {
        return Err(AudioError::UnsupportedFormat);
    }
    let channels = packet[9];
    let channel_mapping_family = packet[18];
    if channels == 0 {
        return Err(AudioError::InvalidHeader);
    }
    if channel_mapping_family == 0 {
        if channels > 2 {
            return Err(AudioError::InvalidHeader);
        }
    } else {
        if channel_mapping_family == 1 && channels > 8 {
            return Err(AudioError::InvalidHeader);
        }
        let ch = usize::from(channels);
        if packet.len() < 21 + ch {
            return Err(AudioError::InvalidHeader);
        }
        let stream_count = packet[19];
        let coupled_count = packet[20];
        let total_decoded = u16::from(stream_count) + u16::from(coupled_count);
        if stream_count == 0 || coupled_count > stream_count || total_decoded > 255 {
            return Err(AudioError::InvalidHeader);
        }
        for &index in &packet[21..21 + ch] {
            if index != 255 && u16::from(index) >= total_decoded {
                return Err(AudioError::InvalidHeader);
            }
        }
    }
    Ok(OpusHead {
        version,
        channels,
        pre_skip: u16::from_le_bytes([packet[10], packet[11]]),
        input_sample_rate: u32::from_le_bytes([packet[12], packet[13], packet[14], packet[15]]),
        output_gain: i16::from_le_bytes([packet[16], packet[17]]),
        channel_mapping_family,
    })
}

/// Parses a Vorbis I §4.2.2 identification header packet.
pub fn parse_vorbis_head(packet: &[u8]) -> Result<VorbisHead, AudioError> {
    if packet.len() != 30 {
        return Err(AudioError::InvalidHeader);
    }
    if !packet.starts_with(b"\x01vorbis") {
        return Err(AudioError::InvalidSignature);
    }
    let version = u32::from_le_bytes([packet[7], packet[8], packet[9], packet[10]]);
    if version != 0 {
        return Err(AudioError::UnsupportedFormat);
    }
    let channels = packet[11];
    let sample_rate = u32::from_le_bytes([packet[12], packet[13], packet[14], packet[15]]);
    let bs0_exp = packet[28] & 0x0F;
    let bs1_exp = packet[28] >> 4;
    if channels == 0
        || sample_rate == 0
        || !(6..=13).contains(&bs0_exp)
        || !(6..=13).contains(&bs1_exp)
        || bs0_exp > bs1_exp
        || (packet[29] & 0x01) == 0
    {
        return Err(AudioError::InvalidHeader);
    }
    Ok(VorbisHead {
        channels,
        sample_rate,
        bitrate_maximum: i32::from_le_bytes([packet[16], packet[17], packet[18], packet[19]]),
        bitrate_nominal: i32::from_le_bytes([packet[20], packet[21], packet[22], packet[23]]),
        bitrate_minimum: i32::from_le_bytes([packet[24], packet[25], packet[26], packet[27]]),
        blocksize_0: 1u16 << bs0_exp,
        blocksize_1: 1u16 << bs1_exp,
    })
}

pub(crate) fn parse_ogg_flac_head(packet: &[u8]) -> Result<FlacStreamInfo, AudioError> {
    if packet.len() < 51 {
        return Err(AudioError::InvalidHeader);
    }
    if !packet.starts_with(b"\x7fFLAC") || packet[5] != 1 || &packet[9..13] != b"fLaC" {
        return Err(AudioError::InvalidHeader);
    }
    let block_type = packet[13] & 0x7F;
    let len = u32::from_be_bytes([0, packet[14], packet[15], packet[16]]) as usize;
    if block_type != 0 || len != 34 {
        return Err(AudioError::InvalidHeader);
    }
    parse_stream_info(&packet[17..51])
}

/// Probes the first logical bitstream in an Ogg container using [`DecodeLimits::default`].
pub fn probe_ogg(bytes: &[u8]) -> Result<OggStreamInfo, AudioError> {
    probe_ogg_with_limits(bytes, &DecodeLimits::default())
}

/// Probes the first logical bitstream in an Ogg container, enforcing `limits.max_bytes`.
pub fn probe_ogg_with_limits(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<OggStreamInfo, AudioError> {
    if bytes.is_empty() {
        return Err(AudioError::MissingData);
    }
    let (first_page, _) = parse_page(bytes)?;
    if !first_page.is_bos() {
        return Err(AudioError::InvalidChunk);
    }
    let target_serial = first_page.serial;
    let mut reader = OggPacketReader::with_limits(bytes, *limits);
    while let Some(pkt) = reader.next_packet()? {
        if pkt.serial != target_serial || !pkt.is_bos {
            continue;
        }
        let codec = identify_packet(&pkt.data);
        let mut info = OggStreamInfo {
            serial: pkt.serial,
            codec,
            sample_rate: None,
            channels: None,
            bits_per_sample: None,
            opus: None,
            vorbis: None,
            flac: None,
        };
        match codec {
            OggCodec::Opus => {
                let head = parse_opus_head(&pkt.data)?;
                info.sample_rate = Some(48_000);
                info.channels = Some(u16::from(head.channels));
                info.opus = Some(head);
            }
            OggCodec::Vorbis => {
                let head = parse_vorbis_head(&pkt.data)?;
                info.sample_rate = Some(head.sample_rate);
                info.channels = Some(u16::from(head.channels));
                info.vorbis = Some(head);
            }
            OggCodec::Flac => {
                let flac = parse_ogg_flac_head(&pkt.data)?;
                info.sample_rate = Some(flac.sample_rate);
                info.channels = Some(flac.channels);
                info.bits_per_sample = Some(flac.bits_per_sample);
                info.flac = Some(flac);
            }
            OggCodec::Unknown => {}
        }
        return Ok(info);
    }
    Err(AudioError::MissingData)
}
