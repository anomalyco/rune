use crate::{Cx, Env, Runtime, el, text};

#[test]
fn windows_host_hooks_bootstrap_uses_crt_xcu_for_all_windows_targets() {
    let src = include_str!("host_hooks_bootstrap.rs").replace("\r\n", "\n");
    let ctor_tail = src
        .split_once("extern \"C\" fn register_bootstraps_ctor()")
        .expect("host_hooks_bootstrap.rs must define register_bootstraps_ctor")
        .1;

    assert!(
        !ctor_tail.contains("target_env = \"msvc\""),
        "Windows host-hook bootstrap must not split MSVC vs GNU/MinGW; \
         all Windows targets execute PE/COFF `.CRT$XCU` before `main`"
    );

    let init_array_block = ctor_tail
        .split_once("#[unsafe(link_section = \".init_array\")]")
        .expect("host_hooks_bootstrap.rs must retain ELF `.init_array` bootstrap")
        .0;
    assert!(
        !init_array_block.contains("target_os = \"windows\""),
        "ELF `.init_array` constructor must not target Windows (MinGW/GNU never executes `.init_array`)"
    );
    assert!(
        init_array_block.contains("#[cfg(any(target_os = \"linux\", target_os = \"android\"))]"),
        "ELF `.init_array` constructor must keep its existing Linux/Android cfg unchanged"
    );

    let after_macho = ctor_tail
        .split_once("#[unsafe(link_section = \"__DATA,__mod_init_func\")]")
        .expect("host_hooks_bootstrap.rs must retain Mach-O `__DATA,__mod_init_func` bootstrap")
        .1;
    let crt_xcu_block = after_macho
        .split_once("#[unsafe(link_section = \".CRT$XCU\")]")
        .expect("host_hooks_bootstrap.rs must place Windows bootstrap in `.CRT$XCU`")
        .0;
    assert!(
        crt_xcu_block.contains("#[cfg(target_os = \"windows\")]"),
        "`.CRT$XCU` bootstrap must cover every `target_os = \"windows\"` target (MSVC and GNU/MinGW)"
    );

    // Keep parity with the sibling Windows pre-main constructors across workspace crates.
    for (path, sibling) in [
        (
            "crates/rune-window/src/win32/event_loop.rs",
            include_str!("../../../rune-window/src/win32/event_loop.rs"),
        ),
        (
            "crates/rune-shell/src/open_url/instance.rs",
            include_str!("../../../rune-shell/src/open_url/instance.rs"),
        ),
        (
            "crates/rune-shell/src/system_material/windows.rs",
            include_str!("../../../rune-shell/src/system_material/windows.rs"),
        ),
    ] {
        assert!(
            sibling.contains("#[unsafe(link_section = \".CRT$XCU\")]"),
            "{path} must keep `.CRT$XCU` for Windows pre-main initialization"
        );
        assert!(
            !sibling.contains("not(target_env = \"msvc\")"),
            "{path} must not exclude Windows GNU/MinGW from `.CRT$XCU`"
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "invoked in a fresh child process by pre_main_constructor_registers_runtime_and_tooling_hooks_without_ensure_el_hooks"]
fn pre_main_constructor_registers_runtime_and_tooling_hooks_child() {
    // Deliberately never call `crate::ensure_el_hooks()` in this process: both element-tree
    // population and headless CLI flag parsing must work solely from the pre-main constructor.
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            el().key("root")
                .size(160.0, 60.0)
                .child(text("Hello").key("greeting"))
        },
        (160.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        !rt.elements().is_empty(),
        "pre-main host-hook bootstrap must populate Runtime::elements() without ensure_el_hooks()"
    );
    assert!(
        rt.find("greeting").is_some(),
        "pre-main host-hook bootstrap must make keyed elements discoverable via Runtime::find()"
    );

    let (args, extra) =
        crate::app::tooling_hooks::try_parse_from(vec!["--snap".into(), "out.png".into()])
            .expect("parse --snap headless flag");
    assert!(
        args.headless(),
        "pre-main host-hook bootstrap must parse `--snap` into headless mode without ensure_el_hooks()"
    );
    assert!(
        extra.is_empty(),
        "recognized `--snap out.png` flag must not leak into extra args: {extra:?}"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pre_main_constructor_registers_runtime_and_tooling_hooks_without_ensure_el_hooks() {
    let exe = std::env::current_exe().expect("test binary path");
    let out = std::process::Command::new(exe)
        .args([
            "--exact",
            "runtime::host_hooks_bootstrap::tests::pre_main_constructor_registers_runtime_and_tooling_hooks_child",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .expect("spawn isolated bootstrap probe");
    assert!(
        out.status.success(),
        "isolated pre-main host-hook bootstrap check failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}
