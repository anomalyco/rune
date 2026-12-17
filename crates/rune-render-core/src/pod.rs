//! Compile-time field-verified `bytemuck::Pod` and `bytemuck::Zeroable` helper macro.

#[macro_export]
#[doc(hidden)]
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

#[doc(hidden)]
pub use crate::impl_pod_zeroable;
