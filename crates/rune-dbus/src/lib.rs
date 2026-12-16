//! Minimal synchronous D-Bus v1 wire codec, SASL transport, signal watcher, and re-entrant
//! object server for Linux and desktop Unix.
//!
//! The wire codec (`encode`, `decode`, `message`, `names`, `value`, `match_rule`, `error`)
//! compiles on every target so cross-platform workspace checks and offline wire tests work
//! anywhere. The Unix socket transport, SASL handshake, `poll(2)` wakeup channel, `ObjectServer`,
//! and `Connection` compile on desktop Unix targets (`linux`, FreeBSD, etc.).

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod address;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod auth;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod connection;
mod decode;
mod encode;
mod error;
mod match_rule;
mod message;
mod names;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod poll;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod server;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod sys;
mod value;

#[cfg(all(test, unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod bus_tests;
#[cfg(test)]
mod wire_tests;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub use address::Address;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub use connection::Connection;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub use connection::SubscriptionId;
pub use decode::DbusDecode;
pub use decode::DecodeBody;
pub use decode::Decoder;
pub use encode::DbusEncode;
pub use encode::EncodeBody;
pub use encode::EncodedBody;
pub use encode::Encoder;
pub use error::Error;
pub use error::MethodError;
pub use error::Result;
pub use error::fdo;
pub use error::is_unavailable_error_name;
pub use match_rule::MatchRule;
pub use message::Header;
pub use message::Message;
pub use message::MessageFlags;
pub use message::MessageType;
pub use names::ObjectPath;
pub use names::Signature;
pub use names::validate_interface_name;
pub use names::validate_member_name;
pub use names::validate_object_path;
pub use names::validate_signature;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub use poll::PollSource;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub use poll::TryRecv;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub use poll::WakeReceiver;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub use poll::WakeSender;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub use poll::Wakeup;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub use poll::poll_until;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub use poll::wake_channel;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub use server::CallContext;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub use server::Interface;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub use server::ObjectServer;
#[cfg(unix)]
pub use value::Fd;
pub use value::Value;
pub use value::VarDict;