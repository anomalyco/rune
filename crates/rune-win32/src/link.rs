//! Internal `raw-dylib` import macro derived from `windows-link` 0.2.1 (MIT).
//! Copyright (c) Microsoft Corporation. See `crates/rune-win32/LICENSE-MIT`.

#[cfg(target_arch = "x86")]
macro_rules! import {
    ($library:literal $abi:literal { $($body:tt)* }) => {
        #[link(
            name = $library,
            kind = "raw-dylib",
            modifiers = "+verbatim",
            import_name_type = "undecorated"
        )]
        unsafe extern $abi {
            $($body)*
        }
    };
}

#[cfg(not(target_arch = "x86"))]
macro_rules! import {
    ($library:literal $abi:literal { $($body:tt)* }) => {
        #[link(name = $library, kind = "raw-dylib", modifiers = "+verbatim")]
        unsafe extern $abi {
            $($body)*
        }
    };
}

pub(crate) use import as link;
