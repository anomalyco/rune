//! Container chapter marker parsing and [`Player::chapters`].
//!
//! Reads embedded chapter markers with bounded, zero-dependency, pure-Rust parsing for local
//! files, local `file://` URLs, and in-memory [`MediaStream`]s without scanning media payloads
//! (`mdat` or Matroska `Cluster`s):
//!
//! - **MP4 / MOV / M4A / M4B:** QuickTime `tref`/`chap` chapter tracks (with `end` times, UTF-8
//!   and BOM-marked UTF-16 titles) and Nero `moov`/`udta`/`chpl` boxes (versions 0 and 1).
//! - **Matroska / WebM:** EBML `Chapters` (inline or via `SeekHead`), honoring default/hidden
//!   edition flags and hidden/enabled chapter atom flags.
//! - **Ogg (Vorbis, Opus, FLAC, Theora):** `CHAPTERnnn` / `CHAPTERnnnNAME` Vorbis comments.
//!
//! On macOS and iOS, `macos::probe` also falls back to AVFoundation's `chapterMetadataGroups`
//! when the container parser returns no chapters (for example on remote `http(s)://` URLs).

#![forbid(unsafe_code)]

mod mkv_ogg;
#[cfg(test)]
mod tests;

use super::{Kind, MediaSource, MediaStream, Player, Shared, playback_enabled};
use crate::lock::lock;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::fs::File;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::io::{Read as _, Seek as _, SeekFrom};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::path::Path;
use std::sync::{Arc, Weak};

/// Maximum number of chapters returned for one media source.
pub(super) const MAX_CHAPTERS: usize = 4096;
/// Total byte budget across all reads while scanning one source.
const MAX_TOTAL_READ_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum number of random-access read operations while scanning one source.
const MAX_READ_OPS: usize = 16_384;
/// Maximum size of a single MP4 sample-table, `chpl`, or Matroska `SeekHead` box loaded in memory.
pub(super) const MAX_TABLE_BYTES: usize = 1024 * 1024;
/// Maximum byte length of one QuickTime chapter title sample.
const MAX_TITLE_BYTES: usize = 4096;
/// Maximum number of `trak` boxes inspected inside one MP4 `moov`.
const MAX_MP4_TRACKS: usize = 64;
/// Maximum number of sibling boxes inspected in one MP4 container level.
const MAX_MP4_BOXES: usize = 256;

/// A chapter marker embedded in a media container, in seconds on the same clock as
/// [`Player::duration`] and [`Player::seek`].
///
/// Additional fields may be added over time (`#[non_exhaustive]`).
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct Chapter {
    /// Chapter start time in seconds (finite and non-negative).
    pub start: f64,
    /// Chapter end time in seconds when reported by the container and `>= start`.
    pub end: Option<f64>,
    /// Chapter title (empty when the container omits a title).
    pub title: String,
}

impl Player {
    /// Returns chapter markers embedded in this clip, sorted by [`Chapter::start`] in seconds on
    /// the same clock as [`duration`](Self::duration) and [`seek`](Self::seek).
    ///
    /// Returns an empty `Vec` before the clip opens, when the media contains no chapters, or when
    /// chapter metadata cannot be read. In windowed runs this never performs file I/O on the
    /// calling thread: chapters are parsed in the background when the clip opens and wake
    /// [`set_waker`](Self::set_waker) and views drawing the clip once available. In headless runs,
    /// [`Player::audio`] opens synchronously on the first call (matching
    /// [`duration`](Self::duration)).
    ///
    /// - **Local files, local `file://` URLs, and [`MediaSource::Stream`] (macOS, iOS, Windows,
    ///   Linux, Android):** reads MP4/MOV/M4A/M4B (QuickTime `tref`/`chap` chapter tracks and Nero
    ///   `chpl` boxes), Matroska/WebM (`Chapters`, inline or via `SeekHead`), and Ogg
    ///   (`CHAPTERnnn` / `CHAPTERnnnNAME` Vorbis comments for Vorbis, Opus, FLAC, and Theora).
    /// - **Remote `http(s)://` URLs:** macOS and iOS fall back to AVFoundation chapter metadata
    ///   groups when loaded; Windows, Linux, and Android currently return an empty `Vec` for
    ///   remote URLs (and HLS playlists).
    /// - **Web (`wasm32`):** `HTMLMediaElement` does not expose embedded container chapters, so
    ///   this currently returns an empty `Vec`.
    pub fn chapters(&self) -> Vec<Chapter> {
        if self.shared.kind == Kind::Audio && !playback_enabled() {
            self.shared.open_now();
        }
        lock(&self.shared.ctl).chapters.clone()
    }
}

/// Drops invalid timestamps, clamps invalid `end` values to `None`, sorts stably by `start`, and
/// caps the result at [`MAX_CHAPTERS`].
pub(super) fn normalize(mut chapters: Vec<Chapter>) -> Vec<Chapter> {
    chapters.retain_mut(|c| {
        if !c.start.is_finite() || c.start < 0.0 {
            return false;
        }
        if c.start == 0.0 {
            c.start = 0.0; // Normalize -0.0.
        }
        c.end = c
            .end
            .filter(|e| e.is_finite() && *e >= c.start)
            .map(|e| if e == 0.0 { 0.0 } else { e });
        true
    });
    chapters.sort_by(|a, b| a.start.total_cmp(&b.start));
    chapters.truncate(MAX_CHAPTERS);
    chapters
}

/// Whether [`read_source_chapters`] can read directly from `source` without network I/O.
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        target_os = "android",
    )),
    allow(dead_code)
)]
fn is_readable_source(source: &MediaSource) -> bool {
    match source {
        MediaSource::Stream(stream) => !stream.is_live(),
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        MediaSource::File(_) => true,
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        MediaSource::Url(url) => super::text_track::parse_file_url_to_path(url).is_some(),
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        MediaSource::File(_) | MediaSource::Url(_) => false,
    }
}

/// Stores `chapters` on `shared` (marking chapters loaded) and wakes observers when changed.
/// Call with no clip locks held.
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        target_os = "linux",
        target_os = "android",
    )),
    allow(dead_code)
)]
pub(super) fn publish(shared: &Shared, chapters: Vec<Chapter>) {
    let changed = {
        let mut c = lock(&shared.ctl);
        c.chapters_loaded = true;
        if chapters.is_empty() { false } else { c.set_chapters(chapters) }
    };
    if changed {
        shared.settle(true);
    }
}

/// Reads chapters from `source` on the calling background thread and publishes them to `weak` if
/// the clip is still alive and has not already loaded chapters.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn publish_source(weak: &Weak<Shared>, source: &MediaSource) {
    let Some(shared) = weak.upgrade() else { return };
    if lock(&shared.ctl).chapters_loaded {
        return;
    }
    drop(shared);
    let chapters = read_source_chapters(source);
    if let Some(shared) = weak.upgrade() {
        publish(&shared, chapters);
    }
}

/// Spawns a one-shot background read of `shared.source` once a clip has opened, avoiding file I/O
/// on the UI thread when a backend did not already read chapters on its own worker thread.
/// Call with no clip locks held.
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        target_os = "android",
    )),
    allow(dead_code)
)]
pub(super) fn spawn_if_needed(shared: &Arc<Shared>) {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        {
            let mut c = lock(&shared.ctl);
            if c.chapters_loaded || !c.opened() || c.failed() {
                return;
            }
            c.chapters_loaded = true;
        }
        if !is_readable_source(&shared.source) {
            return;
        }
        let source = shared.source.clone();
        let weak = Arc::downgrade(shared);
        drop(std::thread::Builder::new().name("rune-chapters".into()).spawn(move || {
            let chapters = read_source_chapters(&source);
            if let Some(shared) = weak.upgrade() {
                publish(&shared, chapters);
            }
        }));
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    let _ = shared;
}

/// Synchronously reads embedded chapters from a local file, local `file://` URL, or
/// [`MediaSource::Stream`]. Returns an empty `Vec` on unsupported sources, missing chapters, or
/// any I/O or parse error.
pub(super) fn read_source_chapters(source: &MediaSource) -> Vec<Chapter> {
    match source {
        MediaSource::Stream(stream) if !stream.is_live() => {
            let mut reader = Budgeted::new(StreamReader(stream));
            parse_container(&mut reader)
        }
        MediaSource::Stream(_) => Vec::new(),
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        MediaSource::File(path) => read_file_chapters(path),
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        MediaSource::Url(url) => super::text_track::parse_file_url_to_path(url)
            .map_or_else(Vec::new, |path| read_file_chapters(&path)),
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        MediaSource::File(_) | MediaSource::Url(_) => Vec::new(),
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn read_file_chapters(path: &Path) -> Vec<Chapter> {
    let Ok(file) = File::open(path) else { return Vec::new() };
    let Ok(meta) = file.metadata() else { return Vec::new() };
    if !meta.is_file() {
        return Vec::new();
    }
    let mut reader = Budgeted::new(FileReader { file, len: meta.len() });
    parse_container(&mut reader)
}

#[cfg(test)]
pub(super) fn parse_bytes(bytes: &[u8]) -> Vec<Chapter> {
    let mut reader = Budgeted::new(SliceReader(bytes));
    parse_container(&mut reader)
}

pub(super) trait ReadAt {
    fn len(&self) -> u64;
    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> bool;
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct FileReader {
    file: File,
    len: u64,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl ReadAt for FileReader {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> bool {
        self.file.seek(SeekFrom::Start(offset)).is_ok() && self.file.read_exact(dst).is_ok()
    }
}

struct StreamReader<'a>(&'a MediaStream);

impl ReadAt for StreamReader<'_> {
    fn len(&self) -> u64 {
        self.0.len()
    }

    fn read_exact_at(&mut self, mut offset: u64, mut dst: &mut [u8]) -> bool {
        while !dst.is_empty() {
            let Ok(n) = self.0.read_at(offset, dst) else { return false };
            if n == 0 || n > dst.len() {
                return false;
            }
            let Some(next) = offset.checked_add(n as u64) else { return false };
            offset = next;
            dst = &mut dst[n..];
        }
        true
    }
}

#[cfg(test)]
struct SliceReader<'a>(&'a [u8]);

#[cfg(test)]
impl ReadAt for SliceReader<'_> {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> bool {
        let Ok(start) = usize::try_from(offset) else { return false };
        let Some(end) = start.checked_add(dst.len()) else { return false };
        let Some(src) = self.0.get(start..end) else { return false };
        dst.copy_from_slice(src);
        true
    }
}

pub(super) struct Budgeted<R> {
    inner: R,
    pub(super) len: u64,
    bytes_left: u64,
    ops_left: usize,
}

impl<R: ReadAt> Budgeted<R> {
    fn new(inner: R) -> Self {
        let len = inner.len();
        Self { inner, len, bytes_left: MAX_TOTAL_READ_BYTES, ops_left: MAX_READ_OPS }
    }

    pub(super) fn read_exact(&mut self, offset: u64, dst: &mut [u8]) -> bool {
        if dst.is_empty() {
            return offset <= self.len;
        }
        let n = dst.len() as u64;
        if self.ops_left == 0 || n > self.bytes_left {
            return false;
        }
        if offset.checked_add(n).is_none_or(|end| end > self.len) {
            return false;
        }
        self.ops_left -= 1;
        self.bytes_left -= n;
        self.inner.read_exact_at(offset, dst)
    }

    pub(super) fn read_vec(&mut self, offset: u64, size: u64, cap: usize) -> Option<Vec<u8>> {
        let len = usize::try_from(size).ok()?;
        if len > cap {
            return None;
        }
        let mut buf = vec![0u8; len];
        self.read_exact(offset, &mut buf).then_some(buf)
    }
}

fn parse_container<R: ReadAt>(r: &mut Budgeted<R>) -> Vec<Chapter> {
    if r.len < 8 {
        return Vec::new();
    }
    let mut head = [0u8; 8];
    if !r.read_exact(0, &mut head) {
        return Vec::new();
    }
    let raw = if &head[..4] == b"OggS" {
        mkv_ogg::parse_ogg(r)
    } else if head[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        mkv_ogg::parse_matroska(r)
    } else if matches!(
        &head[4..8],
        b"ftyp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide" | b"pnot" | b"uuid" | b"pdin"
    ) {
        parse_mp4(r)
    } else {
        Vec::new()
    };
    normalize(raw)
}

fn read_box_header<R: ReadAt>(
    r: &mut Budgeted<R>,
    offset: u64,
    limit: u64,
) -> Option<([u8; 4], u64, u64)> {
    if offset.checked_add(8)? > limit {
        return None;
    }
    let mut hdr = [0u8; 8];
    if !r.read_exact(offset, &mut hdr) {
        return None;
    }
    let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let fourcc = [hdr[4], hdr[5], hdr[6], hdr[7]];
    match size32 {
        0 => Some((fourcc, offset + 8, limit)),
        1 => {
            if offset.checked_add(16)? > limit {
                return None;
            }
            let mut ext = [0u8; 8];
            if !r.read_exact(offset + 8, &mut ext) {
                return None;
            }
            let size64 = u64::from_be_bytes(ext);
            let end = offset.checked_add(size64)?;
            (size64 >= 16 && end <= limit).then_some((fourcc, offset + 16, end))
        }
        s if s >= 8 => {
            let end = offset.checked_add(u64::from(s))?;
            (end <= limit).then_some((fourcc, offset + 8, end))
        }
        _ => None,
    }
}

fn parse_mp4<R: ReadAt>(r: &mut Budgeted<R>) -> Vec<Chapter> {
    let mut pos = 0u64;
    let limit = r.len;
    let mut moov = None;
    for _ in 0..MAX_MP4_BOXES {
        let Some((kind, data, end)) = read_box_header(r, pos, limit) else { break };
        if &kind == b"moov" {
            moov = Some((data, end));
            break;
        }
        pos = end;
    }
    let Some((moov_start, moov_end)) = moov else { return Vec::new() };

    let mut chpl = Vec::new();
    let mut chap_refs: Vec<u32> = Vec::new();
    let mut tracks: Vec<(u32, u64, u64)> = Vec::new();
    let mut cur = moov_start;
    for _ in 0..MAX_MP4_BOXES {
        let Some((kind, data, end)) = read_box_header(r, cur, moov_end) else { break };
        match &kind {
            b"udta" if chpl.is_empty() => chpl = find_chpl(r, data, end),
            b"trak" if tracks.len() < MAX_MP4_TRACKS => {
                if let Some((id, mdia)) = scan_trak(r, data, end, &mut chap_refs) {
                    tracks.push((id, mdia.0, mdia.1));
                }
            }
            _ => {}
        }
        cur = end;
    }

    for chap_id in chap_refs {
        if let Some(&(_, mdia_start, mdia_end)) = tracks.iter().find(|&&(id, _, _)| id == chap_id) {
            let qt = parse_qt_chapter_track(r, mdia_start, mdia_end);
            if !qt.is_empty() {
                return qt;
            }
        }
    }
    chpl
}

fn find_chpl<R: ReadAt>(r: &mut Budgeted<R>, start: u64, limit: u64) -> Vec<Chapter> {
    let Some((data, end)) = find_child_box(r, start, limit, b"chpl") else { return Vec::new() };
    r.read_vec(data, end - data, MAX_TABLE_BYTES)
        .map_or_else(Vec::new, |buf| parse_chpl(&buf))
}

fn parse_chpl(data: &[u8]) -> Vec<Chapter> {
    let Some(&version) = data.first() else { return Vec::new() };
    let (count, mut pos) = match version {
        0 => {
            let Some(&n) = data.get(4) else { return Vec::new() };
            (usize::from(n), 5)
        }
        1 => {
            let Some(n) = be_u32(data, 5) else { return Vec::new() };
            (n as usize, 9)
        }
        _ => return Vec::new(),
    };
    let mut out = Vec::with_capacity(count.min(MAX_CHAPTERS).min(data.len() / 9));
    for _ in 0..count.min(MAX_CHAPTERS) {
        let Some(ts_100ns) = be_u64(data, pos) else { break };
        let Some(&title_len) = data.get(pos + 8) else { break };
        let text_start = pos + 9;
        let text_end = text_start + usize::from(title_len);
        let Some(bytes) = data.get(text_start..text_end) else { break };
        out.push(Chapter {
            start: ts_100ns as f64 / 10_000_000.0,
            end: None,
            title: String::from_utf8_lossy(bytes).into_owned(),
        });
        pos = text_end;
    }
    out
}

fn scan_trak<R: ReadAt>(
    r: &mut Budgeted<R>,
    start: u64,
    limit: u64,
    chap_refs: &mut Vec<u32>,
) -> Option<(u32, (u64, u64))> {
    let mut track_id = None;
    let mut mdia = None;
    let mut cur = start;
    for _ in 0..MAX_MP4_BOXES {
        let Some((kind, data, end)) = read_box_header(r, cur, limit) else { break };
        match &kind {
            b"tkhd" => {
                if let Some(buf) = r.read_vec(data, (end - data).min(24), 24) {
                    track_id = match buf.first().copied() {
                        Some(0) => be_u32(&buf, 12),
                        Some(1) => be_u32(&buf, 20),
                        _ => None,
                    };
                }
            }
            b"tref" => {
                let mut tcur = data;
                for _ in 0..MAX_MP4_BOXES {
                    let Some((tkind, tdata, tend)) = read_box_header(r, tcur, end) else { break };
                    if &tkind == b"chap"
                        && let Some(buf) = r.read_vec(tdata, tend - tdata, 1024)
                    {
                        for chunk in buf.chunks_exact(4) {
                            let id = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                            if id != 0 && chap_refs.len() < MAX_MP4_TRACKS && !chap_refs.contains(&id) {
                                chap_refs.push(id);
                            }
                        }
                    }
                    tcur = tend;
                }
            }
            b"mdia" => mdia = Some((data, end)),
            _ => {}
        }
        cur = end;
    }
    Some((track_id?, mdia?))
}

fn find_child_box<R: ReadAt>(
    r: &mut Budgeted<R>,
    start: u64,
    limit: u64,
    want: &[u8; 4],
) -> Option<(u64, u64)> {
    let mut cur = start;
    for _ in 0..MAX_MP4_BOXES {
        let (kind, data, end) = read_box_header(r, cur, limit)?;
        if &kind == want {
            return Some((data, end));
        }
        cur = end;
    }
    None
}

fn parse_qt_chapter_track<R: ReadAt>(
    r: &mut Budgeted<R>,
    mdia_start: u64,
    mdia_end: u64,
) -> Vec<Chapter> {
    let Some((mdhd_s, mdhd_e)) = find_child_box(r, mdia_start, mdia_end, b"mdhd") else {
        return Vec::new();
    };
    let Some(mdhd) = r.read_vec(mdhd_s, (mdhd_e - mdhd_s).min(24), 24) else {
        return Vec::new();
    };
    let timescale = match mdhd.first().copied() {
        Some(0) => be_u32(&mdhd, 12),
        Some(1) => be_u32(&mdhd, 20),
        _ => None,
    };
    let Some(timescale) = timescale.filter(|&ts| ts > 0) else { return Vec::new() };
    let Some((minf_s, minf_e)) = find_child_box(r, mdia_start, mdia_end, b"minf") else {
        return Vec::new();
    };
    let Some((stbl_s, stbl_e)) = find_child_box(r, minf_s, minf_e, b"stbl") else {
        return Vec::new();
    };

    let mut times: Vec<(u64, u64)> = Vec::new();
    let (mut const_size, mut sample_count) = (0u32, 0usize);
    let mut sizes: Vec<u32> = Vec::new();
    let mut stsc: Vec<(u32, u32)> = Vec::new();
    let mut chunks: Vec<u64> = Vec::new();

    let mut cur = stbl_s;
    for _ in 0..MAX_MP4_BOXES {
        let Some((kind, data, end)) = read_box_header(r, cur, stbl_e) else { break };
        match &kind {
            b"stts" => {
                if let Some(buf) = r.read_vec(data, end - data, MAX_TABLE_BYTES)
                    && let Some(entries) = be_u32(&buf, 4)
                {
                    let mut tick = 0u64;
                    'stts: for i in 0..(entries as usize).min(MAX_CHAPTERS) {
                        let (Some(cnt), Some(delta)) = (be_u32(&buf, 8 + i * 8), be_u32(&buf, 12 + i * 8)) else {
                            break;
                        };
                        let d = u64::from(delta);
                        for _ in 0..cnt {
                            if times.len() >= MAX_CHAPTERS {
                                break 'stts;
                            }
                            times.push((tick, d));
                            tick = tick.saturating_add(d);
                        }
                    }
                }
            }
            b"stsz" => {
                if let Some(buf) = r.read_vec(data, end - data, MAX_TABLE_BYTES)
                    && let (Some(cs), Some(cnt)) = (be_u32(&buf, 4), be_u32(&buf, 8))
                {
                    const_size = cs;
                    sample_count = (cnt as usize).min(MAX_CHAPTERS);
                    if cs == 0 {
                        sizes.reserve(sample_count.min(buf.len() / 4));
                        for i in 0..sample_count {
                            let Some(sz) = be_u32(&buf, 12 + i * 4) else { break };
                            sizes.push(sz);
                        }
                        sample_count = sizes.len();
                    }
                }
            }
            b"stsc" => {
                if let Some(buf) = r.read_vec(data, end - data, MAX_TABLE_BYTES)
                    && let Some(entries) = be_u32(&buf, 4)
                {
                    for i in 0..(entries as usize).min(MAX_CHAPTERS) {
                        let (Some(first), Some(spc)) = (be_u32(&buf, 8 + i * 12), be_u32(&buf, 12 + i * 12)) else {
                            break;
                        };
                        if first > 0 {
                            stsc.push((first, spc));
                        }
                    }
                }
            }
            b"stco" => {
                if let Some(buf) = r.read_vec(data, end - data, MAX_TABLE_BYTES)
                    && let Some(entries) = be_u32(&buf, 4)
                {
                    for i in 0..(entries as usize).min(MAX_CHAPTERS) {
                        let Some(off) = be_u32(&buf, 8 + i * 4) else { break };
                        chunks.push(u64::from(off));
                    }
                }
            }
            b"co64" => {
                if let Some(buf) = r.read_vec(data, end - data, MAX_TABLE_BYTES)
                    && let Some(entries) = be_u32(&buf, 4)
                {
                    for i in 0..(entries as usize).min(MAX_CHAPTERS) {
                        let Some(off) = be_u64(&buf, 8 + i * 8) else { break };
                        chunks.push(off);
                    }
                }
            }
            _ => {}
        }
        cur = end;
    }

    let total = times.len().min(sample_count);
    if total == 0 || stsc.is_empty() || chunks.is_empty() {
        return Vec::new();
    }

    let scale = f64::from(timescale);
    let mut out = Vec::with_capacity(total);
    let (mut sample_idx, mut stsc_idx) = (0usize, 0usize);
    'chunks: for (ci, &chunk_off) in chunks.iter().enumerate() {
        let chunk_num = (ci as u32).saturating_add(1);
        while stsc_idx + 1 < stsc.len() && stsc[stsc_idx + 1].0 <= chunk_num {
            stsc_idx += 1;
        }
        let mut off = chunk_off;
        for _ in 0..stsc[stsc_idx].1 {
            if sample_idx >= total {
                break 'chunks;
            }
            let sz = if const_size != 0 { const_size } else { sizes[sample_idx] };
            let title = read_qt_title(r, off, sz);
            let (start_tick, delta) = times[sample_idx];
            out.push(Chapter {
                start: start_tick as f64 / scale,
                end: (delta > 0).then(|| start_tick.saturating_add(delta) as f64 / scale),
                title,
            });
            let Some(next_off) = off.checked_add(u64::from(sz)) else { break 'chunks };
            off = next_off;
            sample_idx += 1;
        }
    }
    out
}

fn read_qt_title<R: ReadAt>(r: &mut Budgeted<R>, off: u64, sample_size: u32) -> String {
    if sample_size < 2 {
        return String::new();
    }
    let mut len_buf = [0u8; 2];
    if !r.read_exact(off, &mut len_buf) {
        return String::new();
    }
    let want = usize::from(u16::from_be_bytes(len_buf))
        .min((sample_size - 2) as usize)
        .min(MAX_TITLE_BYTES);
    let Some(bytes) = off.checked_add(2).and_then(|p| r.read_vec(p, want as u64, MAX_TITLE_BYTES)) else {
        return String::new();
    };
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn be_u32(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn be_u64(data: &[u8], off: usize) -> Option<u64> {
    let b = data.get(off..off.checked_add(8)?)?;
    Some(u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}
