//! Minimal `FontBlob`, `FontCollection`, and `woff2` stubs for non-`text-full` builds.

pub mod blob {
    use std::fmt;
    use std::hash::{Hash, Hasher};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_BLOB_ID: AtomicU64 = AtomicU64::new(1);

    struct StaticBytes(&'static [u8]);
    impl AsRef<[u8]> for StaticBytes {
        fn as_ref(&self) -> &[u8] { self.0 }
    }

    #[derive(Clone)]
    pub struct FontBlob {
        data: Arc<dyn AsRef<[u8]> + Send + Sync>,
        id: u64,
    }

    impl FontBlob {
        pub fn new(data: Arc<dyn AsRef<[u8]> + Send + Sync>) -> Self {
            Self { data, id: NEXT_BLOB_ID.fetch_add(1, Ordering::Relaxed) }
        }
        pub fn from_raw_parts(data: Arc<dyn AsRef<[u8]> + Send + Sync>, id: u64) -> Self {
            Self { data, id }
        }
        pub fn into_raw_parts(self) -> (Arc<dyn AsRef<[u8]> + Send + Sync>, u64) {
            (self.data, self.id)
        }
        pub fn from_static(bytes: &'static [u8]) -> Self {
            Self::new(Arc::new(StaticBytes(bytes)))
        }
        pub fn from_vec(bytes: Vec<u8>) -> Self {
            Self::new(Arc::new(bytes))
        }
        pub fn from_arc_slice(bytes: Arc<[u8]>) -> Self {
            Self::new(Arc::new(bytes))
        }
        pub fn id(&self) -> u64 { self.id }
        pub fn data(&self) -> &[u8] { (*self.data).as_ref() }
        pub fn len(&self) -> usize { self.data().len() }
        pub fn is_empty(&self) -> bool { self.data().is_empty() }
        pub fn strong_count(&self) -> usize { Arc::strong_count(&self.data) }
    }

    impl AsRef<[u8]> for FontBlob {
        fn as_ref(&self) -> &[u8] { self.data() }
    }
    impl PartialEq for FontBlob {
        fn eq(&self, other: &Self) -> bool { self.id == other.id }
    }
    impl Eq for FontBlob {}
    impl Hash for FontBlob {
        fn hash<H: Hasher>(&self, state: &mut H) { self.id.hash(state); }
    }
    impl fmt::Debug for FontBlob {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("FontBlob").field("id", &self.id).field("len", &self.len()).finish()
        }
    }
    impl From<Vec<u8>> for FontBlob {
        fn from(bytes: Vec<u8>) -> Self { Self::from_vec(bytes) }
    }
    impl From<Arc<[u8]>> for FontBlob {
        fn from(bytes: Arc<[u8]>) -> Self { Self::from_arc_slice(bytes) }
    }
    impl From<&'static [u8]> for FontBlob {
        fn from(bytes: &'static [u8]) -> Self { Self::from_static(bytes) }
    }

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub struct FontData {
        pub data: FontBlob,
        pub index: u32,
    }

    impl FontData {
        pub fn new(data: FontBlob, index: u32) -> Self { Self { data, index } }
    }
}

pub mod collection {
    use std::marker::PhantomData;
    use std::ops::ControlFlow;
    use std::sync::Arc;

    use super::super::locales::{
        Attributes, FallbackKey, FontStyle, FontWeight, FontWidth, GenericFamily, Synthesis,
    };
    use super::blob::FontBlob;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct FamilyId(u32);
    impl FamilyId {
        pub const fn new(raw: u32) -> Self { Self(raw) }
        pub const fn to_u32(self) -> u32 { self.0 }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct SourceId(u32);
    impl SourceId {
        pub const fn new(raw: u32) -> Self { Self(raw) }
        pub const fn to_u32(self) -> u32 { self.0 }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct AxisInfo {
        pub tag: [u8; 4],
        pub min: f32,
        pub default: f32,
        pub max: f32,
    }

    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct FontInfoOverride {
        pub family_name: Option<String>,
        pub width: Option<FontWidth>,
        pub style: Option<FontStyle>,
        pub weight: Option<FontWeight>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
    pub struct CharmapIndex;
    impl CharmapIndex {
        pub fn charmap<'a>(self, _font_data: &'a [u8]) -> Option<Charmap<'a>> { None }
    }

    #[derive(Clone, Debug)]
    pub struct Charmap<'a>(PhantomData<&'a [u8]>);
    impl Charmap<'_> {
        pub fn map(&self, _codepoint: impl Into<u32>) -> Option<u32> { None }
    }

    #[derive(Clone, Debug)]
    pub struct FaceInfo {
        blob: FontBlob,
    }

    impl FaceInfo {
        pub fn blob(&self) -> &FontBlob { &self.blob }
        pub const fn index(&self) -> u32 { 0 }
        pub const fn source_id(&self) -> SourceId { SourceId(0) }
        pub const fn weight(&self) -> FontWeight { FontWeight::NORMAL }
        pub const fn width(&self) -> FontWidth { FontWidth::NORMAL }
        pub fn weight_range(&self) -> (f32, f32) { (400.0, 400.0) }
        pub fn width_range(&self) -> (f32, f32) { (1.0, 1.0) }
        pub const fn style(&self) -> FontStyle { FontStyle::Normal }
        pub const fn charmap_index(&self) -> CharmapIndex { CharmapIndex }
        pub fn axes(&self) -> &[AxisInfo] { &[] }
        pub const fn is_variable(&self) -> bool { false }
        pub const fn is_color(&self) -> bool { false }
        pub const fn has_weight_axis(&self) -> bool { false }
        pub const fn has_width_axis(&self) -> bool { false }
        pub const fn has_slant_axis(&self) -> bool { false }
        pub const fn has_italic_axis(&self) -> bool { false }
        pub fn synthesis(&self, _w: FontWidth, _s: FontStyle, _wt: FontWeight) -> Synthesis {
            Synthesis::default()
        }
    }

    #[derive(Clone, Debug)]
    pub struct FamilyInfo {
        id: FamilyId,
        name: Arc<str>,
        faces: Vec<FaceInfo>,
    }

    impl FamilyInfo {
        pub const fn id(&self) -> FamilyId { self.id }
        pub fn name(&self) -> &str { &self.name }
        pub fn fonts(&self) -> &[FaceInfo] { &self.faces }
        pub fn default_font(&self) -> Option<&FaceInfo> { self.faces.first() }
    }

    #[derive(Clone, Debug)]
    pub struct MatchedFace {
        pub family: FamilyId,
        pub face: FaceInfo,
        pub synthesis: Synthesis,
    }

    #[derive(Clone, Default)]
    pub struct FontCollection {
        shared: bool,
    }

    impl FontCollection {
        pub fn new() -> Self { Self { shared: false } }
        pub fn make_shared(&mut self) { self.shared = true; }
        pub fn is_shared(&self) -> bool { self.shared }
        pub fn register_fonts(
            &mut self,
            _blob: FontBlob,
            _info: Option<FontInfoOverride>,
        ) -> Vec<(FamilyId, Vec<FaceInfo>)> {
            Vec::new()
        }
        pub fn unregister_font(
            &mut self,
            _id: FamilyId,
            _width: FontWidth,
            _style: FontStyle,
            _weight: FontWeight,
        ) -> bool {
            false
        }
        pub fn family_id(&self, _name: &str) -> Option<FamilyId> { None }
        pub fn family_name(&self, _id: FamilyId) -> Option<Arc<str>> { None }
        pub fn family(&self, _id: FamilyId) -> Option<FamilyInfo> { None }
        pub fn family_ids(&self) -> Vec<FamilyId> { Vec::new() }
        pub fn family_names(&self) -> Vec<Arc<str>> { Vec::new() }
        pub fn generic_families(&self, _generic: GenericFamily) -> Vec<FamilyId> { Vec::new() }
        pub fn fallback_families(&self, _key: FallbackKey) -> Vec<FamilyId> { Vec::new() }
        pub fn family_count(&self) -> usize { 0 }
        pub fn set_generic_families(&mut self, _generic: GenericFamily, _ids: impl IntoIterator<Item = FamilyId>) {}
        pub fn set_fallbacks(&mut self, _key: FallbackKey, _ids: impl IntoIterator<Item = FamilyId>) -> bool { false }
        pub fn append_fallbacks(&mut self, _key: FallbackKey, _ids: impl IntoIterator<Item = FamilyId>) -> bool { false }
        pub fn first_matching_face(&self, _families: &[FamilyId], _attrs: Attributes) -> Option<MatchedFace> { None }
        pub fn for_each_matching_face<B>(
            &self,
            _id: FamilyId,
            _attrs: Attributes,
            _f: impl FnMut(&FaceInfo) -> ControlFlow<B>,
        ) -> ControlFlow<B> {
            ControlFlow::Continue(())
        }
        pub fn matching_faces(&self, _id: FamilyId, _attrs: Attributes) -> Vec<FaceInfo> { Vec::new() }
        pub fn heap_bytes(&self) -> usize { 0 }
        pub fn blob_by_id(&self, _blob_id: u64) -> Option<FontBlob> { None }
    }
}

pub mod woff2 {
    use std::fmt;

    pub const WOFF2_SIGNATURE: u32 = 0x774F_4632;
    pub const MAX_WOFF2_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Woff2Error {
        InvalidSignature,
        InvalidHeader(&'static str),
        SizeLimitExceeded { limit: usize },
        TruncatedInput,
        InvalidTableDirectory(&'static str),
        BrotliDecompressFailed,
        DecompressedSizeMismatch { expected: usize, actual: usize },
        InvalidTransform(&'static str),
        InvalidCollection(&'static str),
        Unsupported,
    }

    impl fmt::Display for Woff2Error {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt::Debug::fmt(self, f)
        }
    }

    impl std::error::Error for Woff2Error {}

    pub fn is_woff2(bytes: &[u8]) -> bool {
        bytes.len() >= 4 && u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) == WOFF2_SIGNATURE
    }

    pub fn decode_woff2(bytes: &[u8]) -> Result<Vec<u8>, Woff2Error> {
        decode_woff2_with_limit(bytes, MAX_WOFF2_DECOMPRESSED_BYTES)
    }

    pub fn decode_woff2_with_limit(bytes: &[u8], _max_bytes: usize) -> Result<Vec<u8>, Woff2Error> {
        if !is_woff2(bytes) {
            return Err(Woff2Error::InvalidSignature);
        }
        Err(Woff2Error::Unsupported)
    }
}
