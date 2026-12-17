//! Magic-byte container and codec format detection.

/// Audio container or elementary-stream format identified by leading magic bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AudioFormat {
    /// RIFF `WAVE` or EBU Tech 3306 `RF64` `WAVE` container.
    Wav,
    /// IFF `AIFF` or `AIFF-C` container (`FORM`...`AIFF` / `AIFC`).
    Aiff,
    /// Native RFC 9639 FLAC stream (`fLaC`).
    Flac,
    /// RFC 3533 Ogg container (`OggS`).
    Ogg,
    /// EBML container (Matroska / WebM, `0x1A 0x45 0xDF 0xA3`).
    Ebml,
    /// MPEG Layer III stream with an `ID3` tag or valid MPEG-1/2/2.5 Layer III frame sync.
    Mp3,
    /// ISO Base Media File Format container (`ftyp` box, such as `.m4a` or `.mp4`).
    Mp4,
    /// MPEG-2/MPEG-4 ADTS-framed AAC elementary stream.
    Aac,
    /// Format could not be identified from its leading bytes.
    Unknown,
}

/// Detects the [`AudioFormat`] of `bytes` from its leading magic bytes without allocating.
#[inline]
pub fn probe(bytes: &[u8]) -> AudioFormat {
    if is_wav(bytes) {
        return AudioFormat::Wav;
    }
    if is_aiff(bytes) {
        return AudioFormat::Aiff;
    }
    if bytes.starts_with(b"fLaC") {
        return AudioFormat::Flac;
    }
    if bytes.starts_with(b"OggS") {
        return AudioFormat::Ogg;
    }
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return AudioFormat::Ebml;
    }
    if is_mp4(bytes) {
        return AudioFormat::Mp4;
    }
    if is_mp3(bytes) {
        return AudioFormat::Mp3;
    }
    if is_adts(bytes) {
        return AudioFormat::Aac;
    }
    AudioFormat::Unknown
}

#[inline]
fn is_wav(bytes: &[u8]) -> bool {
    bytes.len() >= 12
        && (&bytes[..4] == b"RIFF" || &bytes[..4] == b"RF64")
        && &bytes[8..12] == b"WAVE"
}

#[inline]
fn is_aiff(bytes: &[u8]) -> bool {
    bytes.len() >= 12
        && &bytes[..4] == b"FORM"
        && (&bytes[8..12] == b"AIFF" || &bytes[8..12] == b"AIFC")
}

#[inline]
fn is_mp4(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return false;
    }
    let size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    size == 0 || size == 1 || size >= 12
}

#[inline]
fn is_mp3(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"ID3") {
        return true;
    }
    if bytes.len() < 2 {
        return false;
    }
    // 11-bit frame sync, non-reserved MPEG version (!= 0b01), Layer III (0b01).
    let b0 = bytes[0];
    let b1 = bytes[1];
    if b0 != 0xFF || (b1 & 0xE0) != 0xE0 || (b1 & 0x18) == 0x08 || (b1 & 0x06) != 0x02 {
        return false;
    }
    if bytes.len() >= 3 {
        let b2 = bytes[2];
        // Reject forbidden bitrate index (0xF) and reserved sample-rate index (0x3).
        if (b2 & 0xF0) == 0xF0 || (b2 & 0x0C) == 0x0C {
            return false;
        }
    }
    true
}

#[inline]
fn is_adts(bytes: &[u8]) -> bool {
    bytes.len() >= crate::aac::ADTS_HEADER_LEN
        && bytes[0] == 0xFF
        && (bytes[1] & 0xF6) == 0xF0
        && crate::aac::AdtsHeader::parse(bytes).is_ok()
}
