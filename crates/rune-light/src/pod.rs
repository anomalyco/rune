//! Isolated field-verified `bytemuck::Pod` and `bytemuck::Zeroable` impls for `rune-light`'s
//! public GPU ABI structs (`Prim`, `Light`, `Glass`, `GlassLight`).
//!
//! Kept in this dedicated module so every other hand-written module in `rune-light` retains
//! `#![forbid(unsafe_code)]` while downstream callers keep zero-copy `cast_slice` / `bytes_of`
//! / `zeroed()` compatibility without `bytemuck_derive`.

use crate::glass::{Glass, GlassLight};
use crate::prim::{Light, Prim};

macro_rules! impl_pod_zeroable {
    ($name:ident { $($field:ident : $ty:ty),+ $(,)? }) => {
        const _: () = {
            const fn assert_pod<T: bytemuck::Pod>() {}
            $(assert_pod::<$ty>();)+
            const fn _check_fields(v: &$name) {
                let $name { $($field),+ } = v;
                $(let _: &$ty = $field;)+
            }
            let _ = _check_fields;
            assert!(
                core::mem::size_of::<$name>() == 0 $(+ core::mem::size_of::<$ty>())+
            );
        };
        // SAFETY: `#[repr(C)]` struct whose fields are exhaustively matched with exact types above,
        // every field implements `bytemuck::Pod` (hence `Zeroable`), and `size_of` equals the sum
        // of field sizes so there are zero implicit padding bytes.
        #[allow(unsafe_code)]
        unsafe impl bytemuck::Zeroable for $name {}
        // SAFETY: Every bit pattern is valid for every `Pod` field and zero padding bytes exist.
        #[allow(unsafe_code)]
        unsafe impl bytemuck::Pod for $name {}
    };
}

impl_pod_zeroable!(Prim {
    rect: [f32; 4], radii: [f32; 4], z: [f32; 4], mat: [f32; 4], emit: [f32; 4], albedo: [f32; 4],
});
impl_pod_zeroable!(Light { pos: [f32; 4], color: [f32; 4], axis: [f32; 4], extra: [f32; 4] });
impl_pod_zeroable!(Glass {
    a: [f32; 4], b: [f32; 4], r: [f32; 4], p0: [f32; 4], p1: [f32; 4], tint: [f32; 4],
});
impl_pod_zeroable!(GlassLight { pos: [f32; 4], color: [f32; 4] });
