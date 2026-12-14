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
