- **Android's IME and accessibility native entry points survive a panic instead of aborting the
  app.** The remaining 21 `RuneView` native methods — the `InputConnection` edit and query calls
  (`commitText`, the composing-text and selection setters, `deleteSurroundingText` in characters
  and code points, the before/after/selected/window-text getters, `getSelection`,
  `performEditorAction`, key down and key up) and the TalkBack methods (`createNodeInfo`,
  `findFocus`, `performAction`, `hover`, `wake` and `nodeFlags`) — now run their bodies inside
  `catch_unwind` like the host, document-pick, clipboard and selection bridges already did. A
  panic from the app, the runtime or its `RefCell`s is logged and the handler answers with its
  own fallback (null string, `JNI_FALSE`, zero or a no-op), where before it reached
  `panic_cannot_unwind` and killed the process. Every `RegisterNatives` signature is unchanged.
