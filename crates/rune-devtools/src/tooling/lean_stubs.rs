//! Thin zero-cost compile-time stubs for internal tooling modules (`interaction`, `record`,
//! `virtual_desktop`) in lean release builds compiled without `tooling` or `devtools`.
//!
//! Keeps internal runtime, overlay, and CLI argument wiring compiling cleanly without linking
//! headless rendering, virtual-desktop compositing, ffmpeg recording, or OTLP interaction
//! telemetry into production release binaries.

#![forbid(unsafe_code)]

#[allow(dead_code)]
#[doc(hidden)] pub mod interaction {
    use std::sync::Arc;
    use std::time::Duration;

    use crate::frame::profile::{PHASES, Phase};
    use crate::time::Instant;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[doc(hidden)] pub enum Cause {
        Queued,
    }

    #[doc(hidden)] pub struct Stacks;

    #[derive(Clone)]
    #[doc(hidden)] pub struct Name {
        pub text: Arc<str>,
    }

    #[derive(Default)]
    #[doc(hidden)] pub struct Names;

    impl Names {
        #[inline(always)]
        #[doc(hidden)] pub fn control(&mut self, _path: &str) -> Name {
            Name {
                text: Arc::from(""),
            }
        }

        #[inline(always)]
        #[doc(hidden)] pub fn fixed(&mut self, s: &'static str) -> Name {
            Name { text: Arc::from(s) }
        }

        #[inline(always)]
        #[doc(hidden)] pub fn route(&mut self, _page: Option<&str>, _modal: Option<&str>) -> Name {
            Name {
                text: Arc::from(""),
            }
        }
    }

    #[doc(hidden)] pub struct Note {
        pub route: Name,
        pub control: Name,
        pub action: &'static str,
        pub rank: u8,
    }

    #[doc(hidden)] pub struct Timed {
        pub arrived: Instant,
        pub frame_start: Instant,
        pub handler_ms: f64,
        pub note: Note,
        pub why: u16,
        pub commits: u32,
    }

    #[doc(hidden)] pub struct Finished {
        pub timed: Timed,
        pub cpu_ms: Option<f64>,
        pub stacks: Option<Stacks>,
        pub built: Instant,
        pub phases: [f64; PHASES],
        pub shaped: u32,
        pub submitted: Instant,
        pub present: Instant,
        pub cause: Option<Cause>,
        pub slow: bool,
    }

    #[doc(hidden)] pub struct Slow {
        pub route: Arc<str>,
        pub control: Arc<str>,
        pub action: &'static str,
        pub arrived: Instant,
        pub frame_start: Instant,
        pub built: Instant,
        pub submitted: Instant,
        pub present: Instant,
        pub handler_ms: f64,
        pub phases: [f64; PHASES],
        pub why: u16,
        pub commits: u32,
        pub shaped: u32,
        pub nodes: usize,
        pub reused: usize,
        pub rebuilt: Vec<(Arc<str>, usize)>,
        pub cpu_ms: Option<f64>,
        pub cause: Cause,
        pub stacks: Option<Stacks>,
    }

    #[doc(hidden)] pub struct SlowFrame;

    #[derive(Default)]
    #[doc(hidden)] pub struct Tracker {
        pub names: Names,
        pub reused: Vec<(usize, usize)>,
    }

    impl Tracker {
        #[inline(always)]
        #[doc(hidden)] pub fn frame_begins(&mut self, _queued: bool) -> Option<Finished> {
            None
        }

        #[inline(always)]
        #[doc(hidden)] pub fn breached(&self, _note: &Note) -> bool {
            false
        }

        #[inline(always)]
        #[doc(hidden)] pub fn noted(
            &mut self,
            _note: Note,
            _at: Option<Instant>,
            _started: Instant,
            _handler: Duration,
        ) {
        }

        #[inline(always)]
        #[doc(hidden)] pub fn committed(&mut self, _why: u16) {}

        #[inline(always)]
        #[doc(hidden)] pub fn built(&mut self, _shaped: u32, _nodes: usize) -> Option<SlowFrame> {
            None
        }

        #[inline(always)]
        #[doc(hidden)] pub fn finish(
            &mut self,
            _submitted: Instant,
            _presents_at: Option<Instant>,
        ) -> Option<Finished> {
            None
        }

        #[inline(always)]
        #[doc(hidden)] pub fn roll(&mut self, _force: bool) {}
    }

    #[inline(always)]
    #[doc(hidden)] pub fn on() -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *ON.get_or_init(|| {
                std::env::var_os("RUNE_PERF")
                    .as_deref()
                    .and_then(std::ffi::OsStr::to_str)
                    .map(str::trim)
                    == Some("1")
            })
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn active() -> bool {
        false
    }

    #[inline(always)]
    #[doc(hidden)] pub fn add(_phase: Phase, _ms: f64) {}

    #[inline(always)]
    #[doc(hidden)] pub fn hurry() {}

    #[inline(always)]
    #[doc(hidden)] pub fn send_frame(_frame: SlowFrame) {}

    #[inline(always)]
    #[doc(hidden)] pub fn send(_slow: Slow) {}

    #[inline(always)]
    #[doc(hidden)] pub fn flush() {}
}

#[allow(dead_code)]
#[doc(hidden)] pub mod record {
    #[allow(unused_imports)]
    #[doc(hidden)] pub use crate::app::args::{ProResProfile, VideoCodec};

    #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
    #[doc(hidden)] pub fn parse_video_codec(v: &str) -> Result<VideoCodec, String> {
        let s = v.trim();
        if s.eq_ignore_ascii_case("h264") {
            Ok(VideoCodec::H264)
        } else if s.eq_ignore_ascii_case("hevc") || s.eq_ignore_ascii_case("h265") {
            Ok(VideoCodec::Hevc)
        } else {
            Err(["--codec is h264 or hevc: ", v].concat())
        }
    }

    #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
    #[doc(hidden)] pub fn parse_prores_profile(v: &str) -> Result<ProResProfile, String> {
        let s = v.trim();
        if s.eq_ignore_ascii_case("422hq") || s.eq_ignore_ascii_case("422-hq") {
            Ok(ProResProfile::Hq422)
        } else if s.eq_ignore_ascii_case("4444") {
            Ok(ProResProfile::ProRes4444)
        } else if s.eq_ignore_ascii_case("4444xq") || s.eq_ignore_ascii_case("4444-xq") {
            Ok(ProResProfile::ProRes4444Xq)
        } else {
            Err(["--prores is 4444, 4444xq or 422hq: ", v].concat())
        }
    }

    #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
    #[doc(hidden)] pub fn parse_crf(v: &str) -> Result<u8, String> {
        let s = v.trim();
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(["--crf must be an integer in 0..=63: ", v].concat());
        }
        s.parse::<u8>()
            .ok()
            .filter(|&n| n <= 63)
            .ok_or_else(|| ["--crf must be an integer in 0..=63: ", v].concat())
    }

    #[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
    #[doc(hidden)] pub fn parse_bitrate(v: &str) -> Result<String, String> {
        let s = v.trim();
        if s.is_empty() || s.len() > 32 || !s.is_ascii() {
            return Err([
                "--bitrate must be a positive rate such as 20M or 8000k: ",
                v,
            ]
            .concat());
        }
        let bytes = s.as_bytes();
        let (num, unit) = match *bytes.last().unwrap() {
            b'k' | b'K' => (&s[..s.len() - 1], Some('k')),
            b'm' | b'M' => (&s[..s.len() - 1], Some('M')),
            b'g' | b'G' => (&s[..s.len() - 1], Some('G')),
            _ => (s, None),
        };
        if num.is_empty()
            || num.starts_with('.')
            || num.ends_with('.')
            || num.bytes().filter(|&b| b == b'.').count() > 1
            || !num.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            || !num.parse::<f64>().is_ok_and(|n| n.is_finite() && n > 0.0)
        {
            return Err([
                "--bitrate must be a positive rate such as 20M or 8000k: ",
                v,
            ]
            .concat());
        }
        Ok(match unit {
            Some(u) => {
                let mut rate = String::with_capacity(num.len() + 1);
                rate.push_str(num);
                rate.push(u);
                rate
            }
            None => num.to_owned(),
        })
    }
}

#[allow(dead_code)]
#[doc(hidden)] pub mod virtual_desktop {
    #[doc(hidden)] pub trait Member {}

    #[doc(hidden)] pub mod displays {
        #[derive(Clone, Debug, PartialEq)]
        #[doc(hidden)] pub struct VirtualDisplay {
            pub id: u32,
            pub frame: [f64; 4],
            pub scale: f64,
            pub primary: bool,
        }

        #[derive(Clone, Debug, PartialEq)]
        #[doc(hidden)] pub struct VirtualDesktop {
            pub displays: Vec<VirtualDisplay>,
            pub pointer: Option<(f64, f64)>,
        }

        impl VirtualDesktop {
            pub fn primary(&self) -> &VirtualDisplay {
                self.displays
                    .iter()
                    .find(|d| d.primary)
                    .unwrap_or(&self.displays[0])
            }
        }
    }
}
