//! Media Foundation failures as text a person reads, outlined (`#[cold]`) off the hot paths.

/// A Media Foundation call's failure as text: outlined so each `map_err` site stays one call.
#[cold]
#[inline(never)]
pub(super) fn mf_message(e: windows::core::Error) -> String {
    e.message()
}

/// What a failed open means to someone looking at a clip that won't play.
#[cold]
#[inline(never)]
pub(super) fn open_error(e: windows::core::Error) -> String {
    match e.code().0 as u32 {
        0xC00D_36C4 => "Media Foundation can't read this format".into(),
        0x8007_0002 | 0x8007_0003 | 0xC00D_001A => "the clip wasn't found".into(),
        0x8007_0005 => "access to the clip was denied".into(),
        // NS_E_SERVER_NOT_FOUND is what the network source answers for a refused connection.
        0x8007_2EE7 | 0x8007_2EFD | 0x8007_2EFE | 0xC00D_2EE7 | 0xC00D_0035 => "the clip's server couldn't be reached".into(),
        // MF_E_INVALIDREQUEST from the byte stream: an mp4 cut short, its index never reached.
        0xC00D_36E5 => "the clip is incomplete or damaged".into(),
        _ => format!("Media Foundation couldn't open the clip: {} ({:#010x})", e.message(), e.code().0),
    }
}

#[cold]
#[inline(never)]
pub(in super::super) fn no_decoder(e: windows::core::Error, what: &str) -> String {
    match e.code().0 as u32 {
        // MF_E_TOPO_CODEC_NOT_FOUND, MF_E_INVALIDMEDIATYPE
        0xC00D_5212 | 0xC00D_36B4 => format!("no {what} decoder for this codec (Media Foundation has none installed)"),
        _ => format!("can't decode the {what}: {}", e.message()),
    }
}
