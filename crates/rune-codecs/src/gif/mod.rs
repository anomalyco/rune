//! GIF87a and GIF89a streaming frame-by-frame decoder.

mod decode;
mod lzw;

use alloc::vec::Vec;

pub use decode::{GifDecoder, OwnedGifDecoder, decode_first_frame_rgba8, read_info};

/// GIF header version identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GifVersion {
    /// `GIF87a`.
    Gif87a,
    /// `GIF89a`.
    Gif89a,
}

/// Frame disposal method from a GIF89a Graphic Control Extension.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum DisposalMethod {
    /// No disposal specified (0); callers normally leave the canvas as-is.
    #[default]
    None = 0,
    /// Do not dispose (1): keep the frame on the canvas.
    Keep = 1,
    /// Restore to background color / transparent black (2).
    Background = 2,
    /// Restore to previous canvas contents prior to drawing this frame (3).
    Previous = 3,
}

/// Loop count parsed from a `NETSCAPE2.0` or `ANIMEXTS1.0` Application Extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
    /// Repeat `n` additional times (`0` when no looping extension is present).
    Finite(u16),
    /// Loop indefinitely (Netscape/ANIMEXTS loop count `0`).
    Infinite,
}

impl Default for Repeat {
    #[inline]
    fn default() -> Self {
        Self::Finite(0)
    }
}

/// Logical screen descriptor and top-level metadata parsed from a GIF header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GifInfo {
    /// File version (`GIF87a` or `GIF89a`).
    pub version: GifVersion,
    /// Logical screen width in pixels.
    pub width: u16,
    /// Logical screen height in pixels.
    pub height: u16,
    /// Global color table RGB triplets, if present.
    pub global_color_table: Option<Vec<[u8; 3]>>,
    /// Index of the background color in the global color table.
    pub background_color_index: u8,
    /// Raw pixel aspect ratio byte from the logical screen descriptor.
    pub pixel_aspect_ratio: u8,
    /// Animation repeat policy (`NETSCAPE2.0` / `ANIMEXTS1.0`).
    pub repeat: Repeat,
    /// Embedded ICC profile from an `ICCRGBG1012` Application Extension, if present.
    pub icc_profile: Option<Vec<u8>>,
}

/// Descriptor and Graphic Control Extension metadata for one GIF image frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GifFrameInfo {
    /// Left offset in logical screen pixels.
    pub left: u16,
    /// Top offset in logical screen pixels.
    pub top: u16,
    /// Frame width in pixels (`>= 1`).
    pub width: u16,
    /// Frame height in pixels (`>= 1`).
    pub height: u16,
    /// `true` if the frame was stored with 4-pass GIF interlacing (already de-interlaced in output).
    pub interlaced: bool,
    /// Frame delay in centiseconds (`1/100` s) from the preceding Graphic Control Extension.
    pub delay: u16,
    /// Disposal method to apply after displaying this frame.
    pub dispose: DisposalMethod,
    /// Transparent color index, if transparency was enabled in the Graphic Control Extension.
    pub transparent: Option<u8>,
    /// `true` if this frame supplied its own local color table.
    pub has_local_color_table: bool,
}

impl GifFrameInfo {
    /// Returns the frame delay in milliseconds (`delay * 10`).
    #[inline]
    pub const fn delay_ms(&self) -> u32 {
        (self.delay as u32) * 10
    }
}

/// One decoded GIF frame expanded to RGBA8 and de-interlaced.
///
/// Transparent pixels are emitted as `[0, 0, 0, 0]` and opaque pixels as `[r, g, b, 255]`, so the
/// output is identical for straight and premultiplied alpha consumers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GifFrame {
    /// Frame geometry, timing, and disposal metadata.
    pub info: GifFrameInfo,
    /// Packed RGBA8 pixels of length `info.width * info.height * 4`.
    pub pixels: Vec<u8>,
}