//! Zero-external-dependency, `#![forbid(unsafe_code)]` blocking HTTP/1.1 client.
//!
//! Designed as a minimal, auditable transport foundation for callers that supply their own TLS
//! stack (such as OS-native Schannel, `Security.framework`, or runtime-loaded OpenSSL) and enforce
//! their own redirect policy:
//!
//! - **Pluggable TLS ([`IoStream`], [`TlsConnector`]):** Upgrades direct TCP sockets or
//!   established HTTP `CONNECT` tunnels without bundling a TLS library or root store.
//! - **Bounded, strict RFC 9112 parsing ([`read_head`], [`parse_response_head`]):** Caps response
//!   header reads before allocating (64 KiB and 128 headers by default), enforces CRLF line
//!   endings, rejects obsolete folding and whitespace before `:`, rejects dual `Transfer-Encoding`
//!   + `Content-Length`, and rejects duplicate conflicting `Content-Length` values.
//! - **Streaming chunked decoding ([`ChunkedReader`]):** Explicit byte-level state machine with
//!   zero heap allocation, chunk-extension skipping, strict trailer-line validation/skipping,
//!   configurable line and trailer caps, and `WouldBlock`/`Interrupted` preservation.
//! - **Proxies & deadlines ([`Client`], [`ClientConfig`], [`ProxyConfig`]):** Supports `HTTP_PROXY`
//!   / `HTTPS_PROXY` / `NO_PROXY` (plus explicit proxy configuration), HTTP `CONNECT` tunneling for
//!   HTTPS targets, per-request connect/header/global deadlines, `Range` requests (`206` Partial
//!   Content), and zero automatic redirects.

#![forbid(unsafe_code)]

mod chunked;
mod client;
mod connect;
#[cfg(test)]
mod connect_tests;
mod error;
mod headers;
mod message;
#[cfg(test)]
mod message_tests;
mod parse;
mod proxy;
#[cfg(test)]
mod proxy_tests;
mod stream;
mod url;

pub use chunked::ChunkedReader;
pub use chunked::DEFAULT_MAX_CHUNK_LINE_BYTES;
pub use chunked::DEFAULT_MAX_TRAILER_BYTES;
pub use client::Client;
pub use client::ClientConfig;
pub use client::DEFAULT_CONNECT_TIMEOUT;
pub use client::DEFAULT_HEADER_TIMEOUT;
pub use client::DEFAULT_TIMEOUT;
pub use error::Error;
pub use error::Result;
pub use headers::DEFAULT_MAX_HEADERS;
pub use headers::DEFAULT_MAX_HEADER_BYTES;
pub use headers::GetAll;
pub use headers::Headers;
pub use headers::read_head;
pub use headers::validate_header_name;
pub use headers::validate_header_value;
pub use message::Method;
pub use message::Request;
pub use message::Response;
pub use parse::BodyFraming;
pub use parse::HttpVersion;
pub use parse::ParsedHead;
pub use parse::parse_response_head;
pub use proxy::ProxyConfig;
pub use proxy::matches_no_proxy;
pub use stream::BodyReader;
pub use stream::IoStream;
pub use stream::TlsConnector;
pub use url::Scheme;
pub use url::Url;
