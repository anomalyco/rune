//! Pure-Rust WOFF2 to SFNT (TTF/OTF/TTC) decoder with strict decompression and output size bounds
//! (W3C WOFF File Format 2.0).

use std::fmt;
#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
use std::io::Read;
use std::sync::Arc;

use parley::fontique::Blob;

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
mod glyf;
#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
mod sfnt;

/// Four-byte big-endian WOFF2 file signature (`"wOF2"`).
pub const WOFF2_SIGNATURE: u32 = 0x774F_4632;

/// Default maximum decoded SFNT / decompressed payload size accepted from a single WOFF2 font (64 MiB),
/// matching [`crate::fonts::full_faces::MAX_FONT_BYTES`].
pub const MAX_WOFF2_DECOMPRESSED_BYTES: usize = crate::fonts::full_faces::MAX_FONT_BYTES;

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
const FLAVOR_TRUETYPE: u32 = 0x0001_0000;
#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
const FLAVOR_CFF: u32 = 0x4F54_544F; // "OTTO"
#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
const FLAVOR_APPLE_TRUE: u32 = 0x7472_7565; // "true"
#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
const FLAVOR_COLLECTION: u32 = 0x7474_6366; // "ttcf"

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
const TTC_V1: u32 = 0x0001_0000;
#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
const TTC_V2: u32 = 0x0002_0000;

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
const MAX_WOFF2_TABLES: u16 = 512;
#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
const MAX_COLLECTION_FONTS: u16 = 256;
#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
const WOFF2_HEADER_LEN: usize = 48;
#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
const HEAD_CHECKSUM_MAGIC: u32 = 0xB1B0_AFBA;

/// Known OpenType table tags indexed by WOFF2 table-directory flags bits `0..=5` (W3C WOFF2 §5 Table 1).
#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
const KNOWN_TAGS: [[u8; 4]; 63] = [
    *b"cmap", *b"head", *b"hhea", *b"hmtx", *b"maxp", *b"name", *b"OS/2", *b"post",
    *b"cvt ", *b"fpgm", *b"glyf", *b"loca", *b"prep", *b"CFF ", *b"VORG", *b"EBDT",
    *b"EBLC", *b"gasp", *b"hdmx", *b"kern", *b"LTSH", *b"PCLT", *b"VDMX", *b"vhea",
    *b"vmtx", *b"BASE", *b"GDEF", *b"GPOS", *b"GSUB", *b"EBSC", *b"JSTF", *b"MATH",
    *b"CBDT", *b"CBLC", *b"COLR", *b"CPAL", *b"SVG ", *b"sbix", *b"acnt", *b"avar",
    *b"bdat", *b"bloc", *b"bsln", *b"cvar", *b"fdsc", *b"feat", *b"fmtx", *b"fvar",
    *b"gvar", *b"hsty", *b"just", *b"lcar", *b"mort", *b"morx", *b"opbd", *b"prop",
    *b"trak", *b"Zapf", *b"Silf", *b"Glat", *b"Gloc", *b"Feat", *b"Sill",
];

/// Errors returned when decoding malformed, corrupt, or oversized WOFF2 font data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Woff2Error {
    /// Input does not begin with the `"wOF2"` magic signature.
    InvalidSignature,
    /// WOFF2 header fields are invalid or inconsistent with the input length.
    InvalidHeader(&'static str),
    /// Input, declared SFNT size, decompressed stream, or reconstructed output exceeds `limit`.
    SizeLimitExceeded { limit: usize },
    /// Input ended before a header, directory entry, or compressed stream completed.
    TruncatedInput,
    /// Table directory contains invalid tags, transform flags, or duplicate entries.
    InvalidTableDirectory(&'static str),
    /// Brotli decompression of the WOFF2 table stream failed.
    BrotliDecompressFailed,
    /// Decompressed Brotli stream length did not match the sum of table `transformLength`s.
    DecompressedSizeMismatch { expected: usize, actual: usize },
    /// Transformed `glyf`, `loca`, or `hmtx` payload is corrupt or inconsistent.
    InvalidTransform(&'static str),
    /// WOFF2 font collection (`ttcf`) directory is malformed.
    InvalidCollection(&'static str),
    /// Native WOFF2 decoding is disabled (enable the opt-in `woff2` feature).
    Unsupported,
}

impl fmt::Display for Woff2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSignature => f.write_str("not a WOFF2 file (missing wOF2 signature)"),
            Self::InvalidHeader(msg) => write!(f, "invalid WOFF2 header: {msg}"),
            Self::SizeLimitExceeded { limit } => {
                write!(f, "WOFF2 font exceeds maximum allowed size of {limit} bytes")
            }
            Self::TruncatedInput => f.write_str("unexpected end of WOFF2 input"),
            Self::InvalidTableDirectory(msg) => write!(f, "invalid WOFF2 table directory: {msg}"),
            Self::BrotliDecompressFailed => f.write_str("WOFF2 Brotli decompression failed"),
            Self::DecompressedSizeMismatch { expected, actual } => {
                write!(f, "WOFF2 decompressed size mismatch (expected {expected}, got {actual})")
            }
            Self::InvalidTransform(msg) => write!(f, "invalid WOFF2 table transform: {msg}"),
            Self::InvalidCollection(msg) => write!(f, "invalid WOFF2 collection directory: {msg}"),
            Self::Unsupported => f.write_str("WOFF2 decoding requires the `woff2` feature on native targets"),
        }
    }
}

impl std::error::Error for Woff2Error {}

/// Returns `true` when `bytes` begins with the 4-byte WOFF2 magic signature (`"wOF2"`).
#[inline]
pub fn is_woff2(bytes: &[u8]) -> bool {
    bytes.starts_with(b"wOF2")
}

/// Decodes a WOFF2 font container into raw SFNT (TTF, OTF, or TTC) bytes, enforcing the default
/// [`MAX_WOFF2_DECOMPRESSED_BYTES`] (64 MiB) limit on both input and decoded output.
pub fn decode_woff2(bytes: &[u8]) -> Result<Vec<u8>, Woff2Error> {
    decode_woff2_with_limit(bytes, MAX_WOFF2_DECOMPRESSED_BYTES)
}

/// Decodes a WOFF2 font container into raw SFNT (TTF, OTF, or TTC) bytes, rejecting any input,
/// declared SFNT size, Brotli stream expansion, or reconstructed output exceeding `max_bytes`.
#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
pub fn decode_woff2_with_limit(bytes: &[u8], max_bytes: usize) -> Result<Vec<u8>, Woff2Error> {
    if bytes.len() < 4 || !is_woff2(bytes) {
        return Err(Woff2Error::InvalidSignature);
    }
    if bytes.len() > max_bytes {
        return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
    }
    if bytes.len() < WOFF2_HEADER_LEN {
        return Err(Woff2Error::TruncatedInput);
    }

    let mut cur = Cursor::new(bytes);
    let header = parse_header(&mut cur, bytes.len(), max_bytes)?;
    let entries = parse_table_directory(&mut cur, header.num_tables, max_bytes)?;

    let collection = if header.flavor == FLAVOR_COLLECTION {
        Some(parse_collection_directory(&mut cur, entries.len(), &entries)?)
    } else {
        check_unique_tags(&entries)?;
        None
    };

    let comp_start = cur.pos();
    let comp_end = comp_start
        .checked_add(header.total_compressed_size)
        .ok_or(Woff2Error::InvalidHeader("compressed data range overflow"))?;
    if comp_end > bytes.len() {
        return Err(Woff2Error::TruncatedInput);
    }
    let comp_padded_end = round4(comp_end).ok_or(Woff2Error::InvalidHeader("padding overflow"))?;
    if comp_padded_end > bytes.len() {
        return Err(Woff2Error::InvalidHeader("compressed stream exceeds file length"));
    }
    validate_trailing_blocks(&header, comp_padded_end, bytes.len())?;

    let mut expected_uncompressed = 0usize;
    for entry in &entries {
        expected_uncompressed = expected_uncompressed
            .checked_add(entry.transform_len)
            .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
        if expected_uncompressed > max_bytes {
            return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
        }
    }

    let decompressed = decompress_bounded(
        &bytes[comp_start..comp_end],
        expected_uncompressed,
        max_bytes,
    )?;

    let mut raw_slices: Vec<&[u8]> = Vec::with_capacity(entries.len());
    let mut off = 0usize;
    for entry in &entries {
        let end = off + entry.transform_len;
        raw_slices.push(&decompressed[off..end]);
        off = end;
    }

    if let Some(coll) = collection {
        sfnt::assemble_collection(&coll, &entries, &raw_slices, max_bytes)
    } else {
        sfnt::assemble_single(header.flavor, &entries, &raw_slices, max_bytes)
    }
}

/// Decodes a WOFF2 font container into raw SFNT (TTF, OTF, or TTC) bytes, rejecting any input,
/// declared SFNT size, Brotli stream expansion, or reconstructed output exceeding `max_bytes`.
///
/// Without the opt-in `woff2` feature on native targets, non-WOFF2 inputs return
/// [`Woff2Error::InvalidSignature`] and WOFF2 containers return [`Woff2Error::Unsupported`].
#[cfg(not(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown"))))]
pub fn decode_woff2_with_limit(bytes: &[u8], _max_bytes: usize) -> Result<Vec<u8>, Woff2Error> {
    if bytes.len() < 4 || !is_woff2(bytes) {
        return Err(Woff2Error::InvalidSignature);
    }
    Err(Woff2Error::Unsupported)
}

#[cfg(not(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown"))))]
fn warn_woff2_disabled_once() {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        eprintln!(
            "rune-text: dropping WOFF2 font because native WOFF2 decoding is disabled; enable the `woff2` Cargo feature"
        );
    }
}

/// Decodes a WOFF2 font for registration, emitting a one-time stderr warning when a WOFF2 font
/// is dropped because the opt-in native `woff2` Cargo feature is disabled.
pub(crate) fn decode_woff2_for_registration(bytes: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    #[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
    {
        decode_woff2_with_limit(bytes, max_bytes).ok()
    }
    #[cfg(not(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown"))))]
    {
        match decode_woff2_with_limit(bytes, max_bytes) {
            Ok(decoded) => Some(decoded),
            Err(Woff2Error::Unsupported) => {
                warn_woff2_disabled_once();
                None
            }
            Err(_) => None,
        }
    }
}

/// Normalizes owned/shared font bytes for registration: passes raw SFNT bytes through untouched
/// and decodes WOFF2 containers within `max_bytes`. Returns `None` on empty, oversized, or
/// corrupt WOFF2 input.
pub(crate) fn decode_if_woff2(bytes: Arc<[u8]>, max_bytes: usize) -> Option<Arc<[u8]>> {
    if bytes.is_empty() || bytes.len() > max_bytes {
        return None;
    }
    if is_woff2(&bytes) {
        decode_woff2_for_registration(&bytes, max_bytes).map(Arc::from)
    } else {
        Some(bytes)
    }
}

/// Normalizes a static embedded font slice for registration: zero-copy for SFNT slices, or
/// decoded SFNT `Blob` when `data` is a WOFF2 container. Returns `None` on empty, oversized,
/// or corrupt WOFF2 input.
pub(crate) fn normalize_static_font(data: &'static [u8]) -> Option<Blob<u8>> {
    if data.is_empty() || data.len() > MAX_WOFF2_DECOMPRESSED_BYTES {
        return None;
    }
    if is_woff2(data) {
        let decoded = decode_woff2_for_registration(data, MAX_WOFF2_DECOMPRESSED_BYTES)?;
        Some(Blob::new(Arc::new(Arc::<[u8]>::from(decoded))))
    } else {
        Some(Blob::new(Arc::new(data)))
    }
}

// ---------------------------------------------------------------------------------------------

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
struct Woff2Header {
    flavor: u32,
    num_tables: u16,
    total_compressed_size: usize,
    meta_offset: usize,
    meta_length: usize,
    priv_offset: usize,
    priv_length: usize,
}

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Clone, Copy)]
pub(super) struct TableEntry {
    pub(super) tag: [u8; 4],
    pub(super) orig_len: usize,
    pub(super) transform_len: usize,
    pub(super) transformed: bool,
}

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) struct CollectionFont {
    pub(super) flavor: u32,
    pub(super) table_indices: Vec<usize>,
}

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) struct CollectionDirectory {
    pub(super) version: u32,
    pub(super) fonts: Vec<CollectionFont>,
}

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
fn is_single_flavor(flavor: u32) -> bool {
    matches!(flavor, FLAVOR_TRUETYPE | FLAVOR_CFF | FLAVOR_APPLE_TRUE)
}

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
fn parse_header(
    cur: &mut Cursor<'_>,
    input_len: usize,
    max_bytes: usize,
) -> Result<Woff2Header, Woff2Error> {
    let signature = cur.read_u32()?;
    if signature != WOFF2_SIGNATURE {
        return Err(Woff2Error::InvalidSignature);
    }
    let flavor = cur.read_u32()?;
    if !is_single_flavor(flavor) && flavor != FLAVOR_COLLECTION {
        return Err(Woff2Error::InvalidHeader("unsupported sfnt flavor"));
    }
    let length = cur.read_u32()? as usize;
    if length != input_len {
        return Err(Woff2Error::InvalidHeader("length field does not match input size"));
    }
    let num_tables = cur.read_u16()?;
    if num_tables == 0 || num_tables > MAX_WOFF2_TABLES {
        return Err(Woff2Error::InvalidHeader("invalid numTables"));
    }
    let reserved = cur.read_u16()?;
    if reserved != 0 {
        return Err(Woff2Error::InvalidHeader("reserved field must be zero"));
    }
    let total_sfnt_size = cur.read_u32()? as usize;
    if total_sfnt_size < 12 {
        return Err(Woff2Error::InvalidHeader("totalSfntSize too small"));
    }
    if total_sfnt_size > max_bytes {
        return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
    }
    let total_compressed_size = cur.read_u32()? as usize;
    if total_compressed_size == 0 || total_compressed_size > input_len {
        return Err(Woff2Error::InvalidHeader("invalid totalCompressedSize"));
    }
    let _major = cur.read_u16()?;
    let _minor = cur.read_u16()?;
    let meta_offset = cur.read_u32()? as usize;
    let meta_length = cur.read_u32()? as usize;
    let _meta_orig_length = cur.read_u32()?;
    let priv_offset = cur.read_u32()? as usize;
    let priv_length = cur.read_u32()? as usize;

    Ok(Woff2Header {
        flavor,
        num_tables,
        total_compressed_size,
        meta_offset,
        meta_length,
        priv_offset,
        priv_length,
    })
}

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
fn validate_trailing_blocks(
    header: &Woff2Header,
    comp_padded_end: usize,
    input_len: usize,
) -> Result<(), Woff2Error> {
    if header.meta_length > 0 {
        let meta_end = header
            .meta_offset
            .checked_add(header.meta_length)
            .ok_or(Woff2Error::InvalidHeader("metadata range overflow"))?;
        if header.meta_offset < comp_padded_end || meta_end > input_len {
            return Err(Woff2Error::InvalidHeader("metadata block out of bounds"));
        }
    }
    if header.priv_length > 0 {
        let priv_end = header
            .priv_offset
            .checked_add(header.priv_length)
            .ok_or(Woff2Error::InvalidHeader("private block range overflow"))?;
        if header.priv_offset < comp_padded_end || priv_end > input_len {
            return Err(Woff2Error::InvalidHeader("private block out of bounds"));
        }
    }
    Ok(())
}

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
fn parse_table_directory(
    cur: &mut Cursor<'_>,
    num_tables: u16,
    max_bytes: usize,
) -> Result<Vec<TableEntry>, Woff2Error> {
    let mut entries = Vec::with_capacity(usize::from(num_tables));
    for _ in 0..num_tables {
        let flags = cur.read_u8()?;
        let tag_idx = usize::from(flags & 0x3F);
        let transform_ver = (flags >> 6) & 0x03;
        let tag = if tag_idx == 63 {
            cur.read_array::<4>()?
        } else {
            KNOWN_TAGS[tag_idx]
        };

        let orig_len = cur.read_base128()? as usize;
        if orig_len > max_bytes {
            return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
        }

        let transformed = match &tag {
            b"glyf" | b"loca" => match transform_ver {
                0 => true,
                3 => false,
                _ => return Err(Woff2Error::InvalidTableDirectory("invalid glyf/loca transform version")),
            },
            b"hmtx" => match transform_ver {
                0 => false,
                1 => true,
                _ => return Err(Woff2Error::InvalidTableDirectory("invalid hmtx transform version")),
            },
            _ => match transform_ver {
                0 => false,
                _ => return Err(Woff2Error::InvalidTableDirectory("unsupported table transform version")),
            },
        };

        let transform_len = if transformed {
            let len = cur.read_base128()? as usize;
            if len > max_bytes {
                return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
            }
            len
        } else {
            orig_len
        };

        if &tag == b"loca" && transformed && transform_len != 0 {
            return Err(Woff2Error::InvalidTableDirectory("transformed loca must have zero transformLength"));
        }

        entries.push(TableEntry {
            tag,
            orig_len,
            transform_len,
            transformed,
        });
    }
    Ok(entries)
}

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
fn check_unique_tags(entries: &[TableEntry]) -> Result<(), Woff2Error> {
    for i in 0..entries.len() {
        for j in (i + 1)..entries.len() {
            if entries[i].tag == entries[j].tag {
                return Err(Woff2Error::InvalidTableDirectory("duplicate table tag"));
            }
        }
    }
    Ok(())
}

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
fn parse_collection_directory(
    cur: &mut Cursor<'_>,
    total_tables: usize,
    entries: &[TableEntry],
) -> Result<CollectionDirectory, Woff2Error> {
    let version = cur.read_u32()?;
    if version != TTC_V1 && version != TTC_V2 {
        return Err(Woff2Error::InvalidCollection("unsupported TTC version"));
    }
    let num_fonts = cur.read_255_u16()?;
    if num_fonts == 0 || num_fonts > MAX_COLLECTION_FONTS {
        return Err(Woff2Error::InvalidCollection("invalid collection numFonts"));
    }
    let mut fonts = Vec::with_capacity(usize::from(num_fonts));
    for _ in 0..num_fonts {
        let num_tables = cur.read_255_u16()?;
        if num_tables == 0 || num_tables > MAX_WOFF2_TABLES {
            return Err(Woff2Error::InvalidCollection("invalid collection font numTables"));
        }
        let flavor = cur.read_u32()?;
        if !is_single_flavor(flavor) {
            return Err(Woff2Error::InvalidCollection("unsupported collection font flavor"));
        }
        let mut indices: Vec<usize> = Vec::with_capacity(usize::from(num_tables));
        for _ in 0..num_tables {
            let idx = usize::from(cur.read_255_u16()?);
            if idx >= total_tables {
                return Err(Woff2Error::InvalidCollection("table index out of bounds"));
            }
            if indices.iter().any(|&prev| entries[prev].tag == entries[idx].tag) {
                return Err(Woff2Error::InvalidCollection("duplicate table tag in collection font"));
            }
            indices.push(idx);
        }
        fonts.push(CollectionFont { flavor, table_indices: indices });
    }
    Ok(CollectionDirectory { version, fonts })
}

/// Decompresses a Brotli stream with strict streaming output bounds so zip-bomb inputs abort
/// immediately without allocating beyond `min(expected, max_bytes)`.
#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
fn decompress_bounded(
    compressed: &[u8],
    expected: usize,
    max_bytes: usize,
) -> Result<Vec<u8>, Woff2Error> {
    if expected > max_bytes {
        return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
    }
    let mut decoder = brotli_decompressor::Decompressor::new(compressed, 4096);
    let mut out = Vec::with_capacity(expected.min(256 * 1024));
    let mut chunk = [0u8; 4096];
    loop {
        let n = decoder
            .read(&mut chunk)
            .map_err(|_| Woff2Error::BrotliDecompressFailed)?;
        if n == 0 {
            break;
        }
        let next_len = out
            .len()
            .checked_add(n)
            .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
        if next_len > max_bytes {
            return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
        }
        if next_len > expected {
            return Err(Woff2Error::DecompressedSizeMismatch { expected, actual: next_len });
        }
        out.extend_from_slice(&chunk[..n]);
    }
    if out.len() != expected {
        return Err(Woff2Error::DecompressedSizeMismatch {
            expected,
            actual: out.len(),
        });
    }
    Ok(out)
}

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
#[inline]
pub(super) fn round4(n: usize) -> Option<usize> {
    n.checked_add(3).map(|v| v & !3)
}

/// Bounds-checked big-endian binary reader used across WOFF2 parsing and table reconstruction.
#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
impl<'a> Cursor<'a> {
    #[inline]
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    pub(super) fn pos(&self) -> usize {
        self.pos
    }

    #[inline]
    pub(super) fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    #[inline]
    pub(super) fn read_u8(&mut self) -> Result<u8, Woff2Error> {
        let b = *self.data.get(self.pos).ok_or(Woff2Error::TruncatedInput)?;
        self.pos += 1;
        Ok(b)
    }

    #[inline]
    pub(super) fn read_array<const N: usize>(&mut self) -> Result<[u8; N], Woff2Error> {
        let slice = self.read_bytes(N)?;
        let mut arr = [0u8; N];
        arr.copy_from_slice(slice);
        Ok(arr)
    }

    #[inline]
    pub(super) fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], Woff2Error> {
        let end = self.pos.checked_add(len).ok_or(Woff2Error::TruncatedInput)?;
        let slice = self.data.get(self.pos..end).ok_or(Woff2Error::TruncatedInput)?;
        self.pos = end;
        Ok(slice)
    }

    #[inline]
    pub(super) fn read_u16(&mut self) -> Result<u16, Woff2Error> {
        Ok(u16::from_be_bytes(self.read_array::<2>()?))
    }

    #[inline]
    pub(super) fn read_i16(&mut self) -> Result<i16, Woff2Error> {
        Ok(i16::from_be_bytes(self.read_array::<2>()?))
    }

    #[inline]
    pub(super) fn read_u32(&mut self) -> Result<u32, Woff2Error> {
        Ok(u32::from_be_bytes(self.read_array::<4>()?))
    }

    /// Reads a WOFF2 `UIntBase128` variable-length integer (W3C WOFF2 §4.1).
    pub(super) fn read_base128(&mut self) -> Result<u32, Woff2Error> {
        let mut accum = 0u32;
        for i in 0..5 {
            let b = self.read_u8()?;
            if i == 0 && b == 0x80 {
                return Err(Woff2Error::InvalidTableDirectory("leading zero in UIntBase128"));
            }
            if (accum & 0xFE00_0000) != 0 {
                return Err(Woff2Error::InvalidTableDirectory("UIntBase128 overflow"));
            }
            accum = (accum << 7) | u32::from(b & 0x7F);
            if (b & 0x80) == 0 {
                return Ok(accum);
            }
        }
        Err(Woff2Error::InvalidTableDirectory("UIntBase128 exceeds 5 bytes"))
    }

    /// Reads a WOFF2 `255UInt16` compact unsigned 16-bit integer (W3C WOFF2 §4.1).
    pub(super) fn read_255_u16(&mut self) -> Result<u16, Woff2Error> {
        const ONE_MORE_BYTE_CODE1: u8 = 255;
        const ONE_MORE_BYTE_CODE2: u8 = 254;
        const WORD_CODE: u8 = 253;
        const LOWEST_UCODE: u16 = 253;

        let code = self.read_u8()?;
        match code {
            WORD_CODE => self.read_u16(),
            ONE_MORE_BYTE_CODE1 => Ok(u16::from(self.read_u8()?) + LOWEST_UCODE),
            ONE_MORE_BYTE_CODE2 => Ok(u16::from(self.read_u8()?) + LOWEST_UCODE * 2),
            _ => Ok(u16::from(code)),
        }
    }
}

#[cfg(all(test, any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests;

#[cfg(all(test, not(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))))]
mod disabled_tests {
    use std::sync::Arc;

    use super::{
        MAX_WOFF2_DECOMPRESSED_BYTES, Woff2Error, decode_if_woff2, decode_woff2, is_woff2,
        normalize_static_font,
    };

    const GEIST_WOFF2: &[u8] = include_bytes!("../../../../../site/public/fonts/geist.woff2");
    const GEIST_TTF: &[u8] = include_bytes!("../../../../../www/public/fonts/geist.ttf");

    #[test]
    fn disabled_native_woff2_reports_unsupported_and_passes_sfnt_through() {
        assert!(is_woff2(GEIST_WOFF2));
        assert!(!is_woff2(GEIST_TTF));
        assert_eq!(decode_woff2(GEIST_WOFF2), Err(Woff2Error::Unsupported));
        assert_eq!(decode_woff2(GEIST_TTF), Err(Woff2Error::InvalidSignature));
        assert!(decode_if_woff2(Arc::from(GEIST_WOFF2), MAX_WOFF2_DECOMPRESSED_BYTES).is_none());
        assert!(decode_if_woff2(Arc::from(GEIST_TTF), MAX_WOFF2_DECOMPRESSED_BYTES).is_some());
        assert!(normalize_static_font(GEIST_WOFF2).is_none());
        assert!(normalize_static_font(GEIST_TTF).is_some());
    }
}
