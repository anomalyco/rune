//! Validation and C-ABI packing of outgoing Wayland request arguments.
//!
//! Ensures every marshaled call matches its static [`MessageDesc`] arity, variant tags,
//! nullability, and object interfaces before passing raw pointers into `libwayland-client`.

use core::ptr;

use super::ffi::{WlArgument, WlArray};
use super::types::{ArgType, InvalidId, MessageDesc, SendArg, same_interface};

/// Maximum number of wire arguments supported on the stack per outgoing request.
pub(crate) const MAX_SEND_ARGS: usize = 16;
/// Maximum number of `wl_array` arguments supported on the stack per outgoing request.
pub(crate) const MAX_SEND_ARRAYS: usize = 8;

/// Validates `args` against `desc` and writes packed C [`WlArgument`] entries into `c_args`.
///
/// Any `SendArg::Array` slice header is stored in `c_arrays`, which must stay pinned on the
/// caller's stack until the `libwayland-client` marshal call returns.
pub(crate) fn pack_and_validate_args(
    desc: &'static MessageDesc,
    args: &[SendArg<'_>],
    c_args: &mut [WlArgument; MAX_SEND_ARGS],
    c_arrays: &mut [WlArray; MAX_SEND_ARRAYS],
) -> Result<(), InvalidId> {
    if args.len() > MAX_SEND_ARGS {
        return Err(InvalidId);
    }
    let mut arg_idx = 0usize;
    let mut array_idx = 0usize;
    let mut obj_ifaces = desc.arg_interfaces.iter().copied();

    for expected in desc.signature {
        let Some(arg) = args.get(arg_idx) else {
            return Err(InvalidId);
        };
        match (expected, arg) {
            (ArgType::Int, SendArg::Int(v)) => {
                c_args[arg_idx] = WlArgument { i: *v };
                arg_idx += 1;
            }
            (ArgType::Uint, SendArg::Uint(v)) => {
                c_args[arg_idx] = WlArgument { u: *v };
                arg_idx += 1;
            }
            (ArgType::Fixed, SendArg::Fixed(v)) => {
                c_args[arg_idx] = WlArgument { f: *v };
                arg_idx += 1;
            }
            (ArgType::Fd, SendArg::Fd(fd)) => {
                c_args[arg_idx] = WlArgument { h: *fd };
                arg_idx += 1;
            }
            (ArgType::Str(_), SendArg::Str(Some(cs))) => {
                c_args[arg_idx] = WlArgument { s: cs.as_ptr() };
                arg_idx += 1;
            }
            (ArgType::Str(true), SendArg::Str(None)) => {
                c_args[arg_idx] = WlArgument { s: ptr::null() };
                arg_idx += 1;
            }
            (ArgType::Array(_), SendArg::Array(bytes)) => {
                if array_idx >= MAX_SEND_ARRAYS {
                    return Err(InvalidId);
                }
                c_arrays[array_idx] = WlArray {
                    size: bytes.len(),
                    alloc: bytes.len(),
                    data: bytes.as_ptr().cast_mut().cast(),
                };
                c_args[arg_idx] = WlArgument {
                    a: ptr::addr_of!(c_arrays[array_idx]),
                };
                array_idx += 1;
                arg_idx += 1;
            }
            (ArgType::Object(_), SendArg::Object(Some(obj))) => {
                let Some(expected_iface) = obj_ifaces.next() else {
                    return Err(InvalidId);
                };
                if !obj.is_alive() || !same_interface(expected_iface, obj.interface) {
                    return Err(InvalidId);
                }
                c_args[arg_idx] = WlArgument { o: obj.ptr.cast() };
                arg_idx += 1;
            }
            (ArgType::Object(true), SendArg::Object(None)) => {
                if obj_ifaces.next().is_none() {
                    return Err(InvalidId);
                }
                c_args[arg_idx] = WlArgument { o: ptr::null_mut() };
                arg_idx += 1;
            }
            (ArgType::NewId, SendArg::NewId) if desc.child_interface.is_some() => {
                c_args[arg_idx] = WlArgument { n: 0 };
                arg_idx += 1;
            }
            // Untyped `new_id` (e.g. `wl_registry.bind`) expands on the wire to `s, u, n`.
            (ArgType::NewId, SendArg::Str(Some(iface_name))) if desc.child_interface.is_none() => {
                let (Some(SendArg::Uint(ver)), Some(SendArg::NewId)) =
                    (args.get(arg_idx + 1), args.get(arg_idx + 2))
                else {
                    return Err(InvalidId);
                };
                c_args[arg_idx] = WlArgument {
                    s: iface_name.as_ptr(),
                };
                c_args[arg_idx + 1] = WlArgument { u: *ver };
                c_args[arg_idx + 2] = WlArgument { n: 0 };
                arg_idx += 3;
            }
            _ => return Err(InvalidId),
        }
    }

    if arg_idx != args.len() {
        return Err(InvalidId);
    }
    Ok(())
}