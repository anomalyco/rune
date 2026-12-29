//! Bounded sliding-window reader and container validation for app-fed live streams
//! ([`MediaStream::live`] and [`MediaStream::live_segments`]) on Android.
//!
//! Android's `MediaExtractor` (API 23+) accepts an unknown-length `MediaDataSource`
//! (`getSize() == -1`), but its format sniffers re-read early byte offsets (such as `0..N`) before
//! reading forward sequentially. [`AndroidLiveStreamReader`] retains a bounded lookback window over
//! a sequential [`MediaStream::live`] byte stream or concatenated
//! [`LiveSegmentFormat::MpegTs`] segments from [`MediaStream::live_segments`], pulling lazily so
//! [`LiveStreamWriter`](super::super::LiveStreamWriter) and
//! [`LiveSegmentWriter`](super::super::LiveSegmentWriter) backpressure stay intact without
//! loopback sockets, `INTERNET` permission, or temporary files.

use super::super::live_segments::{LiveSegmentFormat, LiveSegmentReader};
use super::super::{MediaStream, ReadCancel};
use crate::lock::lock;
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};

/// Default retained lookback window in bytes for Android `MediaExtractor` sniffing and small
/// backward re-reads (4 MiB).
pub const DEFAULT_LIVE_WINDOW_BYTES: usize = 4 * 1024 * 1024;

/// Maximum forward gap a single `readAt` may advance past the current buffered tail before being
/// rejected with `InvalidInput` (preventing a probing sniffer from stalling on a huge offset).
const MAX_LIVE_FORWARD_SKIP: u64 = 4 * 1024 * 1024;

/// Upper bound on one pull from the underlying live byte/segment source.
const PULL_CHUNK_BYTES: usize = 64 * 1024;

/// Error returned for `MediaStream::live_segments(LiveSegmentFormat::Fmp4, ...)` on Android.
pub(super) const LIVE_FMP4_UNSUPPORTED_ERROR: &str = "live fMP4 segments (LiveSegmentFormat::Fmp4) aren't supported on Android (neither MediaExtractor nor framework MediaPlayer HLS supports streaming fMP4 without a bundled demuxer); use LiveSegmentFormat::MpegTs or MediaStream::live with MPEG-TS (.ts)";

/// Error returned for synchronous probing or still-frame decoding of a live stream on Android.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(super) const LIVE_PROBE_UNSUPPORTED_ERROR: &str =
    "live media streams cannot be probed or decoded as stills on Android";

/// Validates whether `stream` (which must satisfy `stream.is_live()`) uses a container format that
/// Android's platform `MediaExtractor` can demux from an unknown-length `MediaDataSource`.
pub(super) fn validate_live_stream(stream: &MediaStream) -> Result<(), String> {
    if stream.is_live_segments() {
        return match stream.live_segments_reader().map(LiveSegmentReader::format) {
            Some(LiveSegmentFormat::MpegTs) => Ok(()),
            Some(LiveSegmentFormat::Fmp4) => Err(LIVE_FMP4_UNSUPPORTED_ERROR.to_owned()),
            None => Err("invalid live segment stream".to_owned()),
        };
    }

    let mime = stream.mime().trim().to_ascii_lowercase();
    let ext = stream.ext().trim().trim_start_matches('.').to_ascii_lowercase();
    if matches!(ext.as_str(), "flv" | "f4v")
        || matches!(mime.as_str(), "video/x-flv" | "video/flv")
    {
        return Err(
            "live FLV streams aren't supported on Android (MediaExtractor has no FLV demuxer); transmux to MPEG-TS (.ts) or use MediaStream::live_segments with LiveSegmentFormat::MpegTs"
                .to_owned(),
        );
    }
    if ext.is_empty() {
        return Err("in-memory media has no container extension".to_owned());
    }
    match ext.as_str() {
        "ts" | "m2ts" | "mts" | "mp3" | "aac" | "adts" => Ok(()),
        "mp4" | "m4v" | "mp4v" | "m4s" | "mov" | "qt" | "m4a" | "m4b" | "m4p" | "3gp" | "3g2"
        | "3gp2" | "3gpp" => Err(format!(
            "live .{ext} byte streams aren't supported on Android (MediaExtractor's MP4/MOV demuxer requires a seekable, known-length source); transmux to MPEG-TS (.ts) or pass a finite MediaStream"
        )),
        "ogg" | "oga" | "ogv" | "opus" | "spx" | "webm" | "weba" | "mkv" | "mka" | "mk3d" => {
            Err(format!(
                "live .{ext} byte streams aren't supported on Android (requires a finite or seekable stream); transmux to MPEG-TS (.ts) or pass a finite MediaStream"
            ))
        }
        _ => Err(format!(
            "live .{ext} byte streams aren't supported on Android; supported live byte-stream containers are MPEG-TS (.ts/.m2ts/.mts), MP3 (.mp3), and ADTS AAC (.aac/.adts)"
        )),
    }
}

struct SegmentCursor {
    reader: LiveSegmentReader,
    init_checked: bool,
    next_seq: u64,
    current: Option<(Option<u64>, Arc<[u8]>, usize)>,
    pending_first: Option<(u64, Arc<[u8]>)>,
}

impl SegmentCursor {
    fn new(reader: LiveSegmentReader) -> Self {
        Self {
            reader,
            init_checked: false,
            next_seq: 0,
            current: None,
            pending_first: None,
        }
    }

    fn read(&mut self, dst: &mut [u8], cancel: &ReadCancel) -> io::Result<usize> {
        if dst.is_empty() {
            return Ok(0);
        }
        loop {
            if let Some((seq_opt, bytes, pos)) = &mut self.current {
                let rem = &bytes[*pos..];
                if !rem.is_empty() {
                    let take = dst.len().min(rem.len());
                    dst[..take].copy_from_slice(&rem[..take]);
                    *pos += take;
                    if *pos >= bytes.len() {
                        let finished_seq = *seq_opt;
                        self.current = None;
                        if let Some(seq) = finished_seq {
                            self.reader.mark_segment_served(seq);
                        }
                    }
                    return Ok(take);
                }
                let finished_seq = *seq_opt;
                self.current = None;
                if let Some(seq) = finished_seq {
                    self.reader.mark_segment_served(seq);
                }
            }

            if let Some((seq, bytes)) = self.pending_first.take() {
                self.current = Some((Some(seq), bytes, 0));
                continue;
            }

            let Some((seq, bytes)) = self.reader.wait_next_segment(self.next_seq, cancel)? else {
                return Ok(0);
            };
            self.next_seq = seq.saturating_add(1);
            if !self.init_checked {
                self.init_checked = true;
                // Read `init` after the first segment arrives so `set_init` called between stream
                // creation and the first `push` is always emitted ahead of segment 0.
                if let Ok(init) = self.reader.init_bytes()
                    && !init.is_empty()
                {
                    self.pending_first = Some((seq, bytes));
                    self.current = Some((None, init, 0));
                    continue;
                }
            }
            self.current = Some((Some(seq), bytes, 0));
        }
    }
}

enum LiveSource {
    Bytes(MediaStream),
    Segments(SegmentCursor),
}

impl LiveSource {
    fn read(&mut self, dst: &mut [u8], cancel: &ReadCancel) -> io::Result<usize> {
        match self {
            Self::Bytes(stream) => stream.read_live(dst, cancel),
            Self::Segments(cursor) => cursor.read(dst, cancel),
        }
    }
}

struct WindowState {
    source: LiveSource,
    base: u64,
    buf: VecDeque<u8>,
    eof: bool,
}

impl WindowState {
    #[inline]
    fn end(&self) -> u64 {
        self.base.saturating_add(self.buf.len() as u64)
    }

    fn copy_from(&self, start: usize, dst: &mut [u8]) {
        let (first, second) = self.buf.as_slices();
        if start < first.len() {
            let from_first = dst.len().min(first.len() - start);
            dst[..from_first].copy_from_slice(&first[start..start + from_first]);
            if from_first < dst.len() {
                let rem = dst.len() - from_first;
                dst[from_first..].copy_from_slice(&second[..rem]);
            }
        } else {
            let s = start - first.len();
            dst.copy_from_slice(&second[s..s + dst.len()]);
        }
    }
}

/// Bounded sliding-window adapter exposing a live [`MediaStream`] to Android's `MediaDataSource`.
pub struct AndroidLiveStreamReader {
    state: Mutex<WindowState>,
    max_window: usize,
    max_forward_skip: u64,
}

impl AndroidLiveStreamReader {
    /// Wraps `stream` when it is a live byte or segment stream, returning `None` for finite
    /// random-access streams.
    pub fn new(stream: &MediaStream) -> Option<Self> {
        Self::with_limits(stream, DEFAULT_LIVE_WINDOW_BYTES, MAX_LIVE_FORWARD_SKIP)
    }

    pub(super) fn with_limits(
        stream: &MediaStream,
        max_window: usize,
        max_forward_skip: u64,
    ) -> Option<Self> {
        if !stream.is_live() {
            return None;
        }
        let source = if let Some(reader) = stream.live_segments_reader() {
            LiveSource::Segments(SegmentCursor::new(reader.clone()))
        } else {
            LiveSource::Bytes(stream.clone())
        };
        Some(Self {
            state: Mutex::new(WindowState {
                source,
                base: 0,
                buf: VecDeque::new(),
                eof: false,
            }),
            max_window: max_window.max(1),
            max_forward_skip,
        })
    }

    /// Reads up to `dst.len()` bytes starting at `position`, blocking lazily until bytes arrive
    /// when `position` reaches the live tail.
    ///
    /// Returns `Ok(0)` on clean EOF, `Err(Interrupted)` when `cancel` fires, `Err(BrokenPipe)`
    /// when the writer cancels the stream, and `Err(InvalidInput)` when `position` has already been
    /// evicted behind the bounded lookback window or jumps beyond the forward-skip limit.
    pub fn read_at(&self, position: u64, dst: &mut [u8], cancel: &ReadCancel) -> io::Result<usize> {
        if dst.is_empty() {
            return Ok(0);
        }
        let mut state = lock(&self.state);
        if position < state.base {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "live stream read fell behind the retained sliding window",
            ));
        }

        while position >= state.end() {
            if position - state.end() > self.max_forward_skip {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "live stream forward probe exceeds bounded skip limit",
                ));
            }
            if state.eof {
                return Ok(0);
            }
            let gap = (position - state.end()) as usize;
            let pull_len = gap.saturating_add(dst.len()).clamp(1, PULL_CHUNK_BYTES);
            let mut chunk = vec![0u8; pull_len];
            let n = state.source.read(&mut chunk, cancel)?;
            if n == 0 {
                state.eof = true;
                return Ok(0);
            }
            state.buf.extend(&chunk[..n]);
            let new_end = state.end();
            let target_base = new_end.saturating_sub(self.max_window as u64).min(position);
            if target_base > state.base {
                let drop_n = (target_base - state.base) as usize;
                state.buf.drain(..drop_n);
                state.base = target_base;
            }
        }

        let start = (position - state.base) as usize;
        let avail = state.buf.len() - start;
        let take = dst.len().min(avail);
        state.copy_from(start, &mut dst[..take]);
        if state.buf.len() > self.max_window {
            let excess = state.buf.len() - self.max_window;
            state.buf.drain(..excess);
            state.base = state.base.saturating_add(excess as u64);
        }
        Ok(take)
    }
}
