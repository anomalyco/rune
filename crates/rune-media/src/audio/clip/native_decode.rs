//! OS-native MP3/AAC/M4A/ALAC decoding into interleaved `f32` PCM (zero new dependencies).
//! Apple: AudioToolbox (`ExtAudioFile` + `AudioFileOpenWithCallbacks`). Windows (`windows-media`):
//! lazy-loaded Media Foundation (`SHCreateMemStream` + `IMFSourceReader`). Other targets: `None`.
//! Note: Windows Media Foundation rejects otherwise-valid ALAC MP4 files containing a `btrt` box
//! with `MF_E_UNSUPPORTED_BYTESTREAM_TYPE` (`0xC00D_36C4`); ALAC MP4 without `btrt` decodes cleanly.

#![allow(dead_code)]

/// Interleaved 32-bit float PCM decoded by the host OS audio decoder.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NativePcm {
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    pub(crate) samples: Vec<f32>,
}

/// Decodes MP3/AAC/M4A/ALAC via the host OS decoder; `None` on unsupported targets or other inputs.
#[allow(unused_variables, clippy::needless_return)]
pub(crate) fn decode_native(bytes: &[u8], hint: Option<&str>) -> Option<Result<NativePcm, String>> {
    #[cfg(target_vendor = "apple")]
    return Some(apple::decode(bytes, shared::classify(bytes, hint)?.1));
    #[cfg(all(target_os = "windows", feature = "windows-media"))]
    return Some(windows::decode(bytes, shared::classify(bytes, hint)?.0));
    #[cfg(not(any(
        target_vendor = "apple",
        all(target_os = "windows", feature = "windows-media")
    )))]
    None
}

#[cfg(any(
    target_vendor = "apple",
    all(target_os = "windows", feature = "windows-media")
))]
mod shared {
    // Match `AudioClip`'s 64M-sample (256 MiB) in-memory `f32` cap (`clip/mod.rs` / `decode.rs`)
    // rather than `video::foreign`'s 6h streaming WAV cap (~2.1B `i16`, ~8 GiB as `f32`).
    use super::super::MAX_CLIP_SAMPLES;
    use super::NativePcm;
    use crate::audio::{MAX_CHANNELS, MIN_CHANNELS};
    pub(super) type Kind = (&'static str, &'static [u8; 4]);
    const RUST: &str = "wav,wave,flac,aif,aiff,aifc,ogg,oga,opus,webm,mka,mkv";
    pub(super) fn ok(cond: bool, msg: &str) -> Result<(), String> {
        if cond { Ok(()) } else { Err(msg.into()) }
    }
    pub(super) fn check_spec(r: u32, c: u16) -> Result<(), String> {
        let valid = r > 0 && (MIN_CHANNELS..=MAX_CHANNELS).contains(&c);
        ok(valid, "invalid audio format")
    }
    pub(super) fn reserve(dst: &mut Vec<f32>, add: usize) -> Result<(), String> {
        let n = dst.len().checked_add(add);
        let fits = n.is_some_and(|v| v <= MAX_CLIP_SAMPLES);
        ok(fits, "exceeds 256 MiB cap")?;
        dst.try_reserve(add).map_err(|_| "OOM".into())
    }
    pub(super) fn finish(r: u32, c: u16, s: Vec<f32>) -> Result<NativePcm, String> {
        ok(!s.is_empty(), "no audio frames decoded")?;
        Ok(NativePcm {
            sample_rate: r,
            channels: c,
            samples: s,
        })
    }
    pub(super) fn fin(v: f32) -> f32 {
        if v.is_finite() { v } else { 0.0 }
    }
    pub(super) fn classify(b: &[u8], hint: Option<&str>) -> Option<Kind> {
        let is_rust = |s: &[u8]| {
            let (h, t) = (s.get(..4), s.get(8..12));
            (matches!(h, Some(b"RIFF" | b"RF64")) && matches!(t, Some(b"WAVE")))
                || (matches!(h, Some(b"FORM")) && matches!(t, Some(b"AIFF" | b"AIFC")))
                || matches!(h, Some(b"fLaC" | b"OggS" | b"\x1AE\xDF\xA3"))
        };
        let adts = |s: &[u8]| s.len() >= 2 && s[0] == 0xFF && (s[1] & 0xF6) == 0xF0;
        let is_mpeg = |s: &[u8]| {
            let b1 = s.get(1).copied().unwrap_or(0);
            s.first() == Some(&0xFF) && b1 & 0xE0 == 0xE0 && b1 & 0x18 != 8 && b1 & 6 != 0
        };
        if is_rust(b) {
            return None;
        }
        let lo = hint.map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase());
        let ext = lo.as_deref().filter(|s| !s.is_empty());
        if b.len() >= 10 && &b[..3] == b"ID3" {
            let sync = (b[6] | b[7] | b[8] | b[9]) & 0x80 == 0;
            let sz: usize = b[6..10].iter().fold(0, |a, &x| (a << 7) | usize::from(x));
            let end = 10 + sz + usize::from(b[5] & 0x10 != 0) * 10;
            let raw = b.get(end..).filter(|_| sync).unwrap_or(&[]);
            let tail = &raw[raw.iter().position(|&x| x != 0).unwrap_or(raw.len())..];
            if is_rust(tail) {
                return None;
            }
            if adts(tail) {
                return Some(("aac", b"adts"));
            }
            if is_mpeg(tail) {
                return Some(("mp3", b"MPG3"));
            }
            return match ext {
                Some(e) if RUST.split(',').any(|k| k == e) => None,
                Some("aac" | "adts") => Some(("aac", b"adts")),
                _ => Some(("mp3", b"MPG3")),
            };
        }
        let t = b.get(8..12);
        let m4a = matches!(t, Some(b"M4A " | b"M4B " | b"M4P " | b"M4R "));
        let (k4a, kp4): (Kind, Kind) = (("m4a", b"m4af"), ("mp4", b"mp4f"));
        let mp4 = if m4a { k4a } else { kp4 };
        match (
            matches!(b.get(4..8), Some(b"ftyp")) && t.is_some(),
            adts(b),
            is_mpeg(b),
        ) {
            (true, _, _) => Some(mp4),
            (_, true, _) => Some(("aac", b"adts")),
            (_, _, true) => Some(("mp3", b"MPG3")),
            _ => match ext? {
                "mp3" | "mp2" | "mp1" => Some(("mp3", b"MPG3")),
                "aac" | "adts" => Some(("aac", b"adts")),
                "m4a" | "m4b" | "m4r" | "alac" => Some(("m4a", b"m4af")),
                "mp4" | "3gp" => Some(("mp4", b"mp4f")),
                _ => None,
            },
        }
    }
}

#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
mod apple {
    use super::{NativePcm, shared::*};
    use core::ffi::c_void;
    use core::ptr::{self, null_mut};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    type P = *mut c_void;
    type C = *const c_void;
    type Rd = unsafe extern "C" fn(P, i64, u32, P, *mut u32) -> i32;
    type Wr = unsafe extern "C" fn(P, i64, u32, C, *mut u32) -> i32;
    type Sz = unsafe extern "C" fn(P) -> i64;
    type SetSz = unsafe extern "C" fn(P, i64) -> i32;
    const CHUNK: usize = 4096;
    const fn fcc(b: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*b)
    }
    // AudioStreamBasicDescription: (mSampleRate, [fmt, flags, bpp, fpp, bpf, ch, bpc, reserved]).
    #[repr(C)]
    #[derive(Default)]
    struct Asbd(f64, [u32; 8]);
    const _: () = assert!(size_of::<Asbd>() == 40);
    #[repr(C)]
    struct AudioBuf(u32, u32, P);
    #[repr(C)]
    struct AudioBufList(u32, AudioBuf);
    #[link(name = "AudioToolbox", kind = "framework")]
    unsafe extern "C" {
        fn AudioFileOpenWithCallbacks(
            d: P,
            r: Rd,
            w: Option<Wr>,
            s: Sz,
            ss: Option<SetSz>,
            h: u32,
            o: *mut P,
        ) -> i32;
        fn AudioFileClose(f: P) -> i32;
        fn ExtAudioFileWrapAudioFileID(f: P, write: u8, o: *mut P) -> i32;
        fn ExtAudioFileGetProperty(f: P, id: u32, sz: *mut u32, o: P) -> i32;
        fn ExtAudioFileSetProperty(f: P, id: u32, sz: u32, v: C) -> i32;
        fn ExtAudioFileRead(f: P, frames: *mut u32, d: *mut AudioBufList) -> i32;
        fn ExtAudioFileDispose(f: P) -> i32;
    }
    struct Ctx(*const u8, usize);
    struct File<'a>(P, P, &'a Ctx);
    impl Drop for File<'_> {
        fn drop(&mut self) {
            // SAFETY: Dispose `ExtAudioFileRef` before closing `AudioFileID`; `Ctx` outlives `'a`.
            unsafe {
                if !self.1.is_null() {
                    ExtAudioFileDispose(self.1);
                }
                if !self.0.is_null() {
                    AudioFileClose(self.0);
                }
            }
        }
    }
    fn chk(st: i32, w: &str) -> Result<(), String> {
        (st == 0)
            .then_some(())
            .ok_or_else(|| format!("OSStatus {st}: {w}"))
    }
    fn guard<T>(fb: T, f: impl FnOnce() -> T) -> T {
        catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|p| {
            core::mem::forget(p);
            fb
        })
    }
    unsafe extern "C" fn rd(d: P, pos: i64, req: u32, buf: P, out: *mut u32) -> i32 {
        guard(fcc(b"wht?") as i32, || {
            if d.is_null() || out.is_null() {
                return -50;
            }
            // SAFETY: `out` is non-null; `d` points to the pinned `Ctx` borrowed by `File`.
            let ctx = unsafe {
                out.write(0);
                &*d.cast::<Ctx>()
            };
            match usize::try_from(pos) {
                Err(_) if pos < 0 => -40,
                Err(_) => -39,
                Ok(o) if o > ctx.1 || (req != 0 && o == ctx.1) => -39,
                Ok(_) if req == 0 => 0,
                Ok(_) if buf.is_null() => -50,
                Ok(o) => {
                    let n = (req as usize).min(ctx.1 - o);
                    // SAFETY: `o + n <= ctx.1`; AudioToolbox grants `buf` `req >= n` bytes.
                    unsafe {
                        ptr::copy_nonoverlapping(ctx.0.add(o), buf.cast(), n);
                        out.write(n as u32);
                    }
                    0
                }
            }
        })
    }
    unsafe extern "C" fn sz_fn(d: P) -> i64 {
        guard(0, || {
            if d.is_null() {
                return 0;
            }
            // SAFETY: `d` is non-null and points to the live `Ctx` borrowed by `File`.
            i64::try_from(unsafe { &*d.cast::<Ctx>() }.1).unwrap_or(i64::MAX)
        })
    }
    pub(super) fn decode(bytes: &[u8], hint: &[u8; 4]) -> Result<NativePcm, String> {
        ok(!bytes.is_empty(), "empty audio input")?;
        let ctx = Ctx(bytes.as_ptr(), bytes.len());
        let mut af = File(null_mut(), null_mut(), &ctx);
        let raw = ptr::from_ref(af.2).cast_mut().cast();
        let (mut st, mut src, mut sz) = (-50, Asbd::default(), 40u32);
        let (open, get) = (AudioFileOpenWithCallbacks, ExtAudioFileGetProperty);
        let (set, read) = (ExtAudioFileSetProperty, ExtAudioFileRead);
        let sp = ptr::from_mut(&mut src).cast();
        // SAFETY: `ctx` is immutable/pinned while `af` lives; callbacks catch unwinds; `af`
        // disposes `ExtAudioFileRef` before closing `AudioFileID`; `src` is a 40-byte `Asbd`.
        unsafe {
            for h in [fcc(hint), 0] {
                af.0 = null_mut();
                st = open(raw, rd, None, sz_fn, None, h, &mut af.0);
                if st == 0 && !af.0.is_null() {
                    break;
                }
            }
            chk(st, "open")?;
            ok(!af.0.is_null(), "null AudioFileID")?;
            chk(ExtAudioFileWrapAudioFileID(af.0, 0, &mut af.1), "wrap")?;
            ok(!af.1.is_null(), "null ExtAudioFile")?;
            chk(get(af.1, fcc(b"ffmt"), &mut sz, sp), "get format")?;
        }
        let valid = sz >= 40 && src.0.is_finite() && src.0 >= 1.0 && src.0 <= f64::from(u32::MAX);
        ok(valid, "invalid AudioToolbox format")?;
        let sr = src.0.round() as u32;
        let ch16 = u16::try_from(src.1[5]).map_err(|_| "bad channels")?;
        check_spec(sr, ch16)?;
        let (ch, c, bpf) = (usize::from(ch16), u32::from(ch16), u32::from(ch16) * 4);
        let fl = 9 | (u32::from(cfg!(target_endian = "big")) << 1); // float | packed | native
        let dst = Asbd(f64::from(sr), [fcc(b"lpcm"), fl, bpf, 1, bpf, c, 32, 0]);
        let (mut chunk, mut samples) = (vec![0.0f32; CHUNK * ch], Vec::new());
        let (cb, dp) = (CHUNK as u32 * bpf, ptr::from_ref(&dst).cast());
        // SAFETY: `af.1` is live; `dst` is 40 initialized bytes; `abl` writes into `chunk` (`cb` B).
        unsafe {
            chk(set(af.1, fcc(b"cfmt"), 40, dp), "set PCM")?;
            loop {
                let mut fr = CHUNK as u32;
                let mut abl = AudioBufList(1, AudioBuf(c, cb, chunk.as_mut_ptr().cast()));
                chk(read(af.1, &mut fr, &mut abl), "read")?;
                let got = (fr as usize).min(CHUNK).min((abl.1.1 / bpf) as usize);
                if fr == 0 || got == 0 {
                    break;
                }
                reserve(&mut samples, got * ch)?;
                samples.extend(chunk[..got * ch].iter().copied().map(fin));
            }
        }
        finish(sr, ch16, samples)
    }
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
#[allow(unsafe_code)]
mod windows {
    use super::{NativePcm, shared::*};
    use crate::audio::wasapi::ComGuard;
    use crate::win_com::{ComUnknown, DxWrapper, Guid, HResult, hr_message, mf::*, wide_nul};
    use core::ffi::{CStr, c_void};
    use core::ptr::null_mut;
    use rune_gpu::d3d11_interop::load_system_dll;
    use rune_win32::Win32::{Foundation::HMODULE, System::LibraryLoader::GetProcAddress};
    use std::sync::OnceLock;
    const FA: u32 = 0xFFFF_FFFD; // MF_SOURCE_READER_FIRST_AUDIO_STREAM
    // MEDIASOURCE | CONTENT_DOES_NOT_HAVE_TO_MATCH | DISABLE_LOCAL_PLUGINS | READ.
    const RF: u32 = 1 | 16 | 64 | 65536;
    type P = *mut c_void;
    type OutFn = unsafe extern "system" fn(*mut P) -> HResult;
    struct Defer<F: FnOnce()>(Option<F>);
    impl<F: FnOnce()> Drop for Defer<F> {
        fn drop(&mut self) {
            if let Some(f) = self.0.take() {
                f();
            }
        }
    }
    struct MfApi {
        startup: unsafe extern "system" fn(u32, u32) -> HResult,
        shutdown: unsafe extern "system" fn() -> HResult,
        mem: unsafe extern "system" fn(*const u8, u32) -> P,
        bs: unsafe extern "system" fn(P, *mut P) -> HResult,
        res: OutFn,
        rdr: unsafe extern "system" fn(P, P, *mut P) -> HResult,
        mt: OutFn,
    }
    static API: OnceLock<Result<MfApi, String>> = OnceLock::new();
    macro_rules! com {
        ($f:expr, [$($a:expr),*], $w:literal) => {{
            let mut p = null_mut();
            let hr = ($f)($($a,)* &mut p);
            adopt(p, hr, $w)?
        }};
    }
    unsafe fn sym<F: Copy>(m: HMODULE, name: &CStr) -> Option<F> {
        // SAFETY: `m` is a live System32 handle and `name` is NUL-terminated.
        let f = unsafe { GetProcAddress(m, name.as_ptr().cast()) }?;
        debug_assert_eq!(size_of::<F>(), size_of_val(&f));
        // SAFETY: Caller guarantees `F` matches `name`'s ABI signature.
        Some(unsafe { core::mem::transmute_copy(&f) })
    }
    fn load_api() -> Result<&'static MfApi, String> {
        let miss = || "Media Foundation isn't available".to_string();
        let slot = API.get_or_init(|| {
            let sh = load_system_dll("shlwapi.dll").ok_or_else(miss)?;
            let p = load_system_dll("mfplat.dll").ok_or_else(miss)?;
            let r = load_system_dll("mfreadwrite.dll").ok_or_else(miss)?;
            // SAFETY: Names and signatures match the Windows SDK; System32 DLLs stay loaded.
            unsafe {
                Ok(MfApi {
                    startup: sym(p, c"MFStartup").ok_or_else(miss)?,
                    shutdown: sym(p, c"MFShutdown").ok_or_else(miss)?,
                    mem: sym(sh, c"SHCreateMemStream").ok_or_else(miss)?,
                    bs: sym(p, c"MFCreateMFByteStreamOnStream").ok_or_else(miss)?,
                    res: sym(p, c"MFCreateSourceResolver").ok_or_else(miss)?,
                    rdr: sym(r, c"MFCreateSourceReaderFromMediaSource").ok_or_else(miss)?,
                    mt: sym(p, c"MFCreateMediaType").ok_or_else(miss)?,
                })
            }
        });
        slot.as_ref().map_err(Clone::clone)
    }
    fn mf<T>(r: Result<T, HResult>, w: &str) -> Result<T, String> {
        r.map_err(|e| format!("MF {w}: {} ({:#010x})", hr_message(e), e.code()))
    }
    unsafe fn adopt<T: DxWrapper>(raw: P, hr: HResult, w: &str) -> Result<T, String> {
        mf(hr.ok(), w)?;
        // SAFETY: On success `raw` is a uniquely owned COM interface pointer matching `T`.
        unsafe { T::from_raw_opt(raw) }.ok_or_else(|| format!("MF null {w}"))
    }
    pub(super) fn decode(bytes: &[u8], kind: &str) -> Result<NativePcm, String> {
        ok(!bytes.is_empty(), "empty audio input")?;
        let _com = ComGuard::init()?;
        let api = load_api()?;
        // SAFETY: `MFStartup` (`MF_VERSION`, `MFSTARTUP_LITE`) is ref-counted and paired in `Drop`.
        mf(unsafe { (api.startup)(0x0002_0070, 1) }.ok(), "startup")?;
        let _mf = Defer(Some(move || {
            // SAFETY: Pairs with `MFStartup` above; all MF COM objects drop inside `decode_mf`.
            let _ = unsafe { (api.shutdown)() };
        }));
        decode_mf(api, bytes, kind)
    }
    fn decode_mf(api: &MfApi, bytes: &[u8], kind: &str) -> Result<NativePcm, String> {
        let len = u32::try_from(bytes.len()).map_err(|_| "audio input exceeds 4 GiB")?;
        let url = wide_nul(&format!("clip.{kind}"));
        let (mut ot, mut obj) = (MF_OBJECT_INVALID, None);
        // SAFETY: `bytes` is non-empty; every COM pointer is adopted into RAII immediately.
        unsafe {
            let is: ComUnknown = adopt((api.mem)(bytes.as_ptr(), len), HResult::S_OK, "stream")?;
            let bs: IMFByteStream = com!(api.bs, [is.as_raw()], "byte stream");
            let res: IMFSourceResolver = com!(api.res, [], "resolver");
            let o = res.CreateObjectFromByteStream(&bs, url.as_ptr(), RF, None, &mut ot, &mut obj);
            mf(o, "open")?;
        }
        let src: IMFMediaSource = mf(obj.ok_or("no media source")?.cast(), "source")?;
        let sraw = src.as_raw();
        let mut sg = Defer(Some(move || {
            // SAFETY: `src` was not transferred to `rdr`, so shut it down here.
            unsafe { src.Shutdown() }.ok();
        }));
        let all = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
        let (km, ks) = (&MF_MT_MAJOR_TYPE, &MF_MT_SUBTYPE);
        let (va, vf) = (&MFMediaType_Audio, &MFAudioFormat_Float);
        // SAFETY: `sraw` is live (owned by `sg`); null attributes transfer shutdown to `rdr`.
        let rdr: IMFSourceReader = unsafe {
            let rdr: IMFSourceReader = com!(api.rdr, [sraw, null_mut()], "reader");
            sg.0 = None;
            rdr.SetStreamSelection(all, false).ok();
            mf(rdr.SetStreamSelection(FA, true), "select")?;
            let mt: IMFMediaType = com!(api.mt, [], "media type");
            mf(mt.SetGUID(km, va), "major type")?;
            mf(mt.SetGUID(ks, vf), "float subtype")?;
            mf(rdr.SetCurrentMediaType(FA, None, &mt), "set PCM")?;
            mf(rdr.SetStreamSelection(FA, true), "confirm")?;
            rdr
        };
        let (mut rate, mut ch) = query_fmt(&rdr)?;
        let (mut samples, mut fl, mut smp) = (Vec::new(), 0u32, None);
        let ee = MF_SOURCE_READERF_ERROR.0 as u32;
        let eos = MF_SOURCE_READERF_ENDOFSTREAM.0 as u32;
        loop {
            // SAFETY: Blocking read from the selected audio stream into locals.
            let r = unsafe { rdr.ReadSample(FA, 0, None, Some(&mut fl), None, Some(&mut smp)) };
            mf(r, "read")?;
            ok(fl & ee == 0, "MF decode error")?;
            if fl & 0x20 != 0 {
                let (nr, nc) = query_fmt(&rdr)?;
                let same = samples.is_empty() || (nr == rate && nc == ch);
                ok(same, "format changed")?;
                (rate, ch) = (nr, nc);
            }
            if let Some(s) = smp.take() {
                append_sample(&mut samples, &s, ch)?;
            }
            if fl & eos != 0 {
                break;
            }
        }
        finish(rate, ch, samples)
    }
    fn query_fmt(rdr: &IMFSourceReader) -> Result<(u32, u16), String> {
        type GetGuidFn = unsafe extern "system" fn(P, *const Guid, *mut Guid) -> HResult;
        // `IMFAttributes::GetGUID` is slot 10 in `IMFAttributesVtbl` (`mfobjects.h`).
        const GET_GUID_SLOT: usize = 10;
        // SAFETY: `rdr` is live and `FA` is selected; `IMFMediaType` inherits `IMFAttributes` at
        // offset 0 so slot 10 of its vtable is `GetGUID`.
        unsafe {
            let mt = mf(rdr.GetCurrentMediaType(FA), "query format")?;
            ok(
                mf(mt.GetMajorType(), "major type")? == MFMediaType_Audio,
                "not audio",
            )?;
            let get_guid = mt
                .as_raw()
                .cast::<*const GetGuidFn>()
                .read()
                .add(GET_GUID_SLOT)
                .read();
            let mut subtype = Guid::default();
            mf(
                get_guid(mt.as_raw(), &MF_MT_SUBTYPE, &mut subtype).ok(),
                "subtype",
            )?;
            ok(subtype == MFAudioFormat_Float, "not float PCM")?;
            let bits = mf(
                mt.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE),
                "bits per sample",
            )?;
            ok(bits == 32, "not 32-bit float")?;
            let rate = mf(mt.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND), "rate")?;
            let raw = mf(mt.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS), "ch")?;
            let ch = u16::try_from(raw).map_err(|_| "bad channels")?;
            check_spec(rate, ch)?;
            Ok((rate, ch))
        }
    }
    fn append_sample(dst: &mut Vec<f32>, sample: &IMFSample, ch: u16) -> Result<(), String> {
        let (mut base, mut len) = (null_mut(), 0u32);
        // SAFETY: `sample` is live; `Lock` is paired with `Unlock` in `_lock` on drop.
        let buf = unsafe {
            let b = mf(sample.ConvertToContiguousBuffer(), "buffer")?;
            mf(b.Lock(&mut base, None, Some(&mut len)), "lock")?;
            b
        };
        let _lock = Defer(Some(|| {
            // SAFETY: `_lock` is constructed immediately after `Lock` succeeded above.
            unsafe { buf.Unlock() }.ok();
        }));
        let n = usize::try_from(len).unwrap_or(usize::MAX);
        ok(n <= isize::MAX as usize, "buffer too large")?;
        let fb = usize::from(ch) * 4;
        let aligned = (n / fb) * fb;
        if base.is_null() || aligned == 0 {
            return Ok(());
        }
        // SAFETY: `base` is non-null, locked by `_lock`, and initialized for `aligned <= n` bytes.
        let raw = unsafe { core::slice::from_raw_parts(base, aligned) };
        reserve(dst, aligned / 4)?;
        let c4 = |c: &[u8]| fin(f32::from_ne_bytes([c[0], c[1], c[2], c[3]]));
        dst.extend(raw.chunks_exact(4).map(c4));
        Ok(())
    }
}
