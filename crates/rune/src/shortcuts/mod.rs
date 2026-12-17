//! Compatibility shim re-exporting [`rune_shell::shortcuts`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::shortcuts::*;
#[cfg(test)]
#[allow(unused_imports)]
use service::{Hub, ShortcutHandler, ShortcutsCoreExt};
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::Arc;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
#[cfg(test)]
#[path = "."]
mod double_tap_tests_wrap {
    #[allow(unused_imports)] use rune_el::shortcuts::double_tap::*;
    #[allow(unused_imports)] use rune_el::shortcuts::double_tap::Effect;
    #[allow(unused_imports)] use std::time::Duration;
    #[allow(unused_imports)] use crate::{ShortcutError, ShortcutId, ShortcutModifier, ShortcutPhase, DoublePress, KeyPlatform, KeySide, Modifier, PhysicalKeyCode, DEFAULT_DOUBLE_PRESS_INTERVAL};
    #[allow(unused_imports)] use std::rc::Rc;
    mod double_tap_tests;
}
#[cfg(test)]
#[path = "."]
mod hold_tests_wrap {
    #[allow(unused_imports)] use rune_el::shortcuts::hold::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    mod hold_tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod service {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::shortcuts::service::*;
    #[allow(unused_imports)]
    use super::{NativeBackend, ShortcutError, Sink};
    #[allow(unused_imports)]
    use super::{Backend, Shortcut, ShortcutId, ShortcutPhase, Trigger};
    #[allow(unused_imports)]
    use crate::{Tx, app::Shared};
    #[allow(unused_imports)]
    use crate::app::shell_hooks::{ErasedShellCore, QueueStateUpdate, ShortcutsGuard, ShortcutsGuardHost, ShortcutsReceiving};
    #[allow(unused_imports)]
    use crate::runtime::Waker;
    #[allow(unused_imports)]
    use delivery::{Delivery, sink};
    #[allow(unused_imports)]
    use engine::Engine;
    #[allow(unused_imports)]
    use engine::NATIVE;
    #[allow(unused_imports)]
    use machine::{AttachEffect, AttachEvent, Attachment, Bindings, step_attachment};
    #[allow(unused_imports)]
    use machine::{BindEffect, BindEvent, step_bindings};
    #[allow(unused_imports)]
    use std::{collections::HashMap, rc::Rc, sync::{Arc, Mutex, PoisonError, Weak, atomic::{AtomicU64, Ordering}}};
    #[cfg(all(test, not(target_os = "linux")))]
    #[allow(unused_imports)]
    use std::sync::atomic::AtomicBool;
    #[allow(unused_imports)]
    use std::sync::atomic::AtomicU32;
    #[cfg(not(target_os = "linux"))]
    #[allow(unused_imports)]
    use std::cell::RefCell;
    #[cfg(any(test, not(target_os = "linux")))]
    #[allow(unused_imports)]
    use std::sync::mpsc;
    #[cfg(test)]
    #[path = "service/lifecycle_tests.rs"]
    mod lifecycle_tests;
    #[cfg(test)]
    #[path = "service/machine_tests.rs"]
    mod machine_tests;
    #[cfg(test)]
    #[path = "service/routing_tests.rs"]
    mod routing_tests;
    #[cfg(test)]
    #[path = "service/host_handler_tests.rs"]
    mod host_handler_tests;
    #[cfg(test)]
    #[path = "service/generation_tests.rs"]
    mod generation_tests;
    #[cfg(test)]
    #[path = "service/closed_wake_tests.rs"]
    mod closed_wake_tests;
    #[cfg(test)]
    #[cfg(all(test, target_os = "linux"))]
    #[path = "service/teardown_tests.rs"]
    mod teardown_tests;
    #[cfg(test)]
    #[path = "service/tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(all(feature = "desktop-shell", any(all(target_os = "linux", feature = "dbus"), test)))]
#[doc(hidden)]
#[path = "."]
pub mod wayland_session {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_shell::shortcuts::wayland_session::*;
    #[allow(unused_imports)]
    use super::{ShortcutError, ShortcutId};
    #[allow(unused_imports)]
    use crate::machine::{Attempt, Effects, Seq};
    #[allow(unused_imports)]
    use std::{collections::{HashSet, VecDeque}, mem};
    #[cfg(test)]
    #[path = "wayland_session_tests.rs"]
    mod tests;
}
