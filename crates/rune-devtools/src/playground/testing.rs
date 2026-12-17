//! Stage state access for [`Runtime::playground_state`](crate::Runtime::playground_state).

use super::*;

impl<S: 'static> Live<S> {
    /// The open stage's own state: a scene's, or a story's.
    #[doc(hidden)] pub fn stage_state(&self) -> Option<&dyn Any> {
        if !self.core.open { return None; }
        if let Some(scene) = self.scene() { return Some(&scene.state); }
        self.core.own().map(|(own, stage)| own.state_ref(stage))
    }
}
