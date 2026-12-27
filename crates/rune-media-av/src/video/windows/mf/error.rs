//! Media Foundation failures as text a person reads, outlined (`#[cold]`) off the hot paths.

use crate::win_com::{HResult, hr_message};

/// A Media Foundation call's failure as text: outlined so each `map_err` site stays one call.
#[cold]
#[inline(never)]
pub(super) fn mf_message(e: HResult) -> String {
    hr_message(e)
}

/// Diagnostic returned for `MF_E_UNSUPPORTED_BYTESTREAM_TYPE` (`0xC00D_36C4`).
pub(super) const UNSUPPORTED_FORMAT: &str = "Media Foundation can't read this format";

/// Whether `err` reports a container or audio codec Media Foundation cannot read.
#[cfg(not(feature = "ogg-audio"))]
pub(super) fn is_unsupported_audio_error(err: &str) -> bool {
    err == UNSUPPORTED_FORMAT || err.starts_with("no audio decoder for this codec")
}

/// What a failed open means to someone looking at a clip that won't play.
#[cold]
#[inline(never)]
pub(super) fn open_error(e: HResult) -> String {
    match e.code() as u32 {
        0xC00D_36C4 => UNSUPPORTED_FORMAT.into(),
        0x8007_0002 | 0x8007_0003 | 0xC00D_001A => "the clip wasn't found".into(),
        0x8007_0005 => "access to the clip was denied".into(),
        // NS_E_SERVER_NOT_FOUND is what the network source answers for a refused connection.
        0x8007_2EE7 | 0x8007_2EFD | 0x8007_2EFE | 0xC00D_2EE7 | 0xC00D_0035 => "the clip's server couldn't be reached".into(),
        // MF_E_INVALIDREQUEST from the byte stream: an mp4 cut short, its index never reached.
        0xC00D_36E5 => "the clip is incomplete or damaged".into(),
        _ => format!("Media Foundation couldn't open the clip: {} ({:#010x})", hr_message(e), e.code()),
    }
}

#[cold]
#[inline(never)]
pub(in super::super) fn no_decoder(e: HResult, what: &str) -> String {
    match e.code() as u32 {
        // MF_E_TOPO_CODEC_NOT_FOUND, MF_E_INVALIDMEDIATYPE
        0xC00D_5212 | 0xC00D_36B4 => format!("no {what} decoder for this codec (Media Foundation has none installed)"),
        _ => format!("can't decode the {what}: {}", hr_message(e)),
    }
}
