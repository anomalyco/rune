use core::fmt;

/// Error returned when validating or decompressing a DEFLATE, zlib, or gzip stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeflateError {
    /// Input ended before the stream, header, or trailer completed.
    UnexpectedEof,
    /// DEFLATE block header used reserved `BTYPE = 0b11`.
    InvalidBlockType,
    /// Stored DEFLATE block failed the `LEN == !NLEN` check.
    InvalidStoredLength,
    /// Huffman code lengths were invalid, oversubscribed, incomplete, or missing end-of-block.
    InvalidHuffmanTree,
    /// Dynamic DEFLATE block header counts or code-length repeat codes were invalid.
    InvalidDynamicHeader,
    /// Stream emitted a reserved length (`286..=287`) or distance (`30..=31`) symbol.
    InvalidSymbol,
    /// LZ77 back-reference distance was zero or exceeded the emitted bytes of the current stream.
    InvalidDistance,
    /// Stream exceeded the empty-block, total-block, or gzip member safety cap.
    TooManyBlocks,
    /// Decompressed output would exceed the configured byte cap (`needed: None` on `usize` overflow).
    OutputLimitExceeded {
        /// Total output length required, if it fits in `usize`.
        needed: Option<usize>,
    },
    /// Zlib or gzip header was malformed, failed `FCHECK`/`FHCRC`, or set reserved flag bits.
    InvalidHeader,
    /// Zlib stream requested a preset dictionary (`FDICT = 1`), which is not supported.
    UnsupportedPresetDict,
    /// Zlib Adler-32 or gzip CRC-32 trailer did not match the decompressed payload.
    ChecksumMismatch,
    /// Gzip trailer `ISIZE` did not match the decompressed byte count modulo `2^32`.
    LengthMismatch,
    /// Unexpected trailing bytes appeared after the end of a framed stream.
    TrailingData,
    /// Allocator could not reserve the memory required for decompressed output.
    OutOfMemory,
}

impl fmt::Display for DeflateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of compressed input"),
            Self::InvalidBlockType => f.write_str("invalid DEFLATE block type (reserved 0b11)"),
            Self::InvalidStoredLength => f.write_str("invalid DEFLATE stored block length checksum"),
            Self::InvalidHuffmanTree => f.write_str("invalid, oversubscribed, or incomplete Huffman tree"),
            Self::InvalidDynamicHeader => f.write_str("invalid dynamic DEFLATE Huffman header"),
            Self::InvalidSymbol => f.write_str("reserved DEFLATE length or distance symbol"),
            Self::InvalidDistance => f.write_str("DEFLATE back-reference distance out of range"),
            Self::TooManyBlocks => f.write_str("compressed stream exceeded block or member limit"),
            Self::OutputLimitExceeded { needed: Some(n) } => {
                write!(f, "decompressed output ({n} bytes) exceeded configured limit")
            }
            Self::OutputLimitExceeded { needed: None } => {
                f.write_str("decompressed output size overflowed usize")
            }
            Self::InvalidHeader => f.write_str("invalid zlib or gzip container header"),
            Self::UnsupportedPresetDict => f.write_str("zlib preset dictionary (FDICT) is unsupported"),
            Self::ChecksumMismatch => f.write_str("compressed container checksum mismatch"),
            Self::LengthMismatch => f.write_str("gzip ISIZE trailer mismatch"),
            Self::TrailingData => f.write_str("unexpected trailing bytes after compressed stream"),
            Self::OutOfMemory => f.write_str("out of memory while growing decompression buffer"),
        }
    }
}

impl core::error::Error for DeflateError {}

#[cfg(feature = "std")]
impl From<DeflateError> for std::io::Error {
    fn from(err: DeflateError) -> Self {
        let kind = match err {
            DeflateError::UnexpectedEof => std::io::ErrorKind::UnexpectedEof,
            DeflateError::OutOfMemory => std::io::ErrorKind::OutOfMemory,
            _ => std::io::ErrorKind::InvalidData,
        };
        Self::new(kind, err)
    }
}