//! ICCCM `SelectionRequest` serving for a live XDND drag-out session: the `TARGETS` list, the
//! `TIMESTAMP`, direct payloads, and bounded `INCR` transfers fed one chunk per deleted property.

use super::{
    Effect, IncrTransfer, MAX_CONCURRENT_INCR, State, X11_ATOM_TYPE, X11_INTEGER_TYPE, XdndAtoms, session_data_mut,
};

/// Answers one `SelectionRequest` against the drag's `XdndSelection` (refusing it when no drag
/// is live, the selection differs, or the target is not offered) and returns the ordered effects.
#[doc(hidden)] pub fn serve_request(
    state: &mut State,
    atoms: &XdndAtoms,
    requestor: u32,
    selection: u32,
    target_atom: u32,
    property: u32,
    time: u32,
) -> Vec<Effect> {
    let mut out = Vec::new();
    let Some(data) = session_data_mut(state) else {
        out.push(Effect::RefuseSelection { requestor, selection, target_atom, time });
        out.push(Effect::Flush);
        return out;
    };
    if selection != atoms.selection {
        out.push(Effect::RefuseSelection { requestor, selection, target_atom, time });
        out.push(Effect::Flush);
        return out;
    }
    // ICCCM 2.2: obsolete requestors may pass property == None; use target atom instead.
    let dest_prop = if property == 0 { target_atom } else { property };
    if target_atom == atoms.targets {
        let mut list = Vec::with_capacity(data.offers.len() + 2);
        list.push(atoms.targets);
        list.push(atoms.timestamp);
        for (atom, _) in &data.offers {
            if !list.contains(atom) {
                list.push(*atom);
            }
        }
        let mut bytes = Vec::with_capacity(list.len() * 4);
        for atom in list {
            bytes.extend_from_slice(&atom.to_ne_bytes());
        }
        out.push(Effect::ReplySelectionDirect {
            requestor,
            selection,
            target_atom,
            property: dest_prop,
            time,
            format: 32,
            data_type: X11_ATOM_TYPE,
            bytes,
        });
        out.push(Effect::Flush);
        return out;
    }
    if target_atom == atoms.timestamp {
        out.push(Effect::ReplySelectionDirect {
            requestor,
            selection,
            target_atom,
            property: dest_prop,
            time,
            format: 32,
            data_type: X11_INTEGER_TYPE,
            bytes: data.timestamp.to_ne_bytes().to_vec(),
        });
        out.push(Effect::Flush);
        return out;
    }
    let Some((_, payload)) = data.offers.iter().find(|(a, _)| *a == target_atom) else {
        out.push(Effect::RefuseSelection { requestor, selection, target_atom, time });
        out.push(Effect::Flush);
        return out;
    };
    if payload.len() <= data.max_direct_bytes {
        out.push(Effect::ReplySelectionDirect {
            requestor,
            selection,
            target_atom,
            property: dest_prop,
            time,
            format: 8,
            data_type: target_atom,
            bytes: payload.to_vec(),
        });
    } else if data.incr.len() < MAX_CONCURRENT_INCR {
        let total_len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        let chunk_size = data.max_direct_bytes;
        data.incr.retain(|t| !(t.requestor == requestor && t.property == dest_prop));
        data.incr.push(IncrTransfer {
            requestor,
            property: dest_prop,
            target_atom,
            payload: payload.clone(),
            offset: 0,
            chunk_size,
        });
        out.push(Effect::StartSelectionIncr {
            requestor,
            selection,
            target_atom,
            property: dest_prop,
            time,
            total_len,
        });
    } else {
        out.push(Effect::RefuseSelection { requestor, selection, target_atom, time });
    }
    out.push(Effect::Flush);
    out
}

/// Writes the next `INCR` chunk (or the empty terminating chunk) after `requestor` deleted
/// `property`, and returns the ordered effects.
#[doc(hidden)] pub fn serve_incr_chunk(state: &mut State, window: u32, property: u32) -> Vec<Effect> {
    let mut out = Vec::new();
    let Some(data) = session_data_mut(state) else { return out };
    let Some(pos) = data.incr.iter().position(|t| t.requestor == window && t.property == property) else {
        return out;
    };
    let done = {
        let xfer = &mut data.incr[pos];
        if xfer.offset < xfer.payload.len() {
            let end = (xfer.offset + xfer.chunk_size).min(xfer.payload.len());
            let chunk = xfer.payload[xfer.offset..end].to_vec();
            xfer.offset = end;
            out.push(Effect::WriteIncrChunk {
                requestor: xfer.requestor,
                property: xfer.property,
                target_atom: xfer.target_atom,
                bytes: chunk,
            });
            false
        } else {
            out.push(Effect::WriteIncrChunk {
                requestor: xfer.requestor,
                property: xfer.property,
                target_atom: xfer.target_atom,
                bytes: Vec::new(),
            });
            true
        }
    };
    if done {
        data.incr.remove(pos);
    }
    out.push(Effect::Flush);
    out
}
