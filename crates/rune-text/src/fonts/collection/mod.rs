//! First-party in-memory font collection (`FontCollection`), 64-byte `FaceInfo`, COW private
//! snapshots, live shared multi-window state, and pending-op journal for the Parley shaping bridge.

pub mod matching;
pub mod scan;

use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use rune_core::fx::FxHashMap;

use crate::fonts::aliases::{to_lowercase_owned, with_lowercase};
use crate::fonts::blob::FontBlob;
use crate::fonts::locale::{
    Attributes, FallbackKey, FontStyle, FontWeight, FontWidth, GenericFamily, Language, Script,
    Synthesis,
};

pub use scan::{Charmap, CharmapIndex};

/// Dense identifier for a registered font family within a [`FontCollection`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FamilyId(u32);

impl FamilyId {
    #[inline] pub const fn new(raw: u32) -> Self { Self(raw) }
    #[inline] pub const fn to_u32(self) -> u32 { self.0 }
}

/// Identifier for a registered font blob source within a [`FontCollection`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceId(u32);

impl SourceId {
    #[inline] pub const fn new(raw: u32) -> Self { Self(raw) }
    #[inline] pub const fn to_u32(self) -> u32 { self.0 }
}

/// Variation axis metadata extracted from an OpenType `fvar` table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisInfo {
    pub tag: [u8; 4],
    pub min: f32,
    pub default: f32,
    pub max: f32,
}

/// Optional metadata overrides applied when registering faces from a [`FontBlob`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FontInfoOverride {
    pub family_name: Option<String>,
    pub width: Option<FontWidth>,
    pub style: Option<FontStyle>,
    pub weight: Option<FontWeight>,
}

impl FontInfoOverride {
    pub(crate) fn to_fontique(&self) -> parley::fontique::FontInfoOverride<'_> {
        parley::fontique::FontInfoOverride {
            family_name: self.family_name.as_deref(),
            width: self.width.map(FontWidth::into_fontique),
            style: self.style.map(FontStyle::into_fontique),
            weight: self.weight.map(FontWeight::into_fontique),
            axes: None,
        }
    }
}

const STYLE_MASK: u16 = 0x0003;
const STYLE_NORMAL: u16 = 0;
const STYLE_ITALIC: u16 = 1;
const STYLE_OBLIQUE_DEFAULT: u16 = 2;
const STYLE_OBLIQUE_ANGLE: u16 = 3;

const FLAG_IS_VARIABLE: u16 = 1 << 2;
const FLAG_IS_COLOR: u16 = 1 << 3;
const FLAG_CMAP_SYMBOL: u16 = 1 << 4;
const FLAG_CMAP_MAC_ROMAN: u16 = 1 << 5;
const FLAG_AXIS_WGHT: u16 = 1 << 6;
const FLAG_AXIS_WDTH: u16 = 1 << 7;
const FLAG_AXIS_SLNT: u16 = 1 << 8;
const FLAG_AXIS_ITAL: u16 = 1 << 9;

/// Compact 64-byte descriptor for one registered SFNT face.
#[derive(Clone, Debug)]
pub struct FaceInfo {
    blob: FontBlob,
    axes: Option<Arc<[AxisInfo]>>,
    index: u32,
    source_id: SourceId,
    charmap_offset: u32,
    weight: f32,
    width: f32,
    flags: u16,
    /// Fixed-point 8.8 signed oblique angle in degrees (`deg * 256.0`, range `-128°..+127.996°`).
    oblique_angle_q8: i16,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<FaceInfo>() == 64);

impl FaceInfo {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        blob: FontBlob,
        index: u32,
        source_id: SourceId,
        width: FontWidth,
        style: FontStyle,
        weight: FontWeight,
        axes: Option<Arc<[AxisInfo]>>,
        charmap_index: CharmapIndex,
        is_color: bool,
    ) -> Self {
        let (style_bits, oblique_angle_q8) = match style {
            FontStyle::Normal => (STYLE_NORMAL, 0),
            FontStyle::Italic => (STYLE_ITALIC, 0),
            FontStyle::Oblique(None) => (STYLE_OBLIQUE_DEFAULT, 0),
            FontStyle::Oblique(Some(deg)) => {
                let q8 = (deg.clamp(-127.0, 127.0) * 256.0).round() as i16;
                (STYLE_OBLIQUE_ANGLE, q8)
            }
        };
        let mut flags = style_bits;
        if let Some(axis_slice) = axes.as_deref() {
            if !axis_slice.is_empty() {
                flags |= FLAG_IS_VARIABLE;
            }
            for a in axis_slice {
                match &a.tag {
                    b"wght" => flags |= FLAG_AXIS_WGHT,
                    b"wdth" => flags |= FLAG_AXIS_WDTH,
                    b"slnt" => flags |= FLAG_AXIS_SLNT,
                    b"ital" => flags |= FLAG_AXIS_ITAL,
                    _ => {}
                }
            }
        }
        if is_color {
            flags |= FLAG_IS_COLOR;
        }
        if charmap_index.is_symbol {
            flags |= FLAG_CMAP_SYMBOL;
        }
        if charmap_index.is_mac_roman {
            flags |= FLAG_CMAP_MAC_ROMAN;
        }
        Self {
            blob,
            axes,
            index,
            source_id,
            charmap_offset: charmap_index.subtable_offset,
            weight: weight.value(),
            width: width.ratio(),
            flags,
            oblique_angle_q8,
        }
    }

    #[inline] pub fn blob(&self) -> &FontBlob { &self.blob }
    #[inline] pub const fn index(&self) -> u32 { self.index }
    #[inline] pub const fn source_id(&self) -> SourceId { self.source_id }
    #[inline] pub const fn weight(&self) -> FontWeight { FontWeight::new(self.weight) }
    #[inline] pub const fn width(&self) -> FontWidth { FontWidth::from_ratio(self.width) }
    #[inline] pub fn axes(&self) -> &[AxisInfo] { self.axes.as_deref().unwrap_or(&[]) }
    #[inline] pub const fn is_variable(&self) -> bool { (self.flags & FLAG_IS_VARIABLE) != 0 }
    #[inline] pub const fn is_color(&self) -> bool { (self.flags & FLAG_IS_COLOR) != 0 }
    #[inline] pub const fn has_weight_axis(&self) -> bool { (self.flags & FLAG_AXIS_WGHT) != 0 }
    #[inline] pub const fn has_width_axis(&self) -> bool { (self.flags & FLAG_AXIS_WDTH) != 0 }
    #[inline] pub const fn has_slant_axis(&self) -> bool { (self.flags & FLAG_AXIS_SLNT) != 0 }
    #[inline] pub const fn has_italic_axis(&self) -> bool { (self.flags & FLAG_AXIS_ITAL) != 0 }

    pub fn weight_range(&self) -> (f32, f32) {
        self.axes().iter().find(|a| a.tag == *b"wght").map_or((self.weight, self.weight), |a| (a.min, a.max))
    }

    pub fn width_range(&self) -> (f32, f32) {
        self.axes().iter().find(|a| a.tag == *b"wdth").map_or((self.width, self.width), |a| (a.min / 100.0, a.max / 100.0))
    }

    #[inline]
    pub const fn style(&self) -> FontStyle {
        match self.flags & STYLE_MASK {
            STYLE_ITALIC => FontStyle::Italic,
            STYLE_OBLIQUE_DEFAULT => FontStyle::Oblique(None),
            STYLE_OBLIQUE_ANGLE => FontStyle::Oblique(Some(self.oblique_angle_q8 as f32 / 256.0)),
            _ => FontStyle::Normal,
        }
    }

    #[inline]
    pub const fn charmap_index(&self) -> CharmapIndex {
        CharmapIndex {
            subtable_offset: self.charmap_offset,
            is_symbol: (self.flags & FLAG_CMAP_SYMBOL) != 0,
            is_mac_roman: (self.flags & FLAG_CMAP_MAC_ROMAN) != 0,
        }
    }

    #[inline]
    pub fn synthesis(&self, width: FontWidth, style: FontStyle, weight: FontWeight) -> Synthesis {
        matching::compute_synthesis(self, Attributes::new(width, style, weight))
    }
}

/// Cheaply clonable snapshot of one family in a [`FontCollection`].
#[derive(Clone, Debug)]
pub struct FamilyInfo {
    id: FamilyId,
    name: Arc<str>,
    faces: Arc<[FaceInfo]>,
}

impl FamilyInfo {
    #[inline] pub const fn id(&self) -> FamilyId { self.id }
    #[inline] pub fn name(&self) -> &str { &self.name }
    #[inline] pub fn fonts(&self) -> &[FaceInfo] { &self.faces }

    pub fn default_font(&self) -> Option<&FaceInfo> {
        let idx = matching::match_face(&self.faces, Attributes::default(), true)?;
        self.faces.get(idx)
    }
}

/// Face selected by a query along with its computed [`Synthesis`].
#[derive(Clone, Debug)]
pub struct MatchedFace {
    pub family: FamilyId,
    pub face: FaceInfo,
    pub synthesis: Synthesis,
}

/// Incremental mutation journal entry drained into `parley::FontContext` by the shaping bridge.
#[derive(Clone)]
pub(crate) enum PendingOp {
    RegisterBlob {
        blob: FontBlob,
        info: Option<FontInfoOverride>,
    },
    UnregisterFont {
        family_name: Arc<str>,
        width: FontWidth,
        style: FontStyle,
        weight: FontWeight,
    },
    SetFallbacks {
        key: FallbackKey,
        family_names: Box<[Arc<str>]>,
    },
    AppendFallbacks {
        key: FallbackKey,
        family_names: Box<[Arc<str>]>,
    },
    SetGenericFamilies {
        generic: GenericFamily,
        family_names: Box<[Arc<str>]>,
    },
}

#[derive(Clone)]
struct FamilyEntry {
    name: Arc<str>,
    faces: Vec<FaceInfo>,
    /// Cached frozen slice rebuilt lazily on mutation so `family()` returns in O(1).
    frozen: Arc<[FaceInfo]>,
}

impl FamilyEntry {
    fn new(name: Arc<str>) -> Self {
        Self { name, faces: Vec::new(), frozen: Arc::from([]) }
    }

    fn sync_frozen(&mut self) {
        self.frozen = Arc::from(self.faces.as_slice());
    }
}

#[derive(Clone, Default)]
struct PerScriptFallbacks {
    default: Option<Vec<FamilyId>>,
    others: Vec<(Language, Vec<FamilyId>)>,
}

#[derive(Clone, Default)]
struct CollectionData {
    families: Vec<FamilyEntry>,
    by_lower: FxHashMap<String, FamilyId>,
    generics: [Vec<FamilyId>; GenericFamily::COUNT],
    fallbacks: FxHashMap<Script, PerScriptFallbacks>,
    next_source_id: u32,
    track_parley_ops: bool,
    pending_ops: Vec<PendingOp>,
}

impl CollectionData {
    fn family_id(&self, name: &str) -> Option<FamilyId> {
        with_lowercase(name, |lower| self.by_lower.get(lower).copied())
    }

    fn get_or_insert_family(&mut self, name: &str) -> FamilyId {
        if let Some(id) = self.family_id(name) {
            return id;
        }
        let id = FamilyId(self.families.len() as u32);
        let arc_name: Arc<str> = Arc::from(name);
        self.by_lower.insert(to_lowercase_owned(name), id);
        self.families.push(FamilyEntry::new(arc_name));
        id
    }

    fn family_name(&self, id: FamilyId) -> Option<Arc<str>> {
        self.families.get(id.0 as usize).map(|e| Arc::clone(&e.name))
    }

    fn family(&self, id: FamilyId) -> Option<FamilyInfo> {
        let entry = self.families.get(id.0 as usize)?;
        Some(FamilyInfo {
            id,
            name: Arc::clone(&entry.name),
            faces: Arc::clone(&entry.frozen),
        })
    }

    fn resolve_names(&self, ids: &[FamilyId]) -> Box<[Arc<str>]> {
        ids.iter().filter_map(|&id| self.family_name(id)).collect()
    }

    fn register_fonts(
        &mut self,
        blob: FontBlob,
        info: Option<FontInfoOverride>,
    ) -> Vec<(FamilyId, Vec<FaceInfo>)> {
        let source_id = SourceId(self.next_source_id);
        self.next_source_id = self.next_source_id.wrapping_add(1);
        let scanned = scan::scan_blob(&blob, source_id, info.as_ref());
        if scanned.is_empty() {
            return Vec::new();
        }
        let mut grouped: Vec<(FamilyId, Vec<FaceInfo>)> = Vec::new();
        for item in scanned {
            let id = self.get_or_insert_family(&item.family_name);
            let entry = &mut self.families[id.0 as usize];
            entry.faces.push(item.face.clone());
            if let Some((_, list)) = grouped.iter_mut().find(|(fid, _)| *fid == id) {
                list.push(item.face);
            } else {
                grouped.push((id, vec![item.face]));
            }
        }
        for (id, _) in &grouped {
            self.families[id.0 as usize].sync_frozen();
        }
        if self.track_parley_ops {
            self.pending_ops.push(PendingOp::RegisterBlob { blob, info });
        }
        grouped
    }

    fn unregister_font(
        &mut self,
        id: FamilyId,
        width: FontWidth,
        style: FontStyle,
        weight: FontWeight,
    ) -> bool {
        let Some(entry) = self.families.get_mut(id.0 as usize) else {
            return false;
        };
        let before = entry.faces.len();
        entry.faces.retain(|f| !(f.width() == width && f.style() == style && f.weight() == weight));
        let removed = entry.faces.len() != before;
        if removed {
            entry.sync_frozen();
            if self.track_parley_ops {
                let family_name = Arc::clone(&entry.name);
                self.pending_ops.push(PendingOp::UnregisterFont { family_name, width, style, weight });
            }
        }
        removed
    }

    fn fallback_families(&self, key: FallbackKey) -> &[FamilyId] {
        let Some(entry) = self.fallbacks.get(&key.script()) else {
            return &[];
        };
        if key.is_default() {
            entry.default.as_deref().unwrap_or(&[])
        } else {
            entry
                .others
                .iter()
                .find(|(lang, _)| key.locale() == Some(*lang))
                .map_or(&[], |(_, list)| list.as_slice())
        }
    }

    fn set_or_append_fallbacks(
        &mut self,
        key: FallbackKey,
        ids: Vec<FamilyId>,
        do_set: bool,
    ) -> bool {
        if !key.is_tracked() {
            return false;
        }
        let family_names = self.track_parley_ops.then(|| self.resolve_names(&ids));
        let entry = self.fallbacks.entry(key.script()).or_default();
        if key.is_default() {
            let list = entry.default.get_or_insert_with(Vec::new);
            if do_set { list.clear(); }
            list.extend(ids);
        } else if let Some(locale) = key.locale() {
            if let Some((_, list)) = entry.others.iter_mut().find(|(l, _)| *l == locale) {
                if do_set { list.clear(); }
                list.extend(ids);
            } else {
                entry.others.push((locale, ids));
            }
        }
        if let Some(family_names) = family_names {
            self.pending_ops.push(if do_set {
                PendingOp::SetFallbacks { key, family_names }
            } else {
                PendingOp::AppendFallbacks { key, family_names }
            });
        }
        true
    }

    fn set_generic_families(&mut self, generic: GenericFamily, ids: Vec<FamilyId>) {
        if self.track_parley_ops {
            let family_names = self.resolve_names(&ids);
            self.pending_ops.push(PendingOp::SetGenericFamilies { generic, family_names });
        }
        self.generics[generic.index()] = ids;
    }

    fn heap_bytes(&self) -> usize {
        const FAMILY_OVERHEAD: usize = 64;
        let map_bytes = self.by_lower.capacity() * (std::mem::size_of::<(String, FamilyId)>() + 1)
            + self.by_lower.keys().map(String::capacity).sum::<usize>();
        let fam_vec = self.families.capacity() * std::mem::size_of::<FamilyEntry>();
        let fam_inner: usize = self
            .families
            .iter()
            .map(|e| {
                let axes_bytes: usize = e
                    .faces
                    .iter()
                    .map(|f| std::mem::size_of_val(f.axes()))
                    .sum();
                FAMILY_OVERHEAD
                    + e.name.len()
                    + (e.faces.capacity() + e.frozen.len()) * std::mem::size_of::<FaceInfo>()
                    + axes_bytes
            })
            .sum();
        let gen_bytes: usize = self
            .generics
            .iter()
            .map(|v| v.capacity() * std::mem::size_of::<FamilyId>())
            .sum();
        let fb_bytes: usize = self.fallbacks.capacity()
            * (std::mem::size_of::<(Script, PerScriptFallbacks)>() + 1)
            + self
                .fallbacks
                .values()
                .map(|p| {
                    p.default.as_ref().map_or(0, |v| v.capacity() * 4)
                        + p.others.capacity() * std::mem::size_of::<(Language, Vec<FamilyId>)>()
                        + p.others.iter().map(|(_, v)| v.capacity() * 4).sum::<usize>()
                })
                .sum::<usize>();
        map_bytes + fam_vec + fam_inner + gen_bytes + fb_bytes
    }
}

struct SharedCollectionInner {
    data: RwLock<CollectionData>,
    has_pending_ops: AtomicBool,
    family_count: AtomicUsize,
}

enum FamilyFaces<'a> {
    Borrowed(&'a [FaceInfo]),
    Shared(Arc<[FaceInfo]>),
}

impl FamilyFaces<'_> {
    #[inline]
    fn as_slice(&self) -> &[FaceInfo] {
        match self { Self::Borrowed(s) => s, Self::Shared(arc) => arc }
    }
}

#[derive(Clone)]
enum CollectionStorage {
    /// Private collection with O(1) COW cloning (`Arc::clone` + `Arc::make_mut`).
    Private(Arc<CollectionData>),
    /// Live shared collection whose mutations are immediately visible to all sibling clones.
    Shared(Arc<SharedCollectionInner>),
}

/// First-party font collection supporting O(1) COW private clones and live multi-window sharing.
#[derive(Clone)]
pub struct FontCollection {
    storage: CollectionStorage,
}

impl Default for FontCollection {
    fn default() -> Self {
        Self::new()
    }
}

impl FontCollection {
    pub fn new() -> Self {
        Self { storage: CollectionStorage::Private(Arc::new(CollectionData::default())) }
    }

    pub(crate) fn new_for_parley_sync() -> Self {
        Self {
            storage: CollectionStorage::Private(Arc::new(CollectionData {
                track_parley_ops: true,
                ..CollectionData::default()
            })),
        }
    }

    /// Promotes a private collection into a live shared collection so all future clones observe
    /// mutations immediately across windows and threads.
    pub fn make_shared(&mut self) {
        if let CollectionStorage::Private(arc) = &self.storage {
            let data = (**arc).clone();
            let has_pending = !data.pending_ops.is_empty();
            let count = data.families.len();
            self.storage = CollectionStorage::Shared(Arc::new(SharedCollectionInner {
                data: RwLock::new(data),
                has_pending_ops: AtomicBool::new(has_pending),
                family_count: AtomicUsize::new(count),
            }));
        }
    }

    #[inline]
    pub fn is_shared(&self) -> bool {
        matches!(self.storage, CollectionStorage::Shared(_))
    }

    fn with_read<R>(&self, f: impl FnOnce(&CollectionData) -> R) -> R {
        match &self.storage {
            CollectionStorage::Private(arc) => f(arc),
            CollectionStorage::Shared(shared) => {
                let guard = shared.data.read().unwrap_or_else(|e| e.into_inner());
                f(&guard)
            }
        }
    }

    fn with_write<R>(&mut self, f: impl FnOnce(&mut CollectionData) -> R) -> R {
        match &mut self.storage {
            CollectionStorage::Private(arc) => f(Arc::make_mut(arc)),
            CollectionStorage::Shared(shared) => {
                let mut guard = shared.data.write().unwrap_or_else(|e| e.into_inner());
                let res = f(&mut guard);
                if !guard.pending_ops.is_empty() {
                    shared.has_pending_ops.store(true, Ordering::Release);
                }
                shared.family_count.store(guard.families.len(), Ordering::Release);
                res
            }
        }
    }

    pub fn register_fonts(&mut self, blob: FontBlob, info: Option<FontInfoOverride>) -> Vec<(FamilyId, Vec<FaceInfo>)> {
        self.with_write(|d| d.register_fonts(blob, info))
    }

    pub fn unregister_font(&mut self, id: FamilyId, width: FontWidth, style: FontStyle, weight: FontWeight) -> bool {
        self.with_write(|d| d.unregister_font(id, width, style, weight))
    }

    pub fn family_id(&self, name: &str) -> Option<FamilyId> { self.with_read(|d| d.family_id(name)) }
    pub fn family_name(&self, id: FamilyId) -> Option<Arc<str>> { self.with_read(|d| d.family_name(id)) }
    pub fn family(&self, id: FamilyId) -> Option<FamilyInfo> { self.with_read(|d| d.family(id)) }
    pub fn family_ids(&self) -> Vec<FamilyId> { (0..self.family_count() as u32).map(FamilyId).collect() }
    pub fn family_names(&self) -> Vec<Arc<str>> { self.with_read(|d| d.families.iter().map(|e| Arc::clone(&e.name)).collect()) }
    pub fn generic_families(&self, generic: GenericFamily) -> Vec<FamilyId> { self.with_read(|d| d.generics[generic.index()].clone()) }
    pub fn fallback_families(&self, key: FallbackKey) -> Vec<FamilyId> { self.with_read(|d| d.fallback_families(key).to_vec()) }

    #[inline]
    pub fn family_count(&self) -> usize {
        match &self.storage {
            CollectionStorage::Private(arc) => arc.families.len(),
            CollectionStorage::Shared(shared) => shared.family_count.load(Ordering::Acquire),
        }
    }

    pub fn set_generic_families(&mut self, generic: GenericFamily, ids: impl IntoIterator<Item = FamilyId>) {
        let ids: Vec<FamilyId> = ids.into_iter().collect();
        self.with_write(|d| d.set_generic_families(generic, ids));
    }

    pub fn set_fallbacks(&mut self, key: FallbackKey, ids: impl IntoIterator<Item = FamilyId>) -> bool {
        let ids: Vec<FamilyId> = ids.into_iter().collect();
        self.with_write(|d| d.set_or_append_fallbacks(key, ids, true))
    }

    pub fn append_fallbacks(&mut self, key: FallbackKey, ids: impl IntoIterator<Item = FamilyId>) -> bool {
        let ids: Vec<FamilyId> = ids.into_iter().collect();
        self.with_write(|d| d.set_or_append_fallbacks(key, ids, false))
    }

    /// Returns the first face matching `attrs` across `families` in priority order.
    pub fn first_matching_face(&self, families: &[FamilyId], attrs: Attributes) -> Option<MatchedFace> {
        self.with_read(|d| {
            for &id in families {
                let Some(entry) = d.families.get(id.0 as usize) else {
                    continue;
                };
                if let Some(idx) = matching::match_face(&entry.faces, attrs, true) {
                    let face = entry.faces[idx].clone();
                    let synthesis = matching::compute_synthesis(&face, attrs);
                    return Some(MatchedFace { family: id, face, synthesis });
                }
            }
            None
        })
    }

    /// Borrows `id`'s face slice directly on private collections (0 atomics, 0 locks) or clones
    /// the cached `Arc<[FaceInfo]>` snapshot on shared collections and releases the read lock
    /// strictly before matching or cmap probing runs.
    #[inline]
    fn family_faces(&self, id: FamilyId) -> Option<FamilyFaces<'_>> {
        match &self.storage {
            CollectionStorage::Private(arc) => {
                arc.families.get(id.0 as usize).map(|e| FamilyFaces::Borrowed(&e.faces))
            }
            CollectionStorage::Shared(shared) => {
                let guard = shared.data.read().unwrap_or_else(|e| e.into_inner());
                guard.families.get(id.0 as usize).map(|e| FamilyFaces::Shared(Arc::clone(&e.frozen)))
            }
        }
    }

    /// Visits every face in family `id` matching `attrs`, then the family's default face if not
    /// already in the winning bucket, stopping early on [`ControlFlow::Break`].
    pub fn for_each_matching_face<B>(
        &self,
        id: FamilyId,
        attrs: Attributes,
        f: impl FnMut(&FaceInfo) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        let Some(faces) = self.family_faces(id) else {
            return ControlFlow::Continue(());
        };
        matching::visit_matching_faces(faces.as_slice(), attrs, true, f)
    }

    /// Returns every face in family `id` matching `attrs`, plus the family's default face as
    /// fallback if not already in the winning bucket (matching Fontique's `Query::matches_with`).
    pub fn matching_faces(&self, id: FamilyId, attrs: Attributes) -> Vec<FaceInfo> {
        let mut out = Vec::new();
        match self.for_each_matching_face(id, attrs, |face| {
            out.push(face.clone());
            ControlFlow::<()>::Continue(())
        }) {
            ControlFlow::Continue(()) | ControlFlow::Break(()) => {}
        }
        out
    }

    /// Populates `out` with deduplicated candidate families (`families`, optional emoji generics,
    /// script+locale fallbacks, and default script fallbacks) under a single read borrow.
    pub(crate) fn populate_cluster_families(
        &self,
        families: &[FamilyId],
        is_emoji: bool,
        script: Script,
        language: Option<Language>,
        out: &mut Vec<FamilyId>,
    ) {
        out.clear();
        out.extend_from_slice(families);
        self.with_read(|d| {
            let mut push_unique = |slice: &[FamilyId]| {
                for &id in slice {
                    if !out.contains(&id) {
                        out.push(id);
                    }
                }
            };
            if is_emoji {
                push_unique(&d.generics[GenericFamily::Emoji.index()]);
            }
            let fb_key = FallbackKey::new(script, language.as_ref());
            push_unique(d.fallback_families(fb_key));
            if !fb_key.is_default() {
                push_unique(d.fallback_families(FallbackKey::new(script, None)));
            }
        });
    }

    /// Visits every family registered under `generic` in priority order without allocating on
    /// private collections (or shared collections with `<= 8` entries), releasing any read guard
    /// before invoking `f`.
    pub(crate) fn for_each_generic_family<B>(
        &self,
        generic: GenericFamily,
        mut f: impl FnMut(FamilyId) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        match &self.storage {
            CollectionStorage::Private(arc) => {
                for &id in &arc.generics[generic.index()] {
                    f(id)?;
                }
                ControlFlow::Continue(())
            }
            CollectionStorage::Shared(shared) => {
                let (mut stack, mut len, mut heap) = ([FamilyId(0); 8], 0_usize, Vec::new());
                {
                    let guard = shared.data.read().unwrap_or_else(|e| e.into_inner());
                    let slice = &guard.generics[generic.index()];
                    if slice.len() <= stack.len() {
                        stack[..slice.len()].copy_from_slice(slice);
                        len = slice.len();
                    } else {
                        heap.extend_from_slice(slice);
                    }
                }
                let slice = if heap.is_empty() { &stack[..len] } else { &heap };
                for &id in slice {
                    f(id)?;
                }
                ControlFlow::Continue(())
            }
        }
    }

    /// Estimated Rust heap bytes of this collection's metadata (excluding OS-mapped font bytes).
    pub fn heap_bytes(&self) -> usize {
        self.with_read(CollectionData::heap_bytes)
    }

    /// Lock-free check for whether mutations are waiting to sync into `parley::FontContext`.
    #[inline]
    pub(crate) fn has_pending_ops(&self) -> bool {
        match &self.storage {
            CollectionStorage::Private(arc) => !arc.pending_ops.is_empty(),
            CollectionStorage::Shared(shared) => shared.has_pending_ops.load(Ordering::Acquire),
        }
    }

    /// Drains pending mutations while keeping `has_pending_ops` set on shared collections until
    /// `finish_parley_sync` runs after Parley replay finishes under `parley_sync_lock`.
    pub(crate) fn take_pending_ops(&mut self) -> Vec<PendingOp> {
        if !self.has_pending_ops() {
            return Vec::new();
        }
        self.with_write(|d| std::mem::take(&mut d.pending_ops))
    }

    /// Clears `has_pending_ops` after Parley replay completes under `parley_sync_lock`.
    pub(crate) fn finish_parley_sync(&self) {
        if let CollectionStorage::Shared(shared) = &self.storage {
            let guard = shared.data.read().unwrap_or_else(|e| e.into_inner());
            if guard.pending_ops.is_empty() {
                shared.has_pending_ops.store(false, Ordering::Release);
            }
        }
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<FontCollection>();
};

#[cfg(test)]
mod tests;