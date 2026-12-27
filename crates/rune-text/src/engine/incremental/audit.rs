//! Fail-closed static face audit for arbitrary `rune-font` windowed shaping (`#8115`).
//!
//! A face is safe for arbitrary `rune-font` sub-window shaping only when it parses cleanly, contains
//! no AAT state-machine tables (`morx`, `mort`, `kerx`, or state-machine/cross-stream `kern`), and has no
//! contextual or cursive `GSUB`/`GPOS` lookup that could reach across an arbitrarily long span of
//! unchanged glyphs without tripping the 4-cluster guard collar.

#![forbid(unsafe_code)]

use rune_font::audit::{Gpos, Gsub, PositionSubtables, SubstitutionSubtables};
use rune_font::{FontRef, Tag};

/// Cached per-face audit entry stored in `IncrementalEditCache::verified_default_faces`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedFace {
    pub(crate) blob_id: u64,
    pub(crate) face_index: u32,
    /// `true` when the face contains NO AAT state-machine tables and NO contextual/cursive
    /// `GSUB`/`GPOS` lookups, so arbitrary `rune-font` sub-window shaping is sound.
    /// `false` when the face is contextual and may only use windowed shaping if `AsciiShapeTable`
    /// certifies BOTH the full previous text and the edited text/window as clean ASCII.
    pub(crate) window_safe: bool,
}

/// Audits `(blob_data, face_index)` fail-closed via `rune_font::FontRef`.
pub(crate) fn face_is_window_safe(blob_data: &[u8], face_index: u32) -> bool {
    if crate::fonts::WEB_PLATFORM_TEXT {
        return false;
    }
    let Ok(font) = FontRef::from_index(blob_data, face_index) else {
        return false;
    };
    if font.table_record(Tag::new(*b"morx")).is_some()
        || font.table_record(Tag::new(*b"mort")).is_some()
        || font.table_record(Tag::new(*b"kerx")).is_some()
    {
        return false;
    }
    match font.kern() {
        Ok(Some(kern)) => {
            for sub in kern.subtables() {
                let Ok(sub) = sub else {
                    return false;
                };
                if sub.is_state_machine() || sub.is_cross_stream() {
                    return false;
                }
            }
        }
        Ok(None) => {}
        Err(_) => return false,
    }
    match Gsub::from_font(&font) {
        Ok(Some(gsub)) => {
            let Ok(ll) = gsub.lookup_list() else {
                return false;
            };
            for lookup in ll.iter() {
                let Ok(lookup) = lookup else {
                    return false;
                };
                let Ok(subtables) = lookup.subtables() else {
                    return false;
                };
                if matches!(
                    subtables,
                    SubstitutionSubtables::Contextual(_)
                        | SubstitutionSubtables::ChainContextual(_)
                        | SubstitutionSubtables::Reverse(_)
                ) {
                    return false;
                }
            }
        }
        Ok(None) => {}
        Err(_) => return false,
    }
    match Gpos::from_font(&font) {
        Ok(Some(gpos)) => {
            let Ok(ll) = gpos.lookup_list() else {
                return false;
            };
            for lookup in ll.iter() {
                let Ok(lookup) = lookup else {
                    return false;
                };
                let Ok(subtables) = lookup.subtables() else {
                    return false;
                };
                if matches!(
                    subtables,
                    PositionSubtables::Cursive(_)
                        | PositionSubtables::Contextual(_)
                        | PositionSubtables::ChainContextual(_)
                ) {
                    return false;
                }
            }
        }
        Ok(None) => {}
        Err(_) => return false,
    }
    true
}