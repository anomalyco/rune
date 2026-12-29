//! Foreign audio fallback on Windows (`ogg-audio`): when Media Foundation cannot read a local
//! file, `file://` URL, or in-memory [`MediaStream`](crate::video::MediaStream) — such as Ogg
//! Vorbis, Ogg Opus, or WebM/Matroska Vorbis/Opus without optional OS codec extensions — decode
//! it in Rust via [`crate::video::foreign::Wav`] and open the resulting private temporary PCM WAV
//! with Media Foundation.

use super::{Decode, Library, Opened, Target};
use crate::video::Kind;
#[cfg(feature = "ogg-audio")]
use crate::video::foreign;
#[cfg(feature = "ogg-audio")]
use crate::win_com::wide_os_nul;
#[cfg(feature = "ogg-audio")]
use std::io::Read as _;
#[cfg(feature = "ogg-audio")]
use std::path::{Path, PathBuf};

/// Container extensions that `ogg-audio` can decode in Rust when Media Foundation cannot read
/// them (Ogg Vorbis/Opus and WebM/Matroska Vorbis/Opus).
fn is_foreign_audio_ext(ext: &str) -> bool {
    const EXTS: &[&str] = &["ogg", "oga", "opus", "webm", "weba", "mka", "mkv"];
    EXTS.iter().any(|&e| ext.eq_ignore_ascii_case(e))
}

fn target_is_foreign_audio(target: &Target) -> bool {
    match target {
        Target::Local { ext, .. } | Target::Stream { ext, .. } => is_foreign_audio_ext(ext),
        Target::Remote(_) => false,
    }
}

/// Opens an audio-only `target` with Media Foundation, falling back to Rust decoding via
/// `rune-audio` (when `ogg-audio` is enabled) if Media Foundation cannot resolve the container or
/// negotiate an audio decoder.
pub(in super::super) fn open_audio(
    lib: &'static Library,
    target: &Target,
) -> Result<Opened, String> {
    open_audio_with_cancel(lib, target, crate::video::ReadCancel::new())
}

pub(in super::super) fn open_audio_with_cancel(
    lib: &'static Library,
    target: &Target,
    cancel: crate::video::ReadCancel,
) -> Result<Opened, String> {
    let native = lib
        .resolve_with_cancel(target, cancel)
        .and_then(|source| super::open(lib, source, Kind::Audio, Decode::Cpu, true));
    let err = match native {
        Ok(opened) => return Ok(opened),
        Err(err) => err,
    };
    #[cfg(feature = "ogg-audio")]
    {
        let sniff = !target_is_foreign_audio(target);
        match open_foreign(lib, target, sniff) {
            Ok(Some(opened)) => return Ok(opened),
            // Ogg or WebM that didn't decode: say why, not that Media Foundation rejected it.
            Err(decode_err) => return Err(decode_err),
            Ok(None) => {}
        }
        Err(err)
    }
    #[cfg(not(feature = "ogg-audio"))]
    {
        Err(hint_ogg_audio_feature(target, err))
    }
}

#[cfg(not(feature = "ogg-audio"))]
fn hint_ogg_audio_feature(target: &Target, err: String) -> String {
    if target_is_foreign_audio(target) && super::error::is_unsupported_audio_error(&err) {
        format!("{err} (enable the `ogg-audio` feature to decode Ogg/WebM audio in Rust)")
    } else {
        err
    }
}

#[cfg(feature = "ogg-audio")]
fn open_foreign(
    lib: &'static Library,
    target: &Target,
    sniff: bool,
) -> Result<Option<Opened>, String> {
    let Some(bytes) = read_target_bytes(target, sniff)? else {
        return Ok(None);
    };
    open_decoded_wav(lib, bytes).map(Some)
}

#[cfg(feature = "ogg-audio")]
fn open_decoded_wav(lib: &'static Library, bytes: Vec<u8>) -> Result<Opened, String> {
    let wav = foreign::Wav::decode(bytes)?;
    let target = wav_target(wav.path());
    let source = lib.resolve(&target)?;
    let mut opened = super::open(lib, source, Kind::Audio, Decode::Cpu, true)?;
    opened.reader.keep_decoded(wav);
    Ok(opened)
}

/// Reads the compressed bytes of a validated local file or in-memory stream. When `sniff` is
/// `true`, only the first 4 magic bytes are read up front so non-Ogg/non-EBML failures never load
/// the whole clip into memory, and read errors return `Ok(None)` so Media Foundation's original
/// error stands.
#[cfg(feature = "ogg-audio")]
fn read_target_bytes(target: &Target, sniff: bool) -> Result<Option<Vec<u8>>, String> {
    match target {
        Target::Local { path, .. } => read_local_bytes(&wide_nul_to_path(path), sniff),
        Target::Stream { stream, .. } if !stream.is_live() => read_stream_bytes(stream, sniff),
        Target::Stream { .. } => Ok(None),
        Target::Remote(_) => Ok(None),
    }
}

#[cfg(feature = "ogg-audio")]
fn read_local_bytes(path: &Path, sniff: bool) -> Result<Option<Vec<u8>>, String> {
    if !sniff {
        return std::fs::read(path)
            .map(Some)
            .map_err(|e| format!("can't read {}: {e}", path.display()));
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return Ok(None);
    };
    let mut head = [0u8; 4];
    let Ok(n) = read_prefix(&mut file, &mut head) else {
        return Ok(None);
    };
    if !foreign::sniff(&head[..n]) {
        return Ok(None);
    }
    let mut bytes = Vec::from(&head[..n]);
    if file.read_to_end(&mut bytes).is_err() {
        return Ok(None);
    }
    Ok(Some(bytes))
}

#[cfg(feature = "ogg-audio")]
fn read_stream_bytes(
    stream: &crate::video::MediaStream,
    sniff: bool,
) -> Result<Option<Vec<u8>>, String> {
    if !sniff {
        return stream
            .read_to_end()
            .map(Some)
            .map_err(|e| format!("can't read the media stream: {e}"));
    }
    let mut head = [0u8; 4];
    let mut filled = 0usize;
    while filled < head.len() {
        match stream.read_at(filled as u64, &mut head[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n.min(head.len() - filled),
            Err(_) => return Ok(None),
        }
    }
    if !foreign::sniff(&head[..filled]) {
        return Ok(None);
    }
    Ok(stream.read_to_end().ok())
}

#[cfg(feature = "ogg-audio")]
fn read_prefix(file: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

#[cfg(feature = "ogg-audio")]
fn wide_nul_to_path(wide: &[u16]) -> PathBuf {
    use std::os::windows::ffi::OsStringExt as _;
    let trimmed = wide.strip_suffix(&[0]).unwrap_or(wide);
    PathBuf::from(std::ffi::OsString::from_wide(trimmed))
}

#[cfg(feature = "ogg-audio")]
fn wav_target(path: &Path) -> Target {
    let plain = strip_verbatim_disk(path);
    Target::Local { path: wide_os_nul(plain.as_os_str()), ext: "wav".into() }
}

/// Strips the `\\?\` verbatim prefix that `std::fs::canonicalize` adds to a plain local disk path
/// (`\\?\X:\...`) when the stripped path fits under Win32 `MAX_PATH` (260 UTF-16 code units,
/// including NUL), so `MFCreateFile` receives a standard drive path while long paths stay
/// verbatim.
#[cfg(feature = "ogg-audio")]
fn strip_verbatim_disk(path: &Path) -> &Path {
    const MAX_PATH_UTF16: usize = 260;
    let Some(raw) = path.to_str() else { return path };
    let Some(rest) = raw.strip_prefix(r"\\?\") else { return path };
    let bytes = rest.as_bytes();
    let is_disk = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes[2] == b'\\';
    if is_disk && rest.encode_utf16().count() + 1 <= MAX_PATH_UTF16 {
        Path::new(rest)
    } else {
        path
    }
}

#[cfg(test)]
#[path = "foreign_tests.rs"]
mod tests;
