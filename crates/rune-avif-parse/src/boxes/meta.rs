//! `meta` container and child box parsers (`hdlr`, `pitm`, `iloc`, `iinf`, `iref`, `iprp`).

use alloc::vec::Vec;

use super::BoxIter;
use super::FourCc;
use super::is_plain_container;
use super::read_cstr;
use super::read_fourcc;
use super::read_u8;
use super::read_u16;
use super::read_u32;
use super::read_var_u64;
use super::split_fullbox;
use super::validate_nested_container;
use crate::error::AvifError;
use crate::error::BoxBudget;
use crate::error::ParseLimits;
use crate::error::Result;
use crate::error::checked_add_u64;
use crate::error::checked_add_usize;
use crate::error::to_usize_u32;
use crate::error::try_push;
use crate::error::try_vec_with_capacity;
use crate::props::Property;
use crate::props::parse_property;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConstructionMethod {
    File,
    Idat,
    Item,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ItemExtent {
    pub(crate) offset: u64,
    pub(crate) length: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ItemLocation {
    item_id: u32,
    pub(crate) method: ConstructionMethod,
    extent_start: usize,
    extent_count: usize,
}

#[derive(Default)]
struct ItemLocationTable {
    locations: Vec<ItemLocation>,
    extents: Vec<ItemExtent>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ItemInfo {
    item_id: u32,
    pub(crate) protection_index: u16,
    pub(crate) item_type: FourCc,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ItemReference {
    pub(crate) kind: FourCc,
    pub(crate) from: u32,
    pub(crate) to: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PropertyAssociation {
    pub(crate) item_id: u32,
    pub(crate) property_index: usize,
    pub(crate) essential: bool,
}

#[derive(Default)]
struct ItemProperties<'a> {
    properties: Vec<Property<'a>>,
    associations: Vec<PropertyAssociation>,
}

pub(crate) struct Meta<'a> {
    pub(crate) primary_item_id: u32,
    iloc: ItemLocationTable,
    items: Vec<ItemInfo>,
    references: Vec<ItemReference>,
    iprp: ItemProperties<'a>,
    pub(crate) idat: Option<&'a [u8]>,
}

impl<'a> Meta<'a> {
    pub(crate) fn item_info(&self, item_id: u32) -> Option<&ItemInfo> {
        let idx = self.items.binary_search_by_key(&item_id, |info| info.item_id).ok()?;
        self.items.get(idx)
    }

    pub(crate) fn item_location(&self, item_id: u32) -> Option<&ItemLocation> {
        let idx = self.iloc.locations.binary_search_by_key(&item_id, |loc| loc.item_id).ok()?;
        self.iloc.locations.get(idx)
    }

    pub(crate) fn item_extents(&self, loc: &ItemLocation) -> &[ItemExtent] {
        &self.iloc.extents[loc.extent_start..loc.extent_start + loc.extent_count]
    }

    pub(crate) fn references(&self) -> &[ItemReference] {
        &self.references
    }

    pub(crate) fn associations(&self) -> &[PropertyAssociation] {
        &self.iprp.associations
    }

    pub(crate) fn property(&self, index: usize) -> Option<Property<'a>> {
        self.iprp.properties.get(index).copied()
    }

    pub(crate) fn find_alpha_item(&self, primary_id: u32) -> Option<u32> {
        self.references
            .iter()
            .filter(|r| r.kind == FourCc::AUXL && r.to == primary_id)
            .map(|r| r.from)
            .find(|&id| self.has_alpha_aux(id))
    }

    pub(crate) fn has_prem_ref(&self, color_id: u32, alpha_id: u32) -> bool {
        self.references
            .iter()
            .any(|r| r.kind == FourCc::PREM && r.from == color_id && r.to == alpha_id)
    }

    pub(crate) fn has_derived_items(&self) -> bool {
        self.items.iter().any(|info| info.item_type.is_derived_image())
            || self.references.iter().any(|r| r.kind == FourCc::DIMG)
    }

    fn has_alpha_aux(&self, item_id: u32) -> bool {
        self.iprp.associations.iter().any(|assoc| {
            assoc.item_id == item_id
                && matches!(
                    self.iprp.properties.get(assoc.property_index),
                    Some(Property::AuxAlpha)
                )
        })
    }
}

pub(super) fn parse_meta<'a>(
    payload: &'a [u8],
    file_offset: u64,
    depth: usize,
    budget: &mut BoxBudget,
    limits: &ParseLimits,
) -> Result<Meta<'a>> {
    let fb = split_fullbox(payload)?;
    if fb.version != 0 || fb.flags != 0 {
        return Err(AvifError::Unsupported("unsupported meta header"));
    }
    let child_base = checked_add_u64(file_offset, 4)?;
    let mut iter = BoxIter::new(fb.body, child_base, depth);

    // `hdlr` is validated whenever present; omitting it stays compatible with minimal
    // single-image synthetic containers (matching `avif-parse`).
    let mut handler: Option<()> = None;
    let mut primary_item_id: Option<u32> = None;
    let mut iloc: Option<ItemLocationTable> = None;
    let mut iinf: Option<Vec<ItemInfo>> = None;
    let mut iref: Option<Vec<ItemReference>> = None;
    let mut iprp: Option<ItemProperties<'a>> = None;
    let mut idat: Option<&'a [u8]> = None;

    while let Some(b) = iter.next_box(budget)? {
        match b.kind {
            FourCc::HDLR => {
                if handler.is_some() {
                    return Err(AvifError::DuplicateBox("hdlr"));
                }
                handler = Some(parse_hdlr(b.payload)?);
            }
            FourCc::PITM => {
                if primary_item_id.is_some() {
                    return Err(AvifError::DuplicateBox("pitm"));
                }
                primary_item_id = Some(parse_pitm(b.payload)?);
            }
            FourCc::ILOC => {
                if iloc.is_some() {
                    return Err(AvifError::DuplicateBox("iloc"));
                }
                iloc = Some(parse_iloc(b.payload, limits)?);
            }
            FourCc::IINF => {
                if iinf.is_some() {
                    return Err(AvifError::DuplicateBox("iinf"));
                }
                iinf = Some(parse_iinf(b.payload, b.file_offset, depth + 1, budget, limits)?);
            }
            FourCc::IREF => {
                if iref.is_some() {
                    return Err(AvifError::DuplicateBox("iref"));
                }
                iref = Some(parse_iref(b.payload, b.file_offset, depth + 1, budget, limits)?);
            }
            FourCc::IPRP => {
                if iprp.is_some() {
                    return Err(AvifError::DuplicateBox("iprp"));
                }
                iprp = Some(parse_iprp(b.payload, b.file_offset, depth + 1, budget, limits)?);
            }
            FourCc::IDAT => {
                if idat.is_some() {
                    return Err(AvifError::DuplicateBox("idat"));
                }
                idat = Some(b.payload);
            }
            FourCc::META => {
                let inner = split_fullbox(b.payload)?;
                validate_nested_container(
                    inner.body,
                    checked_add_u64(b.file_offset, 4)?,
                    depth + 1,
                    budget,
                )?;
                return Err(AvifError::InvalidBox("nested meta box"));
            }
            kind if is_plain_container(kind) => {
                validate_nested_container(b.payload, b.file_offset, depth + 1, budget)?;
            }
            _ => {}
        }
    }

    Ok(Meta {
        primary_item_id: primary_item_id.ok_or(AvifError::MissingBox("pitm"))?,
        iloc: iloc.ok_or(AvifError::MissingBox("iloc"))?,
        items: iinf.unwrap_or_default(),
        references: iref.unwrap_or_default(),
        iprp: iprp.unwrap_or_default(),
        idat,
    })
}

fn parse_hdlr(payload: &[u8]) -> Result<()> {
    let fb = split_fullbox(payload)?;
    if fb.version != 0 || fb.flags != 0 {
        return Err(AvifError::Unsupported("unsupported hdlr header"));
    }
    if fb.body.len() < 20 {
        return Err(AvifError::UnexpectedEof);
    }
    let mut d = fb.body;
    let _pre_defined = read_u32(&mut d)?;
    let handler_type = read_fourcc(&mut d)?;
    if handler_type != FourCc::PICT {
        return Err(AvifError::Unsupported("hdlr handler_type must be 'pict'"));
    }
    Ok(())
}

fn parse_pitm(payload: &[u8]) -> Result<u32> {
    let fb = split_fullbox(payload)?;
    if fb.flags != 0 {
        return Err(AvifError::Unsupported("unsupported pitm flags"));
    }
    let mut d = fb.body;
    let id = match fb.version {
        0 => u32::from(read_u16(&mut d)?),
        1 => read_u32(&mut d)?,
        _ => return Err(AvifError::Unsupported("unsupported pitm version")),
    };
    if !d.is_empty() {
        return Err(AvifError::InvalidBox("trailing bytes in pitm box"));
    }
    Ok(id)
}

fn iloc_field_size(nibble: u8) -> Result<u8> {
    match nibble {
        0 | 4 | 8 => Ok(nibble),
        _ => Err(AvifError::InvalidBox("invalid iloc field size (expected 0, 4, or 8)")),
    }
}

fn parse_iloc(payload: &[u8], limits: &ParseLimits) -> Result<ItemLocationTable> {
    let fb = split_fullbox(payload)?;
    if fb.version > 2 || fb.flags != 0 {
        return Err(AvifError::Unsupported("unsupported iloc header"));
    }
    let mut d = fb.body;
    let b0 = read_u8(&mut d)?;
    let b1 = read_u8(&mut d)?;
    let offset_size = iloc_field_size(b0 >> 4)?;
    let length_size = iloc_field_size(b0 & 0x0f)?;
    let base_offset_size = iloc_field_size(b1 >> 4)?;
    let index_size = if fb.version == 0 { 0 } else { iloc_field_size(b1 & 0x0f)? };

    let item_count = if fb.version < 2 {
        usize::from(read_u16(&mut d)?)
    } else {
        to_usize_u32(read_u32(&mut d)?)?
    };
    if item_count > limits.max_items {
        return Err(AvifError::LimitExceeded("iloc item count exceeds limit"));
    }
    let id_bytes: usize = if fb.version < 2 { 2 } else { 4 };
    let method_bytes: usize = if fb.version == 0 { 0 } else { 2 };
    let min_item = id_bytes + method_bytes + 2 + usize::from(base_offset_size) + 2;
    if item_count > d.len() / min_item {
        return Err(AvifError::UnexpectedEof);
    }

    let extent_bytes =
        usize::from(index_size) + usize::from(offset_size) + usize::from(length_size);
    let mut locations: Vec<ItemLocation> = try_vec_with_capacity(item_count)?;
    let mut extents: Vec<ItemExtent> = Vec::new();

    for _ in 0..item_count {
        let item_id = if fb.version < 2 { u32::from(read_u16(&mut d)?) } else { read_u32(&mut d)? };
        let method = if fb.version == 0 {
            ConstructionMethod::File
        } else {
            match read_u16(&mut d)? & 0x0f {
                0 => ConstructionMethod::File,
                1 => ConstructionMethod::Idat,
                2 => ConstructionMethod::Item,
                _ => return Err(AvifError::InvalidBox("invalid iloc construction method")),
            }
        };
        let data_ref = read_u16(&mut d)?;
        if method == ConstructionMethod::File && data_ref != 0 {
            return Err(AvifError::Unsupported("external iloc data references are not supported"));
        }
        let base_offset = read_var_u64(&mut d, base_offset_size)?;
        let extent_count = usize::from(read_u16(&mut d)?);
        if extent_bytes == 0 && extent_count > 1 {
            return Err(AvifError::LimitExceeded("iloc repeated full-resource extents"));
        }
        if extent_bytes > 0 && extent_count > d.len() / extent_bytes {
            return Err(AvifError::UnexpectedEof);
        }
        let next_extents = checked_add_usize(extents.len(), extent_count)?;
        if next_extents > limits.max_extents {
            return Err(AvifError::LimitExceeded("iloc extent count exceeds limit"));
        }
        extents.try_reserve(extent_count).map_err(|_| AvifError::OutOfMemory)?;
        let extent_start = extents.len();

        for _ in 0..extent_count {
            let _extent_index = read_var_u64(&mut d, index_size)?;
            let extent_offset = read_var_u64(&mut d, offset_size)?;
            let extent_length = read_var_u64(&mut d, length_size)?;
            let offset = checked_add_u64(base_offset, extent_offset)?;
            let length = if length_size == 0 || extent_length == 0 {
                None
            } else {
                let _end = checked_add_u64(offset, extent_length)?;
                Some(extent_length)
            };
            extents.push(ItemExtent { offset, length });
        }

        locations.push(ItemLocation { item_id, method, extent_start, extent_count });
    }

    if !d.is_empty() {
        return Err(AvifError::InvalidBox("trailing bytes in iloc box"));
    }
    locations.sort_unstable_by_key(|loc| loc.item_id);
    if locations.windows(2).any(|w| w[0].item_id == w[1].item_id) {
        return Err(AvifError::InvalidBox("duplicate item_id in iloc box"));
    }
    Ok(ItemLocationTable { locations, extents })
}

fn parse_iinf(
    payload: &[u8],
    file_offset: u64,
    depth: usize,
    budget: &mut BoxBudget,
    limits: &ParseLimits,
) -> Result<Vec<ItemInfo>> {
    let fb = split_fullbox(payload)?;
    if fb.flags != 0 {
        return Err(AvifError::Unsupported("unsupported iinf flags"));
    }
    let mut d = fb.body;
    let (entry_count, count_bytes) = match fb.version {
        0 => (usize::from(read_u16(&mut d)?), 2u64),
        1 => (to_usize_u32(read_u32(&mut d)?)?, 4u64),
        _ => return Err(AvifError::Unsupported("unsupported iinf version")),
    };
    if entry_count > limits.max_items {
        return Err(AvifError::LimitExceeded("iinf entry count exceeds limit"));
    }
    // Every `infe` box carries at least an 8-byte box header and a 4-byte full-box header.
    if entry_count > d.len() / 12 {
        return Err(AvifError::UnexpectedEof);
    }

    let child_base = checked_add_u64(file_offset, 4 + count_bytes)?;
    let mut iter = BoxIter::new(d, child_base, depth);
    let mut items = try_vec_with_capacity(entry_count)?;
    while let Some(b) = iter.next_box(budget)? {
        if b.kind != FourCc::INFE {
            return Err(AvifError::InvalidBox("unexpected non-infe child in iinf box"));
        }
        if items.len() == entry_count {
            return Err(AvifError::InvalidBox("iinf contains more infe boxes than entry_count"));
        }
        items.push(parse_infe(b.payload)?);
    }
    if items.len() != entry_count {
        return Err(AvifError::InvalidBox("iinf entry_count does not match infe box count"));
    }
    items.sort_unstable_by_key(|info| info.item_id);
    if items.windows(2).any(|w| w[0].item_id == w[1].item_id) {
        return Err(AvifError::InvalidBox("duplicate item_id in iinf box"));
    }
    Ok(items)
}

fn parse_infe(payload: &[u8]) -> Result<ItemInfo> {
    let fb = split_fullbox(payload)?;
    let mut d = fb.body;
    let item_id = match fb.version {
        2 => u32::from(read_u16(&mut d)?),
        3 => read_u32(&mut d)?,
        _ => return Err(AvifError::Unsupported("unsupported infe version (expected 2 or 3)")),
    };
    let protection_index = read_u16(&mut d)?;
    let item_type = read_fourcc(&mut d)?;
    let _item_name = read_cstr(&mut d)?;
    Ok(ItemInfo { item_id, protection_index, item_type })
}

fn parse_iref(
    payload: &[u8],
    file_offset: u64,
    depth: usize,
    budget: &mut BoxBudget,
    limits: &ParseLimits,
) -> Result<Vec<ItemReference>> {
    let fb = split_fullbox(payload)?;
    if fb.version > 1 || fb.flags != 0 {
        return Err(AvifError::Unsupported("unsupported iref header"));
    }
    let id_bytes: usize = if fb.version == 0 { 2 } else { 4 };
    let child_base = checked_add_u64(file_offset, 4)?;
    let mut iter = BoxIter::new(fb.body, child_base, depth);
    let mut refs: Vec<ItemReference> = Vec::new();

    while let Some(b) = iter.next_box(budget)? {
        let mut d = b.payload;
        let from = if fb.version == 0 { u32::from(read_u16(&mut d)?) } else { read_u32(&mut d)? };
        let count = usize::from(read_u16(&mut d)?);
        if count > d.len() / id_bytes {
            return Err(AvifError::UnexpectedEof);
        }
        let next_len = checked_add_usize(refs.len(), count)?;
        if next_len > limits.max_references {
            return Err(AvifError::LimitExceeded("iref reference count exceeds limit"));
        }
        refs.try_reserve(count).map_err(|_| AvifError::OutOfMemory)?;
        for _ in 0..count {
            let to = if fb.version == 0 { u32::from(read_u16(&mut d)?) } else { read_u32(&mut d)? };
            if from == to {
                return Err(AvifError::InvalidReference("self-referential iref entry"));
            }
            refs.push(ItemReference { kind: b.kind, from, to });
        }
        if !d.is_empty() {
            return Err(AvifError::InvalidBox("trailing bytes in iref entry"));
        }
    }
    Ok(refs)
}

fn parse_iprp<'a>(
    payload: &'a [u8],
    file_offset: u64,
    depth: usize,
    budget: &mut BoxBudget,
    limits: &ParseLimits,
) -> Result<ItemProperties<'a>> {
    let mut iter = BoxIter::new(payload, file_offset, depth);
    let mut properties: Option<Vec<Property<'a>>> = None;
    let mut associations: Vec<PropertyAssociation> = Vec::new();

    while let Some(b) = iter.next_box(budget)? {
        match b.kind {
            FourCc::IPCO => {
                if properties.is_some() {
                    return Err(AvifError::DuplicateBox("ipco"));
                }
                properties = Some(parse_ipco(b.payload, b.file_offset, depth + 1, budget, limits)?);
            }
            FourCc::IPMA => {
                parse_ipma(b.payload, limits, &mut associations)?;
            }
            _ => return Err(AvifError::InvalidBox("unexpected child box in iprp")),
        }
    }

    let properties = properties.unwrap_or_default();
    if associations.iter().any(|assoc| assoc.property_index >= properties.len()) {
        return Err(AvifError::InvalidBox("ipma property index out of range"));
    }
    Ok(ItemProperties { properties, associations })
}

fn parse_ipco<'a>(
    payload: &'a [u8],
    file_offset: u64,
    depth: usize,
    budget: &mut BoxBudget,
    limits: &ParseLimits,
) -> Result<Vec<Property<'a>>> {
    let mut iter = BoxIter::new(payload, file_offset, depth);
    let mut props: Vec<Property<'a>> = Vec::new();
    while let Some(b) = iter.next_box(budget)? {
        if props.len() >= limits.max_properties {
            return Err(AvifError::LimitExceeded("ipco property count exceeds limit"));
        }
        try_push(&mut props, parse_property(b.kind, b.payload, limits)?)?;
    }
    Ok(props)
}

fn parse_ipma(
    payload: &[u8],
    limits: &ParseLimits,
    associations: &mut Vec<PropertyAssociation>,
) -> Result<()> {
    let fb = split_fullbox(payload)?;
    if fb.version > 1 {
        return Err(AvifError::Unsupported("unsupported ipma version"));
    }
    let large_index = (fb.flags & 1) != 0;
    let mut d = fb.body;
    let entry_count = to_usize_u32(read_u32(&mut d)?)?;
    let min_entry: usize = if fb.version == 0 { 3 } else { 5 };
    if entry_count > limits.max_associations {
        return Err(AvifError::LimitExceeded("ipma entry count exceeds limit"));
    }
    if entry_count > d.len() / min_entry {
        return Err(AvifError::UnexpectedEof);
    }

    let assoc_bytes: usize = if large_index { 2 } else { 1 };
    for _ in 0..entry_count {
        let item_id = if fb.version == 0 { u32::from(read_u16(&mut d)?) } else { read_u32(&mut d)? };
        let assoc_count = usize::from(read_u8(&mut d)?);
        if assoc_count > d.len() / assoc_bytes {
            return Err(AvifError::UnexpectedEof);
        }
        let next_len = checked_add_usize(associations.len(), assoc_count)?;
        if next_len > limits.max_associations {
            return Err(AvifError::LimitExceeded("ipma association count exceeds limit"));
        }
        associations.try_reserve(assoc_count).map_err(|_| AvifError::OutOfMemory)?;
        for _ in 0..assoc_count {
            let (essential, prop_index) = if large_index {
                let raw = read_u16(&mut d)?;
                ((raw & 0x8000) != 0, raw & 0x7fff)
            } else {
                let raw = read_u8(&mut d)?;
                ((raw & 0x80) != 0, u16::from(raw & 0x7f))
            };
            if prop_index != 0 {
                associations.push(PropertyAssociation {
                    item_id,
                    property_index: usize::from(prop_index - 1),
                    essential,
                });
            }
        }
    }
    if !d.is_empty() {
        return Err(AvifError::InvalidBox("trailing bytes in ipma box"));
    }
    Ok(())
}
