//! D-Bus v1 binary message framing, header fields (`1..=9`), and 8-byte header-end padding.

#[cfg(unix)]
use std::os::fd::OwnedFd;

use crate::decode::{DecodeBody, Decoder};
use crate::encode::{EncodeBody, EncodedBody, Encoder, MAX_ARRAY_LEN, wipe_bytes};
use crate::error::{Error, Result};
use crate::names::{ObjectPath, Signature};
use crate::value::Value;

/// Maximum allowed total D-Bus message length (128 MiB per specification).
pub const MAX_MESSAGE_LEN: usize = 128 * 1024 * 1024;

/// Protocol major version (always `1`).
pub const PROTOCOL_VERSION: u8 = 1;

const FIELD_INVALID: u8 = 0;
const FIELD_PATH: u8 = 1;
const FIELD_INTERFACE: u8 = 2;
const FIELD_MEMBER: u8 = 3;
const FIELD_ERROR_NAME: u8 = 4;
const FIELD_REPLY_SERIAL: u8 = 5;
const FIELD_DESTINATION: u8 = 6;
const FIELD_SENDER: u8 = 7;
const FIELD_SIGNATURE: u8 = 8;
const FIELD_UNIX_FDS: u8 = 9;

/// D-Bus message type discriminant (header byte 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MessageType {
    MethodCall = 1,
    MethodReturn = 2,
    Error = 3,
    Signal = 4,
}

impl MessageType {
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            1 => Ok(Self::MethodCall),
            2 => Ok(Self::MethodReturn),
            3 => Ok(Self::Error),
            4 => Ok(Self::Signal),
            other => Err(Error::Protocol(format!("invalid D-Bus message type: {other}"))),
        }
    }
}

/// D-Bus message header flags (header byte 2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MessageFlags(pub u8);

impl MessageFlags {
    pub const NONE: Self = Self(0);
    pub const NO_REPLY_EXPECTED: Self = Self(0x1);
    pub const NO_AUTO_START: Self = Self(0x2);
    pub const ALLOW_INTERACTIVE_AUTHORIZATION: Self = Self(0x4);

    #[inline]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }
}

/// Parsed D-Bus message header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub msg_type: MessageType,
    pub flags: MessageFlags,
    pub serial: u32,
    pub path: Option<ObjectPath>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub error_name: Option<String>,
    pub reply_serial: Option<u32>,
    pub destination: Option<String>,
    pub sender: Option<String>,
    pub signature: Signature,
    pub unix_fds: u32,
}

/// Complete D-Bus v1 message with header, raw body bytes, and optional Unix file descriptors.
#[derive(Debug)]
pub struct Message {
    pub header: Header,
    body: Vec<u8>,
    big_endian: bool,
    #[cfg(unix)]
    fds: Vec<OwnedFd>,
    zeroize: bool,
}

impl Drop for Message {
    fn drop(&mut self) {
        if self.zeroize {
            wipe_bytes(&mut self.body);
        }
    }
}

impl Message {
    /// Builds a `METHOD_CALL` message from an [`EncodeBody`] payload.
    pub fn method_call<B: EncodeBody>(
        serial: u32,
        destination: Option<&str>,
        path: &str,
        interface: Option<&str>,
        member: &str,
        flags: MessageFlags,
        body: &B,
    ) -> Result<Self> {
        let encoded = EncodedBody::encode(body)?;
        Self::method_call_encoded(serial, destination, path, interface, member, flags, encoded)
    }

    /// Builds a `METHOD_CALL` message from an already-encoded [`EncodedBody`].
    pub fn method_call_encoded(
        serial: u32,
        destination: Option<&str>,
        path: &str,
        interface: Option<&str>,
        member: &str,
        flags: MessageFlags,
        mut encoded: EncodedBody,
    ) -> Result<Self> {
        let obj_path = ObjectPath::new(path)?;
        #[cfg(unix)]
        let fds = core::mem::take(&mut encoded.fds);
        #[cfg(unix)]
        let unix_fds = fds.len() as u32;
        #[cfg(not(unix))]
        let unix_fds = 0;
        let zeroize = encoded.zeroize;
        encoded.zeroize = false;
        let bytes = core::mem::take(&mut encoded.bytes);
        Ok(Self {
            header: Header {
                msg_type: MessageType::MethodCall,
                flags,
                serial,
                path: Some(obj_path),
                interface: interface.map(str::to_owned),
                member: Some(member.to_owned()),
                error_name: None,
                reply_serial: None,
                destination: destination.map(str::to_owned),
                sender: None,
                signature: encoded.signature.clone(),
                unix_fds,
            },
            body: bytes,
            big_endian: false,
            #[cfg(unix)]
            fds,
            zeroize,
        })
    }

    /// Builds a `METHOD_RETURN` reply message.
    pub fn method_return_encoded(
        serial: u32,
        reply_serial: u32,
        destination: Option<&str>,
        mut encoded: EncodedBody,
    ) -> Self {
        #[cfg(unix)]
        let fds = core::mem::take(&mut encoded.fds);
        #[cfg(unix)]
        let unix_fds = fds.len() as u32;
        #[cfg(not(unix))]
        let unix_fds = 0;
        let zeroize = encoded.zeroize;
        encoded.zeroize = false;
        let bytes = core::mem::take(&mut encoded.bytes);
        Self {
            header: Header {
                msg_type: MessageType::MethodReturn,
                flags: MessageFlags::NONE,
                serial,
                path: None,
                interface: None,
                member: None,
                error_name: None,
                reply_serial: Some(reply_serial),
                destination: destination.map(str::to_owned),
                sender: None,
                signature: encoded.signature.clone(),
                unix_fds,
            },
            body: bytes,
            big_endian: false,
            #[cfg(unix)]
            fds,
            zeroize,
        }
    }

    /// Builds an `ERROR` reply message with an optional UTF-8 error detail string.
    pub fn error_reply(
        serial: u32,
        reply_serial: u32,
        destination: Option<&str>,
        error_name: &str,
        message: &str,
    ) -> Result<Self> {
        let encoded = if message.is_empty() {
            EncodedBody::empty()
        } else {
            EncodedBody::encode(&(message,))?
        };
        let mut msg = Self::method_return_encoded(serial, reply_serial, destination, encoded);
        msg.header.msg_type = MessageType::Error;
        msg.header.error_name = Some(error_name.to_owned());
        Ok(msg)
    }

    /// Builds a `SIGNAL` message (`NO_REPLY_EXPECTED`).
    pub fn signal<B: EncodeBody>(
        serial: u32,
        destination: Option<&str>,
        path: &str,
        interface: &str,
        member: &str,
        body: &B,
    ) -> Result<Self> {
        let mut encoded = EncodedBody::encode(body)?;
        let obj_path = ObjectPath::new(path)?;
        #[cfg(unix)]
        let fds = core::mem::take(&mut encoded.fds);
        #[cfg(unix)]
        let unix_fds = fds.len() as u32;
        #[cfg(not(unix))]
        let unix_fds = 0;
        let zeroize = encoded.zeroize;
        encoded.zeroize = false;
        let bytes = core::mem::take(&mut encoded.bytes);
        Ok(Self {
            header: Header {
                msg_type: MessageType::Signal,
                flags: MessageFlags::NO_REPLY_EXPECTED,
                serial,
                path: Some(obj_path),
                interface: Some(interface.to_owned()),
                member: Some(member.to_owned()),
                error_name: None,
                reply_serial: None,
                destination: destination.map(str::to_owned),
                sender: None,
                signature: encoded.signature.clone(),
                unix_fds,
            },
            body: bytes,
            big_endian: false,
            #[cfg(unix)]
            fds,
            zeroize,
        })
    }

    pub fn body_bytes(&self) -> &[u8] {
        &self.body
    }

    #[cfg(unix)]
    pub fn fds(&self) -> &[OwnedFd] {
        &self.fds
    }

    pub fn set_zeroize(&mut self, zeroize: bool) {
        self.zeroize = zeroize;
    }

    pub fn decoder(&self) -> Decoder<'_> {
        #[cfg(unix)]
        {
            Decoder::new(&self.body, self.big_endian, &self.fds)
        }
        #[cfg(not(unix))]
        {
            Decoder::new(&self.body, self.big_endian)
        }
    }

    pub fn decode_body<T: DecodeBody>(&self) -> Result<T> {
        T::decode_body(self)
    }

    /// Extracts the error name and optional first string argument from an `ERROR` message.
    pub fn into_method_error(&self) -> Error {
        let name = self
            .header
            .error_name
            .clone()
            .unwrap_or_else(|| "org.freedesktop.DBus.Error.Failed".to_owned());
        let message = if self.header.signature.as_str().starts_with('s') {
            self.decoder().read_str().ok().map(str::to_owned)
        } else {
            None
        };
        Error::MethodError { name, message }
    }

    /// Serializes this message into a complete D-Bus v1 wire frame, preserving the message's
    /// original endianness (`'l'` or `'B'`) so raw bodies round-trip intact.
    pub fn to_wire_bytes(&self) -> Result<Vec<u8>> {
        if self.header.serial == 0 {
            return Err(Error::Protocol("D-Bus message serial must be non-zero".into()));
        }
        let body_len = u32::try_from(self.body.len())
            .map_err(|_| Error::Protocol("D-Bus body exceeds u32::MAX".into()))?;
        let mut enc = Encoder::with_options(64 + self.body.len(), self.big_endian, self.zeroize);
        // Fixed 12-byte header.
        enc.write_u8(if self.big_endian { b'B' } else { b'l' });
        enc.write_u8(self.header.msg_type as u8);
        enc.write_u8(self.header.flags.0);
        enc.write_u8(PROTOCOL_VERSION);
        enc.write_u32(body_len);
        enc.write_u32(self.header.serial);

        // Header fields array `a(yv)`.
        enc.write_array(8, |enc| {
            if let Some(path) = &self.header.path {
                write_header_field(enc, FIELD_PATH, "o", |e| e.write_object_path(path))?;
            }
            if let Some(iface) = &self.header.interface {
                write_header_field(enc, FIELD_INTERFACE, "s", |e| e.write_str(iface))?;
            }
            if let Some(member) = &self.header.member {
                write_header_field(enc, FIELD_MEMBER, "s", |e| e.write_str(member))?;
            }
            if let Some(err_name) = &self.header.error_name {
                write_header_field(enc, FIELD_ERROR_NAME, "s", |e| e.write_str(err_name))?;
            }
            if let Some(reply_serial) = self.header.reply_serial {
                write_header_field(enc, FIELD_REPLY_SERIAL, "u", |e| {
                    e.write_u32(reply_serial);
                    Ok(())
                })?;
            }
            if let Some(dest) = &self.header.destination {
                write_header_field(enc, FIELD_DESTINATION, "s", |e| e.write_str(dest))?;
            }
            if let Some(sender) = &self.header.sender {
                write_header_field(enc, FIELD_SENDER, "s", |e| e.write_str(sender))?;
            }
            if !self.header.signature.is_empty() {
                write_header_field(enc, FIELD_SIGNATURE, "g", |e| {
                    e.write_signature(&self.header.signature)
                })?;
            }
            if self.header.unix_fds > 0 {
                write_header_field(enc, FIELD_UNIX_FDS, "u", |e| {
                    e.write_u32(self.header.unix_fds);
                    Ok(())
                })?;
            }
            Ok(())
        })?;

        // Header always ends padded to an 8-byte boundary before the body.
        enc.align(8);
        let mut out = enc.into_bytes();
        let total = out.len() + self.body.len();
        if total > MAX_MESSAGE_LEN {
            return Err(Error::Protocol("D-Bus message exceeds 128 MiB limit".into()));
        }
        out.extend_from_slice(&self.body);
        Ok(out)
    }

    /// Parses the first 16 bytes of a D-Bus frame, returning `(header_len, total_len)`.
    pub fn parse_frame_lengths(prefix: &[u8; 16]) -> Result<(usize, usize)> {
        let big_endian = match prefix[0] {
            b'l' => false,
            b'B' => true,
            other => return Err(Error::Protocol(format!("invalid D-Bus endian byte: 0x{other:02x}"))),
        };
        let _ = MessageType::from_u8(prefix[1])?;
        if prefix[3] != PROTOCOL_VERSION {
            return Err(Error::Protocol(format!("unsupported D-Bus protocol version: {}", prefix[3])));
        }
        let read_u32 = |off: usize| -> u32 {
            let raw: [u8; 4] = prefix[off..off + 4].try_into().unwrap();
            if big_endian { u32::from_be_bytes(raw) } else { u32::from_le_bytes(raw) }
        };
        let body_len = read_u32(4) as usize;
        let serial = read_u32(8);
        if serial == 0 {
            return Err(Error::Protocol("received D-Bus message with serial 0".into()));
        }
        let fields_len = read_u32(12) as usize;
        if fields_len > MAX_ARRAY_LEN {
            return Err(Error::Protocol("D-Bus header fields array exceeds 64 MiB limit".into()));
        }
        let header_unpadded = 16usize
            .checked_add(fields_len)
            .ok_or_else(|| Error::Protocol("D-Bus header length overflow".into()))?;
        let header_len = header_unpadded
            .checked_add(7)
            .map(|n| n & !7)
            .ok_or_else(|| Error::Protocol("D-Bus header length overflow".into()))?;
        let total_len = header_len
            .checked_add(body_len)
            .ok_or_else(|| Error::Protocol("D-Bus message length overflow".into()))?;
        if total_len > MAX_MESSAGE_LEN {
            return Err(Error::Protocol("incoming D-Bus message exceeds 128 MiB limit".into()));
        }
        Ok((header_len, total_len))
    }

    /// Parses only the [`Header`] from a complete raw wire frame (used to inspect `unix_fds`
    /// before draining FDs from the socket's ancillary queue).
    pub fn parse_header(raw: &[u8]) -> Result<(Header, usize, bool)> {
        let (header, header_len, _total_len, big_endian) = Self::parse_header_checked(raw)?;
        Ok((header, header_len, big_endian))
    }

    fn parse_header_checked(raw: &[u8]) -> Result<(Header, usize, usize, bool)> {
        if raw.len() < 16 {
            return Err(Error::Protocol("truncated D-Bus message header".into()));
        }
        let prefix: [u8; 16] = raw[..16].try_into().unwrap();
        let (header_len, total_len) = Self::parse_frame_lengths(&prefix)?;
        if raw.len() < total_len {
            return Err(Error::Protocol("truncated D-Bus message frame".into()));
        }
        let big_endian = prefix[0] == b'B';
        let msg_type = MessageType::from_u8(prefix[1])?;
        let flags = MessageFlags(prefix[2]);
        let serial_raw: [u8; 4] = prefix[8..12].try_into().unwrap();
        let serial = if big_endian { u32::from_be_bytes(serial_raw) } else { u32::from_le_bytes(serial_raw) };

        #[cfg(unix)]
        let mut dec = Decoder::new(&raw[..header_len], big_endian, &[]);
        #[cfg(not(unix))]
        let mut dec = Decoder::new(&raw[..header_len], big_endian);
        // Skip fixed 12-byte header so `dec` sits on the `a(yv)` array length at offset 12.
        for _ in 0..12 {
            let _ = dec.read_u8()?;
        }
        let fields_end = dec.read_array_end(8)?;
        let mut header = Header {
            msg_type,
            flags,
            serial,
            path: None,
            interface: None,
            member: None,
            error_name: None,
            reply_serial: None,
            destination: None,
            sender: None,
            signature: Signature::empty(),
            unix_fds: 0,
        };
        let mut seen_fields = [0u64; 4];
        while dec.pos() < fields_end {
            dec.read_struct(|dec| {
                let code = dec.read_u8()?;
                if code == FIELD_INVALID {
                    return Err(Error::Protocol("invalid D-Bus header field code 0".into()));
                }
                let word = &mut seen_fields[usize::from(code >> 6)];
                let bit = 1u64 << (code & 63);
                if (*word & bit) != 0 {
                    return Err(Error::Protocol(format!(
                        "duplicate D-Bus header field code {code}"
                    )));
                }
                *word |= bit;
                let val = dec.read_value()?;
                match (code, val) {
                    (FIELD_PATH, Value::ObjectPath(v)) => header.path = Some(v),
                    (FIELD_INTERFACE, Value::Str(v)) => header.interface = Some(v),
                    (FIELD_MEMBER, Value::Str(v)) => header.member = Some(v),
                    (FIELD_ERROR_NAME, Value::Str(v)) => header.error_name = Some(v),
                    (FIELD_REPLY_SERIAL, Value::U32(0)) => {
                        return Err(Error::Protocol(
                            "D-Bus header REPLY_SERIAL must be non-zero".into(),
                        ));
                    }
                    (FIELD_REPLY_SERIAL, Value::U32(v)) => header.reply_serial = Some(v),
                    (FIELD_DESTINATION, Value::Str(v)) => header.destination = Some(v),
                    (FIELD_SENDER, Value::Str(v)) => header.sender = Some(v),
                    (FIELD_SIGNATURE, Value::Signature(v)) => header.signature = v,
                    (FIELD_UNIX_FDS, Value::U32(v)) => header.unix_fds = v,
                    (FIELD_PATH..=FIELD_UNIX_FDS, other) => {
                        return Err(Error::Protocol(format!(
                            "unexpected variant value for D-Bus header field {code}: {other:?}"
                        )));
                    }
                    _ => {} // Ignore unknown header fields per D-Bus spec.
                }
                Ok(())
            })?;
        }
        if dec.pos() != fields_end {
            return Err(Error::Protocol("D-Bus header field overran fields array boundary".into()));
        }
        if raw[fields_end..header_len].iter().any(|&b| b != 0) {
            return Err(Error::Protocol("non-zero padding byte in D-Bus message header".into()));
        }
        Ok((header, header_len, total_len, big_endian))
    }

    /// Parses a complete wire frame (with optional attached Unix FDs) into a [`Message`].
    #[cfg(unix)]
    pub fn from_wire(raw: &[u8], fds: Vec<OwnedFd>, zeroize: bool) -> Result<Self> {
        let (header, header_len, total_len, big_endian) = Self::parse_header_checked(raw)?;
        if raw.len() != total_len {
            return Err(Error::Protocol(format!(
                "D-Bus frame length mismatch: expected {total_len} bytes, got {}",
                raw.len()
            )));
        }
        if header.unix_fds as usize != fds.len() {
            return Err(Error::Protocol(format!(
                "D-Bus header declared {} Unix FDs but {} received",
                header.unix_fds,
                fds.len()
            )));
        }
        Ok(Self {
            header,
            body: raw[header_len..total_len].to_vec(),
            big_endian,
            fds,
            zeroize,
        })
    }

    /// Parses a complete wire frame into a [`Message`].
    #[cfg(not(unix))]
    pub fn from_wire(raw: &[u8], zeroize: bool) -> Result<Self> {
        let (header, header_len, total_len, big_endian) = Self::parse_header_checked(raw)?;
        if raw.len() != total_len {
            return Err(Error::Protocol(format!(
                "D-Bus frame length mismatch: expected {total_len} bytes, got {}",
                raw.len()
            )));
        }
        if header.unix_fds != 0 {
            return Err(Error::Protocol(format!(
                "D-Bus header declared {} Unix FDs on a platform without Unix FD support",
                header.unix_fds
            )));
        }
        Ok(Self {
            header,
            body: raw[header_len..total_len].to_vec(),
            big_endian,
            zeroize,
        })
    }
}

fn write_header_field(
    enc: &mut Encoder,
    code: u8,
    sig: &'static str,
    write_val: impl FnOnce(&mut Encoder) -> Result<()>,
) -> Result<()> {
    enc.write_struct(|enc| {
        enc.write_u8(code);
        let sig = Signature::from_static(sig);
        enc.write_variant(&sig, write_val)
    })
}
