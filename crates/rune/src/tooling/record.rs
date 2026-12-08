//! Headless frame output: a ring of staging buffers so the GPU renders the next frame while the
//! last one is read back, and writer threads that stream frames to ffmpeg or PNG files.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use crate::render::Offscreen;

/// Readbacks and uncaptured frames in flight: rendering frame n + 1 and n + 2 overlaps frame n.
pub(crate) const DEPTH: usize = 3;

/// Bounds GPU submissions in flight for headless frames that don't read pixels back.
///
/// Without a swap chain or a full readback ring, a tight headless loop submits faster than a
/// slower GPU retires frames, leaving command allocators and driver submission buffers unrecycled.
/// Waiting on the oldest submission once `depth` frames are in flight keeps the GPU pipelined with
/// bounded memory.
pub(crate) struct InFlight<T = wgpu::SubmissionIndex> {
    pending: VecDeque<T>,
    depth: usize,
}

impl<T> InFlight<T> {
    pub(crate) fn new(depth: usize) -> Self {
        Self { pending: VecDeque::with_capacity(depth.max(1)), depth: depth.max(1) }
    }

    pub(crate) fn push(&mut self, submission: T) {
        self.pending.push_back(submission);
    }

    /// Retires the oldest submission(s) through `wait` until fewer than `depth` remain in flight.
    pub(crate) fn pace_with(&mut self, mut wait: impl FnMut(T)) {
        while self.pending.len() >= self.depth {
            wait(self.pending.pop_front().unwrap());
        }
    }

    /// Drops tracked submissions after a full device drain (`wait_indefinitely`).
    pub(crate) fn clear(&mut self) {
        self.pending.clear();
    }
}

impl InFlight<wgpu::SubmissionIndex> {
    /// Waits on the oldest submission(s) until fewer than `depth` frames remain in flight.
    pub(crate) fn pace(&mut self, device: &wgpu::Device) {
        self.pace_with(|oldest| {
            rune_gpu::health::poll(
                device,
                wgpu::PollType::Wait { submission_index: Some(oldest), timeout: None },
            ).ok();
        });
    }
}

struct Slot {
    readback: rune_staging::Readback,
    ready: Arc<AtomicBool>,
}

/// Converts raw tightly packed readback bytes from `format` into tightly packed sRGB RGBA8.
///
/// Leaves `Rgba8Unorm` and `Rgba8UnormSrgb` bytes unchanged for zero-overhead default readback.
/// Swaps R/B for `Bgra8Unorm*`, and sRGB-encodes linear `Rgb10a2Unorm` and `Rgba16Float` pixels
/// (un-premultiplying when `premultiplied` is `true`, i.e. when `AlphaSurface` did not already
/// output straight alpha).
pub(crate) fn decode_readback_to_srgb_rgba8(
    mut raw: Vec<u8>,
    format: wgpu::TextureFormat,
    premultiplied: bool,
) -> Vec<u8> {
    match format {
        wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => raw,
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => {
            for px in raw.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            raw
        }
        wgpu::TextureFormat::Rgb10a2Unorm => {
            for px in raw.as_chunks_mut::<4>().0 {
                let v = u32::from_le_bytes(*px);
                let r = (v & 0x3ff) as f32 / 1023.0;
                let g = ((v >> 10) & 0x3ff) as f32 / 1023.0;
                let b = ((v >> 20) & 0x3ff) as f32 / 1023.0;
                let a = ((v >> 30) & 0x3) as f32 / 3.0;
                if a <= 0.0 {
                    *px = [0, 0, 0, 0];
                } else {
                    let to_u8 = |c: f32| {
                        let lin = if premultiplied { c / a } else { c }.clamp(0.0, 1.0);
                        (crate::color::srgb_encode(lin) * 255.0).round().clamp(0.0, 255.0) as u8
                    };
                    *px = [to_u8(r), to_u8(g), to_u8(b), (a * 255.0).round() as u8];
                }
            }
            raw
        }
        wgpu::TextureFormat::Rgba16Float => {
            let mut out = Vec::with_capacity(raw.len() / 2);
            for px in raw.as_chunks::<8>().0 {
                let r = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[0], px[1]]));
                let g = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[2], px[3]]));
                let b = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[4], px[5]]));
                let a = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[6], px[7]])).clamp(0.0, 1.0);
                if a <= 0.0 || !a.is_finite() {
                    out.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    let to_u8 = |c: f32| {
                        let lin = if premultiplied { c / a } else { c }.clamp(0.0, 1.0);
                        (crate::color::srgb_encode(lin) * 255.0).round().clamp(0.0, 255.0) as u8
                    };
                    out.extend_from_slice(&[to_u8(r), to_u8(g), to_u8(b), (a * 255.0).round() as u8]);
                }
            }
            out
        }
        _ => raw,
    }
}

/// Staging buffers for an offscreen target, used in order. `T` tags each frame.
pub(crate) struct Readback<T> {
    slots: Vec<Slot>,
    next: usize,
    format: wgpu::TextureFormat,
    premultiplied: bool,
    /// Copied frames, oldest first: slot, tag, and whether `map_async` was called.
    pending: VecDeque<(usize, T, bool)>,
}

impl<T> Readback<T> {
    pub(crate) fn new(device: &wgpu::Device, target: &Offscreen, depth: usize) -> Self {
        Self::with_format(device, target.width, target.height, target.format(), true, depth)
    }

    pub(crate) fn with_format(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        premultiplied: bool,
        depth: usize,
    ) -> Self {
        let bpp = format.block_copy_size(None).unwrap_or(4);
        let slots = (0..depth.max(1)).map(|_| Slot {
            readback: rune_staging::Readback::new(device, "readback ring", width, height, bpp),
            ready: Arc::new(AtomicBool::new(false)),
        }).collect();
        Readback { slots, next: 0, format, premultiplied, pending: VecDeque::new() }
    }

    /// Frames that must finish before the next `copy` has a free buffer (waits for the oldest
    /// when every buffer is in flight).
    #[cfg(test)]
    pub(crate) fn make_room(&mut self, device: &wgpu::Device) -> Vec<(T, Vec<u8>)> {
        self.try_make_room(device).unwrap_or_else(|e| crate::tooling::args::die(&e))
    }

    pub(crate) fn try_make_room(&mut self, device: &wgpu::Device) -> Result<Vec<(T, Vec<u8>)>, String> {
        let mut done = Vec::new();
        if self.pending.len() >= self.slots.len()
            && let Some(frame) = self.try_pop(device, true)?
        {
            done.push(frame);
        }
        Ok(done)
    }

    /// Records a copy of `target` into the next free buffer. Call `submitted` after the encoder
    /// is submitted.
    pub(crate) fn copy(&mut self, encoder: &mut wgpu::CommandEncoder, target: &Offscreen, tag: T) {
        self.copy_texture(encoder, target.texture(), tag);
    }

    /// Records a copy of `texture` into the next free buffer. Call `submitted` after submitting.
    pub(crate) fn copy_texture(&mut self, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture, tag: T) {
        assert!(self.pending.len() < self.slots.len(), "Readback::make_room first");
        let slot = self.next;
        self.next = (self.next + 1) % self.slots.len();
        self.slots[slot].readback.copy_from(encoder, texture);
        self.pending.push_back((slot, tag, false));
    }

    /// Starts mapping every copied buffer whose commands were submitted.
    pub(crate) fn submitted(&mut self) {
        for (slot, _, mapping) in self.pending.iter_mut().filter(|p| !p.2) {
            let ready = self.slots[*slot].ready.clone();
            ready.store(false, Ordering::Release);
            // A lost device's map fails: the frame stays unready and `pop`'s wait says why.
            self.slots[*slot].readback.buffer().slice(..).map_async(wgpu::MapMode::Read, move |r| {
                if r.is_ok() { ready.store(true, Ordering::Release); }
            });
            *mapping = true;
        }
    }

    /// Finished frames in submission order, without waiting.
    #[cfg(test)]
    pub(crate) fn ready(&mut self, device: &wgpu::Device) -> Vec<(T, Vec<u8>)> {
        self.try_ready(device).unwrap_or_else(|e| crate::tooling::args::die(&e))
    }

    pub(crate) fn try_ready(&mut self, device: &wgpu::Device) -> Result<Vec<(T, Vec<u8>)>, String> {
        rune_gpu::health::poll(device, wgpu::PollType::Poll).ok();
        let mut done = Vec::new();
        while let Some(frame) = self.try_pop(device, false)? { done.push(frame); }
        Ok(done)
    }

    /// Waits for every frame in flight.
    #[cfg(test)]
    pub(crate) fn finish(&mut self, device: &wgpu::Device) -> Vec<(T, Vec<u8>)> {
        self.try_finish(device).unwrap_or_else(|e| crate::tooling::args::die(&e))
    }

    pub(crate) fn try_finish(&mut self, device: &wgpu::Device) -> Result<Vec<(T, Vec<u8>)>, String> {
        let mut done = Vec::new();
        while let Some(frame) = self.try_pop(device, true)? { done.push(frame); }
        Ok(done)
    }

    fn try_pop(&mut self, device: &wgpu::Device, wait: bool) -> Result<Option<(T, Vec<u8>)>, String> {
        let Some(&(slot, _, mapping)) = self.pending.front() else { return Ok(None) };
        assert!(mapping, "Readback::submitted after submitting the copy");
        let ready = &self.slots[slot].ready;
        if !ready.load(Ordering::Acquire) {
            if !wait { return Ok(None); }
            while !ready.load(Ordering::Acquire) {
                match rune_gpu::health::poll(device, wgpu::PollType::wait_indefinitely()) {
                    Err(error) => return Err(format!("{error} while a frame was read back; no image was written")),
                    // Nothing left to wait for, and the map failed.
                    Ok(wgpu::PollStatus::QueueEmpty) if !ready.load(Ordering::Acquire) => {
                        return Err("a frame's readback failed; no image was written".into());
                    }
                    Ok(_) => {}
                }
            }
        }
        let (slot, tag, _) = self.pending.pop_front().unwrap();
        let raw = self.slots[slot].readback.take_mapped();
        let pixels = decode_readback_to_srgb_rgba8(raw, self.format, self.premultiplied);
        Ok(Some((tag, pixels)))
    }
}

/// Rows of `width` RGBA pixels from a buffer whose rows are `padded_row` bytes apart.
#[cfg(test)]
pub(crate) fn unpad(data: &[u8], width: u32, height: u32, padded_row: u32) -> Vec<u8> {
    rune_staging::unpad_rows(data, (width * 4) as usize, height, padded_row)
}

// -------------------------------------------------------------------------------------------
// Video

/// The container and codec `--video` picks from the file extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Container {
    /// H.264, yuv420p, `+faststart`: plays everywhere.
    Mp4,
    /// ProRes 4444 with alpha, for editing.
    Mov,
    /// VP9, yuv420p.
    Webm,
}

impl Container {
    pub(crate) fn of(path: &Path) -> Result<Container, String> {
        match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
            Some("mp4") => Ok(Container::Mp4),
            Some("mov") => Ok(Container::Mov),
            Some("webm") => Ok(Container::Webm),
            _ => Err(format!("--video {}: use a .mp4, .mov or .webm file", path.display())),
        }
    }

    fn codec(self, seekable: bool) -> &'static [&'static str] {
        // yuv420p needs even sizes; pad odd ones by a pixel. Rune renders sRGB; tag it BT.709
        // like screen recorders do, and convert with the matching matrix.
        const EVEN: &str = "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p";
        const TAGS: [&str; 6] = ["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"];
        match self {
            Container::Mp4 if seekable => &["-c:v", "libx264", "-preset", "slow", "-crf", "22",
                "-g", "1", "-keyint_min", "1", "-sc_threshold", "0", "-map_metadata", "-1", "-vf", EVEN,
                TAGS[0], TAGS[1], TAGS[2], TAGS[3], TAGS[4], TAGS[5], "-movflags", "+faststart"],
            Container::Mp4 => &["-c:v", "libx264", "-preset", "medium", "-crf", "18", "-vf", EVEN,
                TAGS[0], TAGS[1], TAGS[2], TAGS[3], TAGS[4], TAGS[5], "-movflags", "+faststart"],
            Container::Mov => &["-c:v", "prores_ks", "-profile:v", "4444", "-pix_fmt", "yuva444p10le",
                "-vf", "scale=out_color_matrix=bt709:out_range=tv",
                "-vendor", "apl0", TAGS[0], TAGS[1], TAGS[2], TAGS[3], TAGS[4], TAGS[5]],
            Container::Webm => &["-c:v", "libvpx-vp9", "-crf", "30", "-b:v", "0", "-row-mt", "1", "-deadline", "good",
                "-cpu-used", "4", "-vf", EVEN, TAGS[0], TAGS[1], TAGS[2], TAGS[3], TAGS[4], TAGS[5]],
        }
    }
}

/// The ffmpeg arguments for raw RGBA frames on stdin.
pub(crate) fn ffmpeg_args(path: &Path, size: (u32, u32), fps: f64, seekable: bool) -> Result<Vec<String>, String> {
    let container = Container::of(path)?;
    let mut args: Vec<String> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-f", "rawvideo", "-pix_fmt", "rgba",
        "-s", &format!("{}x{}", size.0, size.1), "-r", &fps.to_string(), "-i", "-"].map(String::from).into();
    args.extend(container.codec(seekable).iter().map(|s| (*s).to_owned()));
    if seekable && container == Container::Webm { args.extend(["-g", "1"].map(String::from)); }
    let output = path.display().to_string();
    args.push(if path.is_relative() && output.starts_with('-') { format!("./{output}") } else { output });
    Ok(args)
}

/// Messages sent to an attached [`crate::tooling::FrameSink`] worker thread.
///
/// Sending [`SinkMsg::Finish`] explicitly distinguishes a completed capture (`Writer::finish`)
/// from an early abort (`Writer::drop` or sibling writer failure), so `FrameSink::finish` is
/// only invoked after every captured frame succeeded.
enum SinkMsg {
    Frame(crate::tooling::CapturedFrame),
    Finish,
}

/// Where finished frames go, off the render thread: ffmpeg's stdin, PNG files, an in-process
/// [`crate::tooling::FrameSink`], or any combination of them.
pub(crate) struct Writer {
    #[allow(clippy::type_complexity)]
    video: Option<(mpsc::SyncSender<Vec<u8>>, std::thread::JoinHandle<Result<(), String>>, PathBuf)>,
    #[allow(clippy::type_complexity)]
    pngs: Option<(mpsc::SyncSender<(PathBuf, (u32, u32), Vec<u8>)>, Vec<std::thread::JoinHandle<Result<(), String>>>)>,
    #[allow(clippy::type_complexity)]
    sink: Option<(mpsc::SyncSender<SinkMsg>, std::thread::JoinHandle<Result<(), String>>)>,
    size: (u32, u32),
}

/// Reap the encoder even if spawning its writer thread fails or the thread panics.
struct Encoder(std::process::Child);

impl Drop for Encoder {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            self.0.kill().ok();
            self.0.wait().ok();
        }
    }
}

impl Writer {
    pub(crate) fn new(size: (u32, u32)) -> Writer {
        Writer { video: None, pngs: None, sink: None, size }
    }

    pub(crate) fn set_size(&mut self, size: (u32, u32)) {
        self.size = size;
    }

    /// Starts ffmpeg; fails when it isn't installed or the extension is unknown.
    pub(crate) fn video(&mut self, path: &Path, fps: f64, seekable: bool) -> Result<(), String> {
        let args = ffmpeg_args(path, self.size, fps, seekable)?;
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let child = std::process::Command::new("ffmpeg").args(&args)
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null())
            .spawn().map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => "--video needs ffmpeg on PATH (macOS: brew install ffmpeg; Debian/Ubuntu: apt install ffmpeg)".to_owned(),
                _ => format!("ffmpeg: {e}"),
            })?;
        self.encode(child, path)
    }

    fn encode(&mut self, mut child: std::process::Child, path: &Path) -> Result<(), String> {
        let mut stdin = child.stdin.take().unwrap();
        let mut child = Encoder(child);
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(DEPTH);
        let out = path.to_owned();
        let thread = std::thread::Builder::new().name("rune-video".into()).spawn(move || {
            let mut failed = None;
            for frame in rx {
                if let Err(e) = stdin.write_all(&frame) {
                    failed = Some(e);
                    break;
                }
            }
            drop(stdin);
            let status = child.0.wait().map_err(|e| format!("ffmpeg: {e}"))?;
            match (status.success(), failed) {
                (true, None) => Ok(()),
                (_, Some(e)) => Err(format!("ffmpeg stopped reading frames ({e}; {status}); see its message above")),
                (false, None) => Err(format!("ffmpeg failed writing {} ({status})", out.display())),
            }
        }).map_err(|e| e.to_string())?;
        self.video = Some((tx, thread, path.to_owned()));
        Ok(())
    }

    pub(crate) fn has_video(&self) -> bool { self.video.is_some() }

    pub(crate) fn has_sink(&self) -> bool { self.sink.is_some() }

    /// Starts a dedicated writer thread that delivers frames to `sink` in order and calls
    /// [`crate::tooling::FrameSink::finish`] once on clean completion.
    pub(crate) fn attach_sink(&mut self, mut sink: Box<dyn crate::tooling::FrameSink>) -> Result<(), String> {
        let (tx, rx) = mpsc::sync_channel::<SinkMsg>(DEPTH);
        let thread = std::thread::Builder::new()
            .name("rune-frame-sink".into())
            .spawn(move || {
                while let Ok(msg) = rx.recv() {
                    match msg {
                        SinkMsg::Frame(frame) => sink.frame(frame)?,
                        SinkMsg::Finish => return sink.finish(),
                    }
                }
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        self.sink = Some((tx, thread));
        Ok(())
    }

    pub(crate) fn sink_frame(&mut self, frame: crate::tooling::CapturedFrame) -> Result<(), String> {
        if let Some((tx, _)) = &self.sink && tx.send(SinkMsg::Frame(frame)).is_err() {
            self.finish_inner(false)?;
            return Err("frame sink disconnected".into());
        }
        Ok(())
    }

    pub(crate) fn frame(&mut self, pixels: Vec<u8>) -> Result<(), String> {
        if let Some((tx, ..)) = &self.video && tx.send(pixels).is_err() {
            self.finish_inner(false)?;
            return Err("video writer disconnected".into());
        }
        Ok(())
    }

    /// Encodes `pixels` as a PNG at `path` on a worker thread.
    pub(crate) fn png(&mut self, path: PathBuf, pixels: Vec<u8>) -> Result<(), String> {
        let size = self.size;
        let (tx, _) = self.pngs.get_or_insert_with(|| {
            let (tx, rx) = mpsc::sync_channel::<(PathBuf, (u32, u32), Vec<u8>)>(DEPTH * 2);
            let rx = Arc::new(Mutex::new(rx));
            let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4));
            let threads = (0..workers).map(|_| {
                let rx = rx.clone();
                std::thread::spawn(move || {
                    loop {
                        let job = rx.lock().unwrap().recv();
                        let Ok((path, size, px)) = job else { return Ok(()) };
                        crate::render::write_png(&path, size.0, size.1, &px).map_err(|e| format!("{}: {e}", path.display()))?;
                    }
                })
            }).collect();
            (tx, threads)
        });
        if tx.send((path, size, pixels)).is_err() {
            self.finish_inner(false)?;
            return Err("PNG writers disconnected".into());
        }
        Ok(())
    }

    /// Waits for every frame to be written; the video path when one was made.
    pub(crate) fn finish(mut self) -> Result<Option<PathBuf>, String> { self.finish_inner(true) }

    fn finish_inner(&mut self, finalize_sink: bool) -> Result<Option<PathBuf>, String> {
        // Close all queues before joining, and always join every writer even if one failed.
        let pngs = self.pngs.take().map(|(tx, threads)| { drop(tx); threads });
        let video = self.video.take().map(|(tx, thread, path)| { drop(tx); (thread, path) });
        let sink = self.sink.take().map(|(tx, thread)| {
            if finalize_sink { tx.send(SinkMsg::Finish).ok(); }
            drop(tx);
            thread
        });
        let mut result = Ok(None);
        if let Some(threads) = pngs {
            for t in threads {
                if let Err(e) = t.join().unwrap_or_else(|_| Err("PNG writer panicked".into())) { result = Err(e); }
            }
        }
        if let Some((thread, path)) = video {
            let encoded = thread.join().unwrap_or_else(|_| Err("video writer panicked".into()));
            result = result.and(encoded.map(|()| Some(path)));
        }
        if let Some(thread) = sink {
            let finished = thread.join().unwrap_or_else(|_| Err("frame sink panicked".into()));
            if let Err(e) = finished && result.is_ok() { result = Err(e); }
        }
        result
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Err(e) = self.finish_inner(false) { eprintln!("rune: {e}"); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_containers_follow_the_extension() {
        assert_eq!(Container::of(Path::new("a/b.MP4")), Ok(Container::Mp4));
        assert_eq!(Container::of(Path::new("b.mov")), Ok(Container::Mov));
        assert_eq!(Container::of(Path::new("b.webm")), Ok(Container::Webm));
        assert!(Container::of(Path::new("b.gif")).is_err());
        let args = ffmpeg_args(Path::new("out.mp4"), (1920, 1200), 60.0, false).unwrap();
        let joined = args.join(" ");
        assert!(joined.contains("-f rawvideo -pix_fmt rgba -s 1920x1200 -r 60 -i -"), "{joined}");
        assert!(joined.contains("libx264") && joined.contains("+faststart") && joined.ends_with("out.mp4"), "{joined}");
        for (path, output) in [("-out.mp4", "./-out.mp4"), ("-dir/out.mov", "./-dir/out.mov"), ("dir/-out.webm", "dir/-out.webm")] {
            assert_eq!(ffmpeg_args(Path::new(path), (2, 2), 60.0, false).unwrap().last().unwrap(), output);
        }
    }

    #[test]
    fn unpad_drops_row_padding() {
        let data = [1, 2, 3, 4, 9, 9, 9, 9, 5, 6, 7, 8, 9, 9, 9, 9];
        assert_eq!(unpad(&data, 1, 2, 8), [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[cfg(unix)]
    #[test]
    fn encoder_errors_close_stdin_and_report_the_exit_status() {
        let start = |command| {
            let child = std::process::Command::new("sh").args(["-c", command])
                .stdin(std::process::Stdio::piped()).spawn().unwrap();
            let mut writer = Writer::new((64, 64));
            writer.encode(child, Path::new("test.mp4")).unwrap();
            writer
        };
        let mut early = start("exit 17");
        let error = (0..20).find_map(|_| early.frame(vec![0; 64 * 64 * 4]).err())
            .expect("an early exit must stop accepting frames");
        assert!(error.contains("17") && error.contains("stopped reading"), "{error}");

        // This child cannot exit until finish closes stdin, and fails only after consuming it.
        let mut late = start("cat >/dev/null; exit 23");
        late.frame(vec![0; 64 * 64 * 4]).unwrap();
        let error = late.finish().unwrap_err();
        assert!(error.contains("23") && error.contains("failed writing"), "{error}");

        let mut success = start("cat >/dev/null");
        success.frame(vec![0; 64 * 64 * 4]).unwrap();
        assert_eq!(success.finish().unwrap(), Some(PathBuf::from("test.mp4")));
    }

    #[test]
    fn pipelined_readbacks_match_serial_pixels_in_order_across_wraps() {
        let Some(gpu) = crate::render::Gpu::test_headless() else { return };
        // An odd width exercises row-padding removal as well as ring reuse and final draining.
        let target = Offscreen::new(&gpu.device, 37, 23);
        let mut ring = Readback::new(&gpu.device, &target, DEPTH);
        let mut actual = Vec::new();
        let mut expected = Vec::new();
        for i in 0..11 {
            actual.extend(ring.make_room(&gpu.device));
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            {
                let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target.view, depth_slice: None, resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color { r: i as f64 / 12.0, g: 0.1, b: 0.3, a: 1.0 }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
            }
            ring.copy(&mut encoder, &target, i);
            gpu.queue.submit([encoder.finish()]);
            ring.submitted();
            // Let full rings exercise blocking make_room; others exercise nonblocking ready.
            if i % 4 == 0 { actual.extend(ring.ready(&gpu.device)); }
        }
        actual.extend(ring.finish(&gpu.device));
        // Independent serial reference, rendered after the pipelined run so it cannot pace it.
        for i in 0..11 {
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            {
                let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target.view, depth_slice: None, resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color { r: i as f64 / 12.0, g: 0.1, b: 0.3, a: 1.0 }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
            }
            target.copy(&mut encoder);
            gpu.queue.submit([encoder.finish()]);
            expected.push((i, target.read(&gpu.device)));
        }
        assert_eq!(actual, expected, "no drops, duplicates, reordering or stale slot contents");
    }

    #[test]
    fn in_flight_paces_fifo_and_bounds_queue_depth() {
        let mut ring = InFlight::new(DEPTH);
        let mut waited = Vec::new();
        for i in 0..10usize {
            ring.push(i);
            assert!(ring.pending.len() <= DEPTH);
            ring.pace_with(|oldest| waited.push(oldest));
            assert!(ring.pending.len() < DEPTH);
        }
        assert_eq!(waited, [0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(ring.pending.iter().copied().collect::<Vec<_>>(), [8, 9]);

        // A full device drain clears tracked entries so subsequent frames start fresh.
        ring.clear();
        waited.clear();
        ring.push(10);
        ring.push(11);
        ring.pace_with(|oldest| waited.push(oldest));
        assert!(waited.is_empty());

        // Depth 0 clamps to 1 so every push retires immediately.
        let mut serial = InFlight::new(0);
        serial.push(42usize);
        serial.pace_with(|oldest| waited.push(oldest));
        assert_eq!(waited, [42]);
    }

    #[test]
    fn in_flight_paces_gpu_submissions_before_exceeding_depth() {
        use std::sync::atomic::AtomicUsize;

        let Some(gpu) = crate::render::Gpu::test_headless() else { return };
        let target = Offscreen::new(&gpu.device, 32, 32);
        let mut ring = InFlight::new(DEPTH);
        let completed = Arc::new(AtomicUsize::new(0));
        for i in 0..12usize {
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            {
                let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target.view, depth_slice: None, resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color { r: i as f64 / 12.0, g: 0.2, b: 0.4, a: 1.0 }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
            }
            let submission = gpu.queue.submit([encoder.finish()]);
            let done = completed.clone();
            gpu.queue.on_submitted_work_done(move || { done.fetch_add(1, Ordering::Release); });
            ring.push(submission);
            ring.pace(&gpu.device);
            let min_done = (i + 1).saturating_sub(DEPTH - 1);
            assert!(
                completed.load(Ordering::Acquire) >= min_done,
                "frame {i}: at most {} submissions may remain unfinished after pace",
                DEPTH - 1
            );
        }
        rune_gpu::health::poll(&gpu.device, wgpu::PollType::wait_indefinitely()).unwrap();
        assert_eq!(completed.load(Ordering::Acquire), 12);
    }
}
