//! Strict, bounded XPC dictionary request/reply codec.

use super::*;

fn check_allowed_keys(dict: *mut c_void, allowed: &[&'static str]) -> Result<(), HelperError> {
    // SAFETY: caller verified `dict` is a live `XPC_TYPE_DICTIONARY`.
    let count = unsafe { xpc_dictionary_get_count(dict) };
    if count > MAX_DICT_KEYS {
        return Err(HelperError::invalid_request(format!(
            "XPC dictionary has too many keys ({count} > {MAX_DICT_KEYS})"
        )));
    }
    let mut ctx = KeyCheckCtx {
        allowed,
        rejected: None,
    };
    let block = ApplierBlock {
        isa: &raw const _NSConcreteStackBlock,
        flags: 0,
        reserved: 0,
        invoke: applier_invoke,
        descriptor: &raw const APPLIER_DESCRIPTOR,
        ctx: (&raw mut ctx).cast::<c_void>(),
    };
    // SAFETY: `dict` is a live `XPC_TYPE_DICTIONARY`; `xpc_dictionary_apply` executes `block`
    // synchronously before returning while `ctx` and `block` remain pinned on the stack.
    let ok = unsafe { xpc_dictionary_apply(dict, (&raw const block).cast::<c_void>()) };
    if !ok {
        let key = ctx.rejected.unwrap_or_else(|| "<unknown>".to_owned());
        return Err(HelperError::invalid_request(format!(
            "unexpected XPC dictionary key: {key}"
        )));
    }
    Ok(())
}

fn get_typed(dict: *mut c_void, key: &CStr, expected: *const Opaque) -> Result<Option<*mut c_void>, HelperError> {
    // SAFETY: caller verified `dict` is a live `XPC_TYPE_DICTIONARY`; `key` is NUL-terminated.
    let val = unsafe { xpc_dictionary_get_value(dict, key.as_ptr()) };
    if val.is_null() {
        return Ok(None);
    }
    // SAFETY: `val` is a non-null borrowed `xpc_object_t`.
    if unsafe { xpc_get_type(val) } != expected {
        return Err(HelperError::invalid_request(format!(
            "XPC field '{}' has wrong type",
            key.to_string_lossy()
        )));
    }
    Ok(Some(val))
}

fn get_opt_u64(dict: *mut c_void, key: &CStr) -> Result<Option<u64>, HelperError> {
    let Some(val) = get_typed(dict, key, &raw const _xpc_type_uint64)? else {
        return Ok(None);
    };
    // SAFETY: `val` was verified to have type `XPC_TYPE_UINT64`.
    Ok(Some(unsafe { xpc_uint64_get_value(val) }))
}

fn get_req_u64(dict: *mut c_void, key: &CStr) -> Result<u64, HelperError> {
    get_opt_u64(dict, key)?.ok_or_else(|| {
        HelperError::invalid_request(format!("missing XPC field '{}'", key.to_string_lossy()))
    })
}

fn get_req_bool(dict: *mut c_void, key: &CStr) -> Result<bool, HelperError> {
    let val = get_typed(dict, key, &raw const _xpc_type_bool)?.ok_or_else(|| {
        HelperError::invalid_request(format!("missing XPC field '{}'", key.to_string_lossy()))
    })?;
    // SAFETY: `val` was verified to have type `XPC_TYPE_BOOL`.
    Ok(unsafe { xpc_bool_get_value(val) })
}

fn get_opt_string(dict: *mut c_void, key: &CStr, max_len: usize) -> Result<Option<String>, HelperError> {
    let Some(val) = get_typed(dict, key, &raw const _xpc_type_string)? else {
        return Ok(None);
    };
    // SAFETY: `val` was verified to have type `XPC_TYPE_STRING`.
    let len = unsafe { xpc_string_get_length(val) };
    if len > max_len {
        return Err(HelperError::invalid_request(format!(
            "XPC field '{}' exceeds {max_len} bytes",
            key.to_string_lossy()
        )));
    }
    // SAFETY: `val` is a live `XPC_TYPE_STRING` of `len` bytes before its trailing NUL.
    let ptr = unsafe { xpc_string_get_string_ptr(val) };
    if ptr.is_null() {
        return Err(HelperError::invalid_request("null XPC string pointer"));
    }
    // SAFETY: `ptr` is valid for `len` bytes while `dict` is alive.
    let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) };
    if bytes.contains(&0) {
        return Err(HelperError::invalid_request("XPC string contains interior NUL"));
    }
    let s = std::str::from_utf8(bytes)
        .map_err(|_| HelperError::invalid_request("XPC string is not valid UTF-8"))?;
    Ok(Some(s.to_owned()))
}

fn get_req_string(dict: *mut c_void, key: &CStr, max_len: usize) -> Result<String, HelperError> {
    get_opt_string(dict, key, max_len)?.ok_or_else(|| {
        HelperError::invalid_request(format!("missing XPC field '{}'", key.to_string_lossy()))
    })
}

fn get_req_token(dict: *mut c_void, key: &CStr) -> Result<TxToken, HelperError> {
    let val = get_typed(dict, key, &raw const _xpc_type_data)?.ok_or_else(|| {
        HelperError::invalid_request(format!("missing XPC field '{}'", key.to_string_lossy()))
    })?;
    // SAFETY: `val` was verified to have type `XPC_TYPE_DATA`.
    let len = unsafe { xpc_data_get_length(val) };
    if len != TOKEN_LEN {
        return Err(HelperError::invalid_request(format!(
            "token must be exactly {TOKEN_LEN} bytes, got {len}"
        )));
    }
    // SAFETY: `val` is a live `XPC_TYPE_DATA` with `len == TOKEN_LEN`.
    let ptr = unsafe { xpc_data_get_bytes_ptr(val) };
    if ptr.is_null() {
        return Err(HelperError::invalid_request("null XPC token data pointer"));
    }
    let mut out = [0u8; TOKEN_LEN];
    // SAFETY: `ptr` is valid for `TOKEN_LEN` readable bytes and `out` is disjoint.
    unsafe { ptr::copy_nonoverlapping(ptr.cast::<u8>(), out.as_mut_ptr(), TOKEN_LEN) };
    Ok(TxToken::from_bytes(out))
}

pub(super) fn set_str(dict: *mut c_void, key: &CStr, value: &str) -> Result<(), HelperError> {
    let c_val = CString::new(value)
        .map_err(|_| HelperError::invalid_request("XPC string contains interior NUL"))?;
    // SAFETY: `dict` is a live `XPC_TYPE_DICTIONARY`; `key` and `c_val` are NUL-terminated.
    unsafe { xpc_dictionary_set_string(dict, key.as_ptr(), c_val.as_ptr()) };
    Ok(())
}

fn new_dict() -> Result<XpcObject, HelperError> {
    // SAFETY: `xpc_dictionary_create(NULL, NULL, 0)` returns a `+1` empty dictionary.
    unsafe { XpcObject::from_owned(xpc_dictionary_create(ptr::null(), ptr::null(), 0)) }
        .ok_or_else(|| HelperError::internal("xpc_dictionary_create returned null"))
}

/// Maps an `XPC_TYPE_ERROR` object into a structured [`HelperError`].
///
/// # Safety
/// `obj` must be a live `xpc_object_t` whose type is `XPC_TYPE_ERROR`.
pub unsafe fn classify_xpc_error(obj: *mut c_void) -> HelperError {
    let p = obj.cast_const().cast::<Opaque>();
    if p == &raw const _xpc_error_peer_code_signing_requirement {
        HelperError::unauthorized("XPC peer failed code-signing requirement")
    } else if p == &raw const _xpc_error_connection_interrupted {
        HelperError::io("XPC connection interrupted")
    } else if p == &raw const _xpc_error_connection_invalid {
        HelperError::io("XPC connection invalid")
    } else {
        HelperError::io("XPC transport error")
    }
}

/// Encodes a [`Request`] (plus optional `archive_fd` for `Prepare`) into an XPC dictionary.
pub fn encode_request(req: &Request, archive_fd: Option<RawFd>) -> Result<XpcObject, HelperError> {
    req.validate()?;
    let dict = new_dict()?;
    let d = dict.as_ptr();
    // SAFETY: `d` is a freshly created `XPC_TYPE_DICTIONARY`.
    unsafe { xpc_dictionary_set_uint64(d, c"protocol_version".as_ptr(), PROTOCOL_VERSION) };
    set_str(d, c"op", req.op_name())?;
    match req {
        Request::Status => {}
        Request::Prepare { version, ed25519 } => {
            let fd = archive_fd.ok_or_else(|| {
                HelperError::invalid_request("prepare request requires archive_fd")
            })?;
            if fd < 0 {
                return Err(HelperError::invalid_request("invalid archive_fd"));
            }
            // SAFETY: `d` is a live dictionary and `fd` is a caller-supplied open descriptor;
            // `xpc_dictionary_set_fd` duplicates it without taking ownership.
            unsafe { xpc_dictionary_set_fd(d, c"archive_fd".as_ptr(), fd) };
            set_str(d, c"version", version)?;
            if let Some(sig) = ed25519 {
                set_str(d, c"ed25519_sig", &sig.signature_b64)?;
                set_str(d, c"ed25519_app", &sig.app)?;
                set_str(d, c"ed25519_artifact", &sig.artifact)?;
                set_str(d, c"ed25519_channel", &sig.channel)?;
                // SAFETY: `d` is a live dictionary.
                unsafe {
                    xpc_dictionary_set_uint64(d, c"ed25519_sequence".as_ptr(), sig.sequence);
                }
                set_str(d, c"ed25519_target_key", &sig.target_key)?;
            }
        }
        Request::Cancel { token }
        | Request::Swap { token }
        | Request::Commit { token }
        | Request::Rollback { token } => {
            // SAFETY: `d` is a live dictionary and `token.as_bytes()` is `TOKEN_LEN` bytes.
            unsafe {
                xpc_dictionary_set_data(
                    d,
                    c"token".as_ptr(),
                    token.as_bytes().as_ptr().cast::<c_void>(),
                    TOKEN_LEN,
                );
            }
        }
        Request::CommitPending { version } => {
            set_str(d, c"version", version)?;
        }
    }
    Ok(dict)
}

/// Strictly decodes and validates an incoming XPC request dictionary.
///
/// # Safety
/// `dict` must be a non-null, live `xpc_object_t` for the duration of this call.
pub unsafe fn decode_request(dict: *mut c_void) -> Result<(Request, Option<OwnedFd>), HelperError> {
    if dict.is_null() {
        return Err(HelperError::invalid_request("null XPC request"));
    }
    // SAFETY: caller guarantees `dict` is a live `xpc_object_t`.
    if unsafe { xpc_get_type(dict) } != &raw const _xpc_type_dictionary {
        return Err(HelperError::invalid_request("XPC request is not a dictionary"));
    }
    // SAFETY: `dict` is a live `XPC_TYPE_DICTIONARY`.
    if unsafe { xpc_dictionary_get_count(dict) } > MAX_DICT_KEYS {
        return Err(HelperError::invalid_request("XPC request has too many keys"));
    }
    let proto = get_req_u64(dict, c"protocol_version")?;
    if proto != PROTOCOL_VERSION {
        return Err(HelperError::new(
            HelperErrorCode::ProtocolMismatch,
            format!("unsupported protocol_version {proto} (expected {PROTOCOL_VERSION})"),
        ));
    }
    let op = get_req_string(dict, c"op", MAX_OP_LEN)?;
    let allowed = allowed_request_keys(&op)
        .ok_or_else(|| HelperError::invalid_request(format!("unknown operation '{op}'")))?;
    check_allowed_keys(dict, allowed)?;

    let (req, fd) = match op.as_str() {
        "status" => (Request::Status, None),
        "prepare" => {
            let _ = get_typed(dict, c"archive_fd", &raw const _xpc_type_fd)?
                .ok_or_else(|| HelperError::invalid_request("missing XPC field 'archive_fd'"))?;
            let version = get_req_string(dict, c"version", MAX_VERSION_LEN)?;
            let sig = get_opt_string(dict, c"ed25519_sig", MAX_SIG_B64_LEN)?;
            let app = get_opt_string(dict, c"ed25519_app", MAX_META_FIELD_LEN)?;
            let artifact = get_opt_string(dict, c"ed25519_artifact", MAX_META_FIELD_LEN)?;
            let channel = get_opt_string(dict, c"ed25519_channel", MAX_META_FIELD_LEN)?;
            let sequence = get_opt_u64(dict, c"ed25519_sequence")?;
            let target_key = get_opt_string(dict, c"ed25519_target_key", MAX_META_FIELD_LEN)?;
            let ed25519 = match (sig, app, artifact, channel, sequence, target_key) {
                (None, None, None, None, None, None) => None,
                (
                    Some(signature_b64),
                    Some(app),
                    Some(artifact),
                    Some(channel),
                    Some(sequence),
                    Some(target_key),
                ) => Some(Ed25519ArchiveSig {
                    app,
                    artifact,
                    channel,
                    sequence,
                    target_key,
                    signature_b64,
                }),
                _ => {
                    return Err(HelperError::invalid_request(
                        "incomplete ed25519 signing tuple in prepare request",
                    ));
                }
            };
            // SAFETY: `dict` is a live dictionary and `archive_fd` has type `XPC_TYPE_FD`.
            let raw_fd = unsafe { xpc_dictionary_dup_fd(dict, c"archive_fd".as_ptr()) };
            if raw_fd < 0 {
                return Err(HelperError::invalid_request(
                    "could not duplicate archive_fd from XPC request",
                ));
            }
            // SAFETY: `raw_fd >= 0` is a freshly duplicated descriptor uniquely owned here.
            let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
            // SAFETY: `raw_fd` is valid and owned by `owned`; prevent leakage across `exec`.
            if unsafe { libc::fcntl(raw_fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
                return Err(HelperError::io("could not set FD_CLOEXEC on archive_fd"));
            }
            (Request::Prepare { version, ed25519 }, Some(owned))
        }
        "cancel" => (Request::Cancel { token: get_req_token(dict, c"token")? }, None),
        "swap" => (Request::Swap { token: get_req_token(dict, c"token")? }, None),
        "commit" => (Request::Commit { token: get_req_token(dict, c"token")? }, None),
        "rollback" => (Request::Rollback { token: get_req_token(dict, c"token")? }, None),
        "commit_pending" => (
            Request::CommitPending {
                version: get_req_string(dict, c"version", MAX_VERSION_LEN)?,
            },
            None,
        ),
        _ => return Err(HelperError::invalid_request("unknown operation")),
    };
    req.validate()?;
    Ok((req, fd))
}

/// Encodes a [`Reply`] into either a reply dictionary for `original` or a standalone dictionary.
///
/// # Safety
/// When `original` is `Some(ptr)`, `ptr` must be a live `XPC_TYPE_DICTIONARY` received from a peer.
pub unsafe fn encode_reply(
    original: Option<*mut c_void>,
    reply: &Reply,
) -> Result<Option<XpcObject>, HelperError> {
    let dict = match original {
        Some(orig) => {
            // SAFETY: caller guarantees `orig` is a live `XPC_TYPE_DICTIONARY`.
            let Some(obj) = (unsafe { XpcObject::from_owned(xpc_dictionary_create_reply(orig)) })
            else {
                return Ok(None);
            };
            obj
        }
        None => new_dict()?,
    };
    let d = dict.as_ptr();
    // SAFETY: `d` is a freshly created `XPC_TYPE_DICTIONARY`.
    unsafe { xpc_dictionary_set_uint64(d, c"protocol_version".as_ptr(), PROTOCOL_VERSION) };
    match reply {
        Reply::Ok => {
            // SAFETY: `d` is a live dictionary.
            unsafe { xpc_dictionary_set_bool(d, c"ok".as_ptr(), true) };
            set_str(d, c"kind", "ok")?;
        }
        Reply::Prepared { token } => {
            // SAFETY: `d` is a live dictionary; `token` is `TOKEN_LEN` bytes.
            unsafe {
                xpc_dictionary_set_bool(d, c"ok".as_ptr(), true);
                xpc_dictionary_set_data(
                    d,
                    c"token".as_ptr(),
                    token.as_bytes().as_ptr().cast::<c_void>(),
                    TOKEN_LEN,
                );
            }
            set_str(d, c"kind", "prepared")?;
        }
        Reply::Status(st) => {
            // SAFETY: `d` is a live dictionary.
            unsafe { xpc_dictionary_set_bool(d, c"ok".as_ptr(), true) };
            set_str(d, c"kind", "status")?;
            set_str(d, c"state", st.state.as_str())?;
            set_str(d, c"installed_version", &st.installed_version)?;
            if let Some(ref pending) = st.pending_version {
                set_str(d, c"pending_version", pending)?;
            }
            set_str(d, c"helper_version", &st.helper_version)?;
        }
        Reply::Error(err) => {
            // SAFETY: `d` is a live dictionary.
            unsafe { xpc_dictionary_set_bool(d, c"ok".as_ptr(), false) };
            set_str(d, c"kind", "error")?;
            set_str(d, c"error_code", err.code.as_str())?;
            set_str(d, c"error_message", &err.message)?;
        }
    }
    Ok(Some(dict))
}

/// Strictly decodes an XPC reply (or `XPC_TYPE_ERROR`) into a [`Reply`].
///
/// # Safety
/// `obj` must be a non-null, live `xpc_object_t` for the duration of this call.
pub unsafe fn decode_reply(obj: *mut c_void) -> Result<Reply, HelperError> {
    if obj.is_null() {
        return Err(HelperError::io("null XPC reply"));
    }
    // SAFETY: caller guarantees `obj` is a live `xpc_object_t`.
    let ty = unsafe { xpc_get_type(obj) };
    if ty == &raw const _xpc_type_error {
        // SAFETY: `obj` has type `XPC_TYPE_ERROR`.
        return Err(unsafe { classify_xpc_error(obj) });
    }
    if ty != &raw const _xpc_type_dictionary {
        return Err(HelperError::invalid_request("XPC reply is not a dictionary"));
    }
    check_allowed_keys(obj, ALLOWED_REPLY_KEYS)?;
    let proto = get_req_u64(obj, c"protocol_version")?;
    if proto != PROTOCOL_VERSION {
        return Err(HelperError::new(
            HelperErrorCode::ProtocolMismatch,
            format!("unsupported reply protocol_version {proto}"),
        ));
    }
    let ok = get_req_bool(obj, c"ok")?;
    let kind = get_req_string(obj, c"kind", MAX_KIND_LEN)?;
    match (ok, kind.as_str()) {
        (true, "ok") => Ok(Reply::Ok),
        (true, "prepared") => Ok(Reply::Prepared {
            token: get_req_token(obj, c"token")?,
        }),
        (true, "status") => {
            let state_raw = get_req_string(obj, c"state", MAX_KIND_LEN)?;
            let state = HelperStateKind::parse(&state_raw)
                .ok_or_else(|| HelperError::invalid_request("unknown helper state in reply"))?;
            Ok(Reply::Status(HelperStatus {
                state,
                installed_version: get_req_string(obj, c"installed_version", MAX_VERSION_LEN)?,
                pending_version: get_opt_string(obj, c"pending_version", MAX_VERSION_LEN)?,
                helper_version: get_req_string(obj, c"helper_version", MAX_VERSION_LEN)?,
            }))
        }
        (false, "error") => {
            let code_raw = get_req_string(obj, c"error_code", MAX_CODE_LEN)?;
            let code = HelperErrorCode::parse(&code_raw)
                .ok_or_else(|| HelperError::invalid_request("unknown error_code in reply"))?;
            let msg = get_req_string(obj, c"error_message", MAX_ERROR_LEN)?;
            Ok(Reply::Error(HelperError::new(code, msg)))
        }
        _ => Err(HelperError::invalid_request("inconsistent ok/kind in XPC reply")),
    }
}
