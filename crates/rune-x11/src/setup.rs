//! X11 connection setup (`xcb_get_setup`) parser.

use super::errors::ParseError;
use super::wire::check_capacity;

/// Byte order of X11 image/bitmap data (`Setup::image_byte_order`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ImageOrder(pub u8);

impl ImageOrder {
    pub const LSB_FIRST: Self = Self(0);
    pub const MSB_FIRST: Self = Self(1);
}

/// Visual color class (`Visualtype::class`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct VisualClass(pub u8);

impl VisualClass {
    pub const STATIC_GRAY: Self = Self(0);
    pub const GRAY_SCALE: Self = Self(1);
    pub const STATIC_COLOR: Self = Self(2);
    pub const PSEUDO_COLOR: Self = Self(3);
    pub const TRUE_COLOR: Self = Self(4);
    pub const DIRECT_COLOR: Self = Self(5);
}

/// Supported pixmap format entry in [`Setup::pixmap_formats`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub depth: u8,
    pub bits_per_pixel: u8,
    pub scanline_pad: u8,
}

/// Visual descriptor entry in [`Depth::visuals`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Visualtype {
    pub visual_id: u32,
    pub class: VisualClass,
    pub bits_per_rgb_value: u8,
    pub colormap_entries: u16,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
}

/// Depth descriptor entry in [`Screen::allowed_depths`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Depth {
    pub depth: u8,
    pub visuals: Vec<Visualtype>,
}

/// Screen descriptor entry in [`Setup::roots`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub root: u32,
    pub default_colormap: u32,
    pub white_pixel: u32,
    pub black_pixel: u32,
    pub current_input_masks: u32,
    pub width_in_pixels: u16,
    pub height_in_pixels: u16,
    pub width_in_millimeters: u16,
    pub height_in_millimeters: u16,
    pub min_installed_maps: u16,
    pub max_installed_maps: u16,
    pub root_visual: u32,
    pub backing_stores: u8,
    pub save_unders: bool,
    pub root_depth: u8,
    pub allowed_depths: Vec<Depth>,
}

/// Parsed X11 connection setup structure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setup {
    pub status: u8,
    pub protocol_major_version: u16,
    pub protocol_minor_version: u16,
    pub release_number: u32,
    pub resource_id_base: u32,
    pub resource_id_mask: u32,
    pub motion_buffer_size: u32,
    pub maximum_request_length: u16,
    pub image_byte_order: ImageOrder,
    pub bitmap_format_bit_order: ImageOrder,
    pub bitmap_format_scanline_unit: u8,
    pub bitmap_format_scanline_pad: u8,
    pub min_keycode: u8,
    pub max_keycode: u8,
    pub vendor: Vec<u8>,
    pub pixmap_formats: Vec<Format>,
    pub roots: Vec<Screen>,
}

#[inline]
fn read_u16(buf: &[u8], off: usize) -> Result<u16, ParseError> {
    let bytes: [u8; 2] = buf
        .get(off..off + 2)
        .ok_or(ParseError::InsufficientData)?
        .try_into()
        .map_err(|_| ParseError::InsufficientData)?;
    Ok(u16::from_ne_bytes(bytes))
}

#[inline]
fn read_u32(buf: &[u8], off: usize) -> Result<u32, ParseError> {
    let bytes: [u8; 4] = buf
        .get(off..off + 4)
        .ok_or(ParseError::InsufficientData)?
        .try_into()
        .map_err(|_| ParseError::InsufficientData)?;
    Ok(u32::from_ne_bytes(bytes))
}

impl Setup {
    /// Parses a native-endian X11 setup buffer (such as the slice behind `xcb_get_setup`).
    pub fn parse(buf: &[u8]) -> Result<Self, ParseError> {
        if buf.len() < 40 {
            return Err(ParseError::InsufficientData);
        }
        let status = buf[0];
        let protocol_major_version = read_u16(buf, 2)?;
        let protocol_minor_version = read_u16(buf, 4)?;
        let release_number = read_u32(buf, 8)?;
        let resource_id_base = read_u32(buf, 12)?;
        let resource_id_mask = read_u32(buf, 16)?;
        let motion_buffer_size = read_u32(buf, 20)?;
        let vendor_len = usize::from(read_u16(buf, 24)?);
        let maximum_request_length = read_u16(buf, 26)?;
        let roots_len = usize::from(buf[28]);
        let formats_len = usize::from(buf[29]);
        let image_byte_order = ImageOrder(buf[30]);
        let bitmap_format_bit_order = ImageOrder(buf[31]);
        let bitmap_format_scanline_unit = buf[32];
        let bitmap_format_scanline_pad = buf[33];
        let min_keycode = buf[34];
        let max_keycode = buf[35];

        let mut pos = 40usize;
        let vendor = buf
            .get(pos..pos.checked_add(vendor_len).ok_or(ParseError::InsufficientData)?)
            .ok_or(ParseError::InsufficientData)?
            .to_vec();
        let vendor_padded = (vendor_len + 3) & !3;
        pos = pos.checked_add(vendor_padded).ok_or(ParseError::InsufficientData)?;

        let mut pixmap_formats = Vec::with_capacity(check_capacity(buf.len().saturating_sub(pos), formats_len, 8)?);
        for _ in 0..formats_len {
            let chunk = buf.get(pos..pos + 8).ok_or(ParseError::InsufficientData)?;
            pixmap_formats.push(Format {
                depth: chunk[0],
                bits_per_pixel: chunk[1],
                scanline_pad: chunk[2],
            });
            pos += 8;
        }

        let mut roots = Vec::with_capacity(check_capacity(buf.len().saturating_sub(pos), roots_len, 40)?);
        for _ in 0..roots_len {
            if buf.len().saturating_sub(pos) < 40 {
                return Err(ParseError::InsufficientData);
            }
            let root = read_u32(buf, pos)?;
            let default_colormap = read_u32(buf, pos + 4)?;
            let white_pixel = read_u32(buf, pos + 8)?;
            let black_pixel = read_u32(buf, pos + 12)?;
            let current_input_masks = read_u32(buf, pos + 16)?;
            let width_in_pixels = read_u16(buf, pos + 20)?;
            let height_in_pixels = read_u16(buf, pos + 22)?;
            let width_in_millimeters = read_u16(buf, pos + 24)?;
            let height_in_millimeters = read_u16(buf, pos + 26)?;
            let min_installed_maps = read_u16(buf, pos + 28)?;
            let max_installed_maps = read_u16(buf, pos + 30)?;
            let root_visual = read_u32(buf, pos + 32)?;
            let backing_stores = buf[pos + 36];
            let save_unders = buf[pos + 37] != 0;
            let root_depth = buf[pos + 38];
            let allowed_depths_len = usize::from(buf[pos + 39]);
            pos += 40;

            let mut allowed_depths = Vec::with_capacity(check_capacity(buf.len().saturating_sub(pos), allowed_depths_len, 8)?);
            for _ in 0..allowed_depths_len {
                if buf.len().saturating_sub(pos) < 8 {
                    return Err(ParseError::InsufficientData);
                }
                let depth = buf[pos];
                let visuals_len = usize::from(read_u16(buf, pos + 2)?);
                pos += 8;

                let mut visuals = Vec::with_capacity(check_capacity(buf.len().saturating_sub(pos), visuals_len, 24)?);
                for _ in 0..visuals_len {
                    if buf.len().saturating_sub(pos) < 24 {
                        return Err(ParseError::InsufficientData);
                    }
                    visuals.push(Visualtype {
                        visual_id: read_u32(buf, pos)?,
                        class: VisualClass(buf[pos + 4]),
                        bits_per_rgb_value: buf[pos + 5],
                        colormap_entries: read_u16(buf, pos + 6)?,
                        red_mask: read_u32(buf, pos + 8)?,
                        green_mask: read_u32(buf, pos + 12)?,
                        blue_mask: read_u32(buf, pos + 16)?,
                    });
                    pos += 24;
                }
                allowed_depths.push(Depth { depth, visuals });
            }

            roots.push(Screen {
                root,
                default_colormap,
                white_pixel,
                black_pixel,
                current_input_masks,
                width_in_pixels,
                height_in_pixels,
                width_in_millimeters,
                height_in_millimeters,
                min_installed_maps,
                max_installed_maps,
                root_visual,
                backing_stores,
                save_unders,
                root_depth,
                allowed_depths,
            });
        }

        Ok(Self {
            status,
            protocol_major_version,
            protocol_minor_version,
            release_number,
            resource_id_base,
            resource_id_mask,
            motion_buffer_size,
            maximum_request_length,
            image_byte_order,
            bitmap_format_bit_order,
            bitmap_format_scanline_unit,
            bitmap_format_scanline_pad,
            min_keycode,
            max_keycode,
            vendor,
            pixmap_formats,
            roots,
        })
    }
}