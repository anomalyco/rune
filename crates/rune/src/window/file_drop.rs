//! A file drag from another app: what the host gathers between passes.

use std::path::PathBuf;
use std::time::Duration;

/// A file drag from another app over the window. winit reports one event per file; the host
/// gathers them and hands the runtime one drag and one drop (`Host::flush_files`).
#[derive(Default)]
pub(crate) struct FileDrop {
    /// What winit reported since the last pass, in order.
    pub(crate) steps: Vec<FileStep>,
    /// Samples the pointer while the drag is over the window, and where it last was.
    pub(crate) pointer: Option<crate::input::drop_pointer::DropPointer>,
    pub(crate) at: Option<(f32, f32)>,
}

/// One step of a file drag over a window. Native drop targets (AppKit, Win32 OLE, Wayland
/// `wl_data_device`) supply the pointer's place in window points (`Some(at)`); winit's fallback
/// events (`HoveredFile`, `DroppedFile`) omit it (`None`), so the host samples the pointer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum FileStep {
    Enter(Vec<PathBuf>, Option<(f32, f32)>),
    #[cfg_attr(not(any(test, target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    EnterWith {
        paths: Vec<PathBuf>,
        at: (f32, f32),
        mods: crate::Mods,
        allowed: crate::DragOperations,
        operation: Option<crate::DragOperation>,
    },
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    Move((f32, f32)),
    #[cfg_attr(not(any(test, target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    MoveWith {
        at: (f32, f32),
        mods: crate::Mods,
        allowed: crate::DragOperations,
        operation: Option<crate::DragOperation>,
    },
    Drop(Vec<PathBuf>, Option<(f32, f32)>),
    #[cfg_attr(not(any(test, target_os = "macos", target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    EnterTextWith {
        at: (f32, f32),
        mods: crate::Mods,
        allowed: crate::DragOperations,
        operation: Option<crate::DragOperation>,
    },
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    EnterFilesAndTextWith {
        paths: Vec<PathBuf>,
        at: (f32, f32),
        mods: crate::Mods,
        allowed: crate::DragOperations,
        operation: Option<crate::DragOperation>,
    },
    #[cfg_attr(not(any(test, target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    DropWith {
        paths: Vec<PathBuf>,
        at: (f32, f32),
        mods: crate::Mods,
        allowed: crate::DragOperations,
        operation: Option<crate::DragOperation>,
    },
    #[cfg_attr(not(any(test, target_os = "macos", target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    DropTextWith {
        text: String,
        at: (f32, f32),
        mods: crate::Mods,
        allowed: crate::DragOperations,
        operation: Option<crate::DragOperation>,
    },
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    DropFilesAndTextWith {
        paths: Vec<PathBuf>,
        text: String,
        at: (f32, f32),
        mods: crate::Mods,
        allowed: crate::DragOperations,
        operation: Option<crate::DragOperation>,
    },
    Leave,
}

impl FileDrop {
    /// One file of a drag that entered (`drop` false) or dropped: the run of files it belongs
    /// to grows, or a new run starts.
    pub(crate) fn file(&mut self, path: PathBuf, drop: bool) {
        match self.steps.last_mut() {
            Some(FileStep::Enter(files, None)) if !drop => files.push(path),
            Some(FileStep::Drop(files, None)) if drop => files.push(path),
            _ => self.steps.push(if drop { FileStep::Drop(vec![path], None) } else { FileStep::Enter(vec![path], None) }),
        }
    }

    /// Feeds gathered live file drag/drop steps into `rt` inside a live arrival-time scope so
    /// drop handlers see `Tx::input_time()` and `last_input()` updates. Returns whether any step
    /// queued work for the next frame.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn dispatch_steps(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        steps: Vec<FileStep>,
        mut enter_at: impl FnMut(&mut Self) -> Option<(f32, f32)>,
        mut drop_at: impl FnMut(&mut Self) -> Option<(f32, f32)>,
    ) -> bool {
        if steps.is_empty() { return false; }
        let _input = crate::input::time::arrived_now();
        let zoom = rt.zoom();
        let view_at = |(x, y): (f32, f32)| (x / zoom, y / zoom);
        let mut queued = false;
        for step in steps {
            queued |= match step {
                FileStep::Enter(paths, Some(p)) => { rt.drag_files(paths, Some(view_at(p))); true }
                FileStep::Enter(paths, None) => {
                    let at = enter_at(self).or_else(|| rt.pointer());
                    rt.drag_files(paths, at);
                    true
                }
                FileStep::EnterWith { paths, at, mods, allowed, operation } => {
                    rt.drag_files_with_selected(paths, Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::Move(p) => rt.drag_files_to(Some(view_at(p))),
                FileStep::MoveWith { at, mods, allowed, operation } => {
                    rt.drag_files_to_with_selected(Some(view_at(at)), mods, allowed, operation)
                }
                FileStep::Drop(paths, Some(p)) => {
                    crate::marks::first_input("drop");
                    rt.drop_files(paths, Some(view_at(p)));
                    true
                }
                FileStep::Drop(paths, None) => {
                    crate::marks::first_input("drop");
                    let at = drop_at(self).or_else(|| rt.pointer());
                    rt.drop_files(paths, at);
                    true
                }
                FileStep::EnterTextWith { at, mods, allowed, operation } => {
                    rt.drag_text_with_selected(Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::EnterFilesAndTextWith { paths, at, mods, allowed, operation } => {
                    rt.drag_files_and_text_with_selected(paths, Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::DropWith { paths, at, mods, allowed, operation } => {
                    crate::marks::first_input("drop");
                    rt.drop_files_with(paths, Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::DropTextWith { text, at, mods, allowed, operation } => {
                    crate::marks::first_input("drop");
                    rt.drop_text_with(text, Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::DropFilesAndTextWith { paths, text, at, mods, allowed, operation } => {
                    crate::marks::first_input("drop");
                    rt.drop_files_and_text_with(paths, text, Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::Leave => {
                    self.pointer = None;
                    self.at = None;
                    rt.drag_files_leave();
                    true
                }
            };
        }
        queued
    }
}

/// How often a file drag's position is sampled while it's over the window.
pub(crate) const DROP_SAMPLE: Duration = Duration::from_millis(16);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_winit_files_coalesce_per_phase() {
        let mut drop = FileDrop::default();
        drop.file("a.txt".into(), false);
        drop.file("b.txt".into(), false);
        drop.file("a.txt".into(), true);
        drop.file("b.txt".into(), true);
        drop.steps.push(FileStep::Leave);
        assert_eq!(drop.steps, [
            FileStep::Enter(vec!["a.txt".into(), "b.txt".into()], None),
            FileStep::Drop(vec!["a.txt".into(), "b.txt".into()], None),
            FileStep::Leave,
        ]);
    }

    #[test]
    fn dispatch_steps_stamps_input_time_for_live_file_drag_and_drop() {
        use crate::{Cx, El, Env, Runtime, Tx, el};
        use crate::time::Instant;

        #[derive(Default)]
        struct DropSeen {
            hovers: Vec<(bool, Option<Instant>)>,
            moves: Vec<Option<Instant>>,
            drops: Vec<Option<Instant>>,
        }

        fn view(_: &DropSeen, _: &mut Cx<DropSeen>) -> El {
            el().key("zone")
                .size(100.0, 100.0)
                .on_drop_hover(|s: &mut DropSeen, on, tx: &mut Tx| s.hovers.push((on, tx.input_time())))
                .on_drop_move(|s: &mut DropSeen, _, tx: &mut Tx| s.moves.push(tx.input_time()))
                .on_drop_files(|s: &mut DropSeen, _, tx: &mut Tx| s.drops.push(tx.input_time()))
        }

        let mut rt = Runtime::new(DropSeen::default(), view, (100.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);

        let mut drop = FileDrop::default();
        assert!(drop.dispatch_steps(
            rt.core_mut(),
            vec![
                FileStep::Enter(vec!["a.txt".into()], Some((20.0, 20.0))),
                FileStep::Move((30.0, 30.0)),
            ],
            |_| None,
            |_| None,
        ));
        assert_eq!(crate::input::time::current(), None, "dispatch_steps must restore scope");
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.hovers.len(), 1);
        assert!(rt.state.hovers[0].0 && rt.state.hovers[0].1.is_some(), "enter must stamp input_time");
        assert!(!rt.state.moves.is_empty(), "on_drop_move must run");
        assert!(rt.state.moves.iter().all(Option::is_some), "move must stamp input_time");

        assert!(drop.dispatch_steps(
            rt.core_mut(),
            vec![FileStep::Drop(vec!["a.txt".into()], Some((30.0, 30.0)))],
            |_| None,
            |_| None,
        ));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.drops.len(), 1);
        assert!(rt.state.drops[0].is_some(), "drop must stamp input_time");
        assert!(crate::input::time::last_input().is_some(), "live file drop records last_input");

        // Enter then leave also stamps the leave handler.
        assert!(drop.dispatch_steps(
            rt.core_mut(),
            vec![FileStep::Enter(vec!["b.txt".into()], None)],
            |_| Some((20.0, 20.0)),
            |_| None,
        ));
        rt.frame(1.0 / 60.0);
        assert!(drop.dispatch_steps(
            rt.core_mut(),
            vec![FileStep::Leave],
            |_| None,
            |_| None,
        ));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.hovers.last().is_some_and(|&(on, at)| !on && at.is_some()), "leave must stamp input_time");
    }

    #[test]
    fn multi_path_winit_drop_delivers_existing_and_unresolvable_paths_together() {
        use crate::{Cx, El, Env, Runtime, el};

        #[derive(Default)]
        struct Seen {
            hovers: Vec<bool>,
            dropped: Vec<Vec<PathBuf>>,
        }

        fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
            el().key("zone")
                .size(100.0, 100.0)
                .on_drop_hover(|s: &mut Seen, over, _| s.hovers.push(over))
                .on_drop_files(|s: &mut Seen, files, _| s.dropped.push(files.to_vec()))
        }

        let dir = std::env::temp_dir().join(format!(
            "rune-file-drop-unresolved-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        let existing = dir.join("a.txt");
        std::fs::write(&existing, b"a").expect("write existing file");
        let missing = dir.join("missing.txt");

        let mut rt = Runtime::new(Seen::default(), view, (100.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);

        let mut drop = FileDrop::default();
        drop.file(existing.clone(), false);
        drop.file(missing.clone(), false);
        let enter_steps = std::mem::take(&mut drop.steps);
        assert!(drop.dispatch_steps(rt.core_mut(), enter_steps, |_| Some((20.0, 20.0)), |_| None));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.hovers, vec![true]);

        drop.file(existing.clone(), true);
        drop.file(missing.clone(), true);
        let drop_steps = std::mem::take(&mut drop.steps);
        assert!(drop.dispatch_steps(rt.core_mut(), drop_steps, |_| None, |_| Some((20.0, 20.0))));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.hovers, vec![true, false]);
        assert_eq!(rt.state.dropped, vec![vec![existing, missing]]);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn vendored_winit_x11_dnd_preserves_unresolvable_paths_and_rejects_empty_finish() {
        let dnd_rs = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../vendor/winit/src/platform_impl/linux/x11/dnd.rs"
        ))
        .expect("read vendor/winit X11 dnd.rs");
        assert!(
            !dnd_rs.contains(".canonicalize()?"),
            "X11 Dnd::parse_data must not abort the batch on an unresolvable path"
        );
        assert!(
            dnd_rs.contains(".canonicalize()")
                && dnd_rs.contains(".unwrap_or_else(|_| PathBuf::from(path_str.as_ref()))"),
            "X11 Dnd::parse_data must fall back to the decoded path when canonicalize fails"
        );
        assert!(
            dnd_rs.contains("pub fn finish_state(")
                && dnd_rs.contains("Some(Ok(paths)) if !paths.is_empty() => DndState::Accepted"),
            "X11 Dnd::finish_state must accept only when at least one path was parsed"
        );
        assert!(
            dnd_rs.contains("pub fn status_state("),
            "X11 Dnd::status_state must reflect parsed result availability"
        );

        let ep_rs = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../vendor/winit/src/platform_impl/linux/x11/event_processor.rs"
        ))
        .expect("read vendor/winit X11 event_processor.rs");
        let drop_start = ep_rs
            .find("if xev.message_type == atoms[XdndDrop] as c_ulong {")
            .expect("XdndDrop handler in vendor/winit X11 event_processor.rs");
        let drop_end = ep_rs[drop_start..]
            .find("if xev.message_type == atoms[XdndLeave] as c_ulong {")
            .map(|off| drop_start + off)
            .expect("end of XdndDrop handler");
        let drop_block = &ep_rs[drop_start..drop_end];
        assert!(
            drop_block.contains("Dnd::finish_state(self.dnd.result.as_ref())"),
            "XdndDrop must compute XdndFinished state from Dnd::finish_state"
        );
        assert!(
            !drop_block.contains("(source_window, DndState::Accepted)"),
            "XdndDrop must not send DndState::Accepted unconditionally"
        );
        assert!(
            ep_rs.contains("let parse_result = Dnd::parse_data(&data);"),
            "selection_notify must call Dnd::parse_data"
        );

        let patch = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../vendor/winit.patch"
        ))
        .expect("read vendor/winit.patch");
        for needle in [
            "+    pub fn finish_state(result: Option<&Result<Vec<PathBuf>, DndDataParseError>>) -> DndState {",
            "+    pub fn parse_data(data: &[c_uchar]) -> Result<Vec<PathBuf>, DndDataParseError> {",
            "+                .unwrap_or_else(|_| PathBuf::from(path_str.as_ref()));",
            "+                let state = Dnd::finish_state(self.dnd.result.as_ref());",
            "-                (source_window, DndState::Accepted)",
        ] {
            assert!(
                patch.contains(needle),
                "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves the X11 XDND fix"
            );
        }
    }
}
