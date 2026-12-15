//! `vertex_attr_array!` macro matching `wgpu::vertex_attr_array!` offset computation.

/// Helper used by both the `not(wgpu_backend)` `vertex_attr_array!` macro and parity tests.
#[doc(hidden)]
#[macro_export]
macro_rules! __rune_gpu_types_vertex_attr_array {
    ($($location:expr => $format:ident),* $(,)?) => {
        $crate::__rune_gpu_types_vertex_attr_array_helper!([] ; 0u64; $($location => $format ,)*)
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __rune_gpu_types_vertex_attr_array_helper {
    ([$($t:expr,)*] ; $off:expr ;) => { [$($t,)*] };
    ([$($t:expr,)*] ; $off:expr ; $location:expr => $format:ident, $($ll:expr => $ii:ident ,)*) => {
        $crate::__rune_gpu_types_vertex_attr_array_helper!(
            [$($t,)*
            $crate::types::VertexAttribute {
                format: $crate::types::VertexFormat::$format,
                offset: $off,
                shader_location: $location,
            },];
            $off + $crate::types::VertexFormat::$format.size();
            $($ll => $ii ,)*
        )
    };
}

/// Produces a `[VertexAttribute; N]` array with tightly packed sequential offsets.
#[cfg(not(wgpu_backend))]
#[macro_export]
macro_rules! vertex_attr_array {
    ($($location:expr => $format:ident),* $(,)?) => {
        $crate::__rune_gpu_types_vertex_attr_array!($($location => $format),*)
    };
}
