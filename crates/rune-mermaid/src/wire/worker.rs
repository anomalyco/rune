//! `RW01` transferable `ArrayBuffer` framing and zero-import Mermaid Web Worker RPC codecs shared
//! between the browser `wasm32` host (`bridge.rs`, `wasm_host.rs`), the `mermaid.wasm` guest
//! (`tools/mermaid-wasm`), and native unit tests.

use std::ops::Range;

use super::{MAX_MEASURED_LINES, MAX_SRC_BYTES, MAX_STR_BYTES, WireError};

/// Four-byte outer frame magic matching `rune::web::WasmWorker` (`RW01` = Rune Worker v1).
pub(crate) const RW01_MAGIC: [u8; 4] = *b"RW01";
/// Outer `RW01` wire version understood by host and Worker script.
pub(crate) const RW01_VERSION: u8 = 1;
/// Fixed little-endian `RW01` header size:
/// `[magic:4][version:1][kind:1][reserved:2][request_id:4][payload_len:4]`.
pub(crate) const RW01_HEADER_BYTES: usize = 16;
pub(crate) const RW01_KIND_REQUEST: u8 = 1;
pub(crate) const RW01_KIND_REPLY_OK: u8 = 2;
pub(crate) const RW01_KIND_REPLY_ERR: u8 = 3;

/// Worker request opcodes carried in payload byte 0.
pub(crate) const OP_RENDER_SCENE: u8 = 1;
pub(crate) const OP_SUPPLY_AND_RENDER: u8 = 2;
pub(crate) const OP_RENDER_SVG: u8 = 3;
pub(crate) const OP_SUPPLY_AND_SVG: u8 = 4;
pub(crate) const OP_IS_SUPPORTED: u8 = 5;
pub(crate) const OP_FORGET_FENCE: u8 = 6;
pub(crate) const OP_CLEAR_CACHE: u8 = 7;
pub(crate) const OP_SUPPLY_MEASURES: u8 = 8;

/// Worker reply tags carried in payload byte 0 of `RW01_KIND_REPLY_OK`.
pub(crate) const REPLY_SCENE: u8 = 1;
pub(crate) const REPLY_NEED_MEASURES: u8 = 2;
pub(crate) const REPLY_SVG: u8 = 3;
pub(crate) const REPLY_SUPPORTED: u8 = 4;
pub(crate) const REPLY_ACK: u8 = 5;

/// Worker error codes carried in payload byte 0 of `RW01_KIND_REPLY_ERR`.
pub(crate) const WORKER_ERR_REJECTED: u8 = 1;
pub(crate) const WORKER_ERR_TRAPPED: u8 = 2;

/// Measurement query roles exchanged in `REPLY_NEED_MEASURES` and `OP_SUPPLY_AND_RENDER`.
pub(crate) const MEASURE_ROLE_PLAIN: u8 = 0;
pub(crate) const MEASURE_ROLE_WRAP: u8 = 1;
pub(crate) const MEASURE_ROLE_BALANCED: u8 = 2;
pub(crate) const MEASURE_ROLE_LINES: u8 = 3;

/// Maximum `RW01` request payload size accepted by the Worker and guest (256 KiB).
pub(crate) const MAX_WORKER_INPUT_BYTES: usize = 256 * 1024;
/// Maximum `RW01` reply payload size accepted from the Worker and guest (2 MiB).
pub(crate) const MAX_WORKER_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
/// Maximum missing or supplied measure entries in a single RPC payload.
pub(crate) const MAX_MEASURES_PER_MSG: usize = 512;
/// Maximum monospace code spans per measured label.
pub(crate) const MAX_SPANS_PER_MEASURE: usize = 256;
/// Maximum `SteadyMemory` LRU slots retained inside the Worker guest (`FENCE_LEN`).
pub(crate) const FENCE_SLOT_CAP: usize = 8;

const QUERY_FLAG_ITALIC: u8 = 1 << 0;
const QUERY_FLAG_MAX_W: u8 = 1 << 1;

/// Bit-exact font metrics key for guest `MeasureCache` lookups (variations relative to base font).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FontBits {
    pub size: u32,
    pub weight: u32,
    pub line_height: u32,
    pub italic: bool,
    pub font_fp: u64,
}

/// One monospace inline code span inside a measured label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SpanKey {
    pub start: u32,
    pub end: u32,
    pub size: u32,
}

/// One required text measurement requested by the zero-import guest.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MeasureQuery {
    pub role: u8,
    pub text: String,
    pub font: FontBits,
    pub max_w_bits: Option<u32>,
    pub spans: Vec<SpanKey>,
}

impl MeasureQuery {
    #[inline]
    pub(crate) fn max_w(&self) -> Option<f32> {
        self.max_w_bits.map(f32::from_bits)
    }
}

/// Bit-exact measurement computed on the main thread via `rune::text::{measure, measure_lines}`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MeasureAnswer {
    Size { w: f32, h: f32, wrap: bool },
    Lines(Vec<(Range<usize>, f32)>),
}

/// One `(query, answer)` pair pushed into the guest `MeasureCache`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SuppliedMeasure {
    pub query: MeasureQuery,
    pub answer: MeasureAnswer,
}

/// Portable identity of one streaming fence across host and Worker guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FenceKey {
    pub document: u64,
    pub index: u64,
    pub offset: u64,
}

/// Decoded request payload dispatched to `mermaid.wasm`'s `handle_request` entrypoint.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WorkerRequest {
    RenderScene {
        flags: u32,
        font_epoch: u64,
        base_font_fp: u64,
        fence: Option<FenceKey>,
        src: String,
        style_bytes: Vec<u8>,
        supplied: Vec<SuppliedMeasure>,
    },
    RenderSvg {
        flags: u32,
        font_epoch: u64,
        base_font_fp: u64,
        src: String,
        style_bytes: Vec<u8>,
        supplied: Vec<SuppliedMeasure>,
    },
    IsSupported {
        max_items: u32,
        src: String,
    },
    ForgetFence(FenceKey),
    ClearCache,
    SupplyMeasures {
        font_epoch: u64,
        supplied: Vec<SuppliedMeasure>,
    },
}

/// Decoded reply payload produced by `mermaid.wasm`'s `handle_request` entrypoint.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WorkerReply {
    Scene(Vec<u8>),
    NeedMeasures(Vec<MeasureQuery>),
    Svg(Vec<u8>),
    Supported(bool),
    Ack,
}

/// Encodes an `RW01` host->worker request frame (`request_id` must be non-zero, payload bounded
/// by [`MAX_WORKER_INPUT_BYTES`]).
pub(crate) fn encode_rw01_request(request_id: u32, payload: &[u8]) -> Option<Vec<u8>> {
    if request_id == 0 || payload.len() > MAX_WORKER_INPUT_BYTES {
        return None;
    }
    let len = u32::try_from(payload.len()).ok()?;
    let mut out = Vec::with_capacity(RW01_HEADER_BYTES.checked_add(payload.len())?);
    out.extend_from_slice(&RW01_MAGIC);
    out.push(RW01_VERSION);
    out.push(RW01_KIND_REQUEST);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&request_id.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    Some(out)
}

/// Validates and decodes an `RW01` worker->host reply frame, returning `(kind, request_id, payload)`.
pub(crate) fn decode_rw01_reply(bytes: &[u8], max_payload: usize) -> Option<(u8, u32, &[u8])> {
    if bytes.len() < RW01_HEADER_BYTES || bytes[..4] != RW01_MAGIC || bytes[4] != RW01_VERSION {
        return None;
    }
    let kind = bytes[5];
    if kind != RW01_KIND_REPLY_OK && kind != RW01_KIND_REPLY_ERR {
        return None;
    }
    let reserved = u16::from_le_bytes([bytes[6], bytes[7]]);
    if reserved != 0 {
        return None;
    }
    let request_id = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if request_id == 0 {
        return None;
    }
    let declared = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
    if declared > max_payload || bytes.len() - RW01_HEADER_BYTES != declared {
        return None;
    }
    Some((kind, request_id, &bytes[RW01_HEADER_BYTES..]))
}

struct Writer<'a> {
    out: &'a mut Vec<u8>,
    limit: usize,
}

impl<'a> Writer<'a> {
    fn new(out: &'a mut Vec<u8>, limit: usize) -> Self {
        out.clear();
        Self { out, limit }
    }

    #[inline]
    fn check(&self, extra: usize) -> Result<(), WireError> {
        if self
            .out
            .len()
            .checked_add(extra)
            .is_none_or(|n| n > self.limit)
        {
            return Err(WireError::LimitExceeded);
        }
        Ok(())
    }

    #[inline]
    fn push_raw(&mut self, b: &[u8]) -> Result<(), WireError> {
        self.check(b.len())?;
        self.out.extend_from_slice(b);
        Ok(())
    }
    #[inline]
    fn push_u8(&mut self, v: u8) -> Result<(), WireError> {
        self.push_raw(&[v])
    }
    #[inline]
    fn push_u16(&mut self, v: u16) -> Result<(), WireError> {
        self.push_raw(&v.to_le_bytes())
    }
    #[inline]
    fn push_u32(&mut self, v: u32) -> Result<(), WireError> {
        self.push_raw(&v.to_le_bytes())
    }
    #[inline]
    fn push_u64(&mut self, v: u64) -> Result<(), WireError> {
        self.push_raw(&v.to_le_bytes())
    }

    #[inline]
    fn push_f32(&mut self, v: f32) -> Result<(), WireError> {
        if !v.is_finite() {
            return Err(WireError::NonFiniteFloat);
        }
        self.push_u32(v.to_bits())
    }

    #[inline]
    fn push_bytes(&mut self, b: &[u8], max_len: usize) -> Result<(), WireError> {
        if b.len() > max_len {
            return Err(WireError::LimitExceeded);
        }
        let n = u32::try_from(b.len()).map_err(|_| WireError::LimitExceeded)?;
        self.push_u32(n)?;
        self.check(b.len())?;
        self.out.extend_from_slice(b);
        Ok(())
    }

    fn push_fence(&mut self, f: FenceKey) -> Result<(), WireError> {
        self.push_u64(f.document)?;
        self.push_u64(f.index)?;
        self.push_u64(f.offset)
    }

    fn push_query(&mut self, q: &MeasureQuery) -> Result<(), WireError> {
        validate_query(q)?;
        self.push_u8(q.role)?;
        let mut qflags = 0u8;
        if q.font.italic {
            qflags |= QUERY_FLAG_ITALIC;
        }
        if q.max_w_bits.is_some() {
            qflags |= QUERY_FLAG_MAX_W;
        }
        self.push_u8(qflags)?;
        self.push_u32(q.font.size)?;
        self.push_u32(q.font.weight)?;
        self.push_u32(q.font.line_height)?;
        self.push_u64(q.font.font_fp)?;
        if let Some(mw) = q.max_w_bits {
            self.push_u32(mw)?;
        }
        self.push_bytes(q.text.as_bytes(), MAX_STR_BYTES)?;
        let span_n = u16::try_from(q.spans.len()).map_err(|_| WireError::LimitExceeded)?;
        self.push_u16(span_n)?;
        for s in &q.spans {
            self.push_u32(s.start)?;
            self.push_u32(s.end)?;
            self.push_u32(s.size)?;
        }
        Ok(())
    }

    fn push_supplied(&mut self, items: &[SuppliedMeasure]) -> Result<(), WireError> {
        if items.len() > MAX_MEASURES_PER_MSG {
            return Err(WireError::LimitExceeded);
        }
        let n = u32::try_from(items.len()).map_err(|_| WireError::LimitExceeded)?;
        self.push_u32(n)?;
        for item in items {
            self.push_query(&item.query)?;
            match (item.query.role, &item.answer) {
                (
                    MEASURE_ROLE_PLAIN | MEASURE_ROLE_WRAP | MEASURE_ROLE_BALANCED,
                    MeasureAnswer::Size { w, h, wrap },
                ) => {
                    if !w.is_finite() || !h.is_finite() {
                        return Err(WireError::NonFiniteFloat);
                    }
                    if *w < 0.0 || *h < 0.0 {
                        return Err(WireError::NegativeDimension);
                    }
                    self.push_f32(*w)?;
                    self.push_f32(*h)?;
                    self.push_u8(u8::from(*wrap))?;
                }
                (MEASURE_ROLE_LINES, MeasureAnswer::Lines(lines)) => {
                    if lines.len() > MAX_MEASURED_LINES {
                        return Err(WireError::LimitExceeded);
                    }
                    let ln = u32::try_from(lines.len()).map_err(|_| WireError::LimitExceeded)?;
                    self.push_u32(ln)?;
                    for (range, baseline) in lines {
                        check_utf8_range(&item.query.text, range.start, range.end)?;
                        let start =
                            u32::try_from(range.start).map_err(|_| WireError::LimitExceeded)?;
                        let end = u32::try_from(range.end).map_err(|_| WireError::LimitExceeded)?;
                        self.push_u32(start)?;
                        self.push_u32(end)?;
                        self.push_f32(*baseline)?;
                    }
                }
                _ => return Err(WireError::InvalidTag),
            }
        }
        Ok(())
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8], limit: usize) -> Result<Self, WireError> {
        if bytes.len() > limit {
            return Err(WireError::LimitExceeded);
        }
        if bytes.is_empty() {
            return Err(WireError::Truncated);
        }
        Ok(Self { bytes, at: 0 })
    }

    fn finish(self) -> Result<(), WireError> {
        if self.at == self.bytes.len() {
            Ok(())
        } else {
            Err(WireError::TrailingBytes)
        }
    }

    #[inline]
    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        let end = self.at.checked_add(n).ok_or(WireError::Truncated)?;
        let slice = self.bytes.get(self.at..end).ok_or(WireError::Truncated)?;
        self.at = end;
        Ok(slice)
    }

    #[inline]
    fn read_u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }

    #[inline]
    fn read_bool(&mut self) -> Result<bool, WireError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(WireError::InvalidTag),
        }
    }

    #[inline]
    fn read_u16(&mut self) -> Result<u16, WireError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    fn read_u32(&mut self) -> Result<u32, WireError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().map_err(|_| WireError::Truncated)?,
        ))
    }

    #[inline]
    fn read_u64(&mut self) -> Result<u64, WireError> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().map_err(|_| WireError::Truncated)?,
        ))
    }

    #[inline]
    fn read_f32(&mut self) -> Result<f32, WireError> {
        let v = f32::from_bits(self.read_u32()?);
        if !v.is_finite() {
            return Err(WireError::NonFiniteFloat);
        }
        Ok(v)
    }

    fn read_slice(&mut self, max_len: usize) -> Result<&'a [u8], WireError> {
        let n = self.read_u32()? as usize;
        if n > max_len {
            return Err(WireError::LimitExceeded);
        }
        self.take(n)
    }
    fn read_bytes(&mut self, max_len: usize) -> Result<Vec<u8>, WireError> {
        Ok(self.read_slice(max_len)?.to_vec())
    }
    fn read_string(&mut self, max_len: usize) -> Result<String, WireError> {
        std::str::from_utf8(self.read_slice(max_len)?)
            .map(str::to_owned)
            .map_err(|_| WireError::InvalidUtf8)
    }

    fn read_fence(&mut self) -> Result<FenceKey, WireError> {
        Ok(FenceKey {
            document: self.read_u64()?,
            index: self.read_u64()?,
            offset: self.read_u64()?,
        })
    }

    fn read_query(&mut self) -> Result<MeasureQuery, WireError> {
        let role = self.read_u8()?;
        let qflags = self.read_u8()?;
        if (qflags & !(QUERY_FLAG_ITALIC | QUERY_FLAG_MAX_W)) != 0 {
            return Err(WireError::InvalidTag);
        }
        let font = FontBits {
            size: self.read_u32()?,
            weight: self.read_u32()?,
            line_height: self.read_u32()?,
            italic: (qflags & QUERY_FLAG_ITALIC) != 0,
            font_fp: self.read_u64()?,
        };
        let max_w_bits = if (qflags & QUERY_FLAG_MAX_W) != 0 {
            Some(self.read_u32()?)
        } else {
            None
        };
        let text = self.read_string(MAX_STR_BYTES)?;
        let span_n = self.read_u16()? as usize;
        if span_n > MAX_SPANS_PER_MEASURE {
            return Err(WireError::LimitExceeded);
        }
        let mut spans = Vec::with_capacity(span_n);
        for _ in 0..span_n {
            spans.push(SpanKey {
                start: self.read_u32()?,
                end: self.read_u32()?,
                size: self.read_u32()?,
            });
        }
        let q = MeasureQuery {
            role,
            text,
            font,
            max_w_bits,
            spans,
        };
        validate_query(&q)?;
        Ok(q)
    }

    fn read_supplied(&mut self) -> Result<Vec<SuppliedMeasure>, WireError> {
        let count = self.read_u32()? as usize;
        if count > MAX_MEASURES_PER_MSG {
            return Err(WireError::LimitExceeded);
        }
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            let query = self.read_query()?;
            let answer = match query.role {
                MEASURE_ROLE_PLAIN | MEASURE_ROLE_WRAP | MEASURE_ROLE_BALANCED => {
                    let w = self.read_f32()?;
                    let h = self.read_f32()?;
                    if w < 0.0 || h < 0.0 {
                        return Err(WireError::NegativeDimension);
                    }
                    let wrap = self.read_bool()?;
                    MeasureAnswer::Size { w, h, wrap }
                }
                MEASURE_ROLE_LINES => {
                    let ln = self.read_u32()? as usize;
                    if ln > MAX_MEASURED_LINES {
                        return Err(WireError::LimitExceeded);
                    }
                    let mut lines = Vec::with_capacity(ln);
                    for _ in 0..ln {
                        let start = self.read_u32()? as usize;
                        let end = self.read_u32()? as usize;
                        let baseline = self.read_f32()?;
                        check_utf8_range(&query.text, start, end)?;
                        lines.push((start..end, baseline));
                    }
                    MeasureAnswer::Lines(lines)
                }
                _ => return Err(WireError::InvalidTag),
            };
            items.push(SuppliedMeasure { query, answer });
        }
        Ok(items)
    }
}

fn check_utf8_range(s: &str, start: usize, end: usize) -> Result<(), WireError> {
    if start > end || end > s.len() || !s.is_char_boundary(start) || !s.is_char_boundary(end) {
        return Err(WireError::InvalidCodeRange);
    }
    Ok(())
}

fn validate_query(q: &MeasureQuery) -> Result<(), WireError> {
    if q.role > MEASURE_ROLE_LINES {
        return Err(WireError::InvalidTag);
    }
    let (size, weight, lh) = (
        f32::from_bits(q.font.size),
        f32::from_bits(q.font.weight),
        f32::from_bits(q.font.line_height),
    );
    if !(size.is_finite() && weight.is_finite() && lh.is_finite()) {
        return Err(WireError::NonFiniteFloat);
    }
    if size <= 0.0 || weight < 0.0 || lh < 0.0 {
        return Err(WireError::NegativeDimension);
    }
    if let Some(mw) = q.max_w() {
        if !mw.is_finite() {
            return Err(WireError::NonFiniteFloat);
        }
        if mw < 0.0 {
            return Err(WireError::NegativeDimension);
        }
    }
    if q.text.len() > MAX_STR_BYTES || q.spans.len() > MAX_SPANS_PER_MEASURE {
        return Err(WireError::LimitExceeded);
    }
    if q.role == MEASURE_ROLE_LINES && !q.spans.is_empty() {
        return Err(WireError::InvalidTag);
    }
    for s in &q.spans {
        let (start, end, sz) = (s.start as usize, s.end as usize, f32::from_bits(s.size));
        check_utf8_range(&q.text, start, end)?;
        if !sz.is_finite() {
            return Err(WireError::NonFiniteFloat);
        }
        if sz <= 0.0 {
            return Err(WireError::NegativeDimension);
        }
    }
    Ok(())
}

/// Encodes one [`WorkerRequest`] payload bounded by [`MAX_WORKER_INPUT_BYTES`] (256 KiB).
pub(crate) fn encode_worker_request(
    req: &WorkerRequest,
    out: &mut Vec<u8>,
) -> Result<(), WireError> {
    let mut w = Writer::new(out, MAX_WORKER_INPUT_BYTES);
    match req {
        WorkerRequest::RenderScene {
            flags,
            font_epoch,
            base_font_fp,
            fence,
            src,
            style_bytes,
            supplied,
        } => {
            let op = if supplied.is_empty() {
                OP_RENDER_SCENE
            } else {
                OP_SUPPLY_AND_RENDER
            };
            w.push_u8(op)?;
            w.push_u32(*flags)?;
            w.push_u64(*font_epoch)?;
            w.push_u64(*base_font_fp)?;
            match fence {
                Some(f) => {
                    w.push_u8(1)?;
                    w.push_fence(*f)?;
                }
                None => w.push_u8(0)?,
            }
            w.push_bytes(src.as_bytes(), MAX_SRC_BYTES.min(MAX_WORKER_INPUT_BYTES))?;
            w.push_bytes(style_bytes, MAX_WORKER_INPUT_BYTES)?;
            if op == OP_SUPPLY_AND_RENDER {
                w.push_supplied(supplied)?;
            }
        }
        WorkerRequest::RenderSvg {
            flags,
            font_epoch,
            base_font_fp,
            src,
            style_bytes,
            supplied,
        } => {
            let op = if supplied.is_empty() {
                OP_RENDER_SVG
            } else {
                OP_SUPPLY_AND_SVG
            };
            w.push_u8(op)?;
            w.push_u32(*flags)?;
            w.push_u64(*font_epoch)?;
            w.push_u64(*base_font_fp)?;
            w.push_bytes(src.as_bytes(), MAX_SRC_BYTES.min(MAX_WORKER_INPUT_BYTES))?;
            w.push_bytes(style_bytes, MAX_WORKER_INPUT_BYTES)?;
            if op == OP_SUPPLY_AND_SVG {
                w.push_supplied(supplied)?;
            }
        }
        WorkerRequest::IsSupported { max_items, src } => {
            w.push_u8(OP_IS_SUPPORTED)?;
            w.push_u32(*max_items)?;
            w.push_bytes(src.as_bytes(), MAX_SRC_BYTES.min(MAX_WORKER_INPUT_BYTES))?;
        }
        WorkerRequest::ForgetFence(fence) => {
            w.push_u8(OP_FORGET_FENCE)?;
            w.push_fence(*fence)?;
        }
        WorkerRequest::ClearCache => {
            w.push_u8(OP_CLEAR_CACHE)?;
        }
        WorkerRequest::SupplyMeasures {
            font_epoch,
            supplied,
        } => {
            w.push_u8(OP_SUPPLY_MEASURES)?;
            w.push_u64(*font_epoch)?;
            w.push_supplied(supplied)?;
        }
    }
    Ok(())
}

/// Decodes and validates one [`WorkerRequest`] payload bounded by [`MAX_WORKER_INPUT_BYTES`].
pub(crate) fn decode_worker_request(bytes: &[u8]) -> Result<WorkerRequest, WireError> {
    let mut r = Reader::new(bytes, MAX_WORKER_INPUT_BYTES)?;
    let op = r.read_u8()?;
    let req = match op {
        OP_RENDER_SCENE | OP_SUPPLY_AND_RENDER => {
            let (flags, font_epoch, base_font_fp) = (r.read_u32()?, r.read_u64()?, r.read_u64()?);
            let fence = r.read_bool()?.then(|| r.read_fence()).transpose()?;
            let src = r.read_string(MAX_SRC_BYTES.min(MAX_WORKER_INPUT_BYTES))?;
            let style_bytes = r.read_bytes(MAX_WORKER_INPUT_BYTES)?;
            let supplied = if op == OP_SUPPLY_AND_RENDER {
                r.read_supplied()?
            } else {
                Vec::new()
            };
            WorkerRequest::RenderScene {
                flags,
                font_epoch,
                base_font_fp,
                fence,
                src,
                style_bytes,
                supplied,
            }
        }
        OP_RENDER_SVG | OP_SUPPLY_AND_SVG => {
            let (flags, font_epoch, base_font_fp) = (r.read_u32()?, r.read_u64()?, r.read_u64()?);
            let src = r.read_string(MAX_SRC_BYTES.min(MAX_WORKER_INPUT_BYTES))?;
            let style_bytes = r.read_bytes(MAX_WORKER_INPUT_BYTES)?;
            let supplied = if op == OP_SUPPLY_AND_SVG {
                r.read_supplied()?
            } else {
                Vec::new()
            };
            WorkerRequest::RenderSvg {
                flags,
                font_epoch,
                base_font_fp,
                src,
                style_bytes,
                supplied,
            }
        }
        OP_IS_SUPPORTED => {
            let max_items = r.read_u32()?;
            let src = r.read_string(MAX_SRC_BYTES.min(MAX_WORKER_INPUT_BYTES))?;
            WorkerRequest::IsSupported { max_items, src }
        }
        OP_FORGET_FENCE => WorkerRequest::ForgetFence(r.read_fence()?),
        OP_CLEAR_CACHE => WorkerRequest::ClearCache,
        OP_SUPPLY_MEASURES => {
            let font_epoch = r.read_u64()?;
            let supplied = r.read_supplied()?;
            WorkerRequest::SupplyMeasures {
                font_epoch,
                supplied,
            }
        }
        _ => return Err(WireError::InvalidTag),
    };
    r.finish()?;
    Ok(req)
}

/// Encodes one [`WorkerReply`] payload bounded by [`MAX_WORKER_OUTPUT_BYTES`] (2 MiB).
pub(crate) fn encode_worker_reply(reply: &WorkerReply, out: &mut Vec<u8>) -> Result<(), WireError> {
    let mut w = Writer::new(out, MAX_WORKER_OUTPUT_BYTES);
    match reply {
        WorkerReply::Scene(md01) => {
            w.push_u8(REPLY_SCENE)?;
            w.check(md01.len())?;
            w.out.extend_from_slice(md01);
        }
        WorkerReply::NeedMeasures(queries) => {
            if queries.len() > MAX_MEASURES_PER_MSG {
                return Err(WireError::LimitExceeded);
            }
            w.push_u8(REPLY_NEED_MEASURES)?;
            let n = u32::try_from(queries.len()).map_err(|_| WireError::LimitExceeded)?;
            w.push_u32(n)?;
            for q in queries {
                w.push_query(q)?;
            }
        }
        WorkerReply::Svg(md01) => {
            w.push_u8(REPLY_SVG)?;
            w.check(md01.len())?;
            w.out.extend_from_slice(md01);
        }
        WorkerReply::Supported(ok) => {
            w.push_u8(REPLY_SUPPORTED)?;
            w.push_u8(u8::from(*ok))?;
        }
        WorkerReply::Ack => {
            w.push_u8(REPLY_ACK)?;
        }
    }
    Ok(())
}

/// Decodes and validates one [`WorkerReply`] payload bounded by [`MAX_WORKER_OUTPUT_BYTES`].
pub(crate) fn decode_worker_reply(bytes: &[u8]) -> Result<WorkerReply, WireError> {
    let mut r = Reader::new(bytes, MAX_WORKER_OUTPUT_BYTES)?;
    let tag = r.read_u8()?;
    let reply = match tag {
        REPLY_SCENE => {
            let rest = r.take(bytes.len() - r.at)?;
            WorkerReply::Scene(rest.to_vec())
        }
        REPLY_NEED_MEASURES => {
            let count = r.read_u32()? as usize;
            if count > MAX_MEASURES_PER_MSG {
                return Err(WireError::LimitExceeded);
            }
            let mut queries = Vec::with_capacity(count);
            for _ in 0..count {
                queries.push(r.read_query()?);
            }
            WorkerReply::NeedMeasures(queries)
        }
        REPLY_SVG => {
            let rest = r.take(bytes.len() - r.at)?;
            WorkerReply::Svg(rest.to_vec())
        }
        REPLY_SUPPORTED => WorkerReply::Supported(r.read_bool()?),
        REPLY_ACK => WorkerReply::Ack,
        _ => return Err(WireError::InvalidTag),
    };
    r.finish()?;
    Ok(reply)
}
