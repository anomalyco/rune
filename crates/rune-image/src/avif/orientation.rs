//! Hardened, zero-dependency ISO-BMFF parser for AVIF primary-item orientation properties
//! (`irot` and `imir`, ISO/IEC 23008-12 §6.5.10 and §6.5.12).
//!
//! Compiles on every target and feature combination so both pre-decode probing (`probe_raster`)
//! and native AVIF decoding (`avif::rgba_with_limits`) share one bounded parser and one dihedral
//! (`D4`) transform model.

/// Maximum ISO-BMFF container nesting depth inspected while reading AVIF orientation boxes.
pub(super) const MAX_BOX_DEPTH: usize = 8;
/// Maximum total ISO-BMFF boxes visited during a single AVIF orientation scan.
pub(super) const MAX_BOXES: usize = 4_096;
/// Maximum `ipco` item properties collected during a single AVIF orientation scan.
pub(super) const MAX_PROPERTIES: usize = 4_096;
/// Maximum `ipma` entries and property associations visited during a single AVIF orientation scan.
pub(super) const MAX_ASSOCIATIONS: usize = 4_096;

/// Composed dihedral (`D4`) display transform from AVIF/HEIF `irot` and `imir` item properties.
///
/// Canonical form: apply `cw_turns * 90°` clockwise first, then mirror left-to-right when
/// `flip_h` is `true`. Every ordered sequence of `irot` and `imir` properties reduces uniquely
/// to one of the 8 elements of `D4`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct AvifOrientation {
    /// Clockwise 90-degree quarter-turns applied first (`0..=3`).
    cw_turns: u8,
    /// Horizontal (left-to-right) flip applied after rotation.
    flip_h: bool,
}

impl AvifOrientation {
    /// Identity transform (no rotation or mirroring).
    pub(crate) const IDENTITY: Self = Self { cw_turns: 0, flip_h: false };

    /// Composes an `irot` property (ISO/IEC 23008-12 §6.5.10) after the current transform.
    ///
    /// `angle` (2 LSBs, `0..=3`) specifies `angle * 90°` **counter-clockwise**.
    pub(crate) fn apply_irot(&mut self, angle: u8) {
        let cw = (4 - (angle & 0x03)) & 0x03;
        self.cw_turns = if self.flip_h {
            (self.cw_turns + 4 - cw) & 0x03
        } else {
            (self.cw_turns + cw) & 0x03
        };
    }

    /// Composes an `imir` property (ISO/IEC 23008-12 §6.5.12) after the current transform.
    ///
    /// `axis` (1 LSB): `0` flips top-to-bottom (vertical mirror); `1` flips left-to-right
    /// (horizontal mirror).
    pub(crate) fn apply_imir(&mut self, axis: u8) {
        if (axis & 0x01) == 0 {
            // Top-to-bottom flip equals FlipH ∘ Rot180, and Rot180 commutes with FlipH.
            self.cw_turns = (self.cw_turns + 2) & 0x03;
        }
        self.flip_h = !self.flip_h;
    }

    /// Returns `true` when the composed transform swaps width and height (90° or 270° turn).
    pub(crate) const fn swaps_axes(self) -> bool {
        (self.cw_turns & 1) == 1
    }

    /// Returns display `[width, height]` after applying this transform to encoded `(w, h)`.
    pub(crate) const fn upright_dimensions(self, w: u32, h: u32) -> [u32; 2] {
        if self.swaps_axes() { [h, w] } else { [w, h] }
    }

    /// Applies this `D4` transform directly to a straight-alpha RGBA8 buffer in pure Rust,
    /// without depending on the optional `image` crate.
    #[cfg_attr(
        not(any(test, all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))),
        allow(dead_code)
    )]
    pub(crate) fn apply_rgba(
        self,
        w: u32,
        h: u32,
        rgba: Vec<u8>,
    ) -> Result<(u32, u32, Vec<u8>), crate::ImageError> {
        let turns = self.cw_turns & 0x03;
        if turns == 0 && !self.flip_h {
            return Ok((w, h, rgba));
        }
        let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
        if expected != Some(rgba.len()) {
            return Err(crate::ImageError("RGBA image dimensions or byte length are invalid".into()));
        }
        let [dw, dh] = self.upright_dimensions(w, h);
        let mut out = vec![0u8; rgba.len()];
        let (wu, hu, dwu) = (w as usize, h as usize, dw as usize);
        for y in 0..hu {
            for x in 0..wu {
                let (dx, dy) = match (turns, self.flip_h) {
                    (1, false) => (hu - 1 - y, x),
                    (2, false) => (wu - 1 - x, hu - 1 - y),
                    (3, false) => (y, wu - 1 - x),
                    (0, true) => (wu - 1 - x, y),
                    (1, true) => (y, x),
                    (2, true) => (x, hu - 1 - y),
                    (3, true) => (hu - 1 - y, wu - 1 - x),
                    _ => unreachable!(),
                };
                let src = (y * wu + x) * 4;
                let dst = (dy * dwu + dx) * 4;
                out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
            }
        }
        Ok((dw, dh, out))
    }

    /// Converts this `D4` transform into [`image::metadata::Orientation`], matching
    /// `DynamicImage::apply_orientation` (`Rotate90FlipH` = rotate 90° CW then flip horizontally;
    /// `Rotate270FlipH` = rotate 270° CW then flip horizontally).
    #[cfg(all(
        test,
        any(
            feature = "png",
            all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
            )
        )
    ))]
    pub(super) const fn to_image_orientation(self) -> crate::image_crate::metadata::Orientation {
        use crate::image_crate::metadata::Orientation;
        match (self.cw_turns & 0x03, self.flip_h) {
            (0, false) => Orientation::NoTransforms,
            (1, false) => Orientation::Rotate90,
            (2, false) => Orientation::Rotate180,
            (_, false) => Orientation::Rotate270,
            (0, true) => Orientation::FlipHorizontal,
            (1, true) => Orientation::Rotate90FlipH,
            (2, true) => Orientation::FlipVertical,
            (_, true) => Orientation::Rotate270FlipH,
        }
    }
}

/// Parses the composed primary-item `irot`/`imir` orientation from an ISO-BMFF AVIF container.
///
/// Strictly bounds-checked with explicit box-depth, box-count, property-count, and association
/// caps so malformed, truncated, zero-size, or deeply nested inputs return `None` without
/// panicking or spinning.
pub(super) fn parse_orientation(bytes: &[u8]) -> Option<AvifOrientation> {
    let mut budget = ScanBudget {
        boxes_left: MAX_BOXES,
        assocs_left: MAX_ASSOCIATIONS,
    };
    parse_top_level(bytes, 0, &mut budget).ok()
}

struct ScanBudget {
    boxes_left: usize,
    assocs_left: usize,
}

struct RawBox<'a> {
    kind: [u8; 4],
    payload: &'a [u8],
}

#[derive(Clone, Copy)]
enum TransformProp {
    Irot(u8),
    Imir(u8),
    Other,
}

fn parse_top_level(
    bytes: &[u8],
    depth: usize,
    budget: &mut ScanBudget,
) -> Result<AvifOrientation, ()> {
    if depth >= MAX_BOX_DEPTH {
        return Err(());
    }
    let mut pos = 0usize;
    let mut parsed: Option<AvifOrientation> = None;
    while let Some(b) = next_box(bytes, &mut pos, budget)? {
        if &b.kind == b"meta" {
            if parsed.is_some() {
                return Err(());
            }
            parsed = Some(parse_meta(b.payload, depth + 1, budget)?);
        }
    }
    parsed.ok_or(())
}

fn parse_meta(
    data: &[u8],
    depth: usize,
    budget: &mut ScanBudget,
) -> Result<AvifOrientation, ()> {
    if depth >= MAX_BOX_DEPTH {
        return Err(());
    }
    let (version, flags, rest) = split_fullbox(data)?;
    if version != 0 || flags != 0 {
        return Err(());
    }

    let mut primary_item_id: Option<u32> = None;
    let mut saw_iprp = false;
    let mut properties: Vec<TransformProp> = Vec::new();
    let mut associations: Vec<(u32, usize)> = Vec::new();
    let mut pos = 0usize;

    while let Some(b) = next_box(rest, &mut pos, budget)? {
        match &b.kind {
            b"pitm" => {
                if primary_item_id.is_some() {
                    return Err(());
                }
                let (v, f, mut d) = split_fullbox(b.payload)?;
                if f != 0 {
                    return Err(());
                }
                let id = match v {
                    0 => u32::from(read_u16(&mut d)?),
                    1 => read_u32(&mut d)?,
                    _ => return Err(()),
                };
                primary_item_id = Some(id);
            }
            b"iprp" => {
                if saw_iprp {
                    return Err(());
                }
                saw_iprp = true;
                parse_iprp(b.payload, depth + 1, budget, &mut properties, &mut associations)?;
            }
            _ => {}
        }
    }

    let primary_id = primary_item_id.ok_or(())?;
    let mut orientation = AvifOrientation::IDENTITY;
    for &(item_id, prop_idx) in &associations {
        if item_id != primary_id {
            continue;
        }
        match properties.get(prop_idx) {
            Some(&TransformProp::Irot(angle)) => orientation.apply_irot(angle),
            Some(&TransformProp::Imir(axis)) => orientation.apply_imir(axis),
            Some(&TransformProp::Other) | None => {}
        }
    }
    Ok(orientation)
}

fn parse_iprp(
    data: &[u8],
    depth: usize,
    budget: &mut ScanBudget,
    properties: &mut Vec<TransformProp>,
    associations: &mut Vec<(u32, usize)>,
) -> Result<(), ()> {
    if depth >= MAX_BOX_DEPTH {
        return Err(());
    }
    let mut saw_ipco = false;
    let mut pos = 0usize;
    while let Some(b) = next_box(data, &mut pos, budget)? {
        match &b.kind {
            b"ipco" => {
                if saw_ipco {
                    return Err(());
                }
                saw_ipco = true;
                parse_ipco(b.payload, depth + 1, budget, properties)?;
            }
            b"ipma" => parse_ipma(b.payload, budget, associations)?,
            _ => return Err(()),
        }
    }
    Ok(())
}

fn parse_ipco(
    data: &[u8],
    depth: usize,
    budget: &mut ScanBudget,
    properties: &mut Vec<TransformProp>,
) -> Result<(), ()> {
    if depth >= MAX_BOX_DEPTH {
        return Err(());
    }
    let mut pos = 0usize;
    while let Some(p) = next_box(data, &mut pos, budget)? {
        if properties.len() >= MAX_PROPERTIES {
            return Err(());
        }
        let prop = match &p.kind {
            b"irot" => {
                let &[byte] = p.payload else { return Err(()); };
                TransformProp::Irot(byte & 0x03)
            }
            b"imir" => {
                let &[byte] = p.payload else { return Err(()); };
                TransformProp::Imir(byte & 0x01)
            }
            _ => TransformProp::Other,
        };
        properties.push(prop);
    }
    Ok(())
}

fn parse_ipma(
    data: &[u8],
    budget: &mut ScanBudget,
    associations: &mut Vec<(u32, usize)>,
) -> Result<(), ()> {
    let (version, flags, mut d) = split_fullbox(data)?;
    if version > 1 {
        return Err(());
    }
    let entry_count = usize::try_from(read_u32(&mut d)?).map_err(|_| ())?;
    let min_entry = if version == 0 { 3usize } else { 5usize };
    if entry_count > d.len() / min_entry || entry_count > budget.assocs_left {
        return Err(());
    }
    let assoc_bytes = if (flags & 1) != 0 { 2usize } else { 1usize };

    for _ in 0..entry_count {
        if budget.assocs_left == 0 {
            return Err(());
        }
        budget.assocs_left -= 1;
        let item_id = if version == 0 {
            u32::from(read_u16(&mut d)?)
        } else {
            read_u32(&mut d)?
        };
        let assoc_count = usize::from(read_u8(&mut d)?);
        if assoc_count > d.len() / assoc_bytes || assoc_count > budget.assocs_left {
            return Err(());
        }
        for _ in 0..assoc_count {
            budget.assocs_left -= 1;
            let prop_index = if (flags & 1) != 0 {
                read_u16(&mut d)? & 0x7fff
            } else {
                u16::from(read_u8(&mut d)? & 0x7f)
            };
            if prop_index != 0 {
                associations.push((item_id, usize::from(prop_index - 1)));
            }
        }
    }
    Ok(())
}

fn next_box<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
    budget: &mut ScanBudget,
) -> Result<Option<RawBox<'a>>, ()> {
    if *pos == bytes.len() {
        return Ok(None);
    }
    if *pos > bytes.len() || budget.boxes_left == 0 {
        return Err(());
    }
    budget.boxes_left -= 1;

    let hdr_end = pos.checked_add(8).ok_or(())?;
    let header = bytes.get(*pos..hdr_end).ok_or(())?;
    let size_bytes: [u8; 4] = header.get(..4).ok_or(())?.try_into().map_err(|_| ())?;
    let kind: [u8; 4] = header.get(4..8).ok_or(())?.try_into().map_err(|_| ())?;
    let size32 = u32::from_be_bytes(size_bytes);

    let (mut payload_start, end) = match size32 {
        0 => (hdr_end, bytes.len()),
        1 => {
            let wide_end = pos.checked_add(16).ok_or(())?;
            let wide: [u8; 8] = bytes.get(hdr_end..wide_end).ok_or(())?.try_into().map_err(|_| ())?;
            let size64 = u64::from_be_bytes(wide);
            if size64 < 16 {
                return Err(());
            }
            let size = usize::try_from(size64).map_err(|_| ())?;
            let end = pos.checked_add(size).filter(|&e| e <= bytes.len()).ok_or(())?;
            (wide_end, end)
        }
        2..=7 => return Err(()),
        s => {
            let size = usize::try_from(s).map_err(|_| ())?;
            let end = pos.checked_add(size).filter(|&e| e <= bytes.len()).ok_or(())?;
            (hdr_end, end)
        }
    };

    if kind == *b"uuid" {
        payload_start = payload_start.checked_add(16).filter(|&p| p <= end).ok_or(())?;
    }
    let payload = bytes.get(payload_start..end).ok_or(())?;
    *pos = end;
    Ok(Some(RawBox { kind, payload }))
}

fn split_fullbox(data: &[u8]) -> Result<(u8, u32, &[u8]), ()> {
    let (head, rest) = data.split_at_checked(4).ok_or(())?;
    let bytes: [u8; 4] = head.try_into().map_err(|_| ())?;
    let flags = (u32::from(bytes[1]) << 16) | (u32::from(bytes[2]) << 8) | u32::from(bytes[3]);
    Ok((bytes[0], flags, rest))
}

fn read_u8(data: &mut &[u8]) -> Result<u8, ()> {
    let (&b, rest) = data.split_first().ok_or(())?;
    *data = rest;
    Ok(b)
}

fn read_u16(data: &mut &[u8]) -> Result<u16, ()> {
    let (head, rest) = data.split_at_checked(2).ok_or(())?;
    let bytes: [u8; 2] = head.try_into().map_err(|_| ())?;
    *data = rest;
    Ok(u16::from_be_bytes(bytes))
}

fn read_u32(data: &mut &[u8]) -> Result<u32, ()> {
    let (head, rest) = data.split_at_checked(4).ok_or(())?;
    let bytes: [u8; 4] = head.try_into().map_err(|_| ())?;
    *data = rest;
    Ok(u32::from_be_bytes(bytes))
}
