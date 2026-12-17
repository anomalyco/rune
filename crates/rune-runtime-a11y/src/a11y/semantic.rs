//! Monotonic accessibility tree revisions (`SemanticRevision`) and runtime-side action fencing
//! (`SemanticActionFence`, `SemanticActionRejection`, `QueuedActionFence`).

#[doc(hidden)]
pub use crate::runtime::semantic::hooks::{
    QueuedActionFence, SemanticActionFence, SemanticActionRejection, SemanticRevision,
};
