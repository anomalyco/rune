//! Win32 FFI bindings derived from `windows-sys` 0.61.2 (MIT).
//! Copyright (c) Microsoft Corporation. See `crates/rune-win32/LICENSE-MIT`.

#[path = "devices/mod.rs"]
pub mod Devices;
#[path = "foundation.rs"]
pub mod Foundation;
#[path = "globalization.rs"]
pub mod Globalization;
#[path = "graphics/mod.rs"]
pub mod Graphics;
#[path = "media/mod.rs"]
pub mod Media;
#[path = "networking/mod.rs"]
pub mod Networking;
#[path = "network_management/mod.rs"]
pub mod NetworkManagement;
#[path = "security/mod.rs"]
pub mod Security;
#[path = "storage/mod.rs"]
pub mod Storage;
#[path = "system/mod.rs"]
pub mod System;
#[path = "ui/mod.rs"]
pub mod UI;
